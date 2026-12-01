//! 事件发布点回归：契约 `final_events_guaranteed`（openapi-v2.yaml:2288）要求
//! `review.changed` / `job.changed` / `wave.failed` 必须进入 events 流，且同实体 revision 单调递增。
//! 这里直接对持久层断言，避免依赖 SSE 分帧细节（SSE 帧由 `events_sse.rs` 覆盖）。

use domain::FaultRecord;
use persistence::Store;

async fn store() -> Store {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.into_path().join("publishers.sqlite");
    Store::connect(&path).await.unwrap()
}

fn fault_record(id: &str) -> FaultRecord {
    FaultRecord {
        record_id: id.into(),
        occurred_at: "2026-10-19T03:00:00+00:00".into(),
        line: "线路-1".into(),
        line_id: Some("L1".into()),
        fault_type: "两相短路".into(),
        distance_km: Some(1.2),
        distance_a_km: Some(1.2),
        distance_b_km: None,
        confidence: Some(0.9),
        status: "pending".into(),
        wave_file_ids: serde_json::json!([]),
        review_note: String::new(),
        review_revision: 0,
    }
}

#[tokio::test]
async fn review_publishes_review_changed_with_business_revision() {
    let store = store().await;
    let password = uuid::Uuid::new_v4().to_string();
    store.bootstrap_admin("admin", &password).await.unwrap();
    let principal = store
        .authenticate("admin", &password)
        .await
        .unwrap()
        .unwrap();
    store.insert_fault(&fault_record("f-1")).await.unwrap();

    store
        .review_fault("f-1", "confirmed", "已核对", Some(0), &principal, "admin")
        .await
        .unwrap();

    let events = store.list_events_after(None).await.unwrap();
    let published = events
        .iter()
        .find(|event| event["type"] == "review.changed")
        .expect("复核后必须发布 review.changed");
    assert_eq!(published["entity_id"], "f-1");
    assert_eq!(published["revision"], 1);
    assert_eq!(published["payload"]["status"], "confirmed");
    assert_eq!(published["payload"]["review_revision"], 1);
}

#[tokio::test]
async fn job_create_and_finish_publish_monotonic_revisions() {
    let store = store().await;
    let job_id = store
        .create_job("migration", &serde_json::json!({"kind":"x"}), None, None, "queued")
        .await
        .unwrap();
    store
        .finish_maintenance_job(&job_id, "succeeded", &serde_json::json!({"ok":true}))
        .await
        .unwrap();

    let events = store.list_events_after(None).await.unwrap();
    let job_events = events
        .iter()
        .filter(|event| event["type"] == "job.changed" && event["entity_id"] == job_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(job_events.len(), 2, "创建与完成各发布一次 job.changed");
    // list_events_after(None) 按 id 倒序返回，因此第二条事件在前。
    assert_eq!(job_events[0]["revision"], 2);
    assert_eq!(job_events[0]["payload"]["status"], "succeeded");
    assert_eq!(job_events[1]["revision"], 1);
    assert_eq!(job_events[1]["payload"]["status"], "queued");
}

#[tokio::test]
async fn publish_entity_event_keeps_revision_increasing() {
    let store = store().await;
    let first = store
        .publish_entity_event("wave.failed", "wave-x", &serde_json::json!({"wave_id":"wave-x"}))
        .await
        .unwrap();
    let second = store
        .publish_entity_event("wave.failed", "wave-x", &serde_json::json!({"wave_id":"wave-x"}))
        .await
        .unwrap();
    assert_eq!((first, second), (1, 2));
}
