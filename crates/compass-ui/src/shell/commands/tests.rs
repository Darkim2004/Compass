use super::*;
use crate::search::Options;
use std::sync::mpsc;
use std::time::Duration;

fn bar() -> Bar {
    let histories = Histories {
        values: Some(History::empty()),
        opened: Some(Opened::empty()),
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
        query: Some("rep".into()),
        token,
    }
}

#[test]
fn an_action_takes_its_token_without_waiting_and_a_clear_voids_it() {
    let bar = bar();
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
