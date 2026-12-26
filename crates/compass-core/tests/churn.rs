use compass_core::{attribute, Entry, PathRule, SearchIndex, Store, VolumeId};
use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct CountingAllocator;

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);

fn grew(by: usize) {
    let live = LIVE_BYTES.fetch_add(by, Ordering::Relaxed) + by;
    PEAK_BYTES.fetch_max(live, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's layout is passed on unchanged.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            grew(layout.size());
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the pointer came from this allocator with this layout.
        unsafe { System.dealloc(pointer, layout) };
        LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the pointer came from this allocator with this layout.
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            let old = layout.size();
            if new_size > old {
                grew(new_size - old);
            } else {
                LIVE_BYTES.fetch_sub(old - new_size, Ordering::Relaxed);
            }
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn heap() -> usize {
    LIVE_BYTES.load(Ordering::Relaxed)
}

fn reset_peak() {
    PEAK_BYTES.store(heap(), Ordering::Relaxed);
}

fn peak() -> usize {
    PEAK_BYTES.load(Ordering::Relaxed)
}

const ROOT: &str = "C:\\";
const RULE: PathRule = PathRule::Folded;
const ROOT_FILE: u64 = 5;
const GENERATED_ENTRIES: usize = 1_000_000;
const FILES_PER_FOLDER: usize = 20;
const BATCH_RECORDS: usize = 1_000;
const COHORT: usize = 50_000;
const COMPACTIONS: usize = 3;
const MAX_RECORDS: usize = 30_000_000;
const REPORT_EVERY: usize = 500;
const COMPACTION_DROP: usize = 4 << 20;
const SUBTREE_RUNS: usize = 5;

const WORDS: [&str; 16] = [
    "report", "index", "main", "config", "image", "build", "test", "data", "libcore", "setup",
    "readme", "module", "photo", "invoice", "notes", "cache",
];
const EXTENSIONS: [&str; 8] = ["txt", "rs", "dll", "json", "png", "js", "docx", "o"];

fn mib(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e3
}

fn mix(value: u64) -> u64 {
    let mut z = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn record(path: String, name: &str, is_dir: bool, time: i64) -> Entry {
    Entry {
        path,
        name: name.to_owned(),
        size: (!is_dir).then_some(4_096),
        created: Some(time),
        modified: Some(time),
        is_dir,
        attributes: if is_dir {
            attribute::DIRECTORY
        } else {
            attribute::ARCHIVE
        },
        access: Default::default(),
        inode: 0,
        linked: false,
    }
}

fn generated_entries() -> Vec<Entry> {
    let mut entries = Vec::with_capacity(GENERATED_ENTRIES);
    let mut folder = String::new();
    for n in 0..GENERATED_ENTRIES {
        if n % (FILES_PER_FOLDER + 1) == 0 {
            let group = n / (FILES_PER_FOLDER + 1);
            let name = format!("{}-{}", WORDS[group % WORDS.len()], group % 997);
            folder = format!("C:\\base\\{:03}\\{name}", group / 997);
            entries.push(record(folder.clone(), &name, true, 0));
        } else {
            let name = format!(
                "{} {}.{}",
                WORDS[(n / 3) % WORDS.len()],
                n % 1_000,
                EXTENSIONS[n % EXTENSIONS.len()]
            );
            entries.push(record(format!("{folder}\\{name}"), &name, false, 0));
        }
    }
    entries
}

enum Source {
    Generated,
    Saved(String),
}

impl Source {
    fn from_env() -> Self {
        match std::env::var("COMPASS_MEASURE_DB") {
            Ok(path) => Self::Saved(path),
            Err(_) => Self::Generated,
        }
    }

    fn entries(&self) -> Vec<Entry> {
        match self {
            Self::Generated => generated_entries(),
            Self::Saved(path) => {
                let mut entries = Store::open(path).unwrap().load_entries().unwrap();
                let saved = entries.len();
                entries.retain(|entry| entry.path.to_ascii_uppercase().starts_with(ROOT));
                assert!(!entries.is_empty(), "{path} holds nothing under {ROOT}");
                eprintln!(
                    "{} records of {path} under {ROOT} ({} elsewhere left out), real names with \
                     synthetic file IDs",
                    entries.len(),
                    saved - entries.len()
                );
                entries
            }
        }
    }
}

#[derive(Clone)]
struct Folder {
    id: u64,
    path: String,
}

impl Folder {
    fn child(&self, name: &str) -> String {
        format!("{}\\{name}", self.path)
    }
}

#[derive(Default)]
struct Stats {
    batches: usize,
    records: usize,
    base_heap: usize,
    highest_heap: usize,
    highest_peak: usize,
    quiet: Vec<Duration>,
    compactions: Vec<Duration>,
}

struct Journal {
    index: SearchIndex,
    volume: VolumeId,
    next_file: u64,
    upserts: BTreeMap<String, Entry>,
    removals: Vec<String>,
    pending: usize,
    clock: i64,
    baseline: usize,
    measuring: bool,
    stats: Stats,
}

impl Journal {
    fn scanned(source: &Source) -> Self {
        let baseline = heap();
        let mut index = SearchIndex::with_rule(RULE);
        let volume = index.add_volume(ROOT, ROOT_FILE);
        let root = RULE.key(ROOT);
        let mut last_file = ROOT_FILE;
        for entry in source.entries() {
            let file = if RULE.key(&entry.path) == root {
                ROOT_FILE
            } else {
                last_file += 1;
                last_file
            };
            index.insert_identified(entry, volume, file);
        }
        assert_eq!(index.file_path(volume, ROOT_FILE).as_deref(), Ok(ROOT));
        assert!(
            !index.contains_path("C:\\churn"),
            "the base already holds the churn folder"
        );
        Self {
            index,
            volume,
            next_file: last_file + 1,
            upserts: BTreeMap::new(),
            removals: Vec::new(),
            pending: 0,
            clock: 1_800_000_000,
            baseline,
            measuring: false,
            stats: Stats::default(),
        }
    }

    fn churn_folder(&mut self) -> Folder {
        let root = Folder {
            id: ROOT_FILE,
            path: ROOT.trim_end_matches('\\').to_owned(),
        };
        self.create_folder(&root, "churn")
    }

    fn heap(&self) -> usize {
        heap().saturating_sub(self.baseline)
    }

    fn start_measuring(&mut self) {
        self.commit();
        self.index.shrink_to_fit();
        self.measuring = true;
        let base_heap = self.heap();
        self.stats = Stats {
            base_heap,
            highest_heap: base_heap,
            highest_peak: base_heap,
            ..Stats::default()
        };
    }

    fn create(&mut self, parent: &Folder, name: &str, is_dir: bool) -> u64 {
        let id = self.next_file;
        self.next_file += 1;
        self.index.add_name(self.volume, id, parent.id, name);
        self.upsert(record(parent.child(name), name, is_dir, self.clock));
        self.journaled();
        id
    }

    fn create_folder(&mut self, parent: &Folder, name: &str) -> Folder {
        let id = self.create(parent, name, true);
        Folder {
            id,
            path: parent.child(name),
        }
    }

    fn delete(&mut self, id: u64, path: &str) {
        self.remove(path);
        self.index.remove_file(self.volume, id);
        self.journaled();
    }

    fn rename(&mut self, id: u64, parent: &Folder, from: &str, to: &str) {
        self.journaled();
        self.remove(&parent.child(from));
        self.index.remove_name(self.volume, id, parent.id, from);
        self.index.add_name(self.volume, id, parent.id, to);
        self.upsert(record(parent.child(to), to, false, self.clock));
        self.journaled();
    }

    fn upsert(&mut self, entry: Entry) {
        self.upserts.insert(RULE.key(&entry.path), entry);
    }

    fn remove(&mut self, path: &str) {
        self.upserts.remove(&RULE.key(path));
        self.removals.push(path.to_owned());
    }

    fn journaled(&mut self) {
        self.pending += 1;
        if self.pending == BATCH_RECORDS {
            self.commit();
        }
    }

    fn commit(&mut self) {
        if self.pending == 0 {
            return;
        }
        let upserts: Vec<Entry> = std::mem::take(&mut self.upserts).into_values().collect();
        let removals = std::mem::take(&mut self.removals);
        let records = std::mem::take(&mut self.pending);
        self.clock += 1;
        if !self.measuring {
            self.index.apply_changes(upserts, &removals);
            return;
        }
        let before = self.heap();
        reset_peak();
        let started = Instant::now();
        self.index.apply_changes(upserts, &removals);
        let duration = started.elapsed();
        let peak = peak().saturating_sub(self.baseline);
        drop(removals);
        self.observe(records, before, peak, duration);
    }

    fn observe(&mut self, records: usize, before: usize, peak: usize, duration: Duration) {
        let after = self.heap();
        let stats = &mut self.stats;
        stats.batches += 1;
        stats.records += records;
        stats.highest_heap = stats.highest_heap.max(after);
        stats.highest_peak = stats.highest_peak.max(peak);
        let compacted = after + COMPACTION_DROP < before;
        if compacted {
            stats.compactions.push(duration);
        } else {
            stats.quiet.push(duration);
        }
        if compacted || stats.batches.is_multiple_of(REPORT_EVERY) {
            let report = self.index.memory_report();
            eprintln!(
                "  {} {:>6}: {:>9} records, {:>8} entries, {:>8} slots, {:>8} nodes, {:>6} \
                 trigram keys; heap {:.1}{} MiB ({:.2}x the base){}",
                if compacted { "compacted" } else { "batch    " },
                stats.batches,
                stats.records,
                report.entries,
                report.slots,
                report.nodes,
                report.trigram_count,
                mib(after),
                match compacted {
                    true => format!(", from {:.1}, peak {:.1}", mib(before), mib(peak)),
                    false => String::new(),
                },
                after as f64 / stats.base_heap as f64,
                match compacted {
                    true => format!(", {:.0} ms", ms(duration)),
                    false => String::new(),
                }
            );
        }
    }

    fn done(&self) -> bool {
        self.stats.compactions.len() >= COMPACTIONS || self.stats.records >= MAX_RECORDS
    }

    fn finish(&mut self, label: &str, entries: usize) {
        self.commit();
        assert_eq!(
            self.index.len(),
            entries,
            "{label} left the index with another number of records"
        );
        let stats = &self.stats;
        let mut quiet = stats.quiet.clone();
        quiet.sort();
        let at = |share: f64| {
            let last = quiet.len().saturating_sub(1);
            quiet
                .get(((quiet.len() as f64 * share) as usize).min(last))
                .map_or(0.0, |&duration| ms(duration))
        };
        let pauses: Vec<String> = stats
            .compactions
            .iter()
            .map(|&duration| format!("{:.0}", ms(duration)))
            .collect();
        eprintln!(
            "{label}: {} records in {} batches of {BATCH_RECORDS}{}; base {:.1} MiB, highest \
             after a batch {:.1} MiB ({:.2}x), highest during one {:.1} MiB ({:.2}x); {} \
             compactions ({} ms); other batches p50 {:.2} ms, p99 {:.2} ms, max {:.2} ms",
            stats.records,
            stats.batches,
            if stats.compactions.len() < COMPACTIONS {
                ", stopped at the cap"
            } else {
                ""
            },
            mib(stats.base_heap),
            mib(stats.highest_heap),
            stats.highest_heap as f64 / stats.base_heap as f64,
            mib(stats.highest_peak),
            stats.highest_peak as f64 / stats.base_heap as f64,
            stats.compactions.len(),
            pauses.join(", "),
            at(0.5),
            at(0.99),
            quiet.last().map_or(0.0, |&duration| ms(duration))
        );
    }

    fn assert_at(&self, id: u64, path: &str) {
        assert_eq!(self.index.file_path(self.volume, id).as_deref(), Ok(path));
        assert!(self.index.contains_path(path), "{path} is not a record");
    }
}

fn artifact_name(unit: usize, file: usize) -> String {
    format!(
        "{}-{:016x}.{}",
        WORDS[file % WORDS.len()],
        mix((unit * 1_000 + file) as u64),
        EXTENSIONS[file % EXTENSIONS.len()]
    )
}

fn build_outputs(journal: &mut Journal, build: &Folder, units: usize) -> Vec<(Folder, Vec<u64>)> {
    (0..units)
        .map(|unit| {
            let folder = journal.create_folder(build, &format!("unit{unit}"));
            let files = (0..COHORT / units)
                .map(|file| journal.create(&folder, &artifact_name(unit, file), false))
                .collect();
            (folder, files)
        })
        .collect()
}

fn rebuild(source: &Source) {
    const UNITS: usize = 500;
    let mut journal = Journal::scanned(source);
    let churn = journal.churn_folder();
    let build = journal.create_folder(&churn, "build");
    let mut outputs = build_outputs(&mut journal, &build, UNITS);
    journal.start_measuring();
    let entries = journal.index.len();
    while !journal.done() {
        for (unit, (folder, files)) in outputs.iter().enumerate() {
            for (file, &id) in files.iter().enumerate() {
                journal.delete(id, &folder.child(&artifact_name(unit, file)));
            }
            journal.delete(folder.id, &folder.path);
        }
        outputs = build_outputs(&mut journal, &build, UNITS);
    }
    journal.finish("rebuild", entries);
    let (folder, files) = &outputs[UNITS - 1];
    journal.assert_at(files[0], &folder.child(&artifact_name(UNITS - 1, 0)));
}

fn cache(source: &Source) {
    let mut journal = Journal::scanned(source);
    let churn = journal.churn_folder();
    let cache = journal.create_folder(&churn, "cache");
    let name = |n: u64| format!("{:016x}", mix(n));
    let mut held = VecDeque::with_capacity(COHORT + 1);
    let mut next = 0u64;
    for _ in 0..COHORT {
        held.push_back((journal.create(&cache, &name(next), false), next));
        next += 1;
    }
    journal.start_measuring();
    let entries = journal.index.len();
    while !journal.done() {
        held.push_back((journal.create(&cache, &name(next), false), next));
        next += 1;
        let (id, oldest) = held.pop_front().unwrap();
        journal.delete(id, &cache.child(&name(oldest)));
    }
    journal.finish("cache", entries);
    let &(id, newest) = held.back().unwrap();
    journal.assert_at(id, &cache.child(&name(newest)));
}

fn saves(source: &Source) {
    const FOLDERS: usize = 100;
    let mut journal = Journal::scanned(source);
    let churn = journal.churn_folder();
    let docs = journal.create_folder(&churn, "docs");
    let name = |doc: usize| format!("{} {doc}.docx", WORDS[doc % WORDS.len()]);
    let folders: Vec<Folder> = (0..FOLDERS)
        .map(|folder| journal.create_folder(&docs, &format!("project {folder}")))
        .collect();
    let mut ids: Vec<u64> = (0..COHORT)
        .map(|doc| journal.create(&folders[doc % FOLDERS], &name(doc), false))
        .collect();
    journal.start_measuring();
    let entries = journal.index.len();
    let mut save = 0usize;
    let mut doc = 0usize;
    while !journal.done() {
        doc = (save * 7_919) % COHORT;
        save += 1;
        let folder = &folders[doc % FOLDERS];
        let saved = name(doc);
        let temporary = format!("{saved}.tmp");
        let written = journal.create(folder, &temporary, false);
        journal.delete(ids[doc], &folder.child(&saved));
        journal.rename(written, folder, &temporary, &saved);
        ids[doc] = written;
    }
    journal.finish("saves", entries);
    let folder = &folders[doc % FOLDERS];
    journal.assert_at(ids[doc], &folder.child(&name(doc)));
    assert!(!journal
        .index
        .contains_path(&folder.child(&format!("{}.tmp", name(doc)))));
}

fn subtree_removal(source: &Source) {
    let mut journal = Journal::scanned(source);
    let churn = journal.churn_folder();
    journal.start_measuring();
    let mut timings = Vec::new();
    for run in 0..SUBTREE_RUNS {
        let tree = journal.create_folder(&churn, &format!("tree{run}"));
        for unit in 0..10 {
            let inner = journal.create_folder(&tree, &format!("inner{unit}"));
            for file in 0..100 {
                journal.create(&inner, &artifact_name(unit, file), false);
            }
        }
        journal.commit();
        let started = Instant::now();
        journal
            .index
            .apply_changes(Vec::new(), std::slice::from_ref(&tree.path));
        timings.push(format!("{:.1}", ms(started.elapsed())));
        assert!(!journal.index.contains_path(&tree.path));
    }
    eprintln!(
        "remove_under pass: a folder of 1,011 records removed while its children are still \
         listed (their file IDs kept, so their nodes stay), over {} nodes: {} ms",
        journal.index.memory_report().nodes,
        timings.join(", ")
    );
}

#[test]
#[ignore = "manual churn benchmark; COMPASS_MEASURE_DB names a saved store to take names from"]
fn churn_benchmark() {
    let source = Source::from_env();
    let started = Instant::now();
    subtree_removal(&source);
    rebuild(&source);
    cache(&source);
    saves(&source);
    eprintln!("total {:.1} s", started.elapsed().as_secs_f64());
}
