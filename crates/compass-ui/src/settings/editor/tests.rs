use super::*;

mod slot;
use crate::settings::Settings;

#[derive(Default)]
struct Fake {
    slot: Option<slot::FakeSlot>,
    desktop: Option<DesktopHotkey>,
    tray: bool,
    file: Option<String>,
    unreadable: bool,
    write_fails: bool,
    writes: usize,
    applied: Vec<Field>,
    apply_fails: Vec<Field>,
    apply_error: Option<String>,
    previews: Vec<Theme>,
    registered: Vec<String>,
    register_fails: Vec<String>,
    register_breaks: Vec<String>,
    unregister_fails: Vec<String>,
    published: Vec<String>,
    notes: Vec<String>,
    logged: Vec<String>,
    warn_on: Vec<Field>,
    taken: Vec<String>,
    probe_fails: bool,
    probed: Vec<(String, u32)>,
    keys: Vec<WindowKeys>,
}

fn hotkey_refusal(view: &View) -> Option<&str> {
    let note = view.refused.as_ref()?;
    assert_eq!(note.field, Field::Hotkey);
    Some(&note.message)
}

fn key_of(hotkey: &str) -> String {
    match hotkey
        .rsplit('+')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
    {
        key if key == "numpadenter" => "enter".into(),
        key if key == "numpadequal" => "e".into(),
        key if key == "mediapause" => "pause".into(),
        key => key,
    }
}

fn chord(hotkey: &str) -> (Vec<String>, String) {
    let mut modifiers: Vec<String> = hotkey
        .split('+')
        .map(|part| part.trim().to_ascii_lowercase())
        .collect();
    modifiers.pop();
    modifiers.sort();
    (modifiers, key_of(hotkey))
}

fn identity(hotkey: &str) -> Result<u32, String> {
    let mut parts: Vec<String> = hotkey
        .split('+')
        .map(|part| part.trim().to_ascii_lowercase())
        .collect();
    if parts.iter().any(|part| part.is_empty() || part == "bad") {
        return Err("unknown key".into());
    }
    let key = parts.pop().unwrap_or_default();
    parts.sort();
    parts.push(key);
    Ok(parts
        .join("+")
        .bytes()
        .fold(2_166_136_261u32, |hash, byte| {
            (hash ^ u32::from(byte)).wrapping_mul(16_777_619)
        }))
}

impl Host for Fake {
    fn slot(&mut self) -> Option<&mut dyn Slot> {
        let slot = self.slot.as_mut()?;
        Some(slot)
    }

    fn desktop_hotkey(&self) -> Option<DesktopHotkey> {
        self.desktop.clone()
    }

    fn has_tray(&self) -> bool {
        self.tray
    }

    fn read(&mut self) -> Result<Option<String>, String> {
        if self.unreadable {
            return Err("locked".into());
        }
        Ok(self.file.clone())
    }

    fn write(&mut self, settings: &Settings) -> Result<(), String> {
        if self.write_fails {
            return Err("disk full".into());
        }
        self.writes += 1;
        self.file = Some(serde_json::to_string(settings).unwrap());
        Ok(())
    }

    fn apply(&mut self, field: Field, _settings: &Settings) -> Result<Option<String>, String> {
        if self.apply_fails.contains(&field) {
            return Err(self.apply_error.clone().unwrap_or_else(|| "refused".into()));
        }
        self.applied.push(field);
        Ok(self.warn_on.contains(&field).then(|| "loaded empty".into()))
    }

    fn preview_theme(&mut self, theme: Theme) {
        self.previews.push(theme);
    }

    fn shortcut(&self, hotkey: &str) -> Result<u32, String> {
        identity(hotkey)
    }

    fn same_key(&self, hotkey: &str, other: &str) -> bool {
        key_of(hotkey) == key_of(other)
    }

    fn same_chord(&self, hotkey: &str, other: &str) -> bool {
        chord(hotkey) == chord(other)
    }

    fn probe(&mut self, hotkey: &str, virtual_key: u32) -> Probe {
        self.probed.push((hotkey.to_owned(), virtual_key));
        if self.probe_fails {
            Probe::Failed("no thread".into())
        } else if self
            .taken
            .iter()
            .any(|taken| identity(taken) == identity(hotkey))
        {
            Probe::Taken
        } else {
            Probe::Free
        }
    }

    fn register(&mut self, hotkey: &str) -> Result<(), Refusal> {
        if self.register_fails.iter().any(|taken| taken == hotkey) {
            return Err(Refusal::Taken(
                "HotKey already registered: HotKey { .. }".into(),
            ));
        }
        if self.register_breaks.iter().any(|broken| broken == hotkey) {
            return Err(Refusal::Failed("Access is denied. (os error 5)".into()));
        }
        if self
            .registered
            .iter()
            .any(|held| self.same_chord(held, hotkey))
        {
            return Err(Refusal::Taken(
                "HotKey already registered: HotKey { .. }".into(),
            ));
        }
        self.registered.push(hotkey.to_owned());
        Ok(())
    }

    fn unregister(&mut self, hotkey: &str) -> Result<(), String> {
        if self.unregister_fails.iter().any(|stuck| stuck == hotkey) {
            return Err("stuck".into());
        }
        self.registered.retain(|registered| registered != hotkey);
        Ok(())
    }

    fn publish(&mut self, hotkey: &str) {
        self.published.push(hotkey.to_owned());
    }

    fn keys(&mut self, keys: &WindowKeys) {
        self.keys.push(keys.clone());
    }

    fn notify(&mut self, message: &str) {
        self.notes.push(message.to_owned());
    }

    fn warn(&mut self, message: &str) {
        self.logged.push(message.to_owned());
    }
}

fn defaults() -> Settings {
    Settings {
        hotkey: "Alt+Space".into(),
        ..Settings::default()
    }
}

fn used(hotkey: &str) -> String {
    let system = if cfg!(windows) {
        "Windows"
    } else {
        "the system"
    };
    format!("{hotkey} is already used by another program or by {system}.")
}

fn stored(host: &Fake) -> Settings {
    serde_json::from_str(host.file.as_deref().unwrap()).unwrap()
}

fn release_probes(host: &Fake) -> Vec<(String, u32)> {
    let defaults = Settings::default();
    host.probed
        .iter()
        .filter(|(hotkey, _)| {
            ![
                &defaults.open_key,
                &defaults.open_folder_key,
                &defaults.copy_path_key,
            ]
            .contains(&hotkey)
        })
        .cloned()
        .collect()
}

fn published(host: &Fake) -> Vec<(String, Option<String>)> {
    host.keys
        .last()
        .unwrap()
        .keys
        .iter()
        .map(|key| (key.text.clone(), key.taken.clone()))
        .collect()
}

fn started() -> (Editor, Fake) {
    let settings = defaults();
    let host = Fake {
        file: Some(serde_json::to_string(&settings).unwrap()),
        registered: vec![settings.hotkey.clone()],
        ..Fake::default()
    };
    (
        Editor::new(
            settings.clone(),
            Some(settings.hotkey),
            true,
            Start::default(),
        ),
        host,
    )
}

#[test]
fn an_edit_is_written_and_applied_only_when_the_page_is_left() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    let view = editor.edit(&mut host, session, Edit::Fuzzy(false)).unwrap();
    assert!(!view.settings.fuzzy);
    let view = editor
        .edit(&mut host, session, Edit::MultiWord(false))
        .unwrap();
    assert!(!view.settings.multi_word);
    assert_eq!((host.writes, host.applied.len()), (0, 0));
    editor.commit(&mut host, session).unwrap();
    assert_eq!(host.writes, 1);
    assert!(!stored(&host).fuzzy && !stored(&host).multi_word);
    assert_eq!(host.applied, [Field::Fuzzy, Field::MultiWord]);
}

#[test]
fn settings_say_whether_there_is_a_tray_when_they_open() {
    let mut host = Fake::default();
    let mut editor = Editor::new(defaults(), None, true, Start::default());
    assert!(!editor.open(&mut host).tray);
    host.tray = true;
    assert!(editor.open(&mut host).tray);
}

#[test]
fn a_hotkey_that_the_desktop_assigns_is_only_shown() {
    let settings = defaults();
    let keys = DesktopHotkey::Keys("Meta+Alt+Space".into());
    let mut host = Fake {
        file: Some(serde_json::to_string(&settings).unwrap()),
        desktop: Some(DesktopHotkey::NoKeys),
        ..Fake::default()
    };
    let mut editor = Editor::new(settings.clone(), None, true, Start::default());
    editor.settle_start(&mut host);
    let view = editor.open(&mut host);
    assert_eq!(view.desktop_hotkey, Some(DesktopHotkey::NoKeys));
    editor
        .edit(&mut host, view.session, Edit::Limit(25))
        .unwrap();
    editor.hide(&mut host);
    assert_eq!(
        stored(&host),
        Settings {
            limit: 25,
            ..settings
        }
    );

    let by_hand = Settings {
        hotkey: "Ctrl+K".into(),
        ..stored(&host)
    };
    host.file = Some(serde_json::to_string(&by_hand).unwrap());
    editor.reload(&mut host);
    host.desktop = Some(keys.clone());
    let view = editor.open(&mut host);
    assert_eq!(view.desktop_hotkey, Some(keys));
    assert_eq!((view.hotkey_error, view.active_hotkey), (None, None));
    assert_eq!(editor.flush(&mut host, 1), Ok(()));
    assert_eq!(stored(&host), by_hand);
    assert!(host.registered.is_empty() && host.published.is_empty());
    assert!(host.notes.is_empty() && host.logged.is_empty());
}

#[test]
fn a_hide_commits_the_draft_and_a_trailing_edit_of_that_session_is_committed_at_once() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor.edit(&mut host, session, Edit::Limit(25)).unwrap();
    editor.hide(&mut host);
    assert_eq!(stored(&host).limit, 25);
    assert_eq!(editor.record(&mut host, session, true), Some(false));
    editor
        .edit(&mut host, session, Edit::History(false))
        .unwrap();
    assert!(!stored(&host).history);
    assert_eq!(host.applied, [Field::Limit, Field::History]);
}

#[test]
fn an_edit_of_an_older_session_is_refused_and_the_new_one_wins() {
    let (mut editor, mut host) = started();
    let old = editor.open(&mut host).session;
    editor.hide(&mut host);
    let new = editor.open(&mut host).session;
    editor
        .edit(&mut host, new, Edit::Theme(Theme::Light))
        .unwrap();
    assert!(editor
        .edit(&mut host, old, Edit::Theme(Theme::Dark))
        .is_none());
    assert!(editor.commit(&mut host, old).is_none());
    assert!(editor.set_hotkey(&mut host, old, "Ctrl+K").is_none());
    editor.commit(&mut host, new).unwrap();
    assert_eq!(stored(&host).theme, Theme::Light);
    assert_eq!(host.previews, [Theme::Light]);
}

#[test]
fn a_failed_save_stays_pending_and_is_written_by_the_next_save() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor.edit(&mut host, session, Edit::Limit(25)).unwrap();
    host.write_fails = true;
    let view = editor.commit(&mut host, session).unwrap();
    assert_eq!(view.unsaved, [Field::Limit]);
    assert!(view.problem.unwrap().contains("Not saved"));
    assert_eq!(view.settings.limit, 25);
    assert!(host.applied.is_empty());
    host.write_fails = false;
    editor.edit(&mut host, session, Edit::Fuzzy(false)).unwrap();
    let view = editor.commit(&mut host, session).unwrap();
    assert_eq!((stored(&host).limit, stored(&host).fuzzy), (25, false));
    assert!(view.unsaved.is_empty() && view.problem.is_none());
    assert_eq!(host.applied, [Field::Limit, Field::Fuzzy]);
}

#[test]
fn a_pending_edit_wins_over_a_hand_edit_of_the_same_field() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor.edit(&mut host, session, Edit::Limit(25)).unwrap();
    host.write_fails = true;
    editor.hide(&mut host);
    assert_eq!(host.notes.len(), 1);
    host.write_fails = false;
    host.file = Some(r#"{ "limit": 80, "fuzzy": false }"#.into());
    editor.open(&mut host);
    let file = stored(&host);
    assert_eq!((file.limit, file.fuzzy), (25, false));
}

#[test]
fn a_failed_save_on_hide_returns_the_window_to_the_theme_in_effect() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor
        .edit(&mut host, session, Edit::Theme(Theme::Dark))
        .unwrap();
    host.write_fails = true;
    editor.hide(&mut host);
    assert_eq!(host.previews, [Theme::Dark, Theme::System]);
    assert!(host.notes[0].contains("disk full"));
}

#[test]
fn an_unreadable_file_writes_nothing_and_keeps_the_settings_in_effect() {
    let (mut editor, mut host) = started();
    host.file = Some("{ not json".into());
    let view = editor.open(&mut host);
    assert!(view.problem.unwrap().contains("not valid"));
    assert_eq!(view.settings, defaults());
    editor
        .edit(&mut host, view.session, Edit::Fuzzy(false))
        .unwrap();
    let view = editor.commit(&mut host, view.session).unwrap();
    assert_eq!(host.file.as_deref(), Some("{ not json"));
    assert_eq!(view.unsaved, [Field::Fuzzy]);
    assert!(host.applied.is_empty());
    host.unreadable = true;
    let view = editor.open(&mut host);
    assert!(view.problem.unwrap().contains("Cannot read"));
}

#[test]
fn opening_applies_a_hand_edit_and_an_invalid_field_keeps_its_value_in_effect() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor.edit(&mut host, session, Edit::Limit(30)).unwrap();
    editor.hide(&mut host);
    host.applied.clear();
    host.file = Some(r#"{ "theme": "dark", "limit": "many" }"#.into());
    let view = editor.open(&mut host);
    assert_eq!(view.settings.theme, Theme::Dark);
    assert_eq!(view.settings.limit, 30);
    assert!(view.problem.unwrap().contains("limit"));
    assert_eq!(host.applied, [Field::Theme]);
    assert_eq!(host.writes, 1);
}

#[test]
fn a_missing_file_is_written_again() {
    let (mut editor, mut host) = started();
    host.file = None;
    editor.open(&mut host);
    assert_eq!(stored(&host), defaults());
}

#[test]
fn a_field_that_fails_to_apply_is_retried() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor
        .edit(&mut host, session, Edit::Autostart(false))
        .unwrap();
    host.apply_fails = vec![Field::Autostart];
    let view = editor.commit(&mut host, session).unwrap();
    assert!(!stored(&host).autostart);
    assert_eq!(view.errors[0].field, Field::Autostart);
    host.apply_fails.clear();
    let view = editor.commit(&mut host, session).unwrap();
    assert!(view.errors.is_empty());
    assert_eq!(host.applied, [Field::Autostart]);
}

#[test]
fn a_new_hotkey_is_registered_before_the_old_one_is_released() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    let view = editor.set_hotkey(&mut host, session, "Ctrl+K").unwrap();
    assert_eq!(view.active_hotkey.as_deref(), Some("Ctrl+K"));
    assert_eq!(host.registered, ["Ctrl+K"]);
    assert_eq!(host.published, ["Ctrl+K"]);
    assert_eq!(stored(&host).hotkey, "Ctrl+K");
}

#[test]
fn the_same_hotkey_registers_nothing_and_repairs_the_file() {
    let (mut editor, mut host) = started();
    host.file = Some(r#"{ "hotkey": "Ctrl+K" }"#.into());
    host.register_fails = vec!["Ctrl+K".into()];
    let view = editor.open(&mut host);
    assert!(view.hotkey_error.unwrap().contains("Alt+Space is active"));
    let view = editor
        .set_hotkey(&mut host, view.session, "alt+SPACE")
        .unwrap();
    assert!(view.hotkey_error.is_none());
    assert_eq!(host.registered, ["Alt+Space"]);
    assert!(host.published.is_empty());
    assert_eq!(stored(&host).hotkey, "alt+SPACE");
}

#[test]
fn a_refused_hotkey_keeps_the_old_one() {
    let (mut editor, mut host) = started();
    host.register_fails = vec!["Ctrl+K".into()];
    let session = editor.open(&mut host).session;
    let view = editor.set_hotkey(&mut host, session, "Ctrl+K").unwrap();
    assert_eq!(
        hotkey_refusal(&view),
        Some("Ctrl+K is used by another program.")
    );
    assert_eq!(view.active_hotkey.as_deref(), Some("Alt+Space"));
    assert_eq!(stored(&host).hotkey, "Alt+Space");
    let view = editor.set_hotkey(&mut host, session, "Ctrl+bad").unwrap();
    assert_eq!(
        hotkey_refusal(&view),
        Some("Ctrl+bad couldn't be registered.")
    );
    host.register_breaks = vec!["Ctrl+L".into()];
    let view = editor.set_hotkey(&mut host, session, "Ctrl+L").unwrap();
    assert_eq!(
        hotkey_refusal(&view),
        Some("Ctrl+L couldn't be registered.")
    );
    assert_eq!(view.active_hotkey.as_deref(), Some("Alt+Space"));
}

#[test]
fn a_hotkey_that_cannot_be_saved_is_released_or_kept_for_cleanup() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    host.write_fails = true;
    let view = editor.set_hotkey(&mut host, session, "Ctrl+K").unwrap();
    assert!(view.refused.unwrap().message.contains("cannot save"));
    assert_eq!(view.active_hotkey.as_deref(), Some("Alt+Space"));
    assert_eq!(host.registered, ["Alt+Space"]);
    host.unregister_fails = vec!["Ctrl+J".into()];
    editor.set_hotkey(&mut host, session, "Ctrl+J").unwrap();
    assert_eq!(host.registered, ["Alt+Space", "Ctrl+J"]);
    host.unregister_fails.clear();
    editor.hide(&mut host);
    assert_eq!(host.registered, ["Alt+Space"]);
    assert!(host.published.is_empty());
}

#[test]
fn an_old_hotkey_that_cannot_be_released_is_retried() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    host.unregister_fails = vec!["Alt+Space".into()];
    editor.set_hotkey(&mut host, session, "Ctrl+K").unwrap();
    assert_eq!(host.registered, ["Alt+Space", "Ctrl+K"]);
    host.unregister_fails.clear();
    editor.commit(&mut host, session).unwrap();
    assert_eq!(host.registered, ["Ctrl+K"]);
}

#[test]
fn recording_is_allowed_only_in_the_open_latest_session() {
    let (mut editor, mut host) = started();
    assert_eq!(
        editor.record(&mut host, 0, true),
        Some(false),
        "no session is open yet"
    );
    let session = editor.open(&mut host).session;
    assert_eq!(editor.record(&mut host, session, true), Some(true));
    assert_eq!(editor.record(&mut host, session, false), Some(false));
    editor.hide(&mut host);
    assert_eq!(editor.record(&mut host, session, true), Some(false));
    let next = editor.open(&mut host).session;
    assert_eq!(
        editor.record(&mut host, session, true),
        None,
        "an older session's request changes nothing"
    );
    assert_eq!(editor.record(&mut host, session, false), None);
    assert_eq!(host.registered, ["Alt+Space"], "and registers nothing");
    assert!(!editor.is_latest(session) && editor.is_latest(next));
    assert_eq!(editor.record(&mut host, next, true), Some(true));
}

fn chords(editor: &Editor, host: &Fake) -> Vec<String> {
    editor
        .captured(host)
        .into_iter()
        .map(|(_, chord)| chord)
        .collect()
}

#[test]
fn recording_captures_the_system_chords_but_the_active_and_a_taken_one() {
    let (mut editor, mut host) = started();
    host.register_fails = vec!["Win+Alt+Space".into()];
    let session = editor.open(&mut host).session;
    editor.record(&mut host, session, true).unwrap();
    assert_eq!(
        host.registered,
        ["Alt+Space", "Alt+Shift+Space", "Win+Alt+Shift+Space"]
    );
    assert_eq!(
        chords(&editor, &host),
        ["Alt+Shift+Space", "Win+Alt+Shift+Space"]
    );
    let ids: Vec<u32> = editor
        .captured(&host)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(
        ids,
        [
            identity("Alt+Shift+Space").unwrap(),
            identity("Win+Alt+Shift+Space").unwrap()
        ]
    );
    editor.record(&mut host, session, false).unwrap();
    assert_eq!(host.registered, ["Alt+Space"]);
    assert!(chords(&editor, &host).is_empty());
}

#[test]
fn the_captured_chords_are_released_by_a_hide_a_close_and_a_new_hotkey() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor.record(&mut host, session, true).unwrap();
    editor.hide(&mut host);
    assert_eq!(host.registered, ["Alt+Space"], "hide");

    let session = editor.open(&mut host).session;
    editor.record(&mut host, session, true).unwrap();
    editor.close(&mut host, session);
    assert_eq!(host.registered, ["Alt+Space"], "close");

    let session = editor.open(&mut host).session;
    editor.record(&mut host, session, true).unwrap();
    let view = editor
        .set_hotkey(&mut host, session, "Alt+Shift+Space")
        .unwrap();
    assert_eq!(view.hotkey_error, None);
    assert_eq!(view.active_hotkey.as_deref(), Some("Alt+Shift+Space"));
    assert_eq!(
        host.registered,
        ["Alt+Shift+Space"],
        "a captured chord is released before it is registered as the hotkey"
    );
    assert_eq!(stored(&host).hotkey, "Alt+Shift+Space");
    assert!(chords(&editor, &host).is_empty());
}

#[test]
fn a_captured_chord_that_cannot_be_released_is_retried() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor.record(&mut host, session, true).unwrap();
    host.unregister_fails = vec!["Alt+Shift+Space".into()];
    editor.record(&mut host, session, false).unwrap();
    assert_eq!(host.registered, ["Alt+Space", "Alt+Shift+Space"]);
    assert!(chords(&editor, &host).is_empty(), "no longer recording");
    host.unregister_fails.clear();
    editor.commit(&mut host, session).unwrap();
    assert_eq!(host.registered, ["Alt+Space"]);
}

#[test]
fn a_close_commits_like_a_hide_and_an_older_close_changes_nothing() {
    let (mut editor, mut host) = started();
    let first = editor.open(&mut host).session;
    editor.edit(&mut host, first, Edit::Limit(25)).unwrap();
    editor.close(&mut host, first);
    assert_eq!(stored(&host).limit, 25);
    editor.edit(&mut host, first, Edit::Fuzzy(false)).unwrap();
    assert!(!stored(&host).fuzzy, "a trailing edit is committed at once");

    let second = editor.open(&mut host).session;
    editor.close(&mut host, first);
    editor
        .edit(&mut host, second, Edit::History(false))
        .unwrap();
    assert!(stored(&host).history, "the newer session is still open");
    assert_eq!(editor.record(&mut host, second, true), Some(true));
}

#[test]
fn a_reload_applies_a_hand_edit_without_writing() {
    let (mut editor, mut host) = started();
    host.file = Some(r#"{ "theme": "dark", "hotkey": "Ctrl+K" }"#.into());
    editor.reload(&mut host);
    assert_eq!(host.applied, [Field::Theme]);
    assert_eq!(host.registered, ["Ctrl+K"]);
    assert_eq!(host.published, ["Ctrl+K"]);
    assert_eq!(host.writes, 0);
    assert!(host.notes.is_empty());
    let view = editor.open(&mut host);
    assert_eq!(view.settings.theme, Theme::Dark);
    assert_eq!(view.active_hotkey.as_deref(), Some("Ctrl+K"));
}

#[test]
fn a_reload_waits_while_settings_is_open_or_an_edit_is_pending() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    host.file = Some(r#"{ "theme": "dark" }"#.into());
    editor.reload(&mut host);
    assert!(host.applied.is_empty(), "open");
    editor.close(&mut host, session);
    assert_eq!(host.applied, [Field::Theme], "the close reads the file");

    let session = editor.open(&mut host).session;
    editor.edit(&mut host, session, Edit::Limit(25)).unwrap();
    host.write_fails = true;
    editor.hide(&mut host);
    host.write_fails = false;
    host.file = Some(r#"{ "theme": "light" }"#.into());
    let writes = host.writes;
    editor.reload(&mut host);
    assert_eq!(host.applied, [Field::Theme], "an edit is pending");
    assert_eq!(host.writes, writes);
}

#[test]
fn a_reload_leaves_a_missing_file_alone_and_applies_its_copy_later() {
    let (mut editor, mut host) = started();
    host.file = None;
    editor.reload(&mut host);
    assert_eq!(
        host.file, None,
        "an editor may be about to rename its copy in"
    );
    assert_eq!(host.writes, 0);
    host.file = Some(r#"{ "theme": "dark" }"#.into());
    editor.reload(&mut host);
    assert_eq!(host.applied, [Field::Theme]);
    assert_eq!(host.writes, 0);
}

#[test]
fn a_reload_tells_a_new_problem_once_and_applies_nothing_of_it() {
    let (mut editor, mut host) = started();
    host.file = Some(r#"{ "limit": "many", "hotkey": "Alt+Space" }"#.into());
    editor.reload(&mut host);
    editor.reload(&mut host);
    assert_eq!(host.notes.len(), 1);
    assert!(host.notes[0].contains("limit"));

    host.file = Some("{ not json".into());
    editor.reload(&mut host);
    editor.reload(&mut host);
    assert_eq!(host.notes.len(), 2);
    assert!(host.notes[1].contains("not valid"));

    host.file = Some(r#"{ "hotkey": "Ctrl+K" }"#.into());
    host.register_fails = vec!["Ctrl+K".into()];
    editor.reload(&mut host);
    editor.reload(&mut host);
    assert_eq!(host.notes.len(), 3);
    assert_eq!(
        host.notes[2],
        "Ctrl+K is used by another program; Alt+Space is active."
    );
    assert!(host.applied.is_empty());
    assert_eq!(host.registered, ["Alt+Space"]);
    assert_eq!(host.writes, 0);
}

#[test]
fn a_reload_after_the_editors_own_write_changes_nothing() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor.edit(&mut host, session, Edit::Limit(25)).unwrap();
    editor.close(&mut host, session);
    assert_eq!((host.writes, host.applied.len()), (1, 1));
    editor.reload(&mut host);
    assert_eq!((host.writes, host.applied.len()), (1, 1));
    assert!(host.notes.is_empty());
}

#[test]
fn views_carry_a_growing_revision() {
    let (mut editor, mut host) = started();
    let first = editor.open(&mut host);
    let second = editor
        .edit(&mut host, first.session, Edit::Updates(false))
        .unwrap();
    assert!(second.revision > first.revision);
    assert_eq!(second.version, env!("CARGO_PKG_VERSION"));
}

#[test]
fn a_missing_file_is_recreated_after_the_hide_commit_with_the_edit() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor.edit(&mut host, session, Edit::Limit(25)).unwrap();
    host.file = None;
    editor.hide(&mut host);
    let writes = host.writes;
    assert_eq!(editor.recreate(&mut host), Ok(()));
    assert_eq!(host.writes, writes, "the hide had already written it");
    assert_eq!(stored(&host).limit, 25);

    host.file = None;
    assert_eq!(editor.recreate(&mut host), Ok(()));
    assert_eq!(
        stored(&host).limit,
        25,
        "recreated from the settings in effect"
    );

    host.file = None;
    host.write_fails = true;
    assert!(editor
        .recreate(&mut host)
        .unwrap_err()
        .to_string()
        .contains("disk full"));
}

#[test]
fn recording_the_shortcut_the_file_already_names_writes_nothing() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    host.write_fails = true;
    let view = editor.set_hotkey(&mut host, session, "alt+SPACE").unwrap();
    assert_eq!(
        view.hotkey_error, None,
        "a read-only file is no error for a no-op"
    );
    assert_eq!(host.writes, 0);
}

#[test]
fn a_problem_from_the_start_is_retried_and_settled_by_a_later_apply() {
    let settings = defaults();
    let mut host = Fake {
        file: Some(serde_json::to_string(&settings).unwrap()),
        registered: vec![settings.hotkey.clone()],
        apply_fails: vec![Field::Autostart],
        ..Fake::default()
    };
    let mut start = Start::default();
    start
        .errors
        .insert(Field::Autostart, "at login: denied".into());
    start.warnings.insert(Field::History, "loaded empty".into());
    let mut editor = Editor::new(settings.clone(), Some(settings.hotkey), true, start);
    let view = editor.open(&mut host);
    assert_eq!(
        view.errors,
        [FieldNote {
            field: Field::Autostart,
            message: "refused".into()
        }],
        "retried at the open"
    );
    assert_eq!(view.warnings[0].field, Field::History);
    host.apply_fails.clear();
    let view = editor.commit(&mut host, view.session).unwrap();
    assert!(view.errors.is_empty());
    assert_eq!(host.applied, [Field::Autostart]);
    assert_eq!(
        view.warnings.len(),
        1,
        "kept until history is applied again"
    );
    editor
        .edit(&mut host, view.session, Edit::History(false))
        .unwrap();
    let view = editor.commit(&mut host, view.session).unwrap();
    assert!(view.warnings.is_empty());
}

#[test]
fn a_field_applied_with_a_warning_keeps_it_until_applied_without_one() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    host.warn_on = vec![Field::History];
    editor
        .edit(&mut host, session, Edit::History(false))
        .unwrap();
    let view = editor.commit(&mut host, session).unwrap();
    assert_eq!(
        view.warnings,
        [FieldNote {
            field: Field::History,
            message: "loaded empty".into()
        }]
    );
    assert!(view.errors.is_empty());
    assert_eq!(host.logged, ["settings: History: loaded empty"]);
    host.warn_on.clear();
    editor
        .edit(&mut host, session, Edit::History(true))
        .unwrap();
    assert!(editor
        .commit(&mut host, session)
        .unwrap()
        .warnings
        .is_empty());
}

#[test]
fn a_hand_edit_applied_with_a_warning_notifies_it_once() {
    let (mut editor, mut host) = started();
    host.warn_on = vec![Field::History];
    host.file = Some(r#"{ "history": false }"#.into());
    editor.reload(&mut host);
    editor.reload(&mut host);
    assert_eq!(host.notes, ["loaded empty"]);
    assert!(host.logged.is_empty(), "{:?}", host.logged);
}

fn starting_with_an_autostart_error(error: &str) -> (Editor, Fake) {
    let settings = defaults();
    let host = Fake {
        file: Some(serde_json::to_string(&settings).unwrap()),
        registered: vec![settings.hotkey.clone()],
        apply_fails: vec![Field::Autostart],
        apply_error: Some(error.into()),
        ..Fake::default()
    };
    let mut start = Start::default();
    start.errors.insert(Field::Autostart, error.into());
    let editor = Editor::new(settings.clone(), Some(settings.hotkey), true, start);
    (editor, host)
}

#[test]
fn an_apply_error_the_start_reported_is_retried_without_being_logged_again() {
    let (mut editor, mut host) = starting_with_an_autostart_error("at login: denied");
    editor.reload(&mut host);
    editor.reload(&mut host);
    let session = editor.open(&mut host).session;
    editor.commit(&mut host, session).unwrap();
    editor.hide(&mut host);
    assert!(
        host.logged.is_empty() && host.notes.is_empty(),
        "{:?} {:?}",
        host.logged,
        host.notes
    );
    assert_eq!(editor.view().errors[0].message, "at login: denied");

    host.apply_fails.clear();
    editor.reload(&mut host);
    assert!(editor.view().errors.is_empty());
    assert_eq!(host.applied, [Field::Autostart]);
    assert!(host.logged.is_empty() && host.notes.is_empty());
}

#[test]
fn a_reload_that_fails_to_apply_is_told_once_by_its_notification_alone() {
    let (mut editor, mut host) = started();
    host.apply_fails = vec![Field::Autostart];
    host.file = Some(r#"{ "autostart": false }"#.into());
    editor.reload(&mut host);
    editor.reload(&mut host);
    assert_eq!(host.notes, ["refused"]);

    host.apply_error = Some("access denied".into());
    editor.reload(&mut host);
    editor.reload(&mut host);
    assert_eq!(host.notes, ["refused", "access denied"]);
    assert!(host.logged.is_empty(), "{:?}", host.logged);
}

#[test]
fn an_apply_error_from_the_page_is_logged_when_it_is_new_or_changes() {
    let (mut editor, mut host) = started();
    host.apply_fails = vec![Field::Autostart];
    let session = editor.open(&mut host).session;
    editor
        .edit(&mut host, session, Edit::Autostart(false))
        .unwrap();
    editor.commit(&mut host, session).unwrap();
    editor.commit(&mut host, session).unwrap();
    editor.hide(&mut host);
    let session = editor.open(&mut host).session;
    assert_eq!(host.logged, ["settings: cannot apply Autostart: refused"]);

    host.apply_error = Some("access denied".into());
    editor.commit(&mut host, session).unwrap();
    editor.commit(&mut host, session).unwrap();
    assert_eq!(
        host.logged[1..],
        ["settings: cannot apply Autostart: access denied"]
    );

    host.apply_fails.clear();
    editor.commit(&mut host, session).unwrap();
    host.apply_fails = vec![Field::Autostart];
    editor
        .edit(&mut host, session, Edit::Autostart(true))
        .unwrap();
    editor.commit(&mut host, session).unwrap();
    assert_eq!(
        host.logged[2..],
        ["settings: cannot apply Autostart: access denied"],
        "a recurrence after a success is new"
    );
    assert!(host.notes.is_empty(), "{:?}", host.notes);
}

#[test]
fn a_save_that_keeps_failing_is_logged_once_until_it_changes() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor.edit(&mut host, session, Edit::Limit(25)).unwrap();
    host.write_fails = true;
    editor.commit(&mut host, session).unwrap();
    editor.commit(&mut host, session).unwrap();
    let session = editor.open(&mut host).session;
    assert_eq!(host.logged, ["settings: Not saved: disk full"]);

    host.unreadable = true;
    editor.commit(&mut host, session).unwrap();
    editor.commit(&mut host, session).unwrap();
    assert_eq!(
        host.logged[1..],
        ["settings: Cannot read the settings file: locked"]
    );

    host.unreadable = false;
    host.write_fails = false;
    editor.commit(&mut host, session).unwrap();
    editor.edit(&mut host, session, Edit::Limit(30)).unwrap();
    host.write_fails = true;
    editor.commit(&mut host, session).unwrap();
    assert_eq!(
        host.logged[2..],
        ["settings: Not saved: disk full"],
        "a recurrence after a save is new"
    );
    assert!(host.notes.is_empty(), "{:?}", host.notes);
}

#[test]
fn a_failed_save_at_a_hide_is_logged_by_its_notification_alone() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor.edit(&mut host, session, Edit::Limit(25)).unwrap();
    host.write_fails = true;
    editor.hide(&mut host);
    assert_eq!(
        host.notes,
        ["Your settings could not be saved. Not saved: disk full"]
    );
    editor.open(&mut host);
    assert!(host.logged.is_empty(), "{:?}", host.logged);
}

#[test]
fn an_unreadable_file_is_logged_once_however_often_settings_opens() {
    let (mut editor, mut host) = started();
    host.unreadable = true;
    editor.open(&mut host);
    editor.hide(&mut host);
    let session = editor.open(&mut host).session;
    editor.commit(&mut host, session).unwrap();
    assert_eq!(
        host.logged,
        ["settings: Cannot read the settings file: locked"]
    );
    assert!(host.notes.is_empty(), "{:?}", host.notes);

    let (mut editor, mut host) = started();
    host.unreadable = true;
    editor.reload(&mut host);
    assert_eq!(host.notes, ["Cannot read the settings file: locked"]);
    editor.open(&mut host);
    editor.hide(&mut host);
    assert!(
        host.logged.is_empty(),
        "told by the reload: {:?}",
        host.logged
    );

    let settings = defaults();
    let mut host = Fake {
        unreadable: true,
        registered: vec![settings.hotkey.clone()],
        ..Fake::default()
    };
    let start = Start {
        file: Some(FileProblem::Unreadable("locked".into())),
        ..Start::default()
    };
    let mut editor = Editor::new(settings.clone(), Some(settings.hotkey), true, start);
    editor.open(&mut host);
    editor.hide(&mut host);
    assert!(
        host.logged.is_empty() && host.notes.is_empty(),
        "told by the start: {:?} {:?}",
        host.logged,
        host.notes
    );
}

#[test]
fn a_read_between_two_failed_saves_does_not_make_the_failure_new() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor.edit(&mut host, session, Edit::Limit(25)).unwrap();
    host.write_fails = true;
    editor.commit(&mut host, session).unwrap();
    let view = editor.set_hotkey(&mut host, session, "Ctrl+K").unwrap();
    assert!(view.refused.is_some());
    editor.commit(&mut host, session).unwrap();
    assert_eq!(host.logged, ["settings: Not saved: disk full"]);

    host.write_fails = false;
    editor.set_hotkey(&mut host, session, "Ctrl+J").unwrap();
    host.write_fails = true;
    editor.commit(&mut host, session).unwrap();
    assert_eq!(
        host.logged[1..],
        ["settings: Not saved: disk full"],
        "the hotkey's write worked in between"
    );
}

#[test]
fn a_read_failure_that_recovers_and_returns_is_new() {
    let (mut editor, mut host) = started();
    host.unreadable = true;
    editor.reload(&mut host);
    assert_eq!(host.notes, ["Cannot read the settings file: locked"]);
    host.unreadable = false;
    editor.reload(&mut host);
    host.unreadable = true;
    editor.open(&mut host);
    assert_eq!(
        host.logged,
        ["settings: Cannot read the settings file: locked"]
    );
}

#[test]
fn a_failed_flush_is_left_to_its_caller_and_remembered_once_it_is_received() {
    let failing = || {
        let (mut editor, mut host) = started();
        let session = editor.open(&mut host).session;
        editor.edit(&mut host, session, Edit::Limit(25)).unwrap();
        host.write_fails = true;
        (editor, host, session)
    };

    let (mut editor, mut host, session) = failing();
    let failure = editor.flush(&mut host, 1).unwrap_err();
    assert_eq!(failure, Failure::Write("Not saved: disk full".into()));
    assert!(host.logged.is_empty() && host.notes.is_empty());
    editor.told(failure);
    editor.commit(&mut host, session).unwrap();
    assert!(host.logged.is_empty(), "{:?}", host.logged);

    let (mut editor, mut host, session) = failing();
    editor.flush(&mut host, 1).unwrap_err();
    editor.commit(&mut host, session).unwrap();
    assert_eq!(
        host.logged,
        ["settings: Not saved: disk full"],
        "a caller that timed out never told it"
    );

    let (mut editor, mut host, _) = failing();
    editor.hide(&mut host);
    assert_eq!(host.notes.len(), 1);
    editor.flush(&mut host, 1).unwrap_err();
    assert_eq!(host.notes.len(), 1, "the install says it: {:?}", host.notes);
    assert!(host.logged.is_empty(), "{:?}", host.logged);

    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    host.unreadable = true;
    assert_eq!(editor.flush(&mut host, 1), Ok(()));
    assert!(editor.edit(&mut host, session, Edit::Limit(30)).is_none());
    assert_eq!(
        host.logged,
        ["settings: Cannot read the settings file: locked"],
        "nothing to save: no caller reports it"
    );
}

#[test]
fn a_failed_recreate_is_left_to_its_caller() {
    for pending in [false, true] {
        let (mut editor, mut host) = started();
        if pending {
            let session = editor.open(&mut host).session;
            editor.edit(&mut host, session, Edit::Limit(25)).unwrap();
            host.write_fails = true;
            editor.hide(&mut host);
        }
        host.file = None;
        host.write_fails = true;
        let notes = host.notes.len();
        let failure = editor.recreate(&mut host).unwrap_err();
        assert_eq!(failure, Failure::Write("Not saved: disk full".into()));
        assert_eq!(host.notes.len(), notes, "{pending}: {:?}", host.notes);
        assert!(host.logged.is_empty(), "{pending}: {:?}", host.logged);

        editor.told(failure);
        editor.reload(&mut host);
        editor.open(&mut host);
        assert!(host.logged.is_empty(), "{pending}: {:?}", host.logged);
    }
}

#[test]
fn a_refused_hotkey_is_said_until_the_page_moves_on_and_the_configured_one_stays_flagged() {
    let (mut editor, mut host) = started();
    host.file = Some(r#"{ "hotkey": "Ctrl+K" }"#.into());
    host.register_fails = vec!["Ctrl+K".into(), "Ctrl+J".into()];
    let view = editor.open(&mut host);
    let session = view.session;
    assert!(view.hotkey_error.is_some());
    assert_eq!(view.refused, None);
    let view = editor.set_hotkey(&mut host, session, "Ctrl+J").unwrap();
    assert_eq!(
        hotkey_refusal(&view),
        Some("Ctrl+J is used by another program.")
    );
    assert!(view.hotkey_error.is_some());
    let view = editor.commit(&mut host, session).unwrap();
    assert_eq!(view.refused, None, "cleared by the commit");
    assert!(
        view.hotkey_error.is_some(),
        "the configured one still is not in effect"
    );

    editor.set_hotkey(&mut host, session, "Ctrl+J").unwrap();
    assert_eq!(editor.record(&mut host, session, true), Some(true));
    assert_eq!(editor.view().refused, None, "cleared by a recording");

    editor.set_hotkey(&mut host, session, "Ctrl+J").unwrap();
    let view = editor.set_hotkey(&mut host, session, "Ctrl+L").unwrap();
    assert_eq!((view.refused, view.hotkey_error), (None, None));
}

#[test]
fn a_flush_saves_and_seals_until_its_own_attempt_unseals() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor.edit(&mut host, session, Edit::Limit(25)).unwrap();
    editor.flush(&mut host, 1).unwrap();
    assert_eq!(stored(&host).limit, 25);
    assert_eq!(host.applied, [Field::Limit]);
    assert_eq!(editor.edit(&mut host, session, Edit::Limit(30)), None);
    assert_eq!(editor.set_hotkey(&mut host, session, "Ctrl+K"), None);
    assert_eq!(editor.record(&mut host, session, true), Some(false));
    assert_eq!(host.registered, ["Alt+Space"]);
    editor.unseal(2);
    assert_eq!(editor.edit(&mut host, session, Edit::Limit(30)), None);
    editor.unseal(1);
    assert!(editor.edit(&mut host, session, Edit::Limit(30)).is_some());

    editor.flush(&mut host, 2).unwrap();
    editor.unseal(1);
    assert_eq!(
        editor.edit(&mut host, session, Edit::Limit(35)),
        None,
        "an older attempt's unseal leaves a newer seal"
    );
    editor.unseal(2);
    assert!(editor.edit(&mut host, session, Edit::Limit(35)).is_some());
}

#[test]
fn a_flush_that_cannot_save_seals_nothing() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor.edit(&mut host, session, Edit::Limit(25)).unwrap();
    host.write_fails = true;
    assert!(editor
        .flush(&mut host, 1)
        .unwrap_err()
        .to_string()
        .contains("disk full"));
    let view = editor.edit(&mut host, session, Edit::Limit(30)).unwrap();
    assert_eq!(view.unsaved, [Field::Limit]);
}

#[test]
fn the_current_view_is_given_only_for_the_open_latest_session() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor.edit(&mut host, session, Edit::Limit(25)).unwrap();
    host.write_fails = true;
    assert!(editor.flush(&mut host, 1).is_err());
    let view = editor.current(session).unwrap();
    assert_eq!(
        view.unsaved,
        [Field::Limit],
        "the failed save's marker reaches the page"
    );
    assert!(editor.current(session + 1).is_none());
    editor.close(&mut host, session);
    assert!(editor.current(session).is_none());
}

#[test]
fn a_combination_another_program_holds_is_named_and_recording_goes_on() {
    let (mut editor, mut host) = started();
    host.taken = vec!["Ctrl+Alt+F9".into()];
    let session = editor.open(&mut host).session;
    assert_eq!(editor.record(&mut host, session, true), Some(true));
    let captured = host.registered.clone();
    let view = editor
        .taken(&mut host, session, Field::Hotkey, "Ctrl+Alt+F9", 0x78)
        .unwrap();
    assert_eq!(hotkey_refusal(&view), Some(used("Ctrl+Alt+F9").as_str()));
    assert_eq!(release_probes(&host), [("Ctrl+Alt+F9".to_owned(), 0x78)]);
    assert_eq!(host.registered, captured, "the captured chords stay held");
    assert_eq!(view.active_hotkey.as_deref(), Some("Alt+Space"));
    assert_eq!(editor.record(&mut host, session, false), Some(false));
    assert_eq!(editor.record(&mut host, session, true), Some(true));
    assert_eq!(editor.view().refused, None);
}

#[test]
fn a_free_combination_a_failed_probe_and_a_key_compass_holds_say_nothing() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor.record(&mut host, session, true).unwrap();
    assert_eq!(
        editor.taken(&mut host, session, Field::Hotkey, "Ctrl+Alt+F9", 0x78),
        None
    );
    host.probe_fails = true;
    assert_eq!(
        editor.taken(&mut host, session, Field::Hotkey, "Ctrl+Alt+F9", 0x78),
        None
    );
    host.probe_fails = false;
    host.taken = vec!["Ctrl+Space".into(), "Ctrl+Shift+NumpadEnter".into()];
    let probes = release_probes(&host).len();
    assert_eq!(
        editor.taken(&mut host, session, Field::Hotkey, "Ctrl+Space", 0x20),
        None
    );
    editor.set_hotkey(&mut host, session, "Ctrl+Enter").unwrap();
    assert_eq!(
        editor.taken(
            &mut host,
            session,
            Field::Hotkey,
            "Ctrl+Shift+NumpadEnter",
            0x0D
        ),
        None,
        "Enter and the keypad's Enter are one key"
    );
    assert_eq!(
        release_probes(&host).len(),
        probes,
        "a key Compass holds is not probed"
    );
    assert_eq!(editor.view().refused, None);
}

#[test]
fn a_release_outside_the_latest_open_session_says_nothing() {
    let (mut editor, mut host) = started();
    host.taken = vec!["Ctrl+Alt+F9".into()];
    let session = editor.open(&mut host).session;
    assert_eq!(
        editor.taken(&mut host, session + 1, Field::Hotkey, "Ctrl+Alt+F9", 0x78),
        None
    );
    editor.flush(&mut host, 1).unwrap();
    assert_eq!(
        editor.taken(&mut host, session, Field::Hotkey, "Ctrl+Alt+F9", 0x78),
        None
    );
    editor.unseal(1);
    editor.close(&mut host, session);
    assert_eq!(
        editor.taken(&mut host, session, Field::Hotkey, "Ctrl+Alt+F9", 0x78),
        None
    );
    assert!(release_probes(&host).is_empty());
}

fn holding(active: Option<&str>) -> (Editor, Fake) {
    let settings = Settings {
        hotkey: active.unwrap_or("Ctrl+K").to_owned(),
        ..Settings::default()
    };
    let host = Fake {
        file: Some(serde_json::to_string(&settings).unwrap()),
        registered: active.iter().map(|hotkey| hotkey.to_string()).collect(),
        ..Fake::default()
    };
    let editor = Editor::new(settings, active.map(str::to_owned), true, Start::default());
    (editor, host)
}

#[test]
fn a_configured_hotkey_that_cannot_be_registered_is_said_without_the_librarys_text() {
    let (mut editor, mut host) = started();
    host.file = Some(r#"{ "hotkey": "Ctrl+K" }"#.into());
    host.register_breaks = vec!["Ctrl+K".into()];
    editor.reload(&mut host);
    assert_eq!(
        host.notes,
        ["Ctrl+K couldn't be registered; Alt+Space is active."]
    );

    host.file = Some(r#"{ "hotkey": "Ctrl+bad" }"#.into());
    editor.reload(&mut host);
    assert_eq!(
        host.notes[1],
        "Ctrl+bad couldn't be registered; Alt+Space is active."
    );

    let (mut editor, mut host) = holding(None);
    host.register_fails = vec!["Ctrl+K".into()];
    let view = editor.open(&mut host);
    assert_eq!(
        view.hotkey_error.as_deref(),
        Some("Ctrl+K is used by another program; no shortcut is active.")
    );
    assert!(!view.hotkey_error.unwrap().contains("HotKey"));
}

#[test]
fn a_hand_edit_to_the_same_native_chord_keeps_the_registration_in_effect() {
    for (active, edited) in [
        ("Ctrl+Enter", "Ctrl+NumpadEnter"),
        ("Ctrl+E", "Ctrl+NumpadEqual"),
        ("Ctrl+Pause", "Ctrl+MediaPause"),
    ] {
        let (mut editor, mut host) = holding(Some(active));
        host.file = Some(format!(r#"{{ "hotkey": "{edited}" }}"#));
        editor.reload(&mut host);
        let view = editor.view();
        assert_eq!(view.hotkey_error, None, "{edited}");
        assert_eq!(view.active_hotkey.as_deref(), Some(active));
        assert_eq!(host.registered, [active]);
        assert!(
            host.published.is_empty() && host.notes.is_empty(),
            "{edited}"
        );
    }
}

#[test]
fn a_hand_edit_to_the_same_key_with_other_modifiers_is_registered() {
    let (mut editor, mut host) = holding(Some("Ctrl+Enter"));
    host.file = Some(r#"{ "hotkey": "Ctrl+Shift+NumpadEnter" }"#.into());
    editor.reload(&mut host);
    let view = editor.view();
    assert_eq!(view.hotkey_error, None);
    assert_eq!(
        view.active_hotkey.as_deref(),
        Some("Ctrl+Shift+NumpadEnter")
    );
    assert_eq!(host.registered, ["Ctrl+Shift+NumpadEnter"]);
}

#[test]
fn recording_the_same_native_chord_saves_it_and_keeps_the_registration() {
    let (mut editor, mut host) = holding(Some("Ctrl+Enter"));
    let session = editor.open(&mut host).session;
    let view = editor
        .set_hotkey(&mut host, session, "Ctrl+NumpadEnter")
        .unwrap();
    assert_eq!((view.refused, view.hotkey_error), (None, None));
    assert_eq!(view.active_hotkey.as_deref(), Some("Ctrl+Enter"));
    assert_eq!(host.registered, ["Ctrl+Enter"]);
    assert!(host.published.is_empty());
    assert_eq!(stored(&host).hotkey, "Ctrl+NumpadEnter");
}

#[test]
fn the_hotkey_the_start_reported_is_not_notified_again_by_the_watchs_first_reload() {
    let settings = Settings {
        hotkey: "Ctrl+K".into(),
        ..defaults()
    };
    let mut host = Fake {
        file: Some(serde_json::to_string(&settings).unwrap()),
        registered: vec!["Alt+Space".into()],
        register_fails: vec!["Ctrl+K".into(), "Ctrl+J".into()],
        ..Fake::default()
    };
    let start = Start {
        hotkey: Some(Refusal::Taken(
            "HotKey already registered: HotKey { .. }".into(),
        )),
        ..Start::default()
    };
    let mut editor = Editor::new(settings, Some("Alt+Space".into()), true, start);
    assert_eq!(
        editor.view().hotkey_error.as_deref(),
        Some("Ctrl+K is used by another program; Alt+Space is active.")
    );
    editor.reload(&mut host);
    assert!(host.notes.is_empty(), "{:?}", host.notes);

    host.file = Some(r#"{ "hotkey": "Ctrl+J" }"#.into());
    editor.reload(&mut host);
    assert_eq!(
        host.notes,
        ["Ctrl+J is used by another program; Alt+Space is active."]
    );
}

fn started_from(name: &str, text: &str) -> (Editor, Fake) {
    let directory = std::env::temp_dir().join(format!(
        "compass-ui-editor-start-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    let file = crate::settings::path(&directory);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, text).unwrap();
    let (settings, problem, _) = crate::settings::load(&file);
    std::fs::remove_dir_all(&directory).unwrap();
    let host = Fake {
        file: Some(text.to_owned()),
        registered: vec![settings.hotkey.clone()],
        ..Fake::default()
    };
    let start = Start {
        file: problem,
        ..Start::default()
    };
    let editor = Editor::new(settings.clone(), Some(settings.hotkey), true, start);
    (editor, host)
}

#[test]
fn the_file_problem_the_start_reported_is_not_notified_again_by_the_watchs_first_reload() {
    for (name, text, told) in [
        (
            "invalid",
            "{\n",
            "The settings file is not valid: EOF while parsing",
        ),
        (
            "field",
            r#"{ "limit": 0 }"#,
            "In the settings file: limit: must be at least 1",
        ),
    ] {
        let (mut editor, mut host) = started_from(name, text);
        let seeded = editor.view().problem.unwrap();
        assert!(seeded.starts_with(told), "{name}: {seeded}");
        editor.reload(&mut host);
        editor.reload(&mut host);
        assert!(host.notes.is_empty(), "{name}: {:?}", host.notes);
        assert_eq!(editor.view().problem, Some(seeded), "{name}");
        assert!(host.applied.is_empty(), "{name}");
        assert_eq!(host.writes, 0, "{name}");
    }

    let settings = defaults();
    let mut host = Fake {
        unreadable: true,
        registered: vec![settings.hotkey.clone()],
        ..Fake::default()
    };
    let start = Start {
        file: Some(FileProblem::Unreadable("locked".into())),
        ..Start::default()
    };
    let mut editor = Editor::new(settings.clone(), Some(settings.hotkey), true, start);
    editor.reload(&mut host);
    assert!(host.notes.is_empty(), "{:?}", host.notes);
    assert_eq!(
        editor.view().problem.as_deref(),
        Some("Cannot read the settings file: locked")
    );
}

#[test]
fn the_watchs_first_reload_applies_a_file_fixed_since_the_start_and_tells_a_new_problem() {
    let (mut editor, mut host) = started_from("fixed", "{\n");
    host.file = Some(r#"{ "theme": "dark" }"#.into());
    editor.reload(&mut host);
    assert_eq!(host.applied, [Field::Theme]);
    assert!(host.notes.is_empty(), "{:?}", host.notes);
    assert_eq!(editor.view().problem, None);
    assert_eq!(editor.view().settings.theme, Theme::Dark);

    let (mut editor, mut host) = started_from("changed", "{\n");
    host.file = Some(r#"{ "limit": 0 }"#.into());
    editor.reload(&mut host);
    editor.reload(&mut host);
    assert_eq!(
        host.notes,
        ["In the settings file: limit: must be at least 1"]
    );

    let (mut editor, mut host) = started_from("broken", r#"{ "limit": 0 }"#);
    host.file = Some("{ not json".into());
    editor.reload(&mut host);
    assert_eq!(host.notes.len(), 1, "{:?}", host.notes);
    assert!(
        host.notes[0].starts_with("The settings file is not valid: "),
        "{:?}",
        host.notes
    );
}

#[test]
fn the_start_notice_names_the_reason_and_what_is_active() {
    let taken = Refusal::Taken("HotKey already registered: HotKey { .. }".into());
    let failed = Refusal::Failed("Access is denied. (os error 5)".into());
    assert_eq!(
        start_notice("Ctrl+Alt+F9", &taken, Some("Ctrl+Alt+Space")),
        "Ctrl+Alt+F9 is used by another program; Ctrl+Alt+Space is active."
    );
    assert_eq!(
        start_notice("Ctrl+Alt+F9", &failed, Some("Ctrl+Alt+Space")),
        "Ctrl+Alt+F9 couldn't be registered; Ctrl+Alt+Space is active."
    );
    assert_eq!(
        start_notice("Ctrl+Alt+F9", &taken, None),
        if cfg!(windows) {
            "Ctrl+Alt+F9 is used by another program; open Compass from its tray icon."
        } else {
            "Ctrl+Alt+F9 is used by another program; open Compass from the applications menu."
        }
    );
    assert_eq!(
        start_notice("  ", &failed, Some("Win+Alt+Space")),
        "The configured shortcut couldn't be registered; Win+Alt+Space is active."
    );
}

#[test]
fn an_empty_configured_hotkey_is_named_the_configured_shortcut() {
    for empty in ["", "   "] {
        let (mut editor, mut host) = started();
        host.file = Some(format!(r#"{{ "hotkey": "{empty}" }}"#));
        editor.reload(&mut host);
        assert_eq!(
            host.notes,
            ["The configured shortcut couldn't be registered; Alt+Space is active."],
            "{empty:?}"
        );
        assert_eq!(host.registered, ["Alt+Space"]);
    }
}

fn key_refusal(view: &View) -> Option<(Field, &str)> {
    view.refused
        .as_ref()
        .map(|note| (note.field, note.message.as_str()))
}

#[test]
fn a_window_key_is_checked_when_recorded_and_saved_when_the_page_is_left() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    let view = editor
        .edit(&mut host, session, Edit::OpenKey("ctrl+o".into()))
        .unwrap();
    assert_eq!(view.settings.open_key, "Ctrl+O");
    assert_eq!(key_refusal(&view), None);
    assert_eq!(stored(&host).open_key, "Enter");

    editor.commit(&mut host, session).unwrap();
    assert_eq!(stored(&host).open_key, "Ctrl+O");
    assert_eq!(published(&host)[0], ("Ctrl+O".to_owned(), None));
}

#[test]
fn a_refused_window_key_is_said_on_its_row_and_changes_nothing() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    let view = editor
        .edit(&mut host, session, Edit::OpenKey("A".into()))
        .unwrap();
    assert_eq!(
        key_refusal(&view),
        Some((
            Field::OpenKey,
            "A types in the search box; add Ctrl or Alt."
        ))
    );
    assert_eq!(view.settings.open_key, "Enter");

    let view = editor
        .edit(
            &mut host,
            session,
            Edit::CopyPathKey("Ctrl+NumpadEnter".into()),
        )
        .unwrap();
    assert_eq!(
        key_refusal(&view),
        Some((
            Field::CopyPathKey,
            "Ctrl+Enter is already used for Open folder."
        ))
    );
    assert_eq!(view.settings.copy_path_key, "Ctrl+Shift+C");

    let view = editor
        .edit(&mut host, session, Edit::CopyPathKey("Ctrl+Alt+C".into()))
        .unwrap();
    assert_eq!(key_refusal(&view), None);
    assert_eq!(view.settings.copy_path_key, "Ctrl+Alt+C");
}

#[test]
fn window_keys_that_would_collide_with_the_file_are_dropped_together() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    editor
        .edit(&mut host, session, Edit::OpenFolderKey("Ctrl+O".into()))
        .unwrap();
    editor
        .edit(&mut host, session, Edit::CopyPathKey("Ctrl+Alt+C".into()))
        .unwrap();
    editor.edit(&mut host, session, Edit::Limit(80)).unwrap();
    host.file = Some(r#"{ "open_key": "Ctrl+O" }"#.into());

    let view = editor.commit(&mut host, session).unwrap();
    let saved = stored(&host);
    assert_eq!(
        (saved.open_key.as_str(), saved.open_folder_key.as_str()),
        ("Ctrl+O", "Ctrl+Enter")
    );
    assert_eq!(
        saved.copy_path_key, "Ctrl+Shift+C",
        "the whole group is dropped"
    );
    assert_eq!(saved.limit, 80, "other fields are saved");
    let (field, message) = key_refusal(&view).unwrap();
    assert_eq!(field, Field::OpenFolderKey);
    assert!(
        message.starts_with("Your shortcut changes were not saved"),
        "{message}"
    );
    assert!(host.notes.is_empty());

    editor
        .edit(&mut host, session, Edit::OpenFolderKey("Ctrl+P".into()))
        .unwrap();
    host.file = Some(r#"{ "open_key": "Ctrl+P" }"#.into());
    editor.close(&mut host, session);
    assert_eq!(stored(&host).open_folder_key, "Ctrl+Enter");
    assert_eq!(host.notes.len(), 1, "told by a notification once hidden");
    assert!(host.notes[0].contains("Open and Open folder would both be Ctrl+P"));
}

#[test]
fn window_keys_are_published_when_they_change_with_what_holds_them() {
    let (mut editor, mut host) = started();
    host.taken = vec!["Ctrl+Shift+C".into()];
    editor.refresh_keys(&mut host);
    assert_eq!(
        published(&host),
        [
            ("Enter".to_owned(), None),
            ("Ctrl+Enter".to_owned(), None),
            ("Ctrl+Shift+C".to_owned(), Some(used("Ctrl+Shift+C"))),
        ]
    );
    assert_eq!(host.keys.last().unwrap().seq, 1);
    editor.refresh_keys(&mut host);
    assert_eq!(host.keys.len(), 1, "nothing changed, nothing published");

    let session = editor.open(&mut host).session;
    editor.set_hotkey(&mut host, session, "Ctrl+Enter").unwrap();
    let snapshot = host.keys.last().unwrap();
    assert_eq!(snapshot.seq, 2);
    assert_eq!(
        snapshot.keys[1].taken.as_deref(),
        Some("Ctrl+Enter is the hotkey that shows Compass.")
    );

    host.taken.clear();
    editor
        .edit(&mut host, session, Edit::CopyPathKey("Ctrl+Alt+C".into()))
        .unwrap();
    let mut edited = stored(&host);
    edited.open_key = "Ctrl+O".into();
    host.file = Some(serde_json::to_string(&edited).unwrap());
    host.write_fails = true;
    editor.commit(&mut host, session).unwrap();
    assert_eq!(
        published(&host),
        [
            ("Ctrl+O".to_owned(), None),
            (
                "Ctrl+Enter".to_owned(),
                Some("Ctrl+Enter is the hotkey that shows Compass.".to_owned())
            ),
            ("Ctrl+Shift+C".to_owned(), None),
        ],
        "a failed save publishes the keys of the file, not the edit"
    );
}

#[test]
fn any_edit_clears_the_last_refusal() {
    let (mut editor, mut host) = started();
    let session = editor.open(&mut host).session;
    let view = editor
        .edit(&mut host, session, Edit::OpenKey("A".into()))
        .unwrap();
    assert!(key_refusal(&view).is_some());
    let view = editor.edit(&mut host, session, Edit::Limit(80)).unwrap();
    assert_eq!(key_refusal(&view), None);
}

#[test]
fn a_window_key_another_program_holds_is_said_on_the_row_being_recorded() {
    let (mut editor, mut host) = started();
    host.taken = vec!["Ctrl+Alt+F9".into()];
    let session = editor.open(&mut host).session;
    let view = editor
        .taken(&mut host, session, Field::CopyPathKey, "Ctrl+Alt+F9", 0x78)
        .unwrap();
    assert_eq!(
        key_refusal(&view),
        Some((Field::CopyPathKey, used("Ctrl+Alt+F9").as_str()))
    );
    assert_eq!(stored(&host).copy_path_key, "Ctrl+Shift+C");
}
