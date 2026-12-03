//! Terminal input as the operator meant it.
//!
//! Crossterm reads what the terminal has delivered so far. An escape
//! sequence can arrive in two reads, for example when a paste crosses the
//! kernel's terminal buffers, and if the first read ends just after the
//! escape byte crossterm reports a lone Esc key and the rest as ordinary
//! keys. A split paste would then close the composer and type its text as
//! commands: a space strokes the pump, a `q` quits. `Rejoin` holds a lone
//! Esc briefly. What follows it at once tells a key press from a split
//! sequence: a split paste is recovered as a paste, an Alt combination
//! keeps its Alt, and any other split sequence is dropped rather than
//! typed.

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::{
    io,
    time::{Duration, Instant},
};

/// The terminal hung up: its window or pane is gone. The conventional
/// exit status, 128 + SIGHUP.
pub const HANGUP: i32 = 129;

/// Use a non-waiting read after Crossterm's poll, including when a partial
/// input sequence runs out of bytes. Terminal raw-mode teardown restores the
/// original settings. Unlike O_NONBLOCK, this leaves writes alone.
#[cfg(unix)]
pub fn prepare_terminal() -> io::Result<()> {
    let mut settings = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: tcgetattr initializes settings on success.
    if unsafe { libc::tcgetattr(libc::STDIN_FILENO, settings.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut settings = unsafe { settings.assume_init() };
    settings.c_cc[libc::VMIN] = 0;
    settings.c_cc[libc::VTIME] = 0;
    // SAFETY: settings is initialized and is read only for this call.
    if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &settings) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Reads up to `limit` events, waiting up to `timeout` for the first.
/// Err(HANGUP) means the terminal is gone.
pub fn read_events(timeout: Duration, limit: usize) -> io::Result<Result<Vec<Event>, i32>> {
    let mut events = Vec::new();
    #[cfg(unix)]
    {
        // Drain Crossterm's parser before waiting for more terminal input.
        // Its poll-based backend needs a positive budget even for cached events.
        const IMMEDIATE: Duration = Duration::from_millis(1);
        for wait in [Duration::ZERO, timeout] {
            match poll_terminal(wait)? {
                TerminalPoll::Closed => return Ok(Err(HANGUP)),
                TerminalPoll::Interrupted => break,
                TerminalPoll::Open => {}
            }
            while events.len() < limit && event::poll(IMMEDIATE)? {
                events.push(event::read()?);
            }
            if !events.is_empty() || timeout.is_zero() {
                break;
            }
        }
    }
    #[cfg(windows)]
    if limit > 0 && event::poll(timeout)? {
        events.push(event::read()?);
        while events.len() < limit && event::poll(Duration::ZERO)? {
            events.push(event::read()?);
        }
    }
    Ok(Ok(events))
}

/// Terminal I/O can fail while a pane is closing, before the next input read.
pub fn or_hangup(result: anyhow::Result<i32>, signal: Option<i32>) -> anyhow::Result<i32> {
    result.or_else(|error| {
        if let Some(code) = signal {
            return Ok(code);
        }
        #[cfg(unix)]
        if matches!(poll_terminal(Duration::ZERO), Ok(TerminalPoll::Closed)) {
            return Ok(HANGUP);
        }
        Err(error)
    })
}

#[cfg(unix)]
enum TerminalPoll {
    Open,
    Closed,
    Interrupted,
}

#[cfg(unix)]
fn poll_terminal(timeout: Duration) -> io::Result<TerminalPoll> {
    let mut terminal = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    let millis = timeout.as_millis().min(i32::MAX as u128) as i32;
    // SAFETY: One live pollfd for the terminal AED reads, with a bounded wait.
    match unsafe { libc::poll(&mut terminal, 1, millis) } {
        -1 => {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                return Ok(TerminalPoll::Interrupted);
            }
            Err(error)
        }
        _ if terminal.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 => {
            Ok(TerminalPoll::Closed)
        }
        _ => Ok(TerminalPoll::Open),
    }
}

/// Bytes of one terminal write arrive well within this; a person cannot
/// press another key this soon after Esc.
const JOIN: Duration = Duration::from_millis(50);
/// The longest split sequence collected before it is given up as text.
const SEQUENCE_LIMIT: usize = 24;
const PASTE_LIMIT: usize = 64 * 1024;

enum State {
    Idle,
    /// A lone Esc that may begin a split sequence.
    Escape(Instant),
    /// Characters after a split `ESC [` or `ESC O`, until a final byte.
    Sequence(String, Instant),
    /// The text of a paste whose start marker was split; it ends when the
    /// burst of keys does.
    /// The position of an Esc in the text marks a possible end marker
    /// `ESC [201~` that crossterm, never having seen the start, passed on
    /// as keys.
    Paste(String, Instant, Option<usize>),
}

pub struct Rejoin {
    state: State,
}

fn plain_char(event: &Event) -> Option<char> {
    match event {
        Event::Key(KeyEvent {
            code: KeyCode::Char(ch),
            modifiers,
            kind: KeyEventKind::Press,
            ..
        }) if (*modifiers - KeyModifiers::SHIFT).is_empty() => Some(*ch),
        _ => None,
    }
}

impl Rejoin {
    pub fn new() -> Self {
        Self { state: State::Idle }
    }

    /// When the held input must be released if nothing else arrives.
    pub fn deadline(&self) -> Option<Instant> {
        match &self.state {
            State::Idle => None,
            State::Escape(at) | State::Sequence(_, at) | State::Paste(_, at, _) => Some(*at + JOIN),
        }
    }

    /// Releases what has waited past its window, as of `now`.
    pub fn flush(&mut self, now: Instant) -> Vec<(Event, Instant)> {
        if self.deadline().is_none_or(|deadline| now < deadline) {
            return Vec::new();
        }
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Escape(at) => vec![(Event::Key(KeyCode::Esc.into()), at)],
            State::Paste(text, at, _) => vec![(Event::Paste(text), at)],
            // An incomplete split sequence is not something to type.
            State::Sequence(..) | State::Idle => Vec::new(),
        }
    }

    /// Takes one terminal event read at `at` and returns the events that
    /// are now complete, in order.
    pub fn push(&mut self, event: Event, at: Instant) -> Vec<(Event, Instant)> {
        let mut out = self.flush(at);
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Idle => match event {
                Event::Key(KeyEvent {
                    code: KeyCode::Esc,
                    modifiers: KeyModifiers::NONE,
                    kind: KeyEventKind::Press,
                    ..
                }) => self.state = State::Escape(at),
                event => out.push((event, at)),
            },
            State::Escape(escaped) => match (plain_char(&event), event) {
                (Some('[' | 'O'), _) => self.state = State::Sequence(String::new(), at),
                // Another Esc ends the first one and may begin a sequence.
                (
                    _,
                    Event::Key(KeyEvent {
                        code: KeyCode::Esc,
                        modifiers: KeyModifiers::NONE,
                        kind: KeyEventKind::Press,
                        ..
                    }),
                ) => {
                    out.push((Event::Key(KeyCode::Esc.into()), escaped));
                    self.state = State::Escape(at);
                }
                // A key right after Esc was sent with Alt held.
                (_, Event::Key(mut key)) if key.kind == KeyEventKind::Press => {
                    key.modifiers |= KeyModifiers::ALT;
                    out.push((Event::Key(key), at));
                }
                (_, event) => {
                    out.push((Event::Key(KeyCode::Esc.into()), escaped));
                    out.push((event, at));
                }
            },
            State::Sequence(mut sequence, _) => match plain_char(&event) {
                Some(ch) => {
                    sequence.push(ch);
                    // A sequence ends with a letter or `~`.
                    if ch.is_ascii_alphabetic() || ch == '~' {
                        if sequence == "200~" {
                            self.state = State::Paste(String::new(), at, None);
                        }
                    } else if sequence.len() < SEQUENCE_LIMIT {
                        self.state = State::Sequence(sequence, at);
                    }
                }
                None => out.push((event, at)),
            },
            State::Paste(mut text, _, mut marker) => match &event {
                Event::Key(KeyEvent {
                    code: KeyCode::Esc, ..
                }) => {
                    let mark = text.len();
                    self.state = State::Paste(text, at, Some(mark));
                }
                // Every key in the burst belongs to the paste, whatever it
                // is, so none of it can act as a command.
                Event::Key(KeyEvent {
                    code,
                    modifiers,
                    kind,
                    ..
                }) => {
                    let part = match code {
                        // A line feed arrives as Ctrl+J.
                        KeyCode::Char('j') if modifiers.contains(KeyModifiers::CONTROL) => {
                            Some('\n')
                        }
                        KeyCode::Char(ch) if !modifiers.contains(KeyModifiers::CONTROL) => {
                            Some(*ch)
                        }
                        KeyCode::Enter => Some('\n'),
                        KeyCode::Tab => Some('\t'),
                        _ => None,
                    };
                    if let Some(ch) =
                        part.filter(|_| *kind == KeyEventKind::Press && text.len() < PASTE_LIMIT)
                    {
                        text.push(ch);
                    }
                    // The end marker closes the paste where it stands; what
                    // follows it is typed, as after any paste.
                    if let Some(start) = marker {
                        let tail = &text[start..];
                        if tail == "[201~" {
                            text.truncate(start);
                            out.push((Event::Paste(text), at));
                            return out;
                        }
                        if !"[201~".starts_with(tail) {
                            marker = None;
                        }
                    }
                    self.state = State::Paste(text, at, marker);
                }
                _ => {
                    out.push((Event::Paste(text), at));
                    out.push((event, at));
                }
            },
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> Event {
        Event::Key(code.into())
    }

    fn feed(rejoin: &mut Rejoin, events: Vec<Event>, start: Instant) -> Vec<Event> {
        let mut out = Vec::new();
        for (i, event) in events.into_iter().enumerate() {
            let at = start + Duration::from_millis(i as u64);
            out.extend(rejoin.push(event, at).into_iter().map(|(event, _)| event));
        }
        out.extend(
            rejoin
                .flush(start + Duration::from_secs(1))
                .into_iter()
                .map(|(event, _)| event),
        );
        out
    }

    #[test]
    fn a_paste_split_after_its_escape_stays_a_paste() {
        let start = Instant::now();
        let mut events = vec![key(KeyCode::Esc)];
        events.extend("[200~go quietly".chars().map(|ch| key(KeyCode::Char(ch))));
        let out = feed(&mut Rejoin::new(), events, start);
        assert_eq!(out, [Event::Paste("go quietly".into())]);
    }

    #[test]
    fn a_recovered_paste_keeps_line_feeds_and_holds_every_key() {
        let start = Instant::now();
        let mut events = vec![key(KeyCode::Esc)];
        events.extend("[200~a".chars().map(|ch| key(KeyCode::Char(ch))));
        events.push(Event::Key(KeyEvent::new(
            KeyCode::Char('j'),
            KeyModifiers::CONTROL,
        )));
        events.push(key(KeyCode::Backspace));
        events.extend("q b".chars().map(|ch| key(KeyCode::Char(ch))));
        let out = feed(&mut Rejoin::new(), events, start);
        assert_eq!(out, [Event::Paste("a\nq b".into())]);
    }

    #[test]
    fn a_recovered_paste_ends_at_its_end_marker() {
        let start = Instant::now();
        let mut events = vec![key(KeyCode::Esc)];
        events.extend("[200~go".chars().map(|ch| key(KeyCode::Char(ch))));
        // The end marker, split after its escape, then a real Enter.
        events.push(key(KeyCode::Esc));
        events.extend("[201~".chars().map(|ch| key(KeyCode::Char(ch))));
        events.push(key(KeyCode::Enter));
        let out = feed(&mut Rejoin::new(), events, start);
        assert_eq!(out, [Event::Paste("go".into()), key(KeyCode::Enter)]);
        // An Esc inside the text that starts no end marker keeps the text.
        let mut events = vec![key(KeyCode::Esc)];
        events.extend("[200~a".chars().map(|ch| key(KeyCode::Char(ch))));
        events.push(key(KeyCode::Esc));
        events.extend("[2x".chars().map(|ch| key(KeyCode::Char(ch))));
        let out = feed(&mut Rejoin::new(), events, start);
        assert_eq!(out, [Event::Paste("a[2x".into())]);
    }

    #[test]
    fn a_real_escape_and_split_keys_keep_their_meaning() {
        let start = Instant::now();
        let mut rejoin = Rejoin::new();
        assert!(rejoin.push(key(KeyCode::Esc), start).is_empty());
        // Nothing followed in time: the operator pressed Esc.
        assert_eq!(
            rejoin
                .flush(start + JOIN)
                .into_iter()
                .map(|(event, _)| event)
                .collect::<Vec<_>>(),
            [key(KeyCode::Esc)]
        );
        // A split Alt+Enter is still Alt+Enter; a split arrow is dropped.
        let out = feed(
            &mut rejoin,
            vec![
                key(KeyCode::Esc),
                key(KeyCode::Enter),
                key(KeyCode::Esc),
                key(KeyCode::Char('[')),
                key(KeyCode::Char('A')),
                key(KeyCode::Char('x')),
            ],
            start,
        );
        assert_eq!(
            out,
            [
                Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)),
                key(KeyCode::Char('x')),
            ]
        );
    }
}

/// What the operator asks for, whichever key asks for it.
#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, serde::Deserialize, serde::Serialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    /// Stroke, add a log, wind or spin: the instrument's own action.
    Operate,
    /// The instrument's second control, such as the stove's damper.
    Secondary,
    NextInstrument,
    Pump,
    Stove,
    Clockwork,
    Flywheel,
    Accumulator,
    Pendulum,
    GaugeFill,
    NextLook,
    Compose,
    Conversation,
    Details,
    Focus,
    ScrollUp,
    ScrollDown,
    ScrollEnd,
    Approve,
    Decline,
    Refresh,
    Interrupt,
    Quit,
}

impl Action {
    /// Actions a paired controller may send: the instrument and its gauge.
    pub fn instrument(self) -> bool {
        matches!(
            self,
            Self::Operate
                | Self::Secondary
                | Self::NextInstrument
                | Self::Pump
                | Self::Stove
                | Self::Clockwork
                | Self::Flywheel
                | Self::Accumulator
                | Self::Pendulum
                | Self::GaugeFill
        )
    }

    pub fn name(self) -> String {
        serde_json::to_value(self)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    /// What the action does, for `aed keys`.
    pub fn about(self) -> &'static str {
        match self {
            Self::Operate => "stroke, add a log, wind, spin, charge or push the instrument",
            Self::Secondary => "open or shut the stove's damper or the accumulator's valve",
            Self::NextInstrument => "switch to the next instrument",
            Self::Pump => "switch to the pump",
            Self::Stove => "switch to the stove",
            Self::Clockwork => "switch to the clockwork",
            Self::Flywheel => "switch to the flywheel",
            Self::Accumulator => "switch to the accumulator",
            Self::Pendulum => "switch to the pendulum",
            Self::GaugeFill => "switch between a solid and a segmented gauge",
            Self::NextLook => "try the next look in this pane",
            Self::Compose => "write a prompt",
            Self::Conversation => "show the conversation or the instrument",
            Self::Details => "show provider and rate-limit details",
            Self::Focus => "focus the instrument",
            Self::ScrollUp => "scroll back",
            Self::ScrollDown => "scroll forward",
            Self::ScrollEnd => "return to the latest output",
            Self::Approve => "approve a pending tool request once",
            Self::Decline => "decline a pending tool request",
            Self::Refresh => "refresh provider details",
            Self::Interrupt => "interrupt the agent, or leave a view",
            Self::Quit => "close the session (detach a controller pane)",
        }
    }

    pub const ALL: [Self; 23] = Self::LIST;

    fn defaults(self) -> &'static [&'static str] {
        match self {
            Self::Operate => &["space", "f2"],
            Self::Secondary => &["d"],
            Self::NextInstrument => &["f5"],
            Self::GaugeFill => &["f6"],
            Self::NextLook => &["f7"],
            Self::Compose => &["enter"],
            Self::Conversation => &["tab"],
            Self::Details => &["f3"],
            Self::Focus => &["f4"],
            Self::ScrollUp => &["pageup"],
            Self::ScrollDown => &["pagedown"],
            Self::ScrollEnd => &["end"],
            Self::Approve => &["y"],
            Self::Decline => &["n"],
            Self::Refresh => &["r"],
            Self::Interrupt => &["esc"],
            Self::Quit => &["q"],
            Self::Pump
            | Self::Stove
            | Self::Clockwork
            | Self::Flywheel
            | Self::Accumulator
            | Self::Pendulum => &[],
        }
    }

    const LIST: [Self; 23] = [
        Self::Operate,
        Self::Secondary,
        Self::NextInstrument,
        Self::Pump,
        Self::Stove,
        Self::Clockwork,
        Self::Flywheel,
        Self::Accumulator,
        Self::Pendulum,
        Self::GaugeFill,
        Self::NextLook,
        Self::Compose,
        Self::Conversation,
        Self::Details,
        Self::Focus,
        Self::ScrollUp,
        Self::ScrollDown,
        Self::ScrollEnd,
        Self::Approve,
        Self::Decline,
        Self::Refresh,
        Self::Interrupt,
        Self::Quit,
    ];
}

/// A key and the modifiers that matter for it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Chord {
    code: KeyCode,
    modifiers: KeyModifiers,
}

impl Chord {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_ascii_lowercase();
        let mut modifiers = KeyModifiers::NONE;
        let mut parts: Vec<&str> = text.split('+').collect();
        let key = parts.pop()?;
        for part in parts {
            modifiers |= match part {
                "ctrl" => KeyModifiers::CONTROL,
                "alt" => KeyModifiers::ALT,
                _ => return None,
            };
        }
        let code = match key {
            "space" => KeyCode::Char(' '),
            "enter" => KeyCode::Enter,
            "tab" => KeyCode::Tab,
            "esc" => KeyCode::Esc,
            "backspace" => KeyCode::Backspace,
            "pageup" => KeyCode::PageUp,
            "pagedown" => KeyCode::PageDown,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "insert" => KeyCode::Insert,
            "delete" => KeyCode::Delete,
            key if key.starts_with('f') && key.len() > 1 => {
                KeyCode::F(key[1..].parse().ok().filter(|n| (1..=12).contains(n))?)
            }
            key => {
                let mut chars = key.chars();
                let ch = chars.next()?;
                if chars.next().is_some() || ch.is_control() {
                    return None;
                }
                KeyCode::Char(ch)
            }
        };
        Some(Self { code, modifiers })
    }

    fn of(key: &KeyEvent) -> Self {
        // Letters match in either case; Shift is part of the character.
        let code = match key.code {
            KeyCode::Char(ch) => KeyCode::Char(ch.to_ascii_lowercase()),
            code => code,
        };
        Self {
            code,
            modifiers: key.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT),
        }
    }

    /// Whether the chord would type a character into the composer.
    fn types(self) -> bool {
        matches!(self.code, KeyCode::Char(_)) && self.modifiers.is_empty()
            || matches!(
                self.code,
                KeyCode::Enter | KeyCode::Tab | KeyCode::Esc | KeyCode::Backspace
            )
            || matches!(
                self.code,
                KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Home
                    | KeyCode::End
                    | KeyCode::Delete
            )
    }

    pub fn label(self) -> String {
        let key = match self.code {
            KeyCode::Char(' ') => "Space".to_owned(),
            KeyCode::Char(ch) => ch.to_ascii_uppercase().to_string(),
            KeyCode::F(n) => format!("F{n}"),
            KeyCode::PageUp => "PgUp".into(),
            KeyCode::PageDown => "PgDn".into(),
            code => format!("{code:?}"),
        };
        let mut label = String::new();
        if self.modifiers.contains(KeyModifiers::CONTROL) {
            label.push_str("Ctrl+");
        }
        if self.modifiers.contains(KeyModifiers::ALT) {
            label.push_str("Alt+");
        }
        label + &key
    }
}

/// Which action each key performs. Ctrl+C always closes the session and
/// cannot be bound. Text editing in the composer is not rebindable.
#[derive(Clone, Debug)]
pub struct Keymap {
    bindings: Vec<(Chord, Action)>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::new(&std::collections::BTreeMap::new()).expect("default bindings")
    }
}

impl Keymap {
    /// The default bindings with each action named in `overrides` given
    /// exactly the keys listed for it.
    pub fn new(
        overrides: &std::collections::BTreeMap<Action, Vec<String>>,
    ) -> anyhow::Result<Self> {
        let mut bindings: Vec<(Chord, Action)> = Vec::new();
        for action in Action::LIST {
            let keys: Vec<String> = match overrides.get(&action) {
                Some(keys) => keys.clone(),
                None => action
                    .defaults()
                    .iter()
                    .map(|key| (*key).to_owned())
                    .collect(),
            };
            for key in keys {
                let chord = Chord::parse(&key)
                    .ok_or_else(|| anyhow::anyhow!("unknown key {key:?} for {}", action.name()))?;
                anyhow::ensure!(
                    !(chord.modifiers.contains(KeyModifiers::CONTROL)
                        && chord.code == KeyCode::Char('c')),
                    "Ctrl+C always closes the session and cannot be bound to {}",
                    action.name()
                );
                // Without the kitty keyboard protocol these arrive as Tab,
                // Enter, Esc, Backspace and a line feed, never as themselves.
                anyhow::ensure!(
                    !(chord.modifiers.contains(KeyModifiers::CONTROL)
                        && matches!(chord.code, KeyCode::Char('i' | 'm' | '[' | 'h' | 'j'))),
                    "{} is not delivered as itself by most terminals; choose another key for {}",
                    chord.label(),
                    action.name()
                );
                if let Some((_, other)) = bindings.iter().find(|(bound, _)| *bound == chord) {
                    anyhow::bail!(
                        "{} is bound to both {} and {}",
                        chord.label(),
                        other.name(),
                        action.name()
                    );
                }
                bindings.push((chord, action));
            }
        }
        Ok(Self { bindings })
    }

    /// The action a key performs. In the composer, keys that type or edit
    /// text are text, and only instrument actions on other keys apply.
    pub fn action(&self, key: &KeyEvent, composing: bool) -> Option<Action> {
        let chord = Chord::of(key);
        self.bindings
            .iter()
            .find(|(bound, action)| {
                *bound == chord && !(composing && (bound.types() || !action.instrument()))
            })
            .map(|(_, action)| *action)
    }

    /// Every key bound to an action.
    pub fn labels(&self, action: Action) -> Vec<String> {
        self.bindings
            .iter()
            .filter(|(_, bound)| *bound == action)
            .map(|(chord, _)| chord.label())
            .collect()
    }

    /// The first key for an action, for hints; None when it has no key.
    pub fn label(&self, action: Action) -> Option<String> {
        self.bindings
            .iter()
            .find(|(_, bound)| *bound == action)
            .map(|(chord, _)| chord.label())
    }

    /// The label of an instrument key usable while composing, if any.
    pub fn composing_label(&self, action: Action) -> Option<String> {
        self.bindings
            .iter()
            .find(|(chord, bound)| *bound == action && !chord.types())
            .map(|(chord, _)| chord.label())
    }
}

#[cfg(test)]
mod keymap_tests {
    use super::*;
    use std::collections::BTreeMap;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn defaults_and_overrides_map_keys_to_actions() {
        let keys = Keymap::default();
        assert_eq!(
            keys.action(&press(KeyCode::Char(' ')), false),
            Some(Action::Operate)
        );
        assert_eq!(
            keys.action(&press(KeyCode::Char('D')), false),
            Some(Action::Secondary)
        );
        // In the composer a space is text; F2 still works the instrument and
        // Tab, which is not an instrument action, does nothing.
        assert_eq!(keys.action(&press(KeyCode::Char(' ')), true), None);
        assert_eq!(
            keys.action(&press(KeyCode::F(2)), true),
            Some(Action::Operate)
        );
        assert_eq!(keys.action(&press(KeyCode::F(3)), true), None);

        let overrides = BTreeMap::from([
            (Action::Operate, vec!["j".to_owned(), "ctrl+p".to_owned()]),
            (Action::Stove, vec!["2".to_owned()]),
        ]);
        let keys = Keymap::new(&overrides).unwrap();
        assert_eq!(keys.action(&press(KeyCode::Char(' ')), false), None);
        assert_eq!(
            keys.action(&press(KeyCode::Char('j')), false),
            Some(Action::Operate)
        );
        let ctrl_p = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL);
        assert_eq!(keys.action(&ctrl_p, true), Some(Action::Operate));
        assert_eq!(
            keys.action(&press(KeyCode::Char('2')), false),
            Some(Action::Stove)
        );
        assert_eq!(keys.label(Action::Operate).as_deref(), Some("J"));
        assert_eq!(
            keys.composing_label(Action::Operate).as_deref(),
            Some("Ctrl+P")
        );
    }

    #[test]
    fn conflicting_and_reserved_keys_are_refused() {
        let taken = BTreeMap::from([(Action::Secondary, vec!["q".to_owned()])]);
        assert!(
            Keymap::new(&taken)
                .unwrap_err()
                .to_string()
                .contains("both")
        );
        let reserved = BTreeMap::from([(Action::Quit, vec!["ctrl+c".to_owned()])]);
        assert!(Keymap::new(&reserved).is_err());
        let shifted = BTreeMap::from([(Action::Quit, vec!["ctrl+alt+c".to_owned()])]);
        assert!(Keymap::new(&shifted).is_err());
        let legacy = BTreeMap::from([(Action::Operate, vec!["ctrl+i".to_owned()])]);
        assert!(Keymap::new(&legacy).is_err());
        let unknown = BTreeMap::from([(Action::Quit, vec!["hyper+q".to_owned()])]);
        assert!(Keymap::new(&unknown).is_err());
    }
}
