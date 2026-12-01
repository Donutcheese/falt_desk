//! 保留上报装置 ID，在当前地区参数库关联线路，不以名称或端口猜装置。
use domain::WaveMetadata;
use serde_json::{json, Value};

pub(crate) fn present(wave: &WaveMetadata, devices: &[Value]) -> Value {
    let mut value = json!(wave);
    let matches: Vec<_> = devices.iter().filter(|device|
        device.get("device_id").and_then(Value::as_str) == Some(wave.device_id.as_str())
    ).collect();
    let parameter = if matches.len() == 1 { Some(matches[0]) } else { None };
    value["line_id"] = parameter.and_then(|p| p.get("line_id")).cloned().unwrap_or(Value::Null);
    value["line_name"] = parameter.and_then(|p| p.get("line_name")).cloned().unwrap_or(Value::Null);
    value["parameter_binding"] = json!(if parameter.is_some() { "bound" } else if matches.is_empty() { "unbound" } else { "ambiguous" });
    value["wave_number"] = json!(wave.wave_id);
    value
}
