use super::*;

#[derive(Default)]
pub struct FakeSlot {
    held: Option<String>,
    taken: Vec<String>,
    fails: bool,
    unreadable: bool,
}

impl Slot for FakeSlot {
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
