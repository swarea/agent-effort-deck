//! Host-independent parts of a managed agent session.

use crate::engine::{Capability, Deck};
use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{self, BufRead, BufReader, Read, Write},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

pub const RPC_TIMEOUT: Duration = Duration::from_secs(15);
const MESSAGE_LIMIT: u64 = 8 * 1024 * 1024;

/// A child process that speaks newline-delimited JSON on stdio.
pub struct Pipe {
    name: &'static str,
    child: Child,
    input: Option<SyncSender<Value>>,
    output: Receiver<Result<Value>>,
    shutdown: Option<Arc<AtomicUsize>>,
}

impl Pipe {
    pub fn spawn(
        name: &'static str,
        mut command: Command,
        shutdown: Option<Arc<AtomicUsize>>,
    ) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let program = command.get_program().to_string_lossy().into_owned();
        let mut child = match command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(anyhow!(
                    "{name} (`{program}`) is not on PATH; install it and sign in, then try again"
                ));
            }
            Err(error) => return Err(error).with_context(|| format!("start {name} (`{program}`)")),
        };
        let mut stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        let (input, writes) = mpsc::sync_channel::<Value>(64);
        let (reads, output) = mpsc::sync_channel(128);
        let write_errors = reads.clone();
        thread::spawn(move || {
            for message in writes {
                let result = serde_json::to_writer(&mut stdin, &message)
                    .map_err(io::Error::other)
                    .and_then(|_| stdin.write_all(b"\n"))
                    .and_then(|_| stdin.flush());
                if let Err(error) = result {
                    let _ = write_errors.send(Err(error.into()));
                    break;
                }
            }
        });
        thread::spawn(move || {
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
        });
        Ok(Self {
            name,
            child,
            input: Some(input),
            output,
            shutdown,
        })
    }

    pub fn send(&self, message: Value) -> Result<()> {
        self.input
            .as_ref()
            .expect("pipe owned")
            .try_send(message)
            .map_err(|_| anyhow!("{} protocol write queue unavailable", self.name))
    }

    /// Returns the next message, or None when nothing is waiting.
    pub fn try_next(&self) -> Result<Option<Value>> {
        match self.output.try_recv() {
            Ok(message) => message.map(Some),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(anyhow!("{} disconnected", self.name)),
        }
    }

    pub fn next_until(&self, deadline: Instant, waiting_for: &str) -> Result<Value> {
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
                .output
                .recv_timeout(left.min(Duration::from_millis(50)))
            {
                Ok(message) => return message,
                Err(RecvTimeoutError::Timeout) if !left.is_zero() => continue,
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("waiting for {} {waiting_for}", self.name));
                }
            }
        }
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        // Closing stdin asks the host to finish; it may still be saving the
        // session or writing a final result. Then ask the process group to
        // terminate, and kill it only if it is still running.
        self.input.take();
        let exited = |child: &mut Child, wait: Duration| {
            let deadline = std::time::Instant::now() + wait;
            while std::time::Instant::now() < deadline {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    return true;
                }
                thread::sleep(Duration::from_millis(25));
            }
            false
        };
        if exited(&mut self.child, Duration::from_millis(1500)) {
            return;
        }
        #[cfg(unix)]
        // SAFETY: This process group was created solely for this child.
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGTERM);
        }
        if exited(&mut self.child, Duration::from_millis(1000)) {
            return;
        }
        #[cfg(unix)]
        // SAFETY: As above.
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub const INSTRUCTIONS: &str = "This session runs under Agent Effort Deck (AED). An operator's instrument governs the model and reasoning effort; the host applies changes at the boundary aed_status reports. Use aed_status for the current charge, target, and host configuration. Use aed_request_resources to ask the operator for help if it would benefit the task. A request does not add charge. Continue useful work with the current resources. Keep the work in this managed session and leave capability changes to the operator.";

pub const STATUS_DESCRIPTION: &str =
    "Read the current AED charge, critical state, target, and host-reported settings.";
pub const REQUEST_DESCRIPTION: &str =
    "Ask the AED operator for resources without changing charge, model, or effort.";

pub fn request_schema() -> Value {
    json!({"type":"object","properties":{
        "capability":{"type":"string","description":"The capability requested."},
        "reason":{"type":"string","description":"Briefly explain the task or decision that needs it."},
        "urgent":{"type":"boolean"}
     },"required":["capability","reason"],"additionalProperties":false})
}

pub fn empty_schema() -> Value {
    json!({"type":"object","properties":{},"additionalProperties":false})
}

#[derive(Serialize)]
pub struct ResourceRequest {
    pub capability: String,
    pub reason: String,
    pub urgent: bool,
}

/// A request the operator has seen, until a recovery meets it.
pub struct OpenRequest {
    pub request: ResourceRequest,
    pub at: Instant,
    /// The deck's capability rank when the agent asked.
    pub rank: usize,
    pub repeats: u64,
    pub met_at: Option<Instant>,
    /// The agent has been told the request was met.
    pub told: bool,
}

/// How long a met request stays on the instrument.
const MET_DISPLAY: Duration = Duration::from_secs(6);

/// Whether the agent is working or waiting on the operator.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    Working,
    Waiting,
    Blocked,
}

/// Token counts exactly as the host reported them, under the host's own
/// field names. Hosts count differently (for example, whether cached input
/// is part of the input count), so AED does not convert or combine them.
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize)]
pub struct Usage {
    /// Where the host reported the counts, such as `message.usage`.
    pub source: &'static str,
    #[serde(flatten)]
    pub fields: std::collections::BTreeMap<String, u64>,
}

impl Usage {
    /// Takes the top-level counts of a host usage object.
    pub fn native(source: &'static str, value: &Value) -> Option<Self> {
        let fields: std::collections::BTreeMap<_, _> = value
            .as_object()?
            .iter()
            .filter_map(|(key, count)| Some((key.clone(), count.as_u64()?)))
            .collect();
        (!fields.is_empty()).then_some(Self { source, fields })
    }
}

/// A problem the host reported with the provider or account, kept with the
/// host's own code. `kind` groups codes for the operator; it is AED's term.
#[derive(Clone, PartialEq, Debug, Serialize)]
pub struct HostIssue {
    pub kind: &'static str,
    /// The host's own code, such as Codex's `usageLimitExceeded`.
    pub native: String,
    /// The host said it is retrying.
    pub retrying: bool,
}

impl HostIssue {
    pub fn blocks_work(&self) -> bool {
        matches!(
            self.kind,
            "usage_limit"
                | "rate_limit"
                | "auth"
                | "auth_changed"
                | "billing"
                | "model_unavailable"
                | "overloaded"
                | "connection"
        )
    }

    pub fn notice(&self, host: &str) -> String {
        let what = match self.kind {
            "usage_limit" => "Usage limit reached",
            "rate_limit" => "Rate limited",
            "overloaded" => "Provider overloaded",
            "auth" => "Sign-in or authorization failed",
            "auth_changed" => "Authentication changed. Reopen with the original native environment",
            "billing" => "Billing or account problem",
            "context_limit" => "Context window full",
            "connection" => "Connection to the provider failed",
            "server_error" => "Provider error",
            "model_unavailable" => "Model unavailable",
            _ => "Host error",
        };
        let retrying = if self.retrying { "; retrying" } else { "" };
        format!("{what} ({host}: {}){retrying}.", self.native)
    }
}

/// What the host reported about the cost of a model switch before making it.
#[derive(Clone, PartialEq, Debug, Serialize)]
pub struct SwitchCost {
    pub from_model: String,
    pub to_model: String,
    pub context_tokens: Option<u64>,
    pub prompt_cache_warm: Option<bool>,
    pub estimated_cache_write_usd: Option<f64>,
}

pub fn parse_resource_request(args: &Value) -> Option<ResourceRequest> {
    let text = |field| {
        let value = args[field].as_str()?.trim();
        (!value.is_empty() && value.len() <= 480 && !value.chars().any(char::is_control))
            .then(|| value.to_owned())
    };
    Some(ResourceRequest {
        capability: text("capability")?,
        reason: text("reason")?,
        urgent: args.get("urgent").map_or(Some(false), Value::as_bool)?,
    })
}

pub struct Approval {
    pub id: Value,
    pub description: String,
    pub can_accept: bool,
    /// The host's proposed input, returned unchanged on approval.
    pub input: Value,
}

/// Where the host applies a changed target.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Boundary {
    NextTurn,
    NextModelCall,
}

#[derive(Serialize)]
pub struct HostState {
    pub host: &'static str,
    pub phase: &'static str,
    pub applies_at: Boundary,
    pub requested: Option<Capability>,
    pub confirmed: Capability,
    pub turn_settings: Option<Capability>,
    /// The model the host reported serving, when it reports one.
    pub observed_model: Option<String>,
    pub observation_count: u64,
    pub transition_rejected: bool,
    pub pending: bool,
    pub blocked_switches: u64,
    /// Model switches from another source that the host reported making.
    pub unguarded_switches: u64,
    /// The latest provider or account problem the host reported.
    pub host_issue: Option<HostIssue>,
    /// The host's version as it reported it, once known.
    pub host_version: Option<String>,
    pub activity: Activity,
    /// The host served a model other than the one it confirmed.
    pub observed_mismatch: bool,
    pub last_switch: Option<SwitchCost>,
    /// The host's own ID for the session (Claude Code) or thread (Codex),
    /// once the host has saved it.
    pub native_id: Option<String>,
}

/// Operator-facing state shared by every host adapter.
#[derive(Default)]
pub struct Session {
    pub notice: String,
    pub rejected: bool,
    pub restored_prompt: Option<String>,
    pub approvals: VecDeque<Approval>,
    pub resource_request: Option<OpenRequest>,
    pub output: String,
    message_start: usize,
    pub turn_result: Option<String>,
    /// The host's latest usage report.
    pub usage_latest: Option<Usage>,
    /// The host's cumulative report: per turn or per thread, as named by its source.
    pub usage_total: Option<Usage>,
    pub resource_requests: u64,
    pub status_reads: u64,
}

impl Session {
    pub fn reject(&mut self, prompt: String, reason: impl Into<String>) {
        self.rejected = true;
        self.notice = reason.into();
        self.restored_prompt = Some(prompt);
    }

    /// Starts a turn's transcript with the operator's prompt.
    pub fn begin_turn(&mut self, prompt: &str) {
        self.output.clear();
        self.message_start = 0;
        self.finish_message(&format!("› {}", prompt.trim()));
        self.turn_result = None;
        self.usage_latest = None;
    }

    /// Marks an open request met once the deck rises above where it stood,
    /// and clears it after a short display.
    pub fn track_request(&mut self, deck: &Deck) {
        if let Some(open) = &mut self.resource_request {
            if open.met_at.is_none() && deck.rank() > open.rank {
                open.met_at = Some(Instant::now());
            }
            if open.met_at.is_some_and(|at| at.elapsed() >= MET_DISPLAY) {
                self.resource_request = None;
            }
        }
    }

    pub fn request_status(&self) -> Value {
        match &self.resource_request {
            None => Value::Null,
            Some(open) => json!({
                "capability": open.request.capability,
                "age_seconds": open.at.elapsed().as_secs(),
                "repeats": open.repeats,
                "status": if open.met_at.is_some() { "met" } else { "open" },
            }),
        }
    }

    pub fn append_output(&mut self, text: &str) {
        self.output.push_str(text);
        if self.output.len() > 128 * 1024 {
            let mut keep_from = self.output.len() - 96 * 1024;
            while !self.output.is_char_boundary(keep_from) {
                keep_from += 1;
            }
            self.output.drain(..keep_from);
            self.message_start = self.message_start.saturating_sub(keep_from);
        }
    }

    pub fn finish_message(&mut self, text: &str) {
        self.output.truncate(self.message_start);
        self.append_output(text);
        self.append_output("\n\n");
        self.message_start = self.output.len();
    }

    /// Answers an AED tool call. Returns success and the text for the agent.
    pub fn tool_call(
        &mut self,
        tool: &str,
        args: &Value,
        deck: &Deck,
        mut status: Value,
    ) -> (bool, String) {
        match tool {
            "aed_status" => {
                self.status_reads += 1;
                status["resource_request"] = self.request_status();
                (true, status.to_string())
            }
            "aed_request_resources" => match parse_resource_request(args) {
                Some(request) => {
                    self.resource_requests += 1;
                    let reply = match &mut self.resource_request {
                        Some(open) if open.met_at.is_none() => {
                            open.request = request;
                            open.repeats += 1;
                            format!(
                                "Your request from {}s ago is still open; it now shows this text. Charge and capability are unchanged.",
                                open.at.elapsed().as_secs()
                            )
                        }
                        _ => {
                            self.resource_request = Some(OpenRequest {
                                request,
                                at: Instant::now(),
                                rank: deck.rank(),
                                repeats: 0,
                                met_at: None,
                                told: false,
                            });
                            "Delivered to the operator. Charge and capability are unchanged. aed_status shows when a recovery meets it.".into()
                        }
                    };
                    (true, reply)
                }
                None => (
                    false,
                    "Provide a brief capability and reason, with optional urgent boolean.".into(),
                ),
            },
            _ => (false, "AED tool unavailable.".into()),
        }
    }
}

/// Restore the recorded policy, or explicitly rebase it on a new selection.
pub fn resumed_deck(
    record: &crate::store::Record,
    host: &str,
    still_offered: bool,
    names: &[String],
    select: impl FnOnce(&[String]) -> Result<Vec<crate::engine::Tier>>,
) -> Result<Deck> {
    if !names.is_empty() {
        let tiers = select(names)?;
        if tiers != record.tiers {
            let mut saved = record.deck;
            if let Some(current) = tiers
                .iter()
                .position(|tier| tier.model == record.tiers[saved.tier].model)
            {
                saved.tier = current;
            }
            return Deck::rebase(tiers, record.tuning, saved);
        }
    } else if !still_offered {
        let models: Vec<_> = record
            .tiers
            .iter()
            .map(|tier| tier.model.as_str())
            .collect();
        return Err(anyhow!(
            "{host} no longer offers the recorded tiers ({}) with the same effort levels; resume with --tiers or --preset to choose new ones",
            models.join(", ")
        ));
    }
    Deck::restore(record.tiers.clone(), record.tuning, record.deck)
}

pub fn status(deck: &Deck, host: &HostState, note: &str) -> Value {
    json!({"active":true,"resources":deck.snapshot(),"host":host,"effective_note":note})
}

/// A managed agent session driven by the terminal instrument.
/// Render a native epoch-second reset as time remaining, without using it to
/// infer whether the provider will accept another request.
pub fn reset_remaining(reset: u64) -> String {
    let seconds = reset.saturating_sub(crate::store::now_unix());
    match seconds {
        0 => "reset time passed".into(),
        1..=59 => format!("resets in {seconds}s"),
        60..=3599 => format!("resets in {}m", seconds.div_ceil(60)),
        _ => format!("resets in {}h {}m", seconds / 3600, seconds % 3600 / 60),
    }
}

pub trait Agent {
    fn name(&self) -> &'static str;
    fn ui(&self) -> &Session;
    fn ui_mut(&mut self) -> &mut Session;
    fn ready(&self) -> bool;
    fn routing(&self) -> &crate::store::NativeRouting;
    fn provider_details(&self) -> Vec<String>;
    fn refresh_provider_details(&mut self) -> Result<()>;
    fn activity(&self) -> Activity;
    fn state(&self, deck: &Deck) -> HostState;
    fn submit(&mut self, deck: &Deck, prompt: String) -> Result<()>;
    fn poll(&mut self, deck: &Deck) -> Result<()>;
    fn decide(&mut self, approve: bool) -> Result<()>;
    fn interrupt(&mut self) -> Result<()>;
}
