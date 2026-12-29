use super::*;
use std::fs;

struct Plugins(PathBuf);

impl Plugins {
    fn new(name: &str) -> Self {
        let folder =
            std::env::temp_dir().join(format!("compass-ui-modules-{name}-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }

    fn add(&self, module: &str, bytes: &[u8]) {
        let path = self.0.join(module);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn words(&self, arguments: &[&str], languages: &[&str]) -> Option<String> {
        let folders = [self.0.join("first"), self.0.join("second")];
        let arguments: Vec<OsString> = arguments.iter().map(Into::into).collect();
        let languages: Vec<String> = languages.iter().map(|&name| name.to_owned()).collect();
        words_in(&folders, &arguments, &languages)
    }
}

impl Drop for Plugins {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn note(name: &[u8], kind: u32, content: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for number in [name.len() as u32 + 1, content.len() as u32, kind] {
        bytes.extend(number.to_le_bytes());
    }
    bytes.extend(name);
    bytes.push(0);
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    bytes.extend(content);
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    bytes
}

// A library of 64 bits with one segment, of notes.
fn library(notes: &[u8]) -> Vec<u8> {
    const FILE_HEADER: u16 = 64;
    const SEGMENT_HEADER: u16 = 56;
    let mut bytes = b"\x7fELF\x02\x01\x01".to_vec();
    bytes.resize(16, 0);
    for (value, length) in [
        (3, 2),
        (62, 2),
        (1, 4),
        (0, 8),
        (u64::from(FILE_HEADER), 8),
        (0, 8),
        (0, 4),
        (u64::from(FILE_HEADER), 2),
        (u64::from(SEGMENT_HEADER), 2),
        (1, 2),
        (0, 6),
    ] {
        bytes.extend(&value.to_le_bytes()[..length]);
    }
    let start = u64::from(FILE_HEADER + SEGMENT_HEADER);
    let length = notes.len() as u64;
    for (value, size) in [
        (4, 4),
        (4, 4),
        (start, 8),
        (0, 8),
        (0, 8),
        (length, 8),
        (length, 8),
        (4, 8),
    ] {
        bytes.extend(&value.to_le_bytes()[..size]);
    }
    bytes.extend(notes);
    bytes
}

fn plugin(own: Vec<(&str, Value)>) -> Vec<u8> {
    let own = own.into_iter().map(|(key, value)| (key.into(), value));
    let map = Value::Map(vec![
        (Value::from(2), "org.kde.KPluginFactory".into()),
        (Value::from(OF_THE_PLUGIN), Value::Map(own.collect())),
    ]);
    let mut content = vec![1, 6, 11, 1];
    ciborium::into_writer(&map, &mut content).unwrap();
    let mut notes = note(b"GNU", 3, &[7; 20]);
    notes.extend(note(NOTE_NAME, NOTE_TYPE, &content));
    library(&notes)
}

fn with_words(words: &str) -> Vec<u8> {
    plugin(vec![(WORDS, words.into())])
}

#[test]
fn the_words_are_those_of_the_language() {
    let plugins = Plugins::new("language");
    let touchpad = plugin(vec![
        ("X-KDE-Weight", Value::from(40)),
        (WORDS, "tap to click".into()),
        ("X-KDE-Keywords[it]", "tocca per fare clic".into()),
        ("X-KDE-Keywords[pt_BR]", "tocar para clicar".into()),
    ]);
    plugins.add("first/systemsettings/kcm_touchpad.so", &touchpad);
    for (languages, words) in [
        (
            &["it_IT.UTF-8", "it_IT", "it", "C"][..],
            "tocca per fare clic",
        ),
        (&["pt_BR", "pt", "C"], "tocar para clicar"),
        (&["en_GB", "en", "C"], "tap to click"),
        (&[], "tap to click"),
    ] {
        let found = plugins.words(&["kcm_touchpad"], languages);
        assert_eq!(found.as_deref(), Some(words), "{languages:?}");
    }
}

#[test]
fn the_page_is_the_first_argument_that_names_a_module() {
    let plugins = Plugins::new("arguments");
    plugins.add("first/systemsettings/kcm_mouse.so", &with_words("wheel"));
    plugins.add("first/systemsettings/kcm_colors.so", &with_words("accent"));
    for (arguments, words) in [
        (&["--icon", "preferences", "kcm_mouse"][..], Some("wheel")),
        (&["kcm_mouse", "--args", "kcm_colors"], Some("wheel")),
        // A known limit: this is the page of the mouse.
        (&["--icon", "kcm_colors", "kcm_mouse"], Some("accent")),
        (&["kcm_keyboard"], None),
        (&[], None),
    ] {
        assert_eq!(plugins.words(arguments, &[]).as_deref(), words);
    }
}

#[test]
fn the_folders_are_looked_in_by_their_order() {
    let plugins = Plugins::new("folders");
    plugins.add("second/systemsettings/kcm_a.so", &with_words("second"));
    plugins.add("second/kinfocenter/kcm_b.so", &with_words("only"));
    assert_eq!(plugins.words(&["kcm_a"], &[]).as_deref(), Some("second"));
    assert_eq!(plugins.words(&["kcm_b"], &[]).as_deref(), Some("only"));
    plugins.add("first/kinfocenter/kcm_a.so", &with_words("info"));
    assert_eq!(plugins.words(&["kcm_a"], &[]).as_deref(), Some("info"));
    plugins.add("first/systemsettings/kcm_a.so", &with_words("first"));
    assert_eq!(plugins.words(&["kcm_a"], &[]).as_deref(), Some("first"));
}

#[test]
fn a_name_that_leads_elsewhere_is_no_module() {
    let plugins = Plugins::new("elsewhere");
    plugins.add("first/systemsettings/kcm_a.so", &with_words("found"));
    plugins.add("first/kcm_b.so", &with_words("outside"));
    let absolute = plugins.0.join("first/kcm_b");
    let absolute = absolute.to_str().unwrap();
    for page in ["../kcm_b", "./kcm_a", "kcm_a/", "..", ".", "", absolute] {
        assert_eq!(plugins.words(&[page], &[]), None, "{page:?}");
    }
}

#[test]
fn a_file_without_words_gives_none() {
    let plugins = Plugins::new("without");
    let whole = with_words("tap to click");
    let no_text = plugin(vec![(WORDS, Value::from(5))]);
    let other_note = library(&note(b"GNU", 3, &[7; 20]));
    let short_note = library(&note(NOTE_NAME, NOTE_TYPE, &[1, 6]));
    for (index, bytes) in [
        &plugin(vec![("X-KDE-Weight", Value::from(40))])[..],
        &no_text,
        &other_note,
        &short_note,
        b"no library",
        b"",
    ]
    .into_iter()
    .chain((0..whole.len() - 4).map(|length| &whole[..length]))
    .enumerate()
    {
        plugins.add("first/systemsettings/kcm_a.so", bytes);
        assert_eq!(plugins.words(&["kcm_a"], &[]), None, "{index}");
    }
}
