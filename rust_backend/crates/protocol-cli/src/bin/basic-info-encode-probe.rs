//! P02-A 基本信息设置编码探针：读取 JSON `{profile?, cases:[{id, kind?, input:{constructor,...}}]}`，
//! 调用 protocol-core `basic_info` 真实构造函数，输出与 P00 `basic_info_encode`
//! 可比较的字段（ok/hex 或 ok=false/error_type/message + profile）。
//! 拒绝类错误忠实映射 Dart：`encodeFixedAscii` 与 `normalizeDeviceId` 的空/超长抛
//! `FormatException`（中文原文）；ID 含非 ASCII 时 `ascii.encode` 抛 `ArgumentError`
//! （`Invalid argument (string): Contains invalid characters.: "<inspect 转义值>"`）。
//! 未知构造器/未知 kind/重复 ID/schema/profile 类型错误拒绝（StateError 行或退出码 3）。
use std::collections::BTreeSet;
use std::io::Read;

fn probe_case(id: &str, case: &serde_json::Value, profile: &str) -> serde_json::Value {
    if let Some(kind) = case.get("kind") {
        let Some(kind) = kind.as_str() else {
            return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": "kind 类型错误", "profile": profile});
        };
        if kind != "basic_info_encode" {
            return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": format!("未知 kind {kind}"), "profile": profile});
        }
    }
    if profile != protocol_core::PROFILE_FLUTTER_CEJU_CURRENT_V1 {
        return serde_json::json!({"id": id, "ok": false, "error_type": "UnsupportedProfile", "message": format!("不支持的 profile: {profile}"), "profile": profile});
    }
    let Some(input) = case.get("input") else {
        return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": "case 缺少 input", "profile": profile});
    };
    let str_field = |name: &str| -> Result<String, serde_json::Value> {
        input.get(name).and_then(|v| v.as_str()).map(str::to_string).ok_or_else(|| {
            serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": format!("case 缺少字符串字段 {name}"), "profile": profile})
        })
    };
    let built = match str_field("constructor") {
        Err(row) => return row,
        Ok(constructor) => match constructor.as_str() {
            "buildDeviceBasicInfoSetFrame" => {
                let original = match str_field("originalDeviceId") {
                    Ok(v) => v,
                    Err(row) => return row,
                };
                let new = match str_field("newDeviceId") {
                    Ok(v) => v,
                    Err(row) => return row,
                };
                let settings = match (
                    str_field("terminalName"),
                    str_field("model"),
                    str_field("infoVersion"),
                    str_field("manufacturer"),
                    str_field("productionDate"),
                    str_field("serialNumber"),
                    str_field("hardwareVersion"),
                    str_field("softwareVersion"),
                ) {
                    (
                        Ok(terminal_name),
                        Ok(model),
                        Ok(info_version),
                        Ok(manufacturer),
                        Ok(production_date),
                        Ok(serial_number),
                        Ok(hardware_version),
                        Ok(software_version),
                    ) => protocol_core::BasicInfoSettings {
                        terminal_name,
                        model,
                        info_version,
                        manufacturer,
                        production_date,
                        serial_number,
                        hardware_version,
                        software_version,
                    },
                    _ => {
                        return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": "整合设置缺少字段", "profile": profile});
                    }
                };
                protocol_core::build_device_basic_info_set_frame(&original, &new, &settings)
            }
            "buildDeviceIdSetFrame" => {
                let current = match str_field("currentDeviceId") {
                    Ok(v) => v,
                    Err(row) => return row,
                };
                let new = match str_field("newDeviceId") {
                    Ok(v) => v,
                    Err(row) => return row,
                };
                protocol_core::build_device_id_set_frame(&current, &new)
            }
            "buildTerminalNameSetFrame" => match (str_field("device_id"), str_field("value")) {
                (Ok(device), Ok(value)) => {
                    protocol_core::build_terminal_name_set_frame(&device, &value)
                }
                _ => {
                    return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": "case 缺少 device_id/value", "profile": profile});
                }
            },
            "buildTerminalModelSetFrame" => match (str_field("device_id"), str_field("value")) {
                (Ok(device), Ok(value)) => {
                    protocol_core::build_terminal_model_set_frame(&device, &value)
                }
                _ => {
                    return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": "case 缺少 device_id/value", "profile": profile});
                }
            },
            "buildManufacturerSetFrame" => match (str_field("device_id"), str_field("value")) {
                (Ok(device), Ok(value)) => {
                    protocol_core::build_manufacturer_set_frame(&device, &value)
                }
                _ => {
                    return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": "case 缺少 device_id/value", "profile": profile});
                }
            },
            "buildProductionDateSetFrame" => match (str_field("device_id"), str_field("value")) {
                (Ok(device), Ok(value)) => {
                    protocol_core::build_production_date_set_frame(&device, &value)
                }
                _ => {
                    return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": "case 缺少 device_id/value", "profile": profile});
                }
            },
            "buildSerialNumberSetFrame" => match (str_field("device_id"), str_field("value")) {
                (Ok(device), Ok(value)) => {
                    protocol_core::build_serial_number_set_frame(&device, &value)
                }
                _ => {
                    return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": "case 缺少 device_id/value", "profile": profile});
                }
            },
            other => {
                return serde_json::json!({"id": id, "ok": false, "error_type": "StateError", "message": format!("未知构造器 {other}"), "profile": profile});
            }
        },
    };
    match built {
        Ok(frame) => {
            serde_json::json!({"id": id, "ok": true, "profile": profile, "hex": hex_encode(&frame)})
        }
        Err(error) => {
            serde_json::json!({"id": id, "ok": false, "profile": profile, "error_type": error.error_type(), "message": error.message()})
        }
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
