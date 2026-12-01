//! 协议差分检查程序：读取 JSON 输入，按 Flutter `serial_service.dart` 的调用顺序
//! （feed → validateFrameForAck → buildValidatedAck → 校验通过才 parseMonitorFrame）输出逐块、逐帧记录。
//!
//! 输出字段与 `tests/dart_oracle/bin/oracle.dart` 可观测字段同名或有固定映射，
//! 供 `tests/e2e/test_ceju_protocol_contract.py` 逐项比较。本程序不读取任何冻结期望。

use std::io::{self, Read};

use std::collections::BTreeMap;

use protocol_core::{
    decide_ack, AckPolicy, AssemblyStatus, FrameParser, MonitorSequenceContext, PublishDecision,
    WaveformAssembler,
};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
struct Input {
    #[serde(default)]
    hex_chunks: Vec<String>,
    now_ms: Option<i64>,
    #[serde(default)]
    events: Vec<Event>,
    /// `"assembly"` 时按 `assembly_events` 走组包差分模式。
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    assembly_events: Vec<AssemblyInput>,
}

/// 组包差分输入：与 `tests/dart_oracle/assembly` harness 使用同一请求格式。
#[derive(Deserialize)]
struct AssemblyInput {
    port: String,
    #[serde(default)]
    hex: String,
    at_ms: i64,
    /// 断口：对齐 serial_service.dart，清空该端口解析缓冲与序列上下文，并通知组包断口。
    #[serde(default)]
    disconnect: bool,
}

#[derive(Deserialize)]
struct Event {
    hex: String,
    now_ms: i64,
    #[serde(default)]
    clear: bool,
    #[serde(default)]
    step: Option<u64>,
    /// 为 true 表示该步骤没有任何数据块（Dart `chunks_hex: []`），只执行 clear 并记录状态。
    #[serde(default)]
    empty: bool,
}

fn ack_policy_name(policy: AckPolicy) -> &'static str {
    // 与 Dart `AckPolicy.name` 一致。
    match policy {
        AckPolicy::None => "none",
        AckPolicy::Monitor => "monitor",
        AckPolicy::WorkStatus => "workStatus",
    }
}

fn main() {
    let mut raw = String::new();
    io::stdin().read_to_string(&mut raw).expect("读取输入失败");
    let input: Input = serde_json::from_str(&raw).expect("输入必须是 JSON");
    if input.mode.as_deref() == Some("assembly") {
        run_assembly(input.assembly_events);
        return;
    }
    let mut parser = FrameParser::new();
    let mut sequence = MonitorSequenceContext::new();
    let mut frames: Vec<Value> = Vec::new();
    let mut steps: Vec<Value> = Vec::new();
    let now = input.now_ms.unwrap_or(0);
    let events = if input.events.is_empty() {
        input
            .hex_chunks
            .into_iter()
            .enumerate()
            .map(|(index, hex)| Event {
                hex,
                now_ms: now,
                clear: false,
                step: Some(index as u64),
                empty: false,
            })
            .collect()
    } else {
        input.events
    };
    for event in events {
        if event.clear {
            parser.clear();
            sequence.clear();
        }
        // 不在此处额外 prune：Dart oracle 只在 MonitorSequenceContext.accept 内按注入时钟清理，
        // 步骤级计数在 feed 之后直接读取。
        let mut step_frames: Vec<Value> = Vec::new();
        if event.empty {
            steps.push(json!({
                "step": event.step,
                "empty": true,
                "cleared": event.clear,
                "fed_bytes": Value::Null,
                "error_class": Value::Null,
                "buffered": parser.buffered_byte_count(),
                "active": sequence.sequence_count(),
                "completed": sequence.completed_sequence_count(),
                "frames": step_frames,
            }));
            continue;
        }
        let bytes = decode_hex(&event.hex).expect("HEX 无效");
        let parsed = match parser.feed(&bytes) {
            Ok(parsed) => parsed,
            Err(_error) => {
                // 与 Dart oracle 一致：记录 buffer_limit 后继续下一块（解析缓冲已被清空）。
                steps.push(json!({
                    "step": event.step,
                    "empty": false,
                    "cleared": event.clear,
                    "fed_bytes": bytes.len(),
                    "error_class": "buffer_limit",
                    "buffered": parser.buffered_byte_count(),
                    "active": sequence.sequence_count(),
                    "completed": sequence.completed_sequence_count(),
                    "frames": step_frames,
                }));
                continue;
            }
        };
        let chunk_class: Value = if parsed.is_empty() {
            if parser.buffered_byte_count() > 0 {
                json!("partial")
            } else {
                json!("not_framed")
            }
        } else {
            Value::Null
        };
        for frame in parsed {
            let raw_length = frame.raw.len();
            let (validation, decision) = decide_ack(frame, Some(&mut sequence), event.now_ms);
            let business = if validation.valid {
                validation.monitor.as_ref()
            } else {
                None
            };
            let ack_hex = decision.bytes.as_ref().map(|bytes| hex_encode(bytes));
            let error_class: Value = if ack_hex.is_none() {
                json!("no_ack")
            } else {
                json!(validation.error_code)
            };
            let record = json!({
                "ack_hex": ack_hex,
                "valid": validation.valid,
                "error_code": validation.error_code,
                "error_class": error_class,
                "ack_policy": ack_policy_name(validation.ack_policy),
                "raw_length": raw_length,
                "samples": business.map(|item| item.samples.clone()),
                "sample_count": business.map(|item| item.samples.len()),
                "sample_rate": business.map(|item| item.sample_rate),
                "sample_rate_unit": business.map(|item| item.sample_rate_unit),
                "sample_rate_hz": business.map(|item| item.sample_rate_hz),
                "ratio_u32": business.map(|item| item.ratio_u32),
                "clock_text": business.map(|item| item.clock_text.clone()),
                "encoding": business.map(|item| format!("{:?}", item.encoding)),
                "channel_count": business.map(|item| item.channel_count),
                "device_raw_hex": hex_encode(&validation.frame.device_raw),
                "packet_type": validation.frame.packet_type,
                "frame_type": validation.frame.frame_type,
                "active_sequences": sequence.sequence_count(),
                "completed_sequences": sequence.completed_sequence_count(),
            });
            frames.push(record.clone());
            step_frames.push(record);
        }
        steps.push(json!({
            "step": event.step,
            "empty": false,
            "cleared": event.clear,
            "fed_bytes": bytes.len(),
            "error_class": chunk_class,
            "buffered": parser.buffered_byte_count(),
            "active": sequence.sequence_count(),
            "completed": sequence.completed_sequence_count(),
            "frames": step_frames,
        }));
    }
    println!(
        "{}",
        json!({"frames": frames, "buffered": parser.buffered_byte_count(), "steps": steps})
    );
}

struct PortState {
    parser: FrameParser,
    sequence: MonitorSequenceContext,
}

fn status_name(status: AssemblyStatus) -> &'static str {
    match status {
        AssemblyStatus::Accepted => "accepted",
        AssemblyStatus::Duplicate => "duplicate",
        AssemblyStatus::Completed => "completed",
        AssemblyStatus::Rejected => "rejected",
    }
}

fn publish_name(publish: PublishDecision) -> &'static str {
    match publish {
        PublishDecision::Immediate => "immediate",
        PublishDecision::Throttled => "throttled",
        PublishDecision::None => "none",
    }
}

/// 组包差分：每端口独立 FrameParser + MonitorSequenceContext（对齐每个串口服务一个上下文），
/// 共享一个 WaveformAssembler；校验通过的监测帧才进入组包（serial_service.dart:686-718）。
fn run_assembly(events: Vec<AssemblyInput>) {
    let mut ports: BTreeMap<String, PortState> = BTreeMap::new();
    let mut assembler = WaveformAssembler::new();
    let mut out: Vec<Value> = Vec::new();
    for (index, event) in events.into_iter().enumerate() {
        let state = ports
            .entry(event.port.clone())
            .or_insert_with(|| PortState {
                parser: FrameParser::new(),
                sequence: MonitorSequenceContext::new(),
            });
        if event.disconnect {
            state.parser.clear();
            state.sequence.clear();
            assembler.mark_port_disconnected(&event.port);
        }
        let mut frames: Vec<Value> = Vec::new();
        if !event.hex.is_empty() {
            let bytes = decode_hex(&event.hex).expect("HEX 无效");
            let parsed = state.parser.feed(&bytes).unwrap_or_default();
            for frame in parsed {
                let (validation, decision) =
                    decide_ack(frame, Some(&mut state.sequence), event.at_ms);
                let assembly = if validation.valid {
                    validation.monitor.as_ref().map(|monitor| {
                        let result = assembler.accept(&event.port, monitor, event.at_ms);
                        json!({
                            "status": status_name(result.status),
                            "reason": result.reason,
                            "restarted": result.restarted,
                            "received_segments": result.received_segments,
                            "total_segments": result.total_segments,
                            "publish": publish_name(result.publish),
                            "samples": result.samples,
                        })
                    })
                } else {
                    None
                };
                frames.push(json!({
                    "ack_hex": decision.bytes.as_ref().map(|bytes| hex_encode(bytes)),
                    "valid": validation.valid,
                    "error_code": validation.error_code,
                    "assembly": assembly,
                    "active_sequences": state.sequence.sequence_count(),
                    "completed_sequences": state.sequence.completed_sequence_count(),
                    "incomplete_sessions": assembler.store().incomplete_session_count(),
                    "waiting_sessions": assembler.store().waiting_for_resume_count(),
                }));
            }
        }
        out.push(json!({
            "index": index,
            "port": event.port,
            "disconnect": event.disconnect,
            "buffered": state.parser.buffered_byte_count(),
            "active_sequences": state.sequence.sequence_count(),
            "completed_sequences": state.sequence.completed_sequence_count(),
            "incomplete_sessions": assembler.store().incomplete_session_count(),
                    "waiting_sessions": assembler.store().waiting_for_resume_count(),
            "frames": frames,
        }));
    }
    println!("{}", json!({"events": out}));
}

fn decode_hex(input: &str) -> Result<Vec<u8>, String> {
    // C13：只允许去掉空白；其它非十六进制字符直接报错，不静默丢弃。
    if let Some(bad) = input
        .chars()
        .find(|ch| !ch.is_ascii_hexdigit() && !ch.is_ascii_whitespace())
    {
        return Err(format!("非十六进制字符 {bad:?}"));
    }
    let cleaned: String = input.chars().filter(|ch| ch.is_ascii_hexdigit()).collect();
    if cleaned.len() % 2 != 0 {
        return Err("odd".into());
    }
    (0..cleaned.len())
        .step_by(2)
        .map(|index| {
            u8::from_str_radix(&cleaned[index..index + 2], 16).map_err(|error| error.to_string())
        })
        .collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}
