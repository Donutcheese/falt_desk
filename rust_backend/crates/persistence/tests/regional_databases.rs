//! RDB-01：地区注册、幂等、注入、版本冲突，以及显式配置下的真实 MariaDB 建库。

use std::path::PathBuf;

use domain::Principal;
use persistence::database_provisioning::{self, Purpose};
use persistence::{CreateRegion, ProvisionConfig, RegionalDatabaseService, Store};
use serde_json::Value;

struct Fixture {
    service: RegionalDatabaseService,
    store: Store,
    path: PathBuf,
}

async fn fixture(config: ProvisionConfig) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("regional.sqlite");
    let store = Store::connect(&path).await.unwrap();
    let service = RegionalDatabaseService::new(store.clone(), config);
    Fixture {
        service,
        store,
        path,
    }
}

fn admin() -> Principal {
    persistence::legacy_principal("admin")
}

fn sample(code: &str, name: &str) -> CreateRegion {
    CreateRegion {
        code: code.into(),
        name: name.into(),
        purpose: Purpose::Acceptance,
    }
}

fn database(body: &Value) -> &Value {
    body.get("database").unwrap_or(body)
}

#[tokio::test]
async fn injected_name_is_data_and_does_not_drop_accounts() {
    let fx = fixture(ProvisionConfig::unavailable()).await;
    fx.store.bootstrap_admin("admin", "nari-pass").await.unwrap();
    let rejected = fx
        .service
        .create(sample("x';drop", "新疆"), &admin(), "idem-invalid-code")
        .await;
    assert!(rejected.is_err(), "含 SQL 分隔符的编号必须拒绝");
    let created = fx
        .service
        .create(
            sample("xj01", "新疆'; DROP TABLE users; --"),
            &admin(),
            "idem-inject-name",
        )
        .await
        .unwrap();
    let settled = fx
        .service
        .wait_settled(database(&created.body)["database_id"].as_str().unwrap())
        .await
        .unwrap();
    let row = database(&settled);
    assert_eq!(row["name"], "新疆'; DROP TABLE users; --");
    assert_eq!(row["state"], "failed");
    assert_eq!(row["failure_code"], "server_profile_unavailable");
    assert_ne!(row["state"], "ready");
    let physical = row["database_name"].as_str().unwrap();
    assert!(physical.starts_with("fl_test_"));
    assert!(!physical.contains("DROP"));
    assert_eq!(fx.store.list_users().await.unwrap().len(), 1);
    let text = created.body.to_string();
    assert!(!text.contains("mysql://"));
    assert!(!text.contains("mariadb://"));
}

#[tokio::test]
async fn interrupted_task_resumes_and_live_lease_stays_busy() {
    let fx = fixture(ProvisionConfig::unavailable()).await;
    let created = fx
        .service
        .create(sample("xj07", "中断"), &admin(), "idem-interrupt")
        .await
        .unwrap();
    let database_id = database(&created.body)["database_id"].as_str().unwrap().to_string();
    let settled = fx.service.wait_settled(&database_id).await.unwrap();
    assert_eq!(database(&settled)["state"], "failed");
    fx.store
        .execute_raw(&format!(
            "UPDATE regional_databases SET state = 'creating', failure_code = NULL, failure_message = NULL WHERE database_id = '{database_id}'"
        ))
        .await
        .unwrap();
    fx.store
        .execute_raw(&format!(
            "UPDATE regional_database_tasks SET state = 'running', lease_until = '1' WHERE database_id = '{database_id}'"
        ))
        .await
        .unwrap();
    let reopened = Store::connect(&fx.path).await.unwrap();
    let resumed = reopened.clone();
    let service = RegionalDatabaseService::new(resumed, ProvisionConfig::unavailable());
    let recovered = service.recover_interrupted().await.unwrap();
    assert!(recovered >= 1);
    let after = service.wait_settled(&database_id).await.unwrap();
    assert_eq!(database(&after)["state"], "failed");
    assert_ne!(database(&after)["state"], "creating");
    let future = (chrono::Utc::now().timestamp_millis() + 86_400_000).to_string();
    fx.store
        .execute_raw(&format!(
            "UPDATE regional_databases SET state = 'creating' WHERE database_id = '{database_id}'"
        ))
        .await
        .unwrap();
    fx.store
        .execute_raw(&format!(
            "UPDATE regional_database_tasks SET state = 'running', lease_until = '{future}' WHERE database_id = '{database_id}'"
        ))
        .await
        .unwrap();
    let revision = database(&after)["config_revision"].as_i64().unwrap();
    assert_eq!(
        fx.service.initialize(&database_id, revision, &admin()).await.unwrap_err().code(),
        "database_busy"
    );
    assert_eq!(
        fx.service.unregister(&database_id, &admin()).await.unwrap_err().code(),
        "database_busy"
    );
    let _ = reopened;
}

#[tokio::test]
async fn lost_lease_owner_does_not_write_terminal_state() {
    let _pause = EnvGuard::set("FAULT_PLATFORM_REGIONAL_DRIVE_PAUSE_MS", "1200");
    let _lease = EnvGuard::set("FAULT_PLATFORM_REGIONAL_LEASE_MS", "4000");
    let fx = fixture(ProvisionConfig::unavailable()).await;
    let created = fx
        .service
        .create(sample("xj08", "租约"), &admin(), "idem-lease")
        .await
        .unwrap();
    let database_id = database(&created.body)["database_id"].as_str().unwrap().to_string();
    let settled = fx.service.wait_settled(&database_id).await.unwrap();
    assert_eq!(database(&settled)["state"], "failed");
    fx.store
        .execute_raw(&format!(
            "UPDATE regional_databases SET state = 'creating', failure_code = NULL WHERE database_id = '{database_id}'"
        ))
        .await
        .unwrap();
    fx.store
        .execute_raw(&format!(
            "UPDATE regional_database_tasks SET state = 'running', lease_until = '1', lease_token = NULL WHERE database_id = '{database_id}'"
        ))
        .await
        .unwrap();
    let service = fx.service.clone();
    let id = database_id.clone();
    let worker = tokio::spawn(async move {
        service.recover_interrupted().await.unwrap();
    });
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let future = (chrono::Utc::now().timestamp_millis() + 60_000).to_string();
    fx.store
        .execute_raw(&format!(
            "UPDATE regional_database_tasks SET lease_token = 'stolen', lease_until = '{future}' WHERE database_id = '{database_id}'"
        ))
        .await
        .unwrap();
    worker.await.unwrap();
    let listed = fx.service.list(&admin()).await.unwrap();
    let state = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["database_id"] == database_id)
        .unwrap()["state"]
        .as_str()
        .unwrap();
    assert_eq!(state, "creating", "失去租约的执行者不能改终态");
    fx.store
        .execute_raw(&format!(
            "UPDATE regional_database_tasks SET lease_until = '1' WHERE database_id = '{database_id}'"
        ))
        .await
        .unwrap();
    fx.service.recover_interrupted().await.unwrap();
    let done = fx.service.wait_settled(&id).await.unwrap();
    assert_eq!(database(&done)["state"], "failed");
}

struct EnvGuard(&'static str);

impl EnvGuard {
    fn set(key: &'static str, value: &str) -> Self {
        std::env::set_var(key, value);
        Self(key)
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        std::env::remove_var(self.0);
    }
}

#[tokio::test]
async fn r2_task_table_gains_lease_token_on_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("upgrade.sqlite");
    let url = sqlite_url(&path);
    sqlx::any::install_default_drivers();
    let pool = sqlx::any::AnyPoolOptions::new()
        .connect(&url)
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE TABLE regional_database_tasks (
            task_id TEXT PRIMARY KEY,
            database_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            state TEXT NOT NULL,
            idempotency_key TEXT,
            step TEXT,
            detail_code TEXT,
            detail_message TEXT,
            lease_until TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .unwrap();
    drop(pool);
    let store = Store::connect(&path).await.unwrap();
    store
        .execute_raw("UPDATE regional_database_tasks SET lease_token = 'upgraded' WHERE 0")
        .await
        .expect("r2 表重连后必须补上 lease_token");
}

#[tokio::test]
async fn concurrent_initialize_claims_one_task() {
    let _pause = EnvGuard::set("FAULT_PLATFORM_REGIONAL_DRIVE_PAUSE_MS", "700");
    let fx = fixture(ProvisionConfig::unavailable()).await;
    let created = fx
        .service
        .create(sample("xj09", "并发初始化"), &admin(), "idem-double-init")
        .await
        .unwrap();
    let database_id = database(&created.body)["database_id"].as_str().unwrap().to_string();
    let settled = fx.service.wait_settled(&database_id).await.unwrap();
    let revision = database(&settled)["config_revision"].as_i64().unwrap();
    let left = fx.service.clone();
    let right = fx.service.clone();
    let id_left = database_id.clone();
    let id_right = database_id.clone();
    let principal = admin();
    let (first, second) = tokio::join!(
        left.initialize(&id_left, revision, &principal),
        right.initialize(&id_right, revision, &principal),
    );
    let ok_count = first.is_ok() as i32 + second.is_ok() as i32;
    assert_eq!(ok_count, 1, "同一地区只能有一个 initialize 进入执行：{first:?} {second:?}");
    let err = first.err().or_else(|| second.err()).unwrap();
    assert_eq!(err.code(), "database_busy");
}

#[tokio::test]
async fn r1_task_table_gains_both_lease_columns() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("upgrade-r1.sqlite");
    let url = sqlite_url(&path);
    sqlx::any::install_default_drivers();
    let pool = sqlx::any::AnyPoolOptions::new()
        .connect(&url)
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE TABLE regional_database_tasks (
            task_id TEXT PRIMARY KEY,
            database_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            state TEXT NOT NULL,
            idempotency_key TEXT,
            step TEXT,
            detail_code TEXT,
            detail_message TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .unwrap();
    drop(pool);
    let store = Store::connect(&path).await.unwrap();
    store
        .execute_raw("UPDATE regional_database_tasks SET lease_until = '1', lease_token = 'r1' WHERE 0")
        .await
        .expect("r1 表重连后必须同时补上 lease_until 和 lease_token");
}

#[tokio::test]
async fn failure_close_keeps_disabled_and_new_task() {
    let fx = fixture(ProvisionConfig::unavailable()).await;
    let created = fx
        .service
        .create(sample("xj10", "失败失租"), &admin(), "idem-fail-lease")
        .await
        .unwrap();
    let database_id = database(&created.body)["database_id"].as_str().unwrap().to_string();
    let settled = fx.service.wait_settled(&database_id).await.unwrap();
    let revision = database(&settled)["config_revision"].as_i64().unwrap();
    let _pause = EnvGuard::set("FAULT_PLATFORM_REGIONAL_CHECK_PAUSE_MS", "800");
    let service = fx.service.clone();
    let worker_id = database_id.clone();
    let worker = tokio::spawn(async move {
        service.initialize(&worker_id, revision, &admin()).await
    });
    let mut entered = false;
    for _ in 0..40 {
        let body = fx.service.get(&database_id, &admin()).await.unwrap();
        if database(&body)["state"] == "initializing" {
            entered = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(entered, "失败收口前应已独占活动任务");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let future = (chrono::Utc::now().timestamp_millis() + 60_000).to_string();
    fx.store
        .execute_raw(&format!(
            "UPDATE regional_database_tasks SET lease_token = 'stolen' WHERE database_id = '{database_id}' AND state = 'running'"
        ))
        .await
        .unwrap();
    fx.store
        .execute_raw(&format!(
            "INSERT INTO regional_database_tasks(task_id, database_id, kind, state, idempotency_key, step, detail_code, detail_message, lease_until, lease_token, created_at, updated_at) VALUES ('new-task', '{database_id}', 'initialize', 'running', NULL, 'initialize', NULL, NULL, '{future}', 'new-owner', '2099-01-01T00:00:00Z', '2099-01-01T00:00:00Z')"
        ))
        .await
        .unwrap();
    fx.store
        .execute_raw(&format!(
            "UPDATE regional_databases SET state = 'disabled', active_task_id = 'new-task' WHERE database_id = '{database_id}'"
        ))
        .await
        .unwrap();
    let _ = worker.await.unwrap();
    let body = fx.service.get(&database_id, &admin()).await.unwrap();
    assert_eq!(database(&body)["state"], "disabled");
    assert_eq!(body["task"]["task_id"], "new-task");
    assert_eq!(body["task"]["state"], "running");
}

fn sqlite_url(path: &std::path::Path) -> String {
    let text = path.to_str().unwrap();
    let encoded: String = text.bytes().map(|byte| format!("%{byte:02X}")).collect();
    format!("sqlite://{encoded}?mode=rwc")
}

#[tokio::test]
async fn idempotency_replays_same_task_and_rejects_rebind() {
    let fx = fixture(ProvisionConfig::unavailable()).await;
    let first = fx
        .service
        .create(sample("xj02", "新疆"), &admin(), "idem-same")
        .await
        .unwrap();
    let first = fx
        .service
        .wait_settled(database(&first.body)["database_id"].as_str().unwrap())
        .await
        .unwrap();
    let second = fx
        .service
        .create(sample("xj02", "新疆"), &admin(), "idem-same")
        .await
        .unwrap();
    assert!(second.replay);
    assert_eq!(database(&first)["database_id"], database(&second.body)["database_id"]);
    let conflict = fx
        .service
        .create(sample("xj03", "另一个地区"), &admin(), "idem-same")
        .await
        .unwrap_err();
    assert_eq!(conflict.code(), "idempotency_conflict");
}

#[tokio::test]
async fn concurrent_same_code_creates_one_registration() {
    let fx = fixture(ProvisionConfig::unavailable()).await;
    let left = fx.service.clone();
    let right = fx.service.clone();
    let principal = admin();
    let (a, b) = tokio::join!(
        left.create(sample("xj04", "并发甲"), &principal, "idem-left"),
        right.create(sample("xj04", "并发乙"), &principal, "idem-right"),
    );
    let ok_count = a.is_ok() as i32 + b.is_ok() as i32;
    assert_eq!(ok_count, 1, "同名并发只能有一个登记成功：{a:?} {b:?}");
    let err = a.err().or_else(|| b.err()).unwrap();
    assert_eq!(err.code(), "code_conflict");
    let listed = fx.service.list(&admin()).await.unwrap();
    let matches = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["code"] == "xj04")
        .count();
    assert_eq!(matches, 1);
}

#[tokio::test]
async fn restart_reads_task_and_default_cannot_be_removed() {
    let fx = fixture(ProvisionConfig::unavailable()).await;
    let created = fx
        .service
        .create(sample("xj05", "重启"), &admin(), "idem-restart")
        .await
        .unwrap();
    let database_id = database(&created.body)["database_id"].as_str().unwrap().to_string();
    let settled = fx.service.wait_settled(&database_id).await.unwrap();
    assert_eq!(database(&settled)["state"], "failed");
    let reopened = Store::connect(&fx.path).await.unwrap();
    let service = RegionalDatabaseService::new(reopened, ProvisionConfig::unavailable());
    let listed = service.list(&admin()).await.unwrap();
    assert!(listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["database_id"] == database_id && item["state"] == "failed"));
    let default_id = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["is_default"] == true)
        .unwrap()["database_id"]
        .as_str()
        .unwrap()
        .to_string();
    let removed = service.unregister(&default_id, &admin()).await.unwrap_err();
    assert_eq!(removed.code(), "default_database");
    let gone = service.unregister(&database_id, &admin()).await.unwrap();
    assert_eq!(gone["physical_database_retained"], true);
    let after = service.list(&admin()).await.unwrap();
    assert!(!after["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["database_id"] == database_id));
}

#[tokio::test]
async fn revision_conflict_and_incomplete_check_are_not_ready() {
    let fx = fixture(ProvisionConfig::unavailable()).await;
    let created = fx
        .service
        .create(sample("xj06", "版本"), &admin(), "idem-revision")
        .await
        .unwrap();
    let database_id = database(&created.body)["database_id"].as_str().unwrap();
    let settled = fx.service.wait_settled(database_id).await.unwrap();
    let revision = database(&settled)["config_revision"].as_i64().unwrap();
    let conflict = fx
        .service
        .patch(database_id, revision + 9, Some("新名称"), None, &admin())
        .await
        .unwrap_err();
    assert_eq!(conflict.code(), "revision_conflict");
    let checked = fx.service.check(database_id).await.unwrap();
    assert_eq!(checked["ready"], false);
    assert_ne!(checked["database"]["state"], "ready");
}

fn init_url_from_env() -> Option<String> {
    let path = std::env::var("FAULT_PLATFORM_REGIONAL_INIT_URL_FILE").ok()?;
    let text = std::fs::read_to_string(path).ok()?;
    let line = text.lines().next()?.trim().to_string();
    if line.starts_with("mysql://") || line.starts_with("mariadb://") {
        Some(line)
    } else {
        None
    }
}

#[tokio::test]
async fn mariadb_creates_initializes_rereads_and_recovers() {
    let Some(init_url) = init_url_from_env() else {
        eprintln!("跳过真实 MariaDB：未配置 FAULT_PLATFORM_REGIONAL_INIT_URL_FILE");
        return;
    };
    let before = database_provisioning::list_schema_names(&init_url).await.unwrap();
    let cepri_before = database_provisioning::count_base_tables(&init_url, "cepri_data")
        .await
        .unwrap();
    let fx = fixture(ProvisionConfig::for_urls(Some(init_url.clone()), None)).await;
    let created = fx
        .service
        .create(sample("xjreal", "真实验收库"), &admin(), "idem-real")
        .await
        .unwrap();
    let database_id = database(&created.body)["database_id"].as_str().unwrap().to_string();
    let settled = fx.service.wait_settled(&database_id).await.unwrap();
    let row = database(&settled);
    assert_eq!(row["state"], "ready", "{settled}");
    assert_ne!(row["failure_code"], "credential_not_separated");
    let database_name = row["database_name"].as_str().unwrap().to_string();
    assert!(database_name.starts_with("fl_test_"));
    assert!(database_provisioning::database_exists(&init_url, &database_name).await.unwrap());
    database_provisioning::write_generic_sample(&init_url, &database_name, "samplekey", "读回样例")
        .await
        .unwrap();
    let echoed = database_provisioning::read_generic_sample(&init_url, &database_name, "samplekey")
        .await
        .unwrap();
    assert_eq!(echoed.as_deref(), Some("读回样例"));
    let same_root = RegionalDatabaseService::new(
        fx.store.clone(),
        ProvisionConfig::for_urls(Some(init_url.clone()), Some(init_url.clone())),
    );
    let same = same_root.check(&database_id).await.unwrap();
    assert_eq!(same["ready"], true, "{same}");
    assert_eq!(same["runtime_ready"], true);
    let meta_user = format!("fl_test_meta_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let meta_secret = "abc123def4567890";
    database_provisioning::create_meta_only_login(&init_url, &meta_user, meta_secret, &database_name)
        .await
        .unwrap();
    let meta_only = RegionalDatabaseService::new(
        fx.store.clone(),
        ProvisionConfig::for_urls(Some(init_url.clone()), Some(swap_user(&init_url, &meta_user, meta_secret))),
    );
    let denied_runtime = meta_only.check(&database_id).await.unwrap();
    assert_eq!(denied_runtime["ready"], false, "{denied_runtime}");
    assert_eq!(denied_runtime["runtime_ready"], false);
    assert_eq!(denied_runtime["structure_ready"], true);
    database_provisioning::drop_scoped_login(&init_url, &meta_user).await.unwrap();
    let single = fx.service.check(&database_id).await.unwrap();
    assert_eq!(single["ready"], true, "{single}");
    let biz_user = format!("fl_test_biz_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let nopriv_user = format!("fl_test_nopriv_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let biz_secret = "a1b2c3d4e5f60789";
    let nopriv_secret = "f0e1d2c3b4a59687";
    database_provisioning::create_scoped_login(&init_url, &biz_user, biz_secret, Some(&database_name))
        .await
        .unwrap();
    database_provisioning::create_scoped_login(&init_url, &nopriv_user, nopriv_secret, None)
        .await
        .unwrap();
    let business_url = swap_user(&init_url, &biz_user, biz_secret);
    let separated = RegionalDatabaseService::new(
        fx.store.clone(),
        ProvisionConfig::for_urls(Some(init_url.clone()), Some(business_url.clone())),
    );
    let checked = separated.check(&database_id).await.unwrap();
    assert_eq!(checked["ready"], true, "{checked}");
    assert_eq!(checked["business_ready"], true);
    assert!(!checked.to_string().contains(biz_secret));
    let probe_url = database_provisioning::rewrite_database(&business_url, &database_name).unwrap();
    let mut probes = Vec::new();
    for _ in 0..24 {
        let url = probe_url.clone();
        probes.push(tokio::spawn(async move {
            database_provisioning::probe_read_write(&url).await.is_ok()
        }));
    }
    let mut probe_ok = 0;
    for probe in probes {
        if probe.await.unwrap() {
            probe_ok += 1;
        }
    }
    assert_eq!(probe_ok, 24);
    let admin_url = database_provisioning::rewrite_database(&init_url, &database_name).unwrap();
    let pool = database_provisioning::open_server_pool(&admin_url).await.unwrap();
    sqlx::raw_sql(
        "CREATE TABLE review_dependency (value INT); CREATE OR REPLACE VIEW tb_alarm_records AS SELECT value FROM review_dependency; DROP TABLE review_dependency;",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(sqlx::query("SELECT * FROM tb_alarm_records LIMIT 1").fetch_all(&pool).await.is_err());
    let broken = separated.check(&database_id).await.unwrap();
    assert_eq!(broken["ready"], false, "{broken}");
    assert_eq!(broken["structure_ready"], false);
    let revision = broken["database"]["config_revision"].as_i64().unwrap();
    let restored = separated.initialize(&database_id, revision, &admin()).await.unwrap();
    assert_eq!(restored["ready"], true, "{restored}");
    {
        let _pause = EnvGuard::set("FAULT_PLATFORM_REGIONAL_CHECK_PAUSE_MS", "2500");
        let worker_service = separated.clone();
        let worker_id = database_id.clone();
        let worker_revision = database(&restored)["config_revision"].as_i64().unwrap();
        let worker = tokio::spawn(async move {
            worker_service
                .initialize(&worker_id, worker_revision, &admin())
                .await
        });
        let mut entered = false;
        for _ in 0..80 {
            let body = fx.service.get(&database_id, &admin()).await.unwrap();
            if body["task"]["step"] == "check" {
                entered = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(entered, "应在检查开始后、终态写入前观察");
        let future = (chrono::Utc::now().timestamp_millis() + 60_000).to_string();
        fx.store
            .execute_raw(&format!(
                "UPDATE regional_database_tasks SET lease_token = 'stolen' WHERE database_id = '{database_id}' AND state = 'running'"
            ))
            .await
            .unwrap();
        fx.store
            .execute_raw(&format!(
                "INSERT INTO regional_database_tasks(task_id, database_id, kind, state, idempotency_key, step, detail_code, detail_message, lease_until, lease_token, created_at, updated_at) VALUES ('new-check-task', '{database_id}', 'initialize', 'running', NULL, 'initialize', NULL, NULL, '{future}', 'new-owner', '2099-01-01T00:00:00Z', '2099-01-01T00:00:00Z')"
            ))
            .await
            .unwrap();
        fx.store
            .execute_raw(&format!(
                "UPDATE regional_databases SET state = 'disabled', active_task_id = 'new-check-task' WHERE database_id = '{database_id}'"
            ))
            .await
            .unwrap();
        let _ = worker.await.unwrap();
        let listed = fx.service.get(&database_id, &admin()).await.unwrap();
        assert_eq!(database(&listed)["state"], "disabled", "检查中失去租约后不能覆盖停用状态");
        assert_eq!(listed["task"]["task_id"], "new-check-task");
        assert_eq!(listed["task"]["state"], "running", "旧任务不能把新任务收成成功");
        fx.store
            .execute_raw("DELETE FROM regional_database_tasks WHERE task_id = 'new-check-task'")
            .await
            .unwrap();
        fx.store
            .execute_raw(&format!(
                "UPDATE regional_database_tasks SET state = 'failed', lease_until = NULL WHERE database_id = '{database_id}'"
            ))
            .await
            .unwrap();
        fx.store
            .execute_raw(&format!(
                "UPDATE regional_databases SET state = 'ready', active_task_id = NULL, failure_code = NULL, failure_message = NULL WHERE database_id = '{database_id}'"
            ))
            .await
            .unwrap();
        let failure_service = separated.clone();
        let failure_id = database_id.clone();
        let failure_revision = database(&restored)["config_revision"].as_i64().unwrap();
        let failure_worker = tokio::spawn(async move {
            failure_service
                .initialize(&failure_id, failure_revision, &admin())
                .await
        });
        let mut failure_entered = false;
        for _ in 0..80 {
            let body = fx.service.get(&database_id, &admin()).await.unwrap();
            if body["task"]["step"] == "check" && body["task"]["state"] == "running" {
                failure_entered = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(failure_entered, "失败分支也应进入检查窗口");
        sqlx::raw_sql(
            "CREATE TABLE review_dependency (value INT); CREATE OR REPLACE VIEW tb_alarm_records AS SELECT value FROM review_dependency; DROP TABLE review_dependency;",
        )
        .execute(&pool)
        .await
        .unwrap();
        fx.store
            .execute_raw(&format!(
                "UPDATE regional_database_tasks SET lease_token = 'stolen-failure' WHERE database_id = '{database_id}' AND state = 'running'"
            ))
            .await
            .unwrap();
        let _ = failure_worker.await.unwrap();
        let failed_body = fx.service.get(&database_id, &admin()).await.unwrap();
        assert_eq!(database(&failed_body)["state"], "initializing", "检查失败时失去租约不能写失败终态");
        fx.store
            .execute_raw(&format!(
                "UPDATE regional_database_tasks SET state = 'failed', lease_until = NULL WHERE database_id = '{database_id}'"
            ))
            .await
            .unwrap();
        fx.store
            .execute_raw(&format!(
                "UPDATE regional_databases SET state = 'failed', active_task_id = NULL WHERE database_id = '{database_id}'"
            ))
            .await
            .unwrap();
        let repaired = separated
            .initialize(&database_id, failure_revision, &admin())
            .await
            .unwrap();
        assert_eq!(database(&repaired)["state"], "ready", "{repaired}");
    }
    {
        let _pause = EnvGuard::set("FAULT_PLATFORM_REGIONAL_CHECK_PAUSE_MS", "1200");
        let current = fx.service.get(&database_id, &admin()).await.unwrap();
        let revision = database(&current)["config_revision"].as_i64().unwrap();
        let worker_service = separated.clone();
        let worker_id = database_id.clone();
        let worker = tokio::spawn(async move {
            worker_service
                .initialize(&worker_id, revision, &admin())
                .await
        });
        let mut entered = false;
        for _ in 0..80 {
            let body = fx.service.get(&database_id, &admin()).await.unwrap();
            if body["task"]["step"] == "check" && body["task"]["state"] == "running" {
                entered = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(entered, "停用前应看到仍持有租约的检查");
        let seen = fx.service.get(&database_id, &admin()).await.unwrap();
        let disable_revision = database(&seen)["config_revision"].as_i64().unwrap();
        let disabled = fx
            .service
            .patch(&database_id, disable_revision, None, Some(true), &admin())
            .await
            .unwrap();
        assert_eq!(database(&disabled)["state"], "disabled");
        let _ = worker.await.unwrap();
        let after = fx.service.get(&database_id, &admin()).await.unwrap();
        assert_eq!(database(&after)["state"], "disabled", "停用状态必须保留");
        assert_ne!(after["task"]["state"], "running", "原执行者必须结束自己的任务");
        let enable_revision = database(&after)["config_revision"].as_i64().unwrap();
        let enabled = fx
            .service
            .patch(&database_id, enable_revision, None, Some(false), &admin())
            .await
            .unwrap();
        assert_eq!(database(&enabled)["state"], "failed");
        let again_revision = database(&enabled)["config_revision"].as_i64().unwrap();
        drop(_pause);
        let again = separated
            .initialize(&database_id, again_revision, &admin())
            .await
            .unwrap();
        assert_eq!(database(&again)["state"], "ready", "重新启用后必须能再次初始化：{again}");
    }
    let limited = RegionalDatabaseService::new(
        fx.store.clone(),
        ProvisionConfig::for_urls(Some(swap_user(&init_url, &nopriv_user, nopriv_secret)), None),
    );
    let denied = limited
        .create(sample("xjdeny", "无权限"), &admin(), "idem-deny")
        .await
        .unwrap();
    let denied_id = database(&denied.body)["database_id"].as_str().unwrap().to_string();
    let denied_name = database(&denied.body)["database_name"].as_str().unwrap().to_string();
    let denied_settled = limited.wait_settled(&denied_id).await.unwrap();
    assert_eq!(database(&denied_settled)["state"], "failed");
    assert_eq!(database(&denied_settled)["failure_code"], "provision_forbidden");
    assert!(!database_provisioning::database_exists(&init_url, &denied_name).await.unwrap());
    let removed = fx.service.unregister(&database_id, &admin()).await.unwrap();
    assert_eq!(removed["physical_database_retained"], true);
    assert!(database_provisioning::database_exists(&init_url, &database_name)
        .await
        .unwrap());
    let after = database_provisioning::list_schema_names(&init_url).await.unwrap();
    let introduced: Vec<_> = after
        .iter()
        .filter(|name| !before.contains(name))
        .cloned()
        .collect();
    assert!(introduced.iter().all(|name| name.starts_with("fl_test_")));
    assert!(!introduced.iter().any(|name| name == "cepri_data" || name == "cepri_test"));
    let cepri_after = database_provisioning::count_base_tables(&init_url, "cepri_data")
        .await
        .unwrap();
    assert_eq!(cepri_before, cepri_after);
    database_provisioning::drop_scoped_login(&init_url, &biz_user)
        .await
        .unwrap();
    database_provisioning::drop_scoped_login(&init_url, &nopriv_user)
        .await
        .unwrap();
    eprintln!("RDB01_CREATED {database_name}");
}

#[tokio::test]
async fn physical_drop_is_not_unregister_and_protects_default() {
    let fx = fixture(ProvisionConfig::unavailable()).await;
    let created = fx
        .service
        .create(sample("xjdrop", "删除边界"), &admin(), "idem-drop")
        .await
        .unwrap();
    let row = database(&created.body);
    let database_id = row["database_id"].as_str().unwrap().to_string();
    let database_name = row["database_name"].as_str().unwrap().to_string();
    let settled = fx.service.wait_settled(&database_id).await.unwrap();
    let revision = database(&settled)["config_revision"].as_i64().unwrap();
    let listed = fx.service.list(&admin()).await.unwrap();
    let default_id = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["is_default"] == true)
        .unwrap()["database_id"]
        .as_str()
        .unwrap()
        .to_string();
    let blocked = fx.service.drop_preview(&default_id, 0).await.unwrap();
    assert_eq!(blocked["allowed"], false);
    assert_eq!(blocked["backup"]["covers_regional_registration"], false);
    assert!(blocked["backup"]["allowlist"].as_array().unwrap().len() >= 13);
    let mismatch = fx
        .service
        .drop_physical(&database_id, "cepri_data", revision, || 0, &admin())
        .await
        .unwrap_err();
    assert_eq!(mismatch.code(), "confirm_mismatch");
    let unavailable = fx
        .service
        .drop_physical(&database_id, &database_name, revision, || 0, &admin())
        .await
        .unwrap_err();
    assert_eq!(unavailable.code(), "drop_unavailable");
    let after = fx.service.list(&admin()).await.unwrap();
    assert!(after["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["database_id"] == database_id));
    persistence::device_database_bindings::bind_device(&fx.store, "meter-1", &database_id)
        .await
        .unwrap();
    let routed = persistence::ingest_routing::admit(
        &fx.store,
        persistence::ingest_routing::AdmitRequest {
            device_identity: "meter-1",
            ingress_session: "",
            payload_identity: "payload-1",
            payload_json: "{}",
        },
    )
    .await
    .unwrap();
    assert_eq!(routed.database_id.as_deref(), Some(database_id.as_str()));
    let other = fx
        .service
        .create(sample("xjdropb", "另一地区"), &admin(), "idem-drop-b")
        .await
        .unwrap();
    let other_id = database(&other.body)["database_id"].as_str().unwrap().to_string();
    fx.service.wait_settled(&other_id).await.unwrap();
    persistence::device_database_bindings::bind_device(&fx.store, "meter-1", &other_id)
        .await
        .unwrap();
    let preview = fx.service.drop_preview(&database_id, 0).await.unwrap();
    assert_eq!(preview["allowed"], false);
    let blockers = preview["blockers"].as_array().unwrap();
    assert!(blockers.iter().any(|item| item["code"] == "open_route"));
    assert!(!blockers.iter().any(|item| item["code"] == "active_binding"));
}

#[tokio::test]
async fn copy_uses_trunk_key_and_does_not_stop_at_two_hundred_or_write_partially() {
    let dir = tempfile::tempdir().unwrap();
    let source = Store::connect(&dir.path().join("source.sqlite")).await.unwrap();
    let target = Store::connect(&dir.path().join("target.sqlite")).await.unwrap();
    source
        .upsert_generic_versioned("trunks", "trunk-a", &serde_json::json!({"trunk_id": "trunk-a"}), "admin")
        .await
        .unwrap();
    for index in 0..201 {
        let key = format!("device-{index}");
        source
            .upsert_generic_versioned(
                "device_communications",
                &key,
                &serde_json::json!({"device_id": key, "note": "keep"}),
                "admin",
            )
            .await
            .unwrap();
    }
    target
        .upsert_generic_versioned(
            "branches",
            "branch-z",
            &serde_json::json!({"branch_id": "branch-z", "trunk_id": "trunk-a"}),
            "admin",
        )
        .await
        .unwrap();
    source
        .upsert_generic_versioned(
            "branches",
            "branch-z",
            &serde_json::json!({"branch_id": "branch-z", "trunk_id": "trunk-a"}),
            "admin",
        )
        .await
        .unwrap();
    let blocked = persistence::copy_parameter_tables(
        &source,
        &target,
        &["trunks".into(), "branches".into()],
        "admin",
    )
    .await
    .unwrap_err();
    assert_eq!(blocked.code(), "copy_conflict");
    let trunks = target.list_generic("trunks", 0, 10).await.unwrap();
    assert_eq!(trunks.total, 0);
    let copied = persistence::copy_parameter_tables(
        &source,
        &target,
        &["device_communications".into()],
        "admin",
    )
    .await
    .unwrap();
    assert_eq!(copied["copied"], 201);
    let devices = target.list_generic("device_communications", 0, 500).await.unwrap();
    assert_eq!(devices.total, 201);
}

#[tokio::test]
async fn invalid_backup_note_does_not_unlock_formal_drop_and_interrupted_drop_restores() {
    let fx = fixture(ProvisionConfig::unavailable()).await;
    let created = fx
        .service
        .create(sample("xjformal", "正式边界"), &admin(), "idem-formal")
        .await
        .unwrap();
    let database_id = database(&created.body)["database_id"].as_str().unwrap().to_string();
    fx.service.wait_settled(&database_id).await.unwrap();
    fx.store
        .execute_raw(&format!(
            "UPDATE regional_databases SET database_name = 'fl_region_formal01' WHERE database_id = '{database_id}'"
        ))
        .await
        .unwrap();
    fx.store
        .execute_raw(&format!(
            "INSERT INTO backups(id, path, digest, created_at, note) VALUES ('bak-1', 'Z:/nonexistent-backup', 'placeholder', 't', '{database_id}')"
        ))
        .await
        .unwrap();
    let preview = fx.service.drop_preview(&database_id, 0).await.unwrap();
    assert_eq!(preview["backup"]["covers_database"], false);
    assert_eq!(preview["backup"]["recovery_point"], "capability_missing");
    assert_eq!(preview["allowed"], false);
    fx.store
        .execute_raw(&format!("UPDATE regional_databases SET state = 'dropping' WHERE database_id = '{database_id}'"))
        .await
        .unwrap();
    let reconciled = fx.service.recover_interrupted().await.unwrap();
    assert!(reconciled >= 1);
    let after = fx.service.list(&admin()).await.unwrap();
    let state = after["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["database_id"] == database_id)
        .unwrap()["state"]
        .as_str()
        .unwrap();
    assert_eq!(state, "failed");
}

#[tokio::test]
async fn live_drop_lease_survives_recovery_and_text_marker_is_not_a_backup() {
    let fx = fixture(ProvisionConfig::unavailable()).await;
    let created = fx
        .service
        .create(sample("xjlease", "租约"), &admin(), "idem-lease")
        .await
        .unwrap();
    let database_id = database(&created.body)["database_id"].as_str().unwrap().to_string();
    fx.service.wait_settled(&database_id).await.unwrap();
    fx.store
        .execute_raw(&format!(
            "UPDATE regional_databases SET database_name = 'fl_region_review01', state = 'ready' WHERE database_id = '{database_id}'"
        ))
        .await
        .unwrap();
    let marker = "regional-database:fl_region_review01";
    let digest = persistence::sha256_hex(marker.as_bytes());
    let path = std::env::temp_dir().join("rdb03-r4-marker.txt");
    std::fs::write(&path, marker).unwrap();
    let path_sql = path.display().to_string().replace('\'', "''");
    fx.store
        .execute_raw(&format!(
            "INSERT INTO backups(id, path, digest, created_at, note) VALUES ('bak-marker', '{path_sql}', '{digest}', 't', '{database_id}')"
        ))
        .await
        .unwrap();
    let preview = fx.service.drop_preview(&database_id, 0).await.unwrap();
    assert_eq!(preview["backup"]["covers_database"], false);
    assert_eq!(preview["backup"]["recovery_point"], "capability_missing");
    assert_eq!(preview["allowed"], false);
    let until = (chrono::Utc::now() + chrono::Duration::seconds(120)).to_rfc3339();
    fx.store
        .execute_raw(&format!(
            "INSERT INTO regional_database_tasks(task_id, database_id, kind, state, step, detail_message, lease_until, lease_token, created_at, updated_at) VALUES ('task-live', '{database_id}', 'physical_drop', 'running', 'armed', 'ready', '{until}', 'owner-live', 't', 't')"
        ))
        .await
        .unwrap();
    fx.store
        .execute_raw(&format!(
            "UPDATE regional_databases SET state = 'dropping', active_task_id = 'task-live' WHERE database_id = '{database_id}'"
        ))
        .await
        .unwrap();
    let untouched = fx.service.recover_interrupted().await.unwrap();
    assert_eq!(untouched, 0);
    let busy = fx
        .service
        .drop_physical(&database_id, "fl_region_review01", 1, || 0, &admin())
        .await
        .unwrap_err();
    assert_eq!(busy.code(), "drop_busy");
    let still = fx.service.list(&admin()).await.unwrap();
    let state = still["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["database_id"] == database_id)
        .unwrap()["state"]
        .as_str()
        .unwrap();
    assert_eq!(state, "dropping");
    let unregister_blocked = fx.service.unregister(&database_id, &admin()).await.unwrap_err();
    assert_eq!(unregister_blocked.code(), "drop_busy");
    fx.store
        .execute_raw(&format!(
            "UPDATE regional_database_tasks SET lease_until = '2000-01-01T00:00:00Z' WHERE task_id = 'task-live'"
        ))
        .await
        .unwrap();
    let recovered = fx.service.recover_interrupted().await.unwrap();
    assert!(recovered >= 1);
    let after = fx.service.list(&admin()).await.unwrap();
    let restored = after["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["database_id"] == database_id)
        .unwrap()["state"]
        .as_str()
        .unwrap();
    assert_eq!(restored, "ready");
    let stale = fx
        .store
        .execute_raw_changes(&format!(
            "UPDATE regional_database_tasks SET step = 'dropped' WHERE task_id = 'task-live' AND lease_token = 'owner-live' AND state = 'running'"
        ))
        .await
        .unwrap();
    assert_eq!(stale, 0);
    let lost = fx
        .service
        .drop_physical(&database_id, "fl_region_review01", 1, || 0, &admin())
        .await
        .unwrap_err();
    assert_ne!(lost.code(), "drop_lost");
    assert_eq!(
        fx.service.list(&admin()).await.unwrap()["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["database_id"] == database_id),
        true
    );
}

#[tokio::test]
async fn copy_settings_uses_existing_device_and_cancel_does_not_keep_partial_rows() {
    let dir = tempfile::tempdir().unwrap();
    let source = Store::connect(&dir.path().join("source.sqlite")).await.unwrap();
    let target = Store::connect(&dir.path().join("target.sqlite")).await.unwrap();
    target
        .upsert_generic_versioned(
            "device_communications",
            "dev-existing",
            &serde_json::json!({"device_id": "dev-existing"}),
            "admin",
        )
        .await
        .unwrap();
    source
        .upsert_generic_versioned(
            "device_settings",
            "dev-existing",
            &serde_json::json!({"device_id": "dev-existing", "note": "定值"}),
            "admin",
        )
        .await
        .unwrap();
    let copied = persistence::copy_parameter_tables(&source, &target, &["device_settings".into()], "admin")
        .await
        .unwrap();
    assert_eq!(copied["copied"], 1);
    for index in 0..300 {
        let key = format!("extra-{index}");
        source
            .upsert_generic_versioned(
                "device_communications",
                &key,
                &serde_json::json!({"device_id": key}),
                "admin",
            )
            .await
            .unwrap();
    }
    let before = target.list_generic("device_communications", 0, 10).await.unwrap().total;
    let source = source.clone();
    let target_for_copy = target.clone();
    let job = tokio::spawn(async move {
        persistence::copy_parameter_tables(&source, &target_for_copy, &["device_communications".into()], "admin").await
    });
    tokio::task::yield_now().await;
    job.abort();
    let _ = job.await;
    assert_eq!(target.list_generic("device_communications", 0, 10).await.unwrap().total, before);
}

fn swap_user(init_url: &str, user: &str, password: &str) -> String {
    let rest = init_url.split_once("://").unwrap().1;
    let after_at = rest.rsplit_once('@').unwrap().1;
    format!("mysql://{user}:{password}@{after_at}")
}
