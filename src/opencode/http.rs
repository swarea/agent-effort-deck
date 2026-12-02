//! The client side of the loopback server AED starts for OpenCode: JSON
//! requests, the event stream (server-sent events) and the WebSocket on which
//! AED hosts its MCP tools.
//!
//! It speaks HTTP/1.1 only to `127.0.0.1`, on the port that server reported,
//! with the password AED generated for it. There is no TLS, proxy, redirect
//! or connection reuse: each request opens its own connection and closes it.
//! A general HTTP client would add a dependency for nothing this needs.
//!
//! Every read is bounded. A request has one deadline for its whole exchange.
//! The event stream and the WebSocket are read on threads that wake at least
//! every `POLL` to notice that AED is closing, so closing never depends on a
//! platform waking a blocked read.

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

/// The largest response, event or socket message AED reads.
const LIMIT: usize = 8 * 1024 * 1024;
const HEAD_LIMIT: usize = 64 * 1024;
/// How often a stream thread checks whether AED is closing.
const POLL: Duration = Duration::from_millis(200);
/// How long opening the event stream or the WebSocket may take.
const OPEN: Duration = Duration::from_secs(5);
const WEBSOCKET_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// The server AED started: its loopback port and AED's credential for it.
#[derive(Clone)]
pub struct Endpoint {
    address: SocketAddr,
    authorization: String,
}

pub struct Response {
    pub status: u16,
    /// The parsed JSON body, or null for an empty one.
    pub body: Value,
}

impl Response {
    /// The body of a successful response, or the server's message.
    pub fn ok(self, what: &str) -> Result<Value> {
        if (200..300).contains(&self.status) {
            return Ok(self.body);
        }
        let message = self.body["message"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("HTTP {}", self.status));
        bail!("{what}: {message}")
    }
}

/// A connection's reads: within a deadline while one is set, otherwise
/// until AED stops the reader. Timeouts never reach the layers above, so a
/// partly read line or frame is never lost to one.
struct Guarded {
    stream: TcpStream,
    deadline: Option<Instant>,
    stop: Arc<AtomicBool>,
}

impl Read for Guarded {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "OpenCode connection closed by AED",
                ));
            }
            let wait = match self.deadline {
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "OpenCode did not answer in time",
                        ));
                    }
                    left.min(POLL)
                }
                None => POLL,
            };
            self.stream.set_read_timeout(Some(wait))?;
            match self.stream.read(buf) {
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }
}

impl Endpoint {
    /// Accepts only `http://127.0.0.1:PORT`, as `serve --hostname 127.0.0.1` reports it.
    pub fn new(url: &str, password: &str) -> Result<Self> {
        let port = url
            .strip_prefix("http://127.0.0.1:")
            .map(|port| port.trim_end_matches('/'))
            .and_then(|port| port.parse::<u16>().ok())
            .filter(|port| *port != 0)
            .with_context(|| format!("OpenCode reported an unexpected server address {url:?}"))?;
        Ok(Self {
            address: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            authorization: format!(
                "Basic {}",
                base64(format!("opencode:{password}").as_bytes())
            ),
        })
    }

    /// Connects and sends a request head (and body) by `deadline`.
    fn open(&self, request: &[u8], deadline: Instant) -> Result<BufReader<Guarded>> {
        let left = deadline.saturating_duration_since(Instant::now());
        ensure!(!left.is_zero(), "OpenCode did not answer in time");
        let mut stream = TcpStream::connect_timeout(&self.address, left)
            .with_context(|| format!("connect to OpenCode at {}", self.address))?;
        stream.set_nodelay(true)?;
        let left = deadline.saturating_duration_since(Instant::now());
        stream.set_write_timeout(Some(left.max(Duration::from_millis(1))))?;
        stream.write_all(request)?;
        Ok(BufReader::new(Guarded {
            stream,
            deadline: Some(deadline),
            stop: Arc::new(AtomicBool::new(false)),
        }))
    }

    fn head(&self, method: &str, target: &str, extra: &str) -> String {
        format!(
            "{method} {target} HTTP/1.1\r\nHost: {}\r\nAuthorization: {}\r\n{extra}\r\n",
            self.address, self.authorization
        )
    }

    /// Sends one request and reads its whole response within `timeout`.
    pub fn request(
        &self,
        method: &str,
        target: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Response> {
        let deadline = Instant::now() + timeout;
        let body = body.map(Value::to_string).unwrap_or_default();
        let extra = format!(
            "Accept: application/json\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        );
        let mut request = self.head(method, target, &extra).into_bytes();
        request.extend_from_slice(body.as_bytes());
        let mut reader = self.open(&request, deadline)?;
        let (status, headers) = read_head(&mut reader)?;
        // These statuses never carry a body.
        let bytes = if matches!(status, 204 | 304) {
            Vec::new()
        } else {
            read_body(&mut reader, &headers)?
        };
        let body = if bytes.iter().all(u8::is_ascii_whitespace) {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or_else(|_| {
                let text: String = String::from_utf8_lossy(&bytes).chars().take(300).collect();
                serde_json::json!({ "message": text })
            })
        };
        Ok(Response { status, body })
    }

    /// Opens the server's event stream and reads it on its own thread.
    pub fn events(&self, target: &str) -> Result<Events> {
        let head = self.head(
            "GET",
            target,
            "Accept: text/event-stream\r\nCache-Control: no-cache\r\n",
        );
        let mut reader = self.open(head.as_bytes(), Instant::now() + OPEN)?;
        let (status, headers) = read_head(&mut reader)?;
        ensure!(
            status == 200,
            "OpenCode refused its event stream (HTTP {status})"
        );
        // Events arrive whenever the server has them.
        reader.get_mut().deadline = None;
        let stop = reader.get_ref().stop.clone();
        let control = reader.get_ref().stream.try_clone()?;
        let chunked = header(&headers, "transfer-encoding")
            .is_some_and(|value| value.eq_ignore_ascii_case("chunked"));
        let body: Box<dyn Read + Send> = if chunked {
            Box::new(Chunked::new(reader))
        } else {
            Box::new(reader)
        };
        let (sender, receiver) = mpsc::sync_channel(1024);
        let worker = thread::spawn(move || {
            let mut lines = BufReader::new(body);
            let mut data = String::new();
            let mut line = String::new();
            loop {
                line.clear();
                let read = (&mut lines).take(LIMIT as u64 + 1).read_line(&mut line);
                let message = match read {
                    Ok(0) => Err(anyhow!("OpenCode closed its event stream")),
                    // The whole event, over all its data lines, is bounded.
                    Ok(size) if size + data.len() > LIMIT => {
                        Err(anyhow!("OpenCode event exceeds 8 MiB"))
                    }
                    Ok(_) => {
                        let line = line.trim_end_matches(['\r', '\n']);
                        if let Some(value) = line.strip_prefix("data:") {
                            if !data.is_empty() {
                                data.push('\n');
                            }
                            data.push_str(value.strip_prefix(' ').unwrap_or(value));
                            continue;
                        }
                        if !line.is_empty() || data.is_empty() {
                            continue;
                        }
                        let parsed = serde_json::from_str(&data)
                            .map_err(|_| anyhow!("OpenCode sent an unreadable event"));
                        data.clear();
                        parsed
                    }
                    Err(error) => Err(anyhow::Error::from(error).context("OpenCode event stream")),
                };
                let stop = message.is_err();
                if sender.send(message).is_err() || stop {
                    break;
                }
            }
        });
        Ok(Events {
            stop,
            control,
            receiver: Some(receiver),
            worker: Some(worker),
        })
    }

    /// Opens a WebSocket and reads its text messages as JSON on its own thread.
    pub fn socket(&self, target: &str) -> Result<Socket> {
        let mut key = [0u8; 16];
        crate::platform::random(&mut key)?;
        let key = base64(&key);
        let extra = format!(
            "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n",
        );
        let mut reader = self.open(
            self.head("GET", target, &extra).as_bytes(),
            Instant::now() + OPEN,
        )?;
        let (status, headers) = read_head(&mut reader)?;
        ensure!(
            status == 101
                && header(&headers, "upgrade")
                    .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
                && header(&headers, "sec-websocket-accept") == Some(accept(&key).as_str()),
            "OpenCode refused AED's tool connection (HTTP {status})"
        );
        reader.get_mut().deadline = None;
        let stop = reader.get_ref().stop.clone();
        let control = reader.get_ref().stream.try_clone()?;
        let writer = reader.get_ref().stream.try_clone()?;
        writer.set_write_timeout(Some(OPEN))?;
        let writer = Arc::new(Mutex::new(writer));
        let pong = writer.clone();
        let (sender, receiver) = mpsc::sync_channel(64);
        let worker = thread::spawn(move || {
            let mut message = Vec::new();
            loop {
                let frame = match read_frame(&mut reader) {
                    Ok(frame) => frame,
                    Err(error) => {
                        let _ = sender.send(Err(error.context("AED's OpenCode tool connection")));
                        break;
                    }
                };
                let (fin, opcode, payload) = frame;
                let result = match opcode {
                    0x9 => write_frame(&pong, 0xA, &payload).map(|_| None),
                    0xA => Ok(None),
                    0x8 => Err(anyhow!("OpenCode closed AED's tool connection")),
                    0x0..=0x2 => {
                        message.extend_from_slice(&payload);
                        if message.len() > LIMIT {
                            Err(anyhow!("OpenCode tool message exceeds 8 MiB"))
                        } else if fin {
                            let parsed = serde_json::from_slice(&message)
                                .map_err(|_| anyhow!("OpenCode sent an unreadable tool message"));
                            message.clear();
                            parsed.map(Some)
                        } else {
                            Ok(None)
                        }
                    }
                    _ => Err(anyhow!("OpenCode sent an unknown WebSocket frame")),
                };
                match result {
                    Ok(None) => {}
                    Ok(Some(value)) => {
                        if sender.send(Ok(value)).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = sender.send(Err(error));
                        break;
                    }
                }
            }
        });
        Ok(Socket {
            writer,
            stop,
            control,
            receiver: Some(receiver),
            worker: Some(worker),
        })
    }
}

/// Stops a stream thread: it notices the flag within `POLL`, and the
/// shutdown only makes that sooner where the platform wakes the read.
fn stop_worker(
    stop: &AtomicBool,
    control: &TcpStream,
    receiver: &mut Option<Receiver<Result<Value>>>,
    worker: &mut Option<thread::JoinHandle<()>>,
) {
    stop.store(true, Ordering::Relaxed);
    let _ = control.shutdown(Shutdown::Both);
    // A thread blocked on a full channel wakes when the receiver goes.
    receiver.take();
    if let Some(worker) = worker.take() {
        let _ = worker.join();
    }
}

/// The server's event stream, read on a thread until dropped.
pub struct Events {
    stop: Arc<AtomicBool>,
    control: TcpStream,
    receiver: Option<Receiver<Result<Value>>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Events {
    pub fn try_next(&self) -> Result<Option<Value>> {
        receive(self.receiver.as_ref().expect("event receiver"), None)
    }

    pub fn next_until(&self, deadline: Instant) -> Result<Option<Value>> {
        receive(
            self.receiver.as_ref().expect("event receiver"),
            Some(deadline),
        )
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        stop_worker(
            &self.stop,
            &self.control,
            &mut self.receiver,
            &mut self.worker,
        );
    }
}

/// A client WebSocket: text messages out, JSON messages in.
pub struct Socket {
    writer: Arc<Mutex<TcpStream>>,
    stop: Arc<AtomicBool>,
    control: TcpStream,
    receiver: Option<Receiver<Result<Value>>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Socket {
    pub fn send(&self, message: &Value) -> Result<()> {
        write_frame(&self.writer, 0x1, message.to_string().as_bytes())
    }

    pub fn try_next(&self) -> Result<Option<Value>> {
        receive(self.receiver.as_ref().expect("socket receiver"), None)
    }

    pub fn next_until(&self, deadline: Instant) -> Result<Option<Value>> {
        receive(
            self.receiver.as_ref().expect("socket receiver"),
            Some(deadline),
        )
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = write_frame(&self.writer, 0x8, &1000u16.to_be_bytes());
        stop_worker(
            &self.stop,
            &self.control,
            &mut self.receiver,
            &mut self.worker,
        );
    }
}

/// The next message: at once, or by `deadline`. None when nothing came.
fn receive(receiver: &Receiver<Result<Value>>, deadline: Option<Instant>) -> Result<Option<Value>> {
    match deadline {
        None => match receiver.try_recv() {
            Ok(message) => message.map(Some),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(anyhow!("OpenCode connection ended")),
        },
        Some(deadline) => {
            let left = deadline.saturating_duration_since(Instant::now());
            match receiver.recv_timeout(left) {
                Ok(message) => message.map(Some),
                Err(RecvTimeoutError::Timeout) => Ok(None),
                Err(RecvTimeoutError::Disconnected) => Err(anyhow!("OpenCode connection ended")),
            }
        }
    }
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn read_head(reader: &mut impl BufRead) -> Result<(u16, Vec<(String, String)>)> {
    let mut total = 0;
    let mut line = String::new();
    let mut next = |line: &mut String| -> Result<()> {
        line.clear();
        let read = reader
            .take((HEAD_LIMIT - total) as u64)
            .read_line(line)
            .context("read an OpenCode response")?;
        total += read;
        ensure!(
            read > 0 && line.ends_with('\n'),
            "OpenCode ended a response early"
        );
        Ok(())
    };
    next(&mut line)?;
    let status = line
        .strip_prefix("HTTP/1.1 ")
        .or_else(|| line.strip_prefix("HTTP/1.0 "))
        .and_then(|rest| rest.get(..3))
        .and_then(|code| code.parse().ok())
        .context("OpenCode sent an unreadable response")?;
    let mut headers = Vec::new();
    loop {
        next(&mut line)?;
        let field = line.trim_end_matches(['\r', '\n']);
        if field.is_empty() {
            return Ok((status, headers));
        }
        if let Some((key, value)) = field.split_once(':') {
            headers.push((key.trim().to_owned(), value.trim().to_owned()));
        }
    }
}

fn read_body(reader: &mut impl BufRead, headers: &[(String, String)]) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    if header(headers, "transfer-encoding")
        .is_some_and(|value| value.eq_ignore_ascii_case("chunked"))
    {
        Chunked::new(reader)
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut body)?;
    } else if let Some(length) = header(headers, "content-length") {
        let length: usize = length
            .parse()
            .context("OpenCode sent an unreadable length")?;
        ensure!(length <= LIMIT, "OpenCode response exceeds 8 MiB");
        body.resize(length, 0);
        reader.read_exact(&mut body)?;
    } else {
        reader.take(LIMIT as u64 + 1).read_to_end(&mut body)?;
    }
    ensure!(body.len() <= LIMIT, "OpenCode response exceeds 8 MiB");
    Ok(body)
}

/// A chunked transfer-encoded body as plain bytes.
struct Chunked<R> {
    inner: R,
    left: usize,
    done: bool,
}

impl<R: BufRead> Chunked<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            left: 0,
            done: false,
        }
    }

    fn size_line(&mut self) -> io::Result<usize> {
        let mut line = String::new();
        (&mut self.inner).take(1024).read_line(&mut line)?;
        let size = line.trim().split(';').next().unwrap_or_default();
        usize::from_str_radix(size, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk size"))
    }
}

impl<R: BufRead> Read for Chunked<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            self.left = self.size_line()?;
            if self.left == 0 {
                self.done = true;
                return Ok(0);
            }
        }
        let wanted = buf.len().min(self.left);
        let read = self.inner.read(&mut buf[..wanted])?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= read;
        if self.left == 0 {
            let mut end = [0u8; 2];
            self.inner.read_exact(&mut end)?;
            if &end != b"\r\n" {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "chunk without its line end",
                ));
            }
        }
        Ok(read)
    }
}

/// Reads one frame: final flag, opcode and payload. A server never masks.
fn read_frame(reader: &mut impl Read) -> Result<(bool, u8, Vec<u8>)> {
    let mut head = [0u8; 2];
    reader.read_exact(&mut head)?;
    let fin = head[0] & 0x80 != 0;
    let opcode = head[0] & 0x0f;
    ensure!(
        head[1] & 0x80 == 0,
        "OpenCode sent a masked WebSocket frame"
    );
    let length = match head[1] & 0x7f {
        126 => {
            let mut size = [0u8; 2];
            reader.read_exact(&mut size)?;
            u16::from_be_bytes(size) as u64
        }
        127 => {
            let mut size = [0u8; 8];
            reader.read_exact(&mut size)?;
            u64::from_be_bytes(size)
        }
        size => size as u64,
    };
    ensure!(
        length <= LIMIT as u64,
        "OpenCode tool message exceeds 8 MiB"
    );
    let mut payload = vec![0u8; length as usize];
    reader.read_exact(&mut payload)?;
    Ok((fin, opcode, payload))
}

/// Writes one final frame, masked as a client must.
fn write_frame(writer: &Mutex<TcpStream>, opcode: u8, payload: &[u8]) -> Result<()> {
    let mut frame = vec![0x80 | opcode];
    match payload.len() {
        size @ 0..=125 => frame.push(0x80 | size as u8),
        size @ 126..=0xffff => {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(size as u16).to_be_bytes());
        }
        size => {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(size as u64).to_be_bytes());
        }
    }
    let mut mask = [0u8; 4];
    crate::platform::random(&mut mask)?;
    frame.extend_from_slice(&mask);
    frame.extend(
        payload
            .iter()
            .enumerate()
            .map(|(index, byte)| byte ^ mask[index % 4]),
    );
    let mut stream = writer
        .lock()
        .map_err(|_| anyhow!("AED's OpenCode tool connection failed"))?;
    stream.write_all(&frame)?;
    Ok(())
}

/// The `Sec-WebSocket-Accept` a server owes for `key`.
fn accept(key: &str) -> String {
    base64(&sha1(format!("{key}{WEBSOCKET_GUID}").as_bytes()))
}

/// SHA-1, only to check the WebSocket handshake.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in message.chunks(64) {
        let mut words = [0u32; 80];
        for (index, word) in block.chunks(4).enumerate() {
            words[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (index, word) in words.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut digest = [0u8; 20];
    for (index, value) in state.iter().enumerate() {
        digest[index * 4..index * 4 + 4].copy_from_slice(&value.to_be_bytes());
    }
    digest
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let value = (chunk[0] as u32) << 16
            | (*chunk.get(1).unwrap_or(&0) as u32) << 8
            | *chunk.get(2).unwrap_or(&0) as u32;
        for index in 0..4 {
            if index <= chunk.len() {
                text.push(ALPHABET[(value >> (18 - 6 * index) & 0x3f) as usize] as char);
            } else {
                text.push('=');
            }
        }
    }
    text
}

/// Percent-encodes a query value.
pub fn query(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard_alphabet() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"opencode:secret"), "b3BlbmNvZGU6c2VjcmV0");
    }

    #[test]
    fn the_handshake_accept_follows_rfc_6455() {
        let hex: String = sha1(b"abc").iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn queries_escape_everything_but_unreserved_path_characters() {
        assert_eq!(query("/home/a b/ü&x"), "/home/a%20b/%C3%BC%26x");
    }

    #[test]
    fn chunked_bodies_decode_and_need_their_line_ends() {
        let raw = b"4\r\nWiki\r\n6;ext=1\r\npedia \r\n0\r\n\r\n";
        let mut text = String::new();
        Chunked::new(&raw[..]).read_to_string(&mut text).unwrap();
        assert_eq!(text, "Wikipedia ");
        let mut text = String::new();
        assert!(
            Chunked::new(&b"4\r\nWikiXX0\r\n\r\n"[..])
                .read_to_string(&mut text)
                .is_err()
        );
    }

    #[test]
    fn only_loopback_addresses_are_accepted() {
        assert!(Endpoint::new("http://127.0.0.1:4096", "pw").is_ok());
        assert!(Endpoint::new("http://127.0.0.1:0", "pw").is_err());
        assert!(Endpoint::new("http://0.0.0.0:4096", "pw").is_err());
        assert!(Endpoint::new("https://127.0.0.1:4096", "pw").is_err());
    }

    #[test]
    fn server_frames_are_read_unmasked_and_refused_masked() {
        let mut frame = vec![0x81, 5];
        frame.extend(b"hello");
        let (fin, opcode, payload) = read_frame(&mut &frame[..]).unwrap();
        assert!(fin);
        assert_eq!(opcode, 1);
        assert_eq!(payload, b"hello");
        let masked = [0x81, 0x80 | 1, 1, 2, 3, 4, b'x' ^ 1];
        assert!(read_frame(&mut &masked[..]).is_err());
    }

    #[test]
    fn a_request_that_is_never_answered_ends_at_its_deadline() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // Accept and hold the connection without answering.
        let held = thread::spawn(move || listener.accept().map(|(stream, _)| stream));
        let endpoint = Endpoint::new(&format!("http://127.0.0.1:{port}"), "pw").unwrap();
        let started = Instant::now();
        let result = endpoint.request("GET", "/", None, Duration::from_millis(400));
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(held.join());
    }
}
