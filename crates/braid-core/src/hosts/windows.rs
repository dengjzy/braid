use super::stage_error;
use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;
use windows_sys::Win32::Foundation::{
    GetLastError, LocalFree, ERROR_ACCESS_DENIED, ERROR_INVALID_OWNER, ERROR_INVALID_PRIMARY_GROUP,
    ERROR_NOT_ALL_ASSIGNED, ERROR_NO_TOKEN, ERROR_PRIVILEGE_NOT_HELD, ERROR_SUCCESS,
};
use windows_sys::Win32::Globalization::lstrlenW;
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW,
    SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, DuplicateTokenEx, GetSecurityDescriptorControl, LookupPrivilegeValueW,
    SecurityImpersonation, TokenImpersonation, ACL, DACL_SECURITY_INFORMATION,
    GROUP_SECURITY_INFORMATION, LUID_AND_ATTRIBUTES, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSID, SE_DACL_PROTECTED, SE_PRIVILEGE_ENABLED,
    SE_RESTORE_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_PRIVILEGES,
    TOKEN_QUERY, UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken, SetThreadToken,
};

const SECURITY_INFO: u32 =
    OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;

pub(super) fn replace(path: &Path, temp: tempfile::NamedTempFile) -> io::Result<()> {
    let original = FileSecurity::read(path)
        .map_err(|error| stage_error("read original hosts security descriptor", error))?;
    let expected = original
        .sddl()
        .map_err(|error| stage_error("encode original hosts security descriptor", error))?;
    let staged_descriptor = || {
        FileSecurity::read(temp.path())
            .and_then(|security| security.sddl())
            .map_err(|error| stage_error("read staged hosts security descriptor", error))
    };
    if staged_descriptor()? != expected {
        original.apply(temp.path()).map_err(|error| {
            stage_error("copy hosts security descriptor to staging file", error)
        })?;
        if staged_descriptor()? != expected {
            return Err(io::Error::other(
                "the staged hosts file's owner, group, or access rules differ from the original",
            ));
        }
    }
    // The staging file is on the same volume. Persist replaces the file with a rename,
    // retaining the verified descriptor on the staged file without merging ACLs again.
    let result = match temp.persist(path) {
        Err(error) if error.error.kind() == io::ErrorKind::PermissionDenied => {
            let _restore = RestorePrivilege::enable()
                .map_err(|error| stage_error("enable hosts restore privilege for rename", error))?;
            error.file.persist(path)
        }
        result => result,
    };
    result
        .map(|_| ())
        .map_err(|error| stage_error("rename staged hosts file into place", error.error))
}

struct FileSecurity {
    descriptor: LocalAllocation,
    owner: PSID,
    group: PSID,
    dacl: *mut ACL,
}

impl FileSecurity {
    fn read(path: &Path) -> io::Result<Self> {
        let mut owner = ptr::null_mut();
        let mut group = ptr::null_mut();
        let mut dacl = ptr::null_mut();
        let mut descriptor = ptr::null_mut();
        // SAFETY: the path is NUL-terminated and all outputs are valid pointers. On
        // success the owner, group and DACL pointers are backed by descriptor.
        let status = unsafe {
            GetNamedSecurityInfoW(
                wide(path).as_ptr(),
                SE_FILE_OBJECT,
                SECURITY_INFO,
                &mut owner,
                &mut group,
                &mut dacl,
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        win32_result(status)?;
        Ok(Self {
            descriptor: LocalAllocation(descriptor),
            owner,
            group,
            dacl,
        })
    }

    fn sddl(&self) -> io::Result<Vec<u16>> {
        let mut text = ptr::null_mut();
        // SAFETY: descriptor is a valid Win32 allocation and text receives an owned string.
        if unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                self.descriptor.0,
                SDDL_REVISION_1,
                SECURITY_INFO,
                &mut text,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let _allocation = LocalAllocation(text.cast());
        // SAFETY: the allocation contains a NUL-terminated UTF-16 string.
        Ok(unsafe { std::slice::from_raw_parts(text, lstrlenW(text) as usize) }.to_vec())
    }

    fn apply(&self, path: &Path) -> io::Result<()> {
        let mut control = 0;
        let mut revision = 0;
        // SAFETY: descriptor is valid and the two output variables live through the call.
        if unsafe { GetSecurityDescriptorControl(self.descriptor.0, &mut control, &mut revision) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        let protection = if control & SE_DACL_PROTECTED != 0 {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
        let path = wide(path);
        let apply = || {
            // SAFETY: path is NUL-terminated and self owns the descriptor backing the SID
            // and DACL pointers. A null DACL is permitted when it was read from the source.
            unsafe {
                SetNamedSecurityInfoW(
                    path.as_ptr(),
                    SE_FILE_OBJECT,
                    SECURITY_INFO | protection,
                    self.owner,
                    self.group,
                    self.dacl,
                    ptr::null(),
                )
            }
        };
        let status = apply();
        if matches!(
            status,
            ERROR_ACCESS_DENIED
                | ERROR_INVALID_OWNER
                | ERROR_INVALID_PRIMARY_GROUP
                | ERROR_PRIVILEGE_NOT_HELD
        ) {
            // The hosts file may be owned by a principal outside the current token.
            // Enable the restore privilege on a duplicate, only for this thread and call.
            let _restore = RestorePrivilege::enable()?;
            return win32_result(apply());
        }
        win32_result(status)
    }
}

struct RestorePrivilege(Option<OwnedHandle>);

impl RestorePrivilege {
    fn enable() -> io::Result<Self> {
        let mut existing = ptr::null_mut();
        // SAFETY: GetCurrentThread is a valid pseudohandle and existing is an output pointer.
        let previous = if unsafe {
            OpenThreadToken(
                GetCurrentThread(),
                TOKEN_DUPLICATE | TOKEN_IMPERSONATE,
                1,
                &mut existing,
            )
        } != 0
        {
            // SAFETY: OpenThreadToken returned a handle owned by the caller.
            Some(unsafe { OwnedHandle::from_raw_handle(existing) })
        } else {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_NO_TOKEN as i32) {
                return Err(error);
            }
            None
        };
        let primary;
        let source = if let Some(previous) = &previous {
            previous.as_raw_handle()
        } else {
            // SAFETY: GetCurrentProcess is valid and existing receives an owned token.
            if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE, &mut existing) } == 0
            {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: OpenProcessToken succeeded and returned an owned handle.
            primary = unsafe { OwnedHandle::from_raw_handle(existing) };
            primary.as_raw_handle()
        };
        let mut token = ptr::null_mut();
        // SAFETY: source is live and token is an output pointer for an owned handle.
        if unsafe {
            DuplicateTokenEx(
                source,
                TOKEN_ADJUST_PRIVILEGES | TOKEN_IMPERSONATE | TOKEN_QUERY,
                ptr::null(),
                SecurityImpersonation,
                TokenImpersonation,
                &mut token,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: DuplicateTokenEx succeeded and returned an owned handle.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let mut privilege = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES::default()],
        };
        // SAFETY: SE_RESTORE_NAME is a NUL-terminated name and Luid is a valid output.
        if unsafe {
            LookupPrivilegeValueW(
                ptr::null(),
                SE_RESTORE_NAME,
                &mut privilege.Privileges[0].Luid,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        privilege.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        // SAFETY: the token is a live duplicate and privilege describes one entry.
        if unsafe {
            AdjustTokenPrivileges(
                token.as_raw_handle(),
                0,
                &privilege,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: GetLastError reports whether AdjustTokenPrivileges found the privilege.
        if unsafe { GetLastError() } == ERROR_NOT_ALL_ASSIGNED {
            return Err(io::Error::from_raw_os_error(
                ERROR_PRIVILEGE_NOT_HELD as i32,
            ));
        }
        // SAFETY: a null thread pointer means the current thread; token is a live
        // impersonation token and SetThreadToken keeps its own reference.
        if unsafe { SetThreadToken(ptr::null(), token.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(previous))
    }
}

impl Drop for RestorePrivilege {
    fn drop(&mut self) {
        let previous = self
            .0
            .as_ref()
            .map_or(ptr::null_mut(), AsRawHandle::as_raw_handle);
        // SAFETY: previous is a live impersonation token or null to remove impersonation.
        if unsafe { SetThreadToken(ptr::null(), previous) } == 0 {
            // Continuing could run unrelated work on this thread with elevated privileges.
            std::process::abort();
        }
    }
}

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: the allocation is owned and was returned by Win32 for LocalFree.
        unsafe { LocalFree(self.0) };
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn win32_result(status: u32) -> io::Result<()> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hosts::HostsSync;
    use std::fs;
    use std::net::Ipv4Addr;
    use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
    use windows_sys::Win32::Security::GetSecurityDescriptorDacl;

    #[test]
    fn hosts_sync_preserves_the_existing_security_descriptor() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hosts");
        let original = b"127.0.0.1 localhost\r\n";
        fs::write(&path, original).unwrap();
        let inherited = FileSecurity::read(&path).unwrap().sddl().unwrap();
        let inherited_text = String::from_utf16(&inherited).unwrap();
        let (owner, _) = inherited_text
            .strip_prefix("O:")
            .unwrap()
            .split_once("G:")
            .unwrap();

        // A protected DACL with explicit grants differs from the staged file's inheritance.
        let sddl: Vec<_> = format!("D:P(A;;FA;;;{owner})(A;;FR;;;SY)")
            .encode_utf16()
            .chain([0])
            .collect();
        let mut descriptor = ptr::null_mut();
        // SAFETY: sddl is NUL-terminated and descriptor receives an owned allocation.
        assert_ne!(
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl.as_ptr(),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    ptr::null_mut(),
                )
            },
            0
        );
        let descriptor = LocalAllocation(descriptor);
        let (mut present, mut defaulted) = (0, 0);
        let mut acl = ptr::null_mut();
        // SAFETY: descriptor is live and all three outputs are valid pointers.
        assert_ne!(
            unsafe {
                GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut acl, &mut defaulted)
            },
            0
        );
        assert_ne!(present, 0);
        // SAFETY: the path is NUL-terminated and acl remains backed by descriptor.
        win32_result(unsafe {
            SetNamedSecurityInfoW(
                wide(&path).as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                acl,
                ptr::null(),
            )
        })
        .unwrap();
        let before = FileSecurity::read(&path).unwrap().sddl().unwrap();
        assert_ne!(before, inherited);

        let hosts = HostsSync::install(&path, [("nas", Ipv4Addr::LOCALHOST)]).unwrap();
        assert_eq!(FileSecurity::read(&path).unwrap().sddl().unwrap(), before);
        drop(hosts);
        assert_eq!(FileSecurity::read(&path).unwrap().sddl().unwrap(), before);
        assert_eq!(fs::read(&path).unwrap(), original);
    }
}
