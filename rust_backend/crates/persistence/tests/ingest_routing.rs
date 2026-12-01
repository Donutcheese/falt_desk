//! 设备绑定与采集路由：冲突绑定、未绑定待处理、改绑不拆旧批次、重试不改地区。

use persistence::device_database_bindings::bind_device;
use persistence::ingest_routing::{self, AdmitRequest};
use persistence::Store;

async fn ready_region(store: &Store, code: &str, name: &str) -> String {
    let database_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    store
        .execute_raw(&format!(
            "INSERT INTO regional_databases(database_id, code, name, server_profile_id, database_name, state, config_revision, is_default, origin, failure_code, failure_message, schema_revision, request_hash, idempotency_key, active_task_id, created_at, updated_at) VALUES ('{database_id}', '{code}', '{name}', 'server', '{name}', 'ready', 1, 0, 'provisioned', NULL, NULL, NULL, NULL, NULL, NULL, '{now}', '{now}')"
        ))
        .await
        .unwrap();
    database_id
}

fn payload(device: &str, key: &str) -> String {
    format!(r#"{{"device_id":"{device}","idempotency_key":"{key}","samples":[1]}}"#)
}

#[tokio::test]
async fn runtime_switch_moves_new_batches_but_preserves_received_routes() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::connect(&dir.path().join("switch.sqlite")).await.unwrap();
    let a = ready_region(&store,"switch-a","switch-a").await;
    let b = ready_region(&store,"switch-b","switch-b").await;
    bind_device(&store,"switch-device",&a).await.unwrap();
    let admit = |key: &'static str, session: &'static str| AdmitRequest { device_identity:"switch-device",ingress_session:session,payload_identity:key,payload_json:"{}" };
    let old = ingest_routing::admit(&store,admit("old","batch-1")).await.unwrap();
    assert_eq!(old.database_id.as_deref(),Some(a.as_str()));
    let selected = persistence::runtime_database::activate(&store,&b,0,1,"admin").await.unwrap();
    assert_eq!(selected["generation"],1);
    let new = ingest_routing::admit(&store,admit("new","")).await.unwrap();
    assert_eq!(new.database_id.as_deref(),Some(b.as_str()));
    let retry = ingest_routing::admit(&store,admit("old","batch-1")).await.unwrap();
    assert_eq!(retry.database_id,old.database_id);
    let segment = ingest_routing::admit(&store,admit("next-segment","batch-1")).await.unwrap();
    assert_eq!(segment.database_id,old.database_id);
    assert!(persistence::runtime_database::activate(&store,&a,0,1,"admin").await.is_err());
    assert!(persistence::runtime_database::activate(&store,"missing",1,1,"admin").await.is_err());
    let reconnect = Store::connect(&dir.path().join("switch.sqlite")).await.unwrap();
    assert_eq!(persistence::runtime_database::selected(&reconnect).await.unwrap().unwrap()["database_id"],b);
}

#[tokio::test]
async fn binding_retry_and_rebind_keep_the_original_batch() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::connect(&dir.path().join("routes.sqlite")).await.unwrap();
    let region_a = ready_region(&store, "aa", "region-a").await;
    let region_b = ready_region(&store, "bb", "region-b").await;
    let unbound = ingest_routing::admit(
        &store,
        AdmitRequest {
            device_identity: "dev-1",
            ingress_session: "",
            payload_identity: "wave-unbound",
            payload_json: &payload("dev-1", "wave-unbound"),
        },
    )
    .await
    .unwrap();
    assert_eq!(unbound.pending_reason.as_deref(), Some("unbound_device"));
    assert!(unbound.database_id.is_none());

    let first = bind_device(&store, "dev-1", &region_a).await.unwrap();
    assert_eq!(first.binding_version, 1);
    let conflict = bind_device(&store, "dev-1", &region_a).await.unwrap();
    assert_eq!(conflict.binding_id, first.binding_id);

    let opened = ingest_routing::reopen_assignment(&store, &unbound.route_id).await.unwrap();
    assert_eq!(opened.database_id.as_deref(), Some(region_a.as_str()));
    assert!(opened.pending_reason.is_none());

    let batch = ingest_routing::admit(
        &store,
        AdmitRequest {
            device_identity: "dev-1",
            ingress_session: "session-1",
            payload_identity: "wave-old",
            payload_json: &payload("dev-1", "wave-old"),
        },
    )
    .await
    .unwrap();
    assert_eq!(batch.database_id.as_deref(), Some(region_a.as_str()));
    bind_device(&store, "dev-1", &region_b).await.unwrap();
    let same_batch = ingest_routing::admit(
        &store,
        AdmitRequest {
            device_identity: "dev-1",
            ingress_session: "session-1",
            payload_identity: "wave-old-part",
            payload_json: &payload("dev-1", "wave-old-part"),
        },
    )
    .await
    .unwrap();
    assert_eq!(same_batch.database_id.as_deref(), Some(region_a.as_str()));
    let replay = ingest_routing::admit(
        &store,
        AdmitRequest {
            device_identity: "dev-1",
            ingress_session: "session-1",
            payload_identity: "wave-old",
            payload_json: &payload("dev-1", "wave-old"),
        },
    )
    .await
    .unwrap();
    assert_eq!(replay.route_id, batch.route_id);
    assert_eq!(replay.database_id.as_deref(), Some(region_a.as_str()));
    let fresh = ingest_routing::admit(
        &store,
        AdmitRequest {
            device_identity: "dev-1",
            ingress_session: "session-2",
            payload_identity: "wave-new",
            payload_json: &payload("dev-1", "wave-new"),
        },
    )
    .await
    .unwrap();
    assert_eq!(fresh.database_id.as_deref(), Some(region_b.as_str()));
    ingest_routing::mark_pending_retry(&store, &fresh.route_id, "目标库不可达").await.unwrap();
    let retry = ingest_routing::admit(
        &store,
        AdmitRequest {
            device_identity: "dev-1",
            ingress_session: "",
            payload_identity: "wave-new",
            payload_json: &payload("dev-1", "wave-new"),
        },
    )
    .await
    .unwrap();
    assert_eq!(retry.database_id.as_deref(), Some(region_b.as_str()));
    let open = ingest_routing::open_routes(&store).await.unwrap();
    assert!(open.iter().any(|item| item.route_id == fresh.route_id));
}

async fn insert_region(store: &Store, code: &str, state: &str, default_region: bool) -> String {
    let database_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let default_flag = i64::from(default_region);
    store
        .execute_raw(&format!(
            "INSERT INTO regional_databases(database_id, code, name, server_profile_id, database_name, state, config_revision, is_default, origin, failure_code, failure_message, schema_revision, request_hash, idempotency_key, active_task_id, created_at, updated_at) VALUES ('{database_id}', '{code}', '{code}', 'server', '{code}', '{state}', 1, {default_flag}, 'provisioned', NULL, NULL, NULL, NULL, NULL, NULL, '{now}', '{now}')"
        ))
        .await
        .unwrap();
    database_id
}

#[tokio::test]
async fn unbound_does_not_guess_and_offline_binding_keeps_its_target() {
    let dir = tempfile::tempdir().unwrap();
    let empty = Store::connect(&dir.path().join("empty.sqlite")).await.unwrap();
    let legacy = ingest_routing::admit(
        &empty,
        AdmitRequest {
            device_identity: "dev-old",
            ingress_session: "",
            payload_identity: "wave-legacy",
            payload_json: &payload("dev-old", "wave-legacy"),
        },
    )
    .await
    .unwrap();
    assert!(legacy.legacy_management);
    assert!(legacy.database_id.is_none());
    assert!(legacy.pending_reason.is_none());

    let store = Store::connect(&dir.path().join("regions.sqlite")).await.unwrap();
    let disabled_default = insert_region(&store, "def", "disabled", true).await;
    let ready_other = insert_region(&store, "other", "ready", false).await;
    let guessed = ingest_routing::admit(
        &store,
        AdmitRequest {
            device_identity: "dev-free",
            ingress_session: "",
            payload_identity: "wave-guess",
            payload_json: &payload("dev-free", "wave-guess"),
        },
    )
    .await
    .unwrap();
    assert_eq!(guessed.pending_reason.as_deref(), Some("unbound_device"));
    assert!(guessed.database_id.is_none());
    assert!(!guessed.legacy_management);
    assert_ne!(guessed.database_id.as_deref(), Some(ready_other.as_str()));

    store
        .execute_raw("UPDATE regional_databases SET state = 'disabled'")
        .await
        .unwrap();
    let none_ready = ingest_routing::admit(
        &store,
        AdmitRequest {
            device_identity: "dev-none",
            ingress_session: "",
            payload_identity: "wave-none",
            payload_json: &payload("dev-none", "wave-none"),
        },
    )
    .await
    .unwrap();
    assert_eq!(none_ready.pending_reason.as_deref(), Some("unbound_device"));
    assert!(!none_ready.legacy_management);
    let _ = disabled_default;

    let only = Store::connect(&dir.path().join("only-default.sqlite")).await.unwrap();
    let default_id = insert_region(&only, "solo", "ready", true).await;
    let compat = ingest_routing::admit(
        &only,
        AdmitRequest {
            device_identity: "dev-solo",
            ingress_session: "",
            payload_identity: "wave-solo",
            payload_json: &payload("dev-solo", "wave-solo"),
        },
    )
    .await
    .unwrap();
    assert_eq!(compat.database_id.as_deref(), Some(default_id.as_str()));
    assert!(compat.pending_reason.is_none());

    let routed = Store::connect(&dir.path().join("offline.sqlite")).await.unwrap();
    let region_a = insert_region(&routed, "aa", "ready", false).await;
    let region_b = insert_region(&routed, "bb", "ready", false).await;
    bind_device(&routed, "dev-a", &region_a).await.unwrap();
    routed
        .execute_raw(&format!("UPDATE regional_databases SET state = 'failed' WHERE database_id = '{region_a}'"))
        .await
        .unwrap();
    let offline = ingest_routing::admit(
        &routed,
        AdmitRequest {
            device_identity: "dev-a",
            ingress_session: "batch-offline",
            payload_identity: "wave-offline",
            payload_json: &payload("dev-a", "wave-offline"),
        },
    )
    .await
    .unwrap();
    assert_eq!(offline.database_id.as_deref(), Some(region_a.as_str()));
    assert!(offline.pending_reason.is_none());
    let listed = ingest_routing::list_routes(&routed, Some("pending_retry")).await.unwrap();
    assert!(listed.iter().any(|item| item["route_id"] == offline.route_id && item["database_id"] == region_a));
    bind_device(&routed, "dev-a", &region_b).await.unwrap();
    let reopened = ingest_routing::reopen_assignment(&routed, &offline.route_id).await.unwrap();
    assert_eq!(reopened.database_id.as_deref(), Some(region_a.as_str()));
    let again = ingest_routing::admit(
        &routed,
        AdmitRequest {
            device_identity: "dev-a",
            ingress_session: "",
            payload_identity: "wave-offline",
            payload_json: &payload("dev-a", "wave-offline"),
        },
    )
    .await
    .unwrap();
    assert_eq!(again.route_id, offline.route_id);
    assert_eq!(again.database_id.as_deref(), Some(region_a.as_str()));
    let shifted = ingest_routing::admit(
        &routed,
        AdmitRequest {
            device_identity: "dev-a",
            ingress_session: "batch-offline",
            payload_identity: "wave-offline-part",
            payload_json: &payload("dev-a", "wave-offline-part"),
        },
    )
    .await
    .unwrap();
    assert_eq!(shifted.database_id.as_deref(), Some(region_a.as_str()));
}
