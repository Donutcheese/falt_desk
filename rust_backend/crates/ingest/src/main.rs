use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ingest::links::cli::{self, IngestMode};
use ingest::links::control_secret;
use ingest::links::control_stdio::{self, ControlMethod, ControlPlane, Incoming, RuntimeCreate};
use ingest::links::control_tcp::{self, ControlTcpHub};
use ingest::links::openapi;
use ingest::links::wall_clock::ProcessClock;
use ingest::links::ports;
use ingest::links::driver::Transport;
use ingest::links::handle::service_channel;
use ingest::links::host::{store_completed_waveform, LinkHost, WaveformStore};
use ingest::links::manager::{LinkManager, LinkNote};
use ingest::links::model::{
    link_error_code, LinkConfig, LinkError, LinkPhase, ReconnectState, SubmitRequest,
};
use ingest::links::read_task::live_read_tasks;
use ingest::links::transport::{ProductionOpener, RuntimeTransport};
use ingest::links::serial_io::{self, SerialTransport};
use ingest::links::tcp::{self, TcpTransport};
use ingest::upload::{
    CompletedWave, UploadError, WaveUploadConfig, WaveUploadOverrides, WaveUploadReceipt,
};
use ingest::{list_serial_ports, profile_name, RxEvent};
use serde_json::json;

struct CaptureArgs {
    endpoint: String,
    baud: u32,
    device_id: String,
    raw_dir: Option<PathBuf>,
    exit_after_complete: Option<usize>,
    connect_timeout: Duration,
    control_stdio: bool,
    upload: Option<WaveUploadConfig>,
}

/// 上传配置只从环境变量/令牌文件解析：安装器禁止服务里出现令牌环境变量的同时，
/// 也保证 ingest 与 API 用同一份 `gateway.token`。
fn resolve_upload_from_env() -> Option<WaveUploadConfig> {
    match WaveUploadConfig::resolve(WaveUploadOverrides::default()) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("上传配置无效：{error}；本次只落盘不登记（波形仍在本机 raw 目录）");
            None
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = dispatch(&args);
    if code != 0 {
        std::process::exit(code);
    }
}

fn dispatch(args: &[String]) -> i32 {
    match cli::select_mode(args) {
        IngestMode::Help => {
            println!("{}", cli::USAGE);
            0
        }
        IngestMode::Usage => {
            eprintln!("{}", cli::USAGE);
            2
        }
        IngestMode::ListPorts => {
            println!("{}", json!({ "ports": list_serial_ports() }));
            0
        }
        IngestMode::Serial => match parse_serial_args(args) {
            Ok(serial) => run_serial(serial),
            Err(message) => {
                eprintln!("{message}\n{}", cli::USAGE);
                2
            }
        },
        IngestMode::TcpClient => match parse_tcp_args(args) {
            Ok(tcp_args) => run_tcp_client(tcp_args),
            Err(message) => {
                eprintln!("{message}\n{}", cli::USAGE);
                2
            }
        },
        IngestMode::LegacyTcpServer => run_tcp(),
        IngestMode::Runtime => match parse_runtime_args(args) {
            Ok(runtime_args) => run_runtime(runtime_args),
            Err(message) => {
                eprintln!("{message}\n{}", cli::USAGE);
                2
            }
        },
        IngestMode::ServeControl => match parse_runtime_args(args) {
            Ok(runtime_args) => run_control_service(runtime_args),
            Err(message) => {
                eprintln!("{message}\n{}", cli::USAGE);
                2
            }
        },
        IngestMode::Rejected(message) => {
            eprintln!("{message}\n{}", cli::USAGE);
            2
        }
    }
}

fn parse_serial_args(args: &[String]) -> Result<CaptureArgs, String> {
    let mut parsed = CaptureArgs {
        endpoint: String::new(),
        baud: 115_200,
        device_id: String::new(),
        raw_dir: None,
        exit_after_complete: None,
        connect_timeout: Duration::from_secs(3),
        control_stdio: false,
        upload: None,
    };
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let mut value = || iter.next().cloned().ok_or(format!("{arg} 缺少参数值"));
        match arg.as_str() {
            "--control-stdio" => parsed.control_stdio = true,
            "--serial" => parsed.endpoint = value()?,
            "--device-id" => parsed.device_id = value()?,
            "--baud" => parsed.baud = value()?.parse().map_err(|_| "--baud 必须为正整数")?,
            "--raw-dir" => parsed.raw_dir = Some(PathBuf::from(value()?)),
            "--exit-after-complete" => {
                parsed.exit_after_complete = Some(
                    value()?
                        .parse()
                        .map_err(|_| "--exit-after-complete 必须为正整数")?,
                )
            }
            other => return Err(format!("未知参数 {other}")),
        }
    }
    if parsed.endpoint.is_empty() || parsed.baud == 0 {
        return Err("--serial 需要串口名，波特率必须大于 0".into());
    }
    parsed.upload = resolve_upload_from_env();
    Ok(parsed)
}

fn parse_tcp_args(args: &[String]) -> Result<CaptureArgs, String> {
    let mut parsed = CaptureArgs {
        endpoint: String::new(),
        baud: 115_200,
        device_id: String::new(),
        raw_dir: None,
        exit_after_complete: None,
        connect_timeout: Duration::from_secs(3),
        control_stdio: false,
        upload: None,
    };
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let mut value = || iter.next().cloned().ok_or(format!("{arg} 缺少参数值"));
        match arg.as_str() {
            "--control-stdio" => parsed.control_stdio = true,
            "--tcp" => parsed.endpoint = value()?,
            "--device-id" => parsed.device_id = value()?,
            "--connect-timeout-ms" => {
                let millis: u64 = value()?
                    .parse()
                    .map_err(|_| "--connect-timeout-ms 必须为正整数")?;
                if millis == 0 {
                    return Err("--connect-timeout-ms 必须大于 0".into());
                }
                parsed.connect_timeout = Duration::from_millis(millis);
            }
            "--raw-dir" => parsed.raw_dir = Some(PathBuf::from(value()?)),
            "--exit-after-complete" => {
                parsed.exit_after_complete = Some(
                    value()?
                        .parse()
                        .map_err(|_| "--exit-after-complete 必须为正整数")?,
                )
            }
            other => return Err(format!("未知参数 {other}")),
        }
    }
    if parsed.endpoint.is_empty() {
        return Err("--tcp 需要 HOST:PORT".into());
    }
    parsed.upload = resolve_upload_from_env();
    Ok(parsed)
}

fn run_serial(args: CaptureArgs) -> i32 {
    if let Err(error) = prepare_raw_dir(args.raw_dir.as_deref()) {
        eprintln!("raw_dir_unwritable: {error}");
        return 3;
    }
    let config = LinkConfig::serial("serial", &args.endpoint, &args.device_id);
    let mut host = LinkHost::<SerialTransport>::new(
        LinkConfig {
            baud_rate: args.baud,
            ..config
        },
        0,
    );
    run_host(
        &mut host,
        &args,
        json!({"event": "start", "profile": profile_name(), "transport": "serial", "port": args.endpoint, "baud": args.baud}),
        |endpoint, baud| {
        serial_io::open_serial(endpoint, baud)
    })
}

fn run_tcp_client(args: CaptureArgs) -> i32 {
    if let Err(error) = prepare_raw_dir(args.raw_dir.as_deref()) {
        eprintln!("raw_dir_unwritable: {error}");
        return 3;
    }
    let config = LinkConfig::tcp("tcp", &args.endpoint, &args.device_id);
    let mut host = LinkHost::<TcpTransport>::new(config, 0);
    let timeout = args.connect_timeout;
    run_host(
        &mut host,
        &args,
        json!({"event": "start", "profile": profile_name(), "transport": "tcp-client", "endpoint": args.endpoint}),
        move |endpoint, _baud| {
        tcp::connect(endpoint, timeout)
    })
}

/// 阻塞操作返回之后再取单调毫秒。退避和失败记录用这个时刻，不用操作开始前的旧值。
fn time_after<T>(clock: &ProcessClock, op: impl FnOnce() -> T) -> (i64, T) {
    let value = op();
    (clock.monotonic_ms(), value)
}

#[derive(Clone, PartialEq, Eq)]
struct SeenLink {
    phase: String,
    generation: u64,
    reconnect: String,
    next_attempt_at_ms: Option<i64>,
    error: Option<String>,
}

fn reconnect_name(state: Option<ReconnectState>) -> &'static str {
    match state {
        Some(ReconnectState::Idle) => "idle",
        Some(ReconnectState::Scheduled) => "scheduled",
        Some(ReconnectState::BackingOff) => "backing_off",
        None => "none",
    }
}

/// 阶段、代次或重连安排变化时打一条。空读不改变这些字段，因此不会每 5ms 重复。
fn emit_link_state<T: Transport>(
    host: &LinkHost<T>,
    t_ms: i64,
    seen: &mut Option<SeenLink>,
    control: Option<&ControlPlane>,
) {
    let snap = host.runtime().snapshot();
    let next_attempt_at_ms = host.runtime().next_attempt_at_ms();
    let current = SeenLink {
        phase: snap.phase.as_str().to_string(),
        generation: host.runtime().generation(),
        reconnect: reconnect_name(snap.reconnect).to_string(),
        next_attempt_at_ms,
        error: snap.last_error.clone(),
    };
    if seen.as_ref() == Some(&current) {
        return;
    }
    let wait_ms = next_attempt_at_ms.map(|due| due.saturating_sub(t_ms));
    log_line(
        control,
        json!({
            "event": "link_state",
            "link_id": snap.link_id,
            "transport": host.runtime().config().transport.as_str(),
            "phase": snap.phase.as_str(),
            "generation": current.generation,
            "t_ms": t_ms,
            "error": snap.last_error,
            "reconnect": current.reconnect,
            "next_attempt_at_ms": next_attempt_at_ms,
            "wait_ms": wait_ms,
            "device_online": snap.device_online,
            "protocol_confirmed": snap.protocol_confirmed,
        }),
    );
    *seen = Some(current);
}

fn log_line(control: Option<&ControlPlane>, value: serde_json::Value) {
    // docx 段 227：事件照旧给控制面/标准输出，同时分流一条到通讯日志上报。
    ingest::link_events::observe_value(&value, None);
    if let Some(control) = control {
        control.push_event(value.to_string());
    } else {
        println!("{value}");
    }
}

fn service_control<T: Transport>(
    host: &mut LinkHost<T>,
    plane: &ControlPlane,
    now_ms: i64,
    wall_anchor_ms: Option<i64>,
) {
    for _ in 0..control_stdio::MAX_ACTIONS_PER_TURN {
        let Some(item) = plane.poll_action() else {
            break;
        };
        let line = match item {
            Incoming::Rejected { request_id, code, message } => control_stdio::response_line(
                request_id.as_deref(),
                false,
                None,
                Some(code),
                Some(&message),
            ),
            Incoming::Request { request_id, method } => {
                apply_control(host, plane, &request_id, method, now_ms, wall_anchor_ms)
            }
        };
        plane.push_response(line);
    }
}

fn apply_control<T: Transport>(
    host: &mut LinkHost<T>,
    plane: &ControlPlane,
    request_id: &str,
    method: ControlMethod,
    now_ms: i64,
    wall_anchor_ms: Option<i64>,
) -> String {
    match method {
        ControlMethod::Close => {
            let _ = host.shutdown(now_ms);
            control_stdio::response_line(
                Some(request_id),
                true,
                Some(link_view_json(&host.control_view(), plane)),
                None,
                None,
            )
        }
        ControlMethod::GetLink => control_stdio::response_line(
            Some(request_id),
            true,
            Some(link_view_json(&host.control_view(), plane)),
            None,
            None,
        ),
        ControlMethod::GetCommand(command_id) => match host.receipt(&command_id) {
            Some(receipt) => control_stdio::response_line(
                Some(request_id),
                true,
                Some(control_stdio::receipt_json(&receipt, false, wall_anchor_ms)),
                None,
                None,
            ),
            None => control_stdio::response_line(
                Some(request_id),
                false,
                None,
                Some("not_found"),
                Some("命令不存在"),
            ),
        },
        ControlMethod::Cancel(command_id) => match host.cancel(&command_id, now_ms) {
            Ok((receipt, _)) => control_stdio::response_line(
                Some(request_id),
                true,
                Some(control_stdio::receipt_json(&receipt, false, wall_anchor_ms)),
                None,
                None,
            ),
            Err(error) => {
                let (code, message) = control_stdio::cancel_error(&error);
                control_stdio::response_line(Some(request_id), false, None, Some(code), Some(&message))
            }
        },
        ControlMethod::Submit(command, key) => {
            match host.submit(control_stdio::LOCAL_PRINCIPAL, &key, command, now_ms) {
                Ok((receipt, replayed)) => control_stdio::response_line(
                    Some(request_id),
                    true,
                    Some(control_stdio::receipt_json(&receipt, replayed, wall_anchor_ms)),
                    None,
                    None,
                ),
                Err(error) => {
                    let (code, message) = control_stdio::submit_error(&error);
                    control_stdio::response_line(Some(request_id), false, None, Some(code), Some(&message))
                }
            }
        }
        _ => control_stdio::response_line(
            Some(request_id),
            false,
            None,
            Some("unknown_method"),
            Some("该方法只在 --runtime 模式可用"),
        ),
    }
}

/// 单链路 `--control-stdio` 控制视图；不经 V2 HTTP，时间字段仍为内部单调毫秒。
fn link_view_json(view: &ingest::links::host::ControlLinkView, plane: &ControlPlane) -> serde_json::Value {
    let snap = &view.snapshot;
    json!({
        "link_id": snap.link_id,
        "phase": snap.phase.as_str(),
        "auto_reconnect": snap.auto_reconnect,
        "generation": view.generation,
        "close_outcome": view.close_outcome.map(control_stdio::close_outcome_name),
        "close_accepted_at_ms": snap.close_accepted_at_ms,
        "transport_closed_at_ms": snap.transport_closed_at_ms,
        "resources_released_at_ms": snap.resources_released_at_ms,
        "observed_device_raw_hex": view.observed_device_raw_hex,
        "evidence_generation": view.evidence_generation,
        "device_online": snap.device_online,
        "protocol_confirmed": snap.protocol_confirmed,
        "reconnect": reconnect_name(snap.reconnect),
        "last_error": snap.last_error,
        "dropped_events": plane.dropped_events(),
        "merged_events": plane.merged_events(),
    })
}

fn run_host<T, F>(host: &mut LinkHost<T>, args: &CaptureArgs, start: serde_json::Value, mut open: F) -> i32
where
    T: Transport,
    F: FnMut(&str, u32) -> std::io::Result<T>,
{
    let control = if args.control_stdio {
        Some(ControlPlane::start(std::io::stdin(), std::io::stdout()))
    } else {
        None
    };
    let clock = ProcessClock::new();
    let wall_anchor_ms = clock.wall_anchor_ms();
    let mut completed = 0usize;
    let mut seen = None;
    let mut eof_exit_started: Option<Instant> = None;
    log_line(control.as_ref(), start);
    emit_link_state(host, 0, &mut seen, control.as_ref());
    loop {
        let mut now_ms = clock.monotonic_ms();
        if let Some(plane) = control.as_ref() {
            service_control(host, plane, now_ms, wall_anchor_ms);
        }
        if host.needs_transport(now_ms) {
            let Some(generation) = host.begin_open(now_ms) else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            emit_link_state(host, now_ms, &mut seen, control.as_ref());
            let (completed_ms, outcome) = time_after(&clock, || open(&args.endpoint, args.baud));
            now_ms = completed_ms;
            match outcome {
                Ok(transport) => {
                    if host.attach_open(generation, transport, now_ms) {
                        log_line(control.as_ref(), json!({"event": "opened", "t_ms": now_ms, "generation": generation}));
                    }
                }
                Err(error) => {
                    host.fail_open(generation, error.to_string(), now_ms);
                    log_line(
                        control.as_ref(),
                        json!({"event": "open_failed", "t_ms": now_ms, "generation": generation, "error": error.to_string()}),
                    );
                }
            }
            emit_link_state(host, now_ms, &mut seen, control.as_ref());
        }
        match host.drive(now_ms) {
            Ok(events) => match emit_events(
                &events,
                &mut completed,
                &EmitContext {
                    raw_dir: args.raw_dir.as_deref(),
                    upload: args.upload.as_ref(),
                    device_id: Some(args.device_id.as_str()).filter(|value| !value.is_empty()),
                    t_ms: now_ms,
                    limit: args.exit_after_complete,
                    control: control.as_ref(),
                },
            ) {
                Ok(true) => {
                    host.shutdown(now_ms);
                    emit_link_state(host, now_ms, &mut seen, control.as_ref());
                    return finish_control(control.as_ref(), 0);
                }
                Ok(false) => {}
                Err(message) => {
                    eprintln!(
                        "波形落盘失败：{message}。协议 ACK 已按设备侧完成，本次不以成功退出。请确认 --raw-dir 是可写目录。"
                    );
                    host.shutdown(now_ms);
                    emit_link_state(host, now_ms, &mut seen, control.as_ref());
                    return finish_control(control.as_ref(), 3);
                }
            },
            Err(error) => {
                log_line(
                    control.as_ref(),
                    json!({"event": "read_failed", "t_ms": now_ms, "error": error.to_string()}),
                );
            }
        }
        emit_link_state(host, now_ms, &mut seen, control.as_ref());
        let disconnected = host.runtime().snapshot().phase == LinkPhase::Disconnected;
        if control.is_none() && disconnected {
            return 0;
        }
        if let Some(plane) = control.as_ref() {
            if plane.stdin_eof() && disconnected {
                if plane.undelivered_failures() > 0 {
                    return undelivered_exit(plane);
                }
                let started = eof_exit_started.get_or_insert_with(Instant::now);
                if plane.pending_inputs() == 0 && plane.pending_outputs() == 0 {
                    return 0;
                }
                if started.elapsed() >= control_stdio::OUTPUT_DRAIN_DEADLINE {
                    return undelivered_exit(plane);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn finish_control(control: Option<&ControlPlane>, code: i32) -> i32 {
    let Some(plane) = control else {
        return code;
    };
    match plane.try_drain(control_stdio::OUTPUT_DRAIN_DEADLINE) {
        Ok(()) => code,
        Err(_) if code == 0 => undelivered_exit(plane),
        Err(left) => {
            eprintln!("控制通道退出时仍有 {left} 条输出未在期限内交付。");
            code
        }
    }
}

fn undelivered_exit(plane: &ControlPlane) -> i32 {
    let left = plane.pending_inputs() + plane.pending_outputs();
    eprintln!(
        "控制通道在 {} ms 内仍有 {left} 条请求或响应未交付，不以成功退出。",
        control_stdio::OUTPUT_DRAIN_DEADLINE.as_millis()
    );
    4
}

/// 单链路采集的发射上下文：落盘目录、登记配置、装置 ID 兜底、时钟与控制通道。
struct EmitContext<'a> {
    raw_dir: Option<&'a Path>,
    upload: Option<&'a WaveUploadConfig>,
    device_id: Option<&'a str>,
    t_ms: i64,
    limit: Option<usize>,
    control: Option<&'a ControlPlane>,
}

fn emit_events(
    events: &[RxEvent],
    completed: &mut usize,
    context: &EmitContext<'_>,
) -> Result<bool, String> {
    for event in events {
        let stored = store_completed_waveform(event, context.raw_dir);
        let digest = match stored {
            WaveformStore::Stored(digest) => Some(digest),
            WaveformStore::NotConfigured => None,
            WaveformStore::Failed(message) => {
                log_line(context.control, event_json(event, context.t_ms, None));
                return Err(message);
            }
        };
        log_line(
            context.control,
            event_json(event, context.t_ms, digest.as_ref()),
        );
        // docx 段 39：工况记录进实时库（装置 ID 优先用帧里带的，回落到链路配置）。
        if !event.working_data.is_empty() {
            ingest::status_upload::observe(
                event.device_id.as_deref().or(context.device_id),
                &event.working_data,
            );
        }
        if event.completed {
            if let (Some(config), Some(raw_digest)) = (context.upload, digest.as_deref()) {
                let outcome = register_completed_wave(
                    config,
                    event,
                    raw_digest,
                    event.device_id.as_deref().or(context.device_id),
                );
                log_line(
                    context.control,
                    register_json(&outcome, context.t_ms, raw_digest),
                );
            }
            *completed += 1;
            if context
                .limit
                .is_some_and(|value| *completed >= value)
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// 登记结果日志行。失败也必须可见，否则上层只能靠“少了一条”猜。
fn register_json(
    outcome: &Result<WaveUploadReceipt, UploadError>,
    t_ms: i64,
    raw_digest: &str,
) -> serde_json::Value {
    match outcome {
        Ok(receipt) => json!({
            "event": "wave_registered",
            "t_ms": t_ms,
            "raw_digest": raw_digest,
            "wave_id": receipt.wave_id,
        }),
        Err(error) => json!({
            "event": "wave_register_failed",
            "t_ms": t_ms,
            "raw_digest": raw_digest,
            "error": error.to_string(),
        }),
    }
}

fn register_completed_wave(
    config: &WaveUploadConfig,
    event: &RxEvent,
    raw_digest: &str,
    device_id: Option<&str>,
) -> Result<WaveUploadReceipt, UploadError> {
    let device_id = device_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| UploadError::Config("波形缺少装置 ID，无法登记".into()))?;
    config.register(&CompletedWave {
        device_id,
        packet_type: event.packet_type,
        encoding: event.encoding.unwrap_or("i16_be_single"),
        samples: &event.samples,
        sample_rate_hz: event.sample_rate_hz,
        ratio_u32: event.ratio_u32,
        gps_valid: event.gps_valid.unwrap_or(false),
        clock_text: event.clock_text.as_deref(),
        profile: profile_name(),
        raw_digest,
    })
}

fn event_json(event: &RxEvent, t_ms: i64, sha256: Option<&String>) -> serde_json::Value {
    json!({
        "event": "frame",
        "t_ms": t_ms,
        "frame_type": event.frame_type,
        "packet_type": event.packet_type,
        "frame_len": event.frame_len,
        "segment_no": event.segment_no,
        "total_segments": event.total_segments,
        "ack_hex": event.ack.as_ref().map(hex::encode_upper),
        "ack_written": event.ack_written,
        "ack_latency_us": event.ack_latency_us,
        "error_code": event.error_code,
        "completed": event.completed,
        "samples": if event.completed { event.samples.len() } else { 0 },
        "samples_sha256": sha256,
    })
}

struct RuntimeArgs {
    raw_dir: Option<PathBuf>,
    connect_timeout: Duration,
    upload: Option<WaveUploadConfig>,
}

fn parse_runtime_args(args: &[String]) -> Result<RuntimeArgs, String> {
    let mut parsed = RuntimeArgs {
        raw_dir: None,
        connect_timeout: Duration::from_secs(3),
        upload: None,
    };
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let mut value = || iter.next().cloned().ok_or(format!("{arg} 缺少参数值"));
        match arg.as_str() {
            "--runtime" | "--control-stdio" | cli::SERVE_CONTROL_FLAG => {}
            "--raw-dir" => parsed.raw_dir = Some(PathBuf::from(value()?)),
            "--connect-timeout-ms" => {
                let millis: u64 = value()?
                    .parse()
                    .map_err(|_| "--connect-timeout-ms 必须为正整数")?;
                if millis == 0 {
                    return Err("--connect-timeout-ms 必须大于 0".into());
                }
                parsed.connect_timeout = Duration::from_millis(millis);
            }
            other => return Err(format!("未知参数 {other}")),
        }
    }
    parsed.upload = resolve_upload_from_env();
    Ok(parsed)
}

type RuntimeManager = LinkManager<RuntimeTransport, ProductionOpener>;

/// 所有者没有输入时最长等待。读任务入队、读任务退出或打开任务返回会提前唤醒；控制请求最多等这么久。
const RUNTIME_IDLE_WAIT: Duration = Duration::from_millis(5);

/// 分帧过滤计数的上报节流：实时运行每 30 秒最多刷一次，避免把心跳刷满通讯日志。
const FRAME_STATS_REPORT_INTERVAL_MS: i64 = 30_000;

/// 运行模式的所有者循环：控制请求 → 生产句柄请求 → 打开结果、打开任务与逐链路驱动 → 输出。
fn run_control_service(args: RuntimeArgs) -> i32 {
    if let Err(error) = prepare_raw_dir(args.raw_dir.as_deref()) {
        eprintln!("raw_dir_unwritable: {error}");
        return 3;
    }
    let secret = match control_secret::read_control_secret() {
        Ok(value) => value,
        Err(error) => {
            let path_hint = control_secret::control_secret_path()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|_| "（路径未解析）".into());
            eprintln!(
                "控制面未启动：{}（路径 {}）。不存在时不自动生成 control.key，也无默认密钥。",
                error,
                path_hint
            );
            return 2;
        }
    };
    let bind = match control_secret::validate_control_listen_for_startup() {
        Ok(value) => value,
        Err(message) => {
            eprintln!("{message}");
            return 2;
        }
    };
    let hub = match ControlTcpHub::start(secret) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("控制面绑定 {bind} 失败: {error}");
            return 2;
        }
    };
    eprintln!("ingest 控制面监听 {bind}（JSON 行协议，不收原始帧）");
    run_runtime_with_sink(args, RuntimeControlSink::Tcp(hub))
}

enum RuntimeControlSink {
    Stdio(ControlPlane),
    Tcp(ControlTcpHub),
}

fn run_runtime(args: RuntimeArgs) -> i32 {
    if let Err(error) = prepare_raw_dir(args.raw_dir.as_deref()) {
        eprintln!("raw_dir_unwritable: {error}");
        return 3;
    }
    let plane = ControlPlane::start_runtime(std::io::stdin(), std::io::stdout());
    run_runtime_with_sink(args, RuntimeControlSink::Stdio(plane))
}

fn run_runtime_with_sink(args: RuntimeArgs, sink: RuntimeControlSink) -> i32 {
    // docx 段 227：通讯日志上报线程随运行模式启动；未配网关令牌时静默禁用。
    if ingest::link_events::install_from_env() {
        eprintln!(
            "通讯事件上报已启用（内部接口 {}）",
            ingest::link_events::REPORT_PATH
        );
    }
    // docx 段 39：装置工况（线路电流、电池、温度）实时上报；未配网关令牌时静默禁用。
    if ingest::status_upload::install_from_env() {
        eprintln!(
            "装置工况上报已启用（内部接口 {}）",
            ingest::status_upload::REPORT_PATH
        );
    }
    let (_handle, inbox) = service_channel();
    // docx 段 78：最大终端数可配置；配置非法时按默认值跑，但必须把原因打出来。
    let (max_links, warning) = ingest::links::manager::configured_max_links();
    match warning {
        Some(message) => eprintln!("{message}"),
        None => eprintln!("链路数上限 {max_links}（{}=1..=256）", ingest::links::manager::MAX_LINKS_ENV),
    }
    let mut manager: RuntimeManager = LinkManager::with_max_links(
        ProductionOpener {
            connect_timeout: args.connect_timeout,
        },
        max_links,
    );
    let clock = ProcessClock::new();
    let wall_anchor_ms = clock.wall_anchor_ms();
    let mut seen: BTreeMap<String, SeenLink> = BTreeMap::new();
    let mut frame_stats_at: Option<i64> = None;
    let mut frame_stats_seen: BTreeMap<String, protocol_core::FrameStats> = BTreeMap::new();
    let mut completed = 0usize;
    let mut eof_exit_started: Option<Instant> = None;
    push_runtime_event(&sink, json!({"event": "start", "profile": profile_name(), "mode": "runtime"}).to_string());
    loop {
        let now_ms = clock.monotonic_ms();
        service_runtime_control(&mut manager, &sink, now_ms, wall_anchor_ms);
        inbox.serve(&mut manager, now_ms, control_stdio::MAX_ACTIONS_PER_TURN);
        let results = manager.turn(now_ms);
        for note in manager.take_notes() {
            push_runtime_event(&sink, note_json(&note, now_ms).to_string());
        }
        for (link_id, result) in results {
            match result {
                Ok(events) => {
                    if let Err(message) = emit_runtime_events(
                        &link_id,
                        &events,
                        &mut completed,
                        args.raw_dir.as_deref(),
                        args.upload.as_ref(),
                        now_ms,
                        &sink,
                    ) {
                        eprintln!(
                            "波形落盘失败：{message}。协议 ACK 已按设备侧完成，本次不以成功退出。请确认 --raw-dir 是可写目录。"
                        );
                        let ids: Vec<String> = manager.links().into_iter().map(|view| view.snapshot.link_id).collect();
                        for id in ids {
                            let _ = manager.close(&id, now_ms);
                        }
                        emit_runtime_states(&manager, now_ms, &mut seen, &sink);
                        return finish_runtime_sink(&sink, 3);
                    }
                }
                Err(error) => push_runtime_event(
                    &sink,
                    json!({"event": "read_failed", "t_ms": now_ms, "link_id": link_id, "error": error.to_string()}).to_string(),
                ),
            }
        }
        emit_runtime_states(&manager, now_ms, &mut seen, &sink);
        emit_frame_stats(
            &manager,
            now_ms,
            &mut frame_stats_at,
            &mut frame_stats_seen,
            &sink,
        );
        if let RuntimeControlSink::Stdio(plane) = &sink {
            if plane.stdin_eof() && manager.quiescent() {
                if plane.undelivered_failures() > 0 {
                    return undelivered_exit(plane);
                }
                let started = eof_exit_started.get_or_insert_with(Instant::now);
                if plane.pending_inputs() == 0 && plane.pending_outputs() == 0 {
                    return 0;
                }
                if started.elapsed() >= control_stdio::OUTPUT_DRAIN_DEADLINE {
                    return undelivered_exit(plane);
                }
            }
        }
        manager.wait_for_input(RUNTIME_IDLE_WAIT);
    }
}

/// 启动前真实创建、写入并删除探针；不能仅根据权限位判断 ACL 或只读挂载。
fn prepare_raw_dir(directory: Option<&Path>) -> std::io::Result<()> {
    let Some(directory) = directory else { return Ok(()); };
    std::fs::create_dir_all(directory)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().as_nanos();
    let probe = directory.join(format!(".write-probe-{}-{nonce}", std::process::id()));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&probe)?;
    let result = file.write_all(b"fault-platform-write-check").and_then(|_| file.sync_all());
    drop(file);
    let cleanup = std::fs::remove_file(&probe);
    result.and(cleanup)
}

fn push_runtime_event(sink: &RuntimeControlSink, line: String) {
    // docx 段 227：事件照旧给控制面，同时分流一条到通讯日志上报（解析失败静默跳过）。
    ingest::link_events::observe_line(&line, None);
    match sink {
        RuntimeControlSink::Stdio(plane) => plane.push_event(line),
        RuntimeControlSink::Tcp(hub) => hub.push_event(line),
    }
}

fn finish_runtime_sink(sink: &RuntimeControlSink, code: i32) -> i32 {
    match sink {
        RuntimeControlSink::Stdio(plane) => finish_control(Some(plane), code),
        RuntimeControlSink::Tcp(_) => code,
    }
}

fn note_json(note: &LinkNote, t_ms: i64) -> serde_json::Value {
    match note {
        LinkNote::Opened { link_id, generation } => {
            json!({"event": "opened", "t_ms": t_ms, "link_id": link_id, "generation": generation})
        }
        LinkNote::OpenFailed { link_id, generation, error } => {
            json!({"event": "open_failed", "t_ms": t_ms, "link_id": link_id, "generation": generation, "error": error})
        }
        LinkNote::StaleOpen { link_id, generation, succeeded } => {
            json!({"event": "stale_open", "t_ms": t_ms, "link_id": link_id, "generation": generation, "succeeded": succeeded})
        }
    }
}

fn emit_runtime_events(
    link_id: &str,
    events: &[RxEvent],
    completed: &mut usize,
    raw_dir: Option<&Path>,
    upload: Option<&WaveUploadConfig>,
    t_ms: i64,
    sink: &RuntimeControlSink,
) -> Result<(), String> {
    for event in events {
        let (digest, failure) = match store_completed_waveform(event, raw_dir) {
            WaveformStore::Stored(digest) => (Some(digest), None),
            WaveformStore::NotConfigured => (None, None),
            WaveformStore::Failed(message) => (None, Some(message)),
        };
        let mut value = event_json(event, t_ms, digest.as_ref());
        value["link_id"] = json!(link_id);
        push_runtime_event(sink, value.to_string());
        if let Some(message) = failure {
            return Err(message);
        }
        if event.completed {
            if let (Some(config), Some(raw_digest)) = (upload, digest.as_deref()) {
                let outcome = register_completed_wave(config, event, raw_digest, link_id_hint(link_id));
                let mut line = register_json(&outcome, t_ms, raw_digest);
                line["link_id"] = json!(link_id);
                push_runtime_event(sink, line.to_string());
            }
            *completed += 1;
        }
    }
    Ok(())
}

/// 运行模式没有单装置参数，链路 ID 通常就是装置标识；空值不当作装置 ID 使用。
fn link_id_hint(link_id: &str) -> Option<&str> {
    let trimmed = link_id.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// 定期把逐链路的分帧过滤计数报给控制面与通讯日志（docx 段 42）。
///
/// 只在计数变化时上报，且 30 秒最多一次：帧头丢失与校验码不符是低频事实，
/// 不需要每拍刷。计数是累计值，报表侧按链路取最新一条即净计数。
fn emit_frame_stats(
    manager: &RuntimeManager,
    now_ms: i64,
    last_at: &mut Option<i64>,
    seen: &mut BTreeMap<String, protocol_core::FrameStats>,
    sink: &RuntimeControlSink,
) {
    let due = match *last_at {
        Some(at) => now_ms.saturating_sub(at) >= FRAME_STATS_REPORT_INTERVAL_MS,
        None => true,
    };
    if !due {
        return;
    }
    *last_at = Some(now_ms);
    for (link_id, stats) in manager.frame_stats() {
        if seen.get(&link_id).copied() == Some(stats) {
            continue;
        }
        seen.insert(link_id.clone(), stats);
        push_runtime_event(
            sink,
            json!({
                "event": "frame_stats",
                "link_id": link_id,
                // 与 link_state 一致：通讯日志按串口/TCP 分类（docx 段 227）。
                "transport": manager
                    .config(&link_id)
                    .map(|config| config.transport.as_str())
                    .unwrap_or("unknown"),
                "t_ms": now_ms,
                "bytes_in": stats.bytes_in,
                "frames_ok": stats.frames_ok,
                "checksum_failures": stats.checksum_failures,
                "resyncs": stats.resyncs,
                "desync_bytes": stats.desync_bytes,
                "overflows": stats.overflows,
            })
            .to_string(),
        );
    }
}

fn emit_runtime_states(
    manager: &RuntimeManager,
    t_ms: i64,
    seen: &mut BTreeMap<String, SeenLink>,
    sink: &RuntimeControlSink,
) {
    for view in manager.links() {
        let snap = &view.snapshot;
        let next_attempt_at_ms = manager
            .runtime(&snap.link_id)
            .and_then(|runtime| runtime.next_attempt_at_ms());
        let current = SeenLink {
            phase: snap.phase.as_str().to_string(),
            generation: view.generation,
            reconnect: reconnect_name(snap.reconnect).to_string(),
            next_attempt_at_ms,
            error: snap.last_error.clone(),
        };
        if seen.get(&snap.link_id) == Some(&current) {
            continue;
        }
        push_runtime_event(
            sink,
            json!({
                "event": "link_state",
                "link_id": snap.link_id,
                // docx 段 227：通讯日志按串口/TCP 分类，这里把链路类型一起带出去。
                "transport": manager
                    .config(&snap.link_id)
                    .map(|config| config.transport.as_str())
                    .unwrap_or("unknown"),
                "phase": snap.phase.as_str(),
                "generation": current.generation,
                "t_ms": t_ms,
                "error": snap.last_error,
                "reconnect": current.reconnect,
                "next_attempt_at_ms": next_attempt_at_ms,
                "wait_ms": next_attempt_at_ms.map(|due| due.saturating_sub(t_ms)),
                "device_online": snap.device_online,
                "protocol_confirmed": snap.protocol_confirmed,
            })
            .to_string(),
        );
        seen.insert(snap.link_id.clone(), current);
    }
}

fn service_runtime_control(
    manager: &mut RuntimeManager,
    sink: &RuntimeControlSink,
    now_ms: i64,
    wall_anchor_ms: Option<i64>,
) {
    for _ in 0..control_stdio::MAX_ACTIONS_PER_TURN {
        let polled = match sink {
            RuntimeControlSink::Stdio(plane) => plane.poll_action().map(|item| (String::new(), item)),
            RuntimeControlSink::Tcp(hub) => hub.poll_action(),
        };
        let Some((connection_id, item)) = polled else {
            break;
        };
        let line = match item {
            Incoming::Rejected { request_id, code, message } => control_stdio::response_line(
                request_id.as_deref(),
                false,
                None,
                Some(code),
                Some(&message),
            ),
            Incoming::Request { request_id, method } => apply_runtime_control(
                manager,
                sink,
                &request_id,
                method,
                now_ms,
                wall_anchor_ms,
            ),
        };
        match sink {
            RuntimeControlSink::Stdio(plane) => plane.push_response(line),
            RuntimeControlSink::Tcp(hub) => hub.push_response(&connection_id, line),
        }
    }
}

fn link_failure(request_id: &str, error: &LinkError) -> String {
    control_stdio::response_line(Some(request_id), false, None, Some(error.code), Some(&error.message))
}

fn ok_line(request_id: &str, result: serde_json::Value) -> String {
    control_stdio::response_line(Some(request_id), true, Some(result), None, None)
}

fn not_found_line(request_id: &str, message: &str) -> String {
    control_stdio::response_line(Some(request_id), false, None, Some("not_found"), Some(message))
}

fn runtime_link_view(
    manager: &RuntimeManager,
    view: &ingest::links::host::ControlLinkView,
    wall_anchor_ms: Option<i64>,
) -> serde_json::Value {
    let config = manager
        .config(&view.snapshot.link_id)
        .cloned()
        .unwrap_or_else(|| LinkConfig::serial("", "", ""));
    let mut value = openapi::link_view_json(view, &config, wall_anchor_ms);
    // 运行模式控制面在 V2 链路视图之外再保留主管内部事实：代次与关闭结果是这台进程
    // 真实观察到的东西，单链路视图一直带着它们。api 的 normalize_link_view 只挑 OAS
    // 字段，多余键不会出现在 HTTP 响应里，因此不破坏 LinkView 的 additionalProperties。
    // 时间字段这里同时给出 OAS 字符串（`link_view_json` 按墙钟锚点算好的）与内部毫秒值：
    // 单链路模式一直只给毫秒，控制面消费方（测试、诊断脚本）按毫秒判定；api 侧 HTTP 以
    // OAS 字符串为准，收到两形态也接受（见 `links_v2.rs` 的 `oas_http_datetime`）。
    value["generation"] = json!(view.generation);
    value["evidence_generation"] = json!(view.evidence_generation);
    value["close_outcome"] = match view.close_outcome {
        Some(outcome) => json!(control_stdio::close_outcome_name(outcome)),
        None => serde_json::Value::Null,
    };
    let snap = &view.snapshot;
    value["close_accepted_at_ms"] = json!(snap.close_accepted_at_ms);
    value["transport_closed_at_ms"] = json!(snap.transport_closed_at_ms);
    value["resources_released_at_ms"] = json!(snap.resources_released_at_ms);
    value["observed_device_raw_hex"] = json!(view.observed_device_raw_hex);
    value
}

fn apply_runtime_control(
    manager: &mut RuntimeManager,
    _sink: &RuntimeControlSink,
    request_id: &str,
    method: ControlMethod,
    now_ms: i64,
    wall_anchor_ms: Option<i64>,
) -> String {
    let view_of = |manager: &RuntimeManager, link_id: &str| {
        manager
            .link(link_id)
            .map(|view| runtime_link_view(manager, &view, wall_anchor_ms))
    };
    match method {
        ControlMethod::ListLinkPorts => {
            let held_keys = manager.occupied_serial_ports();
            let held_endpoints = manager.held_serial_endpoints();
            let listed = ports::list_ports_with_held(&held_keys, &held_endpoints, &[]);
            ok_line(
                request_id,
                json!({
                    "ports": listed
                        .iter()
                        .map(|(port, held)| openapi::port_json(port, *held))
                        .collect::<Vec<_>>(),
                }),
            )
        }
        ControlMethod::ListLinks => {
            let links: Vec<_> = manager
                .links()
                .iter()
                .map(|view| runtime_link_view(manager, view, wall_anchor_ms))
                .collect();
            let water = manager.queue_high_water();
            ok_line(
                request_id,
                json!({
                    "links": links,
                    // docx 段 78：把生效的终端数上限一并报给 API/界面。
                    "max_links": manager.max_links(),
                    "read_tasks": manager.read_tasks(),
                    "read_tasks_live": live_read_tasks(),
                    "read_queue_high_water_bytes": water.bytes,
                    "read_queue_high_water_chunks": water.chunks,
                }),
            )
        }
        ControlMethod::Create(create) => {
            let RuntimeCreate { config, framing } = *create;
            if let Err(error) = framing.validate() {
                return link_failure(request_id, &error);
            }
            match manager.create(config, now_ms) {
                Ok(snapshot) => match view_of(manager, &snapshot.link_id) {
                    Some(view) => ok_line(request_id, view),
                    None => not_found_line(request_id, "链路不存在"),
                },
                Err(error) => link_failure(request_id, &error),
            }
        }
        ControlMethod::OpenLink(link_id) => match manager.open(&link_id, now_ms) {
            Ok((_, outcome)) => {
                let mut view = view_of(manager, &link_id).unwrap_or_default();
                view["open_outcome"] = json!(outcome.as_str());
                ok_line(request_id, view)
            }
            Err(error) => link_failure(request_id, &error),
        },
        ControlMethod::CloseLink(link_id) => match manager.close(&link_id, now_ms) {
            Ok((snapshot, outcome)) => {
                let Some(mut current) = manager.link(&link_id) else {
                    return not_found_line(request_id, "链路不存在");
                };
                current.snapshot = snapshot;
                current.close_outcome = Some(outcome);
                ok_line(
                    request_id,
                    runtime_link_view(manager, &current, wall_anchor_ms),
                )
            }
            Err(error) => link_failure(request_id, &error),
        },
        ControlMethod::GetLinkById(link_id) => match view_of(manager, &link_id) {
            Some(view) => ok_line(request_id, view),
            None => link_failure(
                request_id,
                &LinkError::new(link_error_code::LINK_NOT_FOUND, "链路不存在"),
            ),
        },
        ControlMethod::SubmitTo {
            link_id,
            command,
            idempotency_key,
            principal,
        } => {
            let request = SubmitRequest {
                link_id,
                principal,
                idempotency_key,
                command,
            };
            match manager.submit(request, now_ms) {
                Ok((receipt, replayed)) => ok_line(
                    request_id,
                    control_stdio::receipt_json(&receipt, replayed, wall_anchor_ms),
                ),
                Err(error) => {
                    let (code, message) = control_stdio::submit_error(&error);
                    control_stdio::response_line(Some(request_id), false, None, Some(code), Some(&message))
                }
            }
        }
        ControlMethod::GetCommand(command_id) => match manager.receipt(&command_id) {
            Some(receipt) => ok_line(
                request_id,
                control_stdio::receipt_json(&receipt, false, wall_anchor_ms),
            ),
            None => not_found_line(request_id, "命令不存在"),
        },
        ControlMethod::GetCommandOn { link_id, command_id } => match manager.receipt(&command_id) {
            Some(receipt) if receipt.link_id == link_id => ok_line(
                request_id,
                control_stdio::receipt_json(&receipt, false, wall_anchor_ms),
            ),
            _ => not_found_line(request_id, "命令不存在"),
        },
        ControlMethod::Cancel(command_id) => match manager.cancel(&command_id, now_ms) {
            Ok((receipt, _)) => ok_line(
                request_id,
                control_stdio::receipt_json(&receipt, false, wall_anchor_ms),
            ),
            Err(error) => {
                let (code, message) = control_stdio::cancel_error(&error);
                control_stdio::response_line(Some(request_id), false, None, Some(code), Some(&message))
            }
        },
        ControlMethod::CancelOn { link_id, command_id } => {
            if manager.receipt(&command_id).is_none_or(|receipt| receipt.link_id != link_id) {
                return not_found_line(request_id, "命令不存在");
            }
            match manager.cancel(&command_id, now_ms) {
                Ok((receipt, _)) => ok_line(
                    request_id,
                    control_stdio::receipt_json(&receipt, false, wall_anchor_ms),
                ),
                Err(error) => {
                    let (code, message) = control_stdio::cancel_error(&error);
                    control_stdio::response_line(Some(request_id), false, None, Some(code), Some(&message))
                }
            }
        }
        _ => control_stdio::response_line(
            Some(request_id),
            false,
            None,
            Some("unknown_method"),
            Some("该方法只在单链路模式可用"),
        ),
    }
}

/// 旧 TCP 原始帧服务同时处理的连接上限。
///
/// 缺省取 1024：需求目标是 1000 台装置同时在线，缺省若低于 1000，集中上报的瞬间会有一批连接
/// 被直接关掉（表现为装置侧「连上就断」）。1024 与接入护栏的上限口径一致，同时把慢连接挡在外面；
/// 单连接最多攒 1MB 原始帧，1024 条连接的最坏内存占用约 1GB，实际报文远小于此。
const LEGACY_MAX_CONNECTIONS_ENV: &str = "FAULT_PLATFORM_LEGACY_MAX_CONNECTIONS";
const LEGACY_DEFAULT_MAX_CONNECTIONS: usize = 1024;
const LEGACY_MIN_MAX_CONNECTIONS: usize = 8;
/// 异步任务模型的实际上限：4096 是线程模型的现实上限，一连接一任务后可以再高一档。
const LEGACY_MAX_MAX_CONNECTIONS: usize = 20_000;
/// 单次读的空闲上限，缺省与线程版的 `set_read_timeout(2s)` 一致。
///
/// 现场装置的上报周期可能大于 2 秒（例如 5 秒一次的心跳），这时可以调大，
/// 避免平台把「正在等下一次上报」误判成「这一批已经发完」。
const LEGACY_IDLE_TIMEOUT_ENV: &str = "FAULT_PLATFORM_LEGACY_IDLE_TIMEOUT_MS";
const LEGACY_DEFAULT_IDLE_TIMEOUT_MS: u64 = 2_000;
const LEGACY_MIN_IDLE_TIMEOUT_MS: u64 = 200;
const LEGACY_MAX_IDLE_TIMEOUT_MS: u64 = 60_000;
/// 旧 TCP 通道的波形落盘目录；未设置时只回 ACK、不落盘（与安装前的行为一致）。
///
/// 设备经公网 9000 上报的波形要进分布式后台，必须同时满足「落盘目录可写」
/// 与「`WaveUploadConfig::resolve` 能拿到网关令牌」，两者缺一时日志会给出原因。
const LEGACY_RAW_DIR_ENV: &str = "FAULT_PLATFORM_RAW_DIR";

/// 解析空闲阈值：缺省/非法回落 2 秒，越界夹到 [200, 60000]。
fn parse_legacy_idle_timeout(raw: Option<&str>) -> u64 {
    raw.map(str::trim)
        .and_then(|value| value.parse::<u64>().ok())
        .map(|value| value.clamp(LEGACY_MIN_IDLE_TIMEOUT_MS, LEGACY_MAX_IDLE_TIMEOUT_MS))
        .unwrap_or(LEGACY_DEFAULT_IDLE_TIMEOUT_MS)
}
/// 单条连接最多攒多少字节，超过就先处理（与线程版一致）。
const LEGACY_MAX_BUFFER_BYTES: usize = 1024 * 1024;

/// 解析连接上限：缺省 1024，非法值回落缺省，超范围夹到边界（与 api 的护栏口径一致）。
fn parse_legacy_max_connections(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .map(|value| value.clamp(LEGACY_MIN_MAX_CONNECTIONS, LEGACY_MAX_MAX_CONNECTIONS))
        .unwrap_or(LEGACY_DEFAULT_MAX_CONNECTIONS)
}

/// 处理一条原始帧连接：读到空闲超时/EOF 后解析并回写应答；返回（事件数, 回写字节数）。
/// 单条装置连接的处理：攒字节 → 解析 → 把 ACK 回写 → 关闭。
///
/// 与线程版语义一致：每次读最多等 2 秒空闲，攒够 1 MB 立即处理，处理完就断开。
/// 区别只在「等待是异步的」——4000 条连接从 4000 个 OS 线程降为 4000 个任务。
async fn handle_legacy_connection(
    mut stream: tokio::net::TcpStream,
    idle_timeout_ms: u64,
    raw_dir: Option<PathBuf>,
    upload: Option<WaveUploadConfig>,
) -> (usize, usize, usize) {
    // 每个连接一条长活会话：分帧缓存与序列上下文都挂在会话里，
    // 这样「读到一小块 → 立刻解析 → 立刻回 ACK」是安全的（不会丢掉半帧），
    // ACK 延迟从原来的「等空闲判定 2 秒」降到毫秒级。
    let mut session = ingest::IngestSession::new("legacy-tcp");
    let mut chunk = [0u8; 4096];
    let mut events_total = 0usize;
    let mut completed_total = 0usize;
    let mut written_total = 0usize;
    let mut now_ms: i64 = 0;
    loop {
        match tokio::time::timeout(
            std::time::Duration::from_millis(idle_timeout_ms),
            tokio::io::AsyncReadExt::read(&mut stream, &mut chunk),
        )
        .await
        {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                now_ms += 1;
                let mut reply: Vec<u8> = Vec::new();
                match session.on_bytes(&chunk[..n], now_ms, &mut reply) {
                    Ok(events) => {
                        events_total += events.len();
                        completed_total +=
                            persist_legacy_events(&events, raw_dir.as_deref(), upload.as_ref());
                    }
                    Err(error) => {
                        eprintln!("解析旧 TCP 报文失败: {error}");
                        break;
                    }
                }
                if !reply.is_empty() {
                    if let Err(error) =
                        tokio::io::AsyncWriteExt::write_all(&mut stream, &reply).await
                    {
                        eprintln!("回写 ACK 失败: {error}");
                        break;
                    }
                    let _ = tokio::io::AsyncWriteExt::flush(&mut stream).await;
                    written_total += reply.len();
                }
            }
            Ok(Err(_)) => break,
            // 空闲超时：与线程版的读超时一致，已解析的帧早已回包，这里只是收尾。
            Err(_) => break,
        }
    }
    (events_total, completed_total, written_total)
}

/// 旧 TCP 通道同样要落盘登记：设备经 9000 上报的波形只有写进 raw 目录
/// 并登记到平台后，分布式后台的波形列表才看得到。失败只记日志——
/// 此时 ACK 已写给设备，不能让一个落盘错误把整条连接判死。
fn persist_legacy_events(
    events: &[RxEvent],
    raw_dir: Option<&Path>,
    upload: Option<&WaveUploadConfig>,
) -> usize {
    let mut completed = 0usize;
    for event in events {
        let digest = match store_completed_waveform(event, raw_dir) {
            WaveformStore::Stored(digest) => Some(digest),
            WaveformStore::NotConfigured => None,
            WaveformStore::Failed(message) => {
                eprintln!("波形落盘失败: {message}");
                None
            }
        };
        if !event.completed {
            continue;
        }
        completed += 1;
        if let (Some(config), Some(raw_digest)) = (upload, digest.as_deref()) {
            let device_id = event
                .device_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty());
            if let Err(error) = register_completed_wave(config, event, raw_digest, device_id) {
                eprintln!("波形登记失败: {error}");
            }
        }
    }
    completed
}

fn run_tcp() -> i32 {
    let bind = std::env::var("FAULT_PLATFORM_LEGACY_TCP_BIND")
        .unwrap_or_else(|_| "127.0.0.1:18445".into());
    if bind.contains("18444") {
        eprintln!("旧 TCP 原始帧服务不能占用 18444（控制面专用）。请调整 FAULT_PLATFORM_LEGACY_TCP_BIND。");
        return 2;
    }
    let max_connections = parse_legacy_max_connections(
        std::env::var(LEGACY_MAX_CONNECTIONS_ENV).ok().as_deref(),
    );
    let idle_timeout_ms = parse_legacy_idle_timeout(
        std::env::var(LEGACY_IDLE_TIMEOUT_ENV).ok().as_deref(),
    );
    // 波形落盘目录与登记配置：与 runtime 模式同一套约定，缺省时只做协议应答。
    let raw_dir = std::env::var(LEGACY_RAW_DIR_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    if let Err(error) = prepare_raw_dir(raw_dir.as_deref()) {
        eprintln!("raw_dir_unwritable: {error}");
        return 3;
    }
    let upload = match WaveUploadConfig::resolve(WaveUploadOverrides::default()) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("波形上传配置无效，旧 TCP 通道只做协议应答: {error}");
            None
        }
    };
    println!(
        "fault-platform-ingest profile={} serial={:?}",
        profile_name(),
        list_serial_ports()
    );
    // 一连接一任务：连接数不再受 OS 线程栈限制，一万条连接也只有十几个线程。
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("legacy-tcp")
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("创建异步运行时失败: {error}");
            return 2;
        }
    };
    runtime.block_on(serve_legacy_tcp(
        bind,
        max_connections,
        idle_timeout_ms,
        raw_dir,
        upload,
    ))
}

async fn serve_legacy_tcp(
    bind: String,
    max_connections: usize,
    idle_timeout_ms: u64,
    raw_dir: Option<PathBuf>,
    upload: Option<WaveUploadConfig>,
) -> i32 {
    println!(
        "旧 TCP 原始帧监听 {bind}（并发连接上限 {max_connections}，空闲判定 {idle_timeout_ms} 毫秒）。18444 仅用于 JSON 控制面。"
    );
    let listener = match tokio::net::TcpListener::bind(&bind).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("绑定 {bind} 失败: {error}");
            return 2;
        }
    };
    let active = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    loop {
        let (stream, _peer) = match listener.accept().await {
            Ok(pair) => pair,
            Err(error) => {
                eprintln!("accept {error}");
                continue;
            }
        };
        let in_use = active.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if in_use > max_connections {
            active.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            eprintln!("连接数已达上限 {max_connections}，拒绝新连接");
            drop(stream);
            continue;
        }
        let counter = std::sync::Arc::clone(&active);
        let raw_dir = raw_dir.clone();
        let upload = upload.clone();
        tokio::spawn(async move {
            let (events, completed, written) =
                handle_legacy_connection(stream, idle_timeout_ms, raw_dir, upload).await;
            let remaining = counter.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) - 1;
            println!("events {events} completed {completed} reply_bytes {written} active {remaining}");
        });
    }
}

struct SliceSource {
    data: Vec<u8>,
    offset: usize,
}

impl ingest::ByteSource for SliceSource {
    fn available(&self) -> usize {
        0
    }
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.offset >= self.data.len() {
            return Ok(0);
        }
        let n = buf.len().min(self.data.len() - self.offset);
        buf[..n].copy_from_slice(&self.data[self.offset..self.offset + n]);
        self.offset += n;
        Ok(n)
    }
    fn exhausted(&self) -> bool {
        self.offset >= self.data.len()
    }
}

#[cfg(test)]
mod legacy_tcp_tests {
    use super::{parse_legacy_idle_timeout, parse_legacy_max_connections};

    #[test]
    fn 缺省连接上限是一千零二十四() {
        assert_eq!(parse_legacy_max_connections(None), 1024);
        assert_eq!(parse_legacy_max_connections(Some("")), 1024);
        assert_eq!(parse_legacy_max_connections(Some("abc")), 1024);
    }

    #[test]
    fn 上限按范围夹值() {
        assert_eq!(parse_legacy_max_connections(Some("64")), 64);
        assert_eq!(parse_legacy_max_connections(Some("1")), 8, "低于下限夹到 8");
        assert_eq!(
            parse_legacy_max_connections(Some("99999")),
            20_000,
            "高于上限夹到 20000"
        );
        assert_eq!(
            parse_legacy_max_connections(Some(" 128 ")),
            128,
            "两侧空白要被忽略"
        );
    }

    #[test]
    fn 空闲阈值可配且越界夹值() {
        assert_eq!(parse_legacy_idle_timeout(None), 2_000);
        assert_eq!(parse_legacy_idle_timeout(Some("abc")), 2_000);
        assert_eq!(parse_legacy_idle_timeout(Some("1")), 200);
        assert_eq!(parse_legacy_idle_timeout(Some("999999")), 60_000);
        assert_eq!(parse_legacy_idle_timeout(Some(" 5000 ")), 5_000);
    }
}

#[cfg(test)]
mod timing_tests {
    use super::*;

    #[test]
    fn 阻塞打开结束后才取样() {
        let clock = ProcessClock::new();
        let (t_ms, message) = time_after(&clock, || {
            std::thread::sleep(Duration::from_millis(120));
            "open-finished"
        });
        assert_eq!(message, "open-finished");
        assert!(t_ms >= 100, "打开耗时必须出现在完成时刻，实际 {t_ms}");
    }
}
