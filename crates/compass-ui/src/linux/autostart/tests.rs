use super::*;

#[test]
fn the_entry_is_written_once_kept_when_the_desktop_hid_it_and_removed() {
    let folder = std::env::temp_dir().join(format!("compass-ui-autostart-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let file = folder.join("autostart/compass.desktop");
    let ours = entry(Path::new("/usr/bin/compass-ui"));
    assert!(ours.contains("\nExec=/usr/bin/compass-ui --hidden\n"));

    change(&file, None).unwrap();
    change(&file, Some(&ours)).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), ours);

    for hidden in ["Hidden=true\n", "X-GNOME-Autostart-enabled=false\n"] {
        let switched_off = format!("{ours}{hidden}");
        std::fs::write(&file, &switched_off).unwrap();
        change(&file, Some(&ours)).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), switched_off);
    }

    change(&file, None).unwrap();
    assert!(!file.exists());
    std::fs::remove_dir_all(&folder).unwrap();
}
