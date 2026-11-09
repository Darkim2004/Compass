# Benchmarks

Two kinds of measurement are recorded here: a synthetic search benchmark of
the in-memory index, and measurements of the installed service indexing a
real drive (see the last section).

The one-million-entry benchmark is an ignored Rust test in `compass-core`. Run
it from the repository root in release mode:

```powershell
$env:CARGO_HOME = "$PWD/.tools/cargo"
$env:RUSTUP_HOME = "$PWD/.tools/rustup"
$env:PATH = "$PWD/.tools/cargo/bin;$PWD/.tools/mingw64/bin;$env:PATH"
cargo test --offline -p compass-core --release benchmark_one_million_entries -- --ignored --nocapture
```

It builds one million records and reports build time, then measures 100 calls
for each of four searches. The report shows total hits and nearest-rank p95
latency (the 95th observation after sorting the 100 individual call times):

- **Exact:** case-insensitive exact filename lookup. Expected: 100 total hits.
- **Substring:** case-insensitive filename substring using a unique seven-digit
  sequence. Expected: 100 total hits.
- **Wildcard:** filename wildcard lookup for the same records. Expected: 100
  total hits.
- **Fuzzy short:** `x0O` with one allowed edit. The generated index includes
  200 short-name records across `x00` through `x99`; `x00` through `x09` each
  have two records, so the expected total is 2,000 hits.

The benchmark also prints an estimate of the index's retained payload
(`SearchIndex::memory_report`): array, name-arena and posting-list capacities
plus hash-table buckets and control bytes. Allocator overhead is excluded, so
it is not process memory; the measurements further down use a counting
allocator for that.

## Result after the index redesign (2026-11-09)

Release benchmark on the development machine (Windows 11, GNU toolchain), one
million generated records, run back to back with the previous index:

| Search | Total hits | p95 before | p95 after |
| --- | ---: | ---: | ---: |
| Exact | 100 | 9.70 µs | 44.80 µs |
| Substring | 100 | 81.70 µs | 32.90 µs |
| Wildcard | 100 | 70.35 ms | 57.31 ms |
| Fuzzy short | 2,000 | 54.29 ms | 44.59 ms |

Index build took 1.07 s (1.56 s before). The estimated payload fell from
436.3 MiB to **102.9 MiB**. Exact lookups lost their dedicated name map: they
now intersect trigram postings like substring queries, which is slower but
still well under a millisecond. Without skip points in the posting lists the
same lookup took 6.8 ms, because intersecting long lists decoded them whole.

## Result (2026-11-04)

Release benchmark on WSL Ubuntu, one million generated records:

| Search | Total hits | p95 |
| --- | ---: | ---: |
| Exact | 100 | 4.40 µs |
| Substring | 100 | 75.20 µs |
| Wildcard | 100 | 26.49 ms |
| Fuzzy short | 2,000 | 37.29 ms |

Index build took 1.78 s. The estimated retained payload is 436.3 MiB. An
earlier estimate was 523.8 MiB, above the 512 MiB target; removing the
redundant path lookup map brought the estimate below it. The estimate excludes
the allocator and map/tree metadata listed above, so it does not establish
that total process or service memory is under 512 MiB. Results vary by machine
and toolchain.

## Installed service, whole drive (2026-11-07)

Release build installed with the default configuration (every fixed drive) on
a disposable Windows 11 VM: 6 logical CPUs, 4.1 GiB RAM, one NTFS volume with
48 GiB in use. The index held **391,844 entries**. Times are wall-clock.

**Indexing**

| Measurement | Result |
| --- | --- |
| Names searchable (early MFT publish) | 2.0 s (349,306 names) |
| First full scan complete, metadata included | 31.6 s |
| Restart: cached results served / complete again | 0.8–1.2 s / 24–26 s |
| After a reboot: complete again | 39 s after boot (about 6 s of it loading the cached index from a cold disk) |
| Repeat full scan (rebuild, or journal replaced) | 36–38 s |
| `index.db` size | 135 MiB |

The early publish has about 42,000 fewer names than the finished scan. MFT
enumeration reports one name per file record, and most System32 files have a
second name (a hard link into WinSxS); those names arrive with the metadata
walk.

**Memory** (service process)

| State | Working set | Private |
| --- | ---: | ---: |
| Peak during the first scan | 499 MiB | 548 MiB |
| Idle after a fresh start | 350–370 MiB | 375–400 MiB |
| Idle after several in-process full scans (plateau, not growth) | 475 MiB | 505 MiB |

That is roughly 1 KiB per entry at idle. A drive with a million entries would
need on the order of 1–1.4 GiB, so memory was the main scale concern. The
redesign of 2026-11-09 brought this to about 400 bytes per entry of private
memory at idle; see [Memory after the redesign](#memory-after-the-redesign-2026-11-09).

**Searches** (median of 5 whole CLI round trips, including process start;
`compass --version` alone takes 5 ms)

| Query | Hits | Median |
| --- | ---: | ---: |
| `notepad` (substring) | 249 | 6 ms |
| `notepad.exe --exact` | 14 | 5 ms |
| `notpad --fuzzy` | 16 | 70 ms |
| `--ext exe --size '>10MiB'` | 91 | 64 ms |
| `--under C:\Windows\System32 --type any --limit 100` | 100 | 101 ms |
| `'*.dll'` | 65,311 | 295 ms |
| `--type any` (everything) | 391,844 | 1,469 ms |

**Live updates** through the USN journal (time from the last file operation
until the index reflects it)

| Change | Result |
| --- | --- |
| Create 10,000 files in 20 folders (2.6 s to create) | indexed 0.9 s later |
| Rename their parent folder (10,000 paths change) | 2.1 s |
| Rewrite 1,000 of them with a new size | 1.6 s |
| Delete all of them | 0.9 s |

Changes made *during* a full scan are applied when the scan finishes, so they
can lag by up to the scan time (about 36 s here); the index reports itself
incomplete meanwhile.

## Memory breakdown (2026-11-07)

`live_memory_breakdown`, an ignored test in `compass-service`, runs the NTFS
full-scan pipeline on a whole volume, one piece at a time. A counting global
allocator (test builds only) gives the exact live heap after each piece, and
`SearchIndex::memory_report()` splits the index by component. Run it alone,
from an elevated terminal:

```powershell
cargo test -p compass-service --release live_memory_breakdown -- --ignored --nocapture --test-threads=1
```

Same VM, after the hard-link fix. The volume now held a build tree as well:
421,140 MFT records and **463,695 entries**, with an average path of
133.7 bytes and an average name of 41.5 bytes.

| Step | Live heap | Change | Heap blocks | Private bytes |
| --- | ---: | ---: | ---: | ---: |
| MFT snapshot (transient) | 50.6 MiB | +50.6 | 421k | 61 MiB |
| Tree + early-publish entries | 162.5 MiB | +111.9 | 1.26M | 196 MiB |
| Tree only (kept for live updates) | 37.7 MiB | | 421k | 50 MiB |
| + metadata walk entries (transient) | 167.2 MiB | +129.5 | 1.35M | 196 MiB |
| **Tree + search index (steady state)** | **377.7 MiB** | +210.5 | 2.38M | 435 MiB |
| + SQLite store after a full save | 377.7 MiB | +0.0 | | 447 MiB |

The live heap at steady state is about 850 bytes per entry. On top of it the
allocator spends about 57 MiB (13%), roughly 24 bytes for each of the 2.4M
heap blocks. SQLite adds about 12 MiB outside the Rust heap (its page cache).
The installed service measured 506 MiB private at idle and peaked at 907 MiB
during its first scan (sampled every 0.5 s), when the old index, the
early-publish index, the walk results and the merge maps coexist.

Where the index's 335 MiB goes (estimate from capacities; the counting
allocator measured 340 MiB):

| Component | MiB | Share | What it is |
| --- | ---: | ---: | --- |
| Trigram map | 96.3 | 29% | 43,680 distinct trigrams; 18.1M posting entries, 39 per entry, as 4-byte slot IDs |
| Path keys (B-tree) | 80.4 | 24% | a second, folded copy of every path, keyed for identity and subtree ranges |
| Path strings | 59.1 | 18% | the full path of every entry |
| `Entry` structs | 52.0 | 16% | 104 bytes each (two `String`s, three 16-byte `Option`s, flags), plus spare vector capacity |
| Exact-name map | 28.3 | 8% | a third, folded copy of every name, with a posting list each |
| Name strings | 18.3 | 5% | the final path component, also a suffix of the path string |
| Active flags | 0.5 | 0% | one byte per slot |

The `VolumeTree` holds every MFT record of the volume, in scope or not:
421,140 nodes, about 35 MiB. No file had more than one name in the
enumeration, which confirms that `FSCTL_ENUM_USN_DATA` reports one name per
file.

For comparison, the Everything developer cites about 100 MB per million
indexed files (down to about 50 MB with optional sort indexes off). Everything
keeps only names and parent references in memory, never full paths.

## Memory after the redesign (2026-11-09)

The changes, in the order they were made:

1. **Scan pipeline.** Scan results go straight into the index being built
   instead of a path-keyed map and a list; the early publish takes ownership
   of the MFT names instead of copying them; the store loads into and saves
   from the index directly; compaction moves records instead of cloning
   them. Later, the MFT names and the metadata walk were streamed into their
   indexes, so neither list of `Entry` values exists any more.
2. **Compressed postings.** Trigram posting lists store delta-encoded slot
   IDs (1.5 bytes each instead of 4) with skip points for intersections. The
   exact-name map was dropped: exact queries use the trigram postings too.
3. **Component tree.** The index stores path components (parent, name in a
   shared arena) instead of full paths and their folded copies, with packed
   32-byte metadata slots; paths are rebuilt for results only. The
   `VolumeTree` moved its names into an arena too.

Same VM and volume as above, now with 422,498 MFT records and 465,653
entries (`live_memory_breakdown`):

| | Before | After |
| --- | ---: | ---: |
| Tree + search index, live heap | 377.7 MiB | **108.3 MiB** |
| Heap blocks | 2.38M | 57k |
| Private bytes of the test process | 435 MiB | 123 MiB |
| Index estimate | 335 MiB (723 B/entry) | 73.8 MiB (166 B/entry) |
| `VolumeTree` (tree only, live heap) | 37.7 MiB (421k blocks) | 34.5 MiB (26 blocks) |

Where the index's 73.8 MiB goes:

| Component | MiB | Share | What it is |
| --- | ---: | ---: | --- |
| Trigram postings | 25.5 | 35% | 43,793 trigrams, 18.2M postings (39 per entry) at 1.47 bytes each, skip points included |
| Names | 18.4 | 25% | each path component once (41 bytes on average) |
| Record slots | 14.2 | 19% | 32 bytes per entry: node, attributes, size, two timestamps |
| Nodes | 10.7 | 14% | 24 bytes per path component |
| Child lookup | 5.0 | 7% | hashbrown table of node IDs by parent and folded name |

The tree's live heap barely shrank because its hash map of 16-byte nodes
dominates, but its private bytes fell from 50 to 37 MiB once 421k separate
name allocations were gone.

`scan_pipeline_memory_peak` (ignored, no elevation needed) runs everything a
full scan does after enumeration (partial publish, metadata walk, merge,
persist, final index) on a real tree while the previous scan's index is
live, as after a restart:

| Tree | Entries | Peak above cached index and MFT names | Steady index |
| --- | ---: | ---: | ---: |
| `C:\Windows` (development machine), before | 318,362 | 304.3 MiB | 266.6 MiB |
| same, with the pipeline changes only | 318,341 | 216.1 MiB | 249.4 MiB |
| same, with the new index (before streaming) | 318,340 | 61.3 MiB | 66.4 MiB |
| whole `C:\` (VM), everything | 467,467 | 35.1 MiB | 74.0 MiB |

The `C:\Windows` steady index is 219 bytes per entry against 166 for the
whole drive: it was measured before the index started returning spare
capacity after a scan, which also accounts for the larger peak.

### Installed service

Release build installed with the default configuration on the same VM, all
of C: (about 468,000 entries), measured the same way as the whole-drive test
above (private bytes sampled every 0.5 s; searches are the median of 5 CLI
round trips):

| Measurement | 2026-11-07 | 2026-11-09 |
| --- | ---: | ---: |
| Entries | 391,844 | 468,072 |
| First scan: names searchable / complete | 2.0 s / 31.6 s | 2.1 s / 20.9 s |
| Peak private during the first scan | 907 MiB | **214 MiB** |
| Idle private after the first scan | 506 MiB | **184 MiB** (working set 132 MiB) |
| Restart: complete again / peak private | 24–26 s / not measured | 23 s / 232 MiB |
| Admin rebuild: complete / peak private | 36–38 s / not measured | 20 s / 325 MiB |
| Idle private after restart, rebuild, and bursts | 475–505 MiB | 184–195 MiB |

The live heap at idle is about 108 MiB (index and tree); the rest of the
private bytes is SQLite's cache and heap the allocator kept from the scan
peak. A rebuild peaks higher than the first scan because the live index
stays searchable while the new one is built.

| Query | Hits | 2026-11-07 | 2026-11-09 |
| --- | ---: | ---: | ---: |
| `notepad` | 269 | 6 ms | 6 ms |
| `notepad.exe --exact` | 14 | 5 ms | 5 ms |
| `notpad --fuzzy` | 16 | 70 ms | 56 ms |
| `--ext exe --size '>10MiB'` | 92 | 64 ms | 11 ms |
| `--under C:\Windows\System32 --type any --limit 100` | 100 | 101 ms | 11 ms |
| `'*.dll'` | 65,752 | 295 ms | 308 ms |
| `--type any` (everything) | 468,124 | 1,469 ms | 1,690 ms |

Hit counts are from the 2026-11-09 run. Limited searches now stop once they
have enough results; listing everything is slightly slower because every
path is rebuilt from its components.

Live updates matched the earlier run: a hard link added, written through its
second name and removed was reflected within 2 s each time; 10,000 creates,
the rename of their parent, 1,000 rewrites and the deletion were each
reflected within 2 s. `kernel32.dll` was found under all 14 of its names.
