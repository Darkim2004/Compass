use super::*;
use std::collections::HashMap;

#[derive(Default)]
struct Fixed {
    recent: HashMap<&'static str, Vec<String>>,
    folders: HashMap<String, Vec<String>>,
}

impl Sources for Fixed {
    fn recent(&self, key: &str) -> Vec<String> {
        self.recent.get(key).cloned().unwrap_or_default()
    }

    fn subfolders(&self, parent: &str) -> Option<Vec<String>> {
        self.folders
            .iter()
            .find(|(known, _)| known.eq_ignore_ascii_case(parent))
            .map(|(_, names)| names.clone())
    }
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn fixed() -> Fixed {
    let mut fixed = Fixed::default();
    fixed.folders.insert(
        "C:\\".into(),
        strings(&["Program Files", "Projects", "Users"]),
    );
    fixed.folders.insert(
        "C:\\Users\\A\\".into(),
        strings(&["Documents", "Downloads"]),
    );
    fixed
}

fn complete_with(text: &str, sources: &Fixed) -> Option<String> {
    complete(text, Some("C:\\Users\\A"), sources)
}

fn completed(text: &str) -> Option<String> {
    complete_with(text, &fixed())
}

#[test]
fn flag_names_in_the_tables_order() {
    assert_eq!(completed(":mo").as_deref(), Some("dified "));
    assert_eq!(completed("report --ty").as_deref(), Some("pe "));
    assert_eq!(completed(":c").as_deref(), Some("ase "));
    assert_eq!(completed(":").as_deref(), Some("type "));
    assert_eq!(completed(":e").as_deref(), Some("xact "));
    assert_eq!(completed(":un").as_deref(), Some("der "));
    assert_eq!(completed(":no").as_deref(), Some("-fuzzy "));
    assert_eq!(completed(":mu").as_deref(), Some("lti-word "));
    assert_eq!(completed(":no-m").as_deref(), Some("ulti-word "));
    assert_eq!(completed(":type"), None);
    assert_eq!(completed(":)"), None);
    assert_eq!(completed("report"), None);
}

#[test]
fn values_used_before_come_first() {
    assert_eq!(completed(":type p").as_deref(), Some("ng"));
    let mut sources = fixed();
    sources.recent.insert("type", strings(&["pdf"]));
    assert_eq!(complete_with(":type p", &sources).as_deref(), Some("df"));
    assert_eq!(complete_with(":type ", &sources).as_deref(), Some("pdf"));
    assert_eq!(
        complete_with(":type pdf,p", &sources).as_deref(),
        Some("ng")
    );
    assert_eq!(complete_with(":type x,.p", &sources).as_deref(), Some("df"));
    assert_eq!(completed(":kind f").as_deref(), Some("ile"));
    assert_eq!(completed(":kind fo").as_deref(), Some("lder"));
    assert_eq!(completed(":kind im").as_deref(), Some("age"));
    sources.recent.insert("kind", strings(&["folder", "bogus"]));
    assert_eq!(complete_with(":kind f", &sources).as_deref(), Some("older"));
    assert_eq!(complete_with(":kind b", &sources), None);
    assert_eq!(completed(":size >1"), None);
}

#[cfg(not(windows))]
#[test]
fn folders_under_the_typed_parent() {
    let mut sources = Fixed::default();
    sources
        .folders
        .insert("/".into(), strings(&["home", "Home", "srv"]));
    sources.folders.insert(
        "/home/a/".into(),
        strings(&["Documents", "back\\slash", "My Files"]),
    );
    let completed = |text: &str, sources: &Fixed| complete(text, Some("/home/a"), sources);
    assert_eq!(completed(":in /h", &sources).as_deref(), Some("ome"));
    assert_eq!(completed(":in /H", &sources).as_deref(), Some("ome"));
    assert_eq!(completed(":in /S", &sources), None);
    assert_eq!(completed(":in ~/Doc", &sources).as_deref(), Some("uments"));
    assert_eq!(completed(":in ~/doc", &sources), None);
    assert_eq!(
        completed(":in ~/back\\s", &sources).as_deref(),
        Some("lash")
    );
    assert_eq!(completed(":in ~/My", &sources), None);
    assert_eq!(completed(":in \"~/My", &sources).as_deref(), Some(" Files"));
    sources.recent.insert("in", strings(&["/srv/Work"]));
    assert_eq!(completed(":in /srv/W", &sources).as_deref(), Some("ork"));
    assert_eq!(completed(":in /srv/w", &sources), None);
}

#[cfg(windows)]
#[test]
fn folders_under_the_typed_parent() {
    assert_eq!(completed(":in C:\\U").as_deref(), Some("sers"));
    assert_eq!(completed(":in c:\\pro").as_deref(), Some("jects"));
    assert_eq!(completed(":in ~\\Doc").as_deref(), Some("uments"));
    assert_eq!(completed(":in C:\\Prog"), None);
    assert_eq!(completed(":in \"C:\\Prog").as_deref(), Some("ram Files"));
    assert_eq!(completed(":in D:\\x"), None);
    assert_eq!(completed(":in "), None);
    let mut sources = fixed();
    sources
        .recent
        .insert("in", strings(&["C:\\Users\\A\\Downloads\\Work"]));
    assert_eq!(
        complete_with(":in ~\\D", &sources).as_deref(),
        Some("ownloads\\Work")
    );
}

#[test]
fn prefixes_compare_without_case() {
    assert_eq!(strip_prefix_ignore_case("Users", "us"), Some("ers"));
    assert_eq!(
        strip_prefix_ignore_case("\u{c9}t\u{e9}", "\u{e9}"),
        Some("t\u{e9}")
    );
    assert_eq!(strip_prefix_ignore_case("ab", "abc"), None);
    assert_eq!(strip_prefix_ignore_case("ab", ""), Some("ab"));
}
