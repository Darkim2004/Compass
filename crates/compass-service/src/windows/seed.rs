//! Full scans: seeding the index from NTFS enumeration or a filesystem walk.

use super::journal::{record_cursor_save, save_journal_cursors, VolumeJournal};
use super::metadata::entry_from_path;
use super::persistence::Persistence;
use super::scope::{path_eq, path_is_under, Scope};
use super::state::{bounded_warnings, now_unix, SharedState, PERSIST_ISSUE, WATCH_ISSUE};
use super::volume::VolumeTree;
use crate::log;
use compass_core::{path_identity_key, Entry, SearchIndex};
use compass_windows::{enumerate_volume, query_usn_cursor, scan_with_cancel, volume_root};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Default)]
struct Seed {
    entries: Vec<Entry>,
    warnings: Vec<String>,
    notices: Vec<String>,
    journals: Vec<VolumeJournal>,
    incomplete: bool,
}

/// Rebuild the whole index. Returns `None`, publishing nothing, when a
/// stop request cancelled the scan.
pub(super) fn scan_all(
    shared: &SharedState,
    persistence: &mut Persistence,
    scope: &Scope,
    data_directory: &Path,
    ntfs_enabled: bool,
    rescan_reason: Option<String>,
) -> Option<Vec<VolumeJournal>> {
    let started = Instant::now();
    match &rescan_reason {
        Some(reason) => log::info(&format!("full scan started: {reason}")),
        None => log::info("full scan started"),
    }
    if let Ok(mut state) = shared.write() {
        state.scan_in_progress = true;
    }
    let mut seed = if ntfs_enabled {
        seed_ntfs(shared, scope)
    } else {
        // Walk order is kept, so results list in a stable order.
        match scan_with_cancel(scope.roots, scope.exclusions, scope.cancel) {
            Ok(result) => Seed {
                incomplete: !result.warnings.is_empty(),
                entries: result.entries,
                warnings: result.warnings,
                notices: result.notices,
                journals: Vec::new(),
            },
            Err(err) => Seed {
                warnings: vec![format!("scan failed: {err:#}")],
                incomplete: true,
                ..Seed::default()
            },
        }
    };
    if scope.cancelled() {
        log::info("full scan cancelled by stop request");
        return None;
    }
    if scope.roots.is_empty() {
        seed.warnings
            .push("no scan roots are configured or available".into());
        seed.incomplete = true;
    }
    let persist_error = persistence
        .replace_all(&seed.entries)
        .err()
        .map(|err| format!("failed to persist index; will retry: {err:#}"));
    let indexed = seed.entries.len();
    let warning_count = seed.warnings.len();
    let search = SearchIndex::new(seed.entries);
    if let Ok(mut state) = shared.write() {
        state.search = search;
        state.last_scan_unix = now_unix();
        if rescan_reason.is_some() {
            state.last_rescan_reason = rescan_reason;
        }
        state.scan_warnings = bounded_warnings(seed.warnings);
        state.scan_notices = bounded_warnings(seed.notices);
        state.scan_in_progress = false;
        state.scan_complete = !seed.incomplete;
        // A full scan reconciles every per-path and journal condition.
        // Watch conditions are re-evaluated by the caller's watch sync.
        state.path_issues.clear();
        state.path_notices.clear();
        state.notices.clear();
        state.issues.retain(|key, _| key.starts_with(WATCH_ISSUE));
        state.set_issue(PERSIST_ISSUE, persist_error);
    }
    log::info(&format!(
        "full scan finished in {:.1?}: {indexed} entries, {warning_count} warnings, \
         coverage {}",
        started.elapsed(),
        if seed.incomplete {
            "incomplete"
        } else {
            "complete"
        }
    ));
    record_cursor_save(shared, save_journal_cursors(data_directory, &seed.journals));
    Some(seed.journals)
}

fn seed_ntfs(shared: &SharedState, scope: &Scope) -> Seed {
    let mut by_key = HashMap::<String, Entry>::new();
    let mut seed = Seed::default();

    // One enumeration and one journal per volume, however many roots it has.
    let mut volumes: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
    for root in scope.roots {
        match volume_root(root) {
            Ok(volume) => match volumes
                .iter_mut()
                .find(|(known, _)| path_eq(known, &volume))
            {
                Some((_, volume_roots)) => volume_roots.push(root.clone()),
                None => volumes.push((volume, vec![root.clone()])),
            },
            Err(err) => {
                seed.warnings.push(format!(
                    "USN unavailable for {}; using watcher and periodic scans: {err:#}",
                    root.display()
                ));
                seed_portable(std::slice::from_ref(root), scope, &mut by_key, &mut seed);
            }
        }
    }

    for (volume, volume_roots) in volumes {
        if scope.cancelled() {
            break;
        }
        let cursor = match query_usn_cursor(&volume) {
            Ok(cursor) => cursor,
            Err(err) => {
                seed.warnings.push(format!(
                    "USN unavailable for {}; using watcher and periodic scans: {err:#}",
                    volume.display()
                ));
                seed_portable(&volume_roots, scope, &mut by_key, &mut seed);
                continue;
            }
        };
        let snapshot = match enumerate_volume(&volume, scope.cancel) {
            Ok(snapshot) => snapshot,
            Err(_) if scope.cancelled() => break,
            Err(err) => {
                seed.warnings.push(format!(
                    "NTFS seed failed for {}; using filesystem scan: {err:#}",
                    volume.display()
                ));
                seed_portable(&volume_roots, scope, &mut by_key, &mut seed);
                continue;
            }
        };
        let (tree, named, skipped) =
            VolumeTree::from_snapshot(snapshot, |path| scope.contains(path));
        if skipped > 0 {
            seed.notices.push(format!(
                "skipped {skipped} NTFS entries with non-Unicode names (and their contents) \
                 under {}",
                volume.display()
            ));
        }

        // Publish names and attributes before the separate metadata walk so
        // large NTFS volumes become searchable while metadata is collected.
        publish_partial_volume(shared, &volume_roots, &named);

        // The MFT pass supplies names and stable IDs. A separate metadata
        // pass enriches size and timestamps without opening file contents.
        // Its non-Unicode notices duplicate the count above.
        let metadata = match scan_with_cancel(&volume_roots, scope.exclusions, scope.cancel) {
            Ok(result) => result,
            Err(err) => {
                seed.warnings.push(format!(
                    "metadata scan failed for {}: {err:#}",
                    volume.display()
                ));
                compass_windows::ScanResult::default()
            }
        };
        if metadata.cancelled {
            break;
        }
        seed.warnings.extend(metadata.warnings);
        let mut metadata_by_key = metadata
            .entries
            .into_iter()
            .map(|entry| (path_identity_key(&entry.path), entry))
            .collect::<HashMap<_, _>>();
        let mut unknown_metadata = 0usize;
        for mut entry in named {
            if scope.cancelled() {
                break;
            }
            let key = path_identity_key(&entry.path);
            let enriched = match metadata_by_key.remove(&key) {
                Some(enriched) => Some(enriched),
                None => match entry_from_path(Path::new(&entry.path), &entry.name, 0) {
                    Ok(enriched) => Some(enriched),
                    // Removed since the enumeration; the journal confirms it.
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(_) => None,
                },
            };
            match enriched {
                Some(enriched) => {
                    entry.size = enriched.size;
                    entry.created = enriched.created;
                    entry.modified = enriched.modified;
                    entry.attributes = enriched.attributes;
                    entry.is_dir = enriched.is_dir;
                }
                None if !entry.is_dir => unknown_metadata += 1,
                None => {}
            }
            by_key.insert(key, entry);
        }
        if unknown_metadata > 0 {
            seed.incomplete = true;
            seed.warnings.push(format!(
                "metadata is unavailable for {unknown_metadata} NTFS files under {}",
                volume.display()
            ));
        }
        for (key, entry) in metadata_by_key {
            if scope.contains(Path::new(&entry.path)) {
                by_key.insert(key, entry);
            }
        }
        seed.journals.push(VolumeJournal::new(volume, cursor, tree));
    }
    seed.entries = by_key.into_values().collect();
    seed
}

/// Make one volume's names searchable while keeping every other cached
/// or already-seeded result. The new index is built without holding the
/// lock; only the scanner thread modifies the index, so the snapshot
/// taken under the read lock is still current when it is swapped in.
pub(super) fn publish_partial_volume(
    shared: &SharedState,
    volume_roots: &[PathBuf],
    named: &[Entry],
) {
    let mut entries: Vec<Entry> = match shared.read() {
        Ok(state) => state
            .search
            .active_entries()
            .filter(|entry| {
                !volume_roots
                    .iter()
                    .any(|root| path_is_under(Path::new(&entry.path), root))
            })
            .cloned()
            .collect(),
        Err(_) => return,
    };
    entries.extend(named.iter().cloned());
    let search = SearchIndex::new(entries);
    if let Ok(mut state) = shared.write() {
        state.search = search;
        state.scan_in_progress = true;
        state.scan_warnings = vec!["NTFS names loaded; metadata scan is in progress".into()];
    }
}

/// Walk `roots` (fallback for volumes without a journal) into `entries`,
/// recording warnings, notices and incomplete coverage in `seed`.
fn seed_portable(
    roots: &[PathBuf],
    scope: &Scope,
    entries: &mut HashMap<String, Entry>,
    seed: &mut Seed,
) {
    match scan_with_cancel(roots, scope.exclusions, scope.cancel) {
        Ok(result) => {
            seed.incomplete |= !result.warnings.is_empty();
            for entry in result.entries {
                entries.insert(path_identity_key(&entry.path), entry);
            }
            seed.warnings.extend(result.warnings);
            seed.notices.extend(result.notices);
        }
        Err(err) => {
            seed.warnings.push(format!("scan failed: {err:#}"));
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
    fn partial_publish_keeps_other_volumes_cached_results() {
        let shared = Arc::new(RwLock::new(State::new(vec![
            entry("C:\\old\\stale.txt"),
            entry("D:\\keep\\cached.txt"),
        ])));
        publish_partial_volume(
            &shared,
            &[PathBuf::from("C:\\")],
            &[entry("C:\\fresh\\named.txt")],
        );
        let state = shared.read().unwrap();
        let mut paths: Vec<_> = state
            .search
            .active_entries()
            .map(|entry| entry.path.clone())
            .collect();
        paths.sort();
        assert_eq!(paths, vec!["C:\\fresh\\named.txt", "D:\\keep\\cached.txt"]);
        assert!(state.scan_in_progress);
    }
}
