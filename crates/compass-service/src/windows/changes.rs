use super::state::{aggregated, MAX_CONDITIONS_PER_CODE};
use crate::log;
use compass_core::condition::code;
use compass_core::{path_identity_key, Condition, Severity};
use std::borrow::Cow;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;

const BLOCKING: [&str; 3] = [
    code::SCAN_ACCESS_DENIED,
    code::SCAN_FAILED,
    code::SCAN_NO_ROOTS,
];
const READ_AGAIN: [&str; 2] = [code::SCAN_ACCESS_DENIED, code::SCAN_FAILED];

pub(super) struct Counted {
    code: &'static str,
    before: &'static str,
    after: &'static str,
}

pub(super) const UNPLACEABLE: Counted = Counted {
    code: code::JOURNAL_UNPLACEABLE,
    before: "",
    after: " changed entries under ",
};

pub(super) const JOURNAL_NON_UNICODE: Counted = Counted {
    code: code::SCAN_NON_UNICODE,
    before: "skipped ",
    after: " changed entries with non-Unicode names under ",
};

pub(super) const SCAN_NON_UNICODE: Counted = Counted {
    code: code::SCAN_NON_UNICODE,
    before: "skipped ",
    after: " NTFS entries with non-Unicode names (and their contents) under ",
};

pub(super) const METADATA_UNAVAILABLE: Counted = Counted {
    code: code::SCAN_FAILED,
    before: "metadata is unavailable for ",
    after: " NTFS files under ",
};

const COUNTED: [&Counted; 4] = [
    &UNPLACEABLE,
    &JOURNAL_NON_UNICODE,
    &SCAN_NON_UNICODE,
    &METADATA_UNAVAILABLE,
];

impl Counted {
    pub(super) fn message(&self, count: usize, rest: impl Display) -> String {
        format!("{}{count}{}{rest}", self.before, self.after)
    }

    fn reason(&self, condition: &Condition) -> Option<String> {
        if condition.code != self.code {
            return None;
        }
        let counted = format!("{}{}{}", self.before, condition.count, self.after);
        let rest = condition.message.strip_prefix(&counted)?;
        Some(format!("{}#{}{rest}", self.before, self.after))
    }
}

pub(super) fn reason(condition: &Condition) -> Cow<'_, str> {
    if condition.count > 1 {
        let summary = format!(" (and {} more)", condition.count - 1);
        if let Some(first) = condition.message.strip_suffix(&summary) {
            return Cow::Borrowed(first);
        }
    }
    COUNTED
        .iter()
        .find_map(|counted| counted.reason(condition))
        .map_or(Cow::Borrowed(condition.message.as_str()), Cow::Owned)
}

pub(super) fn alike(old: &Condition, new: &Condition) -> bool {
    old.severity == new.severity
        && old.code == new.code
        && old.path == new.path
        && reason(old) == reason(new)
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Subject {
    Path(String),
    Unit(String),
}

#[derive(Clone, Debug)]
pub(super) struct Tracked {
    pub(super) subject: Subject,
    pub(super) owner: Option<String>,
    pub(super) condition: Condition,
}

impl Tracked {
    pub(super) fn of_unit(unit: &str, condition: Condition) -> Self {
        let subject = match &condition.path {
            Some(path) => Subject::Path(path_identity_key(path)),
            None => Subject::Unit(unit.to_owned()),
        };
        Self {
            subject,
            owner: Some(unit.to_owned()),
            condition,
        }
    }

    pub(super) fn at(key: String, owner: Option<String>, condition: Condition) -> Self {
        Self {
            subject: Subject::Path(key),
            owner,
            condition,
        }
    }

    fn key(&self) -> (Subject, String) {
        (self.subject.clone(), self.condition.code.clone())
    }
}

type Identity = (Severity, Option<String>, String);

fn identity(condition: &Condition) -> Identity {
    (
        condition.severity,
        condition.path.clone(),
        reason(condition).into_owned(),
    )
}

struct Group {
    first: Tracked,
    counts: BTreeMap<Identity, usize>,
}

pub(super) struct Diff {
    pub(super) appeared: Vec<Condition>,
    pub(super) gone: Vec<Tracked>,
}

pub(super) fn diff(before: Vec<Tracked>, after: &[Tracked]) -> Diff {
    let mut old: BTreeMap<(Subject, String), Group> = BTreeMap::new();
    for tracked in before {
        let seen = identity(&tracked.condition);
        match old.entry(tracked.key()) {
            Entry::Occupied(mut group) => *group.get_mut().counts.entry(seen).or_default() += 1,
            Entry::Vacant(slot) => {
                slot.insert(Group {
                    first: tracked,
                    counts: BTreeMap::from([(seen, 1)]),
                });
            }
        }
    }
    let mut present = BTreeSet::new();
    let mut appeared = Vec::new();
    for tracked in after {
        let key = tracked.key();
        let left = old
            .get_mut(&key)
            .and_then(|group| group.counts.get_mut(&identity(&tracked.condition)))
            .filter(|left| **left > 0);
        match left {
            Some(left) => *left -= 1,
            None => appeared.push(tracked.condition.clone()),
        }
        present.insert(key);
    }
    let gone = old
        .into_iter()
        .filter(|(key, _)| !present.contains(key))
        .map(|(_, group)| group.first)
        .collect();
    Diff { appeared, gone }
}

pub(super) struct Evidence<'a> {
    pub(super) vouched: &'a dyn Fn(Option<&str>) -> bool,
    pub(super) read: &'a [Tracked],
    pub(super) observed: &'a dyn Fn(&str, &str) -> bool,
}

#[derive(Default)]
struct Blockers {
    paths: BTreeSet<String>,
    units: BTreeSet<String>,
}

impl Blockers {
    fn of(read: &[Tracked]) -> Self {
        let mut blockers = Self::default();
        for tracked in read
            .iter()
            .filter(|tracked| BLOCKING.contains(&tracked.condition.code.as_str()))
        {
            match &tracked.subject {
                Subject::Path(key) => blockers.paths.insert(key.clone()),
                Subject::Unit(unit) => blockers.units.insert(unit.clone()),
            };
        }
        blockers
    }

    fn block(&self, gone: &Tracked) -> bool {
        if gone
            .owner
            .as_ref()
            .is_some_and(|owner| self.units.contains(owner))
        {
            return true;
        }
        match &gone.subject {
            Subject::Path(key) => ancestry(key).any(|prefix| self.paths.contains(prefix)),
            Subject::Unit(_) => false,
        }
    }
}

fn ancestry(key: &str) -> impl Iterator<Item = &str> {
    std::iter::once(key).chain(
        key.match_indices('/')
            .rev()
            .flat_map(move |(at, _)| [&key[..at], &key[..=at]]),
    )
}

pub(super) fn settled(gone: Vec<Tracked>, evidence: &Evidence<'_>) -> Vec<Cleared> {
    let blockers = Blockers::of(evidence.read);
    gone.into_iter()
        .filter(|gone| (evidence.vouched)(gone.owner.as_deref()))
        .filter(|gone| !blockers.block(gone))
        .map(|gone| cleared(gone, evidence))
        .collect()
}

fn cleared(gone: Tracked, evidence: &Evidence<'_>) -> Cleared {
    let Tracked {
        subject,
        owner,
        condition,
    } = gone;
    let code = condition.code;
    match subject {
        Subject::Path(key) => {
            let path = condition.path.unwrap_or_else(|| key.clone());
            if READ_AGAIN.contains(&code.as_str()) && (evidence.observed)(&key, &path) {
                Cleared::Readable { code, path }
            } else {
                Cleared::Resolved {
                    code,
                    subject: Some(path),
                }
            }
        }
        Subject::Unit(_) => Cleared::Resolved {
            code,
            subject: owner.filter(|unit| !unit.is_empty()),
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Cleared {
    Readable {
        code: String,
        path: String,
    },
    Resolved {
        code: String,
        subject: Option<String>,
    },
    Issue(String),
}

impl Cleared {
    fn kind(&self) -> (u8, &str) {
        match self {
            Cleared::Readable { code, .. } => (0, code),
            Cleared::Resolved { code, .. } => (1, code),
            Cleared::Issue(_) => (2, ""),
        }
    }

    fn line(&self) -> String {
        match self {
            Cleared::Readable { path, .. } => format!("{path} can be read again"),
            Cleared::Resolved {
                code,
                subject: Some(subject),
            } => format!("resolved: {code} {subject}"),
            Cleared::Resolved {
                code,
                subject: None,
            } => format!("resolved: {code}"),
            Cleared::Issue(key) => format!("resolved: {key}"),
        }
    }

    fn rest(&self, count: usize) -> String {
        match self {
            Cleared::Readable { code, .. } => {
                format!("{count} more paths can be read again ({code})")
            }
            Cleared::Resolved { code, .. } => format!("resolved: {count} more {code}"),
            Cleared::Issue(_) => format!("resolved: {count} more conditions"),
        }
    }
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Changes {
    pub(super) appeared: Vec<Condition>,
    pub(super) cleared: Vec<Cleared>,
}

impl Changes {
    pub(super) fn log(&self) {
        for condition in aggregated(self.appeared.iter().collect()) {
            log::condition(&condition);
        }
        for line in self.cleared_lines() {
            log::info(&line);
        }
    }

    pub(super) fn cleared_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let mut kinds: Vec<(&Cleared, usize)> = Vec::new();
        for cleared in &self.cleared {
            let at = match kinds
                .iter()
                .position(|(first, _)| first.kind() == cleared.kind())
            {
                Some(at) => at,
                None => {
                    kinds.push((cleared, 0));
                    kinds.len() - 1
                }
            };
            kinds[at].1 += 1;
            if kinds[at].1 <= MAX_CONDITIONS_PER_CODE {
                lines.push(cleared.line());
            }
        }
        for (first, count) in kinds {
            if count > MAX_CONDITIONS_PER_CODE {
                lines.push(first.rest(count - MAX_CONDITIONS_PER_CODE));
            }
        }
        lines
    }
}

#[cfg(test)]
mod tests;
