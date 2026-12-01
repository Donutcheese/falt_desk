//! docx 段 117–225 的只读兼容视图：在真实 SQLite 库上跑一遍，确认建视图、投影值、预留槽位都对。
//!
//! 这些视图是给甲方按 docx 表名/列名验收用的，所以断言直接盯 view 名和 docx 列名，
//! 而不是底层物理表。

use domain::WaveMetadata;
use persistence::docx_views::{table_by_key, DOCX_TABLES};
use persistence::Store;
use serde_json::{json, Value};

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("docx-views.sqlite");
    let store = Store::connect(&path).await.unwrap();
    (dir, store)
}

fn wave(wave_id: &str, packet_type: u8, wave_kind: &str) -> WaveMetadata {
    WaveMetadata {
        wave_id: wave_id.into(),
        device_id: "DEV-1".into(),
        packet_type,
        wave_kind: wave_kind.into(),
        profile: "flutter_ceju_current_v1".into(),
        encoding: "by_packet_type".into(),
        channel_count: 3,
        sample_count: 4,
        sample_rate_hz: Some(1_000_000.0),
        sample_rate_source: "device".into(),
        ratio_u32: Some(1000),
        gps_valid: true,
        clock_text: Some("2026-10-19 12:00:00".into()),
        integrity: "ok".into(),
        pack_status: None,
        raw_digest: "digest".into(),
        received_at: "2026-10-19T12:00:00+08:00".into(),
    }
}

/// `device_communications` 在平台里是 `generic_records` 的 JSON body，兼容视图要把它摊成 docx 的列。
#[tokio::test]
async fn parameter_views_project_json_fields_and_reserved_slots() {
    let (_dir, store) = store().await;
    store
        .upsert_generic(
            "device_communications",
            "1",
            &json!({
                "device_numeric_id": "1",
                "line_id": "LINE-001",
                "line_name": "宁东一线",
                "communication_method": "光纤",
                "protocol": "IEC 60870-5-104",
                "connection_method": "常连接",
                "heartbeat_interval_s": "30",
                "voltage_level_kv": "330",
                "rated_current_a": "1200",
                "reserved_01": "备用一",
            }),
        )
        .await
        .unwrap();

    let table = table_by_key("device_communications").expect("装置通信参数表");
    let rows = store.docx_view_rows(table, 10).await.unwrap();
    assert_eq!(rows.len(), 1, "一条参数记录应当对应一行兼容视图");
    let row = &rows[0];
    assert_eq!(row["装置ID"], "1");
    assert_eq!(row["线路名称"], "宁东一线");
    assert_eq!(row["装置通讯方式"], "光纤");
    assert_eq!(row["线路电压等级"], "330");
    // docx 写「预留接口8-10个」：V1 参数表正好有 reserved_01~10，这里要能读出来。
    assert_eq!(row["预留接口1"], "备用一");
    // 没有赋值过的预留槽位就是 NULL，不凭空编值。
    assert_eq!(row["预留接口2"], Value::Null);

    // docx 要求有、平台确实不采集的列必须是 NULL，而不是填一个「0」糊过去。
    assert_eq!(row["装置通讯延时"], Value::Null);
}

/// 波形三张文件列表：列名按 docx，值来自 `waves`，按 packet_type 分流；预留槽位给列不给值。
#[tokio::test]
async fn wave_views_filter_by_packet_type_and_leave_reserved_slots_empty() {
    let (_dir, store) = store().await;
    for (packet_type, wave_id, wave_kind) in [
        (0x01_u8, "W-TRAVEL", "traveling_wave_current"),
        (0x03, "W-POWER", "power_frequency_current"),
        (0x09, "W-HAZARD", "hazard_current"),
    ] {
        store
            .register_wave(&wave(wave_id, packet_type, wave_kind), &[1, 2, 3, 4], wave_id)
            .await
            .unwrap();
    }

    let traveling = table_by_key("traveling_wave_files").expect("行波文件列表");
    let rows = store.docx_view_rows(traveling, 10).await.unwrap();
    assert_eq!(rows.len(), 1, "行波文件列表只应出现 packet_type=0x01 的波形");
    assert_eq!(rows[0]["文件名称"], "W-TRAVEL");
    assert_eq!(rows[0]["文件归属装置"], "DEV-1");
    assert_eq!(rows[0]["预留接口1"], Value::Null, "waves 没有预留槽位，给 NULL");
    assert_eq!(rows[0]["文件归属干线"], Value::Null, "waves 不记干线");

    let power = table_by_key("power_frequency_files").expect("工频文件列表");
    let rows = store.docx_view_rows(power, 10).await.unwrap();
    assert_eq!(rows.len(), 1, "工频文件列表只应出现 packet_type=0x03 的波形");
    assert_eq!(rows[0]["文件名称"], "W-POWER");

    let hazard = table_by_key("hazard_current_files").expect("隐患电流文件列表");
    let rows = store.docx_view_rows(hazard, 10).await.unwrap();
    assert_eq!(rows.len(), 1, "隐患电流列表只应出现 packet_type=0x09 的波形");
    assert_eq!(rows[0]["文件名称"], "W-HAZARD");
}

/// 审计日志：docx 列名 + 「日志类型」按 outcome 归类，且视图必须拒绝写入。
#[tokio::test]
async fn audit_view_maps_outcome_to_docx_log_type_and_is_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("docx-views.sqlite");
    let store = Store::connect(&path).await.unwrap();
    store
        .append_audit("admin", "管理员", "wave.import", "wave", "W-1", "success", "导入波形")
        .await
        .unwrap();
    store
        .append_audit("admin", "管理员", "wave.import", "wave", "W-2", "denied", "越权导入")
        .await
        .unwrap();

    let table = table_by_key("audit_log").expect("审计日志表");
    let rows = store.docx_view_rows(table, 10).await.unwrap();
    assert_eq!(rows.len(), 2);
    let types: Vec<&str> = rows
        .iter()
        .map(|row| row["日志类型"].as_str().unwrap_or(""))
        .collect();
    assert!(types.contains(&"操作"), "success 应归为「操作」：{types:?}");
    assert!(types.contains(&"异常"), "非 success 应归为「异常」：{types:?}");
    assert!(rows
        .iter()
        .any(|row| row["操作人"] == "管理员" && row["操作内容"] == "wave.import"));

    // 视图只读：往视图里写要报错，这样甲方不会误以为是可写表。
    sqlx::any::install_default_drivers();
    let encoded: String = path
        .to_string_lossy()
        .as_bytes()
        .iter()
        .map(|byte| format!("%{byte:02X}"))
        .collect();
    let pool = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&format!("sqlite://{encoded}?mode=rwc"))
        .await
        .unwrap();
    let err = sqlx::query("INSERT INTO tb_audit_log(\"日志ID\", \"操作人\") VALUES (?, ?)")
        .bind(1_i64)
        .bind("写不进去")
        .execute(&pool)
        .await;
    assert!(err.is_err(), "兼容视图必须拒绝写入：{err:?}");
    pool.close().await;
}

/// 目录接口给出 12 张表、每张视图的行数和列清单；没有数据的表行数是 0 而不是缺项。
#[tokio::test]
async fn catalog_lists_every_docx_table_with_row_counts() {
    let (_dir, store) = store().await;
    store
        .append_audit("admin", "管理员", "test.catalog", "test", "1", "success", "一条")
        .await
        .unwrap();

    let catalog = store.docx_view_catalog().await.unwrap();
    let tables = catalog["tables"].as_array().expect("tables 数组");
    assert_eq!(tables.len(), DOCX_TABLES.len());
    assert_eq!(catalog["total"], DOCX_TABLES.len());

    for entry in tables {
        assert!(
            entry["view"].as_str().unwrap_or("").starts_with("tb_"),
            "视图名要以 tb_ 开头：{entry}"
        );
        assert!(!entry["columns"].as_array().unwrap().is_empty());
        assert!(
            !entry["caliber"].as_str().unwrap_or("").is_empty(),
            "每张表都要写清口径：{entry}"
        );
    }
    assert_eq!(catalog["row_counts"]["audit_log"], 1);
    assert_eq!(catalog["row_counts"]["trunks"], 0);
}
