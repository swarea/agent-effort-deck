//! Operating a session's instrument from another pane.
//!
//! The pane that runs a session keeps its only deck, instrument and host
//! connection. From launch it listens on a socket beside the session's
//! lock, named for the native session it runs, whether or not that session
//! can be resumed yet. A connection first receives a short description of
//! the session, which is all a discovering controller needs. A controller
//! that asks to pair must enter a code shown only in the owning pane. It
//! then sends its size and instrument input, and draws the instrument the
//! owner renders for it. Remote input reaches the instrument and nothing
//! else: prompts, approvals, interruption and quitting stay with the owner.

#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use crate::{
    config::{Appearance, GaugeFill, GaugeStyle, MechanismStyle, Motion},
    input::{Action, Keymap},
    store,
    tui::{Line, Screen, Signals},
};
use anyhow::{Context, Result, bail, ensure};
use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};
#[cfg(unix)]
use std::{
    fs,
    io::{self, BufRead, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
};

/// A controller sends small messages; the owner sends whole frames.
const CONTROLLER_LIMIT: usize = 64 * 1024;
const OWNER_LIMIT: usize = 4 * 1024 * 1024;
/// A connection that has read the description must ask to pair this soon.
const HELLO_TIME: Duration = Duration::from_secs(10);
const PAIRING_TIME: Duration = Duration::from_secs(90);
/// After a wrong code, connections are refused for a moment, so codes
/// cannot be tried quickly. Each further wrong code doubles the wait, up to
/// `RETRY_DELAY * 2^RETRY_DOUBLINGS`.
const RETRY_DELAY: Duration = Duration::from_secs(1);
const RETRY_DOUBLINGS: u32 = 6;
/// A code entered sooner than a person could read it in one pane and type
/// it in another was not read there.
const SHORTEST_ENTRY: Duration = Duration::from_millis(1500);
/// Connections accepted per pass of the owner's loop.
const ACCEPTS_PER_POLL: usize = 4;
const MISMATCH: &str = "That code does not match.";
const BUSY: &str = "Another pane is already connected to this session.";
const COOLING: &str = "Wait a moment before trying another code.";
const EXPIRED: &str = "The pairing code expired.";
const CLOSED: &str = "The session closed in AED.";

pub fn socket_path(host: &str, native_id: &str) -> Result<PathBuf> {
    ensure!(
        matches!(host, "claude" | "codex" | "pi")
            && !native_id.is_empty()
            && native_id
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-'),
        "invalid session {host}:{native_id}"
    );
    Ok(socket_dir()?.join(format!("{host}-{native_id}.control")))
}

/// Sockets live in the user's runtime directory, which is private, short
/// and cleared at logout, or beside the session records without one.
/// When neither leaves room for a socket path, a private directory under
/// the system's temporary directory takes them.
fn socket_dir() -> Result<PathBuf> {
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
    #[cfg(unix)]
    // SAFETY: getuid has no preconditions.
    let user = unsafe { libc::getuid() };
    #[cfg(not(unix))]
    let user = 0;
    Ok(std::env::temp_dir().join(format!("aed-{user}")))
}

/// A socket directory must belong to this user and admit no one else, so
/// another user cannot place or read a socket there.
#[cfg(unix)]
fn ensure_private(dir: &std::path::Path) -> Result<()> {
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

/// How the controller's own pane wants the instrument drawn. These change
/// presentation only.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Preferences {
    pub gauge: Option<GaugeStyle>,
    pub fill: Option<GaugeFill>,
    pub motion: Option<Motion>,
    #[serde(default)]
    pub mechanism: Option<MechanismStyle>,
    /// The controller's own bindings, so its hints name its keys.
    #[serde(default)]
    pub keys: BTreeMap<Action, Vec<String>>,
    /// The look the controller has just chosen, to name in its pane.
    #[serde(default)]
    pub look: Option<String>,
}

impl Preferences {
    fn of(appearance: &Appearance, keys: &BTreeMap<Action, Vec<String>>) -> Self {
        Self {
            gauge: Some(appearance.gauge),
            fill: Some(appearance.gauge_fill),
            motion: Some(appearance.motion),
            mechanism: Some(appearance.mechanism),
            keys: keys.clone(),
            look: None,
        }
    }
}

#[cfg(unix)]
/// Newline-delimited JSON over a non-blocking stream.
struct Wire {
    stream: UnixStream,
    inbox: Vec<u8>,
    outbox: Vec<u8>,
    limit: usize,
}

#[cfg(unix)]
impl Wire {
    fn new(stream: UnixStream, limit: usize) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            inbox: Vec::new(),
            outbox: Vec::new(),
            limit,
        })
    }

    /// Reads whatever is waiting. False once the other side has closed.
    fn fill(&mut self) -> io::Result<bool> {
        let mut buffer = [0; 16 * 1024];
        loop {
            match self.stream.read(&mut buffer) {
                Ok(0) => return Ok(false),
                Ok(size) => {
                    self.inbox.extend_from_slice(&buffer[..size]);
                    if self.inbox.len() > self.limit {
                        return Err(io::Error::other("control message too large"));
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(true),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }

    fn next(&mut self) -> Option<Value> {
        let end = self.inbox.iter().position(|byte| *byte == b'\n')?;
        let line: Vec<u8> = self.inbox.drain(..=end).collect();
        Some(serde_json::from_slice(&line).unwrap_or(Value::Null))
    }

    fn send(&mut self, message: &Value) {
        if serde_json::to_writer(&mut self.outbox, message).is_ok() {
            self.outbox.push(b'\n');
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        while !self.outbox.is_empty() {
            match self.stream.write(&self.outbox) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(size) => {
                    self.outbox.drain(..size);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
fn pairing_code() -> Result<String> {
    let mut bytes = [0u8; 4];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("{:06}", u32::from_le_bytes(bytes) % 1_000_000))
}

#[derive(PartialEq, Eq)]
enum Stage {
    /// The description was sent; the connection may be a discovery probe.
    Hello,
    Pairing(String),
    Paired,
}

#[cfg(unix)]
struct Peer {
    wire: Wire,
    stage: Stage,
    since: Instant,
    size: (u16, u16),
    exact_keys: bool,
    preferences: Option<Preferences>,
    /// A controller timestamp and the owner's instant it corresponds to.
    clock: Option<(u64, Instant)>,
    last_at: Option<Instant>,
    /// The last frame sent and the control layout it was drawn with.
    sent: Option<(Vec<Line>, u64)>,
    /// The layout of controls the owner now hit-tests this pane's clicks
    /// against; the controller names the one it was looking at.
    layout: u64,
}

#[cfg(unix)]
impl Peer {
    /// Places a controller timestamp on the owner's clock. Gaps between
    /// inputs keep their controller timing even when they arrive together.
    fn stamp(&mut self, sent_ms: Option<u64>, now: Instant) -> Instant {
        let at = match (sent_ms, self.clock) {
            (Some(sent), Some((origin, at)))
                if sent >= origin
                    && at + Duration::from_millis(sent - origin) <= now
                    && now.duration_since(at + Duration::from_millis(sent - origin))
                        < Duration::from_secs(1) =>
            {
                at + Duration::from_millis(sent - origin)
            }
            (Some(sent), _) => {
                self.clock = Some((sent, now));
                now
            }
            (None, _) => now,
        };
        let at = self.last_at.map_or(at, |last| at.max(last));
        self.last_at = Some(at);
        at
    }
}

pub enum Status<'a> {
    Idle,
    Pairing(&'a str),
    Paired,
}

#[cfg(unix)]
/// The owning pane's end of the control socket.
pub struct Server {
    listener: UnixListener,
    path: PathBuf,
    /// What a connection learns before pairing: host, native session, its
    /// directory and native environment, and whether it is recorded yet.
    description: Value,
    peer: Option<Peer>,
    refuse_until: Option<Instant>,
    /// Wrong codes since the last successful pairing.
    failures: u32,
}

#[cfg(unix)]
impl Server {
    /// The caller holds the session lock, so a socket already at the path
    /// was left by an owner that has closed.
    pub fn bind(host: &str, native_id: &str, mut description: Value) -> Result<Self> {
        let path = socket_path(host, native_id)?;
        ensure!(
            path.as_os_str().len() <= SOCKET_PATH_LIMIT,
            "{} is too long for a Unix socket; set XDG_RUNTIME_DIR to a shorter directory",
            path.display()
        );
        {
            use std::os::unix::fs::DirBuilderExt;
            let dir = path.parent().context("socket directory")?;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .with_context(|| format!("create {}", dir.display()))?;
            ensure_private(dir)?;
        }
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("remove a stale control socket"),
        }
        let listener =
            UnixListener::bind(&path).with_context(|| format!("listen at {}", path.display()))?;
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        }
        listener.set_nonblocking(true)?;
        description["host"] = json!(host);
        description["native_id"] = json!(native_id);
        Ok(Self {
            listener,
            path,
            description,
            peer: None,
            refuse_until: None,
            failures: 0,
        })
    }

    /// Whether the native session has started a turn and been recorded.
    pub fn set_recorded(&mut self, recorded: bool) {
        self.description["recorded"] = json!(recorded);
    }

    pub fn status(&self) -> Status<'_> {
        match self.peer.as_ref().map(|peer| &peer.stage) {
            None | Some(Stage::Hello) => Status::Idle,
            Some(Stage::Pairing(code)) => Status::Pairing(code),
            Some(Stage::Paired) => Status::Paired,
        }
    }

    /// The paired controller's terminal size and whether it reports key
    /// press, repeat and release separately.
    pub fn viewport(&self) -> Option<((u16, u16), bool)> {
        self.peer
            .as_ref()
            .filter(|peer| peer.stage == Stage::Paired && peer.size.0 > 0 && peer.size.1 > 0)
            .map(|peer| (peer.size, peer.exact_keys))
    }

    /// Presentation the controller asked for since the last call.
    pub fn take_preferences(&mut self) -> Option<Preferences> {
        self.peer.as_mut()?.preferences.take()
    }

    fn admit(&mut self, stream: UnixStream, now: Instant, events: &mut Vec<(Remote, Instant)>) {
        let Ok(mut wire) = Wire::new(stream, CONTROLLER_LIMIT) else {
            return;
        };
        // Settle the current connection first: one that has just left, such
        // as a finished discovery probe, must not turn this one away, and
        // what it sent before leaving still counts.
        self.read_peer(now, events);
        // A connection that has only read the description gives way.
        if let Some(peer) = self.peer.take_if(|peer| peer.stage == Stage::Hello) {
            let mut wire = peer.wire;
            wire.send(&json!({ "closed": BUSY }));
            let _ = wire.flush();
        }
        let busy = self.peer.is_some();
        let mut hello = self.description.clone();
        hello["busy"] = json!(busy);
        wire.send(&json!({ "hello": hello }));
        let refusal = if self.refuse_until.is_some_and(|until| now < until) {
            Some(COOLING)
        } else if self.peer.is_some() {
            Some(BUSY)
        } else {
            None
        };
        if let Some(reason) = refusal {
            wire.send(&json!({ "closed": reason }));
            let _ = wire.flush();
            return;
        }
        let _ = wire.flush();
        self.peer = Some(Peer {
            wire,
            stage: Stage::Hello,
            since: now,
            size: (0, 0),
            exact_keys: false,
            preferences: None,
            clock: None,
            last_at: None,
            sent: None,
            layout: 0,
        });
    }

    /// Reads the current controller, then accepts a few waiting
    /// connections. Returns the paired controller's instrument input,
    /// stamped on the owner's clock.
    pub fn poll(&mut self, now: Instant) -> Vec<(Remote, Instant)> {
        let mut events = Vec::new();
        // Settle the current controller first: one that has just left must
        // not turn away the pane that replaces it.
        self.read_peer(now, &mut events);
        for _ in 0..ACCEPTS_PER_POLL {
            let Ok((stream, _)) = self.listener.accept() else {
                break;
            };
            self.admit(stream, now, &mut events);
        }
        events
    }

    fn read_peer(&mut self, now: Instant, events: &mut Vec<(Remote, Instant)>) {
        let Some(peer) = &mut self.peer else {
            return;
        };
        // Messages that arrived with the end of the stream still count.
        let open = peer.wire.fill().unwrap_or(false);
        let mut closing = false;
        while !closing && let Some(message) = peer.wire.next() {
            if message["detach"] == true {
                closing = true;
                continue;
            }
            match &peer.stage {
                Stage::Hello => {
                    if message["pair"] == "request"
                        && let Ok(code) = pairing_code()
                    {
                        peer.stage = Stage::Pairing(code);
                        peer.since = now;
                        // The controller times its wait from this moment.
                        peer.wire.send(&json!({"pair": "shown"}));
                    } else {
                        closing = true;
                    }
                    continue;
                }
                Stage::Pairing(code) => {
                    let read = now.saturating_duration_since(peer.since) >= SHORTEST_ENTRY;
                    if read && message["pair"].as_str() == Some(code.as_str()) {
                        peer.stage = Stage::Paired;
                        peer.wire.send(&json!({"paired": true}));
                        self.failures = 0;
                    } else {
                        peer.wire.send(&json!({ "closed": MISMATCH }));
                        let doublings = self.failures.min(RETRY_DOUBLINGS);
                        self.refuse_until = Some(now + RETRY_DELAY * 2u32.pow(doublings));
                        self.failures = self.failures.saturating_add(1);
                        closing = true;
                    }
                    continue;
                }
                Stage::Paired => {}
            }
            if let Some([columns, rows]) = message["size"].as_array().map(Vec::as_slice)
                && message.get("mouse").is_none()
            {
                let dimension = |value: &Value| value.as_u64().map_or(0, |n| n.min(1000) as u16);
                peer.size = (dimension(columns), dimension(rows));
                peer.exact_keys = message["exact_keys"] == true;
                continue;
            }
            if let Some(view) = message.get("view") {
                peer.preferences = serde_json::from_value(view.clone()).ok();
                continue;
            }
            // A click placed on a layout of another size, or on controls
            // that have moved since the frame it was aimed at, would land on
            // whatever is now at that cell.
            // A release only ends a drag, so it always passes.
            if message.get("mouse").is_some_and(|kind| kind != "up")
                && (message["size"] != json!([peer.size.0, peer.size.1])
                    || message["layout"].as_u64() != Some(peer.layout))
            {
                continue;
            }
            let at = peer.stamp(message["t"].as_u64(), now);
            if let Some(input) = remote_input(&message) {
                events.push((input, at));
            }
        }
        let expired = match peer.stage {
            Stage::Hello => now.duration_since(peer.since) > HELLO_TIME,
            Stage::Pairing(_) => now.duration_since(peer.since) > PAIRING_TIME,
            Stage::Paired => false,
        };
        if expired {
            peer.wire.send(&json!({ "closed": EXPIRED }));
        }
        if peer.wire.flush().is_err() || !open || closing || expired {
            if peer.stage == Stage::Paired {
                // A drag or held key in the controller ends with it.
                events.push((Remote::FocusLost, now));
            }
            let _ = peer.wire.flush();
            self.peer = None;
        }
    }

    /// Sends the controller its view when it has changed and the previous
    /// one has been written. A slow reader skips frames, never input.
    pub fn send_frame(&mut self, lines: Vec<Line>, layout: u64) {
        let Some(peer) = self
            .peer
            .as_mut()
            .filter(|peer| peer.stage == Stage::Paired)
        else {
            return;
        };
        peer.layout = layout;
        if !peer.wire.outbox.is_empty() {
            let _ = peer.wire.flush();
            return;
        }
        // Controls that move under unchanged text still need a new frame,
        // or the controller would keep naming a layout the owner has left.
        if peer
            .sent
            .as_ref()
            .is_some_and(|(sent, sent_layout)| *sent == lines && *sent_layout == layout)
        {
            return;
        }
        peer.wire
            .send(&json!({ "frame": &lines, "layout": layout }));
        let _ = peer.wire.flush();
        peer.sent = Some((lines, layout));
    }
}

#[cfg(unix)]
impl Drop for Server {
    fn drop(&mut self) {
        if let Some(peer) = &mut self.peer {
            peer.wire.send(&json!({ "closed": CLOSED }));
            let _ = peer.wire.flush();
        }
        let _ = fs::remove_file(&self.path);
    }
}

/// Input from a paired controller, already reduced to what the owner may
/// act on.
pub enum Remote {
    Action(Action, KeyEventKind),
    Mouse(MouseEvent),
    FocusLost,
}

/// The controller input the owner accepts: instrument actions, pointer
/// input on the instrument, and focus loss.
fn remote_input(message: &Value) -> Option<Remote> {
    if message["focus_lost"] == true {
        return Some(Remote::FocusLost);
    }
    if let Some(action) = message.get("action") {
        let action: Action = serde_json::from_value(action.clone()).ok()?;
        if !action.instrument() {
            return None;
        }
        let kind = match message["kind"].as_str() {
            Some("repeat") => KeyEventKind::Repeat,
            Some("release") => KeyEventKind::Release,
            _ => KeyEventKind::Press,
        };
        return Some(Remote::Action(action, kind));
    }
    let kind = match message["mouse"].as_str()? {
        "down" => MouseEventKind::Down(MouseButton::Left),
        "drag" => MouseEventKind::Drag(MouseButton::Left),
        "up" => MouseEventKind::Up(MouseButton::Left),
        _ => return None,
    };
    let at = |key: &str| message[key].as_u64().map(|n| n.min(1000) as u16);
    Some(Remote::Mouse(MouseEvent {
        kind,
        column: at("column")?,
        row: at("row")?,
        modifiers: KeyModifiers::NONE,
    }))
}

/// The controller's encoding of a terminal event, if the owner would use
/// it. Mouse input carries the size of the layout it was aimed at.
fn encode(
    input: &Event,
    sent_ms: u64,
    (size, layout): ((u16, u16), u64),
    keys: &Keymap,
) -> Option<Value> {
    match input {
        Event::FocusLost => Some(json!({"focus_lost": true, "t": sent_ms})),
        Event::Key(key) => {
            let action = keys
                .action(key, false)
                .filter(|action| action.instrument())?;
            let kind = match key.kind {
                KeyEventKind::Press => "press",
                KeyEventKind::Repeat => "repeat",
                KeyEventKind::Release => "release",
            };
            Some(json!({"action": action, "kind": kind, "t": sent_ms}))
        }
        Event::Mouse(mouse) => {
            let kind = match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => "down",
                MouseEventKind::Drag(MouseButton::Left) => "drag",
                MouseEventKind::Up(_) => "up",
                _ => return None,
            };
            Some(json!({
                "mouse": kind, "column": mouse.column, "row": mouse.row, "t": sent_ms,
                "size": [size.0, size.1], "layout": layout,
            }))
        }
        _ => None,
    }
}

/// An open AED session as its control socket describes it.
#[cfg(unix)]
struct Instance {
    host: String,
    native_id: String,
    hello: Value,
}

#[cfg(unix)]
impl Instance {
    fn label(&self) -> String {
        let cwd = self.hello["cwd"].as_str().unwrap_or("?");
        let new = if self.hello["recorded"] == true {
            ""
        } else {
            ", not started"
        };
        format!("{}:{} ({cwd}{new})", self.host, self.native_id).replace(char::is_control, " ")
    }

    /// Started in this directory with the default native environment.
    fn here(&self) -> bool {
        let host = crate::Host::parse(&self.host).unwrap_or(crate::Host::Codex);
        let cwd = std::env::current_dir().ok();
        let environment = host.environment(None).ok();
        cwd.is_some_and(|cwd| self.hello["cwd"] == json!(cwd))
            && environment.is_some_and(|environment| {
                self.hello["environment"] == serde_json::to_value(environment).unwrap_or_default()
            })
    }
}

/// Reads the description an open session's socket sends on connection.
#[cfg(unix)]
fn probe(path: &std::path::Path) -> Option<Value> {
    let stream = UnixStream::connect(path).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
    let mut line = String::new();
    io::BufReader::new(stream.take(CONTROLLER_LIMIT as u64))
        .read_line(&mut line)
        .ok()?;
    let message: Value = serde_json::from_str(&line).ok()?;
    message.get("hello").cloned()
}

/// Every AED instance open now, as its control socket describes it.
#[cfg(unix)]
fn open_instances() -> Result<Vec<Instance>> {
    let dir = socket_dir()?;
    let entries: Vec<fs::DirEntry> = match fs::read_dir(&dir) {
        Ok(entries) => entries.flatten().collect(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).context("read AED sessions"),
    };
    // Only this user's own directory is trusted to describe sessions.
    ensure_private(&dir)?;
    let mut open = Vec::new();
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((host, id)) = name
            .strip_suffix(".control")
            .and_then(|stem| stem.split_once('-'))
        else {
            continue;
        };
        if socket_path(host, id).is_err() || store::holder(host, id).is_none() {
            continue;
        }
        if let Some(hello) = probe(&entry.path()) {
            open.push(Instance {
                host: host.into(),
                native_id: id.into(),
                hello,
            });
        }
    }
    Ok(open)
}

/// Open instances whose native session has not started a turn, and so has
/// no record yet, as `HOST:ID (directory)` lines.
#[cfg(unix)]
pub fn unstarted() -> Vec<String> {
    open_instances()
        .unwrap_or_default()
        .into_iter()
        .filter(|instance| instance.hello["recorded"] != true)
        .map(|instance| instance.label())
        .collect()
}

#[cfg(not(unix))]
pub fn unstarted() -> Vec<String> {
    Vec::new()
}

/// Finds the session to operate. A session is open from launch, before its
/// native conversation has anything to resume, so the open sessions are
/// found through their sockets rather than their records.
#[cfg(unix)]
fn discover(selector: Option<&str>) -> Result<(String, String)> {
    if let Some((host, id)) = selector.and_then(|selector| selector.split_once(':')) {
        socket_path(host, id)?;
        ensure!(
            store::holder(host, id).is_some(),
            "{host}:{id} is not open in AED; open it with `aed run {host} --resume {id}`"
        );
        return Ok((host.into(), id.into()));
    }
    let open = open_instances()?;
    let chosen: Vec<&Instance> = match selector {
        Some(id) => open.iter().filter(|open| open.native_id == id).collect(),
        None => open.iter().filter(|open| open.here()).collect(),
    };
    let list = || {
        open.iter()
            .map(Instance::label)
            .collect::<Vec<_>>()
            .join("; ")
    };
    match chosen.as_slice() {
        [instance] => Ok((instance.host.clone(), instance.native_id.clone())),
        [] if open.is_empty() => {
            bail!(
                "no AED session is open; start one with `aed run claude`, `aed run codex` or `aed run pi`"
            )
        }
        [] => bail!(
            "no AED session is open in this directory and native environment; choose HOST:ID from: {}",
            list()
        ),
        _ => bail!(
            "more than one AED session is open here; choose HOST:ID from: {}",
            list()
        ),
    }
}

#[derive(PartialEq, Eq)]
enum Link {
    /// No connection; the session may be reopening.
    Waiting,
    Hello,
    Pairing,
    Paired,
}

#[cfg(unix)]
/// `aed control`: operate a session's instrument from this terminal.
pub fn run(
    selector: Option<&str>,
    appearance: &Appearance,
    looks: &[(String, Appearance)],
    mouse: bool,
    bindings: &BTreeMap<Action, Vec<String>>,
) -> Result<i32> {
    let keys = Keymap::new(bindings)?;
    let (host, native_id) = discover(selector)?;
    let path = socket_path(&host, &native_id)?;
    let mut preferences = Preferences::of(appearance, bindings);
    // The appearance as launched, then each look, for the next-look key.
    let looks: Vec<(String, Appearance)> =
        std::iter::once(("as launched".to_owned(), appearance.clone()))
            .chain(looks.iter().cloned())
            .collect();
    let mut look = 0;
    let short: String = native_id.chars().take(8).collect();
    let signals = Signals::new()?;
    let mut screen = Screen::open(mouse, appearance)?;
    let start = Instant::now();
    let result = (|| -> Result<i32> {
        let mut wire: Option<Wire> = None;
        let mut link = Link::Waiting;
        let mut retry_at = Instant::now();
        let mut entered = String::new();
        let mut notice = String::new();
        let mut sent_size = None;
        let mut ever_paired = false;
        // A code typed quickly waits until the owner will accept it.
        // When the owner showed the code; a code typed sooner waits.
        let mut shown_at: Option<Instant> = None;
        let mut rejoin = crate::input::Rejoin::new();
        let mut layout = 0;
        let mut typed: Option<String> = None;
        loop {
            if let Some(code) = signals.exit_code() {
                return Ok(code);
            }
            let now = Instant::now();
            if wire.is_none() && now >= retry_at {
                match UnixStream::connect(&path).and_then(|stream| Wire::new(stream, OWNER_LIMIT)) {
                    Ok(connected) => {
                        wire = Some(connected);
                        link = Link::Hello;
                        entered.clear();
                        sent_size = None;
                    }
                    Err(_) => retry_at = now + Duration::from_millis(500),
                }
            }
            let size = screen.terminal_size()?;
            if let Some(connection) = &mut wire {
                // The owner's last message can arrive with the end of the stream.
                let open = connection.fill().unwrap_or(false);
                let mut closed = None;
                while let Some(message) = connection.next() {
                    if let Some(hello) = message.get("hello") {
                        if hello["busy"] != true {
                            connection.send(&json!({"pair": "request"}));
                            link = Link::Pairing;
                            shown_at = None;
                            typed = None;
                        }
                    } else if message["pair"] == "shown" {
                        shown_at = Some(Instant::now());
                    } else if let Some(reason) = message["closed"].as_str() {
                        closed = Some(reason.replace(char::is_control, " "));
                    } else if message["paired"] == true {
                        link = Link::Paired;
                        ever_paired = true;
                        notice.clear();
                        connection.send(&json!({ "view": preferences }));
                    } else if let Ok(lines) =
                        serde_json::from_value::<Vec<Line>>(message["frame"].clone())
                    {
                        layout = message["layout"].as_u64().unwrap_or(0);
                        // Only text reaches the terminal, whoever wrote the frame.
                        let lines = lines.into_iter().map(Line::sanitized).collect();
                        screen.draw(size, lines)?;
                    }
                }
                if link == Link::Pairing
                    && shown_at.is_some_and(|shown| {
                        shown.elapsed() >= SHORTEST_ENTRY + Duration::from_millis(100)
                    })
                    && let Some(code) = typed.take()
                {
                    connection.send(&json!({ "pair": code }));
                }
                if link == Link::Paired && sent_size != Some(size) {
                    connection.send(&json!({
                        "size": [size.0, size.1], "exact_keys": screen.exact_keys(),
                    }));
                    sent_size = Some(size);
                }
                let flushed = connection.flush().is_ok();
                if closed.is_some() || !open || !flushed {
                    let reason = closed.unwrap_or_else(|| CLOSED.into());
                    match reason.as_str() {
                        BUSY => bail!("{reason}"),
                        MISMATCH => {
                            notice = "That code does not match. A new code is shown.".into();
                            retry_at = now + RETRY_DELAY + Duration::from_millis(100);
                        }
                        COOLING => retry_at = now + RETRY_DELAY,
                        EXPIRED => {
                            notice = "The code expired. A new code is shown.".into();
                            retry_at = now;
                        }
                        _ => {
                            notice = format!("{reason} Waiting for it to reopen.");
                            retry_at = now + Duration::from_millis(500);
                        }
                    }
                    wire = None;
                    link = Link::Waiting;
                }
            }
            if link != Link::Paired {
                let mut lines = Vec::new();
                match link {
                    Link::Pairing => {
                        lines.push(Line::plain("Enter the code shown in the AED pane."));
                        lines.push(Line::bright(format!("  {entered:_<6}")));
                    }
                    Link::Hello => lines.push(Line::quiet(format!("Connecting to {host} {short}"))),
                    _ if ever_paired || !notice.is_empty() => {
                        lines.push(Line::quiet(format!("{host} {short}")))
                    }
                    _ => lines.push(Line::quiet(format!("Waiting for {host} {short}"))),
                }
                if !notice.is_empty() {
                    lines.push(Line::plain(""));
                    let width = usize::from(size.0.saturating_sub(1)).max(10);
                    lines.extend(
                        crate::tui::wrap(&notice, width)
                            .into_iter()
                            .map(Line::warning),
                    );
                }
                lines.push(Line::plain(""));
                lines.push(Line::quiet(format!(
                    "{} Leave",
                    keys.label(Action::Interrupt)
                        .or_else(|| keys.label(Action::Quit))
                        .unwrap_or_else(|| "Ctrl+C".into())
                )));
                screen.draw(size, lines)?;
            }
            let mut inputs = Vec::new();
            if event::poll(Duration::from_millis(20))? {
                inputs.extend(rejoin.push(event::read()?, Instant::now()));
                while event::poll(Duration::ZERO)? {
                    inputs.extend(rejoin.push(event::read()?, Instant::now()));
                }
            }
            inputs.extend(rejoin.flush(Instant::now()));
            for (input, _) in inputs {
                // The pane's own quit and interrupt keys leave it, as does
                // Ctrl+C; nothing it sends can end the session itself.
                let leave = match &input {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        (key.code == KeyCode::Char('c')
                            && key.modifiers.contains(KeyModifiers::CONTROL))
                            || matches!(
                                keys.action(key, false),
                                Some(Action::Quit | Action::Interrupt)
                            )
                    }
                    _ => false,
                };
                // Another look changes this pane's own palette and how the
                // owner draws for it; the session is untouched.
                if let Event::Key(key) = &input
                    && key.kind == KeyEventKind::Press
                    && keys.action(key, false) == Some(Action::NextLook)
                {
                    look = (look + 1) % looks.len();
                    let (name, chosen) = &looks[look];
                    screen.set_appearance(chosen);
                    preferences = Preferences {
                        look: Some(name.clone()),
                        ..Preferences::of(chosen, bindings)
                    };
                    if let Some(connection) = wire.as_mut().filter(|_| link == Link::Paired) {
                        connection.send(&json!({ "view": preferences }));
                    }
                    continue;
                }
                if leave {
                    if let Some(connection) = &mut wire {
                        connection.send(&json!({"detach": true}));
                        let _ = connection.flush();
                    }
                    return Ok(0);
                }
                let Some(connection) = &mut wire else {
                    continue;
                };
                match link {
                    Link::Pairing => {
                        if let Event::Key(KeyEvent {
                            code,
                            kind: KeyEventKind::Press,
                            ..
                        }) = input
                        {
                            match code {
                                KeyCode::Char(digit)
                                    if digit.is_ascii_digit() && entered.len() < 6 =>
                                {
                                    entered.push(digit)
                                }
                                KeyCode::Backspace => {
                                    entered.pop();
                                }
                                _ => {}
                            }
                            if entered.len() == 6 && typed.is_none() {
                                typed = Some(entered.clone());
                                notice.clear();
                            }
                        }
                    }
                    Link::Paired => {
                        if let Some(message) = encode(
                            &input,
                            start.elapsed().as_millis() as u64,
                            (size, layout),
                            &keys,
                        ) {
                            connection.send(&message);
                        }
                    }
                    _ => {}
                }
            }
        }
    })();
    drop(screen);
    result
}

/// Another pane can operate the instrument through a Unix socket only.
#[cfg(not(unix))]
pub struct Server(std::convert::Infallible);

#[cfg(not(unix))]
impl Server {
    pub fn bind(_host: &str, _native_id: &str, _description: Value) -> Result<Self> {
        bail!("operating from another pane needs a Unix platform")
    }

    pub fn set_recorded(&mut self, _recorded: bool) {
        match self.0 {}
    }

    pub fn status(&self) -> Status<'_> {
        match self.0 {}
    }

    pub fn viewport(&self) -> Option<((u16, u16), bool)> {
        match self.0 {}
    }

    pub fn take_preferences(&mut self) -> Option<Preferences> {
        match self.0 {}
    }

    pub fn poll(&mut self, _now: Instant) -> Vec<(Remote, Instant)> {
        match self.0 {}
    }

    pub fn send_frame(&mut self, _lines: Vec<Line>, _layout: u64) {
        match self.0 {}
    }
}

#[cfg(not(unix))]
pub fn run(
    _selector: Option<&str>,
    _appearance: &Appearance,
    _looks: &[(String, Appearance)],
    _mouse: bool,
    _bindings: &BTreeMap<Action, Vec<String>>,
) -> Result<i32> {
    bail!("operating from another pane needs a Unix platform")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn peer(stream: UnixStream) -> Peer {
        Peer {
            wire: Wire::new(stream, CONTROLLER_LIMIT).unwrap(),
            stage: Stage::Paired,
            since: Instant::now(),
            size: (40, 16),
            exact_keys: false,
            preferences: None,
            clock: None,
            last_at: None,
            sent: None,
            layout: 0,
        }
    }

    #[test]
    fn controller_input_keeps_its_spacing_and_never_runs_ahead() {
        let (left, _right) = UnixStream::pair().unwrap();
        let mut peer = peer(left);
        let now = Instant::now() + Duration::from_secs(5);
        let first = peer.stamp(Some(1_000), now - Duration::from_millis(400));
        // Two taps 120 ms apart that arrive in the same read stay 120 ms apart.
        let second = peer.stamp(Some(1_120), now);
        assert_eq!(second - first, Duration::from_millis(120));
        // A controller clock that runs ahead is re-anchored to arrival.
        assert_eq!(peer.stamp(Some(9_000), now), now);
        // Input is never placed before input that preceded it.
        assert_eq!(peer.stamp(Some(500), now - Duration::from_secs(1)), now);
    }

    #[test]
    fn only_instrument_input_crosses_the_socket() {
        // Session actions never cross, whatever the controller binds them to.
        for action in [
            "quit",
            "interrupt",
            "compose",
            "approve",
            "decline",
            "conversation",
            "details",
            "focus",
            "scroll-up",
            "refresh",
            "no-such-action",
        ] {
            assert!(
                remote_input(&json!({"action": action})).is_none(),
                "{action}"
            );
        }
        assert!(remote_input(&json!({"key": "space"})).is_none());
        assert!(remote_input(&json!({"mouse": "right", "column": 1, "row": 1})).is_none());
        assert!(matches!(
            remote_input(&json!({"action": "operate", "kind": "repeat"})),
            Some(Remote::Action(Action::Operate, KeyEventKind::Repeat))
        ));
        // The controller sends its own keys as instrument actions only.
        let keys = Keymap::default();
        let quit = Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(encode(&quit, 0, ((40, 16), 0), &keys).is_none());
        let space = Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert_eq!(
            encode(&space, 0, ((40, 16), 0), &keys).unwrap()["action"],
            "operate"
        );
    }

    fn server(name: &str) -> (Server, PathBuf) {
        let dir = std::env::temp_dir().join(format!("aed-control-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.control");
        let _ = fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = Server {
            listener,
            path: path.clone(),
            description: json!({}),
            peer: None,
            refuse_until: None,
            failures: 0,
        };
        (server, dir)
    }

    #[test]
    fn a_code_sent_before_it_could_be_read_is_refused_and_refusals_grow() {
        let (mut server, dir) = server("guess");
        let start = Instant::now();
        let mut waits = Vec::new();
        for attempt in 0..3u64 {
            let now = start + Duration::from_secs(200 * attempt);
            let (owner_end, mut prober) = UnixStream::pair().unwrap();
            let mut peer = peer(owner_end);
            peer.stage = Stage::Hello;
            server.peer = Some(peer);
            writeln!(prober, "{}", json!({"pair": "request"})).unwrap();
            server.poll(now);
            let Some(Peer {
                stage: Stage::Pairing(code),
                ..
            }) = &server.peer
            else {
                panic!("pairing did not start");
            };
            // Even the right code, sent at once, was not read in the owning pane.
            writeln!(prober, "{}", json!({ "pair": code })).unwrap();
            server.poll(now);
            assert!(server.peer.is_none());
            waits.push(server.refuse_until.unwrap() - now);
        }
        assert_eq!(waits, [1, 2, 4].map(Duration::from_secs));
        drop(server);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn input_sent_just_before_leaving_still_counts() {
        let (mut server, dir) = server("leave");
        let (owner_end, mut controller) = UnixStream::pair().unwrap();
        server.peer = Some(peer(owner_end));
        writeln!(controller, "{}", json!({"action": "operate", "t": 1})).unwrap();
        writeln!(controller, "{}", json!({"detach": true})).unwrap();
        drop(controller);
        let events = server.poll(Instant::now());
        assert!(matches!(
            events.as_slice(),
            [
                (Remote::Action(Action::Operate, _), _),
                (Remote::FocusLost, _)
            ]
        ));
        assert!(server.peer.is_none());
        drop(server);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_click_aimed_at_another_layout_size_is_dropped() {
        let dir = std::env::temp_dir().join(format!("aed-control-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.control");
        let _ = fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut server = Server {
            listener,
            path: path.clone(),
            description: json!({}),
            peer: None,
            refuse_until: None,
            failures: 0,
        };
        let (owner_end, mut controller) = UnixStream::pair().unwrap();
        server.peer = Some(peer(owner_end));
        let click = |size: [u16; 2], layout: u64| {
            json!({"mouse": "down", "column": 3, "row": 4, "t": 1, "size": size, "layout": layout})
                .to_string()
        };
        // The owner's controls have moved to layout 7 at the same size.
        server.peer.as_mut().unwrap().layout = 7;
        writeln!(
            controller,
            "{}\n{}\n{}",
            click([80, 24], 7),
            click([40, 16], 3),
            click([40, 16], 7)
        )
        .unwrap();
        let events = server.poll(Instant::now());
        assert_eq!(events.len(), 1);
        drop(server);
        assert!(!path.exists());
        let _ = fs::remove_dir(&dir);
    }
}
