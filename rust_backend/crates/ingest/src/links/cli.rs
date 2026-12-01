//! `fault-platform-ingest` 的启动模式裁决。
//!
//! 无参数打印用法并返回非零，不监听端口。
//! 旧 TCP 服务端只在显式 `--legacy-tcp-server` 下启用。

pub const LEGACY_TCP_SERVER_FLAG: &str = "--legacy-tcp-server";
pub const SERVE_CONTROL_FLAG: &str = "--serve-control";

pub const USAGE: &str = "用法:
  fault-platform-ingest --help
  fault-platform-ingest --list-ports
  fault-platform-ingest --serve-control [--connect-timeout-ms 3000] [--raw-dir DIR]
  fault-platform-ingest --serial <PORT> [--baud 115200] [--device-id ID] [--raw-dir DIR] [--exit-after-complete N] [--control-stdio]
  fault-platform-ingest --tcp <HOST:PORT> [--connect-timeout-ms 3000] [--device-id ID] [--raw-dir DIR] [--exit-after-complete N] [--control-stdio]
  fault-platform-ingest --legacy-tcp-server
  fault-platform-ingest --runtime --control-stdio [--connect-timeout-ms 3000] [--raw-dir DIR]
无参数不监听端口。--tcp 是客户端，不是旧监听。生产控制面为 --serve-control（127.0.0.1:18444 JSON）。
波形入库上传走环境变量（不加命令行参数）：
  FAULT_PLATFORM_API_URL  平台 API 基址，默认 http://127.0.0.1:18443
  GATEWAY_API_TOKEN       网关令牌明文（优先级最高）
  GATEWAY_TOKEN_PATH      网关令牌文件路径；未设置时用 <FAULT_PLATFORM_DB 父目录>/gateway.token
  令牌缺失时只落盘、不登记，并在日志里说明原因。";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestMode {
    Help,
    ListPorts,
    Serial,
    TcpClient,
    LegacyTcpServer,
    /// 启动时没有链路，经 stdio 在运行中创建、打开、关闭。
    Runtime,
    /// 生产模式：127.0.0.1:18444 JSON 控制面 + 运行时链路管理。
    ServeControl,
    /// 无参数：打印用法并以非零退出，不监听任何端口。
    Usage,
    /// 未知参数或互斥模式同时出现。调用方必须非零退出，不得打开端口。
    Rejected(&'static str),
}

/// 统一启动裁决。`main` 只根据这个结果分支。
pub fn select_mode(args: &[String]) -> IngestMode {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        return IngestMode::Help;
    }
    if args.is_empty() {
        return IngestMode::Usage;
    }
    let legacy = args.iter().any(|arg| arg == LEGACY_TCP_SERVER_FLAG);
    let list = args.iter().any(|arg| arg == "--list-ports");
    let serial = args.iter().any(|arg| arg == "--serial");
    let tcp = args.iter().any(|arg| arg == "--tcp");
    let runtime = args.iter().any(|arg| arg == "--runtime");
    let serve = args.iter().any(|arg| arg == SERVE_CONTROL_FLAG);
    let selected = usize::from(legacy)
        + usize::from(list)
        + usize::from(serial)
        + usize::from(tcp)
        + usize::from(runtime)
        + usize::from(serve);
    if selected > 1 {
        return IngestMode::Rejected("参数冲突");
    }
    if runtime {
        return match runtime_flags_accepted(args) {
            Ok(()) => IngestMode::Runtime,
            Err(message) => IngestMode::Rejected(message),
        };
    }
    if serve {
        return match serve_control_flags_accepted(args) {
            Ok(()) => IngestMode::ServeControl,
            Err(message) => IngestMode::Rejected(message),
        };
    }
    if legacy {
        if args.len() != 1 {
            return IngestMode::Rejected("参数冲突");
        }
        return IngestMode::LegacyTcpServer;
    }
    if list {
        if args.len() != 1 {
            return IngestMode::Rejected("参数冲突");
        }
        return IngestMode::ListPorts;
    }
    if serial {
        return match serial_flags_accepted(args) {
            Ok(()) => IngestMode::Serial,
            Err(message) => IngestMode::Rejected(message),
        };
    }
    if tcp {
        return match tcp_flags_accepted(args) {
            Ok(()) => IngestMode::TcpClient,
            Err(message) => IngestMode::Rejected(message),
        };
    }
    IngestMode::Rejected("未知参数")
}

/// 帮助为 0；无参数、冲突和未知参数为 2。串口与旧服务端的进程退出由各自运行路径决定。
pub fn mode_exit_code(mode: IngestMode) -> Option<i32> {
    match mode {
        IngestMode::Help | IngestMode::ListPorts => Some(0),
        IngestMode::Usage | IngestMode::Rejected(_) => Some(2),
        IngestMode::Serial
        | IngestMode::TcpClient
        | IngestMode::LegacyTcpServer
        | IngestMode::Runtime
        | IngestMode::ServeControl => None,
    }
}

fn serve_control_flags_accepted(args: &[String]) -> Result<(), &'static str> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            SERVE_CONTROL_FLAG => {}
            "--connect-timeout-ms" | "--raw-dir" => {
                let Some(value) = iter.next() else {
                    return Err("参数缺少值");
                };
                if value.is_empty() || value.starts_with('-') {
                    return Err("参数缺少值");
                }
            }
            _ => return Err("未知参数"),
        }
    }
    Ok(())
}

fn runtime_flags_accepted(args: &[String]) -> Result<(), &'static str> {
    let mut control = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--runtime" => {}
            "--control-stdio" => control = true,
            "--connect-timeout-ms" | "--raw-dir" => {
                let Some(value) = iter.next() else {
                    return Err("参数缺少值");
                };
                if value.is_empty() || value.starts_with('-') {
                    return Err("参数缺少值");
                }
            }
            _ => return Err("未知参数"),
        }
    }
    if !control {
        return Err("--runtime 需要 --control-stdio");
    }
    Ok(())
}

fn serial_flags_accepted(args: &[String]) -> Result<(), &'static str> {
    let mut saw_port = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--control-stdio" => {}
            "--serial" | "--baud" | "--device-id" | "--raw-dir" | "--exit-after-complete" => {
                let Some(value) = iter.next() else {
                    return Err("参数缺少值");
                };
                if value.is_empty() || value.starts_with('-') {
                    return Err("参数缺少值");
                }
                if arg == "--serial" {
                    saw_port = true;
                }
            }
            _ => return Err("未知参数"),
        }
    }
    if !saw_port {
        return Err("--serial 需要串口名");
    }
    Ok(())
}

fn tcp_flags_accepted(args: &[String]) -> Result<(), &'static str> {
    let mut saw_endpoint = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--control-stdio" => {}
            "--tcp"
            | "--connect-timeout-ms"
            | "--device-id"
            | "--raw-dir"
            | "--exit-after-complete" => {
                let Some(value) = iter.next() else {
                    return Err("参数缺少值");
                };
                if value.is_empty() || value.starts_with('-') {
                    return Err("参数缺少值");
                }
                if arg == "--tcp" {
                    saw_endpoint = true;
                }
            }
            _ => return Err("未知参数"),
        }
    }
    if !saw_endpoint {
        return Err("--tcp 需要 HOST:PORT");
    }
    Ok(())
}
