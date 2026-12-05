use anyhow::{bail, Result};
use chrono::NaiveDate;
use clap::Parser;
use compass_core::input::{self, Extensions, Kind};
use compass_core::{Condition, Response, SearchRequest};
use compass_service::{Reply, Request};
use std::io::{self, Write};

mod update_check;

#[derive(Parser, Debug)]
#[command(
    name = "compass",
    version,
    about = "Fast indexed file search for Windows",
    after_help = "Management (administrator terminal): compass service install [--no-start] | start | stop | uninstall [--purge]\nStatus: compass status\nRebuild: compass index rebuild\nUse compass search <query> to search for a reserved command name.\nQuote wildcard patterns and comparisons in PowerShell."
)]
struct Args {
    query: Option<String>,
    #[arg(long)]
    path: Option<String>,
    /// Only entries inside this folder; `~` is your profile folder.
    #[arg(long, visible_alias = "in")]
    under: Option<String>,
    #[arg(long, conflicts_with = "fuzzy")]
    exact: bool,
    #[arg(long, visible_alias = "case")]
    case_sensitive: bool,
    /// Tolerate typos. The default for ranked plain text, so needed only
    /// with --no-rank.
    #[arg(long, conflicts_with = "no_fuzzy")]
    fuzzy: bool,
    /// Match only the typed text, without typos.
    #[arg(long)]
    no_fuzzy: bool,
    #[arg(long, conflicts_with = "no_fuzzy", value_parser = clap::value_parser!(u8).range(0..=2))]
    max_edits: Option<u8>,
    // Until 2026-11-14 `--type` took the kind (now `--kind`) and only `--ext`
    // took extensions; `--ext` stays as an alias.
    /// Extensions, comma-separated (pdf,docx; the dot is optional).
    #[arg(
        long = "type",
        visible_alias = "ext",
        value_delimiter = ',',
        value_name = "EXTENSIONS"
    )]
    extensions: Vec<String>,
    #[arg(long, allow_hyphen_values = true)]
    size: Option<String>,
    /// A date comparison (>=2026-01-15), or today, yesterday, 7d, 2w, 3m.
    #[arg(long, allow_hyphen_values = true)]
    created: Option<String>,
    /// As --created.
    #[arg(long, allow_hyphen_values = true)]
    modified: Option<String>,
    /// file, dir (or folder), any, or a category of files: app, image,
    /// video, audio, document, archive, code.
    #[arg(long, default_value = "file", value_parser = parse_kind)]
    kind: Kind,
    #[arg(long = "attr", visible_alias = "attributes", value_delimiter = ',')]
    attributes: Vec<String>,
    #[arg(long)]
    limit: Option<usize>,
    /// Best matches first (the default): exact names, then prefixes, word
    /// starts and substrings, applications and shallow paths ahead of the
    /// rest.
    #[arg(long, conflicts_with = "no_rank")]
    rank: bool,
    /// Results in index order, stopping at --limit; also turns the default
    /// fuzzy matching off.
    #[arg(long)]
    no_rank: bool,
    #[arg(long, conflicts_with = "print0")]
    json: bool,
    #[arg(long)]
    print0: bool,
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("compass: {e:#}");
            std::process::exit(2);
        }
    }
}

fn run() -> Result<i32> {
    let mut raw: Vec<_> = std::env::args_os().collect();
    match raw.get(1).and_then(|s| s.to_str()) {
        Some("service") => {
            let args: Vec<String> = raw[2..]
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            let command = compass_service::parse_service_command(&args)?;
            for message in compass_service::manage_service(command)? {
                println!("{message}");
            }
            return Ok(0);
        }
        Some("status") => {
            if raw.len() != 2 {
                bail!("usage: compass status");
            }
            // Read the update feed while the service answers.
            let update = update_check::start();
            let reply = compass_service::request(Request::Status)?;
            println!("{}", status_output(reply, update.finish())?);
            return Ok(0);
        }
        Some("index") => {
            if raw.len() != 3 || raw[2] != "rebuild" {
                bail!("usage: compass index rebuild");
            }
            println!(
                "{}",
                rebuild_output(compass_service::request(Request::Rebuild)?)?
            );
            return Ok(0);
        }
        Some("search") => {
            raw.remove(1);
        }
        _ => {}
    }
    if raw.len() == 1 {
        use clap::CommandFactory;
        Args::command().print_help()?;
        println!();
        return Ok(0);
    }
    let args = Args::parse_from(raw);
    let (json, print0) = (args.json, args.print0);
    let home = std::env::home_dir();
    let search = search_request(
        args,
        chrono::Local::now().date_naive(),
        home.as_deref().and_then(|home| home.to_str()),
    )?;
    let response = match search.request {
        Some(request) => match compass_service::request(Request::Search(Box::new(request)))? {
            Reply::Search(response) => response,
            Reply::Error(e) => bail!("{e}"),
            _ => bail!("unexpected service response"),
        },
        // The filters exclude each other: certainly no match, and nothing
        // to ask the service.
        None => Response::new(Vec::new()),
    };
    let response = with_note(response, search.note);
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    if let Err(e) = write_results(&mut stdout, &response, json, print0) {
        if e.kind() != io::ErrorKind::BrokenPipe {
            return Err(e.into());
        }
    }
    let _ = write_warnings(&mut io::stderr().lock(), &response);
    Ok(exit_code(&response))
}

/// A search as the arguments ask for it.
#[derive(Debug)]
struct Search {
    /// Validated; `None` when the filters exclude each other, so that
    /// nothing can match and no request is sent.
    request: Option<SearchRequest>,
    /// What to report about the filters (`query.extensions_excluded`).
    note: Option<Condition>,
}

/// The request for `args`, with the values both clients share resolved
/// (`compass_core::input`) and the CLI's defaults applied: ranked, and
/// fuzzy where fuzzy applies. Validated as the service would, so a mistake
/// is reported without contacting it. `today` and the profile folder `home`
/// are passed in for the tests.
fn search_request(args: Args, today: NaiveDate, home: Option<&str>) -> Result<Search> {
    check_extensions(&args.extensions)?;
    let resolve_date = |value: Option<String>| {
        value
            .map(|value| input::resolve_date(&value, today))
            .transpose()
    };
    let under = match args.under {
        Some(path) => {
            let path = input::expand_home(&path, home)?;
            Some(
                std::path::absolute(&path)
                    .map(|absolute| absolute.to_string_lossy().into_owned())
                    .unwrap_or(path),
            )
        }
        None => None,
    };
    let category = args.kind.category;
    let extensions = input::extensions(category, &args.extensions);
    let note = extensions.condition(category, &args.extensions);
    let mut request = SearchRequest {
        query: args.query,
        path: args.path,
        under,
        exact: args.exact,
        case_sensitive: args.case_sensitive,
        fuzzy: false,
        max_edits: args.max_edits.map(usize::from),
        extensions: match &extensions {
            Extensions::Filter { extensions, .. } => extensions.clone(),
            // Only to validate the rest: this request is never sent.
            Extensions::Disjoint => args.extensions,
        },
        size: args.size,
        created: resolve_date(args.created)?,
        modified: resolve_date(args.modified)?,
        kind: args.kind.kind.to_owned(),
        attributes: args.attributes,
        limit: args.limit,
        rank: !args.no_rank,
    };
    request.fuzzy = args.fuzzy || (!args.no_fuzzy && input::fuzzy_by_default(&request));
    compass_core::SearchIndex::new(Vec::new()).search(&request)?;
    Ok(Search {
        request: (extensions != Extensions::Disjoint).then_some(request),
        note,
    })
}

/// `response` with the CLI's own note added to its conditions and, for the
/// stderr lines, its warnings.
/// What `compass status` prints: the status object itself (README, "Checking
/// index status"), not the reply that carries it, with the CLI's note about
/// a newer version (`update.available`, info) among its conditions.
fn status_output(reply: Reply, update: Option<Condition>) -> Result<String> {
    match reply {
        Reply::Status(mut status) => {
            if let Some(update) = update {
                // Converted first, so the warnings of a service that
                // predates conditions are kept as conditions.
                status.conditions = compass_core::condition::conditions_or_legacy(
                    &status.conditions,
                    &status.warnings,
                );
                status.conditions.push(update);
            }
            Ok(serde_json::to_string_pretty(&status)?)
        }
        Reply::Error(error) => bail!("{error}"),
        _ => bail!("the service sent an unexpected reply to a status request"),
    }
}

/// What `compass index rebuild` prints once the service has accepted it.
fn rebuild_output(reply: Reply) -> Result<&'static str> {
    match reply {
        Reply::Ack => Ok("Rebuild started; `compass status` shows its progress."),
        Reply::Error(error) => bail!("{error}"),
        _ => bail!("the service sent an unexpected reply to a rebuild request"),
    }
}

fn with_note(mut response: Response, note: Option<Condition>) -> Response {
    if let Some(note) = note {
        // Converted first, so a reply from a service that predates
        // conditions keeps its warnings as conditions.
        response.conditions = response.conditions();
        response.warnings.push(note.message.clone());
        response.conditions.push(note);
    }
    response
}

fn parse_kind(value: &str) -> Result<Kind, String> {
    input::parse_kind(value).map_err(|error| error.to_string())
}

/// The results on stdout: the whole reply as JSON (its `conditions`
/// included), or one path per line.
fn write_results(
    out: &mut impl Write,
    response: &Response,
    json: bool,
    print0: bool,
) -> io::Result<()> {
    if json {
        serde_json::to_writer(&mut *out, response)?;
        writeln!(out)?;
    } else {
        for entry in &response.entries {
            if print0 {
                write!(out, "{}\0", entry.path)?;
            } else {
                writeln!(
                    out,
                    "{}",
                    entry
                        .path
                        .replace('\n', "\\n")
                        .replace('\r', "\\r")
                        .replace('\x1b', "\\x1b")
                )?;
            }
        }
    }
    out.flush()
}

/// Each warning as `compass: <message>` on stderr, as before conditions.
fn write_warnings(err: &mut impl Write, response: &Response) -> io::Result<()> {
    for warning in &response.warnings {
        writeln!(err, "compass: {warning}")?;
    }
    Ok(())
}

/// See the README: 3 for an incomplete reply, 1 for no match, 0 otherwise.
fn exit_code(response: &Response) -> i32 {
    if !response.complete {
        3
    } else if response.entries.is_empty() {
        1
    } else {
        0
    }
}

/// Refuse a kind given where extensions now go: `--type` took `file`, `dir`
/// or `any` until 2026-11-14, and silently searching for files with those
/// extensions would hide the change. `--type .dir` still asks for the
/// extension.
fn check_extensions(extensions: &[String]) -> Result<()> {
    if !extensions.is_empty()
        && extensions
            .iter()
            .all(|extension| matches!(extension.as_str(), "file" | "dir" | "any"))
    {
        bail!(
            "--type now takes extensions; for files, folders or both use --kind {} \
             (for the extension itself, write --type .{})",
            extensions[0],
            extensions[0]
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
