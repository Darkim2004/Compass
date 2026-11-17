//! Size-capped log file for Compass processes that have no console.
//!
//! The service writes `logs\service.log` under its data directory (which
//! inherits that directory's SYSTEM/Administrators-only ACL); the launcher
//! writes `compass-ui.log` under the user's local application data. At about
//! 1 MiB the file is rotated to `<name>.1`, and one old copy is kept. A
//! process may also mirror every line to stderr. Before `init`, or if the
//! file cannot be written, lines go to stderr only.
//!
//! A line is `<local time> <LEVEL> [<code>] <message>`: the level is the
//! severity's label (`INFO`, `WARN`, `ERROR`, `FATAL`), and a line about a
//! condition carries its code, so the log says what a client is told.

use compass_core::{Condition, Severity};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const MAX_LOG_BYTES: u64 = 1024 * 1024;

pub struct Log {
    path: PathBuf,
    max_bytes: u64,
    mirror_stderr: bool,
    /// The open file and the bytes it holds.
    file: Mutex<Option<(File, u64)>>,
}

impl Log {
    /// Open (creating it and `dir` if needed) the log `file_name` in `dir`.
    pub fn open(
        dir: &Path,
        file_name: &str,
        max_bytes: u64,
        mirror_stderr: bool,
    ) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(file_name);
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let length = file.metadata()?.len();
        Ok(Self {
            path,
            max_bytes,
            mirror_stderr,
            file: Mutex::new(Some((file, length))),
        })
    }

    pub fn write(&self, severity: Severity, code: Option<&str>, message: &str) {
        let line = format!(
            "{} {}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
            body(severity, code, message)
        );
        if self.mirror_stderr {
            eprint!("{line}");
        }
        let Ok(mut guard) = self.file.lock() else {
            return;
        };
        let full = guard
            .as_ref()
            .is_some_and(|(_, length)| *length > 0 && length + line.len() as u64 > self.max_bytes);
        if full {
            // Close before renaming: Windows cannot rename an open file.
            *guard = None;
            let mut rotated = self.path.clone().into_os_string();
            rotated.push(".1");
            let _ = std::fs::rename(&self.path, rotated);
        }
        if guard.is_none() {
            *guard = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .ok()
                .map(|file| {
                    let length = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                    (file, length)
                });
        }
        let written = match guard.as_mut() {
            Some((file, length)) => {
                let ok = file.write_all(line.as_bytes()).is_ok();
                if ok {
                    *length += line.len() as u64;
                }
                ok
            }
            None => false,
        };
        if !written && !self.mirror_stderr {
            eprint!("{line}");
        }
    }
}

/// A line without its time: the label padded to the longest one, then the
/// code when there is one, then the message.
fn body(severity: Severity, code: Option<&str>, message: &str) -> String {
    match code {
        Some(code) => format!("{:<5} {code} {message}", severity.label()),
        None => format!("{:<5} {message}", severity.label()),
    }
}

static LOG: OnceLock<Log> = OnceLock::new();

/// Start logging to `file_name` in `dir`. Later calls keep the first log.
pub fn init(dir: &Path, file_name: &str, mirror_stderr: bool) -> std::io::Result<()> {
    let log = Log::open(dir, file_name, MAX_LOG_BYTES, mirror_stderr)?;
    let _ = LOG.set(log);
    Ok(())
}

pub fn write(severity: Severity, code: Option<&str>, message: &str) {
    match LOG.get() {
        Some(log) => log.write(severity, code, message),
        None => eprintln!("{}", body(severity, code, message)),
    }
}

pub fn info(message: &str) {
    write(Severity::Info, None, message);
}

pub fn warn(message: &str) {
    write(Severity::Warning, None, message);
}

pub fn error(message: &str) {
    write(Severity::Error, None, message);
}

/// The process cannot go on; `code` says why.
pub fn fatal(code: &str, message: &str) {
    write(Severity::Fatal, Some(code), message);
}

/// Log a condition at its severity, with its code.
pub fn condition(condition: &Condition) {
    write(
        condition.severity,
        Some(&condition.code),
        &condition.message,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            Self(std::env::temp_dir().join(format!("compass-log-{tag}-{nonce}")))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn log_rotates_at_the_size_cap_and_keeps_one_old_copy() {
        let dir = TempDir::new("rotate");
        let log = Log::open(&dir.0, "service.log", 300, false).unwrap();
        for index in 0..40 {
            log.write(Severity::Warning, None, &format!("message number {index}"));
        }
        let current = std::fs::read_to_string(dir.0.join("service.log")).unwrap();
        let rotated = std::fs::read_to_string(dir.0.join("service.log.1")).unwrap();
        assert!(current.len() <= 300, "{} bytes", current.len());
        assert!(rotated.len() <= 300, "{} bytes", rotated.len());
        assert!(current.contains("message number 39"));
        assert!(current
            .lines()
            .all(|line| line.contains(" WARN  message number ")));
        assert!(!rotated.contains("message number 39"));
    }

    #[test]
    fn lines_carry_the_level_and_any_code() {
        let dir = TempDir::new("lines");
        let log = Log::open(&dir.0, "compass-ui.log", MAX_LOG_BYTES, false).unwrap();
        log.write(Severity::Info, None, "started");
        log.write(Severity::Fatal, Some("host.pipe"), "cannot create the pipe");
        log.write(
            Severity::Warning,
            Some("scan.access_denied"),
            "cannot read C:\\x: Access is denied",
        );
        let text = std::fs::read_to_string(dir.0.join("compass-ui.log")).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        // `2026-11-16 10:00:01.123 ` is 24 characters.
        assert_eq!(&lines[0][24..], "INFO  started");
        assert_eq!(&lines[1][24..], "FATAL host.pipe cannot create the pipe");
        assert_eq!(
            &lines[2][24..],
            "WARN  scan.access_denied cannot read C:\\x: Access is denied"
        );
    }
}
