use crate::engine::{Capability, Deck, Tier};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{self, BufRead, BufReader, Read, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    thread,
    time::{Duration, Instant},
};

const RPC_TIMEOUT: Duration = Duration::from_secs(15);
const MESSAGE_LIMIT: u64 = 8 * 1024 * 1024;

struct Server {
    child: Child,
    input: Option<SyncSender<Value>>,
    output: Receiver<Result<Value>>,
    next_id: u64,
}

impl Server {
    fn connect() -> Result<Self> {
        let mut command = Command::new("codex");
        command.args([
            "app-server",
            "--listen",
            "stdio://",
            "--disable",
            "multi_agent",
            "--disable",
            "multi_agent_v2",
        ]);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("start the installed Codex CLI")?;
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
                    Ok(0) => Err(anyhow!("Codex closed its protocol stream")),
                    Ok(size) if size as u64 > MESSAGE_LIMIT => {
                        Err(anyhow!("Codex protocol message exceeds 8 MiB"))
                    }
                    Ok(_) => {
                        serde_json::from_slice(&line).context("invalid Codex protocol message")
                    }
                    Err(error) => Err(error.into()),
                };
                let stop = message.is_err();
                if reads.send(message).is_err() || stop {
                    break;
                }
            }
        });
        let mut server = Self {
            child,
            input: Some(input),
            output,
            next_id: 0,
        };
        server.rpc("initialize", json!({
            "clientInfo": {"name": "agent_effort_deck", "title": "Agent Effort Deck", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": true}
        }))?;
        server.send(json!({"method":"initialized"}))?;
        Ok(server)
    }

    fn send(&self, message: Value) -> Result<()> {
        self.input
            .as_ref()
            .expect("server owned")
            .try_send(message)
            .map_err(|_| anyhow!("Codex protocol write queue unavailable"))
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
            let message = self
                .output
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .with_context(|| format!("waiting for Codex {method}"))??;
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
        let mut cursor = None;
        for _ in 0..32 {
            let page: ModelPage = serde_json::from_value(self.rpc(
                "model/list",
                json!({"includeHidden":false,"limit":100,"cursor":cursor}),
            )?)?;
            models.extend(page.data.into_iter().filter(|model| !model.hidden));
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(models);
            }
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

impl Drop for Server {
    fn drop(&mut self) {
        self.input.take();
        for _ in 0..12 {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(25));
        }
        #[cfg(unix)]
        // This process group was created solely for this App Server.
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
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
    pub supported_reasoning_efforts: Vec<Effort>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Effort {
    pub reasoning_effort: String,
}

pub fn models() -> Result<Vec<Model>> {
    Server::connect()?.models()
}

fn select_tiers(models: &[Model], names: &[String]) -> Result<Vec<Tier>> {
    let selected = if names.is_empty() {
        vec![
            models
                .iter()
                .find(|model| model.is_default)
                .context("no default Codex model; use --tiers")?,
        ]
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

const INSTRUCTIONS: &str = "This thread runs under Agent Effort Deck (AED). The operator's pump governs the model and reasoning effort at turn boundaries. Use aed_status for live energy, target, and host configuration. Use aed_request_resources to ask the operator for help if it would benefit the task. A request does not charge the pump. Continue useful work with the current resources. Keep the work in this managed thread and leave capability changes to the operator.";

fn tool_specifications() -> Value {
    json!([
        {"type":"function","name":"aed_status","description":"Read the current AED charge, critical state, target, and host-reported settings.",
         "inputSchema":{"type":"object","properties":{},"additionalProperties":false}},
        {"type":"function","name":"aed_request_resources","description":"Ask the AED operator for resources without changing charge, model, or effort.",
         "inputSchema":{"type":"object","properties":{
            "capability":{"type":"string","description":"The capability requested."},
            "reason":{"type":"string","description":"Briefly explain the task or decision that needs it."},
            "urgent":{"type":"boolean"}
         },"required":["capability","reason"],"additionalProperties":false}}
    ])
}

#[derive(Serialize)]
pub struct ResourceRequest {
    pub capability: String,
    pub reason: String,
    pub urgent: bool,
}

pub struct Approval {
    pub id: Value,
    pub description: String,
    pub can_accept: bool,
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

#[derive(Serialize)]
pub struct HostState<'a> {
    pub phase: &'static str,
    pub requested: &'a Option<Capability>,
    pub configured: &'a Capability,
    pub turn_settings: &'a Option<Capability>,
    pub reported_reroute: &'a Option<String>,
    pub transition_rejected: bool,
    pub pending: bool,
}

pub struct Live {
    server: Server,
    thread_id: String,
    phase: Phase,
    requested: Option<Capability>,
    configured: Capability,
    turn_settings: Option<Capability>,
    reroute: Option<String>,
    pub notice: String,
    pub rejected: bool,
    pub restored_prompt: Option<String>,
    pub approvals: VecDeque<Approval>,
    pub resource_request: Option<ResourceRequest>,
    pub output: String,
    message_start: usize,
    pub turn_result: Option<String>,
    pub usage_total: Option<u64>,
    pub resource_requests: u64,
    pub status_reads: u64,
    interrupt_id: Option<u64>,
}

impl Live {
    pub fn start(names: &[String], tuning: crate::engine::Tuning) -> Result<(Self, Deck)> {
        let mut server = Server::connect()?;
        let deck = Deck::new(select_tiers(&server.models()?, names)?, tuning)?;
        let target = deck.target();
        let cwd = std::env::current_dir()?;
        let result = server.rpc(
            "thread/start",
            json!({
                "model":target.model, "config":{"model_reasoning_effort":target.effort},
                "cwd":cwd.to_str().context("Codex requires a UTF-8 working directory")?,
                "ephemeral":true, "sandbox":"workspace-write", "approvalPolicy":"on-request",
                "approvalsReviewer":"user", "allowProviderModelFallback":false,
                "developerInstructions":INSTRUCTIONS, "dynamicTools":tool_specifications()
            }),
        )?;
        let configured = capability(&result, "reasoningEffort")?;
        ensure!(
            configured == target,
            "Codex initialized with {} / {}, expected {} / {}",
            configured.model,
            configured.effort,
            target.model,
            target.effort
        );
        ensure!(
            result["approvalPolicy"] == "on-request"
                && result["sandbox"]["type"] == "workspaceWrite",
            "Codex did not apply the managed workspace and approval settings"
        );
        let thread_id = result["thread"]["id"]
            .as_str()
            .context("missing Codex thread ID")?
            .to_owned();
        server.confirm_delegation_disabled(&thread_id)?;
        Ok((
            Self {
                server,
                thread_id,
                phase: Phase::Idle,
                requested: None,
                configured,
                turn_settings: None,
                reroute: None,
                notice: String::new(),
                rejected: false,
                restored_prompt: None,
                approvals: VecDeque::new(),
                resource_request: None,
                output: String::new(),
                message_start: 0,
                turn_result: None,
                usage_total: None,
                resource_requests: 0,
                status_reads: 0,
                interrupt_id: None,
            },
            deck,
        ))
    }

    pub fn ready(&self) -> bool {
        matches!(self.phase, Phase::Idle)
    }

    fn turn_id(&self) -> Option<&str> {
        match &self.phase {
            Phase::Running { turn_id } => Some(turn_id),
            _ => None,
        }
    }

    pub fn state(&self, deck: &Deck) -> HostState<'_> {
        let phase = match self.phase {
            Phase::Idle => "idle",
            Phase::Configuring { .. } => "configuring",
            Phase::Starting { .. } => "starting",
            Phase::Running { .. } if !self.approvals.is_empty() => "approval",
            Phase::Running { .. } => "running",
        };
        HostState {
            phase,
            requested: &self.requested,
            configured: &self.configured,
            turn_settings: &self.turn_settings,
            reported_reroute: &self.reroute,
            transition_rejected: self.rejected,
            pending: self.turn_settings.as_ref().unwrap_or(&self.configured) != &deck.target(),
        }
    }

    pub fn submit(&mut self, deck: &Deck, prompt: String) -> Result<()> {
        ensure!(self.ready(), "Codex already has an active request");
        if deck.snapshot().condition == crate::engine::Condition::Exhausted {
            self.reject(prompt, "Pump to enable a new turn.");
        } else {
            self.configure(deck.target(), prompt)?;
        }
        Ok(())
    }

    fn configure(&mut self, target: Capability, prompt: String) -> Result<()> {
        self.rejected = false;
        self.notice.clear();
        self.requested = Some(target.clone());
        if self.configured == target {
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
        self.turn_result = None;
        self.turn_settings = None;
        self.reroute = None;
        self.usage_total = None;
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
        self.rejected = true;
        self.notice = reason.into();
        self.restored_prompt = Some(prompt);
    }

    pub fn poll(&mut self, deck: &Deck) -> Result<()> {
        for _ in 0..128 {
            match self.server.output.try_recv() {
                Ok(message) => self.handle(message?, deck)?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => bail!("Codex disconnected"),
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
            if deck.snapshot().condition == crate::engine::Condition::Exhausted {
                self.reject(
                    prompt,
                    "Exhausted while configuring. Pump before resubmitting.",
                );
            } else if current == target && current == self.configured {
                self.start_turn(current, prompt)?;
            } else {
                self.configure(current, prompt)?;
            }
        }
        Ok(())
    }

    fn handle(&mut self, message: Value, deck: &Deck) -> Result<()> {
        let Some(method) = message["method"].as_str() else {
            return self.handle_reply(&message);
        };
        let params = &message["params"];
        if params["threadId"] != self.thread_id {
            if let Some(id) = message.get("id") {
                self.server.unsupported(id)?;
            }
            return Ok(());
        }
        if method == "thread/settings/updated" {
            self.configured = capability(&params["threadSettings"], "effort")?;
            if let Phase::Configuring {
                target, confirmed, ..
            } = &mut self.phase
            {
                *confirmed = *target == self.configured;
                if !*confirmed {
                    self.notice = "Codex reported different settings. Waiting for the requested configuration.".into();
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
            } else {
                self.server.unsupported(id)
            };
        }
        match method {
            "turn/completed" if self.turn_id().is_some_and(|id| params["turn"]["id"] == id) => {
                let turn = &params["turn"];
                let status = turn["status"].as_str().unwrap_or("unknown");
                self.turn_result = Some(status.to_owned());
                self.notice = match status {
                    "completed" => "Turn complete.".into(),
                    "interrupted" => "Turn interrupted.".into(),
                    _ => format!(
                        "Turn {status}. {}",
                        turn["error"]["message"].as_str().unwrap_or("")
                    ),
                };
                self.approvals.clear();
                self.phase = Phase::Idle;
            }
            "item/agentMessage/delta" if in_turn => {
                if let Some(delta) = params["delta"].as_str() {
                    self.append_output(delta);
                }
            }
            "item/completed" if in_turn && params["item"]["type"] == "agentMessage" => {
                if let Some(text) = params["item"]["text"].as_str() {
                    self.finish_message(text);
                }
            }
            "model/rerouted" if in_turn => {
                self.reroute = params["toModel"].as_str().map(str::to_owned);
                self.notice = "Codex reported a model reroute.".into();
            }
            "thread/tokenUsage/updated" if in_turn => {
                self.usage_total = params["tokenUsage"]["last"]["totalTokens"].as_u64();
            }
            "serverRequest/resolved" => self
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
            self.notice = format!("Interrupt rejected. {error}");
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
                        self.configured == *target,
                        "Codex settings changed while starting the turn"
                    );
                    let turn_id = result["turn"]["id"]
                        .as_str()
                        .context("missing Codex turn ID")?
                        .to_owned();
                    self.turn_settings = Some(target.clone());
                    self.output.clear();
                    self.message_start = 0;
                    self.resource_request = None;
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

    fn append_output(&mut self, text: &str) {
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

    fn finish_message(&mut self, text: &str) {
        self.output.truncate(self.message_start);
        self.append_output(text);
        self.append_output("\n\n");
        self.message_start = self.output.len();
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
                let (success, text) = match params["tool"].as_str() {
                    Some("aed_status") if params["namespace"].is_null() => {
                        self.status_reads += 1;
                        (true, json!({
                            "active":true,"resources":deck.snapshot(),"codex":self.state(deck),
                            "effective_note":"Codex reports configuration and model reroutes, with no backend effort attestation."
                        }).to_string())
                    }
                    Some("aed_request_resources") if params["namespace"].is_null() => {
                        match parse_resource_request(&params["arguments"]) {
                            Some(request) => {
                                self.resource_request = Some(request);
                                self.resource_requests += 1;
                                (true, "Delivered to the operator. Charge and capability are unchanged.".into())
                            }
                            None => (false, "Provide a brief capability and reason, with optional urgent boolean.".into()),
                        }
                    }
                    _ => (false, "AED tool unavailable.".into()),
                };
                self.server
                    .send(json!({"id":id, "result":{"success":success,
                    "contentItems":[{"type":"inputText","text":text}]}}))?;
            }
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                let reason = params["reason"].as_str().unwrap_or_default();
                let cwd = params["cwd"].as_str().unwrap_or_default();
                let command = params["command"].as_str().unwrap_or_default();
                let item = params["itemId"].as_str().unwrap_or_default();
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
                let description =
                    format!("{title} {item}\n{command}\n{cwd} {grant_root}\n{reason}");
                self.approvals.push_back(Approval {
                    id: id.clone(),
                    description,
                    can_accept,
                });
            }
            _ => self.server.unsupported(id)?,
        }
        Ok(())
    }

    pub fn decide(&mut self, approve: bool) -> Result<()> {
        if let Some(approval) = self.approvals.front() {
            if approve && !approval.can_accept {
                self.notice =
                    "This request is missing approval details. Decline it to continue.".into();
                return Ok(());
            }
            self.server.send(json!({"id":approval.id, "result":{"decision":if approve {"accept"} else {"decline"}}}))?;
            self.approvals.pop_front();
        }
        Ok(())
    }

    pub fn interrupt(&mut self) -> Result<()> {
        if let Some(turn_id) = self.turn_id()
            && self.interrupt_id.is_none()
        {
            let id = self.server.request(
                "turn/interrupt",
                json!({"threadId":self.thread_id,"turnId":turn_id}),
            )?;
            self.interrupt_id = Some(id);
            self.notice = "Interrupt requested.".into();
        }
        Ok(())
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

fn parse_resource_request(args: &Value) -> Option<ResourceRequest> {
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
