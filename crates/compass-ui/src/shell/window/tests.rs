use super::*;

const DEFAULT: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
         --autoplay-policy=no-user-gesture-required --disable-gpu";

#[test]
fn wry_arguments_are_kept_and_the_gpu_is_off() {
    assert_eq!(browser_arguments(None), (DEFAULT.to_string(), None));
}

#[test]
fn a_devtools_port_is_added() {
    assert_eq!(
        browser_arguments(Some(" 9333 ")),
        (format!("{DEFAULT} --remote-debugging-port=9333"), None)
    );
}

#[test]
fn only_the_key_menu_command_is_dropped() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SC_CLOSE, SC_KEYMENU, SC_MOVE, WM_KEYUP, WM_SYSCOMMAND, WM_SYSKEYUP,
    };
    let key_menu = SC_KEYMENU as usize;
    assert!(opens_menu(WM_SYSCOMMAND, key_menu));
    assert!(opens_menu(WM_SYSCOMMAND, key_menu | 0x2));
    assert!(!opens_menu(WM_SYSCOMMAND, SC_CLOSE as usize));
    assert!(!opens_menu(WM_SYSCOMMAND, SC_MOVE as usize | 0x2));
    assert!(!opens_menu(WM_SYSKEYUP, key_menu));
    assert!(!opens_menu(WM_KEYUP, key_menu));
}

#[test]
fn a_devtools_port_must_be_a_port() {
    for value in ["", "0", "65536", "-1", "port"] {
        let (arguments, problem) = browser_arguments(Some(value));
        assert_eq!(arguments, DEFAULT, "{value:?}");
        assert!(problem.is_some(), "{value:?}");
    }
}

const PATIENCE: Option<Duration> = Some(Duration::from_millis(50));

#[test]
fn a_hide_that_failed_is_not_taken_for_one_that_happened() {
    let claim = HideClaim::default();
    let (done, hidden) = mpsc::sync_channel(1);
    assert!(claim.claim());
    done.send(Err("the window is gone".into())).unwrap();
    assert_eq!(
        await_hide(&claim, &hidden, PATIENCE),
        Err("the window is gone".into())
    );
    let (done, hidden) = mpsc::sync_channel(1);
    done.send(Ok(())).unwrap();
    assert_eq!(await_hide(&HideClaim::default(), &hidden, PATIENCE), Ok(()));
}

#[test]
fn a_hide_that_never_ran_is_cancelled_so_it_cannot_run_later() {
    let claim = HideClaim::default();
    let (_done, hidden) = mpsc::sync_channel::<Result<(), String>>(1);
    assert_eq!(
        await_hide(&claim, &hidden, PATIENCE),
        Err("the window did not respond".into())
    );
    assert!(!claim.claim(), "a late callback finds it cancelled");
    let (_done, hidden) = mpsc::sync_channel::<Result<(), String>>(1);
    assert_eq!(
        await_hide(&HideClaim::default(), &hidden, None),
        Err("the window did not respond".into()),
        "a callback that could not be posted"
    );
}

#[test]
fn a_claimed_hide_whose_answer_is_lost_does_not_count_as_hidden() {
    let claim = HideClaim::default();
    let (done, hidden) = mpsc::sync_channel::<Result<(), String>>(1);
    assert!(claim.claim());
    drop(done);
    assert_eq!(
        await_hide(&claim, &hidden, PATIENCE),
        Err("the window did not confirm the hide".into())
    );
}
