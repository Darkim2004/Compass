use super::*;
use compass_windows::{dos_device, logical_drives};
use std::path::Path;

fn answer(drivers: &[&str], unclear: &[&str]) -> bool {
    is_googles(&["googledrivefs1".into(), "googledrivefs2".into()], |at| {
        (!unclear.contains(&at)).then(|| drivers.contains(&at))
    })
}

#[test]
fn only_a_volume_served_by_googles_driver_and_by_none_for_disks_is_googles() {
    assert!(answer(&["googledrivefs2"], &[]));
    assert!(answer(&["googledrivefs1", "googledrivefs2"], &[]));
    assert!(!answer(&[], &[]));
    for disk in DISK_DRIVERS {
        assert!(!answer(&["googledrivefs2", disk], &[]), "{disk}");
        assert!(!answer(&["googledrivefs2"], &[disk]), "{disk} unknown");
    }
    assert!(!answer(&[], &["googledrivefs1", "googledrivefs2"]));
}

#[test]
fn googles_driver_is_its_name_and_a_version() {
    assert!(is_google_driver("googledrivefs32452"));
    assert!(is_google_driver("GoogleDriveFS1"));
    for other in [
        "googledrivefs",
        "googledrivefsx",
        "mygoogledrivefs1",
        "Ntfs",
    ] {
        assert!(!is_google_driver(other), "{other}");
    }
}

#[test]
fn a_query_has_the_layout_and_the_alignment_of_its_class() {
    for driver in ["Ntfs", "ReFS2", "fastfat", "googledrivefs32452"] {
        let (query, length) = driver_query(driver);
        assert_eq!(query.as_ptr() as usize % 8, 0);
        let bytes: Vec<u8> = query.iter().flat_map(|word| word.to_le_bytes()).collect();
        assert!((length..length + 8).contains(&bytes.len()), "{driver}");
        assert_eq!(bytes[..4], [0; 4]);
        assert_eq!(bytes[4..8], (length as u32 - 8).to_le_bytes());
        let name: Vec<u16> = bytes[8..length]
            .chunks(2)
            .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
            .collect();
        assert_eq!(
            String::from_utf16(&name).unwrap(),
            format!(r"\FileSystem\{driver}")
        );
        assert!(bytes[length..].iter().all(|&byte| byte == 0));
    }
}

#[test]
fn only_the_device_of_a_volume_is_ever_opened() {
    let guid = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
    assert!(is_volume_device(&format!(r"\Device\Volume{{{guid}}}")));
    for other in [
        r"\Device\HarddiskVolume3".to_owned(),
        r"\??\C:\folder".to_owned(),
        r"\Device\Mup\server\share".to_owned(),
        format!(r"\Device\Volume{{{guid}}}\folder"),
        format!(r"\Device\Volume{{{guid}"),
        r"\Device\Volume{..\..\x}".to_owned(),
        String::new(),
    ] {
        assert!(!is_volume_device(&other), "{other}");
    }
}

#[test]
fn a_look_that_does_not_end_is_given_up_and_not_started_again_until_it_does() {
    static ASKING: AtomicBool = AtomicBool::new(false);
    let ask = |patience: Duration, look: Box<dyn FnOnce() -> Vec<bool> + Send>| {
        ask(&ASKING, patience, look)
    };
    let long = Duration::from_secs(30);
    assert_eq!(ask(long, Box::new(|| vec![true])), [true]);
    let (release, released) = mpsc::channel::<()>();
    let stuck = Box::new(move || {
        let _ = released.recv();
        vec![true]
    });
    assert!(ask(Duration::from_millis(20), stuck).is_empty());
    assert!(ask(long, Box::new(|| panic!("asked while the first is stuck"))).is_empty());
    release.send(()).unwrap();
    while ASKING.load(Ordering::Acquire) {
        thread::yield_now();
    }
    assert_eq!(ask(long, Box::new(|| vec![false])), [false]);
}

#[test]
fn the_system_drive_is_not_googles() {
    let device = dos_device(Path::new("C:\\")).unwrap();
    assert!(!is_google_drive(&device, &google_drivers()));
    assert_eq!(google_drives(vec![device]), [false]);
}

#[test]
#[ignore = "needs Google Drive running for this account"]
fn live_the_drive_of_google_is_the_only_one_recognised() {
    let drives: Vec<_> = logical_drives().unwrap();
    let devices: Vec<String> = drives
        .iter()
        .map(|drive| dos_device(&drive.root).unwrap_or_default())
        .collect();
    let started = std::time::Instant::now();
    let found = google_drives(devices.clone());
    println!("{found:?} for {devices:?} in {:.1?}", started.elapsed());
    assert_eq!(found.iter().filter(|google| **google).count(), 1);
}
