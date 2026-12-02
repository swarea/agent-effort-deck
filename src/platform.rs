//! Platform defaults and small OS operations shared by the session and config stores.

use anyhow::{Context, Result};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

pub fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

pub fn home() -> Result<PathBuf> {
    #[cfg(windows)]
    return std::env::home_dir()
        .or_else(|| env_path("HOME"))
        .context("user profile is unavailable");
    #[cfg(unix)]
    env_path("HOME").context("HOME is not set")
}

pub fn same_directory(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    #[cfg(windows)]
    if let (Ok(left), Ok(right)) = (left.canonicalize(), right.canonicalize()) {
        return left == right;
    }
    false
}

#[cfg(windows)]
pub fn app_data(variable: &str, folder: &str) -> Option<PathBuf> {
    env_path(variable)
        .filter(|path| path.is_absolute())
        .or_else(|| home().ok().map(|home| home.join("AppData").join(folder)))
}

/// False when another handle holds the lock. Closing the file releases it.
pub fn try_lock(file: &File, exclusive: bool) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let mode = if exclusive {
            libc::LOCK_EX
        } else {
            libc::LOCK_SH
        };
        // SAFETY: The file owns the descriptor for the lifetime of this call.
        if unsafe { libc::flock(file.as_raw_fd(), mode | libc::LOCK_NB) } == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::WouldBlock {
            return Ok(false);
        }
        Err(error)
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{
            Foundation::ERROR_LOCK_VIOLATION,
            Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx},
        };

        let mode = if exclusive {
            LOCKFILE_EXCLUSIVE_LOCK
        } else {
            0
        };
        let mut range = lock_range();
        // SAFETY: The file is opened synchronously and the range outlives the call.
        if unsafe {
            LockFileEx(
                file.as_raw_handle(),
                mode | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut range,
            )
        } != 0
        {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) {
            return Ok(false);
        }
        Err(error)
    }
}

#[cfg(windows)]
fn lock_range() -> windows_sys::Win32::System::IO::OVERLAPPED {
    use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};

    // Lock a sentinel byte far beyond EOF so normal readers can still
    // read the config and the PID regardless of the lock state.
    OVERLAPPED {
        Anonymous: OVERLAPPED_0 {
            Anonymous: OVERLAPPED_0_0 {
                Offset: 0,
                OffsetHigh: 1,
            },
        },
        ..Default::default()
    }
}

#[cfg(windows)]
pub fn unlock(file: &File) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;

    // SAFETY: This is the same sentinel range and live handle used to lock.
    unsafe { UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &mut lock_range()) };
}

pub fn random(bytes: &mut [u8]) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Read;
        File::open("/dev/urandom")?.read_exact(bytes)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Security::Cryptography::{
            BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
        };
        // SAFETY: The system RNG writes exactly the supplied buffer length.
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                bytes.as_mut_ptr(),
                bytes.len().try_into().map_err(io::Error::other)?,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status < 0 {
            return Err(io::Error::other(format!("system RNG failed ({status:#x})")));
        }
        Ok(())
    }
}
