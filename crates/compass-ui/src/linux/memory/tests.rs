use super::*;

const APP: &str = "user.slice/user-1000.slice/user@1000.service/app.slice";

struct Cgroup(PathBuf);

impl Cgroup {
    fn new(name: &str, used: &str, high: &str) -> Self {
        let folder =
            std::env::temp_dir().join(format!("compass-ui-memory-{name}-{}", process::id()));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("memory.current"), used).unwrap();
        fs::write(folder.join("memory.high"), high).unwrap();
        Self(folder)
    }

    fn high(&self) -> String {
        fs::read_to_string(self.0.join("memory.high")).unwrap()
    }
}

impl Drop for Cgroup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_limit_is_a_little_over_what_is_used_and_goes_again() {
    let cgroup = Cgroup::new("set", "300003328\n", "max\n");
    let limit = Limit::set(&cgroup.0).unwrap().unwrap();
    assert_eq!(cgroup.high(), "309002240");
    limit.lift().unwrap();
    assert_eq!(cgroup.high(), "max");
}

#[test]
fn the_limit_is_in_whole_pages_and_webkit_takes_it_for_almost_full() {
    for used in [90_000_000, 300_003_328, 1_234_567_168] {
        let limit = just_over(used);
        assert_eq!(limit % PAGE, 0);
        assert!(limit > used);
        assert!(used * 100 / limit >= 96, "{used} of {limit}");
    }
}

#[test]
fn the_limit_of_somebody_else_stays() {
    let cgroup = Cgroup::new("theirs", "300003328\n", "500000000\n");
    assert!(Limit::set(&cgroup.0).unwrap().is_none());
    assert_eq!(cgroup.high(), "500000000\n");

    let cgroup = Cgroup::new("meanwhile", "300003328\n", "max\n");
    let limit = Limit::set(&cgroup.0).unwrap().unwrap();
    fs::write(cgroup.0.join("memory.high"), "500000000\n").unwrap();
    limit.lift().unwrap();
    assert_eq!(cgroup.high(), "500000000\n");
}

#[test]
fn a_group_that_is_gone_has_no_limit_to_lift() {
    let cgroup = Cgroup::new("gone", "300003328\n", "max\n");
    let limit = Limit::set(&cgroup.0).unwrap().unwrap();
    fs::remove_dir_all(&cgroup.0).unwrap();
    limit.lift().unwrap();
}

#[test]
fn a_lift_that_failed_can_be_tried_again() {
    let cgroup = Cgroup::new("again", "300003328\n", "max\n");
    let limit = Limit::set(&cgroup.0).unwrap().unwrap();
    let file = cgroup.0.join("memory.high");
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    assert!(limit.lift().is_err());
    fs::remove_dir(&file).unwrap();
    fs::write(&file, &limit.value).unwrap();
    limit.lift().unwrap();
    assert_eq!(cgroup.high(), "max");
}

#[test]
fn a_kernel_without_the_files_is_an_error_that_changes_nothing() {
    let cgroup = Cgroup::new("none", "300003328\n", "max\n");
    fs::remove_file(cgroup.0.join("memory.current")).unwrap();
    assert!(Limit::set(&cgroup.0).is_err());
    assert_eq!(cgroup.high(), "max\n");
}

#[test]
fn the_unit_is_one_made_for_the_launcher() {
    for unit in [
        "app-dev.compass.launcher@autostart.service",
        "app-gnome-dev.compass.launcher-4711.scope",
        "dbus-:1.2-dev.compass.launcher@1.service",
    ] {
        let path = format!("{APP}/{unit}");
        assert_eq!(unit_in(&format!("0::/{path}\n")), Some(path.as_str()));
        assert_eq!(
            unit_in(&format!(
                "4:memory:/user.slice\n1:name=systemd:/x\n0::/{path}\n"
            )),
            Some(path.as_str())
        );
    }
    for other in [
        "app-org.kde.konsole-81.scope",
        "dbus.service",
        "app-dev.compass.launcher.slice/app-org.kde.konsole-81.scope",
    ] {
        assert_eq!(unit_in(&format!("0::/{APP}/{other}\n")), None);
    }
    assert_eq!(unit_in("0::/\n"), None);
    assert_eq!(unit_in("4:memory:/dev.compass.launcher\n"), None);
    assert_eq!(unit_in(""), None);
}

#[test]
fn a_unit_with_a_program_that_is_not_the_launchers_is_left_alone() {
    // 10 is the launcher, 11 and 12 are WebKit's, 13 a loader of icons below 12.
    let parent_of = |pid| match pid {
        10 | 20 => Some(5),
        11 | 12 => Some(10),
        13 => Some(12),
        5 => Some(1),
        _ => None,
    };
    let are_own = |members: &str| are_all_of(10, members, parent_of);
    assert!(are_own("10\n"));
    assert!(are_own("10\n11\n12\n13\n"));
    assert!(!are_own("10\n11\n20\n"), "started by the launcher and left");
    assert!(!are_own("10\n99\n"), "ended meanwhile");
    assert!(!are_own("10\nx\n"));
}

#[test]
fn a_process_knows_its_parent() {
    assert_eq!(
        parent_of(process::id()),
        Some(std::os::unix::process::parent_id())
    );
    assert_eq!(parent_of(u32::MAX), None);
}
