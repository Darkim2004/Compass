# Benchmarks

Two kinds of measurement are recorded here: a synthetic search benchmark of
the in-memory index, and measurements of the installed service indexing a
real drive (see the last section). Command lines use the flag names in effect
since 2026-11-14, when `--ext` became `--type` and `--type` became `--kind`.
Command lines from before 2026-11-19 ran with that time's defaults, unranked
and not fuzzy: `compass notpad --fuzzy` then is `compass notpad --no-rank
--fuzzy` now.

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

## The hidden launcher on Linux (2026-12-29)

Issue #309: WebKit is made to drop its caches 10 s after the bar was hidden
([how it works](architecture/compass-ui-linux.md#memory-while-hidden)). Release
builds of 26747fe ("old") and of the change ("new"), on virtual machines without a
graphics card. "Private" is the anonymous memory of the launcher and WebKit's two
processes, "whole" their proportional share (PSS) with the libraries. One use is the
bar shown, four or five searches typed and deleted, and the bar hidden.

**In the desktop's own session**, started as at sign-in, new build, three uses:

| | Hidden, before | Hidden, after |
| --- | ---: | ---: |
| Fedora 45, Plasma, WebKitGTK 2.54.5: private (whole) | 371 MB (524) | 199 MB (350) |
| Ubuntu 24.04, GNOME, WebKitGTK 2.52.6: private (whole) | 361 MB (495) | 284 MB (417) |

The kernel counted no moment over the limit (`memory.events`) and no wait for memory.

**With more use** (Fedora, an X server without a screen, private memory; the package of 468bfc4, with the
limit set by a script before the change was written):

| Uses | Before | After |
| --- | ---: | ---: |
| 1 | 111 MB | 68 MB |
| 5 | 151 MB | 117 MB |
| 15 | 180 MB | 129 MB |
| 15, with llvmpipe | 385 MB | 257 MB |

The first three rows are with `softpipe`. The software renderer that is used otherwise, llvmpipe, keeps about 100 MB
of its own in WebKit's process, which a computer with a graphics card does not have. None was
measured. By itself the memory falls by 3 to 7 MB in 30 s.

**Showing the bar again** after 16.5 s hidden, two launchers of each build, five times each, never two at the same moment, from
the call to what the X server has (medians of the two):

| | Old | New |
| --- | ---: | ---: |
| First picture | 2, 2 ms | 2, 2 ms |
| Last change of the picture | 32, 39 ms | 46, 46 ms |
| First key to its final rows | 176, 176 ms | 180, 181 ms |

So the bar is complete about 10 ms later, less than one frame at 60 Hz. Between the first and the last
of the five the memory of the old launchers' cgroups grew from 273 to 315 MB and from 295 to 339 MB; that of the new
ones stayed between 216 and 236 MB.

`malloc_trim` in the launcher's own process takes 1.2 ms and brings its private memory from 34 to 24 MB.

## The Linux walk without paths (2026-12-24)

Issue #219: `walkdir` with one `symlink_metadata` by path for each entry
("old", a28d95e) against folders opened below the root's handle and entries
read on it ("new"). `scan_each` in a release build of each, on WSL 2 (kernel
6.6, ext4, Ryzen 5 7600X), over a generated tree of 260,463 entries: 20,001
folders 15 levels deep on average, 240,462 empty files. Seven runs of each,
alternated, after one to fill the cache.

| | Shortest | Median | Longest |
| --- | --- | --- | --- |
| old | 1,203 ms | 1,326 ms | 1,557 ms |
| new | 482 ms | 570 ms | 683 ms |

Every run of both gave the same rows, by a checksum over every field. The tree
is deeper than most: part of the gain is that a name is no longer looked up
through all the folders above it. Not measured: a cold cache, a network
mount and a shallow tree.

## Watching a tree on Linux (2026-12-24)

Issue #217: one inotify watch per folder
([how it works](architecture/compass-service/inotify.md)). Release builds on
WSL 2 (kernel 6.6, ext4, Ryzen 5 7600X), an otherwise idle machine, files in the
cache.

**A tree of 102,051 folders**, armed four times in each of three runs:

| | |
| --- | --- |
| Armed in | 1,241 to 1,276 ms |
| Closed in | 109 to 146 ms |
| Resident memory of the process | 4.7 MiB before, 23.1 to 23.4 MiB with the first watch |
| Processor time with nothing changing | 0.00 s in 10 s |
| Told to stop while arming | ended in 18 to 19 ms |

The memory is Compass's own table. The kernel's part, about 1 KiB a folder, is
not in it.

**Files written without end**, 3 s each: every writer overwrites a 4 KiB file of
its own.

| Writers | Pause between writes | Writes | The reader, of one core | Lost events |
| ---: | ---: | ---: | ---: | --- |
| 1 | none | 1.6 million | 87% | no |
| 2 | none | 3.3 million | 98% | no |
| 4 | none | 6.4 million | 100% | yes |
| 1 | 0.25 ms | 8,879 | 3.3% | no |
| 4 | 1 ms | 10,998 | 3.3% | no |

So it takes about two million writes a second to lose an event. The tree is then
watched anew and walked.

**A tree copied into a watched folder** (`cp -a`, four times): every new folder is
watched, listed and told.

| Copied | Took | Processor time of the reader | Lost events |
| --- | ---: | ---: | --- |
| `/usr/share`: 3,065 folders, 29,000 files | 3.1 s, the first time 8.1 s | 1.2 to 1.6 s | no |
| 2,042 empty folders | 0.6 s | 0.4 s | no |
| `/usr/include`: 131 folders, 2,674 files | 0.3 s, the first time 0.8 s | 0.1 s | no |

**Many files changed at once.** The time from the end of the change until a file
made after it is found by `compass`, with a foreground host. "Before" compares
every changed path with every other one to leave out those below another; "now"
looks its folders up.

| Change | Before | Now |
| --- | ---: | ---: |
| 20,000 files of one folder deleted | 8.6 s | 0.19 s |
| 20,000 files in 100 folders rewritten | 11.6 s | 0.24 s |
| 50,000 files of one folder deleted | not run | 0.18 s |
| 50,000 files in 250 folders rewritten | not run | 0.12 s |

One run each. Not measured: a cold cache, other file systems and kernels.

## Following a whole disk on Linux (2026-12-24)

Issue #220: one fanotify mark for the disk
([how it works](architecture/compass-service/fanotify.md)) against one inotify watch
per folder, the service's only way before. Release builds in a container on WSL 2
(kernel 6.6, ext4 in an image file, Ryzen 5 7600X); the two alternated, two rounds
each.

**A disk with a million files in 100,000 folders:**

| | inotify | fanotify |
| --- | ---: | ---: |
| Start until the index is complete, nothing in the cache | 27.1, 27.0 s | 26.7, 26.4 s |
| The same, everything in the cache | 4.8, 4.7 s | 3.3, 3.3 s |
| Resident memory of the service | 114 to 115 MiB | 102 to 103 MiB |
| Processor time with nothing changing, in 10 s | 0, 0 ms | 10, 0 ms |
| Processor time of the service for two million writes to one file | 3.28, 3.26 s | 0.01, 0.03 s |
| Each of those writes, for the writer (0.80 µs with no service) | 1.71, 1.71 µs | 1.70, 1.70 µs |
| `cp -a /usr/share` (29,000 entries) | 7.9, 8.0 s | 7.0, 6.9 s |
| Processor time of the service for that copy | 1.66, 1.68 s | 0.40, 0.38 s |

A cold start is the disk's time to list its folders, which both need. The kernel
keeps what a scan reads in its cache (1.5 GiB here, given back when memory is
needed); with inotify the watched folders cannot leave it.

The 15-minute walk that a disk followed whole does without is not in the table: on
this disk it is the scan again, 3 to 27 s.

**On Linux 5.10** (Debian 11 in a virtual machine, a debug build of the service) a
write costs 1.53 µs with the service stopped and 2.71 µs with it running.

A mark costs every writer on the disk that much, watched folder or not. It is about
1 µs for each system call that writes, whatever its size.

### btrfs (2026-12-25)

Issue #221: the same mark on a btrfs volume
([how it works](architecture/compass-service/fanotify.md#btrfs)), with
[snapshots](architecture/compass-service/mounts.md#btrfs-snapshots) of the indexed
subvolume left out. Release build, the same computer and container, one run of each
column. The subvolume holds 100,000 folders and 200,000 files, all in the cache.

| Snapshots | 0 | 50 | 1,000 | 50 |
| --- | ---: | ---: | ---: | ---: |
| Subvolumes mounted and indexed | 1 | 1 | 1 | 9 |
| Scan, the middle of three | 1.3 s | 1.5 s | 5.0 s | 1.6 s |
| Each of a million writes to one file, for the writer (2.98 µs with no service) | 3.97 µs | 3.98 µs | 3.96 µs | 8.09 µs |
| Processor time of the service for those writes | 0.34 s | 0.34 s | 0.35 s | 1.04 s |
| Processor time of the service for `cp -a /usr/share` (29,000 entries), twice | 0.60, 0.56 s | 0.59, 0.63 s | 1.03, 1.04 s | 1.23, 1.29 s |

- **A scan with 1,000 snapshots** takes longer because each name is compared with every
  snapshot. Snapper keeps some tens by default.
- **Each mounted subvolume has a mark on the whole volume**, and each mark costs every
  write on it about 0.6 µs, whichever subvolume the file is in.
- **What changes** was first compared with every snapshot too: the copy cost the service
  3.5 s with 1,000 snapshots. A set of their paths made it 1.0 s.

## Long ranked walks split over threads (2026-12-23)

Issue #186: a ranked search still walking after 1 ms, with at least 32,768
candidates left, shares the rest with up to three helper threads
([compass-core](architecture/compass-core.md#search)). `main` at a151bb6, the
change, and the change built without helpers (what a machine with two or three
logical processors runs), back to back in alternating order, on a copy of the
dev set's store (1,354,729 records), Ryzen 5 7600X (6 cores, 12 threads),
rustc 1.99.1, release build, `typing_bench --db`, ranked, limit 50. Medians of
the runs, ranges in brackets.

| Dev set, typing traces (six runs each) | `main` | Split | No helpers |
| --- | ---: | ---: | ---: |
| All searches, p50 | 1.51 (1.49 to 1.91) ms | 1.50 (1.47 to 1.54) ms | 1.52 (1.49 to 1.53) ms |
| p95 | 10.91 (10.76 to 11.51) ms | 5.07 (4.88 to 5.17) ms | 11.66 (11.57 to 11.70) ms |
| p99 | 16.42 (15.91 to 16.79) ms | 6.27 (6.06 to 6.58) ms | 15.98 (15.70 to 16.37) ms |
| One character, p50 / p95 | 7.50 / 15.21 ms | 3.41 / 5.46 ms | 7.55 / 15.79 ms |
| CPU cycles, each distinct query once | 2,360 M | 2,602 M | 2,351 M |

| Dev set, slow searches, p50 (three runs each) | `main` | Split | CPU cycles |
| --- | ---: | ---: | ---: |
| `micosoft edge` | 115.8 ms | 30.9 ms | +9% |
| `googel chrome` | 112.5 ms | 31.1 ms | +7% |
| `contrl panle` | 106.7 ms | 29.0 ms | +8% |
| `notpad exe` | 98.8 ms | 26.6 ms | +7% |
| `taks manager` | 85.8 ms | 23.2 ms | +4% |
| `zqxj wvut` (no match) | 63.7 ms | 17.6 ms | +4% |
| `microsoft e` | 41.0 ms | 12.3 ms | +8% |
| `report q3` | 40.9 ms | 11.6 ms | +10% |
| `qz` | 38.9 ms | 11.2 ms | +6% |
| `q3 v2` (no match) | 37.1 ms | 10.8 ms | +10% |
| `r` | 15.7 ms | 5.3 ms | +6% |
| `micro` | 11.1 ms | 4.3 ms | +15% |
| `*`, `*.p`, `*.d`, `sys` (short walks) | 2.4, 2.2, 5.6, 2.6 ms | 2.4, 2.2, 5.5, 2.5 ms | -5 to +1% |

Several searches at once in one process, sharing one lock with a writer that
applies 1,000 changed records every 20 ms, as the scanner does while it
replays (two runs of 1.8 s each; a scratch test, not committed; an earlier
run disturbed by other work on the machine is left out):

| Dev set, p95 | `main` | Split |
| --- | ---: | ---: |
| Typing with 5 ms between searches, 1 client: search / the writer's wait | 81 to 84 / 72 to 79 ms | 23 / 20 to 21 ms |
| The same, 4 clients | 85 to 86 / 78 to 100 ms | 30 to 39 / 30 to 42 ms |
| The same, 6 clients | 85 to 86 / 80 to 85 ms | 44 to 56 / 49 to 63 ms |
| Slow searches back to back, 1 client | 116 to 118 / 95 to 98 ms | 35 to 36 / 16 to 17 ms |
| The same, 4 clients | 184 to 193 / 140 to 217 ms | 105 to 108 / 72 to 75 ms |
| The same, 6 clients | 200 to 223 / 140 to 390 ms | 141 to 145 / 88 to 101 ms |

The test VM (6 virtual processors, so two helpers), both services at the same
time in foreground mode on its `C:` (528,116 entries), `typing_bench --pipe`,
three alternating runs each; the window with `bench.mjs` and a scratch copy
of its burst, two runs each:

| VM | `main` | Split |
| --- | ---: | ---: |
| Typing traces through the pipe, p50 | 1.41 to 1.42 ms | 1.32 to 1.39 ms |
| The same, p95 | 7.99 to 8.07 ms | 4.51 to 4.55 ms |
| `micosoft edge`, `contrl panle`, `googel chrome`, p50 | 57.5, 49.4, 47.7 ms | 20.8, 18.1, 17.5 ms |
| CPU time of the service, slow searches | 1.23 to 1.28 s | 1.22 to 1.39 s |
| New file to first result while 4 clients search, p50 (15 files) | 247 ms | 231 ms |
| Window, all keystrokes to paint, p50 / p95 | 15.5 to 15.6 / 29.5 to 31.6 ms | 15.4 / 17.0 to 18.4 ms |
| Burst of keystrokes 15 ms apart ending in `googel chrome`, last one to paint | 70 to 85 ms | 37 to 38 ms |
| The same ending in `contrl panle` | 100 to 101 ms | 38 to 39 ms |
| The same ending in `discord` | 9.7 to 10.7 ms | 9.5 to 9.8 ms |

- **Results:** the paths returned and their order are `main`'s for the 172
  queries of the traces and the slow searches, on the dev set and on the VM,
  and for six searches without a limit (taken back to back: the recency bonus
  follows the clock, so two runs of `main` seconds apart can already order
  `e`'s 823,243 rows differently).
- **What limits it:** `main` run in 1, 2, 4 and 6 processes at once takes 113,
  114, 116 and 126 ms for `googel chrome`, so memory does not hold back
  several walks at once on this machine. One, two, three and five helpers take
  61, 42, 31 and 22 ms. Three were kept: five would take half of this
  machine's threads for 9 ms more on the slowest searches.
- **Starting threads:** three scoped threads start and end in 0.18 ms (p95
  0.23). A pool would save that on searches of 3 to 30 ms, and needs a
  dependency or `unsafe` to lend it the index.
- **When to split:** 8,192 candidates left instead of 32,768 cost 5% more
  cycles with no clear gain; 65,536 lost part of the gain for one character
  (3.4 to 5.2 ms) and 131,072 most of it. Waiting 2 or 3 ms instead of 1 gave
  a p95 of 5.7 and 6.4 ms; 0.3 ms gave 5.0, no better, and starts threads for
  more searches.
- **Tried and dropped:** one equal part per thread took 43 to 74 ms on the
  five slowest where blocks take 24 to 31, since expensive names lie
  together; a floor shared by the threads changed no search by more than 5%.
- **Without helpers** the typing p95 is 0.75 ms higher than `main`'s: `micro`
  and `microsoft` take 0.7 ms more and `r` 0.6 ms, the rest is within the
  range of the runs. The cause was not found; re-reading the floor less often
  made no difference.
- **Without a limit** (the CLI's default) `googel chrome` goes from 114 to 31
  ms, `microsoft e` (115,489 results) from 163 to 88 ms and `e` (823,243)
  from 627 to 481 ms, since building the results stays on one thread. The
  process's peak private bytes, loading the store included, are 783.2 and
  783.7 MiB.

The variants, the gates, the runs without a limit and the counts of helpers
were measured on the experiment before the final code, with the same split.
Cycles are the whole process's (`QueryProcessCycleTime`). One window sample
of the change took 138 ms, in the first run only; `main`'s highest is 52 ms.
Not measured: processors with cores of different speeds, and a machine with
less than six logical processors.

## Posting lists found by position (2026-12-23)

Issue #195: the posting list of each key was an entry of a hash map, 64 bytes
in every bucket, used or not. The lists are now in a vector, found through a
table of 4-byte positions
([the search index](architecture/compass-core.md#searchindex-indexrs-postingsrs)).
`main` at 1c080d0, the change, and the sorted vector the issue proposed
(binary search, insertion in order; built for the comparison, not committed),
back to back, on a copy of the dev set's store (1,354,729 records, 50,820
keys), Ryzen 5 7600X, rustc 1.99.1, release build.

| Dev set (1,354,729 records) | `main` | By position | Sorted vector |
| --- | ---: | ---: | ---: |
| Index, exact heap | 150.44 MiB | 149.79 MiB | 149.48 MiB |
| Building the index from records in memory, 8 runs (sorted: 4) | 2.05 to 2.13 s | 1.87 to 2.12 s | 3.14 to 3.46 s |
| Loading the store (`typing_bench --db`) | 2.7 s | 2.4 to 2.5 s | 3.7 s |
| Typing traces, all 1,970 searches, p50 | 1.52 (1.51 to 1.59) ms | 1.56 (1.52 to 1.60) ms | 1.53 ms (one run) |
| The same, p95 | 11.24 (11.06 to 11.57) ms | 11.12 (11.07 to 11.34) ms | 11.13 ms |
| The same, p99 | 16.29 (16.20 to 17.03) ms | 16.34 (16.12 to 16.68) ms | 16.55 ms |
| 1,000 files whose names are all new keys, 8 batches | 2.0 to 8.5 ms | 2.5 to 6.2 ms | 52 to 712 ms |
| First new key after a trim | under 0.01 ms | 0.4 ms | 0.4 ms |
| Churn, batches of 1,000 records, rebuild: p50 / p99 / max | 1.01 to 1.05 / 1.89 to 2.07 / 11.2 to 11.4 ms | 0.82 to 0.89 / 1.75 to 1.90 / 10.7 to 11.5 ms | |
| The same, cache | 0.61 / 1.02 to 1.06 / 8.6 to 10.5 ms | 0.53 to 0.56 / 0.84 to 0.96 / 9.2 to 10.2 ms | |
| The same, saves | 0.28 to 0.29 / 0.48 to 0.49 / 8.1 to 9.9 ms | 0.26 / 0.44 to 0.45 / 7.8 to 8.1 ms | |
| Compactions, all three workloads | 277 to 363 ms | 270 to 373 ms | |

On the test VM's `C:`, through the real NTFS pipeline
(`live_memory_breakdown`, elevated, both builds at the same time):

| VM C: (528,141 entries, 59,198 keys) | `main` | By position |
| --- | ---: | ---: |
| Index, exact heap | 72.3 MiB | 68.5 MiB |
| Bytes per entry | 144 | 136 |
| Keys, lists and their table (`census`) | 20.04 MiB | 16.15 MiB |

- **Memory:** the saving depends on where the number of keys sits between two
  powers of two. The VM's is just past a doubling: 131,072 buckets of 65 bytes
  for 59,198 keys, so 3.9 MiB less, 5% of the index. The dev set's table was
  78% full: 0.65 MiB, 0.4%. Freshly trimmed, the new form is the smaller one at
  any number of keys. The price is one pause of about 0.4 ms at the first new
  key after a trim, when the vector grows by an eighth (0.39 MiB here); until
  the next trim it can hold more than a hash map with room left would.
- **The sorted vector** saves 0.31 MiB more on the dev set and costs too much:
  the build looks up a key for each of the 34.8 million postings, not only a
  few per query, and each new key moves the entries after it, under the
  index's write lock.
- **Unusual names:** a batch of 1,000 files with 16 random Chinese characters
  each adds about 15,700 keys. Batches in which the hash map did not grow take
  0.4 to 1.6 ms longer now, since the vector is copied as it grows; those in
  which it doubled took 4.8 to 8.5 ms and now take 3.7 to 6.2 ms, with a
  tracked peak of 1.3 to 1.5 MiB instead of 8.1 to 16.3 MiB. The times are
  those of `apply_changes`, not of the lock as the service holds it.
- **Searches:** the results of all 172 queries are identical in the three
  builds. The table gives the median (and range) of six runs of each build, in
  alternating pairs. The change's p50 is 0.04 ms higher, within the range of
  the runs; by length it is 0 to 4% higher (two characters: 4.99 against 5.13
  ms; six or seven: 0.90 against 0.94 ms), the ranges overlapping at every
  length, and p95 differs both ways. So a cost of that size is possible. An
  earlier block of four runs each had one slow run of the change: p50 1.51 to
  1.54 against 1.53 to 1.76 ms, p95 11.05 to 11.14 against 11.06 to 12.19 ms.

The builds, the batches of new names and the first new key were timed by a
scratch test (not committed); the churn rows and the compactions are
`tests/churn.rs`, two runs of each build. Not measured: the sorted vector
under churn and on the VM.

## Windows settings in the launcher (2026-12-23)

What the settings of issue #28 add to a keystroke. The same release build on
the test VM (build 22621, 829 settings, the installed service's index of
527,243 entries), with the `windows_settings` switch off, on, off, on, one
after the other; `ui/scripts/window/bench.mjs`, 244 keystrokes a run. Off,
the launcher neither reads nor scores them, as before the change.

| | Off | On |
| --- | --- | --- |
| Keystroke to paint, p50 | 15.4 to 15.5 ms | 15.5 ms |
| Keystroke to paint, p95 | 30.1 to 30.4 ms | 30.2 to 30.4 ms |
| 3 to 5 characters, p95 | 17.5 to 17.7 ms | 16.8 to 18.8 ms |
| 7 keystrokes 15 ms apart, first to final paint | 104 to 121 ms | 106 to 108 ms |
| Launcher process, private memory | 14.3 to 15.3 MB | 17.6 to 17.8 MB |

Reading them takes about 0.8 s on a development PC (1,051 settings, 3,148
names to resolve), once per launcher, on a thread of the lowest priority.

With the Control Panel's 234 tools and tasks as well (issue #232), in the
same way on the same VM:

| | Off | On |
| --- | --- | --- |
| Keystroke to paint, p50 | 15.5 to 16.0 ms | 15.7 to 16.0 ms |
| Keystroke to paint, p95 | 29.3 to 30.1 ms | 30.1 to 30.3 ms |
| 3 to 5 characters, p95 | 17.6 to 18.4 ms | 17.2 to 17.7 ms |
| Launcher process, private memory | 14.9 to 15.8 MB | 18.2 to 18.5 MB |

Listing them takes about 0.1 s, on the PC and on the VM, and 0.4 s and 0.9 s
the first time.

## Counting the index by drive for a status (2026-12-22)

Issue #41: a status counts the files and folders of each drive in one pass
over the index (`SearchIndex::count_under`), under the index's read lock,
rather than from counters kept up to date by every change. A walk of the
development machine's system drive (1,835,055 records), release build, in
process: one thread types launcher queries with 5 ms between them, one
applies a delta of one file added and one removed every 20 ms, and one, in
every other session, counts once a second. Sessions of 6 s, alternating. The
churned index is the same one after as many files were added and deleted as
it takes without a compaction (2,724,691 nodes).

| | Without | With a status each second |
| --- | ---: | ---: |
| Fresh index, searches p50 / p95 (2 sessions each) | 1.84 / 11.54 to 11.65 ms | 1.83 to 1.84 / 11.55 to 11.76 ms |
| Fresh, longest wait of a delta for the lock | 21.0 ms | 26.1 ms |
| Churned, searches p50 / p95 (7 sessions each) | 1.78 to 1.87 / 11.42 to 12.56 ms | 1.75 to 1.92 / 11.59 to 12.35 ms |
| Churned, longest wait of a delta for the lock | 22.4 ms | 26.1 ms |

- The count takes 6.7 to 6.9 ms on the fresh index and 9.8 to 10.1 ms on the
  churned one, the first after loading included.
- The searches' p95 with a status is inside the spread of the sessions
  without one. A delta waits behind a search anyway: the slowest search of
  the sessions without a status took 23.4 ms on the fresh index and 27.1 ms on
  the churned one, against the 26.1 ms that one delta in each waited with it.
  So the counts are not maintained incrementally.
- The program was a scratch example, not kept. The round trip through the
  pipe was not measured.

## Items opened from the launcher (2026-12-20)

Issue #65: the launcher names its remembered paths in the request's `also`,
and the service checks each against the request
([the search](architecture/compass-core.md#search)). The same copy of the
dev set's store (1,356,458 records), Ryzen 5 7600X, rustc 1.99.1, release
build, `typing_bench --db`, ranked, limit 50, now timing
`SearchIndex::find`. `--also N` names N paths spread over the index (every
20th result of an unranked `e`), as a launcher whose store is full sends
them whatever is typed. 0 and 500 paths interleaved, three runs each.

| Dev set (1,356,458 records) | No paths | 500 paths |
| --- | ---: | ---: |
| Typing traces, all searches (3,940), p50 / p95 | 1.54 to 1.58 / 10.77 to 10.89 ms | 1.79 to 2.00 / 11.23 to 11.63 ms |
| Their one-character keystrokes, p50 / p95 | 7.81 to 8.09 / 16.09 to 16.23 ms | 8.27 to 8.55 / 16.53 to 17.23 ms |
| `notepad.exe` (none of the paths admitted), p50, 200 rounds | 3.10 to 3.18 ms | 3.52 to 3.67 ms (1,000 paths: 3.73 to 3.89) |
| `e` (all 500 admitted, each becoming an entry), p50, 200 rounds | 4.64 to 4.65 ms | 5.07 to 5.25 ms (1,000 paths: 5.52 to 5.69) |

- **The service:** a path costs about 1 µs, admitted or not (a folded
  lookup of its slot, then the verify a candidate gets), so 500 add about
  0.4 to 0.6 ms to any search; the ranked walk is unchanged.
- **The launcher**, measured with a scratch test (not kept) on a full store
  (500 items, 8 picks each), 300 apps, 50 rows and 100 paths admitted:
  weighing the items for the query and their lifts 0.13 ms, packing `also`
  0.08 ms, the merge 0.32 ms against 0.24 ms for the same rows and apps with
  no lifts. Publishing the store after a record copies it in 0.13 ms.
- **Not measured:** the round trip through the pipe, since no running
  service of this build had a real index; the 500 paths add 58 KB of JSON
  to the request.

## Several words (2026-12-19)

Issue #27: a query of several words matches each word on its own, in any
order, with its own typo budget ([several words](architecture/compass-core.md#search)).
`main` at bd33573 and the change, back to back, on a copy of the dev set's
store (1,354,729 records), Ryzen 5 7600X, rustc 1.99.1, release build,
`typing_bench --db`, ranked, limit 50. The traces are the same 3,940
searches in both builds (20 rounds of each keystroke, three runs each,
interleaved), 420 of them with two words or more.

| Dev set (1,354,729 records) | `main` | Several words |
| --- | ---: | ---: |
| Typing traces, all searches, p50 / p95 | 2.74 to 2.83 / 11.32 to 11.44 ms | 1.55 to 1.60 / 12.00 to 12.06 ms |
| Their keystrokes with two words or more, p50 / p95 | | 0.17 to 0.18 / 16.4 to 16.8 ms |
| `visual code`, `control panel`, `con pan`, p50 | | 0.13, 0.23, 0.24 ms |
| `microsoft e` (about 115,000 matches), p50 | | 40.5 ms |
| `report q3` (a short word, no tier to fill the limit), p50 | | 40.6 ms |
| `q3 v2` (no trigram: every name read), p50 | | 36.3 ms |
| `zqxj wvut` (two typo words, no match), p50 | | 64.3 ms |
| `taks manager`, `notpad exe`, `contrl panle`, `googel chrome`, p50 | | 86.7, 100.4, 108.1, 115.7 ms |
| 50 keystrokes of 8 queries with a typo in the first word, p50 | | 41 above 20 ms, 40 above 50 ms, at most 118.6 ms |

- **Results:** every single-word search of the traces returns exactly what
  `main` returns, and with `--no-multi-word` every search does (the dumps
  are byte-identical when taken back to back; the recency bonus makes dumps
  taken far apart differ). No per-record state was added, so memory is
  unchanged.
- **Where the time goes:** words found as typed use their trigrams and are
  fast. A word that may hold a typo has no trigram candidates, so when the
  names holding every word as typed cannot fill the limit, the rest of the
  index is walked and each name needs a literal check per word, the word's
  class screen on the stored signature, and for 13 to 60% of names (what
  the screen admits for common letters) a prefix distance from every word
  start, which succeeds on 0.06 to 1% of them. Without the prefix distance
  the same walks take 41 to 48 ms; a name walk with literal checks alone,
  36 ms. The typing traces' `microsoft e` is the slowest keystroke (the
  traces' p99, 41 ms) because about 115,000 names contain both words and
  each is classified.
- **Kept, exact:** the ranking gives up on a name as soon as its class
  cannot beat the heap's floor and finds word occurrences with a substring
  search over the name folded once (`microsoft e` 98 to 41 ms); words with
  no typo budget are checked first (`report q3` 131 to 41 ms); a prefix
  distance stops at a start once it has read more characters absent from the
  word than its budget (`contrl panle` 134 to 108 ms, `notpad exe` 124 to
  100, `zqxj wvut` 77 to 64).
- **Tried and dropped:** every word's screen checked on the signature
  before the name is read, an optimistic stand-in for per-word trigram
  cursors (no cursor cost, the literal case ignored): 85 to 118 ms became 61
  to 98 ms (`zqxj wvut` 34), not worth threading cursors through the walk.
  A cut on characters outside the band of positions an alignment within
  budget allows: 3 to 4% slower. A free-start pass over the whole stem as a
  lower bound: no gain, and 25% slower on `micosoft edge`, because the
  bit-vector distance is bound by the latency of each column. A count of the
  word's character pairs present in the name: its bound, (m − 1) − 3k, is 0
  or less for every word of 4 to 7 characters at the default budgets. With
  the user, typo rules were kept as they are (no exact first letter, no
  required literal word) and no word-start index was added: the slow cases
  are a known limit ([ARCHITECTURE.md §9](ARCHITECTURE.md#9-known-limits-and-direction)).

## Posting lists in patched blocks (2026-12-18)

Issue #183: each posting list keeps its IDs in blocks of 64, packed at the
width that makes the block shortest, with the wider gaps as exceptions
(patched frame of reference; [the layout](architecture/compass-core.md#searchindex-indexrs-postingsrs)),
instead of one variable-length integer per ID. `main` at 3cf2915 and the
change, back to back, on a copy of the dev set's store (1,354,729 records),
Ryzen 5 7600X, rustc 1.99.1, release build.

**The choice of encoding.** Before the code changed, a scratch estimator (not
committed) encoded every list in each candidate layout, on the dev set and
on the test VM's `C:` (536,076 entries, through the real NTFS pipeline, in
scan order). Saved, of the whole index:

| Candidate | Dev set (index 163.7 MiB) | VM C: (index 79.1 MiB) |
| --- | ---: | ---: |
| Frame of reference, blocks of 64, no exceptions | 4.6 MiB (2.8%) | 2.1 MiB (2.6%) |
| Patched, blocks of 64 (this change) | 13.3 MiB (8.1%) | 6.0 MiB (7.6%) |
| Patched, 64, a block falling back to variable-length gaps when shorter | 13.7 MiB (8.4%) | 6.2 MiB (7.9%) |
| The same with blocks of 128 | 15.4 MiB (9.4%) | 6.9 MiB (8.7%) |

Without exceptions, one wide gap sets the width of the other 63, and the
block is longer than its variable-length gaps in 236,000 of the dev set's
530,499 blocks. No list was shorter as a bitmap than in the patched layout
with the fallback (the estimator's comparator). The literature on clustered
document IDs gives the same order (Pibiri and Venturini, *Techniques for
Inverted Index Compression*, 2020). The estimate of the implemented layout
equalled its encoded size on all 50,820 dev-set lists.

| Dev set (1,354,729 records) | `main` | Blocks of 64 | Blocks of 128 |
| --- | ---: | ---: | ---: |
| Posting lists, allocated (`census`) | 48.00 MiB | 34.71 MiB | 33.01 MiB |
| Whole index, allocated (`census`) | 163.73 MiB | 150.44 MiB | 148.74 MiB |
| Bytes per posting, skip points included | 1.32 | 0.92 | 0.87 |
| Typing traces, all 1,970 searches, p50 / p95 (`typing_bench --db`) | 2.64 to 2.86 / 11.04 to 11.16 ms | 2.52 to 2.92 / 10.26 to 10.97 ms | |
| Seek-heavy substring searches, p50 (`manifest`, `resource`, `ation`) | 1.67, 1.54, 0.78 ms | 0.96, 1.06, 0.69 ms | 0.95, 1.02, 0.68 ms |
| Long ranked typo (`microsfot-windows`, 15 trigrams), p50 | 8.18 to 8.28 ms | 8.27 to 8.41 ms | 8.56 to 8.73 ms |
| Loading the store | 2.5 to 2.6 s | 2.6 to 2.7 s | |

At blocks of 64, 31% of the dev set's 530,499 full blocks are width 0, with
their nonzero gaps stored as exceptions; all blocks hold 3.3 million
exceptions. Of the 30.65 MiB
the lists use, the packed gaps are 17.28 MiB, the exceptions 7.01, the skip
points 4.04, the unpacked last blocks 1.30 and the headers 1.01.

- **Searches:** three interleaved runs of each build. Every run of the
  typing traces returns the same results in both builds. Their slowest
  queries are `microsoft` and its prefixes (median 14.9 to 15.0 ms, now 11.3
  to 11.5) and `r` (15.5 to 15.9 ms, now 16.6 to 17.3, which puts the
  one-character p95 about 1 ms higher). Run alone, `r` is 1.2 ms faster
  instead (16.1 against 14.8 to 14.9 ms), so the queries before it decide
  that; it was not looked into further. The substring and typo searches were
  timed by a scratch program (not committed): ten unranked substrings whose
  every trigram list holds more than 32 IDs, so the intersection seeks,
  and four long ranked typos. The substrings are 0 to 43% faster, the typos
  0 to 5% slower; the 128 column comes from an earlier interleaved run of
  the same code with the other block size.
- **The block size:** blocks of 128 save 1.7 MiB more but make the long typo
  4 to 6% slower than `main` instead of 0 to 3%, so blocks are 64 (user
  decision: 128 only if search latency held). Decoding a block costs a
  fixed price whatever the target, so a seek that lands in a new block
  decodes 64 IDs (about 70 ns, where `main` decoded up to the target);
  seeks within the decoded block are cheaper than `main`'s (7.3 against
  10.1 ns, targets one past every fourth ID), and reading a whole list is
  1.0 ns per ID against 1.3.
- **The first version** was 30 to 60% slower on the same substrings, and its
  compactions twice as long: unpacking byte by byte, reading whole lists
  one ID at a time, packing a block bit by bit and searching every width.
  Unpacking whole words per width, reading whole lists through
  `Iterator::fold`, a seek that stays in the decoded block skipping the
  skip points, exception-free blocks of width 0 counted out, renumbering
  straight into blocks, an exact cost per width from suffix counts and a
  bitmask of the exceptions brought it here. Packing a block now takes 118 ns, against 90 ns
  for its 64 gaps as variable-length integers.

Compactions in the churn benchmark of [Index churn](#index-churn-2026-12-17),
unchanged, two runs of each build; each cell is the range over the
workload's 3 compactions, then the highest heap during one:

| | Rebuild | Cache | Saves |
| --- | ---: | ---: | ---: |
| Dev set, `main` | 261 to 273 ms, 403.1 MiB | 264 to 268 ms, 385.0 MiB | 243 to 255 ms, 383.1 MiB |
| Dev set, blocks of 64 | 301 to 327 ms, 382.9 MiB | 295 to 302 ms, 367.9 MiB | 273 to 293 ms, 364.3 MiB |
| Generated, `main` | 114 to 118 ms, 256.1 MiB | 121 to 125 ms, 247.4 MiB | 105 to 108 ms, 245.4 MiB |
| Generated, blocks of 64 | 142 to 145 ms, 247.1 MiB | 143 to 151 ms, 240.3 MiB | 130 to 136 ms, 237.1 MiB |

- **The pause:** 25 to 55 ms longer (about 15% on the dev set, 20 to 25%
  on the generated base), the price of packing every block again. Something
  else ran during one `main` run's dev-set cache and saves workloads
  (compactions of 401, 499 and 368 ms): those two cells give the other run.
  The trimmed base is 13.7 MiB lower on the dev set (180.0 to 166.3 MiB for
  the rebuild workload) and 4.6 MiB on the generated one, whose 5,288 keys
  have long, dense lists. The other batches' p50 and p99 are within about
  0.2 ms, except the dev-set rebuild's p99, 1.42 to 1.58 ms on `main` and
  1.90 to 2.15 ms with blocks of 64: a block is packed by the append that
  fills it.
- **On the test VM** (`live_memory_breakdown`, two runs of each build, the
  same drive): the index with its namespace and file-ID tables is 73.0 MiB
  for 536,153 entries, against 79.1 MiB on `main` (143 bytes per entry
  instead of 155); the postings are 20.2 MiB instead of 26.2 (27.6% of the
  index instead of 33.2%), the process's private bytes at rest 91.4 to 91.5
  MiB instead of 99.9 to 100.2, and its peak during the scan 163.4 instead
  of 176.8 MiB. 37% of that drive's blocks are width 0.
- **Replay:** the postings are rebuilt when an index is loaded and never
  stored, so the store, the resume format and replay are unchanged; replay
  reaches the lists only by appending to them. The elevated live tests
  (`live_ntfs_*`, `live_journal_buffer_can_end_inside_a_rename`,
  `live_hard_links_survive_journal_replay`, `live_resume_*`,
  `live_a_failed_journal_*`) passed on the VM; a resumed index was not
  compared with a rebuilt one.

## Narrower record slots (2026-12-17)

Issue #184: a record slot keeps its size and two times in 32 bits each, with
the values that do not fit in a side table keyed by slot, and shrinks from 32
to 20 bytes. `main` at 346d844 and the change, back to back, on a copy of the
dev set's store (1,354,729 records, written by `examples/walk_save.rs`), same
machine (Ryzen 5 7600X, rustc 1.99.1, release build), two runs each. The
store holds 14 values that do not fit, all sizes of 4 GiB or more; no time
falls before 1970 or after 2106.

| Dev set (1,354,729 records) | `main` | Narrower slots |
| --- | ---: | ---: |
| Record slots, with the stem signatures (`census`) | 46.51 MiB | 31.01 MiB |
| Whole index (`memory_report`) | 179.24 MiB | 163.73 MiB |
| Typing traces, all 1,970 searches, p50 / p95 (`typing_bench --db`) | 2.63 to 2.68 / 11.06 to 11.51 ms | 2.67 to 2.74 / 10.99 to 11.19 ms |
| One-character searches, p50 | 8.13 to 8.22 ms | 7.54 to 7.61 ms |
| Filter only, `size >1GiB` (48 hits), p50 | 4.14 to 4.24 ms | 4.11 to 4.18 ms |
| Filter only, `created <2000-01-01` (52 hits), p50 | 3.85 to 3.91 ms | 4.19 to 4.32 ms |
| Filter only, `modified >=2026-12-01` (163,266 hits), p50 | 66.9 to 68.5 ms | 68.5 to 69.3 ms |
| `size >1MiB` and `modified >=2025-01-01` (23,933 hits), p50 | 14.2 to 15.0 ms | 13.2 to 14.0 ms |

- **Memory:** 15.5 MiB less, 12 bytes a record (8.7% of the index); the side
  table is 14 entries. On the test VM's drive, through the real NTFS pipeline
  (`live_memory_breakdown`, the change only), the index with its namespace
  and file-ID tables is 78.6 MiB for 531,968 entries: 155 bytes per entry,
  against 168 in the census of 2026-12-15 below (526,081 entries).
- **Searches:** broadly comparable, with small changes both ways. The typing
  traces return the same results; their overall p50 is 0.04 to 0.06 ms
  higher, their p95 0.5 ms lower in one run and 0.1 ms higher in the other,
  and one-character queries are 7 to 8% faster. The filter-only passes were
  timed by a scratch program calling `SearchIndex::search` over the loaded
  store (not committed), and every pass returns the same number of results
  in both builds. The combined size and
  date pass is 0.9 to 1 ms faster, the size pass equal, and the
  modification-date pass (163,266 results) 2.3 ms slower in one run and equal
  in the other. The clear cost is a creation-date filter alone, 0.3 to 0.4 ms
  (9%) slower over the 1.35M records; not worth another encoding or query
  path. A first version read the slot again for each filtered value and was
  0.5 ms slower on the size filter too; decoding from the slot `verify`
  already holds removed that.
- **Replay on a real volume:** on the test VM, the installed service watched
  a folder of sparse files of 5 to 9 GiB, files of 4,294,967,293 and
  4,294,967,294 bytes and files created in 1960 and modified in 2200. Files
  were shrunk below 4 GiB, grown past it, renamed, re-dated and created,
  first while it ran and then while it was stopped (resumed from the saved
  index and replayed). After each round, every file's size and times equalled
  the disk's, the size and date filters returned the expected files, and
  the listing equalled the one after `compass index rebuild` in every size
  and time. The listings differed only in the attributes of a file created
  and made sparse in one journal batch; `main` gives the same difference
  (issue #199).

## Postings renumbered in compaction (2026-12-17)

Issue #196: compaction renumbers each posting list (decodes it, drops the
freed slots, maps the rest to their new numbers and encodes it again) instead
of rebuilding every list from the names, and a namespace move that changes a
record's folded name gives the record a new slot, so that renumbering gives
the lists a rebuild would. Measured with the churn benchmark of the next
section, unchanged: `main` at ca994da and the change, back to back, on the
same two bases and machine (Ryzen 5 7600X, rustc 1.99.1, release build). Each
cell is the range over the workload's 3 compactions; the heap in MiB, with
the ratio to the trimmed base:

| Dev set (1,354,729 records) | Rebuild | Cache | Saves |
| --- | ---: | ---: | ---: |
| Compaction, rebuilt from the names | 1,142 to 1,176 ms | 1,156 to 1,168 ms | 1,132 to 1,191 ms |
| Compaction, renumbered | 268 to 290 ms | 275 to 276 ms | 247 to 252 ms |
| Highest during a compaction, rebuilt | 471.2 (2.40x) | 449.1 (2.30x) | 432.5 (2.22x) |
| Highest during a compaction, renumbered | 444.6 (2.27x) | 426.8 (2.19x) | 424.9 (2.18x) |

| Generated (1,000,000 records) | Rebuild | Cache | Saves |
| --- | ---: | ---: | ---: |
| Compaction, rebuilt from the names | 453 to 470 ms | 481 to 488 ms | 471 to 476 ms |
| Compaction, renumbered | 122 to 129 ms | 128 ms | 110 to 119 ms |
| Highest during a compaction, rebuilt | 304.1 (2.55x) | 286.8 (2.42x) | 286.0 (2.43x) |
| Highest during a compaction, renumbered | 286.8 (2.40x) | 278.6 (2.35x) | 276.7 (2.35x) |

- **The pause:** about 880 ms shorter on the dev set (76%) and 350 ms on
  the generated base (74%). The timing run of the next section put the
  other phases of a dev-set compaction at about 130 ms; the renumbering
  itself was not timed.
- **Memory:** after each compaction the two builds hold the same records,
  slots, nodes, trigram keys and heap. The base and the highest heap after a
  batch are those of the next section's tables. The other batches' p50 and
  p99 differ by at most 0.13 ms between the two builds, and the slowest of
  them by at most 1 ms. The peak during a compaction is 8 to 27 MiB lower.
  Which step sets either peak was not measured. A first ordering, which
  built the table of old to new slot numbers (4 bytes per old slot) while the
  old and new vectors coexisted, paused as long but peaked 6 to 8 MiB above
  the rebuild, so the table is built and dropped first.
- **Not measured:** namespace moves (no workload moves a folder; each moved
  folder with a record now leaves one more freed slot), compactions set off
  by name garbage, and an in-place rewrite of the lists' bytes, which would
  save one allocation per list.

## Index churn (2026-12-17)

Issue #188: how much memory the index holds under sustained churn, and how
often and for how long compaction holds the write lock. The ignored test
`crates/compass-core/tests/churn.rs`
([DEVELOPMENT.md](../DEVELOPMENT.md#ignored-manual-tests)) drives an index
the way journal replay does: for each record the namespace call
(`add_name`, `remove_file`, `remove_name`), and for each batch of 1,000
records one `apply_changes`, with the batch's upserts merged by path
identity as the service's delta merges them (a removal cancels an upsert
queued for the same path). The index is registered as a volume, and every
record has a file ID. The heap is the bytes requested above a baseline,
counted by a global allocator in the test binary (a reallocation counts its
net change), so allocator overhead is left out. It covers the whole
process, the batch's own records included. A batch whose heap falls by more
than 4 MiB is taken as a compaction, and its time is that of the whole
`apply_changes` call. On the two runs published here, a temporary marker at
the entry of `compact` (not committed) agreed with this rule: 9 compactions
on each base, each in the batch the rule flagged.

Each workload starts from a fresh base, trimmed as a scan leaves it, with a
cohort of 50,000 files. It runs until 3 compactions, and the rebuild then
finishes the cycle under way:

- **Rebuild:** a build tree of 500 folders of 100 files with hashed names,
  deleted (the files, then their folders) and created again with the same
  names.
- **Cache:** a folder of 50,000 files with unique 16-hex-digit names. Each
  step creates one file and deletes the oldest.
- **Saves:** 50,000 documents in 100 folders. Each save creates
  `name.tmp`, deletes the document and renames the temporary file over it.
  A save is 4 records, so a batch of 1,000 never splits one.

Two bases: generated (1,000,000 records in folders of 20 files, named from
16 words and 8 extensions, so at most 5,288 trigram keys), and the
development machine's usual set (1,354,729 records saved by
`examples/walk_save.rs`: real names with synthetic file IDs, 50,820 trigram
keys). Ryzen 5 7600X, 32 GB, rustc 1.99.1, release build, the two bases
back to back. An earlier run of each, which counted a reallocation's old
and new sizes together, gave the same heap figures and times within 3%.
Heap in MiB, with the ratio to the base:

| Dev set | Rebuild | Cache | Saves |
| --- | ---: | ---: | ---: |
| Records replayed | 4.14 M | 4.22 M | 8.43 M |
| Records between compactions | 1.34 to 1.40 M | 1.41 M | 2.81 M |
| Base, trimmed | 196.1 | 195.3 | 194.6 |
| Highest after a batch | 323.7 (1.65x) | 305.1 (1.56x) | 285.7 (1.47x) |
| Highest during a compaction | 471.2 (2.40x) | 449.1 (2.30x) | 432.5 (2.22x) |
| Compaction | 1,115 to 1,160 ms | 1,136 to 1,144 ms | 1,129 to 1,159 ms |
| Other batches, p50 / p99 / max | 0.90 / 1.59 / 14.7 ms | 0.57 / 0.86 / 11.6 ms | 0.27 / 0.36 / 8.8 ms |

| Generated | Rebuild | Cache | Saves |
| --- | ---: | ---: | ---: |
| Base, trimmed | 119.4 | 118.6 | 117.5 |
| Highest after a batch | 209.1 (1.75x) | 191.7 (1.62x) | 188.8 (1.61x) |
| Highest during a compaction | 304.1 (2.55x) | 286.8 (2.42x) | 286.0 (2.43x) |
| Compaction | 441 to 444 ms | 470 to 475 ms | 464 to 472 ms |
| Other batches, p50 / p99 / max | 0.92 / 1.63 / 12.2 ms | 0.53 / 0.82 / 6.5 ms | 0.25 / 0.37 / 9.4 ms |

- **When compaction runs:** when the garbage (freed slots plus pruned
  nodes) reaches the number of live records. A replaced file leaves one of
  each, so compaction runs after about half as many replaced files as there
  are records: about 700,000 on the dev set.
- **Where the time goes:** in one earlier run with timing added to
  `compact` (not committed), the dev set's rebuild spent 1.00 to 1.03 s of
  its 1.12 to 1.16 s rebuilding the postings from the names. The other
  phases were renumbering nodes and names (18 ms), slots and file IDs
  (25 ms), the child lookup (57 to 68 ms) and trimming (17 to 19 ms).
- **One `remove_under` pass:** the test also removes, 5 times, a folder of
  1,011 records while its children are still listed, so `apply_changes`
  makes its pass over every node. The call took 3.6 to 3.8 ms over 1.36 M
  nodes and 2.4 to 2.5 ms over 1.0 M. The children keep their file IDs, so
  their nodes stay, and about 5,000 nodes accumulate over the 5 runs.

What the figures show, for these workloads:

- **Memory:** between compactions the heap reaches 1.5 to 1.65 times the
  trimmed index (1.6 to 1.75 times on the generated base), not twice.
  During a compaction it reaches 2.2 to 2.4 times for about a second. Which
  step sets that peak was not measured.
- **Thresholds:** unchanged. The phases whose work grows with the garbage
  (renumbering nodes, names and slots, about 45 ms) are a small share of
  the pause; the postings rebuild over the live records takes about 1.0 s.
  A lower ratio of garbage to live records would lower the high point
  between compactions, but would bring pauses of about the same length more
  often. The name-garbage threshold was not exercised.
- **The pause:** `apply_changes` takes 1.15 s on 1.4 M records, and holds
  the write lock throughout, so a search, which needs the read lock, waits
  for it. Almost all of it is the postings rebuild, which folds
  every name again, although compaction keeps the slots in order.
  Renumbering the postings instead is left to a follow-up, which has to
  show that the result is the same and measure the time saved (done since:
  see [Postings renumbered in compaction](#postings-renumbered-in-compaction-2026-12-17)).
- **Growth by an eighth:** no cap was compared. The slowest batch without a
  compaction, which includes the reallocations of the large vectors, took
  14.7 ms, so nothing here asks for one.
- **Lazy subtree invalidation:** the pass above is the cost it would
  address in this case. Moving a directory (the namespace move, then
  clearing its records) was not measured.

Not measured: compactions set off by name garbage (no workload respells a
name in place or moves a directory); how long the service holds the lock
beyond `apply_changes`, and how long readers wait; allocator overhead and
process memory; the record stream of a real journal (the test reproduces
the index calls replay makes, not their mix). Three compactions per
workload are a sample, not a tail.

## Name repetition and memory per part (2026-12-15)

Issue #180: how often names repeat in the index and where its memory goes,
to decide which of #178's directions are worth doing.
`SearchIndex::census`
([compass-core.md](architecture/compass-core.md#searchindex-indexrs-postingsrs))
counted four indexes, on the commit that added it:

- **VM C:** (the VM's whole system volume), through the real NTFS pipeline
  (`live_memory_breakdown`, elevated), so with files known by ID and the
  garbage a scan leaves. The checkpoint holds more than in November (old
  build scratch in a work folder).
- **Dev set**: the development machine's usual set (the user profile, both
  program folders, `ProgramData` and `Windows`), saved by
  `examples/walk_save.rs` and loaded by `saved_index_census`.
- **Dev folder**: the development machine's folder of projects, the same way:
  this repository with its build output, toolchain and cargo registry, and a
  few other projects. Rust-heavy; it has 3 small `node_modules` folders.
- **npm tree**: seven starters (Vite with React, Next.js, Angular,
  Docusaurus, Vue, SvelteKit, Astro), each with its own `npm install`, on
  the VM: 169 `node_modules` folders, the same way.

A store holds paths only and loads in key order: those three indexes have no
file IDs and no garbage, and their slot order (so their delta widths) is not
a scan's.

| | VM C: | Dev set | Dev folder | npm tree |
| --- | ---: | ---: | ---: | ---: |
| Entries | 526,081 | 1,356,458 | 363,598 | 98,063 |
| Index, allocated | 84.1 MiB | 179.5 MiB | 51.7 MiB | 10.9 MiB |
| Bytes per entry | 168 | 139 | 149 | 117 |
| Name arena | 14.0 MiB | 33.4 MiB | 8.6 MiB | 1.3 MiB |
| Average name | 28.0 bytes | 25.8 bytes | 24.9 bytes | 13.8 bytes |
| Distinct spellings | 216,324 | 755,319 | 225,758 | 34,714 |
| Names per spelling | 2.43 | 1.80 | 1.61 | 2.82 |
| Repeated name bytes, of the arena's | 5.68 MiB (40.5%) | 9.37 MiB (28.0%) | 2.87 MiB (33.2%) | 0.72 MiB (55.9%) |
| The same, of the index | 6.8% | 5.2% | 5.5% | 6.6% |
| Table of the distinct spellings | 1.25 MiB | 5.00 MiB | 1.25 MiB | 0.31 MiB |
| Postings with one ID per distinct folded name, against now | 59.4% | 71.8% | 67.0% | 43.6% |
| Hash tables, allocated beyond their entries | 10.7 MiB (12.7%) | 5.8 MiB (3.2%) | 1.7 MiB (3.3%) | 0.6 MiB (5.1%) |

The arena holds the names of the live nodes, the searchable names are those
of the live slots; they differ only by the few namespace nodes without a
record and the odd names (526,093 against 526,081 on the VM). Folding merges
few spellings: 216,313 distinct searchable spellings fold to 214,550 on the
VM, 755,319 to 752,923 in the dev set. The table of the distinct spellings is
what an ID-only hashbrown table of them takes at the end, not the peak of a
load that builds one. Table sizes are estimated from each table's capacity,
as `memory_report` does: right for these freshly trimmed indexes, but after
removals hashbrown's capacity can fall while its buckets stay allocated, so
they are not fit to tune churn by.

Where the VM's index goes (MiB; live is what live entries use, occupied what
the vectors and lists hold, allocated their capacity and the tables'
buckets):

| Part | Live | Occupied | Allocated |
| --- | ---: | ---: | ---: |
| Nodes | 16.06 | 16.06 | 16.06 |
| Record slots | 18.06 | 18.06 | 18.06 |
| Name arena | 14.04 | 14.04 | 14.04 |
| Child lookup | 2.01 | 2.01 | 5.00 |
| File ID lookup | 1.82 | 1.82 | 5.00 |
| Postings | not attributed | 21.47 | 25.98 |

- **Garbage after a scan:** none. No pruned node, freed slot or unreferenced
  name byte on the VM after the whole pipeline, and the vectors are trimmed
  to size, so the only spare capacity is in the hash tables.
- **Hash tables:** hashbrown keeps a power of two of buckets, at most 7/8
  full, plus a control byte each, so a table just past a threshold has about
  half its buckets empty. On the VM the child and file-ID tables (526,093 and
  476,718 entries, past 458,752) take 5.0 MiB each for about 2 MiB of IDs,
  and the trigram map (59,219 keys, past 57,344) has 131,072 buckets of
  65 bytes, 8.1 MiB for 3.6 MiB of entries: 10.7 MiB beyond the entries in
  all. Part of it is the control bytes and the load-factor reserve any
  hashbrown table needs, so not all of it could be recovered. The share
  depends on where each table sits between two powers of two, so it moves in
  steps as the index grows; the other indexes have no file-ID table, and
  their trigram maps are fuller.
- **Postings:** on the VM 85% of the deltas take one byte, 14% two and 1%
  three (the dev set 81, 18 and 1%; the dev folder, with many hashed build
  file names, 60, 39 and 1%); skip points are 6 to 9% of the list bytes.
  Most of the bytes are in lists of 256 to 65,535 postings (the VM: 14.9 of
  17.9 MiB), and no list reaches 262,144.

What the figures decide:

- **#181 (share repeated names in the arena):** the repeated bytes are the
  most it can save: 5 to 7% of the index on these four corpora (5.7 MiB on
  the VM, 9.4 MiB on the dev set), and only if the shared arena is also
  allocated to size. Building it takes a table of the distinct spellings
  (0.3 to 5 MiB at the end) and, depending on how it is built, a second arena
  for a while; the peak is for the implementation to measure. Repetitive
  trees repeat more (56% in the npm tree) but have short names, so the share
  of the index stays in that range.
- **#182 (name-level postings):** one ID per distinct folded name would mean
  28 to 56% fewer postings by count. Their encoded size and the mapping from
  names to slots are not measured; the count justifies a prototype at most.
- **#178 direction 4 (file-ID lookups):** the table takes 5.0 MiB on the VM
  for 476,718 files. Whether a vector indexed by record number would be
  smaller depends on how densely each volume uses its record numbers, which
  was not measured.
- **#178 direction 5 (slack and garbage):** a scan leaves no garbage and no
  vector slack; the hash tables are the only memory beyond the entries, 3 to
  13% of the index, partly unavoidable. Garbage under churn was not
  measured.

## The CI installer job (2026-12-14)

The `installer` job set the length of a CI run: 14 min 12 s on `main` (run
49372923995, image windows-2025-vs2026 20261207, 4 vCPU), of which 10 min
14 s built the setup with no cache and 2 min 40 s waited for three first scans
of the setup tests' fixture, a folder on the runner's system drive. Issue #175
gave the job a cache of its release dependencies (the release workflow still
restores no Rust build cache), compiled `compass-ui` in 16 codegen units
instead of one (the service and the CLI keep one), and moved the fixture to a
64 MB NTFS VHDX of its own.

`build-installer.ps1` on the development machine (12 logical processors),
`main` and the branch back to back, each from an empty target directory, then
again with the workspace crates removed, as a cache restore leaves them:

| | Before | After |
| --- | ---: | ---: |
| From scratch | 223 s | 145 s |
| Dependencies built | 153 s | 100 s |
| `tauri build`'s cargo step, from scratch | 160 s | 88 s |
| `tauri build`'s cargo step, dependencies built | 111 s | 59 s |
| `compass-ui.exe` | 17.27 MB | 18.25 MB |
| Setup program | 7.58 MB | 7.73 MB |
| First scan of the fixture, VM (setup-test.ps1) | 7.9 s | 0 to 0.3 s |
| First scan of the fixture, CI runner | 52 to 54 s | pending (pull request run) |
| CI installer job, no cache | 14 min 12 s | pending (pull request run) |
| CI installer job, cache restored | | pending (after the merge) |

The scan on the VHDX enumerates 11 MFT records and finishes in 3.2 ms; the
service creates the volume's change journal there (`scan.journal_created`, 1
MiB: NTFS caps it on so small a volume), and both setup tests' resume checks
pass. The CLI and the service are byte for byte the same size; `compass-ui`'s
16 units cost 0.98 MB (5.6 %).

**Launcher, one codegen unit against 16** (VM, `bench.mjs` and `memory.ps1`
on the fixture host, A B A B): keystroke to paint p50 31.1 to 31.2 ms and p95
31.9 to 32.1 ms in all four runs, a burst of 7 keystrokes 119 to 123 ms from
the first to the final paint, and the same memory (launcher 7.1 to 9.0 MB
private, the tree 160 to 164 MB). The window is frame-bound on the VM, so
this rules out a regression the user could see, not a difference in the
launcher's own code.

**Not changed:** 52 crates are still compiled twice, about a minute on the
runner. `tauri build` resolves `compass-ui`'s features (serde `rc`,
serde_json `raw_value`, more windows-sys features), which differ from the CLI's
and the service's, and the two builds cannot be one: `compass-ui`'s build
script copies the sidecars, which must exist first. Workspace-wide feature
unification is nightly-only.

## The CLI ranked and fuzzy by default (2026-11-19)

Issue #34 made the CLI's searches ranked, and fuzzy where fuzzy applies
(`input::fuzzy_by_default`), instead of unranked and not fuzzy. The search
code did not change, so both defaults are measured in the same run:
`benchmark_one_million_entries` prints each case with the old and the new
default. Local release run on 1M synthetic entries, p95 of 10 calls, no
limit unless stated:

| Search | Matches | Old default (unranked) | New default (ranked, fuzzy) |
| --- | ---: | ---: | ---: |
| `document-0900` | 999 | 0.37 ms | 42.0 ms |
| `documnet-0900123` (a typo) | 0 / 59 | 6 µs | 5.7 ms |
| `doc` | 999,800 | 226 ms | 348 ms |
| `doc --limit 20` | 20 | 1.9 ms | 68.4 ms |
| `--type txt` (no query, not fuzzy) | 1,000,000 | 233 ms | 341 ms |

A ranked search visits every match and a ranked fuzzy one also counts the
shared trigrams of its candidates, so a selective query costs tens of
milliseconds instead of under one, and `--limit` no longer stops the search
early. These costs are the launcher's for every keystroke (§ "Ranked search"
below). A search returning a million paths is dominated by building them
either way, and is about 50% slower ranked. `--no-rank` keeps the old cost.

## Hard links named outside the roots (2026-11-18)

Issue #37: a full scan now also reads the volume's file layout
(`FSCTL_QUERY_FILE_LAYOUT` with names), so that a file whose other names
are all outside the roots is read from its own record. Measured on the test
VM (Windows 11, 6 logical processors, 3.3 GiB, the C: volume with 476,000
MFT records), installed service, release builds of `main` and of the change,
back to back, with each configuration run as `main`, change, change, `main`.

The two enumerations alone (a standalone program, four alternating runs, 1
MiB buffers):

| Pass over the MFT | Time | Names | Peak private |
| --- | ---: | ---: | ---: |
| `FSCTL_ENUM_USN_DATA` | 787-815 ms | 476,161, one per file | 124 MiB |
| `FSCTL_QUERY_FILE_LAYOUT` with names | 917-971 ms | 815,026: 284,541 DOS aliases, 91,767 names of 37,461 files with several | 160 MiB |

The program keeps every name; the service keeps only the 91,767 names of
files with several. The buffer size (64 KiB to 4 MiB) changes nothing. The
enumeration always reported a file's first name and never a second one.

Full scans (the first scan after installing, and `compass index rebuild`):

| Roots | Build | Names searchable | First scan | Rebuild | Peak private |
| --- | --- | ---: | ---: | ---: | ---: |
| whole drive, 530,600 entries | `main` | 2.63 s | 11.30 s | 10.18-10.20 s | 217 MiB |
| | change | 2.55-2.62 s | 11.46-11.49 s | 10.03-10.28 s | 229 MiB |
| `C:\Windows\System32`, `C:\Users`, 120,700 entries | `main` | 1.87 s | 5.18-5.24 s | 4.46-4.47 s | 147-149 MiB |
| | change | 1.82-1.83 s | 5.39-5.46 s | 4.76 s | 157-159 MiB |

(`main`'s first whole-drive run, 23.5 s with a cold file cache, is left out.)
The layout pass takes 0.85-0.95 s on its own thread while the walk runs. On a
whole drive the walk takes 5 s and hides it; with smaller roots the walk
takes 0.7 s and the scan waits about 0.3 s for it. Peak memory rises by about
10 MiB, the names held until they are adopted. With the smaller roots the
change finds 20 more files with several names (14,715 read by ID against
14,695); their listings happened to be current, so the indexed System32
metadata was identical. Started before the enumeration instead, the two
passes slowed each other to 1.5-1.6 s each and names became searchable
0.7 s later, so the pass starts after the early publish.

## Ranked search (2026-11-14)

`benchmark_one_million_entries` also prints ranked fuzzy searches
(`rank` and `fuzzy`, limit 50) and a baseline that visits every record with a
matchless one-letter query, ranked and unranked. Local release run on 1M
synthetic entries. This is a **worst case**: every record matches the short
queries and they all tie, so nothing can be dropped early.

Ranking was then made exact: the heap holds the best `limit` matches with
their final score (the depth, the Start Menu bonus and the noisy-folder
penalty come from walking the ancestors' names), instead of the best
`limit * 4` scored without a path and adjusted afterwards, which could drop a
true top result. The table gives p95 before and after, same machine and
benchmark:

| Ranked fuzzy search (limit 50) | p95 before | p95 after |
| --- | ---: | ---: |
| `d` | about 56 ms | 56.55 ms |
| `doc` | about 63 ms | 60.71 ms |
| `docum` | about 70 ms | 67.98 ms |
| `document-0900` | about 36 ms | 36.60 ms |
| scan baseline (matchless `q`, every record visited), unranked | about 22 ms | 22.37 ms |
| scan baseline, ranked | about 22 ms | 23.00 ms |

The cost is unchanged while the results are now exact. Since the same change,
a ranked query shorter than three characters is no longer fuzzy, so `d`
is matched as a substring; the figure for `d` is that of a substring search
visiting every record. A first version without the reuse of the ancestor walk
for consecutive matches with the same parent measured 122 ms for `d`: the
benchmark puts almost every record in one folder, and all its matches tie, so
each one walked its ancestors.

The other numbers are unchanged (exact 26.2 µs, substring 21.0 µs, wildcard
64.6 µs, fuzzy short 1.31 ms; run-to-run variation, not an effect of ranking,
which is off unless requested).

This is a synthetic worst case; the real index follows.

## Typing traces on the VM's real index (2026-11-14)

`crates/compass-service/examples/typing_bench.rs` types 20 launcher queries
one character at a time, typos included (`notepad`, `settings`, `powershell`,
`control panel`, `microsoft edge`, `notpead`, `powrshell`, `setings`, ...).
That is 158 searches per round, each sent as the launcher will send it
(`rank`, `fuzzy`, `kind: any`, limit 50), over 10 counted rounds after one
warm-up round. It was run on the test VM (whole C:, 509,734 entries) with
the installed service upgraded in place to this build (it resumed in 1.45 s
without a scan, 112 MiB private):

- **core**: `SearchIndex::search` in process, on a copy of the service's
  `index.db` (loaded in 1.6 s);
- **round trip**: one pipe connection per search to the installed service,
  the reply parsed.

| Query length | Searches | Core p50 | Core p95 | Round trip p50 | Round trip p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 200 | 32.4 ms | 35.2 ms | 30.6 ms | 33.6 ms |
| 2 | 200 | 23.7 ms | 26.1 ms | 23.8 ms | 25.8 ms |
| 3 | 200 | 21.2 ms | 23.9 ms | 21.7 ms | 24.2 ms |
| 4 | 200 | 20.7 ms | 23.3 ms | 21.1 ms | 23.5 ms |
| 5 | 200 | 20.5 ms | 23.0 ms | 20.9 ms | 23.2 ms |
| 6-7 | 390 | 20.4 ms | 22.7 ms | 20.8 ms | 23.0 ms |
| 8-10 | 280 | 19.0 ms | 21.6 ms | 19.5 ms | 21.8 ms |
| 11+ | 120 | 3.5 ms | 11.7 ms | 3.8 ms | 12.0 ms |
| all | 1,790 | 20.7 ms | 32.9 ms | 21.1 ms | 30.9 ms |

- **The pipe costs almost nothing:** the round trip is within about 0.5 ms
  of the core search (the two runs were separate, so their small differences
  are noise). Request framing, JSON and the connection per search are not
  worth optimizing.
- **Almost every query visits every record.**
  - One- and two-character queries are substrings without trigram
    candidates.
  - Fuzzy queries up to 10 characters are no better: with 1 edit up to 5
    characters and 2 edits above, a query of n characters gets candidates
    only when its n - 2 trigrams outnumber 4 x edits, so only queries of 11
    characters or more are narrowed.
  - So about 20 ms is the cost of a full ranked pass over 510k records, and
    the 1-character queries (`e`, `s`, `t`: about 33 ms) add the cost of
    nearly every record being a match.
- **Against the review's target** (under 100 ms p95 from keystroke to first
  results on screen), the search side uses about a third, leaving the rest
  for the window.

The best three results of each full query are printed too. Notable on this
machine, for later tuning:
- `powershell`, `settings` and `terminal` put folders of that name before the
  application;
- `control panel` lists the same Start Menu shortcut from `Users\Default` and
  a service profile;
- `task manager` shows a copy under `Windows\SoftwareDistribution`;
- typos find the application (`notpead` → `notepad.exe`, `powrshell` →
  `powershell.exe`).

Since then (2026-11-14) `Windows\ServiceProfiles`,
`Windows\SoftwareDistribution` and `Users\Default` are noisy folders, which
addresses the duplicated `control panel` shortcut and the `task manager`
copy. Folders ranking before applications (`powershell`, `settings`,
`terminal`) is still open.

On 2026-11-15 (issue #6), on a 1.17M-entry index of the development
machine: `chrome` put the `Program Files\Google\Chrome` folder before
`chrome.exe`, and the Start Menu's `Google Chrome.lnk` was not in the top
200 (a word-start match, under 32 folders named exactly `Chrome`). Since
then:
- folders get no exact-name or recency bonus;
- the application bonus is 100 (+160 in the Start Menu);
- an application whose stem ends with the query at a word start is an
  exact match (`Google Chrome.lnk`, `Windows PowerShell.lnk`,
  `WindowsTerminal.exe`);
- `SysWOW64`, `System32\config\systemprofile`, `Recent` and `WinX` are
  noisy.

`settings` still finds no application: Settings is a packaged app with no
file of its own, as Notepad and Terminal are on Windows 11. Those, and one
program taking several rows (`notepad`), are left to the launcher's
per-user Application Catalog.

## Launcher window: keystroke to paint and memory (2026-11-15)

The traces above stop at the pipe. These measure what the user sees: the time
from a keystroke in the launcher's window to the paint of its results, and the
memory of the launcher with the WebView2 processes it starts. Both run against
the real release window, driven through WebView2's DevTools port so that no
keystrokes are injected (`ui/scripts/window/`; the steps are in
[DEVELOPMENT.md](../DEVELOPMENT.md#checking-the-real-window-without-keystrokes)).

**Method.**

- `bench.mjs` replays eight typing traces through the page's own change
  handler (`window.__compass.replay`, `ui/src/measure.ts`): `discord`, a typo
  (`dsicord`), `powershell`, `settings`, `report q3`, `index.ts`, the
  backspaces from `discord` down to `d`, and the wildcard `*.pdf`, one
  character at a time. A sample runs from the change of the text to the
  paint of the reply for that text: the reply's event, the rendering of the
  rows, and the next frame being painted. Each trace starts from
  an emptied, collapsed window. There are five rounds of the eight traces; the
  first only warms the file and icon caches, so 4 rounds count, 244
  keystrokes.
- A second part types 7 keystrokes 15 ms apart (faster than the replies, so
  only the newest request waits) and times the last keystroke to its paint,
  6 rounds, the first discarded.
- `memory.ps1` sums the working set and private bytes of the launcher process
  and every process below it (the WebView2 browser, renderer, GPU and utility
  processes), with the window shown with 50 results, collapsed, and hidden
  for 30 s.
- `typing_bench --pipe` against the same host gives the pipe alone for
  comparison.

**Conditions** (not the VM, and not the best case):

- The development machine over RDP at 200 % scaling, with the DevTools port
  open.
- A foreground host on its own pipe, started by hand, with the launcher
  pointed at it by `start.ps1 -Pipe`: 1,172,166 entries (the
  user profile and the program folders, portable scan), more than twice the
  VM's 509,734. Its coverage was incomplete, so the launcher's one-second
  refresh was running during the measurement. It is not the VM's index: the
  window cannot be driven over the VM's SSH session.

**Keystroke to paint (244 keystrokes).**

- All keystrokes: p50 62 ms, p95 125 ms, p99 213 ms.
- 3 to 5 characters: p95 63 ms. 6 and more: p95 64 ms.
- 1 or 2 characters: p50 86 ms, p95 212 ms. The `*.pdf` trace: p50 129 ms.
  Both come from the search itself, not from the window (the one- and
  two-character queries visit every record, see above). Making these searches
  faster is deferred.
- The same host through the pipe alone (`typing_bench --pipe`): p50 47 ms, p95
  87 ms. So the window adds about 15 ms: the event, the rendering of 50 rows
  and the wait for the next frame.
- 7 keystrokes 15 ms apart: 83 to 89 ms from the last one to its paint.

The review's target of 100 ms p95 from keystroke to results on screen holds
from 3 characters on this index. One- and two-character queries and wildcards
miss it.

**Memory** (private bytes of the whole process tree: the launcher and six
WebView2 processes):

| State | Private bytes |
| --- | ---: |
| Shown, 50 results | 223 MB |
| Collapsed (the bar only) | 214 MB |
| Hidden for 30 s | 193 MB |

The launcher process itself is 12 to 16 MB of that: almost everything is
WebView2.

**After issue #4 (2026-11-15).** Same machine, the fixture host of
`start.ps1`, the three launcher builds measured back to back with the same
cycle (results shown, then hidden for 30 s, twice; `memory.ps1` at each
point). Private bytes and working set of the whole tree; the hidden figures
were higher in the morning (193 MB above), so only the rows of this table
compare:

| Launcher | Shown, results: private (working set) | Hidden 30 s: private (working set) |
| --- | ---: | ---: |
| Before | 171 to 176 MB (372 to 383 MB) | 156 to 157 MB (379 to 380 MB) |
| Memory target low while hidden | 169 to 173 MB (126 to 369 MB) | 153 to 155 MB (53 to 59 MB) |
| Same, and `--disable-gpu` | 115 to 116 MB (126 to 353 MB) | 112 MB (53 to 59 MB) |

- The low memory target leaves private bytes as they were but trims the
  working set of every WebView2 process: hidden, the tree holds about 55 MB
  of physical memory instead of 380 MB, and reloads it when shown.
- Without the GPU the GPU process holds 13 MB instead of 58 to 74 MB; the
  renderer draws in software. The window looks the same (Acrylic, text,
  icons, selection: screenshots compared).
- Neither slows the window: keystroke-to-paint on the fixture is p50 13 ms,
  p95 13.5 to 14.2 ms for all three (the next frame), and the first query
  after 30 s hidden paints in 7 to 15 ms. The DevTools port the scripts open
  costs nothing (130 MB with and without it, started hidden).

**Application catalog (issue #16, 2026-11-15).** Same machine and cycle, back
to back. The catalog of this machine is 170 apps, built in about 1 s (debug
build) on its own thread at startup.

| Launcher | Launcher process private (working set) | Tree private, shown / hidden 30 s |
| --- | ---: | ---: |
| Before the catalog | 9.7 MB (37 MB) | 114 / 109 MB |
| With the catalog (Phase 1) | 11.6 MB (44 MB) | 115 / 110 MB |

Keystroke-to-paint on the fixture (`bench.mjs`, 244 keystrokes), before and
after merging the catalog into each reply (Phase 2):

| Launcher | p50 | p95 | p99 | max |
| --- | ---: | ---: | ---: | ---: |
| Catalog built, not merged | 13.7 ms | 14.9 ms | 15.4 ms | 20.6 ms |
| Merged into every reply | 13.1 ms | 14.5 ms | 14.9 ms | 15.3 ms |

Scoring 170 apps and their keys per reply is lost in the wait for the next
frame.

**Not measured:** these numbers on the VM's index, the real hotkey and real
typing (the page is driven directly), and other scaling than 200 %.

## Launcher window: animated resize (2026-11-22)

Issue #69 asked whether the window itself could grow from the bar to the
results instead of jumping, and whether WebView2 needs the GPU for it. Three
ways of resizing were built on an experiment branch, each run with and
without `--disable-gpu`, and measured back to back.

**Method.** `ui/scripts/window/resize.mjs` (DEVELOPMENT.md §4): FFmpeg's
Desktop Duplication source records the window at the monitor's rate over a
solid green window (meant for the Acrylic to sample a known colour, which it
does only at times: it may sample the ordinary windows below, issue #148), while the page
is driven through DevTools: 6 expansions (the bar to 8 rows, 56 to 432 px) and
6 collapses per run. From each frame it reads the window's height and how
much of it the page has painted (a column 5 px inside the left edge, against
the steady expanded window; an unpainted part shows the backdrop through), and
counts the refreshes during a transition that showed nothing new. The
launcher's own log timed each step, `bench.mjs` gave keystroke-to-paint, and
the memory cycle of the section above gave memory. The development machine at
the console: Windows build 26300, 1920x1080 at 75 Hz, 100 %, dark theme, the
fixture host of `start.ps1`.

The three ways:

- **Instant**: the window takes its height in one `set_size`, as it did.
- **Stepped**: a worker thread resizes the window once per DWM frame
  (`DwmFlush`) for 150 ms; wry fits WebView2 to the window at every step, as
  for any resize.
- **Presized**: WebView2 is given the final height first and wry's `WM_SIZE`
  is held back, so the page is laid out once and the window's edge only
  uncovers it; then the same steps.

| | Instant | Stepped | Presized |
| --- | --- | --- | --- |
| Expansion on screen | 1 to 2 frames | 142 to 149 ms | 142 to 147 ms |
| Window with no page in it, expanding | all 377 px of the new part, for 1 to 2 frames, in 4 of 6 expansions | up to 211 to 239 px, in 9 to 10 frames of every expansion | none |
| Refreshes with nothing new, per transition (of about 11) | – | 1.0 to 1.5 | 1.2 to 1.3 |
| UI thread per step, at most | – | 2.4 to 3.4 ms | 1.3 to 1.7 ms |
| Keystroke to paint, p95 (244 keystrokes) | 13.7 to 14.2 ms | 13.6 to 14.2 ms | 13.6 to 14.1 ms |
| Page frames over 20 ms during transitions | 0 | 0 | 0 |

Collapses showed no unpainted window in any mode. Each range spans the runs
without and with the GPU; the GPU changed none of the rows. It did change
memory (private bytes of the whole tree, two cycles each):

| WebView2 | Shown, results | Hidden 30 s |
| --- | ---: | ---: |
| `--disable-gpu` | 127 to 186 MB | 121 to 124 MB |
| With the GPU | 207 to 263 MB | 191 to 192 MB |

So the GPU stays off. Stepped resizing leaves the page behind the window in
every expansion. Presized resizing was clean in every frame and is what
`resize.rs` does now. Laying the page out at the new height before the
window grows also removes the flash of the instant resize. In the
experiment the page dropped its rows before a presized collapse, so an empty
panel shrank; the page now keeps them, fading, while the window closes over
them.

**The result, measured the same way** (`resize.mjs`, 6 of each), first with
collapses still instant: expansions 138 ms on screen on average (146 at
most), 1.2 refreshes with nothing new on average (2 at most), no unpainted
window in any frame; collapses in one frame, clean; keystroke to paint p50
13.2 ms, p95 14.5 ms, p99 15.2 ms. Then with collapses animated too:
expansions 156 ms on average (160 at most), 1.5 refreshes with nothing new
(2 at most); collapses 160 ms (173 at most), 1.3 (2 at most), the largest
step 138 px; no unpainted window and no change in the bar's rows in any frame
of either.

**Not measured:** another scaling than 100 %, refresh rates above 75 Hz, the
light theme, several monitors, Windows 10 (no Acrylic), the transitions of
the fatal screen (272 px), a growth stopped half way, and a real index.
Whether the refreshes with nothing new were on the screen or lost by the
capture cannot be told from one capture method.

A single run at 150 % on the same machine (2026-12-10), made to check that the
scripts read the window at any scaling, with collapses animated: expansions
147 ms on average (160 at most), 1.0 refreshes with nothing new (2 at most);
collapses 156 ms (173 at most, one that moved 5 px and held for three frames
before going on), 1.5 (3 at most); unpainted at most 2 px, in no frame on
average.

## Launcher window: opening fade (2026-12-09)

Issue #145 fades the whole window in on every show (`fade.rs`) and keeps
Windows' own fade-out on hide. A first design faded only the page and made
the bar rise 4 px; it was dropped because the native Acrylic backdrop
appeared at once, grey, before the contents.

**Method.** `ui/scripts/window/opening.mjs` (DEVELOPMENT.md §4) records the
bar with FFmpeg's Desktop Duplication source while the page is driven
through DevTools: 6 shows after a hide (Esc on an empty query, which goes
through `hide_window` as a focus loss does), 2 openings hidden about 95 ms
after the second launch and then shown again, 6 shows 15 ms after a hide,
and 2 shows into the results view (hidden with the page's `hide` command).
For each show it finds the frame the window appears in and reads, frame by
frame, how strong the bar is against the settled frame (the *level*, about
the window's opacity), and for each hide the frames after it. In these
captures a terminal window covered the green backdrop behind the bar (found
later, issue #146); the levels compare frames of the same capture, so they
held while the terminal stayed still. The
development machine at the console: Windows build 26300, 1920x1080 at
75 Hz, 100 %, dark theme, both animation settings on, the fixture host of
`start.ps1`. Main (3845049, no fade) was built in a worktree and recorded
the same evening (2 shows after a hide, 6 quick ones).

| | Main | Branch |
| --- | --- | --- |
| Level of the first frame seen | 1.03 | 0.06 to 0.17 |
| Settled after the window is first seen | at once | 93 to 134 ms |
| Second launch to the window first seen (±20 ms) | 14 to 19 ms | 29 to 59 ms |
| Hide after a settled show | Windows' fade-out, 7 to 9 partial frames | the same, 6 to 10 |
| Hide during the fade-in (caught at 0.76 and 0.83) | no fade-in | at once, 0 or 1 partial frame |
| Reopen 15 ms after a hide: frames below 0.6, per show | 0, 1, 2, 0, 1, 0 | 1, 1, 1, 2, 1, 0 |

The branch puts the window on screen as fast as main, at alpha 0, and the
capture sees it one or two frames later, once the fade has raised it. A
reopen 15 ms after a hide comes while Windows fades the window out: Windows
cancels that fade-out and can leave one or two near-empty frames before the
window is back at full strength, on main as on the branch (the lowest frame
0.25 on main, 0.16 on the branch). The branch with the fade switched off
did the same, in 4 of 6 reopens, and 5 of 6 with the hide also made
synchronous again, so it is Windows' doing, not the fade's. An earlier
capture of main, that afternoon, showed no such frame in 2 reopens. A first
version of the fade continued such a reopen from an estimate of the level
left; it dipped and then climbed back through partial levels in 4 of 4
reopens, and was replaced by showing the window at once.

**Cost.** Same evening and host, main and the branch back to back, two runs
each, alternating: `bench.mjs`; four keystrokes replayed as soon as the
second launch returns, so that they land during the fade-in (12 shows per
run); the CPU time of 100 show and hide cycles (hidden with the page's
`hide` command); and `memory.ps1` with results shown and after 30 s hidden,
twice per run.

| | Main | Branch |
| --- | --- | --- |
| Keystroke to paint, p50 / p95 (244 keystrokes) | 13.1 to 13.2 / 14.0 to 14.1 ms | 13.1 to 13.2 / 14.0 to 14.2 ms |
| Keystrokes during the fade-in: p50 of each / p95 at most | 11.6 to 14.5 / 17.0 ms | 11.1 to 13.5 / 16.6 ms |
| CPU per show and hide: launcher process | 6.1, 6.7 ms | 6.9, 8.8 ms |
| CPU per show and hide: launcher and WebView2 | 23.3, 26.6 ms | 24.2, 28.8 ms |
| Private bytes, shown / hidden 30 s | 133.8 to 143.5 / 133.4 to 138.4 MB | 134.9 to 144.2 / 134.4 to 138.6 MB |
| Working set, hidden 30 s | 57.6 to 65.0 MB | 58.3 to 65.7 MB |

Typing, during the fade-in or after it, and memory are the same within the
run-to-run spread; the window is layered only for those 150 ms. The fade's
thread and its ten or so steps on the UI thread may cost the launcher 1 to
2 ms of CPU per show, no more than the spread between two runs of one build
(Windows updates process times in 15.6 ms ticks).

**Not measured:** another scaling, the light theme, a real focus loss (Esc
stood in for it), DWM's and the GPU's share of the fade (DWM's process times
cannot be read without elevation), and the window animation settings
switched off.

A single run at 150 % on the same machine (2026-12-10), made to check that the
scripts read the window at any scaling: all six normal shows faded in, the
first frame at 0.22 of full strength, settled in 104 ms on average (120 at
most), with no flash; the two quick reopens dipped to 0.00 for one frame,
within what the check allows.

## Window checks over green (2026-12-13)

Windows build 26300, 1920×1080 at 75 Hz, 100 %, dark theme, window
animations on. Release launcher from the tree at 4eff2b8, fixture host,
DevTools as in DEVELOPMENT.md §4. In each trial a fresh always-on-top
green window was placed immediately below the launcher. A probe read the
foreground window, the order of the windows over that area and a pixel
inside the right end of the bar.

With a terminal over the area, the bar still had the terminal's tint
(RGB 44,52,48) after 820 ms in 3 of 5 trials. In all five it was green
(18,92,18) after expanding, collapsing and reopening. With the desktop
clear it was green at all four readings in 5 of 5 trials. Windows can
sample an always-on-top window. The readings are consistent with Acrylic
retaining an earlier sample even after the green window is in place.
Adding a second, ordinary window below the green one did not guarantee
its place either. In five trials an ordinary red window rose above the
non-activating blue test window and took focus on all five hides.

An extra expansion and collapse before recording gave green in five
trials over the terminal and five over the clear desktop. In the full
FFmpeg checks, though, one of four recordings still started at RGB
44,55,49 and turned green later. Both scripts now hide and reopen the bar
once before recording and check the recording itself.

The green channel has to exceed both others by at least 32, with red
and blue at least 9 to distinguish the bar from the backdrop and shadow.
Each channel must stay within 14 of its first reading, the tolerance of
the resize comparison. The resize check reads halfway down the bar in
both edge columns at rest. The opening check takes the median of each
channel over the bar sample at the start, before settled hides and in the
reference frames for each show and exit. During a fade or immediately
after a reopen the bar can pass through grey. Those frames still count
towards the motion measurements.

With the hide and reopen, the tint check refused none of 12 recordings
over other windows (one resize, one full opening run and the ten below).
This tests the sampled references. It cannot rule out a change confined
to the moving frames.

### Cancelling the fade-out

At the usual 14 to 16 ms gap, all 36 quick reopens on each build passed
even the old check. Each build had three reopens with a single blank
frame. The two failures in issue #150 did not recur at that gap.

We alternated 4eff2b8 and 3845049 (before the launcher's fade-in), using
the same fixture and updated scripts. Each recording had two normal
shows and 12 quick ones (`OPENING_QUICK=12`, `OPENING_INTERRUPTED=0`,
`OPENING_RESULTS=0`, `OPENING_EXPECT=report`). Longer waits let Windows
get further into the fade-out before the next launch.

| `OPENING_QUICK_DELAY` (ms) | Measured gap (ms) | Old quick failures, 4eff2b8 | Old quick failures, 3845049 |
| --- | --- | --- | --- |
| 0 | 14–16 | 0/36 | 0/36 |
| 44 | 46–62 | 0/12 | 0/12 |
| 72 | 76–80 | 1/12 | 1/12 |

Both failures had three frames below 0.6. The levels were 0.57, 0.43,
0.00 on 4eff2b8 and 0.57, 0.43, 0.43 on the build without a fade-in.
Both returned at once to full strength. Windows alone can produce this
pattern. Reanalysis passed all 120 quick reopens.

The check measures the dip containing the minimum, below 0.9 until the
first frame back at 0.9 or above. It allows 135 ms for the native fade-out
(up to ten partial frames at 75 Hz) and 27 ms below 0.05 (two refreshes).
A rise of more than 0.02 above the lowest level so far before that return
indicates a fade-in. An earlier dip below 0.6 or another fall below 0.9
after returning also fails. A smaller earlier dip can occur on both builds
as the window loses focus.

## Result after the compiled query (2026-11-11)

Same machine and benchmark, before and after the query work (trigram
candidates for wildcards, the compiled matcher, the bit-parallel edit
distance and the stored stem signatures; see
[compass-core.md](architecture/compass-core.md#searchindex-indexrs-postingsrs)):

| Search | Total hits | p95 before | p95 after |
| --- | ---: | ---: | ---: |
| Exact | 100 | 44.80 µs | 43.30 µs |
| Substring | 100 | 32.90 µs | 34.90 µs |
| Wildcard | 100 | 57.31 ms | 0.11 ms |
| Fuzzy short | 2,000 | 44.59 ms | 2.60 ms |

The wildcard (`document-0900001.*`) used to check every record; its literal
text now selects candidates through the trigram postings. The short fuzzy
query (`x0O`, one edit) has no usable trigrams and still visits every record,
but reads four bytes for most of them: with the bit-parallel distance alone it
took 10.9 ms, with the stored signatures 2.6 ms. The signatures raise the
estimated payload from 102.9 to 106.7 MiB (4 bytes per record). Index build
took 1.27 s (1.07 s before).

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
| `--type exe --size '>10MiB'` | 91 | 64 ms |
| `--under C:\Windows\System32 --kind any --limit 100` | 100 | 101 ms |
| `'*.dll'` | 65,311 | 295 ms |
| `--kind any` (everything) | 391,844 | 1,469 ms |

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
| `--type exe --size '>10MiB'` | 92 | 64 ms | 11 ms |
| `--under C:\Windows\System32 --kind any --limit 100` | 100 | 101 ms | 11 ms |
| `'*.dll'` | 65,752 | 295 ms | 308 ms |
| `--kind any` (everything) | 468,124 | 1,469 ms | 1,690 ms |

Hit counts are from the 2026-11-09 run. Limited searches now stop once they
have enough results; listing everything is slightly slower because every
path is rebuilt from its components.

Live updates matched the earlier run: a hard link added, written through its
second name and removed was reflected within 2 s each time; 10,000 creates,
the rename of their parent, 1,000 rewrites and the deletion were each
reflected within 2 s. `kernel32.dll` was found under all 14 of its names.

## Scans, searches and restarts after the plan of 2026-11-10 (2026-11-11)

Same VM (6 logical CPUs, one NTFS volume), now with about 509,000 entries.
"Before" is commit `e0f668f`; both builds were installed and measured back to
back, with a warm file cache, by the same script. Three stages are shown:
the first is the earlier state, the second adds batch directory listing, the
compiled query, WAL and the reliability fixes, the third adds resuming from
the saved index at restart.

**Indexing** (from the service log; three consecutive full scans each)

| Measurement | Before | Listing and query work | With resume |
| --- | ---: | ---: | ---: |
| Full scan: first / at restart / rebuild | 22.1 / 39.8 / 31.5 s | 9.7 / 10.5 / 10.2 s | 10.1 to 13.3 / none / 10.3 s |
| Names searchable in a first scan | 2.2 s | 2.4 s | 2.3 s |
| Pipe answers after `service start` | 1.3 s | 0.0 s | 0.0 s |
| Restart: complete again | 22 to 41 s | 11.7 s | **1.3 s** |
| `index.db` | 180.8 MiB | 180.4 MiB (+16 MiB log) | 219.5 MiB (+16 MiB log) |

A scan now reads directories in batches instead of opening every entry.
Where its 10 seconds go (log lines of one rebuild): MFT enumeration 0.7 s,
names published after 2.1 s, 509,660 entries listed in 4.4 s, 36,789 files
with several names read individually in 1.1 s, the store written in 1.9 s
(2.5 s once it also holds the 458,000 names of the volume tree). The "before"
scans vary so much because each opened half a million files.

A restart no longer scans: the index is loaded (1.1 s), the volume tree is
rebuilt from the store (0.14 s) and the journal is replayed from the saved
position. The pipe answers at once in both newer builds, because the cache is
loaded after the listener starts; while it loads, searches return nothing and
say so.

**Memory** (private bytes of the service; working set in parentheses)

| State | Before | Listing and query work | With resume |
| --- | ---: | ---: | ---: |
| Peak during the first scan | 223 MiB | 225 MiB | 229 MiB |
| Idle after the first scan | 196 (141) MiB | 154 (147) MiB | 158 (149) MiB |
| Idle after a restart | 190 (140) MiB | 152 (148) MiB | 161 (143) MiB |
| Peak during a rebuild | 288 MiB | 299 MiB | 313 MiB |
| Idle after a rebuild | 199 (145) MiB | 163 (158) MiB | 154 (151) MiB |

The 40 MiB of private bytes saved at idle were spare capacity, never touched
(hence the unchanged working set): a scan trims the index to size, and the
first insertion afterwards used to double its three largest vectors. They now
grow by an eighth. The stored stem signatures add 2 MiB, and the names of
second hard links, now registered at scan time, about 5 MiB.

**Searches** (median of 7 whole CLI round trips; `compass --version` alone
takes 12.2 ms with the process launcher this script uses, against 5 ms for
the one behind the earlier tables, so compare columns, not sections)

| Query | Hits | Before | After |
| --- | ---: | ---: | ---: |
| `--version` (process start only) | | 12.2 ms | 12.5 ms |
| `notepad` | 277 | 13.4 ms | 13.1 ms |
| `notepad.exe --exact` | 18 | 13.1 ms | 12.7 ms |
| `notpad --fuzzy` | 20 | 64.9 ms | 14.6 ms |
| `kernel32 --fuzzy` | 20 | 68.6 ms | 14.1 ms |
| `microsoft-windows-shell --fuzzy` | 0 | 47.7 ms | 15.2 ms |
| `--type exe --size '>10MiB'` | 107 | 19.3 ms | 13.1 ms |
| `--under C:\Windows\System32 --kind any --limit 100` | 100 | 18.8 ms | 16.9 ms |
| `'api-ms-*core*.dll'` | 831 | 47.6 ms | 14.4 ms |
| `'*report*.{pdf,docx}'` | 0 | 66.9 ms | 13.4 ms |
| `'*.dll' --limit 20` | 20 | 13.9 ms | 13.7 ms |
| `--type dll --limit 20` | 20 | 13.3 ms | 13.6 ms |
| `'*.dll'` | 70,000 | 192.3 ms | 119.5 ms |
| `--type dll` | 70,000 | 175.5 ms | 112.1 ms |
| `--kind any` (everything) | 509,000 | 870.9 ms | 710.7 ms |

Net of process start, a short fuzzy query went from about 52 ms to about
2 ms, and a wildcard with some literal text from 35 to 55 ms down to 1 or
2 ms. Queries that were already answered from the trigram postings, or that
stop at a small limit, were at the floor before and still are. The two that
return 70,000 paths are dominated by building, sending and printing the
results; they gained from the single-pass reply serialization and from not
looking up each name in the odd-names map.

**Live updates** were unchanged: 10,000 files created in 20 folders, the
rename of their parent, 1,000 rewrites and the deletion were each reflected
within about 2 s, as were a hard link added and a write through its second
name.

**Resume against rebuild.** After a stop, with 500 files created, 300
deleted with their folder, a folder of 300 renamed, 50 rewritten, a hard link
added and a file created and deleted while the service was down, the
restarted service was complete in 1.33 s and showed every change. Its listing
of all 509,959 paths was then identical to the listing after an
administrator rebuild, as were the lists of files over 1 MiB and of files
modified this month (which depend on sizes and dates). Killed while 4,000
files were being created, the service was restarted by the service manager,
resumed, and had all 4,000. With the journal deleted while it was stopped,
and with an exclusion added to `config.json`, it refused to resume (saying
why in the log) and scanned.

**After a boot.** The VM was shut down and started again some hours later.
The service started by itself 4 s after the boot and, with a cold file
cache, loaded 508,852 cached entries in 8.1 s and rebuilt the volume tree in
1.2 s; it was complete 9.6 s after its start, without a scan. Eighty-nine
minutes later it held 171.5 MiB of private bytes, and its listing of 509,476
paths was compared with the listing after a rebuild. Seven paths were only
in the resumed listing and 79 only in the rebuilt one. All but one were
changes made in the 35 s between the two listings (78 paths created, one
file moved, five deleted, by Windows components and by the listings
themselves). The one real difference was
`C:\$Extend\$RmMetadata\$TxfLog\$TxfLog.blf`, which the resumed index had and
the rebuilt one did not: NTFS writes it at shutdown, so the journal reports
it, but no directory listing shows it, so a scan does not find it. That
rebuild, on the same cold and busy machine, took 33.9 s (2.4 s of MFT
enumeration, 16.3 s listing, 3.9 s reading files with several names, 9.4 s
writing the store) against about 10 s warm.

**Faults.** A corrupt `index.db` and one marked with a newer schema version
were each renamed to `index.db.bad` at start, with a warning, and the service
ran and rebuilt the cache; a directory in the database's place was left
alone, the index served from memory with a `persist` warning, and the warning
cleared 62 s after the directory was removed. A stop during the cached load
returned in 0.2 s. Over more than six hours with a healthy journal no
periodic full scan ran and the index stayed complete; files deleted while
open (parked by NTFS in `\$Extend\$Deleted`) no longer raise warnings. The
write-ahead log and its index inherit the data directory's ACL (SYSTEM and
Administrators only).

## One index for searching and for the journal, differential saves (2026-11-11)

Two changes, measured together: the `VolumeTree` no longer keeps names of its
own, because the search index holds each volume's files by ID
([compass-core.md](architecture/compass-core.md#searchindex-indexrs-postingsrs)),
and a full scan writes to the store only what differs from it
(`Store::save_index`). Same VM, about 510,000 entries. "Before" is the
previous build (the code as committed in `0594dae`, the "With resume" column
of the section above); both builds were installed and measured back to back
by the same scripts, with a warm file cache.

**Memory** (private bytes of the service; working set in parentheses)

| State | Before | After |
| --- | ---: | ---: |
| Peak during the first scan | 226 MiB | 203 MiB |
| Idle after the first scan | 148 (147) MiB | **109 (113) MiB** |
| Peak during a restart | 154 MiB | 164 MiB |
| Idle after a restart | 154 (141) MiB | **110 (108) MiB** |
| Peak during a rebuild | 300 MiB | 251 MiB |
| Idle after a rebuild | 148 (149) MiB | **108 (113) MiB** |

In the longer scenario below (changes while stopped, three restarts, a
kill, four full scans) the previous build idled at 171 to 176 MiB after its
restarts and the new one at 113 to 117 MiB. A resumed start is the one place
that got worse: it peaks about 54 MiB above where it settles, while the
volume's 458,000 saved names are read from the store and placed in the index.

`live_memory_breakdown` on the same volume (457,987 MFT records, 509,576
walked entries), exact live heap after each step of a full scan:

| Step | Live heap | Private bytes of the test |
| --- | ---: | ---: |
| MFT snapshot (transient) | 51.1 MiB | 62 MiB |
| Early index: every name by ID, a name-only record per in-scope path | 78.1 MiB | 94 MiB |
| With the index built by the metadata walk | 179.2 MiB | 194 MiB |
| With the names the walk did not reach | 165.3 MiB | 184 MiB |
| Steady state: one index | **87.2 MiB** | 104 MiB |

The steady state used to be the index plus the tree (108.3 MiB for 465,653
entries on 2026-11-09, of which the tree was 34.5 MiB). Where the 87.2 MiB
go, at 180 bytes per entry, the volume's namespace included (509,587 nodes
for 509,576 records and 457,990 files known by ID):

| Component | MiB | Share | What it is |
| --- | ---: | ---: | --- |
| Trigram postings | 27.0 | 31% | 50,518 trigrams, 19.4M postings (38 per entry) at 1.46 bytes each |
| Names | 19.6 | 22% | each path component once (40 bytes on average) |
| Record slots | 17.5 | 20% | 32 bytes per entry, plus the 4-byte stem signature |
| Nodes | 15.6 | 18% | 32 bytes per path component (24 before it carried the file ID) |
| Child lookup | 5.0 | 6% | hashbrown table of node IDs by parent and folded name |
| File ID lookup | 2.5 | 3% | hashbrown table of node IDs by file ID, one per volume |

So the namespace costs 8 bytes more per node (about 4 MiB) and 2.5 MiB of
lookup, against the 34.5 MiB the separate tree held.
`scan_pipeline_memory_peak` on the VM's `C:\Windows` (269,632 entries): the
pipeline peaked 27.1 MiB above the cached index and the MFT names, and the
steady index was 55.0 MiB (214 bytes per entry; paths there are longer and
have 54 postings per entry).

**Indexing** (from the service log)

| Measurement | Before | After |
| --- | ---: | ---: |
| First scan: names searchable / complete | 2.2 s / 10.5 s | 2.2 s / 10.7 s |
| Rebuild, the store already up to date | 10.4 s | 9.1 s |
| Rebuild after 1,100 paths changed: scan / of which the store | 12.9 s / 4.1 s | 9.1 s / 0.94 s |
| Full scan after a changed configuration (about 5,100 rows differ) | 10.5 s | 9.3 s |
| Restart: complete again | 1.33 s | 1.44 s |
| Restart: loading the index / the volume's names | 1.1 s / 0.15 s | 1.1 s / 0.23 s |
| `index.db` | 218.4 MiB | 218.4 MiB |

A first scan saves into an empty store, so it writes everything, as before.
After that a full scan reads the stored rows in key order, compares each with
the index and writes the differences: about 1 s (0.94 s, and 1.2 s in the
directory-move run below) where rewriting the table took 2.5 to 4.1 s. A
restart is a tenth of a second slower: the saved names are now placed in the
index that already holds the records, instead of in a map of their own.

**Searches** (median of 7 whole CLI round trips, same script as above;
`compass --version` alone took 12.6 and 12.5 ms)

| Query | Hits | Before | After |
| --- | ---: | ---: | ---: |
| `notepad` | 277 | 13.5 ms | 14.1 ms |
| `notepad.exe --exact` | 18 | 12.6 ms | 12.9 ms |
| `notpad --fuzzy` | 20 | 14.3 ms | 15.4 ms |
| `kernel32 --fuzzy` | 20 | 14.0 ms | 15.1 ms |
| `microsoft-windows-shell --fuzzy` | 0 | 15.4 ms | 16.1 ms |
| `--type exe --size '>10MiB'` | 111 | 13.5 ms | 13.6 ms |
| `--under C:\Windows\System32 --kind any --limit 100` | 100 | 16.9 ms | 17.5 ms |
| `'api-ms-*core*.dll'` | 831 | 14.4 ms | 14.2 ms |
| `'*report*.{pdf,docx}'` | 0 | 12.6 ms | 13.3 ms |
| `'*.dll' --limit 20` | 20 | 14.3 ms | 14.5 ms |
| `--type dll --limit 20` | 20 | 13.5 ms | 13.7 ms |
| `'*.dll'` | 69,892 | 115.6 ms | 120.0 ms |
| `--type dll` | 69,892 | 109.6 ms | 111.5 ms |
| `--kind any` (everything) | 509,566 | 683.0 ms | 685.3 ms |

Searches are where they were, within a few tenths of a millisecond, except
the two short fuzzy queries, which are about 1 ms slower in both the median
and the fastest run. That has not been explained; the synthetic benchmark
below does not show it.

The one-million-entry benchmark on the development machine after the change:
build 1.32 s, p95 exact 31.0 µs, substring 23.6 µs, wildcard 103.6 µs, short
fuzzy 1.36 ms, estimated payload 114.4 MiB (106.7 MiB before: 8 bytes per
node). The latencies were not measured back to back with the previous build,
so only the payload compares with the table at the top of this file.

**Live updates** were unchanged: 10,000 files created in 20 folders were
indexed 1.3 s after the last one, the rename of their parent was reflected
after 2.1 s, 1,000 rewrites after 1.9 s, the deletion after 1.0 s, a hard
link added and a write through its second name after 2.1 s each.

**Directory moves** are what the change touches most: replay now moves the
directory's node in the index, and its records with it, and the rescan of the
destination replaces them. Against the installed service, with a directory
holding 2,000 files in three levels and a hard link to one of them from
outside it:

| Step | Reflected after |
| --- | ---: |
| The directory renamed | 2.1 s |
| Moved under another parent, a file rewritten, one deleted, one created, renamed again, all at once | 2.1 s |
| A rename that changes only the case of its name | results show the new spelling |
| Moved into the excluded data directory (only the hard link is still found) | 1.1 s |
| A file created in it there, then moved back under a third name | 1.8 s |
| A subdirectory renamed away and another given its name | 2.1 s |

After every step the counts under the new and the old locations, the sizes of
the rewritten files and the absence of the deleted one were as on the disk,
with the index complete and without warnings. The listing of all 511,564
paths was then identical to the listing after an administrator rebuild (apart
from the three listing files themselves), as was the list of files over
1 MiB, and the 2,003 records of the test files (sizes, dates, attributes)
were identical in the live index, the rebuilt one and the one resumed after a
restart.

**Resume against rebuild.** The scenario of the section above, run on both
builds: with 500 files created, 300 deleted with their folder, a folder of
300 renamed, 50 rewritten, a hard link added and a file created and deleted
while the service was stopped, the new build was complete 1.45 s after its
start and showed every change. Its listing of all 510,660 paths, of the
10,115 files over 1 MiB and of the 120,808 files modified this month was
identical to the listing after a rebuild (the previous build's were too).
Killed while 4,000 files were being created, it was restarted by the service
manager, resumed, and had all 4,000. With the journal deleted while it was
stopped, and with an exclusion added to `config.json` and removed again, it
refused to resume, said why in the log, and scanned. A store saved by the
previous build (a first scan of 509,573 entries) was then resumed by the new
build: 1.33 s from the start of the host to complete again (1.1 s loading the
index, 0.21 s placing the saved names), with 200 files kept in a renamed
folder, 100 created in it and 200 deleted with their folder while the service
was stopped. Its listing of 509,875 paths equalled the listing after a rebuild
(509,876), apart from the listing file itself.

Not repeated on this build: a real shutdown and boot (cold cache, and the
`\$Extend` difference found there), the faults (a corrupt or newer
`index.db`, a directory in its place), the hours without a periodic scan, and
the standard-user checks.

## `\$Extend` left out of replay, across reboots (2026-11-23)

Issue #1: replay indexed NTFS's own transaction log, which no scan finds. On
the test VM (`C:\` only, about 533,000 entries), with the service installed
by the setup program:

- **Previous build, after a reboot.** The service resumed (2.1 s loading
  532,695 cached entries) and then held
  `C:\$Extend\$RmMetadata\$TxfLog\$TxfLog.blf`, the one entry under
  `\$Extend`; the full scan it had started from held none.
- **Fixed build on that store.** With `compass.exe` and
  `compass-service.exe` replaced and the data kept, the service refused to
  resume ("the roots, exclusions or version changed", `RESUME_FORMAT` 2) and
  scanned: complete 32 s after its start, 533,230 entries, nothing under
  `\$Extend`.
- **Fixed build, after a reboot.** The service resumed (2.1 s loading 533,235
  cached entries, 0.33 s placing the saved names) and was complete at once,
  still with nothing under `\$Extend`. Its listings of all 533,284 paths, of
  the 10,834 files over 1 MiB and of the 130,920 files modified this month
  were identical to the listings after a rebuild (19.8 s, 533,287 entries),
  apart from the three listing files themselves.

## Several volumes, journal gaps and 1.2 million entries (2026-11-25)

Issue #40, on the test VM with the service installed by the setup program
(the 1.0.1 test build of #91, whose indexing code is that of 1.0.0). Extra
volumes were VHDX files attached inside the VM, which Windows reports as
fixed drives, so the service found them without a `config.json`. Each
comparison below lists every path, the files over 1 MiB and the files
modified this month, and for E: and F: every entry with its size, dates and
attributes, against the same listings after `compass index rebuild`.

**Correct in every case.** Each resumed or replayed index was identical to the
rebuilt one, apart from the test's own files and one folder date (below):

- **Two more NTFS volumes** (E: and F:, 20,000 files each), live changes on
  both (a moved folder, a deleted folder, new files, a hard link), changes
  made while stopped, and plain restarts. Once journals were created on them
  (`fsutil usn createjournal m=33554432 a=8388608`, which left a 2 MB maximum
  on these 4 GB volumes and 4 MB on a 12 GB one; asking again for 128 MB on
  an existing journal took effect), the next start scanned and every later
  one resumed in about 0.25 s.
- **File IDs reused.** 39 of 40 sampled MFT record numbers of deleted files
  were taken by new files, while running and while stopped.
- **A journal that discarded records while stopped.** F:'s journal was set
  to 2 MB and churned until its first USN passed the saved position: the
  service refused to resume ("no longer holds every change since the save")
  and scanned. NTFS trims lazily: 8 MB of records past a 2 MB maximum still
  left the first USN at 0, and that resume was sound.
- **A journal that discarded records while running.** 40,000 files created and
  deleted on F: in 7 s: replay failed with error 1181
  (`ERROR_JOURNAL_ENTRY_DELETED`), `journal.read_failed` was shown, and a full
  scan settled it.
- **Drive letters.** E: and F: swapped while stopped, and F:'s volume moved to
  H:: their journal IDs differ from the saved ones, so the service scanned
  (13 s) instead of resuming, and live changes landed on the right volume.
- **A fixed exFAT volume** (G:, 5,000 files) was walked and kept current by
  the watcher (a moved folder, new files, a deleted folder).
- **1.2 million entries.** 700,000 empty files on B: brought the index to
  1,277,018 entries. Full scan 31 s; store 341 MiB; restart 2.3 s (1.8 s
  loading, 0.5 s placing the saved names); 200 to 250 MiB private.
  `compass <query> --limit 20` took 43 to 65 ms (`*.txt` 112 ms). A burst of
  30,000 new files, a moved folder and 100,000 deletions was replayed without
  a scan. With B:'s journal at 128 MB, a rename of 599,000 files, 150,000
  deletions and 60,000 new files made while stopped were replayed at the
  start: resumed in 0.5 s, caught up 7.9 s after the start.

**Folder dates.** One folder's modified date (`F:\churn`, emptied while
stopped) differed by 78 s between the scan after the resume and the rebuild a
minute later: dates come from directory listings, which NTFS refreshes
lazily (ARCHITECTURE.md §9).

**Defects found.**

- **New NTFS volumes have no journal**, and Compass does not create one:
  `FSCTL_QUERY_USN_JOURNAL` failed with error 1179
  (`ERROR_JOURNAL_NOT_ACTIVE`) on both freshly formatted volumes, which were
  then walked and watched (`scan.journal_unavailable`, info). Issue #95;
  the service creates it since (see "Missing journals created", 2026-12-04).
- **One root without a journal costs every volume its resume.** With E: and F:
  unjournaled, or G: on exFAT, every start was a full scan of all volumes
  (10 to 19 s here; "not resuming from the saved index: it was not left
  complete"), and so was the periodic check 15 minutes later. Issue #93.
- **A volume removed while running** (E: detached): replay failed (`open
  volume`, error 2), a full scan of all volumes dropped E:'s entries, and
  `scan.failed` for `E:\` then left the index incomplete (searches exit with
  3) and a full scan due every 15 minutes while the volume is away. Issues
  #93 and #94.
- **A volume that arrives while running is not indexed** until a restart:
  the roots are read once, at start, so no scan, periodic or forced, reaches
  it. One removed while stopped is simply not a root at the next start.
  Issue #94.
- **An exFAT volume ejected through Explorer** while watched was not noticed:
  its 4,500 entries stayed in the results and the index stayed complete.
  Issue #94.
- A burst of deletions logs `scan.access_denied` warnings for files whose
  deletion is pending (107 for 8,000 files on C:); none outlives the
  deletion's journal record.

## Recovery per volume (2026-11-25)

Issue #93, on the same VM and volumes (B:, C:, E:, F: journaled; G: exFAT),
1.14 million entries, with a release build of the change in place of the
installed service and CLI:

| Case | Before (one unit for everything) | After (per volume) |
| --- | --- | --- |
| first start of the new build (saved notes in the old format) | | full scan, 33.6 s |
| restart, every volume journaled | resume, about 2.3 s | `resumed 4 of 4 volumes`, complete 1.8 s after the start |
| start with G: (exFAT) added | full scan of every volume | `scan of G:\`, 4.3 s; complete 7.9 s after the start |
| restart with G: | full scan of every volume | `scan of G:\` only, 4.2 s; files made on C: and G: while stopped found |
| F:'s journal discards records while running (error 1181) | full scan of every volume | `scan of F:\`, 4.7 s; 2,000 files made on C: and 300 on G: meanwhile all found |
| E: detached while running | full scan of every volume | `scan of E:\`, 4.0 s (E: stays incomplete, issue #94) |
| E: back, G: gone, while stopped | full scan | `scan of E:\`, 4.2 s; G:'s entries dropped (`g: is not indexed any more`) |
| the periodic check, 15 minutes after a start with G: | full scan of every volume | `scan of G:\`, 4.1 s |
| F:'s journal deleted while running (error 1179) | full scan of every volume | `scan of F:\`, 4.0 s, walked and watched from then on; 500 files made on F: right after the deletion, 200 on C: and 50 on F: later all found; with a journal again, F: was scanned at the next start and resumed at the one after |
| a stop while a scan of G: copies the other volumes (0 to 2 s into it) | | the service stopped about 208 ms after the request each time (`cancelled by stop request`); see below for stops later in the scan |

A scan of some volumes copies the kept ones into the new index: 1,136,905
entries of four volumes in 2.4 to 2.7 s (`kept N entries of M other
volumes`), then about 1.8 s to save. No kept volume was enumerated again (no
`MFT records enumerated` line for it). Private memory stayed at 206 to 211
MiB, as before.

After the review of the change (2026-11-26, same VM, 1.14 million entries),
with the stop flag also checked while the kept volumes' file names are
collected (every 4,096 names, and before each volume; placing a volume's
names in the new index is one step, not interrupted, and is part of the
time below):

- The copy took 2.3 to 2.4 s, of which 328 to 372 ms went to the kept
  volumes' file names (`their file names` in the `kept` line), over five
  restarts.
- Stops 0 to 2.1 s into the scan of G:, every 300 ms, all landed before
  the copy ended and stopped the service in 208 to 210 ms. Stops 2.4 to
  3.0 s in came after the copy, while the new index was written to the
  store (1.7 s, not interrupted), and took 1.0 to 1.6 s.
- Files made while stopped (300 on C:, 300 on E:, 100 on G:) and during a
  scan of G: (500 on C:, 200 on F:, 100 on G:) were all found, and the
  index then matched a rebuilt one apart from the modified dates of `E:\`
  and `F:\`, the folders the test's own files were made in (as below).

After these steps the index matched a rebuilt one: every path, the files over
1 MiB, the files modified this month, and E: and F: with size, dates and
attributes. Two folders' modified dates differed (`F:\` and `F:\churn`):
files were created and deleted in them after their volume's last scan, and
journal records for files do not refresh the folder's own entry.

## Drives connected and removed while running (2026-11-26)

Issue #94, on the same VM and volumes (B:, C:, E:, F: journaled; G: exFAT),
1.14 million entries, with a release build of the change in place of the
installed service and CLI; the VHDX volumes were detached and attached
again with `diskpart` (`s9-hotplug.ps1`). Three runs, the later two each
after a review; the figures are the second's, and the third, on the final
build, gave the same outcomes in every case, with times within a second of
these (B:'s departure 1.2 s, of which 0.58 s the store).

| Case | Before | After |
| --- | --- | --- |
| E: (21,129 entries) detached while 3,000 files were made and deleted on it | `journal.read_failed`, then `scan.failed` for E:, a scan of E: every 15 minutes, every search exits with 3 | the journal read fails with the drive gone and is held; 6.4 s after the detach `E:\ was disconnected; its 21129 entries left the index in 17.6ms`; complete, searches exit with 0, no scan |
| E: attached again | not indexed until a restart | `E:\ was connected`, 3.0 s after the attach; `scan of E:\`, 4.5 s |
| G: (exFAT, watched, 5,328 entries) detached | its entries stayed, the index complete | departure after 7.5 s, in 5.9 ms; complete |
| G: attached again | not indexed until a restart | arrival after 5.0 s, scan 4.0 s; a file made after the replug found (watched anew) |
| E: and F: swap letters in one `diskpart` run, and back | | `another volume is on E:\` and on F:\; each leaves and is scanned (both in one scan, 4.4 s); each marker file under the right letter; the swap back reads `cannot be read: another volume is on its letter`, no `journal.read_failed` |
| `config.json` lists C:, E:, F:, G:; E: detached | | `scan.drive_missing` for `E:\`, complete false, a search exits with 3; across a restart still so, with no scan of E: |
| that E: attached again | | arrival after 1.6 s, `resolved: missing:e:`, scan 2.9 s, complete, exit 0 |
| B: (560,566 entries) detached | | departure after 7.7 s, in 1.6 s, of which 0.8 s the store; private memory 204.7 MiB before, 119.6 MiB after |
| B: attached again | | `scan of B:\`, 8.7 s; private memory 201.1 MiB |

A departure is noticed by the drive probes every 5 s and confirmed by a
second miss, so 5 to 10 s after the detach. Removing B:'s 560,566 entries
took 1.6 s: the store's delete (0.8 s, before the state is locked) and then,
under the state and index locks, the records and file names leaving the
live index (about 0.8 s, during which searches wait). An arrival is
scanned on its own, keeping the other volumes (`kept N entries`, 1.4 to
2.5 s of each scan).

After these steps the index matched a rebuilt one: every path, the files over
1 MiB, the files modified this month, and E:, F: and G: with size, dates and
attributes (no difference at all this time).

### Parked drives (2026-11-26)

The same VM, with departed journaled drives parked (`s10-parked.ps1`),
before and after a review; the figures are the later run's:

| Case | Before (dropped) | After (parked) |
| --- | --- | --- |
| E: (21,129 entries) detached | entries dropped | parked in 67 ms, a 3.6 MB file `e-<journal id>.db` |
| E: attached again | `scan of E:\`, 4.0 s | `resumed from where it was parked`, entries back in 0.1 s, no scan; a file made after the resume found |
| files made and deleted on E: while the service was stopped, then E: detached and the service started | | at the start `E:\ is not here; what was saved of it is kept`; E:'s entries not served; attached again, resumed: the new file found, the deleted one gone |
| E: parked while running, attached while stopped | | at the start `E:\ is back`, resumed with the other volumes (`resumed 4 of 5 volumes`), no scan |
| B: (560,568 entries) detached, then attached | departure 1.6 s, `scan of B:\` 8.7 s | parked in 1.8 s (1.3 s the store), a 95 MB file; resumed in 2.0 s, no scan |
| G: (exFAT) detached | | not parked (no journal); scanned when back, 4.2 s |
| E: parked, the clock moved 29 days on, the service restarted | | kept |
| the same at 31 days | | `deleting the parked state of e:` at the start |
| E: parked, the clock moved 40 days back, then 31 days on from there | | kept at first (the departure in the future counts as now), deleted 31 days later |
| an exclusion under E: added while E: was parked | | at the start `not resumed from where it was parked: its roots, its exclusions or the version changed`; the excluded file never served; E: scanned |

The hot-plug scenario above, run again with parking, resumed every journaled
drive that came back instead of scanning it, the swapped E: and F: included
(each found its own parked file by its journal ID). The index then matched a
rebuilt one: every path, and E:, F: and G: with their metadata apart from the
modified dates of the folders the test's files were made in (as above). On
C:, up to eight of Windows Update's own log files (`C:\Windows\Logs\waasmedic`,
the oldest ones, which it deletes as it writes new ones; it did so often after
the clock changes) were listed before the rebuild and deleted before it read
them. Afterwards the live index and the disk listed the same 137 files in
that folder, four times over a minute.

### Reading through a letter only on positive evidence (2026-11-28)

`s9-hotplug.ps1` and `s10-parked.ps1` again, on three builds of the review
fixes (scans, journal batches, retries and watcher changes committed only
while the letter positively holds the volume; scans held for the drive
probes). Every check passed on each, with no `scan.failed`,
`journal.read_failed` or error in the service log, and the times were those
above: departures noticed in 5 to 7 s, E: resumed in 0.1 to 0.16 s, B:
parked in 1.6 s and resumed in 2.4 to 2.5 s, G: (exFAT) scanned in 3.6 s
with a file made after it came back found, a full rebuild in 33 to 39 s.
Compared with a rebuild, the index differed only in the folder modified
times of E: and F: (as above) and in system files on C: that changed during
the runs.

One correction to the run above: E: and F: swapping letters resume only
from a file parked under the letter each comes to. With the `parked` folder
empty at the start, the first swap scanned both (3.8 s for the two) and the
swap back resumed both; the earlier run had found files that previous runs
had parked.

None of these scenarios reached the paths that only a race does (a scan or a
journal batch that ends unconfirmed, held work released by a later probe,
scans deferred while a unit may still be parked); unit tests cover those.

## Units not indexed any more, left out at the start (2026-11-28)

The test VM of the sections above (1.07 million entries on B:, C:, E:, F:
and the exFAT G:), the installed service, the build before issue #97 and
the one after it run back to back (`s11.ps1`). A marker file on the volume
that leaves was searched every 100 ms from the start; times are from the
start of the service.

| Case | Before | After |
| --- | --- | --- |
| G: (exFAT, 5,328 entries, cannot be parked) detached while stopped | marker served from 1.5 s to between 2.0 and 5.6 s; a rebuild of the kept volumes (`kept 1064677 entries` 2.0 s, store 1.6 s, 3.6 s in all); complete at 5.6 s | never served; `its 5328 saved entries are left out`, removed from the store in 7 ms, no rebuild; complete at 2.0 s |
| F:\ (21,244 entries) taken out of `config.json`, E:\ kept | marker served at 0.11 s, a 72 ms rebuild | never served; removed from the store in 18 ms, no rebuild; complete at the first poll, 0.11 s |
| roots narrowed from every drive to E:\ and F:\ (B:, C: and G: leave, 1.03 million entries) | a 1.5 s rebuild | left out of the published index at once; removed from the store in 2.1 s (searches answered meanwhile, as incomplete), no rebuild |

When most of the index leaves, the store's deletes take longer than a
rebuild of what is left would (2.1 s against 1.5 s), but nothing that left
is served meanwhile. After each run with the new build, the index matched a
rebuilt one: every path, the files over 1 MiB, the files modified this
month, and E: and F: with their metadata, apart from E:'s root folder
modified time (as in the sections above). G: attached again was scanned on
its own (3.7 s) and the marker found.

## Directory times read again after a name changes (2026-11-30)

Issue #110: replay reads again, by file ID, each directory an entry was
added to, removed from or renamed in, and the walk takes a subdirectory's
times from the handle it lists it through. Measured on the test VM (Windows
11, 6 logical processors, 3.3 GiB), installed service, release builds of
`main` (aed6b5a) and of the change (e6032be), back to back, run as `main`,
change, change, `main` (`x110b.ps1`), with `C:\` as the only root (514,600
entries) and 20,000 empty directories made for the backlog:

| Measure | `main` | Change |
| --- | ---: | ---: |
| First scan (install to complete) | 27.27 s (cold cache), 11.85 s | 11.74 s, 11.88 s |
| Rebuild | 10.12-12.09 s | 10.43-11.18 s |
| Peak private during a rebuild | 236-250 MiB | 233-243 MiB |
| Service CPU in 60 s with nothing changing | 0 ms | 0 ms |
| One file added to each of the 20,000 directories while stopped: all found after the start | 3.21 s, 3.26 s | 3.72 s, 3.73 s |
| Service CPU from the start until then | 2.05 s, 2.11 s | 2.66 s, 2.69 s |

The walk's extra `GetFileInformationByHandle` per directory is within the
noise of a whole-drive scan. Reading 20,000 directories again costs about
0.5 s of catch-up and 0.6 s of CPU, about 30 µs each; a buffer holds at
most about 13,000 of them, so a stop, checked between buffers, waits at most
some 0.4 s longer.

The directory times themselves (`x110j.ps1`, the 4 GiB NTFS test volume
E:, roots `E:\` and `F:\`, a fresh fixture per run in which a file added to
a directory left its parent's copy of the directory's time behind): a file
added to five directories while the service ran, then, while it was
stopped, files added to, removed from and moved between sixteen others and
one created and deleted in `E:\`. Every directory row was compared with the
time read from the directory itself, last:

| Index | `main` | Change |
| --- | --- | --- |
| After live replay (the five directories) | 5 of 5 wrong | 0 wrong |
| Resumed | 20 of 39 wrong, `E:\` included | 0 of 61 wrong |
| Rebuilt | 16 of 39 wrong (the listed copies) | 0 of 61 wrong |

With the change the resumed index's metadata on E: was the rebuilt one's,
also with BitLocker turned on and off on E: while the service was stopped
(0 of 105 wrong), the case of #39's scenario J where the issue was found.

Stopping during such a catch-up (`x110s.ps1`, change at 61038db against
`main`; three rounds each): while stopped, one file added to each of the
20,000 directories and a directory of 20,000 files in 200 subdirectories
renamed; the service started, and stopped as soon as it answered (0.11 to
0.16 s after the start). The stop took 0.41 s in every round with the
change and 0.21 to 0.41 s with `main`. After each restart all 20,000 files
were found and the renamed directory's 20,000 files were under its new name
only. At the end, the resumed index under the fixture matched a rebuilt one
row for row with the change (100,203 rows, metadata included); with `main`
the 20,000 directories' times differed. The log does not say whether a stop
came while a buffer was applied or before replay began; the elevated
`live_resume` test covers the buffer a stop cuts short.

## Missing journals created (2026-12-04)

Issue #95, on the test VM (Windows 11 build 22621.6060), with fresh
expandable VHDX volumes, which Windows reports as fixed drives.

**What NTFS gives.** `FSCTL_CREATE_USN_JOURNAL` on a volume whose journal is
not active (error 1179), each journal deleted and confirmed absent before
the next request, read back at once with `FSCTL_QUERY_USN_JOURNAL`:

| Volume | Asked (maximum, delta) | Got |
| --- | --- | --- |
| 4 GB | 32 MiB, 8 MiB | 2 MiB, 512 KiB |
| 4 GB | 32 MiB, 4 MiB | 2 MiB, 512 KiB |
| 4 GB | 0, 0 | 2 MiB, 512 KiB |
| 4 GB | 16 MiB, 4 MiB | 16 MiB, 4 MiB |
| 4 GB | 31 MiB, 8 MiB | 31 MiB, 7.75 MiB |
| 4 GB | 33 MiB, 8 MiB | 33 MiB, 8 MiB |
| 4 GB | 128 MiB, 8 MiB | 128 MiB, 8 MiB |
| 300 MB | 32 MiB, 8 MiB | 1 MiB, 256 KiB |
| 12 GB | 32 MiB, 8 MiB | 4 MiB, 1 MiB |
| 64 GB, 256 GB, 1 TB | 32 MiB, 8 MiB | 32 MiB, 8 MiB |

Exactly 32 MiB is taken like 0, NTFS's default, which it scales down on
volumes under about 64 GB; no Microsoft document found says so (measured
behaviour). This is also why `fsutil usn createjournal m=33554432 a=8388608`
left 2 MB and 4 MB journals in the #40 run. On an existing journal the same
call only grew the values (asking 64 MiB after 128 MiB left 128 MiB). The
creation works on a volume handle opened with `GENERIC_READ`. Compass asks
32 MiB / 8 MiB and reports what it got (user decision 2026-12-04).

**The service** (release build of the change, installed with
`compass service install`, no `config.json`; scenario `s95.ps1`):

| Case | Result |
| --- | --- |
| first start: E: (4 GB, 5,000 files, no journal), F: (NTFS attached read-only), X: (300 MB NTFS, no journal), V: exFAT, W: FAT32 | full scan 24.4 s; journals created on E: (2 MiB) and X: (1 MiB), `scan.journal_created` for each; F: `no journal was created: it is read-only`; V: and W: walked as before |
| 300 files made on E: right after | found within 4 s, through the journal |
| the next 40 s of drive polls (E:'s journal went from absent to active) | no scan |
| stopped; 400 files made on E:, a folder renamed, one deleted, 3,000 files made and deleted; started | `resumed 3 of 6 volumes` (C:, E:, X:) in 0.27 s, the walked F:, V:, W: scanned in 2.4 s; the index then matched a rebuilt one (every path, files over 1 MiB, files modified this month, and E: with sizes, dates and attributes: no difference) |
| E:'s journal deleted while running (`fsutil usn deletejournal /d`), 200 files made at once | replay failed (1179), `scan of E:\` 2.4 s, a new 2 MiB journal; the 200 files and 100 made later found. The deletion ended before the scan, so the in-progress case (1178) did not occur |
| `"create_journals": false`, H: (2 GB, no journal) added while stopped | H: walked and watched, `no journal was created: create_journals is false in config.json`, its 300 files found |
| the setting removed, restart | H: scanned with a new journal |
| J: (2 GB, no journal) attached while running | `scan of J:\` 2.6 s, a new journal, its 300 files found (some made during the scan) |
| `"roots": ["G:\\Alias"]`, a junction to `G:\Data` on a volume without a journal | none created (`G:\Alias is not that volume's own folder`), walked and watched; a file made in `G:\Data` found as `G:\Alias\new95.txt` |

The ignored `a_missing_journal_is_created_on_the_volume_named_only` test
passed on a fresh volume labelled `COMPASS-J95` (named by its GUID path):
another serial refused with the journal still absent, then created, then a
second call with other sizes left it unchanged. Named with another volume's
GUID, it stopped at the label check.

After the review of the change (the creation logged when it is made, a
removal or stop checked again just before it), a K: (2 GB, no journal)
attached while running was scanned in 2.5 s with a new 2 MiB journal, its
creation logged once, a second before the scan finished, and its 300 files
found. With the permit also asked inside `create_usn_journal`, the ignored
test (now with a withdrawn call that must leave the journal absent) passed
again on a fresh T:, and an M: attached while running got its 2 MiB journal
the same way.

## Watched-only units left out of the store (2026-12-08)

Issue #106, on the test VM: C: (NTFS with a journal, about 511,000 entries)
and X:, a 4 GB expandable VHDX formatted exFAT holding 200,000 empty files in
200 folders (200,203 entries). Release builds of `main` (4581a39, "old") and
of the change (1d52ef8, "new"), each installed with `compass service install`,
no `config.json`, measured back to back.

| | Old | New |
| --- | --- | --- |
| fresh `index.db` | 207.2 MB, 50,576 pages; 710,896 rows (C: 510,693, X: 200,203) | 192.7 MB, 47,050 pages; 511,001 rows, all C: |
| first scan: `index written to the store` | 2.2 s (scan 10.6 s) | 2.2 s (scan 11.5 s) |
| X: disconnected: its 200,204 entries leave the index | 86 to 97 ms, of which the store 73 to 85 ms | 12 to 17 ms, of which the store 0.1 ms |
| X: connected (3 times): copy of C:, store write, whole scan | 1.1 s, 1.1 s, 3.1 s | 1.1 s, 0.9 to 1.1 s, 3.0 to 3.2 s |
| 5,000 files made on X:, then deleted: the service's write bytes | 1.19 MB, then 99 KB | 0.70 MB, then 21 KB |

An arrival still costs about the same: its save compares the whole index,
and C:'s 511,000 rows dominate it (#103). What the change saves is the
200,000 rows a watched drive no longer adds to the file and to every
whole-store comparison, and the store's part of a departure. The writes left
during the churn on X: are not the store's X: rows (none are kept); C:'s own
journal batches and the log write during that time, and this run does not
separate them.

**An old store, started by the new build.** The old build's file (710,911
rows, 207.5 MB, 93 free pages) was resumed for C: (510,707 entries loaded in
1.6 s, replay caught up) while X: was scanned; that first save, which also
deleted X:'s 200,204 rows by key range, took 968 ms (`scan of X:\ finished in
2.2s`). Afterwards the file held 510,712 rows, all C:, and 3,667 free pages
(14.3 MB): SQLite reuses them but does not shrink the file without a vacuum,
so a store written by an older build keeps its size.

**Resumed against rebuilt.** With the new build stopped, 300 files were made
in 10 folders on C: (15 of them 1.3 MB), two folders renamed, 50 files
deleted, a file renamed, a hard link made, folders moved within C:, and on
X: 50 files made, a folder deleted, another renamed and 2 files deleted. The
start resumed C: from the store (`resumed 1 of 2 volumes ... in 241ms`) and
scanned X:; the index then matched one rebuilt with `compass index rebuild`
(every path, files over 1 MiB, files modified this month, and X: with sizes,
dates and attributes: no difference). A plain restart did the same and
settled complete.

## Short queries and wildcards on 1.36M entries (2026-12-08)

Issue #3: one- and two-character queries and wildcards visited every record.
Ranked searches now walk a *tier* first (the names that could rank highest:
those starting with the query's first character and the applications for a
short query, the applications for a wildcard, the names containing the query
for ranked fuzzy) and stop once nothing else can enter the top `limit`
([compass-core](architecture/compass-core.md), *Tiers*). Results are
unchanged by construction.

**Corpus.** The development machine (not the VM), release builds of `main`
(fee7d96) and the branch, back to back. 1,360,636 entries: the user profile,
both program folders, `ProgramData` and `Windows`, saved to a store by
`examples/walk_save.rs` (a foreground host keeps no entries since #106) and
loaded by `typing_bench --db`. The pipe and window figures use a foreground
host scanning the same folders (1,362,037 entries).

**Core** (`typing_bench --db`, the launcher's requests: `rank`, `kind any`,
limit 50, fuzzy as `input::fuzzy_by_default`, 23 traces including `*.pdf`,
`*.docx` and `report*`; 10 rounds, 1,970 searches):

| Query | p50 before | p50 after | p95 before | p95 after |
| --- | ---: | ---: | ---: | ---: |
| 1 character | 64.3 ms | 8.5 ms | 73.4 ms | 16.0 ms |
| 2 characters | 48.0 ms | 5.5 ms | 57.1 ms | 7.6 ms |
| 3 to 5 | 42.5 to 43.9 ms | 0.6 to 1.6 ms | 49.7 to 51.8 ms | 3.6 to 8.7 ms |
| 6 to 10 | 38.7 to 41.8 ms | 1.1 to 2.8 ms | 45.0 to 48.3 ms | 8.0 to 16.6 ms |
| 11 and more | 7.4 ms | 6.3 ms | 13.0 ms | 12.1 ms |
| wildcards | 0.7 ms | 0.1 ms | 161.7 ms | 5.9 ms |
| all | 42.8 ms | 2.5 ms | 68.3 ms | 12.2 ms |

- The slowest medians were `*` (161 ms), `*.`, `*.p` and `*.d` (117 ms) and
  one-letter queries (63 to 72 ms); now `microsoft` and its prefixes (13 to
  17 ms, thousands of names contain it) and `r` (16 ms).
- `typing_bench --dump` wrote every result of every query, from builds run
  back to back: identical (172 queries, 7,476 rows). Runs a minute or more
  apart differ even for one build, because the recency bonus moves with the
  clock.

**Searches that cannot stop early** (median of 9, `kind any` unless said):

| Query | Before | After |
| --- | ---: | ---: |
| `qz` (rare pair) | 36.7 ms | 36.0 ms |
| `a` under a folder with 12 matches | 14.5 ms | 15.0 ms |
| `*` with `kind dir` (no tier) | 58.4 ms | 58.6 ms |
| `q` with `kind dir` | 11.3 ms | 0.1 ms |
| `zqxj` fuzzy, no match | 36.3 ms | 2.2 ms |

A tier that cannot settle costs its own walk, about 1 to 3 ms here; the
per-record check is inlined into the walk, without which a full pass was
about 7 % slower. A tier is not built from a list holding more than a
quarter of the records: on the synthetic million below, where every name
contains `doc`, ranked fuzzy `docum` took 85 ms with it and 64.5 ms without
(66 ms before).

**Pipe** (`typing_bench --pipe`, one connection per search): all searches p50
44.6 → 2.9 ms, p95 73.1 → 13.5 ms; one character p95 75.3 → 18.1 ms;
wildcards p95 163.7 → 6.2 ms.

**Window** (`bench.mjs`, 244 keystrokes, release launcher on the host's
pipe, this machine's catalog, 100 % scaling):

| | Before | After |
| --- | --- | --- |
| All keystrokes | p50 54.1, p95 109.1 ms | p50 13.8, p95 27.4 ms |
| 1 or 2 characters | p50 74.0, p95 175.3 ms | p50 24.8, p95 27.6 ms |
| 3 to 5 characters | p95 90.3 ms | p95 26.6 ms |
| 6 and more | p95 60.6 ms | p95 15.7 ms |
| `*.pdf` trace | p50 122.7, p95 176.4 ms | p50 12.4, p95 15.1 ms |
| Burst of 7, last keystroke to paint | 75 to 81 ms | 5 to 8 ms |

**Memory and load.** `memory_report` 192.0 → 195.2 MB (+3.1 MB, 1.6 %): 2.7
million more postings (first and last character, applications). Loading the
store: 2.43 → 2.54 s.

**Synthetic million** (`benchmark_one_million_entries`): unchanged within
noise (exact 28 → 31 µs, substring 23 → 25 µs, wildcard 77 → 87 µs, fuzzy
short 1.41 → 1.35 ms, ranked `d` 57 → 56 ms; payload 114.4 → 116.5 MiB). Its
names nearly all start with `d` and contain `doc`, so no tier applies.

## A drive connected without copying the others (2026-12-08)

Issue #103, on the test VM: C: (NTFS with a journal, about 514,000 entries)
indexed, then 1 GB expandable VHDXs attached and detached while the service
ran: an exFAT drive of 5 folders of 20 files (no journal, so scanned at
every arrival) four times, three new NTFS drives of the same shape (a
journal created, each scanned once), and an NTFS drive of 300 folders of
500 empty files (150,304 entries, 300,614 entries and names). Release builds
of `main` (c577a91, "old") and of the change ("new"), plus the change with
no append limit ("unlimited"), each installed with `compass service
install`, run back to back. Times from the service log; searches are
`compass --no-rank --limit 5 f1.txt` in a loop during each arrival.

| | Old | New | Unlimited |
| --- | --- | --- | --- |
| exFAT, 109 entries (4 arrivals): scan of E: | 2.2 s each (copy of C: 1.3 s, store 0.9 s) | 3 to 205 ms, usually 6 ms (store 0.2 ms, added in 0.1 ms) | 3.2 to 3.7 ms |
| NTFS, 109 entries (3 drives) | 2.2 to 2.3 s | 5.6 to 10.3 ms | 4.8 to 10.4 ms |
| NTFS, 150,304 entries | 3.4 s (copy 1.3 s, store 1.2 s) | 2.9 s: over the limit, copy of C: 1.3 s, scan added to it 1.4 s, store 0.53 s | 1.4 s: store 0.35 s, added in place in 109 ms |
| longest search during that arrival | 16 ms | 64 ms | 111 ms |
| scan of C: after its journal was deleted (copies the drive kept) | 9.1 s, store 0.9 s | 9.2 s, store 0.85 s | 6.5 s, store 1.7 s |

A small arrival now costs its own scan: the copy of the other volumes and
the comparison of every stored row are gone. Adding in place holds the
state's write lock and the index's for about 0.36 µs a row (109 ms for
300,614), during which searches wait; the 200,000-row `APPEND_LIMIT` bounds
that wait at about 75 ms, and a larger scan is added to a copy instead, as
before (the copy itself is unchanged, its save is now the scanned volume's
own). A rescan of a volume already indexed still copies the others.

A start that finds a new drive is the same case: with the service stopped,
an NTFS drive of 109 entries was attached; the start resumed C: (514,230
entries) and scanned the drive in 8.0 ms (store 2.7 ms, added in 2.3 ms)
while C:'s journal was still replaying.

**Resumed against rebuilt** (new build): an NTFS drive of 300 files and a
hard link arrived and was appended; then, each time on C: and on it, 30
files, a 1.3 MB file, a folder rename, 50 files, a hard link, two deletions
and a folder moved, made while running, after it left and came back (resumed
from where it was parked), and while the service was stopped. The start
resumed both volumes (`resumed 2 of 2 volumes ... in 217.2ms`) and the index
then matched one rebuilt with `compass index rebuild`: every path, files over
1 MiB, files modified this month, and the drive with sizes, dates and
attributes, no difference.

## Files held open while written (2026-12-10)

Issue #38, on the test VM (Windows 11 build 22621.6060), `C:` (NTFS), with
PowerShell scripts and no Compass code: a file created with `FileStream`
(`FileAccess.Write`, `FileShare` `ReadWrite, Delete`) and kept open while it
was written, its journal read with `fsutil usn readjournal C: csv`.

| Written while open | Directory listing (`cmd dir` of the folder with `*`, `DirectoryInfo.EnumerateFiles`) | `cmd dir` with the file's exact path | A second handle's length | Journal records |
| --- | --- | --- | --- | --- |
| 26 bytes, then 26 more each minute for 10 minutes | 0 bytes and the creation time throughout | not tried | not read | `File create`, then `Data extend` at the first write, nothing after |
| 4 × 1 MiB, one every 0.7 s, then closed | not tried | the live size after each write | the live size | the same two, then `Data extend \| File create \| Close` at the close |
| 4 × 26 bytes, then 3 MB, then 26 bytes, then closed | 0 bytes until the close, then 3,000,130 | not tried | not read | not read |

So the listing a scan reads can hold a size and time older than the file
for as long as it stays open, and for these repeated extensions the journal
recorded nothing after the first one until the close. Another kind of change
can still give a record while the file stays open. The exact-path result is
the command's on this build, not a guarantee.

The retained journal (44,283 records, about 8,800 files, since two days
before) also showed, without tracing which handles were open:

- `Close` records in batches 30 minutes apart: 28 at 00:19:48 and 46 in the
  minute of 00:49:49. The registry hive `SYSTEM` had a `Close` record every
  30 minutes, each followed by a `Data overwrite` record 4 s to 12 minutes
  later.
  What wrote these batches, and whether those files' writers kept them open,
  was not established. The test file above was open across the 00:49:49
  batch and was not in it, so the batches bound nothing.
- 77 files whose last record was a data change without a `Close`: registry
  hives and their logs, event logs, ETW traces, browser and SQLite
  databases. The oldest such record was 20 minutes old.

## A volume rescanned without copying the others (2026-12-13)

Issue #143, on the test VM: `C:` (NTFS with a journal, about 520,000 entries)
indexed, with 1 GB VHDXs attached: exFAT drives of 109 entries and of 150,304
entries (no journal, so watched and rescanned every 15 minutes) and an NTFS
drive of 315 entries. Release builds of `main` (82cd7b3, "old") and of the
change ("new"), each run as the service with an empty data directory, back to
back. Times from the service log; searches are `compass --no-rank --limit 5
f1.txt` in a loop, "incomplete" one that exited 3.

| The 15-minute rescan, nothing to change | Old | New |
| --- | --- | --- |
| E: (109 entries): scan | 2.4 s (copy of C: 1.4 s, store 0.97 s) | 4.9 ms (store 0.2 ms) |
| E: and the 150,304-entry drive: scan | 2.5 s (copy 1.4 s, store 0.98 s) | 334 ms (store 36 ms) |
| searches incomplete during each | 76 and 81 | 0 and 10 |
| longest search during each | 14 and 19 ms | 9 and 10 ms |

The pass over the live index that finds nothing to change is inside those
times: all of the first scan of the new build took 4.9 ms beside 520,000
records.

A drive's first scan took the same time, one sample each unless two are
given: 2.3 and 10.4 ms for the 109-entry drive (the section below saw 3 to
205 ms), 959 and 950 ms for the 150,304-entry one, 11.4 and 10.7 ms (old)
against 9.6 and 10.7 ms (new) for the NTFS one.

**`C:`'s journal deleted** (NTFS drive attached, two runs each). `C:` is
scanned while the deletion is still going on, without a journal, then again.
The first scan took 6.8 and 7.0 s (old), 6.7 and 6.8 s (new, over the limit
from the start, copied as before). The second took 10.9 s twice (old) and 11.9
and 12.2 s (new): the first left `C:` without names, so the second was scanned
alone and only then added to a copy (1,039,339 entries and names, 1.4 s). The
longest search during these scans was 166 ms (old) and 70 ms (new).

**Resumed against rebuilt** (new build): the NTFS drive's journal was deleted
and files changed before the service saw it; the rescan was applied in place
(49 entries added or changed, 32 removed, 333 names, in 0.2 ms) and matched
the changes. Then, on that drive and on `C:`, files and folders were created,
deleted, renamed and moved while running, and again while the service was
stopped. The start resumed both volumes without a scan, and the index matched
one rebuilt with `compass index rebuild`: every path, files over 1 MiB, files
modified this month, and the changed folders with sizes, dates and attributes,
no difference.

Not measured: a rescan changing close to `APPEND_LIMIT`, a compaction during
publication, and a unit withheld at confirmation.

## The animated Christmas look (2026-12-23)

Issue #248, on the development machine (Ryzen 5 7600X, 12 logical
processors). Release build of the change, the launcher and all its WebView2
processes: processor time over 30 s, after 5 s in the state, as a share of one
core. The season is chosen with `COMPASS_UI_TODAY`, so "off" (29 December) is
the same build drawing no decoration; 1.2.0's decorations did not move once
shown. Two runs on, two off (one for the results view), back to back.

| The launcher's window | Season off | Season on |
| --- | --- | --- |
| open on the empty bar (snow and lights) | 0.15 and 0.98 % | 7.73 and 8.34 % |
| open on results (lights only) | 0.15 % | 5.00 and 3.91 % |
| hidden | 0.16 to 0.41 % | 0.16 to 0.36 % |

The cost is paid only while the window is open, a few seconds at a time, in
the last week of December and with the switch on. Not measured: the desktop
compositor's share, memory, and a machine without a graphics processor.

## What an account may see on Linux (2026-12-26)

Issue #226. The core alone, release builds of `main` (5ba04c3, "old") and of the change ("new"), on the development
machine (Ryzen 5 7600X): a tree of 1,000,001 generated entries, up to 9 levels deep, 76,924 of them folders. Each
number is the median of 15 searches, and each cell the range over the runs, which were alternated.

| Search | Old (5 runs) | New, sees everything (5 runs) |
| --- | --- | --- |
| `e`, ranked, 50 results | 18.3 to 18.9 ms | 18.2 to 19.0 ms |
| `re`, the same | 15.5 to 15.9 ms | 15.7 to 16.6 ms |
| `report`, the same | 12.4 to 13.3 ms | 12.6 to 13.0 ms |
| `reprot da`, the same (no result) | 1.34 to 1.36 ms | 1.34 to 1.38 ms |
| `*7*.rs`, 86,604 results | 50.4 to 52.6 ms | 51.6 to 55.0 ms |
| everything | 371 to 375 ms | 375 to 385 ms |

The new build looks at the clock at every 64th name, so that no search takes more than about 10 s
([why](architecture/compass-core.md#how-long-a-search-may-take)).

The same build under Linux's path rule, for an account that sees a part (three runs; the sight, made once per search, included):

| Search | Sees everything | Limited, every folder closed to others but open to it | Limited, one folder in 7 closed |
| --- | --- | --- | --- |
| `e` | 18.3 to 20.2 ms | 24.2 to 26.6 ms | 14.3 to 15.9 ms |
| `re` | 15.8 to 16.6 ms | 19.3 to 19.9 ms | 11.7 to 12.2 ms |
| `report` | 12.4 to 12.8 ms | 15.3 to 16.0 ms | 9.1 to 9.5 ms |
| `reprot da` | 1.33 to 1.36 ms | 2.2 ms | 1.4 to 1.5 ms |
| `*7*.rs` | 52.5 to 56.6 ms | 57.3 to 58.1 ms | 35.0 to 37.7 ms (41,457 results) |
| making the sight | | 1.7 to 2.4 ms | 0.2 to 0.5 ms |

The permissions of the 76,924 folders took 4.1 MiB beside an index of 87.4. In a hash map the sight took 2.3 to 3.0 ms, also with equal
permissions stored once, so the cost was the random order.

**The scan on Linux**, on the Ubuntu 24.04 VM (ext4, 627,858 entries, 75,519 folders, 824 of them not open to
all, warm cache), a foreground host run as root, 8 scans each, alternated: 2.07 to 2.10 s (old), 2.17
to 2.23 s (new), so about 1.5 µs per folder for its second `statx` and its ACL. The peak memory went from 82.3 to 82.6 MiB.

**The scan on Windows**, where an entry only carries one more field: 852,904 entries, a foreground host without administrator rights,
6 scans each, alternated: 12.9 to 13.1 s and at most 166 MiB with both builds.

## Hard links on Linux (2026-12-26)

Issue #227. The installed service on the Ubuntu 24.04 VM (ext4, the whole disk followed, about 648,000 entries): the build before
the change ("old") and with it ("new"), five rounds each, alternated. CPU is the service's own time, up to 3 s after the last write.

| What | Old | New |
| --- | --- | --- |
| The whole scan | 2.4 s, peak 84 MiB | 2.4 s, peak 84 MiB |
| 60,000 ordinary files created in 1.7 s: the last one found after | 1.76 to 1.85 s | 1.81 to 1.86 s |
| the same, CPU | 350 to 410 ms | 380 to 410 ms |
| the same, memory after it | 92 MiB | 93 MiB |
| The same files written again: the last one right after | 2.01 to 2.15 s | 2.00 to 2.05 s |
| the same, CPU | 1.70 to 1.85 s | 1.68 to 1.73 s |
| An ordinary file written for 15 s, CPU | 90 to 110 ms | 90 to 110 ms |
| A file with two names written through one: the other name right after | not within 10 s | 206 to 215 ms |
| One with 1,000 names: the last name right after | not within 10 s | 200 to 216 ms |
| A file with two names written for 15 s, CPU | 100 to 110 ms | 220 to 230 ms |
| One with 1,000 names written for 15 s, CPU | 90 to 110 ms | 670 to 680 ms |
| `cp -al` of 60,000 files (0.9 s): the last name found after | 1.10 to 1.17 s | 0.98 to 1.03 s |

So an ordinary file gains nothing from it and pays nothing for it. A file with several names costs one pass over the index for each batch of changes,
about five a second, and a read of each outdated name, which is most of it for 1,000 names.

A renamed folder is walked again. Until a file in it was found under the new path, with the 1.3.0 package on the same VM (512,126 entries):

| Entries in the folder | Found after | CPU |
| --- | --- | --- |
| 1,000 | 184 to 206 ms | 10 ms |
| 10,000 | 99 to 230 ms | 40 ms |
| 100,000 | 335 to 451 ms | 260 to 280 ms |
| 100,000, nothing of it in the disk's cache | 582 to 1,626 ms | 570 to 970 ms |
| 400,000 | 1,258 to 1,356 ms | 1,090 to 1,220 ms |
