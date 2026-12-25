use super::super::test_trees::{on_disk, root_in, set_mode, Index, Moves};
use super::*;
use crate::test_support::TempDir;
use crate::units::Unit;
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use std::collections::HashSet;
use std::fs;
use std::io::PipeWriter;
use std::os::fd::AsRawFd;

fn event(mask: MaskFlags, info: &[u8]) -> Vec<u8> {
    let length = u32::try_from(24 + info.len()).unwrap();
    let mut bytes = length.to_ne_bytes().to_vec();
    bytes.extend([libc::FANOTIFY_METADATA_VERSION, 0]);
    bytes.extend(24u16.to_ne_bytes());
    bytes.extend(mask.bits().to_ne_bytes());
    bytes.extend([0xFF; 4]);
    bytes.extend([0; 4]);
    bytes.extend(info);
    bytes
}

fn info(kind: u8, handle: &[u8], name: &str) -> Vec<u8> {
    let length = u16::try_from(20 + handle.len() + name.len() + 3).unwrap();
    let mut bytes = vec![kind, 0];
    bytes.extend(length.to_ne_bytes());
    bytes.extend([7; 8]);
    bytes.extend(u32::try_from(handle.len()).unwrap().to_ne_bytes());
    bytes.extend(1i32.to_ne_bytes());
    bytes.extend(handle);
    bytes.extend(name.as_bytes());
    bytes.extend([0; 3]);
    bytes
}

#[test]
fn what_the_kernel_writes_is_read_as_folders_and_names() {
    let named = libc::FAN_EVENT_INFO_TYPE_DFID_NAME;
    let mut bytes = event(MaskFlags::FAN_CREATE, &info(named, &[1; 8], "made"));
    let of_the_file = info(libc::FAN_EVENT_INFO_TYPE_FID, &[9; 8], "");
    let both = [of_the_file.clone(), info(named, &[2; 12], ".")].concat();
    bytes.extend(event(MaskFlags::FAN_ATTRIB, &both));
    bytes.extend(event(MaskFlags::FAN_Q_OVERFLOW, &[]));

    let found = told(&bytes).unwrap();
    let names: Vec<_> = found.iter().map(|told| (told.mask, told.name)).collect();
    assert_eq!(
        names,
        [
            (MaskFlags::FAN_CREATE, &b"made"[..]),
            (MaskFlags::FAN_ATTRIB, b"."),
            (MaskFlags::FAN_Q_OVERFLOW, b""),
        ]
    );
    let first: Vec<u8> = [&8u32.to_ne_bytes()[..], &1i32.to_ne_bytes(), &[1; 8]].concat();
    assert_eq!(found[0].handle, first);
    assert_eq!(found[1].handle.len(), HANDLE_HEADER + 12);
}

#[test]
fn a_record_that_is_cut_short_or_unknown_is_an_error() {
    let info = info(libc::FAN_EVENT_INFO_TYPE_DFID_NAME, &[1; 8], "made");
    let whole = event(MaskFlags::FAN_CREATE, &info);
    assert!(told(&whole).is_ok());
    for length in 1..whole.len() {
        assert!(told(&whole[..length]).is_err(), "{length}");
    }
    let with = |at: usize, value: u8| {
        let mut bytes = whole.clone();
        bytes[at] = value;
        told(&bytes).is_err()
    };
    assert!(with(0, 0), "no length");
    assert!(with(4, 9), "another version");
    assert!(with(24 + 2, 0), "an info without a length");
    assert!(with(24 + 12, 200), "a handle longer than its record");
    assert!(with(24, libc::FAN_EVENT_INFO_TYPE_FID), "no folder");
    assert!(told(&event(MaskFlags::FAN_CREATE, &[])).is_err(), "no info");
}

#[test]
fn a_folder_that_the_mount_does_not_lead_to_has_no_place() {
    let place = |root: &str, ground: &str, real: &str, is_root: bool| {
        place_below(root.as_ref(), ground.as_ref(), real.as_ref(), is_root)
    };
    assert_eq!(place("/", "/", "/", true), Some("/".into()));
    assert_eq!(place("/", "/", "/", false), None, "of another subvolume");
    assert_eq!(place("/", "/", "/etc", false), Some("/etc".into()));
    assert_eq!(place("/link", "/data", "/data", true), Some("/link".into()));
    assert_eq!(
        place("/link", "/data", "/data/a", false),
        Some("/link/a".into())
    );
    assert_eq!(place("/link", "/data", "/", false), None);
    assert_eq!(place("/link", "/data", "/database", false), None);
}

struct Followed {
    marked: Marked,
    index: Index,
    _closing: PipeWriter,
}

impl Followed {
    fn over(root: &Path) -> Self {
        Self::within(root, &WatchLimits::default())
    }

    fn within(root: &Path, limits: &WatchLimits) -> Self {
        let (ending, closing) = Ending::new(limits).unwrap();
        let mark =
            Mark::on_disk_of(root).expect("root, and a temporary folder on ext4, XFS or btrfs");
        Self {
            marked: Marked::new(Arc::new(mark), limits, ending),
            index: Index::of(root),
            _closing: closing,
        }
    }

    fn is_quiet(&self) -> bool {
        let now = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let mut ready = [PollFd::new(&self.marked.mark.fanotify, PollFlags::IN)];
        poll(&mut ready, Some(&now)) == Ok(0)
    }

    fn take_all(&mut self) -> (Changed, Report) {
        let (mut changed, mut worst) = (Changed::default(), Report::Fine);
        while !self.is_quiet() {
            let report = self.marked.take_batch(&mut changed).unwrap();
            if report != Report::Fine {
                worst = report;
            }
        }
        (changed, worst)
    }

    fn told_of(&mut self, change: impl FnOnce()) -> Changed {
        change();
        let (changed, report) = self.take_all();
        assert_eq!(report, Report::Fine);
        changed
    }
}

fn set<const N: usize>(paths: [&Path; N]) -> HashSet<PathBuf> {
    paths.map(Path::to_path_buf).into()
}

#[test]
#[ignore = "requires root and a temporary folder on ext4, XFS or btrfs"]
fn as_root_every_two_kinds_of_moves_leave_the_index_right() {
    let temp = TempDir::new();
    let moves = Moves::in_a_new_tree(&temp);
    let mut followed = Followed::over(&moves.root);
    for round in 0..2 * Moves::KINDS * Moves::KINDS {
        let changed = followed.told_of(|| {
            moves.make(round % Moves::KINDS, round);
            moves.make(round / Moves::KINDS % Moves::KINDS, round + 1);
        });
        followed.index.read_again(&changed.paths);
        assert_eq!(followed.index.known, on_disk(&moves.root), "round {round}");
    }
}

#[test]
#[ignore = "requires root and a temporary folder on ext4, XFS or btrfs"]
fn as_root_a_folder_is_read_whole_only_when_it_is_new() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let (folder, file) = (root.join("folder"), root.join("folder/file"));
    let mut followed = Followed::over(&root);
    let made = followed.told_of(|| fs::create_dir(&folder).unwrap());
    assert_eq!((made.paths, made.folders), (set([&folder]), set([&root])));
    let made = followed.told_of(|| fs::write(&file, "").unwrap());
    assert_eq!((made.paths, made.folders), (set([&file]), set([&folder])));
    let written = followed.told_of(|| fs::write(&file, "x").unwrap());
    assert_eq!((written.paths, written.folders), (set([&file]), set([])));
    let closed = followed.told_of(|| set_mode(&folder, 0o700));
    assert_eq!((closed.paths, closed.folders), (set([]), set([&folder])));
    let closed = followed.told_of(|| set_mode(&root, 0o700));
    assert_eq!((closed.paths, closed.folders), (set([]), set([&root])));
    let gone = followed.told_of(|| fs::remove_dir_all(&folder).unwrap());
    assert!(gone.paths.contains(&folder) && gone.folders.contains(&root));
}

#[test]
#[ignore = "requires root and a temporary folder on ext4, XFS or btrfs"]
fn as_root_what_changes_elsewhere_on_the_disk_or_is_excluded_is_not_told() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let (outside, excluded) = (temp.0.join("outside"), root.join("excluded"));
    for folder in [&outside, &excluded] {
        fs::create_dir(folder).unwrap();
    }
    let limits = WatchLimits::new(&[], std::slice::from_ref(&excluded), &Arc::default());
    let mut followed = Followed::within(&root, &limits);
    let told = followed.told_of(|| {
        fs::write(outside.join("file"), "x").unwrap();
        fs::write(excluded.join("file"), "x").unwrap();
    });
    assert!(told.is_empty(), "{told:?}");
    let arrived = root.join("arrived");
    let told = followed.told_of(|| fs::rename(outside.join("file"), &arrived).unwrap());
    assert_eq!((told.paths, told.folders), (set([&arrived]), set([&root])));
}

#[test]
#[ignore = "requires root and a temporary folder on ext4, XFS or btrfs"]
fn as_root_what_changes_in_a_root_nested_at_the_start_is_told() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let (nested, excluded) = (root.join("nested"), root.join("excluded"));
    for folder in [&nested, &excluded] {
        fs::create_dir(folder).unwrap();
    }
    let unit = |root: &Path| Unit {
        key: root.display().to_string(),
        volume: root.to_path_buf(),
        roots: vec![root.to_path_buf()],
    };
    let units = [unit(&root), unit(&nested)];
    let limits = WatchLimits::new(&units, std::slice::from_ref(&excluded), &Arc::default());
    let mut followed = Followed::within(&root, &limits);
    let (file, left_out) = (nested.join("file"), excluded.join("file"));
    let told = followed.told_of(|| {
        fs::write(&file, "").unwrap();
        fs::write(&left_out, "").unwrap();
    });
    assert_eq!((told.paths, told.folders), (set([&file]), set([&nested])));
}

#[test]
#[ignore = "requires root and a temporary folder on ext4"]
fn as_root_folders_made_and_removed_at_once_do_not_end_the_watch() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let mut followed = Followed::over(&root);
    std::thread::scope(|scope| {
        let maker = scope.spawn(|| {
            let until = Instant::now() + Duration::from_secs(3);
            while Instant::now() < until {
                let folder = root.join("made");
                fs::create_dir(&folder).unwrap();
                fs::write(folder.join("file"), "").unwrap();
                fs::remove_dir_all(&folder).unwrap();
            }
        });
        while !maker.is_finished() || !followed.is_quiet() {
            let taken = followed.marked.take_batch(&mut Changed::default());
            let error = taken.err().map(|error| format!("{error:#}"));
            assert_eq!(error, None);
        }
    });
    let after = root.join("after");
    let told = followed.told_of(|| fs::write(&after, "").unwrap());
    assert_eq!(told.paths, set([&after]));
}

#[test]
#[ignore = "requires root and a temporary folder on ext4, XFS or btrfs"]
fn as_root_a_folder_too_deep_for_a_path_does_not_end_the_watch() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let deep = |name: &str| {
        let top = root.join(name);
        let bottom = (0..14).fold(top.clone(), |path, _| path.join("d".repeat(200)));
        fs::create_dir_all(&bottom).unwrap();
        (top, bottom)
    };
    let ((_, first), (second, bottom)) = (deep("first"), deep("second"));
    let bottom = fs::File::open(bottom).unwrap();
    fs::rename(second, first.join("second")).unwrap();
    let mut followed = Followed::over(&root);
    let below = PathBuf::from(format!("/proc/self/fd/{}", bottom.as_raw_fd()));
    let told = followed.told_of(|| fs::write(below.join("file"), "").unwrap());
    assert!(told.is_empty(), "{told:?}");
    let after = root.join("after");
    let told = followed.told_of(|| fs::write(&after, "").unwrap());
    assert_eq!(told.paths, set([&after]));
}

#[test]
#[ignore = "requires root and a temporary folder on ext4, XFS or btrfs"]
fn as_root_an_overflow_is_told_and_the_disk_is_still_followed() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let mut followed = Followed::over(&root);
    let most = fs::read_to_string("/proc/sys/fs/fanotify/max_queued_events").unwrap();
    for made in 0..=most.trim().parse::<usize>().unwrap() {
        fs::File::create(root.join(made.to_string())).unwrap();
    }
    assert_eq!(followed.take_all().1, Report::Missed);
    let after = root.join("after");
    let told = followed.told_of(|| fs::write(&after, "").unwrap());
    assert_eq!(told.paths, set([&after]));
}

#[test]
#[ignore = "requires root and a temporary folder on ext4, XFS or btrfs"]
fn as_root_another_folder_in_the_roots_place_ends_the_watch() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let mut followed = Followed::over(&root);
    assert!(!followed.marked.mark.is_gone());
    fs::rename(&root, temp.0.join("moved")).unwrap();
    fs::create_dir(&root).unwrap();
    let error = followed.marked.take_batch(&mut Changed::default());
    let error = error.unwrap_err().to_string();
    assert!(error.contains("another folder"), "{error}");
}

#[test]
#[ignore = "requires root and a temporary folder on ext4, XFS or btrfs"]
fn as_root_a_mark_that_went_with_its_disk_is_noticed() {
    let temp = TempDir::new();
    let mark = Mark::on_disk_of(&root_in(&temp)).unwrap();
    assert!(!mark.is_gone());
    let every_mark = on_the_disk(MarkFlags::FAN_MARK_FLUSH);
    let here = None::<&Path>;
    mark.fanotify
        .mark(every_mark, MaskFlags::empty(), std::io::stdin(), here)
        .unwrap();
    assert!(mark.is_gone());
}

#[test]
fn a_disk_that_cannot_be_followed_whole_says_why() {
    let error = Mark::on_disk_of(Path::new("/proc")).err().unwrap();
    assert!(error.to_string().contains("not ext4, XFS or btrfs"));
}
