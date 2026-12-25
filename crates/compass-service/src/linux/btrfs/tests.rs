use super::*;

fn item(number: u64, offset: u64, kind: u32, data: &[u8]) -> Vec<u8> {
    let mut bytes = [0; 8].to_vec();
    bytes.extend(number.to_ne_bytes());
    bytes.extend(offset.to_ne_bytes());
    bytes.extend(kind.to_ne_bytes());
    bytes.extend(u32::try_from(data.len()).unwrap().to_ne_bytes());
    bytes.extend(data);
    bytes
}

#[test]
fn a_search_is_laid_out_as_the_kernel_reads_it() {
    assert_eq!(size_of::<Search>(), 4096);
    assert_eq!(std::mem::offset_of!(Search, kinds), 56);
    assert_eq!(std::mem::offset_of!(Search, found), 104);
    assert_eq!(TREE_SEARCH, 0xD000_9411);
}

#[test]
fn only_a_subvolume_made_from_another_is_a_snapshot() {
    let bytes = [
        item(256, 0, ROOT_ITEM, &[7; 439]),
        item(257, 11, INODE_ITEM, &[7; 160]),
        item(257, 11, ROOT_ITEM, &[0; 439]),
        item(258, 0, ROOT_ITEM, &[]),
    ]
    .concat();
    let items = parse(&bytes, 4).unwrap();
    let snapshots: Vec<_> = items
        .iter()
        .filter(|item| item.is_snapshot())
        .map(|item| (item.number, item.kind))
        .collect();
    assert_eq!(snapshots, [(257, ROOT_ITEM)]);
}

#[test]
fn items_cut_short_are_an_error() {
    let bytes = item(256, 0, ROOT_ITEM, &[1, 2, 3]);
    assert_eq!(parse(&bytes, 1).unwrap()[0].data, [1, 2, 3]);
    assert_eq!(parse(&bytes, 0).unwrap(), []);
    assert_eq!(parse(&bytes, 2), None);
    for length in 0..bytes.len() {
        assert_eq!(parse(&bytes[..length], 1), None, "{length}");
    }
}

#[test]
fn a_snapshot_that_is_gone_or_damaged_is_skipped_and_another_failure_is_not() {
    let skipped = |error: Errno| is_out_of_reach(&error.into());
    for error in [Errno::NOENT, Errno::STALE, Errno::NAMETOOLONG] {
        assert!(skipped(error), "{error}");
    }
    assert!(skipped(Errno::IO) && skipped(Errno::UCLEAN));
    assert!(!skipped(Errno::NOMEM) && !skipped(Errno::PERM));
}

#[test]
fn a_disk_without_btrfs_has_no_snapshots() {
    assert!(snapshots_below(Path::new("/proc")).unwrap().is_empty());
}
