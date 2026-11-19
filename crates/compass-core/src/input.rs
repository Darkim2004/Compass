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
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn kinds_take_aliases_and_categories_in_any_case() {
        let plain = |kind| Kind {
            kind,
            category: None,
        };
        assert_eq!(parse_kind("file").unwrap(), plain("file"));
        assert_eq!(parse_kind("dir").unwrap(), plain("dir"));
        assert_eq!(parse_kind("Folder").unwrap(), plain("dir"));
        assert_eq!(parse_kind(" ANY ").unwrap(), plain("any"));
        for category in Category::ALL {
            let kind = parse_kind(&category.name().to_uppercase()).unwrap();
            assert_eq!(kind.kind, "file", "a category means files only");
            assert_eq!(kind.category, Some(category));
        }
        let error = parse_kind("pdf").unwrap_err().to_string();
        assert!(
            error.contains("'pdf'") && error.contains("image"),
            "{error}"
        );
        assert!(parse_kind("").is_err());
    }

    #[test]
    fn categories_are_lowercase_bare_and_distinct() {
        let mut seen = std::collections::HashMap::new();
        for category in Category::ALL {
            for extension in category.extensions() {
                assert_eq!(*extension, extension.to_lowercase());
                assert!(!extension.starts_with('.') && !extension.is_empty());
                if let Some(other) = seen.insert(*extension, category) {
                    panic!("{extension} is in both {other:?} and {category:?}");
                }
            }
        }
        // The app category is what ranks as an application.
        assert_eq!(Category::App.extensions(), rank::APPLICATIONS);
        assert!(Category::Code.contains("ts") && !Category::Video.contains("ts"));
    }

    #[test]
    fn a_category_intersects_the_explicit_extensions() {
        let image = Some(Category::Image);
        // Alone, a category asks for all of its extensions.
        let Extensions::Filter {
            extensions: all,
            excluded,
        } = extensions(image, &[])
        else {
            panic!("a category alone is never disjoint");
        };
        assert_eq!(all, Category::Image.extensions());
        assert!(excluded.is_empty());
        // The overlap is kept as typed; the rest is left out with a note.
        let explicit = strings(&[".PNG", "pdf", "jpg"]);
        let result = extensions(image, &explicit);
        assert_eq!(
            result,
            Extensions::Filter {
                extensions: strings(&[".PNG", "jpg"]),
                excluded: strings(&["pdf"]),
            }
        );
        let note = result.condition(image, &explicit).unwrap();
        assert_eq!(note.code, code::QUERY_EXTENSIONS_EXCLUDED);
        assert_eq!(note.severity, crate::Severity::Info);
        assert_eq!(
            note.message,
            "The type pdf is not in the image category and is left out."
        );
        // Nothing in common: no request, never an empty extension list.
        let explicit = strings(&["pdf", ".md"]);
        assert_eq!(extensions(image, &explicit), Extensions::Disjoint);
        assert_eq!(
            Extensions::Disjoint
                .condition(image, &explicit)
                .unwrap()
                .message,
            "None of the types pdf, md is in the image category, so nothing can match."
        );
        assert_eq!(
            Extensions::Disjoint
                .condition(image, &strings(&["pdf"]))
                .unwrap()
                .message,
            "The type pdf is not in the image category, so nothing can match."
        );
        // Without a category, explicit extensions pass through untouched.
        let result = extensions(None, &explicit);
        assert_eq!(
            result,
            Extensions::Filter {
                extensions: explicit.clone(),
                excluded: Vec::new(),
            }
        );
        assert_eq!(result.condition(None, &explicit), None);
        assert_eq!(
            extensions(image, &strings(&["png"])).condition(image, &[]),
            None
        );
    }

    #[test]
    fn relative_dates_become_local_calendar_days() {
        let today = NaiveDate::from_ymd_opt(2026, 3, 31).unwrap();
        let resolve = |value| resolve_date(value, today).unwrap();
        assert_eq!(resolve("today"), "=2026-03-31");
        assert_eq!(resolve("Yesterday"), "=2026-03-30");
        // N days, today included.
        assert_eq!(resolve("1d"), ">=2026-03-31");
        assert_eq!(resolve("7d"), ">=2026-03-25");
        assert_eq!(resolve("31d"), ">=2026-03-01");
        assert_eq!(resolve("2w"), ">=2026-03-18");
        // Calendar months, clamped to the shorter month's last day.
        assert_eq!(resolve("1m"), ">=2026-02-28");
        assert_eq!(resolve("3M"), ">=2025-12-31");
        let leap = NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
        assert_eq!(resolve_date("12m", leap).unwrap(), ">=2023-02-28");
        // Every other form is left for the core to validate.
        for value in [
            "2026-01-15",
            ">=2026-01-15",
            "<7d",
            "d",
            "7x",
            "7 d",
            "-1d",
            "",
        ] {
            assert_eq!(resolve(value), value, "{value:?}");
        }
        assert!(resolve_date("0d", today).is_err());
        assert!(resolve_date("99999999999d", today).is_err());
        assert!(resolve_date("4000000m", today).is_err());
    }

    #[test]
    fn every_resolved_date_passes_the_core_validation() {
        let today = NaiveDate::from_ymd_opt(2026, 11, 19).unwrap();
        let index = crate::SearchIndex::new(Vec::new());
        for value in ["today", "yesterday", "1d", "7d", "2w", "3m", "12m"] {
            let request = SearchRequest {
                modified: Some(resolve_date(value, today).unwrap()),
                ..SearchRequest::default()
            };
            index
                .search(&request)
                .unwrap_or_else(|error| panic!("{value}: {error:#}"));
        }
    }

    #[test]
    fn a_leading_tilde_is_the_profile_folder() {
        let home = Some("C:\\Users\\A");
        let expand = |path| expand_home(path, home).unwrap();
        assert_eq!(expand("~"), "C:\\Users\\A");
        assert_eq!(expand("~\\Documents"), "C:\\Users\\A\\Documents");
        assert_eq!(expand("~/Documents"), "C:\\Users\\A/Documents");
        assert_eq!(
            expand_home("~\\x", Some("C:\\Users\\A\\")).unwrap(),
            "C:\\Users\\A\\x"
        );
        assert_eq!(expand_home("~", Some("/")).unwrap(), "/");
        assert_eq!(expand_home("~/x", Some("/home/a")).unwrap(), "/home/a/x");
        for path in ["~x", "C:\\a\\~", ".\\~", "", "D:\\Work"] {
            assert_eq!(expand(path), path, "{path:?}");
        }
        // Without a known profile folder only a path that needs it fails.
        assert!(expand_home("~\\x", None).is_err());
        assert!(expand_home("~", Some("")).is_err());
        assert_eq!(expand_home("C:\\x", None).unwrap(), "C:\\x");
    }

    #[test]
    fn default_fuzzy_needs_ranked_plain_text() {
        let ranked = |query: Option<&str>| SearchRequest {
            query: query.map(str::to_owned),
            rank: true,
            ..SearchRequest::default()
        };
        assert!(fuzzy_by_default(&ranked(Some("report"))));
        assert!(fuzzy_by_default(&ranked(Some("ab"))));
        for query in [None, Some(""), Some("*.pdf"), Some("rep?rt"), Some("[ab]")] {
            assert!(!fuzzy_by_default(&ranked(query)), "{query:?}");
        }
        let exact = SearchRequest {
            exact: true,
            ..ranked(Some("report"))
        };
        assert!(!fuzzy_by_default(&exact));
        let unranked = SearchRequest {
            rank: false,
            ..ranked(Some("report"))
        };
        assert!(!fuzzy_by_default(&unranked));
        // Whenever it applies, the core accepts the request.
        let index = crate::SearchIndex::new(Vec::new());
        for query in ["report", "ab", "a b", "caf\u{e9}", ":)"] {
            let mut request = ranked(Some(query));
            request.fuzzy = fuzzy_by_default(&request);
            assert!(request.fuzzy);
            index.search(&request).unwrap();
        }
    }
}
