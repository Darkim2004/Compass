use super::*;
use crate::test_support::{name_that_is_not_unicode, TempDir};

const TABLE: &str = r"22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
30 22 0:26 / /proc rw,nosuid shared:12 - proc proc rw
41 22 8:3 / /home rw,relatime shared:20 - ext4 /dev/sda3 rw
50 41 0:45 / /home/ada/nas rw,relatime shared:21 - nfs4 server:/export rw
51 41 8:3 /srv/shared /home/ada/bound rw,relatime shared:20 - ext4 /dev/sda3 rw
52 41 0:46 / /home/ada/USB\040disk\134old rw shared:22 - vfat /dev/sdb1 rw
53 50 0:47 / /home/ada/nas/inner rw shared:23 - tmpfs tmpfs rw
54 41 0:48 / /home/ada2 rw shared:24 - tmpfs tmpfs rw
";

const UBUNTU_WITH_SNAPS: &str = "28 1 253:1 / / rw,relatime shared:1 - ext4 /dev/mapper/vg-root rw
29 28 0:26 / /proc rw,nosuid shared:12 - proc proc rw
30 28 0:27 / /run rw,nosuid shared:5 - tmpfs tmpfs rw
31 28 259:2 / /boot rw,relatime shared:30 - ext4 /dev/nvme0n1p2 rw
32 31 259:1 / /boot/efi rw,relatime shared:31 - vfat /dev/nvme0n1p1 rw
33 28 7:0 / /snap/core22/1612 ro,nodev shared:32 - squashfs /dev/loop0 ro
34 28 253:1 /usr/share/hunspell /var/snap/firefox/common/hunspell ro shared:1 - ext4 /dev/mapper/vg-root rw
35 28 8:17 / /media/ada/STICK rw shared:33 - ext4 /dev/sdb1 rw
36 28 0:60 / /home/ada/nas rw shared:34 - nfs4 server:/export rw
37 28 0:61 / /var/lib/docker/overlay2/1f/merged rw - overlay overlay rw,lowerdir=/l
38 28 259:5 / /mnt/data rw shared:35 - xfs /dev/nvme0n1p5 rw
";

const FEDORA: &str = "60 1 0:33 /root / rw,relatime shared:1 - btrfs /dev/nvme0n1p3 rw,subvol=/root
61 60 0:33 /home /home rw,relatime shared:40 - btrfs /dev/nvme0n1p3 rw,subvol=/home
62 60 259:2 / /boot rw,relatime shared:41 - ext4 /dev/nvme0n1p2 rw
63 60 0:27 / /run rw,nosuid shared:5 - tmpfs tmpfs rw
64 63 259:7 / /run/media/ada/Data rw,nosuid shared:42 - ext4 /dev/nvme0n1p7 rw
65 63 259:8 / /run/timeshift/backup rw shared:43 - ext4 /dev/nvme0n1p8 rw
";

const OPENSUSE: &str = "70 1 0:35 /@/.snapshots/1/snapshot / rw shared:1 - btrfs /dev/sda2 rw
71 70 0:35 /@/.snapshots /.snapshots rw shared:40 - btrfs /dev/sda2 rw
72 70 0:35 /@/home /home rw shared:41 - btrfs /dev/sda2 rw
73 70 0:35 /@/var /var rw shared:42 - btrfs /dev/sda2 rw
";

const COMPOSEFS: &str = "80 1 0:40 / / ro shared:1 - overlay composefs ro
81 80 259:3 / /sysroot ro shared:2 - xfs /dev/nvme0n1p3 rw
82 80 259:3 /ostree/deploy/fedora/deploy/1a.0/etc /etc rw shared:3 - xfs /dev/nvme0n1p3 rw
83 80 259:3 /ostree/deploy/fedora/var /var rw shared:4 - xfs /dev/nvme0n1p3 rw
";

// What a service with ProtectSystem=strict sees of a computer with one partition.
const INSIDE_THE_SERVICE: &str =
    "513 480 8:2 / / ro,relatime shared:71 master:1 - ext4 /dev/sda2 rw
514 513 0:26 / /proc rw,nosuid shared:72 master:12 - proc proc rw
520 513 8:2 /etc/compass /etc/compass rw,relatime shared:80 master:1 - ext4 /dev/sda2 rw
521 513 8:2 /home /home rw,relatime shared:81 master:1 - ext4 /dev/sda2 rw
522 513 8:2 /root /root rw,relatime shared:82 master:1 - ext4 /dev/sda2 rw
523 513 8:2 /var/lib/compass /var/lib/compass rw,relatime shared:83 master:1 - ext4 /dev/sda2 rw
524 521 8:2 /srv/shared /home/ada/bound rw,relatime shared:84 master:1 - ext4 /dev/sda2 rw
525 521 8:3 /home /home/ada/other rw,relatime shared:85 master:2 - ext4 /dev/sda3 rw
";

const COVERED: &str = "494 364 8:1 / / rw - ext4 /dev/sda1 rw
359 494 8:2 / /a/b rw - ext4 /dev/sda2 rw
360 494 0:85 / /a rw - tmpfs none rw
361 494 8:3 / /c rw - ext4 /dev/sda3 rw
377 361 8:4 / /c rw - ext4 /dev/sda4 rw
378 494 8:5 / /e rw - ext4 /dev/sda5 rw
";

fn mounts(table: &str) -> Mounts {
    Mounts::parse(table.as_bytes())
}

fn paths<const N: usize>(paths: [&str; N]) -> Vec<PathBuf> {
    paths.map(PathBuf::from).to_vec()
}

#[test]
fn a_mount_point_that_is_not_unicode_is_known_by_its_text() {
    let table = b"22 1 8:2 / / rw - ext4 /dev/sda2 rw\n30 22 8:3 / /mnt/caf\xE9\\040b rw - ext4 /dev/sda3 rw\n";
    let below = Mounts::parse(table).below(Path::new("/mnt"), Path::new("/mnt"));
    assert_eq!(below, paths(["/mnt/caf\u{10F0E9} b"]));
}

fn found(real: &str, root: &str) -> Vec<PathBuf> {
    mounts(TABLE).below(Path::new(real), Path::new(root))
}

fn disks(table: &str) -> Vec<PathBuf> {
    disks_with(table, |_| Vec::new())
}

fn disks_with(table: &str, snapshots: impl Fn(&Mount) -> Vec<PathBuf>) -> Vec<PathBuf> {
    let left_out = ["/dev/loop0", "/dev/sdb1"];
    let is_disk = |mount: &Mount| {
        let source = mount.source.to_str().unwrap();
        source.starts_with("/dev/") && !left_out.contains(&source)
    };
    let mut disks = mounts(table).disks_among(is_disk, snapshots);
    disks.sort();
    disks
}

#[test]
fn only_what_is_mounted_strictly_below_the_root_is_returned() {
    assert_eq!(
        found("/home/ada", "/home/ada"),
        paths([
            "/home/ada/nas",
            "/home/ada/bound",
            r"/home/ada/USB disk\old",
            "/home/ada/nas/inner",
        ]),
        "a bind mount too, but no folder whose name only starts the same"
    );
    assert_eq!(
        found("/home/ada/nas", "/home/ada/nas"),
        paths(["/home/ada/nas/inner"])
    );
    assert!(found("/home/ada/bound", "/home/ada/bound").is_empty());
}

#[test]
fn mounts_are_returned_under_the_root_as_it_is_spelled() {
    assert_eq!(
        found("/home/ada/nas", "/links/nas"),
        paths(["/links/nas/inner"])
    );
}

#[test]
fn a_folder_mounted_on_itself_is_part_of_the_disk_around_it() {
    let below = mounts(INSIDE_THE_SERVICE).below(Path::new("/"), Path::new("/"));
    assert_eq!(
        below,
        paths(["/proc", "/home/ada/bound", "/home/ada/other"]),
        "another folder of the disk, or the same one of another disk, is not"
    );
    assert_eq!(disks(INSIDE_THE_SERVICE), paths(["/", "/home/ada/other"]));
}

#[test]
fn every_disk_of_the_computer_is_a_root_once() {
    assert_eq!(
        disks(UBUNTU_WITH_SNAPS),
        paths(["/", "/boot", "/boot/efi", "/mnt/data"])
    );
    assert_eq!(
        disks(FEDORA),
        paths(["/", "/boot", "/home", "/run/media/ada/Data"])
    );
}

#[test]
fn the_running_system_wins_over_what_holds_its_folder() {
    assert_eq!(disks(OPENSUSE), paths(["/", "/home", "/var"]));
    assert_eq!(disks(COMPOSEFS), paths(["/", "/etc", "/var"]));
}

#[test]
fn a_mounted_snapshot_is_a_disk_of_its_own_and_an_ordinary_subvolume_is_not() {
    let table = format!(
        "{FEDORA}66 60 0:33 /home/ada/before /mnt/before rw - btrfs /dev/nvme0n1p3 rw
67 60 0:33 /home/ada/nested /mnt/nested rw - btrfs /dev/nvme0n1p3 rw
68 60 0:33 /home/ada/before/docs /mnt/docs rw - btrfs /dev/nvme0n1p3 rw
"
    );
    let snapshots = |disk: &Mount| match disk.point.to_str() {
        Some("/home") => paths(["/home/ada/before"]),
        _ => Vec::new(),
    };
    assert_eq!(
        disks_with(&table, snapshots),
        paths(["/", "/boot", "/home", "/mnt/before", "/run/media/ada/Data"])
    );
}

#[test]
fn a_mount_covered_by_another_is_no_root() {
    assert_eq!(disks(COVERED), paths(["/", "/c", "/e"]));
    let table = mounts(COVERED);
    let device = |path: &str| table.at(Path::new(path)).unwrap().device;
    assert_eq!(device("/a/b/x"), (0, 85));
    assert_eq!(device("/c/x"), (8, 4));
    assert_eq!(device("/elsewhere"), (8, 1));
}

#[test]
fn only_the_mount_points_that_show_something_else_have_changed() {
    let before = mounts(TABLE);
    let remounted = TABLE.replace("/home rw,relatime shared:20", "/home ro,relatime shared:21");
    assert!(mounts(&remounted).changed_since(&before).is_empty());
    let mut lines: Vec<&str> = TABLE.lines().collect();
    lines.remove(3);
    let replaced = lines.join("\n").replace("8:3 / /home", "8:9 / /home");
    assert_eq!(
        mounts(&replaced).changed_since(&before),
        paths(["/home", "/home/ada/nas"])
    );
    assert_eq!(
        before.changed_since(&mounts(&replaced)),
        paths(["/home", "/home/ada/nas"])
    );
}

#[test]
fn a_backslash_that_starts_no_octal_number_is_kept() {
    assert_eq!(unescaped(br"/a\b"), PathBuf::from(r"/a\b"));
    assert_eq!(unescaped(br"/a\999"), PathBuf::from(r"/a\999"));
    assert_eq!(unescaped(br"/a\011b"), PathBuf::from("/a\tb"));
}

#[test]
fn of_the_disks_chosen_only_those_that_are_there_are_kept() {
    let table = r"22 1 8:2 / / rw - ext4 /dev/sda2 rw
41 22 0:33 /home /home rw - btrfs /dev/sda3 rw
42 22 0:33 /home/.snapshots/3 /mnt/snapshot rw - btrfs /dev/sda3 rw
43 22 8:17 / /mnt/pulled rw - ext4 /dev/sdb1 rw
44 22 8:4 / /covered/inner rw - ext4 /dev/sda4 rw
45 22 8:5 / /covered rw - ext4 /dev/sda5 rw
";
    let chosen = paths([
        "/",
        "/home",
        "/mnt/snapshot",
        "/mnt/pulled",
        "/covered/inner",
        "/mnt/unmounted",
    ]);
    let is_there = |mount: &Mount| mount.source != Path::new("/dev/sdb1");
    assert_eq!(
        mounts(table).still_there_among(&chosen, is_there),
        paths(["/", "/home", "/mnt/snapshot"])
    );
    assert_eq!(
        mounts(table).still_there_among(&chosen, |_| false),
        paths(["/"])
    );
}

#[test]
fn the_mounts_of_this_system_are_read() {
    let mounts = left_out_below(Path::new("/")).unwrap();
    assert!(mounts.contains(&PathBuf::from("/proc")), "{mounts:?}");
    let temp = TempDir::new();
    assert!(left_out_below(&temp.0).unwrap().is_empty());
    assert!(left_out_below(&temp.0.join("missing")).unwrap().is_empty());
    let disks = Mounts::now().unwrap().disks();
    assert_eq!(disks[0], Path::new("/"));
    assert!(!disks.contains(&PathBuf::from("/proc")), "{disks:?}");
}

#[test]
fn what_is_mounted_below_a_root_that_is_not_unicode_is_found() {
    let temp = TempDir::new();
    let root = temp.0.join(name_that_is_not_unicode());
    std::os::unix::fs::symlink("/", &root).unwrap();
    let root = native::text_path(&root);
    let mounts = left_out_below(&root).unwrap();
    assert!(mounts.contains(&root.join("proc")), "{mounts:?}");
}
