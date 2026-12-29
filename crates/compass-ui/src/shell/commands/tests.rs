use super::*;
use crate::search::Options;
use std::sync::mpsc;
use std::time::Duration;

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let directory =
            std::env::temp_dir().join(format!("compass-ui-commands-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        Self(directory)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn bar(values: History, opened: Opened) -> Bar {
    let histories = Histories {
        values: Some(values),
        opened: Some(opened),
        revision: 7,
    };
    let opened = Arc::new(opened::Shared::default());
    histories.publish(&opened);
    Bar {
        options: Arc::new(LiveOptions::new(Options {
            limit: 50,
            fuzzy: true,
            multi_word: true,
            windows_settings: true,
        })),
        home: None,
        data: None,
        histories: Mutex::new(histories),
        opened,
        save: Mutex::new(Recurring::new()),
        folders: None,
    }
}

fn chosen(token: u64) -> Chosen {
    Chosen {
        item: Some(Item::Path("C:\\a\\report.txt".into())),
        query: Some("rep :type pdf".into()),
        token,
    }
}

fn put_folder_in_place_of(file: &Path) {
    let _ = std::fs::remove_file(file);
    std::fs::create_dir(file).unwrap();
}

#[test]
fn an_action_takes_its_token_without_waiting_and_a_clear_voids_it() {
    let bar = bar(History::empty(), Opened::empty());
    let (sent, received) = mpsc::channel();
    let answer = std::thread::scope(|scope| {
        let held = bar.histories();
        scope.spawn(|| sent.send(bar.token()).unwrap());
        let answer = received.recv_timeout(Duration::from_secs(1));
        drop(held);
        answer
    });
    let token = answer.expect("the token waited for the histories' lock");
    assert_eq!(token, Some(7));

    bar.clear_history().unwrap();
    bar.remember(chosen(7));
    assert!(bar.opened.current().is_empty());
    let fresh = bar.token().unwrap();
    assert_ne!(fresh, 7);
    bar.remember(chosen(fresh));
    assert!(!bar.opened.current().is_empty());

    assert!(bar.set_history(false).is_none());
    assert_eq!(bar.token(), None);
    assert!(bar.opened.current().is_empty());
}

#[test]
fn a_clear_names_each_history_it_cannot_delete_and_keeps_only_that() {
    const VALUES: &str = "The history couldn't be deleted: ";
    const OPENED: &str = "The history of opened items couldn't be deleted: ";
    let temp = Temp::new();
    let values_file = temp.0.join("values.json");
    let opened_file = temp.0.join("opened.json");
    let bar = bar(
        History::load(values_file.clone()).0,
        Opened::load(opened_file.clone(), unix_now()).0,
    );
    bar.remember(chosen(7));
    assert_eq!(bar.recent("type"), ["pdf"]);
    assert!(values_file.is_file() && opened_file.is_file());

    put_folder_in_place_of(&opened_file);
    let message = bar.clear_history().unwrap_err();
    assert!(message.starts_with(OPENED), "{message}");
    assert!(!message.contains(VALUES), "{message}");
    assert!(!values_file.exists());
    assert!(bar.recent("type").is_empty());
    assert!(!bar.opened.current().is_empty());

    put_folder_in_place_of(&values_file);
    let message = bar.clear_history().unwrap_err();
    assert!(message.starts_with(VALUES), "{message}");
    assert!(message.contains(&format!(" {OPENED}")), "{message}");

    std::fs::remove_dir(&values_file).unwrap();
    std::fs::remove_dir(&opened_file).unwrap();
    bar.clear_history().unwrap();
    assert!(bar.opened.current().is_empty());
}
