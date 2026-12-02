//! Disk writes kept off the interactive loop.
//!
//! A durable write can wait for seconds while the filesystem commits its
//! journal, and the loop that draws the instrument and reads its input must
//! not wait with it. The session record is written by `Saver`, which keeps
//! only the newest state, and the event log by `Log`, which keeps every
//! line in order. Both are flushed when the session closes, for a bounded
//! time.

use crate::store::{self, Record};
use anyhow::{Result, anyhow};
use std::{
    fs::File,
    io::Write,
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Pending {
    record: Option<Record>,
    writing: bool,
    closed: bool,
    error: Option<String>,
}

/// Saves the session record atomically and durably in the background. A
/// newer state replaces one still waiting to be written.
pub struct Saver {
    shared: Arc<(Mutex<Pending>, Condvar)>,
}

impl Saver {
    pub fn new() -> Self {
        let shared = Arc::new((Mutex::new(Pending::default()), Condvar::new()));
        let worker = shared.clone();
        thread::spawn(move || {
            let (lock, wake) = &*worker;
            let mut state = lock.lock().expect("saver state");
            loop {
                if let Some(record) = state.record.take() {
                    state.writing = true;
                    drop(state);
                    let result = store::save(&record);
                    state = lock.lock().expect("saver state");
                    state.writing = false;
                    if let Err(error) = result {
                        state.error = Some(format!("{error:#}"));
                    }
                    wake.notify_all();
                } else if state.closed {
                    return;
                } else {
                    state = wake.wait(state).expect("saver state");
                }
            }
        });
        Self { shared }
    }

    pub fn submit(&self, record: Record) {
        let (lock, wake) = &*self.shared;
        lock.lock().expect("saver state").record = Some(record);
        wake.notify_all();
    }

    /// The first save that failed, once.
    pub fn take_error(&self) -> Option<String> {
        self.shared.0.lock().expect("saver state").error.take()
    }

    /// Waits until everything submitted is on disk, or `limit` passes.
    pub fn flush(&self, limit: Duration) -> bool {
        let (lock, wake) = &*self.shared;
        let deadline = Instant::now() + limit;
        let mut state = lock.lock().expect("saver state");
        while state.record.is_some() || state.writing {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = wake.wait_timeout(state, left).expect("saver state").0;
        }
        true
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        let (lock, wake) = &*self.shared;
        lock.lock().expect("saver state").closed = true;
        wake.notify_all();
    }
}

/// Whether the log writer has finished, and the first write that failed.
type LogState = Arc<(Mutex<(bool, Option<String>)>, Condvar)>;

/// Appends lines to the event log in order, in the background. Every line
/// is kept; the log is a record of the session.
pub struct Log {
    lines: Option<mpsc::Sender<Vec<u8>>>,
    state: LogState,
}

impl Log {
    pub fn new(mut file: File) -> Self {
        let (lines, queue) = mpsc::channel::<Vec<u8>>();
        let state: LogState = Arc::new((Mutex::new((false, None)), Condvar::new()));
        let worker = state.clone();
        thread::spawn(move || {
            let mut error = None;
            for line in queue {
                // One write per line, so a reader tailing the log never
                // sees half a line.
                if error.is_none()
                    && let Err(failure) = file.write_all(&line)
                {
                    error = Some(format!("{failure}"));
                    worker.0.lock().expect("log state").1 = error.clone();
                }
            }
            let (lock, done) = &*worker;
            lock.lock().expect("log state").0 = true;
            done.notify_all();
        });
        Self {
            lines: Some(lines),
            state,
        }
    }

    pub fn write(&self, line: Vec<u8>) -> Result<()> {
        if let Some(error) = &self.state.0.lock().expect("log state").1 {
            return Err(anyhow!("write the event log: {error}"));
        }
        self.lines
            .as_ref()
            .expect("open log")
            .send(line)
            .map_err(|_| anyhow!("the event log writer stopped"))
    }

    /// Writes every queued line, waiting at most `limit`.
    pub fn finish(mut self, limit: Duration) -> Result<()> {
        self.lines.take();
        let (lock, done) = &*self.state;
        let deadline = Instant::now() + limit;
        let mut state = lock.lock().expect("log state");
        while !state.0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(anyhow!("the event log was still being written at exit"));
            }
            state = done.wait_timeout(state, left).expect("log state").0;
        }
        match &state.1 {
            Some(error) => Err(anyhow!("write the event log: {error}")),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_keeps_every_line_in_order() {
        let path = std::env::temp_dir().join(format!("aed-log-{}", std::process::id()));
        let log = Log::new(File::create(&path).unwrap());
        for n in 0..500 {
            log.write(format!("{n}\n").into_bytes()).unwrap();
        }
        log.finish(Duration::from_secs(5)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let numbers: Vec<usize> = text.lines().map(|line| line.parse().unwrap()).collect();
        assert_eq!(numbers, (0..500).collect::<Vec<_>>());
        let _ = std::fs::remove_file(&path);
    }
}
