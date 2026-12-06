pub(crate) fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
}

pub fn path_identity_key(path: &str) -> String {
    let mut path = normalize_path(path);
    while path.len() > 1 && path.ends_with('/') {
        path.pop();
    }
    fold(&path)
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

pub(crate) fn fold(value: &str) -> String {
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

pub(crate) fn is_under(path: &str, root: &str, case_sensitive: bool) -> bool {
    let path = normalize_path(path);
    let mut root = normalize_path(root);
    while root.len() > 1 && root.ends_with('/') {
        root.pop();
    }
    let (path, root) = if case_sensitive {
        (path, root)
    } else {
        (path.to_lowercase(), root.to_lowercase())
    };
    path == root
        || (root == "/" && path.starts_with('/'))
        || path
            .strip_prefix(&root)
            .is_some_and(|suffix| suffix.starts_with('/'))
}
