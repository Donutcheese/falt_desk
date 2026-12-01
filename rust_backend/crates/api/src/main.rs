use std::io::{self, IsTerminal, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

/// `init-control-key`：密钥文件已存在（安装脚本专用，勿改数值）。
const EXIT_INIT_CONTROL_KEY_EXISTS: u8 = 3;

use api::{
    default_admin::DEFAULT_ADMIN_PASSWORD, emit_dev_static_tokens_warning, init_control_key_at,
    platform_log::PlatformLogWriter, random_control_secret, router,
    warn_dev_static_tokens_misconfigured, AppState, InitControlKeyError,
};
use persistence::{AutoCreateAdminResult, Store};

#[tokio::main]
async fn main() -> ExitCode {
    let mut args = std::env::args();
    let _program = args.next();
    match args.next().as_deref() {
        None | Some("serve") => serve().await,
        Some("migration-preview") => {
            match open_configured_store(&configured_data_path(), false).await {
                Ok(store) => match store.preview_migration("local-cli").await {
                    Ok(preview) => {
                        println!("{preview}");
                        ExitCode::SUCCESS
                    }
                    Err(_) => {
                        eprintln!("迁移预览失败");
                        ExitCode::from(1)
                    }
                },
                Err(_) => {
                    eprintln!("数据库配置不可用");
                    ExitCode::from(1)
                }
            }
        }
        Some("init-schema") => match open_configured_store(&configured_data_path(), true).await {
            Ok(_) => {
                println!("数据库结构已初始化");
                ExitCode::SUCCESS
            }
            Err(error) => {
                // 现场只看到「初始化失败」时无法定位，这里把底层原因打出来（不含连接串）。
                eprintln!("数据库结构初始化失败，请检查迁移账号和配置：{error}");
                ExitCode::from(1)
            }
        },
        Some("bootstrap-admin") => bootstrap_admin_cmd(parse_db_flag(&mut args)).await,
        Some("init-control-key") => init_control_key_cmd(parse_init_control_key_args(&mut args)),
        Some("init-gateway-token") => init_gateway_token_cmd(parse_gateway_token_args(&mut args)),
        Some("drill-restore") => drill_restore_cmd(&mut args).await,
        Some(unknown) => {
            eprintln!("未知子命令: {unknown}");
            eprintln!("用法: fault-platform-api [serve]");
            eprintln!("      fault-platform-api bootstrap-admin [--db <路径>]");
            eprintln!(
                "      fault-platform-api init-control-key --key-path <路径> [--service-account <账户或SID>]"
            );
            eprintln!(
                "      fault-platform-api init-gateway-token [--path <路径>] [--service-account <账户或SID>] [--force]"
            );
            eprintln!(
                "      fault-platform-api drill-restore --from <备份.json|备份.sqlite> --to <目标.sqlite>"
            );
            ExitCode::from(2)
        }
    }
}

/// `drill-restore`：把一份备份物化成独立 SQLite 副本并回读行数自校验，用于定期演练「备份能不能恢复」。
async fn drill_restore_cmd(args: &mut std::env::Args) -> ExitCode {
    let mut from: Option<String> = None;
    let mut to: Option<String> = None;
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--from" => from = args.next(),
            "--to" => to = args.next(),
            other => {
                eprintln!("未知参数: {other}");
                return ExitCode::from(2);
            }
        }
    }
    let (Some(from), Some(to)) = (from, to) else {
        eprintln!(
            "用法: fault-platform-api drill-restore --from <备份.json|备份.sqlite> --to <目标.sqlite>"
        );
        return ExitCode::from(2);
    };
    match persistence::drill_restore(
        std::path::Path::new(&from),
        std::path::Path::new(&to),
    )
    .await
    {
        Ok(report) => {
            let ok = report["ok"].as_bool().unwrap_or(false);
            println!("{report}");
            if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(error) => {
            eprintln!("恢复演练失败：{error}");
            ExitCode::from(1)
        }
    }
}

fn configured_data_path() -> PathBuf {
    std::env::var("FAULT_PLATFORM_DB")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("database_gui/.runtime/platform.sqlite"))
}

async fn open_configured_store(
    db: &std::path::Path,
    initialize: bool,
) -> persistence::StoreResult<Store> {
    let url = match std::env::var("FAULT_PLATFORM_DATABASE_URL_FILE") {
        Ok(path) => Some(
            std::fs::read_to_string(path)
                .map_err(|_| persistence::StoreError::Message("读取数据库配置失败".into()))?,
        ),
        Err(_) => std::env::var("DATABASE_URL").ok(),
    };
    match url {
        Some(url) if !url.trim().is_empty() => Store::connect_mariadb(url.trim(), initialize).await,
        Some(_) => Err(persistence::StoreError::Message("数据库配置为空".into())),
        None => Store::connect(db).await,
    }
}

async fn serve() -> ExitCode {
    let db = configured_data_path();
    let store = match open_configured_store(&db, false).await {
        Ok(store) => store,
        Err(_) => {
            eprintln!("打开数据库失败，请检查数据库配置、服务及结构版本");
            return ExitCode::from(1);
        }
    };

    let platform_log = match PlatformLogWriter::open(&db) {
        Ok(writer) => writer,
        Err(error) => {
            eprintln!("初始化日志目录失败: {error}");
            return ExitCode::from(1);
        }
    };
    api::platform_log::spawn_daily_log_cleanup(platform_log.clone());

    let env_filter =
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    api::platform_tracing::init_platform_tracing(platform_log.clone(), env_filter);
    warn_dev_static_tokens_misconfigured();
    emit_dev_static_tokens_warning();

    let gateway_path = api::gateway_token_path(&db);
    if !gateway_path.is_file() {
        tracing::warn!(
            "未找到网关令牌 {}：内部入库接口会拒绝全部请求，采集侧波形无法登记。需要登记时执行 fault-platform-api init-gateway-token 生成后重启服务",
            gateway_path.display()
        );
    }

    match store
        .try_auto_create_default_admin(DEFAULT_ADMIN_PASSWORD)
        .await
    {
        Ok(AutoCreateAdminResult::Created) => {
            platform_log.log_default_admin_auto_create();
            if let Err(error) = store
                .append_audit(
                    "admin",
                    "system",
                    "admin.auto_create",
                    "user",
                    "admin",
                    "success",
                    "启动时自动创建默认管理员",
                )
                .await
            {
                tracing::warn!("自动创建管理员审计写入失败: {error}");
            }
        }
        Ok(AutoCreateAdminResult::FailedBlocked) => {
            tracing::warn!("默认管理员自动创建失败（admin 账号不可用）");
        }
        Ok(AutoCreateAdminResult::NotNeeded) => {}
        Err(error) => tracing::warn!("默认管理员自动创建检查失败: {error}"),
    }

    let state = AppState::from_env(store, &db, platform_log);
    if let Err(error) = persistence::RegionalDatabaseService::new(
        state.store.clone(),
        state.regional.clone().reload(),
    )
    .ensure_compat_default()
    .await
    {
        let text = error.to_string();
        if text.contains("no such table")
            || text.contains("doesn't exist")
            || text.contains("regional_databases")
        {
            tracing::warn!("管理库还没有地区注册表，跳过默认地区登记");
        } else {
            tracing::warn!("默认地区登记未完成");
        }
    }
    persistence::RegionalDatabaseService::new(
        state.store.clone(),
        state.regional.clone().reload(),
    )
    .spawn_recovery_loop();
    api::regional_ingest::spawn_route_recovery(state.clone());
    api::retention::spawn_event_retention(state.clone());
    api::retention::spawn_cold_archive_sweep(state.clone());
    // 需求③ 后半：故障事件自动归档（扫描 + 落盘，内容与手动下载同源）。
    api::fault_archive::spawn_fault_archive_worker(state.clone());
    // 需求①：运行时指标按固定间隔落一条采样，并在告警状态跳变时写审计留痕。
    api::metric_history::spawn_metric_sampler(state.clone());
    api::job_retention::spawn_job_retention(state.clone());
    api::audit_watchdog::spawn_audit_watchdog(state.store.clone());
    api::push_outbox::spawn_push_outbox(
        state.clone(),
        state.email.clone(),
        state.gateways.clone(),
    );
    api::pairing::spawn_pairing_eviction(state.clone());
    api::field_pipeline::spawn_followup(state.clone());
    // docx 段 13/238：主备心跳（单机模式直接返回，不产生任何数据库读写）。
    state.ha.clone().spawn_heartbeat(state.store.clone());
    api::alarm_policy::spawn_alarm_pending_sweep(state.clone());
    api::backup_schedule::spawn_backup_schedule(
        state.store.clone(),
        api::backup_schedule::backup_directory(&state),
    );
    let port: u16 = std::env::var("FAULT_PLATFORM_API_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(18443);
    // 默认只听回环；跨机浏览器访问（WEB 发布）由部署方显式设置监听地址，避免默认把接口摊到网络上。
    let host: std::net::IpAddr = std::env::var("FAULT_PLATFORM_API_HOST")
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    let address = SocketAddr::new(host, port);
    match state.web_root() {
        Some(root) if root.join("index.html").is_file() => tracing::info!(
            "前端产物目录 {}：浏览器打开 http://{address}/ 即可使用平台界面",
            root.display()
        ),
        Some(root) => tracing::warn!(
            "前端产物目录 {} 缺少 index.html：根路径会返回 web_not_installed，请把 web/dist 拷进该目录",
            root.display()
        ),
        None => tracing::warn!(
            "无法确定前端产物目录：设置 FAULT_PLATFORM_WEB_DIR 指向 web/dist 后浏览器才能打开发布页面"
        ),
    }
    let listener = match tokio::net::TcpListener::bind(address).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("监听端口失败: {error}");
            return ExitCode::from(1);
        }
    };
    let connection_limit = api::http_guard::install_connection_limit(
        api::http_guard::ConnectionLimitConfig::from_env(),
    );
    tracing::info!(
        "fault-platform-api 监听 {address}（入站连接上限 {}，排队 {} ms）",
        connection_limit.config().max,
        connection_limit.config().acquire.as_millis()
    );
    let service = api::http_guard::ConnectionLimited::new(router(state), connection_limit);
    if let Err(error) = axum::serve(listener, service).await {
        eprintln!("服务退出: {error}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

async fn bootstrap_admin_cmd(db: PathBuf) -> ExitCode {
    let store = match open_configured_store(&db, false).await {
        Ok(store) => store,
        Err(error) => {
            eprintln!("打开数据库失败: {error}");
            return ExitCode::from(1);
        }
    };

    eprint!("密码: ");
    let _ = io::stderr().flush();
    let password = match read_password_tty() {
        Ok(value) => value,
        Err(error) => {
            eprintln!("读取密码失败: {error}");
            return ExitCode::from(1);
        }
    };
    if password.is_empty() {
        eprintln!("密码不能为空");
        return ExitCode::from(1);
    }

    let platform_log = match PlatformLogWriter::open(&db) {
        Ok(writer) => writer,
        Err(error) => {
            eprintln!("初始化日志目录失败: {error}");
            return ExitCode::from(1);
        }
    };

    match store.reset_admin_password(&password).await {
        Ok(_user_id) => {
            platform_log.log_password_change("admin", "bootstrap-admin 重置", &password, "local");
            if let Err(error) = store
                .append_audit(
                    "admin",
                    "admin",
                    "admin.password.reset",
                    "user",
                    "admin",
                    "success",
                    "bootstrap-admin 重置管理员口令",
                )
                .await
            {
                eprintln!("写入审计失败: {error}");
                return ExitCode::from(1);
            }
            eprintln!("管理员口令已重置。请重启服务使旧登录失效。");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("重置管理员失败: {error}");
            ExitCode::from(1)
        }
    }
}

fn init_control_key_cmd(args: Result<InitControlKeyArgs, String>) -> ExitCode {
    let args = match args {
        Ok(value) => value,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(1);
        }
    };
    let secret = random_control_secret();
    match init_control_key_at(&args.key_path, &secret, args.service_account.as_deref()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(InitControlKeyError::AlreadyExists) => {
            eprintln!("密钥已存在");
            ExitCode::from(EXIT_INIT_CONTROL_KEY_EXISTS)
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(1)
        }
    }
}

fn parse_db_flag(args: &mut impl Iterator<Item = String>) -> PathBuf {
    let mut db = std::env::var("FAULT_PLATFORM_DB")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("database_gui/.runtime/platform.sqlite"));
    let tail: Vec<String> = args.collect();
    let mut index = 0;
    while index < tail.len() {
        if tail[index] == "--db" {
            if let Some(value) = tail.get(index + 1) {
                db = PathBuf::from(value);
                index += 2;
                continue;
            }
        }
        index += 1;
    }
    db
}

struct InitControlKeyArgs {
    key_path: PathBuf,
    service_account: Option<String>,
}

fn parse_init_control_key_args(
    args: &mut impl Iterator<Item = String>,
) -> Result<InitControlKeyArgs, String> {
    let tail: Vec<String> = args.collect();
    let mut key_path = None;
    let mut service_account = None;
    let mut index = 0;
    while index < tail.len() {
        match tail[index].as_str() {
            "--key-path" => {
                if let Some(value) = tail.get(index + 1) {
                    if value.is_empty() {
                        return Err("--key-path 不能为空".into());
                    }
                    key_path = Some(PathBuf::from(value));
                    index += 2;
                    continue;
                }
                return Err("init-control-key 缺少 --key-path 参数".into());
            }
            "--service-account" => {
                if let Some(value) = tail.get(index + 1) {
                    if value.is_empty() {
                        return Err("--service-account 不能为空".into());
                    }
                    service_account = Some(value.clone());
                    index += 2;
                    continue;
                }
                return Err("init-control-key 缺少 --service-account 参数".into());
            }
            unknown => return Err(format!("init-control-key 未知参数: {unknown}")),
        }
    }
    let Some(key_path) = key_path else {
        return Err(
            "init-control-key 必须指定 --key-path <路径>（不回退 control.key_path 配置）".into(),
        );
    };
    Ok(InitControlKeyArgs {
        key_path,
        service_account,
    })
}

struct InitGatewayTokenArgs {
    path: PathBuf,
    service_account: Option<String>,
    force: bool,
}

fn parse_gateway_token_args(
    args: &mut impl Iterator<Item = String>,
) -> Result<InitGatewayTokenArgs, String> {
    let mut path: Option<PathBuf> = None;
    let mut service_account = None;
    let mut force = false;
    let tail: Vec<String> = args.collect();
    let mut index = 0;
    while index < tail.len() {
        match tail[index].as_str() {
            "--path" => {
                let Some(value) = tail.get(index + 1) else {
                    return Err("init-gateway-token 缺少 --path 参数".into());
                };
                if value.trim().is_empty() {
                    return Err("--path 不能为空".into());
                }
                path = Some(PathBuf::from(value));
                index += 2;
            }
            "--service-account" => {
                let Some(value) = tail.get(index + 1) else {
                    return Err("init-gateway-token 缺少 --service-account 参数".into());
                };
                if value.trim().is_empty() {
                    return Err("--service-account 不能为空".into());
                }
                service_account = Some(value.clone());
                index += 2;
            }
            "--force" => {
                force = true;
                index += 1;
            }
            unknown => return Err(format!("init-gateway-token 未知参数: {unknown}")),
        }
    }
    Ok(InitGatewayTokenArgs {
        path: path.unwrap_or_else(|| api::gateway_token_path(&configured_data_path())),
        service_account,
        force,
    })
}

fn init_gateway_token_cmd(args: Result<InitGatewayTokenArgs, String>) -> ExitCode {
    let args = match args {
        Ok(value) => value,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(1);
        }
    };
    if args.path.is_file() {
        if !args.force {
            eprintln!(
                "网关令牌已存在：{}。需要轮换请加 --force（轮换后两侧服务都要重启）。",
                args.path.display()
            );
            return ExitCode::from(EXIT_INIT_CONTROL_KEY_EXISTS);
        }
        if let Err(error) = std::fs::remove_file(&args.path) {
            eprintln!("删除旧令牌失败: {error}");
            return ExitCode::from(1);
        }
    }
    match api::init_control_key_at(
        &args.path,
        &api::random_control_secret(),
        args.service_account.as_deref(),
    ) {
        Ok(()) => {
            println!("网关令牌已写入：{}", args.path.display());
            println!("重启 fault-platform-api 与 fault-platform-ingest 后生效。");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("写入网关令牌失败: {error}");
            ExitCode::from(1)
        }
    }
}

fn read_password_tty() -> io::Result<String> {
    if std::io::stdin().is_terminal() {
        #[cfg(unix)]
        {
            return read_password_unix_no_echo();
        }
        #[cfg(windows)]
        {
            return read_password_windows_no_echo();
        }
    }
    read_line_stdin()
}

#[cfg(unix)]
fn read_password_unix_no_echo() -> io::Result<String> {
    use std::process::Command;
    let _ = Command::new("stty").arg("-echo").status();
    let result = read_line_stdin();
    let _ = Command::new("stty").arg("echo").status();
    eprintln!();
    result
}

#[cfg(windows)]
fn read_password_windows_no_echo() -> io::Result<String> {
    use windows_sys::Win32::System::Console::{
        GetConsoleMode, GetStdHandle, SetConsoleMode, ENABLE_ECHO_INPUT, STD_INPUT_HANDLE,
    };
    unsafe {
        let handle = GetStdHandle(STD_INPUT_HANDLE);
        let mut mode = 0u32;
        if GetConsoleMode(handle, &mut mode) == 0 {
            return read_line_stdin();
        }
        let _ = SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT);
        let result = read_line_stdin();
        let _ = SetConsoleMode(handle, mode);
        eprintln!();
        result
    }
}

fn read_line_stdin() -> io::Result<String> {
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim_end_matches(&['\r', '\n'][..]).to_string())
}
