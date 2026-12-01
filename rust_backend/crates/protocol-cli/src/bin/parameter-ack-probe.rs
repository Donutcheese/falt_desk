//! P01-A 参数应答探针：读取 JSON `{profile?, cases:[{id, kind?, frame_hex | input.frame_hex}]}`
//! （文件参数或 stdin），调用真实 `FrameParser` 与 protocol-core 严格解码器，输出与
//! P00 `param_decode` 可比较的字段（ok/envelope/packet_type/status/success/values/
//! error_type/message/profile）。
//! 适配层对齐冻结 Dart `export_oracle.dart::_parseOne`：帧数不等于 1 报 `StateError`
//! 与同一文案；未知 kind 报 `StateError`（与 Dart `_run` 一致）；核心协议格式错误仍为
//! `FormatException`。重复输入 ID、schema/profile 类型错误以退出码 3 拒绝，不静默默认。
//! 不在探针内重复实现解码、不读取 expected、不修改旧 main.rs。

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

fn hex_decode(text: &str) -> Result<Vec<u8>, String> {
    // 按字符过滤空白后再两两分组，避免 UTF-8 字节边界切片 panic；非 hex 明确拒绝。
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
    if let Some(kind) = case.get("kind") {
        let Some(kind) = kind.as_str() else {
            return serde_json::json!({
                "id": id, "ok": false, "error_type": "StateError",
                "message": "kind 类型错误", "profile": profile,
            });
        };
        if kind != "param_decode" {
            return serde_json::json!({
                "id": id, "ok": false, "error_type": "StateError",
                "message": format!("未知 kind {kind}"), "profile": profile,
            });
        }
    }
    let frame_hex = case
        .get("input")
        .and_then(|input| input.get("frame_hex"))
        .or_else(|| case.get("frame_hex"))
        .and_then(|v| v.as_str());
    let Some(frame_hex) = frame_hex else {
        return serde_json::json!({
            "id": id, "ok": false, "error_type": "StateError",
            "message": "case 缺少 frame_hex", "profile": profile,
        });
    };
    if profile != protocol_core::PROFILE_FLUTTER_CEJU_CURRENT_V1 {
        return serde_json::json!({
            "id": id, "ok": false, "error_type": "UnsupportedProfile",
            "message": format!("不支持的 profile: {profile}"), "profile": profile,
        });
    }
    let bytes = match hex_decode(frame_hex) {
        Ok(bytes) => bytes,
        Err(message) => {
            return serde_json::json!({
                "id": id, "ok": false, "error_type": "FormatException",
                "message": message, "profile": profile,
            })
        }
    };
    let mut parser = protocol_core::FrameParser::new();
    let frames = match parser.feed(&bytes) {
        Ok(frames) => frames,
        Err(error) => {
            return serde_json::json!({
                "id": id, "ok": false, "error_type": "ReceiveBufferLimitExceeded",
                "message": format!("{error:?}"), "profile": profile,
            })
        }
    };
    // 适配层与冻结 Dart _parseOne 对齐：帧数不等于 1 为 StateError 与同一文案。
    if frames.len() != 1 {
        return serde_json::json!({
            "id": id, "ok": false, "error_type": "StateError",
            "message": format!("应恰好解析出一帧，实际 {}", frames.len()),
            "profile": profile,
        });
    }
    let frame = &frames[0];
    let envelope = protocol_core::is_parameter_ack_envelope(frame);
    match protocol_core::decode_parameter_ack(frame) {
        Ok(ack) => serde_json::json!({
            "id": id,
            "ok": true,
            "envelope": envelope,
            "packet_type": ack.packet_type,
            "status": ack.status,
            "success": ack.success(),
            "values": ack
                .values
                .iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect::<BTreeMap<String, &u32>>(),
            "profile": profile,
        }),
        Err(error) => serde_json::json!({
            "id": id,
            "ok": false,
            "envelope": envelope,
            "error_type": error.error_type(),
            "message": error.message(),
            "profile": profile,
        }),
    }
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
