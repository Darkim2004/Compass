use anyhow::{bail, Result};
use clap::Parser;
use compass_core::{Response, SearchRequest};
use compass_service::{Reply, Request};
use std::io::{self, Write};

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
    #[arg(long)]
    under: Option<String>,
    #[arg(long, conflicts_with = "fuzzy")]
    exact: bool,
    #[arg(long)]
    case_sensitive: bool,
    #[arg(long)]
    fuzzy: bool,
    #[arg(long, requires="fuzzy", value_parser=clap::value_parser!(u8).range(0..=2))]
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
    #[arg(long, allow_hyphen_values = true)]
    created: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    modified: Option<String>,
    /// Files, folders or both.
    #[arg(long, default_value = "file", value_parser = ["file", "dir", "any"])]
    kind: String,
    #[arg(long = "attr", value_delimiter = ',')]
    attributes: Vec<String>,
    #[arg(long)]
    limit: Option<usize>,
    /// Best matches first: exact names, then prefixes, word starts and
    /// substrings, applications and shallow paths ahead of the rest. With
    /// --fuzzy, names containing the query match too.
    #[arg(long)]
    rank: bool,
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
            match compass_service::request(Request::Status)? {
                Reply::Error(error) => bail!("{error}"),
                reply => println!("{}", serde_json::to_string_pretty(&reply)?),
            }
            return Ok(0);
        }
        Some("index") => {
            if raw.len() != 3 || raw[2] != "rebuild" {
                bail!("usage: compass index rebuild");
            }
            match compass_service::request(Request::Rebuild)? {
                Reply::Error(e) => bail!("{e}"),
                response => println!("{}", serde_json::to_string_pretty(&response)?),
            }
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
    check_extensions(&args.extensions)?;
    let req = SearchRequest {
        query: args.query,
        path: args.path,
        under: args.under.map(|path| {
            std::path::absolute(&path)
                .map(|absolute| absolute.to_string_lossy().into_owned())
                .unwrap_or(path)
        }),
        exact: args.exact,
        case_sensitive: args.case_sensitive,
        fuzzy: args.fuzzy,
        max_edits: args.max_edits.map(usize::from),
        extensions: args.extensions,
        size: args.size,
        created: args.created,
        modified: args.modified,
        kind: args.kind,
        attributes: args.attributes,
        limit: args.limit,
        rank: args.rank,
    };
    compass_core::SearchIndex::new(Vec::new()).search(&req)?;
    let response = match compass_service::request(Request::Search(Box::new(req)))? {
        Reply::Search(response) => response,
        Reply::Error(e) => bail!("{e}"),
        _ => bail!("unexpected service response"),
    };
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    if let Err(e) = write_results(&mut stdout, &response, args.json, args.print0) {
        if e.kind() != io::ErrorKind::BrokenPipe {
            return Err(e.into());
        }
    }
    let _ = write_warnings(&mut io::stderr().lock(), &response);
    Ok(exit_code(&response))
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
mod tests {
    use super::*;

    fn parse(arguments: &[&str]) -> Args {
        Args::try_parse_from(std::iter::once("compass").chain(arguments.iter().copied())).unwrap()
    }

    #[test]
    fn type_takes_extensions_and_ext_is_an_alias() {
        assert_eq!(
            parse(&["x", "--type", "pdf,docx"]).extensions,
            ["pdf", "docx"]
        );
        assert_eq!(parse(&["x", "--ext", "pdf"]).extensions, ["pdf"]);
        assert_eq!(
            parse(&["x", "--type", "pdf", "--ext", "md"]).extensions,
            ["pdf", "md"]
        );
        assert!(check_extensions(&parse(&["x", "--type", "pdf"]).extensions).is_ok());
    }

    #[test]
    fn kind_takes_the_kind_and_defaults_to_files() {
        assert_eq!(parse(&["x"]).kind, "file");
        assert_eq!(parse(&["x", "--kind", "dir"]).kind, "dir");
        assert_eq!(parse(&["x", "--kind", "any"]).kind, "any");
        assert!(Args::try_parse_from(["compass", "x", "--kind", "pdf"]).is_err());
    }

    #[test]
    fn the_old_type_values_are_refused_with_a_hint() {
        for kind in ["file", "dir", "any"] {
            let error = check_extensions(&parse(&["x", "--type", kind]).extensions)
                .unwrap_err()
                .to_string();
            assert!(error.contains(&format!("--kind {kind}")), "{error}");
        }
        assert!(check_extensions(&parse(&["x", "--type", ".dir"]).extensions).is_ok());
        assert!(check_extensions(&parse(&["x", "--type", "dir,pdf"]).extensions).is_ok());
    }

    #[test]
    fn json_carries_the_conditions_and_text_and_exit_codes_are_unchanged() {
        use compass_core::condition::code;
        use compass_core::Condition;

        let entry = |path: &str| compass_core::Entry {
            path: path.into(),
            name: path.rsplit('\\').next().unwrap().into(),
            size: Some(1),
            created: None,
            modified: None,
            is_dir: false,
            attributes: 0,
        };
        let response = Response {
            entries: vec![entry("C:\\w\\a.txt")],
            complete: false,
            warnings: vec!["cannot scan C:\\w\\private: Access is denied".into()],
            indexing: false,
            conditions: vec![Condition::warning(
                code::SCAN_ACCESS_DENIED,
                "cannot scan C:\\w\\private: Access is denied",
            )
            .with_path("C:\\w\\private")],
        };

        let mut json = Vec::new();
        write_results(&mut json, &response, true, false).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&json).unwrap();
        assert_eq!(value["conditions"][0]["code"], "scan.access_denied");
        assert_eq!(value["conditions"][0]["severity"], "warning");
        assert_eq!(value["warnings"][0], response.warnings[0]);

        let mut text = Vec::new();
        write_results(&mut text, &response, false, false).unwrap();
        assert_eq!(String::from_utf8(text).unwrap(), "C:\\w\\a.txt\n");
        let mut err = Vec::new();
        write_warnings(&mut err, &response).unwrap();
        assert_eq!(
            String::from_utf8(err).unwrap(),
            "compass: cannot scan C:\\w\\private: Access is denied\n"
        );

        assert_eq!(exit_code(&response), 3);
        let complete = Response {
            complete: true,
            ..response.clone()
        };
        assert_eq!(exit_code(&complete), 0);
        let empty = Response {
            entries: Vec::new(),
            ..complete
        };
        assert_eq!(exit_code(&empty), 1);
    }
}
