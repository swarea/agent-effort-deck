use crate::{
    engine::{Capability, Condition, Deck, Tier},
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
    process::Command,
    sync::{Arc, atomic::AtomicUsize},
    time::Instant,
};

pub fn environment(selected: Option<&std::path::Path>) -> Result<NativeEnvironment> {
    NativeEnvironment::resolve(selected, "CODEX_HOME", ".codex")
}

struct Server {
    pipe: Pipe,
    next_id: u64,
    /// Codex's `userAgent` from `initialize`, kept as reported.
    user_agent: String,
}

impl Server {
    fn connect(
        environment: &NativeEnvironment,
        shutdown: Option<Arc<AtomicUsize>>,
    ) -> Result<Self> {
        let mut command = Command::new("codex");
        environment.apply(&mut command, "CODEX_HOME");
        command.args([
            "app-server",
            "--listen",
            "stdio://",
            "--disable",
            "multi_agent",
            "--disable",
            "multi_agent_v2",
        ]);
        let mut server = Self {
            pipe: Pipe::spawn("Codex", command, shutdown)?,
            next_id: 0,
            user_agent: String::new(),
        };
        let reply = server.rpc("initialize", json!({
            "clientInfo": {"name": "agent_effort_deck", "title": "Agent Effort Deck", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": true}
        }))?;
        server.user_agent = reply["userAgent"].as_str().unwrap_or("unknown").to_owned();
        server.send(json!({"method":"initialized"}))?;
        Ok(server)
    }

    fn send(&self, message: Value) -> Result<()> {
        self.pipe.send(message)
    }

    fn request(&mut self, method: &str, params: Value) -> Result<u64> {
        self.next_id += 1;
        self.send(json!({"id": self.next_id, "method": method, "params": params}))?;
        Ok(self.next_id)
    }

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
        self.send(json!({"id":id,"error":{"code":-32601,"message":"AED does not handle this client request"}}))
    }

    fn models(&mut self) -> Result<Vec<Model>> {
        let mut models = Vec::new();
        let mut cursor: Option<String> = None;
        let mut pages = std::collections::HashSet::new();
        for _ in 0..32 {
            let page: ModelPage = serde_json::from_value(self.rpc(
                "model/list",
                json!({"includeHidden":false,"limit":100,"cursor":cursor}),
            )?)?;
            models.extend(page.data.into_iter().filter(|model| !model.hidden));
            cursor = page.next_cursor;
            let Some(next) = &cursor else {
                return Ok(models);
            };
            ensure!(
                pages.insert(next.clone()),
                "Codex repeated a model catalog cursor"
            );
        }
        bail!("Codex model catalog exceeded 32 pages")
    }

    fn confirm_delegation_disabled(&mut self, thread_id: &str) -> Result<()> {
        let mut cursor = Value::Null;
        let mut seen = [false; 2];
        for _ in 0..32 {
            let page = self.rpc(
                "experimentalFeature/list",
                json!({"threadId":thread_id,"limit":100,"cursor":cursor}),
            )?;
            for feature in page["data"]
                .as_array()
                .context("missing Codex feature list")?
            {
                for (i, name) in ["multi_agent", "multi_agent_v2"].iter().enumerate() {
                    if feature["name"] == *name {
                        ensure!(feature["enabled"] == false, "Codex left {name} enabled");
                        seen[i] = true;
                    }
                }
            }
            cursor = page["nextCursor"].clone();
            if cursor.is_null() {
                ensure!(
                    seen.into_iter().all(|confirmed| confirmed),
                    "Codex did not confirm that native delegation is disabled"
                );
                return Ok(());
            }
        }
        bail!("Codex feature list exceeded 32 pages")
    }
}

fn response(message: &Value) -> Result<Value> {
    if let Some(error) = message.get("error") {
        bail!(
            "{}",
            error["message"]
                .as_str()
                .unwrap_or("Codex rejected the request")
        );
    }
    message
        .get("result")
        .cloned()
        .context("missing Codex response result")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelPage {
    data: Vec<Model>,
    next_cursor: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    id: String,
    pub model: String,
    pub display_name: String,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    is_default: bool,
    #[serde(default)]
    pub supported_reasoning_efforts: Vec<Effort>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Effort {
    pub reasoning_effort: String,
}

pub fn models(environment: &NativeEnvironment) -> Result<Vec<Model>> {
    Server::connect(environment, None)?.models()
}

fn select_tiers(models: &[Model], names: &[String]) -> Result<Vec<Tier>> {
    let selected = if names.is_empty() {
        vec![match models {
            [only] => only,
            _ => models.iter().find(|model| model.is_default).context(
                "Codex did not advertise a default model; select --tiers from aed models codex",
            )?,
        }]
    } else {
        names
            .iter()
            .map(|name| {
                models
                    .iter()
                    .find(|model| &model.model == name || &model.id == name)
                    .with_context(|| format!("Codex does not advertise {name}; run aed models"))
            })
            .collect::<Result<Vec<_>>>()?
    };
    selected
        .into_iter()
        .map(|model| {
            // In the installed protocol Ultra can select a proactive delegation runtime.
            let efforts: Vec<_> = model
                .supported_reasoning_efforts
                .iter()
                .filter(|effort| effort.reasoning_effort != "ultra")
                .map(|effort| effort.reasoning_effort.clone())
                .collect();
            ensure!(
                !efforts.is_empty(),
                "{} has no governed effort levels",
                model.model
            );
            Ok(Tier {
                model: model.model.clone(),
                efforts,
            })
        })
        .collect()
}

fn tool_specifications() -> Value {
    json!([
        {"type":"function","name":"aed_status","description":STATUS_DESCRIPTION,"inputSchema":empty_schema()},
        {"type":"function","name":"aed_request_resources","description":REQUEST_DESCRIPTION,"inputSchema":request_schema()}
    ])
}

enum Phase {
    Idle,
    Configuring {
        id: u64,
        target: Capability,
        prompt: String,
        acknowledged: bool,
        confirmed: bool,
        deadline: Instant,
    },
    Starting {
        id: u64,
        target: Capability,
        prompt: String,
        deadline: Instant,
    },
    Running {
        turn_id: String,
    },
}

pub struct Live {
    server: Server,
    thread_id: String,
    phase: Phase,
    requested: Option<Capability>,
    confirmed: Capability,
    turn_settings: Option<Capability>,
    reroute: Option<String>,
    observation_count: u64,
    ui: Session,
    interrupt_id: Option<u64>,
    host_issue: Option<HostIssue>,
    requires_openai_auth: bool,
    routing: NativeRouting,
    /// Codex has saved at least one turn of this thread.
    resumable: bool,
}

impl Live {
    /// Starts a new saved thread, or resumes a recorded one with its deck.
    pub fn start(
        names: &[String],
        tuning: crate::engine::Tuning,
        resume: Option<&Record>,
        environment: &NativeEnvironment,
        shutdown: Arc<AtomicUsize>,
    ) -> Result<(Self, Deck)> {
        let mut server = Server::connect(environment, Some(shutdown))?;
        let account = server.rpc("account/read", json!({"refreshToken":false}))?;
        ensure!(
            account["requiresOpenaiAuth"] != true || account["account"].is_object(),
            "Codex requires sign-in in the selected native environment; use codex login"
        );
        let native_config = server.rpc("config/read", json!({"includeLayers":false}))?;
        let config = native_config["config"]
            .as_object()
            .context("Codex did not report its effective configuration")?;
        let preferred_model = config.get("model").and_then(Value::as_str);
        let instructions = match config.get("developer_instructions").and_then(Value::as_str) {
            Some(native) if !native.is_empty() => format!("{native}\n\n{INSTRUCTIONS}"),
            _ => INSTRUCTIONS.to_owned(),
        };
        let models = server.models()?;
        let deck = match resume {
            Some(record) => {
                let recorded: Vec<_> = record.tiers.iter().map(|tier| tier.model.clone()).collect();
                let offered =
                    select_tiers(&models, &recorded).is_ok_and(|tiers| tiers == record.tiers);
                crate::session::resumed_deck(record, "Codex", offered, names, |names| {
                    select_tiers(&models, names)
                })?
            }
            None => {
                let selected = preferred_model
                    .filter(|_| names.is_empty())
                    .map(|model| [model.to_owned()]);
                let names = selected.as_ref().map_or(names, |names| names.as_slice());
                Deck::new(select_tiers(&models, names)?, tuning)?
            }
        };
        let target = deck.target();
        let cwd = std::env::current_dir()?;
        let mut params = json!({
            "model":target.model, "config":{"model_reasoning_effort":target.effort},
            "cwd":cwd.to_str().context("Codex requires a UTF-8 working directory")?,
            "developerInstructions":instructions,
        });
        // Codex stores a thread's dynamic tools with the thread, so a resumed
        // thread keeps AED's tools.
        let result = match resume {
            Some(record) => {
                params["threadId"] = json!(record.native_id);
                server.rpc("thread/resume", params)?
            }
            None => {
                params["ephemeral"] = json!(false);
                params["allowProviderModelFallback"] = json!(false);
                params["dynamicTools"] = tool_specifications();
                server.rpc("thread/start", params)?
            }
        };
        let routing = NativeRouting {
            provider: result["modelProvider"].as_str().map(str::to_owned),
            auth_kind: account["account"]["type"].as_str().map(str::to_owned),
        };
        if let Some(record) = resume {
            record.routing.verify(&routing)?;
        }
        let confirmed = capability(&result, "reasoningEffort")?;
        ensure!(
            confirmed == target,
            "Codex initialized with {} / {}, expected {} / {}",
            confirmed.model,
            confirmed.effort,
            target.model,
            target.effort
        );
        let thread_id = result["thread"]["id"]
            .as_str()
            .context("missing Codex thread ID")?
            .to_owned();
        ensure!(
            resume.is_none_or(|record| record.native_id == thread_id),
            "Codex returned a different thread from the one requested"
        );
        server.confirm_delegation_disabled(&thread_id)?;
        Ok((
            Self {
                server,
                thread_id,
                phase: Phase::Idle,
                requested: None,
                confirmed,
                turn_settings: None,
                reroute: None,
                observation_count: 0,
                ui: Session::default(),
                interrupt_id: None,
                host_issue: None,
                requires_openai_auth: account["requiresOpenaiAuth"] == true,
                routing,
                resumable: resume.is_some(),
            },
            deck,
        ))
    }

    fn turn_id(&self) -> Option<&str> {
        match &self.phase {
            Phase::Running { turn_id } => Some(turn_id),
            _ => None,
        }
    }

    fn configure(&mut self, target: Capability, prompt: String) -> Result<()> {
        self.ui.rejected = false;
        self.ui.notice.clear();
        self.requested = Some(target.clone());
        if self.confirmed == target {
            return self.start_turn(target, prompt);
        }
        let id = self.server.request(
            "thread/settings/update",
            json!({
                "threadId": self.thread_id, "model": target.model, "effort": target.effort
            }),
        )?;
        self.phase = Phase::Configuring {
            id,
            target,
            prompt,
            acknowledged: false,
            confirmed: false,
            deadline: Instant::now() + RPC_TIMEOUT,
        };
        Ok(())
    }

    fn start_turn(&mut self, target: Capability, prompt: String) -> Result<()> {
        let id = self.server.request(
            "turn/start",
            json!({
                "threadId":self.thread_id, "model":target.model, "effort":target.effort,
                "input":[{"type":"text","text":prompt,"text_elements":[]}]
            }),
        )?;
        self.ui.turn_result = None;
        self.ui.usage_latest = None;
        self.turn_settings = None;
        self.reroute = None;
        self.interrupt_id = None;
        self.phase = Phase::Starting {
            id,
            target,
            prompt,
            deadline: Instant::now() + RPC_TIMEOUT,
        };
        Ok(())
    }

    fn reject(&mut self, prompt: String, reason: impl Into<String>) {
        self.phase = Phase::Idle;
        self.ui.reject(prompt, reason);
    }

    fn handle(&mut self, message: Value, deck: &Deck) -> Result<()> {
        let Some(method) = message["method"].as_str() else {
            return self.handle_reply(&message);
        };
        let params = &message["params"];
        if method == "account/updated" && message.get("id").is_none() {
            if self.requires_openai_auth && params.get("authMode").is_some_and(Value::is_null) {
                let issue = HostIssue {
                    kind: "auth",
                    native: "account/updated".into(),
                    retrying: false,
                };
                self.ui.notice = issue.notice("Codex");
                self.host_issue = Some(issue);
            }
            return Ok(());
        }
        if params["threadId"] != self.thread_id {
            if let Some(id) = message.get("id") {
                self.server.unsupported(id)?;
            }
            return Ok(());
        }
        if method == "thread/settings/updated" {
            self.confirmed = capability(&params["threadSettings"], "effort")?;
            if let Phase::Configuring {
                target, confirmed, ..
            } = &mut self.phase
            {
                *confirmed = *target == self.confirmed;
                if !*confirmed {
                    self.ui.notice = "Codex reported different settings. Waiting for the requested configuration.".into();
                }
            }
            return Ok(());
        }
        let in_turn = self
            .turn_id()
            .is_some_and(|turn_id| params["turnId"] == turn_id);
        if let Some(id) = message.get("id") {
            return if in_turn {
                self.handle_request(id, method, params, deck)
            } else if method.ends_with("/requestApproval") {
                // An approval for a turn that has ended is cancelled in the
                // form Codex expects, not refused as an unknown method.
                self.server
                    .send(json!({"id":id, "result":{"decision":"cancel"}}))
            } else {
                self.server.unsupported(id)
            };
        }
        match method {
            "turn/completed" if self.turn_id().is_some_and(|id| params["turn"]["id"] == id) => {
                let turn = &params["turn"];
                let status = turn["status"].as_str().unwrap_or("unknown");
                self.ui.turn_result = Some(status.to_owned());
                if status == "completed" {
                    self.host_issue = None;
                } else if !turn["error"]["codexErrorInfo"].is_null() {
                    self.host_issue = Some(provider_issue(&turn["error"], false));
                }
                self.ui.notice = match status {
                    "completed" => "Turn complete.".into(),
                    "interrupted" => "Turn interrupted.".into(),
                    _ => format!(
                        "Turn {status}. {}",
                        turn["error"]["message"].as_str().unwrap_or("")
                    ),
                };
                self.ui.approvals.clear();
                self.phase = Phase::Idle;
            }
            "item/agentMessage/delta" if in_turn => {
                // Output resumed, so a retry the host announced has passed.
                self.host_issue = None;
                if let Some(delta) = params["delta"].as_str() {
                    self.ui.append_output(delta);
                }
            }
            "item/completed" if in_turn && params["item"]["type"] == "agentMessage" => {
                if let Some(text) = params["item"]["text"].as_str() {
                    self.host_issue = None;
                    self.ui.finish_message(text);
                }
            }
            "model/rerouted" if in_turn => {
                self.reroute = params["toModel"].as_str().map(str::to_owned);
                if self.reroute.is_some() {
                    self.observation_count += 1;
                }
                self.ui.notice = "Codex reported a model reroute.".into();
            }
            "thread/tokenUsage/updated" if in_turn => {
                let usage = &params["tokenUsage"];
                self.ui.usage_latest = Usage::native("tokenUsage.last", &usage["last"]);
                self.ui.usage_total = Usage::native("tokenUsage.total", &usage["total"]);
            }
            "error" => {
                let error = &params["error"];
                let issue = provider_issue(error, params["willRetry"] == true);
                self.ui.notice = issue.notice("Codex");
                self.host_issue = Some(issue);
            }
            "serverRequest/resolved" => self
                .ui
                .approvals
                .retain(|approval| approval.id != params["requestId"]),
            _ => {}
        }
        Ok(())
    }

    fn handle_reply(&mut self, message: &Value) -> Result<()> {
        if self.interrupt_id.is_some_and(|id| message["id"] == id)
            && let Err(error) = response(message)
        {
            self.interrupt_id = None;
            self.ui.notice = format!("Interrupt rejected. {error}");
        }
        match &mut self.phase {
            Phase::Configuring {
                id,
                acknowledged,
                prompt,
                ..
            } if message["id"] == *id => match response(message) {
                Ok(_) => *acknowledged = true,
                Err(error) => {
                    let prompt = std::mem::take(prompt);
                    self.reject(prompt, format!("Settings rejected. {error}"));
                }
            },
            Phase::Starting {
                id, target, prompt, ..
            } if message["id"] == *id => match response(message) {
                Ok(result) => {
                    ensure!(
                        self.confirmed == *target,
                        "Codex settings changed while starting the turn"
                    );
                    let turn_id = result["turn"]["id"]
                        .as_str()
                        .context("missing Codex turn ID")?
                        .to_owned();
                    self.turn_settings = Some(target.clone());
                    self.resumable = true;
                    self.ui.begin_turn(prompt);
                    self.phase = Phase::Running { turn_id };
                }
                Err(error) => {
                    let prompt = std::mem::take(prompt);
                    self.reject(prompt, format!("Turn rejected. {error}"));
                }
            },
            _ => {}
        }
        Ok(())
    }

    fn handle_request(
        &mut self,
        id: &Value,
        method: &str,
        params: &Value,
        deck: &Deck,
    ) -> Result<()> {
        match method {
            "item/tool/call" => {
                let (success, text) = if params["namespace"].is_null() {
                    let status = crate::session::status(
                        deck,
                        &self.state(deck),
                        "Codex reports configuration and model reroutes, with no backend effort attestation.",
                    );
                    let tool = params["tool"].as_str().unwrap_or_default();
                    self.ui.tool_call(tool, &params["arguments"], deck, status)
                } else {
                    (false, "AED tool unavailable.".into())
                };
                self.server
                    .send(json!({"id":id, "result":{"success":success,
                    "contentItems":[{"type":"inputText","text":text}]}}))?;
            }
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                let reason = params["reason"].as_str().unwrap_or_default();
                let cwd = params["cwd"].as_str().unwrap_or_default();
                let command = params["command"].as_str().unwrap_or_default();
                let is_file = method == "item/fileChange/requestApproval";
                let grant_root = params["grantRoot"].as_str().unwrap_or_default();
                let offered = params["availableDecisions"]
                    .as_array()
                    .is_none_or(|choices| choices.iter().any(|choice| *choice == "accept"));
                let can_accept = !is_file
                    && offered
                    && !command.is_empty()
                    && (params["kind"].is_null() || params["kind"] == "command")
                    && params["additionalPermissions"].is_null()
                    && params["networkApprovalContext"].is_null();
                let title = if is_file { "File change" } else { "Command" };
                let description = format!("{title}\n{command}\n{cwd} {grant_root}\n{reason}");
                self.ui.approvals.push_back(Approval {
                    id: id.clone(),
                    description,
                    can_accept,
                    // The decisions Codex offered, so a decline uses one of them.
                    input: params["availableDecisions"].clone(),
                });
            }
            _ => self.server.unsupported(id)?,
        }
        Ok(())
    }
}

impl Agent for Live {
    fn name(&self) -> &'static str {
        "CODEX"
    }

    fn ui(&self) -> &Session {
        &self.ui
    }

    fn ui_mut(&mut self) -> &mut Session {
        &mut self.ui
    }

    fn ready(&self) -> bool {
        matches!(self.phase, Phase::Idle)
    }

    fn routing(&self) -> &NativeRouting {
        &self.routing
    }

    fn activity(&self) -> Activity {
        if self.host_issue.as_ref().is_some_and(HostIssue::blocks_work) {
            Activity::Blocked
        } else if matches!(self.phase, Phase::Idle) || !self.ui.approvals.is_empty() {
            Activity::Waiting
        } else {
            Activity::Working
        }
    }

    fn state(&self, deck: &Deck) -> HostState {
        let phase = match self.phase {
            Phase::Idle => "idle",
            Phase::Configuring { .. } => "configuring",
            Phase::Starting { .. } => "starting",
            Phase::Running { .. } if !self.ui.approvals.is_empty() => "approval",
            Phase::Running { .. } => "running",
        };
        HostState {
            host: "codex",
            phase,
            applies_at: Boundary::NextTurn,
            requested: self.requested.clone(),
            confirmed: self.confirmed.clone(),
            turn_settings: self.turn_settings.clone(),
            observed_model: self.reroute.clone(),
            observation_count: self.observation_count,
            transition_rejected: self.ui.rejected,
            pending: self.turn_settings.as_ref().unwrap_or(&self.confirmed) != &deck.target(),
            blocked_switches: 0,
            unguarded_switches: 0,
            host_issue: self.host_issue.clone(),
            activity: self.activity(),
            observed_mismatch: false,
            last_switch: None,
            native_id: self.resumable.then(|| self.thread_id.clone()),
            host_version: Some(self.server.user_agent.clone()),
        }
    }

    fn submit(&mut self, deck: &Deck, prompt: String) -> Result<()> {
        ensure!(self.ready(), "Codex already has an active request");
        if deck.snapshot().condition == Condition::Exhausted {
            self.reject(prompt, "Recharge the deck to enable a new turn.");
        } else {
            self.configure(deck.target(), prompt)?;
        }
        Ok(())
    }

    fn poll(&mut self, deck: &Deck) -> Result<()> {
        for _ in 0..128 {
            match self.server.pipe.try_next()? {
                Some(message) => self.handle(message, deck)?,
                None => break,
            }
        }
        if matches!(self.phase, Phase::Configuring { deadline, .. } | Phase::Starting { deadline, .. }
            if Instant::now() >= deadline)
        {
            bail!("Codex did not confirm the request in time; closing the managed thread");
        }
        if matches!(
            self.phase,
            Phase::Configuring {
                acknowledged: true,
                confirmed: true,
                ..
            }
        ) && let Phase::Configuring { target, prompt, .. } =
            std::mem::replace(&mut self.phase, Phase::Idle)
        {
            let current = deck.target();
            if deck.snapshot().condition == Condition::Exhausted {
                self.reject(
                    prompt,
                    "Exhausted while configuring. Recharge before resubmitting.",
                );
            } else if current == target && current == self.confirmed {
                self.start_turn(current, prompt)?;
            } else {
                self.configure(current, prompt)?;
            }
        }
        Ok(())
    }

    fn decide(&mut self, approve: bool) -> Result<()> {
        if let Some(approval) = self.ui.approvals.front() {
            if approve && !approval.can_accept {
                self.ui.notice =
                    "This request is missing approval details. Decline it to continue.".into();
                return Ok(());
            }
            let offered = |decision: &str| {
                approval
                    .input
                    .as_array()
                    .is_none_or(|choices| choices.iter().any(|choice| *choice == decision))
            };
            let decision = if approve {
                "accept"
            } else if offered("decline") {
                "decline"
            } else {
                "cancel"
            };
            self.server
                .send(json!({"id":approval.id, "result":{"decision":decision}}))?;
            self.ui.approvals.pop_front();
        }
        Ok(())
    }

    fn interrupt(&mut self) -> Result<()> {
        if let Some(turn_id) = self.turn_id()
            && self.interrupt_id.is_none()
        {
            let id = self.server.request(
                "turn/interrupt",
                json!({"threadId":self.thread_id,"turnId":turn_id}),
            )?;
            self.interrupt_id = Some(id);
            self.ui.notice = "Interrupt requested.".into();
        }
        Ok(())
    }
}

fn provider_issue(error: &Value, retrying: bool) -> HostIssue {
    let info = &error["codexErrorInfo"];
    // Codex sends a code either as a string or as an object keyed by it.
    let native = info
        .as_str()
        .map(str::to_owned)
        .or_else(|| info.as_object()?.keys().next().cloned())
        .unwrap_or_else(|| "other".into());
    let kind = match native.as_str() {
        "usageLimitExceeded" | "sessionBudgetExceeded" => "usage_limit",
        "apiKeySpendLimitExceeded"
        | "projectSpendLimitExceeded"
        | "organizationSpendLimitExceeded" => "billing",
        "rateLimitExceeded" => "rate_limit",
        "serverOverloaded" | "flexUnavailable" | "policyCapacityUnavailable" => "overloaded",
        "unauthorized" => "auth",
        "contextWindowExceeded" => "context_limit",
        "httpConnectionFailed"
        | "responseStreamConnectionFailed"
        | "responseStreamDisconnected"
        | "responseTooManyFailedAttempts" => "connection",
        "internalServerError" => "server_error",
        "modelNotFound" => "model_unavailable",
        _ => "other",
    };
    HostIssue {
        kind,
        native,
        retrying,
    }
}

fn capability(value: &Value, effort_field: &str) -> Result<Capability> {
    Ok(Capability {
        model: value["model"]
            .as_str()
            .context("Codex did not report a model")?
            .to_owned(),
        effort: value[effort_field]
            .as_str()
            .context("Codex did not report a reasoning effort")?
            .to_owned(),
    })
}
