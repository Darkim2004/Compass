use anyhow::{bail, ensure, Context, Result};
use compass_core::{Entry, Store};
use std::time::UNIX_EPOCH;

fn seconds(time: std::io::Result<std::time::SystemTime>) -> Option<i64> {
    time.ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_secs() as i64)
}

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [db, roots @ ..] = arguments.as_slice() else {
        bail!("usage: walk_save NEW_DB ROOT...");
    };
    ensure!(!roots.is_empty(), "usage: walk_save NEW_DB ROOT...");
    for root in roots {
        ensure!(
            std::fs::read_dir(root).is_ok(),
            "{root} is not a readable folder"
        );
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(db)
        .with_context(|| format!("{db} must be a new file"))?;
    let mut entries = Vec::new();
    let mut stack: Vec<std::path::PathBuf> = roots.iter().map(Into::into).collect();
    for root in roots {
        entries.push(Entry {
            path: root.clone(),
            name: root.clone(),
            size: None,
            created: None,
            modified: None,
            is_dir: true,
            attributes: compass_core::attribute::DIRECTORY,
            access: Default::default(),
            inode: 0,
            linked: false,
        });
    }
    while let Some(directory) = stack.pop() {
        let Ok(listing) = std::fs::read_dir(&directory) else {
            continue;
        };
        for item in listing.flatten() {
            let Ok(metadata) = item.metadata() else {
                continue;
            };
            let Ok(path) = item.path().into_os_string().into_string() else {
                continue;
            };
            let Ok(name) = item.file_name().into_string() else {
                continue;
            };
            #[cfg(windows)]
            let attributes = std::os::windows::fs::MetadataExt::file_attributes(&metadata);
            #[cfg(not(windows))]
            let attributes = 0;
            let is_dir = metadata.is_dir();
            if is_dir && !metadata.file_type().is_symlink() && attributes & 0x400 == 0 {
                stack.push(item.path());
            }
            entries.push(Entry {
                path,
                name,
                size: (!is_dir).then_some(metadata.len()),
                created: seconds(metadata.created()),
                modified: seconds(metadata.modified()),
                is_dir,
                attributes,
                access: Default::default(),
                inode: 0,
                linked: false,
            });
        }
    }
    println!("{} entries", entries.len());
    let mut store = Store::open(db)?;
    store.save_entries(&entries)?;
    Ok(())
}
