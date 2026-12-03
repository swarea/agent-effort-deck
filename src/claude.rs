//! A managed Claude Code session over the CLI's stream-json control protocol.
//!
//! AED owns a `claude -p` process with the operator's existing sign-in. It
//! applies model and effort together in one `apply_flag_settings` request,
//! which the host uses from the next internal model call, and confirms the
//! result with `get_settings`. A `PreModelSwitch` hook refuses model switches
//! that AED did not issue. Each response reports the model that served it.
//! The native session is saved, so AED can resume it later.

use crate::{
    engine::{Capability, Condition, Deck, Tier, Tuning},
    session::{
        Activity, Agent, Approval, Boundary, HostIssue, HostState, INSTRUCTIONS, Pipe,
        REQUEST_DESCRIPTION, RPC_TIMEOUT, STATUS_DESCRIPTION, Session, SwitchCost, Usage,
        empty_schema, request_schema,
    },
    store::{NativeEnvironment, NativeRouting, Record},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    process::Command,
    sync::{Arc, atomic::AtomicUsize},
    time::{Duration, Instant},
};

pub fn environment(selected: Option<&std::path::Path>) -> Result<NativeEnvironment> {
    NativeEnvironment::resolve(selected, "CLAUDE_CONFIG_DIR", ".claude")
}
/// Tools that run work under a model or effort the session does not govern.
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(75);
const DELEGATION_TOOLS: [&str; 3] = ["Agent", "Task", "Workflow"];
/// Operator commands that change capability outside the deck.
const CAPABILITY_COMMANDS: [&str; 6] = [
    "/model",
    "/effort",
    "/fast",
    "/config",
    "/ultracode",
    "/advisor",
];
const AED_TOOLS: [&str; 2] = ["mcp__aed__aed_status", "mcp__aed__aed_request_resources"];
const NOTE: &str = "Claude Code applies settings from the next model call and confirms them through get_settings. observed_model is the model each response reported. Effort has no per-response attestation.";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub value: String,
    #[serde(default)]
    pub resolved_model: Option<String>,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub supported_effort_levels: Option<Vec<String>>,
}

impl Model {
    fn id(&self) -> &str {
        self.resolved_model.as_deref().unwrap_or(&self.value)
    }
}

struct Config {
    target: Capability,
    steps: VecDeque<Value>,
    waiting: String,
    failed: bool,
    /// Only re-reads settings, without asking for a change.
    verify: bool,
    deadline: Instant,
}

#[derive(Default)]
struct Provider {
    subscription: Option<String>,
    reading: Option<(String, Instant)>,
    note: Option<&'static str>,
    windows: BTreeMap<String, UsageWindow>,
    last_event: Option<RateEvent>,
}

#[derive(Deserialize)]
struct UsageWindow {
    utilization: Option<f64>,
    resets_at: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RateEvent {
    status: String,
    rate_limit_type: Option<String>,
    resets_at: Option<u64>,
    overage_status: Option<String>,
}

pub struct Live {
    pipe: Pipe,
    next_id: u64,
    running: bool,
    queued: Option<String>,
    config: Option<Config>,
    requested: Option<Capability>,
    confirmed: Capability,
    turn_settings: Option<Capability>,
    observed: Option<String>,
    observation_count: u64,
    /// A target the host refused. AED retries once the deck moves on.
    refused: Option<Capability>,
    blocked_switches: u64,
    interrupt_id: Option<String>,
    session_id: String,
    last_switch: Option<SwitchCost>,
    last_message: Option<String>,
    /// Distinct responses since the host last confirmed its settings.
    calls_since_confirm: u32,
    observed_mismatch: bool,
    /// The host has saved at least one turn of this session.
    resumable: bool,
    /// The tier and critical episode the agent was last told about.
    told_model: String,
    told_critical: bool,
    host_version: Option<String>,
    unguarded_switches: u64,
    host_issue: Option<HostIssue>,
    routing: NativeRouting,
    provider: Provider,
    ui: Session,
}

/// Starts a new native session with this ID, or resumes one.
pub enum Launch {
    New(String),
    Resume(String),
    Fork {
        source: String,
        id: String,
    },
    /// Reads the catalog and leaves no saved session.
    Catalog,
}

fn command(launch: &Launch, environment: &NativeEnvironment) -> Command {
    let mut command = crate::process::command("claude");
    environment.apply(&mut command, "CLAUDE_CONFIG_DIR");
    let mcp = json!({"mcpServers":{"aed":{"type":"sdk","name":"aed"}}});
    command.args([
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-prompt-tool",
        "stdio",
        "--disallowedTools",
        &DELEGATION_TOOLS.join(","),
        "--allowedTools",
        &AED_TOOLS.join(","),
        "--mcp-config",
        &mcp.to_string(),
        "--append-system-prompt",
        INSTRUCTIONS,
    ]);
    match launch {
        Launch::New(id) => command.args(["--session-id", id]),
        Launch::Resume(id) => command.args(["--resume", id]),
        Launch::Fork { source, id } => {
            command.args(["--resume", source, "--fork-session", "--session-id", id])
        }
        Launch::Catalog => command.arg("--no-session-persistence"),
    };
    command
}

impl Live {
    fn connect(
        launch: Launch,
        environment: &NativeEnvironment,
        shutdown: Option<Arc<AtomicUsize>>,
    ) -> Result<(Self, Value)> {
        let resumed = matches!(launch, Launch::Resume(_));
        let session_id = match &launch {
            Launch::New(id) | Launch::Resume(id) | Launch::Fork { id, .. } => id.clone(),
            Launch::Catalog => String::new(),
        };
        let mut live = Self {
            pipe: Pipe::spawn("Claude Code", command(&launch, environment), shutdown)?,
            next_id: 0,
            running: false,
            queued: None,
            config: None,
            requested: None,
            confirmed: Capability {
                model: String::new(),
                effort: String::new(),
            },
            turn_settings: None,
            observed: None,
            observation_count: 0,
            refused: None,
            blocked_switches: 0,
            interrupt_id: None,
            session_id,
            last_switch: None,
            last_message: None,
            calls_since_confirm: 0,
            observed_mismatch: false,
            resumable: resumed,
            told_model: String::new(),
            told_critical: false,
            host_version: None,
            unguarded_switches: 0,
            host_issue: None,
            routing: NativeRouting::default(),
            provider: Provider::default(),
            ui: Session::default(),
        };
        let id = live.control(json!({
            "subtype":"initialize",
            "hooks":{
                "PreModelSwitch":[{"hookCallbackIds":["aed_model_switch"],"onFailure":"block"}],
                "PostToolUse":[{"hookCallbackIds":["aed_transition"]}],
                "PostModelSwitch":[{"hookCallbackIds":["aed_model_switched"]}]
            },
            "sdkMcpServers":["aed"]
        }))?;
        // Claude Code answers once the user's SessionStart hooks have run,
        // and each hook may take up to its own timeout, 60 s by default.
        let reply = live.wait_reply_within(&id, "initialize", INITIALIZE_TIMEOUT)?;
        ensure!(
            reply["hooks_applied"] == true && reply["hook_on_failure_supported"] == true,
            "Claude Code did not register AED's model switch guard"
        );
        Ok((live, reply))
    }

    /// Starts a new managed session, or resumes a recorded one with its deck.
    pub fn start(
        names: &[String],
        tuning: Tuning,
        resume: Option<&Record>,
        fork_native: Option<&str>,
        environment: &NativeEnvironment,
        shutdown: Arc<AtomicUsize>,
    ) -> Result<(Self, Deck)> {
        let launch = match (resume, fork_native) {
            (Some(record), _) => Launch::Resume(record.native_id.clone()),
            (_, Some(source)) => Launch::Fork {
                source: source.into(),
                id: crate::store::new_session_id()?,
            },
            _ => Launch::New(crate::store::new_session_id()?),
        };
        let (mut live, reply) = Self::connect(launch, environment, Some(shutdown))?;
        live.routing.provider = reply["account"]["apiProvider"].as_str().map(str::to_owned);
        live.provider.subscription = reply["account"]["subscriptionType"]
            .as_str()
            .map(str::to_owned);
        if let Some(record) = resume {
            record.routing.verify(&live.routing)?;
        }
        let models: Vec<Model> = serde_json::from_value(reply["models"].clone())
            .context("Claude Code returned an unreadable model catalog")?;
        let deck = match resume {
            Some(record) => {
                let offered = record.tiers.iter().all(|tier| {
                    models.iter().any(|model| {
                        model.id() == tier.model
                            && model
                                .supported_effort_levels
                                .as_ref()
                                .is_some_and(|offered| {
                                    tier.efforts.iter().all(|effort| offered.contains(effort))
                                })
                    })
                });
                crate::session::resumed_deck(record, "Claude Code", offered, names, |names| {
                    select_tiers(&models, names)
                })?
            }
            None if names.is_empty() => {
                let id = live.control(json!({"subtype":"get_settings"}))?;
                let reply = live.wait_reply(&id, "read the current model")?;
                let model = reply["applied"]["model"].as_str()
                    .context("Claude Code did not report its current model; choose --tiers from aed models claude")?;
                Deck::new(select_tiers(&models, &[model.to_owned()])?, tuning)?
            }
            None => Deck::new(select_tiers(&models, names)?, tuning)?,
        };
        let target = deck.target();
        live.begin_config(target.clone())?;
        let deadline = Instant::now() + RPC_TIMEOUT;
        while live.config.is_some() {
            let message = live.pipe.next_until(deadline, "initial settings")?;
            live.handle(message, None)?;
        }
        ensure!(
            live.confirmed == target,
            "Claude Code applied {} / {}, expected {} / {}. {}",
            live.confirmed.model,
            live.confirmed.effort,
            target.model,
            target.effort,
            live.ui.notice
        );
        live.host_version = reply["claude_code_version"].as_str().map(str::to_owned);
        live.ui.rejected = false;
        live.ui.notice.clear();
        live.told_model = target.model;
        Ok((live, deck))
    }

    fn control(&mut self, request: Value) -> Result<String> {
        self.next_id += 1;
        let id = format!("aed-{}", self.next_id);
        self.pipe
            .send(json!({"type":"control_request","request_id":id.clone(),"request":request}))?;
        Ok(id)
    }

    fn reply(&self, request_id: &Value, response: Value) -> Result<()> {
        self.pipe.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":request_id,"response":response}}))
    }

    fn refuse(&self, request_id: &Value, error: &str) -> Result<()> {
        self.pipe.send(json!({"type":"control_response","response":{
            "subtype":"error","request_id":request_id,"error":error}}))
    }

    fn wait_reply(&mut self, id: &str, what: &str) -> Result<Value> {
        self.wait_reply_within(id, what, RPC_TIMEOUT)
    }

    fn wait_reply_within(&mut self, id: &str, what: &str, limit: Duration) -> Result<Value> {
        let deadline = Instant::now() + limit;
        loop {
            let message = self.pipe.next_until(deadline, what)?;
            if message["type"] == "control_response" && message["response"]["request_id"] == id {
                return control_result(&message["response"]).with_context(|| what.to_owned());
            }
            self.handle(message, None)?;
        }
    }

    fn begin_config(&mut self, target: Capability) -> Result<()> {
        let mut steps = VecDeque::new();
        let verify = target == self.confirmed;
        if !verify {
            // One request carries model and effort, so no model call can start
            // between them. The host ignores some invalid values without an
            // error, so get_settings decides what was applied.
            let mut settings = json!({"effortLevel":target.effort,"ultracode":false});
            if target.model != self.confirmed.model {
                settings["model"] = json!(target.model);
            }
            steps.push_back(json!({"subtype":"apply_flag_settings","settings":settings}));
        }
        steps.push_back(json!({"subtype":"get_settings"}));
        let first = steps.pop_front().expect("settings read");
        let waiting = self.control(first)?;
        // A re-read of the current settings asks for nothing new.
        if !verify {
            self.requested = Some(target.clone());
        }
        self.config = Some(Config {
            target,
            steps,
            waiting,
            failed: false,
            verify,
            deadline: Instant::now() + RPC_TIMEOUT,
        });
        Ok(())
    }

    /// Re-reads the host settings so drift from another path is visible.
    fn verify(&mut self) -> Result<()> {
        if self.config.is_none() {
            let target = self.confirmed.clone();
            self.begin_config(target)?;
        }
        Ok(())
    }

    fn config_reply(&mut self, response: &Value) -> Result<()> {
        let Some(config) = self.config.as_mut() else {
            return Ok(());
        };
        let result = control_result(response);
        if let Err(error) = &result {
            if !config.failed {
                config.failed = true;
                self.ui.rejected = true;
                self.ui.notice = format!("Settings rejected. {error}");
                self.refused = Some(config.target.clone());
            }
            config
                .steps
                .retain(|step| step["subtype"] == "get_settings");
        }
        if let Some(step) = config.steps.pop_front() {
            let id = self.control(step)?;
            self.config.as_mut().expect("config").waiting = id;
            return Ok(());
        }
        let config = self.config.take().expect("config");
        let applied = &result.context("Claude Code did not report its settings")?["applied"];
        ensure!(
            applied["ultracode"] != true,
            "Claude Code enabled ultracode orchestration"
        );
        let applied = Capability {
            model: applied["model"]
                .as_str()
                .context("Claude Code did not report a model")?
                .to_owned(),
            effort: applied["effort"]
                .as_str()
                .context("Claude Code did not report an effort")?
                .to_owned(),
        };
        if config.verify && applied != self.confirmed {
            self.ui.notice = format!(
                "Host settings drifted to {} / {}. Restoring the deck target.",
                applied.model, applied.effort
            );
        }
        // Only a change starts the count of responses that may predate it,
        // so a re-read after a run does not hide a mismatch.
        if !config.verify || applied != self.confirmed {
            self.calls_since_confirm = 0;
        }
        self.confirmed = applied;
        if !config.verify && !config.failed && self.confirmed != config.target {
            self.ui.rejected = true;
            self.ui.notice = "Claude Code reported different settings.".into();
            self.refused = Some(config.target);
        }
        Ok(())
    }

    fn send_turn(&mut self, prompt: String) -> Result<()> {
        self.pipe.send(
            json!({"type":"user","message":{"role":"user","content":&prompt},
            "parent_tool_use_id":null,"session_id":""}),
        )?;
        self.running = true;
        self.resumable = true;
        self.turn_settings = Some(self.confirmed.clone());
        self.interrupt_id = None;
        self.ui.begin_turn(&prompt);
        Ok(())
    }

    fn handle(&mut self, message: Value, deck: Option<&Deck>) -> Result<()> {
        match message["type"].as_str() {
            Some("control_request") => self.handle_request(&message, deck),
            Some("control_response") => {
                let response = &message["response"];
                let id = &response["request_id"];
                if self
                    .provider
                    .reading
                    .as_ref()
                    .is_some_and(|(wait, _)| id == wait)
                {
                    self.provider.reading = None;
                    match control_result(response) {
                        Ok(result) => {
                            self.provider.windows.clear();
                            if result["rate_limits_available"] == true
                                && let Some(windows) = result["rate_limits"].as_object()
                            {
                                for (name, value) in windows {
                                    if let Ok(window) =
                                        serde_json::from_value::<UsageWindow>(value.clone())
                                    {
                                        self.provider.windows.insert(name.clone(), window);
                                    }
                                }
                            }
                            self.provider.note =
                                self.provider.windows.is_empty().then_some(
                                    "Claude Code reported no subscription usage windows.",
                                );
                        }
                        Err(_) => {
                            self.provider.note =
                                Some("Claude Code could not read subscription usage.")
                        }
                    }
                } else if self
                    .config
                    .as_ref()
                    .is_some_and(|config| *id == config.waiting)
                {
                    self.config_reply(response)?;
                } else if self.interrupt_id.as_ref().is_some_and(|wait| id == wait)
                    && let Err(error) = control_result(response)
                {
                    self.interrupt_id = None;
                    self.ui.notice = format!("Interrupt rejected. {error}");
                }
                Ok(())
            }
            Some("system") => {
                match message["subtype"].as_str() {
                    Some("init") => {
                        if let Some(id) = message["session_id"].as_str() {
                            ensure!(
                                id == self.session_id,
                                "Claude Code opened a different session than requested"
                            );
                        }
                        self.host_version =
                            message["claude_code_version"].as_str().map(str::to_owned);
                        let tools = message["tools"].as_array().context("missing tool list")?;
                        if let Some(tool) = DELEGATION_TOOLS
                            .iter()
                            .find(|name| tools.iter().any(|tool| tool == **name))
                        {
                            bail!("Claude Code left the {tool} delegation tool enabled");
                        }
                    }
                    Some("api_retry") => {
                        let native = message["error"].as_str().unwrap_or("unknown");
                        self.report(native, true);
                    }
                    Some(subtype) if subtype.starts_with("model_refusal") => {
                        self.ui.notice = "Claude Code reported a model refusal fallback.".into();
                    }
                    _ => {}
                }
                Ok(())
            }
            Some("rate_limit_event") => {
                if let Ok(event) = serde_json::from_value(message["rate_limit_info"].clone()) {
                    self.provider.last_event = Some(event);
                }
                Ok(())
            }
            Some("assistant") if message["parent_tool_use_id"].is_null() => {
                let reply = &message["message"];
                if let Some(native) = message["error"].as_str() {
                    self.report(native, false);
                }
                let id = reply["id"].as_str().map(str::to_owned);
                // A response arrives as several messages that share its ID.
                let new_call = id.is_some() && id != self.last_message;
                if let Some(model) = reply["model"]
                    .as_str()
                    .filter(|model| *model != "<synthetic>")
                {
                    if message["error"].is_null() {
                        self.host_issue = None;
                    }
                    if new_call {
                        self.last_message = id;
                        self.calls_since_confirm += 1;
                        self.observation_count += 1;
                    }
                    // Later messages of a response carry its fuller usage.
                    if let Some(usage) = Usage::native("message.usage", &reply["usage"]) {
                        self.ui.usage_latest = Some(usage);
                    }
                    // The first response after a confirmation may have started before it.
                    let settled = self.config.is_none() && self.calls_since_confirm >= 2;
                    let mismatch = model != self.confirmed.model;
                    if mismatch && settled && !self.observed_mismatch {
                        self.ui.notice = format!(
                            "Claude Code served {model} while confirmed for {}.",
                            self.confirmed.model
                        );
                    }
                    self.observed_mismatch = mismatch && (settled || self.observed_mismatch);
                    self.observed = Some(model.to_owned());
                }
                for block in reply["content"].as_array().into_iter().flatten() {
                    if block["type"] == "text"
                        && let Some(text) = block["text"].as_str()
                    {
                        self.ui.finish_message(text);
                    } else if block["type"] == "tool_use" {
                        let detail = crate::session::summarize(
                            &block["input"],
                            &[
                                "command",
                                "file_path",
                                "path",
                                "pattern",
                                "url",
                                "description",
                            ],
                        );
                        self.ui
                            .note_tool(block["name"].as_str().unwrap_or("tool"), &detail);
                    }
                }
                Ok(())
            }
            Some("result") if self.running => {
                self.running = false;
                if message["is_error"] == false {
                    self.host_issue = None;
                }
                if let Some(usage) = Usage::native("result.usage", &message["usage"]) {
                    self.ui.usage_total = Some(usage);
                }
                self.ui.approvals.clear();
                let subtype = message["subtype"].as_str().unwrap_or("unknown");
                let interrupted = self.interrupt_id.take().is_some();
                self.ui.end_turn(match subtype {
                    "success" if !interrupted => "completed",
                    _ if interrupted => "interrupted",
                    other => other,
                });
                if !(self.ui.rejected && self.ui.notice.starts_with("Settings")) {
                    self.ui.notice = if interrupted {
                        "Turn interrupted.".into()
                    } else if message["is_error"] == true || subtype != "success" {
                        let detail = message["result"]
                            .as_str()
                            .or_else(|| message["errors"][0].as_str())
                            .unwrap_or_default();
                        format!("Turn {subtype}. {detail}")
                    } else {
                        "Turn complete.".into()
                    };
                }
                self.verify()
            }
            _ => Ok(()),
        }
    }

    fn handle_request(&mut self, message: &Value, deck: Option<&Deck>) -> Result<()> {
        let id = &message["request_id"];
        let request = &message["request"];
        match request["subtype"].as_str() {
            Some("hook_callback") if request["callback_id"] == "aed_model_switch" => {
                let input = &request["input"];
                let to_model = input["to_model"].as_str().unwrap_or_default();
                let expected = input["source"] == "sdk"
                    && self
                        .config
                        .as_ref()
                        .is_some_and(|config| !config.verify && config.target.model == to_model);
                if expected {
                    self.last_switch = Some(SwitchCost {
                        from_model: input["from_model"].as_str().unwrap_or_default().into(),
                        to_model: to_model.into(),
                        context_tokens: input["context_tokens"].as_u64(),
                        prompt_cache_warm: input["prompt_cache_warm"].as_bool(),
                        estimated_cache_write_usd: input["estimated_cache_write_usd"].as_f64(),
                    });
                } else {
                    self.blocked_switches += 1;
                    self.ui.notice = format!(
                        "Blocked a {} model switch to {to_model}.",
                        input["source"].as_str().unwrap_or("host")
                    );
                }
                self.reply(
                    id,
                    json!({"hookSpecificOutput":{"hookEventName":"PreModelSwitch",
                    "permissionDecision":if expected {"allow"} else {"deny"},
                    "permissionDecisionReason":"Agent Effort Deck governs the model for this session."}}),
                )
            }
            Some("hook_callback") if request["callback_id"] == "aed_model_switched" => {
                // A switch reported after the fact that AED did not make, such
                // as a fallback, which the pre-switch guard does not see.
                let input = &request["input"];
                if input["source"] != "sdk" {
                    self.unguarded_switches += 1;
                    self.ui.notice = format!(
                        "Claude Code switched to {} ({}).",
                        input["to_model"].as_str().unwrap_or("another model"),
                        input["source"].as_str().unwrap_or("host")
                    );
                }
                self.reply(id, json!({}))
            }
            Some("hook_callback") if request["callback_id"] == "aed_transition" => {
                let context = deck.and_then(|deck| self.transition_note(deck));
                let response = match context {
                    Some(text) => json!({"hookSpecificOutput":{
                        "hookEventName":"PostToolUse","additionalContext":text}}),
                    None => json!({}),
                };
                self.reply(id, response)
            }
            Some("mcp_message") if request["server_name"] == "aed" => {
                let response = self.mcp(&request["message"], deck);
                self.reply(id, json!({"mcp_response":response}))
            }
            Some("can_use_tool") => {
                let tool = request["tool_name"].as_str().unwrap_or_default();
                let input = request["input"].clone();
                if AED_TOOLS.contains(&tool) {
                    return self.reply(id, json!({"behavior":"allow","updatedInput":input}));
                }
                if !self.running {
                    return self.reply(
                        id,
                        json!({"behavior":"deny","message":"No active AED turn."}),
                    );
                }
                let summary =
                    crate::session::summarize(&input, &["command", "file_path", "url", "pattern"]);
                let reason = request["decision_reason"].as_str().unwrap_or_default();
                self.ui.approvals.push_back(Approval {
                    id: id.clone(),
                    description: format!("Tool {tool}\n{summary}\n{reason}"),
                    can_accept: true,
                    input,
                });
                Ok(())
            }
            _ => self.refuse(id, "AED does not handle this request"),
        }
    }

    fn report(&mut self, native: &str, retrying: bool) {
        let kind = match native {
            "rate_limit" => "rate_limit",
            "overloaded" => "overloaded",
            "authentication_failed"
            | "oauth_org_not_allowed"
            | "verification_required"
            | "cloud_credential_error" => "auth",
            "billing_error" | "account_on_hold" => "billing",
            "model_not_found" => "model_unavailable",
            "server_error" => "server_error",
            _ => "other",
        };
        let issue = HostIssue {
            kind,
            native: native.to_owned(),
            retrying,
        };
        self.ui.notice = issue.notice("Claude Code");
        self.host_issue = Some(issue);
    }

    /// A short note for the agent after a tool call, only when its tier
    /// changed or a critical period began since it was last told.
    fn transition_note(&mut self, deck: &Deck) -> Option<String> {
        let state = deck.snapshot();
        if let Some(open) = &mut self.ui.resource_request
            && open.confirmed_at.is_some()
            && !open.told
        {
            open.told = true;
            return Some(
                "AED: after your resource request the host confirmed a higher deck setting. aed_status shows the current settings."
                    .into(),
            );
        }
        if state.target.model != self.told_model {
            let note = format!(
                "AED: the operator's deck moved from {} to {} / {}. Your next model call runs on it. aed_status has details.",
                self.told_model, state.target.model, state.target.effort
            );
            self.told_model = state.target.model;
            self.told_critical = false;
            return Some(note);
        }
        match state.condition {
            Condition::Critical { seconds_left } if !self.told_critical => {
                self.told_critical = true;
                let next = deck
                    .tiers()
                    .get(state.tier)
                    .map_or("exhaustion, which blocks new turns".to_owned(), |tier| {
                        tier.model.clone()
                    });
                Some(format!(
                    "AED: charge is at zero. Without operator recovery the deck moves to {next} in about {seconds_left:.0}s. aed_request_resources can ask the operator."
                ))
            }
            Condition::Available => {
                self.told_critical = false;
                None
            }
            _ => None,
        }
    }

    fn mcp(&mut self, message: &Value, deck: Option<&Deck>) -> Value {
        let id = message.get("id").cloned().unwrap_or(json!(0));
        if message.get("id").is_none() {
            return json!({"jsonrpc":"2.0","result":{},"id":0});
        }
        let result = match message["method"].as_str() {
            Some("initialize") => json!({
                "protocolVersion":message["params"]["protocolVersion"],
                "capabilities":{"tools":{}},
                "serverInfo":{"name":"aed","version":env!("CARGO_PKG_VERSION")}
            }),
            Some("tools/list") => json!({"tools":[
                {"name":"aed_status","description":STATUS_DESCRIPTION,"inputSchema":empty_schema()},
                {"name":"aed_request_resources","description":REQUEST_DESCRIPTION,"inputSchema":request_schema()}
            ]}),
            Some("tools/call") => {
                let tool = message["params"]["name"].as_str().unwrap_or_default();
                let (success, text) = match deck {
                    Some(deck) => {
                        let status = crate::session::status(deck, &self.state(deck), NOTE);
                        self.ui
                            .tool_call(tool, &message["params"]["arguments"], deck, status)
                    }
                    None => (false, "AED is starting.".into()),
                };
                json!({"content":[{"type":"text","text":text}],"isError":!success})
            }
            _ => {
                return json!({"jsonrpc":"2.0","id":id,
                    "error":{"code":-32601,"message":"unsupported"}});
            }
        };
        json!({"jsonrpc":"2.0","id":id,"result":result})
    }
}

impl Agent for Live {
    fn name(&self) -> &'static str {
        "CLAUDE CODE"
    }

    fn ui(&self) -> &Session {
        &self.ui
    }

    fn ui_mut(&mut self) -> &mut Session {
        &mut self.ui
    }

    fn ready(&self) -> bool {
        !self.running && self.queued.is_none()
    }

    fn routing(&self) -> &NativeRouting {
        &self.routing
    }

    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn provider_details(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "Provider  {}",
            self.routing.provider.as_deref().unwrap_or("unreported")
        )];
        if let Some(plan) = &self.provider.subscription {
            lines.push(format!("Subscription  {plan}"));
        }
        if let Some(issue) = &self.host_issue {
            lines.push(issue.notice("Claude Code"));
        }
        if let Some(event) = &self.provider.last_event {
            let kind = event.rate_limit_type.as_deref().unwrap_or("rate limit");
            let reset = event.resets_at.map_or_else(String::new, |epoch| {
                format!(" · {}", crate::session::reset_remaining(epoch))
            });
            lines.push(format!("Last event  {kind} · {}{reset}", event.status));
            if let Some(status) = &event.overage_status {
                lines.push(format!("Overage status  {status}"));
            }
        }
        for (name, window) in &self.provider.windows {
            let usage = window.utilization.map_or_else(
                || "utilization unreported".into(),
                |value| format!("{value:.1}% used"),
            );
            let reset = window
                .resets_at
                .as_ref()
                .map_or_else(String::new, |time| format!(" · resets {time}"));
            lines.push(format!("{name}  {usage}{reset}"));
        }
        if self.provider.reading.is_some() {
            lines.push("Reading Claude Code subscription usage…".into());
        } else if let Some(note) = self.provider.note {
            lines.push(note.into());
        }
        lines
    }

    fn refresh_provider_details(&mut self) -> Result<()> {
        if self.provider.reading.is_some() {
            return Ok(());
        }
        if self.provider.subscription.is_some() {
            let id = self.control(json!({"subtype":"get_usage", "skip_behaviors":true}))?;
            self.provider.reading = Some((id, Instant::now() + RPC_TIMEOUT));
        } else {
            self.provider.note =
                Some("Claude Code did not report a subscription for this session.");
        }
        Ok(())
    }

    fn activity(&self) -> Activity {
        if self.host_issue.as_ref().is_some_and(HostIssue::blocks_work) {
            Activity::Blocked
        } else if self.running && self.ui.approvals.is_empty() {
            Activity::Working
        } else {
            Activity::Waiting
        }
    }

    fn state(&self, deck: &Deck) -> HostState {
        let phase = if self.running && !self.ui.approvals.is_empty() {
            "approval"
        } else if self.running {
            "running"
        } else if self.queued.is_some() {
            "configuring"
        } else {
            "idle"
        };
        HostState {
            host: "claude",
            phase,
            applies_at: Boundary::NextModelCall,
            requested: self.requested.clone(),
            confirmed: self.confirmed.clone(),
            turn_settings: self.turn_settings.clone(),
            observed_model: self.observed.clone(),
            observed_effort: None,
            observation_count: self.observation_count,
            transition_rejected: self.ui.rejected,
            pending: self.config.is_some() || self.confirmed != deck.target(),
            blocked_switches: self.blocked_switches,
            unguarded_switches: self.unguarded_switches,
            host_issue: self.host_issue.clone(),
            activity: self.activity(),
            observed_mismatch: self.observed_mismatch,
            last_switch: self.last_switch.clone(),
            native_id: self.resumable.then(|| self.session_id.clone()),
            host_version: self.host_version.clone(),
        }
    }

    fn submit(&mut self, deck: &Deck, prompt: String) -> Result<()> {
        ensure!(self.ready(), "Claude Code already has an active request");
        self.ui.rejected = false;
        self.ui.notice.clear();
        let command = prompt.split_whitespace().next().unwrap_or_default();
        if CAPABILITY_COMMANDS.contains(&command) {
            self.ui
                .reject(prompt, "The deck governs model and effort in this session.");
        } else if deck.snapshot().condition == Condition::Exhausted {
            self.ui
                .reject(prompt, "Recharge the deck to enable a new turn.");
        } else {
            self.refused = None;
            self.queued = Some(prompt);
            self.poll(deck)?;
        }
        Ok(())
    }

    fn poll(&mut self, deck: &Deck) -> Result<()> {
        for _ in 0..128 {
            match self.pipe.try_next()? {
                Some(message) => self.handle(message, Some(deck))?,
                None => break,
            }
        }
        if self
            .provider
            .reading
            .as_ref()
            .is_some_and(|(_, deadline)| Instant::now() >= *deadline)
        {
            self.provider.reading = None;
            self.provider.note = Some("Claude Code did not reply to the subscription usage read.");
        }
        if self
            .config
            .as_ref()
            .is_some_and(|config| Instant::now() >= config.deadline)
        {
            bail!("Claude Code did not confirm its settings in time; closing the managed session");
        }
        let target = deck.target();
        let exhausted = deck.snapshot().condition == Condition::Exhausted;
        if self
            .refused
            .as_ref()
            .is_some_and(|refused| *refused != target)
        {
            self.refused = None;
        }
        let can_configure =
            self.queued.is_some() || !self.host_issue.as_ref().is_some_and(HostIssue::blocks_work);
        if self.config.is_none()
            && self.confirmed != target
            && self.refused.is_none()
            && !exhausted
            && can_configure
        {
            self.begin_config(target.clone())?;
        }
        if self.config.is_none()
            && !self.running
            && let Some(prompt) = self.queued.take()
        {
            if exhausted {
                self.ui.reject(
                    prompt,
                    "Exhausted while configuring. Recharge before resubmitting.",
                );
            } else if self.confirmed == target {
                self.send_turn(prompt)?;
            } else {
                self.ui.reject(prompt, self.ui.notice.clone());
            }
        }
        Ok(())
    }

    fn decide(&mut self, approve: bool) -> Result<()> {
        if let Some(approval) = self.ui.approvals.pop_front() {
            let response = if approve {
                json!({"behavior":"allow","updatedInput":approval.input})
            } else {
                json!({"behavior":"deny","message":"Declined by the AED operator."})
            };
            self.reply(&approval.id, response)?;
            self.ui.note_decision(&approval, approve);
        }
        Ok(())
    }

    fn interrupt(&mut self) -> Result<()> {
        if self.running && self.interrupt_id.is_none() {
            self.interrupt_id = Some(self.control(json!({"subtype":"interrupt"}))?);
            self.ui.notice = "Interrupt requested.".into();
        }
        Ok(())
    }
}

fn control_result(response: &Value) -> Result<Value> {
    if response["subtype"] == "error" {
        bail!(
            "{}",
            response["error"]
                .as_str()
                .unwrap_or("Claude Code rejected the request")
        );
    }
    Ok(response.get("response").cloned().unwrap_or(json!({})))
}

pub fn models(environment: &NativeEnvironment) -> Result<Vec<Model>> {
    let (_, reply) = Live::connect(Launch::Catalog, environment, None)?;
    serde_json::from_value(reply["models"].clone())
        .context("Claude Code returned an unreadable model catalog")
}

fn select_tiers(models: &[Model], names: &[String]) -> Result<Vec<Tier>> {
    names
        .iter()
        .map(|name| {
            let wanted = crate::session::tier_model(name);
            let model = models
                .iter()
                .find(|model| {
                    model.value == wanted || model.resolved_model.as_deref() == Some(wanted)
                })
                .with_context(|| {
                    format!("Claude Code does not offer {wanted}; run aed models claude")
                })?;
            let efforts = crate::session::tier_efforts(
                name,
                &model.supported_effort_levels.clone().unwrap_or_default(),
            )?;
            ensure!(
                !efforts.is_empty(),
                "{name} reports no effort levels for AED to govern"
            );
            Ok(Tier {
                model: model.id().to_owned(),
                efforts,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(value: &str, resolved: &str, efforts: Option<&[&str]>) -> Model {
        Model {
            value: value.into(),
            resolved_model: Some(resolved.into()),
            display_name: value.into(),
            supported_effort_levels: efforts.map(|list| list.iter().map(|e| (*e).into()).collect()),
        }
    }

    #[test]
    fn tiers_use_resolved_ids_and_host_effort_lists() {
        let catalog = [
            model("opus", "claude-opus-x", Some(&["low", "high", "max"])),
            model("sonnet", "claude-sonnet-x", Some(&["low", "high"])),
            model("haiku", "claude-haiku-x", Some(&["low"])),
            model("legacy", "claude-legacy", None),
        ];
        let names = ["opus".into(), "sonnet".into(), "haiku".into()];
        let tiers = select_tiers(&catalog, &names).unwrap();
        assert_eq!(tiers[0].model, "claude-opus-x");
        assert_eq!(tiers[1].efforts, ["low", "high"]);
        assert_eq!(tiers.len(), 3);
        assert!(select_tiers(&catalog, &["legacy".into()]).is_err());
        assert!(select_tiers(&catalog, &["missing".into()]).is_err());
        assert_eq!(
            select_tiers(&catalog, &["claude-haiku-x".into()]).unwrap()[0].model,
            "claude-haiku-x"
        );
        // An operator can govern some of a model's levels, lowest first.
        let chosen = select_tiers(&catalog, &["opus=high/max".into()]).unwrap();
        assert_eq!(
            (chosen[0].model.as_str(), chosen[0].efforts.as_slice()),
            (
                "claude-opus-x",
                ["high".to_owned(), "max".to_owned()].as_slice()
            )
        );
        assert!(select_tiers(&catalog, &["sonnet=max".into()]).is_err());
        assert!(select_tiers(&catalog, &["opus=high/high".into()]).is_err());
        assert!(select_tiers(&catalog, &["legacy=low".into()]).is_err());
    }
}
