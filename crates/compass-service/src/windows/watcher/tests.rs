use super::*;
use notify::event::{Flag, RemoveKind};

fn event(kind: EventKind, path: &str) -> Event {
    Event::new(kind).add_path(path.into())
}

#[test]
fn notifications_say_what_they_mean_for_the_watch() {
    let root = PathBuf::from("/mnt/d/watched");
    let report = |result| classify(result, &root);

    let (paths, said, _) = report(Err(notify::Error::generic("read failed")));
    assert_eq!((paths, said), (vec![], Report::Ended));
    let rescan = Event::new(EventKind::Other).set_flag(Flag::Rescan);
    assert_eq!(report(Ok(rescan)).1, Report::Missed);
    let flagged = event(EventKind::Any, "/mnt/d/watched/a.txt").set_flag(Flag::Rescan);
    assert_eq!(report(Ok(flagged)).1, Report::Missed);
    let (paths, said, _) = report(Ok(event(
        EventKind::Remove(RemoveKind::Folder),
        "/mnt/d/watched",
    )));
    assert_eq!(
        (paths, said),
        (vec![PathBuf::from("/mnt/d/watched")], Report::Ended)
    );
    let (paths, said, _) = report(Ok(event(
        EventKind::Remove(RemoveKind::Any),
        "/mnt/d/watched/sub",
    )));
    assert_eq!(
        (paths, said),
        (vec![PathBuf::from("/mnt/d/watched/sub")], Report::Fine)
    );
}

#[cfg(windows)]
#[test]
fn a_watched_folder_reported_removed_in_another_spelling_ends_its_watch() {
    let root = PathBuf::from("D:\\watched");
    let removed = event(EventKind::Remove(RemoveKind::Folder), "d:/WATCHED");
    let (paths, said, _) = classify(Ok(removed), &root);
    assert_eq!(
        (paths, said),
        (vec![PathBuf::from("d:/WATCHED")], Report::Ended)
    );
}
