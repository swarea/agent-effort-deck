//! Managed session records, so a resumed session keeps its governing state.
//!
//! The host keeps the conversation. AED keeps what it governs: the native
//! session ID, working directory, tiers, policy and the deck's position.

use crate::engine::{Deck, Saved, Tier, Tuning};
use crate::instrument::Instrument;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Record {
    pub version: u32,
    pub host: String,
    /// The host's own session (Claude Code, Pi) or thread (Codex) ID.
    #[serde(alias = "session_id")]
    pub native_id: String,
    /// The host version last reported for this session.
    #[serde(default)]
    pub host_version: Option<String>,
    pub cwd: PathBuf,
    /// The native config location, without account data or environment values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<NativeEnvironment>,
    #[serde(default, skip_serializing_if = "NativeRouting::is_unknown")]
    pub routing: NativeRouting,
    pub instrument: String,
    /// The instrument's stored supply, such as fuel or a wound spring.
    #[serde(default)]
    pub instrument_state: Option<Instrument>,
    pub tiers: Vec<Tier>,
    pub tuning: Tuning,
    pub idle_drain_percent: f64,
    pub deck: Saved,
    pub updated_unix: u64,
    /// The host's state when the record was written, for `aed watch`.
    #[serde(default)]
    pub live: Option<serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeEnvironment {
    pub home: PathBuf,
    /// The host can distinguish its built-in location from an explicit one.
    custom: bool,
}

impl NativeEnvironment {
    pub fn resolve(selected: Option<&Path>, variable: &str, default: &str) -> Result<Self> {
        if let Some(path) = selected {
            anyhow::ensure!(path.is_dir(), "--host-home must name an existing directory");
        }
        let inherited = std::env::var_os(variable).filter(|value| !value.is_empty());
        let custom = selected
            .map(Path::to_path_buf)
            .or_else(|| inherited.map(PathBuf::from));
        let home = match &custom {
            Some(path) => std::path::absolute(path)?,
            None => {
                PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(default)
            }
        };
        Ok(Self {
            home: home.canonicalize().unwrap_or(home),
            custom: custom.is_some(),
        })
    }

    pub fn apply(&self, command: &mut std::process::Command, variable: &str) {
        if self.custom {
            command.env(variable, &self.home);
        }
    }
}

/// Native provider and authentication kind, without an account identifier.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct NativeRouting {
    pub provider: Option<String>,
    pub auth_kind: Option<String>,
}

impl NativeRouting {
    fn is_unknown(&self) -> bool {
        self.provider.is_none() && self.auth_kind.is_none()
    }

    pub fn verify(&self, current: &Self) -> Result<()> {
        for (label, saved, active) in [
            ("provider", &self.provider, &current.provider),
            ("authentication kind", &self.auth_kind, &current.auth_kind),
        ] {
            if let Some(saved) = saved {
                anyhow::ensure!(
                    active.as_ref() == Some(saved),
                    "the native {label} changed or is unreported; restore the original native environment before resuming"
                );
            }
        }
        Ok(())
    }
}

/// Session records name directories and environments, so their directory
/// is created readable by its owner only.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

pub fn dir() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_STATE_HOME").filter(|value| !value.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => {
            PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".local/state")
        }
    };
    Ok(base.join("aed/sessions"))
}

fn file_name(host: &str, session_id: &str) -> Result<String> {
    if !matches!(host, "claude" | "codex" | "pi")
        || session_id.is_empty()
        || !session_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
    {
        bail!("invalid session ID {session_id:?}");
    }
    Ok(format!("{host}-{session_id}.json"))
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

pub fn save(record: &Record) -> Result<()> {
    let dir = dir()?;
    create_private_dir(&dir).with_context(|| format!("create {}", dir.display()))?;
    let path = dir.join(file_name(&record.host, &record.native_id)?);
    let partial = path.with_extension("json.partial");
    let mut open = fs::OpenOptions::new();
    open.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let mut file = open.open(&partial)?;
    serde_json::to_writer_pretty(&mut file, record)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(&partial, &path)?;
    Ok(())
}

fn parse_record(path: &Path, text: &str) -> Result<Record> {
    let record: Record = serde_json::from_str(text)?;
    anyhow::ensure!(
        file_name(&record.host, &record.native_id)?
            == path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(""),
        "saved session has a different identity from its file"
    );
    anyhow::ensure!(
        record.version == 1,
        "unsupported session record version {}",
        record.version
    );
    Deck::restore(record.tiers.clone(), record.tuning, record.deck)?;
    anyhow::ensure!(
        (0.0..=100.0).contains(&record.idle_drain_percent)
            && record
                .instrument_state
                .as_ref()
                .is_none_or(Instrument::valid),
        "invalid saved idle drain or instrument state"
    );
    Ok(record)
}

pub fn read(host: &str, native_id: &str) -> Result<Option<Record>> {
    let path = dir()?.join(file_name(host, native_id)?);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    parse_record(&path, &text)
        .map(Some)
        .with_context(|| format!("read {}", path.display()))
}

pub fn list() -> Result<Vec<Record>> {
    let dir = dir()?;
    let mut records = Vec::new();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(records),
        Err(error) => return Err(error).with_context(|| format!("read {}", dir.display())),
    };
    let mut ordered = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "json")
            && let Ok(text) = fs::read_to_string(&path)
            && let Ok(record) = parse_record(&path, &text)
        {
            let modified = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok();
            ordered.push((modified, record));
        }
    }
    ordered.sort_by(|(a_time, a), (b_time, b)| {
        (b.updated_unix, b_time, &b.native_id).cmp(&(a.updated_unix, a_time, &a.native_id))
    });
    records.extend(ordered.into_iter().map(|(_, record)| record));
    Ok(records)
}

/// Finds a record by ID, or the latest for this host and directory.
pub fn find(
    host: &str,
    session_id: Option<&str>,
    cwd: &Path,
    environment: &NativeEnvironment,
) -> Result<Record> {
    let found = match session_id {
        Some(id) => {
            let id = if let Some((selected_host, id)) = id.split_once(':') {
                anyhow::ensure!(
                    selected_host == host,
                    "session {id} belongs to {selected_host}; use aed run {selected_host}"
                );
                id
            } else {
                id
            };
            read(host, id)?
        }
        None => list()?.into_iter().find(|record| {
            record.host == host
                && record.cwd == cwd
                && record.environment.as_ref() == Some(environment)
        }),
    };
    match (found, session_id) {
        (Some(record), _) => {
            anyhow::ensure!(
                record
                    .environment
                    .as_ref()
                    .is_none_or(|saved| saved == environment),
                "session {} uses a different native home; restore its native environment ({})",
                record.native_id,
                record.environment.as_ref().unwrap().home.display()
            );
            Ok(record)
        }
        (None, Some(id)) => bail!("no managed {host} session {id}; see aed sessions"),
        (None, None) => bail!(
            "no managed {host} session for {} in this native environment; see aed sessions",
            cwd.display()
        ),
    }
}

/// Holds an exclusive session lock until the owning process closes it.
pub struct Lock {
    #[cfg(unix)]
    _file: fs::File,
    path: PathBuf,
}

impl Lock {
    pub fn acquire(host: &str, native_id: &str) -> Result<Self> {
        Self::acquire_in(&dir()?, host, native_id)
    }

    fn acquire_in(dir: &Path, host: &str, native_id: &str) -> Result<Self> {
        create_private_dir(dir)?;
        let path = dir.join(file_name(host, native_id)?).with_extension("lock");
        #[cfg(unix)]
        {
            use std::os::unix::{fs::OpenOptionsExt, io::AsRawFd};
            let mut file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(&path)?;
            // SAFETY: The descriptor is owned by file and remains open with the lock.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::WouldBlock {
                    bail!("this session is already open in another AED");
                }
                return Err(error).context("lock managed session");
            }
            file.set_len(0)?;
            write!(file, "{}", std::process::id())?;
            Ok(Self { _file: file, path })
        }
        #[cfg(not(unix))]
        {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .context("this session may already be open in another AED")?;
            write!(file, "{}", std::process::id())?;
            Ok(Self { path })
        }
    }
}

impl Lock {
    /// Releases the lock of a session that was never recorded, and removes
    /// its file. Without a record nothing can resume the session, so no
    /// other process can be waiting to lock this path.
    pub fn discard(self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(not(unix))]
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// The process holding a session open.
pub fn holder(host: &str, native_id: &str) -> Option<u32> {
    use std::io::Read;
    let path = dir()
        .ok()?
        .join(file_name(host, native_id).ok()?)
        .with_extension("lock");
    let mut file = fs::File::open(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        // SAFETY: A shared lock succeeds only when no writer holds this file.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0
            || std::io::Error::last_os_error().kind() != std::io::ErrorKind::WouldBlock
        {
            return None;
        }
    }
    let mut pid = String::new();
    file.read_to_string(&mut pid).ok()?;
    pid.trim().parse().ok()
}

/// A random version-4 UUID for a new native session.
pub fn new_session_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    #[cfg(unix)]
    {
        use std::io::Read;
        fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    }
    #[cfg(not(unix))]
    {
        use std::hash::{BuildHasher, Hasher};
        for chunk in bytes.chunks_mut(8) {
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u128(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |time| time.as_nanos()),
            );
            chunk.copy_from_slice(&hasher.finish().to_le_bytes());
        }
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ids_are_uuids_and_file_names_are_checked() {
        let id = new_session_id().unwrap();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert!(file_name("claude", &id).is_ok());
        assert!(file_name("claude", "../escape").is_err());
    }

    #[test]
    #[cfg(unix)]
    fn a_session_opens_once_and_a_dead_holder_is_replaced() {
        let dir = std::env::temp_dir().join(format!("aed-lock-{}", new_session_id().unwrap()));
        let held = Lock::acquire_in(&dir, "claude", "one").unwrap();
        let error = Lock::acquire_in(&dir, "claude", "one").err().unwrap();
        assert!(error.to_string().contains("already open"), "{error}");
        drop(held);
        // A lock naming a process that no longer runs is stale.
        fs::write(dir.join("claude-one.lock"), "4194304").unwrap();
        let again = Lock::acquire_in(&dir, "claude", "one").unwrap();
        drop(again);
        assert!(dir.join("claude-one.lock").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
