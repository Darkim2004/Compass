use anyhow::{bail, Context, Result};
use compass_core::{Entry, SearchIndex, SearchRequest, Store};
use compass_service::{Reply, Request};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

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
    "*.pdf",
    "*.docx",
    "report*",
];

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
    limit: Option<usize>,
    dump: Option<String>,
    multi_word: bool,
    rank: bool,
    fuzzy: bool,
    queries: Option<Vec<String>>,
    also: usize,
    also_paths: Vec<String>,
}

fn options() -> Result<Options> {
    let mut options = Options {
        db: None,
        pipe: false,
        rounds: 10,
        limit: Some(50),
        dump: None,
        multi_word: true,
        rank: true,
        fuzzy: false,
        queries: None,
        also: 0,
        also_paths: Vec::new(),
    };
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--db" => options.db = Some(arguments.next().context("--db needs a path")?),
            "--pipe" => options.pipe = true,
            "--rounds" => options.rounds = arguments.next().context("--rounds needs N")?.parse()?,
            "--limit" => {
                options.limit = Some(arguments.next().context("--limit needs N")?.parse()?);
            }
            "--no-limit" => options.limit = None,
            "--dump" => options.dump = Some(arguments.next().context("--dump needs a path")?),
            "--no-multi-word" => options.multi_word = false,
            "--no-rank" => options.rank = false,
            "--fuzzy" => options.fuzzy = true,
            "--queries" => {
                let list = arguments.next().context("--queries needs a,b,c")?;
                options.queries = Some(list.split(',').map(str::to_owned).collect());
            }
            "--also" => options.also = arguments.next().context("--also needs N")?.parse()?,
            other => bail!("unknown argument {other:?}"),
        }
    }
    if options.db.is_none() && !options.pipe {
        bail!("give --db PATH, --pipe, or both");
    }
    Ok(options)
}

fn search_request(query: &str, options: &Options) -> SearchRequest {
    let mut request = SearchRequest {
        query: Some(query.to_owned()),
        rank: options.rank,
        kind: "any".into(),
        limit: options.limit,
        multi_word: options.multi_word,
        ..Default::default()
    };
    request.fuzzy = options.fuzzy || compass_core::input::fuzzy_by_default(&request);
    request.also = options.also_paths.clone();
    request
}

fn keystrokes(options: &Options) -> Vec<String> {
    if let Some(queries) = &options.queries {
        return queries.clone();
    }
    TRACES
        .iter()
        .flat_map(|trace| {
            trace
                .char_indices()
                .map(move |(at, character)| trace[..at + character.len_utf8()].to_owned())
        })
        .collect()
}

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
    let keystrokes = keystrokes(options);
    let mut samples = Samples::default();
    for round in 0..=options.rounds {
        for query in &keystrokes {
            let request = search_request(query, options);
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
    let rank = ((fraction * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1]
}

fn ms(duration: Duration) -> String {
    format!("{:.2}", duration.as_secs_f64() * 1000.0)
}

fn report(label: &str, options: &Options, samples: &Samples) {
    let searches: usize = samples.times.values().map(Vec::len).sum();
    println!(
        "\n== {label}: {searches} searches ({} queries x {} rounds), limit {}, {}{}{}",
        samples.times.len(),
        options.rounds,
        options
            .limit
            .map_or("none".to_owned(), |limit| limit.to_string()),
        if options.rank { "ranked" } else { "unranked" },
        if options.multi_word {
            ""
        } else {
            ", no multi-word"
        },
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
    let wildcard = |query: &str| query.contains(['*', '?', '[', '{']);
    let several = |query: &str| !wildcard(query) && query.split_whitespace().count() > 1;
    enum Row {
        Length(usize, usize),
        Glob,
        Words,
    }
    let rows = BUCKETS
        .iter()
        .map(|&(low, high, name)| (Row::Length(low, high), name))
        .chain([(Row::Glob, "glob"), (Row::Words, "words")]);
    for (row, name) in rows {
        let mut times: Vec<Duration> = samples
            .times
            .iter()
            .filter(|(query, _)| match row {
                Row::Length(low, high) => {
                    !wildcard(query) && (low..=high).contains(&query.chars().count())
                }
                Row::Glob => wildcard(query),
                Row::Words => several(query),
            })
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
        if !matches!(row, Row::Words) {
            all.extend(times);
        }
    }
    if options.queries.is_some() {
        for (query, times) in &samples.times {
            let mut times = times.clone();
            times.sort();
            println!(
                "{query:?}: p50 {} ms, p95 {} ms, max {} ms, {} results",
                ms(percentile(&times, 0.50)),
                ms(percentile(&times, 0.95)),
                ms(*times.last().unwrap()),
                samples.results.get(query).map_or(0, Vec::len)
            );
        }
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

fn dump(path: &str, samples: &Samples) -> Result<()> {
    let mut text = String::new();
    for (query, entries) in &samples.results {
        text.push_str(&format!("== {query:?}\n"));
        for entry in entries {
            text.push_str(&entry.path);
            text.push('\n');
        }
    }
    std::fs::write(path, text).with_context(|| format!("cannot write {path}"))
}

fn spread_paths(index: &SearchIndex, count: usize) -> Result<Vec<String>> {
    const SPREAD: usize = 20;
    if count == 0 {
        return Ok(Vec::new());
    }
    let request = SearchRequest {
        query: Some("e".into()),
        kind: "any".into(),
        limit: Some(count * SPREAD),
        ..Default::default()
    };
    Ok(index
        .search(&request)?
        .into_iter()
        .step_by(SPREAD)
        .take(count)
        .map(|entry| entry.path)
        .collect())
}

fn main() -> Result<()> {
    let mut options = options()?;
    let mut shown = None;
    if let Some(path) = options.db.clone() {
        let started = Instant::now();
        let index = Store::open(&path)?.load_index()?;
        println!(
            "loaded {} entries from {path} in {:.1} s",
            index.len(),
            started.elapsed().as_secs_f64()
        );
        options.also_paths = spread_paths(&index, options.also)?;
        let label = format!(
            "core (SearchIndex::find, in process, {} paths in also, {} bytes of JSON)",
            options.also_paths.len(),
            serde_json::to_string(&options.also_paths)?.len()
        );
        let samples = run(&label, &options, |request| {
            Ok((index.find(request)?.entries, true))
        })?;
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
        if let Some(path) = &options.dump {
            dump(path, &samples)?;
        }
    }
    Ok(())
}
