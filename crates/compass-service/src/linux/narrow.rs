use super::btrfs::TREE_SEARCH;
use super::fanotify::ONLY_HANDLES;
use anyhow::{Context, Result};
use compass_windows::ENCRYPTION_REQUESTS;
use nix::libc::{self, c_long};
use seccompiler::{
    apply_filter, BackendError, BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp,
    SeccompCondition, SeccompFilter, SeccompRule,
};
use std::env::consts::ARCH;

// libc has no name for them on x86-64; the numbers are the same on every architecture built here.
const SETXATTRAT: c_long = 463;
const REMOVEXATTRAT: c_long = 466;

const NEVER_USED: [c_long; 14] = [
    libc::SYS_setxattr,
    libc::SYS_lsetxattr,
    libc::SYS_fsetxattr,
    SETXATTRAT,
    libc::SYS_removexattr,
    libc::SYS_lremovexattr,
    libc::SYS_fremovexattr,
    REMOVEXATTRAT,
    libc::SYS_shmctl,
    libc::SYS_semctl,
    libc::SYS_msgctl,
    libc::SYS_io_uring_setup,
    libc::SYS_sendmsg,
    libc::SYS_sendmmsg,
];

// Threads inherit it, so it comes before the first one.
pub(super) fn narrow() -> Result<()> {
    let refused = refused().context("make the filter of system calls")?;
    apply_filter(&refused).context(
        "limit the service to the system calls it uses (the systemd unit must be the one of this version)",
    )
}

fn refused() -> Result<BpfProgram, BackendError> {
    let [policy, key] = ENCRYPTION_REQUESTS;
    let requests = [TREE_SEARCH, policy, key].map(|request| is_not(1, request as u64));
    let requests = requests.into_iter().collect::<Result<_, _>>()?;
    let mut refused = vec![
        (libc::SYS_ioctl, vec![SeccompRule::new(requests)?]),
        (
            libc::SYS_fanotify_init,
            vec![
                SeccompRule::new(vec![is_not(0, ONLY_HANDLES.bits().into())?])?,
                SeccompRule::new(vec![is_not(1, libc::O_RDONLY.unsigned_abs().into())?])?,
            ],
        ),
    ];
    // No rule at all: whatever the arguments.
    refused.extend(NEVER_USED.map(|call| (call, Vec::new())));
    SeccompFilter::new(
        refused.into_iter().collect(),
        SeccompAction::Allow,
        SeccompAction::Errno(libc::EPERM.unsigned_abs()),
        ARCH.try_into()?,
    )?
    .try_into()
}

// The kernel reads 32 bits of these arguments, and so does the comparison.
fn is_not(argument: u8, value: u64) -> Result<SeccompCondition, BackendError> {
    let (length, differs) = (SeccompCmpArgLen::Dword, SeccompCmpOp::Ne);
    SeccompCondition::new(argument, length, differs, value)
}

#[cfg(test)]
mod tests;
