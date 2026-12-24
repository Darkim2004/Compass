use super::*;
use crate::delta::Delta;
#[cfg(windows)]
use crate::drives::Change;
use crate::scanner::watched::unsettled_by;
use crate::scope::Scope;
#[cfg(windows)]
use compass_core::condition::code;

struct Linked {
    temp: TempDir,
    scanner: Scanner,
    shared: SharedState,
    drive: PathBuf,
    link: PathBuf,
}

impl Linked {
    fn new() -> Self {
        let temp = TempDir::new();
        let (root, outside) = (temp.0.join("root"), temp.0.join("outside"));
        let link = root.join("box").join("mnt");
        std::fs::create_dir_all(root.join("box")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("linked.txt"), "x").unwrap();
        std::fs::write(root.join("own.txt"), "x").unwrap();
        directory_link(&link, &outside);
        let roots = vec![root, link.clone()];
        let (mut scanner, shared) = watched_scanner(roots, temp.0.join("data"), |_| false);
        assert_eq!(scanner.units.len(), 2);
        scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
        assert_eq!(found_complete(&shared, &["linked.txt", "own.txt"]), [1, 1]);
        let drive = scanner.units[0].volume.clone();
        Self {
            temp,
            scanner,
            shared,
            drive,
            link,
        }
    }

    fn root(&self) -> PathBuf {
        self.temp.0.join("root")
    }

    fn keys(&self) -> [String; 2] {
        [identity(&self.drive), identity(&self.link)]
    }

    fn found(&self, name: &str) -> usize {
        let request = SearchRequest {
            query: Some(name.into()),
            ..SearchRequest::default()
        };
        let state = self.shared.read().unwrap();
        state.query(&request).unwrap().entries.len()
    }

    fn polled(&mut self, probed: Probed) -> Option<Plan> {
        let changes = self.scanner.attached.observe(probed);
        let mut scan = None;
        self.scanner
            .take_in(Some(changes), &mut Vec::new(), &mut scan);
        self.scanner.hold_back(&mut scan);
        scan
    }

    fn taken(&self, path: &Path, rebound: bool) -> Delta {
        let mut delta = Delta::default();
        delta.remove(path);
        if rebound {
            let exclusions = [self.link.clone()];
            let scope = Scope {
                exclusions: &exclusions,
                ..self.scanner.coverage.scope()
            };
            delta.rebinds(path, &scope);
        }
        delta
    }

    fn unsettle(&mut self, delta: &Delta) {
        let units = &self.scanner.units;
        let unsettled = unsettled_by(delta, &units[0], units);
        self.scanner.scan_again(unsettled);
    }

    fn scan(&mut self, plan: Plan) {
        self.scanner.rebuild(plan, Vec::new(), None).unwrap();
    }
}

fn units(keys: &[String]) -> Plan {
    Plan::Units(keys.iter().cloned().collect())
}

#[test]
fn a_link_is_scanned_on_its_own_and_with_the_drive_that_holds_it() {
    let mut linked = Linked::new();
    std::fs::write(linked.temp.0.join("outside").join("late.txt"), "x").unwrap();
    std::fs::write(linked.root().join("later.txt"), "x").unwrap();
    std::fs::remove_file(linked.temp.0.join("outside").join("linked.txt")).unwrap();
    let [drive, link] = linked.keys();

    let mut scan = Some(units(std::slice::from_ref(&link)));
    linked.scanner.hold_back(&mut scan);
    assert_eq!(scan, Some(units(std::slice::from_ref(&link))));
    linked.scan(scan.unwrap());
    let names = ["late.txt", "linked.txt", "later.txt", "own.txt"];
    assert_eq!(found_complete(&linked.shared, &names), [1, 0, 0, 1]);

    let mut scan = Some(units(std::slice::from_ref(&drive)));
    linked.scanner.hold_back(&mut scan);
    assert_eq!(scan, Some(units(&[drive, link])));
    linked.scan(scan.unwrap());
    assert_eq!(found_complete(&linked.shared, &names), [1, 0, 1, 1]);
}

#[test]
fn a_drive_waits_with_the_link_on_it_and_both_are_scanned_together() {
    let mut linked = Linked::new();
    let keys = linked.keys();
    linked.scanner.held.insert(keys[1].clone());
    let mut scan = Some(units(&keys[..1]));
    linked.scanner.hold_back(&mut scan);
    assert_eq!(scan, None);
    assert_eq!(linked.scanner.held, BTreeSet::from(keys.clone()));
    let drive = linked.drive.clone();
    assert_eq!(linked.polled(as_it_is(&drive)), Some(units(&keys)));
    assert!(linked.scanner.held.is_empty());
}

#[cfg(windows)]
#[test]
fn a_link_leaves_with_its_drive_and_is_told_from_a_folder_when_it_is_back() {
    let mut linked = Linked::new();
    let drive = linked.drive.clone();
    let mut journals = Vec::new();
    linked.scanner.depart(&drive, &mut journals);
    assert!(linked.scanner.units.is_empty() && linked.scanner.coverage.roots.is_empty());
    let status = linked.shared.read().unwrap().status();
    assert_eq!(status.indexed_entries, 0);
    let codes: Vec<&str> = status.conditions.iter().map(|c| c.code.as_str()).collect();
    assert_eq!(codes, [code::SCAN_DRIVE_MISSING; 2]);
    let away = format!("its drive {} is not connected", drive.display());
    assert!(status.conditions.iter().all(|c| c.message.ends_with(&away)));

    let plan = linked.scanner.arrive(&drive, &mut journals);
    assert_eq!(plan, Some(units(&linked.keys())));
    linked.scan(plan.unwrap());
    assert_eq!(
        found_complete(&linked.shared, &["linked.txt", "own.txt"]),
        [1, 1]
    );
    linked.scanner.attached.observe(Probed::default());
    let changes = linked.scanner.attached.observe(as_it_is(&drive));
    assert_eq!(changes, [Change::Remounted(drive.clone())]);
    let plan = linked.scanner.follow_drives(changes, &mut journals);
    assert_eq!(plan, Some(units(&linked.keys())));

    linked.scanner.depart(&drive, &mut journals);
    std::fs::remove_dir(&linked.link).unwrap();
    std::fs::create_dir(&linked.link).unwrap();
    let plan = linked.scanner.arrive(&drive, &mut journals);
    assert_eq!(plan, Some(units(&linked.keys()[..1])));
    assert_eq!(linked.scanner.units[0].roots.len(), 2);
}

#[test]
fn a_link_is_scanned_again_when_the_folder_above_it_goes_and_comes_back() {
    let mut linked = Linked::new();
    let (above, away) = (linked.root().join("box"), linked.root().join("away"));
    let drive = linked.drive.clone();
    let link_alone = units(&linked.keys()[1..]);
    let link = linked.link.clone();
    linked.scanner.watches.rearm(&link);

    rename_with_retry(&above, &away).unwrap();
    linked
        .scanner
        .apply_watched(&Changed::at([above.clone(), away.clone()]));
    assert_eq!(linked.found("linked.txt"), 0);
    let plan = linked.polled(as_it_is(&drive));
    assert_eq!(plan, Some(link_alone.clone()));
    linked.scan(plan.unwrap());
    assert_eq!(linked.found("mnt"), 1, "the link itself, where it is now");
    assert!(!linked.shared.read().unwrap().status().complete);

    rename_with_retry(&away, &above).unwrap();
    linked.scanner.apply_watched(&Changed::at([above, away]));
    let plan = linked.polled(as_it_is(&drive));
    assert_eq!(plan, Some(link_alone));
    linked.scan(plan.unwrap());
    assert_eq!(
        found_complete(&linked.shared, &["linked.txt", "own.txt", "mnt"]),
        [1, 1, 1]
    );
}

#[test]
fn a_link_whose_name_leads_elsewhere_is_watched_anew_and_one_only_removed_is_not() {
    let mut linked = Linked::new();
    let above = linked.root().join("box");
    let key = linked.keys()[1].clone();
    for rebound in [false, true] {
        assert!(linked.scanner.watches.is_watched(&linked.link));
        let delta = linked.taken(&above, rebound);
        linked.unsettle(&delta);
        let held = std::mem::take(&mut linked.scanner.held);
        assert_eq!(held, BTreeSet::from([key.clone()]));
        assert_eq!(linked.scanner.watches.is_watched(&linked.link), !rebound);
        assert!(linked.shared.read().unwrap().status().indexing);
    }
}

#[cfg(windows)]
#[test]
fn a_change_above_a_link_whose_drive_is_being_removed_leaves_the_removal_in_force() {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_NOTIFY_ACTION_DEVICEQUERYREMOVE, CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED,
    };
    let mut linked = Linked::new();
    let (drive, link) = (linked.drive.clone(), linked.link.clone());
    let key = linked.keys()[1].clone();
    let watches = &linked.scanner.watches;
    watches.notify_removal(&link, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);

    let delta = linked.taken(&linked.root().join("box"), true);
    linked.unsettle(&delta);
    let roots = [linked.root(), link.clone()];
    let watches = &mut linked.scanner.watches;
    assert!(watches.leaving(std::slice::from_ref(&link)));
    watches.sync(&roots, &linked.shared);
    assert!(!linked.scanner.watches.is_watched(&link));
    assert_eq!(linked.polled(as_it_is(&drive)), None);
    assert_eq!(linked.scanner.held, BTreeSet::from([key]));

    let watches = &linked.scanner.watches;
    watches.notify_removal(&link, CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED);
    let plan = linked.polled(as_it_is(&drive));
    assert_eq!(plan, Some(units(&linked.keys()[1..])));
    linked.scan(plan.unwrap());
    assert!(linked.scanner.watches.is_watched(&link));
    assert_eq!(found_complete(&linked.shared, &["linked.txt"]), [1]);
}

#[test]
fn a_share_inside_another_is_scanned_again_at_the_next_poll() {
    let mut linked = Linked::new();
    let drive = linked.drive.clone();
    let parent = PathBuf::from("\\\\server\\share\\parent");
    let child = parent.join("box").join("child");
    linked.scanner.units = units_of(&[parent.clone(), child.clone()]);
    let delta = linked.taken(&parent.join("box"), false);
    linked.unsettle(&delta);
    let child = identity(&child);
    assert_eq!(linked.scanner.held, BTreeSet::from([child.clone()]));
    let plan = linked.polled(as_it_is(&drive));
    assert_eq!(plan, Some(units(&[child])));
    assert!(linked.scanner.held.is_empty());
}

#[test]
fn a_removed_root_has_neither_its_own_drive_nor_an_unrelated_link_scanned_again() {
    let mut linked = Linked::new();
    let unit = |volume: &str, roots: &[&str]| Unit {
        key: identity(Path::new(volume)),
        volume: PathBuf::from(volume),
        roots: roots.iter().map(PathBuf::from).collect(),
    };
    linked.scanner.units = vec![
        unit("/mnt/p", &["/mnt/p/large", "/mnt/p/scratch"]),
        unit("/mnt/p/large/in/mnt", &["/mnt/p/large/in/mnt"]),
        unit("/mnt/q/mnt", &["/mnt/q/mnt"]),
    ];
    let nested = linked.scanner.units[1].key.clone();
    for (removed, held) in [
        ("/mnt/p/scratch", BTreeSet::new()),
        ("/mnt/p/large/in", BTreeSet::from([nested.clone()])),
        ("/mnt/p/large", BTreeSet::from([nested])),
    ] {
        let delta = linked.taken(Path::new(removed), false);
        linked.unsettle(&delta);
        let found = std::mem::take(&mut linked.scanner.held);
        assert_eq!(found, held, "{removed}");
    }
}
