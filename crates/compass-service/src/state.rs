use super::changes::{alike, diff, settled, Changes, Cleared, Evidence, Tracked};
use super::delta::DeltaParts;
use super::drives::Fingerprint;
use super::scope::{identity, key_is_under, remove_key_subtree};
use super::units::Unit;
use crate::log;
use crate::{Followed, Status};
use anyhow::Result;
use compass_core::condition::code;
use compass_core::{
    path_identity_key, Condition, Response, SearchIndex, SearchRequest, Severity, UnopenedDrive,
    VolumeId,
};
use compass_windows::volume_root;
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{SystemTime, UNIX_EPOCH};

mod unopened;
mod viewer;
mod volumes;
pub(crate) use viewer::Viewer;
use viewer::{told, Eyes};
use volumes::Held;

const MAX_REPLY_CONDITIONS: usize = 32;
pub(super) const MAX_CONDITIONS_PER_CODE: usize = 8;

pub(super) const WATCH_ISSUE: &str = "watch:";
pub(super) const JOURNAL_ISSUE: &str = "journal:";
pub(super) const JOURNAL_READ_ISSUE: &str = "journal-read:";
pub(super) const PERSIST_ISSUE: &str = "persist";
pub(super) const CORRUPT_ISSUE: &str = "store-corrupt";
pub(super) const REPLAY_ISSUE: &str = "replay";
pub(super) const LOADING_ISSUE: &str = "cache";
const PENDING_ISSUE: &str = "metadata-pending";
const MISSING_ISSUE: &str = "missing:";
const UNREADABLE_DRIVE_ISSUE: &str = "unreadable:";

pub(super) type SharedState = Arc<RwLock<State>>;

pub(super) type IndexCell = Arc<RwLock<SearchIndex>>;

pub(super) fn new_index_cell(index: SearchIndex) -> IndexCell {
    Arc::new(RwLock::new(index))
}

pub(super) fn read_index(cell: &IndexCell) -> RwLockReadGuard<'_, SearchIndex> {
    cell.read().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn write_index(cell: &IndexCell) -> RwLockWriteGuard<'_, SearchIndex> {
    cell.write().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct FullScan {
    pub(super) index: IndexCell,
    pub(super) scanned: Vec<(String, UnitScan)>,
    pub(super) whole: bool,
    pub(super) unreadable: Vec<Condition>,
    pub(super) rescan_reason: Option<String>,
    pub(super) awaiting: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct UnitScan {
    pub(super) complete: bool,
    pub(super) conditions: Vec<Condition>,
    pub(super) followed: Followed,
    pub(super) scanned_unix: Option<i64>,
    pub(super) caught_up_unix: Option<i64>,
}

impl UnitScan {
    fn resumed() -> Self {
        Self {
            complete: true,
            followed: Followed::Journal,
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Due {
    pub(super) all: bool,
    pub(super) units: BTreeSet<String>,
}

impl Due {
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        !self.all && self.units.is_empty()
    }

    pub(super) fn covers(&self, key: &str) -> bool {
        self.all || self.units.contains(key)
    }
}

fn is_unreadable(condition: &Condition) -> bool {
    condition.code == code::SCAN_ACCESS_DENIED && condition.path.is_some()
}

fn is_gap(condition: &Condition) -> bool {
    condition.severity >= Severity::Warning && !condition.code.starts_with("store.")
}

fn unit_of_key<'a>(units: &'a [Unit], key: &str) -> Option<&'a str> {
    units
        .iter()
        .filter(|unit| {
            unit.roots
                .iter()
                .any(|root| key_is_under(key, &identity(root)))
        })
        .map(|unit| unit.key.as_str())
        .max_by_key(|unit| unit.len())
}

fn issue_owner<'a>(units: &'a [Unit], key: &str) -> Option<&'a str> {
    if let Some(root) = key.strip_prefix(WATCH_ISSUE) {
        return unit_of_key(units, root);
    }
    [JOURNAL_ISSUE, JOURNAL_READ_ISSUE]
        .iter()
        .find_map(|prefix| key.strip_prefix(prefix))
        .and_then(|unit| units.iter().find(|known| known.key == unit))
        .map(|unit| unit.key.as_str())
}

pub(super) struct State {
    search: IndexCell,
    last_full_scan_unix: Option<i64>,
    last_update_unix: Option<i64>,
    last_rescan_reason: Option<String>,
    scan_in_progress: bool,
    scanning: BTreeSet<String>,
    names_only: BTreeSet<String>,
    units: Vec<Unit>,
    scans: BTreeMap<String, UnitScan>,
    updates: BTreeMap<String, i64>,
    path_issues: BTreeMap<String, Condition>,
    issues: BTreeMap<String, Condition>,
    awaiting: BTreeSet<String>,
    fingerprints: BTreeMap<String, Fingerprint>,
    served: BTreeSet<String>,
    unopened: Vec<UnopenedDrive>,
}

impl State {
    #[cfg(test)]
    pub(super) fn new(entries: Vec<compass_core::Entry>) -> Self {
        Self::with_index(SearchIndex::new(entries))
    }

    pub(super) fn loading() -> Self {
        let mut state = Self::with_index(SearchIndex::default());
        state.issues.insert(
            LOADING_ISSUE.into(),
            Condition::info(
                code::INDEX_LOADING,
                "loading the cached index; results are not available yet",
            ),
        );
        state
    }

    pub(super) fn publish_cached(&mut self, index: SearchIndex) {
        self.search = new_index_cell(index);
        self.names_only.clear();
        self.issues.remove(LOADING_ISSUE);
    }

    pub(super) fn set_units(&mut self, units: Vec<Unit>) {
        self.units = units;
    }

    pub(super) fn depart(
        &mut self,
        unit: &Unit,
        volume: Option<VolumeId>,
        missing: Vec<Condition>,
    ) -> usize {
        self.units.retain(|known| known.key != unit.key);
        self.scans.remove(&unit.key);
        self.updates.remove(&unit.key);
        self.names_only.remove(&unit.key);
        self.fingerprints.remove(&unit.key);
        self.served.remove(&unit.key);
        let alone = std::slice::from_ref(unit);
        let on_it = |key: &String| unit_of_key(alone, key).is_some();
        self.path_issues.retain(|key, _| !on_it(key));
        self.issues
            .retain(|key, _| issue_owner(alone, key).is_none());
        self.awaiting.remove(&unit.key);
        let removed = {
            let mut index = write_index(&self.search);
            let before = index.len();
            let volume = volume.or_else(|| index.volume_at(&unit.volume.to_string_lossy()));
            if let Some(volume) = volume {
                index.forget_volume(volume);
            }
            for root in &unit.roots {
                index.delete_subtree(&root.to_string_lossy());
                index.reveal(&root.to_string_lossy());
            }
            before - index.len()
        };
        self.last_update_unix = now_unix();
        for condition in missing {
            let Some(path) = condition.path.clone() else {
                continue;
            };
            self.set_issue(
                format!("{MISSING_ISSUE}{}", path_identity_key(&path)),
                Some(condition),
            );
        }
        removed
    }

    pub(super) fn arrive(&mut self, unit: Unit) {
        for root in &unit.roots {
            self.set_issue(format!("{MISSING_ISSUE}{}", identity(root)), None);
        }
        self.units.retain(|known| known.key != unit.key);
        self.units.push(unit);
    }

    pub(super) fn resume_unit(
        &mut self,
        unit: Unit,
        recovery: Vec<Condition>,
        scanned_unix: Option<i64>,
    ) {
        let key = unit.key.clone();
        {
            let mut index = write_index(&self.search);
            for root in &unit.roots {
                index.hide(&root.to_string_lossy());
            }
        }
        self.arrive(unit);
        self.awaiting.remove(&key);
        self.served.insert(key.clone());
        let scan = UnitScan {
            scanned_unix,
            ..UnitScan::resumed()
        };
        self.scans.insert(key, scan);
        self.set_replaying();
        let restored = self.add_path_issues(recovery);
        if !restored.is_empty() {
            log::info(&format!(
                "restored {} unreadable paths of the volume",
                restored.len()
            ));
        }
        self.last_update_unix = now_unix();
    }

    pub(super) fn fingerprint(&self, key: &str) -> Option<&Fingerprint> {
        self.fingerprints.get(key)
    }

    pub(super) fn set_fingerprint(&mut self, key: &str, fingerprint: Option<Fingerprint>) {
        match fingerprint {
            Some(fingerprint) => self.fingerprints.insert(key.to_owned(), fingerprint),
            None => self.fingerprints.remove(key),
        };
    }

    pub(super) fn last_full_scan_unix(&self) -> Option<i64> {
        self.last_full_scan_unix
    }

    pub(super) fn scanned_unix(&self, key: &str) -> Option<i64> {
        self.scans.get(key).and_then(|scan| scan.scanned_unix)
    }

    pub(super) fn set_scanned(&mut self, key: &str, scanned_unix: Option<i64>) {
        if let Some(scan) = self.scans.get_mut(key) {
            scan.scanned_unix = scanned_unix;
        }
    }

    pub(super) fn note_caught_up<'a>(&mut self, keys: impl Iterator<Item = &'a String>, at: i64) {
        for key in keys {
            if let Some(scan) = self.scans.get_mut(key) {
                scan.caught_up_unix = Some(at);
            }
        }
    }

    pub(super) fn note_update(&mut self, key: &str) {
        if let Some(now) = now_unix() {
            self.updates.insert(key.to_owned(), now);
        }
    }

    pub(super) fn entries_dropped(&mut self, key: &str) {
        if let Some(scan) = self.scans.get_mut(key) {
            scan.scanned_unix = None;
            scan.caught_up_unix = None;
        }
        self.updates.remove(key);
    }

    pub(super) fn await_probe(&mut self, key: &str) {
        self.awaiting.insert(key.to_owned());
    }

    pub(super) fn is_replaying(&self) -> bool {
        self.issues.contains_key(REPLAY_ISSUE)
    }

    pub(super) fn set_replaying(&mut self) {
        self.issues.insert(
            REPLAY_ISSUE.into(),
            Condition::info(
                code::INDEX_REPLAYING,
                "replaying the changes made since Compass last ran",
            ),
        );
    }

    pub(super) fn set_unreadable_drives(&mut self, unreadable: Vec<Condition>) {
        let unreadable: BTreeMap<String, Condition> = unreadable
            .into_iter()
            .filter_map(|condition| {
                let drive = path_identity_key(condition.path.as_deref()?);
                Some((format!("{UNREADABLE_DRIVE_ISSUE}{drive}"), condition))
            })
            .collect();
        let over: Vec<String> = self
            .issues
            .keys()
            .filter(|key| key.starts_with(UNREADABLE_DRIVE_ISSUE) && !unreadable.contains_key(*key))
            .cloned()
            .collect();
        for key in over {
            self.set_issue(key, None);
        }
        for (key, condition) in unreadable {
            self.set_issue(key, Some(condition));
        }
    }

    fn on_unreadable_drive(&self, path: &Path) -> bool {
        volume_root(path).is_ok_and(|drive| {
            let key = format!("{UNREADABLE_DRIVE_ISSUE}{}", identity(&drive));
            self.issues.contains_key(&key)
        })
    }

    pub(super) fn set_missing(&mut self, missing: Vec<Condition>) {
        for condition in missing {
            if let Some(path) = condition.path.clone() {
                self.set_issue(
                    format!("{MISSING_ISSUE}{}", path_identity_key(&path)),
                    Some(condition),
                );
            }
        }
    }

    pub(super) fn resume(
        &mut self,
        last_full_scan_unix: Option<i64>,
        recovery: Vec<Condition>,
        resumed: &[String],
    ) {
        for unit in resumed {
            self.served.insert(unit.clone());
            self.scans.insert(unit.clone(), UnitScan::resumed());
        }
        self.last_full_scan_unix = last_full_scan_unix;
        self.set_replaying();
        let restored = self.add_path_issues(recovery);
        if !restored.is_empty() {
            log::info(&format!(
                "restored {} unreadable paths from the saved index",
                restored.len()
            ));
            for condition in aggregated(restored.iter().collect()) {
                log::condition(&condition);
            }
        }
    }

    pub(super) fn due(&self) -> Due {
        let missing = self.issues.keys().any(|key| key.starts_with(MISSING_ISSUE));
        let mut due = Due {
            all: self.scans.is_empty() && self.units.is_empty() && !missing,
            ..Due::default()
        };
        let settled = |scan: &UnitScan| scan.complete && !scan.conditions.iter().any(is_gap);
        for unit in &self.units {
            if !self.scans.get(&unit.key).is_some_and(settled) {
                due.units.insert(unit.key.clone());
            }
        }
        for (key, scan) in &self.scans {
            let known = self.units.iter().any(|unit| unit.key == *key);
            if !known && !settled(scan) {
                due.all = true;
            }
        }
        let mut owner = |unit: Option<&str>| match unit {
            Some(unit) => {
                due.units.insert(unit.to_owned());
            }
            None => due.all = true,
        };
        for (key, condition) in &self.path_issues {
            if !is_unreadable(condition) {
                owner(unit_of_key(&self.units, key));
            }
        }
        for (key, condition) in &self.issues {
            let of_a_drive = [MISSING_ISSUE, UNREADABLE_DRIVE_ISSUE]
                .iter()
                .any(|prefix| key.starts_with(prefix));
            if is_gap(condition) && !of_a_drive {
                owner(issue_owner(&self.units, key));
            }
        }
        due
    }

    #[cfg(test)]
    pub(super) fn needs_full_scan(&self) -> bool {
        !self.due().is_empty()
    }

    pub(super) fn recovery(&self) -> Vec<Condition> {
        self.path_issues
            .values()
            .filter(|condition| is_unreadable(condition))
            .cloned()
            .collect()
    }

    pub(super) fn unreadable_paths(&self) -> Vec<(String, String)> {
        self.path_issues
            .iter()
            .filter(|(_, condition)| is_unreadable(condition))
            .filter_map(|(key, condition)| Some((key.clone(), condition.path.clone()?)))
            .collect()
    }

    fn add_path_issues(&mut self, conditions: Vec<Condition>) -> Vec<Condition> {
        let mut added = Vec::new();
        for condition in conditions {
            let Some(path) = &condition.path else {
                continue;
            };
            self.path_issues
                .insert(path_identity_key(path), condition.clone());
            added.push(condition);
        }
        added
    }

    pub(super) fn with_index(search: SearchIndex) -> Self {
        Self {
            search: new_index_cell(search),
            last_full_scan_unix: None,
            last_update_unix: None,
            last_rescan_reason: None,
            scan_in_progress: false,
            scanning: BTreeSet::new(),
            names_only: BTreeSet::new(),
            units: Vec::new(),
            scans: BTreeMap::new(),
            updates: BTreeMap::new(),
            path_issues: BTreeMap::new(),
            issues: BTreeMap::new(),
            awaiting: BTreeSet::new(),
            fingerprints: BTreeMap::new(),
            served: BTreeSet::new(),
            unopened: Vec::new(),
        }
    }

    pub(super) fn index(&self) -> RwLockReadGuard<'_, SearchIndex> {
        read_index(&self.search)
    }

    pub(super) fn index_cell(&self) -> IndexCell {
        Arc::clone(&self.search)
    }

    pub(super) fn roots(&self) -> Vec<PathBuf> {
        let roots = self.units.iter().flat_map(|unit| &unit.roots);
        roots.cloned().collect()
    }

    #[cfg(test)]
    pub(super) fn query(&self, request: &SearchRequest) -> Result<Response> {
        self.query_for(request, None)
    }

    pub(super) fn query_for(
        &self,
        request: &SearchRequest,
        viewer: Option<&Viewer>,
    ) -> Result<Response> {
        let index = self.index();
        let eyes = viewer.map(|viewer| viewer.eyes(&index));
        let eyes = eyes.as_ref();
        let conditions = self.conditions_for(eyes);
        let unopened = self.unopened(&conditions, eyes);
        let found = index.find_for(request, eyes.map(Eyes::sight))?;
        Ok(Response {
            entries: found.entries,
            complete: self.complete_without(&[], eyes),
            warnings: messages(&conditions),
            indexing: self.indexing(),
            conditions,
            also: found.also,
            unopened,
        })
    }

    fn indexing(&self) -> bool {
        self.scan_in_progress
            || self.awaiting.iter().any(|key| self.can_be_scanned(key))
            || self
                .units
                .iter()
                .any(|unit| !self.scans.contains_key(&unit.key) && self.can_be_scanned(&unit.key))
            || self.issues.contains_key(LOADING_ISSUE)
            || self.issues.contains_key(REPLAY_ISSUE)
    }

    fn can_be_scanned(&self, key: &str) -> bool {
        !self
            .units
            .iter()
            .any(|unit| unit.key == key && self.on_unreadable_drive(&unit.volume))
    }

    #[cfg(test)]
    fn complete(&self) -> bool {
        self.complete_without(&[], None)
    }

    fn scan_conditions(&self) -> impl Iterator<Item = &Condition> {
        self.scans.values().flat_map(|scan| &scan.conditions)
    }

    #[cfg(test)]
    fn conditions(&self) -> Vec<Condition> {
        self.conditions_for(None)
    }

    fn conditions_for(&self, eyes: Option<&Eyes>) -> Vec<Condition> {
        let missing_but_there = |key: &str, condition: &Condition| {
            key.starts_with(MISSING_ISSUE)
                && condition
                    .path
                    .as_deref()
                    .is_some_and(|root| self.on_unreadable_drive(Path::new(root)))
        };
        let issues = self
            .issues
            .iter()
            .filter(|(key, condition)| !missing_but_there(key, condition))
            .map(|(_, condition)| condition);
        let mut all: Vec<Cow<Condition>> = self
            .scan_conditions()
            .chain(issues)
            .chain(self.path_issues.values())
            .filter_map(|condition| told(condition, eyes))
            .collect();
        all.sort_by_key(|condition| Reverse(condition.severity));
        bounded(aggregated(all.iter().map(Cow::as_ref).collect()))
    }

    #[cfg(test)]
    pub(super) fn status(&self) -> Status {
        self.status_for(None)
    }

    pub(super) fn status_for(&self, viewer: Option<&Viewer>) -> Status {
        let index = self.index();
        let eyes = viewer.map(|viewer| viewer.eyes(&index));
        let eyes = eyes.as_ref();
        let conditions = self.conditions_for(eyes);
        let held = Held::of(&self.units, &index, eyes);
        // It may name a path.
        let last_rescan_reason = self.last_rescan_reason.clone().filter(|_| eyes.is_none());
        Status {
            indexed_entries: held.entries,
            complete: self.complete_without(&[], eyes),
            last_full_scan_unix: self.last_full_scan_unix,
            last_update_unix: self.last_update_unix,
            scan_in_progress: self.scan_in_progress,
            warnings: messages(&conditions),
            last_rescan_reason,
            indexing: self.indexing(),
            unopened: self.unopened(&conditions, eyes),
            conditions,
            volumes: self.volumes(&held, eyes),
            limited: eyes.is_some(),
        }
    }

    pub(super) fn set_issue(
        &mut self,
        key: impl Into<String>,
        condition: Option<Condition>,
    ) -> bool {
        let key = key.into();
        match condition {
            Some(condition) => {
                let told = match self.issues.get(&key) {
                    Some(old) if *old == condition => return false,
                    Some(old) => alike(old, &condition),
                    None => false,
                };
                if !told {
                    log::condition(&condition);
                }
                self.issues.insert(key, condition);
                !told
            }
            None => {
                let removed = self.issues.remove(&key).is_some();
                if removed {
                    log::info(&format!("resolved: {key}"));
                }
                removed
            }
        }
    }

    pub(super) fn replace_watch_issues(
        &mut self,
        updates: Vec<(String, Option<Condition>)>,
        kept: &[String],
    ) {
        self.issues.retain(|key, _| {
            !key.starts_with(WATCH_ISSUE)
                || kept.contains(key)
                || updates.iter().any(|(watched, _)| watched == key)
        });
        for (key, condition) in updates {
            self.set_issue(key, condition);
        }
    }

    pub(super) fn begin_full_scan(&mut self, scanning: BTreeSet<String>) {
        self.scan_in_progress = true;
        self.scanning = scanning;
    }

    pub(super) fn publish_partial(&mut self, index: SearchIndex, unit: &str) {
        self.search = new_index_cell(index);
        self.served.insert(unit.to_owned());
        self.names_only.insert(unit.to_owned());
        if let Some(scan) = self.scans.get_mut(unit) {
            scan.caught_up_unix = None;
        }
        self.note_update(unit);
        self.last_update_unix = now_unix();
        self.scan_in_progress = true;
        self.issues.insert(
            PENDING_ISSUE.into(),
            Condition::info(
                code::INDEX_METADATA_PENDING,
                "NTFS names loaded; metadata scan is in progress",
            ),
        );
    }

    pub(super) fn finish_full_scan(&mut self, scan: FullScan) -> Changes {
        self.search = scan.index;
        let now = now_unix();
        if scan.whole {
            self.last_full_scan_unix = now;
        }
        self.last_update_unix = now;
        if scan.rescan_reason.is_some() {
            self.last_rescan_reason = scan.rescan_reason;
        }
        self.scan_in_progress = false;
        self.scanning.clear();
        self.names_only.clear();
        let scanned: BTreeSet<String> = scan.scanned.iter().map(|(key, _)| key.clone()).collect();
        let (before, dropped) = self.take_scanned(&scanned, scan.whole);
        let kept: BTreeMap<String, &Condition> = scan
            .unreadable
            .iter()
            .filter_map(|condition| {
                Some((path_identity_key(condition.path.as_deref()?), condition))
            })
            .collect();
        let read: Vec<Tracked> = scan
            .scanned
            .iter()
            .flat_map(|(unit, scanned)| tracked_scan(unit, &scanned.conditions))
            .chain(kept.into_iter().map(|(key, condition)| {
                let owner = unit_of_key(&self.units, &key).map(str::to_owned);
                Tracked::at(key, owner, condition.clone())
            }))
            .collect();
        let diff = diff(before, &read);
        let vouched = |owner: Option<&str>| match owner {
            Some("") => scan.whole,
            Some(unit) => scanned.contains(unit) && !scan.awaiting.iter().any(|key| key == unit),
            None => false,
        };
        let mut cleared = {
            let index = read_index(&self.search);
            let observed = |_: &str, path: &str| index.contains_path(path);
            let evidence = Evidence {
                vouched: &vouched,
                read: &read,
                observed: &observed,
            };
            settled(diff.gone, &evidence)
        };
        cleared.extend(
            dropped
                .into_iter()
                .filter(|key| {
                    key.starts_with(JOURNAL_ISSUE) && vouched(issue_owner(&self.units, key))
                })
                .map(Cleared::Issue),
        );
        let published = scanned.iter().filter(|key| !scan.awaiting.contains(key));
        self.served.extend(published.cloned());
        for (key, scanned) in scan.scanned {
            self.awaiting.remove(&key);
            self.updates.remove(&key);
            if scanned.scanned_unix.is_some() {
                self.note_update(&key);
            }
            self.scans.insert(key, scanned);
        }
        for key in scan.awaiting {
            self.awaiting.insert(key);
        }
        self.add_path_issues(scan.unreadable);
        let changes = Changes {
            appeared: diff.appeared,
            cleared,
        };
        changes.log();
        changes
    }

    fn take_scanned(
        &mut self,
        scanned: &BTreeSet<String>,
        whole: bool,
    ) -> (Vec<Tracked>, Vec<String>) {
        let units = &self.units;
        let settled =
            |key: &str| whole || unit_of_key(units, key).is_some_and(|unit| scanned.contains(unit));
        let scans = take_where(&mut self.scans, |key| whole || scanned.contains(key));
        let mut before: Vec<Tracked> = scans
            .iter()
            .flat_map(|(unit, scan)| tracked_scan(unit, &scan.conditions))
            .collect();
        for (key, condition) in take_where(&mut self.path_issues, settled) {
            let owner = unit_of_key(units, &key).map(str::to_owned);
            before.push(Tracked::at(key, owner, condition));
        }
        let kept = |key: &str| {
            if whole {
                key.starts_with(WATCH_ISSUE)
                    || key.starts_with(MISSING_ISSUE)
                    || key.starts_with(UNREADABLE_DRIVE_ISSUE)
                    || key == PERSIST_ISSUE
                    || key == CORRUPT_ISSUE
            } else {
                key != PENDING_ISSUE
                    && (key.starts_with(WATCH_ISSUE)
                        || !issue_owner(units, key).is_some_and(|unit| scanned.contains(unit)))
            }
        };
        let dropped = take_where(&mut self.issues, |key| !kept(key))
            .into_keys()
            .collect();
        (before, dropped)
    }

    pub(super) fn apply_delta(&mut self, delta: DeltaParts) -> Changes {
        let removed: Vec<String> = delta
            .removals
            .iter()
            .map(|path| path_identity_key(path))
            .collect();
        let rescanned: Vec<String> = delta
            .rescanned
            .iter()
            .map(|path| path_identity_key(path))
            .collect();
        let mut before: BTreeMap<String, Condition> = BTreeMap::new();
        for key in &removed {
            before.extend(remove_key_subtree(&mut self.path_issues, key));
        }
        for key in &rescanned {
            let owner = unit_of_key(&self.units, key);
            let was_read =
                |(below, _): &(String, Condition)| unit_of_key(&self.units, below) == owner;
            let (gone, nested): (Vec<_>, Vec<_>) = remove_key_subtree(&mut self.path_issues, key)
                .into_iter()
                .partition(was_read);
            before.extend(gone);
            self.path_issues.extend(nested);
        }
        for entry in delta.upserts.iter().filter(|entry| !entry.is_dir) {
            let key = path_identity_key(&entry.path);
            before.extend(self.path_issues.remove_entry(&key));
        }
        for key in delta.path_issues.keys() {
            if let Some(condition) = self.path_issues.get(key) {
                before
                    .entry(key.clone())
                    .or_insert_with(|| condition.clone());
            }
        }
        let observed: BTreeSet<String> = match before.is_empty() {
            true => BTreeSet::new(),
            false => delta
                .upserts
                .iter()
                .map(|entry| path_identity_key(&entry.path))
                .filter(|key| before.contains_key(key))
                .collect(),
        };
        {
            let mut index = write_index(&self.search);
            if !delta.moved.is_empty() {
                index.clear_records_under(&delta.moved);
            }
            index.apply_changes(delta.upserts, &delta.removals);
        }
        let read: Vec<Tracked> = delta
            .path_issues
            .iter()
            .map(|(key, condition)| Tracked::at(key.clone(), None, condition.clone()))
            .collect();
        let before = before
            .into_iter()
            .map(|(key, condition)| Tracked::at(key, None, condition))
            .collect();
        let diff = diff(before, &read);
        let observed = |key: &str, _: &str| observed.contains(key);
        let evidence = Evidence {
            vouched: &|_| true,
            read: &read,
            observed: &observed,
        };
        let changes = Changes {
            appeared: diff.appeared,
            cleared: settled(diff.gone, &evidence),
        };
        self.path_issues.extend(delta.path_issues);
        self.last_update_unix = now_unix();
        changes.log();
        changes
    }
}

fn take_where<V>(
    map: &mut BTreeMap<String, V>,
    taken: impl Fn(&str) -> bool,
) -> BTreeMap<String, V> {
    let (gone, kept): (BTreeMap<String, V>, BTreeMap<String, V>) = std::mem::take(map)
        .into_iter()
        .partition(|(key, _)| taken(key));
    *map = kept;
    gone
}

fn tracked_scan<'a>(
    unit: &'a str,
    conditions: &'a [Condition],
) -> impl Iterator<Item = Tracked> + 'a {
    conditions
        .iter()
        .filter(|condition| condition.code != code::SCAN_JOURNAL_CREATED)
        .map(move |condition| Tracked::of_unit(unit, condition.clone()))
}

pub(super) fn now_unix() -> Option<i64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

fn messages(conditions: &[Condition]) -> Vec<String> {
    conditions
        .iter()
        .map(|condition| condition.message.clone())
        .collect()
}

pub(super) fn aggregated(conditions: Vec<&Condition>) -> Vec<Condition> {
    let mut groups: Vec<(&str, Severity, usize, Option<usize>)> = Vec::new();
    let mut kept: Vec<Condition> = Vec::new();
    for condition in conditions {
        let group = match groups.iter().position(|(code, severity, ..)| {
            *code == condition.code && *severity == condition.severity
        }) {
            Some(group) => group,
            None => {
                groups.push((&condition.code, condition.severity, 0, None));
                groups.len() - 1
            }
        };
        let (_, _, listed, rest) = &mut groups[group];
        if *listed < MAX_CONDITIONS_PER_CODE {
            *listed += 1;
            kept.push(condition.clone());
            continue;
        }
        match rest {
            Some(index) => {
                let stand_in = &mut kept[*index];
                stand_in.count = stand_in.count.saturating_add(condition.count);
                stand_in.message = format!("{} more of this kind omitted", stand_in.count);
            }
            None => {
                *rest = Some(kept.len());
                kept.push(Condition {
                    severity: condition.severity,
                    code: condition.code.clone(),
                    message: format!("{} more of this kind omitted", condition.count),
                    path: None,
                    count: condition.count,
                });
            }
        }
    }
    kept
}

fn bounded(mut conditions: Vec<Condition>) -> Vec<Condition> {
    if conditions.len() <= MAX_REPLY_CONDITIONS {
        return conditions;
    }
    let rest = conditions.split_off(MAX_REPLY_CONDITIONS - 1);
    let severity = rest
        .iter()
        .map(|condition| condition.severity)
        .max()
        .unwrap_or(Severity::Info);
    let count = rest
        .iter()
        .fold(0u32, |sum, condition| sum.saturating_add(condition.count));
    conditions.push(
        Condition::new(
            severity,
            code::CONDITIONS_TRUNCATED,
            format!("{} additional warnings omitted", rest.len()),
        )
        .with_count(count),
    );
    conditions
}

#[cfg(test)]
mod tests;
