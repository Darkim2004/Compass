use super::changes::METADATA_UNAVAILABLE;
use super::drives::Fingerprint;
use super::journal::VolumeJournal;
use super::journal_creation::{make_journal, JournalMaker, Made};
use super::metadata::entry_from_path;
use super::persistence::{Notes, Persistence, UnitNote, UnitNotes};
use super::scope::{path_is_under, Scope};
use super::state::{
    new_index_cell, now_unix, read_index, write_index, FullScan, IndexCell, SharedState, State,
    UnitScan,
};
use super::units::{unit_of, Unit, UnitScope};
use super::volume::{index_snapshot, Names, VolumeTree};
use crate::log;
use crate::Followed;
use compass_core::condition::code;
use compass_core::{attribute, Condition, Entry, SearchIndex, Severity, VolumeId};
use compass_windows::{
    enumerate_linked_names, enumerate_volume, journal_not_active, query_usn_cursor, volume_root,
    EncryptedFolder, FileIdReader, NtfsRecord,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

pub(super) const APPEND_LIMIT: usize = 200_000;

#[derive(Default)]
struct Seed {
    index: IndexCell,
    conditions: Vec<Condition>,
    unreadable: Vec<Condition>,
    journals: Vec<VolumeJournal>,
    incomplete: bool,
    scanned: Vec<(String, UnitScan)>,
    skipped: BTreeSet<String>,
    encrypted: Vec<EncryptedFolder>,
}

impl Seed {
    fn finish_unit(&mut self, key: &str) {
        let scan = UnitScan {
            complete: !std::mem::take(&mut self.incomplete),
            conditions: std::mem::take(&mut self.conditions),
            ..UnitScan::default()
        };
        self.scanned.push((key.to_owned(), scan));
    }
}

pub(super) struct Rebuild<'a> {
    pub(super) scan: &'a [Unit],
    pub(super) keep: &'a [Unit],
    pub(super) journals: Vec<VolumeJournal>,
    pub(super) kept_notes: UnitNotes,
    pub(super) kept_recovery: Vec<Condition>,
    pub(super) scope_notes: BTreeMap<String, String>,
    pub(super) last_full_scan_unix: Option<i64>,
    pub(super) missing_roots: bool,
    pub(super) confirmed: &'a dyn Fn(&Unit) -> bool,
    pub(super) fingerprint: &'a dyn Fn(&Unit) -> Option<Fingerprint>,
    pub(super) verify: &'a dyn Fn(),
    pub(super) disturbed: &'a dyn Fn() -> Vec<(String, Condition)>,
    pub(super) admitted: &'a dyn Fn(&Unit) -> bool,
    pub(super) encrypted: &'a dyn Fn(&Unit, Vec<EncryptedFolder>),
    pub(super) journal_maker: Option<JournalMaker<'a>>,
    pub(super) append_limit: usize,
}

pub(super) fn scan_units(
    shared: &SharedState,
    persistence: &mut Persistence,
    scope: &Scope,
    rebuild: Rebuild<'_>,
    ntfs_enabled: bool,
    rescan_reason: Option<String>,
) -> Option<Vec<VolumeJournal>> {
    let started = Instant::now();
    let whole = rebuild.keep.is_empty();
    let what = if whole {
        "full scan".to_owned()
    } else {
        let volumes: Vec<String> = rebuild
            .scan
            .iter()
            .map(|unit| unit.volume.display().to_string())
            .collect();
        match volumes.is_empty() {
            true => "rebuild of the kept volumes".to_owned(),
            false => format!("scan of {}", volumes.join(", ")),
        }
    };
    match &rescan_reason {
        Some(reason) => log::info(&format!("{what} started: {reason}")),
        None => log::info(&format!("{what} started")),
    }
    let mut seed = Seed::default();
    let indexed: Vec<Unit> = rebuild.scan.iter().chain(rebuild.keep).cloned().collect();
    let alone = !whole
        && stands_apart(rebuild.scan, rebuild.keep)
        && shared
            .read()
            .is_ok_and(|state| names_fit(&state.index(), rebuild.scan, rebuild.append_limit))
        && persistence.admits_scanned(&rebuild.journals, &indexed, rebuild.scan);
    let mut kept_journals = Vec::new();
    if alone {
        kept_journals = rebuild.journals;
    } else if !whole
        && !keep(
            shared,
            &mut seed,
            rebuild.keep,
            &indexed,
            rebuild.journals,
            scope,
        )
    {
        log::info(&format!("{what} cancelled by stop request"));
        return None;
    }
    if ntfs_enabled {
        let make = |unit: &Unit| {
            let expected = (rebuild.fingerprint)(unit);
            let proceed = || !scope.cancelled() && (rebuild.admitted)(unit);
            make_journal(
                rebuild.journal_maker.as_ref(),
                unit,
                expected.as_ref(),
                scope,
                &proceed,
            )
        };
        seed_ntfs(
            shared,
            scope,
            rebuild.scan,
            &indexed,
            whole,
            rebuild.admitted,
            &make,
            &mut seed,
        );
    } else {
        for unit in rebuild.scan {
            if (rebuild.admitted)(unit) {
                match UnitScope::as_mounted(unit, &indexed, scope) {
                    Ok(own) => seed_portable(&unit.volume, &own.scope(), &mut seed),
                    Err(err) => seed_failed(&unit.volume, &err, &mut seed),
                }
            } else {
                seed.skipped.insert(unit.key.clone());
            }
            (rebuild.encrypted)(unit, std::mem::take(&mut seed.encrypted));
            seed.finish_unit(&unit.key);
        }
    }
    if scope.cancelled() {
        log::info(&format!("{what} cancelled by stop request"));
        return None;
    }
    if whole && scope.roots.is_empty() && !rebuild.missing_roots {
        seed.conditions.push(Condition::warning(
            code::SCAN_NO_ROOTS,
            "no scan roots are configured or available",
        ));
        seed.incomplete = true;
        seed.finish_unit("");
    }
    let mut prepared = None;
    if alone {
        prepared = prepare_alone(
            shared,
            &mut seed,
            &mut kept_journals,
            rebuild.scan,
            rebuild.keep,
            &indexed,
            rebuild.append_limit,
            scope,
        );
        if prepared.is_none() {
            log::info(&format!("{what} cancelled by stop request"));
            return None;
        }
    }
    let mut units = rebuild.kept_notes;
    let mut awaiting = Vec::new();
    let now = now_unix();
    for (key, scanned) in seed.scanned.iter_mut().filter(|(key, _)| !key.is_empty()) {
        let journal = seed
            .journals
            .iter()
            .find(|journal| VolumeJournal::volume_key(journal.volume()) == *key);
        let journaled = journal.is_some_and(|journal| !journal.has_unresolved());
        let followed = if journal.is_some() {
            Followed::Journal
        } else {
            Followed::Watch
        };
        let unit = rebuild.scan.iter().find(|unit| unit.key == *key);
        let skipped = seed.skipped.contains(key);
        let confirmed = !skipped && unit.is_some_and(|unit| (rebuild.confirmed)(unit));
        if let (Some(unit), true) = (unit, skipped) {
            persistence.keep(unit, &indexed);
        }
        if confirmed {
            persistence.release(key);
            scanned.followed = followed;
            scanned.scanned_unix = now;
        }
        if let (Some(unit), false) = (unit, confirmed) {
            withhold(&seed.index, &mut seed.journals, unit, skipped);
            seed.unreadable.retain(|condition| {
                !condition
                    .path
                    .as_deref()
                    .is_some_and(|path| unit.contains(Path::new(path)))
            });
            scanned.complete = false;
            scanned.conditions.clear();
            awaiting.push(key.clone());
        }
        units.insert(
            key.clone(),
            UnitNote {
                scope: rebuild.scope_notes.get(key).cloned().unwrap_or_default(),
                resumable: scanned.complete && journaled && confirmed,
                volume: unit
                    .filter(|_| confirmed)
                    .and_then(|unit| (rebuild.fingerprint)(unit)),
                scanned_unix: scanned.scanned_unix,
            },
        );
    }
    let mut recovery = rebuild.kept_recovery;
    recovery.extend(seed.unreadable.iter().cloned());
    let notes = Notes {
        units: &units,
        full_scan_unix: if whole {
            now
        } else {
            rebuild.last_full_scan_unix
        },
        recovery: &recovery,
    };
    let outcome = Outcome {
        what: &what,
        rescan_reason,
        awaiting,
        started,
        verify: rebuild.verify,
        disturbed: rebuild.disturbed,
    };
    if let Some(prepared) = prepared {
        let alone = Alone {
            kept_journals,
            scan: rebuild.scan,
            prepared,
        };
        return publish_alone(
            shared,
            persistence,
            seed,
            alone,
            &notes,
            &indexed,
            outcome,
            scope,
        );
    }
    Some(publish_seed(
        shared,
        persistence,
        seed,
        &notes,
        &indexed,
        whole,
        outcome,
    ))
}

struct Outcome<'a> {
    what: &'a str,
    rescan_reason: Option<String>,
    awaiting: Vec<String>,
    started: Instant,
    verify: &'a dyn Fn(),
    disturbed: &'a dyn Fn() -> Vec<(String, Condition)>,
}

struct Alone<'a> {
    kept_journals: Vec<VolumeJournal>,
    scan: &'a [Unit],
    prepared: Prepared,
}

enum Prepared {
    InPlace {
        changes: Vec<UnitChange>,
        names: Vec<(String, Names)>,
    },
    Copied,
}

struct UnitChange {
    upserts: Vec<Entry>,
    removals: Vec<String>,
}

fn stands_apart(scan: &[Unit], keep: &[Unit]) -> bool {
    let holds = |unit: &Unit, other: &Unit| other.roots.iter().any(|root| unit.contains(root));
    !scan.is_empty()
        && !keep.is_empty()
        && scan
            .iter()
            .chain(keep)
            .flat_map(|unit| &unit.roots)
            .all(|root| ordinary(root))
        && scan.iter().enumerate().all(|(at, unit)| {
            !keep.iter().any(|kept| holds(unit, kept))
                && !scan[at + 1..]
                    .iter()
                    .any(|other| holds(unit, other) || holds(other, unit))
        })
}

fn ordinary(root: &Path) -> bool {
    use std::path::{Component, Prefix};
    let mut components = root.components();
    let on_a_drive = match components.next() {
        Some(Component::Prefix(prefix)) => {
            matches!(prefix.kind(), Prefix::Disk(_))
                && matches!(components.next(), Some(Component::RootDir))
        }
        first => cfg!(not(windows)) && matches!(first, Some(Component::RootDir)),
    };
    on_a_drive && components.all(|component| matches!(component, Component::Normal(_)))
}

fn old_names(live: &SearchIndex, units: &[Unit]) -> usize {
    units
        .iter()
        .filter_map(|unit| live.volume_at(&unit.volume.to_string_lossy()))
        .map(|volume| live.file_count(volume))
        .sum()
}

// A rescan installs about as many names as it forgets, so both sides have to fit.
fn names_fit(live: &SearchIndex, scan: &[Unit], append_limit: usize) -> bool {
    old_names(live, scan).saturating_mul(2) <= append_limit
}

#[allow(clippy::too_many_arguments)] // The scan, what it kept, and the limit of a change in place.
fn prepare_alone(
    shared: &SharedState,
    seed: &mut Seed,
    kept_journals: &mut Vec<VolumeJournal>,
    scan: &[Unit],
    kept: &[Unit],
    units: &[Unit],
    append_limit: usize,
    scope: &Scope,
) -> Option<Prepared> {
    let going = || !scope.cancelled();
    let mut names = Vec::new();
    for journal in &seed.journals {
        if !going() {
            return None;
        }
        let key = VolumeJournal::volume_key(journal.volume());
        names.push((key, journal.export(going)?));
    }
    if !going() {
        return None;
    }
    let name_rows = names.iter().map(|(_, names)| names.len()).sum();
    let live = shared.read().ok()?.index_cell();
    let changes = changes(&live, &seed.index, scan, name_rows, append_limit, scope);
    if !going() {
        return None;
    }
    if let Some(changes) = changes {
        return Some(Prepared::InPlace { changes, names });
    }
    let copying = Instant::now();
    let mut copy = Seed::default();
    if !keep(
        shared,
        &mut copy,
        kept,
        units,
        std::mem::take(kept_journals),
        scope,
    ) {
        return None;
    }
    *kept_journals = std::mem::take(&mut copy.journals);
    let records = records_of(&seed.index, scope)?;
    let rows = records.len() + name_rows;
    add_scanned(&copy.index, records, &mut seed.journals, &names);
    write_index(&copy.index).shrink_to_fit();
    seed.index = copy.index;
    log_added(rows, copying);
    Some(Prepared::Copied)
}

// None when what differs does not fit the limit, or on a stop request.
fn changes(
    live: &IndexCell,
    scanned: &IndexCell,
    units: &[Unit],
    name_rows: usize,
    limit: usize,
    scope: &Scope,
) -> Option<Vec<UnitChange>> {
    let live = read_index(live);
    let scanned = read_index(scanned);
    let mut rows = name_rows + old_names(&live, units);
    let mut changes = Vec::with_capacity(units.len());
    for unit in units {
        let mut change = UnitChange {
            upserts: Vec::new(),
            removals: Vec::new(),
        };
        let roots: Vec<String> = unit
            .roots
            .iter()
            .map(|root| root.to_string_lossy().into_owned())
            .collect();
        for entry in scanned.records_under(&roots) {
            if rows > limit || scope.cancelled() {
                return None;
            }
            if live.record(&entry.path).as_ref() != Some(&entry) {
                rows += 1;
                change.upserts.push(entry);
            }
        }
        for entry in live.records_under(&roots) {
            if rows > limit || scope.cancelled() {
                return None;
            }
            if !scanned.contains_path(&entry.path) {
                rows += 1;
                change.removals.push(entry.path);
            }
        }
        changes.push(change);
    }
    (rows <= limit).then_some(changes)
}

fn records_of(cell: &IndexCell, scope: &Scope) -> Option<Vec<Entry>> {
    let index = read_index(cell);
    let mut records = Vec::with_capacity(index.len());
    for record in index.active_entries() {
        if records.len().is_multiple_of(4096) && scope.cancelled() {
            return None;
        }
        records.push(record);
    }
    (!scope.cancelled()).then_some(records)
}

#[allow(clippy::too_many_arguments)] // The scan, what it kept, and how to describe it.
fn publish_alone(
    shared: &SharedState,
    persistence: &mut Persistence,
    mut seed: Seed,
    alone: Alone<'_>,
    notes: &Notes<'_>,
    units: &[Unit],
    outcome: Outcome<'_>,
    scope: &Scope,
) -> Option<Vec<VolumeJournal>> {
    let Alone {
        kept_journals,
        scan,
        prepared,
    } = alone;
    if scope.cancelled() {
        return None;
    }
    let live = shared.read().ok()?.index_cell();
    // Past the save nothing is cancelled: what the store holds is published.
    let persisting = Instant::now();
    let mut scanned = std::mem::take(&mut seed.journals);
    let saved = persistence.save_scanned(
        &read_index(&seed.index),
        &mut scanned,
        &kept_journals,
        notes,
        units,
        scan,
    );
    if saved {
        log::info(&format!(
            "scanned volumes written to the store in {:.1?}",
            persisting.elapsed()
        ));
    }
    seed.journals = kept_journals;
    let mut journals = match prepared {
        Prepared::InPlace { changes, names } => {
            seed.index = Arc::clone(&live);
            let withheld = outcome.awaiting.clone();
            finish_scan(shared, persistence, seed, notes, false, outcome, |_| {
                apply_changes(&live, scan, changes, &withheld, &mut scanned, &names);
            })
        }
        Prepared::Copied => finish_scan(shared, persistence, seed, notes, false, outcome, |_| {}),
    };
    journals.append(&mut scanned);
    Some(journals)
}

fn apply_changes(
    cell: &IndexCell,
    units: &[Unit],
    changes: Vec<UnitChange>,
    withheld: &[String],
    journals: &mut [VolumeJournal],
    names: &[(String, Names)],
) {
    let applying = Instant::now();
    let (mut upserts, mut removals) = (0, 0);
    let mut index = write_index(cell);
    for (unit, change) in units.iter().zip(changes) {
        if let Some(volume) = index.volume_at(&unit.volume.to_string_lossy()) {
            index.forget_volume(volume);
        }
        if withheld.contains(&unit.key) {
            for root in &unit.roots {
                index.delete_subtree(&root.to_string_lossy());
            }
        } else {
            upserts += change.upserts.len();
            removals += change.removals.len();
            index.remove_records(&change.removals);
            index.extend(change.upserts);
        }
        for root in &unit.roots {
            index.reveal(&root.to_string_lossy());
        }
    }
    let installed = install_names(cell, &mut index, journals, names);
    drop(index);
    log::info(&format!(
        "{upserts} entries added or changed, {removals} removed and {installed} names of the \
         scanned volumes applied to the index in {:.1?}",
        applying.elapsed()
    ));
}

fn add_scanned(
    cell: &IndexCell,
    records: Vec<Entry>,
    journals: &mut [VolumeJournal],
    names: &[(String, Names)],
) {
    let mut index = write_index(cell);
    index.extend(records);
    install_names(cell, &mut index, journals, names);
}

fn install_names(
    cell: &IndexCell,
    index: &mut SearchIndex,
    journals: &mut [VolumeJournal],
    names: &[(String, Names)],
) -> usize {
    let mut installed = 0;
    for journal in journals.iter_mut() {
        let key = VolumeJournal::volume_key(journal.volume());
        if let Some((_, names)) = names.iter().find(|(volume, _)| *volume == key) {
            journal.install(index, Arc::clone(cell), names);
            installed += names.len();
        }
    }
    installed
}

fn log_added(rows: usize, since: Instant) {
    log::info(&format!(
        "{rows} entries and names of the scanned volumes added to a copy of the others in {:.1?}",
        since.elapsed()
    ));
}

fn withhold(index: &IndexCell, journals: &mut Vec<VolumeJournal>, unit: &Unit, skipped: bool) {
    let mut index = write_index(index);
    if let Some(at) = journals
        .iter()
        .position(|journal| VolumeJournal::volume_key(journal.volume()) == unit.key)
    {
        index.forget_volume(journals.remove(at).volume_id());
    }
    for root in &unit.roots {
        index.delete_subtree(&root.to_string_lossy());
    }
    log::info(&format!(
        "{}; it is scanned once a drive poll finds it",
        match skipped {
            true => format!(
                "{} was not scanned: its drive is being removed",
                unit.volume.display()
            ),
            false => format!(
                "the drive of {} changed while it was scanned; what was read of it is not kept",
                unit.volume.display()
            ),
        }
    ));
}

fn keep(
    shared: &SharedState,
    seed: &mut Seed,
    kept: &[Unit],
    units: &[Unit],
    journals: Vec<VolumeJournal>,
    scope: &Scope,
) -> bool {
    let started = Instant::now();
    let Ok(live) = shared.read().map(|state| state.index_cell()) else {
        return true;
    };
    let mut copied = 0usize;
    let live = read_index(&live);
    let mut index = SearchIndex::default();
    let is_kept = |path: &str| {
        unit_of(units, Path::new(path))
            .is_some_and(|owner| kept.iter().any(|unit| unit.key == owner.key))
    };
    for hidden in live.hidden() {
        if is_kept(hidden) {
            index.hide(hidden);
        }
    }
    index.extend(
        live.active_entries()
            .take_while(|_| {
                copied += 1;
                !copied.is_multiple_of(4096) || !scope.cancelled()
            })
            .filter(|entry| is_kept(&entry.path)),
    );
    index.shrink_to_fit();
    drop(live);
    if scope.cancelled() {
        return false;
    }
    let entries = index.len();
    seed.index = new_index_cell(index);
    let naming = Instant::now();
    for journal in journals {
        if scope.cancelled() {
            return false;
        }
        match journal.moved_to(Arc::clone(&seed.index), || !scope.cancelled()) {
            Some(journal) => seed.journals.push(journal),
            None => return false,
        }
    }
    log::info(&format!(
        "kept {entries} entries of {} other volumes in {:.1?} (their file names {:.1?})",
        kept.len(),
        started.elapsed(),
        naming.elapsed()
    ));
    true
}

fn publish_seed(
    shared: &SharedState,
    persistence: &mut Persistence,
    seed: Seed,
    notes: &Notes<'_>,
    units: &[Unit],
    whole: bool,
    outcome: Outcome<'_>,
) -> Vec<VolumeJournal> {
    let mut seed = seed;
    write_index(&seed.index).shrink_to_fit();
    let persisting = Instant::now();
    {
        let index = read_index(&seed.index);
        // A failure is recorded by `replace_all` and reported by `persistence.report` below.
        let _ = persistence.replace_all(&index, &mut seed.journals, notes, units);
    }
    log::info(&format!(
        "index written to the store in {:.1?}",
        persisting.elapsed()
    ));
    finish_scan(shared, persistence, seed, notes, whole, outcome, |_| {})
}

fn finish_scan(
    shared: &SharedState,
    persistence: &mut Persistence,
    seed: Seed,
    notes: &Notes<'_>,
    whole: bool,
    outcome: Outcome<'_>,
    publish: impl FnOnce(&State),
) -> Vec<VolumeJournal> {
    let Outcome {
        what,
        rescan_reason,
        awaiting,
        started,
        verify,
        disturbed,
    } = outcome;
    let warning_count = seed
        .scanned
        .iter()
        .flat_map(|(_, scanned)| &scanned.conditions)
        .filter(|condition| condition.severity >= Severity::Warning)
        .count()
        + seed.unreadable.len();
    let incomplete = seed.scanned.iter().any(|(_, scanned)| !scanned.complete);
    let unreadable = !seed.unreadable.is_empty();
    let scan = FullScan {
        index: Arc::clone(&seed.index),
        scanned: seed.scanned,
        whole,
        unreadable: seed.unreadable,
        rescan_reason,
        awaiting,
    };
    let mut lost = 0;
    let mut indexed = 0;
    // Outside the state's lock, since it reads the file system; what it finds, `disturbed` tells.
    verify();
    if let Ok(mut state) = shared.write() {
        publish(&state);
        indexed = read_index(&seed.index).len();
        state.finish_full_scan(scan);
        // Same write as the swap: a root whose watch lost changes is never seen complete.
        for (key, condition) in disturbed() {
            lost += 1;
            state.set_issue(key, Some(condition));
        }
        for (key, note) in notes.units {
            state.set_fingerprint(key, note.volume.clone());
        }
        persistence.report(&mut state);
    }
    log::info(&format!(
        "{what} finished in {:.1?}: {indexed} entries, {} warnings, coverage {}",
        started.elapsed(),
        warning_count + lost,
        if incomplete || lost > 0 {
            "incomplete"
        } else if unreadable {
            "complete but for paths denied to the service"
        } else {
            "complete"
        }
    ));
    seed.journals
}

#[allow(clippy::too_many_arguments)] // The scan, and what decides how each unit is read.
fn seed_ntfs(
    shared: &SharedState,
    scope: &Scope,
    scan: &[Unit],
    units: &[Unit],
    whole: bool,
    admitted: &dyn Fn(&Unit) -> bool,
    make_journal: &dyn Fn(&Unit) -> Made,
    seed: &mut Seed,
) {
    for unit in scan {
        if scope.cancelled() {
            return;
        }
        if !admitted(unit) {
            seed.skipped.insert(unit.key.clone());
            seed.finish_unit(&unit.key);
            continue;
        }
        let own = UnitScope::of(unit, units, scope);
        if !seed_ntfs_unit(shared, &own.scope(), unit, whole, make_journal, seed) {
            return;
        }
        seed.finish_unit(&unit.key);
    }
}

fn seed_ntfs_unit(
    shared: &SharedState,
    scope: &Scope,
    unit: &Unit,
    whole: bool,
    make_journal: &dyn Fn(&Unit) -> Made,
    seed: &mut Seed,
) -> bool {
    let volume = unit.volume.clone();
    let not_followed = match volume_root(&volume) {
        Err(err) => Some(format!("{err:#}")),
        Ok(drive) if !unit.is_drive() => Some(format!(
            "it is a link or inside one, so the change journal of {} does not describe it",
            drive.display()
        )),
        Ok(_) => None,
    };
    if let Some(why) = not_followed {
        for root in &unit.roots {
            seed.conditions.push(journal_unavailable(
                root,
                format!(
                    "USN unavailable for {}; using watcher and periodic scans: {why}",
                    root.display()
                ),
            ));
        }
        seed_portable(&volume, scope, seed);
        return true;
    }
    {
        let mut queried = query_usn_cursor(&volume);
        let mut not_created = String::new();
        if queried.as_ref().is_err_and(journal_not_active) {
            match make_journal(unit) {
                Made::Created(condition) => {
                    seed.conditions.push(condition);
                    queried = query_usn_cursor(&volume);
                }
                Made::Existing => queried = query_usn_cursor(&volume),
                Made::Not(why) => not_created = format!("; no journal was created: {why}"),
                Made::Withdrawn if scope.cancelled() => return false,
                Made::Withdrawn => {
                    seed.skipped.insert(unit.key.clone());
                    return true;
                }
            }
        }
        let cursor = match queried {
            Ok(cursor) => cursor,
            Err(err) => {
                seed.conditions.push(journal_unavailable(
                    &volume,
                    format!(
                        "USN unavailable for {}; using watcher and periodic scans: \
                         {err:#}{not_created}",
                        volume.display()
                    ),
                ));
                seed_portable(&volume, scope, seed);
                return true;
            }
        };
        let enumeration = Instant::now();
        let snapshot = match enumerate_volume(&volume, scope.cancel) {
            Ok(snapshot) => snapshot,
            Err(_) if scope.cancelled() => return false,
            Err(err) => {
                seed.conditions.push(journal_unavailable(
                    &volume,
                    format!(
                        "NTFS seed failed for {}; using filesystem scan: {err:#}",
                        volume.display()
                    ),
                ));
                seed_portable(&volume, scope, seed);
                return true;
            }
        };
        let records = snapshot.records.len();
        let root_id = snapshot.root_file_reference_number;
        let enumerated = enumeration.elapsed();
        let (early, enumerated_volume) = if whole {
            let noted = publish_partial_volume(shared, scope, &unit.key, |index| {
                index_snapshot(index, snapshot, |path| scope.contains(path), true)
            });
            let Ok(early) = shared.read().map(|state| state.index_cell()) else {
                return true;
            };
            (early, noted)
        } else {
            let mut index = SearchIndex::default();
            let noted = index_snapshot(&mut index, snapshot, |path| scope.contains(path), true);
            (new_index_cell(index), noted)
        };
        log::info(&format!(
            "{}: {records} MFT records enumerated in {enumerated:.1?}, names {} after {:.1?}",
            volume.display(),
            if whole { "searchable" } else { "noted" },
            enumeration.elapsed()
        ));
        let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), volume.clone(), root_id);
        let finished = std::thread::scope(|threads| {
            // Not during the enumeration: two passes over the MFT slow each other down.
            let linked = threads.spawn(|| read_linked_names(&volume, scope));
            seed_volume(
                &early,
                scope,
                &volume,
                &mut tree,
                Some(enumerated_volume),
                || linked.join().unwrap_or_default(),
                seed,
            )
        });
        if !finished {
            return false;
        }
        seed.journals.push(VolumeJournal::new(volume, cursor, tree));
    }
    true
}

fn seed_volume(
    early: &IndexCell,
    scope: &Scope,
    volume: &Path,
    tree: &mut VolumeTree,
    enumerated: Option<VolumeId>,
    linked_names: impl FnOnce() -> Vec<NtfsRecord>,
    seed: &mut Seed,
) -> bool {
    let mut linked: Vec<u64> = Vec::new();
    let walk = Instant::now();
    let walked = scope.walk_with_refs(|entry, file| {
        if tree.index_walked(entry, file) {
            linked.extend(file.map(|file| file.id));
        }
    });
    let metadata = match walked {
        Ok(result) => result,
        Err(err) => {
            seed.conditions.push(
                Condition::info(
                    code::SCAN_FAILED,
                    format!("metadata scan failed for {}: {err:#}", volume.display()),
                )
                .with_path(volume.display().to_string()),
            );
            compass_windows::ScanResult::default()
        }
    };
    if metadata.cancelled {
        return false;
    }
    let walked = walk.elapsed();
    if let Some(enumerated) = enumerated {
        linked.extend(tree.adopt_names(&read_index(early), enumerated));
    }
    linked.extend(tree.adopt_links(&linked_names()));
    let reading = Instant::now();
    let Some(linked) = refresh_linked_files(scope, volume, tree, linked, &seed.index) else {
        return false;
    };
    let read = reading.elapsed();
    let unlisted = metadata.warnings;

    let unwalked: Vec<Entry> = {
        let built = read_index(&seed.index);
        read_index(early)
            .active_entries()
            .filter(|entry| {
                !built.contains_path(&entry.path) && scope.contains(Path::new(&entry.path))
            })
            .collect()
    };
    log::info(&format!(
        "{}: {} entries listed in {walked:.1?}, {linked} files with several names read in \
         {read:.1?}, {} names outside the listing",
        volume.display(),
        read_index(&seed.index).len(),
        unwalked.len()
    ));
    let mut denied: Vec<Condition> = Vec::new();
    let mut failed = 0usize;
    for entry in unwalked {
        if scope.cancelled() {
            return false;
        }
        match entry_from_path(Path::new(&entry.path), &entry.name) {
            Ok(enriched) => write_index(&seed.index).insert(enriched),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                if !entry.is_dir {
                    let path = Path::new(&entry.path);
                    let condition = compass_windows::unreadable(
                        format!("metadata unavailable for {}: {error}", path.display()),
                        Some(path),
                        Some(&error),
                    );
                    if condition.code == code::SCAN_ACCESS_DENIED {
                        denied.push(condition);
                    } else {
                        failed += 1;
                    }
                }
                write_index(&seed.index).insert(entry);
            }
        }
    }
    let (unreadable, listing) = unreadable_subtrees(unlisted, denied);
    seed.unreadable.extend(unreadable);
    seed.conditions.extend(listing);
    if failed > 0 {
        seed.incomplete = true;
        seed.conditions.push(
            Condition::warning(
                code::SCAN_FAILED,
                METADATA_UNAVAILABLE.message(failed, volume.display()),
            )
            .with_path(volume.display().to_string())
            .with_count(u32::try_from(failed).unwrap_or(u32::MAX)),
        );
    }
    true
}

fn unreadable_subtrees(
    unlisted: Vec<Condition>,
    denied: Vec<Condition>,
) -> (Vec<Condition>, Vec<Condition>) {
    let folder_of = |file: &str| {
        unlisted
            .iter()
            .enumerate()
            .filter(|(_, folder)| folder.code == code::SCAN_ACCESS_DENIED)
            .filter_map(|(index, folder)| Some((index, folder.path.as_deref()?)))
            .filter(|(_, folder)| path_is_under(Path::new(file), Path::new(folder)))
            .max_by_key(|(_, folder)| folder.len())
            .map(|(index, _)| index)
    };
    let mut covering = vec![false; unlisted.len()];
    let mut unreadable = Vec::new();
    for file in denied {
        match file.path.as_deref().and_then(folder_of) {
            Some(index) => covering[index] = true,
            None => unreadable.push(file),
        }
    }
    let mut listing = Vec::new();
    for (folder, covers) in unlisted.into_iter().zip(covering) {
        if covers {
            unreadable.push(folder);
        } else {
            listing.push(Condition {
                severity: Severity::Info,
                ..folder
            });
        }
    }
    (unreadable, listing)
}

fn read_linked_names(volume: &Path, scope: &Scope) -> Vec<NtfsRecord> {
    let started = Instant::now();
    match enumerate_linked_names(volume, scope.cancel) {
        Ok(names) => {
            log::info(&format!(
                "{}: {} names of files with several read in {:.1?}",
                volume.display(),
                names.len(),
                started.elapsed()
            ));
            names
        }
        Err(_) if scope.cancelled() => Vec::new(),
        Err(err) => {
            log::warn(&format!(
                "{}: the names of files with several were not read: {err:#}",
                volume.display()
            ));
            Vec::new()
        }
    }
}

fn journal_unavailable(path: &Path, message: String) -> Condition {
    Condition::info(code::SCAN_JOURNAL_UNAVAILABLE, message).with_path(path.display().to_string())
}

fn refresh_linked_files(
    scope: &Scope,
    volume: &Path,
    tree: &mut VolumeTree,
    mut linked: Vec<u64>,
    index: &IndexCell,
) -> Option<usize> {
    linked.sort_unstable();
    linked.dedup();
    if linked.is_empty() {
        return Some(0);
    }
    let Ok(reader) = FileIdReader::open(volume) else {
        return Some(0);
    };
    let mut read = 0;
    for id in linked {
        if scope.cancelled() {
            return None;
        }
        let indexed: Vec<(String, Box<str>)> = tree
            .links(id)
            .into_iter()
            .filter_map(|link| {
                let path = tree.link_path(&link, volume)?;
                let path = path.to_string_lossy().into_owned();
                read_index(index)
                    .contains_path(&path)
                    .then_some((path, link.name))
            })
            .collect();
        if indexed.is_empty() {
            continue;
        }
        let Ok(stat) = reader.metadata(id) else {
            continue;
        };
        if stat.attributes & attribute::DIRECTORY != 0 {
            continue;
        }
        read += 1;
        let mut index = write_index(index);
        for (path, name) in indexed {
            index.insert(Entry {
                path,
                name: name.into_string(),
                size: Some(stat.size),
                created: Some(stat.created),
                modified: Some(stat.modified),
                is_dir: false,
                attributes: stat.attributes,
                access: compass_core::Access::Unknown,
                inode: 0,
                linked: false,
            });
        }
    }
    Some(read)
}

fn publish_partial_volume<T>(
    shared: &SharedState,
    scope: &Scope,
    unit: &str,
    add_names: impl FnOnce(&mut SearchIndex) -> T,
) -> T {
    let mut index: SearchIndex = match shared.read() {
        Ok(state) => state
            .index()
            .active_entries()
            .filter(|entry| !scope.contains(Path::new(&entry.path)))
            .collect(),
        Err(_) => SearchIndex::default(),
    };
    let result = add_names(&mut index);
    index.shrink_to_fit();
    if let Ok(mut state) = shared.write() {
        state.publish_partial(index, unit);
    }
    result
}

fn seed_portable(volume: &Path, scope: &Scope, seed: &mut Seed) {
    let walked = {
        let mut index = write_index(&seed.index);
        scope.walk_into(|entry| index.insert(entry))
    };
    match walked {
        Ok(result) => {
            for warning in result.warnings {
                if warning.code == code::SCAN_ACCESS_DENIED && warning.path.is_some() {
                    seed.unreadable.push(warning);
                } else {
                    seed.incomplete = true;
                    seed.conditions.push(warning);
                }
            }
            let locked = result.encrypted.iter().filter(|folder| !folder.unlocked);
            if let locked @ 1.. = locked.count() {
                log::info(&format!(
                    "{locked} encrypted folders are locked: what is in them is not indexed until they are unlocked"
                ));
            }
            seed.encrypted.extend(result.encrypted);
        }
        Err(err) => seed_failed(volume, &err, seed),
    }
}

fn seed_failed(volume: &Path, err: &anyhow::Error, seed: &mut Seed) {
    let message = format!("scan failed: {err:#}");
    seed.conditions.push(
        Condition::warning(code::SCAN_FAILED, message).with_path(volume.display().to_string()),
    );
    seed.incomplete = true;
}

#[cfg(test)]
mod tests;
