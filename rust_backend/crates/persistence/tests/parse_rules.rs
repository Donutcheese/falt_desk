//! docx 段 79：自定义报文解析规则的落库与读取。
//!
//! 规则是配置类数据：同名覆盖、可删除、按优先级排序；抽取留档要连原始帧 HEX 一起存，
//! 现场才能逐字节复核「这个值是从哪几个字节算出来的」。

use domain::parse_rules::{ByteOrder, FieldKind, FieldSpec, ParseRule, RuleMatch};
use persistence::{ParseHit, Store};

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("parse-rules.sqlite");
    let store = Store::connect(&path).await.unwrap();
    (dir, store)
}

fn rule(name: &str, priority: i32) -> ParseRule {
    ParseRule {
        name: name.to_string(),
        enabled: true,
        priority,
        description: Some(format!("{name} 的说明")),
        match_conditions: RuleMatch {
            frame_type: Some(0x68),
            packet_type: None,
            header_hex: None,
            min_len: Some(8),
        },
        fields: vec![FieldSpec {
            name: "故障距离".to_string(),
            offset: 4,
            kind: FieldKind::U16,
            len: None,
            order: ByteOrder::Big,
            scale: Some(0.1),
            unit: Some("km".to_string()),
        }],
    }
}

#[tokio::test]
async fn rules_roundtrip_with_priority_order_and_operator() {
    let (_dir, store) = store().await;
    assert!(store.upsert_parse_rule(&rule("慢规则", 200), "admin").await.unwrap());
    assert!(store.upsert_parse_rule(&rule("快规则", 10), "ops").await.unwrap());

    let rows = store.list_parse_rules().await.unwrap();
    assert_eq!(rows.len(), 2);
    // 按 priority 升序：现场调顺序只改优先级，不改规则名。
    assert_eq!(rows[0]["name"], "快规则");
    assert_eq!(rows[1]["name"], "慢规则");
    assert_eq!(rows[0]["field_count"], 1);
    assert_eq!(rows[0]["updated_by"], "ops");

    let set = store.load_parse_rule_set().await.unwrap();
    let effective = set.effective();
    assert_eq!(effective.len(), 2);
    assert_eq!(effective[0].name, "快规则");
    assert_eq!(effective[0].fields[0].name, "故障距离");
    assert_eq!(effective[0].match_conditions.frame_type, Some(0x68));
}

#[tokio::test]
async fn enabling_flag_lives_in_its_own_column() {
    let (_dir, store) = store().await;
    store.upsert_parse_rule(&rule("规则甲", 100), "admin").await.unwrap();
    let mut disabled = rule("规则甲", 100);
    disabled.enabled = false;
    disabled.description = None;
    store.upsert_parse_rule(&disabled, "admin").await.unwrap();

    let set = store.load_parse_rule_set().await.unwrap();
    assert_eq!(set.rules.len(), 1);
    assert!(!set.rules[0].enabled);
    assert!(set.effective().is_empty());
    let rows = store.list_parse_rules().await.unwrap();
    assert!(rows[0]["description"].is_null());
}

#[tokio::test]
async fn deleting_a_missing_rule_reports_false() {
    let (_dir, store) = store().await;
    store.upsert_parse_rule(&rule("可删规则", 100), "admin").await.unwrap();
    assert!(store.delete_parse_rule("可删规则").await.unwrap());
    assert!(!store.delete_parse_rule("可删规则").await.unwrap());
    assert!(store.list_parse_rules().await.unwrap().is_empty());
}

#[tokio::test]
async fn hits_keep_the_raw_frame_hex_and_warnings() {
    let (_dir, store) = store().await;
    let hits = vec![
        ParseHit {
            rule_name: "厂家私有".to_string(),
            device_id: Some("D-1".to_string()),
            frame_type: Some(0x68),
            packet_type: Some(2),
            frame_len: 12,
            raw_hex: "6812A0FF0012345678".to_string(),
            values: serde_json::json!([{ "name": "故障距离", "value": 12.4, "unit": "km" }]),
            warnings: vec!["字段「谐波」需要第 20..22 字节，但这一帧只有 12 字节，已跳过".to_string()],
        },
        ParseHit {
            rule_name: "厂家私有".to_string(),
            device_id: None,
            frame_type: None,
            packet_type: None,
            frame_len: 8,
            raw_hex: "6810AA00".to_string(),
            values: serde_json::json!([]),
            warnings: Vec::new(),
        },
    ];
    assert_eq!(store.record_parse_hits(&hits).await.unwrap(), 2);

    let rows = store.list_parse_rule_hits(10).await.unwrap();
    assert_eq!(rows.len(), 2);
    // 同一批写入按入库顺序倒序：后写的那条（8 字节、无设备号）排前面。
    assert_eq!(rows[0]["rule"], "厂家私有");
    assert_eq!(rows[0]["frame_len"], 8);
    assert!(rows[0]["device_id"].is_null());
    let with_warning = rows
        .iter()
        .find(|row| row["raw_hex"] == "6812A0FF0012345678")
        .expect("大帧留档应存在");
    assert_eq!(with_warning["values"][0]["value"], 12.4);
    assert!(with_warning["warnings"][0]
        .as_str()
        .unwrap()
        .contains("已跳过"));
}

#[tokio::test]
async fn hits_query_clamps_the_limit() {
    let (_dir, store) = store().await;
    assert!(store.list_parse_rule_hits(0).await.unwrap().is_empty());
    assert_eq!(store.record_parse_hits(&[]).await.unwrap(), 0);
}
