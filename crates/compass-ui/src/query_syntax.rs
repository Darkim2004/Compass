//! Flags typed in the search bar (issue #60): `report :type pdf :in ~\Work`.
//!
//! A flag is `:name` or, for CLI muscle memory, `--name`; the CLI's names and
//! the bar's short names are aliases of each other. A value flag takes the
//! next word or a quoted value (`:in "C:\My Files"`); a switch takes none.
//! Everything else is the query. What a value means (kinds and categories,
//! relative dates, `~`) is `compass_core::input`'s, as in the CLI; this
//! module only reads the text.
//!
//! The rules, from the reviews recorded in #22:
//! - a word is a flag only if its name is known. An unquoted word that is an
//!   unfinished prefix of a known name (`:typ`, `--ty`, `:`) is a draft
//!   flag; any other word is text (`C:\x`, `:)`). Quoting makes anything
//!   text (`":type"`);
//! - a quoted word right after a value flag is its value, anywhere else it is
//!   text; backslashes are literal everywhere, with no escapes;
//! - `:type` and `:attributes` given twice combine; for any other flag the
//!   last one wins and a note says so;
//! - `:exact` wins over fuzzy;
//! - a draft (a name still being typed, a value flag without its value, or a
//!   value not yet valid while it is the word being typed) is left out of the
//!   request, so the search runs on the rest. It becomes an error once the
//!   word is finished (white space follows it) or the text is `settled` (the
//!   user paused). A value flag without a value stays a quiet draft.

use crate::search::is_file_search;
use chrono::NaiveDate;
use compass_core::condition::code;
use compass_core::input::{self, Category, Extensions, Kind};
use compass_core::{Condition, SearchIndex, SearchRequest};
use serde::Serialize;
use std::ops::Range;

/// What a flag sets in the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    Type,
    Kind,
    In,
    Path,
    Exact,
    Case,
    Fuzzy,
    NoFuzzy,
    Size,
    Created,
    Modified,
    Attributes,
}

/// A flag's names, the bar's first. Their order is the order flag names are
/// completed in.
pub struct FlagSpec {
    pub field: Field,
    pub names: &'static [&'static str],
    /// A value flag; otherwise a switch.
    pub value: bool,
}

pub const FLAGS: &[FlagSpec] = &[
    FlagSpec {
        field: Field::Type,
        names: &["type", "ext"],
        value: true,
    },
    FlagSpec {
        field: Field::Kind,
        names: &["kind"],
        value: true,
    },
    FlagSpec {
        field: Field::In,
        names: &["in", "under"],
        value: true,
    },
    FlagSpec {
        field: Field::Path,
        names: &["path"],
        value: true,
    },
    FlagSpec {
        field: Field::Exact,
        names: &["exact"],
        value: false,
    },
    FlagSpec {
        field: Field::Case,
        names: &["case", "case-sensitive"],
        value: false,
    },
    FlagSpec {
        field: Field::Fuzzy,
        names: &["fuzzy"],
        value: false,
    },
    FlagSpec {
        field: Field::NoFuzzy,
        names: &["no-fuzzy"],
        value: false,
    },
    FlagSpec {
        field: Field::Size,
        names: &["size"],
        value: true,
    },
    FlagSpec {
        field: Field::Created,
        names: &["created"],
        value: true,
    },
    FlagSpec {
        field: Field::Modified,
        names: &["modified"],
        value: true,
    },
    FlagSpec {
        field: Field::Attributes,
        names: &["attributes", "attr"],
        value: true,
    },
];

impl Field {
    pub fn spec(self) -> &'static FlagSpec {
        FLAGS
            .iter()
            .find(|spec| spec.field == self)
            .expect("every field has a flag")
    }

    /// The bar's name, `:type`.
    pub fn flag(self) -> String {
        format!(":{}", self.spec().names[0])
    }
}

/// What the parse needs from outside: passed in, so it reads neither the
/// clock nor the environment.
#[derive(Clone, Copy, Debug)]
pub struct Context<'a> {
    pub today: NaiveDate,
    /// The profile folder, for `~`.
    pub home: Option<&'a str>,
    /// The `fuzzy` setting.
    pub fuzzy: bool,
    pub limit: usize,
}

/// What the typed text asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Nothing to search for: no query and no filter.
    Nothing,
    /// A request that passes the core's validation, and whether the
    /// catalog's apps are merged into its rows (issue #64).
    Search {
        request: Box<SearchRequest>,
        apps: bool,
    },
    /// The filters exclude each other: no rows, and no request (never
    /// `extensions: []`, which means any extension). A note says why.
    NoMatch,
    /// A value or a combination the core refuses: the message for the
    /// muted row. Nothing is sent.
    Invalid(String),
}

/// A flag as typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flag {
    /// `None` for a name still being typed (`:typ`).
    pub field: Option<Field>,
    /// From the flag's name to the end of its value, in bytes of the text.
    pub span: Range<usize>,
    /// The flag as a chip keeps it: the bar's name, and the value quoted
    /// only where it must be. Parsed again it is the same flag.
    pub chip: String,
    /// White space follows it: the user has typed past it.
    pub finished: bool,
    /// Left out of the request (see the module's comment).
    pub draft: bool,
    /// What is wrong with a draft, shown once it is finished or settled.
    pub problem: Option<String>,
    /// The value as typed, without its quotes.
    pub value: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed {
    pub plan: Plan,
    pub flags: Vec<Flag>,
    /// Info notes for the page: a repeated flag, or types a category left
    /// out (`query.extensions_excluded`).
    pub notes: Vec<Condition>,
}

/// One word of the text.
#[derive(Clone, Debug)]
struct Token {
    /// The word as typed, quotes included.
    span: Range<usize>,
    /// The word without its quotes.
    content: Range<usize>,
    quoted: bool,
    /// A quote still open: it runs to the end of the text.
    open: bool,
}

/// The words of `text`, split at white space. A word that starts with `"`
/// runs to the next `"` (or to the end of the text while it is open) and
/// ends there, whatever follows.
fn tokenize(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some(&(start, character)) = chars.peek() {
        if character.is_whitespace() {
            chars.next();
            continue;
        }
        if character == '"' {
            chars.next();
            let close = chars.find(|&(_, character)| character == '"');
            let (content_end, end) = match close {
                Some((at, _)) => (at, at + 1),
                None => (text.len(), text.len()),
            };
            tokens.push(Token {
                span: start..end,
                content: start + 1..content_end,
                quoted: true,
                open: close.is_none(),
            });
            continue;
        }
        let mut end = text.len();
        while let Some(&(at, character)) = chars.peek() {
            if character.is_whitespace() {
                end = at;
                break;
            }
            chars.next();
        }
        tokens.push(Token {
            span: start..end,
            content: start..end,
            quoted: false,
            open: false,
        });
    }
    tokens
}

/// What an unquoted word is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Word {
    Flag(Field),
    /// An unfinished prefix of a known name.
    Draft,
    Text,
}

/// The name after `:` or `--`, if the word has either.
pub fn flag_name(word: &str) -> Option<(&'static str, &str)> {
    word.strip_prefix("--")
        .map(|name| ("--", name))
        .or_else(|| word.strip_prefix(':').map(|name| (":", name)))
}

pub fn classify(word: &str) -> Word {
    let Some((_, name)) = flag_name(word) else {
        return Word::Text;
    };
    let names = || FLAGS.iter().flat_map(|spec| spec.names.iter());
    if let Some(spec) = FLAGS.iter().find(|spec| {
        spec.names
            .iter()
            .any(|known| known.eq_ignore_ascii_case(name))
    }) {
        return Word::Flag(spec.field);
    }
    if names().any(|known| starts_with_ignore_case(known, name)) {
        Word::Draft
    } else {
        Word::Text
    }
}

pub fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.is_char_boundary(prefix.len())
        && text[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// `value` as a chip writes it: quoted when, bare, it would not read back as
/// one value (white space, nothing at all, or a word that is a flag).
fn quote_if_needed(value: &str) -> String {
    let bare = !value.is_empty()
        && !value.chars().any(char::is_whitespace)
        && !value.starts_with('"')
        && classify(value) == Word::Text;
    if bare {
        value.to_owned()
    } else {
        format!("\"{value}\"")
    }
}

/// The values the flags set, the last one of each where only one counts.
#[derive(Default)]
struct Values {
    types: Vec<String>,
    kind: Option<Kind>,
    under: Option<String>,
    path: Option<String>,
    exact: bool,
    case: bool,
    fuzzy: Option<bool>,
    size: Option<String>,
    created: Option<String>,
    modified: Option<String>,
    attributes: Vec<String>,
}

/// A value flag's value checked on its own: what the request gets, or the
/// message. The whole request is validated again afterwards, for what only
/// a combination can get wrong.
fn check(field: Field, value: &str, context: &Context) -> Result<String, String> {
    let flag = field.flag();
    let alone = |request: SearchRequest| {
        SearchIndex::new(Vec::new())
            .search(&request)
            .map(|_| ())
            .map_err(|error| format!("{flag} {value}: {error:#}"))
    };
    let list = || -> Vec<String> {
        value
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect()
    };
    match field {
        Field::Type | Field::Attributes => {
            let items = list();
            if items.is_empty() {
                return Err(format!("{flag} needs a value"));
            }
            if field == Field::Attributes {
                alone(SearchRequest {
                    attributes: items,
                    ..SearchRequest::default()
                })?;
            }
            Ok(value.to_owned())
        }
        Field::Kind => input::parse_kind(value)
            .map(|_| value.to_owned())
            .map_err(|error| format!("{flag} {value}: {error:#}")),
        Field::In => {
            let path = input::expand_home(value, context.home)
                .map_err(|error| format!("{flag} {value}: {error:#}"))?;
            absolute_folder(&path).ok_or_else(|| {
                format!("{flag} takes a full folder path, such as C:\\Work or ~\\Work")
            })
        }
        Field::Path => alone(SearchRequest {
            path: Some(value.to_owned()),
            ..SearchRequest::default()
        })
        .map(|()| value.to_owned()),
        Field::Size => alone(SearchRequest {
            size: Some(value.to_owned()),
            ..SearchRequest::default()
        })
        .map(|()| value.to_owned()),
        Field::Created | Field::Modified => {
            let date = input::resolve_date(value, context.today)
                .map_err(|error| format!("{flag} {value}: {error:#}"))?;
            alone(SearchRequest {
                modified: Some(date.clone()),
                ..SearchRequest::default()
            })?;
            Ok(date)
        }
        Field::Exact | Field::Case | Field::Fuzzy | Field::NoFuzzy => {
            unreachable!("switches take no value")
        }
    }
}

/// `path` if it names a folder from a root: a drive (`C:` alone is its
/// root) or a share. The launcher has no working folder a relative path
/// could mean, so that is refused rather than matching nothing.
fn absolute_folder(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if drive && bytes.len() == 2 {
        return Some(format!("{path}\\"));
    }
    let rooted_drive = drive && matches!(bytes[2], b'\\' | b'/');
    let share = path.starts_with("\\\\") || path.starts_with("//");
    // The profile folder outside Windows, for the tests that run there.
    let unix = cfg!(not(windows)) && path.starts_with('/');
    (rooted_drive || share || unix).then(|| path.to_owned())
}

/// Read the flags out of `text` and plan its search.
pub fn parse(text: &str, context: &Context, settled: bool) -> Parsed {
    let tokens = tokenize(text);
    let mut flags = Vec::new();
    let mut values = Values::default();
    let mut seen: Vec<Field> = Vec::new();
    let mut repeated: Vec<Field> = Vec::new();
    let mut error: Option<String> = None;
    // The query: the text words, joined by the white space typed between
    // them, or by one space where a flag stood between.
    let mut query = String::new();
    let mut previous_was_text = false;
    let mut last_end = 0;

    // White space follows the word ending at `end`, or the user paused.
    let finished = |end: usize| end < text.len() || (settled && end == text.len());
    let followed_by_space = |end: usize| end < text.len();

    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        let raw = &text[token.span.clone()];
        let word = if token.quoted {
            Word::Text
        } else {
            classify(raw)
        };
        match word {
            Word::Text => {
                let content = &text[token.content.clone()];
                if previous_was_text {
                    query.push_str(&text[last_end..token.span.start]);
                } else if !query.is_empty() {
                    query.push(' ');
                }
                query.push_str(content);
                previous_was_text = true;
                last_end = token.span.end;
                index += 1;
                continue;
            }
            Word::Draft => {
                let problem = format!(
                    "{raw} is not a flag; put it in quotes to search for the text \"{raw}\""
                );
                if finished(token.span.end) && error.is_none() {
                    error = Some(problem.clone());
                }
                flags.push(Flag {
                    field: None,
                    span: token.span.clone(),
                    chip: raw.to_owned(),
                    finished: followed_by_space(token.span.end),
                    draft: true,
                    problem: Some(problem),
                    value: None,
                });
                index += 1;
            }
            Word::Flag(field) => {
                let spec = field.spec();
                let value_token = tokens.get(index + 1).filter(|next| {
                    spec.value && (next.quoted || classify(&text[next.span.clone()]) == Word::Text)
                });
                if !spec.value {
                    note_repeat(field, &mut seen, &mut repeated);
                    match field {
                        Field::Exact => values.exact = true,
                        Field::Case => values.case = true,
                        Field::Fuzzy => values.fuzzy = Some(true),
                        Field::NoFuzzy => values.fuzzy = Some(false),
                        _ => unreachable!("value flags are handled below"),
                    }
                    flags.push(Flag {
                        field: Some(field),
                        span: token.span.clone(),
                        chip: field.flag(),
                        finished: followed_by_space(token.span.end),
                        draft: false,
                        problem: None,
                        value: None,
                    });
                    index += 1;
                } else if let Some(next) = value_token {
                    let value = &text[next.content.clone()];
                    let span = token.span.start..next.span.end;
                    let chip = format!("{} {}", field.flag(), quote_if_needed(value));
                    // A quote still open runs to the end: never followed by
                    // white space, so finished only when settled.
                    let done = finished(next.span.end);
                    let mut flag = Flag {
                        field: Some(field),
                        span: span.clone(),
                        chip,
                        finished: followed_by_space(next.span.end),
                        draft: false,
                        problem: None,
                        value: Some(value.to_owned()),
                    };
                    match check(field, value, context) {
                        Ok(resolved) => {
                            note_repeat(field, &mut seen, &mut repeated);
                            set(field, resolved, &mut values);
                        }
                        Err(problem) => {
                            if done && error.is_none() {
                                error = Some(problem.clone());
                            }
                            flag.draft = true;
                            flag.problem = Some(problem);
                        }
                    }
                    flags.push(flag);
                    index += 2;
                } else {
                    // No value yet: a quiet draft.
                    flags.push(Flag {
                        field: Some(field),
                        span: token.span.clone(),
                        chip: field.flag(),
                        finished: followed_by_space(token.span.end),
                        draft: true,
                        problem: None,
                        value: None,
                    });
                    index += 1;
                }
            }
        }
        previous_was_text = false;
    }

    let mut notes: Vec<Condition> = repeated
        .iter()
        .map(|field| {
            Condition::info(
                code::QUERY_FLAG_REPEATED,
                format!(
                    "{} is given more than once; the last one counts.",
                    field.flag()
                ),
            )
        })
        .collect();
    let plan = match error {
        Some(message) => Plan::Invalid(message),
        None => plan(query, values, context, &mut notes),
    };
    Parsed { plan, flags, notes }
}

/// Note a flag given again whose earlier value is replaced (list flags
/// combine instead).
fn note_repeat(field: Field, seen: &mut Vec<Field>, repeated: &mut Vec<Field>) {
    // `:fuzzy` and `:no-fuzzy` set one thing.
    let slot = if field == Field::NoFuzzy {
        Field::Fuzzy
    } else {
        field
    };
    if matches!(slot, Field::Type | Field::Attributes) {
        return;
    }
    if seen.contains(&slot) {
        if !repeated.contains(&slot) {
            repeated.push(slot);
        }
    } else {
        seen.push(slot);
    }
}

fn set(field: Field, resolved: String, values: &mut Values) {
    let items = |value: &str| -> Vec<String> {
        value
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect()
    };
    match field {
        Field::Type => values.types.extend(items(&resolved)),
        Field::Attributes => values.attributes.extend(items(&resolved)),
        Field::Kind => values.kind = input::parse_kind(&resolved).ok(),
        Field::In => values.under = Some(resolved),
        Field::Path => values.path = Some(resolved),
        Field::Size => values.size = Some(resolved),
        Field::Created => values.created = Some(resolved),
        Field::Modified => values.modified = Some(resolved),
        Field::Exact | Field::Case | Field::Fuzzy | Field::NoFuzzy => {}
    }
}

/// The request for what the flags and the query set, with the launcher's
/// defaults: ranked, files, folders and apps, fuzzy from the setting where
/// fuzzy applies.
fn plan(query: String, values: Values, context: &Context, notes: &mut Vec<Condition>) -> Plan {
    let query = query.trim();
    let query = (!query.is_empty()).then(|| query.to_owned());
    let kind = values.kind.unwrap_or(Kind {
        kind: "any",
        category: None,
    });
    let extensions = input::extensions(kind.category, &values.types);
    notes.extend(extensions.condition(kind.category, &values.types));
    let mut request = SearchRequest {
        query,
        path: values.path,
        under: values.under,
        exact: values.exact,
        case_sensitive: values.case,
        fuzzy: false,
        max_edits: None,
        extensions: match &extensions {
            Extensions::Filter { extensions, .. } => extensions.clone(),
            // Only to validate the rest: this request is never sent.
            Extensions::Disjoint => values.types.clone(),
        },
        size: values.size,
        created: values.created,
        modified: values.modified,
        kind: kind.kind.to_owned(),
        attributes: values.attributes,
        limit: Some(context.limit),
        rank: true,
    };
    // `:exact` wins over fuzzy, typed or from the setting.
    request.fuzzy = !request.exact
        && values
            .fuzzy
            .unwrap_or_else(|| context.fuzzy && input::fuzzy_by_default(&request));
    if request.query.is_none() && !has_filter(&request) {
        return Plan::Nothing;
    }
    // Validated without `under`: an empty index answers a missing folder at
    // once, before checking the rest.
    let check = SearchRequest {
        under: None,
        ..request.clone()
    };
    if let Err(error) = SearchIndex::new(Vec::new()).search(&check) {
        return Plan::Invalid(format!("{error:#}"));
    }
    if extensions == Extensions::Disjoint {
        return Plan::NoMatch;
    }
    let apps = shows_apps(&request, kind.category, !values.types.is_empty());
    Plan::Search {
        request: Box::new(request),
        apps,
    }
}

/// Whether the request filters anything beyond its query.
fn has_filter(request: &SearchRequest) -> bool {
    request.path.is_some()
        || request.under.is_some()
        || !request.extensions.is_empty()
        || request.size.is_some()
        || request.created.is_some()
        || request.modified.is_some()
        || request.kind != "any"
        || !request.attributes.is_empty()
}

/// Whether the catalog's apps can answer the request (issue #64, user
/// decisions of 2026-11-19). An app has no index path, size, dates or
/// attributes, so `:in`, `:path`, `:size`, the dates and `:attributes` drop
/// apps, and so does any `:type`. `:kind` keeps them for `file` and `any`,
/// drops them for `dir` and every category but `app`, which shows them
/// along with the files of its extensions. `:exact` and `:case` apply to app
/// names through the scorer. Plain text that asks for files (a wildcard,
/// `notepad.exe`) drops them, as before.
fn shows_apps(request: &SearchRequest, category: Option<Category>, types_given: bool) -> bool {
    let metadata = request.under.is_some()
        || request.path.is_some()
        || request.size.is_some()
        || request.created.is_some()
        || request.modified.is_some()
        || !request.attributes.is_empty();
    let kind = match category {
        Some(category) => category == Category::App,
        None => request.kind != "dir",
    };
    !metadata && !types_given && kind && !request.query.as_deref().is_some_and(is_file_search)
}

/// The values a search used, for the history (issue #63): each extension
/// of `:type`, the kind of `:kind` and the folder of `:in`, as they were
/// applied. Nothing when the text plans no search.
pub fn used_values(parsed: &Parsed) -> Vec<(&'static str, String)> {
    let Plan::Search { request, .. } = &parsed.plan else {
        return Vec::new();
    };
    let applied = || {
        parsed
            .flags
            .iter()
            .filter(|flag| !flag.draft)
            .filter_map(|flag| Some((flag.field?, flag.value.as_deref()?)))
    };
    let mut uses: Vec<(&'static str, String)> = applied()
        .filter(|(field, _)| *field == Field::Type)
        .flat_map(|(_, value)| value.split(','))
        .map(|item| item.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|item| !item.is_empty())
        .map(|item| ("type", item))
        .collect();
    // Only the last `:kind` counts, and `:in` as the request has it.
    if let Some((_, kind)) = applied().rfind(|(field, _)| *field == Field::Kind) {
        uses.push(("kind", kind.trim().to_ascii_lowercase()));
    }
    if let Some(folder) = &request.under {
        uses.push(("in", folder.clone()));
    }
    uses
}

/// A parse as the page receives it (the `parse` command): the plan, the
/// flags with their spans in UTF-16 code units of the text, the notes and
/// the completion. The page chips flags and shows notes and invalid values
/// from it, and searches only when `key` changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct View {
    #[serde(flatten)]
    pub plan: ViewPlan,
    pub flags: Vec<FlagView>,
    pub notes: Vec<Condition>,
    pub completion: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ViewPlan {
    /// `key` is the same for texts that send the same request (a draft
    /// added or white space changed), so the page sends no new search.
    Search {
        key: String,
    },
    Nothing,
    NoMatch,
    Invalid {
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FlagView {
    pub start: usize,
    pub end: usize,
    pub chip: String,
    pub finished: bool,
    pub draft: bool,
    pub problem: Option<String>,
}

impl View {
    pub fn new(text: &str, parsed: Parsed, completion: Option<String>) -> Self {
        let utf16 = |at: usize| text[..at].encode_utf16().count();
        let plan = match parsed.plan {
            Plan::Nothing => ViewPlan::Nothing,
            Plan::NoMatch => ViewPlan::NoMatch,
            Plan::Invalid(message) => ViewPlan::Invalid { message },
            Plan::Search { request, apps } => ViewPlan::Search {
                key: serde_json::to_string(&(request, apps)).expect("a request serializes"),
            },
        };
        let flags = parsed
            .flags
            .into_iter()
            .map(|flag| FlagView {
                start: utf16(flag.span.start),
                end: utf16(flag.span.end),
                chip: flag.chip,
                finished: flag.finished,
                draft: flag.draft,
                problem: flag.problem,
            })
            .collect();
        Self {
            plan,
            flags,
            notes: parsed.notes,
            completion,
        }
    }
}

/// What the end of the text is in the middle of, for completion (#62).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Completing<'a> {
    /// A flag's name after `:` or `--`.
    Name { prefix: &'a str },
    /// A value flag's value: what is typed of it so far, and whether it is
    /// in quotes.
    Value {
        field: Field,
        typed: &'a str,
        quoted: bool,
    },
}

/// What the last word of `text` is being typed as, if completion has
/// anything to offer for it.
pub fn completing(text: &str) -> Option<Completing<'_>> {
    let tokens = tokenize(text);
    let ends_in_space = text.ends_with(char::is_whitespace);
    // Walk the words as the parse does, to know what the last one is.
    let mut index = 0;
    let mut last = None;
    while index < tokens.len() {
        let token = &tokens[index];
        let raw = &text[token.span.clone()];
        let word = if token.quoted {
            Word::Text
        } else {
            classify(raw)
        };
        last = None;
        index += 1;
        match word {
            Word::Text => {}
            Word::Draft if !ends_in_space => {
                let (_, name) = flag_name(raw).expect("a draft starts with : or --");
                last = Some(Completing::Name { prefix: name });
            }
            Word::Draft => {}
            Word::Flag(field) if field.spec().value => {
                let next = tokens
                    .get(index)
                    .filter(|next| next.quoted || classify(&text[next.span.clone()]) == Word::Text);
                match next {
                    Some(next) => {
                        index += 1;
                        // A closed quote or a space ends the value; an open
                        // quote runs on through spaces.
                        if next.open || (!next.quoted && !ends_in_space) {
                            last = Some(Completing::Value {
                                field,
                                typed: &text[next.content.clone()],
                                quoted: next.quoted,
                            });
                        }
                    }
                    // Nothing after the name yet: values once a space
                    // follows it.
                    None if ends_in_space => {
                        last = Some(Completing::Value {
                            field,
                            typed: "",
                            quoted: false,
                        });
                    }
                    None => {}
                }
            }
            Word::Flag(_) => {}
        }
    }
    last
}

#[cfg(test)]
mod tests;
