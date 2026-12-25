use super::*;

fn item(number: u64, kind: u32, data: &[u8]) -> Vec<u8> {
    let mut bytes = [0; 8].to_vec();
    bytes.extend(number.to_ne_bytes());
    bytes.extend([0; 8]);
    bytes.extend(kind.to_ne_bytes());
    bytes.extend(u32::try_from(data.len()).unwrap().to_ne_bytes());
    bytes.extend(data);
    bytes
}

fn root_item(parent: [u8; 16]) -> Vec<u8> {
    let mut data = vec![7; 439];
    data[PARENT_UUID..PARENT_UUID + 16].copy_from_slice(&parent);
    data
}

#[test]
fn a_search_is_laid_out_as_the_kernel_reads_it() {
    assert_eq!(size_of::<Search>(), 4096);
    assert_eq!(std::mem::offset_of!(Search, kinds), 56);
    assert_eq!(std::mem::offset_of!(Search, found), 104);
    assert_eq!(TREE_SEARCH, 0xD000_9411);
}

#[test]
fn only_a_subvolume_with_a_parent_is_a_snapshot() {
    let before_uuids = [7; 239];
    let bytes = [
        item(256, ROOT_ITEM, &root_item([0; 16])),
        item(257, INODE_ITEM, &root_item([1; 16])),
        item(257, ROOT_ITEM, &root_item([1; 16])),
        item(258, ROOT_ITEM, &before_uuids),
        item(259, ROOT_ITEM, &[]),
    ]
    .concat();
    let items = parse(&bytes, 5).unwrap();
    let snapshots: Vec<_> = items
        .iter()
        .filter(|item| item.is_snapshot())
        .map(|item| (item.number, item.kind))
        .collect();
    assert_eq!(snapshots, [(257, ROOT_ITEM)]);
}

#[test]
fn items_cut_short_are_an_error() {
    let bytes = item(256, ROOT_ITEM, &[1, 2, 3]);
    assert_eq!(parse(&bytes, 1).unwrap()[0].data, [1, 2, 3]);
    assert_eq!(parse(&bytes, 0).unwrap(), []);
    assert_eq!(parse(&bytes, 2), None);
    for length in 0..bytes.len() {
        assert_eq!(parse(&bytes[..length], 1), None, "{length}");
    }
}

#[test]
fn a_disk_without_btrfs_has_no_snapshots() {
    assert!(snapshots_below(Path::new("/proc")).unwrap().is_empty());
}
