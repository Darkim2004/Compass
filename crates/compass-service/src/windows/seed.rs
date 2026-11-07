//! Full scans: seeding the index from NTFS enumeration or a filesystem walk.

use super::journal::{record_cursor_save, save_journal_cursors, VolumeJournal};
use super::metadata::entry_from_path;
use super::persistence::Persistence;
use super::scope::{path_eq, path_is_under, Scope};
use super::state::{FullScan, SharedState};
use super::volume::VolumeTree;
use crate::log;
use compass_core::{path_identity_key, Entry, SearchIndex};
use compass_windows::{enumerate_volume, query_usn_cursor, volume_root};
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
        state.begin_full_scan();
    }
    let mut seed = if ntfs_enabled {
        seed_ntfs(shared, scope)
    } else {
        // Walk order is kept, so results list in a stable order.
        match scope.walk(scope.roots) {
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
    let scan = FullScan {
        index: SearchIndex::new(seed.entries),
        warnings: seed.warnings,
        notices: seed.notices,
        complete: !seed.incomplete,
        rescan_reason,
        persist_error,
    };
    if let Ok(mut state) = shared.write() {
        state.finish_full_scan(scan);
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
        let metadata = match scope.walk(&volume_roots) {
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
fn publish_partial_volume(shared: &SharedState, volume_roots: &[PathBuf], named: &[Entry]) {
    let mut entries: Vec<Entry> = match shared.read() {
        Ok(state) => state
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
    let index = SearchIndex::new(entries);
    if let Ok(mut state) = shared.write() {
        state.publish_partial(index);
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
    match scope.walk(roots) {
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
            .active_entries()
            .map(|entry| entry.path.clone())
            .collect();
        paths.sort();
        assert_eq!(paths, vec!["C:\\fresh\\named.txt", "D:\\keep\\cached.txt"]);
        assert!(state.status().scan_in_progress);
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
        let (tree, named, _) = VolumeTree::from_snapshot(snapshot, |path| scope.contains(path));
        let named_count = named.len();
        step("tree + early-publish entries");
        drop(named);
        step("tree only (kept for live updates)");
        let walk = scope.walk(&roots).unwrap();
        step("+ metadata walk entries (transient)");
        let entries = walk.entries;
        let count = entries.len();
        let path_bytes: usize = entries.iter().map(|entry| entry.path.len()).sum();
        let name_bytes: usize = entries.iter().map(|entry| entry.name.len()).sum();
        let index = SearchIndex::new(entries);
        step("tree + search index (steady state)");
        {
            let dir = TempDir::new();
            let mut store = Store::open(dir.0.join("index.db")).unwrap();
            let copy: Vec<Entry> = index.active_entries().cloned().collect();
            store.save_entries(&copy).unwrap();
            drop(copy);
            step("+ open SQLite store after a full save");
        }

        let report = index.memory_report();
        let (tree_bytes, nodes, multi, extra) = tree.memory_estimate();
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
            "tree: {nodes} nodes ({multi} with extra names, {extra} extra names), about {:.1} MiB",
            mib(tree_bytes)
        );
        eprintln!(
            "index estimate {:.1} MiB over {} slots and {} heap blocks:",
            mib(report.total()),
            report.slots,
            report.allocations
        );
        for (label, bytes) in [
            ("Entry structs", report.entry_structs),
            ("path strings", report.path_strings),
            ("name strings", report.name_strings),
            ("path keys (B-tree)", report.path_keys),
            ("exact-name map", report.exact_names),
            ("trigram map", report.trigrams),
            ("active flags", report.active_flags),
        ] {
            eprintln!(
                "  {label:<20} {:>7.1} MiB  {:>5.1}%",
                mib(bytes),
                100.0 * bytes as f64 / report.total() as f64
            );
        }
        eprintln!(
            "  ({} distinct trigrams, {} postings, {:.1} per entry)",
            report.trigram_count,
            report.trigram_postings,
            report.trigram_postings as f64 / count as f64
        );
        drop((tree, index));
    }
}
