use super::MAX_CLIENTS;
use std::ffi::c_void;
use std::io;
use std::mem::{self, MaybeUninit};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::Duration;
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use tokio::time::{self, Instant};
use windows_sys::Win32::Foundation::{LocalFree, ERROR_PIPE_BUSY};
use windows_sys::Win32::Globalization::lstrlenW;
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenUser, SECURITY_ATTRIBUTES, SECURITY_MAX_SID_SIZE, TOKEN_QUERY,
    TOKEN_USER,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub(super) struct AdminListener {
    path: PathBuf,
    listener: NamedPipeServer,
    acl: Vec<u16>,
}

impl AdminListener {
    pub(super) fn bind(path: &Path) -> io::Result<Self> {
        validate_path(path)?;
        // Allow the daemon's own account (including its unelevated CLI), LocalSystem,
        // and elevated local administrators. The default pipe ACL allows everyone to read.
        let acl: Vec<_> = format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{})", user_sid()?)
            .encode_utf16()
            .chain([0])
            .collect();
        let listener = create_pipe(path, &acl, true)?;
        Ok(Self {
            path: path.to_owned(),
            listener,
            acl,
        })
    }

    pub(super) async fn accept(&mut self) -> io::Result<Option<NamedPipeServer>> {
        self.listener.connect().await?;
        // Keep a listener instance available while the accepted client is served.
        let next = create_pipe(&self.path, &self.acl, false)?;
        Ok(Some(mem::replace(&mut self.listener, next)))
    }
}

pub(super) async fn connect(path: &Path) -> io::Result<NamedPipeClient> {
    validate_path(path)?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match ClientOptions::new().open(path) {
            Err(error)
                if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                    && Instant::now() < deadline =>
            {
                time::sleep(Duration::from_millis(20)).await;
            }
            result => return result,
        }
    }
}

fn validate_path(path: &Path) -> io::Result<()> {
    const PREFIX: &[u8] = br"\\.\pipe\";
    let path = path.as_os_str().as_encoded_bytes();
    if path.len() > PREFIX.len()
        && path[..PREFIX.len()].eq_ignore_ascii_case(PREFIX)
        && !path[PREFIX.len()..].contains(&b'\\')
        && !path.contains(&0)
    {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            r"expected a local pipe name of the form \\.\pipe\name",
        ))
    }
}

fn create_pipe(path: &Path, acl: &[u16], first: bool) -> io::Result<NamedPipeServer> {
    let mut descriptor = ptr::null_mut();
    // SAFETY: acl is a NUL-terminated SDDL string and descriptor receives an owned allocation.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            acl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let descriptor = LocalAllocation(descriptor);
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    // SAFETY: attributes and its security descriptor remain valid throughout CreateNamedPipeW.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .max_instances(MAX_CLIENTS + 1)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(path, ptr::from_mut(&mut attributes).cast())
    }
}

fn user_sid() -> io::Result<String> {
    let mut token = ptr::null_mut();
    // SAFETY: the process pseudohandle is valid and token receives an owned handle on success.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcessToken succeeded and this handle is owned by the caller.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    #[repr(C)]
    struct TokenUserBuffer {
        user: TOKEN_USER,
        sid: [u8; SECURITY_MAX_SID_SIZE as usize],
    }
    let mut user = MaybeUninit::<TokenUserBuffer>::uninit();
    let mut written = 0;
    // SAFETY: the buffer is aligned and can hold TOKEN_USER and its trailing SID.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            mem::size_of::<TokenUserBuffer>() as u32,
            &mut written,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut sid = ptr::null_mut();
    // SAFETY: GetTokenInformation initialized TOKEN_USER and its SID, which is alive in user.
    if unsafe { ConvertSidToStringSidW((*user.as_ptr()).user.User.Sid, &mut sid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _allocation = LocalAllocation(sid.cast());
    // SAFETY: ConvertSidToStringSidW returned a NUL-terminated UTF-16 allocation.
    let chars = unsafe { std::slice::from_raw_parts(sid, lstrlenW(sid) as usize) };
    Ok(String::from_utf16_lossy(chars))
}

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: all instances wrap owned allocations returned by Win32 for LocalFree.
        unsafe { LocalFree(self.0) };
    }
}
