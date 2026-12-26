use super::*;
use crate::windows::actions::{drag_item, Apartment};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

#[test]
fn a_drop_is_told_by_its_effect_or_by_the_move_the_target_recorded() {
    let dropped = 0x0004_0100;
    assert_eq!(outcome(dropped, DROPEFFECT_COPY, 0), Outcome::Dropped);
    assert_eq!(outcome(dropped, DROPEFFECT_LINK, 0), Outcome::Dropped);
    assert_eq!(outcome(dropped, 0, DROPEFFECT_MOVE), Outcome::Dropped);
    assert_eq!(outcome(dropped, 0, 0), Outcome::Kept);
    assert_eq!(outcome(dropped, 0x8000_0000, 0), Outcome::Kept);
    assert_eq!(
        outcome(DRAGDROP_S_CANCEL, DROPEFFECT_COPY, 0),
        Outcome::Kept
    );
    let error = 0x8000_4005_u32 as i32;
    assert_eq!(
        outcome(error, DROPEFFECT_COPY, 0),
        Outcome::Failed("error 0x80004005".into())
    );
}

#[test]
fn the_data_object_offers_the_path_without_reading_the_file_again() {
    let folder = std::env::temp_dir().join(format!("compass-drag-test-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("dragged \u{e9}.txt");
    std::fs::write(&file, b"x").unwrap();
    let path = file.to_str().unwrap();
    let _apartment = Apartment::enter().unwrap();
    let item = drag_item(path).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();

    let data = data_object(&item).unwrap();
    let request = FORMATETC {
        cfFormat: 15, // CF_HDROP
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    // SAFETY: the request outlives the call; the medium is released below.
    let mut medium = unsafe { data.GetData(&request) }.unwrap();
    // SAFETY: CF_HDROP in an HGLOBAL is a drop handle.
    let drop = HDROP(unsafe { medium.u.hGlobal }.0);
    let mut name = [0u16; 512];
    // SAFETY: a live drop handle and a buffer the call is told the size of.
    let length = unsafe { DragQueryFileW(drop, 0, Some(&mut name)) } as usize;
    // SAFETY: the medium came from GetData and is released once.
    unsafe { ReleaseStgMedium(&mut medium) };
    // The Shell answers long names, where the temporary folder may be a short one.
    let offered = String::from_utf16(&name[..length]).unwrap();
    let tail = format!(
        "\\compass-drag-test-{}\\dragged \u{e9}.txt",
        std::process::id()
    );
    assert!(
        offered.to_lowercase().ends_with(&tail),
        "{offered} for {path}"
    );
}

#[test]
fn a_missing_item_is_not_dragged() {
    let path = std::env::temp_dir().join("compass-drag-test-missing\\a.txt");
    let path = path.to_str().unwrap();
    let error = drag_item(path).err().unwrap().to_string();
    assert_eq!(error, format!("Cannot drag {path}: it no longer exists."));
}
