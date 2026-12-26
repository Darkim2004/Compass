use compass_core::condition::code;
use compass_core::{Account, Condition, SearchIndex, Sight, Way};
use std::borrow::Cow;

// An account that sees only what it could open, with what leads to each root.
pub(crate) struct Viewer {
    account: Account,
    ways: Vec<Way>,
}

// The same, for one state of the index.
pub(super) struct Eyes<'a> {
    index: &'a SearchIndex,
    ways: &'a [Way],
    sight: Sight,
}

impl Viewer {
    pub(crate) fn new(account: Account, ways: Vec<Way>) -> Self {
        Self { account, ways }
    }

    pub(super) fn eyes<'a>(&'a self, index: &'a SearchIndex) -> Eyes<'a> {
        Eyes {
            index,
            ways: &self.ways,
            sight: index.sight(&self.account, &self.ways),
        }
    }
}

impl Eyes<'_> {
    pub(super) fn sight(&self) -> &Sight {
        &self.sight
    }

    pub(super) fn sees(&self, path: &str) -> bool {
        path == "/"
            || self
                .ways
                .iter()
                .any(|way| way.root == path && way.reach.list)
            || self.index.shows_path(path, &self.sight)
    }

    // `None` for what is about a path that the account may not know of.
    fn tell<'c>(&self, condition: &'c Condition) -> Option<Cow<'c, Condition>> {
        let Some(path) = &condition.path else {
            return Some(Cow::Borrowed(condition));
        };
        if !self.sees(path) {
            return None;
        }
        // Its text and its count may tell of what is below the path.
        let may_tell_more =
            [code::SCAN_FAILED, code::SCAN_ACCESS_DENIED].contains(&condition.code.as_str());
        Some(match may_tell_more {
            true => Cow::Owned(Condition {
                message: format!("{path}, or part of what is below it, could not be read"),
                count: 1,
                ..condition.clone()
            }),
            false => Cow::Borrowed(condition),
        })
    }
}

pub(super) fn told<'c>(
    condition: &'c Condition,
    eyes: Option<&Eyes>,
) -> Option<Cow<'c, Condition>> {
    match eyes {
        Some(eyes) => eyes.tell(condition),
        None => Some(Cow::Borrowed(condition)),
    }
}

#[cfg(all(test, not(windows)))]
mod tests;
