use anyhow::{bail, Result};
use chrono::NaiveDate;
use clap::Parser;
use compass_core::condition::code;
use compass_core::input::{self, Extensions, Kind};
use compass_core::{native, Condition, Entry, Response, SearchRequest};
use compass_service::{Reply, Request};
use std::io::{self, IsTerminal, Write};
use std::path::{Component, Path, PathBuf};

mod update_check;

const MANAGEMENT_HELP: &str = if cfg!(windows) {
    "Management (administrator terminal): compass service install [--no-start] | start | stop | uninstall [--purge]\n"
} else {
    ""
};

#[derive(Parser, Debug)]
#[command(
    name = "compass",
    version,
    about = "Fast indexed file search",
    after_help = format!("{MANAGEMENT_HELP}Status: compass status\nRebuild: compass index rebuild\nUse compass search <query> to search for a reserved command name.\nQuote wildcard patterns and comparisons in your shell.")
)]
struct Args {
    #[arg(
        help = "Words to find, each on its own and in any order (one quoted argument works too)"
    )]
    query: Vec<String>,
    #[arg(long)]
    path: Option<String>,
    #[arg(
        long,
        visible_alias = "in",
        help = "Only entries inside this folder; `~` is your home folder"
    )]
    under: Option<String>,
    #[arg(long, conflicts_with = "fuzzy")]
    exact: bool,
    #[arg(long, visible_alias = "case")]
    case_sensitive: bool,
    #[arg(
        long,
        conflicts_with = "no_fuzzy",
        help = "Tolerate typos. The default for ranked plain text, so needed only with --no-rank"
    )]
    fuzzy: bool,
    #[arg(long, help = "Match only the typed text, without typos")]
    no_fuzzy: bool,
    #[arg(
        long,
        help = "Match the query as one piece of text instead of word by word"
    )]
    no_multi_word: bool,
    #[arg(long, conflicts_with = "no_fuzzy", value_parser = clap::value_parser!(u8).range(0..=2))]
    max_edits: Option<u8>,
    #[arg(
        long = "type",
        visible_alias = "ext",
        value_delimiter = ',',
        value_name = "EXTENSIONS",
        help = "Extensions, comma-separated (pdf,docx; the dot is optional)"
    )]
    extensions: Vec<String>,
    #[arg(long, allow_hyphen_values = true)]
    size: Option<String>,
    #[arg(
        long,
        allow_hyphen_values = true,
        help = "A date comparison (>=2026-01-15), or today, yesterday, 7d, 2w, 3m"
    )]
    created: Option<String>,
    #[arg(long, allow_hyphen_values = true, help = "As --created")]
    modified: Option<String>,
    #[arg(
        long,
        default_value = "file",
        value_parser = parse_kind,
        help = "file, dir (or folder), any, or a category of files: app, image, video, audio, document, archive, code"
    )]
    kind: Kind,
    #[arg(
        long = "attr",
        visible_alias = "attributes",
        value_delimiter = ',',
        help = "hidden, system, readonly, archive, reparse, directory, comma-separated; `'!name'` for entries without it"
    )]
    attributes: Vec<String>,
    #[arg(long)]
    limit: Option<usize>,
    #[arg(
        long,
        conflicts_with = "no_rank",
        help = "Best matches first (the default): exact names, then prefixes, word starts and substrings, applications and shallow paths ahead of the rest"
    )]
    rank: bool,
    #[arg(
        long,
        help = "Results in index order, stopping at --limit; also turns the default fuzzy matching off"
    )]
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
            eprintln!("compass: {}", native::shown(&format!("{e:#}")));
            std::process::exit(2);
        }
    }
}

fn run() -> Result<i32> {
    let mut raw: Vec<String> = std::env::args_os()
        .map(|argument| native::typed(&argument).into_owned())
        .collect();
    match raw.get(1).map(String::as_str) {
        Some("service") => {
            let command = compass_service::parse_service_command(&raw[2..])?;
            for message in compass_service::manage_service(command)? {
                println!("{message}");
            }
            return Ok(0);
        }
        Some("status") => {
            if raw.len() != 2 {
                bail!("usage: compass status");
            }
            let update = update_check::start();
            let mut reply = compass_service::request(Request::Status)?;
            if let Reply::Status(status) = &mut reply {
                compass_service::settle_status(status);
            }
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
    let format = match (args.json, args.print0) {
        (true, _) => Format::Json,
        // A Windows console refuses what is not UTF-8.
        (_, true) => Format::Print0 {
            exact: !io::stdout().is_terminal(),
        },
        _ => Format::Lines,
    };
    let home = std::env::home_dir();
    let home = home.as_deref().map(|home| native::text(home.as_os_str()));
    let search = search_request(args, chrono::Local::now().date_naive(), home.as_deref())?;
    let response = match search.request {
        Some(request) => match compass_service::request(Request::Search(Box::new(request)))? {
            Reply::Search(mut response) => {
                compass_service::settle_search(&mut response);
                response
            }
            Reply::Error(e) => bail!("{e}"),
            _ => bail!("unexpected service response"),
        },
        None => Response::new(Vec::new()),
    };
    let response = with_note(response, search.note);
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    if let Err(e) = write_results(&mut stdout, &response, format) {
        if e.kind() != io::ErrorKind::BrokenPipe {
            return Err(e.into());
        }
    }
    let _ = write_warnings(&mut io::stderr().lock(), &response);
    Ok(exit_code(&response))
}

#[derive(Debug)]
struct Search {
    request: Option<SearchRequest>,
    note: Option<Condition>,
}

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
                absolute_folder(&path)
                    .map(|absolute| native::text(absolute.as_os_str()).into_owned())
                    .unwrap_or(path),
            )
        }
        None => None,
    };
    let category = args.kind.category;
    let extensions = input::extensions(category, &args.extensions);
    let note = extensions.condition(category, &args.extensions);
    let mut request = SearchRequest {
        query: (!args.query.is_empty()).then(|| args.query.join(" ")),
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
        multi_word: !args.no_multi_word,
        also: Vec::new(),
    };
    request.fuzzy = args.fuzzy || (!args.no_fuzzy && input::fuzzy_by_default(&request));
    compass_core::SearchIndex::new(Vec::new()).search(&request)?;
    Ok(Search {
        request: (extensions != Extensions::Disjoint).then_some(request),
        note,
    })
}

fn absolute_folder(typed: &str) -> io::Result<PathBuf> {
    let path = native::path(Path::new(typed));
    let read = std::path::absolute(&path)?;
    let is_misread = |part| match part {
        Component::Normal(name) => name.to_string_lossy().ends_with(['.', ' ']),
        Component::ParentDir => true,
        _ => false,
    };
    if !path.components().any(is_misread) {
        return Ok(read);
    }
    let is_start = |part: &Component| matches!(part, Component::Prefix(_) | Component::RootDir);
    let start: PathBuf = path.components().take_while(is_start).collect();
    let mut folder = if start.as_os_str().is_empty() {
        std::env::current_dir()?
    } else {
        std::path::absolute(start)?
    };
    for part in path.components().skip_while(is_start) {
        match part {
            Component::ParentDir => {
                folder.pop();
            }
            Component::Normal(name) => {
                // Pushed as a path, a name such as `D:x` would replace the folder.
                folder.push("");
                folder.as_mut_os_string().push(name);
            }
            _ => {}
        }
    }
    Ok(folder)
}

fn status_output(reply: Reply, update: Option<Condition>) -> Result<String> {
    match reply {
        Reply::Status(mut status) => {
            if let Some(update) = update {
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

fn rebuild_output(reply: Reply) -> Result<&'static str> {
    match reply {
        Reply::Ack => Ok("Rebuild started; `compass status` shows its progress."),
        Reply::Error(error) => bail!("{error}"),
        _ => bail!("the service sent an unexpected reply to a rebuild request"),
    }
}

fn with_note(mut response: Response, note: Option<Condition>) -> Response {
    if let Some(note) = note {
        // Converted first, so a service that predates conditions keeps its warnings as conditions.
        response.conditions = response.conditions();
        response.warnings.push(note.message.clone());
        response.conditions.push(note);
    }
    response
}

fn parse_kind(value: &str) -> Result<Kind, String> {
    input::parse_kind(value).map_err(|error| error.to_string())
}

#[derive(Clone, Copy)]
enum Format {
    Lines,
    Print0 { exact: bool },
    Json,
}

fn write_results(out: &mut impl Write, response: &Response, format: Format) -> io::Result<()> {
    if matches!(format, Format::Json) {
        serde_json::to_writer(&mut *out, response)?;
        writeln!(out)?;
        return out.flush();
    }
    for Entry { path, .. } in &response.entries {
        match format {
            Format::Print0 { exact: true } => {
                let native = native::path(Path::new(path));
                out.write_all(native.as_os_str().as_encoded_bytes())?;
                out.write_all(b"\0")?;
            }
            Format::Print0 { exact: false } => write!(out, "{}\0", native::shown(path))?,
            _ => writeln!(
                out,
                "{}",
                native::shown(path)
                    .replace('\n', "\\n")
                    .replace('\r', "\\r")
                    .replace('\x1b', "\\x1b")
            )?,
        }
    }
    out.flush()
}

fn write_warnings(err: &mut impl Write, response: &Response) -> io::Result<()> {
    for warning in &response.warnings {
        writeln!(err, "compass: {}", native::shown(warning))?;
    }
    let says_so = |condition: &Condition| {
        [
            code::INDEX_LOADING,
            code::INDEX_REPLAYING,
            code::INDEX_METADATA_PENDING,
        ]
        .contains(&condition.code.as_str())
    };
    if response.indexing && !response.conditions.iter().any(says_so) {
        writeln!(
            err,
            "compass: the index is still being built or updated; some files may be missing"
        )?;
    }
    Ok(())
}

fn exit_code(response: &Response) -> i32 {
    if !response.complete {
        3
    } else if response.entries.is_empty() {
        1
    } else {
        0
    }
}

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
