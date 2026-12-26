use super::*;
use crate::{Access, Counts, Entry, PathRule, SearchRequest};

const ALICE: u32 = 1001;
const BOB: u32 = 1002;

fn file(path: &str) -> Entry {
    let mut entry = crate::index::tests::record(path);
    entry.attributes = 0x20;
    entry
}

fn folder(path: &str, owner: u32, mode: u32) -> Entry {
    Entry {
        is_dir: true,
        attributes: 0x10,
        access: Access::of_folder(owner, owner, mode, None),
        ..crate::index::tests::record(path)
    }
}

fn index_of(entries: Vec<Entry>) -> SearchIndex {
    let mut index = SearchIndex::with_rule(PathRule::Exact);
    index.extend(entries);
    index
}

fn account(user: u32) -> Account {
    Account {
        user,
        groups: vec![user],
    }
}

fn open(root: &str) -> Way {
    Way {
        root: root.into(),
        reach: Reach::FULL,
    }
}

fn sees(index: &SearchIndex, user: u32, ways: &[Way]) -> Vec<String> {
    let sight = index.sight(&account(user), ways);
    let request = SearchRequest::default();
    let found = index.find_for(&request, Some(&sight)).unwrap().entries;
    let mut paths: Vec<String> = found.into_iter().map(|entry| entry.path).collect();
    paths.sort();
    paths
}

fn homes() -> SearchIndex {
    index_of(vec![
        folder("/", 0, 0o755),
        folder("/home", 0, 0o711),
        folder("/home/alice", ALICE, 0o700),
        file("/home/alice/plan.txt"),
        folder("/home/bob", BOB, 0o711),
        file("/home/bob/secret.txt"),
        folder("/home/bob/clients", BOB, 0o755),
        file("/home/bob/clients/offer.txt"),
        folder("/home/bob/private", BOB, 0o700),
        folder("/home/bob/private/open", BOB, 0o755),
        file("/home/bob/private/open/diary.txt"),
        file("/readme.txt"),
    ])
}

#[test]
fn an_account_sees_the_names_in_the_folders_it_could_open() {
    let index = homes();
    let root = [open("/")];
    assert_eq!(
        sees(&index, ALICE, &root),
        [
            "/",
            "/home",
            "/home/alice/plan.txt",
            "/home/bob/clients/offer.txt",
            "/readme.txt"
        ]
    );
    assert_eq!(sees(&index, BOB, &root).len(), 9);
}

#[test]
fn a_limit_a_count_and_remembered_paths_say_nothing_of_hidden_names() {
    let index = homes();
    let sight = index.sight(&account(ALICE), &[open("/")]);
    let request = SearchRequest {
        query: Some("txt".into()),
        rank: true,
        limit: Some(3),
        also: vec!["/home/bob/secret.txt".into(), "/readme.txt".into()],
        ..SearchRequest::default()
    };
    let found = index.find_for(&request, Some(&sight)).unwrap();
    assert_eq!(found.entries.len(), 3);
    assert!(found.entries.iter().all(|entry| entry.name != "secret.txt"));
    assert_eq!(found.also.len(), 1);
    let counts = index.count_under(&["/".into()], Some(&sight));
    let shown = Counts {
        files: 3,
        folders: 2,
    };
    assert_eq!(counts, [shown]);
}

#[test]
fn a_path_is_shown_when_its_name_could_be_read_or_it_could_be_listed() {
    let index = homes();
    let sight = index.sight(&account(ALICE), &[open("/")]);
    for (path, shown) in [
        ("/", true),
        ("/home", true),
        ("/home/alice", true),
        ("/home/alice/gone.txt", true),
        ("/home/bob", false),
        ("/home/bob/clients", true),
        ("/home/bob/private", false),
        ("/home/bob/gone.txt", false),
        ("/home/gone/deep.txt", false),
    ] {
        assert_eq!(index.shows_path(path, &sight), shown, "{path}");
    }
}

#[test]
fn without_a_way_to_its_root_nothing_is_shown() {
    let index = homes();
    assert!(sees(&index, ALICE, &[]).is_empty());
    let closed = Way {
        root: "/".into(),
        reach: Reach::default(),
    };
    assert!(sees(&index, ALICE, &[closed]).is_empty());
}

#[test]
fn a_nested_root_answers_for_what_is_below_it() {
    let index = index_of(vec![
        folder("/", 0, 0o755),
        folder("/srv", 0, 0o755),
        folder("/srv/disk", 0, 0o755),
        file("/srv/disk/a.txt"),
    ]);
    let way = |pass, list| {
        [
            open("/"),
            Way {
                root: "/srv/disk".into(),
                reach: Reach { pass, list },
            },
        ]
    };
    // What the outer unit read of /srv may be older than its way.
    assert_eq!(sees(&index, ALICE, &way(false, false)), ["/", "/srv"]);
    assert_eq!(
        sees(&index, ALICE, &way(true, false)),
        ["/", "/srv", "/srv/disk/a.txt"]
    );
    assert_eq!(sees(&index, ALICE, &way(true, true)).len(), 4);
}

#[test]
fn below_a_root_that_is_a_link_nothing_is_shown() {
    let link = Entry {
        attributes: 0x400,
        ..file("/srv/link")
    };
    let index = index_of(vec![
        link,
        file("/srv/link/a.txt"),
        folder("/srv/link/open", 0, 0o755),
        file("/srv/link/open/b.txt"),
    ]);
    assert_eq!(sees(&index, ALICE, &[open("/srv/link")]), ["/srv/link"]);
}

#[test]
fn what_was_not_read_is_hidden() {
    let unread = Entry {
        access: Access::Unknown,
        ..folder("/unread", 0, 0o755)
    };
    let index = index_of(vec![
        folder("/", 0, 0o755),
        unread,
        file("/unread/a.txt"),
        file("/no entry/b.txt"),
    ]);
    assert_eq!(sees(&index, ALICE, &[open("/")]), ["/", "/unread"]);
}

#[test]
fn permissions_follow_their_folder() {
    let root = [open("/")];
    let mut index = homes();
    let shown = sees(&index, ALICE, &root);
    let copied: SearchIndex = index_of(index.active_entries().collect());
    assert_eq!(sees(&copied, ALICE, &root), shown);

    index.insert(folder("/home/bob", BOB, 0o755));
    assert!(sees(&index, ALICE, &root).contains(&"/home/bob/secret.txt".to_owned()));
    index.insert(folder("/home/bob", BOB, 0o700));
    assert!(!sees(&index, ALICE, &root)
        .iter()
        .any(|path| path.contains("bob")));

    index.delete_subtree("/home/bob");
    index.insert(folder("/home/bob", BOB, 0o755));
    index.insert(file("/home/bob/new.txt"));
    assert!(sees(&index, ALICE, &root).contains(&"/home/bob/new.txt".to_owned()));

    // Enough comings and goings to have the index renumbered.
    index.insert(folder("/home/bob", BOB, 0o711));
    for round in 0..4 {
        index.extend((0..400).map(|n| file(&format!("/{round}-{n}.tmp"))));
        for n in 0..400 {
            index.delete_subtree(&format!("/{round}-{n}.tmp"));
        }
    }
    index.insert(folder("/home/bob/clients", BOB, 0o755));
    index.insert(file("/home/bob/clients/offer.txt"));
    assert_eq!(sees(&index, ALICE, &root), shown);
}

#[test]
fn on_windows_paths_nothing_is_kept() {
    let mut index = SearchIndex::with_rule(PathRule::Folded);
    index.insert(folder("C:/private", BOB, 0o700));
    assert!(index.limited.is_empty());
    assert_eq!(index.record("C:/private").unwrap().access, Access::Unknown);
}

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % sides
    }
}

fn listed_plainly(entries: &[Entry], path: &str, who: &Account) -> bool {
    let reach = |path: &str| {
        let folder = entries.iter().find(|entry| entry.path == path).unwrap();
        folder.access.reach(who)
    };
    let mut above: Vec<&str> = path.match_indices('/').map(|(at, _)| &path[..at]).collect();
    above[0] = "/";
    let folder = above.pop().unwrap();
    path == "/" || (reach(folder).list && above.iter().all(|path| reach(path).pass))
}

#[test]
fn random_trees_show_what_the_rule_says_written_plainly() {
    const MODES: [u32; 8] = [0o755, 0o755, 0o750, 0o711, 0o700, 0o705, 0o077, 0o000];
    for seed in 1..=60 {
        let mut dice = Dice(seed * 0x9e37_79b9);
        let mut entries = vec![folder("/", 0, 0o755)];
        let mut folders = vec![String::new()];
        for n in 0..120 {
            let parent = folders[dice.roll(folders.len() as u64) as usize].clone();
            let path = format!("{parent}/n{n}");
            if dice.roll(2) == 0 {
                let owner = [ALICE, BOB, 0][dice.roll(3) as usize];
                let mode = MODES[dice.roll(MODES.len() as u64) as usize];
                entries.push(folder(&path, owner, mode));
                folders.push(path);
            } else {
                entries.push(file(&path));
            }
        }
        let who = account(ALICE);
        let mut expected: Vec<&Entry> = entries
            .iter()
            .filter(|entry| listed_plainly(&entries, &entry.path, &who))
            .collect();
        expected.sort_by(|left, right| left.path.cmp(&right.path));
        let expected: Vec<&str> = expected.iter().map(|entry| entry.path.as_str()).collect();
        let index = index_of(entries.clone());
        assert_eq!(sees(&index, ALICE, &[open("/")]), expected, "seed {seed}");
    }
}
