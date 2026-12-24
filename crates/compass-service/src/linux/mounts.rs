use anyhow::{Context, Result};
use std::ffi::OsString;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

const MOUNT_TABLE: &str = "/proc/self/mountinfo";
const MOUNT_POINT_FIELD: usize = 4;

pub(crate) fn mounts_below(root: &Path) -> Result<Vec<PathBuf>> {
    let real = match std::fs::canonicalize(root) {
        // The walk says what is wrong with a root that is not there.
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        real => real.with_context(|| format!("resolve {}", root.display()))?,
    };
    let table = std::fs::read(MOUNT_TABLE).with_context(|| {
        format!(
            "cannot tell which file systems are mounted below {}: read {MOUNT_TABLE}",
            root.display()
        )
    })?;
    Ok(below(&table, &real, root))
}

fn below(table: &[u8], real: &Path, root: &Path) -> Vec<PathBuf> {
    table
        .split(|byte| *byte == b'\n')
        .filter_map(|line| line.split(|byte| *byte == b' ').nth(MOUNT_POINT_FIELD))
        .map(unescaped)
        .filter_map(|mount| mount.strip_prefix(real).map(Path::to_path_buf).ok())
        .filter(|rest| !rest.as_os_str().is_empty())
        .map(|rest| root.join(rest))
        .collect()
}

fn unescaped(field: &[u8]) -> PathBuf {
    let mut path = Vec::with_capacity(field.len());
    let mut rest = field;
    while let Some((&byte, after)) = rest.split_first() {
        let escaped = (byte == b'\\').then(|| after.get(..3).and_then(octal));
        match escaped.flatten() {
            Some(value) => {
                path.push(value);
                rest = &after[3..];
            }
            None => {
                path.push(byte);
                rest = after;
            }
        }
    }
    PathBuf::from(OsString::from_vec(path))
}

fn octal(digits: &[u8]) -> Option<u8> {
    let digits = std::str::from_utf8(digits).ok()?;
    u8::from_str_radix(digits, 8).ok()
}

#[cfg(test)]
mod tests;
