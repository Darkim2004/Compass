# Benchmarks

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
