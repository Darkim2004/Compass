//! Size-capped log for the service host.
//!
//! The installed service has no console, so its messages go to
//! `logs\service.log` under the data directory, which inherits that
//! directory's SYSTEM/Administrators-only ACL. At about 1 MiB the file is
//! rotated to `service.log.1` (one old copy is kept). Foreground hosts also
//! mirror every line to stderr. Before `init`, or if the file cannot be
//! written, lines go to stderr only.

#![cfg_attr(not(windows), allow(dead_code))]

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub(crate) const MAX_LOG_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    fn label(self) -> &'static str {
        match self {
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }
}

pub(crate) struct Log {
    path: PathBuf,
    max_bytes: u64,
    mirror_stderr: bool,
    /// The open file and the bytes it holds.
    file: Mutex<Option<(File, u64)>>,
}

impl Log {
    pub(crate) fn open(dir: &Path, max_bytes: u64, mirror_stderr: bool) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("service.log");
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let length = file.metadata()?.len();
        Ok(Self {
            path,
            max_bytes,
            mirror_stderr,
            file: Mutex::new(Some((file, length))),
        })
    }

    pub(crate) fn write(&self, level: Level, message: &str) {
        let line = format!(
            "{} {:<5} {}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
            level.label(),
            message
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
            let _ = std::fs::rename(&self.path, self.path.with_extension("log.1"));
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

static LOG: OnceLock<Log> = OnceLock::new();

/// Start logging to `dir`. Later calls keep the first log.
pub(crate) fn init(dir: &Path, mirror_stderr: bool) -> std::io::Result<()> {
    let log = Log::open(dir, MAX_LOG_BYTES, mirror_stderr)?;
    let _ = LOG.set(log);
    Ok(())
}

pub(crate) fn write(level: Level, message: &str) {
    match LOG.get() {
        Some(log) => log.write(level, message),
        None => eprintln!("{} {message}", level.label()),
    }
}

pub(crate) fn info(message: &str) {
    write(Level::Info, message);
}

pub(crate) fn warn(message: &str) {
    write(Level::Warn, message);
}

pub(crate) fn error(message: &str) {
    write(Level::Error, message);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_rotates_at_the_size_cap_and_keeps_one_old_copy() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("compass-log-test-{nonce}"));
        let log = Log::open(&dir, 300, false).unwrap();
        for index in 0..40 {
            log.write(Level::Warn, &format!("message number {index}"));
        }
        let current = std::fs::read_to_string(dir.join("service.log")).unwrap();
        let rotated = std::fs::read_to_string(dir.join("service.log.1")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(current.len() <= 300, "{} bytes", current.len());
        assert!(rotated.len() <= 300, "{} bytes", rotated.len());
        assert!(current.contains("message number 39"));
        assert!(current
            .lines()
            .all(|line| line.contains(" WARN  message number ")));
        assert!(!rotated.contains("message number 39"));
    }
}
