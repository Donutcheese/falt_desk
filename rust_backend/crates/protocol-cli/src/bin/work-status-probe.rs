//! P01-B 工作状态探针：读取 JSON `{profile?, cases:[{id, kind?, input:{payload_hex}}]}`，
//! 调用 protocol-core 真实载荷解码函数，输出与 P00 `basic_info_decode` /
//! `working_data_decode` / `fault_decode` 可比较的字段（ok/parsed/records/profile）。
//! None/空集合忠实映射为 Dart 的空 map/list；ok=true 仅表示解码调用返回，
//! 不代表生产业务已接受。适配层对齐冻结 Dart 导出语义；未知 kind/重复 ID/
//! schema/profile 类型错误拒绝（StateError 或退出码 3）。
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
    if let Some(kind) = case.get("kind") {
        let Some(kind) = kind.as_str() else {
            return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": "kind 类型错误", "profile": profile});
        };
        if !matches!(
            kind,
            "basic_info_decode" | "working_data_decode" | "fault_decode"
        ) {
            return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": format!("未知 kind {kind}"), "profile": profile});
        }
    }
    let payload_hex = case
        .get("input")
        .and_then(|input| input.get("payload_hex"))
        .or_else(|| case.get("payload_hex"))
        .and_then(|v| v.as_str());
    let Some(payload_hex) = payload_hex else {
        return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": "case 缺少 payload_hex", "profile": profile});
    };
    if profile != protocol_core::PROFILE_FLUTTER_CEJU_CURRENT_V1 {
        return serde_json::json!({"id": id, "ok": false, "error_type": "UnsupportedProfile", "message": format!("不支持的 profile: {profile}"), "profile": profile});
    }
    let payload = match hex_decode(payload_hex) {
        Ok(bytes) => bytes,
        Err(message) => {
            return serde_json::json!({"id": id, "ok": false, "error_type": "FormatException", "message": message, "profile": profile});
        }
    };
    let kind = case
        .get("kind")
        .and_then(|v| v.as_str())
        .unwrap_or("working_data_decode");
    match kind {
        "basic_info_decode" => match protocol_core::parse_basic_info(&payload) {
            Some(info) if !info.info_version.is_finite() => {
                // 测试适配层限制（本聊天裁定）：标准 JSON 无法无损表示非有限 f32，
                // 真实 Dart jsonEncode 同样失败。不是设备协议解码错误；core 仍保留原值/位模式。
                let raw_hex: String = info
                    .info_version_raw
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                serde_json::json!({
                    "id": id, "ok": false, "profile": profile,
                    "error_type": "OracleEncodingError",
                    "message": "infoVersion 为非有限 f32，无法无损导出标准 JSON",
                    "info_version_raw_hex": raw_hex,
                })
            }
            Some(info) => serde_json::json!({
                "id": id, "ok": true, "profile": profile,
                "parsed": {
                    "terminalName": info.terminal_name,
                    "model": info.model,
                    "infoVersion": info.info_version as f64,
                    "manufacturer": info.manufacturer,
                    "productionDate": info.production_date,
                    "serialNumber": info.serial_number,
                    "hardwareVersion": info.hardware_version,
                    "softwareVersion": info.software_version,
                },
            }),
            None => serde_json::json!({"id": id, "ok": true, "profile": profile, "parsed": {}}),
        },
        "working_data_decode" => {
            let records: Vec<serde_json::Value> =
                protocol_core::parse_working_data_records(&payload)
                    .iter()
                    .map(|r| {
                        serde_json::json!({
                            "clock": r.clock,
                            "powerSource": r.power_source,
                            "batteryMv": r.battery_mv,
                            "temperatureC": r.temperature_c,
                            "currentA": r.current_a,
                        })
                    })
                    .collect();
            serde_json::json!({"id": id, "ok": true, "profile": profile, "records": records})
        }
        _ => match protocol_core::parse_fault_info(&payload) {
            Some(info) => serde_json::json!({
                "id": id, "ok": true, "profile": profile,
                "parsed": {"clock": info.clock, "description": info.description},
            }),
            None => serde_json::json!({"id": id, "ok": true, "profile": profile, "parsed": {}}),
        },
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
