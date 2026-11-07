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

The benchmark also prints an estimate of the index's retained payload. It sums
entry storage, string and vector capacities, active flags, indexed path keys,
and nominal hash/tree entry slots. This is not process memory or service RAM:
allocator overhead, B-tree node overhead, and hash-table control storage are
excluded.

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
need on the order of 1–1.4 GiB, so memory is the main scale concern.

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
