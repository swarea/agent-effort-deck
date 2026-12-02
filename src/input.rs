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

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::time::{Duration, Instant};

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
    Paste(String, Instant),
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
            State::Escape(at) | State::Sequence(_, at) | State::Paste(_, at) => Some(*at + JOIN),
        }
    }

    /// Releases what has waited past its window, as of `now`.
    pub fn flush(&mut self, now: Instant) -> Vec<(Event, Instant)> {
        if self.deadline().is_none_or(|deadline| now < deadline) {
            return Vec::new();
        }
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Escape(at) => vec![(Event::Key(KeyCode::Esc.into()), at)],
            State::Paste(text, at) => vec![(Event::Paste(text), at)],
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
                            self.state = State::Paste(String::new(), at);
                        }
                    } else if sequence.len() < SEQUENCE_LIMIT {
                        self.state = State::Sequence(sequence, at);
                    }
                }
                None => out.push((event, at)),
            },
            State::Paste(mut text, _) => {
                let part = match &event {
                    Event::Key(KeyEvent {
                        code,
                        kind: KeyEventKind::Press,
                        ..
                    }) => match code {
                        KeyCode::Char(ch) => Some(*ch),
                        KeyCode::Enter => Some('\n'),
                        KeyCode::Tab => Some('\t'),
                        _ => None,
                    },
                    _ => None,
                };
                match part {
                    Some(ch) if text.len() < PASTE_LIMIT => {
                        text.push(ch);
                        self.state = State::Paste(text, at);
                    }
                    _ => {
                        out.push((Event::Paste(text), at));
                        out.push((event, at));
                    }
                }
            }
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
