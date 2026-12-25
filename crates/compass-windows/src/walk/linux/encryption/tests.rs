use super::*;
use crate::walk::scan;
use crate::walk::tests::TempTree;
use std::mem::{offset_of, size_of};

#[test]
fn what_is_asked_is_laid_out_as_the_kernel_reads_it() {
    assert_eq!(size_of::<Policy>(), 32);
    assert_eq!(offset_of!(Policy, key), 16);
    assert_eq!(GET_POLICY, 0xC009_6616);
    assert_eq!(size_of::<KeyStatus>(), 128);
    assert_eq!(offset_of!(KeyStatus, key), 8);
    assert_eq!(offset_of!(KeyStatus, status), 64);
    assert_eq!(GET_KEY_STATUS, 0xC080_661A);
}

#[test]
fn an_ordinary_folder_is_neither_encrypted_nor_locked() {
    let temp = TempTree::new();
    std::fs::create_dir(temp.path().join("folder")).unwrap();
    let folder = openat(CWD, temp.path(), LISTED, Mode::empty()).unwrap();
    assert!(!is_encrypted(temp.path()));
    assert!(!is_locked(&folder));
    let unknown = is_unlocked(temp.path(), &FolderKey([7; 16]));
    assert_ne!(unknown, Some(true));
    assert!(scan(&[temp.path().to_path_buf()], &[])
        .unwrap()
        .encrypted
        .is_empty());
}
