const READ: u16 = 4;
const SEARCH: u16 = 1;
const EVERYONE: u32 = 0o555;
const MOST_GRANTS: usize = 64;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Access {
    #[default]
    Unknown,
    Everyone,
    Only(Box<Readers>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Readers {
    owner: u32,
    group: u32,
    mode: u16,
    acl: Box<[Grant]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Grant {
    to: Grantee,
    rights: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Grantee {
    Owner,
    User(u32),
    OwningGroup,
    Group(u32),
    Mask,
    Others,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub user: u32,
    pub groups: Vec<u32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reach {
    pub pass: bool,
    pub list: bool,
}

impl Reach {
    pub const FULL: Self = Self {
        pass: true,
        list: true,
    };
}

impl Access {
    // `acl` is what the kernel gives as `system.posix_acl_access`.
    pub fn of_folder(owner: u32, group: u32, mode: u32, acl: Option<&[u8]>) -> Self {
        let acl = match acl {
            None if mode & EVERYONE == EVERYONE => return Self::Everyone,
            None => Box::default(),
            Some(bytes) => match grants(bytes) {
                Some(grants) => grants,
                None => return Self::Unknown,
            },
        };
        Self::Only(Box::new(Readers {
            owner,
            group,
            mode: (mode & 0o777) as u16,
            acl,
        }))
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        match self {
            Self::Only(readers) => size_of::<Readers>() + size_of_val(&*readers.acl),
            _ => 0,
        }
    }

    pub fn reach(&self, account: &Account) -> Reach {
        match self {
            Self::Unknown => Reach::default(),
            Self::Everyone => Reach::FULL,
            Self::Only(readers) => {
                let pass = readers.allow(account, SEARCH);
                Reach {
                    pass,
                    list: pass && readers.allow(account, READ),
                }
            }
        }
    }
}

impl Account {
    fn is_in(&self, group: u32) -> bool {
        self.groups.contains(&group)
    }
}

impl Readers {
    // As the kernel decides: the first class that the account belongs to, whatever the others may do.
    fn allow(&self, account: &Account, right: u16) -> bool {
        let class = |shift: u16| self.mode >> shift & right != 0;
        if account.user == self.owner {
            class(6)
        } else if !self.acl.is_empty() && self.mode & 0o070 != 0 {
            self.is_granted(account, right)
        } else if account.is_in(self.group) {
            class(3)
        } else {
            class(0)
        }
    }

    fn is_granted(&self, account: &Account, right: u16) -> bool {
        let mask = self.acl.iter().find(|grant| grant.to == Grantee::Mask);
        let unmasked = mask.is_none_or(|mask| mask.rights & right != 0);
        let mut is_in_group = false;
        for grant in &self.acl {
            let granted = grant.rights & right != 0;
            let is_member = match grant.to {
                Grantee::User(user) if user == account.user => return granted && unmasked,
                Grantee::OwningGroup => account.is_in(self.group),
                Grantee::Group(group) => account.is_in(group),
                Grantee::Others => return granted && !is_in_group,
                _ => false,
            };
            if is_member && granted {
                return unmasked;
            }
            is_in_group |= is_member;
        }
        false
    }
}

fn grants(bytes: &[u8]) -> Option<Box<[Grant]>> {
    const VERSION: [u8; 4] = 2u32.to_le_bytes();
    let (entries, rest) = bytes.strip_prefix(&VERSION)?.as_chunks();
    if !rest.is_empty() || !(1..=MOST_GRANTS).contains(&entries.len()) {
        return None;
    }
    entries.iter().map(grant).collect()
}

fn grant(&[tag, tag_high, rights, rights_high, id @ ..]: &[u8; 8]) -> Option<Grant> {
    let id = u32::from_le_bytes(id);
    let to = match u16::from_le_bytes([tag, tag_high]) {
        0x01 => Grantee::Owner,
        0x02 => Grantee::User(id),
        0x04 => Grantee::OwningGroup,
        0x08 => Grantee::Group(id),
        0x10 => Grantee::Mask,
        0x20 => Grantee::Others,
        _ => return None,
    };
    Some(Grant {
        to,
        rights: u16::from_le_bytes([rights, rights_high]),
    })
}

#[cfg(test)]
mod tests;
