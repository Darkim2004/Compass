use super::*;

fn shortcut(id: &str, keys: Option<&str>) -> (String, Shortcut) {
    let trigger_description = keys.map(str::to_owned);
    (
        id.to_owned(),
        Shortcut {
            trigger_description,
        },
    )
}

#[test]
fn the_keys_are_what_the_desktop_calls_them() {
    let given_to = |id, keys| given(vec![shortcut("other", Some("F1")), shortcut(id, keys)]);
    assert_eq!(
        given_to("toggle", Some("Meta+Alt+Spazio")),
        DesktopHotkey::Keys("Meta+Alt+Spazio".into())
    );
    for none in [Some(""), Some(" "), None] {
        assert_eq!(given_to("toggle", none), DesktopHotkey::NoKeys);
    }
    assert_eq!(given_to("another", Some("F2")), DesktopHotkey::NoKeys);
    assert_eq!(given(Vec::new()), DesktopHotkey::NoKeys);
}
