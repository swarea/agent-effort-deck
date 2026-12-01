//! Managed session records, so a resumed session keeps its governing state.
//!
//! The host keeps the conversation. AED keeps what it governs: the native
//! session ID, working directory, tiers, policy and the deck's position.

use crate::engine::{Saved, Tier, Tuning};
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
    /// The host's own session (Claude Code) or thread (Codex) ID.
    #[serde(alias = "session_id")]
    pub native_id: String,
    /// The host version last reported for this session.
    #[serde(default)]
    pub host_version: Option<String>,
    pub cwd: PathBuf,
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
    if session_id.is_empty()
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
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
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

pub fn list() -> Result<Vec<Record>> {
    let dir = dir()?;
    let mut records = Vec::new();
    let Ok(entries) = fs::read_dir(&dir) else {
        return Ok(records);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "json")
            && let Ok(text) = fs::read_to_string(&path)
            && let Ok(record) = serde_json::from_str::<Record>(&text)
        {
            records.push(record);
        }
    }
    records.sort_by_key(|record| std::cmp::Reverse(record.updated_unix));
    Ok(records)
}

/// Finds a record by ID, or the latest for this host and directory.
pub fn find(host: &str, session_id: Option<&str>, cwd: &Path) -> Result<Record> {
    let records = list()?;
    let found = match session_id {
        Some(id) => records
            .into_iter()
            .find(|record| record.host == host && record.native_id == id),
        None => records
            .into_iter()
            .find(|record| record.host == host && record.cwd == cwd),
    };
    match (found, session_id) {
        (Some(record), _) => Ok(record),
        (None, Some(id)) => bail!("no managed {host} session {id}; see aed sessions"),
        (None, None) => bail!(
            "no managed {host} session for {}; see aed sessions",
            cwd.display()
        ),
    }
}

/// Marks a session as open in this process, so a second AED cannot drive
/// the same native session. A lock left by a process that no longer runs is
/// replaced.
pub struct Lock {
    path: PathBuf,
}

impl Lock {
    pub fn acquire(host: &str, native_id: &str) -> Result<Self> {
        Self::acquire_in(&dir()?, host, native_id)
    }

    fn acquire_in(dir: &Path, host: &str, native_id: &str) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let path = dir.join(file_name(host, native_id)?.replace(".json", ".lock"));
        for _ in 0..2 {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut file) => {
                    write!(file, "{}", std::process::id())?;
                    return Ok(Self { path });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let holder = fs::read_to_string(&path)
                        .ok()
                        .and_then(|text| text.trim().parse::<u32>().ok());
                    if let Some(pid) = holder.filter(|pid| running(*pid)) {
                        bail!("this session is already open in another AED (process {pid})");
                    }
                    let _ = fs::remove_file(&path);
                }
                Err(error) => return Err(error.into()),
            }
        }
        bail!("could not lock {}", path.display())
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// The process holding a session open, if one is running.
pub fn holder(host: &str, native_id: &str) -> Option<u32> {
    let path = dir()
        .ok()?
        .join(file_name(host, native_id).ok()?.replace(".json", ".lock"));
    let pid = fs::read_to_string(path).ok()?.trim().parse().ok()?;
    running(pid).then_some(pid)
}

fn running(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: Signal 0 only checks that the process exists.
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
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
        assert!(!dir.join("claude-one.lock").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
