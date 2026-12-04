//! Conditions: one vocabulary for "something is wrong" (or worth knowing)
//! shared by the service, the CLI and the launcher.
//!
//! A condition has a severity, defined by what the reader can do about it,
//! and a stable code that clients branch on. The message is for people:
//! no client parses it. Codes are listed, with their meaning, in the table
//! in `docs/ARCHITECTURE.md` (§8.1); a new code is an addition, and a code
//! is never reused for another meaning.

use serde::{Deserialize, Deserializer, Serialize};

/// How bad a condition is for the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// Normal operation or a policy: nothing the user could expect to find
    /// is missing.
    Info,
    /// The component works and its results are right as far as they go,
    /// but coverage or freshness has a gap that does not close by itself
    /// soon.
    Warning,
    /// One request or action failed, or a promise is broken; the component
    /// carries on and the user can act.
    Error,
    /// The component cannot do its job at all. The service never sends it
    /// in a reply (it exits instead); clients derive it from the transport.
    Fatal,
}

impl Severity {
    /// The label a log line carries.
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
    /// The name on the wire and in the store: `info`, `warning`, `error`,
    /// `fatal`.
    pub fn name(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Error => "error",
            Severity::Fatal => "fatal",
        }
    }

    /// The severity `name` names. One a newer peer invented reads as a
    /// warning, so that what carries it is not refused.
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

/// One condition, as the service reports it and the clients show it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Condition {
    pub severity: Severity,
    /// Lowercase, dotted and stable: see [`code`].
    pub code: String,
    pub message: String,
    /// The path the condition is about, when one path is its cause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// How many occurrences this condition stands for (an aggregate of a
    /// code with many paths counts them all).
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

    /// A warning from a peer that sent only text (one that predates
    /// conditions).
    pub fn legacy(message: impl Into<String>) -> Self {
        Self::warning(code::LEGACY, message)
    }
}

/// The codes. Every one is listed in the table in `docs/ARCHITECTURE.md`
/// (a test checks it).
pub mod code {
    // Full scans and the walks behind them.
    /// A folder or file could not be read: access was denied.
    pub const SCAN_ACCESS_DENIED: &str = "scan.access_denied";
    /// A folder or file could not be read for another reason.
    pub const SCAN_FAILED: &str = "scan.failed";
    /// Entries skipped because their names are not valid Unicode (policy).
    pub const SCAN_NON_UNICODE: &str = "scan.non_unicode";
    /// No root is configured or available to scan.
    pub const SCAN_NO_ROOTS: &str = "scan.no_roots";
    /// A volume is scanned and followed without its change journal.
    pub const SCAN_JOURNAL_UNAVAILABLE: &str = "scan.journal_unavailable";
    /// The service created a change journal on a volume that had none, and
    /// follows the volume through it from then on (issue #95).
    pub const SCAN_JOURNAL_CREATED: &str = "scan.journal_created";
    /// A configured root whose drive is not connected: it is not indexed
    /// until the drive is back, and no scan is due for it meanwhile.
    pub const SCAN_DRIVE_MISSING: &str = "scan.drive_missing";

    // The index's own progress.
    /// The cached index is being read.
    pub const INDEX_LOADING: &str = "index.loading";
    /// The changes made since the last run are being replayed.
    pub const INDEX_REPLAYING: &str = "index.replaying";
    /// Names are searchable; their metadata is still being read.
    pub const INDEX_METADATA_PENDING: &str = "index.metadata_pending";

    // Live updates.
    /// A root cannot be watched for changes.
    pub const WATCH_UNAVAILABLE: &str = "watch.unavailable";
    /// A root's watch lost changes or ended; the root is walked again.
    pub const WATCH_EVENTS_LOST: &str = "watch.events_lost";
    /// Changed entries the journal reported could not be placed.
    pub const JOURNAL_UNPLACEABLE: &str = "journal.unplaceable";
    /// A change journal could not be read; a full scan follows.
    pub const JOURNAL_READ_FAILED: &str = "journal.read_failed";

    // The store (the index's cache on disk).
    /// The index could not be saved; it is retried.
    pub const STORE_WRITE_FAILED: &str = "store.write_failed";
    /// The store was unusable, set aside, and is being rebuilt.
    pub const STORE_CORRUPT: &str = "store.corrupt";

    // The service host. Logged as it stops; never sent.
    pub const HOST_DATA_DIRECTORY: &str = "host.data_directory";
    pub const HOST_CONFIGURATION: &str = "host.configuration";
    pub const HOST_PIPE: &str = "host.pipe";
    pub const HOST_FAILED: &str = "host.failed";

    // Reporting.
    /// Stands for the conditions beyond the bound of a reply.
    pub const CONDITIONS_TRUNCATED: &str = "conditions.truncated";
    /// A warning from a peer that sent only text.
    pub const LEGACY: &str = "legacy";

    // Clients (the launcher), in the same shape.
    pub const SERVICE_NOT_RUNNING: &str = "service.not_running";
    pub const SERVICE_NOT_RESPONDING: &str = "service.not_responding";
    pub const SERVICE_REFUSED: &str = "service.refused";
    pub const SERVICE_ERROR: &str = "service.error";
    pub const QUERY_INVALID: &str = "query.invalid";
    /// Explicit extensions outside the kind's category were left out (info).
    pub const QUERY_EXTENSIONS_EXCLUDED: &str = "query.extensions_excluded";
    /// A flag typed in the launcher's bar more than once; the last one
    /// counts (info).
    pub const QUERY_FLAG_REPEATED: &str = "query.flag_repeated";
    pub const ACTION_FAILED: &str = "action.failed";

    // Updates (the launcher and the CLI).
    /// A newer version of Compass is published (info).
    pub const UPDATE_AVAILABLE: &str = "update.available";
    /// Checking for, downloading or installing an update failed.
    pub const UPDATE_FAILED: &str = "update.failed";

    /// Every code, for the documentation check.
    pub const ALL: &[&str] = &[
        SCAN_ACCESS_DENIED,
        SCAN_FAILED,
        SCAN_NON_UNICODE,
        SCAN_NO_ROOTS,
        SCAN_JOURNAL_UNAVAILABLE,
        SCAN_JOURNAL_CREATED,
        SCAN_DRIVE_MISSING,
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
        SERVICE_ERROR,
        QUERY_INVALID,
        QUERY_EXTENSIONS_EXCLUDED,
        QUERY_FLAG_REPEATED,
        ACTION_FAILED,
        UPDATE_AVAILABLE,
        UPDATE_FAILED,
    ];
}

/// The conditions of a reply, or, from a peer that sent only text, one
/// legacy warning per message.
pub fn conditions_or_legacy(conditions: &[Condition], warnings: &[String]) -> Vec<Condition> {
    if conditions.is_empty() {
        warnings.iter().map(Condition::legacy).collect()
    } else {
        conditions.to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severities_are_ordered_and_round_trip() {
        assert!(Severity::Info < Severity::Warning);
        assert!(Severity::Warning < Severity::Error);
        assert!(Severity::Error < Severity::Fatal);
        for severity in [
            Severity::Info,
            Severity::Warning,
            Severity::Error,
            Severity::Fatal,
        ] {
            let json = serde_json::to_string(&severity).unwrap();
            assert_eq!(serde_json::from_str::<Severity>(&json).unwrap(), severity);
        }
        assert_eq!(
            serde_json::to_string(&Severity::Warning).unwrap(),
            "\"warning\""
        );
    }

    #[test]
    fn an_unknown_severity_from_a_newer_peer_reads_as_a_warning() {
        let condition: Condition = serde_json::from_str(
            r#"{"severity":"catastrophic","code":"future.thing","message":"m","count":2}"#,
        )
        .unwrap();
        assert_eq!(condition.severity, Severity::Warning);
        assert_eq!(condition.code, "future.thing");
        assert_eq!(condition.count, 2);
    }

    #[test]
    fn path_and_count_are_optional_on_the_wire() {
        let condition: Condition =
            serde_json::from_str(r#"{"severity":"info","code":"scan.non_unicode","message":"m"}"#)
                .unwrap();
        assert_eq!(condition, Condition::info(code::SCAN_NON_UNICODE, "m"));
        let json = serde_json::to_string(&condition).unwrap();
        assert!(!json.contains("path"), "{json}");

        let with_path = Condition::warning(code::SCAN_ACCESS_DENIED, "m").with_path("C:\\x");
        let json = serde_json::to_string(&with_path).unwrap();
        assert_eq!(serde_json::from_str::<Condition>(&json).unwrap(), with_path);
    }

    #[test]
    fn text_only_warnings_become_legacy_conditions() {
        let legacy = conditions_or_legacy(&[], &["denied".to_owned()]);
        assert_eq!(legacy, vec![Condition::legacy("denied")]);
        assert_eq!(legacy[0].severity, Severity::Warning);
        let typed = vec![Condition::info(code::SCAN_NON_UNICODE, "skipped")];
        assert_eq!(conditions_or_legacy(&typed, &["skipped".to_owned()]), typed);
    }

    #[test]
    fn a_reply_from_before_conditions_still_reads_and_new_replies_keep_warnings() {
        let old: crate::Response =
            serde_json::from_str(r#"{"entries":[],"complete":false,"warnings":["denied"]}"#)
                .unwrap();
        assert!(old.conditions.is_empty() && !old.indexing);
        assert_eq!(old.conditions(), vec![Condition::legacy("denied")]);

        let new = crate::Response {
            warnings: vec!["denied".into()],
            conditions: vec![Condition::warning(code::SCAN_ACCESS_DENIED, "denied")],
            ..crate::Response::default()
        };
        let json = serde_json::to_value(&new).unwrap();
        assert_eq!(json["warnings"][0], "denied");
        assert_eq!(json["conditions"][0]["code"], "scan.access_denied");
        assert_eq!(json["conditions"][0]["severity"], "warning");
        let back: crate::Response = serde_json::from_value(json).unwrap();
        assert_eq!(back, new);
    }

    #[test]
    fn every_code_is_in_the_table_of_the_architecture_document() {
        let document = include_str!("../../../docs/ARCHITECTURE.md");
        let section = document
            .split("### 8.1 Conditions")
            .nth(1)
            .expect("ARCHITECTURE.md has a section 8.1 Conditions");
        for code in code::ALL {
            assert!(
                section.contains(&format!("| `{code}` |")),
                "{code} is missing from the table of ARCHITECTURE.md §8.1"
            );
        }
    }

    #[test]
    fn codes_are_lowercase_dotted_and_unique() {
        let mut seen = std::collections::BTreeSet::new();
        for code in code::ALL {
            assert!(seen.insert(*code), "{code} is listed twice");
            assert!(
                code.chars()
                    .all(|c| c.is_ascii_lowercase() || c == '.' || c == '_'),
                "{code}"
            );
            assert!(*code == code::LEGACY || code.contains('.'), "{code}");
        }
    }
}
