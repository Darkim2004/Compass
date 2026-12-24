use super::*;
use crate::test_support::TempDir;
use std::os::unix::fs::MetadataExt;

#[test]
fn systemd_is_told_once_the_service_is_ready() {
    let temp = TempDir::new();
    let path = temp.0.join("notify");
    let systemd = UnixDatagram::bind(&path).unwrap();
    send_ready(path.as_os_str()).unwrap();
    let mut told = [0; 32];
    let length = systemd.recv(&mut told).unwrap();
    assert_eq!(&told[..length], b"READY=1");
    assert!(send_ready(temp.0.join("nobody").as_os_str()).is_err());
}

#[test]
fn only_the_owner_reads_the_data() {
    let temp = TempDir::new();
    set_permissions(&temp.0, Permissions::from_mode(0o755)).unwrap();
    protect_data_directory(&temp.0).unwrap();
    assert_eq!(std::fs::metadata(&temp.0).unwrap().mode() & 0o777, 0o700);
}
