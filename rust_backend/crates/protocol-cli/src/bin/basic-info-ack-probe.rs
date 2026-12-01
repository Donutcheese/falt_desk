//! P02-B 基本信息设置 ACK 探针：读取 JSON `{profile?, cases:[{id, kind?, input:{frame_hex}}]}`，
//! 用 protocol-core `FrameParser` + `decode_device_basic_info_set_ack` 真实解码，输出与
//! P00 `basic_info_ack` 冻结期望可比较的行：成功投影严格
//! `{id, ok:true, profile, ack:null 或 {success,status,mode,headerDeviceId,values}}`。
//! `success` 投影核心 `reference_success`（设备报告位，不证明应用/迁移）。
//! 类型化诊断字段（raw/device_raw/recognized_status/质量）走独立 kind
//! `basic_info_ack_typed`，不混入 Dart 投影、不宣称 Dart 真值。
//! 无效 HEX/0 帧/多帧/未知 kind 行级拒绝；重复 ID/schema/profile 类型错误退出 3。
use std::collections::BTreeSet;
use std::io::Read;

fn hex_decode(text: &str) -> Result<Vec<u8>, String> {
    let chars: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.iter().any(|c| !c.is_ascii_hexdigit()) {
        return Err("HEX 含非法字符".into());
    }
    if chars.len() % 2 != 0 {
        return Err("HEX 长度必须为偶数".into());
    }
    let compact: String = chars.iter().collect();
    (0..compact.len() / 2)
        .map(|i| {
            u8::from_str_radix(&compact[i * 2..i * 2 + 2], 16)
                .map_err(|_| "HEX 解析失败".to_string())
        })
        .collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn probe_case(id: &str, case: &serde_json::Value, profile: &str) -> serde_json::Value {
    let kind = match case.get("kind") {
        None => "basic_info_ack",
        Some(value) => match value.as_str() {
            Some(kind) => kind,
            None => {
                return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": "kind 类型错误", "profile": profile})
            }
        },
    };
    if !matches!(kind, "basic_info_ack" | "basic_info_ack_typed") {
        return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": format!("未知 kind {kind}"), "profile": profile});
    }
    if profile != protocol_core::PROFILE_FLUTTER_CEJU_CURRENT_V1 {
        return serde_json::json!({"id": id, "ok": false, "error_type": "UnsupportedProfile", "message": format!("不支持的 profile: {profile}"), "profile": profile});
    }
    let Some(frame_hex) = case
        .get("input")
        .and_then(|input| input.get("frame_hex"))
        .and_then(|v| v.as_str())
    else {
        return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": "case 缺少 input.frame_hex", "profile": profile});
    };
    let bytes = match hex_decode(frame_hex) {
        Ok(bytes) => bytes,
        Err(message) => {
            return serde_json::json!({"id": id, "ok": false, "error_type": "FormatException", "message": message, "profile": profile})
        }
    };
    let mut parser = protocol_core::FrameParser::new();
    let frames = match parser.feed(&bytes) {
        Ok(frames) => frames,
        Err(error) => {
            return serde_json::json!({"id": id, "ok": false, "error_type": "ReceiveBufferLimitExceeded", "message": format!("{error:?}"), "profile": profile})
        }
    };
    if frames.len() != 1 {
        return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": format!("应恰好解析出一帧，实际 {}", frames.len()), "profile": profile});
    }
    let frame = &frames[0];
    let event = protocol_core::decode_device_basic_info_set_ack(frame);
    let Some(event) = event else {
        return if kind == "basic_info_ack" {
            serde_json::json!({"id": id, "ok": true, "profile": profile, "ack": null})
        } else {
            serde_json::json!({"id": id, "ok": true, "profile": profile, "event": null})
        };
    };
    if kind == "basic_info_ack_typed" {
        return serde_json::json!({
            "id": id, "ok": true, "profile": profile,
            "event": {
                "raw_hex": hex_encode(&event.raw),
                "device_raw_hex": hex_encode(&event.device_raw),
                "header_device_id": event.header_device_id,
                "status": event.status,
                "mode": event.mode.label(),
                "reference_success": event.reference_success,
                "recognized_status": event.recognized_status,
                "fields": event.fields.iter().map(|f| serde_json::json!({
                    "key": f.key, "value": f.value,
                    "replaced_count": f.replaced_count,
                    "content_after_nul": f.content_after_nul,
                    "trimmed": f.trimmed,
                })).collect::<Vec<_>>(),
            },
        });
    }
    let values: serde_json::Map<String, serde_json::Value> = event
        .fields
        .iter()
        .map(|f| {
            (
                f.key.to_string(),
                serde_json::Value::String(f.value.clone()),
            )
        })
        .collect();
    serde_json::json!({
        "id": id, "ok": true, "profile": profile,
        "ack": {
            "success": event.reference_success,
            "status": event.status,
            "mode": event.mode.label(),
            "headerDeviceId": event.header_device_id,
            "values": values,
        },
    })
}

fn main() {
    let mut raw = String::new();
    match std::env::args().nth(1) {
        Some(path) => {
            raw = std::fs::read_to_string(path).expect("读取输入文件");
        }
        None => {
            std::io::stdin()
                .read_to_string(&mut raw)
                .expect("读取 stdin");
        }
    }
    let doc: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(doc) => doc,
        Err(error) => {
            eprintln!("输入 JSON 非法: {error}");
            std::process::exit(3);
        }
    };
    let profile = match doc.get("profile") {
        None => protocol_core::PROFILE_FLUTTER_CEJU_CURRENT_V1,
        Some(value) => match value.as_str() {
            Some(profile) => profile,
            None => {
                eprintln!("profile 类型错误：必须为字符串");
                std::process::exit(3);
            }
        },
    };
    let cases = match doc.get("cases").and_then(|value| value.as_array()) {
        Some(cases) => cases,
        None => {
            eprintln!("cases 必须是数组");
            std::process::exit(3);
        }
    };
    let mut seen = BTreeSet::new();
    for case in cases {
        let Some(id) = case.get("id").and_then(|v| v.as_str()) else {
            eprintln!("case 缺少字符串 id");
            std::process::exit(3);
        };
        if !seen.insert(id) {
            eprintln!("重复输入 case id: {id}");
            std::process::exit(3);
        }
    }
    let results: Vec<serde_json::Value> = cases
        .iter()
        .map(|case| probe_case(case["id"].as_str().expect("case id"), case, profile))
        .collect();
    println!("{}", serde_json::json!({ "results": results }));
}
