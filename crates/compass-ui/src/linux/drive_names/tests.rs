use super::*;

fn mount(point: &str, kind: &str, label: Option<&str>, is_on_a_disk: bool) -> Mount {
    Mount {
        point: point.into(),
        kind: kind.into(),
        label: label.map(str::to_owned),
        is_on_a_disk,
    }
}

fn table() -> Vec<Mount> {
    vec![
        mount("/", "btrfs", Some("fedora"), true),
        mount("/home", "btrfs", Some("fedora"), true),
        mount("/mnt/data", "autofs", None, false),
        mount("/mnt/data", "ext4", Some("Data"), true),
        mount("/mnt/nas", "nfs4", None, false),
    ]
}

fn never(folder: PathBuf) -> bool {
    panic!("{} was looked at", folder.display())
}

fn named(path: &str, is_plain: impl Fn(PathBuf) -> bool) -> Option<(Option<String>, String)> {
    let name = drive_name(path.to_owned(), &table(), is_plain)?;
    assert_eq!(name.path, path);
    Some((name.label, name.file_system.unwrap()))
}

fn told(label: Option<&str>, kind: &str) -> Option<(Option<String>, String)> {
    Some((label.map(str::to_owned), kind.to_owned()))
}

#[test]
fn a_disk_is_named_from_the_table_alone() {
    assert_eq!(named("/", never), told(Some("fedora"), "btrfs"));
    assert_eq!(named("/home", never), told(Some("fedora"), "btrfs"));
    assert_eq!(named("/mnt/nas", never), told(None, "nfs4"));
}

#[test]
fn a_disk_covers_its_automount() {
    assert_eq!(named("/mnt/data", never), told(Some("Data"), "ext4"));
}

#[test]
fn a_folder_has_the_file_system_of_its_disk_and_not_its_label() {
    assert_eq!(named("/home/me", |_| true), told(None, "btrfs"));
    assert_eq!(named("/mnt/data/a/b", |_| true), told(None, "ext4"));
    assert_eq!(named("/homes", |_| true), told(None, "btrfs"));
}

#[test]
fn a_folder_on_the_network_is_not_looked_at() {
    assert_eq!(named("/mnt/nas/projects", never), None);
}

#[test]
fn a_folder_that_may_be_elsewhere_is_left_out_and_the_disks_beside_it_are_not() {
    let is_plain = |folder: PathBuf| folder != Path::new("/srv/link");
    for _ in 0..2 {
        assert_eq!(named("/srv/link", is_plain), None);
        assert_eq!(named("/home", is_plain), told(Some("fedora"), "btrfs"));
    }
}

#[test]
fn only_a_folder_reached_without_a_link_is_plain() {
    let top = std::env::temp_dir().canonicalize().unwrap();
    let top = top.join(format!("compass-ui-names-{}", std::process::id()));
    let folder = top.join("real/below");
    std::fs::create_dir_all(&folder).unwrap();
    std::os::unix::fs::symlink(top.join("real"), top.join("link")).unwrap();
    let answers =
        ["real/below", "link", "link/below", "gone"].map(|path| is_plain(&top.join(path)));
    std::fs::remove_dir_all(&top).unwrap();
    assert_eq!(answers, [true, false, false, false]);
}

#[test]
fn the_system_tells_what_is_mounted() {
    let names = ask(["/proc", "/proc/self", "/no/such/folder"]
        .map(str::to_owned)
        .into());
    let proc = DriveName {
        path: "/proc".into(),
        label: None,
        file_system: Some("proc".into()),
    };
    assert_eq!(names, [proc]);
}

#[test]
fn only_a_block_device_is_a_disk() {
    for source in [
        "/dev/null",
        "/dev/no-such-disk",
        "server:/files",
        "tmpfs",
        "",
    ] {
        assert_eq!(disk(Path::new(source)), None, "{source}");
    }
}

#[test]
fn a_label_is_read_as_udev_writes_it() {
    let labelled = |text: &str| {
        label(&format!(
            "S:disk/by-uuid/1\nE:ID_FS_LABEL=x\n{LABEL}{text}\nG:systemd"
        ))
    };
    assert_eq!(labelled("fedora").as_deref(), Some("fedora"));
    assert_eq!(
        labelled(r"My\x20Data\x2fé\x5cx41").as_deref(),
        Some(r"My Data/é\x41")
    );
    assert_eq!(labelled(r"a\xffb").as_deref(), Some("a\u{FFFD}b"));
    assert_eq!(labelled(""), None);
    assert_eq!(labelled(r"\x20\x20"), None);
    assert_eq!(label("E:ID_FS_TYPE=ext4\n"), None);
}

#[test]
fn a_disk_mounted_through_fuse_has_the_file_system_that_is_on_it() {
    let ntfs = "E:ID_FS_TYPE=ntfs\n";
    assert_eq!(kind("fuseblk", ntfs), "ntfs");
    assert_eq!(kind("fuseblk", ""), "fuseblk");
    assert_eq!(kind("ntfs3", ntfs), "ntfs3");
    assert_eq!(kind("ext4", ""), "ext4");
}
