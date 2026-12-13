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
    file: Mutex<Option<(File, u64)>>,
}

impl Log {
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

fn body(severity: Severity, code: Option<&str>, message: &str) -> String {
    match code {
        Some(code) => format!("{:<5} {code} {message}", severity.label()),
        None => format!("{:<5} {message}", severity.label()),
    }
}

static LOG: OnceLock<Log> = OnceLock::new();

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

pub fn fatal(code: &str, message: &str) {
    write(Severity::Fatal, Some(code), message);
}

pub fn condition(condition: &Condition) {
    write(
        condition.severity,
        Some(&condition.code),
        &condition.message,
    );
}

#[derive(Debug, Default)]
pub struct Recurring {
    told: Option<String>,
}

impl Recurring {
    pub const fn new() -> Self {
        Self { told: None }
    }

    pub fn failed(&mut self, message: &str) -> bool {
        if self.told.as_deref() == Some(message) {
            return false;
        }
        self.told = Some(message.to_owned());
        true
    }

    pub fn recovered(&mut self) -> bool {
        self.told.take().is_some()
    }
}

#[cfg(test)]
mod tests;
