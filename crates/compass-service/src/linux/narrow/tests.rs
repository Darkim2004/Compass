use super::*;
use nix::sys::fanotify::InitFlags;
use rustix::ioctl::Opcode;
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::thread;

const CALLS: [c_long; 14] = [
    libc::SYS_setxattr,
    libc::SYS_lsetxattr,
    libc::SYS_fsetxattr,
    463,
    libc::SYS_removexattr,
    libc::SYS_lremovexattr,
    libc::SYS_fremovexattr,
    466,
    libc::SYS_shmctl,
    libc::SYS_semctl,
    libc::SYS_msgctl,
    libc::SYS_sendmsg,
    libc::SYS_sendmmsg,
    libc::SYS_io_uring_setup,
];

fn errno(result: c_long) -> i32 {
    match result {
        -1 => io::Error::last_os_error().raw_os_error().unwrap(),
        _ => 0,
    }
}

// The filter ends with the thread, so the other tests do not have it.
fn narrowed(check: impl FnOnce() + Send) {
    thread::scope(|scope| {
        let narrowed = scope.spawn(|| {
            narrow().unwrap();
            check();
        });
        narrowed.join().unwrap();
    });
}

#[test]
fn only_the_requests_of_compass_are_let_through() {
    let (reader, mut writer) = io::pipe().unwrap();
    writer.write_all(b"four").unwrap();
    let ask = |request: Opcode| {
        let mut answer = [0u8; 4096];
        // SAFETY: the buffer is as large as any answer of the requests tried here.
        let asked = unsafe { libc::ioctl(reader.as_raw_fd(), request as libc::Ioctl, &mut answer) };
        errno(asked.into())
    };
    let waiting = libc::FIONREAD as Opcode;
    let [policy, key] = ENCRYPTION_REQUESTS;
    let of_compass = [TREE_SEARCH, policy, key];
    let before = of_compass.map(ask);
    assert_eq!(ask(waiting), 0);
    assert!(!before.contains(&libc::EPERM), "{before:?}");

    narrowed(|| {
        assert_eq!(ask(waiting), libc::EPERM);
        assert_eq!(of_compass.map(ask), before);
    });
}

#[test]
fn what_compass_never_uses_is_refused() {
    // SAFETY: with descriptors and pointers that lead nowhere, none of these calls does anything.
    let call = |number: c_long| errno(unsafe { libc::syscall(number, -1, 0, 0, 0, 0, 0) });
    for number in CALLS {
        // Some systems refuse every ring.
        let is_ring = number == libc::SYS_io_uring_setup;
        assert!(is_ring || call(number) != libc::EPERM, "{number}");
    }
    narrowed(|| assert_eq!(CALLS.map(call), [libc::EPERM; 14]));
}

#[test]
#[ignore = "needs root"]
fn as_root_only_events_with_handles_can_be_asked_for() {
    let start = |flags: InitFlags, event_flags: i32| {
        // SAFETY: it takes two numbers; a descriptor that it returns is closed below.
        let group = unsafe { libc::fanotify_init(flags.bits(), event_flags.unsigned_abs()) };
        if group >= 0 {
            // SAFETY: the descriptor was just made and nothing else knows of it.
            unsafe { libc::close(group) };
        }
        errno(group.into())
    };
    let handles = InitFlags::from_bits_retain(libc::FAN_REPORT_DFID_NAME);
    let all = || {
        [
            start(ONLY_HANDLES, libc::O_RDONLY),
            start(ONLY_HANDLES, libc::O_RDWR),
            start(ONLY_HANDLES.difference(handles), libc::O_RDONLY),
        ]
    };
    assert_eq!(all(), [0; 3]);
    narrowed(|| assert_eq!(all(), [0, libc::EPERM, libc::EPERM]));
}
