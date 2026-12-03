//! Host-independent parts of a managed agent session.

use crate::engine::{Capability, Deck};
use anyhow::{Result, anyhow};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub use crate::process::Pipe;
pub const RPC_TIMEOUT: Duration = Duration::from_secs(15);

pub const INSTRUCTIONS: &str = "This session runs under Agent Effort Deck (AED). An operator's instrument governs the model and reasoning effort; the host applies changes at the boundary aed_status reports. Use aed_status for the current charge, target, and host configuration. Use aed_request_resources to ask the operator for help if it would benefit the task. A request does not add charge. Continue useful work with the current resources. Keep the work in this managed session and leave capability changes to the operator.";

pub const STATUS_DESCRIPTION: &str =
    "Read the current AED charge, critical state, target, and host-reported settings.";
pub const REQUEST_DESCRIPTION: &str =
    "Ask the AED operator for resources without changing charge, model, or effort.";

/// The model of a tier as the operator names it: `MODEL`, or
/// `MODEL=EFFORT/EFFORT` to govern only those efforts, lowest first.
pub fn tier_model(name: &str) -> &str {
    name.split_once('=').map_or(name, |(model, _)| model)
}

/// The efforts a tier governs: every level the host lists for the model, in
/// the host's order, or the operator's choice of them in the operator's
/// order. Hosts name levels their own way, and a provider's own variants
/// need not run from least to most effort.
pub fn tier_efforts(name: &str, offered: &[String]) -> Result<Vec<String>> {
    let Some((model, chosen)) = name.split_once('=') else {
        return Ok(offered.to_vec());
    };
    let mut efforts: Vec<String> = Vec::new();
    for effort in chosen.split('/').map(str::trim) {
        if !offered.iter().any(|level| level == effort) {
            return Err(anyhow!(
                "{model} offers {}, not {effort:?}",
                if offered.is_empty() {
                    "no levels".to_owned()
                } else {
                    offered.join(", ")
                }
            ));
        }
        if efforts.iter().any(|seen| seen == effort) {
            return Err(anyhow!("{name} names {effort} twice"));
        }
        efforts.push(effort.to_owned());
    }
    Ok(efforts)
}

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

/// A request shown to the operator until the host confirms a higher deck target.
pub struct OpenRequest {
    pub request: ResourceRequest,
    pub at: Instant,
    /// The deck's capability rank when the agent asked.
    pub rank: usize,
    pub repeats: u64,
    pub deck_raised: bool,
    pub confirmed_at: Option<Instant>,
    /// The agent has been told about the confirmed recovery.
    pub told: bool,
}

/// How long a confirmed recovery stays on the instrument.
const RECOVERY_DISPLAY: Duration = Duration::from_secs(6);

impl OpenRequest {
    pub fn label(&self) -> &'static str {
        if self.confirmed_at.is_some() {
            "REQUEST · HOST CONFIRMED"
        } else if self.deck_raised {
            "REQUEST · AWAITING HOST"
        } else if self.request.urgent {
            "URGENT REQUEST"
        } else {
            "RESOURCE REQUEST"
        }
    }
}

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

/// A tool input for an approval: the first of `fields` it has as text, or
/// its JSON cut to 600 bytes.
/// Starts the operator's prompt in the conversation.
pub const PROMPT_MARK: &str = "› ";
/// Starts a line recording a tool the agent started.
pub const TOOL_MARK: &str = "⚙ ";
/// Start lines recording the operator's answers to tool requests.
pub const APPROVED_MARK: &str = "✓ ";
pub const DECLINED_MARK: &str = "✗ ";
/// Starts the line for a turn that ended without completing.
pub const END_MARK: &str = "■ ";

pub fn summarize(input: &Value, fields: &[&str]) -> String {
    fields
        .iter()
        .find_map(|field| input[field].as_str().map(str::to_owned))
        .unwrap_or_else(|| {
            let mut text = input.to_string();
            if text.len() > 600 {
                let mut end = 600;
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
            }
            text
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
    /// A model from the next turn, an effort from the next model call.
    ModelNextTurn,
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
    /// The effort the host reported using, for hosts that report one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_effort: Option<String>,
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
    /// The host's own ID for the session (Claude Code, Pi) or thread
    /// (Codex), once the host has saved it.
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
    /// The conversation: earlier turns, then the current one from
    /// `turn_start`. Each turn opens with the prompt and records the agent's
    /// messages and the tools it started.
    output: String,
    output_revision: u64,
    output_offset: usize,
    message_start: usize,
    turn_start: usize,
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

    /// Starts a turn with the operator's prompt; earlier turns stay above.
    pub fn begin_turn(&mut self, prompt: &str) {
        self.output.truncate(self.message_start);
        self.turn_start = self.output.len();
        self.finish_message(&format!("{PROMPT_MARK}{}", prompt.trim()));
        self.turn_result = None;
        self.usage_latest = None;
    }

    /// Tracks a recovery at the host's configuration boundary.
    pub fn track_request(&mut self, deck: &Deck, host: &HostState) {
        if let Some(open) = &mut self.resource_request {
            if open.confirmed_at.is_none() {
                open.deck_raised = deck.rank() > open.rank;
                if open.deck_raised && !host.pending && host.confirmed == deck.target() {
                    open.confirmed_at = Some(Instant::now());
                }
            }
            if open
                .confirmed_at
                .is_some_and(|at| at.elapsed() >= RECOVERY_DISPLAY)
            {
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
                "status": if open.confirmed_at.is_some() {
                    "host_confirmed"
                } else if open.deck_raised {
                    "deck_raised"
                } else {
                    "open"
                },
            }),
        }
    }

    pub fn append_output(&mut self, text: &str) {
        self.output_revision += 1;
        self.output.push_str(text);
        if self.output.len() > 128 * 1024 {
            let mut keep_from = self.output.len() - 96 * 1024;
            while !self.output.is_char_boundary(keep_from) {
                keep_from += 1;
            }
            self.output.drain(..keep_from);
            self.output_offset += keep_from;
            self.message_start = self.message_start.saturating_sub(keep_from);
            self.turn_start = self.turn_start.saturating_sub(keep_from);
        }
    }

    pub fn output(&self) -> (&str, u64) {
        (&self.output, self.output_revision)
    }

    pub fn output_offset(&self) -> usize {
        self.output_offset
    }

    /// Where the current turn begins in `output`.
    pub fn turn_start(&self) -> usize {
        self.turn_start
    }

    /// Records a tool the agent started, as one line of the conversation.
    pub fn note_tool(&mut self, name: &str, detail: &str) {
        self.note(TOOL_MARK, name, detail);
    }

    /// Records how a turn ended; one that did not complete leaves a line in
    /// the conversation.
    pub fn end_turn(&mut self, result: &str) {
        if result != "completed" {
            self.note(END_MARK, &format!("turn {result}"), "");
        }
        self.turn_result = Some(result.to_owned());
    }

    /// Records the operator's answer to a tool request.
    pub fn note_decision(&mut self, approval: &Approval, approved: bool) {
        let (mark, word) = if approved {
            (APPROVED_MARK, "approved")
        } else {
            (DECLINED_MARK, "declined")
        };
        // The request's kind and its subject: "Command  ls", "Tool Bash  ls".
        let detail = approval
            .description
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .take(2)
            .collect::<Vec<_>>()
            .join("  ");
        self.note(mark, word, &detail);
    }

    fn note(&mut self, mark: &str, name: &str, detail: &str) {
        let detail: String = detail
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .filter(|ch| !ch.is_control())
            .take(120)
            .collect();
        // Text streamed for a message that will not be finished, as in an
        // interrupted turn, stays above the line.
        if self.output.len() > self.message_start && !self.output.ends_with('\n') {
            self.append_output("\n");
        }
        self.append_output(mark);
        self.append_output(name);
        if !detail.is_empty() {
            self.append_output("  ");
            self.append_output(&detail);
        }
        self.append_output("\n");
        self.message_start = self.output.len();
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
                        Some(open) if open.confirmed_at.is_none() => {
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
                                deck_raised: false,
                                confirmed_at: None,
                                told: false,
                            });
                            "Delivered to the operator. Charge and capability are unchanged. aed_status tracks whether the deck rises and the host confirms the new settings.".into()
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

/// A saved policy retains its own effort order and subset.
pub fn saved_tiers_offered(
    saved: &[crate::engine::Tier],
    select: impl FnOnce(&[String]) -> Result<Vec<crate::engine::Tier>>,
) -> bool {
    let models: Vec<_> = saved.iter().map(|tier| tier.model.clone()).collect();
    select(&models).is_ok_and(|offered| {
        offered.len() == saved.len()
            && saved.iter().zip(offered).all(|(saved, offered)| {
                saved.model == offered.model
                    && saved
                        .efforts
                        .iter()
                        .all(|effort| offered.efforts.contains(effort))
            })
    })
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
            "{host} is missing a recorded model or effort from ({}); resume with --tiers or --preset to choose new ones",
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
    /// The native session or thread this instance runs, known from launch.
    /// It becomes resumable, and is recorded, once its first turn starts.
    fn session_id(&self) -> &str;
    fn provider_details(&self) -> Vec<String>;
    fn refresh_provider_details(&mut self) -> Result<()>;
    fn activity(&self) -> Activity;
    fn state(&self, deck: &Deck) -> HostState;
    fn submit(&mut self, deck: &Deck, prompt: String) -> Result<()>;
    fn poll(&mut self, deck: &Deck) -> Result<()>;
    fn decide(&mut self, approve: bool) -> Result<()>;
    fn interrupt(&mut self) -> Result<()>;
}
