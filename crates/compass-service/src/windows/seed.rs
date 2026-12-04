//! Full scans: seeding the index from NTFS enumeration or a filesystem walk.

use super::drives::Fingerprint;
use super::journal::VolumeJournal;
use super::journal_creation::{make_journal, JournalMaker, Made};
use super::metadata::entry_from_path;
use super::persistence::{Notes, Persistence, UnitNote, UnitNotes};
use super::scope::{path_is_under, Scope};
use super::state::{
    new_index_cell, read_index, write_index, FullScan, IndexCell, SharedState, UnitScan,
};
use super::units::Unit;
use super::volume::{index_snapshot, VolumeTree};
use crate::log;
use compass_core::condition::code;
use compass_core::{attribute, Condition, Entry, SearchIndex, Severity, VolumeId};
use compass_windows::{
    enumerate_linked_names, enumerate_volume, journal_not_active, query_usn_cursor, volume_root,
    FileIdReader, NtfsRecord,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// A scan in progress. Results go straight into the index that will be
/// published, so no intermediate copy of every record is kept. The
/// volumes' trees note their files in the same index, which is why it is
/// shared from the start. A scan of some units starts from the others,
/// copied as they are (`keep`).
#[derive(Default)]
struct Seed {
    index: IndexCell,
    /// What the unit being scanned found so far. Warnings make it
    /// incomplete (`incomplete` says so); info conditions do not.
    conditions: Vec<Condition>,
    /// The paths the scan could not read because access was denied, each
    /// with its path: recovery state, not a reason to rescan (issue #49).
    unreadable: Vec<Condition>,
    journals: Vec<VolumeJournal>,
    incomplete: bool,
    /// What each unit scanned so far found, by the unit's key.
    scanned: Vec<(String, UnitScan)>,
    /// The units not read when their turn came (`Rebuild::admitted`).
    skipped: BTreeSet<String>,
}

impl Seed {
    /// The unit `key` is done: what was found since the last one is its.
    fn finish_unit(&mut self, key: &str) {
        let scan = UnitScan {
            complete: !std::mem::take(&mut self.incomplete),
            conditions: std::mem::take(&mut self.conditions),
        };
        self.scanned.push((key.to_owned(), scan));
    }
}

/// What a scan is to do: scan the units in `scan`, and keep those in `keep`
/// as they are. With nothing to keep it is a full scan.
pub(super) struct Rebuild<'a> {
    pub(super) scan: &'a [Unit],
    pub(super) keep: &'a [Unit],
    /// The journals of the units kept that are followed through one.
    pub(super) journals: Vec<VolumeJournal>,
    /// The kept units' notes and recovery state, as the live state has
    /// them: they are saved again with the scan.
    pub(super) kept_notes: UnitNotes,
    pub(super) kept_recovery: Vec<Condition>,
    /// What is indexed on each unit to scan and how, by the unit's key
    /// (`UnitNote::scope`).
    pub(super) scope_notes: BTreeMap<String, String>,
    /// When the last full scan finished, which a scan of some units leaves
    /// as it was.
    pub(super) last_full_scan_unix: Option<i64>,
    /// Whether roots are listed whose drives are not connected: having no
    /// root to scan is then no gap of its own (`scan.drive_missing` says
    /// what is missing).
    pub(super) missing_roots: bool,
    /// Whether a scanned unit's drive still holds the volume it held when
    /// it was last probed: a unit whose drive changed during its scan may
    /// hold one volume's journal position with another's entries, so it is
    /// not saved as resumable (issue #94).
    pub(super) confirmed: &'a dyn Fn(&Unit) -> bool,
    /// Who the volume a confirmed unit's scan read is (issue #39), saved
    /// with its note (`Attached::fingerprint`).
    pub(super) fingerprint: &'a dyn Fn(&Unit) -> Option<Fingerprint>,
    /// The `watch:` conditions of the walked roots whose watch reported
    /// trouble since the walk began (`watch::Walk::disturbed`), asked as
    /// the scan is published and published with it (issue #99).
    pub(super) disturbed: &'a dyn Fn() -> Vec<(String, Condition)>,
    /// Whether a unit may be read now, asked just before its walk: not
    /// while its drive is being removed (issue #104). A unit not admitted
    /// is not read, published nor saved, like one whose drive changed
    /// (`confirmed`), and what the store holds of it is kept.
    pub(super) admitted: &'a dyn Fn(&Unit) -> bool,
    /// How a scanned unit's missing change journal is created (issue #95);
    /// `None` when `config.json` turns it off.
    pub(super) journal_maker: Option<JournalMaker<'a>>,
}

/// Scan the units `rebuild.scan` into a new index that holds the others as
/// they were, and publish it. Returns every unit's journal (the kept ones
/// follow their volumes in the new index), or `None`, publishing nothing,
/// when a stop request cancelled the scan.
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
    if let Ok(mut state) = shared.write() {
        state.begin_full_scan();
    }
    let mut seed = Seed::default();
    if !whole && !keep(shared, &mut seed, rebuild.keep, rebuild.journals, scope) {
        log::info(&format!("{what} cancelled by stop request"));
        return None;
    }
    if ntfs_enabled {
        let make = |unit: &Unit| {
            let expected = (rebuild.fingerprint)(unit);
            // Admitted again just before the volume is changed: a removal
            // or a stop that came during the checks wins, and the unit is
            // then not read, as one not admitted at its turn.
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
            whole,
            rebuild.admitted,
            &make,
            &mut seed,
        );
    } else {
        // Walk order is kept, so results list in a stable order.
        for unit in rebuild.scan {
            if (rebuild.admitted)(unit) {
                seed_portable(&unit.roots, scope, &mut seed);
            } else {
                seed.skipped.insert(unit.key.clone());
            }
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
    // A later start may resume a scanned unit if the scan left nothing out
    // on it but the paths it was denied (saved with it) and it is followed
    // through a journal from here on.
    let mut units = rebuild.kept_notes;
    let mut awaiting = Vec::new();
    for (key, scanned) in seed.scanned.iter_mut().filter(|(key, _)| !key.is_empty()) {
        let journaled = seed.journals.iter().any(|journal| {
            VolumeJournal::volume_key(journal.volume()) == *key && !journal.has_unresolved()
        });
        let unit = rebuild.scan.iter().find(|unit| unit.key == *key);
        let skipped = seed.skipped.contains(key);
        let confirmed = !skipped && unit.is_some_and(|unit| (rebuild.confirmed)(unit));
        if let (Some(unit), true) = (unit, skipped) {
            // Its drive is being removed (issue #104): what the store holds
            // of it is kept through this save, to be parked if it leaves.
            let all: Vec<Unit> = rebuild.scan.iter().chain(rebuild.keep).cloned().collect();
            persistence.keep(unit, &all);
        }
        if confirmed {
            // What the store kept of it while a probe had yet to tell
            // (issue #39) is replaced by what was read.
            persistence.release(key);
        }
        if let (Some(unit), false) = (unit, confirmed) {
            // What was read may be another volume's: none of it is
            // published or saved, and the unit waits for a drive probe.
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
            },
        );
    }
    let mut recovery = rebuild.kept_recovery;
    recovery.extend(seed.unreadable.iter().cloned());
    let notes = Notes {
        units: &units,
        full_scan_unix: if whole {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|elapsed| elapsed.as_secs() as i64)
        } else {
            rebuild.last_full_scan_unix
        },
        recovery: &recovery,
    };
    Some(publish_seed(
        shared,
        persistence,
        seed,
        &notes,
        whole,
        &what,
        rescan_reason,
        awaiting,
        started,
        rebuild.disturbed,
    ))
}

/// Take out of `index` what a scan read of `unit`, whose drive did not
/// hold its volume when the scan ended (issue #94), or was not read at all
/// for its drive was being removed (`skipped`, issue #104): its records,
/// and its journal with what the index knows by ID of its volume's files.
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

/// Start the seed from the units kept as they are: their records, copied
/// from the live index, and for each unit followed through a journal the
/// names the journal follows it by, which the journal then follows in the
/// seed's index. Nothing is read from the disk. The kept journals are not
/// replayed during the scan (the scanner thread is busy with it), so their
/// positions still describe what was copied. Returns false when a stop
/// request ended it.
fn keep(
    shared: &SharedState,
    seed: &mut Seed,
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
    // What is staged of a unit kept stays hidden here (issue #39); a unit
    // scanned is served as the scan reads it.
    let mut index = SearchIndex::default();
    for hidden in live.hidden() {
        if units.iter().any(|unit| {
            unit.roots
                .iter()
                .any(|root| path_is_under(Path::new(hidden), root))
        }) {
            index.hide(hidden);
        }
    }
    index.extend(
        live.active_entries()
            .take_while(|_| {
                copied += 1;
                !copied.is_multiple_of(4096) || !scope.cancelled()
            })
            .filter(|entry| {
                units
                    .iter()
                    .any(|unit| unit.contains(Path::new(&entry.path)))
            }),
    );
    index.shrink_to_fit();
    drop(live);
    if scope.cancelled() {
        return false;
    }
    let kept = index.len();
    seed.index = new_index_cell(index);
    let naming = Instant::now();
    for journal in journals {
        // Checked here too: a volume of fewer than 4,096 names is never
        // asked while collecting them, and placing them is one step.
        if scope.cancelled() {
            return false;
        }
        match journal.moved_to(Arc::clone(&seed.index), || !scope.cancelled()) {
            Some(journal) => seed.journals.push(journal),
            None => return false,
        }
    }
    log::info(&format!(
        "kept {kept} entries of {} other volumes in {:.1?} (their file names {:.1?})",
        units.len(),
        started.elapsed(),
        naming.elapsed()
    ));
    true
}

/// Persist and publish a finished scan, returning its journals.
#[allow(clippy::too_many_arguments)] // The scan and how to describe it.
fn publish_seed(
    shared: &SharedState,
    persistence: &mut Persistence,
    seed: Seed,
    notes: &Notes<'_>,
    whole: bool,
    what: &str,
    rescan_reason: Option<String>,
    awaiting: Vec<String>,
    started: Instant,
    disturbed: &dyn Fn() -> Vec<(String, Condition)>,
) -> Vec<VolumeJournal> {
    let mut seed = seed;
    // Built incrementally, the index has spare capacity to give back.
    write_index(&seed.index).shrink_to_fit();
    let persisting = Instant::now();
    let indexed = {
        let index = read_index(&seed.index);
        // A failure is recorded by `replace_all` and reported below.
        let _ = persistence.replace_all(&index, &mut seed.journals, notes);
        index.len()
    };
    log::info(&format!(
        "index written to the store in {:.1?}",
        persisting.elapsed()
    ));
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
        index: seed.index,
        scanned: seed.scanned,
        whole,
        unreadable: seed.unreadable,
        rescan_reason,
        awaiting,
    };
    let mut lost = 0;
    if let Ok(mut state) = shared.write() {
        state.finish_full_scan(scan);
        // In the same write: a watched root whose watch lost changes is not
        // seen complete for a moment (issue #99).
        for (key, condition) in disturbed() {
            lost += 1;
            state.set_issue(key, Some(condition));
        }
        // Verified now, for the units scanned (issue #39); the kept ones'
        // are what the state had.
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

/// Scan `units` into the seed, each from its MFT and its journal, or walked
/// when it has none. In a full scan (`whole`) each volume's names are made
/// searchable as soon as they are enumerated; a scan of some units serves
/// the index as it was until it is done, since it has to hold the others.
fn seed_ntfs(
    shared: &SharedState,
    scope: &Scope,
    units: &[Unit],
    whole: bool,
    admitted: &dyn Fn(&Unit) -> bool,
    make_journal: &dyn Fn(&Unit) -> Made,
    seed: &mut Seed,
) {
    // One enumeration and one journal per volume, however many roots it has.
    for unit in units {
        if scope.cancelled() {
            return;
        }
        if !admitted(unit) {
            seed.skipped.insert(unit.key.clone());
            seed.finish_unit(&unit.key);
            continue;
        }
        if !seed_ntfs_unit(shared, scope, unit, whole, make_journal, seed) {
            return;
        }
        seed.finish_unit(&unit.key);
    }
}

/// `seed_ntfs` for one unit. Returns false when cancelled.
fn seed_ntfs_unit(
    shared: &SharedState,
    scope: &Scope,
    unit: &Unit,
    whole: bool,
    make_journal: &dyn Fn(&Unit) -> Made,
    seed: &mut Seed,
) -> bool {
    let volume = unit.volume.clone();
    let volume_roots = &unit.roots;
    if let Err(err) = volume_root(&volume) {
        // Not on a local volume.
        for root in volume_roots {
            seed.conditions.push(journal_unavailable(
                root,
                format!(
                    "USN unavailable for {}; using watcher and periodic scans: {err:#}",
                    root.display()
                ),
            ));
        }
        seed_portable(volume_roots, scope, seed);
        return true;
    }
    {
        // A volume whose journal is not active, and only that, may have one
        // created (issue #95); the cursor is then taken from it, before the
        // enumeration, like any journaled volume's.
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
                // Stopping, or its drive is being removed (issue #104): it
                // is not read, like a unit not admitted at its turn.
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
                seed_portable(volume_roots, scope, seed);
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
                seed_portable(volume_roots, scope, seed);
                return true;
            }
        };
        let records = snapshot.records.len();
        let root_id = snapshot.root_file_reference_number;
        let enumerated = enumeration.elapsed();
        // The MFT names, as the names of files known by ID and as records
        // for the ones in scope. In a full scan they are published before
        // the separate metadata walk, so large NTFS volumes become
        // searchable while metadata is collected.
        let (early, (enumerated_volume, skipped)) = if whole {
            let noted = publish_partial_volume(shared, volume_roots, |index| {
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
        if skipped > 0 {
            seed.conditions.push(
                Condition::info(
                    code::SCAN_NON_UNICODE,
                    format!(
                        "skipped {skipped} NTFS entries with non-Unicode names (and their \
                         contents) under {}",
                        volume.display()
                    ),
                )
                .with_path(volume.display().to_string())
                .with_count(u32::try_from(skipped).unwrap_or(u32::MAX)),
            );
        }
        // The index being built gets its names from the walk, which sees
        // every name inside the roots; the enumeration and the file layout
        // fill in what the walk does not reach.
        let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), volume.clone(), root_id);
        let finished = std::thread::scope(|threads| {
            // The other names of files with several, which the enumeration
            // leaves out, are read alongside the walk. Not alongside the
            // enumeration: the two passes over the MFT slow each other down,
            // and names would be searchable later.
            let linked = threads.spawn(|| read_linked_names(&volume, scope));
            seed_volume(
                &early,
                scope,
                &volume,
                volume_roots,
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

/// Index one volume, whose MFT names are already noted in `early`, from the
/// metadata walk. Returns false when cancelled.
///
/// The walk is authoritative for what it reaches, including the second
/// names of hard links that MFT enumeration omits. A name the walk did not
/// reach (in a directory it cannot list, say) keeps its MFT record, with
/// its metadata read individually.
///
/// The walk reads directories, which give every entry's file ID along with
/// its metadata. Each entry is indexed with its ID, in the index `tree`
/// is in (the seed's), so the tree ends up knowing every name of a file
/// with hard links, not just the one the enumeration reported, and journal
/// records for the file refresh them all. Those files are then read
/// individually (see `refresh_linked_files`).
///
/// `enumerated` is the volume in `early`, the index made from the MFT before
/// the walk (published, in a full scan), which knows every name the
/// enumeration reported: the ones the walk did
/// not reach (outside the roots, excluded, not listable) are taken over
/// from it, so that journal records about them can still be placed.
/// `linked_names` gives every name of the volume's files with several,
/// which the enumeration reports one of: without them, a file whose other
/// names are all outside the roots would keep the size and times its
/// listing shows (issue #37).
#[allow(clippy::too_many_arguments)] // Each is a distinct input of one volume's scan.
fn seed_volume(
    early: &IndexCell,
    scope: &Scope,
    volume: &Path,
    volume_roots: &[PathBuf],
    tree: &mut VolumeTree,
    enumerated: Option<VolumeId>,
    linked_names: impl FnOnce() -> Vec<NtfsRecord>,
    seed: &mut Seed,
) -> bool {
    // The MFT pass supplies names and stable IDs. A separate metadata
    // pass reads size and timestamps without opening file contents, and
    // streams them into the new index. Its non-Unicode notices duplicate
    // the count already reported.
    let mut linked: Vec<u64> = Vec::new();
    let walk = Instant::now();
    let walked = scope.walk_with_refs(volume_roots, |entry, file| {
        if tree.index_walked(entry, file) {
            linked.extend(file.map(|file| file.id));
        }
    });
    let metadata = match walked {
        Ok(result) => result,
        // Every name then has its metadata read on its own, below; what
        // cannot be read is what makes the scan incomplete.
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
        // A file the walk found under one name and the enumeration under
        // another has several.
        linked.extend(tree.adopt_names(&read_index(early), enumerated));
    }
    linked.extend(tree.adopt_links(&linked_names()));
    let reading = Instant::now();
    let Some(linked) = refresh_linked_files(scope, volume, tree, linked, &seed.index) else {
        return false;
    };
    let read = reading.elapsed();
    // A folder the walk could not list is not a gap by itself: the names
    // the enumeration found in it are read one by one below, and those that
    // cannot be read are the gap. Kept until then, to tell which.
    let unlisted = metadata.warnings;

    // Under this volume's roots, the early index holds exactly its MFT names.
    let unwalked: Vec<Entry> = {
        let built = read_index(&seed.index);
        read_index(early)
            .active_entries()
            .filter(|entry| {
                !built.contains_path(&entry.path)
                    && volume_roots
                        .iter()
                        .any(|root| path_is_under(Path::new(&entry.path), root))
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
    // Files whose metadata cannot be read: access denied (by path), and
    // the rest (counted).
    let mut denied: Vec<Condition> = Vec::new();
    let mut failed = 0usize;
    for entry in unwalked {
        if scope.cancelled() {
            return false;
        }
        match entry_from_path(Path::new(&entry.path), &entry.name, 0) {
            Ok(enriched) => write_index(&seed.index).insert(enriched),
            // Removed since the enumeration; the journal confirms it.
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
                format!(
                    "metadata is unavailable for {failed} NTFS files under {}",
                    volume.display()
                ),
            )
            .with_path(volume.display().to_string())
            .with_count(u32::try_from(failed).unwrap_or(u32::MAX)),
        );
    }
    true
}

/// The paths to save as recovery state for files whose metadata was denied
/// (`denied`), given the folders the walk could not list (`unlisted`): a
/// denied file under such a folder is covered by the folder, which is what
/// a retry reads again; any other is its own. Returns them, and the
/// conditions of the other unlisted folders, as information: every name in
/// those was read on its own, so nothing is missing there.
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
            // The deepest such folder.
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

/// Every name of the files with several on `volume` (see `seed_volume`).
/// Without them the scan is what it was before they were read: a file
/// whose other names are all outside the roots may list stale values, so a
/// failure is logged, not reported.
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

/// A volume or root scanned and followed without its change journal. Its
/// results are right, and the watcher keeps them fresh: information.
fn journal_unavailable(path: &Path, message: String) -> Condition {
    Condition::info(code::SCAN_JOURNAL_UNAVAILABLE, message).with_path(path.display().to_string())
}

/// Give every indexed name of each file in `linked` (files known under
/// more than one name) the metadata of the file itself. Returns how many
/// files had an indexed name and were read, or `None` when cancelled.
///
/// A directory listing reports the directory's own copy of a file's size
/// and timestamps, and NTFS only refreshes the copy in the directory the
/// file was opened through. A file changed through one name therefore
/// lists stale values under its other names, including the name the
/// enumeration reported. The file's record holds the truth, and reading it
/// by ID costs one open per file rather than one per name. Almost all such
/// files are system files with a second name in the component store, about
/// a tenth of a Windows installation.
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
    // Without the reader the listed values stay, as for any other file.
    let Ok(reader) = FileIdReader::open(volume) else {
        return Some(0);
    };
    let mut read = 0;
    for id in linked {
        if scope.cancelled() {
            return None;
        }
        // Only names the walk indexed: others are out of scope, and most
        // files with several names have none in scope unless a whole drive
        // is indexed.
        let indexed: Vec<(String, Box<str>)> = tree
            .links(id)
            .into_iter()
            .filter_map(|link| {
                let path = tree.link_path(&link, volume).ok()?;
                let path = path.to_string_lossy().into_owned();
                read_index(index)
                    .contains_path(&path)
                    .then_some((path, link.name))
            })
            .collect();
        if indexed.is_empty() {
            continue;
        }
        // Gone since it was listed (its delete record follows), or not
        // readable: the listed values stay.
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
            });
        }
    }
    Some(read)
}

/// Make one volume's names searchable while keeping every other cached
/// or already-seeded result: a new index of those results, to which
/// `add_names` adds the volume's names, replaces the live one. It is built
/// without holding the lock; only the scanner thread modifies the index,
/// so the snapshot taken under the read lock is still current when it is
/// swapped in.
fn publish_partial_volume<T>(
    shared: &SharedState,
    volume_roots: &[PathBuf],
    add_names: impl FnOnce(&mut SearchIndex) -> T,
) -> T {
    let mut index: SearchIndex = match shared.read() {
        Ok(state) => state
            .index()
            .active_entries()
            .filter(|entry| {
                !volume_roots
                    .iter()
                    .any(|root| path_is_under(Path::new(&entry.path), root))
            })
            .collect(),
        Err(_) => SearchIndex::default(),
    };
    let result = add_names(&mut index);
    index.shrink_to_fit();
    if let Ok(mut state) = shared.write() {
        state.publish_partial(index);
    }
    result
}

/// Walk `roots` (fallback for volumes without a journal) into the seed's
/// index, recording warnings, notices and incomplete coverage.
fn seed_portable(roots: &[PathBuf], scope: &Scope, seed: &mut Seed) {
    let mut index = write_index(&seed.index);
    match scope.walk_into(roots, |entry| index.insert(entry)) {
        Ok(result) => {
            // What was denied is recovery state; anything else is a gap.
            for warning in result.warnings {
                if warning.code == code::SCAN_ACCESS_DENIED && warning.path.is_some() {
                    seed.unreadable.push(warning);
                } else {
                    seed.incomplete = true;
                    seed.conditions.push(warning);
                }
            }
            seed.conditions.extend(result.notices);
        }
        Err(err) => {
            seed.conditions.push(Condition::warning(
                code::SCAN_FAILED,
                format!("scan failed: {err:#}"),
            ));
            seed.incomplete = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::entry;
    use crate::windows::state::State;
    use std::sync::{Arc, RwLock};

    #[test]
    fn denied_files_are_saved_as_the_unlisted_folder_that_holds_them() {
        let condition = |code: &str, path: &str| {
            Condition::warning(code, format!("cannot read {path}")).with_path(path)
        };
        let unlisted = vec![
            condition(code::SCAN_ACCESS_DENIED, "C:\\w\\private"),
            condition(code::SCAN_ACCESS_DENIED, "C:\\w\\private\\deeper"),
            // Every name in it was read on its own: information only.
            condition(code::SCAN_ACCESS_DENIED, "C:\\w\\listable-by-name"),
            condition(code::SCAN_FAILED, "C:\\w\\busy"),
        ];
        let denied = vec![
            condition(code::SCAN_ACCESS_DENIED, "C:\\w\\private\\a.txt"),
            condition(code::SCAN_ACCESS_DENIED, "C:\\w\\private\\deeper\\b.txt"),
            condition(code::SCAN_ACCESS_DENIED, "C:\\w\\private\\c.txt"),
            // Under no unlisted folder: saved as itself.
            condition(code::SCAN_ACCESS_DENIED, "C:\\w\\locked.txt"),
        ];
        let (unreadable, listing) = unreadable_subtrees(unlisted, denied);
        let paths = |conditions: &[Condition]| -> Vec<String> {
            conditions
                .iter()
                .map(|condition| condition.path.clone().unwrap())
                .collect()
        };
        assert_eq!(
            paths(&unreadable),
            [
                "C:\\w\\locked.txt",
                "C:\\w\\private",
                "C:\\w\\private\\deeper"
            ]
        );
        assert!(unreadable
            .iter()
            .all(|condition| condition.severity == Severity::Warning));
        assert_eq!(paths(&listing), ["C:\\w\\listable-by-name", "C:\\w\\busy"]);
        assert!(listing
            .iter()
            .all(|condition| condition.severity == Severity::Info));
    }

    #[test]
    fn a_scan_of_one_unit_keeps_the_others_as_they_were() {
        use crate::windows::test_support::TempDir;
        use compass_core::Store;
        use std::sync::atomic::AtomicBool;

        let temp = TempDir::new();
        let (a, b) = (temp.0.join("a"), temp.0.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("new.txt"), "n").unwrap();
        // On the disk but not indexed: the kept unit is not read.
        std::fs::write(b.join("unread.txt"), "u").unwrap();
        let path = |dir: &Path, name: &str| dir.join(name).to_string_lossy().into_owned();
        let unit = |key: &str, root: &Path| Unit {
            key: key.into(),
            volume: root.to_path_buf(),
            roots: vec![root.to_path_buf()],
        };
        let units = vec![unit("a", &a), unit("b", &b)];
        let denied =
            Condition::warning(code::SCAN_ACCESS_DENIED, "denied").with_path(path(&b, "locked"));
        let shared = Arc::new(RwLock::new(State::new(vec![
            entry(&path(&a, "stale.txt")),
            entry(&path(&b, "cached.txt")),
            // On a unit that is not indexed any more.
            entry("Z:\\gone.txt"),
        ])));
        {
            let mut state = shared.write().unwrap();
            state.set_units(units.clone());
            let index = state.index_cell();
            state.finish_full_scan(FullScan {
                index,
                scanned: ["a", "b"]
                    .iter()
                    .map(|key| {
                        (
                            key.to_string(),
                            UnitScan {
                                complete: true,
                                conditions: Vec::new(),
                            },
                        )
                    })
                    .collect(),
                whole: true,
                unreadable: vec![denied.clone()],
                rescan_reason: None,
                awaiting: Vec::new(),
            });
        }
        let full_scan = shared.read().unwrap().status().last_full_scan_unix;
        // Both staged (issue #39): the one scanned is served as it is read,
        // the one kept stays hidden.
        {
            let index = shared.read().unwrap().index_cell();
            let mut index = write_index(&index);
            index.hide(&a.to_string_lossy());
            index.hide(&b.to_string_lossy());
        }
        let cancel = AtomicBool::new(false);
        let roots = vec![a.clone(), b.clone()];
        let scope = Scope {
            roots: &roots,
            exclusions: &[],
            cancel: &cancel,
        };
        let kept_note = UnitNote {
            scope: "b".into(),
            resumable: false,
            volume: None,
        };
        let mut persistence = Persistence::new(Store::in_memory().unwrap());
        let journals = scan_units(
            &shared,
            &mut persistence,
            &scope,
            Rebuild {
                scan: &units[..1],
                keep: &units[1..],
                journals: Vec::new(),
                kept_notes: UnitNotes::from([("b".to_owned(), kept_note.clone())]),
                kept_recovery: vec![denied.clone()],
                scope_notes: BTreeMap::from([("a".to_owned(), "a".to_owned())]),
                last_full_scan_unix: Some(7),
                missing_roots: false,
                confirmed: &|_| true,
                fingerprint: &|_| None,
                disturbed: &Vec::new,
                admitted: &|_| true,
                journal_maker: None,
            },
            false,
            None,
        )
        .unwrap();
        assert!(journals.is_empty());

        let state = shared.read().unwrap();
        let hidden: Vec<String> = state.index().hidden().to_vec();
        assert_eq!(
            hidden,
            [compass_core::path_identity_key(&b.to_string_lossy())]
        );
        let mut indexed: Vec<String> = state
            .index()
            .active_entries()
            .map(|entry| entry.path)
            .collect();
        indexed.sort();
        assert_eq!(
            indexed,
            [
                a.to_string_lossy().into_owned(),
                path(&a, "new.txt"),
                path(&b, "cached.txt")
            ]
        );
        // The kept unit keeps its denied path; the scan is not a full one.
        assert_eq!(state.recovery(), std::slice::from_ref(&denied));
        assert_eq!(state.status().last_full_scan_unix, full_scan);
        drop(state);
        let saved = persistence.saved().unwrap();
        assert_eq!(saved.units["b"], kept_note);
        assert_eq!(saved.units["a"].scope, "a");
        // Walked, not followed through a journal.
        assert!(!saved.units["a"].resumable);
        assert_eq!(saved.recovery, [denied]);
        assert_eq!(saved.full_scan_unix, Some(7));
    }

    #[test]
    fn partial_publish_keeps_other_volumes_cached_results() {
        let shared = Arc::new(RwLock::new(State::new(vec![
            entry("C:\\old\\stale.txt"),
            entry("D:\\keep\\cached.txt"),
        ])));
        publish_partial_volume(&shared, &[PathBuf::from("C:\\")], |index| {
            index.insert(entry("C:\\fresh\\named.txt"))
        });
        let state = shared.read().unwrap();
        let mut paths: Vec<_> = state
            .index()
            .active_entries()
            .map(|entry| entry.path)
            .collect();
        paths.sort();
        assert_eq!(paths, vec!["C:\\fresh\\named.txt", "D:\\keep\\cached.txt"]);
        assert!(state.status().scan_in_progress);
    }

    #[test]
    fn a_volume_is_indexed_from_its_walk_and_drops_names_that_vanished() {
        use crate::windows::test_support::TempDir;
        use std::sync::atomic::AtomicBool;

        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "abc").unwrap();
        std::fs::write(root.join("b.txt"), "x").unwrap();
        let named_only = |name: &str| Entry {
            path: root.join(name).to_string_lossy().into_owned(),
            name: name.into(),
            size: None,
            created: None,
            modified: None,
            is_dir: false,
            attributes: 0,
        };
        // The MFT knew a.txt and a file deleted since; b.txt is a second
        // name (hard link) that only the walk reports.
        let named = vec![named_only("a.txt"), named_only("gone.txt")];
        let shared = Arc::new(RwLock::new(State::new(vec![entry("D:\\other.txt")])));
        let cancel = AtomicBool::new(false);
        let roots = vec![root.clone()];
        let scope = Scope {
            roots: &roots,
            exclusions: &[],
            cancel: &cancel,
        };
        publish_partial_volume(&shared, &roots, |index| index.extend(named));
        let mut seed = Seed::default();
        let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), root.clone(), 0);
        assert!(seed_volume(
            &shared.read().unwrap().index_cell(),
            &scope,
            &root,
            &roots,
            &mut tree,
            None,
            Vec::new,
            &mut seed
        ));
        let mut found: Vec<(String, Option<u64>)> = read_index(&seed.index)
            .active_entries()
            .filter(|entry| !entry.is_dir)
            .map(|entry| (entry.name.clone(), entry.size))
            .collect();
        found.sort();
        assert_eq!(
            found,
            vec![("a.txt".into(), Some(3)), ("b.txt".into(), Some(1))]
        );
        assert!(!seed.incomplete);
    }

    #[test]
    fn hard_links_found_by_the_walk_are_registered_and_read_from_the_file() {
        use crate::windows::test_support::TempDir;
        use compass_windows::file_reference_number;
        use std::sync::atomic::AtomicBool;

        let temp = TempDir::new();
        let root = temp.0.join("root");
        let (one, two) = (root.join("one"), root.join("two"));
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        let (a, b) = (one.join("a.txt"), two.join("b.txt"));
        std::fs::write(&a, "x").unwrap();
        std::fs::hard_link(&a, &b).unwrap();
        std::fs::write(one.join("single.txt"), "single").unwrap();
        // Written through `a`: the copy of the size that the directory
        // `two` keeps for `b` is not refreshed.
        std::fs::write(&a, "now eleven!").unwrap();

        // The enumeration reported the file under one name only.
        let root_id = file_reference_number(&root).unwrap();
        let one_id = file_reference_number(&one).unwrap();
        let two_id = file_reference_number(&two).unwrap();
        let file_id = file_reference_number(&a).unwrap();
        let mut seed = Seed::default();
        let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), root.clone(), root_id);
        tree.insert(one_id, root_id, "one", true);
        tree.insert(two_id, root_id, "two", true);
        tree.note_name(file_id, one_id, "a.txt");

        let shared = Arc::new(RwLock::new(State::new(Vec::new())));
        let cancel = AtomicBool::new(false);
        let roots = vec![root.clone()];
        let scope = Scope {
            roots: &roots,
            exclusions: &[],
            cancel: &cancel,
        };
        assert!(seed_volume(
            &shared.read().unwrap().index_cell(),
            &scope,
            &root,
            &roots,
            &mut tree,
            None,
            Vec::new,
            &mut seed
        ));
        let mut sizes: Vec<(String, Option<u64>)> = read_index(&seed.index)
            .active_entries()
            .filter(|entry| !entry.is_dir)
            .map(|entry| (entry.name, entry.size))
            .collect();
        sizes.sort();
        assert_eq!(
            sizes,
            vec![
                ("a.txt".into(), Some(11)),
                ("b.txt".into(), Some(11)),
                ("single.txt".into(), Some(6)),
            ]
        );
        assert_eq!(
            read_index(&seed.index).len(),
            6,
            "three directories and three files"
        );
        // The tree now knows both names, so journal records for the file
        // refresh both; other files gained their one name.
        assert!(tree.has_several_names(file_id));
        assert_eq!(tree.links(file_id).len(), 2);
        let single = file_reference_number(&one.join("single.txt")).unwrap();
        assert_eq!(tree.links(single).len(), 1);
        assert!(!seed.incomplete && seed.conditions.is_empty());
    }

    #[test]
    fn a_file_whose_other_name_is_outside_the_roots_is_read_from_the_file() {
        // Issue #37: the enumeration reports the file under its name inside
        // the roots, the walk sees only that name, and the file was last
        // written through its other one, so the inside listing is stale.
        use crate::windows::test_support::TempDir;
        use compass_windows::{file_reference_number, NtfsRecord};
        use std::sync::atomic::AtomicBool;

        let temp = TempDir::new();
        let (root, out) = (temp.0.join("root"), temp.0.join("out"));
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        let (inside, outside) = (sub.join("a.txt"), out.join("b.txt"));
        std::fs::write(&inside, "x").unwrap();
        std::fs::hard_link(&inside, &outside).unwrap();
        let id = |path: &Path| file_reference_number(path).unwrap();
        let (volume_id, root_id, sub_id, out_id) = (id(&temp.0), id(&root), id(&sub), id(&out));
        let file_id = id(&outside);
        // Last, since opening a name refreshes its directory's copy.
        std::fs::write(&outside, "now eleven!").unwrap();

        let mut seed = Seed::default();
        let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), temp.0.clone(), volume_id);
        tree.insert(root_id, volume_id, "root", true);
        tree.insert(sub_id, root_id, "sub", true);
        tree.insert(out_id, volume_id, "out", true);
        tree.note_name(file_id, sub_id, "a.txt");
        let name = |parent, name: &str| NtfsRecord {
            file_reference_number: file_id,
            parent_file_reference_number: parent,
            name: name.into(),
            name_is_unicode: true,
            attributes: attribute::ARCHIVE,
        };
        let linked = vec![name(sub_id, "a.txt"), name(out_id, "b.txt")];

        let shared = Arc::new(RwLock::new(State::new(Vec::new())));
        let cancel = AtomicBool::new(false);
        let roots = vec![root.clone()];
        let scope = Scope {
            roots: &roots,
            exclusions: &[],
            cancel: &cancel,
        };
        assert!(seed_volume(
            &shared.read().unwrap().index_cell(),
            &scope,
            &temp.0,
            &roots,
            &mut tree,
            None,
            || linked,
            &mut seed
        ));
        let sizes: Vec<(String, Option<u64>)> = read_index(&seed.index)
            .active_entries()
            .filter(|entry| !entry.is_dir)
            .map(|entry| (entry.name, entry.size))
            .collect();
        assert_eq!(sizes, vec![("a.txt".into(), Some(11))]);
        // Journal records about the outside name now refresh the inside one.
        assert_eq!(tree.links(file_id).len(), 2);
        assert!(!seed.incomplete && seed.conditions.is_empty());
    }

    #[test]
    fn names_directly_in_a_root_are_not_taken_for_second_names() {
        // Issue #53: the walk reported the root without its file ID, so the
        // enumeration's names of the files directly in it looked like other
        // names of those files, which were then read again by ID.
        use crate::windows::test_support::TempDir;
        use compass_windows::{file_reference_number, NtfsRecord, VolumeSnapshot};
        use std::sync::atomic::AtomicBool;

        let temp = TempDir::new();
        let mid = temp.0.join("mid");
        let root = mid.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("a.txt");
        std::fs::write(&file, "abc").unwrap();
        let id = |path: &Path| file_reference_number(path).unwrap();
        let (volume_id, mid_id, root_id, file_id) = (id(&temp.0), id(&mid), id(&root), id(&file));
        let record = |id, parent, name: &str, attributes| NtfsRecord {
            file_reference_number: id,
            parent_file_reference_number: parent,
            name: name.into(),
            name_is_unicode: true,
            attributes,
        };
        // What the enumeration reports: one name per file.
        let snapshot = VolumeSnapshot {
            volume_root: temp.0.clone(),
            root_file_reference_number: volume_id,
            records: vec![
                record(mid_id, volume_id, "mid", attribute::DIRECTORY),
                record(root_id, mid_id, "root", attribute::DIRECTORY),
                record(file_id, root_id, "a.txt", attribute::ARCHIVE),
            ],
        };

        let cancel = AtomicBool::new(false);
        let roots = vec![root.clone()];
        let scope = Scope {
            roots: &roots,
            exclusions: &[],
            cancel: &cancel,
        };
        let mut early = SearchIndex::default();
        let (enumerated, _) =
            index_snapshot(&mut early, snapshot, |path| scope.contains(path), true);

        // What `seed_volume` does before reading files with several names.
        let seed = Seed::default();
        let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), temp.0.clone(), volume_id);
        let mut linked = Vec::new();
        scope
            .walk_with_refs(&roots, |entry, file| {
                if tree.index_walked(entry, file) {
                    linked.extend(file.map(|file| file.id));
                }
            })
            .unwrap();
        // The walk alone names the root by its ID. Without that, whether
        // the file below was taken for a hard link depended on the order
        // of the IDs, in which the enumeration's names are taken over.
        assert_eq!(tree.known_path(root_id).as_ref(), Some(&root));
        linked.extend(tree.adopt_names(&early, enumerated));
        // The file in the root is not reported. The root itself may be:
        // the walk did not reach its parent, whose name can be taken over
        // after the root's, and a directory is then read once and skipped.
        assert!(!linked.contains(&file_id), "{linked:?}");
        assert!(linked.iter().all(|&id| id == root_id), "{linked:?}");
        for (id, path) in [(file_id, &file), (root_id, &root), (mid_id, &mid)] {
            assert_eq!(tree.links(id).len(), 1, "{}", path.display());
            assert_eq!(tree.known_path(id).as_ref(), Some(path));
        }
    }

    /// What `seed_ntfs` does with one volume after enumerating it.
    fn run_volume_pipeline(
        shared: &SharedState,
        persistence: &mut Persistence,
        scope: &Scope,
        volume: &Path,
        named: Vec<Entry>,
    ) {
        publish_partial_volume(shared, scope.roots, |index| index.extend(named));
        let mut seed = Seed::default();
        let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), volume.to_path_buf(), 0);
        assert!(seed_volume(
            &shared.read().unwrap().index_cell(),
            scope,
            volume,
            scope.roots,
            &mut tree,
            None,
            Vec::new,
            &mut seed
        ));
        seed.finish_unit("");
        let notes = Notes {
            units: &UnitNotes::new(),
            full_scan_unix: None,
            recovery: &[],
        };
        publish_seed(
            shared,
            persistence,
            seed,
            &notes,
            true,
            "full scan",
            None,
            Vec::new(),
            Instant::now(),
            &Vec::new,
        );
    }

    /// Peak heap of the full-scan pipeline after MFT enumeration (partial
    /// publish, metadata walk, merge, persist, final index), on a real tree
    /// and without administrator rights. The names the MFT would report are
    /// taken from a first walk, and the cached index of a previous scan is
    /// live, as after a service restart:
    ///
    /// `cargo test -p compass-service --release scan_pipeline_memory_peak -- --ignored --nocapture --test-threads=1`
    ///
    /// `COMPASS_MEASURE_ROOT` selects the tree (default `C:\Windows`).
    #[test]
    #[ignore = "walks a real directory tree twice"]
    fn scan_pipeline_memory_peak() {
        use crate::test_support::{live_heap, peak_heap, reset_peak_heap};
        use crate::windows::persistence::Persistence;
        use crate::windows::test_support::TempDir;
        use compass_core::Store;
        use std::sync::atomic::AtomicBool;

        let root = PathBuf::from(
            std::env::var("COMPASS_MEASURE_ROOT").unwrap_or_else(|_| "C:\\Windows".into()),
        );
        let cancel = AtomicBool::new(false);
        let roots = vec![root.clone()];
        let scope = Scope {
            roots: &roots,
            exclusions: &[],
            cancel: &cancel,
        };
        let mib = |bytes: usize| bytes as f64 / (1024.0 * 1024.0);
        let start = live_heap().0;
        let walked = scope.walk(&roots).unwrap().entries;
        let count = walked.len();
        let named: Vec<Entry> = walked
            .iter()
            .map(|entry| Entry {
                size: None,
                created: None,
                modified: None,
                ..entry.clone()
            })
            .collect();
        let shared = Arc::new(RwLock::new(State::new(walked)));
        let cached = live_heap().0 - start;
        let dir = TempDir::new();
        let mut persistence = Persistence::new(Store::open(dir.0.join("index.db")).unwrap());
        let before = live_heap().0;
        reset_peak_heap();
        let started = Instant::now();
        run_volume_pipeline(&shared, &mut persistence, &scope, &root, named);
        let elapsed = started.elapsed();
        let after = live_heap().0;
        eprintln!(
            "{count} entries under {}: cached index + MFT names {:.1} MiB; pipeline peak {:.1} MiB \
             above them; steady index {:.1} MiB; {elapsed:.1?}",
            root.display(),
            mib(cached),
            mib(peak_heap() - before),
            mib(after - start - (before - start - cached)),
        );
        print_index_report(&shared.read().unwrap().index().memory_report(), count);
        // The tree can change between the two walks.
        let indexed = shared.read().unwrap().status().indexed_entries;
        assert!(
            indexed.abs_diff(count) < count / 100 + 10,
            "{indexed} indexed"
        );
    }

    /// Private bytes of this process, as Task Manager's "commit size".
    fn private_bytes() -> usize {
        #[repr(C)]
        #[derive(Default)]
        struct Counters {
            cb: u32,
            page_faults: u32,
            sizes: [usize; 8],
            private_usage: usize,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
            fn K32GetProcessMemoryInfo(
                process: *mut std::ffi::c_void,
                counters: *mut Counters,
                size: u32,
            ) -> i32;
        }
        let mut counters = Counters {
            cb: std::mem::size_of::<Counters>() as u32,
            ..Counters::default()
        };
        let ok =
            unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
        assert!(ok != 0, "K32GetProcessMemoryInfo failed");
        counters.private_usage
    }

    /// Where the service's memory goes on a real volume, structure by
    /// structure, following the NTFS full-scan pipeline. Run it alone so the
    /// counting allocator sees nothing else:
    ///
    /// `cargo test -p compass-service --release live_memory_breakdown -- --ignored --nocapture --test-threads=1`
    ///
    /// `COMPASS_MEASURE_VOLUME` selects the volume (default `C:\`).
    #[test]
    #[ignore = "requires an administrator; reads a whole NTFS volume"]
    fn live_memory_breakdown() {
        use crate::test_support::live_heap;
        use crate::windows::test_support::TempDir;
        use compass_core::Store;
        use std::sync::atomic::AtomicBool;

        let volume = PathBuf::from(
            std::env::var("COMPASS_MEASURE_VOLUME").unwrap_or_else(|_| "C:\\".into()),
        );
        let cancel = AtomicBool::new(false);
        let roots = vec![volume.clone()];
        let scope = Scope {
            roots: &roots,
            exclusions: &[],
            cancel: &cancel,
        };
        let mib = |bytes: usize| bytes as f64 / (1024.0 * 1024.0);
        let mut last = live_heap();
        let mut step = |label: &str| {
            let now = live_heap();
            eprintln!(
                "{label:<40} live {:>7.1} MiB ({:>+7.1})  blocks {:>9} ({:>+9})  private {:>7.1} MiB",
                mib(now.0),
                mib(now.0) - mib(last.0),
                now.1,
                now.1 as isize - last.1 as isize,
                mib(private_bytes())
            );
            last = now;
        };
        step("baseline");
        let snapshot = enumerate_volume(&volume, &cancel).unwrap();
        let records = snapshot.records.len();
        step("MFT snapshot (transient)");
        let root_id = snapshot.root_file_reference_number;
        // What a full scan publishes first: every name the enumeration
        // reported, as files known by ID, and a record for each in scope.
        let mut early = SearchIndex::default();
        let (enumerated, _) =
            index_snapshot(&mut early, snapshot, |path| scope.contains(path), true);
        early.shrink_to_fit();
        let named_count = early.len();
        step("early index: names by ID + name-only records");
        // Then the index that stays, built by the walk.
        let index = crate::windows::state::new_index_cell(SearchIndex::default());
        let mut tree = VolumeTree::in_index(Arc::clone(&index), volume.clone(), root_id);
        let (mut path_bytes, mut name_bytes) = (0usize, 0usize);
        scope
            .walk_with_refs(&roots, |entry, file| {
                path_bytes += entry.path.len();
                name_bytes += entry.name.len();
                tree.index_walked(entry, file);
            })
            .unwrap();
        step("+ index built by the metadata walk");
        let several = tree.adopt_names(&early, enumerated).len();
        write_index(&index).shrink_to_fit();
        step("+ names the walk did not reach");
        drop(early);
        step("one index, files known by ID (steady state)");
        let count = read_index(&index).len();
        {
            let dir = TempDir::new();
            let mut store = Store::open(dir.0.join("index.db")).unwrap();
            store
                .save_entries(read_index(&index).active_entries())
                .unwrap();
            step("+ open SQLite store after a full save");
        }

        let report = read_index(&index).memory_report();
        eprintln!();
        eprintln!(
            "volume {}: {records} MFT records, {named_count} early-publish names, {count} walked entries",
            volume.display()
        );
        eprintln!(
            "average path {:.1} bytes, average name {:.1} bytes",
            path_bytes as f64 / count as f64,
            name_bytes as f64 / count as f64
        );
        eprintln!(
            "files known by ID: {} ({several} named differently by the enumeration and the walk); \
             {} nodes for {} records",
            read_index(&index).file_count(tree.volume_id()),
            report.nodes,
            report.entries
        );
        print_index_report(&report, count);
        drop(tree);
    }

    fn print_index_report(report: &compass_core::MemoryReport, count: usize) {
        let mib = |bytes: usize| bytes as f64 / (1024.0 * 1024.0);
        eprintln!(
            "index estimate {:.1} MiB ({:.0} bytes per entry): {} entries, {} slots, {} nodes, \
             {} heap blocks",
            mib(report.total()),
            report.total() as f64 / count.max(1) as f64,
            report.entries,
            report.slots,
            report.nodes,
            report.allocations
        );
        for (label, bytes) in [
            ("nodes", report.node_structs),
            ("record slots", report.slot_structs),
            ("names", report.names),
            ("child lookup", report.children),
            ("file ID lookup", report.file_ids),
            ("trigram postings", report.trigrams),
        ] {
            eprintln!(
                "  {label:<20} {:>7.1} MiB  {:>5.1}%",
                mib(bytes),
                100.0 * bytes as f64 / report.total() as f64
            );
        }
        eprintln!(
            "  ({} distinct trigrams, {} postings, {:.1} per entry, {:.2} bytes per posting)",
            report.trigram_count,
            report.trigram_postings,
            report.trigram_postings as f64 / count.max(1) as f64,
            report.trigrams as f64 / report.trigram_postings.max(1) as f64
        );
    }
}
