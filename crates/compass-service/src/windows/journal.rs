//! USN journal replay: translating change records into index deltas.

use super::delta::{rescan_into, Delta};
use super::metadata::entry_from_path;
use super::scope::{identity, Scope};
use super::state::{SharedState, CURSOR_ISSUE, JOURNAL_ISSUE, NON_UNICODE_NOTICE};
use super::volume::{Link, Unplaced, VolumeTree};
use anyhow::{Context, Result};
use compass_core::attribute;
use compass_windows::{replay_usn_journal, usn_reason, UsnChange, UsnCursor};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub(super) struct VolumeJournal {
    volume: PathBuf,
    cursor: UsnCursor,
    tree: VolumeTree,
    /// IDs since the last full scan whose path could not be resolved.
    unresolved: HashSet<u64>,
    /// IDs since the last full scan skipped for non-Unicode names.
    non_unicode: HashSet<u64>,
    /// The name each in-progress rename started from, taken from its
    /// old-name record until the matching new-name record arrives (possibly
    /// in a later buffer).
    renaming: HashMap<u64, Link>,
}

impl VolumeJournal {
    pub(super) fn new(volume: PathBuf, cursor: UsnCursor, tree: VolumeTree) -> Self {
        Self {
            volume,
            cursor,
            tree,
            unresolved: HashSet::new(),
            non_unicode: HashSet::new(),
            renaming: HashMap::new(),
        }
    }

    /// Root of the volume this journal belongs to.
    pub(super) fn volume(&self) -> &Path {
        &self.volume
    }
}

#[derive(Serialize, Deserialize)]
struct SavedCursor {
    volume: String,
    journal_id: u64,
    next_usn: i64,
}

/// Read one buffer from every journal; returns the delta and whether any
/// cursor moved (more records may follow).
pub(super) fn replay_journals(
    journals: &mut [VolumeJournal],
    scope: &Scope,
) -> Result<(Delta, bool)> {
    let mut delta = Delta::default();
    let mut cursors_moved = false;
    for journal in journals {
        let before = journal.cursor;
        let changes = replay_usn_journal(&journal.volume, &mut journal.cursor)
            .with_context(|| format!("replay USN journal for {}", journal.volume.display()))?;
        cursors_moved |= journal.cursor != before;
        // Every record in one buffer was written before the buffer was
        // read, so one metadata read per unmoved file reflects them all.
        let mut stat_cache = HashSet::new();
        for change in changes {
            apply_usn_change(journal, &change, scope, &mut delta, &mut stat_cache);
        }
    }
    Ok((delta, cursors_moved))
}

/// Translate one journal record into tree and index changes. Records are
/// processed some time after they were written, so the file may already
/// be gone or renamed; that is normal and later records describe it.
fn apply_usn_change(
    journal: &mut VolumeJournal,
    change: &UsnChange,
    scope: &Scope,
    delta: &mut Delta,
    stat_cache: &mut HashSet<u64>,
) {
    let id = change.file_reference_number;
    let reason = change.reason;
    let link = Link::new(
        change.parent_file_reference_number,
        &change.name,
        change.name_is_unicode,
    );
    if reason & usn_reason::RENAME_OLD_NAME != 0 && reason & usn_reason::RENAME_NEW_NAME == 0 {
        // The matching new-name record carries the destination. Remember
        // which name is being renamed; until then the tree keeps the source
        // path, which move handling needs.
        journal.renaming.insert(id, link);
        return;
    }
    if reason & usn_reason::FILE_DELETE != 0 {
        // The file's last name is gone, so every name it had goes with it.
        let mut links = journal.tree.links(id);
        if !links.contains(&link) {
            links.push(link);
        }
        for link in links {
            if let Ok(path) = journal.tree.link_path(&link, &journal.volume) {
                if scope.contains(&path) {
                    delta.remove(&path);
                }
            }
        }
        journal.tree.remove(id);
        stat_cache.remove(&id);
        journal.non_unicode.remove(&id);
        journal.renaming.remove(&id);
        return;
    }
    if change.file_attributes & attribute::DIRECTORY != 0 {
        journal.renaming.remove(&id);
        apply_directory_change(journal, change, scope, delta, stat_cache);
    } else {
        apply_file_change(journal, change, link, scope, delta, stat_cache);
    }
}

/// A file can have several names (hard links), and a journal record carries
/// only one of them, not necessarily the one that changed. So a name the
/// tree did not know is an *additional* name, never a move: moves always
/// come with rename records. Every known name is then refreshed, because
/// all of a file's names share one set of metadata.
fn apply_file_change(
    journal: &mut VolumeJournal,
    change: &UsnChange,
    link: Link,
    scope: &Scope,
    delta: &mut Delta,
    stat_cache: &mut HashSet<u64>,
) {
    let id = change.file_reference_number;
    let reason = change.reason;
    let names_changed = if reason & usn_reason::RENAME_NEW_NAME != 0 {
        let from = journal.renaming.remove(&id).or_else(|| {
            // The old-name record was not seen (it preceded the cursor). A
            // file with a single known name was renamed from that name.
            let mut links = journal.tree.links(id);
            (links.len() == 1).then(|| links.remove(0))
        });
        if let Some(from) = from.filter(|from| *from != link) {
            // Removed from the index even when the tree never knew this
            // name, which happens for names the enumeration did not report.
            if let Ok(old) = journal.tree.link_path(&from, &journal.volume) {
                if scope.contains(&old) {
                    delta.remove(&old);
                }
            }
            journal.tree.remove_link(id, from.parent, &from.name);
        }
        journal.tree.add_link(id, link.clone());
        true
    } else if reason & usn_reason::HARD_LINK_CHANGE != 0 {
        // A name was added or removed, but the record may carry any of the
        // file's names. Refreshing checks every known name against the
        // disk, which drops the removed one and keeps the rest.
        journal.tree.add_link(id, link.clone());
        true
    } else {
        journal.tree.add_link(id, link.clone())
    };
    if !stat_cache.insert(id) && !names_changed {
        return;
    }
    let prune = reason & usn_reason::HARD_LINK_CHANGE != 0;
    refresh_links(journal, change, &link, prune, scope, delta);
}

/// Upsert every in-scope name of the file in `change`. A name that no longer
/// exists is removed from the index; the record's own name is counted when
/// it cannot be placed. Out-of-scope names are never stat-ed.
///
/// With `prune` (a hard link was added or removed) a missing name is also
/// dropped from the tree, as long as another name remains. Otherwise the
/// tree keeps it: records are read after the fact, so a missing path may
/// only mean that a parent directory was renamed since, and the node must
/// stay mapped until a delete record arrives.
fn refresh_links(
    journal: &mut VolumeJournal,
    change: &UsnChange,
    record: &Link,
    prune: bool,
    scope: &Scope,
    delta: &mut Delta,
) {
    let id = change.file_reference_number;
    let mut record_placed = true;
    for link in journal.tree.links(id) {
        let path = match journal.tree.link_path(&link, &journal.volume) {
            Ok(path) => path,
            Err(unplaced) => {
                if link == *record {
                    record_placed = false;
                    match unplaced {
                        Unplaced::NonUnicode => journal.non_unicode.insert(id),
                        Unplaced::Unknown => journal.unresolved.insert(id),
                    };
                }
                continue;
            }
        };
        if !scope.contains(&path) {
            continue;
        }
        match entry_from_path(&path, &link.name, change.file_attributes) {
            Ok(entry) => delta.upsert(entry),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                delta.remove(&path);
                if prune && journal.tree.links(id).len() > 1 {
                    journal.tree.remove_link(id, link.parent, &link.name);
                }
            }
            Err(error) => {
                delta.remove(&path);
                delta.issue(
                    &path,
                    format!("metadata unavailable for {}: {error}", path.display()),
                );
            }
        }
    }
    if record_placed {
        journal.non_unicode.remove(&id);
    }
}

/// Directories have exactly one name, so a changed name is a move.
fn apply_directory_change(
    journal: &mut VolumeJournal,
    change: &UsnChange,
    scope: &Scope,
    delta: &mut Delta,
    stat_cache: &mut HashSet<u64>,
) {
    let id = change.file_reference_number;
    let previous = journal.tree.known_path(id);
    journal.tree.insert(
        id,
        change.parent_file_reference_number,
        &change.name,
        change.name_is_unicode,
    );
    let path = match journal.tree.resolve(id, &journal.volume) {
        Ok(path) => path,
        Err(unplaced) => {
            match unplaced {
                Unplaced::NonUnicode => journal.non_unicode.insert(id),
                Unplaced::Unknown => journal.unresolved.insert(id),
            };
            if let Some(previous) = previous.filter(|path| scope.contains(path)) {
                delta.remove(&previous);
            }
            stat_cache.remove(&id);
            return;
        }
    };
    journal.non_unicode.remove(&id);
    // Exact comparison, so a case-only rename also re-paths descendants.
    let moved_from = previous.filter(|previous| *previous != path);
    if let Some(previous) = &moved_from {
        stat_cache.remove(&id);
        if scope.contains(previous) {
            delta.remove(previous);
        }
    }
    if !scope.contains(&path) {
        return;
    }
    if !stat_cache.insert(id) && moved_from.is_none() {
        return;
    }
    match entry_from_path(&path, &change.name, change.file_attributes) {
        Ok(entry) => {
            let is_dir = entry.is_dir;
            delta.upsert(entry);
            if is_dir && moved_from.is_some() {
                // Descendants' paths changed (or entered the scope).
                rescan_into(&path, scope, delta);
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => delta.remove(&path),
        Err(error) => {
            delta.remove(&path);
            delta.issue(
                &path,
                format!("metadata unavailable for {}: {error}", path.display()),
            );
        }
    }
}

pub(super) fn record_journal_counts(shared: &SharedState, journals: &[VolumeJournal]) {
    if let Ok(mut state) = shared.write() {
        for journal in journals {
            let volume = identity(&journal.volume);
            state.set_issue(
                format!("{JOURNAL_ISSUE}{volume}"),
                (!journal.unresolved.is_empty()).then(|| {
                    format!(
                        "{} changed entries under {} could not be placed; the next periodic \
                         scan will reconcile them",
                        journal.unresolved.len(),
                        journal.volume.display()
                    )
                }),
            );
            state.set_notice(
                format!("{NON_UNICODE_NOTICE}{volume}"),
                (!journal.non_unicode.is_empty()).then(|| {
                    format!(
                        "skipped {} changed entries with non-Unicode names under {}",
                        journal.non_unicode.len(),
                        journal.volume.display()
                    )
                }),
            );
        }
    }
}

pub(super) fn record_cursor_save(shared: &SharedState, result: Result<()>) {
    if let Ok(mut state) = shared.write() {
        state.set_issue(
            CURSOR_ISSUE,
            result
                .err()
                .map(|err| format!("cannot save USN cursors: {err:#}")),
        );
    }
}

pub(super) fn save_journal_cursors(
    data_directory: &Path,
    journals: &[VolumeJournal],
) -> Result<()> {
    let cursors = journals
        .iter()
        .map(|journal| SavedCursor {
            volume: journal.volume.to_string_lossy().into_owned(),
            journal_id: journal.cursor.journal_id,
            next_usn: journal.cursor.next_usn,
        })
        .collect::<Vec<_>>();
    let bytes = serde_json::to_vec(&cursors).context("serialize USN cursors")?;
    let path = data_directory.join("usn-cursors.json");
    let temporary = data_directory.join("usn-cursors.json.tmp");
    std::fs::write(&temporary, bytes).context("write USN cursor file")?;
    std::fs::rename(&temporary, &path).context("replace USN cursor file")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::scope::path_eq;
    use crate::windows::test_support::TempDir;
    use compass_core::{attribute, path_identity_key};
    use std::sync::atomic::AtomicBool;

    const ROOT_ID: u64 = 1;
    /// A record index far beyond any real MFT, so lookups by ID fail.
    const BOGUS_ID: u64 = 0x0000_ffff_ffff_fff0;
    static NEVER_CANCELLED: AtomicBool = AtomicBool::new(false);

    fn journal_at(root: &Path) -> VolumeJournal {
        VolumeJournal::new(
            root.to_path_buf(),
            UsnCursor {
                journal_id: 0,
                next_usn: 0,
            },
            VolumeTree::new(root.to_path_buf(), ROOT_ID),
        )
    }

    fn change(id: u64, parent: u64, name: &str, reason: u32, directory: bool) -> UsnChange {
        UsnChange {
            file_reference_number: id,
            parent_file_reference_number: parent,
            usn: 0,
            reason,
            file_attributes: if directory { attribute::DIRECTORY } else { 0 },
            name: name.into(),
            name_is_unicode: true,
        }
    }

    /// Apply records against `roots` with no exclusions, one stat cache per call.
    fn apply_all(journal: &mut VolumeJournal, roots: &[PathBuf], records: &[UsnChange]) -> Delta {
        let scope = Scope {
            roots,
            exclusions: &[],
            cancel: &NEVER_CANCELLED,
        };
        let mut delta = Delta::default();
        let mut stat_cache = HashSet::new();
        for record in records {
            apply_usn_change(journal, record, &scope, &mut delta, &mut stat_cache);
        }
        delta
    }

    fn key(path: &Path) -> String {
        identity(path)
    }

    #[test]
    fn non_unicode_names_are_skipped_during_replay() {
        let temp = TempDir::new();
        let mut journal = journal_at(&temp.0);
        let mut lossy = change(30, ROOT_ID, "\u{FFFD}.txt", usn_reason::FILE_CREATE, false);
        lossy.name_is_unicode = false;
        let delta = apply_all(&mut journal, std::slice::from_ref(&temp.0), &[lossy]);
        assert!(delta.is_empty());
        assert_eq!(journal.non_unicode.len(), 1);
        assert!(journal.unresolved.is_empty());
    }

    #[test]
    fn short_lived_and_renamed_directories_do_not_fail_replay() {
        let temp = TempDir::new();
        let root = temp.0.clone();
        std::fs::create_dir_all(root.join("final")).unwrap();
        std::fs::write(root.join("final").join("a.txt"), "a").unwrap();
        let mut journal = journal_at(&root);
        // A directory is created, filled, and renamed before the poll reads the
        // journal, so its original path no longer exists. Then a second
        // directory is created, filled, and deleted entirely.
        let delta = apply_all(
            &mut journal,
            std::slice::from_ref(&root),
            &[
                change(10, ROOT_ID, "tmp", usn_reason::FILE_CREATE, true),
                change(11, 10, "a.txt", usn_reason::FILE_CREATE, false),
                change(10, ROOT_ID, "tmp", usn_reason::RENAME_OLD_NAME, true),
                change(10, ROOT_ID, "final", usn_reason::RENAME_NEW_NAME, true),
                change(20, ROOT_ID, "gone", usn_reason::FILE_CREATE, true),
                change(21, 20, "x.txt", usn_reason::FILE_CREATE, false),
                change(21, 20, "x.txt", usn_reason::FILE_DELETE, false),
                change(20, ROOT_ID, "gone", usn_reason::FILE_DELETE, true),
            ],
        );
        assert!(journal.unresolved.is_empty());
        let parts = delta.finish();
        assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
        let upserted: Vec<String> = parts
            .upserts
            .iter()
            .map(|entry| path_identity_key(&entry.path))
            .collect();
        assert_eq!(
            upserted,
            vec![
                key(&root.join("final")),
                key(&root.join("final").join("a.txt"))
            ]
        );
        assert!(parts
            .removals
            .iter()
            .any(|path| path_eq(Path::new(path), &root.join("tmp"))));
        assert!(!journal.tree.contains(20));
        assert_eq!(
            journal.tree.known_path(11),
            Some(root.join("final").join("a.txt"))
        );
    }

    #[test]
    fn unknown_parents_are_counted_instead_of_failing_replay() {
        let temp = TempDir::new();
        let mut journal = journal_at(&temp.0);
        let record = change(30, BOGUS_ID, "lost.txt", usn_reason::FILE_CREATE, false);
        let delta = apply_all(&mut journal, std::slice::from_ref(&temp.0), &[record]);
        assert_eq!(journal.unresolved.len(), 1);
        assert!(delta.is_empty());
    }

    #[test]
    fn records_outside_the_roots_are_ignored() {
        let temp = TempDir::new();
        let scope = temp.0.join("scope");
        std::fs::create_dir_all(&scope).unwrap();
        std::fs::write(temp.0.join("other.txt"), "x").unwrap();
        std::fs::write(scope.join("in.txt"), "x").unwrap();
        let mut journal = journal_at(&temp.0);
        journal.tree.insert(2, ROOT_ID, "scope", true);
        let roots = vec![scope.clone()];

        let outside = change(40, ROOT_ID, "other.txt", usn_reason::DATA_EXTEND, false);
        assert!(apply_all(&mut journal, &roots, &[outside]).is_empty());

        let inside = change(41, 2, "in.txt", usn_reason::DATA_EXTEND, false);
        let parts = apply_all(&mut journal, &roots, &[inside]).finish();
        assert_eq!(parts.upserts.len(), 1);
        assert!(path_eq(
            Path::new(&parts.upserts[0].path),
            &scope.join("in.txt")
        ));
    }

    const ONE: u64 = 2;
    const TWO: u64 = 3;
    const FILE: u64 = 30;

    /// `one\a.txt` on disk and in the tree, plus an empty `two`.
    fn linked_fixture() -> (TempDir, VolumeJournal) {
        let temp = TempDir::new();
        std::fs::create_dir_all(temp.0.join("one")).unwrap();
        std::fs::create_dir_all(temp.0.join("two")).unwrap();
        std::fs::write(temp.0.join("one").join("a.txt"), "a").unwrap();
        let mut journal = journal_at(&temp.0);
        journal.tree.insert(ONE, ROOT_ID, "one", true);
        journal.tree.insert(TWO, ROOT_ID, "two", true);
        journal.tree.add_link(FILE, Link::new(ONE, "a.txt", true));
        (temp, journal)
    }

    fn upserted(parts: &crate::windows::delta::DeltaParts) -> Vec<String> {
        let mut keys: Vec<String> = parts
            .upserts
            .iter()
            .map(|entry| path_identity_key(&entry.path))
            .collect();
        keys.sort();
        keys
    }

    fn removed(parts: &crate::windows::delta::DeltaParts) -> Vec<String> {
        let mut keys: Vec<String> = parts
            .removals
            .iter()
            .map(|path| path_identity_key(path))
            .collect();
        keys.sort();
        keys
    }

    fn file(id: u64, parent: u64, name: &str, reason: u32) -> UsnChange {
        change(id, parent, name, reason, false)
    }

    #[test]
    fn adding_a_hard_link_keeps_the_existing_name() {
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let b = temp.0.join("two").join("b.txt");
        std::fs::hard_link(&a, &b).unwrap();
        let roots = vec![temp.0.clone()];
        let record = file(FILE, TWO, "b.txt", usn_reason::HARD_LINK_CHANGE);
        let parts = apply_all(&mut journal, &roots, &[record]).finish();
        assert!(parts.removals.is_empty(), "{:?}", parts.removals);
        assert_eq!(upserted(&parts), vec![key(&a), key(&b)]);
        assert_eq!(journal.tree.links(FILE).len(), 2);
    }

    #[test]
    fn a_record_naming_an_unknown_link_adds_it_instead_of_moving() {
        // The enumeration reported only `one\a.txt`; a later write is
        // journaled under the file's other name.
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let b = temp.0.join("two").join("b.txt");
        std::fs::hard_link(&a, &b).unwrap();
        let roots = vec![temp.0.clone()];
        let record = file(FILE, TWO, "b.txt", usn_reason::DATA_EXTEND);
        let parts = apply_all(&mut journal, &roots, &[record]).finish();
        assert!(parts.removals.is_empty(), "{:?}", parts.removals);
        assert_eq!(upserted(&parts), vec![key(&a), key(&b)]);
    }

    #[test]
    fn a_write_refreshes_the_metadata_of_every_name() {
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let b = temp.0.join("two").join("b.txt");
        std::fs::hard_link(&a, &b).unwrap();
        journal.tree.add_link(FILE, Link::new(TWO, "b.txt", true));
        std::fs::write(&a, "now eleven!").unwrap();
        let roots = vec![temp.0.clone()];
        let record = file(FILE, ONE, "a.txt", usn_reason::DATA_EXTEND);
        let parts = apply_all(&mut journal, &roots, &[record]).finish();
        assert_eq!(parts.upserts.len(), 2);
        assert!(parts.upserts.iter().all(|entry| entry.size == Some(11)));
    }

    #[test]
    fn removing_a_link_is_detected_even_when_the_record_names_another() {
        // NTFS may journal the removal under any of the file's names.
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let b = temp.0.join("two").join("b.txt");
        std::fs::hard_link(&a, &b).unwrap();
        journal.tree.add_link(FILE, Link::new(TWO, "b.txt", true));
        std::fs::remove_file(&b).unwrap();
        let roots = vec![temp.0.clone()];
        let record = file(FILE, ONE, "a.txt", usn_reason::HARD_LINK_CHANGE);
        let parts = apply_all(&mut journal, &roots, &[record]).finish();
        assert_eq!(removed(&parts), vec![key(&b)]);
        assert_eq!(upserted(&parts), vec![key(&a)]);
        assert_eq!(
            journal.tree.links(FILE),
            vec![Link::new(ONE, "a.txt", true)]
        );
    }

    #[test]
    fn renaming_one_link_leaves_the_others() {
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let b = temp.0.join("two").join("b.txt");
        let c = temp.0.join("two").join("c.txt");
        std::fs::hard_link(&a, &b).unwrap();
        journal.tree.add_link(FILE, Link::new(TWO, "b.txt", true));
        std::fs::rename(&b, &c).unwrap();
        let roots = vec![temp.0.clone()];
        let parts = apply_all(
            &mut journal,
            &roots,
            &[
                file(FILE, TWO, "b.txt", usn_reason::RENAME_OLD_NAME),
                file(FILE, TWO, "c.txt", usn_reason::RENAME_NEW_NAME),
            ],
        )
        .finish();
        assert_eq!(removed(&parts), vec![key(&b)]);
        assert_eq!(upserted(&parts), vec![key(&a), key(&c)]);
    }

    #[test]
    fn renaming_a_link_the_tree_never_knew_removes_its_old_name() {
        // The index holds `two\b.txt` from the metadata walk, but the tree
        // only knows `one\a.txt`.
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let b = temp.0.join("two").join("b.txt");
        let c = temp.0.join("two").join("c.txt");
        std::fs::hard_link(&a, &c).unwrap();
        let roots = vec![temp.0.clone()];
        let parts = apply_all(
            &mut journal,
            &roots,
            &[
                file(FILE, TWO, "b.txt", usn_reason::RENAME_OLD_NAME),
                file(FILE, TWO, "c.txt", usn_reason::RENAME_NEW_NAME),
            ],
        )
        .finish();
        assert_eq!(removed(&parts), vec![key(&b)]);
        assert_eq!(upserted(&parts), vec![key(&a), key(&c)]);
    }

    #[test]
    fn a_single_name_file_is_still_moved_by_a_rename() {
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let moved = temp.0.join("two").join("moved.txt");
        std::fs::rename(&a, &moved).unwrap();
        let roots = vec![temp.0.clone()];
        // Also without the old-name record (it preceded the cursor).
        let parts = apply_all(
            &mut journal,
            &roots,
            &[file(FILE, TWO, "moved.txt", usn_reason::RENAME_NEW_NAME)],
        )
        .finish();
        assert_eq!(removed(&parts), vec![key(&a)]);
        assert_eq!(upserted(&parts), vec![key(&moved)]);
        assert_eq!(journal.tree.links(FILE).len(), 1);
    }

    #[test]
    fn deleting_the_last_name_removes_every_name() {
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let b = temp.0.join("two").join("b.txt");
        journal.tree.add_link(FILE, Link::new(TWO, "b.txt", true));
        std::fs::remove_file(&a).unwrap();
        let roots = vec![temp.0.clone()];
        let record = file(FILE, ONE, "a.txt", usn_reason::FILE_DELETE);
        let parts = apply_all(&mut journal, &roots, &[record]).finish();
        assert_eq!(removed(&parts), vec![key(&a), key(&b)]);
        assert!(journal.tree.links(FILE).is_empty());
    }

    /// Replays the real journal through the hard-link sequence that broke
    /// live updates, checking the index against the disk after every step.
    #[test]
    #[ignore = "requires an administrator and a local NTFS temporary directory"]
    fn live_hard_links_survive_journal_replay() {
        use compass_core::SearchIndex;
        use compass_windows::{file_reference_number, query_usn_cursor, volume_root};

        let temp = TempDir::new();
        let volume = volume_root(&temp.0).unwrap();
        let root_id = file_reference_number(&volume).unwrap();
        let cursor = query_usn_cursor(&volume).unwrap();
        let mut journals = vec![VolumeJournal::new(
            volume.clone(),
            cursor,
            VolumeTree::new(volume.clone(), root_id),
        )];
        let roots = vec![temp.0.clone()];
        let scope = Scope {
            roots: &roots,
            exclusions: &[],
            cancel: &NEVER_CANCELLED,
        };
        let mut index = SearchIndex::new(Vec::new());
        let one = temp.0.join("one");
        let two = temp.0.join("two");

        // Drain the journal up to now, then compare indexed files with disk.
        let mut check = |step: &str, index: &mut SearchIndex| {
            let target = query_usn_cursor(&volume).unwrap().next_usn;
            for _ in 0..4096 {
                let (delta, _) = replay_journals(&mut journals, &scope).unwrap();
                let parts = delta.finish();
                index.apply_changes(parts.upserts, &parts.removals);
                if journals[0].cursor.next_usn >= target {
                    break;
                }
            }
            let describe = |path: &Path, size: Option<u64>| {
                let relative = path.strip_prefix(&temp.0).unwrap().display().to_string();
                format!("{relative} ({size:?} bytes)")
            };
            let mut indexed: Vec<String> = index
                .active_entries()
                .filter(|entry| !entry.is_dir)
                .map(|entry| describe(Path::new(&entry.path), entry.size))
                .collect();
            let mut on_disk: Vec<String> = [&one, &two]
                .iter()
                .flat_map(|dir| std::fs::read_dir(dir).unwrap())
                .map(|entry| {
                    let entry = entry.unwrap();
                    describe(&entry.path(), Some(entry.metadata().unwrap().len()))
                })
                .collect();
            indexed.sort();
            on_disk.sort();
            assert_eq!(indexed, on_disk, "after: {step}");
        };

        std::fs::create_dir(&one).unwrap();
        std::fs::create_dir(&two).unwrap();
        let a = one.join("a.txt");
        std::fs::write(&a, "a").unwrap();
        check("create one\\a.txt", &mut index);
        std::fs::hard_link(&a, two.join("b.txt")).unwrap();
        check("add hard link two\\b.txt", &mut index);
        let append = |path: &Path| {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            file.write_all(b"more").unwrap();
        };
        append(&a);
        check("append through one\\a.txt", &mut index);
        append(&two.join("b.txt"));
        check("append through two\\b.txt", &mut index);
        std::fs::rename(two.join("b.txt"), two.join("c.txt")).unwrap();
        check("rename two\\b.txt to c.txt", &mut index);
        std::fs::hard_link(&a, one.join("d.txt")).unwrap();
        check("add a third name one\\d.txt", &mut index);
        std::fs::remove_file(two.join("c.txt")).unwrap();
        check("remove link two\\c.txt", &mut index);
        std::fs::remove_file(&a).unwrap();
        check("remove link one\\a.txt", &mut index);
        std::fs::remove_file(one.join("d.txt")).unwrap();
        check("delete the last name one\\d.txt", &mut index);
    }

    #[test]
    fn repeated_records_in_one_buffer_read_metadata_once() {
        let temp = TempDir::new();
        let file = temp.0.join("log.txt");
        std::fs::write(&file, "x").unwrap();
        let mut journal = journal_at(&temp.0);
        let roots = vec![temp.0.clone()];
        let scope = Scope {
            roots: &roots,
            exclusions: &[],
            cancel: &NEVER_CANCELLED,
        };
        let write = change(50, ROOT_ID, "log.txt", usn_reason::DATA_EXTEND, false);
        let mut delta = Delta::default();
        let mut stat_cache = HashSet::new();
        apply_usn_change(&mut journal, &write, &scope, &mut delta, &mut stat_cache);
        // If the second record re-read metadata, it would now see the file gone.
        std::fs::remove_file(&file).unwrap();
        apply_usn_change(&mut journal, &write, &scope, &mut delta, &mut stat_cache);
        let parts = delta.finish();
        assert_eq!(parts.upserts.len(), 1);
        assert!(parts.removals.is_empty());

        // A new buffer reads metadata again.
        let parts = apply_all(&mut journal, &roots, &[write]).finish();
        assert!(parts.upserts.is_empty());
        assert_eq!(parts.removals.len(), 1);
    }
}
