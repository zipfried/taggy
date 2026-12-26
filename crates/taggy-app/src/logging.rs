use std::backtrace::Backtrace;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once, OnceLock};

use directories::ProjectDirs;

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const LOG_FILE_NAME: &str = "taggy.log";
const CRASH_LOG_FILE_NAME: &str = "crash.log";

static LOGGER: OnceLock<Mutex<RollingLog>> = OnceLock::new();
static PANIC_HOOK_ONCE: Once = Once::new();

#[derive(Debug)]
struct RollingLog {
    path: PathBuf,
    max_bytes: u64,
}

impl RollingLog {
    fn new(path: PathBuf, max_bytes: u64) -> Self {
        Self { path, max_bytes }
    }

    fn backup_path(&self) -> PathBuf {
        let mut name = self.path.as_os_str().to_os_string();
        name.push(".old");
        PathBuf::from(name)
    }

    fn rotate_if_needed(&self) -> std::io::Result<()> {
        let Ok(meta) = std::fs::metadata(&self.path) else {
            return Ok(());
        };
        if meta.len() < self.max_bytes {
            return Ok(());
        }
        let backup = self.backup_path();
        if backup.exists() {
            let _ = std::fs::remove_file(&backup);
        }
        std::fs::rename(&self.path, &backup)
    }

    fn append(&self, level: &str, message: &str) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let _ = self.rotate_if_needed();
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        let ts = now_timestamp();
        writeln!(file, "[{ts}] [{level}] {message}")
    }
}

fn now_timestamp() -> String {
    jiff::Timestamp::now().to_string()
}

/// Directory storing local operational logs (`taggy.log`, `taggy.log.old`, `crash.log`).
pub fn logs_dir() -> Option<PathBuf> {
    let dirs = ProjectDirs::from("dev", "taggy", "taggy")?;
    #[cfg(test)]
    {
        Some(dirs.cache_dir().join("test-logs"))
    }
    #[cfg(not(test))]
    {
        Some(dirs.data_local_dir().join("logs"))
    }
}

fn logger() -> Option<&'static Mutex<RollingLog>> {
    let log_dir = logs_dir()?;
    Some(
        LOGGER.get_or_init(|| {
            Mutex::new(RollingLog::new(log_dir.join(LOG_FILE_NAME), MAX_LOG_BYTES))
        }),
    )
}

/// Initialize the local rolling log directory and logger handle.
pub fn init() {
    if let Some(dir) = logs_dir() {
        let _ = std::fs::create_dir_all(&dir);
    }
    let _ = logger();
}

fn write_log(level: &str, msg: &str) {
    if let Some(lock) = logger()
        && let Ok(guard) = lock.lock()
    {
        let _ = guard.append(level, msg);
    }
}

pub fn info(msg: impl AsRef<str>) {
    write_log("INFO", msg.as_ref());
}

pub fn warn(msg: impl AsRef<str>) {
    write_log("WARN", msg.as_ref());
}

#[allow(dead_code)] // Wired by Wave 2b (state.rs).
pub fn error(msg: impl AsRef<str>) {
    write_log("ERROR", msg.as_ref());
}

fn format_panic_payload(info: &PanicHookInfo<'_>) -> String {
    if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

fn format_crash_report(
    timestamp: &str,
    version: &str,
    thread_name: &str,
    location: Option<String>,
    payload: &str,
    backtrace: &Backtrace,
) -> String {
    let loc = location.unwrap_or_else(|| "<unknown location>".to_string());
    format!(
        "=== Taggy Crash Report ===\n\
         Timestamp: {timestamp}\n\
         Version:   {version}\n\
         Thread:    {thread_name}\n\
         Location:  {loc}\n\
         Message:   {payload}\n\
         Backtrace:\n\
         {backtrace}\n\n"
    )
}

fn append_crash_report(path: &Path, report: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file: File = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(report.as_bytes())?;
    file.sync_all()
}

/// Install a panic hook that writes timestamped panic details and a forced backtrace
/// to `ProjectDirs::data_local_dir()/logs/crash.log` before delegating to the previous hook.
pub fn install_panic_hook() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic_info| {
            let ts = now_timestamp();
            let thread = std::thread::current();
            let thread_name = thread.name().unwrap_or("<unnamed>");
            let location = panic_info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
            let payload = format_panic_payload(panic_info);
            let backtrace = Backtrace::force_capture();
            let report = format_crash_report(
                &ts,
                env!("CARGO_PKG_VERSION"),
                thread_name,
                location,
                &payload,
                &backtrace,
            );

            if let Some(dir) = logs_dir() {
                let _ = append_crash_report(&dir.join(CRASH_LOG_FILE_NAME), &report);
            }
            write_log(
                "ERROR",
                &format!("panic on thread {thread_name}: {payload}"),
            );

            prev(panic_info);
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn rolling_log_appends_and_rotates_to_old_backup() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("taggy.log");
        let log = RollingLog::new(path.clone(), 80);

        log.append("INFO", "first entry").unwrap();
        assert!(path.is_file());
        assert!(!log.backup_path().exists());

        // Exceed 80-byte threshold so the next append rotates taggy.log -> taggy.log.old.
        log.append("WARN", &"x".repeat(90)).unwrap();
        log.append("ERROR", "after first rotation").unwrap();

        let backup = log.backup_path();
        assert!(backup.is_file(), "expected rotated .old backup");
        let old_text = std::fs::read_to_string(&backup).unwrap();
        let cur_text = std::fs::read_to_string(&path).unwrap();
        assert!(old_text.contains("[INFO] first entry"));
        assert!(old_text.contains("[WARN] "));
        assert!(cur_text.contains("[ERROR] after first rotation"));
        assert!(!cur_text.contains("[INFO] first entry"));

        // Second rotation overwrites the previous .old backup cleanly.
        log.append("INFO", &"y".repeat(90)).unwrap();
        log.append("INFO", "after second rotation").unwrap();
        let old_text_2 = std::fs::read_to_string(&backup).unwrap();
        let cur_text_2 = std::fs::read_to_string(&path).unwrap();
        assert!(old_text_2.contains("[ERROR] after first rotation"));
        assert!(!old_text_2.contains("[INFO] first entry"));
        assert!(cur_text_2.contains("[INFO] after second rotation"));
    }

    #[test]
    fn crash_report_formats_and_writes_to_disk() {
        let dir = tempdir().unwrap();
        let crash_path = dir.path().join("logs").join("crash.log");
        let bt = Backtrace::force_capture();
        let report = format_crash_report(
            "2026-01-01T00:00:00Z",
            "0.3.0",
            "main",
            Some("src/main.rs:42:5".to_string()),
            "boom",
            &bt,
        );
        append_crash_report(&crash_path, &report).unwrap();
        let content = std::fs::read_to_string(&crash_path).unwrap();
        assert!(content.contains("Taggy Crash Report"));
        assert!(content.contains("src/main.rs:42:5"));
        assert!(content.contains("Message:   boom"));
        assert!(content.contains("Backtrace:"));
    }
}
