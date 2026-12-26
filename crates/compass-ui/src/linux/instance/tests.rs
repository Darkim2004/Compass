use super::*;

fn command(arguments: &[&str]) -> Option<Command> {
    Command::from_arguments(arguments.iter().map(|argument| (*argument).to_owned()))
}

#[test]
fn the_name_on_the_bus_is_the_launchers_identifier() {
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../../../tauri.conf.json")).unwrap();
    assert_eq!(config["identifier"].as_str(), Some(NAME));
    assert_eq!(PATH, format!("/{}", NAME.replace('.', "/")));
}

#[test]
fn a_start_shows_the_bar_unless_it_is_told_otherwise() {
    assert_eq!(command(&[]), Some(Command::Show));
    assert_eq!(command(&["--hidden"]), None);
    assert_eq!(command(&["--toggle"]), Some(Command::Toggle));
    assert_eq!(command(&["--quit"]), Some(Command::Quit));
    assert_eq!(command(&["file:///x"]), Some(Command::Show));
}

#[test]
fn until_the_page_is_ready_a_toggle_shows_and_quitting_wins() {
    use Command::{Quit, Show, Toggle};
    assert_eq!(Toggle.after(None), Show);
    assert_eq!(Toggle.after(Some(Show)), Show);
    assert_eq!(Show.after(Some(Toggle)), Show);
    assert_eq!(Quit.after(Some(Show)), Quit);
    assert_eq!(Show.after(Some(Quit)), Quit);
    assert_eq!(Toggle.after(Some(Quit)), Quit);
}

#[test]
fn what_was_asked_before_the_start_read_its_arguments_is_kept() {
    use Command::{Quit, Show, Toggle};
    let kept = |asked: Command, arguments: &[&str]| {
        let mut inbox = Inbox {
            app: None,
            waiting: None,
        };
        inbox.keep(asked);
        if let Some(own) = command(arguments) {
            inbox.keep(own);
        }
        inbox.waiting
    };
    for own in [&["--hidden"][..], &[], &["--toggle"]] {
        assert_eq!(kept(Show, own), Some(Show), "{own:?}");
        assert_eq!(kept(Toggle, own), Some(Show), "{own:?}");
        assert_eq!(kept(Quit, own), Some(Quit), "{own:?}");
    }
}
