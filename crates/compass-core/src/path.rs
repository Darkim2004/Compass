use std::borrow::Cow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathRule {
    Folded,
    Exact,
}

impl PathRule {
    pub const NATIVE: Self = if cfg!(windows) {
        Self::Folded
    } else {
        Self::Exact
    };

    pub fn key(self, path: &str) -> String {
        let normalized = self.normalized(path);
        let trimmed = without_trailing_slashes(&normalized);
        match self {
            Self::Folded => fold(trimmed),
            Self::Exact => trimmed.to_owned(),
        }
    }

    pub(crate) fn separators(self) -> &'static [char] {
        match self {
            Self::Folded => &['/', '\\'],
            Self::Exact => &['/'],
        }
    }

    pub(crate) fn normalized(self, path: &str) -> Cow<'_, str> {
        if self == Self::Folded && path.contains('\\') {
            Cow::Owned(path.replace('\\', "/"))
        } else {
            Cow::Borrowed(path)
        }
    }

    pub(crate) fn same_name(self, left: &str, right: &str) -> bool {
        match self {
            Self::Folded => fold_eq(left, right),
            Self::Exact => left == right,
        }
    }
}

impl Default for PathRule {
    fn default() -> Self {
        Self::NATIVE
    }
}

pub fn path_identity_key(path: &str) -> String {
    PathRule::NATIVE.key(path)
}

fn without_trailing_slashes(mut path: &str) -> &str {
    while path.len() > 1 && path.ends_with('/') {
        path = &path[..path.len() - 1];
    }
    path
}

pub(crate) fn fold_chars(value: &str) -> impl Iterator<Item = char> + '_ {
    value.chars().flat_map(char::to_lowercase).map(|character| {
        if character == '\u{3C2}' {
            '\u{3C3}'
        } else {
            character
        }
    })
}

pub fn fold(value: &str) -> String {
    if value.is_ascii() {
        value.to_ascii_lowercase()
    } else {
        fold_chars(value).collect()
    }
}

pub(crate) fn fold_eq(left: &str, right: &str) -> bool {
    if left.is_ascii() && right.is_ascii() {
        left.eq_ignore_ascii_case(right)
    } else {
        fold_chars(left).eq(fold_chars(right))
    }
}

pub fn descendant_key_range(key: &str) -> (String, String) {
    let mut lower = key.to_owned();
    if !lower.ends_with('/') {
        lower.push('/');
    }
    let mut upper = lower.clone();
    upper.pop();
    upper.push('0');
    (lower, upper)
}

pub(crate) fn is_under_as_spelled(path: &str, root: &str) -> bool {
    let path = PathRule::Folded.normalized(path);
    let root = PathRule::Folded.normalized(root);
    let root = without_trailing_slashes(&root);
    path == root
        || (root == "/" && path.starts_with('/'))
        || path
            .strip_prefix(root)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

#[cfg(test)]
mod tests;
