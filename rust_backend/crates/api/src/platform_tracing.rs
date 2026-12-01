//! §14.6（L973）：`error-*.log` 记录 warn、error、panic，每条含调用栈。

use tracing::Level;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer, Registry};

use crate::platform_log::PlatformLogWriter;

pub fn init_platform_tracing(platform_log: PlatformLogWriter, env_filter: EnvFilter) {
    install_panic_hook(platform_log.clone());
    let file_layer = PlatformErrorLayer {
        writer: platform_log,
    };
    Registry::default()
        .with(env_filter)
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .with(file_layer)
        .init();
}

fn install_panic_hook(writer: PlatformLogWriter) {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info.to_string();
        let stack = std::backtrace::Backtrace::force_capture().to_string();
        writer.append_error_line_from_panic("panic", "panic", &message, &stack);
        default_hook(info);
    }));
}

struct PlatformErrorLayer {
    writer: PlatformLogWriter,
}

impl<S> Layer<S> for PlatformErrorLayer
where
    S: tracing::Subscriber + for<'lookup> tracing_subscriber::registry::LookupSpan<'lookup>,
{
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        let level = *event.metadata().level();
        if level != Level::WARN && level != Level::ERROR {
            return;
        }
        let level_text = match level {
            Level::WARN => "warn",
            Level::ERROR => "error",
            _ => return,
        };
        let module = event.metadata().module_path().unwrap_or("unknown");
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        let message = if visitor.message.is_empty() {
            visitor.fields.join(" ")
        } else {
            visitor.message
        };
        write_level_event(&self.writer, level_text, module, &message);
    }
}

fn write_level_event(writer: &PlatformLogWriter, level: &str, module: &str, message: &str) {
    let stack = std::backtrace::Backtrace::force_capture().to_string();
    writer.append_error_line(level, module, message, &stack);
}

#[cfg(test)]
fn write_tracing_level_for_test(
    writer: &PlatformLogWriter,
    level: Level,
    module: &str,
    message: &str,
) {
    match level {
        Level::WARN => write_level_event(writer, "warn", module, message),
        Level::ERROR => write_level_event(writer, "error", module, message),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Local;

    fn temp_writer() -> PlatformLogWriter {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("platform.sqlite");
        std::fs::write(&db, b"").unwrap();
        std::mem::forget(dir);
        PlatformLogWriter::open(&db).unwrap()
    }

    fn today_error_log(writer: &PlatformLogWriter) -> std::path::PathBuf {
        writer
            .logs_dir()
            .join(format!("error-{}.log", Local::now().format("%Y-%m-%d")))
    }

    #[test]
    fn error_log_records_warn_error_and_panic_levels() {
        let writer = temp_writer();
        write_tracing_level_for_test(&writer, Level::WARN, "l973_test", "warn-msg");
        write_tracing_level_for_test(&writer, Level::ERROR, "l973_test", "error-msg");
        writer.append_error_line("panic", "panic", "panic-msg", "panic-stack");
        let content = std::fs::read_to_string(today_error_log(&writer)).unwrap();
        assert!(content.contains("level=warn"));
        assert!(content.contains("level=error"));
        assert!(content.contains("level=panic"));
    }

    #[test]
    fn error_layer_writes_chinese_warn_without_panic() {
        let writer = temp_writer();
        let layer = PlatformErrorLayer {
            writer: writer.clone(),
        };
        let subscriber = Registry::default().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(target: "api::main", "默认管理员自动创建失败（admin 账号不可用）");
        });
        let content = std::fs::read_to_string(today_error_log(&writer)).unwrap();
        assert!(content.contains("level=warn"));
        assert!(content.contains("默认管理员自动创建失败"));
    }

    #[test]
    fn error_log_every_line_includes_non_empty_stack() {
        let writer = temp_writer();
        write_tracing_level_for_test(&writer, Level::WARN, "l973_test", "warn-stack");
        write_tracing_level_for_test(&writer, Level::ERROR, "l973_test", "error-stack");
        writer.append_error_line("panic", "panic", "panic-body", "panic-stack-body");
        let content = std::fs::read_to_string(today_error_log(&writer)).unwrap();
        for line in content.lines() {
            assert!(line.contains("stack="), "缺少 stack 字段: {line}");
            let stack = line.split("stack=").nth(1).unwrap_or("");
            assert!(!stack.trim().is_empty(), "stack 不能为空: {line}");
        }
    }
}

#[derive(Default)]
struct MessageVisitor {
    message: String,
    fields: Vec<String>,
}

impl tracing::field::Visit for MessageVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let rendered = format!("{value:?}");
        if field.name() == "message" {
            self.message = rendered.trim_matches('"').to_string();
        } else {
            self.fields.push(format!("{}={rendered}", field.name()));
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string();
        } else {
            self.fields.push(format!("{}={value}", field.name()));
        }
    }
}
