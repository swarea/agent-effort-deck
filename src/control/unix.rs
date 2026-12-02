use crate::store;
use anyhow::{Context, Result, ensure};
use std::{
    fs, io,
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
};

pub use std::os::unix::net::UnixStream as Stream;
pub const SUFFIX: &str = ".control";

pub struct Listener {
    socket: UnixListener,
    path: PathBuf,
}

impl Listener {
    pub fn bind(path: &Path) -> Result<Self> {
        ensure!(
            path.as_os_str().len() <= SOCKET_PATH_LIMIT,
            "{} is too long for a Unix socket; set XDG_RUNTIME_DIR to a shorter directory",
            path.display()
        );
        let dir = path.parent().context("socket directory")?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("create {}", dir.display()))?;
        validate_directory(dir)?;
        // The caller holds the session lock, so any existing socket is stale.
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("remove a stale control socket"),
        }
        let listener = Self {
            socket: UnixListener::bind(path)
                .with_context(|| format!("listen at {}", path.display()))?,
            path: path.to_owned(),
        };
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        listener.socket.set_nonblocking(true)?;
        Ok(listener)
    }

    pub fn accept(&mut self) -> io::Result<Stream> {
        self.socket.accept().map(|(stream, _)| stream)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub fn connect(path: &Path, _owner: u32) -> io::Result<Stream> {
    Stream::connect(path)
}

/// Sockets live in the user's runtime directory, which is private, short
/// and cleared at logout, or beside the session records without one.
/// When neither leaves room for a socket path, a private directory under
/// the system's temporary directory takes them.
pub fn directory() -> Result<PathBuf> {
    // "claude-", the longest host prefix, a 36-character ID, ".control" and a separator.
    let fits = |dir: &std::path::Path| dir.as_os_str().len() + 52 <= SOCKET_PATH_LIMIT;
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute() && dir.is_dir())
        .map(|dir| dir.join("aed"))
        .filter(|dir| fits(dir))
    {
        return Ok(runtime);
    }
    // Beside the session records, in a directory of its own that AED
    // creates private; the records' directory may predate that.
    let state = store::dir()?.with_file_name("control");
    if fits(&state) {
        return Ok(state);
    }
    // SAFETY: getuid has no preconditions.
    let user = unsafe { libc::getuid() };
    let name = format!("aed-{user}");
    let temporary = std::env::temp_dir().join(&name);
    if fits(&temporary) {
        return Ok(temporary);
    }
    Ok(Path::new("/tmp").join(name))
}

/// A socket directory must belong to this user and admit no one else, so
/// another user cannot place or read a socket there.
pub fn validate_directory(dir: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::symlink_metadata(dir).with_context(|| format!("read {}", dir.display()))?;
    // SAFETY: getuid has no preconditions.
    let user = unsafe { libc::getuid() };
    ensure!(
        metadata.is_dir() && metadata.uid() == user && metadata.mode() & 0o077 == 0,
        "{} is not a private directory of this user; AED will not use it for sockets",
        dir.display()
    );
    Ok(())
}

/// The longest socket path every supported platform accepts.
const SOCKET_PATH_LIMIT: usize = 100;
