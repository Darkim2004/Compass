use super::*;
use crate::test_support::TempDir;

const TABLE: &str = r"22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
30 22 0:26 / /proc rw,nosuid shared:12 - proc proc rw
41 22 8:3 / /home rw,relatime shared:20 - ext4 /dev/sda3 rw
50 41 0:45 / /home/ada/nas rw,relatime shared:21 - nfs4 server:/export rw
51 41 8:3 /srv/shared /home/ada/bound rw,relatime shared:20 - ext4 /dev/sda3 rw
52 41 0:46 / /home/ada/USB\040disk\134old rw shared:22 - vfat /dev/sdb1 rw
53 50 0:47 / /home/ada/nas/inner rw shared:23 - tmpfs tmpfs rw
54 41 0:48 / /home/ada2 rw shared:24 - tmpfs tmpfs rw
";

fn found(real: &str, root: &str) -> Vec<PathBuf> {
    below(TABLE.as_bytes(), Path::new(real), Path::new(root))
}

#[test]
fn only_what_is_mounted_strictly_below_the_root_is_returned() {
    let expected = [
        "/home/ada/nas",
        "/home/ada/bound",
        r"/home/ada/USB disk\old",
        "/home/ada/nas/inner",
    ];
    assert_eq!(
        found("/home/ada", "/home/ada"),
        expected.map(PathBuf::from),
        "a bind mount too, but no folder whose name only starts the same"
    );
    assert_eq!(
        found("/home/ada/nas", "/home/ada/nas"),
        [PathBuf::from("/home/ada/nas/inner")]
    );
    assert!(found("/home/ada/bound", "/home/ada/bound").is_empty());
}

#[test]
fn mounts_are_returned_under_the_root_as_it_is_spelled() {
    assert_eq!(
        found("/home/ada/nas", "/links/nas"),
        [PathBuf::from("/links/nas/inner")]
    );
}

#[test]
fn a_backslash_that_starts_no_octal_number_is_kept() {
    assert_eq!(unescaped(br"/a\b"), PathBuf::from(r"/a\b"));
    assert_eq!(unescaped(br"/a\999"), PathBuf::from(r"/a\999"));
    assert_eq!(unescaped(br"/a\011b"), PathBuf::from("/a\tb"));
}

#[test]
fn the_mounts_of_this_system_are_read() {
    let mounts = mounts_below(Path::new("/")).unwrap();
    assert!(mounts.contains(&PathBuf::from("/proc")), "{mounts:?}");
    let temp = TempDir::new();
    assert!(mounts_below(&temp.0).unwrap().is_empty());
    assert!(mounts_below(&temp.0.join("missing")).unwrap().is_empty());
}
