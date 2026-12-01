//! A managed Claude Code session over the CLI's stream-json control protocol.
//!
//! AED owns a `claude -p` process with the operator's existing sign-in. It
//! applies the target with `set_model` and `apply_flag_settings`, which the
//! host uses from the next internal model call, and confirms the result with
//! `get_settings`. A `PreModelSwitch` hook refuses model switches that AED did
//! not issue. Each response reports the model that served it.

use crate::{
    engine::{Capability, Condition, Deck, Tier, Tuning},
    session::{
        Agent, Approval, Boundary, HostState, INSTRUCTIONS, Pipe, REQUEST_DESCRIPTION, RPC_TIMEOUT,
        STATUS_DESCRIPTION, Session, empty_schema, request_schema,
    },
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::VecDeque, process::Command, time::Instant};

pub const DEFAULT_TIERS: [&str; 3] = ["opus", "sonnet", "haiku"];
/// Tools that run work under a model or effort the session does not govern.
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

pub struct Live {
    pipe: Pipe,
    next_id: u64,
    running: bool,
    queued: Option<String>,
    config: Option<Config>,
    requested: Option<Capability>,
    configured: Capability,
    turn_settings: Option<Capability>,
    observed: Option<String>,
    /// A target the host refused. AED retries once the deck moves on.
    refused: Option<Capability>,
    blocked_switches: u64,
    interrupt_id: Option<String>,
    ui: Session,
}

fn command() -> Command {
    let mut command = Command::new("claude");
    let mcp = json!({"mcpServers":{"aed":{"type":"sdk","name":"aed"}}});
    command.args([
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--no-session-persistence",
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
    command
}

impl Live {
    fn connect() -> Result<(Self, Value)> {
        let mut live = Self {
            pipe: Pipe::spawn("Claude Code", command())?,
            next_id: 0,
            running: false,
            queued: None,
            config: None,
            requested: None,
            configured: Capability {
                model: String::new(),
                effort: String::new(),
            },
            turn_settings: None,
            observed: None,
            refused: None,
            blocked_switches: 0,
            interrupt_id: None,
            ui: Session::default(),
        };
        let id = live.control(json!({
            "subtype":"initialize",
            "hooks":{"PreModelSwitch":[{"hookCallbackIds":["aed_model_switch"],"onFailure":"block"}]},
            "sdkMcpServers":["aed"]
        }))?;
        let reply = live.wait_reply(&id, "initialize")?;
        ensure!(
            reply["hooks_applied"] == true && reply["hook_on_failure_supported"] == true,
            "Claude Code did not register AED's model switch guard"
        );
        Ok((live, reply))
    }

    pub fn start(names: &[String], tuning: Tuning) -> Result<(Self, Deck)> {
        let (mut live, reply) = Self::connect()?;
        let models: Vec<Model> = serde_json::from_value(reply["models"].clone())
            .context("Claude Code returned an unreadable model catalog")?;
        let deck = Deck::new(select_tiers(&models, names)?, tuning)?;
        let target = deck.target();
        live.begin_config(target.clone())?;
        let deadline = Instant::now() + RPC_TIMEOUT;
        while live.config.is_some() {
            let message = live.pipe.next_until(deadline, "initial settings")?;
            live.handle(message, None)?;
        }
        ensure!(
            live.configured == target,
            "Claude Code applied {} / {}, expected {} / {}",
            live.configured.model,
            live.configured.effort,
            target.model,
            target.effort
        );
        live.ui.rejected = false;
        live.ui.notice.clear();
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
        let deadline = Instant::now() + RPC_TIMEOUT;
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
        let verify = target == self.configured;
        if target.model != self.configured.model {
            steps.push_back(json!({"subtype":"set_model","model":target.model}));
        }
        if target != self.configured {
            // A model switch can restore that model's default effort.
            steps.push_back(json!({"subtype":"apply_flag_settings",
                "settings":{"effortLevel":target.effort,"ultracode":false}}));
        }
        steps.push_back(json!({"subtype":"get_settings"}));
        let first = steps.pop_front().expect("settings read");
        let waiting = self.control(first)?;
        self.requested = Some(target.clone());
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
            let target = self.configured.clone();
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
        if config.verify && applied != self.configured {
            self.ui.notice = format!(
                "Host settings drifted to {} / {}. Restoring the deck target.",
                applied.model, applied.effort
            );
        }
        self.configured = applied;
        if !config.verify && !config.failed && self.configured != config.target {
            self.ui.rejected = true;
            self.ui.notice = "Claude Code reported different settings.".into();
            self.refused = Some(config.target);
        }
        Ok(())
    }

    fn send_turn(&mut self, prompt: String) -> Result<()> {
        self.pipe.send(
            json!({"type":"user","message":{"role":"user","content":prompt},
            "parent_tool_use_id":null,"session_id":""}),
        )?;
        self.running = true;
        self.turn_settings = Some(self.configured.clone());
        self.interrupt_id = None;
        self.ui.begin_turn();
        Ok(())
    }

    fn handle(&mut self, message: Value, deck: Option<&Deck>) -> Result<()> {
        match message["type"].as_str() {
            Some("control_request") => self.handle_request(&message, deck),
            Some("control_response") => {
                let response = &message["response"];
                let id = &response["request_id"];
                if self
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
                        let tools = message["tools"].as_array().context("missing tool list")?;
                        if let Some(tool) = DELEGATION_TOOLS
                            .iter()
                            .find(|name| tools.iter().any(|tool| tool == **name))
                        {
                            bail!("Claude Code left the {tool} delegation tool enabled");
                        }
                    }
                    Some(subtype) if subtype.starts_with("model_refusal") => {
                        self.ui.notice = "Claude Code reported a model refusal fallback.".into();
                    }
                    _ => {}
                }
                Ok(())
            }
            Some("assistant") if message["parent_tool_use_id"].is_null() => {
                let reply = &message["message"];
                if let Some(model) = reply["model"]
                    .as_str()
                    .filter(|model| *model != "<synthetic>")
                {
                    self.observed = Some(model.to_owned());
                }
                for block in reply["content"].as_array().into_iter().flatten() {
                    if block["type"] == "text"
                        && let Some(text) = block["text"].as_str()
                    {
                        self.ui.finish_message(text);
                    }
                }
                Ok(())
            }
            Some("result") if self.running => {
                self.running = false;
                self.ui.approvals.clear();
                let subtype = message["subtype"].as_str().unwrap_or("unknown");
                let interrupted = self.interrupt_id.take().is_some();
                self.ui.turn_result = Some(
                    match subtype {
                        "success" if !interrupted => "completed",
                        _ if interrupted => "interrupted",
                        other => other,
                    }
                    .to_owned(),
                );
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
                let usage = &message["usage"];
                self.ui.usage_total = Some(
                    [
                        "input_tokens",
                        "cache_creation_input_tokens",
                        "cache_read_input_tokens",
                        "output_tokens",
                    ]
                    .iter()
                    .filter_map(|field| usage[field].as_u64())
                    .sum(),
                );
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
                if !expected {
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
                let summary = ["command", "file_path", "url", "pattern"]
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
                    });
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
                            .tool_call(tool, &message["params"]["arguments"], status)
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
            configured: self.configured.clone(),
            turn_settings: self.turn_settings.clone(),
            observed_model: self.observed.clone(),
            transition_rejected: self.ui.rejected,
            pending: self.config.is_some() || self.configured != deck.target(),
            blocked_switches: self.blocked_switches,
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
            self.ui.reject(prompt, "Pump to enable a new turn.");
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
        if self.config.is_none()
            && self.configured != target
            && self.refused.is_none()
            && !exhausted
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
                    "Exhausted while configuring. Pump before resubmitting.",
                );
            } else if self.configured == target {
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

pub fn models() -> Result<Vec<Model>> {
    let (_, reply) = Live::connect()?;
    serde_json::from_value(reply["models"].clone())
        .context("Claude Code returned an unreadable model catalog")
}

fn select_tiers(models: &[Model], names: &[String]) -> Result<Vec<Tier>> {
    let defaults: Vec<String>;
    let names = if names.is_empty() {
        defaults = DEFAULT_TIERS
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        &defaults
    } else {
        names
    };
    names
        .iter()
        .map(|name| {
            let model = models
                .iter()
                .find(|model| &model.value == name || model.resolved_model.as_ref() == Some(name))
                .with_context(|| {
                    format!("Claude Code does not offer {name}; run aed models claude")
                })?;
            let efforts = model.supported_effort_levels.clone().unwrap_or_default();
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
        let tiers = select_tiers(&catalog, &[]).unwrap();
        assert_eq!(tiers[0].model, "claude-opus-x");
        assert_eq!(tiers[1].efforts, ["low", "high"]);
        assert_eq!(tiers.len(), 3);
        assert!(select_tiers(&catalog, &["legacy".into()]).is_err());
        assert!(select_tiers(&catalog, &["missing".into()]).is_err());
        assert_eq!(
            select_tiers(&catalog, &["claude-haiku-x".into()]).unwrap()[0].model,
            "claude-haiku-x"
        );
    }
}
