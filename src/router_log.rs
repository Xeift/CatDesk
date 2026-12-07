use crate::{file_lock, state};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const MAX_LOG_BYTES: u64 = 1024 * 1024;
const MAX_ENTRY_BYTES: usize = 16 * 1024;
const LOCK_RETRIES: usize = 100;
const TRUNCATED: &str = " [truncated]";

pub(crate) fn append(event: &str, detail: &str) -> io::Result<()> {
    let directory = state::user_home_dir()?.join(".catdesk").join("logs");
    let line = format_entry(state::local_now(), event, detail)?;
    append_entry(&directory, line.as_bytes(), MAX_LOG_BYTES)
}

fn format_entry(now: OffsetDateTime, event: &str, detail: &str) -> io::Result<String> {
    let mut line = now.format(&Rfc3339).map_err(io::Error::other)?;
    let limit = MAX_ENTRY_BYTES - TRUNCATED.len() - 1;
    for field in std::iter::once(event).chain((!detail.is_empty()).then_some(detail)) {
        if !push_field(&mut line, " ", limit) || !push_field(&mut line, field, limit) {
            line.push_str(TRUNCATED);
            break;
        }
    }
    line.push('\n');
    Ok(line)
}

fn push_field(line: &mut String, value: &str, limit: usize) -> bool {
    for ch in value.chars() {
        let mut utf8 = [0; 4];
        let escaped;
        let text = match ch {
            '\n' => "\\n",
            '\r' => "\\r",
            '\t' => "\\t",
            c if c.is_control()
                || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') =>
            {
                escaped = c.escape_unicode().to_string();
                &escaped
            }
            c => c.encode_utf8(&mut utf8),
        };
        if line.len() + text.len() > limit {
            return false;
        }
        line.push_str(text);
    }
    true
}

fn append_entry(directory: &Path, entry: &[u8], max_bytes: u64) -> io::Result<()> {
    fs::create_dir_all(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    }

    // Keep the same lock inode across rotations so other CatDesk processes
    // serialize their writes even when the active log is renamed.
    let _lock = file_lock::acquire(&directory.join("router.log.lock"), LOCK_RETRIES)?;
    let path = directory.join("router.log");
    let mut file = open_log(&path)?;
    let bytes = file.metadata()?.len();
    if bytes != 0 && bytes.saturating_add(entry.len() as u64) > max_bytes {
        drop(file);
        fs::rename(&path, directory.join("router.log.1"))?;
        file = open_log(&path)?;
    }
    file.write_all(entry)
}

fn open_log(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }

    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Router log is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use time::macros::datetime;
    use uuid::Uuid;

    struct TestLogs(PathBuf);

    impl TestLogs {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("catdesk-router-log-{}", Uuid::new_v4())))
        }

        fn read(&self, file: &str) -> String {
            fs::read_to_string(self.0.join(file)).unwrap()
        }
    }

    impl Drop for TestLogs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn log_records_local_time_and_prevents_multiline_injection() {
        let timestamp = datetime!(2026-12-07 16:00:58 +08:00);
        let detail = "Connection refused (os error 111)\nnew event\r\t\u{1b}\u{2028}";
        let line = format_entry(timestamp, "restart_triggered", detail).unwrap();
        assert_eq!(
            line,
            "2026-12-07T16:00:58+08:00 restart_triggered Connection refused (os error 111)\\nnew event\\r\\t\\u{1b}\\u{2028}\n"
        );
    }

    #[test]
    fn log_caps_oversize_lines_without_breaking_utf8_or_escapes() {
        let timestamp = datetime!(2026-12-07 16:00:58 +08:00);
        let detail = "原始錯誤🚪\u{1b}\n".repeat(MAX_ENTRY_BYTES);
        let line = format_entry(timestamp, "restart_failure", &detail).unwrap();
        assert!(line.len() <= MAX_ENTRY_BYTES);
        assert!(line.contains("原始錯誤🚪\\u{1b}\\n"));
        assert!(line.ends_with(" [truncated]\n"));
        assert_eq!(line.lines().count(), 1);
        assert!(!line.contains('\u{1b}'));
    }

    #[test]
    fn log_rotates_and_replaces_only_the_previous_file() {
        let logs = TestLogs::new();
        append_entry(&logs.0, b"first\n", 10).unwrap();
        append_entry(&logs.0, b"second\n", 10).unwrap();
        assert_eq!(logs.read("router.log"), "second\n");
        assert_eq!(logs.read("router.log.1"), "first\n");

        append_entry(&logs.0, b"third\n", 10).unwrap();
        assert_eq!(logs.read("router.log"), "third\n");
        assert_eq!(logs.read("router.log.1"), "second\n");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&logs.0), 0o700);
            assert_eq!(mode(&logs.0.join("router.log")), 0o600);
            assert_eq!(mode(&logs.0.join("router.log.1")), 0o600);
        }
    }

    #[test]
    fn concurrent_log_writes_keep_every_entry() {
        let logs = TestLogs::new();
        std::thread::scope(|scope| {
            for worker in 0..4 {
                let directory = &logs.0;
                scope.spawn(move || {
                    for event in 0..12 {
                        let line = format!("worker {worker}, event {event}\n");
                        append_entry(directory, line.as_bytes(), MAX_LOG_BYTES).unwrap();
                    }
                });
            }
        });

        let text = logs.read("router.log");
        let lines: std::collections::HashSet<_> = text.lines().collect();
        assert_eq!(text.lines().count(), 48);
        assert_eq!(lines.len(), 48);
        for worker in 0..4 {
            for event in 0..12 {
                assert!(lines.contains(format!("worker {worker}, event {event}").as_str()));
            }
        }
    }
}
