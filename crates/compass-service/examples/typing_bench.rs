//! Replays typing traces keystroke by keystroke and times every search, as
//! the launcher sends them (`rank`, `fuzzy`, `kind: any`, a limit of 50).
//!
//! ```text
//! cargo run --release -p compass-service --example typing_bench -- [--db PATH] [--pipe] [--rounds N] [--limit N]
//! ```
//!
//! - `--db PATH` loads a saved index (a *copy* of the service's `index.db`:
//!   opening a store may write to it) and times `SearchIndex::search` in
//!   this process: the core alone.
//! - `--pipe` sends each search to the running service (the default pipe,
//!   or `COMPASS_PIPE_NAME`) and times the whole round trip: connect,
//!   request, search, reply, parse. One connection per search, as the
//!   launcher makes.
//!
//! Each trace is typed one character at a time; every prefix is a search.
//! One round is run first and not counted. The report gives percentiles by
//! query length and overall, the slowest queries, and the best results of
//! each full query (to check the ranking by eye).

use anyhow::{bail, Context, Result};
use compass_core::{Entry, SearchRequest, Store};
use compass_service::{Reply, Request};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// What people type into a launcher on a Windows machine, typos included.
const TRACES: &[&str] = &[
    "notepad",
    "settings",
    "powershell",
    "explorer",
    "terminal",
    "control panel",
    "task manager",
    "regedit",
    "system32",
    "program files",
    "readme",
    "cargo.toml",
    "main.rs",
    "screenshot",
    "microsoft edge",
    "notpead",
    "powrshell",
    "explroer",
    "setings",
    "dsicord",
];

/// Query lengths reported together.
const BUCKETS: &[(usize, usize, &str)] = &[
    (1, 1, "1"),
    (2, 2, "2"),
    (3, 3, "3"),
    (4, 4, "4"),
    (5, 5, "5"),
    (6, 7, "6-7"),
    (8, 10, "8-10"),
    (11, usize::MAX, "11+"),
];

struct Options {
    db: Option<String>,
    pipe: bool,
    rounds: usize,
    limit: usize,
}

fn options() -> Result<Options> {
    let mut options = Options {
        db: None,
        pipe: false,
        rounds: 10,
        limit: 50,
    };
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--db" => options.db = Some(arguments.next().context("--db needs a path")?),
            "--pipe" => options.pipe = true,
            "--rounds" => options.rounds = arguments.next().context("--rounds needs N")?.parse()?,
            "--limit" => options.limit = arguments.next().context("--limit needs N")?.parse()?,
            other => bail!("unknown argument {other:?}"),
        }
    }
    if options.db.is_none() && !options.pipe {
        bail!("give --db PATH, --pipe, or both");
    }
    Ok(options)
}

fn search_request(query: &str, limit: usize) -> SearchRequest {
    SearchRequest {
        query: Some(query.to_owned()),
        fuzzy: true,
        rank: true,
        kind: "any".into(),
        limit: Some(limit),
        ..Default::default()
    }
}

/// Every prefix of every trace, in typing order.
fn keystrokes() -> Vec<String> {
    TRACES
        .iter()
        .flat_map(|trace| {
            trace
                .char_indices()
                .map(move |(at, character)| trace[..at + character.len_utf8()].to_owned())
        })
        .collect()
}

/// Times of each query over the counted rounds, and its last results.
#[derive(Default)]
struct Samples {
    times: BTreeMap<String, Vec<Duration>>,
    results: BTreeMap<String, Vec<Entry>>,
    incomplete: usize,
}

fn run(
    label: &str,
    options: &Options,
    mut search: impl FnMut(&SearchRequest) -> Result<(Vec<Entry>, bool)>,
) -> Result<Samples> {
    let keystrokes = keystrokes();
    let mut samples = Samples::default();
    for round in 0..=options.rounds {
        for query in &keystrokes {
            let request = search_request(query, options.limit);
            let started = Instant::now();
            let (entries, complete) = search(&request)?;
            let elapsed = started.elapsed();
            if round == 0 {
                continue;
            }
            if !complete {
                samples.incomplete += 1;
            }
            samples
                .times
                .entry(query.clone())
                .or_default()
                .push(elapsed);
            samples.results.insert(query.clone(), entries);
        }
    }
    report(label, options, &samples);
    Ok(samples)
}

fn percentile(sorted: &[Duration], fraction: f64) -> Duration {
    // Nearest rank.
    let rank = ((fraction * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1]
}

fn ms(duration: Duration) -> String {
    format!("{:.2}", duration.as_secs_f64() * 1000.0)
}

fn report(label: &str, options: &Options, samples: &Samples) {
    let searches: usize = samples.times.values().map(Vec::len).sum();
    println!(
        "\n== {label}: {searches} searches ({} queries x {} rounds), limit {}{}",
        samples.times.len(),
        options.rounds,
        options.limit,
        if samples.incomplete > 0 {
            format!(", {} replies marked incomplete", samples.incomplete)
        } else {
            String::new()
        }
    );
    println!(
        "{:>6} {:>8} {:>9} {:>9} {:>9} {:>9}",
        "length", "searches", "p50 ms", "p95 ms", "p99 ms", "max ms"
    );
    let mut all: Vec<Duration> = Vec::new();
    for &(low, high, name) in BUCKETS {
        let mut times: Vec<Duration> = samples
            .times
            .iter()
            .filter(|(query, _)| (low..=high).contains(&query.chars().count()))
            .flat_map(|(_, times)| times.iter().copied())
            .collect();
        if times.is_empty() {
            continue;
        }
        times.sort();
        println!(
            "{name:>6} {:>8} {:>9} {:>9} {:>9} {:>9}",
            times.len(),
            ms(percentile(&times, 0.50)),
            ms(percentile(&times, 0.95)),
            ms(percentile(&times, 0.99)),
            ms(*times.last().unwrap())
        );
        all.extend(times);
    }
    all.sort();
    println!(
        "{:>6} {:>8} {:>9} {:>9} {:>9} {:>9}",
        "all",
        all.len(),
        ms(percentile(&all, 0.50)),
        ms(percentile(&all, 0.95)),
        ms(percentile(&all, 0.99)),
        ms(*all.last().unwrap())
    );
    let mut slowest: Vec<(Duration, &String)> = samples
        .times
        .iter()
        .map(|(query, times)| {
            let mut times = times.clone();
            times.sort();
            (percentile(&times, 0.50), query)
        })
        .collect();
    slowest.sort_by_key(|&(time, _)| std::cmp::Reverse(time));
    let slowest: Vec<String> = slowest
        .iter()
        .take(8)
        .map(|(time, query)| format!("{query:?} {}", ms(*time)))
        .collect();
    println!("slowest medians (ms): {}", slowest.join(", "));
}

fn show_results(samples: &Samples) {
    println!("\n== best results of each full query");
    for trace in TRACES {
        let Some(entries) = samples.results.get(*trace) else {
            continue;
        };
        println!("{trace:?}:");
        for entry in entries.iter().take(3) {
            println!("    {}", entry.path);
        }
        if entries.is_empty() {
            println!("    (none)");
        }
    }
}

fn main() -> Result<()> {
    let options = options()?;
    let mut shown = None;
    if let Some(path) = &options.db {
        let started = Instant::now();
        let index = Store::open(path)?.load_index()?;
        println!(
            "loaded {} entries from {path} in {:.1} s",
            index.len(),
            started.elapsed().as_secs_f64()
        );
        let samples = run(
            "core (SearchIndex::search, in process)",
            &options,
            |request| Ok((index.search(request)?, true)),
        )?;
        shown = Some(samples);
    }
    if options.pipe {
        let samples =
            run(
                "round trip through the pipe",
                &options,
                |request| match compass_service::request(Request::Search(Box::new(
                    request.clone(),
                )))? {
                    Reply::Search(response) => Ok((response.entries, response.complete)),
                    Reply::Error(error) => bail!("{error}"),
                    _ => bail!("unexpected reply"),
                },
            )?;
        shown = Some(samples);
    }
    if let Some(samples) = shown {
        show_results(&samples);
    }
    Ok(())
}
