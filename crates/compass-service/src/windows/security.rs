//! Access control: pipe-owner checks, client authorization and directory ACLs.

use super::{wide, Handle};
use anyhow::{bail, Context, Result};
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{GetLastError, LocalFree, HANDLE};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    CheckTokenMembership, CreateWellKnownSid, EqualSid, GetTokenInformation, IsWellKnownSid,
    RevertToSelf, TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid,
    DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    PSID, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::System::Pipes::ImpersonateNamedPipeClient;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const SECURITY_MAX_SID_SIZE: usize = 68;

/// Refuse a server whose pipe is not owned by SYSTEM or Administrators
/// (or, when `allow_current_user`, by the calling user).
pub(super) fn verify_server_owner(
    pipe: HANDLE,
    allow_current_user: bool,
    pipe_name: &str,
) -> Result<()> {
    let mut owner: PSID = null_mut();
    let mut descriptor = null_mut();
    let status = unsafe {
        GetSecurityInfo(
            pipe,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(std::io::Error::from_raw_os_error(status as i32))
            .context("read the owner of the Compass service pipe");
    }
    let trusted = unsafe {
        IsWellKnownSid(owner, WinLocalSystemSid) != 0
            || IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0
    } || (allow_current_user && is_current_user(owner));
    let owner_text = if trusted {
        String::new()
    } else {
        sid_string(owner)
    };
    unsafe { LocalFree(descriptor as _) };
    if !trusted {
        bail!(
            "refusing to use {pipe_name}: it is owned by {owner_text}, not by SYSTEM or \
             Administrators, so it may not be the Compass service"
        );
    }
    Ok(())
}

fn is_current_user(sid: PSID) -> bool {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let token = Handle(token);
    // u64 storage keeps TOKEN_USER suitably aligned.
    let mut buffer = vec![0u64; 64];
    let mut needed = 0u32;
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            &mut needed,
        )
    };
    if ok == 0 {
        return false;
    }
    let user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
    unsafe { EqualSid(user.User.Sid, sid) != 0 }
}

fn sid_string(sid: PSID) -> String {
    let mut text = null_mut();
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return "an unknown account".into();
    }
    let length = (0..).take_while(|&i| unsafe { *text.add(i) } != 0).count();
    let value = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) });
    unsafe { LocalFree(text as _) };
    value
}

/// Check the client's token for Administrators membership. Clients connect
/// at identification level, which is sufficient for this check.
pub(super) fn client_is_administrator(pipe: HANDLE) -> Result<bool> {
    let mut sid = [0u8; SECURITY_MAX_SID_SIZE];
    let mut sid_len = sid.len() as u32;
    if unsafe {
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            null_mut(),
            sid.as_mut_ptr().cast(),
            &mut sid_len,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error()).context("create Administrators SID");
    }
    if unsafe { ImpersonateNamedPipeClient(pipe) } == 0 {
        return Err(std::io::Error::last_os_error()).context("identify pipe client");
    }
    let mut is_member = 0;
    let result =
        unsafe { CheckTokenMembership(null_mut(), sid.as_mut_ptr().cast(), &mut is_member) };
    let auth_error = if result == 0 {
        Some(std::io::Error::last_os_error())
    } else {
        None
    };
    unsafe { RevertToSelf() };
    if let Some(err) = auth_error {
        return Err(err).context("check Administrators membership");
    }
    Ok(is_member != 0)
}

pub(super) fn protect_directory(dir: &Path, sddl: &str) -> Result<()> {
    let path = wide(dir.as_os_str());
    let sddl = wide(sddl);
    let mut descriptor = null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error()).context("create service directory ACL");
    }
    use windows_sys::Win32::Security::GetSecurityDescriptorDacl;
    let mut present = 0;
    let mut defaulted = 0;
    let mut dacl = null_mut();
    let ok =
        unsafe { GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) };
    let status = if ok == 0 || present == 0 {
        unsafe { GetLastError() }
    } else {
        unsafe {
            SetNamedSecurityInfoW(
                path.as_ptr() as *mut _,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                dacl,
                null_mut(),
            )
        }
    };
    unsafe { LocalFree(descriptor as _) };
    if status != 0 {
        return Err(std::io::Error::from_raw_os_error(status as i32))
            .context("set service directory ACL");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::client::open_pipe_client;
    use crate::windows::test_support::{start_test_server, stop_test_server};
    use std::os::windows::io::AsRawHandle;

    #[test]
    fn clients_refuse_pipes_owned_by_untrusted_accounts() {
        let (name, stop, server) = start_test_server(Vec::new());
        let client = open_pipe_client(&name).unwrap();
        let handle = client.as_raw_handle() as HANDLE;
        // Foreground overrides accept a pipe owned by the current user.
        verify_server_owner(handle, true, &name).unwrap();

        // Without that allowance only SYSTEM or Administrators may own the pipe.
        // This test process owns it, so the outcome depends on its elevation.
        let mut owner: PSID = null_mut();
        let mut descriptor = null_mut();
        let status = unsafe {
            GetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            )
        };
        assert_eq!(status, 0);
        let privileged_owner = unsafe {
            IsWellKnownSid(owner, WinLocalSystemSid) != 0
                || IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0
        };
        unsafe { LocalFree(descriptor as _) };
        let strict = verify_server_owner(handle, false, &name);
        assert_eq!(strict.is_ok(), privileged_owner, "{strict:?}");
        if let Err(err) = strict {
            assert!(err.to_string().contains("refusing to use"));
        }
        drop(client);
        stop_test_server(&name, &stop, server);
    }
}
