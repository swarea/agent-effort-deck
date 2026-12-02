//! Operating a session's instrument from another pane.
//!
//! The pane that runs a session keeps its only deck, instrument and host
//! connection. It listens on a socket beside the session record. A
//! controller pane sends its size and instrument input there, and draws the
//! instrument the owner renders for it. Pairing takes a code shown only in
//! the owning pane. Remote input reaches the instrument and nothing else:
//! prompts, approvals, interruption and quitting stay with the owner.

#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use crate::{
    config::Appearance,
    store,
    tui::{Line, Screen, Signals},
};
use anyhow::{Context, Result, bail, ensure};
use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use serde_json::{Value, json};
#[cfg(unix)]
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

/// A controller sends small messages; the owner sends whole frames.
const CONTROLLER_LIMIT: usize = 64 * 1024;
const OWNER_LIMIT: usize = 4 * 1024 * 1024;
const PAIRING_TIME: Duration = Duration::from_secs(90);
/// After a wrong code, connections are refused for a moment, so codes
/// cannot be tried quickly.
const RETRY_DELAY: Duration = Duration::from_secs(1);

pub fn socket_path(host: &str, native_id: &str) -> Result<PathBuf> {
    ensure!(
        matches!(host, "claude" | "codex")
            && !native_id.is_empty()
            && native_id
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-'),
        "invalid session {host}:{native_id}"
    );
    Ok(store::dir()?.join(format!("{host}-{native_id}.control")))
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

#[cfg(unix)]
struct Peer {
    wire: Wire,
    /// The code still to be entered; none once paired.
    code: Option<String>,
    opened: Instant,
    size: (u16, u16),
    exact_keys: bool,
    /// A controller timestamp and the owner's instant it corresponds to.
    clock: Option<(u64, Instant)>,
    last_at: Option<Instant>,
    sent: Option<Vec<Line>>,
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
    peer: Option<Peer>,
    refuse_until: Option<Instant>,
}

#[cfg(unix)]
impl Server {
    /// The caller holds the session lock, so a socket already at the path
    /// was left by an owner that has closed.
    pub fn bind(host: &str, native_id: &str) -> Result<Self> {
        let path = socket_path(host, native_id)?;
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
        Ok(Self {
            listener,
            path,
            peer: None,
            refuse_until: None,
        })
    }

    pub fn status(&self) -> Status<'_> {
        match &self.peer {
            None => Status::Idle,
            Some(Peer {
                code: Some(code), ..
            }) => Status::Pairing(code),
            Some(_) => Status::Paired,
        }
    }

    /// The paired controller's terminal size and whether it reports key
    /// press, repeat and release separately.
    pub fn viewport(&self) -> Option<((u16, u16), bool)> {
        self.peer
            .as_ref()
            .filter(|peer| peer.code.is_none() && peer.size.0 > 0 && peer.size.1 > 0)
            .map(|peer| (peer.size, peer.exact_keys))
    }

    fn admit(&mut self, stream: UnixStream, now: Instant) {
        let Ok(mut wire) = Wire::new(stream, CONTROLLER_LIMIT) else {
            return;
        };
        let refusal = if self.refuse_until.is_some_and(|until| now < until) {
            Some("Wait a moment before trying another code.")
        } else if self.peer.is_some() {
            Some("Another pane is already connected to this session.")
        } else {
            None
        };
        let code = match refusal {
            Some(reason) => Err(reason),
            None => pairing_code().map_err(|_| "Could not create a pairing code."),
        };
        match code {
            Ok(code) => {
                wire.send(&json!({"pair": "needed"}));
                let _ = wire.flush();
                self.peer = Some(Peer {
                    wire,
                    code: Some(code),
                    opened: now,
                    size: (0, 0),
                    exact_keys: false,
                    clock: None,
                    last_at: None,
                    sent: None,
                });
            }
            Err(reason) => {
                wire.send(&json!({"closed": reason}));
                let _ = wire.flush();
            }
        }
    }

    /// Accepts and reads waiting controllers. Returns the paired
    /// controller's instrument input, stamped on the owner's clock.
    pub fn poll(&mut self, now: Instant) -> Vec<(Event, Instant)> {
        let mut events = Vec::new();
        // Settle the current controller first: one that has just left must
        // not turn away the pane that replaces it.
        self.read_peer(now, &mut events);
        while let Ok((stream, _)) = self.listener.accept() {
            self.admit(stream, now);
        }
        events
    }

    fn read_peer(&mut self, now: Instant, events: &mut Vec<(Event, Instant)>) {
        let Some(peer) = &mut self.peer else {
            return;
        };
        let mut open = peer.wire.fill().unwrap_or(false);
        while open && let Some(message) = peer.wire.next() {
            if message["detach"] == true {
                open = false;
                continue;
            }
            if let Some(code) = &peer.code {
                if message["pair"].as_str() == Some(code.as_str()) {
                    peer.code = None;
                    peer.wire.send(&json!({"paired": true}));
                } else {
                    peer.wire
                        .send(&json!({"closed": "That code does not match."}));
                    self.refuse_until = Some(now + RETRY_DELAY);
                    open = false;
                }
                continue;
            }
            if let Some([columns, rows]) = message["size"].as_array().map(Vec::as_slice) {
                let dimension = |value: &Value| value.as_u64().map_or(0, |n| n.min(1000) as u16);
                peer.size = (dimension(columns), dimension(rows));
                peer.exact_keys = message["exact_keys"] == true;
                continue;
            }
            let at = peer.stamp(message["t"].as_u64(), now);
            if let Some(input) = remote_input(&message) {
                events.push((input, at));
            }
        }
        let expired = peer.code.is_some() && now.duration_since(peer.opened) > PAIRING_TIME;
        if peer.wire.flush().is_err() || !open || expired {
            if peer.code.is_none() {
                // A drag or held key in the controller ends with it.
                events.push((Event::FocusLost, now));
            }
            let _ = peer.wire.flush();
            self.peer = None;
        }
    }

    /// Sends the controller its view when it has changed and the previous
    /// one has been written.
    pub fn send_frame(&mut self, lines: Vec<Line>) {
        let Some(peer) = self.peer.as_mut().filter(|peer| peer.code.is_none()) else {
            return;
        };
        if !peer.wire.outbox.is_empty() || peer.sent.as_ref() == Some(&lines) {
            return;
        }
        peer.wire.send(&json!({ "frame": &lines }));
        let _ = peer.wire.flush();
        peer.sent = Some(lines);
    }
}

#[cfg(unix)]
impl Drop for Server {
    fn drop(&mut self) {
        if let Some(peer) = &mut self.peer {
            peer.wire
                .send(&json!({"closed": "The session closed in AED."}));
            let _ = peer.wire.flush();
        }
        let _ = fs::remove_file(&self.path);
    }
}

/// The controller input the owner accepts: instrument operation only.
fn remote_input(message: &Value) -> Option<Event> {
    if message["focus_lost"] == true {
        return Some(Event::FocusLost);
    }
    if let Some(key) = message["key"].as_str() {
        let code = match key {
            "space" => KeyCode::Char(' '),
            "d" => KeyCode::Char('d'),
            "f2" => KeyCode::F(2),
            "f6" => KeyCode::F(6),
            _ => return None,
        };
        let kind = match message["kind"].as_str() {
            Some("repeat") => KeyEventKind::Repeat,
            Some("release") => KeyEventKind::Release,
            _ => KeyEventKind::Press,
        };
        return Some(Event::Key(KeyEvent::new_with_kind(
            code,
            KeyModifiers::NONE,
            kind,
        )));
    }
    let kind = match message["mouse"].as_str()? {
        "down" => MouseEventKind::Down(MouseButton::Left),
        "drag" => MouseEventKind::Drag(MouseButton::Left),
        "up" => MouseEventKind::Up(MouseButton::Left),
        _ => return None,
    };
    let at = |key: &str| message[key].as_u64().map(|n| n.min(1000) as u16);
    Some(Event::Mouse(MouseEvent {
        kind,
        column: at("column")?,
        row: at("row")?,
        modifiers: KeyModifiers::NONE,
    }))
}

/// The controller's encoding of a terminal event, if the owner would use it.
fn encode(input: &Event, sent_ms: u64) -> Option<Value> {
    match input {
        Event::FocusLost => Some(json!({"focus_lost": true, "t": sent_ms})),
        Event::Key(key) => {
            let name = match key.code {
                KeyCode::Char(' ') => "space",
                KeyCode::Char('d' | 'D') => "d",
                KeyCode::F(2) => "f2",
                KeyCode::F(6) => "f6",
                _ => return None,
            };
            let kind = match key.kind {
                KeyEventKind::Press => "press",
                KeyEventKind::Repeat => "repeat",
                KeyEventKind::Release => "release",
            };
            Some(json!({"key": name, "kind": kind, "t": sent_ms}))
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
            }))
        }
        _ => None,
    }
}

fn plain(text: impl Into<String>) -> Line {
    Line::plain(text)
}

#[cfg(unix)]
/// `aed control`: operate a session's instrument from this terminal.
pub fn run(id: Option<&str>, appearance: &Appearance, mouse: bool) -> Result<i32> {
    // A session is recorded, and so can be found, once its first turn has
    // started; before that the host has nothing to resume.
    let record = crate::watch::find(id).map_err(|error| {
        anyhow::anyhow!(
            "{error:#}. A new session can be operated from another pane after its first prompt"
        )
    })?;
    let (host, native_id) = (record.host.as_str(), record.native_id.as_str());
    if store::holder(host, native_id).is_none() {
        bail!(
            "{host}:{native_id} is not open in AED; open it with `aed run {host} --resume {native_id}`"
        );
    }
    let path = socket_path(host, native_id)?;
    let signals = Signals::new()?;
    let mut screen = Screen::open(mouse, appearance)?;
    let start = Instant::now();
    let mut notice = String::new();
    let result = (|| -> Result<i32> {
        'connect: loop {
            let stream = UnixStream::connect(&path).with_context(|| {
                format!("{host}:{native_id} is open in AED but not accepting a controller")
            })?;
            let mut wire = Wire::new(stream, OWNER_LIMIT)?;
            let mut entered = String::new();
            let mut paired = false;
            let mut sent_size = None;
            loop {
                if let Some(code) = signals.exit_code() {
                    return Ok(code);
                }
                // The owner's last message can arrive with the end of the stream.
                let open = wire.fill()?;
                while let Some(message) = wire.next() {
                    if let Some(reason) = message["closed"].as_str() {
                        if !paired && reason == "That code does not match." {
                            notice = "That code does not match. A new code is shown.".into();
                            std::thread::sleep(reconnect_delay());
                            continue 'connect;
                        }
                        bail!("{}", reason.replace(char::is_control, " "));
                    }
                    if message["paired"] == true {
                        paired = true;
                    }
                    if let Ok(lines) = serde_json::from_value::<Vec<Line>>(message["frame"].clone())
                    {
                        // Only text reaches the terminal, whoever wrote the frame.
                        let lines = lines.into_iter().map(Line::sanitized).collect();
                        screen.draw(screen.terminal_size()?, lines)?;
                    }
                }
                if !open {
                    bail!("AED closed the connection");
                }
                let size = screen.terminal_size()?;
                if paired && sent_size != Some(size) {
                    wire.send(
                        &json!({"size": [size.0, size.1], "exact_keys": screen.exact_keys()}),
                    );
                    sent_size = Some(size);
                }
                if !paired {
                    let mut lines = vec![
                        plain("Operate this session's instrument here."),
                        plain(""),
                        plain("Enter the code shown in the AED pane."),
                        Line::bright(format!("  {entered:_<6}")),
                    ];
                    if !notice.is_empty() {
                        lines.push(plain(""));
                        lines.push(Line::warning(notice.clone()));
                    }
                    lines.push(plain(""));
                    lines.push(Line::quiet("Esc Cancel"));
                    screen.draw(size, lines)?;
                }
                wire.flush()?;
                if !event::poll(Duration::from_millis(20))? {
                    continue;
                }
                while event::poll(Duration::ZERO)? {
                    let input = event::read()?;
                    let quit = matches!(
                        input,
                        Event::Key(KeyEvent {
                            code: KeyCode::Esc | KeyCode::Char('q' | 'Q'),
                            kind: KeyEventKind::Press,
                            ..
                        })
                    ) || matches!(
                        input,
                        Event::Key(KeyEvent { code: KeyCode::Char('c'), modifiers, .. })
                            if modifiers.contains(KeyModifiers::CONTROL)
                    );
                    if quit {
                        wire.send(&json!({"detach": true}));
                        let _ = wire.flush();
                        return Ok(0);
                    }
                    if !paired {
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
                            if entered.len() == 6 {
                                wire.send(&json!({"pair": entered}));
                                notice.clear();
                            }
                        }
                    } else if let Some(message) = encode(&input, start.elapsed().as_millis() as u64)
                    {
                        wire.send(&message);
                    }
                }
            }
        }
    })();
    drop(screen);
    result
}

#[cfg(unix)]
fn reconnect_delay() -> Duration {
    RETRY_DELAY + Duration::from_millis(100)
}

/// Another pane can operate the instrument through a Unix socket only.
#[cfg(not(unix))]
pub struct Server(std::convert::Infallible);

#[cfg(not(unix))]
impl Server {
    pub fn bind(_host: &str, _native_id: &str) -> Result<Self> {
        bail!("operating from another pane needs a Unix platform")
    }

    pub fn status(&self) -> Status<'_> {
        match self.0 {}
    }

    pub fn viewport(&self) -> Option<((u16, u16), bool)> {
        match self.0 {}
    }

    pub fn poll(&mut self, _now: Instant) -> Vec<(Event, Instant)> {
        match self.0 {}
    }

    pub fn send_frame(&mut self, _lines: Vec<Line>) {
        match self.0 {}
    }
}

#[cfg(not(unix))]
pub fn run(_id: Option<&str>, _appearance: &Appearance, _mouse: bool) -> Result<i32> {
    bail!("operating from another pane needs a Unix platform")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn controller_input_keeps_its_spacing_and_never_runs_ahead() {
        let (left, _right) = UnixStream::pair().unwrap();
        let mut peer = Peer {
            wire: Wire::new(left, CONTROLLER_LIMIT).unwrap(),
            code: None,
            opened: Instant::now(),
            size: (40, 16),
            exact_keys: false,
            clock: None,
            last_at: None,
            sent: None,
        };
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
        for key in ["q", "enter", "esc", "y", "n", "tab", "f3", "f4"] {
            assert!(remote_input(&json!({"key": key})).is_none(), "{key}");
        }
        assert!(remote_input(&json!({"mouse": "right", "column": 1, "row": 1})).is_none());
        assert!(matches!(
            remote_input(&json!({"key": "space", "kind": "repeat"})),
            Some(Event::Key(KeyEvent {
                code: KeyCode::Char(' '),
                kind: KeyEventKind::Repeat,
                ..
            }))
        ));
        let quit = Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(encode(&quit, 0).is_none());
    }
}
