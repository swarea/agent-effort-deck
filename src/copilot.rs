//! A managed GitHub Copilot CLI session over `copilot --headless --stdio`.
//! Experimental.
//!
//! AED starts Copilot CLI's headless server on private pipes and speaks its
//! JSON-RPC protocol, framed by `Content-Length` headers, as the Copilot SDK
//! does. It is the server's only client. The server keeps the user's own
//! Copilot sign-in in the selected `COPILOT_HOME`; AED never reads or passes
//! credentials. AED does not turn on configuration discovery or extensions,
//! and disables Copilot's built-in GitHub MCP server for the session.
//!
//! The session offers the agent only the built-in tools AED accepts and
//! AED's own two (`tools.availableTools`, which fails closed for tools a
//! later Copilot adds), excludes the delegation tools by name as well, and
//! runs no built-in subagents. AED reads the tool list back before it
//! governs and whenever Copilot reports that it changed. A host allowlist
//! (`allowedModels`) holds the session to the deck's current model; AED
//! widens it only for its own switch.
//!
//! Copilot applies a model switch at the end of a running turn and an
//! effort change from its next model call. AED therefore switches models
//! only between turns. Within a session it reports a switch as confirmed
//! only after both Copilot's `session.model_change` and a read of the
//! session's current model: the switch request answers `applied` even when
//! Copilot has only queued it, and Copilot drops a queued switch when the
//! turn is interrupted. The switch that brings a new or resumed session to
//! the deck's target, before any turn, must apply at once and is confirmed
//! by the read. An effort change is confirmed by the read. A change AED
//! did not ask for is counted and undone. Each model call reports the model
//! and effort Copilot used (`assistant.usage`); calls Copilot makes for its
//! own background work are counted apart and never taken as the agent's.

use crate::{
    engine::{Capability, Condition, Deck, Tier, Tuning},
    process::Framing,
    session::{
        Activity, Agent, Approval, Boundary, HostIssue, HostState, INSTRUCTIONS, Pipe,
        REQUEST_DESCRIPTION, RPC_TIMEOUT, STATUS_DESCRIPTION, Session, Usage, empty_schema,
        request_schema,
    },
    store::{NativeEnvironment, NativeRouting, Record},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::Path,
    sync::{Arc, atomic::AtomicUsize},
    time::{Duration, Instant},
};

/// Copilot's configuration and state directory, which `--host-home` replaces.
const HOME: &str = "COPILOT_HOME";
const NOTE: &str = "Copilot CLI applies a model switch from the next turn and an effort change from its next model call; AED confirms both by reading the session. observed_model and observed_effort are what Copilot reported for the agent's latest model call. Effort as the provider executed it is not observable.";
/// Copilot's tools that hand work to agents running on other settings.
const DELEGATION: [&str; 6] = [
    "task",
    "read_agent",
    "write_agent",
    "list_agents",
    "run_dynamic_workflow",
    "dynamic_workflows_manage",
];
const TOOLS: [&str; 2] = ["aed_status", "aed_request_resources"];
/// The built-in tools AED lets the agent use: the shell (bash, or
/// PowerShell on Windows), files, search, fetching a URL, Copilot's own
/// documentation, its to-do list, skills and the session database. Tools
/// for delegation, scheduling, plan mode, questions, tool search and the
/// background helpers' inbox are left out, as is anything Copilot adds
/// later until it is reviewed here.
const ACCEPTED: [&str; 20] = [
    "bash",
    "read_bash",
    "stop_bash",
    "list_bash",
    "powershell",
    "read_powershell",
    "stop_powershell",
    "list_powershell",
    "view",
    "create",
    "edit",
    "apply_patch",
    "str_replace_editor",
    "grep",
    "glob",
    "web_fetch",
    "fetch_copilot_cli_documentation",
    "update_todo",
    "skill",
    "sql",
];
/// Copilot's built-in GitHub MCP server, which a signed-in session starts.
const GITHUB_MCP: &str = "github-mcp-server";
/// The class Copilot gives the agent's own model calls.
const AGENT_CALL: &str = "conversation-agent";
const SELF_STARTED: &str = "(Copilot started this turn itself)";
/// How long Copilot may take to settle a turn AED interrupts at close.
const SETTLE: Duration = Duration::from_secs(3);

pub fn environment(selected: Option<&Path>) -> Result<NativeEnvironment> {
    NativeEnvironment::resolve(selected, HOME, ".copilot")
}

struct Server {
    pipe: Pipe,
    next_id: u64,
    version: String,
}

impl Server {
    fn connect(
        environment: &NativeEnvironment,
        shutdown: Option<Arc<AtomicUsize>>,
    ) -> Result<Self> {
        let mut command = crate::process::command("copilot");
        environment.apply(&mut command, HOME);
        command.args(["--headless", "--no-auto-update", "--stdio"]);
        let pipe = Pipe::spawn_framed("Copilot CLI", command, shutdown, Framing::ContentLength)?;
        let mut server = Self {
            pipe,
            next_id: 0,
            version: String::new(),
        };
        let reply = server.rpc("connect", json!({}))?;
        ensure!(reply["ok"] == true, "Copilot CLI refused the connection");
        server.version = reply["version"].as_str().unwrap_or("unknown").to_owned();
        Ok(server)
    }

    fn request(&mut self, method: &str, params: Value) -> Result<u64> {
        self.next_id += 1;
        self.pipe
            .send(json!({"jsonrpc":"2.0","id":self.next_id,"method":method,"params":params}))?;
        Ok(self.next_id)
    }

    /// A request answered before anything else is handled, for startup.
    /// Notifications that arrive meanwhile are dropped; AED reads the
    /// session's state afterwards.
    fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.request(method, params)?;
        let deadline = Instant::now() + RPC_TIMEOUT;
        loop {
            let message = self.pipe.next_until(deadline, method)?;
            if message.get("method").is_none() && message["id"] == id {
                return response(&message).with_context(|| method.to_owned());
            }
            if message.get("method").is_some()
                && let Some(id) = message.get("id")
            {
                self.unsupported(id)?;
            }
        }
    }

    fn unsupported(&self, id: &Value) -> Result<()> {
        self.pipe.send(json!({"jsonrpc":"2.0","id":id,
            "error":{"code":-32601,"message":"AED does not handle this client request"}}))
    }

    fn models(&mut self) -> Result<Vec<Model>> {
        let listed = self.rpc("models.list", json!({})).context(
            "Copilot CLI could not list its models; sign in with copilot login in the selected native environment",
        )?;
        parse_catalog(&listed)
    }
}

fn response(message: &Value) -> Result<Value> {
    if let Some(error) = message.get("error") {
        bail!(
            "{}",
            error["message"]
                .as_str()
                .unwrap_or("Copilot CLI rejected the request")
        );
    }
    message
        .get("result")
        .cloned()
        .context("missing Copilot CLI response result")
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub supported_reasoning_efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    policy: Option<Policy>,
}

#[derive(Deserialize, Serialize)]
struct Policy {
    state: String,
}

/// The models `models.list` reports, without those the user's policy
/// disables.
fn parse_catalog(listed: &Value) -> Result<Vec<Model>> {
    let models = listed["models"]
        .as_array()
        .context("Copilot CLI reported no model list")?;
    Ok(models
        .iter()
        .filter_map(|model| serde_json::from_value::<Model>(model.clone()).ok())
        .filter(|model| {
            model
                .policy
                .as_ref()
                .is_none_or(|policy| policy.state != "disabled")
        })
        .map(|mut model| {
            if model.name.is_empty() {
                model.name = model.id.clone();
            }
            model
        })
        .collect())
}

pub fn models(environment: &NativeEnvironment) -> Result<Vec<Model>> {
    Server::connect(environment, None)?.models()
}

fn select_tiers(models: &[Model], names: &[String]) -> Result<Vec<Tier>> {
    names
        .iter()
        .map(|name| {
            let wanted = crate::session::tier_model(name);
            let model = models
                .iter()
                .find(|model| model.id == wanted)
                .with_context(|| {
                    format!("Copilot CLI does not list {wanted}; run aed models copilot")
                })?;
            let efforts = crate::session::tier_efforts(name, &model.supported_reasoning_efforts)?;
            ensure!(
                !efforts.is_empty(),
                "Copilot CLI lists no reasoning efforts for {}; AED cannot govern it",
                model.id
            );
            Ok(Tier {
                model: model.id.clone(),
                efforts,
            })
        })
        .collect()
}

fn tool_definitions() -> Value {
    json!([
        {"name":"aed_status","description":STATUS_DESCRIPTION,"parameters":empty_schema(),"skipPermission":true},
        {"name":"aed_request_resources","description":REQUEST_DESCRIPTION,"parameters":request_schema(),"skipPermission":true}
    ])
}

/// What AED asks of every session it creates or resumes. Copilot keeps
/// none of it across a restart, so a resume sends it again.
fn governance(session_id: &str) -> Value {
    json!({
        "sessionId": session_id,
        "tools": {
            "definitions": tool_definitions(),
            "availableTools": ACCEPTED.iter().chain(TOOLS.iter()).collect::<Vec<_>>(),
            "excludedTools": DELEGATION,
        },
        "agents": {"includedBuiltinAgents": []},
        "mcp": {"disabledServers": [GITHUB_MCP]},
        "systemMessage": {"mode": "append", "content": INSTRUCTIONS},
        "permissions": {"request": true},
        "interaction": {"requestUserInput": false, "requestElicitation": false,
                        "requestExitPlanMode": false, "requestAutoModeSwitch": false},
        "hooks": {"hasHandlers": false},
        "events": {"streaming": true},
    })
}

/// The session's current model and effort, as `session.model.getCurrent`
/// reports them.
fn current(read: &Value) -> Result<Capability> {
    Ok(Capability {
        model: read["modelId"]
            .as_str()
            .filter(|model| !model.is_empty())
            .context("Copilot CLI reported no session model")?
            .to_owned(),
        effort: read["reasoningEffort"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    })
}

/// A model call names the model by its own ID; a session names a model a
/// user's provider serves as `provider/id`.
fn same_model(selected: &str, reported: &str) -> bool {
    selected == reported
        || selected
            .rsplit_once('/')
            .is_some_and(|(_, id)| id == reported)
}

/// The token counts of one model call, under Copilot's names.
fn usage(data: &Value) -> Option<Usage> {
    let tokens: serde_json::Map<String, Value> = data
        .as_object()?
        .iter()
        // `maxPromptTokens` and the like are the model's limits, not counts.
        .filter(|(key, _)| key.ends_with("Tokens") && !key.starts_with("max"))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    Usage::native("assistant.usage", &Value::Object(tokens))
}

fn issue_kind(error_type: &str, code: &str) -> &'static str {
    match (error_type, code) {
        (_, "no_account") | ("authentication", _) => "auth",
        ("rate_limit", _) => "rate_limit",
        ("quota" | "session_limits", _) => "usage_limit",
        ("context_limit" | "context_window", _) => "context_limit",
        ("model_unavailable" | "model_not_supported", _) => "model_unavailable",
        _ => "other",
    }
}

fn verify_tools(listed: &Value) -> Result<()> {
    let names: Vec<&str> = listed["tools"]
        .as_array()
        .context(
            "Copilot CLI did not report the session's tools; AED cannot confirm delegation is off",
        )?
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    let delegating: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| DELEGATION.contains(name))
        .collect();
    ensure!(
        delegating.is_empty(),
        "Copilot CLI kept its delegation tools ({}); AED cannot govern the session",
        delegating.join(", ")
    );
    let unaccepted: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| !ACCEPTED.contains(name) && !TOOLS.contains(name))
        .collect();
    ensure!(
        unaccepted.is_empty(),
        "Copilot CLI offered tools AED did not accept ({}); AED cannot govern the session",
        unaccepted.join(", ")
    );
    ensure!(
        TOOLS.iter().all(|tool| names.contains(tool)),
        "Copilot CLI did not offer AED's tools to the agent"
    );
    Ok(())
}

#[derive(PartialEq)]
enum Phase {
    Idle,
    /// The operator's prompt went to Copilot; its turn has not been seen.
    Starting(String),
    Running,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Step {
    /// Widening the allowlist to both models for AED's own switch.
    Widen,
    Switch,
    Effort,
    Read,
    /// Narrowing the allowlist to the confirmed model.
    Narrow,
}

struct Config {
    target: Capability,
    /// Only re-reads the session, without asking for a change.
    verify: bool,
    step: Step,
    waiting: u64,
    /// Copilot reported the switch with `session.model_change`.
    changed: bool,
    /// Copilot answered the switch request.
    answered: bool,
    /// Copilot queued the switch behind a running turn.
    deferred: bool,
    /// The turn ended without the queued switch: Copilot dropped it, as it
    /// does when the turn is interrupted. The read is not a refusal.
    dropped: bool,
    failed: bool,
    /// None while Copilot holds a queued switch behind a running turn.
    deadline: Option<Instant>,
}

pub struct Live {
    server: Server,
    session_id: String,
    phase: Phase,
    /// The operator's prompt, until the settings it runs on are confirmed.
    queued: Option<String>,
    /// The `session.send` request whose reply has not arrived.
    sending: Option<u64>,
    config: Option<Config>,
    requested: Option<Capability>,
    confirmed: Capability,
    turn_settings: Option<Capability>,
    /// The model and effort Copilot reported for the agent's latest call.
    observed: Option<Capability>,
    /// The model name the provider reported for that call.
    response_model: Option<String>,
    observation_count: u64,
    calls_since_confirm: u32,
    observed_mismatch: bool,
    /// Model calls Copilot made for its own background work, and the last.
    outside_calls: u64,
    last_outside: Option<String>,
    /// A target Copilot did not apply. AED retries once the deck moves on.
    refused: Option<Capability>,
    /// Changes AED asked for whose `session.model_change` has not arrived.
    own_changes: VecDeque<Capability>,
    unguarded_switches: u64,
    /// A change AED did not make arrived during one of AED's; read again.
    reread: bool,
    interrupt: Option<u64>,
    tool_checks: Vec<u64>,
    resumable: bool,
    host_issue: Option<HostIssue>,
    routing: NativeRouting,
    ui: Session,
}

impl Live {
    /// Starts a new managed session, or resumes a recorded one with its deck.
    pub fn start(
        names: &[String],
        tuning: Tuning,
        resume: Option<&Record>,
        environment: &NativeEnvironment,
        shutdown: Arc<AtomicUsize>,
    ) -> Result<(Self, Deck)> {
        let mut server = Server::connect(environment, Some(shutdown))?;
        let models = server.models()?;
        let session_id = match resume {
            Some(record) => record.native_id.clone(),
            None => crate::store::new_session_id()?,
        };
        let mut params = governance(&session_id);
        let deck = match resume {
            Some(record) => {
                let recorded: Vec<_> = record.tiers.iter().map(|tier| tier.model.clone()).collect();
                let offered =
                    select_tiers(&models, &recorded).is_ok_and(|tiers| tiers == record.tiers);
                let deck =
                    crate::session::resumed_deck(record, "Copilot CLI", offered, names, |names| {
                        select_tiers(&models, names)
                    })?;
                let reply = server.rpc("session.resume", params)?;
                ensure!(
                    reply["sessionId"] == session_id.as_str(),
                    "Copilot CLI resumed a different session from the one requested"
                );
                deck
            }
            None if names.is_empty() => {
                // The model Copilot selects for a new session, with the
                // user's own settings.
                create(&mut server, &session_id, params)?;
                let model = current(&read_current(&mut server, &session_id)?).context(
                    "Copilot CLI selected no model; choose --tiers from aed models copilot",
                )?;
                ensure!(
                    models.iter().any(|listed| listed.id == model.model),
                    "Copilot CLI is configured for {}, which it does not list with reasoning \
                     efforts; choose --tiers from aed models copilot",
                    model.model
                );
                Deck::new(select_tiers(&models, &[model.model])?, tuning)?
            }
            None => {
                let deck = Deck::new(select_tiers(&models, names)?, tuning)?;
                let target = deck.target();
                params["model"] = json!(target.model);
                params["inference"] = json!({"reasoningEffort": target.effort});
                create(&mut server, &session_id, params)?;
                deck
            }
        };
        let confirmed = settle(&mut server, &session_id, &deck.target())?;
        server.rpc(
            "session.tools.initializeAndValidate",
            json!({"sessionId": session_id}),
        )?;
        verify_tools(&server.rpc(
            "session.tools.getCurrentMetadata",
            json!({"sessionId": session_id}),
        )?)?;
        let session = Self {
            server,
            session_id,
            phase: Phase::Idle,
            queued: None,
            sending: None,
            config: None,
            requested: None,
            confirmed,
            turn_settings: None,
            observed: None,
            response_model: None,
            observation_count: 0,
            calls_since_confirm: 0,
            observed_mismatch: false,
            outside_calls: 0,
            last_outside: None,
            refused: None,
            own_changes: VecDeque::new(),
            unguarded_switches: 0,
            reread: false,
            interrupt: None,
            tool_checks: Vec::new(),
            resumable: resume.is_some(),
            host_issue: None,
            routing: NativeRouting::default(),
            ui: Session::default(),
        };
        Ok((session, deck))
    }

    fn call(&mut self, method: &str, mut params: Value) -> Result<u64> {
        params["sessionId"] = json!(self.session_id);
        self.server.request(method, params)
    }

    fn running(&self) -> bool {
        self.phase != Phase::Idle || self.sending.is_some()
    }

    fn begin_config(&mut self, target: Capability) -> Result<()> {
        let verify = target == self.confirmed;
        let (step, waiting) = if verify {
            (
                Step::Read,
                self.call("session.model.getCurrent", json!({}))?,
            )
        } else if target.model != self.confirmed.model {
            let mut allowed = vec![self.confirmed.model.clone()];
            allowed.push(target.model.clone());
            (
                Step::Widen,
                self.call(
                    "session.model.setAllowedModels",
                    json!({"allowedModels": allowed}),
                )?,
            )
        } else {
            self.own(&target);
            (
                Step::Effort,
                self.call(
                    "session.model.setReasoningEffort",
                    json!({"reasoningEffort": target.effort}),
                )?,
            )
        };
        if !verify {
            self.requested = Some(target.clone());
        }
        self.config = Some(Config {
            target,
            verify,
            step,
            waiting,
            changed: false,
            answered: false,
            deferred: false,
            dropped: false,
            failed: false,
            deadline: Some(Instant::now() + RPC_TIMEOUT),
        });
        Ok(())
    }

    /// Remembers a change AED asked for, so its report is not foreign.
    fn own(&mut self, target: &Capability) {
        self.own_changes.push_back(target.clone());
        if self.own_changes.len() > 16 {
            self.own_changes.pop_front();
        }
    }

    /// Re-reads the session so a change from another path is visible.
    fn verify(&mut self) -> Result<()> {
        if self.config.is_none() {
            let target = self.confirmed.clone();
            self.begin_config(target)?;
        }
        Ok(())
    }

    fn config_reply(&mut self, result: Result<Value>) -> Result<()> {
        let mut config = self.config.take().expect("config");
        match config.step {
            Step::Widen => match result {
                Ok(_) => {
                    self.own(&config.target);
                    config.step = Step::Switch;
                    config.waiting = self.call(
                        "session.model.switchTo",
                        json!({"modelId": config.target.model, "reasoningEffort": config.target.effort}),
                    )?;
                }
                // The policy Copilot enforces does not allow the model.
                Err(error) => {
                    self.reject_change(&mut config, &error);
                    config.step = Step::Read;
                    config.waiting = self.call("session.model.getCurrent", json!({}))?;
                }
            },
            Step::Switch => match result.and_then(|reply| {
                // `applied` can also mean queued, and another status, such
                // as `confirmation_required`, means Copilot did not switch.
                let status = reply["status"].as_str().unwrap_or("applied");
                ensure!(
                    status == "applied",
                    "{}",
                    reply["message"]
                        .as_str()
                        .map_or_else(|| format!("Copilot CLI answered {status}"), clip)
                );
                Ok(reply["deferred"] == true)
            }) {
                Ok(deferred) => {
                    config.answered = true;
                    // Only the change event and a read confirm it.
                    if deferred {
                        config.deferred = true;
                        config.deadline = None;
                        self.ui.notice =
                            "Copilot CLI queued the switch behind the running turn.".into();
                    }
                }
                Err(error) => {
                    self.reject_change(&mut config, &error);
                    config.step = Step::Read;
                    config.waiting = self.call("session.model.getCurrent", json!({}))?;
                }
            },
            Step::Effort => {
                if let Err(error) = result {
                    self.reject_change(&mut config, &error);
                }
                config.step = Step::Read;
                config.waiting = self.call("session.model.getCurrent", json!({}))?;
            }
            Step::Read => {
                let applied = current(&result?)?;
                if config.verify && applied != self.confirmed {
                    self.ui.notice = format!(
                        "Copilot CLI settings drifted to {} / {}. Restoring the deck target.",
                        applied.model, applied.effort
                    );
                }
                if !config.verify || applied != self.confirmed {
                    self.calls_since_confirm = 0;
                }
                // An effort applies within a running turn; a model does not.
                if let Some(turn) = &mut self.turn_settings
                    && turn.model == applied.model
                    && self.phase != Phase::Idle
                {
                    turn.effort = applied.effort.clone();
                }
                self.confirmed = applied;
                // The change is settled: its report, if Copilot sends one
                // at all, has arrived, and a later one is not AED's. Copilot
                // reports no change for an effort it already had.
                self.own_changes.retain(|own| *own != config.target);
                // A change from elsewhere during this one, or a dropped
                // queued switch, explains a difference: it is restored, not
                // held as refused.
                let explained = self.reread || config.dropped;
                if config.dropped {
                    self.ui.notice =
                        "Copilot CLI dropped the queued switch with the turn. Asking again.".into();
                }
                if !config.verify && !config.failed && !explained && self.confirmed != config.target
                {
                    self.ui.rejected = true;
                    self.ui.notice = format!(
                        "Copilot CLI applied {} / {}, not {} / {}.",
                        self.confirmed.model,
                        self.confirmed.effort,
                        config.target.model,
                        config.target.effort
                    );
                    self.refused = Some(config.target.clone());
                }
                config.step = Step::Narrow;
                config.waiting = self.call(
                    "session.model.setAllowedModels",
                    json!({"allowedModels": [self.confirmed.model]}),
                )?;
            }
            Step::Narrow => {
                result.context("Copilot CLI refused to narrow the session's model allowlist")?;
                if std::mem::take(&mut self.reread) {
                    return self.verify();
                }
                return Ok(());
            }
        }
        self.config = Some(config);
        self.advance()
    }

    fn reject_change(&mut self, config: &mut Config, error: &anyhow::Error) {
        config.failed = true;
        self.ui.rejected = true;
        self.ui.notice = format!("Settings rejected. {}", clip(&format!("{error:#}")));
        self.refused = Some(config.target.clone());
        self.own_changes.retain(|own| *own != config.target);
    }

    /// Reads the session once a switch is both answered and reported.
    fn advance(&mut self) -> Result<()> {
        let Some(config) = &self.config else {
            return Ok(());
        };
        if config.step == Step::Switch && config.answered && config.changed {
            let waiting = self.call("session.model.getCurrent", json!({}))?;
            let config = self.config.as_mut().expect("config");
            config.step = Step::Read;
            config.waiting = waiting;
            config.deadline = Some(Instant::now() + RPC_TIMEOUT);
        }
        Ok(())
    }

    fn handle(&mut self, message: Value, deck: &Deck) -> Result<()> {
        let Some(method) = message["method"].as_str() else {
            return self.handle_reply(&message);
        };
        if let Some(id) = message.get("id") {
            return self.server.unsupported(id);
        }
        if method != "session.event" || message["params"]["sessionId"] != self.session_id.as_str() {
            return Ok(());
        }
        self.handle_event(&message["params"]["event"], deck)
    }

    fn handle_reply(&mut self, message: &Value) -> Result<()> {
        let id = message["id"].as_u64();
        let result = response(message);
        if let Some(config) = &self.config
            && Some(config.waiting) == id
        {
            return self.config_reply(result);
        }
        if self.sending.is_some() && self.sending == id {
            self.sending = None;
            match result {
                Ok(_) => {
                    self.resumable = true;
                    if let Phase::Starting(prompt) = &self.phase {
                        let prompt = prompt.clone();
                        self.open_turn(&prompt);
                    }
                }
                Err(error) => {
                    if let Phase::Starting(prompt) = std::mem::replace(&mut self.phase, Phase::Idle)
                    {
                        self.ui.reject(
                            prompt,
                            format!("Prompt rejected. {}", clip(&format!("{error:#}"))),
                        );
                    }
                }
            }
            return Ok(());
        }
        if self.interrupt.is_some() && self.interrupt == id {
            self.interrupt = None;
            if let Err(error) = result {
                self.ui.notice = format!("Interrupt rejected. {}", clip(&format!("{error:#}")));
            }
            return Ok(());
        }
        if let Some(index) = self.tool_checks.iter().position(|check| Some(*check) == id) {
            self.tool_checks.remove(index);
            return verify_tools(&result?).context("closing the managed session");
        }
        // Tool results and approval answers: a failure is shown.
        if let Err(error) = result {
            self.ui.notice = clip(&format!("{error:#}"));
        }
        Ok(())
    }

    fn open_turn(&mut self, prompt: &str) {
        self.ui.begin_turn(prompt);
        self.turn_settings = Some(self.confirmed.clone());
        self.phase = Phase::Running;
    }

    fn handle_event(&mut self, event: &Value, deck: &Deck) -> Result<()> {
        let kind = event["type"].as_str().unwrap_or_default();
        let data = &event["data"];
        // Events of a subagent carry its ID; the agent's own carry none.
        let agent = event.get("agentId").filter(|id| !id.is_null());
        match kind {
            "session.model_change" => self.model_change(data)?,
            "user.message" | "assistant.turn_start" if agent.is_none() => match &self.phase {
                Phase::Starting(prompt) => {
                    let prompt = prompt.clone();
                    self.open_turn(&prompt);
                }
                Phase::Running => {}
                Phase::Idle => {
                    // Background work finishing can wake the agent: a turn
                    // of its own, shown and governed like the operator's.
                    self.open_turn(SELF_STARTED);
                    if deck.snapshot().condition == Condition::Exhausted {
                        self.ui.notice =
                            "Copilot CLI started a turn while the deck is exhausted; AED interrupted it."
                                .into();
                        self.send_interrupt()?;
                    } else {
                        self.ui.notice = "Copilot CLI started a turn by itself.".into();
                    }
                }
            },
            "assistant.message_delta" if agent.is_none() && self.phase == Phase::Running => {
                if let Some(delta) = data["deltaContent"].as_str() {
                    self.ui.append_output(delta);
                }
            }
            "assistant.message" if agent.is_none() && self.phase == Phase::Running => {
                if let Some(text) = data["content"].as_str().filter(|text| !text.is_empty()) {
                    self.ui.finish_message(text);
                }
            }
            "tool.execution_start" if self.phase == Phase::Running => {
                let detail = crate::session::summarize(
                    &data["arguments"],
                    &["command", "path", "pattern", "query", "url", "capability"],
                );
                self.ui
                    .note_tool(data["toolName"].as_str().unwrap_or("tool"), &detail);
            }
            "external_tool.requested" => self.answer_tool(data, deck)?,
            "permission.requested" => {
                let request = &data["permissionRequest"];
                let summary = crate::session::summarize(
                    request,
                    &["fullCommandText", "fileName", "path", "url", "toolName"],
                );
                self.ui.approvals.push_back(Approval {
                    id: data["requestId"].clone(),
                    description: format!(
                        "Tool {}\n{summary}",
                        request["kind"].as_str().unwrap_or("unknown")
                    ),
                    can_accept: true,
                    input: Value::Null,
                });
            }
            // Answered, or settled by Copilot, as on an abort.
            "permission.completed" => {
                let id = &data["requestId"];
                self.ui.approvals.retain(|approval| approval.id != *id);
            }
            "assistant.usage" => self.observe(data, agent),
            "session.error" => {
                let error_type = data["errorType"].as_str().unwrap_or("unknown");
                let code = data["errorCode"].as_str().unwrap_or_default();
                let issue = HostIssue {
                    kind: issue_kind(error_type, code),
                    native: if code.is_empty() { error_type } else { code }.to_owned(),
                    retrying: false,
                };
                self.ui.notice = match data["message"].as_str() {
                    Some(detail) => format!("{} {}", issue.notice("Copilot CLI"), clip(detail)),
                    None => issue.notice("Copilot CLI"),
                };
                self.host_issue = Some(issue);
            }
            "session.tools_updated" => {
                let check = self.call("session.tools.getCurrentMetadata", json!({}))?;
                self.tool_checks.push(check);
            }
            "subagent.started" => bail!(
                "Copilot CLI started a subagent ({}), which runs outside the deck; closing the managed session",
                data["agentName"].as_str().unwrap_or("unnamed")
            ),
            "session.idle" if agent.is_none() => {
                if let Some(config) = &mut self.config
                    && config.deadline.is_none()
                {
                    config.deadline = Some(Instant::now() + RPC_TIMEOUT);
                }
                // Copilot reports a queued switch before the turn's end; one
                // not reported was dropped with the turn. Read what applies.
                if let Some(config) = &mut self.config
                    && config.step == Step::Switch
                    && config.deferred
                    && config.answered
                    && !config.changed
                {
                    config.dropped = true;
                    config.step = Step::Read;
                    config.waiting = self.server.request(
                        "session.model.getCurrent",
                        json!({"sessionId": self.session_id}),
                    )?;
                }
                if self.phase == Phase::Running {
                    self.finish_turn(if data["aborted"] == true {
                        "interrupted"
                    } else {
                        "completed"
                    })?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn model_change(&mut self, data: &Value) -> Result<()> {
        let reported = Capability {
            model: data["newModel"].as_str().unwrap_or_default().to_owned(),
            effort: data["reasoningEffort"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        };
        // AED's own changes go through the SDK interface; Copilot names any
        // other source, such as `automatic`, and such a change is never AED's.
        let sdk = data["source"] == "sdk";
        if sdk && let Some(position) = self.own_changes.iter().position(|own| *own == reported) {
            self.own_changes.drain(..=position);
            if let Some(config) = &mut self.config
                && config.target == reported
            {
                config.changed = true;
            }
            return self.advance();
        }
        // The report of AED's change in flight, with another effort than
        // asked for: the read that follows shows what Copilot applied. Once
        // that change has been reported, a further one is not AED's.
        if sdk
            && let Some(config) = &mut self.config
            && matches!(config.step, Step::Switch | Step::Effort)
            && !config.changed
            && config.target.model == reported.model
        {
            let target = config.target.clone();
            config.changed = true;
            self.own_changes.retain(|own| *own != target);
            return self.advance();
        }
        // A change AED did not ask for, whatever source Copilot names: an
        // extension's would also say `sdk`. Count it and read what the
        // session now uses, so the target is restored.
        self.unguarded_switches += 1;
        self.ui.notice = format!(
            "Copilot CLI changed to {} / {} ({}) without AED. Restoring the deck target.",
            reported.model,
            reported.effort,
            data["source"].as_str().unwrap_or("unknown source")
        );
        if self.config.is_some() {
            self.reread = true;
            Ok(())
        } else {
            self.verify()
        }
    }

    fn answer_tool(&mut self, data: &Value, deck: &Deck) -> Result<()> {
        let tool = data["toolName"].as_str().unwrap_or_default();
        let reply = if TOOLS.contains(&tool) {
            let status = crate::session::status(deck, &self.state(deck), NOTE);
            let (success, text) = self.ui.tool_call(tool, &data["arguments"], deck, status);
            json!({"requestId": data["requestId"], "result": {
                "textResultForLlm": text,
                "resultType": if success { "success" } else { "failure" }}})
        } else {
            json!({"requestId": data["requestId"], "error": "AED tool unavailable."})
        };
        self.call("session.tools.handlePendingToolCall", reply)?;
        Ok(())
    }

    /// Takes one model call's report: the agent's own as an observation,
    /// Copilot's background calls as calls outside the deck.
    fn observe(&mut self, data: &Value, agent: Option<&Value>) {
        let class = data["interactionType"].as_str();
        if agent.is_some() || class.is_some_and(|class| class != AGENT_CALL) {
            self.outside_calls += 1;
            let first = self.last_outside.is_none();
            self.last_outside = Some(clip(&format!(
                "{} on {}",
                class.unwrap_or("subagent"),
                data["model"].as_str().unwrap_or("an unreported model")
            )));
            if first {
                self.ui.notice = format!(
                    "Copilot CLI made a model call outside the deck ({}).",
                    self.last_outside.as_deref().unwrap_or_default()
                );
            }
            return;
        }
        let Some(model) = data["model"].as_str() else {
            return;
        };
        let effort = data["reasoningEffort"].as_str();
        self.host_issue = None;
        self.observation_count += 1;
        self.calls_since_confirm += 1;
        self.response_model = data["responseModel"].as_str().map(str::to_owned);
        if let Some(usage) = usage(data) {
            self.ui.usage_latest = Some(usage);
        }
        // The first call after a confirmation may have started before it.
        let settled = self.config.is_none() && self.calls_since_confirm >= 2;
        let mismatch = !same_model(&self.confirmed.model, model)
            || effort.is_some_and(|effort| effort != self.confirmed.effort);
        if mismatch && settled && !self.observed_mismatch {
            self.ui.notice = format!(
                "Copilot CLI ran a call on {model} / {} while confirmed for {} / {}.",
                effort.unwrap_or("unreported effort"),
                self.confirmed.model,
                self.confirmed.effort
            );
        }
        self.observed_mismatch = mismatch && (settled || self.observed_mismatch);
        self.observed = Some(Capability {
            model: model.to_owned(),
            effort: effort.unwrap_or_default().to_owned(),
        });
    }

    fn finish_turn(&mut self, result: &'static str) -> Result<()> {
        self.phase = Phase::Idle;
        self.ui.approvals.clear();
        self.ui.end_turn(result);
        if !self.ui.rejected {
            self.ui.notice = if result == "interrupted" {
                "Turn interrupted."
            } else {
                "Turn complete."
            }
            .into();
        }
        // Read the settings again after every turn.
        self.verify()
    }

    fn send_interrupt(&mut self) -> Result<()> {
        if self.interrupt.is_none() {
            self.interrupt = Some(self.call("session.abort", json!({}))?);
        }
        Ok(())
    }
}

/// Reads the session's current model and effort during startup.
fn create(server: &mut Server, session_id: &str, params: Value) -> Result<()> {
    let reply = server.rpc("session.create", params)?;
    ensure!(
        reply["sessionId"] == session_id,
        "Copilot CLI created a different session from the one requested"
    );
    Ok(())
}

fn read_current(server: &mut Server, session_id: &str) -> Result<Value> {
    server.rpc("session.model.getCurrent", json!({"sessionId": session_id}))
}

/// Brings a new or resumed session to the deck's target before any turn,
/// and holds it there with the allowlist.
fn settle(server: &mut Server, session_id: &str, target: &Capability) -> Result<Capability> {
    let read = read_current(server, session_id)?;
    let model = read["modelId"].as_str().unwrap_or_default();
    if model != target.model {
        let mut allowed = vec![target.model.as_str()];
        if !model.is_empty() {
            allowed.insert(0, model);
        }
        server.rpc(
            "session.model.setAllowedModels",
            json!({"sessionId": session_id, "allowedModels": allowed}),
        )?;
        let reply = server.rpc(
            "session.model.switchTo",
            json!({"sessionId": session_id, "modelId": target.model,
                   "reasoningEffort": target.effort}),
        )?;
        ensure!(
            reply["deferred"] != true,
            "Copilot CLI queued the switch to {} instead of applying it",
            target.model
        );
    } else if read["reasoningEffort"].as_str() != Some(target.effort.as_str()) {
        server.rpc(
            "session.model.setReasoningEffort",
            json!({"sessionId": session_id, "reasoningEffort": target.effort}),
        )?;
    }
    server.rpc(
        "session.model.setAllowedModels",
        json!({"sessionId": session_id, "allowedModels": [target.model]}),
    )?;
    let confirmed = current(&read_current(server, session_id)?)?;
    ensure!(
        confirmed == *target,
        "Copilot CLI started with {} / {}, expected {} / {}",
        confirmed.model,
        confirmed.effort,
        target.model,
        target.effort
    );
    Ok(confirmed)
}

fn clip(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_control())
        .take(300)
        .collect()
}

impl Agent for Live {
    fn name(&self) -> &'static str {
        "COPILOT"
    }

    fn ui(&self) -> &Session {
        &self.ui
    }

    fn ui_mut(&mut self) -> &mut Session {
        &mut self.ui
    }

    fn ready(&self) -> bool {
        !self.running() && self.queued.is_none()
    }

    fn routing(&self) -> &NativeRouting {
        &self.routing
    }

    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn provider_details(&self) -> Vec<String> {
        let mut lines = vec![format!("Copilot CLI  {}", self.server.version)];
        if let Some(observed) = &self.observed {
            lines.push(format!(
                "Last call  {} / {}",
                observed.model,
                if observed.effort.is_empty() {
                    "effort unreported"
                } else {
                    &observed.effort
                }
            ));
        }
        if let Some(served) = &self.response_model {
            lines.push(format!("Provider's model name  {served}"));
        }
        if let Some(last) = &self.last_outside {
            lines.push(format!(
                "Calls outside the deck  {} (last: {last})",
                self.outside_calls
            ));
        }
        if let Some(issue) = &self.host_issue {
            lines.push(issue.notice("Copilot CLI"));
        }
        lines.push("AED does not read Copilot's account or quota details.".into());
        lines
    }

    fn refresh_provider_details(&mut self) -> Result<()> {
        Ok(())
    }

    fn activity(&self) -> Activity {
        if self.host_issue.as_ref().is_some_and(HostIssue::blocks_work) {
            Activity::Blocked
        } else if self.running() && self.ui.approvals.is_empty() {
            Activity::Working
        } else {
            Activity::Waiting
        }
    }

    fn state(&self, deck: &Deck) -> HostState {
        let phase = match self.phase {
            Phase::Running if !self.ui.approvals.is_empty() => "approval",
            Phase::Running => "running",
            Phase::Starting(_) => "starting",
            Phase::Idle if self.queued.is_some() => "configuring",
            Phase::Idle => "idle",
        };
        HostState {
            host: "copilot",
            phase,
            applies_at: Boundary::ModelNextTurn,
            requested: self.requested.clone(),
            confirmed: self.confirmed.clone(),
            turn_settings: self.turn_settings.clone(),
            observed_model: self
                .observed
                .as_ref()
                .map(|observed| observed.model.clone()),
            observed_effort: self
                .observed
                .as_ref()
                .map(|observed| observed.effort.clone()),
            observation_count: self.observation_count,
            transition_rejected: self.ui.rejected,
            pending: self.config.is_some() || self.confirmed != deck.target(),
            blocked_switches: 0,
            unguarded_switches: self.unguarded_switches,
            host_issue: self.host_issue.clone(),
            activity: self.activity(),
            observed_mismatch: self.observed_mismatch,
            last_switch: None,
            native_id: self.resumable.then(|| self.session_id.clone()),
            host_version: Some(self.server.version.clone()),
        }
    }

    fn submit(&mut self, deck: &Deck, prompt: String) -> Result<()> {
        ensure!(self.ready(), "Copilot CLI already has an active request");
        self.ui.rejected = false;
        self.ui.notice.clear();
        if deck.snapshot().condition == Condition::Exhausted {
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
        for _ in 0..256 {
            match self.server.pipe.try_next()? {
                Some(message) => self.handle(message, deck)?,
                None => break,
            }
        }
        if self
            .config
            .as_ref()
            .and_then(|config| config.deadline)
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            bail!("Copilot CLI did not confirm its settings in time; closing the managed session");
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
        // A model switch waits for the turn to end; an effort applies from
        // the next model call.
        let switchable = target.model == self.confirmed.model || !self.running();
        if self.config.is_none()
            && self.confirmed != target
            && self.refused.is_none()
            && !exhausted
            && switchable
        {
            self.begin_config(target.clone())?;
        }
        if self.config.is_none()
            && !self.running()
            && let Some(prompt) = self.queued.take()
        {
            if exhausted {
                self.ui.reject(
                    prompt,
                    "Exhausted while configuring. Recharge before resubmitting.",
                );
            } else if self.confirmed == target {
                self.sending = Some(self.call("session.send", json!({"prompt": prompt}))?);
                self.phase = Phase::Starting(prompt);
            } else {
                let notice = self.ui.notice.clone();
                self.ui.reject(prompt, notice);
            }
        }
        Ok(())
    }

    fn decide(&mut self, approve: bool) -> Result<()> {
        if let Some(approval) = self.ui.approvals.pop_front() {
            // A declined call reaches the agent with this feedback, and the
            // turn goes on.
            let result = if approve {
                json!({"kind": "approve-once"})
            } else {
                json!({"kind": "reject", "feedback": "Declined by the AED operator."})
            };
            self.call(
                "session.permissions.handlePendingPermissionRequest",
                json!({"requestId": approval.id, "result": result}),
            )?;
            self.ui.note_decision(&approval, approve);
        }
        Ok(())
    }

    fn interrupt(&mut self) -> Result<()> {
        if self.running() && self.interrupt.is_none() {
            self.send_interrupt()?;
            self.ui.notice = "Interrupt requested.".into();
        }
        Ok(())
    }
}

impl Drop for Live {
    /// Ends a running turn as a user would, waits briefly for Copilot to
    /// settle it, and asks the server to shut down before its input closes.
    fn drop(&mut self) {
        self.server.pipe.begin_close();
        let deadline = Instant::now() + SETTLE;
        if self.running() && self.call("session.abort", json!({})).is_ok() {
            while let Ok(message) = self.server.pipe.next_until(deadline, "settling") {
                if message["params"]["event"]["type"] == "session.idle"
                    && message["params"]["sessionId"] == self.session_id.as_str()
                    && message["params"]["event"]["agentId"].is_null()
                {
                    break;
                }
            }
        }
        if let Ok(id) = self.server.request("runtime.shutdown", json!({})) {
            let deadline = Instant::now() + Duration::from_secs(2);
            while let Ok(message) = self.server.pipe.next_until(deadline, "shutdown") {
                if message.get("method").is_none() && message["id"] == id {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Vec<Model> {
        parse_catalog(&json!({"models": [
            {"id": "big", "name": "Big", "capabilities": {},
             "supportedReasoningEfforts": ["low", "medium", "high"], "defaultReasoningEffort": "medium"},
            {"id": "plain", "name": "Plain", "capabilities": {}},
            {"id": "off", "name": "Off", "capabilities": {}, "policy": {"state": "disabled"},
             "supportedReasoningEfforts": ["low"]},
        ]}))
        .unwrap()
    }

    #[test]
    fn the_catalog_keeps_listed_efforts_and_drops_disabled_models() {
        let models = catalog();
        assert_eq!(
            models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["big", "plain"]
        );
        let tiers = select_tiers(&models, &["big=low/high".into()]).unwrap();
        assert_eq!(tiers[0].efforts, ["low", "high"]);
        assert!(select_tiers(&models, &["plain".into()]).is_err());
        assert!(select_tiers(&models, &["off".into()]).is_err());
    }

    #[test]
    fn a_call_names_a_provider_model_by_its_own_id() {
        assert!(same_model("claude-sonnet-5.5", "claude-sonnet-5.5"));
        assert!(same_model("standin/beta", "beta"));
        assert!(!same_model("standin/beta", "alpha"));
    }

    #[test]
    fn usage_keeps_copilots_token_counts_only() {
        let usage = usage(
            &json!({"model": "big", "inputTokens": 10, "outputTokens": 2,
            "cacheReadTokens": 5, "duration": 57, "requestBodyBytes": 300}),
        )
        .unwrap();
        assert_eq!(usage.source, "assistant.usage");
        assert_eq!(
            usage.fields.keys().map(String::as_str).collect::<Vec<_>>(),
            ["cacheReadTokens", "inputTokens", "outputTokens"]
        );
    }

    #[test]
    fn delegation_unaccepted_tools_and_missing_aed_tools_are_refused() {
        let listed = |names: &[&str]| json!({"tools": names.iter().map(|name| json!({"name": name, "description": ""})).collect::<Vec<_>>()});
        assert!(verify_tools(&listed(&["bash", "aed_status", "aed_request_resources"])).is_ok());
        assert!(verify_tools(&listed(&["task", "aed_status", "aed_request_resources"])).is_err());
        // A tool Copilot adds later, or a GitHub MCP tool, is not accepted.
        let unreviewed = verify_tools(&listed(&[
            "bash",
            "manage_schedule",
            "aed_status",
            "aed_request_resources",
        ]));
        assert!(format!("{:#}", unreviewed.unwrap_err()).contains("(manage_schedule)"));
        assert!(verify_tools(&listed(&["bash", "aed_status"])).is_err());
        assert!(verify_tools(&json!({"tools": null})).is_err());
    }

    #[test]
    fn errors_are_grouped_by_copilots_type_and_code() {
        assert_eq!(issue_kind("authentication", "no_account"), "auth");
        assert_eq!(
            issue_kind("rate_limit", "user_model_rate_limited"),
            "rate_limit"
        );
        assert_eq!(
            issue_kind("session_limits", "ai_credit_soft_cap_exhausted"),
            "usage_limit"
        );
        assert_eq!(issue_kind("query", ""), "other");
    }
}
