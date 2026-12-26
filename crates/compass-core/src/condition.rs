use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warning,
    Error,
    Fatal,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Severity::Info => "INFO",
            Severity::Warning => "WARN",
            Severity::Error => "ERROR",
            Severity::Fatal => "FATAL",
        }
    }
}

impl Severity {
    pub fn name(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Error => "error",
            Severity::Fatal => "fatal",
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name {
            "info" => Severity::Info,
            "error" => Severity::Error,
            "fatal" => Severity::Fatal,
            _ => Severity::Warning,
        }
    }
}

impl<'de> Deserialize<'de> for Severity {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Severity::from_name(&String::deserialize(deserializer)?))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Condition {
    pub severity: Severity,
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub path: Option<String>,
    #[serde(default = "one")]
    pub count: u32,
}

fn one() -> u32 {
    1
}

impl Condition {
    pub fn new(severity: Severity, code: &str, message: impl Into<String>) -> Self {
        Self {
            severity,
            code: code.to_owned(),
            message: message.into(),
            path: None,
            count: 1,
        }
    }

    pub fn info(code: &str, message: impl Into<String>) -> Self {
        Self::new(Severity::Info, code, message)
    }

    pub fn warning(code: &str, message: impl Into<String>) -> Self {
        Self::new(Severity::Warning, code, message)
    }

    pub fn error(code: &str, message: impl Into<String>) -> Self {
        Self::new(Severity::Error, code, message)
    }

    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    pub fn with_count(mut self, count: u32) -> Self {
        self.count = count;
        self
    }

    pub fn legacy(message: impl Into<String>) -> Self {
        Self::warning(code::LEGACY, message)
    }
}

pub mod code {
    pub const SCAN_ACCESS_DENIED: &str = "scan.access_denied";
    pub const SCAN_FAILED: &str = "scan.failed";
    pub const SCAN_NO_ROOTS: &str = "scan.no_roots";
    pub const SCAN_JOURNAL_UNAVAILABLE: &str = "scan.journal_unavailable";
    pub const SCAN_JOURNAL_CREATED: &str = "scan.journal_created";
    pub const SCAN_DRIVE_MISSING: &str = "scan.drive_missing";
    pub const SCAN_DRIVE_UNREADABLE: &str = "scan.drive_unreadable";
    pub const SCAN_DRIVE_UNSUPPORTED: &str = "scan.drive_unsupported";

    pub const INDEX_LOADING: &str = "index.loading";
    pub const INDEX_REPLAYING: &str = "index.replaying";
    pub const INDEX_METADATA_PENDING: &str = "index.metadata_pending";

    pub const WATCH_UNAVAILABLE: &str = "watch.unavailable";
    pub const WATCH_EVENTS_LOST: &str = "watch.events_lost";
    pub const JOURNAL_UNPLACEABLE: &str = "journal.unplaceable";
    pub const JOURNAL_READ_FAILED: &str = "journal.read_failed";

    pub const STORE_WRITE_FAILED: &str = "store.write_failed";
    pub const STORE_CORRUPT: &str = "store.corrupt";

    pub const HOST_DATA_DIRECTORY: &str = "host.data_directory";
    pub const HOST_CONFIGURATION: &str = "host.configuration";
    pub const HOST_PIPE: &str = "host.pipe";
    pub const HOST_FAILED: &str = "host.failed";

    pub const CONDITIONS_TRUNCATED: &str = "conditions.truncated";
    pub const LEGACY: &str = "legacy";

    pub const SERVICE_NOT_RUNNING: &str = "service.not_running";
    pub const SERVICE_NOT_RESPONDING: &str = "service.not_responding";
    pub const SERVICE_REFUSED: &str = "service.refused";
    pub const SERVICE_NOT_ADMITTED: &str = "service.not_admitted";
    pub const SERVICE_ERROR: &str = "service.error";
    pub const QUERY_INVALID: &str = "query.invalid";
    pub const QUERY_EXTENSIONS_EXCLUDED: &str = "query.extensions_excluded";
    pub const QUERY_FLAG_REPEATED: &str = "query.flag_repeated";
    pub const ACTION_FAILED: &str = "action.failed";

    pub const UPDATE_AVAILABLE: &str = "update.available";
    pub const UPDATE_FAILED: &str = "update.failed";
    pub const RATES_FAILED: &str = "rates.failed";

    pub const ALL: &[&str] = &[
        SCAN_ACCESS_DENIED,
        SCAN_FAILED,
        SCAN_NO_ROOTS,
        SCAN_JOURNAL_UNAVAILABLE,
        SCAN_JOURNAL_CREATED,
        SCAN_DRIVE_MISSING,
        SCAN_DRIVE_UNREADABLE,
        SCAN_DRIVE_UNSUPPORTED,
        INDEX_LOADING,
        INDEX_REPLAYING,
        INDEX_METADATA_PENDING,
        WATCH_UNAVAILABLE,
        WATCH_EVENTS_LOST,
        JOURNAL_UNPLACEABLE,
        JOURNAL_READ_FAILED,
        STORE_WRITE_FAILED,
        STORE_CORRUPT,
        HOST_DATA_DIRECTORY,
        HOST_CONFIGURATION,
        HOST_PIPE,
        HOST_FAILED,
        CONDITIONS_TRUNCATED,
        LEGACY,
        SERVICE_NOT_RUNNING,
        SERVICE_NOT_RESPONDING,
        SERVICE_REFUSED,
        SERVICE_NOT_ADMITTED,
        SERVICE_ERROR,
        QUERY_INVALID,
        QUERY_EXTENSIONS_EXCLUDED,
        QUERY_FLAG_REPEATED,
        ACTION_FAILED,
        UPDATE_AVAILABLE,
        UPDATE_FAILED,
        RATES_FAILED,
    ];
}

pub fn conditions_or_legacy(conditions: &[Condition], warnings: &[String]) -> Vec<Condition> {
    if conditions.is_empty() {
        warnings.iter().map(Condition::legacy).collect()
    } else {
        conditions.to_vec()
    }
}

#[cfg(test)]
mod tests;
