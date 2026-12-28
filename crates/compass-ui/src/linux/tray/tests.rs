use super::*;
use ksni::Tray;

fn contents(hotkey: Option<&str>) -> Contents {
    Contents {
        hotkey: hotkey.map(str::to_owned),
        history: true,
        update: UpdateStatus::Idle,
    }
}

fn entry(contents: &Contents, wanted: Action) -> (String, bool) {
    let entries = contents.entries();
    let found = entries.into_iter().find(|entry| entry.action == wanted);
    let found = found.unwrap();
    (found.label, found.enabled)
}

#[test]
fn show_names_the_hotkey_when_there_is_one() {
    let show = |hotkey| entry(&contents(hotkey), Action::Show);
    assert_eq!(show(None), ("Show".into(), true));
    assert_eq!(
        show(Some("Super+Alt+Space")),
        ("Show (Super+Alt+Space)".into(), true)
    );
    assert_eq!(show(Some("Meta+_")), ("Show (Meta+__)".into(), true));
    assert_eq!(contents(None).with_hotkey("Compass"), "Compass");
    assert_eq!(
        contents(Some("Meta+_")).with_hotkey("Compass"),
        "Compass (Meta+_)"
    );
}

#[test]
fn what_cannot_be_done_now_is_disabled() {
    let mut contents = contents(None);
    assert_eq!(
        entry(&contents, Action::ClearHistory),
        ("Clear history".into(), true)
    );
    contents.history = false;
    contents.update = UpdateStatus::Checking;
    assert_eq!(
        entry(&contents, Action::ClearHistory),
        ("Clear history".into(), false)
    );
    assert_eq!(
        entry(&contents, Action::Update),
        ("Checking for updates…".into(), false)
    );
    contents.update = UpdateStatus::Ready {
        version: "1.2.3".into(),
    };
    assert_eq!(
        entry(&contents, Action::Update),
        ("Install Compass 1.2.3 and restart".into(), true)
    );
}

fn icon() -> (Icon, Receiver<Action>) {
    let (sender, chosen) = mpsc::channel();
    let icon = Icon {
        chosen: Arc::new(move |action| sender.send(action).unwrap()),
    };
    (icon, chosen)
}

#[test]
fn a_click_shows_the_bar_and_each_item_does_what_it_says() {
    let (mut icon, chosen) = icon();
    icon.activate(0, 0);
    let mut kinds = Vec::new();
    for item in icon.menu() {
        match item {
            MenuItem::Standard(item) => {
                (item.activate)(&mut icon);
                kinds.push("item");
            }
            MenuItem::Separator => kinds.push("separator"),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(kinds, ["item", "item", "item", "item", "separator", "item"]);
    assert_eq!(
        chosen.try_iter().collect::<Vec<_>>(),
        [
            Action::Show,
            Action::Show,
            Action::OpenSettings,
            Action::ClearHistory,
            Action::Update,
            Action::Quit
        ]
    );
}

#[test]
fn a_tray_that_does_not_take_the_icon_counts_as_none() {
    let (icon, _chosen) = icon();
    icon.watcher_online();
    assert!(is_there());
    assert!(icon.watcher_offline(OfflineReason::No));
    assert!(!is_there());
    icon.watcher_online();
    let refused = zbus::fdo::Error::Failed("no".into());
    assert!(icon.watcher_offline(OfflineReason::Error(ksni::Error::Watcher(refused))));
    assert!(!is_there());
}

#[test]
fn the_pictures_have_the_sizes_of_panels_and_alpha_first() {
    let one = picture(&Image::new(&[1, 2, 3, 4], 1, 1));
    assert_eq!((one.width, one.height, one.data), (1, 1, vec![4, 1, 2, 3]));
    let icons = icons();
    let sizes: Vec<i32> = icons.iter().map(|icon| icon.width).collect();
    assert_eq!(sizes, [16, 22, 24, 32, 44, 64]);
    for icon in icons {
        assert_eq!(icon.height, icon.width);
        let size = icon.width as usize;
        assert_eq!(icon.data.len(), size * size * 4);
        let alpha = |x: usize, y: usize| icon.data[(y * size + x) * 4];
        assert_eq!((alpha(0, 0), alpha(size / 2, size / 2)), (0, 255), "{size}");
    }
}
