# `compass-core`: records, search and storage

`crates/compass-core/src/lib.rs` only declares the modules and re-exports the
public items. The data model (`Entry`, `SearchRequest`, `Response`, `Found`, `attribute`)
is in `model.rs`, who may open a folder on Linux in `access.rs`, query validation and the path filter in `query.rs`, path
identity and case folding in `path.rs`, names that are not Unicode in `native.rs`, the size, date and attribute filters in
`filter.rs`, and the SQLite store in `store.rs` (the types and the small
operations) with `store/load.rs` (reading entries into the index),
`store/save.rs` (whole and per-batch saves), `store/sync.rs` (the differential
save: entries, names, volumes and notes), `store/volume.rs` (export and import
of a volume) and `store/rows.rs` (the statements the others share). The
index is in `index.rs` (the tree, its maintenance and compaction),
`index/search.rs` (the search and its candidate selection), `index/sight.rs` (what one account may see),
`index/crew.rs` (the helper threads a long search may take),
`index/lists.rs` (the posting list of each key) and `index/files.rs` (the files
known by ID), the compiled query in `matcher.rs`, the posting lists'
encoding in `postings.rs` and the ranked search (opt-in in the
request, `SearchRequest::rank`) in `rank.rs`. What people type for a filter in
either client is resolved in `input.rs` ([filters](#filters)) before a request
exists.

## The data model

**`Entry`** is one file or directory:

| Field | Meaning |
| --- | --- |
| `path`, `name` | Full path and final component, as Unicode `String`s, which stand for any name a system allows ([names that are not Unicode](#names-that-are-not-unicode-nativers)). |
| `size` | `Option<u64>`; `None` for directories and whenever it is unknown. |
| `created`, `modified` | `Option<i64>` Unix seconds; `None` when unknown. |
| `is_dir` | Directory or not. |
| `attributes` | Windows attribute bits (`attribute::HIDDEN`, `READONLY`, `SYSTEM`, `DIRECTORY`, `ARCHIVE`, `REPARSE_POINT`). |
| `access` | Who may open the folder ([below](#what-an-account-may-see)); `Unknown` for a file, on Windows and when it was not read. Never sent nor stored. |
| `inode`, `linked` | On Linux a file's inode, 0 when unknown, and whether it had more names than this one as it was read ([below](#the-other-names-of-a-file-on-linux)). Never sent nor stored, and an entry given back by the index is never `linked`. |

*Unknown is not zero.* A filter such as `--size '>0'` never matches an entry
whose size is `None`. This matters during an NTFS scan, where names are known
before metadata (see [§4.2](../ARCHITECTURE.md#42-full-scans)).

**`SearchRequest`** mirrors the CLI flags: an optional filename `query`, plus
`path`, `under`, `exact`, `case_sensitive`, `fuzzy`, `max_edits`,
`extensions`, `size`, `created`, `modified`, `kind`, `attributes`, `limit` and
`rank`. (`rank` was added later; the struct is `#[serde(default)]`, so older
clients and services interoperate, and an older service ignores it.)
Filters are carried as *strings* (`">10MiB"`, `">=2026-01-01"`) and parsed by
the index, so the CLI and service always agree on their meaning.

`also` is a list of paths the client wants reported too, when the request
admits them (empty by default and left out of the JSON when empty, so a
request without it is what an older peer sends). The launcher lifts the items
the user opened in its own merge of the service's results with its
application catalog, never inside the service's score; for the merged top
`limit` to be exact, each lifted item must be a candidate, also one outside
the service's top `limit`. So it names its remembered paths here and reads
nothing from disk for them: a stalled drive cannot block a search, and a path
the index no longer covers is never shown. At most 1,000 (`MAX_ALSO` in
`query.rs`); more is the usual invalid-query error of `validate_query`. The
CLI never sets it.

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
severity and a stable code ([§5.1](../ARCHITECTURE.md#51-conditions); `#[serde(default)]`, absent from older
replies). `warnings` stays, holding the conditions' messages, for clients that
predate conditions; `Response::conditions()` returns the conditions, or one
legacy warning (code `legacy`) per message when a reply has only `warnings`
(`conditions_or_legacy`). `also` holds the entries among the request's `also`
that it admits, in the order given, besides `entries`, whose meaning and
`limit` are unchanged (`#[serde(default)]`, left out when empty, so an older
client never sees it). Unknown paths and repeats (by slot) are skipped, and
nothing ranks or limits it. `SearchIndex::find` returns the two lists as a
`Found { entries, also }`, which `State::query` turns into the `Response`.

**`condition.rs`** defines the vocabulary of [§5.1](../ARCHITECTURE.md#51-conditions): `Severity` (info, warning,
error, fatal, ordered; a severity a newer peer invents deserializes as
warning, so its frame is not refused), `Condition` (`severity`, `code`,
`message`, an optional `path`, and a `count`, 1 by default, for a condition
that stands for several occurrences), and the `code` module, whose constants
are the codes (`code::ALL` lists them, and a test checks that each is in the
table of [§5.1](../ARCHITECTURE.md#51-conditions)).

## Path identity

Two spellings of the same path must map to the same record. Which spellings
are the same depends on the file system, so it is a value, `PathRule`:

| | `Folded` (Windows) | `Exact` (every other system) |
| --- | --- | --- |
| Separators | `/` and `\`, equal | `/` only; `\` is a character of a name |
| Case | folded | kept: `README.txt` and `Readme.txt` are two files |
| Trailing separators | dropped | dropped |

`PathRule::key` produces the key of a path. Folding is Unicode lowercase, one
character at a time, with final sigma `ς` treated as `σ`, so that a single
component can be folded on its own: under `Folded`, `C:\Work\` and `c:/work`
are one record. The index applies the same rule component by component.

`PathRule::NATIVE` is the rule of the system Compass is built for, and the
only one in use there: a new index, a new store and the free function
`path_identity_key`, which is all the other crates call, have it. An index and
a store carry their rule as a field so that the tests of either rule run on
both systems (`SearchIndex::with_rule`, and `Store::with_rule` in tests);
nothing chooses it while running and the store does not save it, since a
database never moves between systems. Saving an index in a store of the other
rule is refused.

The rule decides which paths are the same, never what a search matches: names
are found in any case under both ([search](#search)), and `--case-sensitive`
changes matching, not identity.

The key is also what makes subtree operations cheap in the store.
`descendant_key_range(key)` returns the half-open range `[key + "/", key +
"0")`. Since `0` is the code point right after `/`, every descendant key
(`c:/work/a`, `c:/work/b/c`) sorts inside the range and nothing else does. Note
that a sibling like `c:/work-old` sorts *between* `c:/work` and `c:/work/`,
which is why the root itself is looked up separately. SQLite deletes a subtree
as a primary-key range this way; the in-memory index uses its tree instead.

> `Folded` is not exact for a Windows folder made case-sensitive (`fsutil file
> setCaseSensitiveInfo`): two of its names that differ only in case are one
> record.

## Names that are not Unicode (`native.rs`)

Linux takes any bytes for a name, and NTFS any 16-bit units. Everything in Compass is
`String`s, so such a name gets a text of its own (issue #223), which leads back to it.

A **mark** is one of the 2,048 private-use characters U+10F000 to U+10F7FF. U+10F000 + *v*
stands for the byte *v* on Linux (80 to FF), and for the unit D800 + *v* on Windows (*v* from 0
to 7FF). From a name to its text:

1. a character that is not a mark stays;
2. a byte or a unit that is not valid Unicode becomes its mark;
3. a character that is itself a mark becomes the marks of its four bytes or two units.

From a text to the name, each mark becomes its byte or unit again.

**Why it is exact.** The four bytes of a mark are all 80 or above, and its two units are
surrogates, so rule 3 always has marks to use. Every piece thus leads back to what it came
from, piece by piece, so two names never share a text. Separators are ASCII, so the text of a
path is the texts of its components. Marks written by hand can also stand for a valid
character: such a text is never produced, and matches nothing.

**What it does to the rest.** A mark is an ordinary character: it has no case, is not
alphanumeric (a word can start after it), fits a trigram, and counts as one character for a
typo, so `café` finds `caf\xE9.txt`. The extension is found at its dot as always. Text without
marks, which is nearly every name, is borrowed and not copied.

| Function | |
| --- | --- |
| `text`, `text_path`, `text_of_units` | What the system gave, as text. |
| `path`, `units` | Text, as the system takes it. |
| `typed` | What a person or a script gave: valid text stays as it is, since it may have been copied from Compass's own output. |
| `shown` | For people: each mark as U+FFFD. |

**Where it is applied.** Inside Compass every indexed path and name, `String` or `Path`, is
text. What the system gives becomes text at the call that gives it; what the system takes is
made native in the call that takes it, by `path`, `units` or
[`verbatim`](compass-windows.md#paths-read-as-they-are-spelled), and the result is not kept:
made native twice, a name that really holds a mark would become another. Compass's own files (data folder,
logs, socket) are not index paths and stay native. The other way round, native paths with text
only in the index, would need a conversion wherever a path meets the index, and one forgotten
would compile and miss in silence. Here a native path that gets in fails the `debug_assert!` of
`scope::identity`, of the walker or of `is_excluded` in any test that brings one.

## `SearchIndex` (`index.rs`, `postings.rs`)

The index stores records the way a file system stores names: as a tree of
path components, so each directory name is stored once however many entries
it holds, and full paths are rebuilt only for the records a search returns.
This is the design Everything uses. It replaced an earlier layout that kept
every full path twice (once as text, once as a folded `BTreeMap` key), every
name twice more, and uncompressed postings: about 850 bytes per entry, against
about 136 now, with each volume's namespace included.

The same tree also serves as the namespace of each NTFS volume, so that the
service does not keep a second copy of every file name to follow the change
journal (see "Files known by ID" below).

| Field | Purpose |
| --- | --- |
| `nodes: Vec<Node>` | One per path component: parent node, name (offset and length in `names`), the record slot ending there (if any), live child count, the next node of the same file (`next_name`), flags (separator before it, trailing separator, directory, pruned, unplaced) and the ID of the file the component names (0 for none). 32 bytes (a compile-time assertion pins it; it was 24 before file IDs). A parent does not always have a lower number than its children: a moved directory keeps its number. |
| `volumes: Vec<Volume>` | One per volume registered with `add_volume`: its root node and root text, and a table (`HashTable<u32>`) from file ID to one node of that file. Empty unless a service registers a volume. |
| `names: String` | Every component name, end to end. |
| `slots: Vec<Slot>` | One per record: its node and attributes, and its size, created and modified in a 32-bit `Cell` each. 20 bytes (a compile-time assertion pins it; it was 32 with 64-bit values). A cell holds a value from 0 to `u32::MAX - 2` (a size in bytes, or a time in Unix seconds from 1970 to February 2106); `u32::MAX` is unknown and `u32::MAX - 1` is "wide", read from `wide`. Readers go through `Cell::get` (`SearchIndex::decode`), never the raw number, so none mistakes a reserved value for a size or a time. A slot's position (a `u32`) is the record's ID and gives insertion order. |
| `wide` | The few records with a value that does not fit a cell (a size of `u32::MAX - 1` bytes or more, that is from 2 bytes below 4 GiB; a time before 1970 or past the last inline second of 2106), keyed by slot: the record's three values in full (24 bytes), of which only the wide cells' are read. On a 1.35-million-record development machine, 14 entries, all for sizes. An entry exists exactly for a live slot with a wide cell, so a record without one is read with no lookup. Two reserved values rather than a node flag (as `odd_names` uses) keep the decoding within the slot. A cell that says wide with no entry reads as unknown; a debug assertion catches it in debug builds. |
| `signatures: Vec<u32>` | One per slot: the length of the name's folded stem (6 bits) and which of 26 character classes occur in it. A fuzzy search rejects most records on these four bytes without reading their names (see Search below). |
| `odd_names` | The few record names that differ from their last path component, such as a scan root `C:\` (named `C:\` by the walker). A node flag marks those records, so every other name is read without a map lookup. |
| `limited` | The folders that not everybody may open, or of which that is not known, by slot, with their `Access`. Only under the rule `Exact`. An ordered map: a view visits them all, and in the order of the slots that took 1.7 ms for 77,000 of them, against 2.4 ms in a hash map's. |
| `children: HashTable<u32>` | Finds a node from its parent and folded name, so a path resolves with one hash lookup per component (hashbrown's `HashTable`, a 4-byte bucket per node). |
| `trigrams: PostingLists` | The posting list of each key (below). The keys: every distinct 3-character window of each folded name, packed into a `u64` (21 bits per character), mapped to the slots containing it; and, under keys with bit 63 set (`query::name_keys`), the first and the last character of each folded name and whether its extension is an application's (`.exe`, `.lnk`, `.appref-ms`, the name alone, directories included). |
| `parent_cache` | The parent text and node of the last insertion. Scans insert directory by directory, so most insertions resolve only their last component. |

`Postings` stores increasing slot IDs in blocks of 64, as a patched frame of
reference (the layout the literature calls OptPFD). Each ID is kept as its
gap from the one before, less one, so a run of consecutive IDs is all zeros.
A full block is a width byte, an exception count, the low bits of its 64 gaps
packed at that width, and, for each gap wider than that, its position and its
high bits as a variable-length integer. The width is the one that makes the
block shortest, found exactly from a histogram of the gaps' bit lengths; a
block whose 64 stored gaps are zero takes its two header bytes. Until a
list's last block
holds 64 IDs, its gaps stay variable-length integers: an append writes one,
and the append that fills the block packs it, so a list is readable after
every append. Each block after the first has a skip point (its byte offset
and the preceding ID) so an intersection can seek through a long list instead
of decoding it. A cursor decodes one block at a time into a buffer of IDs; a
seek whose target lies in the decoded block skips the skip points, a block of
width 0 without exceptions is counted out without unpacking, and reading a
whole list
(the shortest one of an intersection, the fuzzy overlap counts) goes through
`Iterator::fold`, a block at a time. On the dev set this is 0.9 bytes per ID,
skip points included, against 1.3 as variable-length gaps
([measurements](../BENCHMARKS.md#posting-lists-in-patched-blocks-2026-12-18)).
User decisions (2026-12-18): blocks of 128 were to be kept only if search
latency held; they save 5% more of the postings, but a long fuzzy query
measured 4 to 6% slower than with variable-length gaps, against 0 to 3% for
blocks of 64, so blocks are 64. No block falls back to variable-length gaps,
which would have saved 0.2 to 0.3% of the index for a second block format.
IDs are only appended, in increasing order (removed slots stay
listed until compaction renumbers every list, and readers skip them), and a
cursor's `seek` targets must not decrease between calls. The intersection stops
consulting lists once at most `enough` candidates are left, so its result is
then a superset, which callers that verify each candidate save work on.

`PostingLists` (`index/lists.rs`) finds the list of a key: a vector of keys
and lists, 64 bytes each, in the order the keys first appeared, and a
`HashTable<u32>` from a key to its position there, 5 bytes a bucket, as
`children` does for the nodes. A hash map holding the lists themselves had room
for a 64-byte entry in every bucket, and just past a doubling more than half of
the buckets are empty. The vector grows by an eighth (at least 1,024 entries),
like the others, which may copy it, instead of doubling at the first new key
after a trim. It is not sorted: every key of every name is looked up when an
index is built, not only a few per query, so a binary search made the build
half as long again, and inserting new keys in order held up a batch of unusual
names for hundreds of milliseconds ([measurements](../BENCHMARKS.md#posting-lists-found-by-position-2026-12-23)).

A directory that is only an ancestor of records (not a record itself) is a
node without a slot. Such a node takes the spelling of the latest path naming
it; a record's own name takes the spelling of its latest upsert. Returned paths
use the separators of the first insertion. A path's trailing separator (`/`,
`C:\`) is recorded in flags and trimmed before resolving, so the record's path
is rebuilt as given; `/` itself becomes the empty top-level component, the
parent of every absolute Unix path. A component longer than 65,535 bytes
(`MAX_NAME`; no file system has names near it) is cut at a character boundary,
and its record is searched by the name as cut.

**Updates.** `apply_changes(upserts, removed_paths)` first removes each path
and its descendants, then inserts upserts. Removing a node without children
frees its slot and prunes it, and then each ancestor left with neither a slot,
nor children, nor a file ID (see the pruning rule below). Removing nodes with
children (directories) is batched: one pass over the nodes works out, for
each, whether it lies at or below a removed directory (a node's answer is its
parent's, so each parent chain is walked once; the pass cannot rely on parents
being numbered before their children). A scan that applies only what differs
([indexing](compass-service/indexing.md)) reads the index with `record(path)`
and `records_under(paths)` (each record once, in index order, however the
paths nest) and removes with `remove_records(paths)`: the records alone, so
what is below a removed directory's record stays.
Upserting an existing record whose folded name is unchanged
(a metadata refresh, the common journal case) overwrites its slot in place;
otherwise the old slot is freed and a new one appended. The overwrite adds or
drops the slot's `wide` entry as the new values require (once all three fit
a cell or are unknown, none is left behind); a record moved to a new slot
under its new name (below) takes its entry along; freeing a slot drops it,
and compaction renumbers the entries with the slots. A slot's signature and
keys are taken from the name it stores (`append_slot`), so a live slot is
always listed under exactly the keys of its name: nothing changes the folded
name of a live slot's record except through a new slot. That includes a move
of the namespace (`set_name`, `place_file`; see below), which can rename a
node holding a record. Freed slots stay listed in the postings and are skipped
at query time. When the garbage (freed slots
plus pruned nodes) is at least 256 and at least the number of live records,
or when the name text that renames left behind (`name_garbage`) is at least
1 MiB (`MIN_NAME_GARBAGE`) and half of all name text, `maybe_compact`
renumbers the live nodes and slots in place and rebuilds the child lookup,
without copying records out as `Entry` values. Every live node is numbered
before any is rewritten, because a node can precede its parent. The file-ID
tables are rewritten to the new numbers without rehashing, since a file's hash
does not depend on its node. The live slots keep their order, so each posting
list is renumbered rather than rebuilt from the names: it is decoded, its freed
slots dropped, the rest mapped through the table of old to new slot numbers and
encoded again, still increasing (`Postings::renumber`, which packs each block
as soon as it holds 64 IDs and reserves the old list's encoded length; the
blocks are cut anew, so a list that loses IDs can come out longer, when a
packed block becomes an unpacked last block); a list left empty is removed.
The lists keep their keys, so no name is folded and no key is looked up per
record (when a list was removed, those after it have moved, and the table of
positions is filled again; the final trim may still resize it, and the child
lookup is rebuilt from the names as before). This is what makes the
invariant above necessary, and the signatures are copied the same way. One
list is rewritten at a time, and the old one is dropped before the next, so
old and new lists never coexist in full; each keeps the old list's encoded
length as its capacity until the compaction ends by trimming the index. The
lists are renumbered first, so that the table of
old to new slot numbers (4 bytes per old slot) is gone before the old and new
vectors coexist; built later, it raised the peak of a compaction by its own
size ([measurements](../BENCHMARKS.md#postings-renumbered-in-compaction-2026-12-17)).

A scan ends by trimming the index to size (`shrink_to_fit`). A vector that is
full then grows by an eighth rather than doubling, so the first insertion
after a scan does not reserve as much spare memory as the records themselves
(about 40 MiB of private bytes for half a million entries). `reserve` makes
room ahead of a bulk load of known size, with a margin for directories that are
only ancestors, which need nodes and names too. `memory_report` breaks the heap
down by part from capacities and hash-table buckets; it leaves out allocator
overhead, so it is for analysis, not a process total. `census` (`index/census.rs`)
goes further, for the ignored measurement tests only (it hashes every name, so
nothing in the service calls it): for each part, what live entries use, what
the vectors and lists hold including freed slots, pruned nodes and
unreferenced name text, and what is allocated; how often names repeat, both in
the arena (one per live node, a namespace-only node included) and among the
searchable names (one per live slot, odd names included), exactly and folded;
how many postings point at freed slots; the postings' list lengths and
layout (header, packed, exception, last-block and skip bytes, and blocks by
width); and two counts for the redesigns of issue #178: the size of a hash
table of the arena's distinct spellings, and the postings that one ID per
distinct folded name would need. `memory_report` and `census` estimate a hash
table's buckets from its capacity, which hashbrown lowers when removals leave
tombstones while the buckets stay allocated: after removals they undercount,
so they are not fit to tune churn by.

`count_under(roots)` counts the files and folders under each of some paths in
one pass, for the status's volumes (issue #41): an entry counts for the
innermost path that holds it, and hidden entries count. It walks each node's
parents only up to a node already placed, as a removal does (`inherited`,
which both share), so it costs the same for one path or many: about 7 ms for
1.8 million records ([measurements](../BENCHMARKS.md#counting-the-index-by-drive-for-a-status-2026-12-22)).

`active_entries` builds each record (`Entry`) on demand; `Store::save_entries`
accepts that iterator directly, `Store::save_index` compares the stored rows
with the index in place, and `Store::load_index` streams rows into an index,
so neither saving nor loading needs a second copy of every record.

### Files known by ID

On a volume registered with `add_volume(root, root_file)` (registering a root
again returns the same volume; roots are told apart as paths are), a node can
carry the ID of the file its component names (an NTFS file reference number),
and the volume's table finds that node again from the ID. `NO_FILE` (0) means
none: NTFS IDs carry a sequence number that starts at one, and a Unix inode is
never zero. A volume registered with a root that has no ID takes "no file" to
mean its root. The tree of components thus doubles as the volume's namespace: a
change journal that reports changes by file ID and parent ID is followed in the
nodes that searches rebuild paths from, instead of in a second copy of every
name. Journal replay runs on these operations, so changing one changes replay.
The operations are methods of `SearchIndex`, all in `index/files.rs`:

- `add_name` notes one more name of a file (a hard link, or the first name);
  it returns false when the file was already known under exactly that name.
  `set_name` gives a file exactly one name, which is what a directory (which
  cannot have hard links) is renamed or moved by: the node itself moves, and
  everything below it, records included, follows at once, and a node already
  at the new place is merged into (children merged in turn, the record and file
  ID of the moved node kept where the other has none). If the move changes the
  folded name of the moved node's own record (an odd name does not change),
  the record takes a new slot keyed by the new name (`respell`), as an upsert
  under another name would, so it is found by its new name at once and moves
  to the end of the insertion order, the last tie-break of ranked results. A
  move that keeps the folded name keeps the slot. Replay then clears and
  indexes the moved directory's records again in the same batch, through the
  usual flow, so the searches give the same results; the slot freed by the
  move is one more unit of garbage. `remove_name` and
  `remove_file` forget one name or all of them; `names_of` (first known name
  first; a name whose directory is known only by path is left out),
  `has_name`, `name_count`, `knows_file` (a name, not merely being another
  file's parent) and `file_count` ask;
- a file with hard links has one node per name, linked in a ring through
  `next_name`; the volume's table holds one of them;
- `file_path` rebuilds a file's path from its first name. When there is none
  it says why (`NoPath`): an ancestor is known only by its ID
  (`Unknown(id)`), or the chain is broken or deeper than 1,024;
- a directory can be named as a parent before anything else is known about
  it. It is then a node without a name or a parent (the `UNPLACED` flag), not
  in the `children` table, under which its children are placed, until its own
  name arrives (`add_name`, `set_name`) or `place_file` gives its path as the
  file system reports it (for a file `file_path` reports as `Unknown`);
- `insert_identified` inserts a record and notes its path as a name of a file
  in one step, which is how the metadata walk of a full scan builds the
  namespace; it returns true when that made the path one more name of a file
  already known under another (a hard link), and if the file was known only by
  its ID, what was placed under it is merged into the record's node.
  `add_names` notes many names in any order, placing each directory before
  what it holds so that nothing is moved afterwards, which is how a saved
  volume is restored; a parent that is itself waiting closes a cycle the rows
  cannot resolve, and stays unknown. `for_each_name` hands every name over (the
  file's ID, its directory's, the name; the root
  has none) in file-ID order taken as a signed integer, a file's names one
  after another, which is the order `Store::save_index` wants;
- `clear_records_under` removes the records at and below some files while
  keeping the files themselves known, for directories that moved: their
  records moved with them and are indexed again from the disk;
- `forget_volume` forgets every file a volume knows by ID, for a volume
  that went away: the nodes that only named files go, with the ancestors
  nothing else needs; nodes holding records stay (without their IDs) until the
  records are removed (`delete_subtree` of the root), and the volume stays
  registered, knowing nothing, so registering its root again finds it.
  `volume_at` finds a registered volume by its root without registering one,
  for a volume that left after its journal was dropped.

**The pruning rule.** A node that names a file stays for as long as the file
is known, whether or not a record is indexed at its path (`is_spare`,
`prune`, `remove_under`). Removing a path's records therefore no longer
removes such nodes, and files outside the indexed scope cost one node each
and nothing else. A node known only by its ID is kept just for the children
placed under it.

**Displacement.** Names are identified as paths are
([path identity](#path-identity)), on Windows without regard to case. If two
files of one directory have names that differ only in case there, the one
noted last has the name, and the other is reported by `take_displaced`, so
that the tree saves that file's names again.

**Records need a path.** When a directory is moved under a parent known only
by ID, the records below it cannot be reached by any path, so they are dropped
at once (`move_node`, `has_path`). A move that would put a directory below
itself is treated the same way: the directory becomes known only by its ID
again (`unplace`), and where it is has to be asked of the file system.

### The other names of a file on Linux

The system tells of a change to a file under the name it was made through. Its other hard links are outdated then, and
only Linux needs help with that (issue #227, [the decision](decisions.md#hard-links-and-renamed-folders-on-linux)): there no volume knows its files by ID. `Node.file`, which holds
that ID where one does, holds the inode instead, at no cost in memory. `keeps_inodes` is the condition for all of it, setting, clearing and giving back:
the rule `Exact` and no volume. So no ID of an NTFS file gets into a copy of an index, where it would pass for one that the volume's table knows.

**`outdated_names(read)`** takes what was just read and gives the paths of the other names whose size, time or write protection differs from it. The inodes
of the entries that are `linked` are looked for in one pass over the nodes, some milliseconds for a million. Without such an entry there is no pass, so an ordinary file costs nothing.
Two things follow from the inode being only a hint. One that was given to another file since, or that is in another file system, costs a needless read, and
[whoever asks](compass-service/indexing.md) reads each path again and never copies a value. And there is no table of files with several names: a file scanned under its only name can get a second one later.

### What an account may see

On Linux an account that is neither root nor in the group `compass` is shown a name only if it
could list the folder the name is in (issue #226,
[the decision](decisions.md#who-sees-what-on-linux)). That needs read and search permission on that
folder, and search permission on each one above it.

- **`Access`** (`access.rs`) is what the kernel asks of a folder: owner, group, mode and
  the POSIX ACL, whose bytes it parses. `Everyone` stands for a folder open to all three classes with no ACL,
  which is nearly every folder. `Access::reach(account)` follows the kernel's order:
  the owner, a named user, the groups, the others. The first class that matches decides, so 0705
  shuts out the group. The mask limits named users and groups, and when the mode's group bits, which
  are the mask, are all zero, the kernel does not look at the ACL at all. A test compares it with what the kernel answers
  (`as_root_reach_is_what_the_kernel_answers`).
- **What is not known is hidden**: a folder that was not read (`Unknown`), one with an ACL that
  cannot be parsed or has more than 64 entries, and a path component without a record.
- **`SearchIndex::sight(account, ways)`** makes a view of the index for one request: a byte per node, filled
  in one pass over `limited`. A `Way` tells of each root whether every folder above it can be passed, and the last one listed; the caller
  reads that, since those folders may be in no index.
- **`find_for(request, sight)`** is `find` for that account. `verify` asks `shows` last, once the name
  matched, so limits, ranking, `also` and the early stops only ever count what may be shown. `shows` climbs from the
  entry's folder to the innermost root and stops there: what an outer unit read of the folders above can be older than the way.
  A root's own row is decided by its way alone. A record that is no folder is not passed: below a root that is
  a link nothing is shown, since what leads to its target was not asked.
- **`count_under`** takes a sight too, and **`shows_path`** answers for a path that a condition names, also when it is in no
  index any more (its folder then decides).

A search without a sight costs what it did. A sight costs about 2 ms with 77,000 such folders, and a long search
with it up to 40 % more, less when much is hidden
([measured](../BENCHMARKS.md#what-an-account-may-see-on-linux-2026-12-26)).

### How long a search may take

Any account of the computer can send a request, and the index is held while it is answered, so the scanner waits, and behind it
every other search. Two rules bound that:

- **A search fails after 10 s** (`GIVE_UP` in `crew.rs`), with no part of its results. The end is fixed as `find_at` starts, and asked for each
  path of `also` and, in `Pass::visit`, before every 64th name. Once it has passed, `visit` does nothing and the walk runs out in a millisecond. A name is skipped
  only then, so a walk that is complete is never called late.
- **The text of `query`, `path`, `under`, `extensions` and `attributes` is at most 8 KiB** together (`MAX_TEXT` in `query.rs`), an element of a list counting
  one byte more than its text. It bounds what is done before the walk, and what one name costs.

No limit on the text alone is low enough: a pattern of 4 KiB with many alternatives, such as `{*a????????z,*?????????z,…}`, takes about
0.25 ms per name, since the states of the regular expression differ from name to name, and one of 255 bytes still 12 µs. The longest request found takes 15 s in
all, with paths of 4,000 characters. What is done before the walk is not timed: 2,700 extensions of two letters, each on
many files, take 6.6 s among a million names, and that grows with the names.

### Search

**Staged subtrees.** `hide(path)` keeps the subtree at `path`, and whatever is
added under it later, out of `search` until `reveal(path)` (`hidden` lists the
paths as identity keys). What is staged there, such as a volume read back
before it is verified, is indexed and changed as any other record, and every
other operation sees it; only `search` (and `find`, below) skips it. It does
so by node, so a candidate under one is never a result and the ranking of the
rest stays exact.

**Search** (`SearchIndex::find`, which is `find_at` with the current time;
tests pass their own) runs in four phases. `search` is `find(..).entries`.
Both lists of a `Found` come from the one setup of phase 1, so the paths of
`also` are checked with exactly the search's filters, folding, kind,
extensions, `--path`, size, dates, attributes, name matcher (typos included)
and staged subtrees. `admit` looks each path up with `slot_of` (folded, as
every path is) and runs the `verify` of phase 3 on that slot, with no
candidates and no ranking. A path the index does not hold, a slot already
seen and a record that fails the verify are skipped, and the entries come
back in the order the paths were given.

1. **Validate and parse.** `validate_query` rejects contradictory options
   (fuzzy without a query, fuzzy with wildcards or `--exact`, and so on) and
   more than `MAX_ALSO` paths in `also`, and more than 8 KiB of text
   ([how long a search may take](#how-long-a-search-may-take)). Size,
   date, kind, attribute, extension and path filters are parsed once.
   `--under` is resolved to its node once (no node means no results, `also`
   included), except in a case-sensitive search under the `Folded` rule,
   whose nodes do not tell spellings apart. Under `Exact` the folder is the
   one so spelled, whatever the search's case sensitivity.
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
     do the pruning instead (below). A counter that saturates still passes, so
     the filter stays complete;
   - *wildcard* queries: the literal text the pattern requires
     (`matcher::glob_requirements`, after Cox's trigram index for regular
     expressions). A run of literal characters must appear in the name as
     written, so every run of three or more contributes its trigrams; `*`,
     `?` and `[...]` end a run, and `{a,b}` requires one of its branches, so
     its candidates are the union of the branches'. `*.dll` intersects the
     postings of `.dl` and `dll`; `*.{c,h}` requires nothing and falls back
     to all slots. A pattern that starts or ends with a literal character
     also requires the name to start or end with it (*anchors*): `*.p` takes
     the postings of names ending in `p`, `a*b` those starting with `a` and
     ending with `b`. Only a top-level literal anchors, never one inside
     `[...]` or `{...}`, and never `]`, `}`, `,`, `/` or `\`, which can end a
     class or a branch or are separators globset treats specially (`**/`, a
     drive root `C:\`). The key is the first scalar of the folded character
     at the start and the last one at the end (a case-sensitive `*İ` ends
     in U+0307), as for names;
   - *ranked fuzzy* queries (`rank` and `fuzzy`, matcher `Tolerant`): the
     union of the substring candidates (postings of the query's trigrams
     intersected) and the fuzzy ones above. When the fuzzy query is too short
     to have candidates, the substring candidates are a tier and every other
     record a candidate for typos only (see *tiers* below);
   - no usable query text but a `--type` filter: the trigrams of `.ext` for
     each extension of at least two characters, united;
   - otherwise all slots.
3. **Verify** each live candidate, cheapest test first: the metadata in the
   slot (type, size, created, modified), `--under` (walking up from the
   record's node), attributes, extensions (OR), then the name against the
   compiled query (`matcher::NameMatcher`: substring, exact, glob, or OSA edit distance, which counts insertions, deletions,
   substitutions and adjacent swaps), and last `--path` (glob or substring
   on the rebuilt path) and the `--under` that was not resolved to a node, the
   only ones that need the path text. All different filters are ANDed. Candidate selection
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
   the walk, and tests check that the walk agrees with it. A name that holds
   a separator itself (a scan root such as `C:\`) counts as the components it
   separates, as it would in the path; the depth counts names.

   **Tiers.** A ranked search does not always visit every candidate. Because
   the match class dominates (all adjustments stay below one class), some
   candidates can be known to hold every match that could score above a
   bound. Those are walked first (the *tier*), and the rest only while the
   heap is not full or its worst score is not strictly above the best any
   other record could reach (`rank::best_score`, `Ranking::settled_above`):
   - a literal query with no trigram (one or two folded characters; not the
     empty query): the tier is the names starting with its first folded
     character (every exact name or stem and every prefix match) and the
     applications (every application stem ending with the query at a word
     start), merged so that each is offered once. Nothing else can beat a
     word start without the application bonus. With `kind dir` the
     applications are left out, since folders never earn that bonus;
   - a query that is not literal text (a wildcard, or none with filters):
     all matches share one class, so the tier is the applications among the
     candidates, and the rest cannot beat a substring match plus the
     recency bonus. A folders-only search has no tier;
   - ranked fuzzy without fuzzy candidates: the tier is the substring
     candidates, which hold every name containing the query; the others can
     only match by a typo, so they are walked only while
     `typos_can_enter`, and their stored stem signature is checked before
     the record is read.

   The tier and the rest never share a slot (the rest skips the tier's IDs in
   one merge walk), each slot is offered at most once, and the heap's order is
   total, so the result does not depend on the order of offers: it is the
   same as scoring every match. The keys are the folded name's, independent of
   case, so a respelled name that keeps its slot stays in the right tier
   (word starts depend on case, which is why there is no word-start tier). A
   test compares every combination of query form, case, kind, extension and
   limit with an exhaustive walk of every live record
   (`results_equal_an_exhaustive_walk_of_every_record`).

   **Long walks are split** (issue #186; `Pass::run`, `Pass::split`,
   `index/crew.rs`). A ranked walk starts on the calling thread, in blocks of
   4,096 candidates. Once the search has walked for 1 ms and at least 32,768
   candidates are left, it takes the helpers that are free, and they and the
   caller claim the remaining blocks from one counter until none is left.
   - *When:* the time decides, not a count alone, because a candidate costs
     from 2 ns (rejected by its stem signature) to 350 ns (classified). Short
     searches end before that and never start a thread, and when the serial
     start has filled the heap, the helpers begin with its floor.
     The candidates left must be worth starting threads for (about 0.2 ms for
     three). A walk that is settled takes no helper.
   - *Who:* scoped threads, started for the walk and joined at its end: at
     most three, and no more than half the logical processors with the caller
     counted, so none on a machine with two or three. All searches of the
     process share the same helpers (`Crew::hire` takes what is free and never waits), so a
     search that finds none, or cannot start one, goes on alone. A waiting
     search would hold the index's read lock and delay the scanner's writes.
   - *Exact:* a helper has a `Ranking` of its own that starts with the
     caller's floor. A floor is only ever the worst score of a full heap, so
     `limit` better or equal matches exist and what scores below it cannot
     be in the answer; an equal score is still offered, for the tie order.
     The blocks are disjoint, each skips the tier's IDs from its own first
     candidate on, and `Ranking::absorb` merges the heaps by the same total
     order. The exhaustive test above also runs every ranked request split
     over one to three helpers in blocks of seven.
   - Unranked searches stay on one thread.

   User decisions (2026-12-23): threads that last one walk, not a resident
   pool or a dependency such as rayon, and a cap on the extra threads, not on
   the searches that run at once. Measured and left out: one equal part per
   thread (names of the same cost lie together, so one thread finishes late)
   and a floor shared between the threads (no gain,
   [BENCHMARKS.md](../BENCHMARKS.md)).

   The score is a match class (2000 points each; best first: exact name or
   stem, or for an application a stem ending with the query at a word
   start; prefix, word start, one fuzzy edit, substring, two or more edits)
   plus adjustments that together stay below one class (a const assert on
   `CLASS_SPREAD`, the most they can add up to).
   A word start is after a character that is not a letter or digit, or at a
   camelCase hump (a lowercase letter followed by an uppercase one).
   Bonuses: an exact whole name over an exact stem (`disc` before
   `disc.iso`; files only), applications (`.exe`, `.lnk`, `.appref-ms`, files
   only), a `Start Menu\Programs` folder, where an application's entry point
   lives, and recent modification (files only; most for a file modified now,
   none from a year on, falling with the logarithm of the age; a time in the
   future counts as now). Penalties: depth (per component, capped), hidden or
   system attributes and noisy ancestors (`WinSxS`, `SysWOW64`, `Installer`,
   `Temp`, `Windows\ServiceProfiles`, `System32\config\systemprofile`,
   `Windows\SoftwareDistribution`, `Users\Default`, `Microsoft\Windows\Recent`
   and `WinX`, `$Recycle.Bin`, `node_modules`, `.git`, `target`; ancestors
   only, not the record's own name). The Windows entries of that list hold
   copies of real shortcuts and programs (seen on a whole C: drive on
   2026-11-14, [BENCHMARKS.md](../BENCHMARKS.md)); `Recent` holds shortcuts to
   documents, not applications. Ties go to
   the shorter name, then the shallower path (fewer components), then the
   lower slot (index order); all three are known without a path. A query that
   is not literal text (none, wildcard) puts all matches in one class.
   Comparisons fold with `fold`. All weights are constants at the top of
   `rank.rs`.

   Some of these choices are user decisions, recorded so they are not
   undone by accident: exact name and exact stem are one tier; an
   application stem that ends with the query at a word start
   (`Google Chrome.lnk` for `chrome`) joins that tier (2026-11-15); the tie
   order above. Folders get no exact-name or recency bonus because a
   folder's name has no extension to tell it from a stem and its time follows
   its contents (issue #6: folders outranked the application they hold). A
   differential test compares ranked results with a full score-and-sort of
   every match; keep it passing.

   `Scorer` scores one path at a time on the same scale, from the path's
   text and the entry's own name (`score(path, name, is_dir, attributes,
   modified)`; the components of the path before the last are the ancestors),
   for results that come from elsewhere and are merged with an index's: the
   launcher's application catalog (issue #16). `Scorer::score` gives `None`
   when the name does not match the query. The ancestors are counted as the
   index places them, empty components included (a UNC path has two empty
   ones above the server name, and a drive root such as `C:\` has no
   ancestor), so a path scores as the service ranks it.

   `Scorer::score_initials(path, name)` scores a name the query abbreviates
   (issue #191). Only the launcher calls it, for catalog apps: the service
   never produces such a score, and its tiers and pruning know nothing of it.
   `matcher::matches_initials` splits the query into two or more chunks, each
   the start of a word of the name's stem, the words in order, any of them
   skipped. A word starts at position 0 or at a `word_starts` position and
   ends before the next one and at its first character that is not a letter
   or digit. One pass over the words keeps, for each length of the query, the
   best way of reaching it: `Alone` (every chunk is one character of a word)
   or `Continued`; a word updates the lengths from the highest down, so it
   serves one chunk. Only a literal query that is not `exact` is abbreviated
   (not a wildcard, not several words), and never by a stem that holds it as
   typed: `powersh` is an ordinary substring of "Windows PowerShell" and keeps
   that class, although it also splits into `power` and `sh`.

   The score is a class less `INITIALS_PENALTY` (part of `CLASS_SPREAD`, so it
   stays in its class), plus the application bonus and the adjustments of the
   path (`place_adjustment`, shared with the ranking). `Alone` takes the
   prefix class and `Continued` the exact one. For the launcher's app, scored
   as a Start menu shortcut (+204 in its class, +164 as an abbreviation), this
   means (user decisions 2026-12-23): initials alone come below an application
   of the Start menu that starts with the query and above every other file
   that does (a loose program earns at most +144); a continued word comes
   below an application named by the query and above a file named by it, and
   so above applications that only start with it. This is the order of
   ordinary files and catalog apps. A Start menu shortcut the index holds and
   the catalog does not list counts as an application, and can overlap either
   band: one named by the query can rank above a continued word, and a hidden
   or noisy one starting with it below initials alone. Continued words rank
   higher because an exact class full of files would otherwise hide the app:
   on a developer's PC 108 files were named `vscode`, more than the 50 rows
   shown.

   `CLASS_STEP` (the 2000 points between classes) and `MIN_CLASS_GAP`
   (`CLASS_STEP` minus `CLASS_SPREAD`: the least two entries of adjacent
   classes can differ by) are exported, read-only, for the launcher's own
   bonuses. It asserts that its bonus for uses stays below `MIN_CLASS_GAP`, so
   uses never cross a match class, while a pick may (user decision, issue
   #65).

**Several words** (`NameMatcher::Words`). With `SearchRequest.multi_word`
(default `false`; the CLI and the launcher set it), a query that is not
`exact`, has no wildcard and splits on white space into two or more words
matches word by word. Anything else compiles as before, untrimmed, so a
single word gives the same results with the flag on or off. Each word
reserves about 1 KiB of typo-matcher storage, so `validate_query` refuses more
than 256 words (`MAX_WORDS`, counted without allocating) under the same
rule, before anything is compiled: the 8 KiB of text that a request may have
can hold 4,096 words.

- *Matching.* A name matches when every word does, in any order. A word
  matches literally anywhere in the name, extension included (folded unless
  the search is case-sensitive), or, when the request is fuzzy, the word has
  three typed characters or more and its folded pattern at most 64, within
  its own budget (`max_edits`, or `default_max_edits` of the word) as a
  prefix starting at a word start of the stem (of the name when the word
  has a dot): `FuzzyMatcher::prefix_distance` runs the bit-vector OSA from
  position 0 and each word start, for at most `m + k` characters, and keeps
  the smallest distance of a nonempty prefix. The budget is capped at the
  word's length. A start stops as soon as more characters absent from the
  word than the budget have been read: each costs an edit (a swap moves
  only characters the word has), so no longer prefix can come back within
  it. The distance is the sum over the words, 0 when all are literal.
  Words with no typo budget are checked first, so a short word that fails
  stops the typo work of the others. A non-ASCII name is folded once per
  record. Before its prefix distance, a word's own screen checks the stored
  stem signature: at most `k` of its character classes missing and a stem
  of at least `m − k` characters, with no upper bound, since a prefix can
  sit in any longer name. A literal hit is checked first, because the
  screen describes the stem and a literal word can sit in the extension.
- *Candidates and tiers.* The required trigrams are the union of every
  word's. With no word fuzzy, the candidates are their intersection and
  every candidate is walked. With a fuzzy word there are no trigram
  candidates; when the rarest gram is short enough for a tier
  (`worth_a_tier`), the tier is the intersection, which holds every match
  with all words literal, and the rest is walked only while
  `typos_can_enter`: everything outside the tier needs a typo, and a
  literal class's floor (Substring − 610) is always above the best fuzzy
  score (Fuzzy + 340, `best_score_words`). The unranked order and early stop keep the request's
  `fuzzy` and `rank` rule.
- *Classes*, best first (`WordsClass`): `Phrase`, the words in query order
  as exact words separated only by non-alphanumeric characters or a
  camelCase hump, tried from each exact occurrence of the first word;
  `ExactWords`; `WordPrefix`; `Substring` (the weakest word's kind, from
  each word's best occurrence, the earliest on ties); `Fuzzy`, any word
  with an edit. Word boundaries are those of the single-word word starts,
  on the original text, so a digit then a capital starts no word
  (`Q3Report` is a substring match for `report q3`). A word found only
  inside a folded expansion (`U+0307` from `İ`) is `Substring` with no
  position.
- *Bonuses*, added within a class: coverage, up to 60 for the share of the
  name's characters the words' characters make up, as typed (not folded,
  so both case modes agree); order (+30) when the
  words start in query order and adjacency (+30) when, sorted, they do not
  overlap and only non-alphanumeric characters lie between them, both only
  when every word has a position; −40 per edit, at most −160; and
  `EXACT_NAME_BONUS` (40) for a file whose stem or whole name is the
  phrase alone, separators aside (`Control Panel.lnk`, `ControlPanel.admx`,
  `q3 report pdf` for `Q3 report.pdf`), once. The phrase is found under the
  whole name's word boundaries, so a word ending in punctuation is an exact
  word only where a letter or digit, or the end of the name, follows it:
  `panel-` is not one before the dot of `Control Panel-.lnk`. The signals
  add up rather than ordering lexicographically: a 2-edit match that the words cover
  well can pass a 1-edit one that they cover poorly. The ordinary
  adjustments (depth, recency, applications, Start Menu, hidden, noisy)
  apply unchanged; the const assert counts the new bonuses, all below
  `CLASS_STEP`. `classify_words` folds an ASCII name once, finds
  occurrences with a substring search, and gives up as soon as the class
  left cannot beat the floor, as `classify` does; the Phrase ceiling counts
  the exact-name bonus.

  User decisions (2026-12-19): the exact-name bonus stays inside `Phrase`,
  worth about five folder levels, so a deep or less relevant copy of a
  whole name does not automatically outrank a shallower longer phrase;
  folders get none, as for a single word. Typo semantics are not narrowed
  for speed (no exact first letter, no required literal word) and no index
  structure is added for word starts; see the known limit below.

- *Known limit.* A ranked multi-word query with a fuzzy word walks the
  remaining eligible names when the tier cannot fill the limit, or has no
  tier at all, and a word without a literal hit costs a screen and a prefix
  distance there. A typo in every word, or in the first word while typing,
  then takes about 18 to 31 ms on 1.35 million names with three helpers, and
  60 to 120 ms on one thread, against at most 12 and 41 ms for words found as
  typed ([BENCHMARKS.md](../BENCHMARKS.md)). The
  class screen admits 13 to 60% of names for such words and the prefix
  distance is latency-bound per character, so cheaper exact filters tried
  (a joint screen before the name is read, a banded cut, a free-start pass,
  shared character pairs) gained at most a third or nothing.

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
  different trigrams.) Folding can break a pattern only through a character
  class whose bounds fold out of order (`[Z-a]`); that pattern keeps the
  pattern compiler's own case folding and has no trigram filter (every
  record is a candidate). A pattern invalid as written is rejected either way.
  `Glob` (`query.rs`) holds the two forms, for a name and for a `--path`
  wildcard, which is matched against the path as its rule normalizes it.
  Folding the pattern has two effects: `[A-z]` becomes `[a-z]` and loses the
  characters between `Z` and `a`, and `İ`, the one letter that folds to two
  characters, takes `??` in a pattern and nothing in a class.
- *Characters, not bytes* (issue #266). `globset` reads the pattern, but the
  regular expression it writes is over bytes: `?` would be one byte of `é`, and
  `[é]` a class of two bytes. `build_glob` turns that expression into one over
  characters (`over_characters`: the `(?-u)` in front goes, and each run of
  `\xNN`, which `globset` writes only for bytes above 0x7F, becomes the character
  it encodes) and compiles it itself. A character that stands for a byte that is
  not Unicode counts as one.
- *Trigrams a query requires* (`Required`). `glob_requirements` understands
  what `build_glob` accepts; a pattern with a backslash, nesting deeper than
  any real pattern, or anything it does not follow requires nothing, which is
  always safe because every candidate is verified by the compiled pattern. A
  `]` directly after `[` (or its negation mark) is a member of the class, not
  its end. A list of extensions requires the trigrams of `.ext`, except that
  an extension of one character has none, so a list holding one requires
  nothing.
- *Fuzzy distance.* For queries of up to 64 characters the distance is
  computed with Hyyro's bit-vector algorithm (2003): a column of the
  dynamic-programming table is kept as a few machine words, updated with a
  handful of word operations per character of the name, from one mask per
  query character built once. Longer queries use the table (`strsim`). Both
  paths first give up when the name's length (counted in characters, bounded
  from above by its UTF-8 bytes) is outside the query's by more than the
  budget.
- *Stem signatures.* Before a name is read at all, a case-insensitive fuzzy
  query on stems checks the record's stored signature: the stem's length must
  be within the edit budget of the query's, and at most `max_edits` of the
  query's character classes may be missing from it (each missing character
  costs an edit wherever it stands in the query; a swap removes none). A
  short fuzzy query over a million records then takes 2.6 ms instead of 45.
  A signature holds the stem's length in characters (up to 63; the longest
  recorded means that or more, so the lower bound never exceeds it) and which
  of 26 classes of character occur in it (one per ASCII letter, a hashed one
  for every other character). The signature describes folded stems, so it
  does not apply to a case-sensitive query or to one compared with whole
  names. Every name it admits is still checked by the matcher.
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

## Filters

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
- relative dates become the date forms above, in local calendar days:
  `today` and `yesterday` are that whole day, `Nd` the last N days (today
  included), `Nw` the last 7N days, `Nm` from the same day N months back,
  clamped to that month's last day. Any other value is passed on for the core
  to validate;
- a leading `~` in a folder (alone, or before `\` or `/`) is the profile
  folder; `~x` and a `~` later in the path are names. Without a known profile
  folder only a path that needs it fails;
- explicit extensions are compared trimmed and without their dot. The `video`
  category leaves out `ts` (TypeScript, in `code`);
- `fuzzy_by_default`: fuzzy applies unasked only to a ranked request with
  plain query text, and steps aside for a wildcard, an exact name or no
  query, where an explicit fuzzy request is refused.

"Today" and the home folder are arguments, so nothing in the module reads
the clock or the environment.

## `Store`: the SQLite cache

`Store` wraps a bundled SQLite database (`rusqlite`) with six `WITHOUT
ROWID` tables:

| Table | Holds |
| --- | --- |
| `entries` | The indexed records, keyed by the identity key from [path identity](#path-identity). |
| `volumes` | Per volume, a `Checkpoint`: the root directory's file ID, the change journal's ID and the first journal record not yet applied. |
| `renames` | Per volume, the rest of its `Checkpoint`: the renames under way at that record (file ID and the `FileName` it is renamed from, keyed by volume and file ID), written with it (issue #96). Only the old-name record says which name a file is renamed from, and it is not read again after a restart, so the name is saved. |
| `names` | Per volume, every name of every file (`FileName`: parent file ID and name), keyed by volume, file ID and position. These are the names the search index knows by file ID ([the search index](#searchindex-indexrs-postingsrs)). |
| `meta` | Notes about the saved state: for each unit (each volume, [indexing](compass-service/indexing.md)) what was indexed on it and whether a later start may resume it (`units`, a JSON object), and when the last full scan finished ([§4.1](../ARCHITECTURE.md#41-startup)). |
| `recovery` | The recovery state: the paths the saved index could not cover (a folder or file the service was denied), each as its condition (`path`, `severity`, `code`, `message`), keyed by the path's identity key. A start that resumes restores them ([§4.1](../ARCHITECTURE.md#41-startup)). |

The core knows nothing about NTFS here: file IDs are opaque 64-bit numbers
(stored as SQLite's signed integers) and a volume is named by whatever text
the caller chooses.

- **It is a cache, not the source of truth.** On startup the host loads it
  so searches work immediately; it then either carries on from the saved
  state or rebuilds everything with a full scan ([§4.1](../ARCHITECTURE.md#41-startup)). The schema version is
  stored in `PRAGMA user_version` (currently 6; version 5 also stored whether
  each name was valid Unicode, version 4 had no `renames` table, version 3 no
  `recovery` table). An older version is dropped and
  recreated empty instead of migrated; a
  newer one is refused with an error that `store_fault` classifies, like
  corruption (SQLite reports the file as corrupt or not a database, or a row
  holds a value of the wrong type), as a fault of the file itself
  (`StoreFault`), which the service answers by setting the file aside and
  rebuilding ([§4.4](../ARCHITECTURE.md#44-persistence-failures)). A failure
  of the environment (a locked file, a full disk, an access check) is not a
  fault: it may pass, and the file is kept.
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
  folders inside them saved as usual, such as another volume mounted in a
  folder of a kept one, and volumes) as stored: their rows and
  recovery paths are neither compared nor written, whatever the index holds
  there, and their checkpoints and names are neither removed nor written,
  on the compared path and on the rewrite alike (issue #39). Its
  `left_out` (`LeftOut`: subtrees) is the opposite: nothing at or under
  those roots is stored, entries or recovery paths, whatever the index holds
  there (issue #106). Their rows are deleted by key range first, in the same
  transaction, so the stale rows of a subtree left out for the first time
  never count toward `MAX_DOOMED_KEYS` and never set off the rewrite of the
  rest; the index's records there are then skipped as the table is compared.
  A left-out subtree may be inside a kept one only at or below one of the
  folders saved as usual there, and a kept one is never inside a left-out one
  (`KeptKeys::clash_with`, compared by identity key, so case and a trailing
  separator change nothing): a save given others fails before it writes
  anything. The noted entry count and name bytes
  leave out the records left out, so they are allocation hints for what the
  live index saved; kept rows absent from the index are not counted.
  With kept subtrees, only the rows outside them are read and compared
  (issue #103): the complement of the kept roots, less the folders inside
  them, is a few key ranges (`store/spans.rs`, `KeptKeys::unkept_spans`),
  and the comparison, the overflow's deletion and the hints work range by
  range; the hints are then the stored ones, less what the ranges held
  before, plus what they hold after (`sync::tally`), since the index may
  not hold the kept units at all. `Kept` can also say what the store must
  already hold: `checkpoints` (a kept volume at exactly that position) and
  `absent` (a volume with no position). Both are checked in the
  transaction before anything is written, and a mismatch fails the save
  with `NotAsKept` (`not_as_kept`), the store left as it was: a caller that
  saves only some volumes uses it to know the result equals a whole save.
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
  not changed; it fails when nothing is saved of the volume, and `path` must
  not exist. `import_volume(path, roots, meta)` copies such a file back in one
  transaction and sets notes (the file's own notes are not taken over). What
  the store holds at and under `roots` and of the volume's names goes first,
  so nothing of another volume stays beside it. A file holding a row of the
  wrong type (SQLite stores whatever it is given, and such a row would make
  the store look corrupt when read later) is refused before anything moves.
  `import_volume_as(…, letter)` imports a volume exported from another drive
  letter: every path, key and volume name it holds (they all start with the
  drive letter) is rewritten to start with `letter` as it is copied in, and
  what the store holds of the volume on `letter` goes first. File IDs and
  names are the volume's own, wherever it is mounted.
  `exported_volume(path)` reads its checkpoint and notes without changing
  it and fails for a file that is not an export of this schema, and
  `note_exported` sets one of its notes. These keep a volume that
  went away ([indexing](compass-service/indexing.md), `parked.rs`). `for_each_entry_under(roots, visit)`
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
  checkpointed (`journal_size_limit`). A file system without shared memory
  keeps the rollback journal, which also works, so the mode reply is not
  checked. A full-table rewrite goes
  through the log and is then copied into the database, so WAL makes the
  small journal commits cheap; the differential `save_index` keeps a full
  scan's save small by not rewriting rows that did not change.
- `load_index_while` streams the rows into an index and asks a callback
  every 4,096 rows whether to go on, so a stop request is not held up by a
  long load. The index is sized beforehand from counts the last full save
  left in `meta`, so it is not grown piece by piece.

Back to the overview: [ARCHITECTURE.md](../ARCHITECTURE.md)
