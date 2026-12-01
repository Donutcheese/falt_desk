//! §14.6：数据目录 `logs/` 下分日 error / password 日志与 60 天清理。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{Local, NaiveDate};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

const RETAIN_DAYS: i64 = 60;

#[derive(Clone)]
pub struct PlatformLogWriter {
    logs_dir: PathBuf,
    write_lock: Arc<Mutex<()>>,
    active_date: Arc<Mutex<String>>,
}

impl PlatformLogWriter {
    pub fn open(db_path: &Path) -> std::io::Result<Self> {
        Self::open_impl(db_path, None)
    }

    #[cfg(test)]
    pub(crate) fn open_with_harden_hook(
        db_path: &Path,
        harden: fn(&Path) -> std::io::Result<()>,
    ) -> std::io::Result<Self> {
        Self::open_impl(db_path, Some(harden))
    }

    /// 每次 open 均收紧/校验 `logs/`（§14.6）；失败 fail-closed，不跳过已存在目录。
    fn open_impl(
        db_path: &Path,
        harden_hook: Option<fn(&Path) -> std::io::Result<()>>,
    ) -> std::io::Result<Self> {
        let data_dir = db_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let logs_dir = data_dir.join("logs");
        let new_dir = !logs_dir.exists();
        if new_dir {
            fs::create_dir_all(&logs_dir)?;
        }
        let harden = harden_hook.unwrap_or(default_harden_logs_dir);
        if let Err(error) = harden(&logs_dir) {
            eprintln!("logs 目录权限/ACL 收紧失败: {error}");
            if new_dir {
                if let Err(remove_err) = fs::remove_dir(&logs_dir) {
                    eprintln!("logs 目录删除失败: {remove_err}");
                }
            }
            return Err(error);
        }
        let writer = Self {
            logs_dir,
            write_lock: Arc::new(Mutex::new(())),
            active_date: Arc::new(Mutex::new(String::new())),
        };
        writer.cleanup_old_logs()?;
        Ok(writer)
    }

    pub fn logs_dir(&self) -> &Path {
        &self.logs_dir
    }

    pub fn cleanup_old_logs(&self) -> std::io::Result<()> {
        let today = Local::now().date_naive();
        for entry in fs::read_dir(&self.logs_dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Some(date) = parse_log_date(&name) else {
                continue;
            };
            let age = today.signed_duration_since(date).num_days();
            if age >= RETAIN_DAYS {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(())
    }

    pub fn append_error_line(&self, level: &str, module: &str, message: &str, stack: &str) {
        let guard = self
            .write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.append_error_line_with_guard(&guard, level, module, message, stack);
    }

    /// panic hook 专用：锁已被占用时跳过，避免重入死锁。
    pub fn append_error_line_from_panic(
        &self,
        level: &str,
        module: &str,
        message: &str,
        stack: &str,
    ) {
        let Ok(guard) = self.write_lock.try_lock() else {
            eprintln!("error 日志写入跳过：日志锁不可用");
            return;
        };
        self.append_error_line_with_guard(&guard, level, module, message, stack);
    }

    fn append_error_line_with_guard(
        &self,
        _guard: &std::sync::MutexGuard<'_, ()>,
        level: &str,
        module: &str,
        message: &str,
        stack: &str,
    ) {
        let redacted = redact_secrets_with_values(
            message,
            &[crate::default_admin::DEFAULT_ADMIN_PASSWORD],
        );
        let stack_redacted = redact_secrets_with_values(
            stack,
            &[crate::default_admin::DEFAULT_ADMIN_PASSWORD],
        );
        let line = format!(
            "time={} level={} module={} message={} stack={}\n",
            Local::now().format("%Y-%m-%dT%H:%M:%S%.3f"),
            level,
            module,
            redacted,
            escape_log_field(&stack_redacted)
        );
        if let Err(error) = self.append_to_daily("error", &line) {
            eprintln!("error 日志写入失败: {error}");
        }
    }

    pub fn log_password_change(
        &self,
        username: &str,
        source: &str,
        new_password: &str,
        client_addr: &str,
    ) {
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let line = format!(
            "time={} username={} source={} new_password={} client={}\n",
            Local::now().format("%Y-%m-%dT%H:%M:%S%.3f"),
            escape_log_field(username),
            escape_log_field(source),
            escape_log_field(new_password),
            escape_log_field(client_addr)
        );
        if let Err(error) = self.append_to_daily("password", &line) {
            eprintln!("password 日志写入失败: {error}");
        }
    }

    pub fn log_default_admin_auto_create(&self) {
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let line = format!(
            "time={} username=admin source=auto_create_default note=使用默认密码常量 client=local\n",
            Local::now().format("%Y-%m-%dT%H:%M:%S%.3f")
        );
        if let Err(error) = self.append_to_daily("password", &line) {
            eprintln!("password 日志写入失败: {error}");
        }
    }

    fn append_to_daily(&self, kind: &str, line: &str) -> std::io::Result<()> {
        let date = Local::now().format("%Y-%m-%d").to_string();
        {
            let mut active = self.active_date.lock().map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::Other, "日志日期锁中毒")
            })?;
            if !active.is_empty() && *active != date {
                if let Err(error) = self.cleanup_old_logs() {
                    eprintln!("日志跨日清理失败: {error}");
                }
            }
            *active = date.clone();
        }
        let path = self.logs_dir.join(format!("{kind}-{date}.log"));
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        file.write_all(line.as_bytes())?;
        Ok(())
    }
}

pub fn spawn_daily_log_cleanup(writer: PlatformLogWriter) {
    tokio::spawn(async move {
        loop {
            let now = Local::now();
            let next_day = now.date_naive() + chrono::Duration::days(1);
            let wake = next_day
                .and_hms_opt(0, 0, 5)
                .and_then(|dt| dt.and_local_timezone(Local).latest());
            if let Some(wake) = wake {
                if let Ok(duration) = (wake - now).to_std() {
                    tokio::time::sleep(duration).await;
                } else {
                    tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                }
            } else {
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            }
            if let Err(error) = writer.cleanup_old_logs() {
                eprintln!("日志定时清理失败: {error}");
            }
        }
    });
}

fn parse_log_date(name: &str) -> Option<NaiveDate> {
    let (kind, rest) = name.split_once('-')?;
    if kind != "error" && kind != "password" {
        return None;
    }
    let date_part = rest.strip_suffix(".log")?;
    if !is_strict_ymd(date_part) {
        return None;
    }
    NaiveDate::parse_from_str(date_part, "%Y-%m-%d").ok()
}

fn is_strict_ymd(value: &str) -> bool {
    if value.len() != 10 {
        return false;
    }
    let bytes = value.as_bytes();
    bytes[4] == b'-' && bytes[7] == b'-'
        && value[..4].chars().all(|c| c.is_ascii_digit())
        && value[5..7].chars().all(|c| c.is_ascii_digit())
        && value[8..10].chars().all(|c| c.is_ascii_digit())
}

fn escape_log_field(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

pub fn redact_secrets(text: &str) -> String {
    redact_secrets_with_values(text, &[])
}

const SECRET_FIELD_KEYS: &[&str] = &[
    "session_token",
    "old_password",
    "new_password",
    "password",
    "token",
];

pub fn redact_secrets_with_values(text: &str, extra_values: &[&str]) -> String {
    let mut out = text.to_string();
    for value in extra_values {
        if value.is_empty() {
            continue;
        }
        let mut search_from = 0;
        while search_from < out.len() {
            let Some(idx) = out[search_from..].find(value) else {
                break;
            };
            let abs = search_from + idx;
            out.replace_range(abs..abs + value.len(), "[REDACTED]");
            search_from = abs + "[REDACTED]".len();
        }
    }
    redact_json_string_fields_ci(&mut out);
    redact_key_value_assignments_ci(&mut out);
    redact_authorization_values(&mut out);
    redact_bearer_basic_schemes_ci(&mut out);
    out
}

fn skip_ascii_whitespace(out: &str, cursor: &mut usize) {
    while *cursor < out.len() && out.as_bytes()[*cursor].is_ascii_whitespace() {
        *cursor += 1;
    }
}

fn advance_one_utf8_char(out: &str, pos: usize) -> usize {
    if pos >= out.len() {
        return pos;
    }
    out[pos..]
        .chars()
        .next()
        .map(|ch| pos + ch.len_utf8())
        .unwrap_or(pos + 1)
}

fn bytes_eq_ignore_ascii_case(hay: &[u8], needle: &[u8]) -> bool {
    hay.len() >= needle.len()
        && hay[..needle.len()]
            .iter()
            .zip(needle.iter())
            .all(|(left, right)| left.eq_ignore_ascii_case(right))
}

fn match_ascii_token_at(bytes: &[u8], pos: usize, token: &[u8]) -> bool {
    if bytes.len() < pos + token.len() {
        return false;
    }
    if pos > 0 {
        let prev = bytes[pos - 1];
        if prev.is_ascii_alphanumeric() || prev == b'_' {
            return false;
        }
    }
    if !bytes_eq_ignore_ascii_case(&bytes[pos..pos + token.len()], token) {
        return false;
    }
    let after = pos + token.len();
    if after < bytes.len() {
        let next = bytes[after];
        if next.is_ascii_alphanumeric() || next == b'_' {
            return false;
        }
    }
    true
}

fn find_closing_quote(out: &str, value_start: usize) -> Option<usize> {
    let bytes = out.as_bytes();
    let mut i = value_start;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = i.saturating_add(2).min(bytes.len());
            continue;
        }
        if bytes[i] == b'"' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn redact_quoted_inner(out: &mut String, value_start: usize) -> Option<usize> {
    let end = if let Some(closing) = find_closing_quote(out, value_start) {
        closing
    } else {
        out[value_start..]
            .find(|c| c == '\n' || c == '\r')
            .map(|pos| value_start + pos)
            .unwrap_or(out.len())
    };
    if end <= value_start {
        return None;
    }
    out.replace_range(value_start..end, "[REDACTED]");
    Some(value_start + "[REDACTED]".len())
}

fn end_of_unquoted_value(out: &str, start: usize) -> usize {
    let tail = &out[start..];
    tail.find(|c: char| c.is_whitespace() || c == ',' || c == ';' || c == '"')
        .map(|pos| start + pos)
        .unwrap_or(out.len())
}

fn redact_value_at(out: &mut String, start: usize) -> Option<usize> {
    if start >= out.len() {
        return None;
    }
    if out.as_bytes()[start] == b'"' {
        return redact_quoted_inner(out, start + 1);
    }
    let end = end_of_unquoted_value(out, start);
    if end > start {
        out.replace_range(start..end, "[REDACTED]");
        Some(start + "[REDACTED]".len())
    } else {
        None
    }
}

fn match_secret_key_at(out: &str, pos: usize) -> Option<usize> {
    if !out.is_char_boundary(pos) {
        return None;
    }
    let bytes = out.as_bytes();
    for key in SECRET_FIELD_KEYS {
        let kb = key.as_bytes();
        if match_ascii_token_at(bytes, pos, kb) {
            return Some(kb.len());
        }
    }
    None
}

fn redact_key_value_assignments_ci(out: &mut String) {
    let mut search = 0;
    while search < out.len() {
        if !out.is_char_boundary(search) {
            search = advance_one_utf8_char(out, search);
            continue;
        }
        let Some(key_len) = match_secret_key_at(out, search) else {
            search = advance_one_utf8_char(out, search);
            continue;
        };
        let mut cursor = search + key_len;
        skip_ascii_whitespace(out, &mut cursor);
        if cursor >= out.len() {
            search = advance_one_utf8_char(out, search);
            continue;
        }
        let sep = out.as_bytes()[cursor];
        if sep == b'=' || sep == b':' {
            cursor += 1;
            skip_ascii_whitespace(out, &mut cursor);
        } else if sep.is_ascii_whitespace() {
            skip_ascii_whitespace(out, &mut cursor);
        } else {
            search = advance_one_utf8_char(out, search);
            continue;
        }
        if let Some(next) = redact_value_at(out, cursor) {
            search = next;
        } else {
            search = advance_one_utf8_char(out, search);
        }
    }
}

fn redact_json_string_fields_ci(out: &mut String) {
    let mut search = 0;
    while search < out.len() {
        if !out.is_char_boundary(search) {
            search = advance_one_utf8_char(out, search);
            continue;
        }
        if out.as_bytes()[search] != b'"' {
            search = advance_one_utf8_char(out, search);
            continue;
        }
        let key_start = search + 1;
        let Some(key_len) = match_secret_key_at(out, key_start) else {
            search = advance_one_utf8_char(out, search);
            continue;
        };
        let after_key = key_start + key_len;
        if after_key >= out.len() || out.as_bytes()[after_key] != b'"' {
            search = advance_one_utf8_char(out, search);
            continue;
        }
        let mut cursor = after_key + 1;
        skip_ascii_whitespace(out, &mut cursor);
        if cursor >= out.len() || out.as_bytes()[cursor] != b':' {
            search = advance_one_utf8_char(out, search);
            continue;
        }
        cursor += 1;
        skip_ascii_whitespace(out, &mut cursor);
        if let Some(next) = redact_value_at(out, cursor) {
            search = next;
        } else {
            search = advance_one_utf8_char(out, search);
        }
    }
}

fn redact_bearer_basic_schemes_ci(out: &mut String) {
    let schemes = [b"bearer".as_slice(), b"basic".as_slice()];
    let mut search = 0;
    while search < out.len() {
        if !out.is_char_boundary(search) {
            search = advance_one_utf8_char(out, search);
            continue;
        }
        let bytes = out.as_bytes();
        let mut matched = false;
        for scheme in schemes {
            if !match_ascii_token_at(bytes, search, scheme) {
                continue;
            }
            let scheme_end = search + scheme.len();
            let mut cursor = scheme_end;
            if cursor >= out.len() || !bytes[cursor].is_ascii_whitespace() {
                search = scheme_end;
                matched = true;
                break;
            }
            skip_ascii_whitespace(out, &mut cursor);
            if cursor >= out.len() {
                search = scheme_end;
                matched = true;
                break;
            }
            if let Some(next) = redact_value_at(out, cursor) {
                search = next;
            } else {
                search = advance_one_utf8_char(out, cursor);
            }
            matched = true;
            break;
        }
        if !matched {
            search = advance_one_utf8_char(out, search);
        }
    }
}

fn find_bytes_ci(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from >= hay.len() || needle.len() > hay.len() {
        return None;
    }
    let last = hay.len() - needle.len();
    let mut i = from.min(last);
    while i <= last {
        if bytes_eq_ignore_ascii_case(&hay[i..i + needle.len()], needle) {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn redact_authorization_values(out: &mut String) {
    const AUTH_NEEDLE: &[u8] = b"authorization:";
    let mut search_from = 0;
    while search_from < out.len() {
        let Some(idx) = find_bytes_ci(out.as_bytes(), AUTH_NEEDLE, search_from) else {
            break;
        };
        if !out.is_char_boundary(idx) {
            search_from = idx + 1;
            continue;
        }
        let after_needle = idx + AUTH_NEEDLE.len();
        if after_needle > out.len() || !out.is_char_boundary(after_needle) {
            search_from = after_needle;
            continue;
        }
        let mut cursor = after_needle;
        skip_ascii_whitespace(out, &mut cursor);
        if cursor > out.len() {
            break;
        }
        let bytes = out.as_bytes();
        for scheme in [b"bearer".as_slice(), b"basic".as_slice()] {
            if cursor <= out.len()
                && out.is_char_boundary(cursor)
                && match_ascii_token_at(bytes, cursor, scheme)
            {
                cursor += scheme.len();
                skip_ascii_whitespace(out, &mut cursor);
                break;
            }
        }
        let value_start = cursor.min(out.len());
        if !out.is_char_boundary(value_start) {
            search_from = value_start + 1;
            continue;
        }
        let end = out[value_start..]
            .find(|c: char| c == '\n' || c == '\r')
            .map(|pos| value_start + pos)
            .unwrap_or(out.len())
            .min(out.len());
        if end <= value_start {
            search_from = value_start + 1;
            continue;
        }
        out.replace_range(value_start..end, "[REDACTED]");
        search_from = value_start + "[REDACTED]".len();
    }
}

#[cfg(unix)]
fn apply_dir_mode(path: &Path) -> std::io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn apply_dir_mode(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

fn default_harden_logs_dir(path: &Path) -> std::io::Result<()> {
    apply_dir_mode(path)?;
    #[cfg(windows)]
    super::windows_acl::restrict_logs_directory_new(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_log_date_accepts_zero_padded_dates() {
        assert!(parse_log_date("error-2026-01-01.log").is_some());
        assert!(parse_log_date("password-2026-01-01.log").is_some());
        assert!(parse_log_date("other-2026-01-01.log").is_none());
    }

    #[test]
    fn parse_log_date_rejects_non_padded_month_day() {
        assert!(parse_log_date("error-2026-1-01.log").is_none());
        assert!(parse_log_date("error-2026-01-1.log").is_none());
    }

    #[test]
    fn redact_strips_multiple_bearer_segments() {
        let text = "Authorization: Bearer AAA then Bearer BBB";
        let redacted = redact_secrets(text);
        assert!(!redacted.contains("AAA"));
        assert!(!redacted.contains("BBB"));
    }

    #[test]
    fn redact_strips_quoted_password_and_json_fields() {
        use crate::default_admin::DEFAULT_ADMIN_PASSWORD;
        let text = format!(
            "password=\"SECRET7\" password={DEFAULT_ADMIN_PASSWORD} {{\"new_password\":\"SECRET3\",\"token\":\"TOK4\"}}"
        );
        let redacted = redact_secrets_with_values(&text, &[DEFAULT_ADMIN_PASSWORD]);
        assert!(!redacted.contains("SECRET7"));
        assert!(!redacted.contains("SECRET3"));
        assert!(!redacted.contains("TOK4"));
        assert!(!redacted.contains(DEFAULT_ADMIN_PASSWORD));
    }

    #[test]
    fn redact_bearer_followed_by_tab() {
        let text = "Authorization: Bearer\tTAB-SECRET-1";
        let redacted = redact_secrets(text);
        assert!(!redacted.contains("TAB-SECRET-1"));
    }

    #[test]
    fn redact_json_value_with_escaped_quote() {
        let text = r#"{"password":"E1\"E2"}"#;
        let redacted = redact_secrets(text);
        assert!(!redacted.contains("E1"));
        assert!(!redacted.contains("E2"));
    }

    #[test]
    fn redact_debug_colon_quoted_and_bare_values() {
        let text = r#"old_password: "D1" password: D3"#;
        let redacted = redact_secrets(text);
        assert!(!redacted.contains("D1"));
        assert!(!redacted.contains("D3"));
    }

    #[test]
    fn redact_uppercase_password_and_token_keys() {
        let text = "PASSWORD=UP-1 TOKEN=UP-2";
        let redacted = redact_secrets(text);
        assert!(!redacted.contains("UP-1"));
        assert!(!redacted.contains("UP-2"));
    }

    #[test]
    fn redact_does_not_panic_on_pure_chinese_and_admin_warn_line() {
        let text = "默认管理员自动创建失败（admin 账号不可用）";
        let _ = redact_secrets(text);
    }

    #[test]
    fn redact_mixed_chinese_english_emoji_and_duplicate_keys() {
        let text = "用户🔑token=abc token=def 中文password=\"密\" password=重复";
        let redacted = redact_secrets(text);
        assert!(!redacted.contains("abc"));
        assert!(!redacted.contains("def"));
        assert!(!redacted.contains("密"));
        assert!(!redacted.contains("重复"));
    }

    #[test]
    fn redact_bearer_scheme_without_value_returns_unchanged_missing_bearer() {
        let input = "缺少 Bearer";
        assert_eq!(redact_secrets(input), input);
    }

    #[test]
    fn redact_bearer_scheme_without_value_returns_unchanged_trailing_space() {
        let input = "header Bearer ";
        assert_eq!(redact_secrets(input), input);
    }

    #[test]
    fn redact_bearer_scheme_without_value_returns_unchanged_colon_suffix() {
        let input = "scheme Bearer: x";
        assert_eq!(redact_secrets(input), input);
    }

    #[test]
    fn redact_basic_scheme_without_value_returns_unchanged_comma_suffix() {
        let input = "use basic, not digest";
        assert_eq!(redact_secrets(input), input);
    }

    #[test]
    fn redact_authorization_two_chinese_values_without_panic() {
        let text = "Authorization: Bearer 中中中中\nAuthorization: Bearer 文文文文";
        let redacted = redact_secrets(text);
        assert!(!redacted.contains("中中中中"));
        assert!(!redacted.contains("文文文文"));
    }

    #[test]
    fn redact_authorization_long_first_value_and_second_header() {
        let long = "A".repeat(36);
        let text = format!("Authorization: Token {long}\nAuthorization: Token SECRETQ");
        let redacted = redact_secrets(&text);
        assert!(!redacted.contains(&long));
        assert!(!redacted.contains("SECRETQ"));
    }

    #[test]
    fn redact_authorization_second_header_token_value() {
        let text = "Authorization: a\nAuthorization: Token SECRETS1";
        let redacted = redact_secrets(text);
        assert!(!redacted.contains("SECRETS1"));
    }

    #[test]
    fn redact_unclosed_quoted_password_value() {
        let text = r#"password="abc\"#;
        let redacted = redact_secrets(text);
        assert!(!redacted.contains("abc"));
        assert!(redacted.contains("[REDACTED]"));
    }

    #[test]
    fn redact_unclosed_json_password_value() {
        let text = r#"{"password":"中文"#;
        let redacted = redact_secrets(text);
        assert!(!redacted.contains("中文"));
        assert!(redacted.contains("[REDACTED]"));
    }

    #[test]
    fn open_new_logs_dir_fails_when_hardening_hook_fails() {
        fn fail_harden(_path: &Path) -> std::io::Result<()> {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "simulated harden failure",
            ))
        }
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("platform.sqlite");
        std::fs::write(&db, b"").unwrap();
        assert!(PlatformLogWriter::open_with_harden_hook(&db, fail_harden).is_err());
    }

    #[test]
    fn open_returns_err_on_repeat_when_hardening_always_fails() {
        fn fail_harden(_path: &Path) -> std::io::Result<()> {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "simulated harden failure",
            ))
        }
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("platform.sqlite");
        std::fs::write(&db, b"").unwrap();
        assert!(PlatformLogWriter::open_with_harden_hook(&db, fail_harden).is_err());
        std::fs::create_dir_all(dir.path().join("logs")).unwrap();
        assert!(PlatformLogWriter::open_with_harden_hook(&db, fail_harden).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn open_tightens_existing_world_readable_logs_dir_to_0700() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o755)).unwrap();
        let db = dir.path().join("platform.sqlite");
        std::fs::write(&db, b"").unwrap();
        PlatformLogWriter::open(&db).expect("open");
        let mode = std::fs::metadata(&logs).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn error_log_file_excludes_token_and_default_password() {
        use crate::default_admin::DEFAULT_ADMIN_PASSWORD;

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("platform.sqlite");
        std::fs::write(&db, b"").unwrap();
        let writer = PlatformLogWriter::open(&db).unwrap();
        let token = "unit-test-token-marker-abc123";
        writer.append_error_line(
            "error",
            "platform_log_test",
            &format!(
                "Authorization: Bearer {token} password={DEFAULT_ADMIN_PASSWORD} token=tok-marker-one token=tok-marker-two"
            ),
            &format!("stack Bearer {token} password=\"X\" "),
        );
        let log_name = format!("error-{}.log", Local::now().format("%Y-%m-%d"));
        let log_path = writer.logs_dir().join(log_name);
        let content = std::fs::read_to_string(log_path).unwrap();
        assert!(!content.contains(token));
        assert!(!content.contains(DEFAULT_ADMIN_PASSWORD));
        assert!(!content.contains("tok-marker-one"));
        assert!(!content.contains("tok-marker-two"));
        assert!(content.contains("[REDACTED]"));
    }
}
