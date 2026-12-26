use super::*;

#[derive(Default)]
pub struct FakeSlot {
    held: Option<String>,
    taken: Vec<String>,
    fails: bool,
    unreadable: bool,
    ends_with_us: bool,
    never_added: bool,
}

impl Slot for FakeSlot {
    fn outlives_the_launcher(&self) -> bool {
        !self.ends_with_us
    }

    fn was_added(&self) -> bool {
        !self.never_added
    }

    fn read(&mut self) -> Result<Option<String>, String> {
        if self.unreadable {
            return Err("no bus".into());
        }
        Ok(self.held.clone())
    }

    fn replace(&mut self, hotkey: &str) -> Result<String, Refusal> {
        if self.fails {
            return Err(Refusal::Failed("locked by the administrator".into()));
        }
        if self.taken.iter().any(|taken| taken == hotkey) {
            return Err(Refusal::Taken("Switch windows".into()));
        }
        self.held = Some(hotkey.to_owned());
        Ok(hotkey.to_owned())
    }

    fn remove(&mut self) -> Result<(), String> {
        if self.fails {
            return Err("locked by the administrator".into());
        }
        self.held = None;
        Ok(())
    }
}

fn holding(hotkey: Option<&str>) -> FakeSlot {
    FakeSlot {
        held: hotkey.map(str::to_owned),
        ..FakeSlot::default()
    }
}

fn running(hotkey: Option<&str>) -> (Editor, Fake) {
    let settings = Settings {
        hotkey: hotkey.unwrap_or_default().to_owned(),
        ..Settings::default()
    };
    let host = Fake {
        file: Some(serde_json::to_string(&settings).unwrap()),
        slot: Some(holding(hotkey)),
        ..Fake::default()
    };
    let active = hotkey.map(str::to_owned);
    let editor = Editor::new(settings, active, true, Start::default());
    (editor, host)
}

// The launcher starts with a file of its own time and a desktop whose shortcut was changed since.
fn started(file: String, now: Option<&str>) -> (Editor, Fake) {
    let (settings, _) = parse_onto(&file, &Settings::default()).unwrap();
    let mut slot = holding(now);
    let start = start_in_slot(&mut slot, HotkeyField::Set, &settings.hotkey);
    let host = Fake {
        file: Some(file),
        slot: Some(slot),
        ..Fake::default()
    };
    let saved = start.to_save(&holding(None), HotkeyField::Set);
    (starting(settings, start, saved), host)
}

fn starting(settings: Settings, start: SlotStart, saved: Option<String>) -> Editor {
    let not_in_file = Start {
        hotkey_to_save: saved,
        ..Start::default()
    };
    Editor::new(settings, start.active, true, not_in_file)
}

fn held(host: &Fake) -> Option<&str> {
    host.slot.as_ref().unwrap().held.as_deref()
}

#[test]
fn the_first_start_adds_the_hotkey_and_says_so() {
    let mut slot = holding(None);
    let start = start_in_slot(&mut slot, HotkeyField::Unset, "Super+Alt+K");
    assert_eq!(slot.held.as_deref(), Some("Super+Alt+K"));
    assert_eq!(start.active.as_deref(), Some("Super+Alt+K"));
    assert_eq!(start.save.as_deref(), Some("Super+Alt+K"));
    assert!(start.notice.unwrap().contains("Super+Alt+K opens Compass"));
    assert_eq!(start.refusal, None);
}

#[test]
fn a_first_start_whose_hotkey_is_taken_adds_the_next_one() {
    let mut slot = holding(None);
    slot.taken = vec!["Super+Alt+K".into()];
    let start = start_in_slot(&mut slot, HotkeyField::Unset, "Super+Alt+K");
    let next = hotkey_candidates("Super+Alt+K")[1].clone();
    assert_eq!((start.active, start.refusal), (Some(next.clone()), None));
    assert_eq!(start.save, Some(next));
}

#[test]
fn a_first_start_that_adds_nothing_is_tried_again_at_the_next() {
    let mut slot = holding(None);
    slot.fails = true;
    let start = start_in_slot(&mut slot, HotkeyField::Unset, "Super+Alt+K");
    assert_eq!((start.active, start.save, start.notice), (None, None, None));
    assert!(matches!(start.refusal, Some(Refusal::Failed(_))));
}

#[test]
fn what_the_desktop_holds_wins_over_the_file() {
    let start = |field, configured| start_in_slot(&mut holding(Some("Super+K")), field, configured);
    let same = start(HotkeyField::Set, "Super+K");
    assert_eq!((same.active.as_deref(), same.save), (Some("Super+K"), None));
    for (field, configured) in [
        (HotkeyField::Set, "Super+J"),
        (HotkeyField::Set, ""),
        (HotkeyField::Unset, "Super+Alt+Space"),
    ] {
        let changed = start(field, configured);
        assert_eq!(changed.active.as_deref(), Some("Super+K"));
        assert_eq!(changed.save.as_deref(), Some("Super+K"));
        assert_eq!(changed.notice, None);
    }
    let unreadable_file = start(HotkeyField::Unknown, "Super+Alt+Space");
    assert_eq!(unreadable_file.active.as_deref(), Some("Super+K"));
    assert_eq!(unreadable_file.save, None);
}

#[test]
fn a_hotkey_removed_in_the_desktops_settings_stays_removed_and_is_said_once() {
    let mut slot = holding(None);
    let start = start_in_slot(&mut slot, HotkeyField::Set, "Super+K");
    assert_eq!((start.active, slot.held.take()), (None, None));
    assert_eq!(start.save.as_deref(), Some(""));
    assert!(start.notice.unwrap().contains("Super+K no longer opens"));
    for field in [HotkeyField::Set, HotkeyField::Unknown] {
        assert_eq!(start_in_slot(&mut slot, field, ""), SlotStart::default());
    }
    let unknown = start_in_slot(&mut slot, HotkeyField::Unknown, "Super+K");
    assert_eq!((unknown.save, slot.held), (None, None));
}

#[test]
fn a_file_from_another_desktop_brings_its_hotkey_with_it() {
    let start = |configured| {
        let mut slot = holding(None);
        slot.never_added = true;
        let start = start_in_slot(&mut slot, HotkeyField::Set, configured);
        (start, slot.held)
    };
    let (added, held) = start("Super+Alt+K");
    assert_eq!(held.as_deref(), Some("Super+Alt+K"));
    assert_eq!((added.active, added.save), (held.clone(), held));
    assert!(added.notice.unwrap().contains("Super+Alt+K opens Compass"));
    assert_eq!(start(""), (SlotStart::default(), None));
}

#[test]
fn a_desktop_that_does_not_answer_changes_nothing() {
    let mut slot = holding(Some("Super+K"));
    slot.unreadable = true;
    let start = start_in_slot(&mut slot, HotkeyField::Unset, "Super+J");
    assert_eq!((start.active, start.save, start.notice), (None, None, None));
    assert_eq!(start.refusal, Some(Refusal::Failed("no bus".into())));
}

#[test]
fn a_new_hotkey_goes_to_the_desktop_and_then_to_the_file() {
    let (mut editor, mut host) = running(Some("Super+K"));
    let session = editor.open(&mut host).session;
    let view = editor.set_hotkey(&mut host, session, "Ctrl+Alt+J").unwrap();
    assert_eq!(hotkey_refusal(&view), None);
    assert_eq!(view.active_hotkey.as_deref(), Some("Ctrl+Alt+J"));
    assert_eq!(held(&host), Some("Ctrl+Alt+J"));
    assert_eq!(stored(&host).hotkey, "Ctrl+Alt+J");
    assert_eq!(host.published, ["Ctrl+Alt+J"]);
    assert!(host.registered.is_empty(), "nothing is registered here");
}

#[test]
fn a_hotkey_the_desktop_refuses_changes_nothing_and_names_its_owner() {
    let (mut editor, mut host) = running(Some("Super+K"));
    let session = editor.open(&mut host).session;
    host.slot.as_mut().unwrap().taken = vec!["Alt+Tab".into()];
    let view = editor.set_hotkey(&mut host, session, "Alt+Tab").unwrap();
    assert_eq!(
        hotkey_refusal(&view),
        Some("Alt+Tab is already used by the system's shortcut \"Switch windows\".")
    );
    host.slot.as_mut().unwrap().fails = true;
    let view = editor.set_hotkey(&mut host, session, "Super+J").unwrap();
    assert_eq!(
        hotkey_refusal(&view),
        Some("Super+J couldn't be added to the system's shortcuts.")
    );
    assert_eq!(view.active_hotkey.as_deref(), Some("Super+K"));
    assert_eq!((held(&host), host.writes), (Some("Super+K"), 0));
}

#[test]
fn a_key_that_has_no_name_here_is_left_to_the_desktops_settings() {
    let (mut editor, mut host) = running(Some("Super+K"));
    let session = editor.open(&mut host).session;
    let view = editor.set_hotkey(&mut host, session, "Super+bad").unwrap();
    assert_eq!(
        hotkey_refusal(&view),
        Some("Super+bad can only be set in the system's keyboard settings.")
    );
    assert_eq!(held(&host), Some("Super+K"));
}

#[test]
fn a_hotkey_whose_file_cannot_be_saved_is_in_force_all_the_same() {
    let (mut editor, mut host) = running(Some("Super+K"));
    let session = editor.open(&mut host).session;
    host.write_fails = true;
    let view = editor.set_hotkey(&mut host, session, "Super+J").unwrap();
    assert_eq!(view.active_hotkey.as_deref(), Some("Super+J"));
    assert_eq!(held(&host), Some("Super+J"));
    assert!(hotkey_refusal(&view).unwrap().contains("cannot be saved"));
}

#[test]
fn a_hotkey_the_file_was_not_given_stays_in_force_and_is_saved_later() {
    for wanted in ["Super+J", ""] {
        let (mut editor, mut host) = running(Some("Super+K"));
        let session = editor.open(&mut host).session;
        host.write_fails = true;
        editor.set_hotkey(&mut host, session, wanted).unwrap();
        let in_force = Some(wanted).filter(|hotkey| !hotkey.is_empty());
        editor.close(&mut host, session);
        editor.reload(&mut host);
        assert_eq!(held(&host), in_force);
        assert_eq!(stored(&host).hotkey, "Super+K");
        host.write_fails = false;
        editor.open(&mut host);
        assert_eq!(held(&host), in_force);
        assert_eq!(stored(&host).hotkey, wanted);
    }
}

#[test]
fn a_shortcut_changed_before_a_start_that_cannot_save_stays_as_the_desktop_has_it() {
    for now in [Some("Super+J"), None] {
        let (mut editor, mut host) = started(r#"{"hotkey": "Super+K"}"#.into(), now);
        host.write_fails = true;
        editor.settle_start(&mut host);
        editor.reload(&mut host);
        assert_eq!(held(&host), now);
        assert_eq!(stored(&host).hotkey, "Super+K");
        host.write_fails = false;
        let view = editor.open(&mut host);
        assert_eq!((held(&host), view.active_hotkey.as_deref()), (now, now));
        assert_eq!(stored(&host).hotkey, now.unwrap_or_default());
    }
}

#[test]
fn what_another_program_saved_as_the_launcher_started_is_kept() {
    let (mut editor, mut host) = started(r#"{"hotkey": "Super+K"}"#.into(), Some("Super+J"));
    host.file = Some(r#"{"hotkey": "Super+K", "limit": 77}"#.into());
    editor.settle_start(&mut host);
    assert_eq!(stored(&host).hotkey, "Super+J");
    assert_eq!(stored(&host).limit, 77);
    let writes = host.writes;
    editor.settle_start(&mut host);
    assert_eq!(host.writes, writes, "settled once");
}

#[test]
fn a_file_with_a_problem_is_not_written_for_the_hotkey_alone() {
    let file = r#"{"hotkey": "Super+K", "limit": "many"}"#;
    let (mut editor, mut host) = started(file.into(), Some("Super+J"));
    editor.settle_start(&mut host);
    editor.reload(&mut host);
    let session = editor.open(&mut host).session;
    editor.close(&mut host, session);
    assert_eq!(host.file.as_deref(), Some(file));
    assert_eq!(held(&host), Some("Super+J"));

    host.slot.as_mut().unwrap().held = Some("Super+M".into());
    let session = editor.open(&mut host).session;
    editor.close(&mut host, session);
    assert_eq!(host.file.as_deref(), Some(file));

    host.file = Some(file.replace("\"many\"", "20"));
    editor.reload(&mut host);
    editor.open(&mut host);
    assert_eq!(held(&host), Some("Super+M"));
    assert_eq!(
        (stored(&host).hotkey.as_str(), stored(&host).limit),
        ("Super+M", 20)
    );
}

#[test]
fn a_file_unreadable_from_the_first_read_does_not_undo_what_the_desktop_has() {
    for now in [Some("Super+J"), Some("Super+K"), None] {
        let mut slot = holding(now);
        let start = start_in_slot(&mut slot, HotkeyField::Unknown, "Super+Alt+Space");
        let saved = start.to_save(&slot, HotkeyField::Unknown);
        let mut editor = starting(Settings::default(), start, saved);
        let mut host = Fake {
            file: Some(r#"{"hotkey": "Super+K", "limit": 77}"#.into()),
            unreadable: true,
            slot: Some(slot),
            ..Fake::default()
        };
        editor.settle_start(&mut host);
        editor.reload(&mut host);
        assert_eq!(held(&host), now);
        host.unreadable = false;
        editor.reload(&mut host);
        assert_eq!(held(&host), now);
        let session = editor.open(&mut host).session;
        editor.close(&mut host, session);
        assert_eq!(held(&host), now);
        assert_eq!(stored(&host).hotkey, now.unwrap_or_default());
        assert_eq!(stored(&host).limit, 77);

        let by_hand = r#"{"hotkey": "Super+M"}"#;
        host.file = Some(by_hand.into());
        editor.reload(&mut host);
        assert_eq!(
            held(&host),
            Some("Super+M"),
            "a hand edit counts from then on"
        );
    }
}

#[test]
fn a_first_start_without_a_file_writes_one_and_then_takes_hand_edits() {
    let mut slot = holding(None);
    let start = start_in_slot(&mut slot, HotkeyField::Unset, "Super+K");
    let saved = start.save.clone();
    let mut editor = starting(Settings::default(), start, saved);
    let mut host = Fake {
        slot: Some(slot),
        ..Fake::default()
    };
    editor.settle_start(&mut host);
    assert_eq!(stored(&host).hotkey, "Super+K");
    host.file = Some(r#"{"hotkey": "Super+M"}"#.into());
    editor.reload(&mut host);
    assert_eq!(held(&host), Some("Super+M"));
}

// Read back, a file without a hotkey has the default one: it must be written all the same, or an
// entry that is removed later would come back at the next start.
#[test]
fn a_first_start_with_the_default_hotkey_writes_it_in_a_file_that_has_none() {
    let default = Settings::default().hotkey;
    for file in [Some(r#"{"limit": 77}"#), None] {
        let mut slot = holding(None);
        let start = start_in_slot(&mut slot, HotkeyField::Unset, &default);
        let saved = start.to_save(&slot, HotkeyField::Unset);
        let mut editor = starting(Settings::default(), start, saved);
        let mut host = Fake {
            file: file.map(str::to_owned),
            slot: Some(slot),
            ..Fake::default()
        };
        editor.settle_start(&mut host);
        let written = host.file.clone().unwrap();
        assert!(written.contains("hotkey"), "{written}");
        assert_eq!(stored(&host).hotkey, default);
    }
}

#[test]
fn a_file_that_cannot_be_read_at_the_start_does_not_undo_the_desktops_change_later() {
    let (mut editor, mut host) = started(r#"{"hotkey": "Super+K"}"#.into(), Some("Super+J"));
    host.unreadable = true;
    editor.settle_start(&mut host);
    host.unreadable = false;
    editor.reload(&mut host);
    assert_eq!(held(&host), Some("Super+J"));
}

#[test]
fn a_quit_does_not_wait_for_the_files_copy_and_the_next_start_takes_the_desktops() {
    for wanted in ["Super+J", ""] {
        let (mut editor, mut host) = running(Some("Super+K"));
        let session = editor.open(&mut host).session;
        host.write_fails = true;
        editor.set_hotkey(&mut host, session, wanted).unwrap();
        assert_eq!(editor.flush(&mut host, 1), Ok(()));
        let mut slot = host.slot.take().unwrap();
        let next = start_in_slot(&mut slot, HotkeyField::Set, &stored(&host).hotkey);
        assert_eq!(next.active.unwrap_or_default(), wanted);
        assert_eq!(next.save.as_deref(), Some(wanted));
    }
}

// A limit: nothing tells a hotkey removed from one never added when the file could not be written.
#[test]
fn a_hotkey_removed_before_any_file_was_written_is_added_again() {
    let mut slot = holding(None);
    start_in_slot(&mut slot, HotkeyField::Unset, "Super+K");
    slot.held = None;
    let next = start_in_slot(&mut slot, HotkeyField::Unset, "Super+K");
    assert_eq!(next.active.as_deref(), Some("Super+K"));
}

#[test]
fn a_hotkey_written_by_hand_after_a_failed_save_is_taken() {
    let (mut editor, mut host) = running(Some("Super+K"));
    let session = editor.open(&mut host).session;
    host.write_fails = true;
    editor.set_hotkey(&mut host, session, "Super+J").unwrap();
    editor.close(&mut host, session);
    for by_hand in ["Super+M", "Super+K"] {
        let written = Settings {
            hotkey: by_hand.into(),
            ..stored(&host)
        };
        host.file = Some(serde_json::to_string(&written).unwrap());
        editor.reload(&mut host);
        assert_eq!(held(&host), Some(by_hand));
    }
}

#[test]
fn an_empty_hotkey_removes_the_desktops_entry() {
    let (mut editor, mut host) = running(Some("Super+K"));
    let session = editor.open(&mut host).session;
    let view = editor.set_hotkey(&mut host, session, "").unwrap();
    assert_eq!((view.active_hotkey, view.hotkey_error), (None, None));
    assert_eq!((held(&host), stored(&host).hotkey.as_str()), (None, ""));
}

#[test]
fn settings_open_with_what_the_desktop_holds_by_then() {
    for now in [Some("Super+J"), None] {
        let (mut editor, mut host) = running(Some("Super+K"));
        host.slot.as_mut().unwrap().held = now.map(str::to_owned);
        let view = editor.open(&mut host);
        assert_eq!(view.active_hotkey.as_deref(), now);
        assert_eq!(view.settings.hotkey, now.unwrap_or_default());
        assert_eq!(stored(&host).hotkey, now.unwrap_or_default());
        assert_eq!(held(&host), now);
        let writes = host.writes;
        editor.open(&mut host);
        assert_eq!(host.writes, writes, "nothing changed since");
    }
}

#[test]
fn a_desktop_that_does_not_answer_leaves_the_hotkey_as_settings_open() {
    let (mut editor, mut host) = running(Some("Super+K"));
    host.slot.as_mut().unwrap().unreadable = true;
    let view = editor.open(&mut host);
    assert_eq!(view.active_hotkey.as_deref(), Some("Super+K"));
    assert_eq!(host.writes, 0);
}

#[test]
fn a_hotkey_written_in_the_file_by_hand_goes_to_the_desktop() {
    let (mut editor, mut host) = running(Some("Super+K"));
    let by_hand = Settings {
        hotkey: "Super+J".into(),
        ..stored(&host)
    };
    host.file = Some(serde_json::to_string(&by_hand).unwrap());
    editor.reload(&mut host);
    assert_eq!(held(&host), Some("Super+J"));
    let removed = Settings {
        hotkey: String::new(),
        ..by_hand
    };
    host.file = Some(serde_json::to_string(&removed).unwrap());
    editor.reload(&mut host);
    assert_eq!(held(&host), None);
}

#[test]
fn recording_takes_no_combination_from_the_desktop() {
    let (mut editor, mut host) = running(Some("Super+K"));
    let session = editor.open(&mut host).session;
    editor.record(&mut host, session, true).unwrap();
    assert!(host.registered.is_empty());
}

// The keys an X11 session lends to the launcher: nothing holds them once it ends.
fn lent() -> FakeSlot {
    FakeSlot {
        ends_with_us: true,
        ..FakeSlot::default()
    }
}

#[test]
fn lent_keys_are_taken_again_at_every_start_as_the_file_says() {
    let mut slot = lent();
    let start = start_in_slot(&mut slot, HotkeyField::Set, "Super+K");
    let active = Some("Super+K".to_owned());
    assert_eq!(slot.held, active);
    let quiet = SlotStart {
        active,
        ..SlotStart::default()
    };
    assert_eq!(start, quiet);
    let mut slot = lent();
    let start = start_in_slot(&mut slot, HotkeyField::Set, "");
    assert_eq!((start, slot.held), (SlotStart::default(), None));
}

#[test]
fn lent_keys_that_another_program_has_stay_in_the_file() {
    let mut slot = lent();
    slot.taken = vec!["Super+K".into()];
    let start = start_in_slot(&mut slot, HotkeyField::Set, "Super+K");
    let next = hotkey_candidates("Super+K")[1].clone();
    assert_eq!(start.active, Some(next));
    assert_eq!(start.save, None);
    assert!(matches!(start.refusal, Some(Refusal::Taken(_))));
}

#[test]
fn the_first_start_with_lent_keys_saves_them_without_a_word_of_the_systems_list() {
    let mut slot = lent();
    let start = start_in_slot(&mut slot, HotkeyField::Unset, "Super+K");
    assert_eq!(start.save.as_deref(), Some("Super+K"));
    assert_eq!(
        start.notice.as_deref(),
        Some("Super+K opens Compass. Change it in Compass's Settings.")
    );
}

#[test]
fn a_first_start_whose_lent_keys_are_busy_saves_what_was_wanted() {
    for file in [Some(r#"{"limit": 77}"#), None] {
        let settings = Settings::default();
        let wanted = settings.hotkey.clone();
        let mut slot = lent();
        slot.taken = vec![wanted.clone()];
        let start = start_in_slot(&mut slot, HotkeyField::Unset, &wanted);
        assert!(matches!(start.refusal, Some(Refusal::Taken(_))));
        assert_eq!(start.notice, None);
        let next = hotkey_candidates(&wanted)[1].clone();
        let saved = start.to_save(&slot, HotkeyField::Unset);
        let mut editor = starting(settings, start, saved);
        let mut host = Fake {
            file: file.map(str::to_owned),
            slot: Some(slot),
            ..Fake::default()
        };
        editor.settle_start(&mut host);
        assert_eq!(host.published, std::slice::from_ref(&next));
        assert_eq!(stored(&host).hotkey, wanted);
        editor.reload(&mut host);
        assert_eq!(held(&host), Some(next.as_str()));
        assert_eq!(stored(&host).hotkey, wanted);
    }
}

#[test]
fn a_file_first_read_late_decides_over_lent_keys() {
    let mut slot = lent();
    let start = start_in_slot(&mut slot, HotkeyField::Unknown, "Super+Alt+Space");
    assert_eq!(slot.held.as_deref(), Some("Super+Alt+Space"));
    let saved = start.to_save(&slot, HotkeyField::Unknown);
    let mut editor = starting(Settings::default(), start, saved);
    let mut host = Fake {
        file: Some(r#"{"hotkey": "Super+K"}"#.into()),
        slot: Some(slot),
        ..Fake::default()
    };
    editor.settle_start(&mut host);
    editor.reload(&mut host);
    assert_eq!(held(&host), Some("Super+K"));
    assert_eq!(stored(&host).hotkey, "Super+K");
}

#[test]
fn a_refusal_of_lent_keys_names_no_list_of_shortcuts() {
    let (mut editor, mut host) = running(Some("Super+K"));
    let slot = host.slot.as_mut().unwrap();
    slot.ends_with_us = true;
    slot.taken = vec!["Super+J".into()];
    let session = editor.open(&mut host).session;
    for (hotkey, message) in [
        ("Super+J", "Super+J is used by another program."),
        ("Super+bad", "Super+bad can't be the hotkey."),
    ] {
        let view = editor.set_hotkey(&mut host, session, hotkey).unwrap();
        assert_eq!(hotkey_refusal(&view), Some(message));
        assert_eq!(held(&host), Some("Super+K"));
    }
}
