//! P01-C 升级应答探针：读取 JSON `{profile?, cases:[{id, kind, frame_hex|input.frame_hex}]}`。
//! kind=frame_parse / ack_decision 输出与 P00 同名字段完全相同；kind=upgrade_decode 仅服务
//! 本次新增类型化事件契约（Rust 独立核心测试语义），不纳入 P00 oracle 零差异声明。
//! 不在 probe 内镜像核心解码、不读取 expected、不改旧 main/已审 probe/Cargo/锁。
//! 重复 ID/schema/profile 类型错误退出 3；未知 kind/0 帧/2 帧/坏 HEX 为行级拒绝。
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

fn probe_case(id: &str, case: &serde_json::Value, profile: &str) -> serde_json::Value {
    let Some(kind) = case.get("kind").and_then(|v| v.as_str()) else {
        return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": "kind 缺失或类型错误", "profile": profile});
    };
    if !matches!(kind, "frame_parse" | "ack_decision" | "upgrade_decode") {
        return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": format!("未知 kind {kind}"), "profile": profile});
    }
    let frame_hex = case
        .get("input")
        .and_then(|input| input.get("frame_hex"))
        .or_else(|| case.get("frame_hex"))
        .and_then(|v| v.as_str());
    let Some(frame_hex) = frame_hex else {
        return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": "case 缺少 frame_hex", "profile": profile});
    };
    if profile != protocol_core::PROFILE_FLUTTER_CEJU_CURRENT_V1 {
        return serde_json::json!({"id": id, "ok": false, "error_type": "UnsupportedProfile", "message": format!("不支持的 profile: {profile}"), "profile": profile});
    }
    let bytes = match hex_decode(frame_hex) {
        Ok(bytes) => bytes,
        Err(message) => {
            return serde_json::json!({"id": id, "ok": false, "error_type": "FormatException", "message": message, "profile": profile});
        }
    };
    let mut parser = protocol_core::FrameParser::new();
    let frames = match parser.feed(&bytes) {
        Ok(frames) => frames,
        Err(error) => {
            return serde_json::json!({"id": id, "ok": false, "error_type": "ReceiveBufferLimitExceeded", "message": format!("{error:?}"), "profile": profile});
        }
    };
    if frames.len() != 1 {
        return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": format!("应恰好解析出一帧，实际 {}", frames.len()), "profile": profile});
    }
    let frame = &frames[0];
    match kind {
        "frame_parse" => serde_json::json!({
            "id": id, "ok": true, "profile": profile,
            "frame_type": frame.frame_type,
            "packet_type": frame.packet_type,
            "device_id": frame.device_id,
            "payload_len": frame.payload.len(),
            "payload_hex": hex_encode(&frame.payload),
        }),
        "ack_decision" => {
            let validation = protocol_core::validate_frame_for_ack(frame.clone(), None, 0);
            let ack = protocol_core::build_validated_ack(&validation, false);
            serde_json::json!({
                "id": id, "ok": true, "profile": profile,
                "valid": validation.valid,
                "error_code": validation.error_code,
                "ack_hex": ack.map(|bytes| hex_encode(&bytes)),
            })
        }
        _ => match protocol_core::decode_upgrade_ack(frame) {
            Ok(event) => serde_json::json!({
                "id": id, "ok": true, "profile": profile,
                "device_id": event.device_id,
                "packet_type": event.packet_type,
                "status": event.status,
                "recognized_status": event.recognized_status,
                "reported": format!("{:?}", event.reported),
                "success": event.success,
                "raw_hex": hex_encode(&event.raw),
            }),
            Err(error) => serde_json::json!({
                "id": id, "ok": false, "profile": profile,
                "error_type": "NotUpgradeAck",
                "message": error.message(),
            }),
        },
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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
