use crate::store;
use anyhow::{Context, Result};
use std::{
    io::{self, Read, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING,
        ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree,
    },
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile,
        SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
    },
    System::{
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, PIPE_NOWAIT,
            PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES, SetNamedPipeHandleState,
        },
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

// The lock is also the discovery entry. A stale lock never yields a PID,
// and the client verifies that PID against the pipe's actual server.
pub const SUFFIX: &str = ".lock";

pub fn directory() -> Result<PathBuf> {
    store::dir()
}

fn pipe_name(path: &Path, owner: u32) -> io::Result<Vec<u16>> {
    let stem = path
        .file_stem()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::other("invalid control endpoint"))?;
    Ok(format!(r"\\.\pipe\aed-{owner}-{stem}")
        .encode_utf16()
        .chain(Some(0))
        .collect())
}

/// The default Windows pipe ACL permits reads by other users. Set an ACL
/// for the user SID in the owner's process token before publishing anything.
struct PipeAcl(PSECURITY_DESCRIPTOR);

impl PipeAcl {
    fn for_user() -> io::Result<Self> {
        let mut token = null_mut();
        // SAFETY: All outputs are initialized by the documented Win32 calls.
        // The token and returned allocations are owned by this function.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let token = OwnedHandle::from_raw_handle(token);
            let mut size = 0;
            GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut size);
            let mut info = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
            if GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                info.as_mut_ptr().cast(),
                size,
                &mut size,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let user = &*info.as_ptr().cast::<TOKEN_USER>();
            let mut sid = null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut sid) == 0 {
                return Err(io::Error::last_os_error());
            }
            let len = (0..).take_while(|offset| *sid.add(*offset) != 0).count();
            let sid_text = String::from_utf16_lossy(std::slice::from_raw_parts(sid, len));
            LocalFree(sid.cast());
            let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid_text})")
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let mut acl = null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut acl,
                null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(acl))
        }
    }
}

impl Drop for PipeAcl {
    fn drop(&mut self) {
        // SAFETY: This allocation was returned by the SDDL conversion.
        unsafe { LocalFree(self.0) };
    }
}

pub struct Listener {
    name: Vec<u16>,
    acl: PipeAcl,
    waiting: OwnedHandle,
}

impl Listener {
    pub fn bind(path: &Path) -> Result<Self> {
        let name = pipe_name(path, std::process::id())?;
        let acl = PipeAcl::for_user().context("restrict control pipe to the current user")?;
        let waiting = create(&name, &acl, FILE_FLAG_FIRST_PIPE_INSTANCE)
            .context("open local control pipe")?;
        Ok(Self { name, acl, waiting })
    }

    pub fn accept(&mut self) -> io::Result<Stream> {
        // SAFETY: The handle is a live PIPE_NOWAIT server instance. The
        // null overlapped pointer selects the synchronous, immediate call.
        if unsafe { ConnectNamedPipe(self.waiting.as_raw_handle(), null_mut()) } != 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error().map(|n| n as u32) {
            Some(ERROR_PIPE_CONNECTED) => {}
            Some(ERROR_PIPE_LISTENING) => return Err(io::ErrorKind::WouldBlock.into()),
            Some(ERROR_NO_DATA) => {
                // A probe closed before the owner could accept it.
                self.waiting = create(&self.name, &self.acl, 0)?;
                return Err(io::ErrorKind::WouldBlock.into());
            }
            _ => return Err(error),
        }
        let next = create(&self.name, &self.acl, 0)?;
        Ok(Stream(std::mem::replace(&mut self.waiting, next)))
    }
}

fn create(name: &[u16], acl: &PipeAcl, flags: u32) -> io::Result<OwnedHandle> {
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: acl.0,
        bInheritHandle: 0,
    };
    // SAFETY: The name and descriptor are valid for this call. Byte-mode
    // buffers let Wire keep its existing framing and handle partial writes.
    let pipe = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | flags,
            PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            16 * 1024,
            16 * 1024,
            0,
            &attributes,
        )
    };
    if pipe == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The successful call returned a new, non-inherited handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(pipe) })
}

pub fn connect(path: &Path, owner: u32) -> io::Result<Stream> {
    let name = pipe_name(path, owner)?;
    // SAFETY: Only the named local endpoint is opened, and the server
    // may identify the client but cannot use its token to act as it.
    unsafe {
        let pipe = CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            null_mut(),
        );
        if pipe == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let pipe = OwnedHandle::from_raw_handle(pipe);
        let mut server = 0;
        if GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut server) == 0 {
            return Err(io::Error::last_os_error());
        }
        if server != owner {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "control pipe belongs to a different process",
            ));
        }
        if SetNamedPipeHandleState(pipe.as_raw_handle(), &PIPE_NOWAIT, null(), null()) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Stream(pipe))
    }
}

pub struct Stream(OwnedHandle);

impl Stream {
    pub fn set_nonblocking(&self, _: bool) -> io::Result<()> {
        // Both ends were put in non-waiting mode at open.
        Ok(())
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut size = 0;
        // SAFETY: The pipe is synchronous and the buffer is live for the call.
        if unsafe {
            ReadFile(
                self.0.as_raw_handle(),
                buf.as_mut_ptr(),
                buf.len().min(u32::MAX as usize) as u32,
                &mut size,
                null_mut(),
            )
        } != 0
        {
            return Ok(size as usize);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error().map(|n| n as u32) {
            Some(ERROR_NO_DATA) => Err(io::ErrorKind::WouldBlock.into()),
            Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => Ok(0),
            _ => Err(error),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut size = 0;
        // SAFETY: The pipe is synchronous and the buffer is live for the call.
        if unsafe {
            WriteFile(
                self.0.as_raw_handle(),
                buf.as_ptr(),
                buf.len().min(u32::MAX as usize) as u32,
                &mut size,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if size == 0 && !buf.is_empty() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(size as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
