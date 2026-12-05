# Compass architecture

This document walks through Compass piece by piece: what each crate and module
is responsible for, the data structures behind it, and how the pieces
cooperate when you search, when files change, and when the service starts and
stops. It is the authoritative description of the design and its invariants;
keep it in step with the code. [DEVELOPMENT.md](../DEVELOPMENT.md) covers
setup, the build and test loop, and change checklists;
[CODING_STANDARDS.md](CODING_STANDARDS.md) the coding conventions; planned
work and known bugs are GitHub issues.

## Contents

1. [The big picture](#1-the-big-picture)
2. [Following one search end to end](#2-following-one-search-end-to-end)
3. [`compass-core`: records, search and storage](#3-compass-core-records-search-and-storage)
4. [`compass-windows`: filesystem adapters](#4-compass-windows-filesystem-adapters)
5. [`compass-service`: the host](#5-compass-service-the-host)
6. [`compass-cli`: the `compass` command](#6-compass-cli-the-compass-command)
7. [Lifecycles: startup, full scans, live updates, shutdown](#7-lifecycles)
8. [Completeness: when results are trustworthy](#8-completeness-when-results-are-trustworthy)
   ([8.1 Conditions](#81-conditions))
9. [Threads and locking](#9-threads-and-locking)
10. [Security model](#10-security-model)
11. [Testing](#11-testing)
12. [Known limits and direction](#12-known-limits-and-direction)
13. [`compass-ui` and `ui/`: the launcher](#13-compass-ui-and-ui-the-launcher)

---

## 1. The big picture

Compass is a file finder in two halves. A long-running **host** process keeps
an index of every file and directory name (plus size, timestamps and
attributes) in memory, and keeps it current as the filesystem changes. A short
**CLI** process sends one query to the host over a local named pipe and prints
the results. Searching never walks the disk: it only consults the in-memory
index, which is why a query over millions of files takes microseconds to
milliseconds.

The Cargo workspace has five crates and produces two executables:

```mermaid
graph TD
    cli["compass-cli<br/><i>compass.exe</i>"]
    service["compass-service<br/><i>compass-service.exe + library</i>"]
    windows["compass-windows<br/>filesystem adapters"]
    log["compass-log<br/>rotating log file"]
    core["compass-core<br/>records, search, conditions, SQLite store"]

    cli -->|"Request / Reply types,<br/>request(), manage_service()"| service
    cli -->|"SearchRequest, local validation"| core
    service --> windows
    service --> log
    service --> core
    windows -->|"Entry, Condition"| core
    log -->|"Severity, Condition"| core
```

| Crate | Depends on | Role |
| --- | --- | --- |
| `compass-core` | nothing Compass-specific | The data model (`Entry`, `SearchRequest`, `Response`), the conditions every component reports with (`Condition`, `Severity`, the codes of §8.1), the in-memory `SearchIndex`, query parsing and matching, and the SQLite `Store`. No OS APIs, so it builds and tests on any platform. |
| `compass-log` | core | The size-capped, rotating log file that the service and the launcher write, one line per message, with the severity and, for a condition, its code (§5.1). Portable. |
| `compass-windows` | core | Turns the filesystem into `Entry` records: a portable recursive walker, fixed-drive discovery, and the raw NTFS APIs (MFT enumeration, USN journal reads, open-by-file-ID). Windows-only code is behind `cfg(windows)`. |
| `compass-service` | core, log, windows | The host: Windows service (SCM) integration, the foreground development host, the indexing worker, change tracking, persistence, the named-pipe server and client, and installation. Also a library, so the CLI can reuse its IPC client. |
| `compass-cli` | core, service | The `compass` command: argument parsing, local query validation, sending requests, formatting output, exit codes. |

A sixth crate, `compass-ui`, is the graphical launcher (§13). It is a client of
the host like the CLI, with its own executable and a web page in `ui/`; the rest
of this document is about the five crates above.

The host runs in one of two modes:

- **Installed service**: registered with the Windows Service Control Manager
  (SCM), running as LocalSystem, indexing the roots in `config.json` (every
  fixed drive by default). Because it is
  privileged it can read the NTFS Master File Table and USN change journal
  directly, which is much faster than walking directories.
- **Foreground**: started by hand with `compass-service --foreground` for
  development. It runs as the current user, indexes the current directory (or
  `COMPASS_ROOTS`), and uses a directory walk plus filesystem notifications
  instead of the privileged NTFS path.

---

## 2. Following one search end to end

Running `compass report --type pdf` touches nearly every layer:

```mermaid
sequenceDiagram
    participant CLI as compass.exe
    participant Client as service::windows::client
    participant Server as service::windows::server
    participant State as State (RwLock)
    participant Index as core::SearchIndex

    CLI->>CLI: parse args into SearchRequest
    CLI->>Index: search() on an EMPTY index (validation only)
    CLI->>Client: request(Request::Search)
    Client->>Client: open pipe (identification-level), wait if busy
    Client->>Client: verify pipe owner is SYSTEM/Administrators
    Client->>Server: [len][JSON request]
    Server->>State: read lock
    State->>Index: search(request)
    Index-->>State: matching entries
    State-->>Server: Response {entries, complete, indexing, conditions}
    Server-->>Client: SearchStart, SearchChunk..., SearchEnd frames
    Client-->>CLI: Reply::Search(Response)
    CLI->>CLI: print paths, warning messages to stderr, exit 0/1/3
```

1. **The CLI builds a `SearchRequest`** from its arguments (`--under` is made
   absolute here, because only the client knows its current directory, and
   the values of `compass_core::input` are resolved, §3.4).
2. **It validates locally** by running the query against an empty
   `SearchIndex`. Every parse error (a bad size like `>10XB`, a fuzzy query with
   wildcards) surfaces immediately without contacting the service.
3. **`compass_service::request`** opens the pipe, checks that it really belongs
   to the service, and writes the request as one length-prefixed JSON frame.
4. **The server thread** for that connection takes a *read* lock on the shared
   `State` and calls `State::query`, which runs `SearchIndex::search` and
   attaches the index's current completeness and conditions (§8.1).
5. **The reply is streamed as frames**, so a huge result set never needs to fit
   in one 4 MiB message. Each entry is serialized once, straight into the frame
   being filled.
6. **The CLI prints** one path per line (or JSON, or NUL-separated), writes
   warnings to stderr, and exits with `0` (matches), `1` (no matches), `2`
   (error) or `3` (the index is incomplete, so results may be missing).

---

## 3. `compass-core`: records, search and storage

The data model, query validation, path identity and the SQLite store are in
`crates/compass-core/src/lib.rs`; the index is in `index.rs`, the compiled
query in `matcher.rs`, the posting lists in `postings.rs` and the ranked
search (opt-in in the request, `SearchRequest::rank`) in `rank.rs`. What
people type for a filter in either client is resolved in `input.rs` (§3.4)
before a request exists.

### 3.1 The data model

**`Entry`** is one file or directory:

| Field | Meaning |
| --- | --- |
| `path`, `name` | Full path and final component, as Unicode `String`s. |
| `size` | `Option<u64>`; `None` for directories and whenever it is unknown. |
| `created`, `modified` | `Option<i64>` Unix seconds; `None` when unknown. |
| `is_dir` | Directory or not. |
| `attributes` | Windows attribute bits (`attribute::HIDDEN`, `READONLY`, `SYSTEM`, `DIRECTORY`, `ARCHIVE`, `REPARSE_POINT`). |

*Unknown is not zero.* A filter such as `--size '>0'` never matches an entry
whose size is `None`. This matters during an NTFS scan, where names are known
before metadata (see §7.2).

**`SearchRequest`** mirrors the CLI flags: an optional filename `query`, plus
`path`, `under`, `exact`, `case_sensitive`, `fuzzy`, `max_edits`,
`extensions`, `size`, `created`, `modified`, `kind`, `attributes`, `limit` and
`rank`. (`rank` was added later; the struct is `#[serde(default)]`, so older
clients and services interoperate, and an older service ignores it.)
Filters are carried as *strings* (`">10MiB"`, `">=2026-01-01"`) and parsed by
the index, so the CLI and service always agree on their meaning.

A plain query is a case-insensitive filename substring; fuzzy matching and
ranking are opt-in. `SearchRequest` and `Response` are shared by the CLI and
the service, so they are a compatibility contract: the CLI behaviour and exit
codes the README documents are kept.

**`Response`** is `entries` plus `complete`, `warnings` and `indexing`: true
while the index is still changing on its own (a full scan, the cached index
loading, the replay after a restart), so an incomplete reply that is not
indexing has a lasting gap that asking again will not fill (issue #5;
`#[serde(default)]`, absent from older replies), and `conditions`: what the
service knows to be wrong or worth knowing, each a `Condition` with a
severity and a stable code (§8.1; `#[serde(default)]`, absent from older
replies). `warnings` stays, holding the conditions' messages, for clients that
predate conditions; `Response::conditions()` returns the conditions, or one
legacy warning (code `legacy`) per message when a reply has only `warnings`
(`conditions_or_legacy`).

**`condition.rs`** defines the vocabulary of §8.1: `Severity` (info, warning,
error, fatal, ordered; a severity a newer peer invents deserializes as
warning, so its frame is not refused), `Condition` (`severity`, `code`,
`message`, an optional `path`, and a `count`, 1 by default, for a condition
that stands for several occurrences), and the `code` module, whose constants
are the codes (`code::ALL` lists them, and a test checks that each is in the
table of §8.1).

### 3.2 Path identity

Two spellings of the same path must map to the same record.
`path_identity_key` produces that key: backslashes become `/`, trailing
separators are dropped, and the result is case-folded (Unicode lowercase, one
character at a time, with final sigma `ς` treated as `σ`, so that a single
component can be folded on its own). `C:\Work\` and `c:/work` are therefore
one record. The index applies the same rule component by component.

The key is also what makes subtree operations cheap in the store.
`descendant_key_range(key)` returns the half-open range `[key + "/", key +
"0")`. Since `0` is the code point right after `/`, every descendant key
(`c:/work/a`, `c:/work/b/c`) sorts inside the range and nothing else does. Note
that a sibling like `c:/work-old` sorts *between* `c:/work` and `c:/work/`,
which is why the root itself is looked up separately. SQLite deletes a subtree
as a primary-key range this way; the in-memory index uses its tree instead.

> Identity folds case unconditionally, even for `--case-sensitive` searches
> (that flag changes matching, not identity). This is fine on Windows, but must
> change before supporting case-sensitive filesystems such as Linux.

### 3.3 `SearchIndex` (`index.rs`, `postings.rs`)

The index stores records the way a file system stores names: as a tree of
path components, so each directory name is stored once however many entries
it holds, and full paths are rebuilt only for the records a search returns.
This is the design Everything uses. It replaced an earlier layout that kept
every full path twice (once as text, once as a folded `BTreeMap` key), every
name twice more, and uncompressed postings: about 850 bytes per entry, against
about 180 now, with each volume's namespace included.

The same tree also serves as the namespace of each NTFS volume, so that the
service does not keep a second copy of every file name to follow the change
journal (see "Files known by ID" below).

| Field | Purpose |
| --- | --- |
| `nodes: Vec<Node>` | One per path component: parent node, name (offset and length in `names`), the record slot ending there (if any), live child count, the next node of the same file (`next_name`), flags (separator before it, trailing separator, directory, pruned, non-Unicode name, unplaced) and the ID of the file the component names (0 for none). 32 bytes (a compile-time assertion pins it; it was 24 before file IDs). A parent does not always have a lower number than its children: a moved directory keeps its number. |
| `volumes: Vec<Volume>` | One per volume registered with `add_volume`: its root node and root text, and a table (`HashTable<u32>`) from file ID to one node of that file. Empty unless a service registers a volume. |
| `names: String` | Every component name, end to end. |
| `slots: Vec<Slot>` | One per record: its node, size, created, modified and attributes, with sentinels for unknown values. 32 bytes. A slot's position (a `u32`) is the record's ID and gives insertion order. |
| `signatures: Vec<u32>` | One per slot: the length of the name's folded stem (6 bits) and which of 26 character classes occur in it. A fuzzy search rejects most records on these four bytes without reading their names (see Search below). |
| `odd_names` | The few record names that differ from their last path component, such as a scan root `C:\` (named `C:\` by the walker). A node flag marks those records, so every other name is read without a map lookup. |
| `children: HashTable<u32>` | Finds a node from its parent and folded name, so a path resolves with one hash lookup per component (hashbrown's `HashTable`, a 4-byte bucket per node). |
| `trigrams: HashMap<trigram, Postings>` | Every distinct 3-character window of each folded name, packed into a `u64` (21 bits per character), mapped to the slots containing it. |
| `parent_cache` | The parent text and node of the last insertion. Scans insert directory by directory, so most insertions resolve only their last component. |

`Postings` stores increasing slot IDs as variable-length deltas, about 1.5
bytes per ID instead of 4, with a skip point every 64 IDs (byte offset and the
preceding ID) so an intersection can seek through a long list instead of
decoding it.

A directory that is only an ancestor of records (not a record itself) is a
node without a slot. Such a node takes the spelling of the latest path naming
it; a record's own name takes the spelling of its latest upsert. Returned paths
use the separators of the first insertion.

**Updates.** `apply_changes(upserts, removed_paths)` first removes each path
and its descendants, then inserts upserts. Removing a node without children
frees its slot and prunes it, and then each ancestor left with neither a slot,
nor children, nor a file ID (see the pruning rule below). Removing nodes with
children (directories) is batched: one pass over the nodes works out, for
each, whether it lies at or below a removed directory (a node's answer is its
parent's, so each parent chain is walked once; the pass cannot rely on parents
being numbered before their children). Upserting an existing record whose folded name is unchanged
(a metadata refresh, the common journal case) overwrites its slot in place;
otherwise the old slot is freed and a new one appended. Freed slots stay listed
in the postings and are skipped at query time. When the garbage (freed slots
plus pruned nodes) is at least 256 and at least the number of live records,
or when the name text that renames left behind (`name_garbage`) is at least
1 MiB (`MIN_NAME_GARBAGE`) and half of all name text, `maybe_compact`
renumbers the live nodes and slots in place and rebuilds the lookups,
without copying records out as `Entry` values. Every live node is numbered
before any is rewritten, because a node can precede its parent. The file-ID
tables are rewritten to the new numbers without rehashing, since a file's hash
does not depend on its node.

A scan ends by trimming the index to size (`shrink_to_fit`). A vector that is
full then grows by an eighth rather than doubling, so the first insertion
after a scan does not reserve as much spare memory as the records themselves
(about 40 MiB of private bytes for half a million entries).

`active_entries` builds each record (`Entry`) on demand; `Store::save_entries`
accepts that iterator directly, `Store::save_index` compares the stored rows
with the index in place, and `Store::load_index` streams rows into an index,
so neither saving nor loading needs a second copy of every record.

**Files known by ID.** On a volume registered with `add_volume(root,
root_file)`, a node can carry the ID of the file its component names (an NTFS
file reference number; 0 means none, and no real file has it), and the
volume's table finds that node again from the ID. The tree of components thus
doubles as the volume's namespace: a change journal that reports changes by
file ID and parent ID is followed in the nodes that searches rebuild paths
from, instead of in a second copy of every name. The operations are methods
of `SearchIndex`:

- `add_name` notes one more name of a file (a hard link, or the first name);
  `set_name` gives a file exactly one name, which is what a directory is
  renamed or moved by: the node itself moves, and everything below it,
  records included, follows at once; `remove_name` and `remove_file` forget
  one name or all of them; `names_of`, `has_name`, `name_count`, `knows_file`
  and `file_count` ask;
- a file with hard links has one node per name, linked in a ring through
  `next_name`; the volume's table holds one of them;
- `file_path` rebuilds a file's path from its first name. When there is none
  it says why (`NoPath`): an ancestor is known only by its ID
  (`Unknown(id)`), a component is not valid Unicode, or the chain is broken
  or deeper than 1,024;
- a directory can be named as a parent before anything else is known about
  it. It is then a node without a name or a parent (the `UNPLACED` flag), not
  in the `children` table, under which its children are placed, until its own
  name arrives (`add_name`, `set_name`) or `place_file` gives its path as the
  file system reports it;
- `insert_identified` inserts a record and notes its path as a name of a file
  in one step, which is how the metadata walk of a full scan builds the
  namespace; if the file was known only by its ID, what was placed under it
  is merged into the record's node. `add_names` notes many names in any
  order, placing each directory before what it holds, which is how a saved
  volume is restored; `for_each_name` hands every name over in file-ID order
  (as a signed integer) for saving;
- `clear_records_under` removes the records at and below some files while
  keeping the files themselves known, for directories that moved;
- `forget_volume` forgets every file a volume knows by ID, for a volume
  that went away: the nodes that only named files go, nodes holding records
  stay (without their IDs) until the records are removed, and the volume
  stays registered, knowing nothing, so registering its root again finds
  it. `volume_at` finds a registered volume by its root without
  registering one, for a volume that left after its journal was dropped.

**The pruning rule.** A node that names a file stays for as long as the file
is known, whether or not a record is indexed at its path (`is_spare`,
`prune`, `remove_under`). Removing a path's records therefore no longer
removes such nodes, and files outside the indexed scope cost one node each
and nothing else. A node known only by its ID is kept just for the children
placed under it.

**Displacement.** Names are identified as paths are, without regard to case.
If two files of one directory have names that differ only in case, the one
noted last has the name, and the other is reported by `take_displaced`, so
that the tree saves that file's names again. This replaces nothing in the
limits of path identity (§3.2): it was already case-folded.

**Records need a path.** When a directory is moved under a parent known only
by ID, or gets a name that is not valid Unicode, the records below it cannot
be reached by any path, so they are dropped at once (`move_node`,
`has_path`). A move that would put a directory below itself is treated the
same way: the directory becomes known only by its ID again (`unplace`), and
where it is has to be asked of the file system.

**Search** (`SearchIndex::search`) runs in four phases:

1. **Validate and parse.** `validate_query` rejects contradictory options
   (fuzzy without a query, fuzzy with wildcards or `--exact`, and so on). Size,
   date, kind, attribute, extension and path filters are parsed once. A
   case-insensitive `--under` is resolved to its node once (no node means no
   results).
2. **Pick candidates** (a superset of the answer):
   - *substring* and *exact* queries: intersect the postings of every query
     trigram, shortest list first (any missing trigram means no results),
     stopping once at most 32 candidates are left, because phase 3 checks
     each anyway. Queries shorter than three characters have no trigrams
     and fall back to all slots;
   - *fuzzy* queries: count, per slot, how many query trigrams it shares
     (one byte per slot, filled by reading each posting list once). An edit
     can destroy at most four distinct trigrams, so a slot sharing fewer
     than `grams - 4 × max_edits` cannot be within the edit limit and is
     skipped. When that bound is zero (queries of up to ten characters at
     two edits), every slot is a candidate, and the stored stem signatures
     do the pruning instead (below);
   - *wildcard* queries: the literal text the pattern requires
     (`matcher::glob_requirements`, after Cox's trigram index for regular
     expressions). A run of literal characters must appear in the name as
     written, so every run of three or more contributes its trigrams; `*`,
     `?` and `[...]` end a run, and `{a,b}` requires one of its branches, so
     its candidates are the union of the branches'. `*.dll` intersects the
     postings of `.dl` and `dll`; `*.{c,h}` and `a*b` require nothing and
     fall back to all slots;
   - *ranked fuzzy* queries (`rank` and `fuzzy`, matcher `Tolerant`): the
     union of the substring candidates (postings of the query's trigrams
     intersected) and the fuzzy ones above. When the fuzzy query is too short
     to have candidates, every record is checked;
   - no usable query text but a `--type` filter: the trigrams of `.ext` for
     each extension of at least two characters, united;
   - otherwise all slots.
3. **Verify** each live candidate, cheapest test first: the metadata in the
   slot (type, size, created, modified), `--under` (walking up from the
   record's node), attributes, extensions (OR), then the name against the
   compiled query (`matcher::NameMatcher`: substring, exact, glob via
   `globset`, or OSA edit distance, which counts insertions, deletions,
   substitutions and adjacent swaps), and last `--path` (glob or substring
   on the rebuilt path) and a case-sensitive `--under`, the only ones that
   need the path text. All different filters are ANDed. Candidate selection
   only prunes; correctness always comes from this phase.
4. **Order and limit.** Non-fuzzy results keep slot order (insertion order),
   and matching stops once `limit` results are found. Fuzzy results are ranked
   by edit distance, then name, then path, and then truncated. Paths are built
   only for the returned records.

   **Ranked search** (`rank.rs`, only when `request.rank`) does not stop at
   `limit`. Each verified match is offered to a `Ranking`, which scores it from
   its name, its slot and the names of its ancestors, and keeps the best
   `limit` in a bounded heap. No path text is built for this:
   `SearchIndex::ancestor_names` yields the names of a node's ancestors,
   nearest first, and the one walk gives the depth, detects the Start Menu
   (`start menu` then `programs`) and the noisy folders by comparing
   consecutive folded ancestor names. So a kept match has its final score, the
   heap holds exactly `limit`, and paths are rebuilt only for the entries
   returned. Once the heap is full, a match is classified only as far as it
   could still beat the worst one kept, and its ancestors are not walked at
   all if it could not beat it even with the Start Menu bonus (which only
   applications can earn). The pruning is exact: the result equals scoring and
   sorting every match. The result of a walk is reused for the next match with
   the same parent (one cached parent), because siblings are mostly found one
   after another. A test-only reference (`path_terms_from_text` in
   `rank.rs`) reads the same facts from the path text, as ranking did before
   the walk, and tests check that the walk agrees with it.

   The score is a match class (1000 points each; best first: exact name or
   stem, or for an application a stem ending with the query at a word
   start; prefix, word start, one fuzzy edit, substring, two or more edits)
   plus adjustments that together stay below one class (a const assert):
   bonuses for an exact whole name (files only), applications (`.exe`,
   `.lnk`, `.appref-ms`, files only), a `Start Menu\Programs` folder and
   recent modification (files only); penalties for depth, hidden or system
   attributes and noisy ancestors (`WinSxS`, `SysWOW64`, `Installer`, `Temp`,
   `Windows\ServiceProfiles`, `System32\config\systemprofile`,
   `Windows\SoftwareDistribution`, `Users\Default`, `Microsoft\Windows\Recent`
   and `WinX`, `$Recycle.Bin`, `node_modules`, `.git`, `target`; ancestors
   only, not the record's own name). Ties go to
   the shorter name, then the shallower path (fewer components), then the
   lower slot (index order); all three are known without a path. A query that
   is not literal text (none, wildcard) puts all matches in one class.
   Comparisons fold with `fold`. All weights are constants at the top of
   `rank.rs`.

   Some of these choices are user decisions, recorded so they are not
   undone by accident: exact name and exact stem are one tier; an
   application stem that ends with the query at a word start
   (`Google Chrome.lnk` for `chrome`) joins that tier (2026-11-15); the tie
   order above. Folders get no exact-name or recency bonus because their
   times follow their contents (issue #6: folders outranked the application
   they hold). A differential test compares ranked results with a full
   score-and-sort of every match; keep it passing.

Fuzzy matching compares the filename *stem* unless the query contains a dot,
and defaults to 1 edit for queries of up to five characters, otherwise 2.

**The compiled query** (`matcher.rs`). The query is prepared once per search,
so that checking a candidate allocates nothing:

- *One folding rule.* Case-insensitive matching of every kind folds with
  `fold`, the per-character folding behind path identity and the trigram
  index (Unicode lowercase, final sigma as sigma). Substring and exact
  queries are folded once and compared with ASCII names in place; other names
  are folded into a buffer the search reuses. A case-insensitive wildcard is
  folded too and compiled case-sensitively, then matched against the folded
  name, rather than left to the pattern compiler's own case folding. This is
  what makes the candidate filter complete: a name the matcher accepts always
  contains the trigrams the filter asked for. (The pattern compiler would
  also match the long s, U+017F, against `s`, which the index files under
  different trigrams.)
- *Fuzzy distance.* For queries of up to 64 characters the distance is
  computed with Hyyro's bit-vector algorithm (2003): a column of the
  dynamic-programming table is kept as a few machine words, updated with a
  handful of word operations per character of the name, from one mask per
  query character built once. Longer queries use the table (`strsim`).
- *Stem signatures.* Before a name is read at all, a case-insensitive fuzzy
  query on stems checks the record's stored signature: the stem's length must
  be within the edit budget of the query's, and at most `max_edits` of the
  query's character classes may be missing from it (each missing character
  costs an edit wherever it stands in the query; a swap removes none). A
  short fuzzy query over a million records then takes 2.6 ms instead of 45.
- *Tolerant matching.* With `rank` and `fuzzy` the matcher is
  `NameMatcher::Tolerant`: a name matches if it contains the query (folded
  unless the search is case-sensitive) or its stem is within the edit budget.
  Unranked fuzzy (`fuzzy` without `rank`, the CLI's `--no-rank --fuzzy`)
  compares whole stems, so `disc` would miss `Discord` (three edits away).
  The stored stem signature still screens the fuzzy part. Unranked fuzzy
  keeps its meaning and its order (distance, name, path), and is never a
  client's default (`input::fuzzy_by_default`).
  A ranked query is fuzzy only from three characters on
  (`RANKED_FUZZY_MIN_CHARS` in `matcher.rs`); a shorter one compiles to a
  plain substring matcher, since one edit from one or two characters is
  nearly every short name. Unranked fuzzy has no minimum. Once the ranking
  heap is full and its worst score is above the best a one-edit match could
  reach (`BEST_TYPO_SCORE`), `Ranking::typos_can_enter` turns false and
  `NameMatcher::distance_with` no longer computes edit distances for names
  that do not contain the query; the results do not change.

### 3.4 Filters

- **Sizes**: an optional operator (`<`, `<=`, `=`, `!=`, `>=`, `>`) and a number
  with units `B`, `KB`/`MB`/... (decimal) or `KiB`/`MiB`/... (binary).
- **Dates**: an ISO calendar date means that day in *local* time (so
  `=2026-01-01` matches the whole day, from local midnight to the next), or an
  RFC 3339 timestamp for an exact instant.
- **Attributes**: `hidden`, `system`, `readonly`, `archive`, `reparse`, `dir`
  (with short forms such as `h` and `ro`), negated with a `!` or `-` prefix.
  `hidden` also matches names starting with a dot.
- **Kind**: `file` (the default), `dir` or `any`.

**Values typed by people (`input.rs`).** The CLI and the launcher share the
forms people type that the request does not know, and resolve them before a
request exists, so a value means the same in both and the service and the
protocol never see them (issue #34):

- a kind: `folder` is `dir`; a category (`app`, `image`, `video`, `audio`,
  `document`, `archive`, `code`) is `file` plus the category's extensions.
  `app` is `rank.rs`'s `APPLICATIONS`, so what that kind finds is what ranks
  as an application;
- a category with explicit extensions intersects (user decision): the
  explicit extensions outside the category are left out with an info
  condition, `query.extensions_excluded`. When none is left the result is
  `Extensions::Disjoint`, and the client sends no request; it is never sent
  as `extensions: []`, which means any extension;
- relative dates (`today`, `yesterday`, `7d`, `2w`, `3m`) become the date
  forms above, in local calendar days;
- a leading `~` in a folder is the profile folder;
- `fuzzy_by_default`: fuzzy applies unasked only to a ranked request with
  plain query text, and steps aside for a wildcard, an exact name or no
  query, where an explicit fuzzy request is refused.

"Today" and the profile folder are arguments, so nothing in the module reads
the clock or the environment.

### 3.5 `Store`: the SQLite cache

`Store` wraps a bundled SQLite database (`rusqlite`) with six `WITHOUT
ROWID` tables:

| Table | Holds |
| --- | --- |
| `entries` | The indexed records, keyed by the identity key from §3.2. |
| `volumes` | Per volume, a `Checkpoint`: the root directory's file ID, the change journal's ID and the first journal record not yet applied. |
| `renames` | Per volume, the rest of its `Checkpoint`: the renames under way at that record (file ID and the `FileName` it is renamed from, keyed by volume and file ID), written with it (issue #96). |
| `names` | Per volume, every name of every file (`FileName`: parent file ID, name, whether it is valid Unicode), keyed by volume, file ID and position. These are the names the search index knows by file ID (§3.3). |
| `meta` | Notes about the saved state: for each unit (each volume, §5.5) what was indexed on it and whether a later start may resume it (`units`, a JSON object), and when the last full scan finished (§7.1). |
| `recovery` | The recovery state: the paths the saved index could not cover (a folder or file the service was denied), each as its condition (`path`, `severity`, `code`, `message`), keyed by the path's identity key. A start that resumes restores them (§7.1). |

The core knows nothing about NTFS here: file IDs are opaque 64-bit numbers
(stored as SQLite's signed integers) and a volume is named by whatever text
the caller chooses.

- **It is a cache, not the source of truth.** On startup the host loads it
  so searches work immediately; it then either carries on from the saved
  state or rebuilds everything with a full scan (§7.1). The schema version is
  stored in `PRAGMA user_version` (currently 5; version 4 had no `renames`
  table, version 3 no `recovery` table). An older version is dropped and
  recreated empty instead of migrated; a
  newer one is refused with an error that `store_fault` classifies, like
  corruption, as a fault of the file itself (`StoreFault`), which the service
  answers by setting the file aside and rebuilding (§7.4).
- `save_index(index, volumes, meta)` brings the whole store to the index in
  one transaction (used after full scans, and to rewrite a store that fell
  behind). A full scan usually finds almost what the store already holds, and
  deleting and writing every row through the log costs far more than
  comparing them. The `entries` table is read once in key order and each row
  is compared with the index's record at that path: rows whose path is no
  longer indexed (or whose key no longer matches the path's identity) are
  deleted, rows that differ are rewritten, records the table lacks are
  inserted, and everything else is left alone. If more than 100,000 stored
  rows are stale (`MAX_DOOMED_KEYS`), it stops comparing and rewrites the
  table, so the list of keys to delete stays bounded. For each volume, the
  checkpoint is written and the names (handed over by a callback, in file-ID
  order, so the tree is never copied) are merge-joined with the stored ones:
  only files whose names differ are rewritten, and a callback that is not in
  order makes the save fail with the store left as it was. Volumes and
  names no longer given are removed, and so are notes no longer given. The
  entry count and name bytes are noted for the next load.
  `save_index_with_recovery(index, volumes, meta, recovery)` also makes the
  `recovery` table exactly the given conditions (those without a path are not
  recovery state and are skipped); plain `save_index` saves none.
  `save_index_keeping(..., kept)` leaves `kept` (`Kept`: subtrees, minus
  folders inside them saved as usual, and volumes) as stored: their rows and
  recovery paths are neither compared nor written, whatever the index holds
  there, and their checkpoints and names are neither removed nor written,
  on the compared path and on the rewrite alike (issue #39).
- `save_snapshot` is the full rewrite: it deletes everything and inserts the
  given entries, each volume's checkpoint and names, and the notes, and
  clears the recovery state (`delete_subtree` clears the paths at and under
  the one it deletes). It and
  `save_entries` (the same with no volumes, which leaves nothing to resume
  from) remain for tests and `clear`.
- `apply_checkpointed` applies one batch of journal records in one
  transaction: subtree deletes and upserts of entries, the new names of each
  file whose names changed (none means the file is gone), and each volume's
  checkpoint moved past the batch, with the renames under way there in
  place of those saved before. So whatever interrupts the host, the store
  holds entries, names, journal position and renames under way that belong
  together.
  `apply_changes` is the same for changes that come from no journal.
  Subtree deletes are one statement by primary key and one by primary-key
  range from `descendant_key_range` on `entries`, and one on `recovery`. Each
  costs in proportion to the subtree size, not the table size.
  `apply_checkpointed_with_recovery(…, Recovery { add, rescanned })` also
  keeps the recovery state in step with the live index's path conditions: a
  removed path and a rescanned one delete the recovery paths at and under
  it, an upserted file its own recovery path (a directory's entry is its own
  metadata, not what is in it, so it deletes nothing; issue #51), and then
  `add` is added (replacing any for the same path). `apply_checkpointed` is
  it with nothing to add or settle.
- `forget_volume(volume, roots, meta)` drops a volume that is no longer
  indexed, in one transaction: the entries and recovery paths at and under
  its roots, its checkpoint and names, and sets the given notes.
- `export_volume(volume, roots, meta, path)` copies what is saved of one
  volume (the same rows `forget_volume` drops) and some notes into a new
  database at `path`, a store of its own with the same schema and no
  write-ahead log, in one transaction through `ATTACH`; the store itself is
  not changed. `import_volume(path, meta)` copies such a file back in one
  transaction (its rows replace any for the same keys) and sets notes;
  `exported_volume(path)` reads its checkpoint and notes without changing
  it, and `note_exported` sets one of its notes. These keep a volume that
  went away (§5.5, `parked.rs`). `for_each_entry_under(roots, visit)`
  streams the entries under some roots, by key range.
- `checkpoints`, `for_each_name`, `meta` and `recovery` read the saved state
  back. `recovery()` returns the saved conditions in key order, each with
  its path; `Severity::name` and `from_name` are the text a severity is
  stored as (an unknown name reads as a warning, as on the wire).
- The database runs in write-ahead-log mode with `synchronous = NORMAL`: a
  commit appends to `index.db-wal` (with its `index.db-shm` index) and only
  checkpoints wait for the disk. After a power failure the latest commits can
  be missing but the database stays consistent: an earlier state, with the
  journal position that goes with it, which is all that resuming needs. The log is truncated to 16 MiB once
  checkpointed (`journal_size_limit`). A full-table rewrite goes
  through the log and is then copied into the database, so WAL makes the
  small journal commits cheap; the differential `save_index` keeps a full
  scan's save small by not rewriting rows that did not change.
- `load_index_while` streams the rows into an index and asks a callback
  every 4,096 rows whether to go on, so a stop request is not held up by a
  long load. The index is sized beforehand from counts the last full save
  left in `meta`, so it is not grown piece by piece.

---

## 4. `compass-windows`: filesystem adapters

Everything here is in `crates/compass-windows/src/lib.rs`. The public functions
are portable signatures; the Win32 implementations live in an inner
`cfg(windows)` module that declares its own FFI bindings.

### 4.1 The directory walker

`scan_with_cancel(roots, exclusions, cancel) -> ScanResult` walks each root;
`scan_each` hands every entry to a callback instead of collecting them, and
`scan_each_with_refs` adds each entry's `FileRef` (its file ID and its
directory's) where the file system gives one. A root that is a directory
has one too, read from its USN record (`FSCTL_READ_FILE_USN_DATA`) on the
handle the walk lists it through, so the names directly in it are known as
the walk's own when the enumeration's are taken over (§7.2, issue #53).
Two roots have none: a volume's root, which the index registers by its ID
anyway, and a root that is a link, because its handle is the target's and
the target's ID is not that of the root's name. In a linked root, the
entries directly in it are therefore still taken for second names of their
files and read again by ID.

On Windows a directory is read in batches: `GetFileInformationByHandleEx`
with `FileIdBothDirectoryInfo` returns the names, sizes, timestamps,
attributes and file IDs of as many entries as fit a 64 KiB buffer, and no
entry is opened. (The previous walker opened every entry to read its
metadata: about half a million opens on a Windows volume.) Entries are
reported directory by directory: the files and links in a directory, then
each subdirectory in turn, its own entry just before its contents. A
directory's entry therefore always comes before anything in it, though not
necessarily before what is in an earlier sibling. A file system that cannot
list with file IDs falls back, per directory, to the standard iterator and
one metadata read per entry, which is also what other platforms use
(`walkdir`).

The listed metadata is the directory's own copy. NTFS refreshes it when a
file is closed, and for a file with several names only in the directory the
file was changed through. So a file that stays open while it grows lists its
size as of its last close, and a hard link changed through another name lists
stale values; `FileIdReader::metadata` reads the file's own record by ID
(`OpenFileById`), and the NTFS seed uses it for files with several names
(§7.2). A subdirectory's copy lags too: adding, removing or renaming an
entry in it changes its own times, but its parent's copy only when something
next opens and closes it (seen on a test volume; on the system volumes tried
the copy was current, so the walk cannot rely on either). So a
subdirectory's entry takes its times and attributes from its own record,
read (`GetFileInformationByHandle`) on the handle the walk opens it by to
list it, when that read succeeds and names the directory listed: the file
ID the listing gave, on the volume of the root. Otherwise the listed copy
stays. The open itself, what it lists and the fallback are as before (issue
#110); between the listing and the open the name can be made to resolve
elsewhere, which the walk does not detect (#120).

- **It does not follow symlinks or junctions** below a root (a root that is
  itself a link to a directory is followed). A walk that starts below a
  root, `scan_below_root`, keeps that rule: when its start is a link, the
  start is reported as an entry and nothing below it is walked, as a walk of the
  root lists it (issue #126). Excluded subtrees are pruned
  before being entered (exclusions are compared as lexically absolute paths,
  ignoring case; only directories with an exclusion below them check their
  entries at all).
- **It reads metadata only**, never file contents, so it does not trigger
  downloads of cloud placeholder files.
- **Files that disappear mid-walk are silently skipped** (a normal race). A
  missing *root* is reported as a warning.
- **Names that are not valid Unicode are skipped** (a whole directory when the
  directory name is bad) and reported as `scan.non_unicode` conditions, which
  are info (see §8.1).
- **It checks the cancel flag between entries** and returns early with
  `cancelled = true`.

`ScanResult` carries `entries`, `warnings` (coverage gaps), `notices` (policy
skips) and `cancelled`; the last two lists hold `Condition`s. A path that could
not be read is a warning made by `unreadable(message, path, io_error)`, whose
code is `scan.access_denied` when the error is `PermissionDenied` and
`scan.failed` otherwise: access denied lasts until someone changes the
permissions, so it is saved as recovery state and retried path by path, not by
full scans (§7.3).
`discover_roots()` returns the fixed drives that have drive letters, from
`logical_drives()` (every assigned letter with its `DriveKind`; an error, not
an empty list, when `GetLogicalDrives` fails). `volume_identity(root,
with_journal)` says which volume is mounted at a drive root: its volume GUID,
its root directory's file ID and, when asked (it needs administrator rights),
its `JournalState` (`Active(id)`, `Absent` when the file system says there is
none, `Unknown` when the query failed). It fails when the root cannot be
opened. The service polls both to follow drives that come and go (§5.5).

### 4.2 The NTFS backend

These need a raw volume handle, which in practice means running as SYSTEM or
an elevated administrator:

| Function | Win32 mechanism | Used for |
| --- | --- | --- |
| `volume_root(path)` | Drive-letter parsing | Grouping roots by volume (`C:\`). |
| `enumerate_volume(path, cancel)` | `FSCTL_ENUM_USN_DATA` over the volume, in 1 MiB buffers | Reading every MFT record: `(file reference number, parent reference, name, attributes)` for the whole volume in seconds. Returned as a `VolumeSnapshot`. It reports one name per file, the first: never a hard link's others. |
| `enumerate_linked_names(path, cancel)` | `FSCTL_QUERY_FILE_LAYOUT` with `QUERY_FILE_LAYOUT_INCLUDE_NAMES`, in 1 MiB buffers | Every name of each file that has more than one, as `NtfsRecord`s; DOS 8.3 aliases (names in the DOS namespace only) are not names of their own and are left out. About as fast as `enumerate_volume` (0.94 s against 0.79 s for 476,000 files). |
| `query_usn_cursor(path)` | `FSCTL_QUERY_USN_JOURNAL` | The journal's ID and next USN: a "you are here" bookmark. |
| `query_usn_journal(path)` | `FSCTL_QUERY_USN_JOURNAL` | The same query with the oldest record still held as well (`UsnJournal`). `UsnJournal::continues(cursor)` says whether reading can go on from a saved cursor without missing a record: same journal ID, cursor not older than the first record and not beyond the next. Resuming at start (§7.1) relies on it. |
| `journal_not_active(error)` | The typed `UsnQueryError { code }` that `query_usn_cursor` and `query_usn_journal` errors carry | True only for exactly `ERROR_JOURNAL_NOT_ACTIVE` (1179): a missing journal. A journal being deleted (1178), access denied and every other failure are not. It is what lets the service create a journal (issue #95). |
| `volume_device(guid)` | Pure string handling | The `\\?\Volume{GUID}` path of a volume, for opening it by identity. It refuses anything that is not a volume GUID path, so a drive letter can never reach `create_usn_journal`. |
| `create_usn_journal(guid, serial, maximum, delta, proceed)` | One handle on `volume_device(guid)`: `GetDriveTypeW`, `GetVolumeInformationByHandleW`, `FSCTL_QUERY_USN_JOURNAL`, `FSCTL_CREATE_USN_JOURNAL` | Creating the journal of a fixed NTFS volume that has none. Everything is done on the one handle: the volume must be `DRIVE_FIXED`, NTFS, of the expected serial and not read-only, else `JournalCreation::Refused(why)`. It then queries the journal: active gives `Existing` (left untouched, since creating over a journal would change sizes other programs may rely on); an error other than 1179 gives `NotAbsent(code)`; on 1179 it asks the caller's `proceed` (a stop or a removal learnt meanwhile gives `Withdrawn`, with nothing done), then creates it (the control code works on a `GENERIC_READ` volume handle) and queries again, giving `Created(Ok(JournalSizes))` with the sizes NTFS gave, or `Created(Err(why))` when only the readback failed. The API has no create-only flag, so another program creating a journal between the query and the creation cannot be ruled out. |
| `file_reference_number(path)` | `GetFileInformationByHandle` on the path | A file's ID; used to check that a volume's root directory is still the one that was indexed. |
| `replay_usn_journal(path, &mut cursor)` | `FSCTL_READ_USN_JOURNAL` | One buffer of change records after the cursor, and the advanced cursor. Fails if the journal ID changed (the journal was deleted or recreated), which forces a rescan. |
| `path_from_file_reference(volume, id)` | `OpenFileById` + `GetFinalPathNameByHandleW` | Resolving a directory the in-memory tree does not know. |
| `FileIdReader::metadata(id)` | `OpenFileById` + `GetFileInformationByHandle` | The current size, timestamps, attributes and link count of a file, from its own record. |

USN record and file layout parsing (`parse_records`, `parse_layout`)
bounds-checks every offset, and keeps names that are not valid UTF-16 as a
lossy string with `name_is_unicode = false`. That way their IDs still help resolve paths, even
though the names themselves are never indexed. A USN record's timestamp is
the time of the journal event, not a file time, and is never stored as one:
file times always come from the file's own metadata.

Some exports (`scan`, `enumerate_ntfs`, `enumerate_ntfs_with_ids`) are only
used by this crate's own tests. The service uses `scan_with_cancel`,
`scan_each`, `scan_each_with_refs`, `enumerate_volume`,
`enumerate_linked_names`, `FileIdReader`, the journal functions (including
`create_usn_journal`) and `file_reference_number`. This crate watches
nothing: the service's watched roots use `notify` directly (`WatchSet` in
`watch.rs`, §5.5).

---

## 5. `compass-service`: the host

This crate is the largest and most stateful. Its source tree:

```
src/
├── lib.rs            public facade: re-exports + request/manage_service/run_*
├── main.rs           compass-service.exe: parse args, dispatch
├── launch.rs         Launch modes and argument parsing          (portable)
├── protocol.rs       Request/Reply/Status + wire framing         (portable)
├── unsupported.rs    non-Windows stubs                           (portable)
├── test_support.rs   shared test fixtures
└── windows/
    ├── mod.rs        module list, constants, Handle, wide()
    │   host lifecycle ─ host.rs  config.rs  install.rs  path_env.rs
    │                    startup.rs  running.rs
    │   IPC ──────────── client.rs  server.rs  security.rs
    │   index state ──── state.rs  delta.rs  scope.rs  persistence.rs
    │   indexing ─────── scanner.rs  seed.rs  journal.rs  volume.rs
    │                    journal_creation.rs  watch.rs  removal.rs
    │                    metadata.rs
    └── test_support.rs  temp dirs, test pipe server
```

### 5.1 Crate root and portable modules

- **`lib.rs`** exposes the whole public API: `Request`, `Reply`, `Status`,
  `Launch`, `ServiceCommand`, `parse_launch_args`, `parse_service_command`,
  `service_launch_arguments`, `SERVICE_LAUNCH_ARGUMENT`, `request`,
  `manage_service`, `run_foreground` and `run_service`. It picks the platform
  implementation with `use self::windows as platform` (or `unsupported`
  elsewhere), and each public function forwards to it.
- **`main.rs`** parses the arguments, then runs the service, runs in the
  foreground, or runs a management command and prints its messages.
- **`launch.rs`** owns both argument grammars:
  - `parse_launch_args` for `compass-service.exe`: `--service` or no arguments
    mean SCM mode (the installer registers `--service`, and a unit test ties
    the two together); `--foreground` runs the foreground host; `--install`,
    `--start`, `--stop` and `--uninstall` (with their options) manage the
    service. `--installer-prepare`, `--installer-setup` and
    `--installer-remove [--purge]` (`ServiceCommand::InstallerPrepare`,
    `InstallerSetup`, `InstallerRemove { purge }`) are the setup program's
    contract (§5.2), left out of the usage text and never accepted by
    `compass service`. A newer setup calls `--installer-prepare` on the
    installed, older binary (setups before 1.0.0 called `--stop`), so it and
    its exit codes must keep working.
  - `parse_service_command` turns `install [--no-start]`, `start`, `stop` or
    `uninstall [--purge]` into a `ServiceCommand`
    (`Install { start }`, `Start`, `Stop`, `Uninstall { purge }`). The CLI's
    `compass service ...` and the service binary's `--<action>` flags share
    it, and an option given to the wrong action is rejected.
- **`protocol.rs`** defines the messages and the framing both sides use:
  - `Request` is `Search(Box<SearchRequest>)`, `Status` or `Rebuild`.
  - `Reply` is `Search(Response)`, `Status(Status)`, `Ack` or `Error(String)`.
    `Status` carries the same `indexing` and `conditions` as a search reply
    (both `#[serde(default)]`, so a status from an older service still
    parses).
  - Every frame is a 4-byte little-endian length followed by JSON, at most
    `MAX_MESSAGE` (4 MiB) per frame. Search replies are sent as one
    `SearchStart` frame (completeness, warnings, `indexing` and `conditions`), as many `SearchChunk`
    frames as needed (each entry serialized once, straight into the frame being
    filled, which is closed just under the limit), then `SearchEnd`; any
    other reply is one `Single` frame. `read_reply_frames` rejects
    out-of-order frames.
  - `read_request` turns an oversized or malformed request into the error
    reply to send back, and returns `Err` only for a broken stream.
  - Nothing here is pipe-specific, so a future Unix-socket transport can reuse
    it. Its tests run on Linux.
- **The log** is the `compass-log` crate (below); the service uses it as
  `log` and writes `<data dir>\logs\service.log`.
- **`unsupported.rs`** makes every entry point return "supported only on
  Windows", so the crate still compiles (and its portable tests run) on Linux.

**`compass-log`** (`crates/compass-log`, portable) is the log writer the
service and the launcher share. `init(dir, file_name, mirror_stderr)` opens
`<dir>\<file_name>` (the service passes `<data dir>\logs` and `service.log`,
which inherits the data directory's SYSTEM and Administrators ACL; the
launcher writes `compass-ui.log` in `%LOCALAPPDATA%\Compass\logs`) and rotates it to
`<file_name>.1` at about 1 MiB, keeping one old copy. Foreground hosts also
mirror to stderr. Before `init`, or if the file cannot be written, lines go to
stderr.

A line is `<local time> <LEVEL> <code> <message>`, without the code for a
bare message: the level is the severity's label (`INFO`, `WARN`, `ERROR`,
`FATAL`, padded to five characters) and a line about a condition carries its
code, so the log says what a client is told, for example
`WARN  scan.access_denied cannot read C:\x: Access is denied`. `info`,
`warn` and `error` write a bare message; `condition` logs a `Condition` at its
severity with its code; `fatal(code, message)` is for the process that cannot
go on. The state logs a condition once, when it appears or changes, and
`resolved: <key>` when it clears (§5.4).

### 5.2 Host lifecycle: `host.rs`, `config.rs`, `install.rs`, `path_env.rs`, the setup program

**`host.rs`** owns process start to process exit.

- `run_service` hands control to the SCM dispatcher, which calls
  `service_main` on a new thread. `run_foreground` skips the SCM.
- `run_host` registers the stop source: an SCM control handler (Stop/Shutdown)
  or a Ctrl+C handler. It reports `StartPending`, runs `host`, and finally
  reports `Stopped` with exit code 0, or a *service-specific* code on failure,
  so that Windows applies the configured restart actions. The code says why
  (`HostFailure`, attached to the error as context where the failure arises,
  and found at any depth of the chain), so the SCM and the event log show the
  cause without the service log:

  | Exit code | Cause | Logged as |
  | --- | --- | --- |
  | 1 | any other failure | `FATAL host.failed` |
  | 2 | the data directory cannot be created or protected | `FATAL host.data_directory` |
  | 3 | `config.json` cannot be read or is invalid | `FATAL host.configuration` |
  | 4 | the pipe cannot be served, for example the first instance is owned by another process, or the listener failed | `FATAL host.pipe` |

  The failure is logged before the status is reported, with the `FATAL`
  level; the service never sends a fatal condition in a reply (§8.1).
- `host` performs the startup sequence in §7.1, waits for a stop, and shuts
  down cleanly (§7.5).

**`config.rs`** decides where data lives and what gets indexed.

- `data_dir`: `%ProgramData%\Compass` for the service; in the foreground,
  `COMPASS_DATA_DIR` or `.\.compass-dev`.
- `configured_settings` reads `config.json` (`roots`, `exclusions`,
  `create_journals`). `create_journals` is a boolean, true when the file or
  the key is missing: whether the service creates the change journal of an
  NTFS volume that has none (§5.5, issue #95). In the
  foreground it also applies `COMPASS_ROOTS` (replaces the roots) and
  `COMPASS_EXCLUSIONS` (adds to them); both are `;`-separated. Every path is
  made absolute once, so later comparisons are simple. It returns `Settings`
  (`roots`, `exclusions`, `create_journals`), where `roots` is a `Roots`:
  `Listed` (the configured roots; with none, the foreground's current
  directory) or, for the service with no configured roots, `FixedDrives`,
  which the scanner resolves to the fixed drives mounted now and follows as
  drives come and go (§5.5).
- The host always adds its own data directory to the exclusions, so it never
  indexes its own database and log.

**`install.rs`** implements `manage_service(ServiceCommand)`, which returns
messages for the caller to print.

- **Every command** first checks that the process's token is in
  Administrators (`is_administrator`), before it connects to the Service
  Control Manager or touches a file. Without the rights it fails with one
  sentence naming the command and "Run as administrator", instead of the
  Service Control Manager's bare "Access is denied". A filtered UAC token, as
  in a terminal not run as administrator, does not count.
- **Opening the service** (`installed`) tells "not installed"
  (`ERROR_SERVICE_DOES_NOT_EXIST`) apart from any other failure, which is
  reported with its detail and never taken for "not installed". Start and
  stop fail with a message when the service is not installed.
- **Install** requires that the service does not exist yet. It creates
  `C:\Program Files\Compass` with an ACL (SYSTEM and Administrators full
  control; Users read and execute), and copies `compass-service.exe` and,
  when present, `compass.exe` and the launcher's `compass-ui.exe` next to it
  (`distribution_executable` finds them). A launcher still running from an
  earlier copy (a plain uninstall keeps the programs) is ended first
  (`running.rs`), since its executable cannot be overwritten while it runs.
  It then registers an auto-start LocalSystem service launched with
  `--service`, and configures recovery (restart after 5 s, then after 30 s,
  failure count reset daily, also on non-crash failures). It creates and
  protects the data directory, and adds the install directory to the
  machine `PATH` (`path_env.rs`, below). Finally it starts the service, unless
  `--no-start` was given. In that case it returns a message naming
  `config.json`, so the roots can be set before anything is indexed. An
  existing `config.json` is left alone.
- **Stop** sends a stop and polls for up to 30 s. Start and stop fail with
  `NotInstalled` when there is no service, and `compass-service.exe` then
  exits with `EXIT_NOT_INSTALLED` (2) instead of 1, which the setup program
  relies on (below).
- **`InstallerPrepare`** runs before the setup replaces the files: it ends
  the launchers running from the install directory in every session
  (`end_launchers`, `running.rs`), failing before anything else changes if
  one cannot be ended, then stops the service, with `NotInstalled` (exit 2)
  when there is none.
- **Uninstall** stops and deletes the service if it exists, keeping the
  install and data directories. When the service is already gone it still
  succeeds, and says that it is not installed.
- **Uninstall `--purge`** first removes the launcher (`remove_launcher`):
  it ends every launcher running from the install directory, in every
  session, and removes its startup entry from every loaded user hive where
  the entry starts that executable (`startup.rs`). It then deletes both
  directories (`purge_directory`), the current account's own launcher files
  (`%APPDATA%\Compass`, `%LOCALAPPDATA%\Compass` and the WebView2 folder
  `%LOCALAPPDATA%\dev.compass.launcher`; other users' are never touched) and
  the `PATH` entry. A plain uninstall keeps the programs, so it keeps the
  `PATH` entry and the users' startup entries, which stay valid. A failure to
  end a launcher or to remove an entry is reported as a message and does not
  stop the purge.
- **One owner per installation** (user decision, 2026-11-22). The setup
  program owns the installation when its Installed apps entry
  (`HKLM\...\Uninstall\Compass`, named after `SETUP_PRODUCT_NAME`, which a
  launcher test ties to `productName`) has an `InstallLocation` naming
  `%ProgramFiles%\Compass` and its `uninstall.exe` is there (`setup_owns`).
  Then `install` and `uninstall [--purge]` refuse before doing anything
  (`refuse_if_setup_owned`), pointing to a newer setup or to Installed apps,
  since either would leave that entry stale; `start`, `stop` and `rebuild`
  work. An installation made by `compass service install` keeps every
  command.
- **`InstallerSetup`** runs from the install directory (it refuses anywhere
  else) after the setup has copied the files. It protects the directory,
  then `register_service`, shared with `install`, creates the service or
  updates an existing registration with `change_config` (an upgrade, or a
  CLI installation being adopted), sets recovery, prepares the data
  directory and the `PATH` entry, and starts the service unless it runs. It
  copies nothing: the files are the setup's.
- **`InstallerRemove`** is what the setup's uninstaller runs before it
  deletes the files: the service is stopped and deleted, the launchers are
  ended and their startup entries removed (`remove_launcher`), and the `PATH`
  entry is removed; with `purge`, the data directory and the current
  account's launcher files are deleted too. The install directory is left to
  the uninstaller.

**The setup program** is Tauri's NSIS bundle of the launcher, configured by
`crates/compass-ui/tauri.installer.conf.json` (merged over `tauri.conf.json`
only by `scripts/build-installer.ps1`, so ordinary builds never need its
files): per-machine, the CLI and the service as `externalBin`, WebView2's
download bootstrapper, and `installer/hooks.nsh`. Tauri's template copies the
files, writes the Installed apps entry, creates the all-users Start menu
shortcut with the AppUserModelID `dev.compass.launcher` (so notifications are
attributed to Compass), ends running launchers through the Restart Manager
(asking first in the GUI) and offers "Run Compass" on its finish page, which
starts the launcher with the shell's unelevated token (`RunAsUser`). The hooks
add the rest, all through `compass-service.exe`:

- the install directory is fixed at `%ProgramFiles%\Compass` (user decision,
  2026-11-22): `.onVerifyInstDir` keeps Next disabled for any other folder,
  the directory page says why, and the install section refuses another one
  (a silent `/D`). A folder Users can write to would let them replace the
  LocalSystem service before its ACL is set;
- before the files are copied, `compass-service.exe --installer-prepare`
  from the installed copy (`CompassPrepareUpgrade`), since the running
  service and launchers hold their executables. The template's own check
  that follows uses the Restart Manager, which reaches only the setup's
  session: a launcher of another session made it abort after the service had
  been stopped, leaving the old version with its service stopped (seen on
  the VM, 2026-11-24, with a silent setup exiting 0). Exit code 0 or 2 (no
  service) goes on. Exit code 1 is an installed copy built before the flag
  existed, which refuses it as an unknown argument: the hook stops its
  service with `--stop`, as setups did before, and leaves its launchers to
  the template's check. That `--stop` exits with 1 both without a service
  and after a failed stop, so a non-zero code is settled with `sc.exe query
  CompassIndexService`: 1060 (no such service) goes on, anything else stops
  the setup. A failure of the flag itself is 3
  (`EXIT_PREPARE_FAILED`), and that or any other code stops the setup with a
  message before a file is replaced. The upgrade branch of the uninstall
  hook does the same. An update through the launcher (`/UPDATE`) never runs
  the old uninstaller. Launchers of other users are ended and not
  restarted: `/R` restarts only the updating user's;
- a file that cannot be replaced, which another program holds open (a
  terminal running `compass.exe`, a scan), stops the installation
  (`AllowSkipFiles off`, for every file the template copies). NSIS's default
  offered Ignore and chose it in a silent setup: the old file stayed, the
  setup exited 0 and the entry recorded the new version (#91, VM
  2026-11-24). Now the question is Retry or Cancel, a silent setup cancels
  and exits with code 2, and the new version is recorded in neither
  `DisplayVersion` nor `CompassVersion` (which keeps the earlier version, or
  what PREINSTALL seeded);
- if the installation fails after that (`.onInstFailed`), the service is
  started again, and in an update started by the launcher (`/UPDATE`), which
  has exited, so is the launcher. It is started through `explorer.exe`, so it
  runs as the desktop user and not elevated, and shows its window, since no
  argument can be passed that way: the template's `RunAsUser` cannot be
  called from the hooks, which are included before its plugins are
  registered. NSIS has no rollback: the files copied before the failure stay,
  and the entry's `CompassVersion` keeps the earlier version (the launcher
  then offers the update again, §13.1);
- after, `--installer-setup`; on failure the setup stops with a message.
  Once it succeeded, the hook writes `CompassVersion` with the setup's
  version into the Installed apps entry: the version installed completely.
  The template's `DisplayVersion` is written earlier, once the files are
  copied, so it says nothing about the service step. An existing
  installation without the marker (one made before it, or by `compass
  service install`) gets it in PREINSTALL, before any file is copied: its
  `DisplayVersion`, or `0.0.0`; a first installation gets none until it
  succeeds;
- before uninstalling, `--installer-remove`, with `--purge` when "Delete the
  application data" is ticked; on failure nothing is uninstalled. When a
  newer setup's reinstall page runs the installed uninstaller ("Uninstall
  before installing"), the setup has set `COMPASS_SETUP_UPGRADE` in its
  environment (`MUI_CUSTOMFUNCTION_GUIINIT`), which the uninstaller
  inherits, and the hook only stops the service: the registration, the data,
  the `PATH` entry and the users' startup entries stay for the new version.
  Tauri's own `/UPDATE` mode is treated the same way.

The three programs share the workspace's version
(`[workspace.package]`), which `tauri.conf.json` takes from Cargo. The
`Release` workflow builds the setup on a `v*` tag, checks that the tag names
that version, and publishes it, unsigned, as a GitHub Release; build
provenance is attested once the repository is public. The setup is also
signed for the launcher's updater (`build-installer.ps1 -UpdaterArtifacts`,
which merges `tauri.updater.conf.json`, with the release job's secrets
`TAURI_SIGNING_PRIVATE_KEY` and `_PASSWORD`); `update-feed.ps1` writes
`latest.json` (version, notes, date, and for `windows-x86_64` the
signature and the release's download URL); an ignored test of `update.rs`
checks that feed against the public key in `tauri.conf.json` before
anything is published; and the release carries the setup, its `.sig` and
`latest.json`. A version with a suffix (`1.1.0-beta.1`) is published as a
pre-release, which `releases/latest` never names, so installed copies are
not offered it. The updater is the normal upgrade path from 1.0.0 on, so
the `--installer-*` flags of each released version must keep
working with every later setup.
  Deletion never follows junctions or symlinks out of them (a purged
  directory that is itself one loses only the link), and retries for
  about 3 s while the stopping service still holds its files. A running
  executable cannot be deleted, so when the CLI doing the purge is the
  installed copy, it is renamed into `%TEMP%` (renaming a running image is
  allowed) and scheduled for deletion at the next restart with
  `MoveFileExW(MOVEFILE_DELAY_UNTIL_REBOOT)`. The install directory is then
  removed at once, so an immediate reinstall is unaffected. Only if that
  rename fails are the executable and directory scheduled in place.

**`path_env.rs`** edits the machine `PATH` value under
`HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment`. It
reads and writes the raw value, keeping its type (`REG_EXPAND_SZ`) and
unexpanded entries such as `%SystemRoot%`; refuses to rewrite a value that is
not valid Unicode; and compares entries after expanding `%NAME%` references,
ignoring case, quotes and trailing separators, so an existing
`%ProgramFiles%\Compass` counts and nothing is added twice. Removal keeps every
other entry, empty ones included. A change is announced with a
`WM_SETTINGCHANGE` broadcast, so Explorer, and terminals started from it
afterwards, pick it up. Terminals already open, and services (including an
SSH server and its sessions), keep the environment they started with, until
they restart or the machine reboots. A failure to edit `PATH` is reported as a
message and does not fail the install or purge.

**`startup.rs`** owns the launcher's start-at-login entry, and is public
(`compass_service::startup`) because the launcher writes it. The entry is one
value, named after the launcher's identifier `dev.compass.launcher` (never
another program's "Compass"), in a user's
`Software\Microsoft\Windows\CurrentVersion\Run`, with the quoted executable
and `--hidden`. `sync_current_user` writes it under `HKCU` only, even for an
elevated launcher, so there is never a machine-wide autostart and each user
keeps their own choice; it rewrites the value only when it differs (a moved
executable), and never touches `StartupApproved\Run`, where Task Manager and
Settings record that the user switched the entry off. Turning `autostart` off
removes both values. `remove_for_loaded_users` walks the hives under
`HKEY_USERS` (signed-in users, and accounts a service holds loaded), skipping
the `_Classes` hives, and removes the entry only where its command starts the
executable being removed (compared as path identities). Profiles that are not
loaded are never loaded or edited (user decision, 2026-11-22): their entry is
left pointing at a missing program. `tauri-plugin-autostart` was replaced by
this module because its `Dynamic` mode writes `HKLM` whenever the launcher
runs elevated, writes the path unquoted, and re-enables an entry switched off
in Task Manager at every start.

**`running.rs`** ends the processes whose image is a given executable
(`end_running`): a process snapshot gives the candidates by file name, the
full image path (`QueryFullProcessImageNameW`) confirms each one, and it is
terminated and waited for (5 s). Ending another user's process needs
administrator rights, which every management command has. The processes are
ended rather than asked to close: the Restart Manager's polite shutdown took
about 30 s for a console program before it gave up, and the launcher keeps
nothing in memory that a removal or an upgrade needs.

### 5.3 IPC: `client.rs`, `server.rs`, `security.rs`

**`client.rs`**:

- `request` uses `pipe_name_from_env()`, which is the fixed
  `\\.\pipe\Compass.Index.v1` unless `COMPASS_PIPE_NAME` overrides it.
- `open_pipe_client` opens the pipe with `SECURITY_SQOS_PRESENT |
  SECURITY_IDENTIFICATION`: the server may learn *who* the client is, but can
  never act as the client. When every pipe instance is busy it waits with
  `WaitNamedPipeW`, up to 5 s.
- `request_on` verifies the server's identity (`verify_server_owner`), writes
  the request and reads the reply frames. It opens the pipe with
  `FILE_FLAG_OVERLAPPED` and goes through `TimedPipe`, whose every read and
  write is cancelled when its `Limit` runs out, so a service that accepts and
  never replies gives an error instead of a hung client. `request` allows
  each operation to stall 30 s; `request_with_timeout` is one total deadline
  shared by the wait for a free instance and every operation. Each operation
  first checks it (`Limit::expired`), so buffered data is not read past it,
  and a reply completed after it is rejected.
- The client never calls `SetNamedPipeHandleState`: the pipe ACL grants
  clients only read and write data, and the call failed with `Access is
  denied`, taking every query down with it.

**`server.rs`**:

- `pipe_server` loops: wait for a client on the waiting instance, create the
  next instance, then hand the connection to a new `compass-pipe-client`
  thread (or drop it, when the client left before the wait), repeat. The next
  instance exists before the current one is handed over or dropped, so the
  pipe name never disappears: a client that finds every instance busy waits
  instead of failing with "file not found", and no other process can take the
  name in between. The *first* instance is created with
  `FILE_FLAG_FIRST_PIPE_INSTANCE`. If another process already owns the name,
  that call fails and the host stops: this is the protection against
  pipe-name squatting. Later failures (including `ERROR_NO_DATA`, a client
  that left before the wait started) are retried with backoff (50 ms
  doubling up to about 1.6 s), so one bad connection never ends IPC for the
  life of the process; a failure to create a later instance backs off and
  retries.
- `create_pipe` builds the instance with an explicit ACL (§10), byte mode,
  64 KiB buffers and `PIPE_REJECT_REMOTE_CLIENTS`.
- `serve_client` reads one request and answers it:
  - `Search` and `Status` take the state read lock;
  - `Rebuild` first checks that the caller is an administrator, then sends
    `ScanTrigger::Full` to the scanner and replies `Ack`.

**`security.rs`**:

- `LocalMemory<T>` frees Windows-allocated memory on drop, and
  `security_descriptor(sddl)` turns an SDDL string into a descriptor.
- `ObjectOwner` reads a kernel object's owner SID; `verify_server_owner`
  accepts only SYSTEM or Administrators (or, with a pipe-name override, the
  current user, because foreground hosts run as that user).
- `is_administrator` checks the calling thread's token for Administrators
  membership with `CheckTokenMembership`; `client_is_administrator` briefly
  identifies as the pipe client, runs it, and reverts.
- `protect_directory` applies a protected (non-inherited) DACL to a directory.

### 5.4 Index state: `state.rs`, `delta.rs`, `scope.rs`, `persistence.rs`

None of these four call Windows APIs; they model the index and its health.

**`state.rs`: `State`**, shared as `SharedState = Arc<RwLock<State>>`, holds:

- `search`: the `SearchIndex`, as an `IndexCell` (`Arc<RwLock<SearchIndex>>`).
  `State::index()` returns a read guard and `State::index_cell()` a clone of
  the cell, for whoever follows a volume's files in it (the journals'
  `VolumeTree`s). Helpers `new_index_cell`, `read_index` and `write_index`
  make a cell and lock it (a poisoned lock is not fatal: every change to the
  index is complete when its call returns). The index has a lock of its own
  because replaying a journal record changes what is known of a volume, and
  that must not wait for the state (§9);
- `units`, what is indexed volume by volume (`set_units`, §5.5), and `scans`,
  the outcome of the last scan of each unit by its key (`UnitScan`: whether
  it was complete, and its conditions; the empty key holds what a full scan
  found that belongs to no unit, `scan.no_roots`). A resumed unit counts as
  scanned (`resume`). `scan_in_progress`, `last_full_scan_unix` (a scan of
  every unit) and `last_rescan_reason`;
- `last_update_unix`, the time of the last change of any kind (a scan, a
  partial NTFS publish, or an incremental delta);
- three more maps of `Condition`s, which with the scans decide completeness
  (§8): `path_issues` and `path_notices` keyed by path identity (from the
  incremental scans: a path that could not be read, a name skipped by
  policy), and `issues` keyed by category and of any severity:
  `watch:<root>`, `journal:<unit>`, `journal-read:<unit>`, `persist`,
  `store-corrupt`, `cache`, `replay`, `metadata-pending` and
  `non-unicode:<unit>`. A condition belongs to the unit holding its path,
  or the unit its key names (`unit_of_key`, `issue_owner`); the store's,
  the cache's and the replay's belong to none.

The fields are private: every change goes through a method that owns that
transition (`loading`, `publish_cached`, `resume`, `begin_full_scan`,
`publish_partial`, `finish_full_scan`, `apply_delta`, `set_issue`,
`replace_watch_issues`, `depart`, `arrive`, `set_missing`). `depart(unit,
volume, missing)` is a unit whose drive went away (issue #94), in one step
so no search sees part of it: its records leave the index, and so does what
the index knows by ID of its volume's files (`SearchIndex::forget_volume`,
given the journal's `VolumeId`, or found by the volume's root,
`volume_at`, when no journal follows it any more), its last scan and every
condition that belongs to it. Otherwise a volume parked in its place would
get its names. `await_probe` marks a unit whose drive changed while it was
read: until it departs or a scan of it is published, the index is still
indexing (`awaiting`; a `FullScan`'s `awaiting` are the units whose scan
ended so). `missing` is empty for a drive found automatically, which
thus leaves silently; for roots listed in `config.json` it is one
`scan.drive_missing` warning per root, filed under `missing:<root>`
(`set_missing` files them at start). `arrive` takes a unit in again and
clears those warnings. `finish_full_scan` takes a `FullScan`
whose `index` is the cell the scan built, which its journals already refer
to (it holds the units the scan kept as they were), and the outcome of each
unit it scanned, and logs the scan's conditions as they are aggregated for
replies, each at its severity and with its code. It settles the path and
category conditions of the units it scanned and leaves the others' alone;
a full one (`whole`) settles everything but the watch and store conditions
and sets `last_full_scan_unix`. Its `unreadable` are the paths the scan
was denied, each a warning with its path: they become path conditions
(`path_issues`). A unit's `complete` means its scan covered everything but
them, and `State::complete()` still counts them, so such an index answers
`complete = false` without being due for another scan. `publish_cached` and `publish_partial`
put a new cell in place.
`apply_delta` first drops the records under the directories the delta lists
as moved, then applies removals and upserts to the index. A host starts in `State::loading()`:
no results yet and a `cache` condition (`index.loading`) saying that the
cached index is still being read, which `publish_cached` clears.

`set_issue(key, Option<Condition>)` sets or clears the condition under a key
and logs only real changes: the condition, at its severity and with its code,
when it appears or changes, and `resolved: <key>` when it clears. (It
replaced `set_issue` and `set_notice`: a notice is now an info condition.)

What the state derives from the conditions (the rules are in §8):

- `complete` is not indexing, the last scan of every unit complete, and no
  condition of severity warning or above whose code does not start with
  `store.`. Info never counts, and the store's conditions never do: a store
  that cannot be written leaves the index right, only unsaved (user
  decision, issue #20).
- `indexing` is a scan running, a unit waiting for a drive probe
  (`awaiting`), or the `cache` or `replay` condition present.
- `due()` (a `Due`: some units, or all) is what makes the scanner scan a
  unit (§7.3), what keeps a unit's saved state from being resumed, and what
  `Persistence` checks before lifting that mark: the unit's last scan did
  not complete its coverage (or there was none), or a path condition other
  than an unreadable one, or a category condition of severity warning or
  above that is not the store's, belongs to it. A gap that belongs to no
  unit makes every unit due. A missing drive (`scan.drive_missing`) is not
  a reason: no scan can read it, and with every listed root missing nothing
  is due at all. An unreadable path (`scan.access_denied` with a
  path) is not a reason: a scan cannot read it until someone changes the
  permissions, so it is recovery state instead. Resume safety is thus apart
  from search completeness: an index whose only gaps are denied paths is
  incomplete and resumable.
- `recovery()` is those unreadable path conditions, saved with the index
  (§3.5, §5.4 `Persistence`), and `unreadable_paths()` their (identity key,
  path) pairs, which the scanner retries (§7.3). `resume(last_full_scan,
  recovery, units)` marks the resumed units scanned, restores their saved
  paths as path conditions and logs `restored N unreadable paths from the
  saved index` and the conditions (§7.1).

The conditions in a reply are ordered most severe first, then in the order of
their sources. Each code at each severity is listed at most 8 times; one more
condition of that code and severity stands in for the rest, with their
`count` and the message "N more of this kind omitted", so thousands of
unreadable folders become a few paths and a number. A reply holds at most 32
conditions: past that, the last is `conditions.truncated`, whose `count` is
the number of occurrences it stands for, whose severity is the worst of the
conditions it replaces, and whose message reads "N additional warnings
omitted". `warnings` holds the messages of the same list.

**`delta.rs`: `Delta`** accumulates removals, upserts, and per-path issues and
notices in the order they were observed. The index and the store apply *all
removals before all upserts*, so `Delta::remove` drops any earlier pending
upsert beneath the removed path. That makes the batch equal to sequential
application: a file created and deleted within one batch is not resurrected.
It also has a `moved` list of directories (volume and file ID) that moved:
the index moved their nodes, and their records with them, when the journal
record was replayed, so that those records now sit at the new location
though nothing has indexed them there. `apply_delta` drops them
(`clear_records_under`) before the removals and upserts, and the rescan of
the destination, which is among the upserts, indexes the directory afresh
from the disk; stale records never outlive it. The store knows nothing of
this: it is still updated by path, the old path's range deleted and the
rescanned entries upserted. A delta says explicitly what settles a path
condition (issue #51): a removal or a rescan (its `rescanned` list) settles
the conditions at and under its path, and a file's upsert those of that
file. A directory's upsert settles nothing, since it reads the directory's
own metadata, not what is in it, which is what its conditions are about.
`apply_delta` logs `<path> can be read again` (or `<path> no longer exists`)
for each denied path it settles. `finish` converts it into `DeltaParts` for
application. `rescan_into(path)` reads a path that a watch reported, that a
journal record moved, or whose denial is retried. It reads the path as a walk of its
root would reach it (issue #126). `settle_unreached` first reads every folder
between the deepest root the path is under and the path, by
`Scope::link_above`. A link among them means the root's walk lists that link
and stops there, so the path is removed. A folder that is gone also removes
it, and one that cannot be read is an issue for the path; in each case
nothing is walked. `watched_delta` runs the same check before it reads the
reported path itself, which would go through the link. Otherwise
`rescan_into` marks the path rescanned, then
walks the subtree with `Scope::walk_from` (a configured root follows its own
link; any other start that is a link is upserted as an entry, not walked,
with whatever the index held below it removed first, since the retry of a
denied path does not remove before reading) and upserts everything in it,
recording what it could not read
as one summarized path issue: a condition for the path with the first
message and a count of the others, `scan.access_denied` only when every one
was denied (that code is saved as recovery state and retried on its own, §7.3)
and `scan.failed` otherwise.

**`scope.rs`**: `Scope` is a borrowed view of what is indexed (roots,
exclusions) plus the stop flag.

- `contains(path)` is the in-scope test; `walk(roots)` is the scoped,
  cancellable directory walk, `walk_into` the same walk handing each entry to
  a callback, and `walk_with_refs` that walk reporting file references.
  `walk_from(start)` walks one path at or below a root: a configured root
  follows its own link, and any other start goes through `scan_below_root`.
  `link_above(path)` gives the first link between the deepest root `path`
  is under and `path` (issue #126). A link put there after that check, or
  at the start between its check and the walk's open, is still followed:
  that is the walker's race (#120).
- `OwnedScope` is the worker's owned copy that lends out `Scope`s.
- The path helpers `identity`, `path_eq`, `path_is_under` and
  `remove_key_subtree` all compare by identity key, so they agree with the
  index and the store.

**`persistence.rs`: `Persistence`** wraps the `Store`, a record of a failing
store (`failing`: since when, how many attempts, why, when to try again; the
store is "dirty" while it is set) and, after an unusable database was set
aside, why (`corrupt`). The store is opened lazily, by the scanner thread, so no failure of the cache can
keep the host from starting (§7.4).

- `load_into` opens the database and publishes what it holds of the units
  the start resumes, and nothing else (`State::publish_cached`, §7.1),
  checking the stop flag as it reads; then it forgets in the store the
  saved units that are not indexed any more (`forget_unit`).
- `replace_all(index, journals, notes)` saves a finished scan with
  `Store::save_index`: the store is brought to `index`, every journal's volume
  (its names, taken from the same index, and its position) and the `Notes`:
  for every unit (`UnitNote`) its *scope* (its roots, the exclusions that
  matter to it, the backend and a format number) and whether it is
  *resumable*, when the last full scan finished, and the *recovery* state
  (`State::recovery`, saved with `Store::save_index_with_recovery`). A scan
  of some units passes the kept units' notes and recovery state as the live
  state has them, so the save keeps them.
  Only what differs from the store is written (§3.5). If the database turns out to be
  unusable it is set aside and the save is repeated against a new one.
  The units `keep` holds (whose fate no probe has told yet, §7.2) are left
  as the store holds them, with their saved notes in place of whatever
  `notes` says (`Store::save_index_keeping`), until `release` (a confirmed
  scan of the unit is about to be saved, or its parked state was resumed),
  `park_unit` or `forget_unit`; a unit one of the given journals follows is
  released by any save and by `commit_delta`, since the live state is its
  own then, and a new database after a faulty one holds nothing to keep
  (`replace_faulty_store`). `commit_delta` never marks a kept unit's note.
- `saved` and `load_tree` read that state back for a resuming start (§7.1).
  `load_tree` is given the live index cell, which already holds the cached
  records, and `VolumeTree::restore` adds the volume's saved names to it.
- `commit_delta` writes a delta to the store and then applies it to the live
  index. With the journals the delta was read from, the same transaction
  also saves the names those records changed and the position reached. A
  delta that leaves something outstanding on a unit (a path that failed to
  be read for a reason other than denied access, a record that could not be
  placed) marks that unit not resumable in that same transaction; one whose
  unit cannot be told marks them all. The paths the
  delta was denied are saved as recovery state in it
  (`apply_checkpointed_with_recovery`) and do not mark it; reading one again
  later (a rescan) removes its row, with the live condition. When nothing is
  outstanding on a unit any more (`State::due`) the mark is lifted by a
  later, separate write, after a delta from the unit's journal, so an
  interruption in between only costs the next start a scan of that unit. If the store write fails, the live index is still updated,
  the store is marked failing, and `report` raises `store.write_failed` (key `persist`). While
  failing, incremental writes are skipped (the store no longer mirrors
  memory). Instead, `retry_snapshot` brings the whole store up to date with
  the live index and the journals' names (through `replace_all`, so only what
  differs is written, with the recovery state and every unit's notes
  recomputed from the live state) on a back-off, until it succeeds (§7.4).
- `report(&mut State)` publishes the store's two conditions: `store.write_failed`
  (a warning at the first failed write, an error once it has kept failing for
  10 minutes) and `store.corrupt`. Neither makes the index incomplete (§8).

### 5.5 Indexing: `scanner.rs`, `seed.rs`, `journal.rs`, `journal_creation.rs`, `volume.rs`, `watch.rs`, `removal.rs`, `metadata.rs`

**`units.rs`: `Unit`** is what is scanned, resumed and settled on its own
(issue #93): a volume and the roots on it (`units_of`, which groups the
roots by `volume_root`; a root on no local volume is a unit of its own). Its
key is the identity of the volume's root, which is also the name the store
knows a journaled volume by. `unit_of` finds the unit holding a path, and
`exclusions_of` the exclusions that matter to a unit (inside its roots, or
holding one).

**`drives.rs`** follows which volumes are mounted (issue #94). `probe`
lists the eligible letters (`Eligible`: every fixed drive, or the drives of
the roots listed in `config.json`, of any kind) and what is on each
(`compass_windows::mount`): its `VolumeIdentity` (its volume GUID, its
serial, read with the root's file ID by one `GetFileInformationByHandle`,
the root ID, and the journal state), or nothing usable (the
root is not found, not ready, or holds no recognized file system), or
`unclear` (any other failure to open it, access denied or a volume locked
for a check; a fixed-drive letter whose type cannot be told,
`DRIVE_UNKNOWN`), which is no evidence and changes nothing. `DriveMonitor`
compares each probe with the last and says what changed, letter by letter
(`Change`):

- `Arrived`: a volume on a letter that had none;
- `Departed`: the letter's volume was missing from two probes in a row (one
  miss is not enough: a probe that fails as a whole, a zero
  `GetLogicalDrives`, says nothing and changes nothing);
- `Replaced`: another volume on the letter, by its fingerprint and root
  file ID (`same_volume`; NTFS gives every root the same ID, so the GUID and
  serial tell NTFS volumes apart, so a reformat while running is a
  replacement; a GUID that cannot be read this time says nothing, and the
  identity known stays, unconfirmed, until a probe reads both). Two volumes that swap
  letters between two probes keep the set of letters as it was, and each
  letter is replaced;
- `Remounted`: the same volume, but missing from the last probe, or with a
  journal known to differ (created, deleted, recreated; a query that failed
  is no evidence).

`Attached` holds the monitor, what is eligible, and the units of listed
roots that wait for their drive (`missing`); `start` decides the first units
from a probe (when the drives cannot be listed at all, every listed root is
tried, as before, and the monitor takes their drives to be there,
`DriveMonitor::assumed`, until the probes learn who they are or that they
are gone; a letter unclear at start is taken to be there the same way, and
the first probe that identifies such a volume reports it `Remounted`, since
what was indexed there may have been another one), `join` and `leave` move
a unit in and out, and `replaced` says
whether another volume is on a letter now than the probes saw there.

A volume is known everywhere by its **fingerprint** (`Fingerprint`, issue
#39): its volume GUID, which the Mount Manager keeps for the same partition
across reboots and reconnections, and its serial, which every format writes
anew. Neither alone is enough: a reformat may keep the GUID, and two volumes
may share a serial. The journal ID is not part of it, since a journal can be
deleted and created again on the same volume; it only says whether a replay
can carry on. A volume without a GUID (a SUBST drive) has none. One
comparison, `Fingerprint::verdict`, serves the polls (`same_volume`), the
start (`standing`), resumes and parked volumes: `Same`, or `Other` when the
GUID is read now and it or the serial differs; `Unknown` when the GUID
cannot be read, which says nothing either way (user decision, 2026-11-28).
GUIDs are kept in lower case. A unit's note saves the fingerprint of
the volume its entries were verified on (`State::fingerprint`: by a scan its
drive positively held, `Attached::fingerprint`, or by a resume that found it
on its letter), never whatever is on the letter now. An exact sector clone
put in a volume's place copies GUID, serial and journal, and cannot be told
apart from it.

**`parked.rs`** keeps the volumes that went away, for when they come back
(issue #94; user decisions 2026-11-26). A unit followed through its journal
that a start could resume (its note, `unit_notes`) is *parked* when its
drive leaves (`Persistence::park_unit`): what the store holds of it goes to
`%ProgramData%\Compass\parked\<letter>-<journal ID>.db` (`export_volume`,
written under a `.partial` name and renamed when whole), with its note and
the time it left, and then leaves `index.db`. Nothing of it stays in
memory. Anything else (a watched volume, one with something outstanding, a
failing store) is only dropped; a rename half read is in its checkpoint
and goes with it (#96). A file is found again by the fingerprint
in its note, on whatever letter the volume comes back (`find_volume`,
issue #39; two files of one fingerprint match nothing, and parking a volume
anew deletes what was parked of it before, once the new file is in place);
a file parked before fingerprints were kept only by its unit key and the
journal ID the volume has now (`find`). One gone for 30 days or more is not
found, and deleted. It goes back only when it can be resumed
(`parked_refusal`: its scope note, moved to the new letter when it comes
back on another (`scope_on`), is the one configured now; left resumable; the
journal still holding every record since; the same fingerprint, or the same
root ID for an older file). A refusal keeps the file: the journal and the
identity are read apart, so a refusal may come of a drive that changed in
between, and its age, the budget and the volume's next parking delete it
anyway. The configured roots and exclusions are never moved, so a volume resumes on
a new letter only when what is configured there is what was on its old one.
This holds at start as when the drive comes back while running, and never
while the store is failing; a file with a row of the wrong type is refused
before anything moves. The import replaces in one transaction whatever the
store holds under the unit's paths and of its key's names, so nothing of a
volume that had the letter meanwhile stays beside it; from another letter,
every key, path and volume name is moved to the new letter as it is copied
(`Store::import_volume_as`), and the note is written under the new key. The
file is deleted only once the resume is accepted. A
failed import keeps the file and is not taken for a fault of `index.db`,
since it may be the file's; the unit is then scanned. A live resume marks the
unit replaying before its first entry is searchable, and a stop while its
entries load keeps the store's copy for the next start. One file per volume makes the
budget the files' real sizes, and deleting one gives its space back at
once, where rows deleted inside `index.db` would leave pages for SQLite to
reuse.

`expiry(volumes, now, max_age, budget)` decides, with the time given, which
to delete: those gone for 30 days or more (`MAX_AGE_SECS`; 29 days is kept,
30 is not), then the oldest departures until the rest fit in 500 MiB
(`BUDGET_BYTES`). A departure in the future (the clock was set back) counts
as now and is written so, so no clock change keeps a file for ever. `prune`
applies it to the folder, and deletes anything there that is not a parked
volume (a `.partial` left by an interruption, an older schema); it runs at
start, after each park and at the 15-minute check.

**`scanner.rs`** is the single indexing worker thread (`compass-scanner`).
`start_scanner` probes the drives (`Attached::start`) for the units to
index, creates the `WatchSet`, watches the roots that will not have a
journal *before* the first scan (so nothing is missed during it), gives the
state the units and the missing roots' conditions, and spawns the worker.
The units and roots change from then on as drives come and go; this thread
alone changes them. The worker first decides which units the start
resumes (`plan_start`, §7.1), loads what the cache holds of those alone
(`Persistence::load_into`), then carries on from the saved state on them
(`Scanner::resume`, `resume_unit`), and then runs
`scanner_loop`, whose first act is to scan the units that could not be
resumed (everything when none could). Each iteration of the loop, every
200 ms or sooner (at once while a journal has more to give than one poll
reads):

1. stops if the stop flag is set;
2. collects `ScanTrigger::Full` (a rebuild request: every unit);
3. every 5 s, probes the drives (`Scanner::follow_drives`, `drives.rs`). A
   departed unit leaves at once (`Scanner::depart`): its journal and watch
   are dropped, the store parks it when a start could resume it
   (`parked.rs`) and forgets it in one write either way
   (`Persistence::forget_unit`, `Store::forget_volume`: its entries and
   denied paths under its roots, its volume's names and position, its
   note), then `State::depart` takes it out of the live index. Nothing
   about it is outstanding afterwards, so it costs no scan. Every departure
   is taken in before any arrival (issue #39), so a volume that moved to
   another letter, or two that swapped letters, are parked before their
   arrivals look for them; an arrival of a volume still known on a letter
   the last probe missed waits for the next probe (`waiting_arrivals`). An
   arrived unit (`arrive`) is added to the units and roots, and resumed from
   where it was parked when it can be (`resume_parked`: the parked file of
   its fingerprint, from any letter, that `parked_refusal` accepts, read
   back only while its letter still holds it): the parked rows go back into
   the store, the entries into the live index 4,096 at a time, the names
   into its tree (`load_tree`, under the unit's own key), the unit counts as
   scanned with its denied paths (`State::resume_unit`) and, once its
   letter is checked again to hold the same volume, its journal is
   replayed. Its entries are staged from the first one (hidden from
   search) and served, with the parked file deleted, only when its own
   journal has caught up and the letter is checked once more
   (`reveal_staged`); a volume that changed at any of these checks leaves
   the index unserved, and its parked file stays to resume from.
   Otherwise the unit is scanned on its own, and the parked file is kept;
   a replaced one departs and arrives. A remounted one keeps its journal
   when the journal still holds every record since its position
   (`VolumeJournal::continued_by`); otherwise, and always for a watched
   one, whose watch is armed anew first (`WatchSet::rearm`), it is scanned.
   A root that could not be watched and is watched now that a departure
   leaves less to watch is walked again once due, as after a scan. The units that
   wait in `held` (below) are to be scanned once a probe positively finds
   their volume on its letter (`Attached::confirms`: there, not missed,
   its identity read in full, by this probe); a letter that cannot be
   read, a GUID that cannot, or drives that cannot be listed at all, is no
   evidence, and they wait on, so a drive that cannot be told about is not
   scanned again and again. A departed or replaced one is taken out of
   them first: the volume that comes on its letter may be resumed.
   Then it collects watcher paths and takes in what the watches reported
   of themselves (`WatchSet::absorb`), asking a scan of the units whose
   unsettled roots are due (`WatchSet::due`), after the probe so that what
   a watch the probe dropped reported is ignored (`WatchSet::current`, and
   the record of a root that left goes with it): a removed volume's watch
   must not have the volume just resumed on its letter rebuilt
   (`Scanner::take_in`). Watcher paths and
   scans asked only for units that left are dropped. With every listed
   root on a missing drive, a scan has no root to read and that is no gap
   of its own (`Rebuild::missing_roots`: no `scan.no_roots`);
4. every 15 minutes, adds what is due (`Scanner::due`, §7.3): the units no
   journal follows and those with something outstanding. It also reads
   again the paths denied to the service whose retry is due
   (`retry_unreadable`, §7.3), except on units about to be scanned;
5. **scans** what was asked for (a `Plan`: every unit, or some) with
   `Scanner::rebuild`, except (`hold_back`) the units whose drive the last
   probe missed, or that wait in `held` already: they wait in `held` for
   the probes, which either confirm the drive gone, and the unit leaves
   unscanned, or find it, and it is scanned then. Scanning it before would
   fail on a drive that may only be going away, with `scan.failed` and its
   saved state lost. No scan waits for a unit that may still be parked
   from the store: what the store holds of one is *kept*
   (`Persistence::keep`, issue #39), and every save of the whole index, a
   scan's or the retry after a failed write, leaves its entries, recovery
   paths, journal position, names and note as they are, and writes nothing
   the live index holds under its roots (`Store::save_index_keeping`; a
   folder of it where another unit's volume is mounted is saved as usual).
   It stays kept, however long the probes take, until it is parked or
   forgotten when it departs, a scan of it that ends with its drive
   confirmed is published (`seed`, `Persistence::release`), or a journal
   follows it again (resumed from where it was parked). The
   journals of the units scanned are dropped first,
   because they refer to the index being replaced; the others are kept, and
   follow their volumes in the new index. Watcher changes on the units
   scanned are dropped, the others' are still applied;
6. **drains the USN journals** every 2 s, one volume at a time (up to 64
   buffers per volume and poll, committing each with the position its volume
   reached). A batch's records are the volume's own, but the paths they name
   are read through its letter, so after a batch that read anything the
   letter is checked to still hold the volume, positively (`Attached::holds`:
   mounted now, and the same volume by its own identity; a GUID that
   cannot be read now is no match, since every NTFS root has the same file
   ID; a root on no drive letter, a network share, is not followed by the
   probes and holds): if it is gone, unreadable or another
   volume, the batch is not committed (a file it took for removed may only
   have been out of reach), and since the journal went past it, the journal
   is dropped, the drives are probed at once and the unit waits in `held`,
   being indexed meanwhile (`State::await_probe`; `batch_unconfirmed`). The
   store still holds the unit as of its last committed batch (with the
   renames under way there, #96), kept as it is meanwhile, so if the probes
   confirm the
   drive gone, that is parked when the store's note still says a start
   could carry on from it and nothing is due on it live. For
   the same reason a scanned unit whose drive does not hold the same volume
   when the scan ends is not published (`Rebuild::confirmed`,
   `seed::withhold`): its records, names and journal are taken out of the
   new index before it is saved, it is saved as not resumable, and it is
   indexing, in `held`, until a probe positively finds its volume, and it
   is scanned again, or confirms it gone. A journal
   read error on a volume whose root cannot be opened any more, or whose
   letter holds another volume now, is a drive going away or two swapping
   letters, not a broken journal (`Scanner::journal_unreachable`): that
   journal is held (`suspended`, not read; the replay is not over while one
   is) and the drives are probed at once, which confirms the departure or
   replacement or, once a probe positively finds the volume on its letter
   (a letter that cannot be read says nothing), reads the journal again. Any
   other read error
   means that volume's cursor is no longer valid: the volume alone is
   scanned again with that reason, the others keep what they read and are
   read on in the same poll (a journal that keeps failing does not keep a
   healthy one from catching up; issue #39), and a
   `journal.read_failed` error (key `journal-read:<unit>`) is shown while
   the scan runs; finishing it clears it. That scan is held back as any
   other (`rescan_failed`, `hold_back`), keeping its reason for when it
   runs;
7. applies **watcher changes** as an incremental scan, unit by unit
   (`apply_watched`): deduplicate to the topmost changed paths, remove
   each, and re-walk it (or just remove it if it no longer exists). Only
   while the unit is readable (`Scanner::readable`: not in `held`, not
   missed by the last probe, and its letter positively holding its
   volume) before and after the read; otherwise its changes are dropped
   and it waits in `held`, being indexed meanwhile (`State::await_probe`),
   to be scanned once a probe finds it. A watched
   drive going away would have its paths read as removed, and one holding
   another volume now would have that volume's read in;
8. retries a dirty store.

**`seed.rs`** performs the scans (§7.2). `scan_units` takes a `Rebuild`: the
units to scan, the units to keep as they are with their journals, notes and
recovery state. It marks the scan in progress and builds a `Seed` (the new
index itself, as an `IndexCell` that the volumes' trees are in from the
start, plus each scanned unit's outcome, the journals and the denied
paths). With units to keep (`keep`), the seed starts from their records,
copied from the live index, and from their file names, which each kept
journal copies into it (`VolumeJournal::moved_to`, `VolumeTree::copy_into`);
nothing about them is read from the disk, and they are not replayed while
the scan runs, so their positions still describe what was copied. The units
to scan go through `seed_ntfs` (each volume from its MFT, or walked when it
has no journal and none can be created, `journal_creation.rs` below) or a
plain walk. The seed is persisted straight from the
index together with the journal positions (`publish_seed`, which holds the
index for reading while `Persistence::replace_all` runs) and swapped in with
`finish_full_scan`. With nothing to keep it is a full scan (`whole`). Walk
results go directly into the seed's index; there is no intermediate map of
every record. What belongs to no unit any more (a volume no longer indexed)
is neither kept nor scanned, so it is gone from the index and from the
store.

What a scan reports, and at which severity (the codes are in §8.1):

- **Portable walk.** A folder or file it cannot read is a warning,
  `scan.access_denied` or `scan.failed`. Access denied with a path goes to
  the seed's `unreadable` (recovery state: results stay incomplete, but it is
  not a reason to scan again); any other warning makes the scan incomplete
  and due again (§7.3). Names skipped for not being Unicode are
  `scan.non_unicode` (info); `scan.no_roots` (warning) when no root is
  configured or available.
- **NTFS metadata walk.** A folder it cannot list is *info*: the names the
  MFT enumeration found in it are then read one by one, so the folder is not
  a gap by itself. A name whose metadata cannot be read is the gap. A file
  denied access is saved as the path to read again: the deepest folder the
  walk could not list that holds the file (`unreadable_subtrees`, which is
  what a retry rescans), or the file itself when no such folder does. An
  unlisted folder that holds no denied file stays info. Any other failure is
  one `scan.failed` warning with the number of names, and makes the scan
  incomplete. A metadata walk that fails as a whole is `scan.failed` as info,
  for the same reason.
- **Journal created.** A journal the service created for a unit during its
  scan (`journal_creation.rs`) is `scan.journal_created`, info, with the
  volume as its path and the sizes NTFS gave in the message. It is one of
  the unit's scan conditions: shown until that volume's next scan, not after
  a restart that resumes it.
- **No journal.** A volume or root that is scanned and followed without its
  change journal (USN unavailable, or the NTFS seed failed and the walk was
  used) is `scan.journal_unavailable`, info: its results are right and the
  watcher keeps them fresh. When no journal was created for a volume that
  has none, the message ends `; no journal was created: <why>`.
- **Progress.** While a full scan has published the names and their metadata is not
  read yet, `index.metadata_pending` (info).

The scan's summary line ends in `coverage complete` or `coverage incomplete`,
or `coverage complete but for paths denied to the service` when the only gaps
are the `unreadable` ones. A scanned unit is saved as resumable (`UnitNote::resumable`) when
the scan left nothing out on it but those paths and it is followed through a
journal.

**`journal_creation.rs`: `make_journal`** creates the change journal of an
NTFS volume that has none (issue #95; user decisions 2026-11-25 and
2026-12-04). `seed_ntfs_unit` calls it, through `Rebuild::journal_maker`,
when the ordinary `query_usn_cursor` of a unit being scanned fails with
exactly `ERROR_JOURNAL_NOT_ACTIVE` (`journal_not_active`); a journal being
deleted (1178), access denied or any other failure is not a missing
journal, and the unit is walked and watched. It acts only when all of these
hold, and otherwise says why not:

- `create_journals` is on (§5.2).
- The drive polls identified the volume on the unit's letter with a GUID
  (`Attached::fingerprint`), and the letter positively holds that same volume
  now (fingerprint verdict `Same`).
- At least one of the unit's roots is in scope (the unit is not wholly
  excluded).
- Every root of the unit, opened as the walk and the watcher open it
  (following junctions; `removal::final_path`, with
  `VOLUME_NAME_GUID`), is that volume's own folder at the root's own path.
  A root that is a junction (even to another folder of the same volume),
  lies under one, or is a mounted folder or another volume keeps the whole
  unit walked and watched: a journal of this volume would record the changes
  under the folder the root leads to, not under the root.
- `compass_windows::create_usn_journal` does not refuse the volume (§4.2):
  fixed, NTFS, the expected serial, not read-only. A journal that already
  exists is left as it is.

It asks for a 32 MiB maximum and an 8 MiB allocation delta (`JOURNAL_MAXIMUM`,
`JOURNAL_DELTA`; the typical settings Everything's documentation gives).
Measured on the test VM (BENCHMARKS.md), that request got what a request of
0 gets: 1 MiB with a 256 KiB delta on 300 MB, 2 MiB / 512 KiB on 4 GB,
4 MiB / 1 MiB on 12 GB, 32 MiB / 8 MiB on 64 GB, 256 GB and 1 TB; the other
requests measured on 4 GB were kept (16, 33 and 128 MiB), 31 MiB / 8 MiB
giving 31 MiB / 7.75 MiB. The sizes obtained are reported, not corrected
(user decision 2026-12-04). A created journal is `scan.journal_created` in
the unit's conditions, saying what was created; whether the volume is then
followed through it is the scan's to say (a cursor query or an enumeration
that fails still falls back to the walk, with `scan.journal_unavailable`).
The creation is logged when it is made, not when the scan publishes, since
a stopped or withheld scan publishes nothing and the next run cannot tell
who made the journal; the scan's log of its conditions leaves it out. A
journal found active when it was to be created (another program made it
meanwhile) is logged and used. When none is created, the
`scan.journal_unavailable` message says why. The scan asks again whether
the unit may still be read (`Rebuild::admitted`, and the stop flag) after
the checks, and `create_usn_journal` asks once more after its own query of
the volume, just before the creation; a refusal is checked the same way
before the walk that replaces the journal, since a root probe that failed
may have failed because the drive is going. A removal (issue #104) or a
stop that came meanwhile wins: nothing is created, and the unit is not read
(`Made::Withdrawn`), like one not admitted at its turn. A change already
asked of NTFS when the removal comes is not undone.

The ordinary query then runs again and the cursor is taken from the new
journal before the MFT enumeration, as for any journaled volume. The watch
the unit had is dropped when the scan is published (`watch_targets` follows
the journals), and the unit's note is resumable, so the next start resumes
the volume from its journal instead of scanning it. A journal deleted while
the service runs (`fsutil usn deletejournal`) fails the replay, that volume
is scanned, and the scan creates a new one (user decision 2026-12-04); if
the scan comes while the deletion is still in progress (1178), the volume
is walked and watched until its next scan, which creates it. Nothing is
created for a removable drive (even NTFS), a read-only volume, exFAT or FAT,
a network share, a volume without a GUID (a `SUBST` drive), a unit whose
letter changed hands, or a wholly excluded unit. The foreground host reads
no journals and creates none.

**`volume.rs`: `VolumeTree`** is one NTFS volume's view of the files the
search index knows by ID (§3.3), with the Windows side of it. It used to be a
namespace of its own, `file reference number → (parent ID, name)`, with its
own copy of every file name on the volume, next to the index's copy of the
names of the indexed ones. Now the names live only in the index, and the tree
is a small handle: the index cell, the `VolumeId`, the volume's root path and
ID, and the set of files whose names changed since the last save
(`track_changes`, `take_changes`, `has_changes`). Its methods (`insert`,
`remove`, `links`, `add_link`, `remove_link`, `link_path`, `resolve`,
`known_path`, ...) keep their meaning, and each takes the index lock for
itself, briefly. Reading the file system happens between calls, never under
the lock, so searches go on during replay.

- Paths are not stored; they are derived by walking parents up to the root
  (`known_path`, through `SearchIndex::file_path`). Renaming a directory is
  one `set_name`, and every descendant's derived path, and every record
  below it, follows automatically.
- A file with hard links has several names (`Link`s): one node per name in the
  index, linked in a ring. `add_link`, `remove_link` (which promotes another
  name when the first goes) and `link_path` manage them. Directories always
  have exactly one name (`insert`). MFT enumeration reports one name per file;
  the others are learned from the metadata walk, which inserts each entry
  with its file ID (`index_walked`, which reports a second name), from the
  volume's file layout (`adopt_links`, for names the walk does not reach),
  and from journal records after that. A change of a file's names, including the loss
  of a name to another file that differs from it only in case (§3.3), marks
  the file as changed.
- `index_snapshot` (a free function; it replaced `from_snapshot_into`) notes
  every name an MFT snapshot reports in an index, as a file known by ID, and
  then, for the early publish, indexes a name-only record for each in-scope
  path. It memoizes directory paths, skips records under non-Unicode names
  (counting them), and leaves out orphans and cycles, which have no path.
- `index_walked(entry, file)` indexes an entry the full scan's walk found,
  with its file ID where the file system gave one. `adopt_names` then takes
  from the early index the names the walk did not reach and the new index
  lacks, and returns the files that thereby have several names.
  `adopt_links` does the same with the names `enumerate_linked_names`
  reports, for files the tree already knows. `clear_records` drops the
  records under a directory that moved out of scope, keeping the files
  known. `in_index` makes a tree in an index and
  adopts what the index already knows of the volume; `restore` rebuilds a
  saved tree in an index that already holds the saved records (it collects
  the saved names, then adds them with `add_names`: the names find the nodes
  of the records' paths, and only files without a record need nodes of their
  own); `names_in` hands every name to the store.
- `resolve` falls back to `path_from_file_reference` for an unknown ancestor
  (for example, a system directory missing from the enumeration) and notes
  its path in the index (`place_file`), which also places whatever was
  waiting under it.
- Files stay known until a delete record arrives, even if their metadata
  cannot be read or they lie outside what is indexed, so later records
  beneath short-lived or renamed directories still resolve.

**`journal.rs`: `VolumeJournal`** is one volume's cursor, tree, the sets of
IDs that could not be placed (`unresolved`) or were skipped for their names
(`non_unicode`), and the name each in-progress rename started from
(`renaming`). `replay_journal` reads one buffer of a volume, and
`apply_usn_change` translates each record:

- the *old-name* half of a rename is remembered in `renaming`; the
  *new-name* half carries the destination, and until it arrives the tree
  keeps the source path. The two can be read in different buffers, and
  `renaming` is saved with the position, so a restart between them still
  knows the old name (issue #96);
- a *delete* (the file's last name is gone) removes every known name and the
  record's own name from the index, and forgets the node;
- a **directory** record has exactly one name, so (`apply_directory_change`)
  it replaces the node's name and resolves its path. Where the directory was
  before comes from the rename's own old-name record when there is one (the
  old parent's path plus the old name), otherwise from the tree. The old
  path must never be looked up by the directory's own ID: the file system
  would answer with the path it has *now*, and the move would go unnoticed.
  That is how a directory the tree cannot place (its parent is known only to
  the file system, or it was created and renamed before the enumeration saw
  it) is still moved correctly:
  - *unresolved*: count it and remove its previous path if there was one.
    When such a directory was moved under a parent that nothing can place (or
    given a name that is not Unicode, which is noted in `non_unicode`
    instead), the index has dropped the records below it at once, because no
    path leads to them;
  - *moved* (the path changed, including a case-only rename): remove the old
    path, re-walk the destination, and list the directory in the delta's
    `moved` set. By then the index has already moved the directory's node and
    its records with it, so the records sit at the destination, stale; they
    are dropped when the delta is applied, just before the rescan's upserts
    index the directory afresh (§5.4);
  - *renamed from an unknown origin* (only the new-name record was seen and
    the tree did not know the directory): there is no old path to remove,
    but the destination is still walked, once, so its contents are indexed.
    If the old-name record names a parent that nothing can place, the
    record is counted as unresolved, since the old path may still be indexed;
  - *out of scope*: never stat it. If it moved there from elsewhere, the
    records that came along with it are dropped at once
    (`VolumeTree::clear_records`), since nothing is indexed where it is now;
  - otherwise stat it and upsert the entry. If it is gone it is removed; any
    other error is recorded as a path issue. A directory the service was
    denied (`State::unreadable_paths`, handed to `replay_journal`) is also
    walked again in full: a permission change is such a record, and the
    directory's own metadata says nothing about whether it can be read now
    (issue #51).
- a **file** record (`apply_file_change`) is read with hard links in mind. A
  record carries only one of the file's names, and NTFS may journal a change
  under *any* of them, so:
  - a *new-name* record renames exactly the name from the matching old-name
    record, removing that old path even if the tree never knew it. Without
    an old-name record, a file with one known name is moved from it;
  - a `HARD_LINK_CHANGE` record adds its name, then every known in-scope name
    is checked on disk: missing ones are removed from the index and the tree
    (never the last name);
  - any other record naming an unknown name *adds* it. It is never a move,
    because moves always come with rename records;
  - every in-scope name is then stat-ed and upserted (`refresh_links`),
    because all names share one size and timestamps. A missing name is
    removed from the index but stays in the tree, because a parent
    directory may have been renamed since the record was written.
- Within one buffer, a file is stat-ed once, however many records it has
  (`Buffer::stat_cache`), unless its names changed: every record in the
  buffer was written before the buffer was read, so one read reflects them
  all.
- A name added, removed or renamed in a directory changes the directory's
  times, but NTFS journals only the entry, with the directory as its parent;
  no record names the directory (issue #110). So the parent of every create,
  delete and rename record (the old parent for an old-name record), and for
  a `HARD_LINK_CHANGE` the directory of every known name before and after
  it, is gathered (`Buffer::parents`), whatever the scope says about the
  entry: an excluded file still changes its directory. After the buffer's
  records, `refresh_parents` reads each one that has not had a successful
  read of its own record in the buffer (`Buffer::refreshed`), is placed by
  the tree, is in scope, is not under `\$Extend`, has a row in the index
  (only a row is refreshed, never added: the tree can still name a directory
  whose row an earlier buffer removed, until its rename records come) and is
  not at or below a path the buffer removes. It reads it by file ID
  (`FileIdReader::metadata`), so that it is the directory the records named
  and not whatever has its path now, and indexes its metadata at the tree's
  path; only a directory that is not a link counts (the tag is read for a
  reparse point). A directory that is gone, unreadable or no longer a
  directory is left alone: no removal, no condition, since later records or
  the next scan say what became of it. The reads are part of the buffer:
  its delta and its position are committed together, and the stop flag is
  checked between buffers, before each volume's, not during one. A stop
  that arrives while a buffer is applied may have cut short a walk the
  buffer needs (the destination of a moved directory), so that buffer is
  abandoned (`Interrupted`): its position is put back, nothing of it is
  committed, and the scanner saves nothing more before it stops, since the
  live tree already holds the buffer's changes; the next start reads those
  records again from the saved position. These are
  not the only ways a directory's times can change (its own records, such
  as setting its times, go through the ordinary path above).
- Replay never indexes a path under the volume's `\$Extend` (`ntfs_internal`):
  a record placed there removes the path and raises nothing. That directory
  is NTFS's own and no directory listing shows it, so a scan never indexes
  what is in it; replay can place it by file ID, and used to index the
  transaction log NTFS writes at shutdown, the one path a resumed index had
  and a rebuilt one lacked (#1). It also holds `\$Extend\$Deleted`, where
  NTFS moves a file that is deleted while still open until its last handle
  closes; such a file cannot be opened (the attempt fails with access
  denied), and it used to raise a "metadata unavailable" warning that kept
  the index incomplete for as long as the file lingered.

A record that cannot be placed puts its ID in `unresolved`; the ID leaves
the set when a later record for the same file places or deletes it, since
nothing is then missing from the index any more. A directory renamed from an
origin nothing can work out is different: what the index held at the old path
is stale wherever that was, so it is counted (`lost_origins`) until a full
scan. `record_journal_counts` turns these into the `journal:` condition
(`journal.unplaceable`, a warning, counting the entries) and the non-Unicode
set into the `non-unicode:` condition (`scan.non_unicode`, info). A path that
a record names and whose metadata cannot be read is a path issue,
`scan.access_denied` or `scan.failed`.

For the store, a journal gives its `checkpoint` (volume, root ID, journal
ID, next USN, and `renaming` as of that USN: a buffer can end between the
two records of a rename, and the old name is in the first record only, so
a restart there carries on with it, issue #96) and, per batch, a `VolumeChange` (`take_change`): the
checkpoint plus every file whose names the batch changed, with all the names
it has now. The tree records which files those are (`track_changes`,
`take_changes`) once it has been saved whole, and can be rebuilt from its
saved names (`VolumeTree::restore`). An earlier `usn-cursors.json` file is
no longer written; a leftover one is deleted at start.

**`watch.rs`: `WatchSet`** keeps a record per watched root, which outlives
its watches, and one `notify` watcher (notify 9) per watch.

- Each watcher's callback forwards changed paths (except under the data
  directory, compared by path identity like everything else) as
  `WatchSignal::Paths`, carrying the watch's `Tag`: its root and a
  generation that is new each time the root is watched, so a signal from a
  watch since dropped (its drive removed, maybe another volume on the
  letter now; issue #94) is not taken for the current watch's
  (`current`). `rearm` drops a root's watch so the next `sync` arms a new
  one, for a volume that may have been away; what the old watch reported is
  dropped with it, since a scan of the unit follows.
- What a watch says of itself goes to its `Trouble` word, in one atomic
  step on the watcher's thread (issue #99): a count of the reports of lost
  changes (an event that `need_rescan`, or of kind `Other`: Windows'
  overflow) and a mark, kept by every later report, once the watch has
  ended (any watcher error, which notify 9 sends for a read that failed or
  could not be started again before it stops the watch; or the removal of
  the watched folder itself). The callback never takes the state's lock.
- The scanner takes the words in (`absorb`, in `take_in` after the drive
  probe, and at the start of every `sync`, before any watch is replaced):
  a root whose word moved is unsettled and gets `watch.events_lost`, at
  once, so the index is incomplete even while the scan waits for a probe;
  an ended watch is dropped, so the next sync arms another. A loss on a
  settled root is `pending`: its unit is walked once even with no watch
  left, and that scan's sync arms the new one; so is one on a root that was
  due anyway (watchable again), while one that waits after a failed
  recovery keeps waiting. Roots that leave the targets
  take their record with them (a drive gone, a journal following them now).
- `sync(targets)` watches and unwatches roots to match `targets`, and
  records `watch.unavailable` (a warning) for any root it cannot watch. A
  root that could not be watched, or lost changes, may have changed unseen,
  so arming its watch later does not clear its condition: only a walk does,
  made while one watch stayed whole and quiet throughout. `begin_walk`
  notes, after the sync before a scan's walk, every watch and its word as
  last taken in, and the records of the walked roots; the scan, as it is
  published, asks `Walk::disturbed` in the same write of the state, and
  every watched root, walked or kept, whose word moved since (before the
  walk or during it) gets `watch.events_lost` there, so no scan is
  published complete with a change lost. `sync_after` then settles the
  walked roots whose watch is still the one the walk began with and
  reported nothing since. A sync publishes what it took in before it arms
  any watch, which can take a while (a share).
- Recovery is bounded: `due(now)` lists the unsettled roots that are watched
  or `pending`, unless they wait. A walk that was to settle a root (it was
  pending, or unsettled and watched when the walk began) and did not leaves
  it waiting `RECOVERY_RETRY` (15 minutes, the periodic check's interval),
  its condition kept; a root's first loss during an unrelated walk is
  walked again at once. A watch that ended and is replaced keeps the wait;
  a root that could not be registered and can be now (issue #93) is walked
  at once. `Scanner::rebuild` scans again, at most as many times as there
  are roots, the units of the due roots, and `take_in` asks for them on
  every pass, held back like any scan (`hold_back`: not a unit that waits
  for a probe).
- Known limits (issue #123): notify 9.0.0 still re-arms, reporting
  nothing, a read that fails with access denied on a folder that is there
  and not being deleted, and ends silently a read cancelled by someone
  else; a read pending on a volume that is dismounted or taken offline
  never completes; and a watched folder renamed away and replaced under its
  name keeps the old folder's watch. What is lost this way is noticed only
  by the periodic check.
- `watch_targets` decides which roots need watching: all of them without the
  NTFS backend, otherwise only those on volumes without an active journal.
- A watched drive can be removed while it is watched (issue #104). A watch
  keeps its root's folder open, and Windows refuses to remove a volume with
  a handle open on it, so each root has a guard (`removal.rs`, below) that
  releases the watch when the volume is about to be removed. A root whose
  guard was told so (`leaving`) is neither armed nor said to be unwatchable,
  is not `due`, and its unit is not read (see the scanner, below).
  `removal` says what a current guard was told, `renew` drops the guards of
  roots whose drive is known again, so the next sync makes new ones, and
  `rearm` drops a root's guard with its watch.
- A root's watcher is in its `Cell` (`removal.rs`), and a watch ends only
  through it (`retire`): an ended watch, `rearm`, a root leaving the
  targets, a guard's release. The watcher is closed on a closer thread of
  its own (notify's `unwatch`, which returns once the folder's handle is
  closed; in place, if no thread can be started). No guard nor watch of the
  root is made while one is closing: a sync waits up to `CLOSE_GRACE`
  (1 s), once, then leaves the root `deferred`, unsettled, with
  `watch.unavailable`, and not `due` until it is armed. A walk made while
  it is deferred (its unit's scan asked for otherwise) tries to settle
  nothing, so it earns no wait, while a wait a recovery made under a watch
  earned is kept. The cell of a root that leaves the targets while its
  watch is closing is kept (`retiring`) and taken back if the root is
  watched again. When the close ends, the closer sends `WatchSignal::Idle`,
  and `take_in` syncs once `ready_deferred` says a deferred root can be
  armed: it is then due, and walked once. A root that then cannot be
  watched for another reason is refused like any other, and no longer
  deferred.

**`removal.rs`: guards and cells (issue #104).** Each watched root's `Cell`
holds, under one lock, its watcher (`current`), whether one is being opened
or closed (`opening`, `closing`), the guard registered now (`epoch`) and what
that guard was told (`Phase`: `Active`, `Leaving`, `Gone`, `Stayed`).

- A `Guard` is a device notification, `CM_Register_Notification` filtered on a
  handle to the root opened as notify opens it (following junctions), with
  no right to its contents. It is made only for a folder of its own drive's
  volume: the volume GUID of the opened handle
  (`GetFinalPathNameByHandleW`, `final_path`, which journal creation shares)
  is the letter's. A root that leads to
  another volume (a junction, a mounted folder) or to none (a share) is
  watched without, as before #104, and the log says so once (user decision,
  2026-12-01). The callback runs on a thread of the system's pool, the same
  in service and foreground mode.
- On a removal query, a removal pending or complete, the callback, for the
  current epoch only (a guard replaced since, or one that could not be
  unregistered, acts on nothing): marks the root `Leaving` (`Gone` on
  completion), reports the watch `Ended` ("its drive is being removed"),
  so the gap is known before anything waits, hands the watcher to a closer
  thread, closes the guard's own handle (it would refuse the removal as
  well), waits until the root is neither opening nor closing a watch, at
  most `RELEASE_WAIT` (5 s, per callback: a volume with several watched
  roots may take that long for each; unbounded only if no closer thread can
  be started, when the watch is closed in place), and sends `WatchSignal::Removal(root,
  epoch)`. It never vetoes the removal. A failed removal makes a `Leaving`
  root `Stayed`; a failure without a query of ours changes nothing.
- Arming takes three steps: under the lock, a root that is `Active` and has
  no watch, opening or closing, is marked opening; notify's `watch` runs
  without the lock; under the lock again, the watch becomes the root's
  watch if the root is still `Active`, and is otherwise handed to a closer
  in the same step that ends `opening`, so a removal's callback never finds
  the root idle while a late watch holds a handle.
- Dropping a guard unregisters it (from the scanner thread, never inside a
  callback), and leaves the root `Active` with no epoch. If unregistering
  fails, its handle is closed and its small context is kept for good, since
  a callback may still come; it acts on nothing.
- Known limit: notify 9.0.0's `unwatch` returns `Ok` even when `CancelIo`
  fails, leaving the folder's handle open; the removal is then refused, as
  before #104.

The scanner's part (`scanner.rs`): a current `Removal` signal holds the root's
unit (`held`), says it is being indexed (`await_probe`) and asks for a drive
probe at once; `Gone` also marks it `removed`. While a root is leaving,
`hold_back` holds its unit's scan back, `readable` refuses to read its
unit's changes or unreadable paths, and a scan asks `Rebuild::admitted`
just before each unit's walk: a unit that is not admitted is not read, and
like an unconfirmed one (issue #94) it is withheld from the published
index and waits for a probe, while the store keeps it (`Persistence::keep`,
and `unloaded`), so a departure parks it from there. The probes then make the
unit depart (missed twice), or, once a probe positively finds its volume
after a failed removal (`Stayed`) or after a completed one (`removed`: a
volume back on its letter before any probe missed it),
`recover_removals` takes in what the released watches reported (so the
roots stay unsettled and say so), renews the guards, and holds the unit,
which this same poll releases to be scanned and watched again: whether or
not the removal's signal was taken in first, since the drive probe runs
before the signals are read. A read already in progress when the removal
is asked (a walk, a subtree read) can still refuse it; the removal works once
that read is done.

**`metadata.rs`**: `entry_from_path` stats a single path into an `Entry`
(attributes from the journal record when known, otherwise from metadata).

---

## 6. `compass-cli`: the `compass` command

`crates/compass-cli/src/main.rs` handles a few reserved first words before
Clap parsing:

| Command | Action |
| --- | --- |
| `compass service install [--no-start]\|start\|stop\|uninstall [--purge]` | `parse_service_command`, then `compass_service::manage_service`, printing any messages it returns (needs an administrator terminal). |
| `compass status` | `Request::Status`; the `Status` itself is printed as pretty JSON (not the `Reply` that carries it), with `indexing` and `conditions` (§8.1). Meanwhile `update_check.rs` reads the update feed (`compass_service::release::feed_url`, with `ureq` and the Windows certificate store) on a thread, for at most 2 s in all; a newer, non-pre-release version adds an `update.available` info condition (user decision, 2026-11-24: the CLI tells, the launcher installs). A failed or late check adds nothing, and `COMPASS_NO_UPDATE_CHECK` skips it. |
| `compass index rebuild` | `Request::Rebuild` (the service checks for administrator rights); on `Ack`, one line saying the rebuild started. |
| `compass search <query> …` | Search for a name that collides with a reserved word, such as `status`. |
| anything else | A search. |

Output is one path per line, with `\n`, `\r` and ESC escaped so a hostile
filename cannot inject terminal control sequences. With `--print0`, paths are
NUL-separated and unescaped; with `--json`, the whole `Response` is printed,
its `conditions` (severity, code, message, path, count) included, which is how
a script reads them without parsing a message. A closed stdout (for example
`| Select-Object -First 5`) is not an error. Warning messages go to stderr as
`compass: <message>`, one per entry of `warnings`, whatever the severity of the
condition behind them. The exit code is `3` whenever the response is
incomplete, even if there are matches, because the results may be missing
entries; text output and exit codes did not change with conditions.

`--type` takes extensions (`--ext` is an alias) and `--kind` takes
`file|dir|any`, `folder` or a category. They were renamed on 2026-11-14
(`--ext` became `--type`, `--type` became `--kind`); the wire fields
`extensions` and `kind` did not change, and an old kind value given to
`--type` is refused with a hint.

Since 2026-11-19 (issue #34) the CLI's defaults are the launcher's: ranked,
and fuzzy where `input::fuzzy_by_default` says it applies. `--no-rank` and
`--no-fuzzy` turn them off; `--rank` and `--fuzzy` are still accepted, and a
switch with its opposite is refused, as clap refuses any option given twice.
The request's own defaults (`rank` and `fuzzy` false) did not change, so the
protocol did not. `search_request` builds and validates the request with
the shared values resolved. When `--kind`'s category and `--type` share no
extension, it sends nothing: the CLI prints an empty, complete reply with the
`query.extensions_excluded` condition and exits 1. The launcher's names
`--in`, `--case` and `--attributes` are aliases.

---

## 7. Lifecycles

### 7.1 Startup

```mermaid
sequenceDiagram
    participant Host as host()
    participant Store as SQLite store
    participant Scanner as scanner thread
    participant Pipe as pipe thread

    Host->>Host: data dir, protect ACL (service), log::init
    Host->>Host: State::loading() (no results yet)
    Host->>Host: configured_settings + exclude data dir
    Host->>Scanner: start_scanner (watch non-journaled roots)
    Host->>Pipe: spawn pipe_server
    Host->>Host: report Running to SCM, wait for stop
    Scanner->>Store: open + load_index_while (cached index)
    Scanner->>Host: State::publish_cached
    Scanner->>Store: saved state: notes, checkpoints, names
    alt some volumes resumable, their journals continuing
        Scanner->>Host: State::resume (those volumes)
        Scanner->>Scanner: scan the other volumes, keeping these
        Scanner->>Scanner: replay their journals from the saved positions
    else
        Scanner->>Scanner: full scan
    end
```

The pipe answers from the first moment. While the cached index is being read
(a second or two for half a million entries, several on a cold disk) a search
returns nothing, with `complete = false`, `indexing` and the info condition
`index.loading` ("loading the cached index"), instead of failing to connect
(only what the start resumes is loaded, below); and since the SCM is told `Running`
without waiting for the load (which runs on the scanner thread), a large index
on a slow disk cannot run into its 30-second start timeout. After the load,
searches run against the cached index and keep reporting `complete = false` until it has been brought up to date, so the CLI
exits with `3` instead of pretending the results are current. A stop request
during the load ends it within a few thousand rows.

**Resuming instead of scanning.** The store holds, for every journaled
volume, every name of every file (what the `VolumeTree` follows in the
index) and the journal position as of the last committed batch (§3.5). The
saved names are added to the index the cached records were just loaded into
(`resume_unit` is given the live index cell, and `VolumeTree::restore`
calls `add_names`): the names find the nodes of the records' paths, and only
files without a record, those outside the indexed scope, need nodes of their
own. Reading the journal from that position replays everything that
changed since, whether the host was running or not, exactly as live replay
does, so a start need not enumerate the MFT or list a single directory.

**Only what is resumed is served** (user decision, 2026-11-28, issue #39).
What the cache holds of a unit that is scanned at this start may be stale
whatever its volume, since no journal says what changed while no host ran,
so it is neither published nor read: searches miss that unit until its scan
is published (a full scan publishes each volume's names as soon as they
are enumerated, §7.2; a scan of some units, after the resumed ones are
kept). Before anything is loaded, `plan_start` decides which units the
start resumes. For each saved unit on a drive letter it compares what is
on the letter now (`Attached::found`, from the start's probe; a letter the
polls do not follow is read then, and none is known when the drives could
not be listed) with the saved fingerprint (`standing`, §5.5 `drives.rs`; a
note saved before fingerprints were kept is compared by its journal and
root ID):

- its volume (`Here`): kept, and resumed when everything below holds;
  otherwise it is scanned and its rows stay in the store until the scan
  replaces them;
- another volume (`Replaced`, a reformat on the same letter included):
  parked when a start could resume it, otherwise forgotten. Either way
  nothing of it is published, even when parking or forgetting fails;
- nothing (`Gone`): parked when a start could resume it (issue #94); what is
  left is forgotten by `load_into` when the unit is not indexed now;
- unknown (the letter is unclear, its GUID cannot be read, or the drives
  could not be listed): a probe that fails says nothing, so nothing is
  forgotten or moved on it. A unit a start could resume is parked, off the
  index and out of reach of a rewrite of `index.db`; when it cannot be
  parked it stays in `index.db`, unserved and kept through every save
  (`Persistence::keep`). One that cannot be parked and is not indexed now
  (a drive found automatically, when the drives could not be listed) is
  not forgotten by `load_into` either, and stays kept, however long it
  takes, until a poll that lists the drives tells what is on its letter
  (`DriveMonitor::tells`: a volume read in full there, or none), which
  parks it if it can be then and forgets it otherwise
  (`Scanner::undecided`, `settle_undecided`). If it is indexed now
  it is *unverified* (`Scanner::unverified`), indexing, its watcher paths
  and follow-up scans dropped: neither scanned nor served
  until a poll positively finds a volume on its letter, whether or not the
  letter changed, which resumes it from where it was parked when it is its
  volume (`settle_unverified`) and scans it otherwise, or until
  `UNVERIFIED_PATIENCE` (60 s) has passed, after which it is scanned. That
  scan is published even when no poll read the volume's GUID, as for a
  volume that has none (a SUBST drive): the one exception to publishing
  only what a letter positively holds (user decision, 2026-11-29), so that
  a letter whose GUID cannot be read for good is still indexed. A unit
  that could not be resumed anyway is scanned.

Then what was parked of a volume that is here now goes back into the store
when it can be resumed (`parked_refusal`, §5.5 `parked.rs`), found by its
fingerprint on whatever letter it was parked from, so a volume that moved
to another letter, or two that swapped letters, resume on their new ones.
A file read back stays until its unit is resumed (`StartPlan::unparked`),
so a resume that fails leaves it to try again. The parked volumes past
their age or the budget are deleted before and after. `load_into` then
loads only the rows under the resumed units' roots
(`Store::load_index_under_while`; an entry of a volume mounted in a folder
of another is that volume's, `owner_of`), reads each resumed unit's
identity again (`still_its_volume`), drops one whose letter does not hold
it any more (`StartPlan::changed`), which then waits, indexing and not
scanned, for a probe that positively finds its volume (`Scanner::hold_changed`,
`held`), what the store holds of it kept meanwhile and parked if it turns
out to be gone, whatever the live state says is due (`unloaded`), so a
volume that moved to another letter resumes there, and publishes the rest
**staged** (user decision, 2026-11-29):
their roots are hidden (`SearchIndex::hide`, which `search` skips while
every other operation sees the records, so the ranking stays exact), and
each is served only once its own journal has caught up, whatever another
journal did, and its letter is checked again to hold the volume saved
(`Scanner::reveal_staged`, which reveals it and deletes the parked file it
was read back from); the replay is reported until nothing is staged. A
unit that fails the check has its staged entries and journal dropped
unserved, keeps its parked file (and what the store holds of it is kept,
as for a batch that could not be confirmed), and waits, indexing,
for a probe that positively finds its volume, which has it scanned, or
confirms it gone. A scan that keeps a staged unit keeps it
hidden (`seed::keep`). A saved unit
that is not indexed now is forgotten in the store after the publish (issue
#97), so no rebuild is needed to drop it, unless it shares paths with a
unit indexed now (a volume mounted in a folder of one, a share under
another; `leaves_whole`), which the rebuild drops. When the store has no
unit notes nothing is resumed, so nothing is published. The planning and
the clean-up check the stop flag between units.

Each unit (each volume, §5.5) is resumed on its own (`Scanner::resume`,
`resume_unit`, issue #93), when all of this holds for it; anything else
means that unit is scanned. `plan_start` checks all but the names before
the publish (`start_resumable`); a unit whose resume then fails has its
published subtree taken out of the index again before it is scanned, with
any unit resumed under it. When its letter does not hold its volume any
more by then (`still_its_volume`), it is not scanned but held and kept, as
for a change `load_into` found: that is a drive that cannot be confirmed
again, not a journal that cannot carry on on a volume known to be there.
The conditions are:

- its saved note says it may be resumed: its last scan covered everything
  it could, it is followed through a journal, and nothing has been left
  outstanding on it since (`State::due`, §5.4). Paths the service was denied
  do not count: they are saved with the index as recovery state (§3.5) and
  are not a gap a scan could close;
- its scope note equals the current one: the same roots on the volume, the
  same exclusions that matter to them (compared by identity), the same
  backend, the same format number (`RESUME_FORMAT`, to be raised whenever a
  change to indexing makes an older saved index unfit to continue from);
- its journal still continues from the saved position
  (`UsnJournal::continues`): the same journal ID, and a position neither
  older than the journal's first record nor beyond its next one. A journal
  that was deleted and recreated, or has discarded records since, fails this,
  and so does another volume now on the drive letter (it has a journal of
  its own);
- the volume on its letter is the one saved: the same fingerprint (its
  volume GUID and serial, issue #39), or, for a note saved before
  fingerprints were kept, the same root file ID, which a resume then
  completes with the fingerprint read;
- its saved names can be read;
- the cached index loaded without error (a failed load leaves the store marked
  dirty, which rules out resuming any unit, §7.4).

A unit that is not resumed is logged with why (`not resuming E:\ from the
saved index: ...; it is scanned, and nothing saved of it is served
meanwhile`), and so is a saved unit that is not indexed any more (`... is
not indexed any more; its saved entries are left out`). The units that
cannot be resumed (a volume without a journal always) are then scanned,
keeping the resumed ones as they are (§7.2), before the resumed journals
are replayed; with none resumed, it is a full scan. A fixed NTFS volume
without a journal gets one at that scan when it may (§5.5), so the next
start resumes it. Such a unit not indexed
any more takes a rebuild that scans nothing, which leaves its entries out.

The foreground host never resumes: it has no journals, so it scans at every
start.

A resumed unit counts as scanned as of the previous run's last full scan,
and the index stays incomplete, with a `replay` issue, until the journals
have been read to their end and the units that were not resumed have been
scanned. `State::resume` also restores the resumed units' saved unreadable
paths as the path conditions they were (logging `restored N unreadable paths
from the saved index`), so an index saved with denied paths resumes exactly
as incomplete as it was, without a scan, and the scanner retries those paths
(§7.3). On a volume with half a million entries a restart is complete
again in about 1.4 s (1.1 s loading the index, 0.23 s placing the volume's
saved names in it), against about 10 s for the scan.
`compass index rebuild` still forces a scan.

### 7.2 Full scans

**Foreground (portable path).** One cancellable walk of all roots (§4.1).
Entries keep walk order, so results list in a stable order.

**Service (NTFS path), per volume** (roots are grouped so each volume is
enumerated once):

1. **Bookmark the journal first.** `query_usn_cursor` runs *before*
   enumeration, so any change that happens during the scan is replayed
   afterwards and none is lost.
2. **Enumerate the MFT** and note every name it reports in an index
   (`index_snapshot`): each as a file known by ID, and for each in-scope path
   a name-only record.
3. **Publish names early.** `publish_partial_volume` builds a new index from
   these names plus everything already known on other volumes. It is built
   outside the lock and only swapped in under it. Files on a large drive become
   findable by name in seconds, while the scan is still marked in progress.
4. **Index from the metadata walk** (`seed_volume`). The scoped walk of the
   volume's roots goes straight into a new index, the seed's, which the
   volume's `VolumeTree` is in from the start; it is authoritative for what
   it reaches, including second hard-link names the MFT omits. The walk lists
   directories in batches and reports each entry's file ID (§4.1), and each
   entry is inserted with its ID (`VolumeTree::index_walked`), so the walk
   builds the volume's namespace as it builds the records. A file found under
   a name the index did not have for it has several names (a hard link): the
   index now knows them all, so later journal records for the file refresh
   every one of them. The names the walk did not reach (outside the roots,
   excluded, in directories it cannot list), which the early index knows, are
   then taken over from it (`adopt_names`), so that journal records about them
   can still be placed; a file the walk found under one name and the
   enumeration under another has several. The enumeration reports only a
   file's first name, so a file whose other names the walk did not reach
   either would still look like it had one. Its other names come from the
   volume's file layout (`enumerate_linked_names`, every name of each file
   with several), read on a thread of its own while the walk runs and taken
   over after it (`adopt_links`, issue #37). Not while the enumeration runs:
   the two passes over the MFT then take twice as long each, and names became
   searchable 0.7 s later. If the layout cannot be read, a warning is logged
   and the scan goes on without it.
5. **Read files with several names individually** (`refresh_linked_files`).
   A directory lists its own copy of a file's size and timestamps, which NTFS
   refreshes only under the name the file was changed or last opened
   through, so the listing can be stale under *any* of the file's names. Each such file that has an indexed name has its own
   record read once by ID, applied to all its indexed names: about 37,000
   reads on a Windows installation, a second in all. Files with no indexed
   name are not read.
6. **Names the walk did not reach.** The names in the partial publish that
   the walk did not list (in directories it cannot read, say) are stat-ed
   individually; files that vanished are dropped; files whose metadata is
   still unknown keep their MFT record and make the scan incomplete.
   The early index is not kept: once the new one is published, every name is
   held once.
7. Keep the `VolumeJournal` for live replay.

The log records how long each step took (`MFT records enumerated`, `entries
listed`, `index written to the store`).

If a volume has no journal, the service first tries to create one
(`journal_creation.rs`, §5.5): on success the cursor is taken from it and the
volume is seeded from its MFT like any journaled one, with a
`scan.journal_created` condition (info). If no journal is usable or created,
or enumeration fails, Compass falls back to
the portable walk for those roots, uses notifications for them, and adds a
`scan.journal_unavailable` condition (info: the results are right).

**After either path:** the store is brought to the new index (§3.5: only the
rows that differ are written, so a scan that finds almost what was there
writes almost nothing) and then
the new index replaces the old one, the scan's conditions and completeness are
recorded, and every per-path and category condition (journal ones, including
`journal.read_failed`, and the non-Unicode ones) is cleared, since the fresh
scan reconciles them. The watch conditions are re-evaluated by the following
`WatchSet::sync_after` (§5.5: only a walk made while one watch stayed whole
and quiet clears one; a walked root whose watch reported trouble gets
`watch.events_lost` as the scan is published), and the store's by
`Persistence::report` (§7.4). A full scan
is cancelled (publishing nothing) if a stop arrives.

**A scan of some units** (issue #93: the units a start could not resume, one
whose journal could not be read, those due at the periodic check) is the
same for the units it scans, into an index that starts from the others as
they are (`seed::keep`, §5.5): their records and file names are copied from
the live index, and their journals go on from the positions they had. Only
the scanned units' conditions are settled, and `last_full_scan_unix` is left
as it was. The names are not published early: the index is served as it was
until the scan is done, since it has to hold the other units. On the test VM
copying 1.14 million entries of four volumes took about 2.5 s and the save
1.7 s, so an exFAT drive of 5,000 files was scanned in 4.3 s while a full
scan took 34 s (`docs/BENCHMARKS.md`).

### 7.3 Live updates

| Source | Covers | Granularity |
| --- | --- | --- |
| USN journal | Roots on journaled NTFS volumes (service mode) | Exact per-record changes, every 2 s |
| `notify` watcher | Every other root (all roots in foreground mode) | Changed paths, re-walked as subtrees |
| Periodic full scan | Every 15 min, **only when one is due** | Full reconciliation |
| Retry of denied paths | Paths the service may not read, checked every 15 min when no full scan is due | Each path, an hour after it is first seen, then daily |
| Drive probes | The eligible drive letters, every 5 s (§5.5) | A drive that leaves is dropped, one that arrives is scanned |
| Removal guards | Watched roots on a volume of their own letter (§5.5, issue #104) | A volume about to be removed has its watches released and is not read; a probe follows at once |

The periodic scan is the only thing that notices a change on a root no journal
covers when a notification is lost, and the only thing that settles
outstanding conditions. The scanner checks every 15 minutes, and scans the
units that are due (`Scanner::due`), keeping the others as they are (§7.2):

- a unit not followed through a journal (every unit in foreground mode); and
- the units of `State::due()`: the unit's last scan did not complete its
  coverage, a path on it could not be read for a reason other than denied
  access, a journal record on it could not be placed, or one of its roots
  cannot be watched (a scan can settle these). A gap that belongs to no unit
  makes them all due.

Paths denied to the service are not a reason. A scan cannot read them until
someone changes the permissions, and each scan reads the whole volume and
holds back live updates. They are recovery state, saved with the index (§3.5)
and restored when it is resumed (§7.1), and the scanner reads just them again
(`Scanner::retry_unreadable`, with `UnreadableRetry` keeping each path's
schedule). It runs at the same 15-minute check, on every unit the scan then
due does not read again: each unreadable path whose retry is due is
rescanned (`rescan_into`, without
removing what is under it first, since nothing there was read and what the
journal placed meanwhile is current) and the result is committed as an
incremental delta, unit by unit, and only when the unit's letter positively
holds its volume before and after the read and the unit waits for no drive
probe (issue #94): the delta carries no journal position, so a path read as
removed while its drive went away would be a deletion no journal recorded,
which resuming the parked volume would never undo. Otherwise it stays due.
The first retry of a path is an hour after the scanner
first sees it, later ones daily while it stays denied; a path no longer
unreadable is forgotten. A path that can be read now is indexed, and its
condition leaves the live index and the store; one that cannot stays as it
is. The log says `reading again N paths that could not be read`. This is the
user's decision for issues #20 and #49. A permission change on a journaled
volume is usually seen sooner: its journal record has the denied directory
walked again at once (§5.5), so the retry is for what no record reports.

Rebuild requests and watcher rescans are unaffected by the retry. When a
unit is followed through its journal and nothing but denied paths is
outstanding on it, a scan would find nothing new, at the price of reading the
whole volume again and holding back live updates meanwhile, so none runs: a
healthy installed service scans each volume once, when it is first indexed,
and from then on only follows its journal, across restarts too (§7.1),
whatever another volume needs. An index whose only gaps are denied paths
counts as healthy in this sense, though it answers `complete = false` (§8).

Both incremental sources produce a `Delta`, committed through `commit_delta`
(store first, then index). A watch that lost changes or ended, as the
backend reports it, makes its root unsettled (`watch.events_lost`) and
escalates to a scan of its unit (§5.5, issue #99), and a journal read
failure to a scan of its volume; the latter shows as the
`journal.read_failed` error until that scan finishes.

**A directory that moves** is the one change a journal record makes to more
than the record's own path. Replay moves the directory's node in the index at
once, which carries every record below it along; those records now sit at the
destination with whatever metadata they had. The delta lists the directory in
`moved`, removes its old path and rescans the destination. When the delta is
applied, the records under moved directories are dropped first and the
rescan's upserts index the directory afresh from the disk, so no stale record
outlives the rescan (searches in between may see the old records at the new
path, or none). A directory moved out of the indexed scope has its records
dropped immediately, because nothing is rescanned. The store, which goes by
path, deletes the old path's range and upserts the rescanned entries; it never
sees the intermediate state.

**A directory's own times** change when a name in it is added, removed or
renamed. Replay reads such a directory again after the buffer holding the
record (§5.5, issue #110). On a watched root it is read again when the
watcher reports its own path or a path above it, which nothing guarantees
for a change to one of its entries: there it may keep its old times until
the unit's next scan, which the 15-minute check runs because a watched unit
is always due. That is not a deadline: the scan has to run and finish
first.

### 7.4 Persistence failures

The store is a cache, so none of its failures stops the host; they differ in
what happens to the file:

- **The database file itself is unusable**: SQLite reports it as corrupt or
  as not a database, a row holds a value of the wrong type, or its schema
  version is newer than this build knows (after a downgrade). The file is
  renamed to `index.db.bad`, replacing any earlier one, its write-ahead log
  is removed, and a new database is created and filled by the scan. The
  `store.corrupt` warning says so (it is also logged). This holds whether the
  fault shows when opening, when loading or on a later write. Before this,
  such a file made the host fail at every start, and the SCM's recovery
  actions restarted it in a loop. `store.corrupt` clears once the replacement
  holds the whole index, that is, after a successful full save; if the
  database was set aside and rebuilt within one save, no state ever showed it,
  and the log line is its only record.
- **Anything else** (a locked file, an access check, a full disk): the file
  is left alone. At start the host serves an empty index, raises
  `store.write_failed` and tries again later.

If writing the store fails, the live index is updated anyway and the store is
marked failing: `store.write_failed` is raised as a warning at the first
failed write. The scanner then brings the store up to date with the live
index (`Persistence::replace_all`, reopening it if needed; only rows that
differ are written, and if the database file was replaced, that is all of
them) on a back-off: the first retry after 15 s, then after twice as long
each time, up to 5 minutes between attempts.
When a save succeeds, the condition clears. If writes keep failing for 10
minutes with changes unsaved, it becomes an error, because the index is not
being saved.

Neither store condition makes the index incomplete (§8): the index in memory
is right, it is only not being saved, and a client that treated this as
"results may be missing" would be wrong. The cost shows elsewhere: a restart
before a save succeeds starts from an older cache.

### 7.5 Shutdown

When a stop arrives (SCM Stop/Shutdown or Ctrl+C):

1. The host reports `StopPending` (checkpoint 1, 30 s wait hint) and sets the
   shared stop flag. Walks, MFT enumeration and journal draining all check it
   and return promptly.
2. A throwaway client connects to the pipe, waking the listener from
   `ConnectNamedPipe` so it notices the flag.
3. The pipe thread is joined (checkpoint 2), then the scanner thread.
   Per-client threads hold nothing the shutdown waits for.
4. The SCM is told `Stopped`, with a failure exit code if the listener had
   failed.

---

## 8. Completeness: when results are trustworthy

`complete` is derived from the conditions (§8.1). `State::complete()` is

> not indexing, **and** the last scan of every unit (every volume, §5.5)
> finished with full coverage, **and** no condition of severity warning or
> above is outstanding, except the store's (codes that start with `store.`).

Where "outstanding" covers the last scan's conditions, the category
conditions (`issues`) and the per-path ones (`path_issues`). In terms of the
sources:

- a full scan is not running, the cached index is not loading (`cache`) and a
  resumed index is not catching up with the journal (`replay`): that is
  *indexing*;
- the last scan of each unit was complete (`State::scans`; a resumed unit
  counts as scanned);
- there is no unresolved path condition (for example "metadata unavailable
  for …") and no category condition of severity warning or above: a root
  that cannot be watched (`watch:`), changed entries that could not be placed
  (`journal:`), a journal that could not be read (`journal-read:`).

Two kinds of condition never count. **Info** (a policy, or progress that
`indexing` already reports): names skipped for not being Unicode, a volume
followed without its journal, the metadata still being read. **The store's**
(`store.write_failed`, `store.corrupt`): the index in memory is right, only its
copy on disk is not (user decision, issue #20; §7.4).

**Completeness is not resume safety.** `complete` says whether searches may
miss something; `State::due()` says which units a scan could settle
something on, which is also what decides whether a unit's saved state may be
resumed (§5.4). A path denied to the service makes `complete` false but asks
for no scan and does not stop a resume: it is saved as recovery state,
restored when its unit is resumed, and retried on its own (§7.3). Every other
gap asks for a scan of its unit and stops that unit's resume.

How conditions clear:

- **Per-path conditions** clear when that path is read again or removed: a
  rescan of it or of a folder above it, or, for a file, its metadata read
  again. A directory's own metadata clears nothing, since its conditions are
  about what is in it (issue #51). A denied path clears when a retry (§7.3)
  or a journal record about it (§5.5) has it read in full, or when it is
  removed; the saved copy goes with the live condition, and the log says so.
- **Category conditions** clear when their cause succeeds: the watch is
  established, every record that could not be placed has been placed or its
  file deleted, a store write succeeds (`store.corrupt`: once the replacement
  database holds the whole index), the replay catches up, the cache is loaded.
- **A scan** reconciles everything on the units it scans except the watch
  and store conditions, which are re-evaluated by their owners
  (`WatchSet::sync`, `Persistence::report`); a full scan, everything but
  those. It also clears `journal.read_failed` for the volume it scans, since
  the scan is the recovery. What it could not read is what is left: its
  denied paths become the path conditions afresh.

Replies also say whether the index is **indexing** (`State::indexing`): a
full scan is running, a unit whose drive changed while it was read waits
for a drive probe (§7.3), or the `cache` or `replay` condition is present. That is
the part of incompleteness that settles on its own; what remains incomplete
once nothing is indexing is a lasting gap, which a client need not keep
asking about (the launcher backs off, §13.4).

Files that vanish before they can be read are silent removals, not
conditions.

### 8.1 Conditions

A **condition** is what the service, the CLI or the launcher says when
something is wrong or worth knowing: a severity, a stable code, a message for
people, and optionally the path it is about and a count (an aggregate of
many occurrences). The type is `compass_core::Condition`; the service sends
the list in `Response::conditions` and `Status::conditions` and in the
`SearchStart` frame, the log writes the same code on its line, and the CLI's
`--json` prints it. Severity is defined by what the reader can do, not by who
noticed it:

| Severity | Meaning in Compass |
| --- | --- |
| `info` | Normal operation or a policy; nothing is lacking that the user could expect to find. A scan, the cache load or the replay running; names skipped for not being Unicode. |
| `warning` | The component works and its results are right as far as they go, but coverage or freshness has a gap that does not close by itself soon: an unreadable folder, a root that cannot be watched, a store write that failed. |
| `error` | One request or action failed, or a promise is broken; the component carries on and the user can act (change the input, retry, ask an administrator): an invalid query, a failed action, a journal that cannot be read, a store that keeps failing. |
| `fatal` | The component cannot do its job at all, and nothing it can do alone changes that: the launcher cannot reach the service, or the service cannot start. |

The rules:

- **The service never sends `fatal`.** If a condition is fatal for the
  service, it has stopped: it logs `FATAL` with the code and exits with a
  service-specific code (§5.2). A client derives fatal from the transport (no
  pipe, no reply in time, a refused connection).
- **No client parses message text.** Messages are for people. A client decides
  from `severity`, `code`, `complete` and `indexing`. A reply from a service
  that predates conditions has only `warnings`; `Response::conditions()` turns
  each into a `legacy` warning.
- **A code is never reused** for another meaning, and a new one is an
  addition. Every code is in the table below (a test checks it). A severity
  that a peer does not know reads as a warning, so the frame is not refused.
- **Info travels but does not affect completeness.** The client decides
  whether to show it.
- **A failed request is never rewritten to a lower severity because a
  fallback exists.** A condition changes severity on its own only where it is
  retried (`store.write_failed`, from warning to error).
- **A condition that settles by itself in seconds is info** even though
  `complete` is false: the client reads `indexing`, not the severity.

The service bounds the list in a reply (§5.4): most severe first, at most 8
per code and severity with one stand-in for the rest, at most 32 in all.

Every code, with the severity it is raised at and what raises it. A client of
the service sees only the codes the service sends; the others are the
launcher's own, in the same shape, and `host.*` appear only in the log.

| Code | Severity | Raised by / meaning |
| --- | --- | --- |
| `scan.access_denied` | warning | A folder or file could not be read because access was denied (a full scan's walk, a rescan, journal replay, or an NTFS name whose metadata could not be read, as the folder holding it or the file itself). Makes the index incomplete, but asks for no full scan and does not stop a resume: it is saved as recovery state, restored on resume, and retried path by path, an hour after it is first seen and then daily (§7.3). Info when the NTFS metadata walk cannot list a folder that holds no such file: the names in it are read one by one. |
| `scan.failed` | warning | The same for any other read failure; also a scan that failed as a whole, and a rescan that failed. Info when the NTFS metadata walk as a whole or one of its folders cannot be read. |
| `scan.non_unicode` | info | Entries skipped because their names are not valid Unicode, from a scan or from journal replay (policy). Never makes the index incomplete. |
| `scan.no_roots` | warning | No root is configured or available to scan. |
| `scan.drive_missing` | warning | A root listed in `config.json` whose drive is not connected (at start, or since it was removed): it is not indexed until the drive is back, one condition per root, with its path. Keeps the index incomplete but asks for no scan, so a missing drive costs no periodic rescans (issue #94). A drive found automatically (no roots listed) leaves silently instead. |
| `scan.journal_unavailable` | info | A volume or root is scanned and followed without its change journal (USN unavailable, or the NTFS seed failed and the walk was used); the watcher and periodic scans keep it fresh. |
| `scan.journal_created` | info | The service created a change journal on a fixed NTFS volume that had none (issue #95), with the volume as its path and the sizes NTFS gave in its message (whether the volume is then followed through it is said by the absence or presence of `scan.journal_unavailable`). Logged when the journal is created. Shown until the volume's next scan. |
| `index.loading` | info | The cached index is being read; results are not available yet. |
| `index.replaying` | info | A resumed index is catching up with the changes made since Compass last ran. |
| `index.metadata_pending` | info | The names are searchable; their metadata is still being read by the running full scan (a scan of some volumes publishes nothing early). |
| `watch.unavailable` | warning | A root that needs watching cannot be watched, so changes there are noticed only by the periodic scan. |
| `watch.events_lost` | warning | A watched root's watch reported lost changes (an overflow) or ended (a read failed, or the watched folder was removed), before or during a walk of it (issue #99). Shown as soon as the scanner takes it in, even while the root's scan waits for a drive probe; cleared only by a walk made while one watch stayed whole and quiet throughout. A watch that cannot be armed again turns it into `watch.unavailable`. |
| `journal.unplaceable` | warning | Changed entries the journal reported could not be placed, so the index may be stale there; the next periodic scan reconciles them. Counts the entries. |
| `journal.read_failed` | error | A change journal could not be read; the cursor is no longer valid and a scan of that volume follows, which clears the condition. |
| `store.write_failed` | warning, then error | The index could not be saved (or the cache could not be loaded). A warning at the first failed write, retried on a back-off; an error when it has kept failing for 10 minutes with changes unsaved. Cleared when a save succeeds. Never makes the index incomplete (§7.4). |
| `store.corrupt` | warning | An unusable database was set aside as `index.db.bad` and is being rebuilt. Cleared once the replacement holds the whole index. Never makes the index incomplete (§7.4). |
| `host.data_directory` | fatal | Logged as the service stops (exit code 2), never sent: the data directory cannot be created or protected. |
| `host.configuration` | fatal | Logged as the service stops (exit code 3), never sent: `config.json` cannot be read or is invalid. |
| `host.pipe` | fatal | Logged as the service stops (exit code 4), never sent: the pipe cannot be served, for example the first instance is owned by another process. |
| `host.failed` | fatal | Logged as the service stops (exit code 1), never sent: any other failure. |
| `conditions.truncated` | that of the worst it replaces | Stands for the conditions beyond the bound of a reply; its `count` is the number of occurrences they stand for. |
| `legacy` | warning | Made by a client from a `warnings` string of a service that predates conditions. |
| `service.not_running` | fatal | Raised by the launcher: there is no pipe, so the service is not running. |
| `service.not_responding` | fatal | Raised by the launcher: the service did not answer within the deadline. |
| `service.refused` | fatal | Raised by the launcher: the connection was refused, for example the pipe is not owned by SYSTEM or Administrators. |
| `service.error` | error | Raised by the launcher: a request to the service failed for another reason, for example the service replied with an error. |
| `query.invalid` | error | Raised by the launcher: the query or a filter is invalid. |
| `query.extensions_excluded` | info | Raised by the CLI (and the launcher, #60) before sending: extensions given with `--type` that are not in the category `--kind` names are left out (`compass_core::input`). When none is left, no request is sent and nothing matches. The result is exactly what was asked for, so it never makes a reply incomplete. |
| `query.flag_repeated` | info | Raised by the launcher before sending: a flag typed in the bar more than once, other than `:type` and `:attributes`, which combine (`query_syntax.rs`). The last one counts. Never makes a reply incomplete. |
| `action.failed` | error | Raised by the launcher: opening, revealing or copying a result failed. |
| `update.available` | info | Raised by the launcher and the CLI: the update feed names a newer release (§13.1, `update.rs`; §6). The launcher's notification says it is downloaded and ready to install, or, for a copy the setup program does not own, where to get it; `compass status` adds it to the status's conditions. Never makes anything incomplete. |
| `update.failed` | error | Raised by the launcher: a check, download or installation of an update the user asked for from the tray failed. An automatic check or download that fails is only logged, as a warning, and retried the next day. A declined UAC prompt is not a failure. |

---

## 9. Threads and locking

| Thread | Created by | Does |
| --- | --- | --- |
| Main / `service_main` | process start / SCM | Startup, then waits for the stop signal and coordinates shutdown. |
| `compass-scanner` | `start_scanner` | **The only writer of the index.** Loading the cached index, full scans, journal replay, watcher updates, store writes. |
| `compass-pipe` | `host` | Accept loop. |
| `compass-pipe-client` (one per connection) | `pipe_server` | Reads one request, takes the state **read** lock, writes the reply. |
| notify's internal thread | `WatchSet::new` | Sends `WatchSignal`s to the scanner through a channel. |
| `compass-watch-close` (one per watch being closed) | `removal::Cell` | Closes a retired watch (notify's `unwatch`), then tells the root's cell; sends `WatchSignal::Idle`. |
| The system's thread pool | `CM_Register_Notification` (`removal::Guard`) | Runs a guard's callback when its volume is about to be removed (§5.5): takes only its root's cell lock, closes handles, waits at most `RELEASE_WAIT` (but see §5.5 when no closer thread can start); never the state's or the index's lock. |
| A scoped thread per NTFS volume, during a full scan | `seed_ntfs` | Reads the volume's linked names (`read_linked_names`, §7.2) and returns them to the scanner when it joins; takes no lock. |

There are two locks. The state is one `RwLock<State>`. The search index inside
it is a second `RwLock<SearchIndex>` (the `IndexCell`, §5.4), shared with the
journals' `VolumeTree`s, which follow each volume's files in it. **The index
lock is taken after the state's, never the other way round**, and searches take
the state's read lock and then the index's read lock (`State::query`). The
second lock exists so that replaying a journal record, which changes what the
index knows of a volume, does not wait for the state: every `VolumeTree`
method takes the index lock for itself, briefly, and the file system is read
between calls.

Readers (searches, status) run in parallel. Write locks are held briefly:
index construction (full scans, partial publishes) happens *outside* the
state's lock, and only the swap happens under it. This is safe because only the
scanner thread modifies the index, so a snapshot it read earlier is still
current when it swaps. A scan's index is already shared with its journals while
it is built, which is why the scanner drops the old journals first (§5.5).

Incremental `apply_delta` runs under the state's write lock and takes the
index's write lock inside it; its cost is proportional to the size of the
change. Saving a finished scan holds the index for reading while the store is
compared with it. Full scans still rebuild the whole index, so they are not
constant-time.

---

## 10. Security model

The service runs as LocalSystem and can see every file, so its IPC surface is
kept deliberately small:

- **Pipe ACL** `D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;0x0012008b;;;AU)`:
  SYSTEM, Administrators and the owner have full control; Authenticated Users
  may only read and write pipe data. Ordinary clients cannot create pipe
  instances. Remote clients are rejected.
- **Visibility.** Every local user can search every indexed filename and its
  metadata, including names in folders they could not open. This was an
  explicit product decision. Opening files is still governed by Windows
  permissions, and the IPC offers no content reads and no command execution.
- **Rebuild** requires Administrators membership, checked against the caller's
  identification-level token.
- **Anti-impersonation, both ways.** The client connects at identification
  level, so the server cannot act as it. The client refuses a pipe not owned by
  SYSTEM or Administrators, so a program that grabbed the pipe name first
  cannot pose as Compass. The server refuses to start if it cannot create the
  *first* pipe instance, so it cannot be silently shadowed either.
- **Data and install directories** get protected DACLs: the data directory is
  SYSTEM and Administrators only (it holds the full filename database and the
  log); the install directory is also readable and executable by Users. The
  setup program installs only in `%ProgramFiles%\Compass`, which Users cannot
  write to before that ACL is set.
- **Hostile names.** The CLI escapes control characters in paths it prints.
- **Updates.** The service never touches the network. The launcher and
  `compass status` read the update feed over HTTPS; only the launcher runs
  what it downloads, after checking its minisign signature (and the version
  it is bound to) against the public key built into it, and Windows asks for
  elevation before the setup runs (§13.1, `update.rs`). The private key is
  a secret of the release job only (`release.yml`); losing it would leave
  installed copies unable to update.

---

## 11. Testing

Unit tests are a child module of the code they cover (`#[cfg(test)] mod
tests` in each module, in `<module>/tests.rs` when long):

| Area | What is covered |
| --- | --- |
| core | The compiled query (the bit-parallel edit distance against the table distance on random strings, each kind of edit, patterns longer than a word, stems and extensions against the standard library, the literal text wildcards require, including alternatives and unreadable patterns), that wildcard, extension and stem-signature candidates lose no match against a check of every record, one case folding for every kind of query, bounded growth after trimming, substring/trigram/case behavior, wildcard and filter composition, fuzzy ranking and the completeness of trigram pruning, unknown metadata, local-date semantics, incremental updates and subtree edge cases, exact path rebuilding (separators, `C:\` and `/` roots, UNC), component identity (case, separators, final sigma), in-place metadata refreshes, pruning and compaction, batched directory removal and re-creation, tree-based and case-sensitive `--under`, early stop at the limit, posting-list encoding, seeking and intersection, SQLite round trips, identity-keyed upserts, range deletes, schema replacement, write-ahead-log mode, store faults (a corrupt file, a newer schema) against environment failures, a cancelled load, volume state (renames under way included) saved with the entries and moved by each batch, files known by ID (found at the nodes their records use, a renamed directory taking its names and records along, a parent named before it is known and placed later, every name of a hard-linked file kept until each is removed, a record inserted with its file ID, names that differ only in case, files surviving the removal of their records and compaction, names added in any order), and the differential save (an empty store round trip, only changed rows written, only changed files' names rewritten, notes no longer given removed, the result equal to the index after random changes, the fallback to a rewrite, a kept volume left as stored on both paths), the recovery state (saved with an index, following removals and upserts by path identity, none from a plain save), and the conditions (the serialized form, an unknown severity reading as a warning, a reply without `conditions` reading as legacy warnings, and every code being in the table of §8.1). Plus an ignored one-million-entry benchmark ([BENCHMARKS.md](BENCHMARKS.md)). |
| windows | USN record parsing (including malformed and unpaired-surrogate records), a root's own file reference (and none for a root that is a junction), file layout parsing (only files with several names, never a DOS alias, names past the buffer), the `FSCTL_*` codes against the Windows SDK, when a journal continues from a cursor, file-ID resolution, the batch directory listing (file references, hard links sharing an ID, listed metadata against a metadata read, metadata by file ID, a junction read by ID being no directory, each directory's entry before its contents, a directory's own metadata taken only from the directory listed, directories larger than one buffer, paths beyond `MAX_PATH`), walker exclusions (case-insensitive, below a directory), symlinks and junctions, missing roots, cancellation, non-Unicode names. Plus two ignored live NTFS tests that need elevation (enumeration and the journal; the file layout's names of a hard link; a journal buffer ending between the two records of a rename). |
| service | Frame round trips and malformed sequences, chunk frames against the message type's own JSON and against the frame limit, request framing, delta ordering, completeness rules (the loading state, which conditions ask for a scan, that denied paths leave the index incomplete but resumable and settle when read, and that info and the store's conditions never make the index incomplete), the bounds on the conditions of a reply, the store's retry back-off and its escalation to an error, the per-path schedule of the denied-path retry, a resumed index getting its saved unreadable paths back, denied paths saved as recovery state by a delta without marking the index not resumable, denied files saved as the unlisted folder that holds them, the host's exit code and code per cause, tree derivation over the index, hard-link bookkeeping (names adopted from the file layout only for known files), entries indexed and named in one step from a walk, change tracking, restoring a tree from its names into an index that already holds the records (sharing their nodes), the index not growing without bound when a node is renamed many times, the cache at start (published when healthy, set aside when corrupt or from a newer version, left alone and retried otherwise, interrupted by a stop), journal replay against real temporary directories (short-lived and renamed directories, a directory renamed below a parent only the file system knows, one the tree never knew, one of unknown origin, unknown parents and how they are settled, files awaiting deletion, scope, stat caching, directories whose entries changed read again by file ID after the buffer (create, delete, a rename split across buffers, hard links, an excluded entry, out of scope, read once, below a removed path, replaced at its path, no longer a directory or unreadable, without a row, a hard link first seen in its record, a volume root, a buffer a stop cut short abandoned), non-Unicode names, a moved directory's records following it and being indexed afresh, a directory moved where no path leads losing its records, and real hard links: added, written through either name, renamed, removed under a record naming another name, last name deleted), a volume saved and restored with its names and position, a rename under way saved with the position and finished after a restart, batches saved with their names and position and their unit's resumable mark, partial publishes, units (roots grouped by volume, the exclusions that matter to one, what is due and what a scan settles unit by unit, a resumed unit complete while another is still to be scanned, a scan of one unit keeping the others as they were, a tree copied into another index, something outstanding on one unit marking only it, scan plans), indexing a volume from its walk (vanished MFT names dropped, walk-only hard-link names registered and read from the file, a file whose other name is outside the roots read from the file, names directly in a root not taken for second names), the scope note of a unit, watch targets, path identity, prompt scanner shutdown, and live pipe tests (early disconnects, concurrent clients, rebuild authorization, owner verification). Plus ignored tests: hard links against the real journal and a whole restart (scan and save, changes while nothing runs, resume, replay, comparison with the disk, directory times included, after a replay stopped mid-buffer saved nothing), both needing elevation; a memory breakdown of a whole volume (elevated; it follows the scan pipeline: the early index, the index the walk builds, and the names adopted from the early one); and the peak memory of the scan pipeline on a real directory tree (no elevation). |
| log | The size cap and rotation to one old copy, and the line format with and without a code. |
| launch | Both argument grammars, the options each management action accepts, and the installer/launcher contract. The setup program's hidden operations, and that `compass service` does not take them. |
| compass-ui | `shell`: the identifier and main binary name in `tauri.conf.json` are the ones `compass_service::startup` uses. `search`: typed text becomes a ranked request for files and folders, nothing typed sends nothing, every built request passes the core's validation with fuzzy on (wildcard queries included), a missing pipe, a silent service and other failures are told apart, a reply serializes to the flat shape the page reads, only the newest waiting search and the newest waiting probe run (a search first), a probe tells an unreachable service from one that answers by the error's type, and a probe's reply serializes flat. `layout`: placement and fitting at several screen sizes and scales, and the alert's height and placement. `settings`: defaults, invalid fields, the `limit` cap, a created file, hotkey normalization and fallbacks, installed copies. `actions`: a missing item reported without asking the Shell, full paths only, the working directory, the clipboard text, the apartment left as found. `shell_icon`: request parsing, cache keys, the LRU, the deduplicated newest-first queue, a full queue, a slow extraction given up and not retried, the cap of abandoned workers (all with a fake extractor), and one real extraction. Ignored: the clipboard round trip, which would overwrite the clipboard, and two `catalog::discover` tests that read this machine's Start menu, packages and aliases (`live_catalog_on_this_machine`, `live_results_on_this_machine`). |
| ui page | Not unit tests of Rust: `ui/scripts/check-search.ts` drives the state machine (`search.ts`) and the path helpers through 48 scenarios (stale replies, the deferred Enter and what drops it, the selection rules, the retry and its backoff, stale rows under an error, the fatal screen and its gate, the probe, what the status region says), and `ui/scripts/check-icons.ts` checks that the icon lookup returns files that exist and the type labels. Both run under plain Node (`node scripts/check-search.ts`, `npm run check-icons` from `ui/`). |
| launcher window | `ui/scripts/window/` drives the real release window through WebView2's DevTools port, without injecting keystrokes: `check-window.mjs` (sizes, focus, no menu mode on Alt, rows, keys, mouse, states, the error row, stale rows and arrow selection, failed actions, Esc, reopening; `keymenu.ps1` posts the window message a lone Alt press produces), `check-service.mjs` (the fatal screen: not running, an application query, an empty query, the bar before the screen on show, not responding, recovery), `check-actions.mjs` (the real open, reveal and copy path), and `bench.mjs` and `memory.ps1` for [BENCHMARKS.md](BENCHMARKS.md). By hand on the development machine, not in CI ([DEVELOPMENT.md §4](../DEVELOPMENT.md#checking-the-real-window-without-keystrokes)). |
| install | Purging a data or install directory: which commands an installation owned by the setup program refuses, and when its Installed apps entry names the install directory. full removal, idempotence, keeping only the running executable, and never following junctions out of the directory, nor through a directory that is itself a junction. The `PATH` entry: added once however an existing entry is spelled (case, quotes, trailing separator, `%VAR%` references), removed without touching other entries, and the raw registry value's type and unexpanded entries kept (against a scratch key of the current user). The launcher's startup entry: its quoted command and target, written once and followed when the executable moves, a Task Manager switch-off kept, both values removed when disabled, and removal only from user hives where it starts the removed executable, however that is spelled, leaving `_Classes` hives and other programs' values alone (against scratch keys). Ending the processes running from an executable, but not a namesake elsewhere. |

`scripts/smoke-test.ps1` uses already-built binaries (`-BuildDir`, by default
`target\debug`). It starts an isolated, hidden
foreground host on a private pipe and data directory, then drives the real CLI
through search, fuzzy matching and filters, file creation, a directory rename,
deletion, and reconciliation after the host was down while files changed.

CI (`.github/workflows/ci.yml`) runs formatting on Ubuntu, Clippy with
warnings denied, the tests and the smoke test on Windows, the core tests on
Ubuntu, and the page's checks. A pull request runs only the jobs its changed
paths need, for the crates they touch and their dependents
(`.github/ci/changes.mjs`), and smoke-tests debug binaries. A push to `main`
runs everything and builds the setup program, smoke-tests its release
binaries, then installs the setup silently on the runner, runs it again over
the installation and uninstalls it (`scripts/setup-test.ps1`;
[DEVELOPMENT.md §3](../DEVELOPMENT.md#what-ci-runs)).

The rest of the installed service (NTFS journal replay, crash recovery,
rebuild, purge, the setup's pages and an upgrade between versions) is checked
by hand on a disposable VM, as described in [DEVELOPMENT.md §6](../DEVELOPMENT.md#6-testing-the-installed-service).

---

## 12. Known limits and direction

- **Sizes and dates come from directory listings**, except for files with
  several names, which are read individually (§7.2). A directory's copy is
  refreshed when a file is closed, so a file that is held open while it grows
  (a log, a database, a virtual disk) shows the size of its last close until
  it is closed (its close record refreshes it) or a full scan runs. With no
  periodic scan on healthy volumes and no scan at restart, that can be a long
  time; `compass index rebuild` forces one.
- **The early name publish** (§7.2) lacks second hard-link names until the
  metadata walk finishes, because MFT enumeration reports one name per file.
- **Nothing reconciles a healthy index.** A resumed index is only ever as
  right as journal replay made it. Outstanding conditions make it scan again,
  and a resumed index was identical to a rebuilt one over half a million
  entries on the test machine, but an error that left no condition behind
  would stay until a rebuild.
- **Paths denied to the service stay unread until someone changes their
  permissions.** They are saved with the index and restored when it is
  resumed, so a restart does not scan again, and the scanner reads just them
  again, an hour after it first sees each and then daily (§7.3). Until then
  searches answer `complete = false`. The retry timers are in memory: a
  restart starts them again, so each path is retried an hour after the start.
- **The installed service is validated by hand, not automatically.** A
  whole-drive run on a VM (392k entries; see [BENCHMARKS.md](BENCHMARKS.md))
  covered install, NTFS replay, update bursts, restarts, crashes, a reboot,
  standard-user access, journal replacement and purge; a later run (510k
  entries) covered cache faults, resuming after changes made while stopped,
  a killed process, a deleted journal, a changed configuration, and resuming
  at the automatic start after a reboot. A third (2026-11-25, up to 1.28
  million entries) covered several volumes, reused file IDs, journals that
  discarded records while stopped and while running, swapped drive letters,
  an exFAT volume, and volumes detached and attached again. The smoke test
  covers foreground mode only.
- **Drives that come and go are followed by polling** (issue #94), every
  5 s, so a drive is noticed a few seconds after it changes, and a removal
  up to about 10 s later (two probes). A journal-less volume removed and
  connected again entirely between two probes goes unseen, and its old
  watch may report nothing since; and the scanner probes between its other
  steps, so a long scan delays the probes. Until a removal is confirmed,
  the drive's entries are still served and the index can still say it is
  complete, as between any removal and the next probe. A departed drive is
  resumed when it comes back on any letter where what is configured is what
  was on its old one (#39), and a watched one is always scanned. An exact
  sector clone in a volume's place is taken for it, and a serial that a
  format writes again by chance would make a reformat that kept the GUID go
  unseen (Microsoft documents no collision rate).
  A unit whose drive changed while it was read
  stays indexing until a probe can tell its volume is there or gone, so a
  letter that stays unreadable keeps it so.
  A watched drive is released when it is to be safely removed (issue #104,
  §5.5), except when a walk or subtree read of it is in progress at that
  moment, or the watched root leads to another volume (a junction or a
  mounted folder) or to none (a share): the removal is then refused, and
  works again once the read is done. Windows itself may refuse one for a
  few seconds after a burst of writes, with no handle of Compass's open.
  An NTFS volume without a journal is walked and watched when none can be
  created for it (removable, read-only, a root that is a junction or a
  mounted folder, `create_journals` off; §5.5, issue #95).
- **A created journal is as small as NTFS makes it.** On the volumes
  measured under 64 GB (300 MB to 12 GB), the 32 MiB journal Compass asks
  for came out at 1 to 4 MiB (§5.5), so heavy churn while the service is stopped can pass the journal's
  first record, and that volume is scanned at the next start.
- **A scan of some volumes still copies the others.** Recovery is per
  volume (issue #93), but the kept volumes are copied into the new index, a
  cost that grows with everything indexed (about 2.5 s for 1.14 million
  entries), and the save then compares every stored row.
- **Live updates wait for a running scan** to finish (about 10 s
  for a 500k-entry drive, a few seconds for a scan of a small volume). Full
  scans are rare now: the first start, a rebuild, a changed format, or
  everything outstanding; a scan of one volume follows a lost journal, a
  changed configuration of that volume, or something outstanding on it.
- **A full scan still reads the whole store.** It writes only what differs
  from the index (`Store::save_index`, §3.5), but it reads every stored row
  and looks its path up in the index, and a first save, or one after more
  than 100,000 rows went stale, writes everything (about 2.2 s for 510k
  entries into an empty store; the database is 218 MiB). When the store is up
  to date, or about 1,100 paths differ, the save takes about 1 s.
- **Entries are still keyed by path.** The file names and journal positions
  that restarts resume from are saved beside them (§3.5), not merged with
  them. In memory the names are no longer duplicated: the `VolumeTree` is a
  handle on the index (§3.3, §5.5).
- **Path identity is case-folded** for every path, which is correct on
  Windows only.
- **Names that are not valid Unicode are skipped** rather than stored
  losslessly.
- **Clients collect all results in memory** before printing; framing streams
  the reply, but the CLI does not.
- **Memory.** The index, the volume's namespace included, costs about 180
  bytes per entry (87.2 MiB for 509,576 entries; the service idles at about
  110 MiB private on that drive). The `VolumeTree` used to hold another 34.5
  MiB for 422,498 MFT records. The merge of the tree into the index
  (Everything keeps one structure keyed by file reference number) removed that
  duplicate of the names of indexed files; its price is a 32-byte node
  instead of 24 (about 4 MiB), a file-ID table per volume (2.5 MiB), a node
  for each file outside the indexed scope, and file IDs inside the portable
  core (opaque 64-bit numbers there). What remains is mostly the trigram
  postings (31% of the index) and names (22%). A resumed start peaks about 54
  MiB above where it settles, while the saved names are placed in the index
  (measurements in [BENCHMARKS.md](BENCHMARKS.md)).
- **Toward Linux:** `protocol`, `launch` and `log` are already portable;
  `state`, `delta`, `scope` and `persistence` have no Windows dependencies and
  are the next to move out of `windows/`. A Linux backend would add an
  inotify-based watcher, a Unix-socket transport and a user-level daemon. There
  is no NTFS-style journal to rely on there.
- **Content search** (local embeddings) is a later, separate pipeline. Its
  authorization must not inherit the "everyone sees every filename" decision.

Planned work and its priorities are GitHub issues in the project "Compass'
features": among them #38 (open files' sizes), #104 (safe removal), #95
(creating missing
journals), #41 (readiness
detail), #43 (memory), #46 (Linux) and #47 (content search).

---

## 13. `compass-ui` and `ui/`: the launcher

The launcher is a separate program from the host and the CLI. It runs as the
signed-in user, in the user's session: a hidden, resident search bar that a
global hotkey shows, which searches through the service pipe as an ordinary
client like the CLI and can open, reveal or copy what it finds. It uses the
existing `Search` request and nothing is added to the pipe protocol for it
(§10 applies: it can read what any local user can). Flags typed in the bar
(`:type pdf`) are read by the launcher itself and become fields of that
request (#22).

The Rust side is `crates/compass-ui`, built on Tauri 2. The Tauri dependencies
are `cfg(windows)` and `build.rs` runs `tauri_build` only for a Windows target,
so the workspace still builds on Linux without WebKitGTK; there `main.rs` only
prints that the launcher runs on Windows. `build.rs` also watches `icons/`,
which `tauri_build` does not, so a changed icon triggers a rebuild. The page is `ui/`: Vite, React 19,
TypeScript and Tailwind v4, in the system's WebView2.

### 13.1 Rust modules

- `main.rs` chooses `shell::run` on Windows. In release builds it uses the
  Windows GUI subsystem (no console). `layout`, `search`, `settings` and the
  catalog's pure parts have no Tauri or Windows types and compile everywhere,
  so their tests also run on Linux; `actions`, `shell`, `shell_icon`, `update` and
  `catalog::discover` are `cfg(windows)`.
- `settings.rs` reads `%APPDATA%\Compass\ui-settings.json` (`hotkey`, `theme`,
  `limit`, `autostart`, `fuzzy`, `history`, `updates`), creates it with defaults when missing, takes
  the default for a missing or invalid field and returns a problem text for the
  notification. `limit` is 1 to 200 (`MAX_LIMIT`: the list is plain DOM, not
  virtualized); a larger value becomes 200 and is reported. `fuzzy` (default
  true) is typo tolerance for plain query text. `history` (default true)
  turns the history of used flag values on (`history.rs`). The module also normalizes
  hotkeys (`Win`, `Windows` and `Meta` become `Super` for the parser), lists the
  candidates (the configured one, `Win+Alt+Space`, `Ctrl+Alt+Space`) and decides
  whether the executable is an installed copy (`is_installed`: under
  `%ProgramFiles%` or `%LOCALAPPDATA%\Programs`). The file is read once, at
  start, and written only by the launcher, never by the service. Problems are
  reported with a notification (`notify`), which also writes them to the
  launcher's log (§13.1, `shell.rs`): a release build has no console.
- `layout.rs` holds the window's numbers: width 680, the bar 56, rows of 40
  with 8 above and below, the footer 40, at most 8 rows (an expanded window of
  8 rows is 432 logical px), and the alert's body 216 (`ALERT_BODY_HEIGHT`,
  `--spacing-alert`), so the alert window is 272 (`ALERT_HEIGHT`);
  `ui/src/theme.css` and `App.tsx` use the same values, and a change goes to
  all three.
  `fitted_rows` reduces the rows to what a monitor's work area allows (never
  below one, keeping an 8 px margin at the top and bottom), and
  `window_position` gives the top-left corner: centred horizontally, the top at
  22 % of the work area but raised so the window stays inside it, never above
  the top margin. `alert_height` shrinks the alert to the work area as
  `fitted_rows` does the rows (never below the bar), and `placement_height`
  is the taller of the two views, the one `show` positions from. It is pure
  arithmetic, tested without a window.
- `resize.rs` changes the window's height (issue #69). A shown window grows
  or shrinks in 150 ms (`cubic-bezier(0.2, 0, 0, 1)`), with its top fixed and
  its bottom edge moving over a page laid out once, at the taller of the two
  heights; a size set while hidden (`place`) is taken at once. Wry fits
  WebView2 to the window on every `WM_SIZE` (a subclass in wry 0.57), so a
  window resized step by step would re-lay out the page at each step, and
  the page lagged the window: measured, most frames of every expansion showed
  window with no page in it (docs/BENCHMARKS.md). So, while the window
  changes height, `shell.rs`'s subclass, installed after wry's and so called
  first, swallows `WM_SIZE` (`holds_size`). Growing, WebView2's controller
  and wry's container window are first given the final height
  (`size_webview`, the controller kept at setup), and the window waits one
  DWM frame for the page to paint; shrinking, WebView2 keeps its height and
  the page keeps what it showed while the edge sweeps up over it (`App.tsx`,
  §13.2). The window then moves a step per DWM frame (`DwmFlush`). The end
  sets the fixed size and sends the window its own `WM_SIZE` again, so that
  wry fits WebView2 to it. The steps run on the UI thread, which owns the
  window and the controller: a worker thread only waits for the frames and
  posts them, so a step, a resize the other way and a hide never interleave,
  and a newer resize stops an older one (`GENERATION`) and starts from the
  height the window has. Without Windows' animation effects
  (`SPI_GETCLIENTAREAANIMATION`, also what WebView2 reports as
  `prefers-reduced-motion`) the window takes its height at once (growing,
  after that frame); without the subclass it resizes at once, as before. The
  order fixes the instant resize too, which in most expansions showed the
  grown window a frame or two before the page painted in it. This relies on
  how wry sizes WebView2: check it again (`ui/scripts/window/resize.mjs`)
  after a Tauri or wry upgrade. The page sees its new height (`innerHeight`)
  only at the end of a shrink, so the window scripts read heights through
  `settled` (`lib.mjs`).
- `query_syntax.rs` reads the flags out of the typed text (issue #60). It is
  pure (today's date, the profile folder and the settings are passed in as a
  `Context`) and returns a `Parsed`: the `Plan`, the flags with their byte
  spans, and info notes.
  - Syntax: a flag is `:name` or `--name`, from the table `FLAGS` (each
    flag's names, the bar's first; the CLI's names are aliases). A value flag
    takes the next word or a quoted one; a switch takes none. A word counts
    as a flag only if its name is known; an unquoted word that is an
    unfinished prefix of a known name (`:typ`, `--ty`, `:`) is a draft, and
    any other word is query text (`C:\x`, `:)`). A quoted word is text,
    unless it directly follows a value flag; there are no escapes. The query
    is the text words, joined by the white space between them, or by one
    space where a flag stood between.
  - Values: what a value means is `compass_core::input`'s, as in the CLI
    (§6). Each value is checked on its own (the core's validation of a
    request holding only that field, `parse_kind`, `resolve_date`,
    `expand_home`), then the whole request is validated without `under`
    (an empty index answers a missing folder before checking the rest). An
    `:in` path must be absolute after `~` (`C:` alone is `C:\`; user
    decision of 2026-11-19: the launcher has no working folder).
  - Repeats: `:type` and `:attributes` combine; any other flag repeated is
    `query.flag_repeated` and the last counts (`:fuzzy` and `:no-fuzzy` are
    one setting). `:exact` turns fuzzy off, typed or from the setting;
    otherwise `fuzzy` is the typed switch or the setting through
    `fuzzy_by_default`.
  - Drafts: a draft name, a value flag without a value, or a value that
    fails its check while it is the word being typed (no white space after
    it) is left out of the request, with its `problem`. Once white space
    follows it, or the text is parsed as `settled` (the page's pause), a
    problem makes the plan `Invalid`. A value flag without a value never
    has one.
  - Plans: `Nothing` (no query and no filter), `Search { request, apps }`,
    `NoMatch` (a category and `:type` share no extension; never sent as
    `extensions: []`), `Invalid(message)`.
  - Apps (issue #64, user decisions of 2026-11-19): `shows_apps` keeps the
    catalog's apps for `:kind file`, `any` and `app` and for the switches,
    and drops them for `:kind dir`, any other category, any `:type`, `:in`,
    `:path`, `:size`, the dates and `:attributes` (an app row has none of
    these), and for plain text that asks for files (`is_file_search`).
  - `View` is a parse as the page receives it: spans in UTF-16 units, each
    flag's `chip` text (canonical name, value quoted only where needed; it
    parses back to the same flag), the notes, the completion, and a `key`
    (the request serialized) that is the same for texts planning the same
    search. `used_values` gives the history what a search applied;
    `completing` says what the last word is being typed as.
- `completion.rs` completes that last word (issue #62): a flag name (the
  bar's names in table order, then the aliases, with a space after), the last
  extension of a `:type` list (used ones first, then every category's,
  skipping those already listed), a `:kind` (used, then `file`, `folder`,
  `any` and the categories, only values `parse_kind` accepts), or an `:in`
  folder (used folders under what is typed, then the subfolders of its
  parent; outside quotes, names with spaces are skipped). Its `Sources` are
  the history and `folders.rs`.
- `folders.rs` lists subfolders for that completion on one thread with a
  slot of one request and a cache (10 s, 32 parents, failures included). A
  caller waits at most its deadline (100 ms from the `parse` command) and
  gets nothing when the listing is late; it is cached when it arrives. A
  network folder that hangs costs one thread and no suggestions, never a
  frozen bar.
- `history.rs` and `frecency.rs` keep the flag values used (issue #63):
  `%LOCALAPPDATA%\Compass\ui-history.json` (per machine, not roaming; user
  decision of 2026-11-19), per key (`type`, `kind`, `in`) a value with a
  count and the time of its last use. Frecency is the count halved every 30
  days since the last use; `ranked` orders by it and the cap of 200 values per
  key drops the lowest. `type` and `kind` values compare without case, `in`
  folders by `path_identity_key`. Saving replaces the file atomically; a
  missing file is an empty history, a corrupt or unknown one an empty history
  and a notification. A value is recorded when an action runs on a row of a
  search that used it (`shell.rs`), never per keystroke. `frecency.rs` is its
  own unit so that the history of opened items (#65) reuses it; the two
  histories keep separate files (decision of 2026-11-19).
- `search.rs` runs a search (§13.4). `run` parses the text
  (`query_syntax::parse`, with today's local date and the profile folder),
  turns a plan that sends nothing into its outcome (`Empty`, `Invalid`, or an
  `ok` reply with no rows and the note for `NoMatch`), and sends the request
  with `compass_service::request_with_timeout` and a total deadline of 2 s;
  the parse's notes are added to the reply's conditions. `Searcher` is the
  one worker thread and its waiting jobs: the newest search and the newest
  probe, a search first. `probe` sends `Request::Status` through
  `request_with_timeout`, only to know whether the service answers
  (issue #21); it classifies the error by its type, as a search does, and
  never adds a pipe operation.
- `actions.rs` is what a result can be asked to do: `open` (`ShellExecuteExW`
  with the default verb and the item's folder as working directory; "Open
  with" when nothing is associated; a cancelled prompt is not an error),
  `reveal` (`SHOpenFolderAndSelectItems`; files, folders and drive roots) and
  `copy_path` (the clipboard as `CF_UNICODETEXT`, prepared before the clipboard
  is emptied, with a few retries when another program holds it). A path that no
  longer exists is reported before the Shell is asked, since the index can be a
  moment behind the disk. The functions run on blocking threads, each in its
  own single-threaded COM apartment (`Apartment`), and fail with a sentence for
  the window's error row.
- `shell_icon.rs` serves Windows shell icons to the page through the
  asynchronous `icon://` URI scheme (§13.5).
- `catalog/` is the per-user application catalog (issue #16), merged into
  the results by `search.rs` (§13.4). The index, the service and the CLI do
  not know about it. It lists the Start menu's "All apps"
  (`shell:AppsFolder`) as one `App` per logical application, never grouped by
  name:
  - identity: a packaged app is its AUMID; a desktop app is its target and
    arguments (`path_identity_key` of the target); anything else (a web
    link, a document) is its own entry;
  - `keys`: what a localized name hides. That is a package's executable and
    execution aliases from its `AppxManifest.xml` (`notepad` for "Blocco
    note"), and the program of a desktop app started without arguments;
  - `duplicates`: the raw files that verifiably are the app, answered by
    `Catalog::index_of`. They are:
    - a shortcut (Start Menus, Quick Launch with the taskbar's pins, the
      user's and the public desktop) with the same target and arguments, or
      that records the app's AUMID (`System.AppUserModel.ID`, as Chrome's
      shortcuts do);
    - the program of an app without arguments;
    - a package's own executable;
    - an alias in `%LOCALAPPDATA%\Microsoft\WindowsApps` whose
      `IO_REPARSE_TAG_APPEXECLINK` data names the app's AUMID.

    Squirrel installs (Discord, Slack, Teams) are seen through:
    `<folder>\Update.exe --processStart X.exe` (and nothing else) counts as
    the stub `<folder>\X.exe` without arguments. Where `<folder>` holds
    `Update.exe`, each `app-<version>\X.exe` is a duplicate of that stub's
    app.

  A desktop app whose program is verifiably gone (a shortcut an uninstall
  left behind) is left out: no row launches nothing, and the shortcut stays
  a file row. `Source::exists` answers only for a fixed local drive
  (`GetDriveTypeW`); a network share, a removable drive or a refused read
  is not known, and keeps the app. The program checked is the one the
  shortcut starts (Squirrel's `Update.exe`, not its stub). The check runs
  with each build, so a program removed without touching its shortcut goes
  at the next rebuild.

  `manifest.rs`, `alias::parse`, `shortcut::expand_variables`,
  `shortcut::as_apps` and `build` are pure and tested against a fake
  `Source`. `discover.rs` is the Shell side, and `CatalogHandle` runs it on
  its own thread. For the window scripts, `COMPASS_UI_CATALOG_FOLDER`
  (`discover::FIXTURE_VARIABLE`) names a folder that replaces the
  machine's Start menu: the app list is that folder's shortcuts, one
  desktop app each (`shortcut::as_apps`, as the Shell lists a Start Menu
  shortcut, launched by the program's path), with no packages or aliases,
  and only that folder is watched. The checks then do not depend on what
  the machine has installed (#56). Unset, as in normal use, the catalog is
  the machine's; the ignored `live_` tests are the real-catalog checks. That thread builds
  at startup, and again when apps come, go or change, or when the window is
  shown with a catalog older than 10 minutes. The first build starts once
  the watcher's notifications are open, so that a change made while it
  reads the folders is followed (issue #115); it waits at most 2 s for them
  (`FIRST_BUILD_WAIT`, user decision 2026-11-29), and a watcher open later
  asks for one more build and a catch-up rebuild 10 s after it, on a clock
  of its own that no change puts off (issue #117): a shortcut made just
  before a late open leaves no notification, and the Shell may list it
  only after that build. An open on time asks for nothing more. Opening them took 0.3 ms, and the first catalog
  was published as soon as before (measured 2026-11-29). Without a watcher
  it builds at once. It is in a COM apartment only while it builds; nothing
  waits for it.

  `watch.rs` waits on change notifications for the Start Menus, Quick
  Launch, the desktops, the execution aliases, and `%LOCALAPPDATA%\Packages`,
  which gets a folder for each package registered for the user. Files and
  folders created, deleted or renamed count everywhere; a file written
  counts too, except in `Packages`, because a shortcut edited in place (a
  new target or arguments) keeps its name. Saving a document on a desktop
  therefore asks for a rebuild too, which is harmless. Windows may report a
  folder's own write time up to about 2 s after the files written in it
  (1.7 s measured), so the count of rebuilds is a matter of timing where
  writes are watched; the watcher's burst test watches names only. After a change it
  waits until the folders have been quiet for 2 s and asks for a rebuild,
  then a second one 10 s later unless another change comes first: the
  Shell lists a new shortcut in its app list about 3 s after the file
  appears (2.8 s measured), so the first rebuild can still see the old list.
  The folders stay watched between the two. Each folder is opened and read
  for changes (`ReadDirectoryChangesW`, overlapped, on a manual-reset event
  the watcher waits on) on that one handle, re-armed after each signal:
  Windows keeps the changes made before the re-arm and reports them at
  once. Opening the notifications for every wait lost such changes (seen
  in CI). A read that works is never replaced while its folder is the one
  under the name, since a change made while its replacement was opened
  would be lost (issue #114). Every 60 s, on a clock of its own that no
  stream of changes puts off, each folder's name is checked (issue #117):
  a folder missing is looked for, so one created later is watched too, and
  one whose name holds another folder now (renamed away and made anew) or
  nothing is watched anew, since the handle follows the folder it opened.
  The folder compared is the one the read's own handle names (`FileIdInfo`,
  128-bit IDs, so ReFS too); a name that cannot be read says nothing. The
  check runs on time, but its opens are synchronous: a folder on a share
  that does not answer can hold it up. A read that fails (its folder
  deleted) or cannot be re-armed is given up, and so are the reads whose
  events fail a wait on their own, or all of them when none does; they are
  watched again like missing ones. A read given up is cancelled and its
  storage, handle and event are kept until Windows says it is over,
  without waiting for it, so a cancellation a driver leaves pending holds
  up nothing else; each folder has at most one such read, and while it has
  one its folder is not replaced a second time. Storage still in use when
  the watcher ends is never freed. Losing a folder's watch and getting one
  count as changes, settled and rebuilt twice like any other, since its
  apps may have gone or come while it was not watched. Measured in the real window: a shortcut
  added to the Start Menu shows as an app about 13 s later, and one deleted
  goes about 13 s later. The Shell's app list shows a shortcut's new target
  about 3 s after an edit in place (2.7 s measured), so the second rebuild
  picks it up. Shortcuts are read with `IShellLinkW` without `Resolve`, a fresh
  object for each (a reused one kept the previous shortcut's AUMID). A failing
  item is skipped and noted in `problems`. On the development machine:
  170 apps, about 1 s in a debug build, about 2 MB of private bytes in the
  launcher process.
- `shell.rs` builds the application and owns its behaviour:
  - the launcher's log (issue #20), started first: `compass-log` writing
    `%LOCALAPPDATA%\Compass\logs\compass-ui.log` (1 MiB, one rotated copy;
    local, not roaming, because it describes one machine), mirrored to stderr
    in development builds. It records the start (version, settings file,
    hotkey registered), every notification at its severity, each change of
    whether the service answers, action failures (`action.failed`, with
    their paths), and catalog, tray, border and icon failures. It never
    records what is typed;
  - plugins: single-instance (first, so a second launch only shows the
    window), global-shortcut, opener, notification and updater (used from
    Rust only, `update.rs` below, so the page keeps `core:default`); and the
    asynchronous `icon` URI scheme, handed to `shell_icon::Icons`;
  - the window comes from `tauri.conf.json` (hidden, undecorated,
    transparent, shadow, always on top, no taskbar button, 680x56 logical
    px). `show` places it on the monitor under the cursor from the taller of the
    *fitted expanded* and the alert geometry (`layout::placement_height`,
    `fitted_rows` and `window_position`, above), so the bar is at the same
    place whether the window shows only the bar, the rows or the alert, and
    each view always fits the work area. It sizes it
    for its current view, remembered in `Geometry` (the `WindowView`: bar,
    results or alert, and the fitted expanded and alert heights), by equal
    minimum and maximum sizes
    (`set_fixed_size`), shows and focuses it and emits `compass://shown`. The
    window is `resizable` only because a non-resizable undecorated window
    keeps an 8 px dialog frame where the Acrylic shows untinted, so
    `forbid_resizing` destroys the edge drag strip Tauri adds to resizable
    undecorated windows (`TAURI_DRAG_RESIZE_WINDOW`) and subclasses the
    window so that every sizing hit test answers `HTBORDER` (dragging an edge
    used to shrink the window). The same subclass drops `SC_KEYMENU`, the
    command a lone Alt press and release sends: the window has no menu, and
    the menu mode it entered swallowed the next key, so an Alt press that
    reached the shown window (a second Alt during the Alt+Space hotkey) lost
    the first character typed (#44). The same subclass also holds back
    `WM_SIZE` while the window changes height (`resize.rs`, above). `remove_border`
    clears both the DWM border colour and the caption colour: the accent
    showed on the edges and as a 1 px line at the top;
  - it hides on focus loss and when closing is requested (the close is
    prevented, so the window stays resident). Every hide goes through
    `hide_window`, which emits `compass://hidden` so that the page stops
    retrying and drops what it was waiting to do, and sets WebView2's memory
    target to low (`ICoreWebView2_19::SetMemoryUsageTargetLevel`; `show` sets
    it back to normal): the page stays loaded and running, and WebView2 trims
    its working set (issue #4). The page is never suspended instead: that
    would cost the instant show. A change here is measured with
    `memory.ps1`, shown and hidden, back to back with the build before it.
    The run loop ignores an exit
    request without an explicit exit code, so only the tray's Quit ends the
    process. If the environment variable `COMPASS_UI_STAY_OPEN` is set (to
    anything), losing focus does not hide the window: the window scripts use it
    to drive the page from outside (DEVELOPMENT.md); they also set
    `COMPASS_UI_CATALOG_FOLDER` (the fixture catalog, `catalog/` above).
    For the same scripts, `COMPASS_UI_DEVTOOLS_PORT` opens WebView2's DevTools on that port: the
    window is created at setup (`"create": false` in `tauri.conf.json`) from
    its configuration, with wry's default browser arguments
    (`browser_arguments`) plus `--remote-debugging-port`; an invalid port is
    reported in a notification. WebView2 always starts with `--disable-gpu`
    as well: the page draws in software, and the GPU process, the largest
    share of the resident tree, shrinks from 58 to 74 MB to 13 MB (issue #4,
    BENCHMARKS.md);
  - the commands of §13.3: `search` hands the page's text to the `Searcher`
    started at setup with the settings' `limit` and `fuzzy` (the answer goes
    out as `compass://results`; if the worker thread cannot start, a
    notification says searching is unavailable); `parse` (asynchronous, off
    the UI thread) returns the `View` of a text with its completion, from the
    managed `Bar` (the settings, the profile folder, the history unless
    `history` is off, and the folder lister); `probe` asks the `Searcher`
    whether the service answers (answered as `compass://service`);
    `set_view` resizes the window between the bar, the bar plus rows and
    footer, and the bar plus the alert (`resize.rs`, above); `open`, `reveal`
    and `copy_path` run an `actions` function on a blocking thread and hide
    the window when it worked, or reject with the reason when it did not;
    when it worked and the page named the search's text, the values that
    search used are recorded in the history, on a blocking thread; the tray's
    "Clear history" (disabled when `history` is off) deletes it;
    `open_settings` is the footer's gear and the tray's item (the alert has no
    gear, so the tray is the way to the settings there): it hides the
    window, recreates the settings file from the settings in effect if it was
    deleted, and opens it, with a notification on failure;
  - the hotkey toggles the window; registration tries the candidates in order
    and reports why earlier ones failed through a notification (logged, with
    the hotkey finally registered);
  - the tray (Show, Open settings file, Clear history, the update item, Quit;
    left click shows) names the active hotkey in its tooltip;
  - autostart (`compass_service::startup`: an `HKCU` Run entry with
    `--hidden`) is synced to the setting only for an installed copy, and an
    entry switched off in Task Manager stays off; a launch without
    `--hidden` shows the window at once;
  - on Windows 11 (build 22000 or later) the window gets an Acrylic effect,
    and its theme is set when the settings force light or dark.
- `update.rs` updates the launcher (issue #88) through `tauri-plugin-updater`,
  from Rust, on its own threads; the page knows nothing of it. User decisions
  (2026-11-24): automatic checks a minute after start and then about daily
  (an hourly look at the wall clock, so sleep counts), off with the `updates`
  setting, and always on request from the tray; the update is downloaded
  before it is announced; the announcement is a notification and the tray
  item, never the window; installing waits for the user's choice. The feed
  is `compass_service::release::feed_url` (the latest GitHub Release's
  `latest.json`, or `COMPASS_UPDATE_FEED` for tests), so the CLI reads the
  same one.
  - The tray item shows the `Phase`: "Check for updates", "Checking…",
    "Downloading x.y.z…", "Install Compass x.y.z and restart", "Download
    Compass x.y.z…" or "Installing…", enabled only where choosing it does
    something; a check, download or installation runs one at a time.
  - Only a copy the setup program owns (`compass_service::installed_by_setup`:
    it runs from `%ProgramFiles%\Compass` and the setup's Installed apps entry
    names that folder) is updated in place. Any other copy, from `compass
    service install` or a build, is told about a newer version
    (`update.available`) and its item opens the release page. Automatic checks
    run only in an installed copy (`settings::is_installed`).
  - The updater checks the setup's minisign signature against the public key
    in `tauri.conf.json` (`plugins.updater.pubkey`) when it is downloaded and
    again before it runs, and with `requireSignedVersion` the signature must
    name the version the feed announces, so an altered feed cannot pair a new
    version number with an older signed setup. A release is offered
    (`offered`) when it is newer than the installation, in the setup's
    installation the lower of the launcher's version and the entry's
    `CompassVersion` (`compass_service::setup_versions`), which the hooks
    write only after a complete install; and when it is no older than the
    running launcher nor than the entry's `DisplayVersion`, below which the
    template refuses a passive setup in `.onInit`, before any hook could
    start the launcher again. A setup that failed partway can leave the new
    launcher with the old marker and other programs (VM, 2026-11-24); the
    same release is then offered again and completes the upgrade. Both values
    are read again just before a setup is started. A verified download is
    kept in
    `%LOCALAPPDATA%\Compass\updates` (`release.json`, the feed's release as
    received, and `setup.exe`), so it survives a restart: at start
    `restore_update` and `verify` offer it again, and one that no longer
    verifies or is no longer newer is deleted. A purge deletes it with the
    rest of `%LOCALAPPDATA%\Compass`.
  - Installing hides the window, verifies the cached setup again
    (`Update::verify`), writes it to a folder of its own under `%TEMP%`
    (`compass-update-*`, removed at the next start) and starts it with
    `ShellExecuteW` as `/P /UPDATE /R`, plus `/ARGS --hidden` for a launcher
    started hidden (`start_setup`): passive mode, which can ask for
    elevation (`/S` cannot), the arguments the plugin uses. Only once the
    setup has started does the launcher run Tauri's `cleanup_before_exit`
    and exit. It does not call the plugin's `Update::install`, which runs
    that cleanup (removing the tray icon) before starting the setup: a
    declined prompt then left a launcher with no tray icon still holding the
    hotkey (VM, 2026-11-24). The per-machine setup asks for elevation
    through UAC; a declined prompt (`SE_ERR_ACCESSDENIED`) leaves the update
    offered with no error. The setup then runs as any upgrade does (§5.2),
    and `/R` starts the launcher again, as the desktop user (the template's
    `RunAsUser`).
  - Failures are `update.failed`: a notification when the user asked, a
    logged warning for an automatic check or download. "Up to date" after a
    check from the tray is an info notification.
  - The staging folder is the user's own, as is `%TEMP%`: a program running
    as that user could swap the setup between the check and its start, but
    such a program can already show its own UAC prompt, so this adds no
    privilege (UAC is not a security boundary). The service does no
    networking and takes no part in updates: an update that runs as
    LocalSystem, unattended, would put download, verification and execution
    of code in the most privileged process, and was deferred (issue #88).
- `tauri.conf.json` also sets the CSP, and `capabilities/default.json` grants
  `core:default` only.

### 13.2 The page

The page keeps its logic out of the components: a pure state machine decides,
a small store runs what it asks for, and the components only draw.

- `types.ts` holds the payload types of the contract with Rust (`Appearance`,
  `Entry`, `SearchReply`, `ServiceProbe`) and imports nothing, so the Node check scripts can
  use it. `api.ts` wraps the commands and events with those types. Outside
  Tauri (plain `npm run dev` in a browser) every call fails and a warning is
  logged once.
- `search.ts` is the state machine: `step(state, event)` returns the new state
  and a list of effects, and imports nothing at run time. The *full text* is
  the chips and the input's text joined by spaces; Rust parses it and the
  *key* of its parse says what it plans (the request, the invalid value, the
  empty intersection, or nothing). It has five counters: the *revision*
  (raised every time the key changes), the *seq* (the number of one `search`
  call; only the latest is awaited), the parse number (only the latest parse
  is used), the *session* (raised every time the window is shown) and an
  *action epoch* (so that the failure of an old action is not shown against a
  newer query). The state is the chips, the text and caret, the full text,
  key and latest parse, the rows shown with the revision and text they answer
  (`shown`), the `failure` of the current revision (why it has no rows of its
  own: an invalid value or a failed search, with its status, code and message,
  and whether it is fatal), what is known of the service (`service`: `unknown`,
  `ok` or `down`, and for `down` the `fatal` condition's code and message),
  the `gate` (see below), the probe numbers (`lastProbe`, and `probing`
  while one is out), the selection, the request awaited, the deferred Enter
  and the action error.
  - Events: `input` (with the caret), `parsed`, `settle`, `reply`, `retry`,
    `shown`, `hidden`, `service` (the answer of a probe), `gate`, `retryNow`
    (the fatal screen's Retry or Enter), `move` (arrows, PgUp, PgDn), `hover`,
    `click`, `enter`, `reveal`, `copyPath`, `escape`, `tab`, `unchip`,
    `removeChip`, `actionFailed`.
  - Effects: `parse` (text, number, settled), `search` (text, seq,
    settled), `probe` (seq), `startGate` (session, ms), `setView`, `open`,
    `reveal`, `copyPath` (path, epoch and the text of the search the row came
    from, for the history) and `hide`.
  - The window's view (issue #21), `viewOf(state)`: `alert` when the service
    is `down` and the `gate` is open, whatever is typed; else `results` when
    the key is not empty; else `bar`. The exported `step` appends a `setView`
    effect whenever an event changes the view. The gate is closed by `shown`
    and by `hidden` and opened by a `gate` event for the current session,
    `ALERT_DELAY_MS` (200 ms) after `shown` (effect `startGate`): the bar
    paints first, and a service that answers within the delay never shows the
    screen. `shown` also finds out whether the service answers: it sends the
    rerun search, or a probe when the text plans no search.
  - Whether the service is down: a search reply with severity `fatal` (for a
    reply without a severity, the status `not_running` or `not_responding`)
    sets `service` to `down` and `fatal` to its code and message; an `ok`
    reply sets it `ok`, and so does a `failed` one with another severity (the
    service answered with an error). A probe's answer sets it the same way.
    `wantsProbe` is true while the window is visible, the service is `down`,
    the text plans no search and no probe is out; then `retryDelay` is
    `RETRY_MIN_MS` and the `retry` event sends a probe. A `retryNow` sends the
    search, or else a probe, at once, only on the fatal screen and with
    nothing outstanding. On the fatal screen Enter is `retryNow`, and the
    arrows, hover, clicks and actions do nothing.
  - Chips (issue #61): when a parse answers, each flag in the input that is
    neither a draft nor invalid and that white space typed before the caret
    follows becomes a chip, its `chip` text appended to the chips in the
    order typed and its span removed from the input; the caret moves with the
    text. So the flag being typed or edited stays text, and pasted flags are
    all chipped. `tab` accepts the completion (`ghost`, shown only with the
    caret at the end) and chips the flag ending the text; with nothing to
    complete it chips that flag, or settles a draft at the end. `unchip`
    (Backspace at the start of the input) turns the last chip back into text
    with the caret after it; `removeChip` is a chip's ×. Esc clears the chips
    with the text.
  - Drafts: a parse whose key is unchanged (a draft added, white space)
    keeps the rows, which stay current, and sends nothing. While a draft with
    a problem stands, `settleDelay` asks for a pause of `SETTLE_MS` (800 ms);
    then the text is parsed again as settled, and its problem, if any, shows.
  - Plans that send nothing show at once: an invalid value is a `failure`
    with status `invalid` and code `query.invalid` (an error row, and the
    rows of the last valid query stay as stale rows); an empty intersection
    is an empty `ok` whose notes are shown as info rows over the muted "No
    matches" row.
  - Stale rows (issue #21): while the current revision has a non-fatal
    failure (an invalid value, or a search the service failed) and rows are
    held, `isStale` is true and `listedEntries` returns them, dimmed, with
    the selection cleared, so that an Enter meant for the text being fixed
    opens nothing. `move` and `hover` select them as usual, and then Enter,
    Ctrl+Enter and Ctrl+Shift+C act on the selection; a click opens the row
    clicked. A change of the key clears the failure, and the next reply
    replaces the rows.
  - `notices` lists the rows above the results: the action error, then the
    current revision's failure, as errors, then the parse's notes as info
    rows. `emptyMessage` is "No matches" when a reply has no rows and there
    is no failure. The `Shown` rows no longer carry a status or a message,
    and the footer no longer takes anything from the state.
  - Rules it enforces: a reply is used only if its `seq` is the one awaited,
    so a stale one is dropped; old rows stay while a newer query runs (no
    flicker), and a click on one opens it; Enter acts at once only on rows of
    the current revision, otherwise it is remembered as a *deferred Enter*,
    bound to the revision and the session, which fires when that reply comes
    (or when the parse answers with the same key) and
    is dropped by a changed text, Esc, hiding, moving the selection, or a
    failed request; a reply to a new revision selects the first row, while a
    refresh of the same revision (the rerun on show, the retry) keeps the
    selected entry by path and the scroll; Esc clears a non-empty text, then
    hides; `wantsRetry` says when the same query is sent again and
    `retryDelay` after how long (§13.4).
  - `scripts/check-search.ts` drives it through 48 scenarios under plain Node;
    its driver answers each parse as Rust parses plain text, or with the flags
    a scenario gives.
- `store.ts` holds the one state, runs the effects through `api.ts` and owns
  the retry timer (armed with `retryDelay`, 1 to 30 s), the settle timer
  (armed once per parse that leaves a draft with a problem) and the gate
  timer (one per show). A `probe` command that fails outright is answered as
  `ok`, so that the probe is not left outstanding. A `parse`
  command that fails outright is answered as plain text, so that the search
  still reports what is wrong. Components read it with
  `useSyncExternalStore` and handlers call `dispatch`, so none closes over a
  stale state. A `search` command that fails outright becomes a `failed` reply
  so that the query is not left pending. `connect` attaches the shell's events
  and tells Rust the size the page is in (after a reload, Rust may still hold
  the previous page's size).
- `App.tsx` handles the keys (Up, Down, PgUp, PgDn, Enter, Ctrl+Enter,
  Ctrl+Shift+C, Esc, Tab, and Backspace with the caret at the start of the
  input while there are chips; the input's caret moves are reported too, and
  the `caret` signal puts the caret back after the text changed under it;
  typing while something else has the focus goes to the input), applies the
  appearance given by the `appearance` command (called at start, because the
  event may fire before the page listens) and the `compass://appearance` event
  (a `data-theme` attribute when a theme is forced, and a `no-backdrop` class
  when there is no Acrylic, which makes the page paint a solid surface), and
  turns the state's counters into focus and scrolling.
- Components (`components/`): `SearchBar` is the 56 px bar: the compass icon
  (inlined SVG following the text colour), the chips, and the input. The
  chips are a row of their own before the input, because spans drawn over an
  input lose the caret's place once they have padding: each is a 28 px
  squircle (`--spacing-chip`) with the name muted, the value in the text
  colour and a ×. The newest chips that fit in 40 % of the bar
  (`CHIP_SHARE`, measured on an invisible copy of every chip) are shown,
  always at least one, and the older ones collapse into a leading `+N` chip.
  `ChipPopover` lists them under it, each with its ×, on the window's solid
  surface (a non-modal `role="dialog"`, at most the window's height, then it
  scrolls with a thin thumb). A click on `+N` opens it with the focus left in
  the input. From the keyboard, ← at the start of the input moves the focus
  onto the chips, the newest first: `+N` and each chip's × are the stops,
  ← and → move between them (→ past the last returns to the input), Delete
  or Backspace removes a chip (the focus goes to the next newer one, or the
  input), and Enter, Space or ↓ on `+N` opens its list with the focus on the
  first ×, where ↑ and ↓ move, Delete, Backspace or Enter remove, and Esc or
  → go back to `+N`. Esc or Tab return to the input, as does typing, which
  keeps the key. A focused chip or `+N` has an inset ring in
  `--selection-edge` (at least 3:1 against the chip and the bar). Esc in the
  input closes an open list before the window's Esc; a click outside,
  editing the text or the window losing the focus also closes it. A newest
  chip wider than its room scrolls sideways, without a scrollbar, with a fade
  over the hidden edge (`--fade-start`, `--fade-end`). The input is named "Search files and apps" whatever the
  placeholder, and described by a visually hidden hint listing the chips and
  what Tab completes (`aria-autocomplete="both"`). The ghost
  completion is a copy of the input's text, invisible, followed by the
  completion in the faint colour, laid under the input in the same font. `ResultList` is the
  plain DOM list, named "Results" (or "Results for “…”" while its rows are
  stale), with the muted row "No matches" before it, outside the listbox,
  which holds options only. `Notices` draws the
  messages above it (issue #21): compact tinted cards with the rows' margins
  and corner, 32 px for one line, not options of the listbox, so the arrows
  and Enter pass them by; an error card (the error colour on
  `--error-surface` with an `--error-border`, a circled "!") for a failed
  action, an invalid value or a service error, then an info card (the
  `--info` blue on `--info-surface` and `--info-border`, a circled "i") for
  each note of the parse. A long message wraps, and its text is selectable.
  The cards carry no live role: one visually hidden `role="status"` region
  in `App`, always present, says `announcement` (`search.ts`): the
  messages, then "No matches" or the count of current rows ("12 results",
  English plural rules). `StaleCaption` is the muted line "Results for
  “…”" above stale rows; `ResultRow` draws a stale row one text token down
  (name muted, path and type faint) with its icon at 55 % opacity, unless
  selected, so its text keeps 4.5:1. `ResultRow` is a 40 px row; selected,
  it has the `--selection` tint at once, and a 3 by 16 px bar at its leading
  edge in `--selection-edge` (at least 3:1 against the row and the tint,
  which alone is 1.2-1.3:1; `Highlight` in high contrast mode, which drops
  the tint). The bar is one for the list (`SelectionBar` in `ResultList`),
  which travels to the selected row in 150 ms (`cubic-bezier(0.2, 0, 0, 1)`),
  for the arrows, the page keys and the pointer alike, so that the eye
  follows where the selection went; it jumps when the rows are replaced (a
  new answer, or the same rows refreshed) and when its row is out of view (the
  list then scrolls at once and carries the bar: sliding after that, it went
  back by the distance scrolled first), and appears in place when there was
  no selection. A row holds its icon, name
  (dimmed for hidden or system files, which also say `Hidden` or `System`
  beside the type, so they are not told by colour alone; applications and shortcuts are shown without `.exe`, `.lnk`,
  `.url` and `.appref-ms`, by `displayName` and `HIDDEN_EXTENSIONS` in
  `fileTypes.ts`, while paths, matching and actions keep the real name), the folder with a middle ellipsis (`paths.ts`) and the type
  label (`fileTypes.ts`, one editable table). A mouse move selects a row only
  against a known earlier position of the pointer, forgotten when the pointer
  leaves the window and when the window is shown; otherwise a window that opened
  or grew under a still pointer selected the row beneath it. `Footer` has the
  gear and the key hints (`Keycap`) and nothing else: no warning and no
  note (user decision, issue #21), so nothing in the window says that the
  index is incomplete or still indexing until the Details view (#70).
  `AlertView` is the fatal screen, in place of the results and the footer:
  a body of 216 px with a round badge holding an unplugged plug drawn in
  the error colour, the title "Search
  unavailable", a sentence chosen by the condition's code
  (`service.not_running`: "The Compass service isn't running. Start it with
  compass service start as administrator, then retry.";
  `service.not_responding`: "The Compass service isn't responding. Retry in
  a moment."; `service.refused`: "Compass doesn't trust the connection to
  its service."; any other: "Compass couldn't connect to its service. Retry
  in a moment."), up to two lines and selectable, the service's own message
  as its tooltip, never shown otherwise, and a Retry button with the Enter
  keycap, which gives way under a press (scale 0.96, 150 ms): it stays on
  screen after the click. It is also shown for
  an empty query, once the gate has opened.
- Icons. `icons/` resolves a row's icon from the file name (`index.ts`): exact
  name, then extension (the longest compound first), then, for folders, the
  folder name, then the generic icon, from `material-icon-theme` (5.40.0).
  `scripts/gen-icons.ts` writes the lookup (`icons/manifest.json`, through the
  package's `generateManifest` and a table from extensions to the language ids
  the theme uses for most source files) and copies the SVGs it can return to
  `public/material-icons/`; both are generated and ignored by git, and
  `npm run dev`, `build` and `typecheck` run it first. Rows paint with the
  theme icon at once. For the extensions with icons of their own (`.exe .lnk
  .url .appref-ms .ico .msi .cpl .scr`) and drive roots, `nativeIcons.ts` and
  `visibility.ts` (an `IntersectionObserver` on the list) ask the `icon://`
  scheme for the shell icon only when the row becomes visible, once per URL,
  and keep the theme icon if it fails. A shell icon that arrives after its
  row cross-fades over the theme icon in 150 ms (`RowIcon`, `.icon-swap`);
  one already loaded when the row appears shows at once.
  `scripts/check-icons.ts` checks the lookup and the labels.
- `measure.ts` installs `window.__compass`, with `replay(texts)` (sets each
  text through the page's own change handler and times it to the paint of its
  reply) and `state()` (a snapshot: among others the `view`, `rows` as listed,
  `stale`, `emptyRow`, `notices`, `service` and `fatalCode`). The benchmark
  and the window scripts use it.
- `theme.css` defines the colour tokens (light, dark through
  `prefers-color-scheme`, and the explicit `data-theme` overrides), the fonts
  (Segoe UI Variable) and the sizes as Tailwind theme values. The page
  background is transparent so the backdrop shows through, with a translucent
  tint laid over it.
- Motion (issue #69) is CSS in `theme.css`, with transitions for state that
  can change back and keyframes only for content that appears once. What is
  seen most often moves least: typing, the completion, chips, notices, stale
  rows, the row tint and hovers change at once. The content below the bar
  fades and drops in from it as the window grows (`expand-in`, 150 ms like
  the window, 6 px;
  the rarer fatal screen `alert-in`, 200 ms, 8 px). When the view goes back
  to the bar, `App` keeps drawing the last results or fatal screen (`Below`,
  inert) while they fade out (`collapse-out`, 150 ms) and the window's edge
  sweeps up over them, and drops them after `LEAVE_MS`; a view that comes
  back before that fades in again from where the fade had got to
  (`come-back`) rather than entering anew. The chip popover fades in and
  grows from 0.97 out of its `+N` chip (`popover-in`, 150 ms, the origin
  inline); closed, `SearchBar` keeps it, inert and without its id, while it
  fades out without shrinking (`popover-out`, 100 ms). The selection bar
  travels, the Retry button presses and shell icons cross-fade, as above.
  Under `prefers-reduced-motion` only fades remain: nothing moves or scales,
  and the bar jumps (the press scale stays, as brief feedback).

### 13.3 Between page and Rust

The payload types are `ui/src/types.ts` on the page and `shell.rs` and
`search.rs` in Rust (the replies are serialized to exactly that shape; a test
pins it). Commands report a failure by rejecting with a plain string.

| Name | Direction | Payload and meaning |
| --- | --- | --- |
| `hide` (command) | page to Rust | No payload. Hide the window (and emit `compass://hidden`). |
| `appearance` (command) | page to Rust | Returns `{ theme, backdrop }`: `theme` is `light`, `dark` or null to follow Windows. |
| `search` (command) | page to Rust | `{ text, seq, settled }`: the full text, parsed again by the worker as the page's parse saw it (`settled` absent means false). Returns at once; the answer comes as `compass://results` with the same `seq`. A request overtaken before it started is never answered. |
| `parse` (command) | page to Rust | `{ text, settled }`. Returns the `View` of §13.1 (`query_syntax.rs`): `status` (`search` with its `key`, `nothing`, `no_match`, `invalid` with its `message`), `flags` (UTF-16 `start` and `end`, `chip`, `finished`, `draft`, `problem`), `notes` and `completion`. |
| `probe` (command) | page to Rust | `{ seq }`. Ask whether the service answers, with `Request::Status` and the same 2 s deadline as a search. Returns at once; the answer comes as `compass://service` with the same `seq`. A probe overtaken before it started is never answered; a waiting search runs first. |
| `set_view` (command) | page to Rust | `{ view }`: `bar`, `results` or `alert`. Size the window as the bar alone (56 px), as bar, rows and footer, or as bar and the fatal screen (272 px); the top stays where `show` put it. The window grows or shrinks to it over 150 ms (`resize.rs`). |
| `open`, `reveal`, `copy_path` (commands) | page to Rust | `{ path, query }`: `query` is the text of the search the row came from, or null. Resolve once the action has worked (the window is then hidden, and the values the search used are recorded in the history); reject with a sentence for the error row. |
| `open_settings` (command) | page to Rust | No payload. Open `ui-settings.json` (the footer's gear; the tray has the same item). |
| `compass://shown` (event) | Rust to page | No payload. The window was just shown: focus the input and select the query, search it again. |
| `compass://hidden` (event) | Rust to page | No payload. The window was hidden by any route: stop retrying, drop a deferred Enter. |
| `compass://appearance` (event) | Rust to page | The same `{ theme, backdrop }`, sent at startup. |
| `compass://results` (event) | Rust to page | `{ seq, status, ... }`, flat. `status` is `ok` (with `entries`, `complete`, `warnings`), `empty` (nothing to search for), `invalid`, `not_running`, `not_responding` or `failed` (each with `message`). An entry is `{ path, name, is_dir, attributes, modified }` (Windows attribute bits; Unix seconds or null). A failure also carries the `severity` and `code` of §8.1; the page takes `fatal` for the unreachable service. |
| `compass://service` (event) | Rust to page | The answer to a `probe`: `{ seq, state: "ok" }`, or `{ seq, state: "down", severity: "fatal", code, message }` with `code` one of `service.not_running`, `service.not_responding`, `service.refused`. Any reply of the service, an error reply included, is `ok`. |
| `icon://` (URI scheme) | page to Rust | `http://icon.localhost/icon?path=<full path>&size=<px>&v=<modified>`, answered with a PNG or a status (§13.5). |

The CSP allows images from `self`, `data:`, `icon:` and `http://icon.localhost`,
and `capabilities/default.json` still grants `core:default` only.

### 13.4 The search flow

1. Every change of the input is an `input` event. If the full text changed,
   the state machine emits a `parse` effect, and the `parse` command answers
   it at once (a few milliseconds; up to 100 ms more the first time a folder
   is listed for `:in`). A text of white space only is not parsed: it plans
   nothing. When the parse answers, finished flags become chips, and if its
   key changed the revision is raised and the plan is taken into effect: a
   search emits a `search` effect with the next `seq`; an invalid value
   shows its error row at once, over the rows of the last valid query; an
   empty intersection shows its notes over a "No matches" row; nothing to
   search for collapses the window to the bar (unless the fatal screen is
   up) and forgets the request outstanding, so its reply cannot bring rows
   back. An unchanged key (a draft flag added, white space)
   keeps the rows and sends nothing. There is no debounce.
2. `search.rs` has one worker thread and two slots of one, one for a search
   and one for a probe. The command stores the job in its slot and returns,
   replacing a job of its kind still waiting; the worker takes the search if
   there is one, else the probe, runs it and emits `compass://results` or
   `compass://service`. So at most one request is with the service and one
   search and one probe wait, and the newest wins: with a healthy service an
   old query delays the newest by at most one search, and with a
   misbehaving one by at most the deadline. A request overtaken while
   waiting is never run or answered, and a probe never goes ahead of a
   search.
3. The worker parses the text again (`run`; the parser has validated the
   request as the service would) and sends it with `request_with_timeout` and a total deadline of 2 s, connection
   wait included (see §5.3). The outcome is told apart by the error's type,
   never its text (`compass_service::unreachable`, issue #20): a spent
   deadline (the client's `NoReply` context, or a timed-out I/O error) is
   `not_responding`; a missing pipe is `not_running`; a pipe whose owner the
   client refuses is `failed` with code `service.refused`; the service's own
   error or any other failure is `failed` with `service.error`; a local
   validation failure is `invalid` (`query.invalid`); no query is `empty`.
   Every failure carries the `severity` and `code` of §8.1 (fatal for the
   three unreachable cases, error otherwise) next to its `message`. A reply
   that completes is `ok`, with the service's `complete` flag, warnings and
   conditions (legacy ones from an older service). The worker logs each
   change of whether the service answers (`ServiceLog`), never a query.
   A probe takes the same path with `Request::Status`: an error of an
   unreachable type is `down` with severity `fatal` and the same three
   codes, and any other result, a reply of the service included, is `ok`.
   **Apps (issue #16).** An `ok` reply is merged with the application
   catalog (`merge`, `catalog/`) when the plan keeps apps (`shows_apps`,
   §13.1: not for filters an app cannot pass, nor when the query asks for
   files, a wildcard or a name with an extension such as `notepad.exe` or
   `report.pdf`; `python 3.14` is not one). Without the service nothing
   answers, apps included: the failure stands and the page shows the fatal
   screen (user decision on issue #21, which replaced the earlier one that
   matching apps answer alone).
   - **Scoring:** every row and every app is scored with `compass_core::Scorer`,
     the ranking of the index from a path's text. An app scores as its
     Start Menu shortcut would
     (`C:\ProgramData\Microsoft\Windows\Start Menu\Programs\<name>.lnk`) by
     its name or any of its keys. When neither matches, each word of a
     longer name is tried alone, so a typo in one word finds the app
     (`chorme` for "Google Chrome"). Such a word can match only by a typo:
     a word containing the query would make the name contain it. It also
     scores at least as well as any of its duplicates among the rows: `wt`
     (an alias) gives Terminal.
   - **Order:** a row that verifiably is an app shown is dropped, and the app
     takes its place. The rows keep the service's order; an app comes before
     a row with the same score. The list is cut to `limit`.
   - **App rows:** an app row has `app: true`, the path
     `shell:AppsFolder\<launch name>` and the display name. Its icon comes
     from that shell item, and Enter starts it through the Shell's app list
     (`actions::is_app` routes it).
     "Open folder" and "Copy path" act on a desktop app's program; for a
     packaged app, "Open folder" says it has no folder to show and "Copy
     path" copies the `shell:AppsFolder` path. A "Show alternatives" action
     for the rows an app replaced was dropped (user decision, 2026-11-15).

   Typing cost nothing measurable: keystroke-to-paint stays at the next frame
   (p50 13 ms, p95 14.5 ms on the fixture).
4. The page uses a reply only if its `seq` is the one awaited. An `ok` reply
   becomes the rows shown (and "No matches" when empty) and marks the
   service `ok`. Any other status leaves the rows as they are, as stale rows
   when the failure is not fatal, records the failure for the revision, and
   clears the selection and a deferred Enter. A fatal failure (by severity,
   or by status for a reply without one) marks the service `down`, and with
   the gate open the window shows the fatal screen; any other failure is an
   error row above the stale rows, and a `failed` reply also marks the
   service `ok`, since it answered.
5. **Retry.** `wantsRetry` is true when the window is visible, the text
   plans a search, nothing is outstanding, and the current revision either
   failed (any failure but an invalid value) or its rows are incomplete. The
   store then arms a timer for `retryDelay`, started from the reply and
   not on a fixed beat, so a request that took its whole deadline is not
   overtaken by the next one. The retry sends the same query under a new
   `seq`, keeping the revision, so it is a refresh: the selection follows its
   entry by path. It stops when a complete reply arrives or the window is
   hidden. When the service is `down` and the text plans no search
   (`wantsProbe`), the same timer, at one second, sends a probe instead, so
   that the fatal screen leaves once the service answers, whatever is typed.
   **Backoff (issue #5).** The delay is one second while the answer is
   expected to change: the reply is `indexing` (a scan, the cache load or the
   replay) or the service could not be reached. An
   incomplete reply that is not indexing has a lasting gap, such as a folder
   the host may not read; each refresh that answers exactly as the one before
   (same rows in the same order, same warnings) doubles the delay, 1, 2, 4,
   8, 16 and then 30 s (`RETRY_MAX_MS`). Any change, a query change and
   showing the window start over from one second (the rerun on show is that
   first fast refresh). Without the backoff a window left open on a query
   made the service run a full search every second.
6. **Rerun on show.** `compass://shown` raises the session, closes the gate
   and starts it (`ALERT_DELAY_MS`), and, if the query is not empty, sends
   it again (a refresh, with the same selection rules), so a reopened window
   does not show rows from before the files changed; with nothing to search
   it sends a probe instead. `show` sizes the window for its previous view
   first, so a kept query does not appear clipped; a window that was on the
   fatal screen goes back to the bar (or the results) at once and shows the
   screen again after the gate if the service is still down, so a service
   that answers never flashes it.

The window does not report that the index is incomplete or still being built:
the footer no longer shows the reply's warnings (an incomplete reply can also
mean a lasting access, watcher or persistence problem, not only a scan under
way), and the conditions the reply carries (§8.1) are not shown until the
Details view (issue #70).

### 13.5 Shell icons

Icons must never delay results and one bad file must not break the others, so
`shell_icon.rs` is built around isolation (the policy is generic over the
extraction, and its tests drive it with a fake one, without the Shell):

- The handler is the *asynchronous* URI-scheme handler. A synchronous one runs
  on the UI thread on Windows, where a slow shell extension would freeze
  typing. `handle` never blocks: a cached icon, or a remembered failure, is
  answered at once; anything else is queued and answered later.
- The queue holds 64 requests, deduplicated by icon (a second request for one
  already queued or running waits for the same result), the newest first (the
  rows on screen matter more than rows asked for earlier and probably scrolled
  away); when full, the oldest is dropped with a 503.
- One worker thread extracts at a time, in a single-threaded COM apartment,
  pumping messages while it waits as the Shell expects. It calls
  `IShellItemImageFactory::GetImage` with `SIIGBF_ICONONLY`, at the size
  asked (the page asks for 20 px times the pixel ratio, at least 2), so no
  thumbnail is made and no file content is read. The result is a PNG.
- A supervisor thread hands the worker one job at a time and waits at most
  1.5 s. Past that, the request gets a 504, the icon is remembered as failed,
  the worker is abandoned (if it ever returns, it finds itself abandoned,
  drops its result and exits) and a fresh worker takes the next job. At most 4
  abandoned workers may still be alive; at that cap every request not answered
  from a cache is refused with a 503 until one returns.
- Results are cached in an LRU of 512 icons. Applications, shortcuts, icon
  files and drive roots have icons of their own and are keyed by path and
  modification time (`v`); other files look like every other file of their
  type and are keyed by extension, so one `.txt` icon serves every `.txt`.
  Failures go to a negative cache of 1024 and are answered 404 at once.

### 13.6 Known limits

- Searches have no server-side cancellation: an old query that the service is
  still running delays the newest by up to one search (about 20 ms at the
  median on the VM's 510k entries, 47 ms through the pipe on the 1.17M-entry
  index below; at most the 2 s deadline when the service misbehaves).
- A one- or two-character query, or a wildcard, is slow because of the search
  itself, so the 100 ms p95 target holds from 3 characters on (#3; measured in
  the window on a 1.17M-entry index: p50 62 ms and p95 125 ms over all
  keystrokes, 63 to 64 ms p95 from 3 characters on, 212 ms p95 for one or two;
  [BENCHMARKS.md](BENCHMARKS.md#launcher-window-keystroke-to-paint-and-memory-2026-11-15)).
  The window adds about 15 ms to the pipe's own time.
- Memory is dominated by WebView2: about 115 MB private for the whole
  process tree shown and 112 MB hidden for 30 s (53 to 59 MB working set
  hidden), of which the launcher process is about 10 MB (issue #4,
  [BENCHMARKS.md](BENCHMARKS.md)).
- The list is plain DOM, so `limit` is at most 200.
- Settings are read once at start. The settings file is the only settings
  interface: the gear opens it.
- Autostart is registered only for an installed copy, under `%ProgramFiles%`
  (`compass service install`) or `%LOCALAPPDATA%\Programs`, and only once the
  user has started the launcher there.
- Not checked by hand: Ctrl+Shift+C in the real window (the clipboard round
  trip is an ignored Rust test), "Open with" for a file with no program, a
  cancelled elevation prompt, revealing a folder or a drive root, a shell
  extension that really hangs (the time limit and the abandoned workers are
  tested with a fake extractor), the tray menu, a hotkey held by another
  program, real typing and the real hotkey (the window scripts drive the page
  instead), several monitors or scaling other than 200 %, the light theme,
  and the keystroke-to-paint numbers on the VM's index (#32, #45).
- The ghost completion shows only while the input's text fits in the bar:
  the copy under the input does not follow its sideways scroll, so past that
  width the completion falls outside and is clipped.
- Only `:type`, `:kind` and `:in` have completion and history; `:modified`
  and the other value flags suggest nothing.
