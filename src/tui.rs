use crate::control::Remote;
use crate::input::{Action, Keymap};
use crate::mechanism;
use crate::session::{Agent, Boundary};
use crate::{
    Options,
    config::{Appearance, Colors, GaugeFill, GaugeStyle, MechanismStyle, Motion, Palette},
    engine::{Capability, Condition, Deck, PROMOTION_FLOOR, effort_threshold},
    instrument::{Instrument, Kind, LOG_PERCENT, Response, Valve},
    session::Activity,
    store,
};
use anyhow::Result;
#[cfg(unix)]
use anyhow::ensure;
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{
        DisableBracketedPaste, DisableFocusChange, EnableBracketedPaste, EnableFocusChange, Event,
        KeyCode, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags, MouseButton, MouseEvent,
        MouseEventKind, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute, queue,
    style::{Attribute, Color, Print, SetAttribute, SetForegroundColor},
    terminal::{
        self, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate,
        EnterAlternateScreen, LeaveAlternateScreen,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Stdout, Write},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

type Live = dyn Agent;

pub struct Signals {
    status: Arc<AtomicUsize>,
    /// The process has acted on its signal, or no longer needs watching.
    settled: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(unix)]
    registrations: Vec<signal_hook::SigId>,
}

/// The shutdown flag that console events set, as signals do on Unix.
#[cfg(windows)]
static CONSOLE: std::sync::OnceLock<Arc<AtomicUsize>> = std::sync::OnceLock::new();

/// Closing the console window, logging off or shutting down ends AED as
/// SIGHUP would on Unix, and Ctrl+C or Ctrl+Break outside raw mode as
/// SIGINT would. Windows ends the process once this handler returns, or
/// about five seconds after a close, so the handler holds the close while
/// the session shuts down in order: it saves its record, ends its log and
/// stops its host. The process exits from its main thread before then.
#[cfg(windows)]
unsafe extern "system" fn console_event(kind: u32) -> windows_sys::core::BOOL {
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
    };
    let Some(status) = CONSOLE.get() else {
        return 0;
    };
    let code = match kind {
        CTRL_C_EVENT | CTRL_BREAK_EVENT => 130,
        CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT => crate::input::HANGUP as usize,
        _ => return 0,
    };
    let _ = status.compare_exchange(0, code, Ordering::Relaxed, Ordering::Relaxed);
    if kind != CTRL_C_EVENT && kind != CTRL_BREAK_EVENT {
        std::thread::sleep(Duration::from_millis(4800));
    }
    1
}

/// How long a signal may go unanswered before the backstop ends AED.
#[cfg(unix)]
const UNANSWERED: Duration = Duration::from_secs(3);

impl Signals {
    pub fn new() -> Result<Self> {
        let status = Arc::new(AtomicUsize::new(0));
        #[cfg(unix)]
        {
            use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP};
            // SAFETY: These functions read the foreground and current process groups.
            unsafe {
                ensure!(
                    libc::tcgetpgrp(libc::STDIN_FILENO) == libc::getpgrp(),
                    "bring AED to the foreground before opening the instrument"
                );
            }
            let mut signals = Self {
                status,
                settled: Default::default(),
                registrations: Vec::new(),
            };
            for signal in [SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP] {
                signals
                    .registrations
                    .push(signal_hook::flag::register_usize(
                        signal,
                        signals.status.clone(),
                        128 + signal as usize,
                    )?);
            }
            signals.watch();
            Ok(signals)
        }
        #[cfg(windows)]
        {
            let _ = CONSOLE.set(status.clone());
            // SAFETY: Registers a handler for this process's console events;
            // it only stores the flag and waits.
            unsafe {
                windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(console_event), 1)
            };
            Ok(Self {
                status,
                settled: Default::default(),
            })
        }
    }

    /// A backstop for a signal the session does not act on, whatever the
    /// cause: after a few seconds, end the owned hosts and AED itself. The
    /// usual path leaves the session loop at once and settles.
    #[cfg(unix)]
    fn watch(&self) {
        let (status, settled) = (self.status.clone(), self.settled.clone());
        std::thread::spawn(move || {
            let mut since = None;
            while !settled.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
                let code = status.load(Ordering::Relaxed);
                if code == 0 {
                    continue;
                }
                let first = *since.get_or_insert_with(Instant::now);
                if first.elapsed() >= UNANSWERED && !settled.load(Ordering::Relaxed) {
                    crate::process::end_owned_groups();
                    let _ = terminal::disable_raw_mode();
                    // SAFETY: Ends the process without unwinding, from a thread
                    // whose loop could not; owned children were signalled above.
                    unsafe { libc::_exit(code as i32) };
                }
            }
        });
    }

    /// The session has left its loop and is closing; stop watching.
    pub fn settle(&self) {
        self.settled.store(true, Ordering::Relaxed);
    }

    pub fn flag(&self) -> Arc<AtomicUsize> {
        self.status.clone()
    }

    pub fn exit_code(&self) -> Option<i32> {
        let code = self.status.load(Ordering::Relaxed) as i32;
        (code != 0).then_some(code)
    }
}

#[cfg(unix)]
impl Drop for Signals {
    fn drop(&mut self) {
        self.settle();
        for signal in self.registrations.drain(..) {
            signal_hook::low_level::unregister(signal);
        }
    }
}

/// Asks the terminal which keyboard enhancement flags are in force, by the
/// kitty protocol's query, and returns them; None where the answer cannot be
/// read here. The device-attributes request that follows bounds the wait,
/// since every terminal answers it.
fn granted_keyboard_flags() -> Option<u8> {
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut out = io::stdout();
        out.write_all(b"\x1b[?u\x1b[c").ok()?;
        out.flush().ok()?;
        let mut reply = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            let mut poll = libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            };
            let wait = deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as i32;
            // SAFETY: One valid pollfd for the duration of the call.
            if unsafe { libc::poll(&mut poll, 1, wait) } <= 0 {
                break;
            }
            let mut byte = [0u8; 64];
            let read = io::stdin().lock().read(&mut byte).ok()?;
            if read == 0 {
                break;
            }
            reply.extend_from_slice(&byte[..read]);
            let text = String::from_utf8_lossy(&reply);
            // The device-attributes reply ends with "c" after "\x1b[?".
            if text
                .rsplit("\x1b[?")
                .next()
                .is_some_and(|tail| tail.ends_with('c'))
            {
                let flags = text
                    .split("\x1b[?")
                    .find_map(|part| part.strip_suffix('u')?.parse().ok());
                return Some(flags.unwrap_or(0));
            }
        }
        None
    }
    #[cfg(not(unix))]
    None
}

pub(crate) struct Screen {
    out: Stdout,
    mouse: bool,
    /// The terminal reports key press, repeat and release separately.
    exact_keys: bool,
    /// Keyboard enhancement flags were pushed and must be popped on exit.
    pushed_keys: bool,
    color: bool,
    extended_color: bool,
    rgb_color: bool,
    colors: Colors,
    previous: Vec<Line>,
    size: (u16, u16),
}

impl Screen {
    pub(crate) fn open(mouse: bool, appearance: &Appearance) -> Result<Self> {
        terminal::enable_raw_mode()?;
        #[cfg(unix)]
        if let Err(error) = crate::input::prepare_terminal() {
            let _ = terminal::disable_raw_mode();
            return Err(error.into());
        }
        let rgb_color = std::env::var("COLORTERM")
            .is_ok_and(|term| matches!(term.as_str(), "truecolor" | "24bit"))
            || std::env::var("TERM").is_ok_and(|term| term.contains("direct"));
        let mut screen = Self {
            out: io::stdout(),
            mouse,
            exact_keys: terminal::supports_keyboard_enhancement().unwrap_or(false),
            pushed_keys: false,
            color: false,
            extended_color: false,
            rgb_color,
            colors: appearance.colors.clone(),
            previous: Vec::new(),
            size: (0, 0),
        };
        screen.set_appearance(appearance);
        execute!(
            screen.out,
            EnterAlternateScreen,
            Clear(ClearType::All),
            Hide
        )?;
        if let Err(error) = execute!(screen.out, EnableBracketedPaste)
            && error.kind() != io::ErrorKind::Unsupported
        {
            return Err(error.into());
        }
        execute!(screen.out, EnableFocusChange)?;
        if mouse {
            #[cfg(windows)]
            crossterm::Command::execute_winapi(&crossterm::event::EnableMouseCapture)?;
            // Clicks and drags only (1000, 1002, SGR 1006): hover reports
            // (1003) would send an event for every pointer move.
            execute!(screen.out, Print("\x1b[?1000h\x1b[?1002h\x1b[?1006h"))?;
        }
        if screen.exact_keys {
            execute!(
                screen.out,
                PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                        | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                )
            )?;
            screen.pushed_keys = true;
            // Some terminals and multiplexers answer the query but grant only
            // part of the request; repeats are exact only if event types were granted.
            screen.exact_keys = granted_keyboard_flags().is_none_or(|flags| {
                flags & KeyboardEnhancementFlags::REPORT_EVENT_TYPES.bits() != 0
            });
        }
        Ok(screen)
    }

    /// Takes a palette and colors, as when a pane tries another look; the
    /// next draw repaints everything.
    pub(crate) fn set_appearance(&mut self, appearance: &Appearance) {
        self.color = !matches!(appearance.palette, Palette::Monochrome)
            && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty());
        self.extended_color = matches!(appearance.palette, Palette::Auto)
            && (std::env::var("TERM")
                .is_ok_and(|term| term.contains("256color") || term.contains("direct"))
                || std::env::var_os("COLORTERM").is_some());
        self.colors = appearance.colors.clone();
        self.previous.clear();
        self.size = (0, 0);
    }

    pub(crate) fn terminal_size(&self) -> io::Result<(u16, u16)> {
        terminal::size()
    }

    /// The terminal reports key press, repeat and release separately.
    pub(crate) fn exact_keys(&self) -> bool {
        self.exact_keys
    }

    pub(crate) fn draw(&mut self, size: (u16, u16), lines: Vec<Line>) -> io::Result<()> {
        if size == self.size && self.previous == lines {
            return Ok(());
        }
        let changed_size = size != self.size;
        queue!(self.out, BeginSynchronizedUpdate)?;
        if changed_size {
            queue!(self.out, Clear(ClearType::All))?;
        }
        let mut foreground = None;
        for y in 0..lines.len().max(self.previous.len()).min(size.1 as usize) {
            if changed_size || lines.get(y) != self.previous.get(y) {
                queue!(
                    self.out,
                    MoveTo(0, y as u16),
                    Clear(ClearType::UntilNewLine)
                )?;
                if let Some(line) = lines.get(y) {
                    for (tone, text) in &line.0 {
                        if self.color {
                            let color =
                                tone.color(self.extended_color, self.rgb_color, &self.colors);
                            if Some(color) != foreground {
                                queue!(self.out, SetForegroundColor(color))?;
                                foreground = Some(color);
                            }
                        }
                        // Bright text is bold in the terminal's own colour, so it
                        // reads on light and dark backgrounds alike.
                        if *tone == Tone::Bright {
                            queue!(self.out, SetAttribute(Attribute::Bold), Print(text))?;
                            queue!(self.out, SetAttribute(Attribute::NormalIntensity))?;
                        } else {
                            queue!(self.out, Print(text))?;
                        }
                    }
                }
            }
        }
        if foreground.is_some_and(|color| color != Color::Reset) {
            queue!(self.out, SetForegroundColor(Color::Reset))?;
        }
        queue!(self.out, EndSynchronizedUpdate)?;
        self.out.flush()?;
        self.previous = lines;
        self.size = size;
        Ok(())
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        if self.pushed_keys {
            let _ = execute!(self.out, PopKeyboardEnhancementFlags);
        }
        if self.mouse {
            let _ = execute!(self.out, Print("\x1b[?1006l\x1b[?1002l\x1b[?1000l"));
        }
        let _ = execute!(self.out, DisableBracketedPaste);
        let _ = execute!(
            self.out,
            EndSynchronizedUpdate,
            DisableFocusChange,
            Show,
            LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Tone {
    Plain,
    Quiet,
    Bright,
    Charge,
    Warning,
    Accent,
}

impl Tone {
    fn color(self, extended: bool, rgb: bool, colors: &Colors) -> Color {
        if extended {
            let custom = match self {
                Self::Quiet => colors.quiet,
                Self::Charge => colors.charge,
                Self::Warning => colors.warning,
                Self::Accent => colors.accent,
                Self::Plain | Self::Bright => None,
            };
            if let Some(color) = custom {
                return color.terminal(rgb);
            }
        }
        if !extended {
            return match self {
                Self::Plain | Self::Bright => Color::Reset,
                Self::Quiet => Color::Grey,
                Self::Charge => Color::Cyan,
                Self::Warning => Color::Red,
                Self::Accent => Color::Yellow,
            };
        }
        match self {
            Self::Plain => Color::Reset,
            // Mid-luminance colours that read on dark and light backgrounds.
            Self::Quiet => Color::AnsiValue(244),
            Self::Bright => Color::Reset,
            Self::Charge => Color::AnsiValue(30),
            Self::Warning => Color::AnsiValue(131),
            Self::Accent => Color::AnsiValue(136),
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Line(Vec<(Tone, String)>);

impl Line {
    #[cfg(test)]
    pub(crate) fn spans(&self) -> &[(Tone, String)] {
        &self.0
    }

    pub(crate) fn new(tone: Tone, text: impl Into<String>) -> Self {
        Self(vec![(tone, text.into())])
    }

    pub(crate) fn append(&mut self, mut other: Self) {
        self.0.append(&mut other.0);
    }

    pub(crate) fn plain(text: impl Into<String>) -> Self {
        Self::new(Tone::Plain, text)
    }

    pub(crate) fn bright(text: impl Into<String>) -> Self {
        Self::new(Tone::Bright, text)
    }

    pub(crate) fn quiet(text: impl Into<String>) -> Self {
        Self::new(Tone::Quiet, text)
    }

    pub(crate) fn warning(text: impl Into<String>) -> Self {
        Self::new(Tone::Warning, text)
    }

    /// Removes control characters from text that arrived from elsewhere.
    pub(crate) fn sanitized(mut self) -> Self {
        for (_, text) in &mut self.0 {
            text.retain(|ch| !ch.is_control());
        }
        self
    }

    pub(crate) fn add(&mut self, tone: Tone, text: impl Into<String>) {
        self.0.push((tone, text.into()));
    }

    fn between(mut self, width: usize, right: Self) -> Self {
        self.clip(width);
        let pad = width.saturating_sub(self.width());
        self.add(Tone::Plain, " ".repeat(pad));
        self.0.extend(right.0);
        self
    }

    pub(crate) fn width(&self) -> usize {
        self.0.iter().map(|(_, text)| text.width()).sum()
    }

    fn clip(&mut self, width: usize) {
        let mut free = width;
        self.0.retain_mut(|(_, text)| {
            if free == 0 {
                return false;
            }
            let (prefix, used) = prefix(text, free);
            if prefix.len() < text.len() {
                text.truncate(prefix.len());
                free = 0;
            } else {
                free -= used;
            }
            !text.is_empty()
        });
    }
}

fn prefix(text: &str, width: usize) -> (&str, usize) {
    let mut used = 0;
    let mut end = 0;
    for grapheme in text.graphemes(true) {
        let cells = grapheme.width();
        if used + cells > width {
            break;
        }
        used += cells;
        end += grapheme.len();
    }
    (&text[..end], used)
}

fn clean(text: &str) -> String {
    text.chars()
        .filter_map(|ch| match ch {
            '\n' => Some('\n'),
            '\t' => Some(' '),
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => None,
            ch if ch.is_control() => None,
            ch => Some(ch),
        })
        .collect()
}

pub(crate) fn wrap(text: &str, width: usize) -> Vec<String> {
    wrap_rows(text, width, false)
}

fn wrap_rows(text: &str, width: usize, prose: bool) -> Vec<String> {
    let cleaned = clean(text);
    let mut rows = Vec::new();
    for mut row in cleaned.trim_end_matches('\n').split('\n') {
        loop {
            let (slice, _) = prefix(row, width);
            if slice.len() == row.len() {
                rows.push(row.into());
                break;
            }
            if slice.is_empty() {
                let Some(ch) = row.graphemes(true).next() else {
                    break;
                };
                rows.push("·".into());
                row = &row[ch.len()..];
                continue;
            }
            if prose {
                let next = &row[slice.len()..];
                if next.starts_with(char::is_whitespace) {
                    rows.push(slice.trim_end().into());
                    row = next.trim_start();
                    continue;
                }
                if let Some(break_at) = slice
                    .rfind(char::is_whitespace)
                    .filter(|&at| !slice[..at].trim().is_empty())
                {
                    rows.push(slice[..break_at].trim_end().into());
                    row = row[break_at..].trim_start();
                    continue;
                }
            }
            rows.push(slice.into());
            row = &row[slice.len()..];
        }
    }
    rows
}

const SCROLL: &[Action] = &[Action::ScrollUp, Action::ScrollDown];

/// Key hints such as "Tab Response   F3 Details" in this pane's bindings.
/// An action without a key is left out.
fn hints(view: &View, items: &[(&[Action], &str)]) -> String {
    items
        .iter()
        .filter_map(|(actions, text)| {
            let keys: Option<Vec<String>> = actions
                .iter()
                .map(|action| view.keys.label(*action))
                .collect();
            keys.map(|keys| format!("{} {text}", keys.join("/")))
        })
        .collect::<Vec<_>>()
        .join("   ")
}

/// Where an input came from: this pane's terminal or a paired controller.
enum Source {
    Local(Event),
    Remote(Remote),
}

/// A controller pane connected to this session's control socket.
#[derive(Clone, Default, PartialEq, Eq)]
enum ControlPane {
    #[default]
    None,
    Pairing(String),
    Paired,
}

#[derive(Default)]
struct View {
    /// Drawn for a paired controller in another pane, which operates the
    /// instrument only.
    remote: bool,
    control_pane: ControlPane,
    /// The conversation was brought forward because a controller paired.
    conversation_for_remote: bool,
    composing: bool,
    draft: String,
    caret: usize,
    history: VecDeque<String>,
    history_index: Option<usize>,
    history_draft: Option<(String, usize)>,
    gauge_style: GaugeStyle,
    gauge_fill: GaugeFill,
    mechanism: MechanismStyle,
    /// The keys this pane's operator presses for each action.
    keys: Keymap,
    motion: bool,
    /// The appearance as launched, then each look, for the next-look key.
    looks: Vec<(String, Appearance)>,
    look: usize,
    /// The look just chosen, named briefly where the status line is.
    look_shown: Option<(Instant, String)>,
    look_changed: bool,
    instrument_focus: bool,
    provider_view: bool,
    provider_scroll: usize,
    response_view: bool,
    conversation: ConversationRows,
    approval_scroll: usize,
    last_stroke: Option<Instant>,
    pendulum_push: Option<(Instant, f64)>,
    last_key: Option<Instant>,
    exact_keys: bool,
    full_at: Option<Instant>,
    /// The column where a drag across the clockwork's control last turned it.
    crank: Option<u16>,
    /// The pump's handle is down: its key or pointer has not been released.
    /// Set only where the terminal reports releases.
    handle_held: bool,
    /// The pump's key was pressed and its release has not arrived.
    key_down: bool,
    /// The terminal granted release reports but a second press came without
    /// one, as behind some multiplexers. The handle then springs back.
    releases_lost: bool,
    /// F5 was pressed once to switch to this instrument, which would lose
    /// what the current one stores.
    switch_to: Option<(Instant, Kind)>,
    /// Recent pointer positions along the flywheel's drive.
    trail: VecDeque<(Instant, u16)>,
    drive_moved: bool,
    model_change: Option<(Instant, String)>,
    strokes: u64,
    /// Operator actions in this pane by kind, for the event log.
    operations: std::collections::BTreeMap<&'static str, u64>,
}

impl View {
    fn count(&mut self, operation: &'static str) {
        *self.operations.entry(operation).or_default() += 1;
    }
}

impl View {
    fn take_prompt(&mut self) -> String {
        self.history_index = None;
        self.history_draft = None;
        let prompt = std::mem::take(&mut self.draft);
        if self.history.front() != Some(&prompt) {
            self.history.push_front(prompt.clone());
            self.history.truncate(20);
        }
        prompt
    }

    fn recall(&mut self, older: bool) {
        if older {
            let index = self.history_index.map_or(0, |index| index + 1);
            if let Some(prompt) = self.history.get(index) {
                if self.history_index.is_none() {
                    self.history_draft = Some((self.draft.clone(), self.caret));
                }
                self.history_index = Some(index);
                self.draft.clone_from(prompt);
                self.caret = self.draft.len();
            }
        } else if let Some(index) = self.history_index {
            if let Some(newer) = index.checked_sub(1) {
                self.history_index = Some(newer);
                self.draft.clone_from(&self.history[newer]);
                self.caret = self.draft.len();
            } else if let Some((draft, caret)) = self.history_draft.take() {
                self.history_index = None;
                self.draft = draft;
                self.caret = caret;
            }
        }
    }

    fn move_line(&mut self, up: bool) {
        let line = self.draft[..self.caret].rfind('\n').map_or(0, |i| i + 1);
        let column = self.draft[line..self.caret].width();
        let end = self.draft[self.caret..]
            .find('\n')
            .map_or(self.draft.len(), |i| self.caret + i);
        let destination = if up {
            if line == 0 {
                return;
            }
            let previous_end = line - 1;
            let previous = self.draft[..previous_end].rfind('\n').map_or(0, |i| i + 1);
            previous..previous_end
        } else {
            if end == self.draft.len() {
                return;
            }
            let next = end + 1;
            let next_end = self.draft[next..]
                .find('\n')
                .map_or(self.draft.len(), |i| next + i);
            next..next_end
        };
        let start = destination.start;
        self.caret = start + prefix(&self.draft[destination], column).0.len();
    }

    fn insert(&mut self, text: &str) {
        self.draft.insert_str(self.caret, text);
        self.caret += text.len();
        // Inserting a combining character or joiner can join the next glyph.
        if self.caret < self.draft.len() {
            self.caret = self
                .draft
                .grapheme_indices(true)
                .map(|(offset, _)| offset)
                .find(|offset| *offset >= self.caret)
                .unwrap_or(self.draft.len());
        }
    }

    fn previous_grapheme(&self) -> usize {
        self.draft[..self.caret]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next_grapheme(&self) -> usize {
        self.caret
            + self.draft[self.caret..]
                .graphemes(true)
                .next()
                .map_or(0, str::len)
    }
}

/// What the instrument shows besides the deck.
struct Gauge<'a> {
    instrument: &'a Instrument,
    /// The deck's drain rate as a share of the working rate.
    drain: f64,
    /// Motion is allowed; with reduced motion, effects show their end state.
    motion: bool,
    /// Seconds since the session opened, for drawn movement.
    clock: f64,
    /// When a stroke was last accepted, from either pane.
    last_stroke: Option<Instant>,
}

impl Gauge<'_> {
    /// The instrument supplies charge faster than the deck drains it.
    fn net_gain(&self, deck: &Deck) -> bool {
        self.instrument.output_per_second() > 100.0 / deck.tuning().cycle_seconds * self.drain
    }
}

struct Frame {
    lines: Vec<Line>,
    controls: Controls,
}

#[derive(Default)]
struct Controls {
    pump: Option<(usize, usize, usize)>,
    /// The instrument's second control, such as the stove's damper.
    secondary: Option<(usize, usize, usize)>,
    approval: Option<(Value, bool)>,
    /// First column of the conversation, when it is visible.
    conversation_left: Option<u16>,
}

impl Controls {
    /// Identifies where the instrument's controls are drawn, so a click can
    /// be matched to the layout it was aimed at.
    fn layout(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (self.pump, self.secondary).hash(&mut hasher);
        hasher.finish()
    }
}

fn hit(region: Option<(usize, usize, usize)>, row: u16, column: u16) -> bool {
    region.is_some_and(|(at, left, right)| {
        row as usize == at && (left..right).contains(&(column as usize))
    })
}

impl Frame {
    fn new() -> Self {
        Self {
            lines: Vec::new(),
            controls: Controls::default(),
        }
    }
}

fn spring(instrument: &Instrument) -> Option<Line> {
    let Instrument::Clockwork {
        stored_percent,
        output_per_second,
        ..
    } = instrument
    else {
        return None;
    };
    let cells = 8;
    let wound = (instrument.load() * cells as f64).round() as usize;
    let mut line = Line::new(Tone::Quiet, "SPRING  [");
    line.add(Tone::Accent, "■".repeat(wound));
    line.add(Tone::Quiet, format!("{}]", "·".repeat(cells - wound)));
    if *stored_percent > 0.05 && *output_per_second > 0.005 {
        // Stored supply and the time it lasts at the governor's rate.
        let seconds = stored_percent / output_per_second;
        line.add(Tone::Accent, format!("  {stored_percent:.0}"));
        line.add(Tone::Quiet, format!(" · runs {seconds:.0}s"));
    }
    Some(line)
}

fn tank(instrument: &Instrument, drain: f64, width: usize) -> Option<Line> {
    let Instrument::Accumulator {
        stored_percent,
        output_per_second,
        ..
    } = instrument
    else {
        return None;
    };
    let valve = instrument.valve()?;
    let mut readout = Line::default();
    if *stored_percent > 0.05 {
        readout.add(Tone::Accent, format!("  {stored_percent:.0}"));
    }
    if valve != Valve::Shut && *output_per_second > 0.005 {
        readout.add(
            mechanism::outpaces(*output_per_second, drain),
            format!("  +{output_per_second:.1}%/s"),
        );
    } else {
        let state = match valve {
            Valve::Shut => "  shut",
            Valve::Open => "  open",
            Valve::Metered => "  metered",
        };
        readout.add(Tone::Quiet, state);
    }
    let mut line = Line::new(Tone::Quiet, "TANK");
    let cells = width
        .saturating_sub("TANK    []".len() + readout.width())
        .min(8);
    if cells > 0 {
        let filled = ((instrument.load() * cells as f64).round() as usize).min(cells);
        line.add(Tone::Quiet, "    [");
        line.add(Tone::Accent, "▓".repeat(filled));
        line.add(Tone::Quiet, format!("{}]", "·".repeat(cells - filled)));
    }
    line.0.extend(readout.0);
    Some(line)
}

fn firebox(instrument: &Instrument, drain: f64) -> Option<Line> {
    let Instrument::Stove {
        fuel_percent,
        kindling,
        output_per_second,
        ..
    } = instrument
    else {
        return None;
    };
    let logs = fuel_percent / LOG_PERCENT;
    let burning = logs.ceil() as usize;
    let mut cells = String::new();
    for slot in 0..3 {
        let share = (logs - slot as f64).clamp(0.0, 1.0);
        cells.push_str(if slot < burning {
            ["▁", "▃", "▅", "▇", "█"][((share * 4.0).ceil() as usize).min(4)]
        } else if slot < burning + kindling.len() {
            "▒"
        } else {
            "░"
        });
    }
    let mut line = Line::new(Tone::Quiet, "FIREBOX [");
    line.add(Tone::Accent, cells);
    line.add(Tone::Quiet, "]");
    let stored = instrument.stored_percent();
    if stored > 0.05 {
        line.add(Tone::Accent, format!("  {stored:.0}"));
    }
    if *output_per_second > 0.005 {
        line.add(
            mechanism::outpaces(*output_per_second, drain),
            format!("  +{output_per_second:.1}%/s"),
        );
    }
    if (crate::instrument::EMBER_PERCENT..=crate::instrument::EMBERS_BELOW).contains(fuel_percent) {
        line.add(Tone::Accent, "  embers");
    }
    if let Some(wait) = kindling.iter().copied().reduce(f64::min) {
        line.add(Tone::Quiet, format!("  catching {:.0}s", wait.ceil()));
    }
    Some(line)
}

fn flywheel(instrument: &Instrument, motion: bool, drain: f64) -> Option<Line> {
    let Instrument::Flywheel {
        speed,
        turn,
        output_per_second,
        ..
    } = instrument
    else {
        return None;
    };
    let spokes = ["━●━", "╱●╱", "╵●╷", "╲●╲"];
    let spoke = if motion {
        ((turn * 8.0).floor() as usize) % spokes.len()
    } else {
        0
    };
    let mut line = Line::new(Tone::Quiet, "(");
    line.add(Tone::Bright, spokes[spoke]);
    line.add(Tone::Quiet, ")  ");
    let cells = 10;
    let fill = (speed * cells as f64).round() as usize;
    line.add(Tone::Accent, "▮".repeat(fill));
    line.add(Tone::Quiet, "·".repeat(cells - fill));
    if *output_per_second > 0.005 {
        line.add(
            mechanism::outpaces(*output_per_second, drain),
            format!("   +{output_per_second:.1}%/s"),
        );
    }
    Some(line)
}

/// The swing in one line: the bob at its place along a track, then what a
/// push now would do.
fn swing(instrument: &Instrument, motion: bool) -> Option<Line> {
    let Instrument::Pendulum {
        amplitude, phase, ..
    } = instrument
    else {
        return None;
    };
    let cells = 11;
    let (sin, cos) = (phase * std::f64::consts::TAU).sin_cos();
    let bob =
        (((amplitude * sin + 1.0) / 2.0 * (cells - 1) as f64).round() as usize).min(cells - 1);
    // The track marks the bottom of the swing, and an arrow on the bob shows
    // which way it moves: a push adds most as it crosses the middle going
    // right.
    let track = |from: usize, to: usize| -> String {
        (from..to)
            .map(|cell| if cell == cells / 2 { '┊' } else { '·' })
            .collect()
    };
    let mut line = Line::new(Tone::Quiet, "SWING  ");
    let moving = *amplitude > 0.01;
    if motion {
        line.add(Tone::Quiet, track(0, bob));
        if moving && cos < 0.0 {
            line.add(Tone::Bright, "←●");
        } else if moving {
            line.add(Tone::Bright, "●→");
        } else {
            line.add(Tone::Bright, "●");
        }
        line.add(Tone::Quiet, track(bob + 1, cells));
    }
    line.add(Tone::Accent, format!(" {:>3.0}%", amplitude * 100.0));
    match instrument.next_gain() {
        Some(gain) if gain >= 0.5 => line.add(Tone::Accent, format!("  push +{gain:.0}")),
        Some(gain) if gain <= -0.5 => line.add(Tone::Warning, format!("  push −{:.0}", -gain)),
        Some(_) => line.add(Tone::Quiet, "  push ±0"),
        None => line.add(Tone::Quiet, "  widest"),
    }
    Some(line)
}

/// Keep both ends of a native identifier when the pane has room for only
/// one line. The suffix often distinguishes variants of the same model.
fn fit(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    if width <= 1 {
        return "…".repeat(width);
    }
    let (start, used) = prefix(text, (width - 1) / 2);
    let mut end = text.len();
    let mut cells = width - 1 - used;
    for (at, glyph) in text.grapheme_indices(true).rev() {
        let size = glyph.width();
        if size > cells {
            break;
        }
        cells -= size;
        end = at;
    }
    format!("{start}…{}", &text[end..])
}

fn horizontal_meter(
    width: usize,
    charge: f64,
    efforts: &[String],
    active: &str,
    tone: Tone,
    fill_style: GaugeFill,
    show_scale: bool,
) -> Vec<Line> {
    let cells = width.min(60);
    let fill = charge * cells as f64 / 100.0;
    let mut bar = Line::default();
    for cell in 0..cells {
        let level = ((fill - cell as f64) * 8.0).round().clamp(0.0, 8.0) as usize;
        let glyph = if fill_style == GaugeFill::Segments && cell % 5 == 4 {
            " "
        } else if level == 0 {
            "▁"
        } else if fill_style == GaugeFill::Segments {
            "▅"
        } else {
            ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉", "█"][level]
        };
        bar.add(if level > 0 { tone } else { Tone::Quiet }, glyph);
    }
    let mut rows = vec![bar];
    if show_scale && efforts.len() > 1 {
        let mut scale = Line::default();
        for (index, effort) in efforts.iter().enumerate() {
            let column = |index| {
                (effort_threshold(index, efforts.len()) * cells as f64 / 100.0).floor() as usize
            };
            let left = column(index);
            let right = if index + 1 == efforts.len() {
                cells
            } else {
                column(index + 1)
            };
            if right <= left {
                continue;
            }
            let selected = effort == active;
            let label = clean(effort).replace('\n', " ");
            let ink = if selected { tone } else { Tone::Quiet };
            scale.add(Tone::Quiet, " ".repeat(left.saturating_sub(scale.width())));
            scale.add(ink, if selected { "▲" } else { "┬" });
            if label.width() + 3 <= right - left {
                scale.add(ink, format!(" {label}"));
            }
        }
        rows.push(scale);
    }
    rows
}

fn instrument(
    deck: &Deck,
    gauge: &Gauge,
    view: &View,
    width: usize,
    height: usize,
    animate: bool,
) -> Frame {
    let mut frame = Frame::new();
    let state = deck.snapshot();
    let tone = if state.condition == Condition::Available {
        Tone::Charge
    } else {
        Tone::Warning
    };
    let tier = if state.tier_count > 1 {
        format!("  {}/{}", state.tier, state.tier_count)
    } else {
        String::new()
    };
    let model_name = clean(&state.target.model).replace('\n', " ");
    let mut model = Line::new(
        Tone::Bright,
        fit(&model_name, width.saturating_sub(tier.width() + 2)),
    );
    model.add(Tone::Quiet, tier);
    frame.lines.push(model);
    let efforts = &deck.tier().efforts;
    let effort = clean(&state.target.effort).replace('\n', " ");
    let mut charge = Line::new(tone, format!("{:>3}%", state.charge_percent.ceil() as u8));
    charge.add(
        Tone::Plain,
        format!("  {}", fit(&effort, width.saturating_sub(6))),
    );
    if efforts.len() == 1 && charge.width() + 8 <= width {
        charge.add(Tone::Quiet, " · fixed");
    }
    frame.lines.push(charge);

    let art = view.mechanism == MechanismStyle::Drawn;
    let side = if art && width >= mechanism::LARGE_WIDTH + 32 && height >= 11 {
        Some((2, mechanism::LARGE_WIDTH))
    } else if art && width >= mechanism::MIN_WIDTH + 32 && height >= 7 {
        Some((1, mechanism::MIN_WIDTH))
    } else {
        None
    };
    let deck_width = side.map_or(width, |(_, art_width)| (width - art_width - 3).min(39));
    let action = gauge.instrument.action();
    // The key the operator actually presses, which the pump's handle and
    // the clockwork's key decorate.
    let key = view
        .keys
        .label(Action::Operate)
        .unwrap_or_else(|| "·".into())
        .to_uppercase();
    let control = match (gauge.instrument.kind(), animate) {
        (Kind::Pump, true) => format!(" [ {key} ↓ ]   {action} "),
        (Kind::Pump, false) => format!(" [ {key} ↑ ]   {action} "),
        // Equal widths keep the damper where a click on it will land.
        (Kind::Stove, true) => format!(" [ {key} ▼ ] {action} "),
        (Kind::Stove, false) => format!(" [ {key} ▽ ] {action} "),
        (Kind::Accumulator, true) => format!(" [ {key} ▲ ] {action} "),
        (Kind::Accumulator, false) => format!(" [ {key} △ ] {action} "),
        // The cue says whether a push now goes with the swing or against it.
        (Kind::Pendulum, _) => {
            let cue = match gauge.instrument.next_gain() {
                Some(gain) if gain < -0.5 => "◀",
                Some(gain) if gain >= 0.5 => "▶",
                Some(_) => "·",
                None => "■",
            };
            format!(" [ {key} {cue} ]   {action} ")
        }
        (Kind::Flywheel, _) => {
            if deck_width >= 34 {
                format!(" [ {key} ] SPIN   ← drag → ")
            } else {
                format!(" [ {key} ] SPIN ")
            }
        }
        (Kind::Clockwork, _) => {
            // The key turns a quarter with each turn of winding.
            let turns = match gauge.instrument {
                Instrument::Clockwork { turns, .. } => *turns,
                _ => 0,
            };
            let turn = ["◴", "◷", "◶", "◵"][(turns % 4) as usize];
            format!(" [ {key} {turn} ]   {action} ")
        }
    };
    let damper = gauge.instrument.secondary().map(|label| {
        let key = view.keys.label(Action::Secondary);
        format!(
            "[ {} ] {label}",
            key.unwrap_or_else(|| "·".into()).to_uppercase()
        )
    });
    // A secondary control shares the row only when both fit there.
    let damper_below = damper.as_ref().is_some_and(|damper| {
        height >= 7 && (side.is_some() || control.width() + damper.width() > width)
    });
    let available = height.saturating_sub(5 + usize::from(damper_below));
    let inline_art = art && side.is_none() && width >= mechanism::MIN_WIDTH;
    let needed = efforts
        .len()
        .max(if view.gauge_style == GaugeStyle::Vertical {
            4
        } else {
            7
        });
    let want_vertical = view.gauge_style != GaugeStyle::Horizontal && deck_width >= 20;
    let vertical_with = |rows: usize| available.saturating_sub(rows + 2) >= needed;
    let inline_scale =
        if inline_art && width >= mechanism::LARGE_WIDTH && vertical_with(mechanism::LARGE_ROWS) {
            2
        } else {
            1
        };
    let inline_rows = mechanism::ROWS * inline_scale;
    let vertical = want_vertical
        && (vertical_with(if inline_art { inline_rows } else { 0 }) || vertical_with(1));
    let drawn = inline_art
        && if vertical {
            vertical_with(inline_rows)
        } else {
            available > mechanism::ROWS
        };
    let scene = || mechanism::Scene {
        clock: gauge.clock,
        motion: gauge.motion,
        since_stroke: gauge
            .last_stroke
            .map(|stroke| stroke.elapsed().as_secs_f64()),
        drain_per_second: 100.0 / deck.tuning().cycle_seconds * gauge.drain,
        contact: view.crank.is_some() && gauge.instrument.kind() == Kind::Flywheel,
        held: view.handle_held
            && gauge.instrument.kind() == Kind::Pump
            && gauge
                .last_stroke
                .is_some_and(|at| at.elapsed() < HELD_AT_MOST),
    };
    let mechanism: Vec<Line> = if side.is_some() {
        Vec::new()
    } else if drawn {
        mechanism::draw(gauge.instrument, &scene(), inline_scale)
    } else {
        let drain = scene().drain_per_second;
        firebox(gauge.instrument, drain)
            .or_else(|| spring(gauge.instrument))
            .or_else(|| flywheel(gauge.instrument, gauge.motion, drain))
            .or_else(|| tank(gauge.instrument, drain, deck_width))
            .or_else(|| swing(gauge.instrument, gauge.motion))
            .into_iter()
            .collect()
    };
    if vertical {
        let rows = available
            .saturating_sub(2 + mechanism.len())
            .clamp(1, needed.max(25));
        let gauge_width = (deck_width / 3).clamp(6, 16);
        let mut labels = vec![None; rows];
        for (i, label) in efforts.iter().enumerate().filter(|_| efforts.len() > 1) {
            let boundary = effort_threshold(i, efforts.len());
            let row = rows - 1 - (boundary * rows as f64 / 100.0).floor() as usize;
            labels[row] = Some(label);
        }
        let fill = state.charge_percent * rows as f64 / 100.0;
        // Out of charge, the gauge's frame takes the warning colour.
        let edge = if state.condition == Condition::Available {
            Tone::Quiet
        } else {
            Tone::Warning
        };
        frame
            .lines
            .push(Line::new(edge, format!("  ┌{}┐", "─".repeat(gauge_width))));
        for (row, label) in labels.into_iter().enumerate() {
            let units = ((fill - (rows - row - 1) as f64) * 8.0)
                .round()
                .clamp(0.0, 8.0) as usize;
            let mut line = Line::new(edge, "  │");
            if view.gauge_fill == GaugeFill::Segments {
                // A ladder of lit segments, each the lower half of its row
                // and inset from the frame, so a dark gap parts each from
                // the next; a segment lights once it is half full.
                let lit = units >= 4;
                line.add(Tone::Plain, " ");
                line.add(
                    if lit { tone } else { Tone::Quiet },
                    if lit { "▄" } else { "·" }.repeat(gauge_width - 2),
                );
                line.add(Tone::Plain, " ");
            } else {
                let bar = ["░", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"][units];
                line.add(
                    if units == 0 { Tone::Quiet } else { tone },
                    bar.repeat(gauge_width),
                );
            }
            if let Some(label) = label {
                let selected = label == &state.target.effort;
                let ink = if selected { tone } else { Tone::Quiet };
                line.add(ink, if selected { "├─▸ " } else { "├─  " });
                line.add(
                    ink,
                    fit(
                        &clean(label).replace('\n', " "),
                        deck_width.saturating_sub(line.width()),
                    ),
                );
            } else {
                line.add(edge, "│");
            }
            frame.lines.push(line);
        }
        frame
            .lines
            .push(Line::new(edge, format!("  └{}┘", "─".repeat(gauge_width))));
    } else {
        frame.lines.extend(horizontal_meter(
            deck_width,
            state.charge_percent,
            efforts,
            &state.target.effort,
            tone,
            view.gauge_fill,
            available > 1 + mechanism.len(),
        ));
    }
    match state.condition {
        Condition::Critical { seconds_left } => {
            let warning = if state.tier < state.tier_count {
                "DOWNGRADE"
            } else {
                "EXHAUSTION"
            };
            // The countdown pulses once a second, tied to the time left, so it
            // needs no state of its own; reduced motion keeps it steady.
            let pulse = gauge.motion && seconds_left.fract() < 0.5;
            frame.lines.push(Line::new(
                if pulse { Tone::Bright } else { Tone::Warning },
                if deck_width >= 32 {
                    format!("CRITICAL   {warning} IN {seconds_left:.1}s")
                } else {
                    format!("CRITICAL  {seconds_left:.1}s")
                },
            ));
        }
        Condition::Exhausted => frame.lines.push(Line::new(
            Tone::Warning,
            match gauge.instrument.kind() {
                Kind::Pump => "EXHAUSTED   Pump to recover",
                Kind::Stove => "EXHAUSTED   Add a log to recover",
                Kind::Clockwork => "EXHAUSTED   Wind to recover",
                Kind::Flywheel => "EXHAUSTED   Spin to recover",
                Kind::Accumulator => "EXHAUSTED   Charge and open the valve",
                Kind::Pendulum => "EXHAUSTED   Push the swing to recover",
            },
        )),
        Condition::Available => {
            let transition = view
                .model_change
                .as_ref()
                .filter(|(at, _)| at.elapsed() < Duration::from_secs(4));
            let full = view
                .full_at
                .is_some_and(|at| at.elapsed() < Duration::from_millis(900));
            let push = view
                .pendulum_push
                .filter(|(at, _)| at.elapsed() < Duration::from_millis(700));
            let status = if full {
                match gauge.instrument.kind() {
                    Kind::Clockwork => "FULLY WOUND".into(),
                    Kind::Flywheel => "FULL SPEED".into(),
                    Kind::Accumulator => "TANK FULL".into(),
                    Kind::Pendulum => "WIDEST SWING".into(),
                    _ => "FIREBOX FULL".into(),
                }
            } else if let Some((_, gain)) = push {
                if gain >= 0.5 {
                    format!("SWING GAINED  +{gain:.0}")
                } else if gain <= -0.5 {
                    format!("SWING BRAKED  −{:.0}", -gain)
                } else {
                    "SWING HELD".into()
                }
            } else if animate {
                match gauge.instrument.kind() {
                    Kind::Pump => "CHARGING".into(),
                    Kind::Stove => "LOG IN".into(),
                    Kind::Clockwork => "WINDING".into(),
                    Kind::Flywheel => "ACCELERATING".into(),
                    Kind::Accumulator => "PRESSURISING".into(),
                    Kind::Pendulum => "PUSHED".into(),
                }
            } else if let Some((_, text)) = transition {
                text.clone()
            } else if let Some(progress) = state
                .promotion
                .filter(|progress| *progress > 0.0 && state.charge_percent >= PROMOTION_FLOOR)
            {
                format!("PROMOTION  {:.0}%", progress * 100.0)
            } else if gauge.drain == 0.0 && gauge.net_gain(deck) {
                "SUPPLYING · DRAIN PAUSED".into()
            } else if gauge.net_gain(deck) {
                match gauge.instrument.kind() {
                    Kind::Clockwork => "RUNNING".into(),
                    Kind::Flywheel => "GENERATING".into(),
                    Kind::Accumulator => "DISCHARGING".into(),
                    Kind::Pendulum => "SWINGING".into(),
                    _ => "BURNING".into(),
                }
            } else if gauge.drain == 0.0 {
                "DRAIN PAUSED".into()
            } else if gauge.drain < 1.0 {
                format!("IDLE   {:.0}% DRAIN", gauge.drain * 100.0)
            } else {
                "DRAINING".into()
            };
            frame.lines.push(Line::new(
                if push.is_some_and(|(_, gain)| gain <= -0.5) && !full {
                    Tone::Warning
                } else if animate || full || push.is_some() {
                    Tone::Charge
                } else {
                    Tone::Quiet
                },
                status,
            ));
        }
    }
    // A pending switch asks in place of the status line, and never hides a
    // critical or exhausted deck.
    if let Some((_, next)) = view
        .switch_to
        .filter(|(at, _)| at.elapsed() < SWITCH_WINDOW)
    {
        let ask = Line::new(
            Tone::Accent,
            format!(
                "{} AGAIN → {}  · {:.0} stored is lost",
                view.keys
                    .label(Action::NextInstrument)
                    .unwrap_or_else(|| "SWITCH".into())
                    .to_uppercase(),
                next.name().to_uppercase(),
                gauge.instrument.stored_percent()
            ),
        );
        if state.condition == Condition::Available {
            *frame.lines.last_mut().expect("status line") = ask;
        } else {
            frame.lines.push(ask);
        }
    }
    if let Some((_, name)) = view
        .look_shown
        .as_ref()
        .filter(|(at, _)| at.elapsed() < Duration::from_secs(2))
    {
        let shown = Line::new(Tone::Accent, format!("LOOK  {name}"));
        if state.condition == Condition::Available {
            *frame.lines.last_mut().expect("status line") = shown;
        } else {
            frame.lines.push(shown);
        }
    }
    frame.lines.extend(mechanism);
    let control_tone = match gauge.instrument.next_gain() {
        Some(gain) if gauge.instrument.kind() == Kind::Pendulum && gain < -0.5 => Tone::Warning,
        _ => Tone::Charge,
    };
    let mut controls = vec![Line::new(control_tone, control)];
    if let Some(damper) = damper {
        if damper_below {
            controls.push(Line::new(Tone::Accent, damper));
        } else {
            let left = controls[0].width().min(width);
            frame.controls.secondary =
                Some((frame.lines.len(), left, (left + damper.width()).min(width)));
            controls[0].add(Tone::Accent, damper);
        }
    }
    let (row, column, room) = if let Some((scale, art_width)) = side {
        let picture = mechanism::draw(gauge.instrument, &scene(), scale);
        let stack_height = picture.len() + controls.len();
        // Align the shallow instrument with its meter; centre the large
        // mechanism beside the upright column and put its controls below it.
        let top = if vertical {
            2 + frame.lines.len().saturating_sub(2 + stack_height) / 2
        } else {
            2
        };
        let row = top + picture.len();
        let column = deck_width + 3;
        frame
            .lines
            .resize_with(frame.lines.len().max(row + controls.len()), Line::default);
        for (index, line) in picture
            .into_iter()
            .chain(controls.iter().cloned())
            .enumerate()
        {
            let target = &mut frame.lines[top + index];
            *target = std::mem::take(target).between(column, line);
        }
        (row, column, art_width)
    } else {
        let row = frame.lines.len();
        frame.lines.extend(controls.iter().cloned());
        (row, 0, width)
    };
    let primary_width = frame
        .controls
        .secondary
        .map_or(controls[0].width(), |(_, left, _)| left);
    frame.controls.pump = Some((row, column, column + primary_width.min(room)));
    if let Some(line) = controls.get(1) {
        frame.controls.secondary = Some((row + 1, column, column + line.width().min(room)));
    }
    frame
}

fn host_label(agent: &Live, deck: &Deck) -> Line {
    let host = agent.state(deck);
    // A next-model-call host runs the confirmed configuration from its next
    // call. A turn that keeps its model shows the settings it runs on, which
    // that host keeps current as an effort change applies within the turn.
    let turn = match host.applies_at {
        Boundary::NextTurn | Boundary::ModelNextTurn => host.turn_settings.as_ref(),
        Boundary::NextModelCall => None,
    };
    let settings = turn.unwrap_or(&host.confirmed);
    let mut line = Line::new(
        Tone::Bright,
        format!(
            "{}  {} / {}",
            if turn.is_some() { "TURN" } else { "HOST" },
            clean(&settings.model).replace('\n', " "),
            clean(&settings.effort).replace('\n', " ")
        ),
    );
    if host.pending {
        line.add(Tone::Accent, "  ·  pending");
    }
    line
}

fn response(
    frame: &mut Frame,
    agent: &Live,
    deck: &Deck,
    view: &mut View,
    width: usize,
    height: usize,
) {
    frame.controls.conversation_left = Some(0);
    let first_row = frame.lines.len();
    let host = agent.state(deck);
    let state = match host.phase {
        _ if host.activity == Activity::Blocked => "Blocked",
        "configuring" => "Confirming settings",
        "starting" => "Starting turn",
        "running" => "Working",
        _ if host.transition_rejected => "Request rejected",
        _ if agent.ui().turn_result.is_some() => "Finished",
        _ => "Ready",
    };
    frame.lines.push(Line::new(
        if host.activity == Activity::Blocked {
            Tone::Warning
        } else {
            Tone::Quiet
        },
        format!("LIVE · {} · {state}", agent.name()),
    ));
    if host.pending || host.observed_mismatch {
        frame.lines.push(host_label(agent, deck));
    }
    if view.response_view
        && let Some(requested) = &host.requested
        && *requested != host.confirmed
        && *requested != deck.target()
    {
        frame.lines.push(Line::new(
            Tone::Accent,
            format!(
                "REQUESTED  {} / {}",
                clean(&requested.model).replace('\n', " "),
                clean(&requested.effort).replace('\n', " ")
            ),
        ));
    }
    if view.response_view
        && let Some(model) = &host.observed_model
    {
        let label = match host.applies_at {
            Boundary::NextTurn => "Rerouted to",
            Boundary::NextModelCall | Boundary::ModelNextTurn => "Served by",
        };
        frame.lines.push(Line::new(
            Tone::Quiet,
            format!("{label} {}", clean(model).replace('\n', " ")),
        ));
    }
    frame.lines.truncate(first_row + height);
    let heading_rows = frame.lines.len() - first_row;
    let mut footer = Vec::new();
    if let Some(issue) = &host.host_issue
        && host.activity == Activity::Blocked
    {
        footer.extend(
            wrap(&issue.notice(agent.name()), width)
                .into_iter()
                .take(2)
                .map(|row| Line::new(Tone::Warning, row)),
        );
    }
    if !agent.ui().notice.is_empty() && host.activity != Activity::Blocked {
        footer.extend(
            wrap(&agent.ui().notice, width)
                .into_iter()
                .take(3)
                .map(|row| {
                    Line::new(
                        if agent.ui().rejected {
                            Tone::Warning
                        } else {
                            Tone::Accent
                        },
                        row,
                    )
                }),
        );
    }
    if let Some(open) = &agent.ui().resource_request {
        let request = &open.request;
        let label = open.label();
        let repeats = if open.repeats > 0 {
            format!(" ×{}", open.repeats + 1)
        } else {
            String::new()
        };
        let text = format!(
            "{label}{repeats}  {}s · {} · {}",
            open.at.elapsed().as_secs(),
            request.capability,
            request.reason
        );
        footer.extend(
            wrap(&text, width)
                .into_iter()
                .take(4)
                .map(|row| Line::new(Tone::Accent, row)),
        );
    }
    if view.composing {
        let mut marked = view.draft.clone();
        marked.insert(view.caret, '▏');
        let draft = wrap(&marked, width.saturating_sub(2).max(1));
        let caret_row = wrap(
            &marked[..view.caret + '▏'.len_utf8()],
            width.saturating_sub(2).max(1),
        )
        .len()
        .saturating_sub(1);
        // A long draft gets up to a third of the pane.
        let rows = (height / 3).max(3);
        let start = caret_row
            .saturating_sub(rows - 1)
            .min(draft.len().saturating_sub(rows));
        footer.extend(
            draft[start..]
                .iter()
                .take(rows)
                .map(|row| Line::new(Tone::Bright, format!("› {row}"))),
        );
        footer.push(Line::new(Tone::Quiet, "Enter Send   Alt+Enter Line break"));
    } else if agent.ready() {
        footer.push(Line::new(
            Tone::Charge,
            hints(view, &[(&[Action::Compose], "Prompt"), (SCROLL, "Scroll")]),
        ));
    } else {
        footer.push(Line::new(Tone::Quiet, "Esc Interrupt   PgUp/PgDn Scroll"));
    }
    let room = height.saturating_sub(heading_rows);
    let keep_footer = room.min(footer.len());
    let output_rows = room - keep_footer;
    if output_rows > 0 {
        let (rows, newer) = view.conversation.window(agent.ui(), width, output_rows);
        frame.lines.extend(rows.iter().map(|row| row.line.clone()));
        for _ in rows.len()..output_rows {
            frame.lines.push(Line::default());
        }
        if newer > 0
            && let Some(last) = frame.lines.last_mut()
        {
            *last = Line::new(
                Tone::Accent,
                format!(
                    "↓ {newer} newer {}   {}",
                    if newer == 1 { "line" } else { "lines" },
                    hints(view, &[(&[Action::ScrollEnd], "Latest")])
                ),
            );
        }
    }
    // On short views the operator controls and draft take priority.
    let trim = footer.len() - keep_footer;
    frame.lines.extend(footer.into_iter().skip(trim));
}

/// Reuse wrapped text while only the instrument or terminal status changes.
#[derive(Default)]
struct ConversationRows {
    width: usize,
    revision: u64,
    rows: Vec<ConversationRow>,
    height: usize,
    anchor: Option<(usize, usize)>,
}

impl ConversationRows {
    fn window(
        &mut self,
        ui: &crate::session::Session,
        width: usize,
        height: usize,
    ) -> (&[ConversationRow], usize) {
        let (output, revision) = ui.output();
        if self.width != width || self.revision != revision {
            self.rows = conversation(output, ui.turn_start(), width, ui.output_offset());
            self.width = width;
            self.revision = revision;
        }
        self.height = height;
        let len = self.rows.len();
        let end = self.end();
        let newer = len - end;
        let visible = height.saturating_sub(usize::from(newer > 0));
        (&self.rows[end.saturating_sub(visible)..end], newer)
    }

    fn end(&self) -> usize {
        let len = self.rows.len();
        self.anchor.map_or(len, |anchor| {
            self.rows
                .partition_point(|row| row.position <= anchor)
                .max(self.height.saturating_sub(1).max(1).min(len))
        })
    }

    fn scroll(&mut self, by: isize) {
        let end = self.end().saturating_add_signed(by);
        let first = self.height.saturating_sub(1).max(1);
        self.anchor = if end >= self.rows.len() {
            None
        } else {
            self.rows.get(end.max(first) - 1).map(|row| row.position)
        };
    }
}

struct ConversationRow {
    /// Stable byte offset of the source line, followed by its wrapped row.
    position: (usize, usize),
    line: Line,
}

/// The conversation as display rows: earlier turns dimmed, the current
/// turn in full, the operator's prompts bright, tool lines quiet and
/// fenced code set off with a bar and left unwrapped where it fits.
fn conversation(
    output: &str,
    turn_start: usize,
    width: usize,
    offset: usize,
) -> Vec<ConversationRow> {
    use crate::session::{APPROVED_MARK, DECLINED_MARK, END_MARK, PROMPT_MARK, TOOL_MARK};
    let mut split = turn_start.min(output.len());
    while !output.is_char_boundary(split) {
        split -= 1;
    }
    let mut rows = Vec::new();
    for (text, current, start) in [
        (&output[..split], false, 0),
        (&output[split..], true, split),
    ] {
        let mut code = false;
        let mut position = offset + start;
        for entry in text.split_inclusive('\n') {
            let line = entry.strip_suffix('\n').unwrap_or(entry);
            let fence = line.trim_start().starts_with("```");
            let (tone, prefix, body) = if fence {
                code = !code;
                (Tone::Quiet, "", line)
            } else if code {
                (Tone::Plain, "│ ", line)
            } else if let Some(body) = line.strip_prefix(PROMPT_MARK) {
                (Tone::Bright, PROMPT_MARK, body)
            } else if let Some(body) = line.strip_prefix(TOOL_MARK) {
                (Tone::Quiet, TOOL_MARK, body)
            } else if let Some(body) = line.strip_prefix(APPROVED_MARK) {
                (Tone::Quiet, APPROVED_MARK, body)
            } else if let Some(body) = line.strip_prefix(DECLINED_MARK) {
                (Tone::Warning, DECLINED_MARK, body)
            } else if let Some(body) = line.strip_prefix(END_MARK) {
                (Tone::Warning, END_MARK, body)
            } else {
                (Tone::Plain, "", line)
            };
            let tone = if current { tone } else { Tone::Quiet };
            let room = width.saturating_sub(prefix.width()).max(1);
            let prose = !code && !fence && matches!(prefix, "" | PROMPT_MARK);
            for (index, row) in wrap_rows(body, room, prose).into_iter().enumerate() {
                let lead = if index == 0 || code || prefix.is_empty() {
                    prefix
                } else {
                    "  "
                };
                let mut line = Line::new(if code { Tone::Quiet } else { tone }, lead);
                line.add(tone, row);
                rows.push(ConversationRow {
                    position: (position, index),
                    line,
                });
            }
            position += entry.len();
        }
    }
    rows
}

fn approval(
    frame: &mut Frame,
    agent: &Live,
    deck: &Deck,
    view: &View,
    width: usize,
    height: usize,
) {
    let Some(approval) = agent.ui().approvals.front() else {
        return;
    };
    let resource = deck.snapshot();
    let (tone, status) = match resource.condition {
        Condition::Available => (
            Tone::Charge,
            format!("{:.0}%", resource.charge_percent.ceil()),
        ),
        Condition::Critical { seconds_left } => {
            (Tone::Warning, format!("CRITICAL {seconds_left:.1}s"))
        }
        Condition::Exhausted => (Tone::Warning, "EXHAUSTED".into()),
    };
    let mut title = Line::new(Tone::Accent, format!("{} APPROVAL", agent.name()));
    title.add(tone, format!("  ·  {status}"));
    frame.lines.push(title);
    let rows = wrap(&approval.description, width);
    let room = height.saturating_sub(3);
    let start = view.approval_scroll.min(rows.len().saturating_sub(room));
    let end = (start + room).min(rows.len());
    let can_accept = room > 0 && end == rows.len() && approval.can_accept && width >= 26;
    frame.controls.approval = Some((approval.id.clone(), can_accept));
    for row in &rows[start..end] {
        frame.lines.push(Line::new(Tone::Plain, row));
    }
    if can_accept {
        frame.lines.push(Line::new(
            Tone::Accent,
            hints(
                view,
                &[
                    (&[Action::Approve], "Approve once"),
                    (&[Action::Decline], "Decline"),
                ],
            ),
        ));
    } else {
        frame.lines.push(Line::new(
            Tone::Quiet,
            hints(view, &[(SCROLL, "Review"), (&[Action::Decline], "Decline")]),
        ));
    }
    if !agent.ui().notice.is_empty() {
        frame.lines.push(Line::new(
            Tone::Quiet,
            wrap(&agent.ui().notice, width).remove(0),
        ));
    }
}

fn layout(
    deck: &Deck,
    gauge: &Gauge,
    agent: Option<&Live>,
    view: &mut View,
    size: (u16, u16),
    animate: bool,
) -> Frame {
    let mut frame = Frame::new();
    let width = size.0.saturating_sub(1) as usize;
    let height = size.1 as usize;
    if width == 0 || height == 0 {
        return frame;
    }
    if width < 18 || height < 7 {
        let state = deck.snapshot();
        frame.lines.push(Line::new(
            Tone::Bright,
            format!(
                "{} {:>3.0}% {}",
                if agent.is_some() { "LIVE" } else { "SIM" },
                state.charge_percent,
                clean(&state.target.model).replace('\n', " ")
            ),
        ));
        let (tone, status) = match state.condition {
            Condition::Critical { seconds_left } => {
                (Tone::Warning, format!("CRITICAL {seconds_left:.1}s"))
            }
            Condition::Exhausted => (Tone::Warning, "EXHAUSTED".into()),
            Condition::Available => (
                Tone::Charge,
                hints(
                    view,
                    &[(
                        &[Action::Operate],
                        match gauge.instrument.kind() {
                            Kind::Pump => "Pump",
                            Kind::Stove => "Log",
                            Kind::Clockwork => "Wind",
                            Kind::Flywheel => "Spin",
                            Kind::Accumulator => "Charge",
                            Kind::Pendulum => "Push",
                        },
                    )],
                ),
            ),
        };
        if let Some(agent) = agent {
            let host = agent.state(deck);
            let mut flags = Vec::new();
            if !agent.ui().approvals.is_empty() {
                flags.push("Approval");
            }
            if host.activity == Activity::Blocked {
                flags.push("Blocked");
            }
            if host.pending {
                flags.push("Pending");
            }
            if agent
                .ui()
                .resource_request
                .as_ref()
                .is_some_and(|request| request.confirmed_at.is_none())
            {
                flags.push("Request");
            }
            if !flags.is_empty() {
                frame
                    .lines
                    .push(Line::new(Tone::Warning, flags.join(" · ")));
            }
        }
        frame.lines.push(Line::new(tone, status));
        if let Some(valve) = gauge.instrument.valve() {
            frame.lines.push(Line::new(
                Tone::Quiet,
                hints(view, &[(&[Action::Secondary], valve.label())]),
            ));
        }
    } else {
        let room = height - 1;
        let side_by_side = agent.is_some() && !view.instrument_focus && width >= 86;
        if let Some(agent) = agent.filter(|agent| !view.remote && !agent.ui().approvals.is_empty())
        {
            approval(&mut frame, agent, deck, view, width, room);
        } else if let Some(agent) = agent.filter(|_| view.provider_view) {
            frame
                .lines
                .push(Line::new(Tone::Bright, "Provider details"));
            let charge = deck.snapshot();
            let (tone, status) = match charge.condition {
                Condition::Available => (
                    Tone::Charge,
                    format!("Deck  {:.0}% charge", charge.charge_percent.ceil()),
                ),
                Condition::Critical { seconds_left } => {
                    (Tone::Warning, format!("Deck  CRITICAL {seconds_left:.1}s"))
                }
                Condition::Exhausted => (Tone::Warning, "Deck  EXHAUSTED".into()),
            };
            frame.lines.push(Line::new(tone, status));
            let details: Vec<Line> = agent
                .provider_details()
                .iter()
                .flat_map(|line| wrap(line, width))
                .map(|line| Line::new(Tone::Plain, line))
                .collect();
            let visible = room.saturating_sub(2);
            let start = view
                .provider_scroll
                .min(details.len().saturating_sub(visible));
            frame
                .lines
                .extend(details.into_iter().skip(start).take(visible));
        } else if let Some(agent) =
            agent.filter(|_| view.response_view || (view.composing && !side_by_side))
        {
            let snapshot = deck.snapshot();
            let tone = if snapshot.condition == Condition::Available {
                Tone::Charge
            } else {
                Tone::Warning
            };
            let condition = match snapshot.condition {
                Condition::Available => format!("{:>3.0}%", snapshot.charge_percent.ceil()),
                Condition::Critical { seconds_left } => format!("CRITICAL {seconds_left:.1}s"),
                Condition::Exhausted => "EXHAUSTED".into(),
            };
            frame.lines.push(Line::new(
                tone,
                format!(
                    "{condition}  {} / {}",
                    clean(&snapshot.target.model).replace('\n', " "),
                    clean(&snapshot.target.effort).replace('\n', " ")
                ),
            ));
            response(&mut frame, agent, deck, view, width, room - 1);
        } else {
            let instrument_width = if side_by_side {
                (width * 45 / 100).clamp(37, 88).min(width - 43)
            } else {
                width
            };
            let reserve = if agent.is_some() && !side_by_side {
                if view.instrument_focus {
                    let mechanism_rows = match gauge.instrument.kind() {
                        Kind::Pump => 5,
                        Kind::Stove if width < 36 => 7,
                        _ => 6,
                    };
                    // A short pane gives the gauge the rows; two status rows
                    // still show every condition, condensed into one line.
                    let status_rows = if room < 20 { 2 } else { 4 };
                    room.saturating_sub(mechanism_rows).min(status_rows)
                } else if room >= 21 {
                    7
                } else if room >= 12 {
                    5
                } else {
                    2
                }
            } else {
                0
            };
            let mut instrument =
                instrument(deck, gauge, view, instrument_width, room - reserve, animate);
            if agent.is_some_and(|agent| agent.state(deck).pending) {
                let mut target = Line::new(Tone::Accent, "→ ");
                target.0.append(&mut instrument.lines[0].0);
                instrument.lines[0] = target;
            }
            frame.controls.pump = instrument.controls.pump;
            frame.controls.secondary = instrument.controls.secondary;
            if side_by_side {
                let mut right = Frame::new();
                response(
                    &mut right,
                    agent.expect("split view requires a live agent"),
                    deck,
                    view,
                    width - instrument_width - 3,
                    room,
                );
                frame.controls.conversation_left = Some((instrument_width + 3) as u16);
                let mut left = instrument.lines.into_iter();
                let mut right = right.lines.into_iter();
                for _ in 0..room {
                    let mut line = left.next().unwrap_or_default();
                    line = line.between(instrument_width, Line::new(Tone::Quiet, "│  "));
                    line.0.extend(right.next().unwrap_or_default().0);
                    frame.lines.push(line);
                }
            } else {
                let rows = instrument.lines.len();
                frame.lines.extend(instrument.lines);
                if let Some(agent) = agent {
                    let available = room.saturating_sub(rows);
                    if available > 0 && view.instrument_focus {
                        let host = agent.state(deck);
                        let blocked = host.activity == Activity::Blocked;
                        let request = agent.ui().resource_request.as_ref();
                        let approval = view.remote && !agent.ui().approvals.is_empty();
                        if available <= 2
                            && (blocked || host.pending || request.is_some() || approval)
                        {
                            let mut flags = Line::default();
                            if approval {
                                flags.add(Tone::Warning, "Approval  ");
                            }
                            if blocked {
                                flags.add(Tone::Warning, "Blocked  ");
                            }
                            if host.pending {
                                flags.add(Tone::Accent, "Pending  ");
                            }
                            if request.is_some() {
                                flags.add(Tone::Accent, "Request");
                            }
                            frame.lines.push(flags);
                        } else {
                            let phase = if blocked { "Blocked" } else { host.phase };
                            frame.lines.push(Line::new(
                                Tone::Quiet,
                                format!("LIVE · {} · {phase}", agent.name()),
                            ));
                        }
                        if available > 1 {
                            if approval {
                                frame.lines.push(Line::new(
                                    Tone::Warning,
                                    "APPROVAL  waiting in the AED pane",
                                ));
                            }
                            if let Some(issue) = &host.host_issue {
                                frame
                                    .lines
                                    .push(Line::new(Tone::Warning, issue.notice(agent.name())));
                            }
                            if let Some(request) = request {
                                let text = format!(
                                    "{}  {} · {}",
                                    request.label(),
                                    clean(&request.request.capability),
                                    clean(&request.request.reason),
                                );
                                let space = (height - 1).saturating_sub(frame.lines.len());
                                frame.lines.extend(
                                    wrap(&text, width)
                                        .into_iter()
                                        .take(space)
                                        .map(|row| Line::new(Tone::Accent, row)),
                                );
                            }
                            if host.pending {
                                frame.lines.push(host_label(agent, deck));
                            }
                        }
                    } else if available > 0 {
                        response(&mut frame, agent, deck, view, width, available);
                    }
                }
            }
        }
        if agent.is_some() {
            frame.lines.resize_with(height - 1, Line::default);
        } else {
            frame.lines.truncate(height - 1);
            if frame.lines.len() < height - 1 {
                frame.lines.push(Line::default());
            }
        }
        // While typing, only an instrument key that types nothing supplies.
        let supply = view
            .keys
            .composing_label(Action::Operate)
            .map_or(String::new(), |key| format!("{key} Supply   "));
        let mut shortcuts = if view.remote {
            // Esc and Q are the controller's own way out.
            let detach = hints(view, &[(&[Action::Quit], "Detach")]);
            let detach = if detach.is_empty() {
                "Ctrl+C Detach".to_owned()
            } else {
                detach
            };
            let switch = hints(view, &[(&[Action::NextInstrument], "Switch")]);
            format!("{switch}   {detach}").trim_start().to_owned()
        } else if agent.is_some() {
            if frame.controls.approval.is_some() {
                hints(
                    view,
                    &[(&[Action::Interrupt], "Interrupt"), (SCROLL, "Scroll")],
                )
            } else if view.provider_view && !view.composing {
                hints(
                    view,
                    &[
                        (&[Action::Details], "Back"),
                        (&[Action::Refresh], "Refresh"),
                        (SCROLL, "Scroll"),
                    ],
                )
            } else if view.composing {
                format!("Esc Back   {supply}Ctrl+C Quit")
            } else if view.response_view {
                let gauge = hints(view, &[(&[Action::Conversation], "Gauge")]);
                format!("{gauge}   {supply}Ctrl+C Quit")
                    .trim_start()
                    .to_owned()
            } else {
                hints(
                    view,
                    &[
                        (&[Action::Conversation], "Response"),
                        (&[Action::Details], "Details"),
                        (&[Action::Focus], "View"),
                    ],
                )
            }
        } else {
            hints(
                view,
                &[
                    (&[Action::NextInstrument], "Switch"),
                    (&[Action::Quit], "Quit"),
                    (&[Action::NextLook], "Look"),
                ],
            )
        };
        if agent.is_some() && (!view.composing && !view.provider_view) {
            let look = hints(view, &[(&[Action::NextLook], "Look")]);
            if !look.is_empty() && shortcuts.width() + 3 + look.width() <= width {
                shortcuts.push_str("   ");
                shortcuts.push_str(&look);
            }
        }
        frame.lines.push(match &view.control_pane {
            ControlPane::Pairing(code) => Line::new(
                Tone::Accent,
                format!("Pairing code {code} for another pane"),
            ),
            ControlPane::Paired => {
                let mut line = Line::new(Tone::Quiet, shortcuts);
                line.add(Tone::Charge, "   ◇ remote");
                line
            }
            ControlPane::None => Line::new(Tone::Quiet, shortcuts),
        });
    }
    frame.lines.truncate(height);
    for line in &mut frame.lines {
        line.clip(width);
    }
    frame
}

/// Where a demo spent its time, printed when it closes so a person can
/// compare their own operation of each instrument. Each frame's interval
/// counts toward the target and condition the deck held as it began.
#[derive(Default)]
struct Tally {
    last: Option<(Instant, Capability, Condition)>,
    held: Vec<(Capability, f64)>,
    critical: f64,
    exhausted: f64,
    seconds: f64,
    instruments: Vec<&'static str>,
}

impl Tally {
    fn sample(&mut self, deck: &Deck, instrument: &Instrument, now: Instant) {
        if let Some((at, target, condition)) = self.last.take() {
            let span = now.saturating_duration_since(at).as_secs_f64();
            self.seconds += span;
            match condition {
                Condition::Available => {}
                Condition::Critical { .. } => self.critical += span,
                Condition::Exhausted => self.exhausted += span,
            }
            match self.held.iter_mut().find(|(held, _)| *held == target) {
                Some((_, seconds)) => *seconds += span,
                None => self.held.push((target, span)),
            }
        }
        if self.instruments.last() != Some(&instrument.name()) {
            self.instruments.push(instrument.name());
        }
        let snapshot = deck.snapshot();
        self.last = Some((now, snapshot.target, snapshot.condition));
    }

    fn summary(&self, deck: &Deck, actions: u64) -> String {
        let clock = |seconds: f64| {
            let whole = seconds.round() as u64;
            format!("{}:{:02}", whole / 60, whole % 60)
        };
        let names: Vec<String> = self
            .instruments
            .iter()
            .map(|name| name[..1].to_owned() + &name[1..].to_ascii_lowercase())
            .collect();
        let mut text = format!(
            "{} for {} · {actions} operator action{} · {} critical",
            names.join(", then "),
            clock(self.seconds),
            if actions == 1 { "" } else { "s" },
            clock(self.critical),
        );
        if self.exhausted > 0.0 {
            text += &format!(" · {} exhausted", clock(self.exhausted));
        }
        let width = deck.tiers().iter().map(|tier| tier.model.len()).max();
        for tier in deck.tiers() {
            let shares: Vec<String> = tier
                .efforts
                .iter()
                .rev()
                .filter_map(|effort| {
                    let (_, seconds) = self
                        .held
                        .iter()
                        .find(|(held, _)| held.model == tier.model && &held.effort == effort)?;
                    let percent = 100.0 * seconds / self.seconds.max(f64::EPSILON);
                    (percent >= 0.5).then(|| format!("{effort} {percent:.0}%"))
                })
                .collect();
            if !shares.is_empty() {
                text += &format!(
                    "\n  {:<width$}  {}",
                    tier.model,
                    shares.join(" · "),
                    width = width.unwrap_or(0)
                );
            }
        }
        text
    }
}

struct Recording {
    file: crate::writer::Log,
    /// While closing, lines wait for room until then instead of joining a gap.
    ending: Option<Instant>,
    start: Instant,
    last: Value,
    /// The charge on the last line written.
    last_charge: f64,
}

/// The event log's schema. A reader rejects a higher one; a log without a
/// header line is schema 0.
const EVENT_SCHEMA: u32 = 1;
/// Charge, in points, that moves before the log records it.
const CHARGE_STEP: f64 = 1.0;

impl Recording {
    /// The first line: what was run, so a log can be read on its own later.
    fn header(
        &mut self,
        deck: &Deck,
        instrument: &Instrument,
        agent: Option<&Live>,
        idle_drain: f64,
        options: &Options,
    ) -> Result<()> {
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_millis());
        let mut line = serde_json::to_vec(&json!({
            "event": "run",
            "schema": EVENT_SCHEMA,
            "aed_version": env!("CARGO_PKG_VERSION"),
            "started_unix_ms": started,
            "mode": agent.map_or("simulation", |agent| agent.state(deck).host),
            "tiers": deck.tiers(),
            "tuning": deck.tuning(),
            "idle_drain": idle_drain,
            "instrument": instrument.name(),
            "label": options.label,
        }))?;
        line.push(b'\n');
        self.file.write(line)?;
        Ok(())
    }

    /// `strokes` counts operator actions in this pane and in a paired one.
    /// Strokes count accepted operator actions in this pane and a paired
    /// one; operations name each kind of action per pane, since a stroke, a
    /// swipe and a switch are not the same effort.
    fn sample(
        deck: &Deck,
        gauge: &Gauge,
        agent: Option<&Live>,
        (here, paired): (&View, &View),
    ) -> (f64, Value) {
        let (local, remote) = (here.strokes, paired.strokes);
        let snapshot = deck.snapshot();
        let phase = match snapshot.condition {
            Condition::Available => "available",
            Condition::Critical { .. } => "critical",
            Condition::Exhausted => "exhausted",
        };
        let state = json!({
            "mode": agent.map_or("simulation", |agent| agent.state(deck).host),
            "target":snapshot.target, "phase":phase, "strokes":local + remote,
            "remote_strokes":remote,
            "operations":{"local":here.operations, "remote":paired.operations},
            "promotion":snapshot.promotion, "drain":gauge.drain,
            "instrument":gauge.instrument.name(), "instrument_load":gauge.instrument.load(),
            "agent":agent.map(|agent| json!({
                "state":agent.state(deck), "turn_result":agent.ui().turn_result,
                "usage_latest":agent.ui().usage_latest, "usage_total":agent.ui().usage_total,
                "resource_request":agent.ui().request_status(),
                "resource_request_count":agent.ui().resource_requests,
                "status_read_count":agent.ui().status_reads,
            }))
        });
        (snapshot.charge_percent, state)
    }

    /// Writes the session's end, which waits for room in the queue, and
    /// then the rest of the log, until `deadline`.
    fn finish(
        mut self,
        sample: (f64, Value),
        elapsed_ms: u128,
        exit: i32,
        deadline: Instant,
    ) -> Result<()> {
        self.ending = Some(deadline);
        self.write(sample, elapsed_ms, Some(exit))?;
        self.file.finish(deadline)
    }

    fn write(
        &mut self,
        (charge, state): (f64, Value),
        elapsed_ms: u128,
        exit: Option<i32>,
    ) -> Result<()> {
        // Charge also moves between changes of state, as the deck drains or
        // an instrument supplies; a line whenever it has moved a point keeps
        // a reader's time-weighted charge within a point of the deck's.
        let moved = (charge - self.last_charge).abs() >= CHARGE_STEP;
        if exit.is_some() || state != self.last || moved {
            let event = if exit.is_some() {
                "session_end"
            } else if self.last.is_null() {
                "session_start"
            } else if state != self.last {
                "state_changed"
            } else {
                "charge"
            };
            let mut row = json!({
                "event":event,
                "elapsed_ms": elapsed_ms,
                "charge_percent":charge,
                "state":state
            });
            if let Some(code) = exit {
                row["exit_code"] = json!(code);
            }
            let mut line = serde_json::to_vec(&row)?;
            line.push(b'\n');
            match self.ending {
                Some(deadline) => self.file.write_waiting(line, deadline)?,
                None => self.file.write(line)?,
            }
            self.last = state;
            self.last_charge = charge;
        }
        Ok(())
    }
}

pub fn run(
    mut deck: Deck,
    agent: Option<Box<Live>>,
    mut options: Options,
    log: Option<File>,
    signals: &Signals,
) -> Result<i32> {
    let mut keeper = Keeper::new(options.lock.take(), options.environment.clone())?;
    let mut agent = agent;
    if let Some(code) = signals.exit_code() {
        return Ok(code);
    }
    let mut screen = Screen::open(options.mouse, &options.appearance)?;
    let kind = options.instrument.unwrap_or(Kind::Pump);
    // A resumed instrument keeps its fuel or spring; another one starts empty.
    let mut instrument = match options.instrument_state.clone() {
        Some(state) if state.kind() == kind => state,
        _ => Instrument::new(kind, deck.tuning()),
    };
    if let (Some(state), Some(agent)) = (&options.instrument_state, agent.as_deref_mut())
        && state.kind() != kind
        && state.load() > 0.0
    {
        agent.ui_mut().notice = format!(
            "Switched instruments. The {}'s stored supply was cleared and the {} starts empty.",
            state.name().to_ascii_lowercase(),
            instrument.name().to_ascii_lowercase()
        );
    }
    let idle_drain = options
        .idle_drain_percent
        .unwrap_or(crate::DEFAULT_IDLE_DRAIN)
        / 100.0;
    let mut view = View {
        exact_keys: screen.exact_keys,
        gauge_style: options.appearance.gauge,
        gauge_fill: options.appearance.gauge_fill,
        mechanism: options.appearance.mechanism,
        keys: Keymap::new(&options.keys)?,
        motion: matches!(options.appearance.motion, Motion::Normal),
        looks: std::iter::once(("as launched".to_owned(), options.appearance.clone()))
            .chain(options.looks.iter().cloned())
            .collect(),
        instrument_focus: options.appearance.view == crate::config::View::Instrument,
        ..View::default()
    };
    // A paired controller pane gets its own view of the same instrument.
    let mut remote = View::default();
    let mut remote_controls = Controls::default();
    let mut control: Option<crate::control::Server> = None;
    let mut control_tried = false;
    let mut remote_motion = view.motion;
    let start = Instant::now();
    let mut clock = start;
    let mut recording = log
        .map(|file| {
            let mut recording = Recording {
                file: crate::writer::Log::new(file),
                ending: None,
                start,
                last: Value::Null,
                last_charge: f64::NAN,
            };
            recording.header(&deck, &instrument, agent.as_deref(), idle_drain, &options)?;
            Ok::<_, anyhow::Error>(recording)
        })
        .transpose()?;
    let mut events: Vec<(Event, Instant)> = Vec::new();
    let mut rejoin = crate::input::Rejoin::new();
    let mut approval_id = None;
    let mut controls = Controls::default();
    let mut last_model = deck.tier().model.clone();
    let mut tally = Tally::default();
    let drain_for = |agent: Option<&Live>| match agent.map(Agent::activity) {
        Some(Activity::Waiting) => idle_drain,
        Some(Activity::Blocked) => 0.0,
        _ => 1.0,
    };
    let result = (|| -> Result<i32> {
        let code = loop {
            if let Some(code) = signals.exit_code() {
                break code;
            }
            let now = Instant::now();
            tally.sample(&deck, &instrument, now);
            let mut inputs: Vec<(Source, Instant)> = events
                .drain(..)
                .map(|(input, at)| (Source::Local(input), at))
                .collect();
            if let Some(server) = &mut control {
                let paired = server.poll(now);
                inputs.extend(
                    paired
                        .into_iter()
                        .map(|(input, at)| (Source::Remote(input), at)),
                );
                inputs.sort_by_key(|(_, at)| *at);
                let pane = match server.status() {
                    crate::control::Status::Idle => ControlPane::None,
                    crate::control::Status::Pairing(code) => ControlPane::Pairing(code.into()),
                    crate::control::Status::Paired => ControlPane::Paired,
                };
                let paired = pane == ControlPane::Paired;
                if paired && view.control_pane != ControlPane::Paired {
                    remote = View {
                        remote: true,
                        instrument_focus: true,
                        gauge_style: view.gauge_style,
                        gauge_fill: view.gauge_fill,
                        mechanism: view.mechanism,
                        strokes: remote.strokes,
                        ..View::default()
                    };
                    remote_motion = view.motion;
                    remote_controls = Controls::default();
                    // The instrument now has a pane of its own; this one
                    // follows the conversation until Tab brings it back.
                    if agent.is_some() && !view.response_view {
                        view.response_view = true;
                        view.conversation_for_remote = true;
                    }
                } else if !paired && view.control_pane == ControlPane::Paired {
                    if view.conversation_for_remote {
                        view.response_view = false;
                    }
                    view.conversation_for_remote = false;
                }
                view.control_pane = pane;
                if let Some(preferences) = server.take_preferences() {
                    remote.gauge_style = preferences.gauge.unwrap_or(remote.gauge_style);
                    remote.gauge_fill = preferences.fill.unwrap_or(remote.gauge_fill);
                    remote.mechanism = preferences.mechanism.unwrap_or(remote.mechanism);
                    if let Some(name) = preferences.look {
                        remote.look_shown = Some((now, name));
                    }
                    // Only for hints: the controller maps its own keys.
                    if let Ok(keys) = Keymap::new(&preferences.keys) {
                        remote.keys = keys;
                    }
                    if let Some(motion) = preferences.motion {
                        remote_motion = matches!(motion, Motion::Normal);
                    }
                }
            }
            // Use the previous host activity for the elapsed interval.
            // The host's newly received state applies from this sample onward.
            let drain = drain_for(agent.as_deref());
            let first = inputs.first().map_or(now, |(_, at)| (*at).max(clock));
            crate::instrument::advance(
                &mut deck,
                &mut instrument,
                first.saturating_duration_since(clock),
                drain,
            );
            clock = first;
            if let Some(agent) = &mut agent {
                agent.poll(&deck)?;
                if agent.ui().resource_request.is_some() {
                    let host = agent.state(&deck);
                    agent.ui_mut().track_request(&deck, &host);
                }
                keeper.lock_session(&deck, agent.as_ref())?;
                keeper.keep(&deck, &instrument, idle_drain, agent.as_mut(), false);
                if let Some(server) = &mut control {
                    server.set_recorded(agent.state(&deck).native_id.is_some());
                }
                if !control_tried && keeper.lock.is_some() {
                    control_tried = true;
                    let host = agent.state(&deck).host;
                    let description = json!({
                        "cwd": keeper.cwd,
                        "environment": keeper.environment,
                        "instrument": instrument.name().to_ascii_lowercase(),
                    });
                    match crate::control::Server::bind(host, agent.session_id(), description) {
                        Ok(server) => control = Some(server),
                        Err(error) => {
                            agent.ui_mut().notice =
                                format!("Another pane cannot operate this instrument. {error:#}")
                        }
                    }
                }
                if let Some(draft) = agent.ui_mut().restored_prompt.take() {
                    view.draft = draft;
                    view.caret = view.draft.len();
                    view.history_index = None;
                    view.history_draft = None;
                    view.composing = true;
                }
                let id = agent
                    .ui()
                    .approvals
                    .front()
                    .map(|approval| approval.id.clone());
                if id != approval_id {
                    view.approval_scroll = 0;
                    approval_id = id;
                }
            }
            let size = terminal::size()?;
            if size != screen.size {
                controls = Controls::default();
            }
            let mut quit = None;
            for (input, at) in inputs {
                // A controller's input can be stamped before the last sample.
                let at = at.max(clock);
                crate::instrument::advance(
                    &mut deck,
                    &mut instrument,
                    at.saturating_duration_since(clock),
                    drain,
                );
                clock = at;
                let kind = instrument.kind();
                let input = match input {
                    Source::Local(input) => input,
                    Source::Remote(input) => {
                        dispatch_remote(
                            input,
                            at,
                            &mut deck,
                            &mut instrument,
                            &mut remote,
                            &remote_controls,
                        );
                        release_on_switch(kind, &instrument, &mut view, &mut remote);
                        continue;
                    }
                };
                if let Some(code) = dispatch(
                    input,
                    at,
                    &mut deck,
                    &mut instrument,
                    &mut agent,
                    &mut view,
                    &controls,
                )? {
                    quit = Some(code);
                    break;
                }
                release_on_switch(kind, &instrument, &mut view, &mut remote);
            }
            if let Some(code) = quit {
                break code;
            }
            crate::instrument::advance(
                &mut deck,
                &mut instrument,
                now.saturating_duration_since(clock),
                drain,
            );
            clock = now;
            if last_model != deck.tier().model {
                let next = &deck.tier().model;
                let transition =
                    format!("{} → {}", clean(&last_model), clean(next)).replace('\n', " ");
                view.model_change = Some((now, transition));
                last_model.clone_from(next);
            }
            let gauge = Gauge {
                instrument: &instrument,
                drain: drain_for(agent.as_deref()),
                motion: view.motion,
                clock: now.saturating_duration_since(start).as_secs_f64(),
                last_stroke: view.last_stroke.max(remote.last_stroke),
            };
            if let Some(recording) = &mut recording {
                recording.write(
                    Recording::sample(&deck, &gauge, agent.as_deref(), (&view, &remote)),
                    recording.start.elapsed().as_millis(),
                    None,
                )?;
            }
            if view.look_changed {
                screen.set_appearance(&view.looks[view.look].1);
                view.look_changed = false;
            }
            let animate = view.motion
                && view
                    .last_stroke
                    .is_some_and(|stroke| stroke.elapsed() < Duration::from_millis(165));
            let frame = layout(&deck, &gauge, agent.as_deref(), &mut view, size, animate);
            screen.draw(size, frame.lines)?;
            controls = frame.controls;
            if let Some(server) = &mut control
                && let Some((remote_size, exact_keys)) = server.viewport()
            {
                remote.exact_keys = exact_keys;
                remote.model_change.clone_from(&view.model_change);
                let gauge = Gauge {
                    motion: remote_motion,
                    ..gauge
                };
                let animate = gauge.motion
                    && remote
                        .last_stroke
                        .is_some_and(|stroke| stroke.elapsed() < Duration::from_millis(165));
                let frame = layout(
                    &deck,
                    &gauge,
                    agent.as_deref(),
                    &mut remote,
                    remote_size,
                    animate,
                );
                let layout = frame.controls.layout();
                remote_controls = frame.controls;
                server.send_frame(frame.lines, layout);
            }
            let moving = crate::mechanism::frame_interval(
                &instrument,
                &crate::mechanism::Scene {
                    clock: gauge.clock,
                    motion: gauge.motion
                        || (view.control_pane == ControlPane::Paired && remote_motion),
                    since_stroke: gauge.last_stroke.map(|at| at.elapsed().as_secs_f64()),
                    drain_per_second: 0.0,
                    contact: false,
                    held: false,
                },
            );
            // A connected controller expects prompt input and smooth frames.
            let interval = if animate || view.control_pane != ControlPane::None {
                40
            } else if let Some(interval) = moving {
                interval
            } else if agent.as_deref().is_some_and(|agent| !agent.ready()) {
                55
            } else {
                125
            };
            // Take every waiting event, each stamped when it was read, so the
            // repeat filter sees arrival gaps rather than drawing delays. A
            // held Esc is released once its window has passed.
            let wait = rejoin
                .deadline()
                .map_or(Duration::from_millis(interval), |deadline| {
                    deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(interval))
                });
            match crate::input::read_events(wait, 256)? {
                Ok(read) => {
                    for input in read {
                        events.extend(rejoin.push(input, Instant::now()));
                    }
                }
                Err(hangup) => break hangup,
            }
            events.extend(rejoin.flush(Instant::now()));
        };
        Ok(code)
    })();
    let result = crate::input::or_hangup(result, signals.exit_code());
    signals.settle();
    drop(screen);
    if agent.is_none() {
        tally.sample(&deck, &instrument, Instant::now());
        if tally.seconds >= 1.0 {
            // The terminal may be gone; nothing then reads the summary.
            let _ = writeln!(
                io::stdout(),
                "{}",
                tally.summary(&deck, view.strokes + remote.strokes)
            );
        }
    }
    // The record and the event log share one bound on the time a slow disk
    // can keep the terminal after the session closes.
    let closing_by = Instant::now() + Duration::from_secs(10);
    if let Some(agent) = &mut agent {
        keeper.keep(&deck, &instrument, idle_drain, agent.as_mut(), true);
    }
    let final_record = recording.as_ref().map(|recording| {
        let gauge = Gauge {
            instrument: &instrument,
            drain: drain_for(agent.as_deref()),
            motion: false,
            clock: 0.0,
            last_stroke: None,
        };
        (
            Recording::sample(&deck, &gauge, agent.as_deref(), (&view, &remote)),
            recording.start.elapsed().as_millis(),
        )
    });
    drop(agent);
    if let Some(problem) = keeper.finish(closing_by) {
        let _ = writeln!(io::stderr(), "aed: {problem}");
    }
    if let Some((sample, elapsed)) = final_record {
        let code = result.as_ref().copied().unwrap_or(1);
        let recording = recording.expect("final record");
        let dropped = recording.file.dropped();
        let written = recording
            .finish(sample, elapsed, code, closing_by)
            .map_err(|error| error.context("the event log is incomplete"));
        if dropped > 0 {
            let _ = writeln!(
                io::stderr(),
                "aed: the disk fell behind and the event log is missing {dropped} lines, marked log_gap"
            );
        }
        result.and_then(|code| written.map(|()| code))
    } else {
        result
    }
}

/// Saves a resumable session's governing state as it changes.
struct Keeper {
    cwd: std::path::PathBuf,
    last: Option<(Instant, Value)>,
    lock: Option<store::Lock>,
    /// The host and native session the lock belongs to.
    session: Option<(&'static str, String)>,
    saver: Option<crate::writer::Saver>,
    /// Saves are failing; the next attempt waits until then.
    retry_at: Option<Instant>,
    environment: Option<store::NativeEnvironment>,
}

impl Drop for Keeper {
    fn drop(&mut self) {
        // A save still under way after the deadline may yet replace the
        // record, so the lock stays held until this process exits rather
        // than letting another AED open the session first.
        if self
            .saver
            .as_ref()
            .is_some_and(crate::writer::Saver::pending)
        {
            std::mem::forget(self.lock.take());
            return;
        }
        if let (Some(lock), Some((host, id))) = (self.lock.take(), &self.session)
            && matches!(store::read(host, id), Ok(None))
        {
            lock.discard();
        }
    }
}

impl Keeper {
    fn new(
        lock: Option<store::Lock>,
        environment: Option<store::NativeEnvironment>,
    ) -> Result<Self> {
        Ok(Self {
            cwd: std::env::current_dir()?,
            last: None,
            // A resumed session's lock arrives with its record.
            lock,
            session: None,
            saver: None,
            retry_at: None,
            environment,
        })
    }

    fn lock_session(&mut self, deck: &Deck, agent: &Live) -> Result<()> {
        let id = agent.session_id();
        if self.lock.is_none() && !id.is_empty() {
            let host = agent.state(deck).host;
            self.lock = Some(store::Lock::acquire(host, id)?);
            self.session = Some((host, id.to_owned()));
        }
        Ok(())
    }

    fn keep(
        &mut self,
        deck: &Deck,
        instrument: &Instrument,
        idle_drain: f64,
        agent: &mut Live,
        now: bool,
    ) {
        let state = agent.state(deck);
        // The lock marks a running instance from launch; the record waits
        // until the native session can be resumed.
        if self.lock.is_none() {
            return;
        }
        // Saves that failed are retried, after a pause, until one succeeds;
        // the writer's news is read on every pass, not only when a save is due.
        if let Some(saver) = &self.saver {
            if let Some(error) = saver.take_error() {
                if self.retry_at.is_none() {
                    agent.ui_mut().notice =
                        format!("Could not save the session deck; AED keeps trying. {error}");
                }
                self.retry_at = Some(Instant::now() + Duration::from_secs(3));
                self.last = None;
            }
            if saver.take_recovered() {
                self.retry_at = None;
                agent.ui_mut().notice = "The session deck is being saved again.".into();
            }
        }
        let Some(native_id) = state.native_id.clone() else {
            return;
        };
        let live = serde_json::json!({
            "host": &state,
            "resource_request": agent.ui().request_status(),
        });
        let record = store::Record {
            version: 1,
            live: Some(live),
            host: state.host.into(),
            native_id,
            host_version: state.host_version.clone(),
            cwd: self.cwd.clone(),
            environment: self.environment.clone(),
            routing: agent.routing().clone(),
            instrument: instrument.name().to_ascii_lowercase(),
            instrument_state: Some(instrument.clone()),
            tiers: deck.tiers().to_vec(),
            tuning: deck.tuning(),
            idle_drain_percent: idle_drain * 100.0,
            deck: deck.save(),
            updated_unix: 0,
        };
        let value = serde_json::to_value(&record).unwrap_or(Value::Null);
        let due = self.last.as_ref().is_none_or(|(at, last)| {
            *last != value && (now || at.elapsed() >= Duration::from_secs(2))
        });
        if !(due || now) {
            return;
        }
        let saver = self.saver.get_or_insert_with(crate::writer::Saver::new);
        if !now && self.retry_at.is_some_and(|at| Instant::now() < at) {
            return;
        }
        let record = store::Record {
            updated_unix: store::now_unix(),
            ..record
        };
        // The write happens in the background; a failure surfaces on a later
        // call, and the final one waits for the disk until the deadline.
        saver.submit(record);
        self.last = Some((Instant::now(), value));
    }

    fn finish(&self, deadline: Instant) -> Option<String> {
        let saver = self.saver.as_ref()?;
        if !saver.flush(deadline) {
            return Some(
                "the final session state was still being written when AED closed; \
                 the saved deck may be older"
                    .into(),
            );
        }
        saver
            .take_error()
            .map(|error| format!("could not save the final session state: {error}"))
    }
}

/// A click or drag on the instrument's controls.
fn operate_mouse(
    mouse: MouseEvent,
    at: Instant,
    deck: &mut Deck,
    instrument: &mut Instrument,
    view: &mut View,
    controls: &Controls,
) {
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) if hit(controls.pump, mouse.row, mouse.column) => {
            if instrument.kind() == Kind::Flywheel {
                view.crank = Some(mouse.column);
                view.trail = VecDeque::from([(at, mouse.column)]);
                view.drive_moved = false;
            } else {
                stroke(deck, instrument, view);
                view.crank = instrument.winds_while_held().then_some(mouse.column);
                view.handle_held = instrument.kind() == Kind::Pump;
            }
        }
        MouseEventKind::Down(MouseButton::Left)
            if hit(controls.secondary, mouse.row, mouse.column) =>
        {
            instrument_action(Action::Secondary, at, deck, instrument, view);
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            if !hit(controls.pump, mouse.row, mouse.column) {
                view.crank = None;
            }
            if let (Some(from), Some((_, left, right))) = (view.crank, controls.pump)
                && instrument.kind() == Kind::Flywheel
            {
                let distance = f64::from(mouse.column) - f64::from(from);
                let span = right.saturating_sub(left + 1).max(1) as f64;
                view.trail.push_back((at, mouse.column));
                let hand = hand_speed(&mut view.trail, span);
                if instrument.drive(distance / span, hand) && !view.drive_moved {
                    view.strokes += 1;
                    view.drive_moved = true;
                    view.count(if distance > 0.0 { "swipe" } else { "brake" });
                }
                view.crank = Some(mouse.column);
            } else if let Some(from) = view.crank
                && mouse.column.abs_diff(from) >= 2
            {
                view.crank = Some(mouse.column);
                key_stroke(deck, instrument, view, at);
            }
        }
        MouseEventKind::Up(_) => {
            view.crank = None;
            view.handle_held = false;
        }
        _ => {}
    }
}

/// Input from a paired controller pane. It reaches the instrument and the
/// gauge fill only; prompts, approvals and quitting stay with the owner.
fn dispatch_remote(
    input: Remote,
    at: Instant,
    deck: &mut Deck,
    instrument: &mut Instrument,
    view: &mut View,
    controls: &Controls,
) {
    match input {
        Remote::FocusLost => {
            view.crank = None;
            view.handle_held = false;
            view.key_down = false;
        }
        Remote::Mouse(mouse) => operate_mouse(mouse, at, deck, instrument, view, controls),
        Remote::Action(action, kind) if action.instrument() => {
            let repeat = match kind {
                KeyEventKind::Press => false,
                KeyEventKind::Repeat => true,
                KeyEventKind::Release => {
                    if action == Action::Operate {
                        view.handle_held = false;
                        view.key_down = false;
                    }
                    return;
                }
            };
            if !repeat || (action == Action::Operate && instrument.winds_while_held()) {
                instrument_action(action, at, deck, instrument, view);
            }
        }
        _ => {}
    }
}

fn dispatch(
    input: Event,
    at: Instant,
    deck: &mut Deck,
    instrument: &mut Instrument,
    agent: &mut Option<Box<Live>>,
    view: &mut View,
    controls: &Controls,
) -> Result<Option<i32>> {
    if matches!(input, Event::FocusLost | Event::Resize(..)) {
        view.crank = None;
        view.handle_held = false;
        view.key_down = false;
        return Ok(None);
    }
    if let Event::Mouse(mouse) = input {
        if matches!(
            mouse.kind,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) {
            let step = if mouse.kind == MouseEventKind::ScrollUp {
                -3
            } else {
                3
            };
            if controls.approval.is_some() {
                view.approval_scroll = view.approval_scroll.saturating_add_signed(step);
            } else if view.provider_view {
                view.provider_scroll = view.provider_scroll.saturating_add_signed(step);
            } else if controls
                .conversation_left
                .is_some_and(|left| mouse.column >= left)
            {
                view.conversation.scroll(step);
            }
            return Ok(None);
        }
        operate_mouse(mouse, at, deck, instrument, view, controls);
        return Ok(None);
    }
    if let Event::Paste(text) = input {
        if view.composing
            && agent
                .as_deref()
                .is_some_and(|live| live.ui().approvals.is_empty())
        {
            let text = clean(&text.replace("\r\n", "\n").replace('\r', "\n"));
            let mut end = (32_768 - view.draft.len()).min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            view.insert(&text[..end]);
        }
        return Ok(None);
    }
    let Event::Key(key) = input else {
        return Ok(None);
    };
    // Terminals with the kitty keyboard protocol mark repeats and releases.
    let repeat = match key.kind {
        KeyEventKind::Press => false,
        KeyEventKind::Repeat => true,
        KeyEventKind::Release => {
            if view.keys.action(&key, false) == Some(Action::Operate) {
                view.handle_held = false;
                view.key_down = false;
            }
            return Ok(None);
        }
    };
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return Ok(Some(130));
    }
    let approving = agent
        .as_deref()
        .is_some_and(|live| !live.ui().approvals.is_empty());
    // An approval takes its keys even while a draft is open.
    let action = view.keys.action(&key, view.composing && !approving);
    // Held keys repeat while typing and scrolling; nothing else acts twice.
    let editing = view.composing
        && action.is_none()
        && matches!(
            key.code,
            KeyCode::Char(_)
                | KeyCode::Backspace
                | KeyCode::Delete
                | KeyCode::Left
                | KeyCode::Right
        );
    let winding = action == Some(Action::Operate) && instrument.winds_while_held();
    let scrolling = matches!(action, Some(Action::ScrollUp | Action::ScrollDown));
    if repeat && !(editing || winding || scrolling) {
        return Ok(None);
    }
    // The instrument answers its own actions in every view.
    if let Some(action) = action.filter(|action| action.instrument()) {
        instrument_action(action, at, deck, instrument, view);
        return Ok(None);
    }
    if action == Some(Action::NextLook) {
        next_look(view, at);
        return Ok(None);
    }
    if let Some(live) = agent.as_deref_mut().filter(|_| approving) {
        let visible = controls.approval.as_ref().filter(|(id, _)| {
            live.ui()
                .approvals
                .front()
                .is_some_and(|approval| approval.id == *id)
        });
        match action {
            Some(Action::Approve) if visible.is_some_and(|(_, can_accept)| *can_accept) => {
                live.decide(true)?
            }
            Some(Action::Decline) if visible.is_some() => live.decide(false)?,
            Some(Action::Interrupt) => live.interrupt()?,
            Some(Action::ScrollUp) => view.approval_scroll = view.approval_scroll.saturating_sub(1),
            Some(Action::ScrollDown) => {
                view.approval_scroll = view.approval_scroll.saturating_add(1)
            }
            _ => {}
        }
        return Ok(None);
    }
    if !view.composing
        && let Some(live) = agent.as_deref_mut()
    {
        if action == Some(Action::Details) {
            view.provider_view = !view.provider_view;
            if view.provider_view {
                view.provider_scroll = 0;
                live.refresh_provider_details()?;
            }
            return Ok(None);
        }
        if view.provider_view {
            match action {
                Some(Action::Interrupt | Action::Conversation) => view.provider_view = false,
                Some(Action::Refresh) => live.refresh_provider_details()?,
                Some(Action::ScrollUp) => {
                    view.provider_scroll = view.provider_scroll.saturating_sub(4)
                }
                Some(Action::ScrollDown) => {
                    view.provider_scroll = view.provider_scroll.saturating_add(4)
                }
                Some(Action::Quit) => return Ok(Some(0)),
                _ => {}
            }
            return Ok(None);
        }
        if action == Some(Action::Focus) {
            view.instrument_focus = !view.instrument_focus;
            view.response_view = false;
            view.conversation_for_remote = false;
            return Ok(None);
        }
    }
    if view.composing {
        match key.code {
            KeyCode::Esc => view.composing = false,
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
                    && view.draft.len() < 32_768 =>
            {
                view.insert("\n");
            }
            KeyCode::Enter if !view.draft.trim().is_empty() => {
                agent
                    .as_mut()
                    .expect("composer requires a live agent")
                    .submit(deck, view.take_prompt())?;
                view.composing = false;
                view.caret = 0;
                // The instrument returns to view unless another pane has it.
                view.response_view = view.conversation_for_remote;
                view.conversation.anchor = None;
            }
            KeyCode::Up | KeyCode::Down if key.modifiers.contains(KeyModifiers::ALT) => {
                view.recall(key.code == KeyCode::Up);
            }
            KeyCode::Up | KeyCode::Down => view.move_line(key.code == KeyCode::Up),
            KeyCode::Left => view.caret = view.previous_grapheme(),
            KeyCode::Right => view.caret = view.next_grapheme(),
            KeyCode::Home => {
                view.caret = view.draft[..view.caret].rfind('\n').map_or(0, |i| i + 1);
            }
            KeyCode::End => {
                view.caret = view.draft[view.caret..]
                    .find('\n')
                    .map_or(view.draft.len(), |i| view.caret + i);
            }
            KeyCode::Backspace => {
                let previous = view.previous_grapheme();
                view.draft.replace_range(previous..view.caret, "");
                view.caret = previous;
            }
            KeyCode::Delete => {
                view.draft
                    .replace_range(view.caret..view.next_grapheme(), "");
            }
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && !ch.is_control()
                    && view.draft.len() + ch.len_utf8() <= 32_768 =>
            {
                view.insert(ch.encode_utf8(&mut [0; 4]))
            }
            _ => {}
        }
        return Ok(None);
    }
    match action {
        Some(Action::Quit) => return Ok(Some(0)),
        Some(Action::Interrupt) if agent.is_none() => return Ok(Some(0)),
        Some(Action::Interrupt) => agent.as_deref_mut().expect("live session").interrupt()?,
        Some(Action::Conversation) if agent.is_some() => {
            view.response_view = !view.response_view;
            view.conversation_for_remote = false;
        }
        Some(Action::Compose) if agent.as_deref().is_some_and(|live| live.ready()) => {
            view.composing = true
        }
        Some(Action::ScrollUp) => view.conversation.scroll(-5),
        Some(Action::ScrollDown) => view.conversation.scroll(5),
        Some(Action::ScrollEnd) => view.conversation.anchor = None,
        _ => {}
    }
    Ok(None)
}

/// Moves this pane to its next look: presentation only, never the deck,
/// the instrument or the session.
fn next_look(view: &mut View, at: Instant) {
    if view.looks.is_empty() {
        return;
    }
    view.look = (view.look + 1) % view.looks.len();
    let (name, appearance) = view.looks[view.look].clone();
    view.gauge_style = appearance.gauge;
    view.gauge_fill = appearance.gauge_fill;
    view.mechanism = appearance.mechanism;
    view.instrument_focus = appearance.view == crate::config::View::Instrument;
    view.motion = matches!(appearance.motion, Motion::Normal);
    view.look_shown = Some((at, name));
    view.look_changed = true;
}

/// An instrument action from either pane.
fn instrument_action(
    action: Action,
    at: Instant,
    deck: &mut Deck,
    instrument: &mut Instrument,
    view: &mut View,
) {
    let chosen = match action {
        Action::Operate => {
            // Only presses reach here for the pump, never its repeats.
            if view.exact_keys && instrument.kind() == Kind::Pump {
                view.releases_lost |= view.key_down;
                view.key_down = true;
            }
            return key_stroke(deck, instrument, view, at);
        }
        Action::Secondary => {
            match instrument.kind() {
                Kind::Stove => view.count("damper"),
                Kind::Accumulator => view.count("valve"),
                _ => {}
            }
            return instrument.operate_secondary();
        }
        Action::GaugeFill => return view.gauge_fill = view.gauge_fill.other(),
        Action::NextInstrument => instrument.kind().next(),
        Action::Pump => Kind::Pump,
        Action::Stove => Kind::Stove,
        Action::Clockwork => Kind::Clockwork,
        Action::Flywheel => Kind::Flywheel,
        Action::Accumulator => Kind::Accumulator,
        Action::Pendulum => Kind::Pendulum,
        _ => return,
    };
    if chosen != instrument.kind() {
        switch_instrument(deck, instrument, view, at, chosen);
    }
}

/// A handle shown held longer than this has lost its release.
const HELD_AT_MOST: Duration = Duration::from_secs(5);
/// Terminal autorepeat sends presses 25–50 ms apart on Linux and Windows
/// and about 90 ms apart at macOS's default rate, faster than a person
/// taps. A held key therefore supplies one stroke.
const REPEAT_WINDOW: Duration = Duration::from_millis(120);

fn is_repeat(last: Option<Instant>, now: Instant) -> bool {
    last.is_some_and(|last| now.saturating_duration_since(last) < REPEAT_WINDOW)
}

fn key_stroke(deck: &mut Deck, instrument: &mut Instrument, view: &mut View, now: Instant) {
    if instrument.winds_while_held() {
        // A held key winds the clockwork one ratchet turn at a time.
        if view
            .last_key
            .is_none_or(|last| now.saturating_duration_since(last) >= crate::instrument::RATCHET)
        {
            view.last_key = Some(now);
            stroke(deck, instrument, view);
        }
        return;
    }
    // Without the kitty protocol, a press soon after the previous one is autorepeat.
    let repeat = !view.exact_keys && is_repeat(view.last_key, now);
    view.last_key = Some(now);
    if !repeat {
        stroke(deck, instrument, view);
        // Where releases are reported, the handle stays down until then.
        view.handle_held =
            view.exact_keys && !view.releases_lost && instrument.kind() == Kind::Pump;
    }
}

/// How far back the pointer's speed is measured. Terminals report a drag
/// cell by cell or in batches; over this window both give the same speed.
const HAND_WINDOW: Duration = Duration::from_millis(100);
/// Reports closer together than this are delivery, not motion.
const SHORTEST_HAND_SPAN: Duration = Duration::from_millis(16);

/// The pointer's speed along a drive of `span` cells, in drive widths per
/// second, from the movement over the last part of the trail.
fn hand_speed(trail: &mut VecDeque<(Instant, u16)>, span: f64) -> f64 {
    let Some(&(now, column)) = trail.back() else {
        return 0.0;
    };
    // Keep one position from before the window as the reference.
    while trail.len() > 2
        && trail
            .get(1)
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= HAND_WINDOW)
    {
        trail.pop_front();
    }
    let (mut from, start) = trail[0];
    // A pointer held still before it moves is not a slow hand: measure from
    // just before the first movement in the trail.
    if let Some(&(moved, _)) = trail.get(1)
        && moved.saturating_duration_since(from) > HAND_WINDOW
    {
        from = moved.checked_sub(SHORTEST_HAND_SPAN).unwrap_or(moved);
    }
    let seconds = now
        .saturating_duration_since(from)
        .max(SHORTEST_HAND_SPAN)
        .as_secs_f64();
    (f64::from(column) - f64::from(start)) / span / seconds
}

/// After a switch from either pane, a drag or held key in either pane ends:
/// it was aimed at the old mechanism.
fn release_on_switch(before: Kind, instrument: &Instrument, local: &mut View, remote: &mut View) {
    if instrument.kind() != before {
        for view in [local, remote] {
            view.crank = None;
            view.trail.clear();
            view.last_key = None;
            view.pendulum_push = None;
        }
    }
}

/// How long a first F5 waits for the second when stored supply would be lost.
const SWITCH_WINDOW: Duration = Duration::from_secs(3);

/// Changes to the next instrument. The deck, its tier and any pending host
/// change stay as they are; what the old mechanism stored belongs to it
/// and is lost, and the new one starts empty, so switching never adds
/// charge. With supply stored, the first press only asks.
fn switch_instrument(
    deck: &Deck,
    instrument: &mut Instrument,
    view: &mut View,
    now: Instant,
    next: Kind,
) {
    let confirmed = view.switch_to.is_some_and(|(at, kind)| {
        kind == next && now.saturating_duration_since(at) < SWITCH_WINDOW
    });
    if instrument.stored_percent() >= 0.5 && !confirmed {
        view.switch_to = Some((now, next));
        return;
    }
    *instrument = Instrument::new(next, deck.tuning());
    view.count("switch");
    view.switch_to = None;
    view.crank = None;
    view.trail.clear();
    view.last_key = None;
    view.full_at = None;
}

fn stroke(deck: &mut Deck, instrument: &mut Instrument, view: &mut View) {
    let push = if instrument.kind() == Kind::Pendulum {
        instrument.next_gain()
    } else {
        None
    };
    match instrument.actuate(deck) {
        Response::Accepted => {
            let now = Instant::now();
            view.last_stroke = Some(now);
            view.pendulum_push = push.map(|gain| (now, gain));
            view.strokes += 1;
            view.count(match instrument.kind() {
                Kind::Pump => "stroke",
                Kind::Stove => "log",
                Kind::Clockwork => "wind",
                Kind::Flywheel => "spin",
                Kind::Accumulator => "charge",
                Kind::Pendulum => "push",
            });
        }
        Response::Full => {
            view.full_at = Some(Instant::now());
            view.count("refused");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_history_preserves_an_unsent_multiline_draft() {
        let mut view = View::default();
        view.insert("sent prompt");
        assert_eq!(view.take_prompt(), "sent prompt");
        view.caret = 0;
        view.insert("ab界\nxyz");
        view.move_line(true);
        assert_eq!(&view.draft[..view.caret], "ab");
        view.recall(true);
        assert_eq!(view.draft, "sent prompt");
        view.recall(false);
        assert_eq!(view.draft, "ab界\nxyz");
        assert_eq!(view.caret, 2);
    }

    #[test]
    fn hand_speed_does_not_depend_on_how_a_drag_is_reported() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        // 24 cells in 240 ms, reported cell by cell or in batches of six.
        let mut cells = VecDeque::from([(at(0), 0u16)]);
        let mut per_cell = 0.0;
        for cell in 1..=24u16 {
            cells.push_back((at(u64::from(cell) * 10), cell));
            per_cell = hand_speed(&mut cells, 24.0);
        }
        let mut batches = VecDeque::from([(at(0), 0u16)]);
        let mut batched = 0.0;
        for batch in 1..=4u16 {
            batches.push_back((at(u64::from(batch) * 60), batch * 6));
            batched = hand_speed(&mut batches, 24.0);
        }
        assert!((per_cell - 100.0 / 24.0).abs() < 0.01, "{per_cell}");
        assert!((batched - per_cell).abs() < 0.5, "{batched} {per_cell}");
        // Holding the pointer still before a flick does not slow the flick.
        let mut held = VecDeque::from([(at(0), 0u16), (at(1000), 12), (at(1060), 24)]);
        assert!(
            hand_speed(&mut held, 24.0) > 10.0,
            "{}",
            hand_speed(&mut held, 24.0)
        );
        // A slow drag reported every 50 ms keeps its slow speed.
        let mut slow = VecDeque::from([(at(0), 0u16), (at(50), 1), (at(100), 2), (at(150), 3)]);
        let slow_speed = hand_speed(&mut slow, 24.0);
        assert!((slow_speed - 20.0 / 24.0).abs() < 0.05, "{slow_speed}");
        // A burst of reports microseconds apart is not a faster hand.
        let mut burst = VecDeque::from([(at(0), 0u16), (at(0), 5)]);
        assert!(hand_speed(&mut burst, 24.0) <= 5.0 / 24.0 / 0.016 + 1e-9);
    }

    #[test]
    fn a_demo_tally_shares_time_by_target_and_names_each_instrument() {
        let mut deck = Deck::demo(crate::engine::Tuning::default()).unwrap();
        let pump = Instrument::new(Kind::Pump, deck.tuning());
        let start = Instant::now();
        let mut tally = Tally::default();
        tally.sample(&deck, &pump, start);
        tally.sample(&deck, &pump, start + Duration::from_secs(30));
        deck.advance_with(Duration::from_secs(40), 1.0, 0.0);
        let stove = Instrument::new(Kind::Stove, deck.tuning());
        tally.sample(&deck, &stove, start + Duration::from_secs(90));
        tally.sample(&deck, &stove, start + Duration::from_secs(120));
        let summary = tally.summary(&deck, 1);
        assert!(summary.starts_with("Pump, then Stove for 2:00 · 1 operator action · 0:00"));
        assert!(summary.contains("max 75%"), "{summary}");
        assert!(!summary.contains("Sonnet"), "{summary}");
    }

    #[test]
    fn the_conversation_keeps_earlier_turns_and_marks_tools_and_code() {
        let mut ui = crate::session::Session::default();
        ui.begin_turn("fix the median");
        ui.finish_message("Looking at stats.py.");
        ui.note_tool("Bash", "python3 -m unittest");
        ui.note_decision(
            &crate::session::Approval {
                id: Value::Null,
                description: "Tool Bash\nrm -rf build\nreason".into(),
                can_accept: true,
                input: Value::Null,
            },
            false,
        );
        ui.finish_message("Fixed:\n```python\nreturn sorted(values)[middle]\n```\nTests pass.");
        ui.begin_turn("now the mean");
        ui.append_output("Partly don");
        ui.end_turn("interrupted");
        let mut conversation = ConversationRows::default();
        let (rows, _) = conversation.window(&ui, 40, 100);
        let text: Vec<String> = rows
            .iter()
            .map(|row| row.line.0.iter().map(|(_, text)| text.as_str()).collect())
            .collect();
        for row in &text {
            println!("{row}");
        }
        // The first turn is still there, dimmed; the current one is not.
        let first = text
            .iter()
            .position(|row| row == "› fix the median")
            .unwrap();
        assert!(
            rows[first]
                .line
                .0
                .iter()
                .all(|(tone, _)| *tone == Tone::Quiet)
        );
        let current = text.iter().position(|row| row == "› now the mean").unwrap();
        assert!(
            rows[current]
                .line
                .0
                .iter()
                .any(|(tone, _)| *tone == Tone::Bright)
        );
        assert!(text.contains(&"⚙ Bash  python3 -m unittest".to_owned()));
        assert!(text.contains(&"✗ declined  Tool Bash  rm -rf build".to_owned()));
        // An interrupted reply keeps what had streamed, then says so.
        let partial = text.iter().position(|row| row == "Partly don").unwrap();
        assert_eq!(text[partial + 1], "■ turn interrupted");
        assert!(text.contains(&"│ return sorted(values)[middle]".to_owned()));
        assert!(first < current);
    }

    #[test]
    fn conversation_wraps_prose_at_words_and_keeps_code_indentation() {
        assert_eq!(
            wrap_rows("check the boundary case", 13, true),
            ["check the", "boundary case"]
        );
        assert_eq!(wrap("    let value = 12;", 13), ["    let value", " = 12;"]);
    }

    #[test]
    fn reading_older_output_stays_put_as_more_lines_stream() {
        let mut ui = crate::session::Session::default();
        for n in 0..16 {
            ui.append_output(&format!("line {n}\n"));
        }
        let mut conversation = ConversationRows::default();
        conversation.window(&ui, 40, 5);
        conversation.scroll(-5);
        let (rows, newer) = conversation.window(&ui, 40, 5);
        let anchor = rows.last().unwrap().position;
        assert_eq!(newer, 5);
        ui.append_output("new line\nanother line\n");
        let (rows, newer) = conversation.window(&ui, 40, 5);
        assert_eq!(rows.last().unwrap().position, anchor);
        assert_eq!(newer, 7);
        conversation.scroll(10);
        assert_eq!(conversation.window(&ui, 40, 5).1, 0);
    }

    #[test]
    fn autorepeat_is_one_stroke_and_taps_count() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert!(!is_repeat(None, at(0)));
        // A hold: every press arrives inside the window of the previous one.
        assert!(is_repeat(Some(at(0)), at(33)));
        assert!(is_repeat(Some(at(500)), at(533)));
        // macOS repeats a held key about every 90 ms by default.
        assert!(is_repeat(Some(at(0)), at(90)));
        // Deliberate taps at up to about 8 per second each count.
        assert!(!is_repeat(Some(at(0)), at(125)));
    }
}
