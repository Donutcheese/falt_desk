//! docx 段 39：装置工况（线路电流、电池、机箱温度、电源）写实时库的落库与读取。
//!
//! 实时库语义是「每台装置一行、保留最新一次上报」，所以这里断言的是 upsert 覆盖、
//! 同批同装置取最后一条、以及兼容视图 5.2.4 能把电流取出来。

use persistence::docx_views::table_by_key;
use persistence::{Store, WorkingStatusUpsert};

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("working-status.sqlite");
    let store = Store::connect(&path).await.unwrap();
    (dir, store)
}

fn row(device_id: &str, clock: &str, current_a: i64, battery_mv: i64) -> WorkingStatusUpsert {
    WorkingStatusUpsert {
        device_id: device_id.into(),
        clock_text: clock.into(),
        power_source: 1,
        battery_mv,
        temperature_c: 275,
        current_a,
        record_count: 1,
    }
}

#[tokio::test]
async fn upsert_keeps_only_the_latest_report_per_device() {
    let (_dir, store) = store().await;
    store
        .upsert_device_working_status(&[row("DEV-1", "2026-10-19 11:00:00.000", 41, 12_300)])
        .await
        .unwrap();
    // 同批里同一台装置出现两次：按上报顺序取最后一条。
    store
        .upsert_device_working_status(&[
            row("DEV-1", "2026-10-19 11:05:00.000", 40, 12_200),
            row("DEV-1", "2026-10-19 11:10:00.000", 39, 12_100),
        ])
        .await
        .unwrap();

    let rows = store.list_device_working_status(50).await.unwrap();
    assert_eq!(rows.len(), 1, "实时库每台装置只留一行");
    assert_eq!(rows[0]["device_id"], "DEV-1");
    assert_eq!(rows[0]["clock"], "2026-10-19 11:10:00.000");
    assert_eq!(rows[0]["current_a"], 39);
    assert_eq!(rows[0]["battery_mv"], 12_100);
    assert_eq!(rows[0]["power_source"], 1);
    assert_eq!(rows[0]["temperature_c"], 275);
}

#[tokio::test]
async fn single_device_lookup_reports_absence_instead_of_defaults() {
    let (_dir, store) = store().await;
    assert!(store
        .device_working_status("UNKNOWN")
        .await
        .unwrap()
        .is_none());

    store
        .upsert_device_working_status(&[row("DEV-2", "2026-10-19 11:00:00.000", 52, 13_000)])
        .await
        .unwrap();
    let found = store.device_working_status("DEV-2").await.unwrap().unwrap();
    assert_eq!(found["current_a"], 52);
    assert_eq!(found["battery_mv"], 13_000);
}

/// docx 5.2.4 的「装置工频电流值」不再是空列：工况上报进来后视图就能取到值。
#[tokio::test]
async fn device_status_view_reads_current_from_the_realtime_store() {
    let (_dir, store) = store().await;
    store
        .upsert_device_working_status(&[row("DEV-1", "2026-10-19 11:00:00.000", 41, 12_300)])
        .await
        .unwrap();

    let table = table_by_key("device_statuses").unwrap();
    let rows = store.docx_view_rows(table, 10).await.unwrap();
    assert_eq!(rows.len(), 1, "只上报过工况的装置也要出现在 5.2.4 里");
    assert_eq!(rows[0]["装置ID"], "DEV-1");
    // 电流是小数类型的量测，取值按 REAL 呈现（41.0 A），不做字符串去尾（口径统一）。
    assert_eq!(rows[0]["装置工频电流值"], "41.0");
    // 隐患电流仍无数据源：保持 NULL，不拿工频电流顶替。
    assert_eq!(rows[0]["装置隐患电流值"], serde_json::Value::Null);
}

/// MariaDB 方言的建表 DDL 必须显式声明 utf8mb4_unicode_ci：
/// 继承服务器默认排序规则会让 docx 视图里 `UNION device_id` 报 1271 排序规则冲突（轮 47 线上踩过）。
#[test]
fn mariadb_schema_pins_collation_for_the_realtime_table() {
    let schema = include_str!("../src/schema_mariadb.sql");
    let start = schema.find("CREATE TABLE IF NOT EXISTS device_working_status").expect("缺少建表语句");
    let tail = &schema[start..];
    let end = tail.find(';').expect("建表语句没有结束分号");
    let ddl = &tail[..end];
    assert!(
        ddl.contains("COLLATE=utf8mb4_unicode_ci"),
        "device_working_status 必须与其它表同排序规则：{ddl}"
    );
}

/// 兼容视图的装置并集必须包含实时库表，否则工况只上台账不出现在 5.2.4。
#[test]
fn docx_device_list_unions_the_realtime_table() {
    let maria = persistence::docx_views::ddl(true).join("\n");
    let sqlite = persistence::docx_views::ddl(false).join("\n");
    for ddl in [maria, sqlite] {
        assert!(
            ddl.contains("UNION") && ddl.contains("device_working_status"),
            "装置并集缺少 device_working_status；docx 5.2.4 会漏装置"
        );
        assert!(
            ddl.contains("LEFT JOIN device_working_status"),
            "5.2.4 视图没有 join 实时库，电流列取不到值"
        );
    }
}
