use super::*;

const OWNER: u32 = 1000;
const TEAM: u32 = 50;
const OTHER_TEAM: u32 = 60;
const NONE: Reach = Reach {
    pass: false,
    list: false,
};
const PASS: Reach = Reach {
    pass: true,
    list: false,
};

fn account(user: u32, groups: &[u32]) -> Account {
    Account {
        user,
        groups: groups.to_vec(),
    }
}

fn acl(grants: &[(u16, u32, u16)]) -> Vec<u8> {
    let mut bytes = 2u32.to_le_bytes().to_vec();
    for (tag, id, rights) in grants {
        bytes.extend(tag.to_le_bytes());
        bytes.extend(rights.to_le_bytes());
        bytes.extend(id.to_le_bytes());
    }
    bytes
}

const USER_OBJ: u16 = 0x01;
const USER: u16 = 0x02;
const GROUP_OBJ: u16 = 0x04;
const GROUP: u16 = 0x08;
const MASK: u16 = 0x10;
const OTHER: u16 = 0x20;
const NO_ID: u32 = u32::MAX;

#[test]
fn the_first_class_of_the_mode_decides() {
    let owner = account(OWNER, &[OWNER, TEAM]);
    let member = account(1001, &[1001, TEAM]);
    let stranger = account(1002, &[1002]);
    for (mode, of_owner, of_member, of_stranger) in [
        (0o755, Reach::FULL, Reach::FULL, Reach::FULL),
        (0o750, Reach::FULL, Reach::FULL, NONE),
        (0o700, Reach::FULL, NONE, NONE),
        (0o711, Reach::FULL, PASS, PASS),
        (0o705, Reach::FULL, NONE, Reach::FULL),
        (0o077, NONE, Reach::FULL, Reach::FULL),
        (0o744, Reach::FULL, NONE, NONE),
        (0o000, NONE, NONE, NONE),
        (0o1777, Reach::FULL, Reach::FULL, Reach::FULL),
    ] {
        let access = Access::of_folder(OWNER, TEAM, 0o040000 | mode, None);
        assert_eq!(access.reach(&owner), of_owner, "owner, {mode:o}");
        assert_eq!(access.reach(&member), of_member, "member, {mode:o}");
        assert_eq!(access.reach(&stranger), of_stranger, "stranger, {mode:o}");
        assert_eq!(access == Access::Everyone, mode & 0o555 == 0o555);
    }
}

#[test]
fn an_acl_admits_who_the_mode_does_not() {
    // What udisks makes of /run/media/USER.
    let bytes = acl(&[
        (USER_OBJ, NO_ID, 7),
        (USER, 1001, 5),
        (GROUP_OBJ, NO_ID, 0),
        (MASK, NO_ID, 5),
        (OTHER, NO_ID, 0),
    ]);
    let media = Access::of_folder(0, 0, 0o750, Some(&bytes));
    assert_eq!(media.reach(&account(1001, &[1001])), Reach::FULL);
    assert_eq!(media.reach(&account(1002, &[1002])), NONE);
    assert_eq!(media.reach(&account(1002, &[0])), NONE);
}

#[test]
fn an_acl_shuts_out_who_the_mode_admits() {
    let bytes = acl(&[
        (USER_OBJ, NO_ID, 7),
        (USER, 1001, 0),
        (GROUP_OBJ, NO_ID, 5),
        (GROUP, OTHER_TEAM, 0),
        (MASK, NO_ID, 5),
        (OTHER, NO_ID, 5),
    ]);
    let folder = Access::of_folder(0, 0, 0o755, Some(&bytes));
    assert_eq!(folder.reach(&account(1001, &[1001])), NONE);
    assert_eq!(folder.reach(&account(1002, &[OTHER_TEAM])), NONE);
    assert_eq!(folder.reach(&account(1002, &[1002])), Reach::FULL);
}

#[test]
fn the_mask_limits_users_and_groups_but_not_the_owner_and_others() {
    let bytes = acl(&[
        (USER_OBJ, NO_ID, 7),
        (USER, 1001, 7),
        (GROUP_OBJ, NO_ID, 7),
        (MASK, NO_ID, 1),
        (OTHER, NO_ID, 5),
    ]);
    let folder = Access::of_folder(OWNER, TEAM, 0o715, Some(&bytes));
    assert_eq!(folder.reach(&account(OWNER, &[])), Reach::FULL);
    assert_eq!(folder.reach(&account(1001, &[])), PASS);
    assert_eq!(folder.reach(&account(1002, &[TEAM])), PASS);
    assert_eq!(folder.reach(&account(1002, &[])), Reach::FULL);
}

#[test]
fn two_groups_may_each_give_one_right() {
    let bytes = acl(&[
        (USER_OBJ, NO_ID, 7),
        (GROUP_OBJ, NO_ID, 4),
        (GROUP, OTHER_TEAM, 1),
        (MASK, NO_ID, 7),
        (OTHER, NO_ID, 0),
    ]);
    let folder = Access::of_folder(OWNER, TEAM, 0o770, Some(&bytes));
    assert_eq!(
        folder.reach(&account(1001, &[TEAM, OTHER_TEAM])),
        Reach::FULL
    );
    assert_eq!(folder.reach(&account(1001, &[OTHER_TEAM])), PASS);
    assert_eq!(folder.reach(&account(1001, &[TEAM])), NONE);
}

#[test]
fn an_acl_whose_mask_is_empty_is_not_asked() {
    let bytes = acl(&[
        (USER_OBJ, NO_ID, 7),
        (USER, 1001, 7),
        (GROUP_OBJ, NO_ID, 0),
        (MASK, NO_ID, 0),
        (OTHER, NO_ID, 5),
    ]);
    let folder = Access::of_folder(OWNER, TEAM, 0o705, Some(&bytes));
    assert_eq!(folder.reach(&account(1001, &[])), Reach::FULL);
    assert_eq!(folder.reach(&account(1002, &[TEAM])), NONE);
}

#[test]
fn what_cannot_be_read_is_closed_to_all() {
    let entry = (USER, 1001, 7);
    let too_many = acl(&[entry; MOST_GRANTS + 1]);
    let mut cut = acl(&[entry]);
    cut.pop();
    let mut newer = acl(&[entry]);
    newer[0] = 3;
    let foreign = acl(&[(0x40, 1001, 7)]);
    for bytes in [&too_many[..], &cut, &newer, &foreign, &acl(&[]), b""] {
        let access = Access::of_folder(OWNER, TEAM, 0o777, Some(bytes));
        assert_eq!(access, Access::Unknown, "{bytes:?}");
        assert_eq!(access.reach(&account(OWNER, &[TEAM])), NONE);
    }
    assert_ne!(
        Access::of_folder(OWNER, TEAM, 0o777, Some(&acl(&[entry; MOST_GRANTS]))),
        Access::Unknown
    );
}
