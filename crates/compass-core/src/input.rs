//! What people type for a filter, in the CLI or the launcher, turned into
//! what a [`SearchRequest`] holds (issue #34).
//!
//! Both clients resolve these values before they send a request, so a
//! value means the same in each: kind aliases and categories, the
//! intersection of a category with explicit extensions, relative dates and
//! `~`. The service and the protocol never see these forms. Nothing here
//! reads the clock or the environment: "today" and the profile folder are
//! passed in, so the rules are tested without depending on either.

use anyhow::{anyhow, bail, Result};
use chrono::{Days, Months, NaiveDate};

use crate::condition::code;
use crate::{contains_glob_meta, fold_eq, rank, Condition, SearchRequest};

/// A set of file types a kind can name. It means files only, with one of
/// the category's extensions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    App,
    Image,
    Video,
    Audio,
    Document,
    Archive,
    Code,
}

impl Category {
    pub const ALL: [Category; 7] = [
        Category::App,
        Category::Image,
        Category::Video,
        Category::Audio,
        Category::Document,
        Category::Archive,
        Category::Code,
    ];

    /// The name a kind gives it.
    pub fn name(self) -> &'static str {
        match self {
            Category::App => "app",
            Category::Image => "image",
            Category::Video => "video",
            Category::Audio => "audio",
            Category::Document => "document",
            Category::Archive => "archive",
            Category::Code => "code",
        }
    }

    /// Its extensions, lowercase and without their dot.
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Category::App => &rank::APPLICATIONS,
            Category::Image => &[
                "jpg", "jpeg", "png", "gif", "bmp", "webp", "tif", "tiff", "heic", "heif", "avif",
                "svg", "ico", "psd", "raw", "dng", "cr2", "nef", "arw",
            ],
            // Not `ts`: that is TypeScript, in `code`.
            Category::Video => &[
                "mp4", "mkv", "avi", "mov", "wmv", "webm", "m4v", "mpg", "mpeg", "flv", "3gp",
                "m2ts",
            ],
            Category::Audio => &[
                "mp3", "wav", "flac", "aac", "m4a", "ogg", "opus", "wma", "aiff", "mid", "midi",
            ],
            Category::Document => &[
                "pdf", "doc", "docx", "odt", "rtf", "txt", "md", "xls", "xlsx", "ods", "csv",
                "ppt", "pptx", "odp", "epub",
            ],
            Category::Archive => &[
                "zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso", "cab",
            ],
            Category::Code => &[
                "rs", "c", "h", "cpp", "hpp", "cc", "cs", "java", "kt", "go", "py", "js", "mjs",
                "ts", "tsx", "jsx", "rb", "php", "swift", "sh", "ps1", "bat", "cmd", "lua", "sql",
                "html", "css", "json", "toml", "yaml", "yml", "xml",
            ],
        }
    }

    fn contains(self, extension: &str) -> bool {
        self.extensions()
            .iter()
            .any(|known| fold_eq(known, extension))
    }
}

/// A kind as typed: the request's `kind`, and the category it named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kind {
    /// `file`, `dir` or `any`, as the request's `kind`.
    pub kind: &'static str,
    pub category: Option<Category>,
}

/// `file`, `dir` (or `folder`), `any`, or a category, in any case.
pub fn parse_kind(value: &str) -> Result<Kind> {
    let value = value.trim();
    let kind = |kind| Kind {
        kind,
        category: None,
    };
    match value.to_ascii_lowercase().as_str() {
        "file" => return Ok(kind("file")),
        "dir" | "folder" => return Ok(kind("dir")),
        "any" => return Ok(kind("any")),
        _ => {}
    }
    match Category::ALL
        .into_iter()
        .find(|category| category.name().eq_ignore_ascii_case(value))
    {
        Some(category) => Ok(Kind {
            kind: "file",
            category: Some(category),
        }),
        None => bail!(
            "unknown kind '{value}'; expected file, dir (or folder), any, or a category: {}",
            Category::ALL.map(Category::name).join(", ")
        ),
    }
}

/// The extensions a request asks for, from a kind's category and the
/// extensions given explicitly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Extensions {
    /// The request's `extensions` (empty means any extension), and the
    /// explicit ones the category left out.
    Filter {
        extensions: Vec<String>,
        excluded: Vec<String>,
    },
    /// The category and the explicit extensions share none, so nothing can
    /// match: no request is sent. It is never sent as `extensions: []`,
    /// which the service reads as any extension.
    Disjoint,
}

/// The two filters intersect, like every other pair of filters (user
/// decision): `image` with `png,pdf` asks for `png` and leaves `pdf` out.
/// Without explicit extensions a category asks for all of its own; without
/// a category the explicit ones pass through as they are.
pub fn extensions(category: Option<Category>, explicit: &[String]) -> Extensions {
    let Some(category) = category else {
        return Extensions::Filter {
            extensions: explicit.to_vec(),
            excluded: Vec::new(),
        };
    };
    if explicit.is_empty() {
        return Extensions::Filter {
            extensions: category
                .extensions()
                .iter()
                .map(|&extension| extension.to_owned())
                .collect(),
            excluded: Vec::new(),
        };
    }
    let (kept, excluded): (Vec<String>, Vec<String>) = explicit
        .iter()
        .cloned()
        .partition(|extension| category.contains(bare(extension)));
    if kept.is_empty() {
        Extensions::Disjoint
    } else {
        Extensions::Filter {
            extensions: kept,
            excluded,
        }
    }
}

/// An extension as the core compares it: trimmed and without its dot.
fn bare(extension: &str) -> &str {
    extension.trim().trim_start_matches('.')
}

impl Extensions {
    /// What a client reports about the explicit extensions a category left
    /// out, if any. Info: the result is exactly what was asked for.
    pub fn condition(&self, category: Option<Category>, explicit: &[String]) -> Option<Condition> {
        let category = category?.name();
        let list = |extensions: &[String]| {
            extensions
                .iter()
                .map(|extension| bare(extension))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let message = match self {
            Extensions::Filter { excluded, .. } if excluded.is_empty() => return None,
            Extensions::Filter { excluded, .. } if excluded.len() == 1 => format!(
                "The type {} is not in the {category} category and is left out.",
                list(excluded)
            ),
            Extensions::Filter { excluded, .. } => format!(
                "The types {} are not in the {category} category and are left out.",
                list(excluded)
            ),
            Extensions::Disjoint if explicit.len() == 1 => format!(
                "The type {} is not in the {category} category, so nothing can match.",
                list(explicit)
            ),
            Extensions::Disjoint => format!(
                "None of the types {} is in the {category} category, so nothing can match.",
                list(explicit)
            ),
        };
        Some(Condition::info(code::QUERY_EXTENSIONS_EXCLUDED, message))
    }
}

/// A date filter with its relative forms resolved, in local calendar days:
/// `today` and `yesterday` are that whole day; `Nd` is the last N days,
/// today included; `Nw` the last 7N days; `Nm` from the same day N months
/// back, clamped to that month's last day. Anything else is returned as it
/// is, for the core to validate.
pub fn resolve_date(value: &str, today: NaiveDate) -> Result<String> {
    let typed = value.trim();
    let day = |date: NaiveDate| date.format("%Y-%m-%d").to_string();
    let lower = typed.to_ascii_lowercase();
    match lower.as_str() {
        "today" => return Ok(format!("={}", day(today))),
        "yesterday" => {
            let yesterday = today
                .pred_opt()
                .ok_or_else(|| anyhow!("'{typed}' is before the earliest date"))?;
            return Ok(format!("={}", day(yesterday)));
        }
        _ => {}
    }
    let Some(unit) = lower.chars().last().filter(|unit| "dwm".contains(*unit)) else {
        return Ok(value.to_owned());
    };
    let count = &lower[..lower.len() - 1];
    if count.is_empty() || !count.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(value.to_owned());
    }
    let count: u32 = count
        .parse()
        .map_err(|_| anyhow!("'{typed}' is too far back"))?;
    if count == 0 {
        bail!("'{typed}' covers no time; use 1{unit} or more");
    }
    let start = match unit {
        'd' => today.checked_sub_days(Days::new(u64::from(count) - 1)),
        'w' => today.checked_sub_days(Days::new(7 * u64::from(count) - 1)),
        _ => today.checked_sub_months(Months::new(count)),
    }
    .ok_or_else(|| anyhow!("'{typed}' is too far back"))?;
    Ok(format!(">={}", day(start)))
}

/// `path` with a leading `~` (alone, or before `\` or `/`) replaced by the
/// profile folder `home`. Any other path is returned as it is: `~x` and a
/// `~` later in the path are names.
pub fn expand_home(path: &str, home: Option<&str>) -> Result<String> {
    let rest = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['\\', '/']) => rest,
        _ => return Ok(path.to_owned()),
    };
    let Some(home) = home.filter(|home| !home.is_empty()) else {
        bail!("'~' stands for your profile folder, which is not known here");
    };
    let trimmed = home.trim_end_matches(['\\', '/']);
    let base = if trimmed.is_empty() { home } else { trimmed };
    Ok(format!("{base}{rest}"))
}

/// Whether fuzzy matching applies to `request` when it was neither asked
/// for nor turned off: a ranked request with plain query text. It steps
/// aside for a wildcard, an exact name or no query, where an explicit
/// fuzzy request is refused. Unranked fuzzy matches typos only (it would
/// lose names that merely contain the query), so it is never a default.
pub fn fuzzy_by_default(request: &SearchRequest) -> bool {
    request.rank
        && !request.exact
        && request
            .query
            .as_deref()
            .is_some_and(|query| !query.is_empty() && !contains_glob_meta(query))
}

#[cfg(test)]
mod tests;
