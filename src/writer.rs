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
    /// A write succeeded after one had failed.
    recovered: bool,
    failing: bool,
}

/// What saves a record: `store::save`, or a stand-in in tests.
type WriteRecord = Box<dyn Fn(&Record) -> Result<()> + Send>;

/// Saves the session record atomically and durably in the background. A
/// newer state replaces one still waiting to be written.
pub struct Saver {
    shared: Arc<(Mutex<Pending>, Condvar)>,
}

impl Saver {
    pub fn new() -> Self {
        Self::with(Box::new(store::save))
    }

    fn with(write: WriteRecord) -> Self {
        let shared = Arc::new((Mutex::new(Pending::default()), Condvar::new()));
        let worker = shared.clone();
        thread::spawn(move || {
            let (lock, wake) = &*worker;
            let mut state = lock.lock().expect("saver state");
            loop {
                if let Some(record) = state.record.take() {
                    state.writing = true;
                    drop(state);
                    let result = write(&record);
                    state = lock.lock().expect("saver state");
                    state.writing = false;
                    match result {
                        Err(error) => {
                            state.error = Some(format!("{error:#}"));
                            state.failing = true;
                        }
                        Ok(()) if state.failing => {
                            state.failing = false;
                            state.recovered = true;
                        }
                        Ok(()) => {}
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

    /// The latest save that failed, once.
    pub fn take_error(&self) -> Option<String> {
        self.shared.0.lock().expect("saver state").error.take()
    }

    /// Whether a save has succeeded since one failed, once.
    pub fn take_recovered(&self) -> bool {
        std::mem::take(&mut self.shared.0.lock().expect("saver state").recovered)
    }

    /// A record is waiting or being written.
    pub fn pending(&self) -> bool {
        let state = self.shared.0.lock().expect("saver state");
        state.record.is_some() || state.writing
    }

    /// Waits until everything submitted is written, or `deadline` passes.
    pub fn flush(&self, deadline: Instant) -> bool {
        let (lock, wake) = &*self.shared;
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

/// Lines the event log holds while the disk is behind: minutes of ordinary
/// operation.
const LOG_QUEUE: usize = 20_000;

/// Appends lines to the event log in order, in the background. If the
/// disk falls so far behind that the queue fills, lines are dropped and the
/// log says so with a `log_gap` line where they were; it never claims to be
/// complete when it is not.
pub struct Log {
    lines: Option<mpsc::SyncSender<Vec<u8>>>,
    state: LogState,
    /// Lines dropped since the last gap was written, and in total.
    dropped: (u64, u64),
}

impl Log {
    pub fn new(file: File) -> Self {
        Self::with_queue(file, LOG_QUEUE)
    }

    fn with_queue(mut file: File, capacity: usize) -> Self {
        let (lines, queue) = mpsc::sync_channel::<Vec<u8>>(capacity);
        let state: LogState = Arc::new((Mutex::new((false, None)), Condvar::new()));
        let worker = state.clone();
        thread::spawn(move || {
            let mut error = None;
            for line in queue {
                // Keep every queued line in order, including gap markers.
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
            dropped: (0, 0),
        }
    }

    pub fn write(&mut self, line: Vec<u8>) -> Result<()> {
        self.queue(line, None)
    }

    /// Queues a line that must not be dropped, such as the session's end,
    /// waiting for room until `deadline`.
    pub fn write_waiting(&mut self, line: Vec<u8>, deadline: Instant) -> Result<()> {
        self.queue(line, Some(deadline))
    }

    fn queue(&mut self, line: Vec<u8>, deadline: Option<Instant>) -> Result<()> {
        if let Some(error) = &self.state.0.lock().expect("log state").1 {
            return Err(anyhow!("write the event log: {error}"));
        }
        // A gap marker goes first; until it fits, later lines join the gap
        // rather than appearing before it.
        if self.dropped.0 > 0 {
            let gap = format!(
                "{{\"event\":\"log_gap\",\"dropped_lines\":{}}}\n",
                self.dropped.0
            );
            if !self.send(gap.into_bytes(), deadline)? {
                self.dropped.0 += 1;
                self.dropped.1 += 1;
                return Ok(());
            }
            self.dropped.0 = 0;
        }
        if !self.send(line, deadline)? {
            self.dropped.0 += 1;
            self.dropped.1 += 1;
        }
        Ok(())
    }

    /// False when an ordinary line can be dropped. A required line that
    /// misses its deadline leaves the log incomplete.
    fn send(&self, mut line: Vec<u8>, deadline: Option<Instant>) -> Result<bool> {
        let lines = self.lines.as_ref().expect("open log");
        loop {
            match lines.try_send(line) {
                Ok(()) => return Ok(true),
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    return Err(anyhow!("the event log writer stopped"));
                }
                Err(mpsc::TrySendError::Full(back)) => {
                    let Some(deadline) = deadline else {
                        return Ok(false);
                    };
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(anyhow!("the event log queue stayed full at exit"));
                    }
                    line = back;
                    thread::sleep(left.min(Duration::from_millis(10)));
                }
            }
        }
    }

    /// Lines dropped because the disk fell behind, over the whole session.
    pub fn dropped(&self) -> u64 {
        self.dropped.1
    }

    /// Writes every queued line, waiting until `deadline` at most.
    pub fn finish(mut self, deadline: Instant) -> Result<()> {
        self.lines.take();
        let (lock, done) = &*self.state;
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
        let mut log = Log::new(File::create(&path).unwrap());
        for n in 0..500 {
            log.write(format!("{n}\n").into_bytes()).unwrap();
        }
        log.finish(Instant::now() + Duration::from_secs(5)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let numbers: Vec<usize> = text.lines().map(|line| line.parse().unwrap()).collect();
        assert_eq!(numbers, (0..500).collect::<Vec<_>>());
        let _ = std::fs::remove_file(&path);
    }

    fn record() -> Record {
        serde_json::from_value(serde_json::json!({
            "version": 1, "host": "codex", "native_id": "fixture", "cwd": "/",
            "instrument": "pump", "tiers": [{"model": "m", "efforts": ["low"]}],
            "tuning": crate::engine::Tuning::default(), "idle_drain_percent": 25.0,
            "deck": crate::engine::Deck::demo(crate::engine::Tuning::default())
                .expect("demo deck")
                .save(),
            "updated_unix": 0
        }))
        .expect("fixture record")
    }

    #[test]
    fn a_save_past_the_deadline_is_reported_and_a_failure_recovers() {
        let saver = Saver::with(Box::new(|_| {
            thread::sleep(Duration::from_millis(300));
            Ok(())
        }));
        saver.submit(record());
        assert!(!saver.flush(Instant::now() + Duration::from_millis(50)));
        assert!(saver.pending());
        assert!(saver.flush(Instant::now() + Duration::from_secs(5)));

        let attempts = Arc::new(Mutex::new(0));
        let counted = attempts.clone();
        let saver = Saver::with(Box::new(move |_| {
            let mut n = counted.lock().unwrap();
            *n += 1;
            if *n == 1 {
                Err(anyhow!("disk full"))
            } else {
                Ok(())
            }
        }));
        saver.submit(record());
        saver.flush(Instant::now() + Duration::from_secs(5));
        assert_eq!(saver.take_error().as_deref(), Some("disk full"));
        assert!(!saver.take_recovered());
        saver.submit(record());
        saver.flush(Instant::now() + Duration::from_secs(5));
        assert!(saver.take_recovered());
        assert!(saver.take_error().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_stalled_disk_drops_lines_and_says_where() {
        use std::os::fd::FromRawFd;
        let mut fds = [0; 2];
        // SAFETY: pipe fills the two descriptors, each owned by one File.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let (mut reader, writer) =
            unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) };
        // Lines larger than the pipe's buffer stall the writer at once.
        let mut log = Log::with_queue(writer, 2);
        let line = |n: usize| {
            let mut line = format!("{n} ").into_bytes();
            line.resize(80_000, b'x');
            line.push(b'\n');
            line
        };
        for n in 0..8 {
            log.write(line(n)).unwrap();
        }
        assert!(log.dropped() > 0);
        assert!(log.write_waiting(line(98), Instant::now()).is_err());
        let drain = thread::spawn(move || {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut reader, &mut text).unwrap();
            text
        });
        log.write_waiting(line(99), Instant::now() + Duration::from_secs(5))
            .unwrap();
        let dropped = log.dropped();
        log.finish(Instant::now() + Duration::from_secs(5)).unwrap();
        let text = drain.join().unwrap();
        // The writer may catch up between drops and mark more than one gap;
        // they must account for the missing lines at the right positions.
        let mut next = 0;
        let mut missing = 0;
        let mut lines = text.lines();
        assert!(lines.next_back().unwrap().starts_with("99 "));
        for line in lines {
            if let Some(count) = line.strip_prefix(r#"{"event":"log_gap","dropped_lines":"#) {
                let count: u64 = count.trim_end_matches('}').parse().unwrap();
                next += count;
                missing += count;
            } else {
                assert_eq!(
                    line.split_once(' ').unwrap().0.parse::<u64>().unwrap(),
                    next
                );
                next += 1;
            }
        }
        assert_eq!(missing, dropped);
        assert_eq!(next, 8);
    }
}
