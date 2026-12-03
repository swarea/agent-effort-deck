//! Owned native child processes and their JSON protocol pipes.

use anyhow::{Context, Result, anyhow};
use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    process::{Child, Command},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::process::Stdio;

#[cfg(windows)]
mod windows;

const MESSAGE_LIMIT: u64 = 8 * 1024 * 1024;

/// Identities AED inherits from the pane or agent that launched it. A managed
/// host is a session of its own, so it must not report as that pane, join that
/// agent's lineage, or hold credentials for messaging it. Terminal
/// capabilities, native configuration, authentication, providers, proxies
/// and the rest of the execution environment are inherited.
const INHERITED_IDENTITY: [&str; 22] = [
    // Herdr's pane integration reports through these.
    "HERDR_PANE_ID",
    "HERDR_TAB_ID",
    "HERDR_WORKSPACE_ID",
    "HERDR_SOCKET_PATH",
    // Codex sets this for the commands a thread runs.
    "CODEX_THREAD_ID",
    // Claude Code sets these for the commands a session runs, and removes
    // them itself before starting an independent process.
    "CLAUDECODE",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_PID",
    "CLAUDE_EFFORT",
    "AI_AGENT",
    "TRACEPARENT",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    // Pi sets these for the commands its bash tool runs, and replaces them
    // itself for its own.
    "PI_SESSION_ID",
    "PI_SESSION_FILE",
    "PI_PROVIDER",
    "PI_MODEL",
    "PI_REASONING_LEVEL",
    // OpenCode sets this for the commands its shell tool runs.
    "OPENCODE_SESSION_ID",
];

/// The process groups of the hosts this process owns, for the shutdown
/// backstop to end if the session cannot.
#[cfg(unix)]
static OWNED_GROUPS: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// Ends every host process group AED still owns. A host also stops when
/// its protocol stream closes, but its own children may not. On Windows
/// the job objects end them with AED.
#[cfg(unix)]
pub fn end_owned_groups() {
    for pid in OWNED_GROUPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
    {
        unix::signal_group(*pid, libc::SIGKILL);
    }
}

/// Locate the hosts installed as npm command wrappers on Windows as well
/// as native executables. Command applies Windows' batch-file quoting.
pub fn command(program: &str) -> Command {
    #[cfg(windows)]
    if let Some(path) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path).filter(|dir| dir.is_absolute()) {
            for extension in ["exe", "cmd", "bat"] {
                let candidate = directory.join(format!("{program}.{extension}"));
                if candidate.is_file() {
                    return Command::new(candidate);
                }
            }
        }
    }
    Command::new(program)
}

/// How a protocol pipe separates its JSON messages.
#[derive(Clone, Copy)]
pub enum Framing {
    /// One message per line.
    Lines,
    /// Each message after a `Content-Length` header block, as in the
    /// Language Server Protocol's base protocol.
    ContentLength,
}

/// A child process that speaks JSON on stdio.
pub struct Pipe {
    name: &'static str,
    child: Child,
    #[cfg(windows)]
    job: Option<windows::Job>,
    input: Option<SyncSender<Value>>,
    output: Option<Receiver<Result<Value>>>,
    exited_since: Option<Instant>,
    check_after: Instant,
    cancel_io: Arc<AtomicBool>,
    workers: Vec<thread::JoinHandle<()>>,
    shutdown: Option<Arc<AtomicUsize>>,
}

impl Pipe {
    pub fn spawn(
        name: &'static str,
        command: Command,
        shutdown: Option<Arc<AtomicUsize>>,
    ) -> Result<Self> {
        Self::spawn_framed(name, command, shutdown, Framing::Lines)
    }

    pub fn spawn_framed(
        name: &'static str,
        mut command: Command,
        shutdown: Option<Arc<AtomicUsize>>,
        framing: Framing,
    ) -> Result<Self> {
        for key in INHERITED_IDENTITY {
            command.env_remove(key);
        }
        let program = command.get_program().to_string_lossy().into_owned();
        let start_error = |error: io::Error| {
            if error.kind() == io::ErrorKind::NotFound {
                anyhow!(
                    "{name} (`{program}`) is not on PATH; install it and sign in, then try again"
                )
            } else {
                anyhow::Error::from(error).context(format!("start {name} (`{program}`)"))
            }
        };
        #[cfg(unix)]
        let (child, stdin, stdout) = {
            use std::os::unix::process::CommandExt;
            let mut child = command
                .process_group(0)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(start_error)?;
            let stdin = child.stdin.take().expect("piped stdin");
            let stdout = child.stdout.take().expect("piped stdout");
            OWNED_GROUPS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(child.id());
            (child, stdin, stdout)
        };
        #[cfg(windows)]
        let (child, job, stdin, stdout) = windows::spawn(&mut command).map_err(start_error)?;
        drop(command);
        let (input, writes) = mpsc::sync_channel::<Value>(64);
        let (reads, output) = mpsc::sync_channel(128);
        let mut pipe = Self {
            name,
            child,
            #[cfg(windows)]
            job: Some(job),
            input: Some(input),
            output: Some(output),
            shutdown,
            exited_since: None,
            check_after: Instant::now(),
            cancel_io: Arc::new(AtomicBool::new(false)),
            workers: Vec::new(),
        };
        #[cfg(unix)]
        let (stdin, stdout) = (
            unix::Io::new(stdin, pipe.cancel_io.clone())?,
            unix::Io::new(stdout, pipe.cancel_io.clone())?,
        );
        #[cfg(windows)]
        let (stdin, stdout) = (
            windows::Io::new(stdin, pipe.cancel_io.clone()),
            windows::Io::new(stdout, pipe.cancel_io.clone()),
        );
        let mut stdin = stdin;
        let mut stdout = BufReader::new(stdout);
        let write_errors = reads.clone();
        pipe.workers.push(thread::spawn(move || {
            for message in writes {
                let result = match framing {
                    Framing::Lines => serde_json::to_writer(&mut stdin, &message)
                        .map_err(io::Error::other)
                        .and_then(|_| stdin.write_all(b"\n")),
                    Framing::ContentLength => serde_json::to_vec(&message)
                        .map_err(io::Error::other)
                        .and_then(|body| {
                            stdin.write_all(
                                format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes(),
                            )?;
                            stdin.write_all(&body)
                        }),
                }
                .and_then(|_| stdin.flush());
                if let Err(error) = result {
                    let _ = write_errors.send(Err(error.into()));
                    break;
                }
            }
        }));
        pipe.workers.push(thread::spawn(move || {
            if let Framing::ContentLength = framing {
                let mut started = false;
                loop {
                    let message = read_framed(&mut stdout, name, &mut started);
                    let stop = message.is_err();
                    if reads.send(message).is_err() || stop {
                        break;
                    }
                }
                return;
            }
            let mut line = Vec::new();
            loop {
                line.clear();
                let result = (&mut stdout)
                    .take(MESSAGE_LIMIT + 1)
                    .read_until(b'\n', &mut line);
                let message = match result {
                    Ok(0) => Err(anyhow!("{name} closed its protocol stream")),
                    Ok(size) if size as u64 > MESSAGE_LIMIT => {
                        Err(anyhow!("{name} protocol message exceeds 8 MiB"))
                    }
                    Ok(_) if line.iter().all(u8::is_ascii_whitespace) => continue,
                    // A host prints plain text, such as "No conversation found", when
                    // it fails before its protocol starts; that text is the useful part.
                    Ok(_) => serde_json::from_slice(&line).map_err(|_| {
                        let text = String::from_utf8_lossy(&line);
                        let text: String = text.trim().chars().take(300).collect();
                        anyhow!("{name}: {text}")
                    }),
                    Err(error) => Err(error.into()),
                };
                let stop = message.is_err();
                if reads.send(message).is_err() || stop {
                    break;
                }
            }
        }));
        Ok(pipe)
    }

    fn output(&self) -> &Receiver<Result<Value>> {
        self.output.as_ref().expect("owned protocol receiver")
    }

    fn check_child(&mut self) -> Result<()> {
        let now = Instant::now();
        if now < self.check_after {
            return Ok(());
        }
        self.check_after = now + Duration::from_millis(50);
        if self.leader_exited()? {
            let first_seen = self.exited_since.get_or_insert_with(Instant::now);
            // Let the reader deliver buffered final frames. EOF can never
            // arrive if another process still holds the writer descriptor.
            if first_seen.elapsed() >= Duration::from_millis(100) {
                return Err(anyhow!(
                    "{} exited while its protocol stream was still open",
                    self.name
                ));
            }
        }
        Ok(())
    }

    fn leader_exited(&mut self) -> io::Result<bool> {
        #[cfg(unix)]
        return unix::leader_exited(self.child.id());
        #[cfg(not(unix))]
        self.child.try_wait().map(|status| status.is_some())
    }

    pub fn send(&self, message: Value) -> Result<()> {
        self.input
            .as_ref()
            .expect("pipe owned")
            .try_send(message)
            .map_err(|_| anyhow!("{} protocol write queue unavailable", self.name))
    }

    /// Returns the next message, or None when nothing is waiting.
    pub fn try_next(&mut self) -> Result<Option<Value>> {
        // A message already received is delivered before exit is reported.
        match self.output().try_recv() {
            Ok(message) => message.map(Some),
            Err(TryRecvError::Empty) => {
                self.check_child()?;
                Ok(None)
            }
            Err(TryRecvError::Disconnected) => Err(anyhow!("{} disconnected", self.name)),
        }
    }

    pub fn next_until(&mut self, deadline: Instant, waiting_for: &str) -> Result<Value> {
        loop {
            if self
                .shutdown
                .as_ref()
                .is_some_and(|signal| signal.load(Ordering::Relaxed) != 0)
            {
                return Err(anyhow!(
                    "interrupted while waiting for {} {waiting_for}",
                    self.name
                ));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self
                .output()
                .recv_timeout(left.min(Duration::from_millis(50)))
            {
                Ok(message) => return message,
                Err(RecvTimeoutError::Timeout) if !left.is_zero() => self.check_child()?,
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("waiting for {} {waiting_for}", self.name));
                }
            }
        }
    }

    /// Once the session has left its interactive loop, allow bounded waits
    /// for the host's shutdown protocol even if a signal ended the session.
    pub fn begin_close(&mut self) {
        self.shutdown = None;
    }
}

/// Reads one message framed by a `Content-Length` header block. `started`
/// records that a whole message has arrived: until then, a line that is
/// not one of the protocol's headers is the host's own text, such as an
/// error it printed before its protocol started, and is reported as such.
fn read_framed(stdout: &mut impl BufRead, name: &str, started: &mut bool) -> Result<Value> {
    let mut length: Option<u64> = None;
    let mut headers = false;
    let mut header = Vec::new();
    loop {
        header.clear();
        if (&mut *stdout).take(1024).read_until(b'\n', &mut header)? == 0 {
            return Err(anyhow!("{name} closed its protocol stream"));
        }
        let line = String::from_utf8_lossy(&header);
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            if headers {
                break;
            }
            continue;
        }
        let text = || {
            let text: String = line.trim().chars().take(300).collect();
            anyhow!("{name}: {text}")
        };
        match line.split_once(':') {
            Some((field, value)) if field.eq_ignore_ascii_case("content-length") => {
                let value = value
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| anyhow!("{name} sent an invalid message length"))?;
                if length.is_some_and(|length| length != value) {
                    return Err(anyhow!("{name} sent conflicting message lengths"));
                }
                length = Some(value);
            }
            Some((field, _)) if *started || field.eq_ignore_ascii_case("content-type") => {}
            _ => return Err(text()),
        }
        headers = true;
    }
    let length = length.with_context(|| format!("{name} sent a message without a length"))?;
    if length > MESSAGE_LIMIT {
        return Err(anyhow!("{name} protocol message exceeds 8 MiB"));
    }
    let mut body = vec![0; length as usize];
    stdout.read_exact(&mut body)?;
    let message = serde_json::from_slice(&body)
        .with_context(|| format!("{name} sent a malformed message"))?;
    *started = true;
    Ok(message)
}

impl Pipe {
    fn drain_until_exit(&mut self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        loop {
            if self.leader_exited().unwrap_or(false) {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let tick = left.min(Duration::from_millis(25));
            // Let the reader continue draining stdout while the host flushes
            // final messages. A full channel must not delay graceful exit.
            if let Err(RecvTimeoutError::Disconnected) = self.output().recv_timeout(tick) {
                thread::sleep(tick);
            }
        }
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        self.input.take();
        let exited = self.drain_until_exit(Duration::from_millis(1500));
        #[cfg(unix)]
        {
            let pid = self.child.id();
            // Keep the group leader unreaped until the last group signal. Its
            // PID then cannot be reused for an unrelated group during cleanup.
            if unix::signal_group(pid, libc::SIGTERM) {
                if exited {
                    // A tool may still own a pipe or be finishing in this group.
                    thread::sleep(Duration::from_millis(125));
                } else {
                    self.drain_until_exit(Duration::from_millis(1000));
                }
                unix::signal_group(pid, libc::SIGKILL);
            } else if !exited {
                let _ = self.child.kill();
            }
            OWNED_GROUPS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retain(|owned| *owned != pid);
        }
        #[cfg(windows)]
        drop(self.job.take());
        if exited || self.drain_until_exit(Duration::from_millis(250)) {
            let _ = self.child.wait();
        }
        self.cancel_io.store(true, Ordering::Relaxed);
        self.output.take(); // wake any worker blocked on a full channel
        #[cfg(unix)]
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
        #[cfg(windows)]
        windows::finish_workers(&mut self.workers);
    }
}

#[cfg(unix)]
mod unix {
    use super::{Arc, AtomicBool, Ordering, Read, Write, io};
    use std::os::fd::AsRawFd;

    pub fn leader_exited(pid: u32) -> io::Result<bool> {
        // SAFETY: waitid initializes info when an event is available. POSIX
        // zeroes si_pid for WNOHANG without an event. WNOWAIT leaves it waitable.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            if libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
            ) != 0
            {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    return Ok(false);
                }
                return Err(error);
            }
            Ok(info.si_pid() != 0)
        }
    }

    pub fn signal_group(pid: u32, signal: libc::c_int) -> bool {
        // SAFETY: This group was created by Command and its PID is still owned.
        unsafe { libc::kill(-(pid as i32), signal) == 0 }
    }

    pub struct Io<T> {
        inner: T,
        cancel: Arc<AtomicBool>,
    }

    impl<T: AsRawFd> Io<T> {
        pub fn new(inner: T, cancel: Arc<AtomicBool>) -> io::Result<Self> {
            // SAFETY: This is the parent's owned end of the protocol pipe.
            unsafe {
                let fd = inner.as_raw_fd();
                let flags = libc::fcntl(fd, libc::F_GETFL);
                if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(Self { inner, cancel })
        }

        fn access(
            &mut self,
            events: libc::c_short,
            mut call: impl FnMut(&mut T) -> io::Result<usize>,
        ) -> io::Result<usize> {
            let mut fd = libc::pollfd {
                fd: self.inner.as_raw_fd(),
                events,
                revents: 0,
            };
            while !self.cancel.load(Ordering::Relaxed) {
                match call(&mut self.inner) {
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        // SAFETY: poll has one live descriptor and a bounded wait.
                        if unsafe { libc::poll(&mut fd, 1, 50) } < 0 {
                            let error = io::Error::last_os_error();
                            if error.kind() != io::ErrorKind::Interrupted {
                                return Err(error);
                            }
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    result => return result,
                }
            }
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "protocol I/O cancelled",
            ))
        }
    }

    impl<T: Read + AsRawFd> Read for Io<T> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.access(libc::POLLIN, |inner| inner.read(buf))
        }
    }

    impl<T: Write + AsRawFd> Write for Io<T> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.access(libc::POLLOUT, |inner| inner.write(buf))
        }

        fn flush(&mut self) -> io::Result<()> {
            self.inner.flush()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(input: &[u8]) -> Vec<Result<Value>> {
        let mut reader = BufReader::new(input);
        let mut started = false;
        let mut read = Vec::new();
        loop {
            let message = read_framed(&mut reader, "Host", &mut started);
            let stop = message.is_err();
            read.push(message);
            if stop {
                return read;
            }
        }
    }

    fn error(result: &Result<Value>) -> String {
        format!("{:#}", result.as_ref().unwrap_err())
    }

    #[test]
    fn framed_messages_follow_their_headers() {
        let read = frames(
            b"Content-Length: 7\r\nContent-Type: application/json\r\n\r\n{\"a\":1}\
              Content-Length: 2\r\nX-Later: kept\r\n\r\n{}",
        );
        assert_eq!(read[0].as_ref().unwrap(), &serde_json::json!({"a": 1}));
        assert_eq!(read[1].as_ref().unwrap(), &serde_json::json!({}));
        assert_eq!(error(&read[2]), "Host closed its protocol stream");
    }

    #[test]
    fn a_header_block_without_a_valid_length_is_an_error() {
        let read = frames(b"Content-Length: many\r\n\r\n{}");
        assert_eq!(error(&read[0]), "Host sent an invalid message length");
        let read = frames(b"Content-Length: 2\r\nContent-Length: 3\r\n\r\n{}");
        assert_eq!(error(&read[0]), "Host sent conflicting message lengths");
        let read = frames(b"Content-Length: 2\r\n\r\n{}Content-Type: x\r\n\r\n{}");
        assert_eq!(error(&read[1]), "Host sent a message without a length");
    }

    #[test]
    fn text_before_the_protocol_is_the_hosts_error() {
        let read = frames(b"Error: Not authenticated\nContent-Length: 2\r\n\r\n{}");
        assert_eq!(error(&read[0]), "Host: Error: Not authenticated");
        let read = frames(b"Offline mode requires a provider\n");
        assert_eq!(error(&read[0]), "Host: Offline mode requires a provider");
    }
}
