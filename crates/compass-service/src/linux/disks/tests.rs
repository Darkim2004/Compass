use super::*;
use crate::test_support::TempDir;
use std::fs::{create_dir_all, write};
use std::os::unix::fs::symlink;

// What sysfs holds of a disk, with a partition of it.
fn disk(system: &Path, at: &str, facts: &[(&str, &str)]) -> PathBuf {
    let disk = system.join(at);
    create_dir_all(disk.join("part")).unwrap();
    create_dir_all(disk.join("device")).unwrap();
    write(disk.join("part/partition"), "1\n").unwrap();
    for (file, value) in facts {
        write(disk.join(file), format!("{value}\n")).unwrap();
    }
    disk
}

#[test]
fn a_disk_that_comes_and_goes_is_told_from_one_of_the_computer() {
    let temp = TempDir::new();
    let removable = |at: &str, facts: &[(&str, &str)]| {
        let disk = disk(&temp.0, at, facts);
        assert_eq!(
            is_removable(&disk),
            is_removable(&disk.join("part")),
            "{at}"
        );
        is_removable(&disk)
    };
    assert!(!removable("pci0/nvme0n1", &[("removable", "0")]));
    assert!(!removable(
        "mmc0/mmcblk0",
        &[("removable", "0"), ("device/type", "MMC")]
    ));
    assert!(removable(
        "mmc1/mmcblk1",
        &[("removable", "0"), ("device/type", "SD")]
    ));
    assert!(removable("pci1/sr0", &[("removable", "1")]));
    assert!(removable("pci2/usb3/3-1/sdb", &[("removable", "0")]));
    assert!(!removable("pci2/usbless/sdc", &[("removable", "0")]));
    assert!(is_removable(&temp.0.join("pulled out")));
}

#[test]
fn an_encrypted_or_logical_disk_is_as_removable_as_what_is_below_it() {
    let temp = TempDir::new();
    let on = |name: &str, below: &Path| {
        let mapped = temp.0.join(name);
        create_dir_all(mapped.join("slaves")).unwrap();
        symlink(below, mapped.join("slaves/below")).unwrap();
        mapped
    };
    let inside = disk(&temp.0, "pci0/nvme0n1", &[("removable", "0")]);
    let outside = disk(&temp.0, "pci0/usb1/sdb", &[("removable", "0")]);
    let encrypted = on("dm-0", &inside.join("part"));
    assert!(!is_removable(&on("dm-1", &encrypted)));
    let encrypted = on("dm-2", &outside.join("part"));
    assert!(is_removable(&on("dm-3", &encrypted)));
}

#[test]
fn a_mirror_leaves_with_the_last_of_its_disks_and_not_with_the_first() {
    let temp = TempDir::new();
    let on = |name: &str, below: &[&Path]| {
        let mapped = temp.0.join(name);
        create_dir_all(mapped.join("slaves")).unwrap();
        for (n, below) in below.iter().enumerate() {
            symlink(below, mapped.join(format!("slaves/{n}"))).unwrap();
        }
        mapped
    };
    let inside = disk(&temp.0, "pci0/nvme0n1", &[("removable", "0")]);
    let outside = disk(&temp.0, "pci0/usb1/sdb", &[("removable", "0")]);
    let pulled = temp.0.join("pulled out");
    assert!(!is_removable(&on("md0", &[&inside, &pulled])));
    assert!(is_removable(&on("md1", &[&pulled, &pulled])));
    assert!(is_removable(&on("md2", &[&outside, &pulled])));
    for (array, is_gone) in [("md0", false), ("md1", true)] {
        let partition = temp.0.join(array).join("p1");
        create_dir_all(&partition).unwrap();
        write(partition.join("partition"), "1\n").unwrap();
        assert_eq!(is_removable(&partition), is_gone, "a partition of {array}");
    }

    // LVM has a device of its own between a mirror and each of its disks.
    let (left, lost) = (on("dm-0", &[&inside]), on("dm-1", &[&pulled]));
    assert!(!is_removable(&on("dm-2", &[&left, &lost])));
    assert!(is_removable(&on("dm-3", &[&lost])));
}

#[test]
fn a_file_system_without_a_block_device_is_no_disk() {
    let device = |number, source: &str| block_device(number, Path::new(source));
    assert_eq!(device((8, 1), "/dev/sda1"), Some((8, 1)));
    assert_eq!(device((0, 50), "/dev/null"), None);
    assert_eq!(device((0, 51), "server:/export"), None);
    assert_eq!(device((0, 52), "/dev/missing"), None);
    assert!(comes_and_goes((LOOP, 3)));
}
