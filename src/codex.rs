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
    collections::{BTreeMap, BTreeSet},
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
    account_update: Option<Value>,
}

impl Server {
    fn connect(
        environment: &NativeEnvironment,
        shutdown: Option<Arc<AtomicUsize>>,
    ) -> Result<Self> {
        let mut command = crate::process::command("codex");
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
            account_update: None,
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
            if message["method"] == "account/updated"
                && message.get("id").is_none()
                && message["params"].get("authMode").is_some()
            {
                self.account_update = Some(json!({
                    "authMode": message["params"]["authMode"],
                    "planType": message["params"]["planType"],
                }));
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
    pub is_default: bool,
    #[serde(default)]
    pub supported_reasoning_efforts: Vec<Effort>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Effort {
    pub reasoning_effort: String,
}

impl Model {
    pub fn managed_efforts(&self) -> impl Iterator<Item = &str> {
        self.supported_reasoning_efforts
            .iter()
            .map(|effort| effort.reasoning_effort.as_str())
            // The installed protocol can select proactive delegation at Ultra.
            .filter(|effort| *effort != "ultra")
    }
}

pub fn models(environment: &NativeEnvironment) -> Result<Vec<Model>> {
    Server::connect(environment, None)?.models()
}

fn select_tiers(models: &[Model], names: &[String]) -> Result<Vec<Tier>> {
    let selected = if names.is_empty() {
        vec![(
            match models {
                [only] => only,
                _ => models.iter().find(|model| model.is_default).context(
                    "Codex did not advertise a default model; select --tiers from aed models codex",
                )?,
            },
            None,
        )]
    } else {
        names
            .iter()
            .map(|name| {
                let wanted = crate::session::tier_model(name);
                models
                    .iter()
                    .find(|model| model.model == wanted || model.id == wanted)
                    .map(|model| (model, Some(name)))
                    .with_context(|| format!("Codex does not advertise {wanted}; run aed models"))
            })
            .collect::<Result<Vec<_>>>()?
    };
    selected
        .into_iter()
        .map(|(model, name)| {
            let offered: Vec<_> = model.managed_efforts().map(str::to_owned).collect();
            let efforts = match name {
                Some(name) => crate::session::tier_efforts(name, &offered)?,
                None => offered,
            };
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

#[derive(Default)]
struct Provider {
    plan: Option<String>,
    auth_mode: Option<String>,
    reading: Option<(u64, Instant)>,
    note: Option<&'static str>,
    ordinary_usage_allowed: Option<bool>,
    buckets: BTreeMap<String, LimitBucket>,
    updated_during_read: BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LimitBucket {
    limit_id: Option<String>,
    limit_name: Option<String>,
    primary: Option<LimitWindow>,
    secondary: Option<LimitWindow>,
    rate_limit_reached_type: Option<String>,
    spend_control_reached: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LimitWindow {
    used_percent: i64,
    window_duration_mins: Option<u64>,
    resets_at: Option<u64>,
}

impl Provider {
    fn receive_bucket(&mut self, key: Option<&str>, value: &Value, update: bool) {
        if let Ok(bucket) = serde_json::from_value::<LimitBucket>(value.clone()) {
            let key = key
                .or(bucket.limit_id.as_deref())
                .unwrap_or("default")
                .to_owned();
            if update && self.reading.is_some() {
                self.updated_during_read.insert(key.clone());
            }
            if update || !self.updated_during_read.contains(&key) {
                self.buckets.insert(key, bucket);
            }
        }
    }

    fn limit_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for (id, bucket) in &self.buckets {
            let name = bucket.limit_name.as_deref().unwrap_or(id);
            for (kind, window) in [
                ("primary", &bucket.primary),
                ("secondary", &bucket.secondary),
            ] {
                if let Some(window) = window {
                    let duration = window
                        .window_duration_mins
                        .map_or_else(|| kind.to_owned(), |minutes| format!("{minutes}m"));
                    let reset = window.resets_at.map_or_else(String::new, |epoch| {
                        format!(" · {}", crate::session::reset_remaining(epoch))
                    });
                    lines.push(format!(
                        "{name} · {duration}  {}% used{reset}",
                        window.used_percent
                    ));
                }
            }
            if let Some(limit) = &bucket.rate_limit_reached_type {
                lines.push(format!("{name} · {limit}"));
            }
            if bucket.spend_control_reached == Some(true) {
                lines.push(format!("{name} · spend control reached"));
            }
        }
        lines
    }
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
    provider: Provider,
    auth_changed: bool,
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
                if let Some([model]) = &selected {
                    // A newer configuration can name a model this Codex install
                    // does not offer. AED does not substitute another model.
                    ensure!(
                        models.iter().any(|m| &m.model == model || &m.id == model),
                        "Codex is configured for {model}, which this Codex install does not \
                         list; update Codex or choose --tiers from aed models codex"
                    );
                }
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
        let update = server.account_update.take();
        let mut session = Self {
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
            provider: Provider {
                plan: account["account"]["planType"].as_str().map(str::to_owned),
                ..Provider::default()
            },
            auth_changed: false,
            routing,
            resumable: resume.is_some(),
        };
        if let Some(update) = update {
            session.update_account(&update);
        }
        Ok((session, deck))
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
        if message.get("id").is_none() {
            match method {
                "account/updated" => {
                    self.update_account(params);
                    return Ok(());
                }
                "account/rateLimits/updated" => {
                    self.provider
                        .receive_bucket(None, &params["rateLimits"], true);
                    return Ok(());
                }
                _ => {}
            }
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
                self.ui.end_turn(status);
                if status == "completed" {
                    self.clear_turn_issue();
                } else if !turn["error"]["codexErrorInfo"].is_null()
                    && self
                        .host_issue
                        .as_ref()
                        .is_none_or(|issue| issue.native != "account/updated")
                {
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
                self.clear_turn_issue();
                if let Some(delta) = params["delta"].as_str() {
                    self.ui.append_output(delta);
                }
            }
            "item/completed" if in_turn && params["item"]["type"] == "agentMessage" => {
                if let Some(text) = params["item"]["text"].as_str() {
                    self.clear_turn_issue();
                    self.ui.finish_message(text);
                }
            }
            "item/started" if in_turn => {
                // A line in the conversation for each command, edit or tool.
                let item = &params["item"];
                let field = |name: &str| match &item[name] {
                    Value::String(text) => text.clone(),
                    Value::Array(parts) => parts
                        .iter()
                        .filter_map(|part| part.as_str().or_else(|| part["path"].as_str()))
                        .collect::<Vec<_>>()
                        .join(" "),
                    _ => String::new(),
                };
                match item["type"].as_str() {
                    Some("commandExecution") => self.ui.note_tool("command", &field("command")),
                    Some("fileChange") => self.ui.note_tool("edit", &field("changes")),
                    Some("mcpToolCall") => self.ui.note_tool(
                        item["tool"].as_str().unwrap_or("tool"),
                        item["server"].as_str().unwrap_or_default(),
                    ),
                    Some("webSearch") => self.ui.note_tool("search", &field("query")),
                    _ => {}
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
            "error"
                if self
                    .host_issue
                    .as_ref()
                    .is_none_or(|issue| issue.native != "account/updated") =>
            {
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

    fn update_account(&mut self, params: &Value) {
        self.provider.plan = params["planType"].as_str().map(str::to_owned);
        if let Some(mode) = params.get("authMode") {
            let mode = mode.as_str();
            if self.provider.auth_mode.as_deref() != mode || mode.is_none() {
                self.provider.buckets.clear();
                self.provider.ordinary_usage_allowed = None;
                self.provider.reading = None;
                self.provider.note = None;
            }
            self.provider.auth_mode = Some(mode.unwrap_or("signed out").to_owned());
            let expected = match self.routing.auth_kind.as_deref() {
                Some("chatgpt") => Some("chatgpt"),
                Some("apiKey") => Some("apikey"),
                _ => None,
            };
            self.auth_changed |= matches!((expected, mode), (Some(old), Some(new)) if old != new);
            let kind = if self.auth_changed {
                Some("auth_changed")
            } else if self.requires_openai_auth && mode.is_none() {
                Some("auth")
            } else {
                None
            };
            if let Some(kind) = kind {
                let issue = HostIssue {
                    kind,
                    native: "account/updated".into(),
                    retrying: false,
                };
                self.ui.notice = issue.notice("Codex");
                self.host_issue = Some(issue);
            } else if self
                .host_issue
                .as_ref()
                .is_some_and(|issue| issue.native == "account/updated")
            {
                self.host_issue = None;
                self.ui.notice = "Codex reported sign-in again.".into();
            }
        }
    }

    fn clear_turn_issue(&mut self) {
        // Buffered output from a previous request cannot restore the account.
        if self
            .host_issue
            .as_ref()
            .is_none_or(|issue| issue.native != "account/updated")
        {
            self.host_issue = None;
        }
    }

    fn handle_reply(&mut self, message: &Value) -> Result<()> {
        if self
            .provider
            .reading
            .is_some_and(|(id, _)| message["id"] == id)
        {
            self.provider.reading = None;
            match response(message) {
                Ok(result) => {
                    self.provider
                        .buckets
                        .retain(|key, _| self.provider.updated_during_read.contains(key));
                    self.provider.ordinary_usage_allowed = result["ordinaryUsageAllowed"].as_bool();
                    if let Some(buckets) = result["rateLimitsByLimitId"]
                        .as_object()
                        .filter(|buckets| !buckets.is_empty())
                    {
                        for (key, value) in buckets {
                            self.provider.receive_bucket(Some(key), value, false);
                        }
                    } else {
                        self.provider
                            .receive_bucket(None, &result["rateLimits"], false);
                    }
                    self.provider.note = self
                        .provider
                        .buckets
                        .is_empty()
                        .then_some("Codex reported no rate-limit buckets.");
                }
                Err(_) => self.provider.note = Some("Codex could not read account rate limits."),
            }
            return Ok(());
        }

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

    fn session_id(&self) -> &str {
        &self.thread_id
    }

    fn provider_details(&self) -> Vec<String> {
        let mut lines = vec![
            format!(
                "Provider  {}",
                self.routing.provider.as_deref().unwrap_or("unreported")
            ),
            format!(
                "Authentication  {}",
                self.provider
                    .auth_mode
                    .as_deref()
                    .or(self.routing.auth_kind.as_deref())
                    .unwrap_or("unreported")
            ),
        ];
        if let Some(plan) = &self.provider.plan {
            lines.push(format!("Plan  {plan}"));
        }
        if let Some(issue) = &self.host_issue {
            lines.push(issue.notice("Codex"));
        }
        if let Some(allowed) = self.provider.ordinary_usage_allowed {
            lines.push(if allowed {
                "Included usage allowed at last account read.".into()
            } else {
                "Included usage unavailable at last account read.".into()
            });
        }
        lines.extend(self.provider.limit_lines());
        if self.provider.reading.is_some() {
            lines.push("Reading Codex rate limits…".into());
        } else if let Some(note) = self.provider.note {
            lines.push(note.into());
        }
        lines
    }

    fn refresh_provider_details(&mut self) -> Result<()> {
        if self.provider.reading.is_some() {
            return Ok(());
        }
        if !matches!(self.routing.auth_kind.as_deref(), Some("chatgpt")) || self.auth_changed {
            self.provider.note =
                Some("Account rate-limit reads are available for ChatGPT sign-in.");
        } else {
            let id = self
                .server
                .request("account/rateLimits/read", Value::Null)?;
            self.provider.reading = Some((id, Instant::now() + RPC_TIMEOUT));
        }
        Ok(())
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
            observed_effort: None,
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
        if let Some(issue) = self
            .host_issue
            .as_ref()
            .filter(|issue| issue.native == "account/updated")
        {
            self.reject(prompt, issue.notice("Codex"));
        } else if deck.snapshot().condition == Condition::Exhausted {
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
        if self
            .provider
            .reading
            .is_some_and(|(_, deadline)| Instant::now() >= deadline)
        {
            self.provider.reading = None;
            self.provider.note = Some("Codex did not reply to the account rate-limit read.");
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
            if let Some(issue) = self
                .host_issue
                .as_ref()
                .filter(|issue| issue.native == "account/updated")
            {
                self.reject(prompt, issue.notice("Codex"));
            } else if deck.snapshot().condition == Condition::Exhausted {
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
            if let Some(approval) = self.ui.approvals.pop_front() {
                self.ui.note_decision(&approval, approve);
            }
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
