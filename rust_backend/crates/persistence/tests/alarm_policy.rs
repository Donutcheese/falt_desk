//! 告警分级参数（docx 段 62：阈值 / 延时 / 屏蔽）的准入行为。
//!
//! 关键口径：策略是「给分类加约束」，没配策略的分类照旧直接入库；
//! 判定顺序是等级覆盖 → 阈值 → 屏蔽窗口 → 延时确认 → 落库。

use persistence::{AlarmInput, AlarmPolicyInput, AlarmQuery, Store};

fn input(category: &str, level: &str, title: &str) -> AlarmInput {
    AlarmInput {
        occurred_at: chrono::Utc::now().to_rfc3339(),
        level: level.to_string(),
        category: category.to_string(),
        title: title.to_string(),
        content: "测试告警".to_string(),
        line_id: Some("line-1".to_string()),
        line_name: Some("220kV 甲线".to_string()),
        device_id: None,
        source: "test".to_string(),
        dedup_key: None,
    }
}

fn policy(category: &str, level: Option<&str>) -> AlarmPolicyInput {
    AlarmPolicyInput {
        category: category.to_string(),
        level: level.map(str::to_string),
        threshold_value: None,
        delay_seconds: 0,
        silence_seconds: 0,
        enabled: true,
        note: String::new(),
        updated_by: "tester".to_string(),
    }
}

fn query(category: &str) -> AlarmQuery {
    AlarmQuery {
        level: None,
        status: None,
        category: Some(category.to_string()),
        line_id: None,
        device_id: None,
        start_at: None,
        end_at: None,
        active_only: false,
        hide_silenced: false,
        ascending: true,
        offset: 0,
        limit: 100,
    }
}

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::connect(&dir.path().join("policy.sqlite"))
        .await
        .unwrap();
    (dir, store)
}

#[tokio::test]
async fn policy_upsert_list_and_delete_roundtrip() {
    let (_dir, store) = store().await;
    let mut first = policy("线路短路", None);
    first.threshold_value = Some(1200.0);
    first.delay_seconds = 30;
    first.silence_seconds = 300;
    first.note = "现场口径".to_string();
    let saved = store.upsert_alarm_policy(&first).await.unwrap();
    assert_eq!(saved.revision, 1);
    assert_eq!(saved.threshold_value, Some(1200.0));

    let listed = store.list_alarm_policies().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].category, "线路短路");

    // 同分类再次写入是更新而不是新增，版本号递增。
    let mut second = first.clone();
    second.delay_seconds = 60;
    let saved = store.upsert_alarm_policy(&second).await.unwrap();
    assert_eq!(saved.revision, 2);
    assert_eq!(saved.delay_seconds, 60);
    assert_eq!(store.list_alarm_policies().await.unwrap().len(), 1);

    assert!(store.delete_alarm_policy("线路短路").await.unwrap());
    assert!(store.list_alarm_policies().await.unwrap().is_empty());
    assert!(!store.delete_alarm_policy("线路短路").await.unwrap());
}

#[tokio::test]
async fn threshold_skips_low_metric_and_keeps_high_one() {
    let (_dir, store) = store().await;
    let mut rule = policy("电流波动", None);
    rule.threshold_value = Some(100.0);
    store.upsert_alarm_policy(&rule).await.unwrap();

    let skipped = store
        .admit_alarm_record(&input("电流波动", "warning", "电流波动超限"), Some(52.0))
        .await
        .unwrap();
    assert_eq!(skipped.outcome, "skipped");
    assert_eq!(skipped.code.as_deref(), Some("below_threshold"));
    assert!(skipped.id.is_none());
    assert_eq!(skipped.revision, 0);
    assert_eq!(store.list_alarm_records(&query("电流波动")).await.unwrap().total, 0);

    let created = store
        .admit_alarm_record(&input("电流波动", "warning", "电流波动超限"), Some(154.0))
        .await
        .unwrap();
    assert_eq!(created.outcome, "created");
    assert!(created.policy_applied);
    assert!(created.id.is_some());
    assert_eq!(store.list_alarm_records(&query("电流波动")).await.unwrap().total, 1);
}

#[tokio::test]
async fn level_override_applies_and_disabled_policy_is_ignored() {
    let (_dir, store) = store().await;
    store
        .upsert_alarm_policy(&policy("终端离线", Some("info")))
        .await
        .unwrap();
    let admission = store
        .admit_alarm_record(&input("终端离线", "critical", "装置掉线"), None)
        .await
        .unwrap();
    assert_eq!(admission.level, "info");
    assert_eq!(admission.requested_level, "critical");
    assert!(admission.level_overridden);
    let stored = store
        .get_alarm_record(admission.id.unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.level, "info");

    // 停用的策略等同没配：按上报内容原样入库。
    let mut disabled = policy("设备温度异常", Some("info"));
    disabled.enabled = false;
    store.upsert_alarm_policy(&disabled).await.unwrap();
    let admission = store
        .admit_alarm_record(&input("设备温度异常", "warning", "温度偏高"), None)
        .await
        .unwrap();
    assert_eq!(admission.outcome, "created");
    assert!(!admission.policy_applied);
    assert_eq!(admission.level, "warning");
}

#[tokio::test]
async fn silence_window_merges_repeated_open_alarm() {
    let (_dir, store) = store().await;
    let mut rule = policy("线路接地", None);
    rule.silence_seconds = 600;
    store.upsert_alarm_policy(&rule).await.unwrap();

    let first = store
        .admit_alarm_record(&input("线路接地", "critical", "线路接地"), None)
        .await
        .unwrap();
    assert_eq!(first.outcome, "created");
    let first_id = first.id.unwrap();

    let merged = store
        .admit_alarm_record(&input("线路接地", "critical", "线路接地"), None)
        .await
        .unwrap();
    assert_eq!(merged.outcome, "silenced");
    assert_eq!(merged.code.as_deref(), Some("silence_window"));
    assert_eq!(merged.id, Some(first_id));
    assert!(merged.deduplicated);
    assert_eq!(merged.revision, first.revision + 1);
    // 屏蔽窗口内不新增记录，只刷新最近发生时间。
    assert_eq!(store.list_alarm_records(&query("线路接地")).await.unwrap().total, 1);
}

#[tokio::test]
async fn delay_requires_sustained_report_before_creating_alarm() {
    let (_dir, store) = store().await;
    let mut rule = policy("数据异常", None);
    rule.delay_seconds = 1;
    store.upsert_alarm_policy(&rule).await.unwrap();

    // 第一次上报只进待确认队列。
    let pending = store
        .admit_alarm_record(&input("数据异常", "warning", "数据校验异常"), None)
        .await
        .unwrap();
    assert_eq!(pending.outcome, "delayed");
    assert_eq!(pending.code.as_deref(), Some("delay_pending"));
    assert_eq!(pending.fires_in_seconds, Some(1));
    assert!(pending.id.is_none());
    assert_eq!(store.list_alarm_records(&query("数据异常")).await.unwrap().total, 0);

    // 还没到确认窗口，继续等。
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let pending = store
        .admit_alarm_record(&input("数据异常", "warning", "数据校验异常"), None)
        .await
        .unwrap();
    assert_eq!(pending.outcome, "delayed");
    assert!(pending.fires_in_seconds.unwrap() <= 1);

    // 持续到窗口结束才真正落库，并回填实际持续时长。
    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
    let confirmed = store
        .admit_alarm_record(&input("数据异常", "warning", "数据校验异常"), None)
        .await
        .unwrap();
    assert_eq!(confirmed.outcome, "created");
    assert!(confirmed.confirmed_after_seconds.unwrap() >= 1);
    assert!(confirmed.id.is_some());
    assert_eq!(store.list_alarm_records(&query("数据异常")).await.unwrap().total, 1);

    // 待确认队列已清空，同一来源再次上报重新走延时。
    let again = store
        .admit_alarm_record(&input("数据异常", "warning", "数据校验异常"), None)
        .await
        .unwrap();
    assert_eq!(again.outcome, "delayed");
}

/// 老库升级：`alarm_records` 没有 `source_key` 列与索引时，重连（跑迁移）必须自动补列并回填。
///
/// 这条用例专门盯轮 42 上线踩过的坑：索引若写在建表脚本里，老库会在脚本阶段就报
/// `Key column 'source_key' doesn't exist in table`，init-schema 直接失败。
#[tokio::test]
async fn old_database_gains_source_key_column_and_index() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("platform.db");
    let store = Store::connect(&path).await.unwrap();

    // 模拟升级前结构：先有表、无来源键列与索引。
    store
        .execute_raw("DROP INDEX IF EXISTS idx_alarm_category_source")
        .await
        .unwrap();
    store
        .execute_raw("ALTER TABLE alarm_records DROP COLUMN source_key")
        .await
        .unwrap();
    drop(store);

    // 重连即跑迁移：必须补列、回填历史行并补索引，而不是在建表脚本阶段炸掉。
    let store = Store::connect(&path).await.unwrap();

    let policy = AlarmPolicyInput {
        category: "线路短路".to_string(),
        level: None,
        threshold_value: None,
        delay_seconds: 0,
        silence_seconds: 600,
        enabled: true,
        note: String::new(),
        updated_by: "admin".to_string(),
    };
    store.upsert_alarm_policy(&policy).await.unwrap();

    let first = store
        .admit_alarm_record(&input("线路短路", "critical", "A 相短路"), None)
        .await
        .unwrap();
    assert_eq!(first.outcome, "created");
    // 同一标题再上报：靠 title 来源键命中屏蔽窗口合并成一条，证明列与索引可用。
    let second = store
        .admit_alarm_record(&input("线路短路", "critical", "A 相短路"), None)
        .await
        .unwrap();
    assert_eq!(second.outcome, "silenced");
    assert_eq!(second.id, first.id);
    assert_eq!(
        store
            .list_alarm_records(&query("线路短路"))
            .await
            .unwrap()
            .total,
        1
    );
}
