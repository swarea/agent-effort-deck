//! A managed Pi session over `pi --mode rpc`. Experimental.
//!
//! AED owns a Pi process with the operator's existing Pi configuration and
//! loads only AED's extension (`-ne -e`), which registers AED's tools, asks
//! AED to approve other tool calls and reports that it is loaded. Every
//! exchange with the extension rides Pi's extension UI subprotocol on the
//! same stdio pipe. AED sets a model with `set_model` and a thinking level
//! with `set_thinking_level`, one after the other, and treats only what
//! `get_state` then reports as confirmed: Pi clamps an unsupported level
//! without an error. Pi uses the settings from its next model request, also
//! inside a running agent run. Each assistant message records the model and
//! thinking level Pi used for it, and the model the provider reported when
//! it reported one.

use crate::{
    engine::{Capability, Condition, Deck, Tier, Tuning},
    session::{
        Activity, Agent, Approval, Boundary, HostIssue, HostState, INSTRUCTIONS, Pipe,
        REQUEST_DESCRIPTION, RPC_TIMEOUT, STATUS_DESCRIPTION, Session, Usage,
    },
    store::{NativeEnvironment, NativeRouting, Record},
};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, atomic::AtomicUsize},
    time::Instant,
};

pub fn environment(selected: Option<&Path>) -> Result<NativeEnvironment> {
    NativeEnvironment::resolve(selected, "PI_CODING_AGENT_DIR", ".pi/agent")
}

/// The extension's source. AED fills in the tool descriptions at launch.
const EXTENSION: &str = include_str!("pi/aed.ts");
/// The extension protocol this adapter speaks.
const PROTOCOL: u64 = 2;
const AED_TOOLS: [&str; 2] = ["aed_status", "aed_request_resources"];
const NOTE: &str = "Pi applies settings from its next model request and confirms them through get_state. observed_model is the provider/model Pi recorded for each response. Effort as the provider executed it is not observable.";

/// AED's extension, written for one launch to a file only this user can
/// read, in a directory only this user can enter. Removed when dropped.
struct Extension {
    dir: PathBuf,
    path: PathBuf,
}

impl Extension {
    fn write() -> Result<Self> {
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute() && dir.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let dir = base.join(format!("aed-pi-{}", crate::store::new_session_id()?));
        // A fresh name and a non-recursive create: an existing path fails.
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&dir)
            .with_context(|| format!("create {}", dir.display()))?;
        let extension = Self {
            path: dir.join("aed.ts"),
            dir,
        };
        let source = EXTENSION
            .replace(
                "__AED_STATUS_DESCRIPTION__",
                &serde_json::to_string(STATUS_DESCRIPTION)?,
            )
            .replace(
                "__AED_REQUEST_DESCRIPTION__",
                &serde_json::to_string(REQUEST_DESCRIPTION)?,
            )
            .replace(
                "__AED_INSTRUCTIONS__",
                &serde_json::to_string(INSTRUCTIONS)?,
            );
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.mode(0o600);
        }
        use std::io::Write;
        open.open(&extension.path)
            .and_then(|mut file| file.write_all(source.as_bytes()))
            .with_context(|| format!("write {}", extension.path.display()))?;
        Ok(extension)
    }
}

impl Drop for Extension {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_dir(&self.dir);
    }
}

enum Launch {
    New(String),
    Resume(String),
    /// Reads the catalog in a session Pi does not save.
    Catalog,
}

fn command(launch: &Launch, environment: &NativeEnvironment, extension: Option<&Path>) -> Command {
    let mut command = crate::process::command("pi");
    environment.apply(&mut command, "PI_CODING_AGENT_DIR");
    // Without other extensions nothing else in the process can change the
    // model or thinking level.
    command.args(["--mode", "rpc", "-ne"]);
    if let Some(path) = extension {
        command.arg("-e").arg(path);
    }
    match launch {
        Launch::New(id) => command.args(["--session-id", id]),
        Launch::Resume(id) => command.args(["--session", id]),
        Launch::Catalog => command.arg("--no-session"),
    };
    command
}

/// The data of a Pi command response, or its error.
fn response_data(message: &Value) -> Result<Value> {
    if message["success"] != true {
        bail!(
            "{}",
            message["error"]
                .as_str()
                .unwrap_or("Pi rejected the command")
        );
    }
    Ok(message.get("data").cloned().unwrap_or(Value::Null))
}

/// A model Pi offers, with the thinking levels Pi reported for it.
#[derive(Serialize)]
pub struct Model {
    pub provider: String,
    pub id: String,
    pub name: String,
    #[serde(rename = "thinkingLevels")]
    pub thinking_levels: Vec<String>,
}

impl Model {
    /// Pi's own `provider/id` reference.
    pub fn reference(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }
}

/// Reads the models Pi offers and, by selecting each in turn, the thinking
/// levels it reports for each. Only for a process with an unsaved session.
fn catalog(pipe: &mut Pipe) -> Result<Vec<Model>> {
    let mut next_id = 0;
    // Returns Pi's response record; only a lost pipe or a timeout is an error.
    let mut call = |command: Value| -> Result<Value> {
        next_id += 1;
        let id = format!("aed-catalog-{next_id}");
        let what = command["type"].as_str().unwrap_or("command").to_owned();
        let mut command = command;
        command["id"] = json!(id);
        pipe.send(command)?;
        let deadline = Instant::now() + RPC_TIMEOUT;
        loop {
            let message = pipe.next_until(deadline, &what)?;
            if message["type"] == "response" && message["id"] == id.as_str() {
                return Ok(message);
            }
        }
    };
    let listed = response_data(&call(json!({"type":"get_available_models"}))?)
        .context("get_available_models")?;
    let mut models = Vec::new();
    for model in listed["models"]
        .as_array()
        .context("Pi returned an unreadable model catalog")?
    {
        let text = |field: &str| {
            model[field]
                .as_str()
                .map(str::to_owned)
                .context("Pi returned an unreadable model catalog")
        };
        let (provider, id) = (text("provider")?, text("id")?);
        // A model Pi lists but will not select is shown without levels.
        let selected = call(json!({"type":"set_model","provider":provider,"modelId":id}))?;
        let thinking_levels = if selected["success"] == true {
            let levels = response_data(&call(json!({"type":"get_available_thinking_levels"}))?)
                .context("get_available_thinking_levels")?;
            levels["levels"]
                .as_array()
                .context("Pi did not report thinking levels")?
                .iter()
                .map(|level| level.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .context("Pi did not report thinking levels")?
        } else {
            Vec::new()
        };
        models.push(Model {
            name: model["name"].as_str().unwrap_or(&id).to_owned(),
            provider,
            id,
            thinking_levels,
        });
    }
    Ok(models)
}

pub fn models(environment: &NativeEnvironment) -> Result<Vec<Model>> {
    let mut pipe = Pipe::spawn("Pi", command(&Launch::Catalog, environment, None), None)?;
    catalog(&mut pipe)
}

/// Finds a model by Pi's `provider/id` reference, or by an ID that only one
/// provider offers.
fn find<'a>(models: &'a [Model], name: &str) -> Result<&'a Model> {
    if let Some(model) = models.iter().find(|model| model.reference() == name) {
        return Ok(model);
    }
    let mut matches = models.iter().filter(|model| model.id == name);
    let model = matches
        .next()
        .with_context(|| format!("Pi does not offer {name}; run aed models pi"))?;
    ensure!(
        matches.next().is_none(),
        "more than one Pi provider offers {name}; name it as provider/{name}"
    );
    Ok(model)
}

fn select_tiers(models: &[Model], names: &[String]) -> Result<Vec<Tier>> {
    names
        .iter()
        .map(|name| {
            let model = find(models, crate::session::tier_model(name))?;
            ensure!(
                !model.thinking_levels.is_empty(),
                "{name} reports no thinking levels for AED to govern"
            );
            Ok(Tier {
                model: model.reference(),
                efforts: crate::session::tier_efforts(name, &model.thinking_levels)?,
            })
        })
        .collect()
}

/// The configuration `get_state` reports.
fn reported(state: &Value) -> Result<Capability> {
    let model = &state["model"];
    Ok(Capability {
        model: format!(
            "{}/{}",
            model["provider"]
                .as_str()
                .context("Pi did not report a model")?,
            model["id"].as_str().context("Pi did not report a model")?
        ),
        effort: state["thinkingLevel"]
            .as_str()
            .context("Pi did not report a thinking level")?
            .to_owned(),
    })
}

/// Model changes and the confirming read, one command at a time: Pi handles
/// commands concurrently, and a model switch resets the thinking level.
struct Config {
    target: Capability,
    steps: VecDeque<Value>,
    waiting: String,
    failed: bool,
    /// Only re-reads the state, without asking for a change.
    verify: bool,
    deadline: Instant,
}

pub struct Live {
    // Dropped first: Pi exits before its extension file is removed.
    pipe: Pipe,
    _extension: Extension,
    next_id: u64,
    session_id: String,
    /// `provider/id` and Pi's own provider and ID for each tier model.
    models: Vec<(String, String, String)>,
    /// The prompt command waiting for Pi's response.
    starting: Option<(String, String)>,
    running: bool,
    /// Model requests the extension is holding until a settings change is
    /// confirmed, by their dialog IDs.
    held_turns: Vec<Value>,
    queued: Option<String>,
    config: Option<Config>,
    requested: Option<Capability>,
    confirmed: Capability,
    turn_settings: Option<Capability>,
    /// The `provider/model` and thinking level Pi recorded for the latest response.
    observed: Option<Capability>,
    /// The model the provider reported serving, as Pi recorded it.
    served: Option<String>,
    observation_count: u64,
    calls_since_confirm: u32,
    observed_mismatch: bool,
    /// A target Pi did not apply. AED retries once the deck moves on.
    refused: Option<Capability>,
    abort_id: Option<String>,
    stats_id: Option<String>,
    /// The extension reported that it is loaded.
    extension_ready: bool,
    version: Option<String>,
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
        let extension = Extension::write()?;
        let session_id = match resume {
            Some(record) => record.native_id.clone(),
            None => crate::store::new_session_id()?,
        };
        let launch = match resume {
            Some(_) => Launch::Resume(session_id.clone()),
            None => Launch::New(session_id.clone()),
        };
        // The catalog process starts alongside the session; selecting each
        // model there leaves the session's own history untouched.
        let mut catalog_pipe = Pipe::spawn(
            "Pi",
            command(&Launch::Catalog, environment, None),
            Some(shutdown.clone()),
        )?;
        let pipe = Pipe::spawn(
            "Pi",
            command(&launch, environment, Some(&extension.path)),
            Some(shutdown),
        )?;
        let models = catalog(&mut catalog_pipe)?;
        drop(catalog_pipe);
        ensure!(
            !models.is_empty(),
            "Pi offers no models in the selected native environment; sign in or configure a provider in Pi"
        );
        let mut live = Self {
            pipe,
            _extension: extension,
            next_id: 0,
            session_id,
            models: Vec::new(),
            starting: None,
            running: false,
            held_turns: Vec::new(),
            queued: None,
            config: None,
            requested: None,
            confirmed: Capability {
                model: String::new(),
                effort: String::new(),
            },
            turn_settings: None,
            observed: None,
            served: None,
            observation_count: 0,
            calls_since_confirm: 0,
            observed_mismatch: false,
            refused: None,
            abort_id: None,
            stats_id: None,
            extension_ready: false,
            version: None,
            resumable: resume.is_some(),
            host_issue: None,
            routing: NativeRouting::default(),
            ui: Session::default(),
        };
        let state = live.call(json!({"type":"get_state"}))?;
        // Pi reports session_start to extensions before it reads commands.
        ensure!(
            live.extension_ready,
            "Pi did not load AED's extension; AED cannot govern this session"
        );
        ensure!(
            state["sessionId"] == live.session_id.as_str(),
            "Pi opened a different session than requested"
        );
        live.confirmed = reported(&state)?;
        let deck = match resume {
            Some(record) => {
                let recorded: Vec<_> = record.tiers.iter().map(|tier| tier.model.clone()).collect();
                let offered =
                    select_tiers(&models, &recorded).is_ok_and(|tiers| tiers == record.tiers);
                crate::session::resumed_deck(record, "Pi", offered, names, |names| {
                    select_tiers(&models, names)
                })?
            }
            None if names.is_empty() => {
                let current = live.confirmed.model.clone();
                let tiers = select_tiers(&models, &[current.clone()]).with_context(|| {
                    format!("Pi's current model {current} is not in its catalog; choose --tiers from aed models pi")
                })?;
                Deck::new(tiers, tuning)?
            }
            None => Deck::new(select_tiers(&models, names)?, tuning)?,
        };
        live.models = deck
            .tiers()
            .iter()
            .filter_map(|tier| {
                let model = find(&models, &tier.model).ok()?;
                Some((tier.model.clone(), model.provider.clone(), model.id.clone()))
            })
            .collect();
        let target = deck.target();
        if live.confirmed != target {
            live.begin_config(target.clone())?;
            let deadline = Instant::now() + RPC_TIMEOUT;
            while live.config.is_some() {
                let message = live.pipe.next_until(deadline, "initial settings")?;
                live.handle(message, None)?;
            }
        }
        ensure!(
            live.confirmed == target,
            "Pi applied {} / {}, expected {} / {}",
            live.confirmed.model,
            live.confirmed.effort,
            target.model,
            target.effort
        );
        live.ui.rejected = false;
        live.ui.notice.clear();
        Ok((live, deck))
    }

    fn send(&mut self, mut command: Value) -> Result<String> {
        self.next_id += 1;
        let id = format!("aed-{}", self.next_id);
        command["id"] = json!(id);
        self.pipe.send(command)?;
        Ok(id)
    }

    /// Sends a command and waits for its response, handling what arrives first.
    fn call(&mut self, command: Value) -> Result<Value> {
        let what = command["type"].as_str().unwrap_or("command").to_owned();
        let id = self.send(command)?;
        let deadline = Instant::now() + RPC_TIMEOUT;
        loop {
            let message = self.pipe.next_until(deadline, &what)?;
            if message["type"] == "response" && message["id"] == id.as_str() {
                return response_data(&message).with_context(|| what.clone());
            }
            self.handle(message, None)?;
        }
    }

    fn begin_config(&mut self, target: Capability) -> Result<()> {
        let verify = target == self.confirmed;
        let mut steps = VecDeque::new();
        if !verify {
            if target.model != self.confirmed.model {
                let (_, provider, id) = self
                    .models
                    .iter()
                    .find(|(reference, ..)| *reference == target.model)
                    .context("the target model is not in the deck's catalog")?;
                steps.push_back(json!({"type":"set_model","provider":provider,"modelId":id}));
            }
            // A model switch resets the level, so it is always set after one.
            steps.push_back(json!({"type":"set_thinking_level","level":target.effort}));
        }
        steps.push_back(json!({"type":"get_state"}));
        let first = steps.pop_front().expect("state read");
        let waiting = self.send(first)?;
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

    /// Re-reads Pi's settings so a change from another path is visible.
    fn verify(&mut self) -> Result<()> {
        if self.config.is_none() {
            let target = self.confirmed.clone();
            self.begin_config(target)?;
        }
        Ok(())
    }

    fn config_reply(&mut self, message: &Value) -> Result<()> {
        let Some(config) = self.config.as_mut() else {
            return Ok(());
        };
        let result = response_data(message);
        if let Err(error) = &result {
            if !config.failed {
                config.failed = true;
                self.ui.rejected = true;
                self.ui.notice = format!("Settings rejected. {error}");
                self.refused = Some(config.target.clone());
            }
            config.steps.retain(|step| step["type"] == "get_state");
        }
        if let Some(step) = config.steps.pop_front() {
            let id = self.send(step)?;
            self.config.as_mut().expect("config").waiting = id;
            return Ok(());
        }
        let config = self.config.take().expect("config");
        let applied = reported(&result.context("Pi did not report its state")?)?;
        if config.verify && applied != self.confirmed {
            self.ui.notice = format!(
                "Pi settings drifted to {} / {}. Restoring the deck target.",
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
            // Pi clamps a level it does not support without an error.
            self.ui.rejected = true;
            self.ui.notice = format!(
                "Pi applied {} / {}, not {} / {}.",
                self.confirmed.model,
                self.confirmed.effort,
                config.target.model,
                config.target.effort
            );
            self.refused = Some(config.target);
        }
        self.release_turns()
    }

    /// Lets held model requests go once no settings change is in flight.
    fn release_turns(&mut self) -> Result<()> {
        if self.config.is_some() {
            return Ok(());
        }
        for id in std::mem::take(&mut self.held_turns) {
            self.pipe
                .send(json!({"type":"extension_ui_response","id":id,"value":"go"}))?;
        }
        Ok(())
    }

    fn send_prompt(&mut self, prompt: String) -> Result<()> {
        let id = self.send(json!({"type":"prompt","message":&prompt}))?;
        self.starting = Some((id, prompt));
        self.abort_id = None;
        Ok(())
    }

    fn handle(&mut self, message: Value, deck: Option<&Deck>) -> Result<()> {
        match message["type"].as_str() {
            Some("response") => self.handle_response(&message),
            Some("extension_ui_request") => self.handle_extension(&message, deck),
            Some("message_update") => {
                let update = &message["assistantMessageEvent"];
                if self.running
                    && update["type"] == "text_delta"
                    && let Some(delta) = update["delta"].as_str()
                {
                    self.ui.append_output(delta);
                }
                Ok(())
            }
            Some("tool_execution_start") if self.running => {
                let detail = crate::session::summarize(
                    &message["args"],
                    &["command", "path", "pattern", "query", "capability"],
                );
                self.ui
                    .note_tool(message["toolName"].as_str().unwrap_or("tool"), &detail);
                Ok(())
            }
            Some("message_end") if message["message"]["role"] == "assistant" => {
                self.observe(&message["message"]);
                Ok(())
            }
            Some("auto_retry_start") => {
                self.report("auto_retry_start", true, message["errorMessage"].as_str());
                Ok(())
            }
            Some("auto_retry_end") if message["success"] == false => {
                self.report("auto_retry_end", false, message["finalError"].as_str());
                Ok(())
            }
            Some("thinking_level_changed") if self.config.is_none() && deck.is_some() => {
                // A change AED did not ask for: read what Pi now uses.
                self.verify()
            }
            Some("agent_settled") if self.running => {
                self.running = false;
                self.ui.approvals.clear();
                let interrupted = message["aborted"] == true || self.abort_id.is_some();
                let failed = self
                    .host_issue
                    .as_ref()
                    .is_some_and(|issue| !issue.retrying);
                self.ui.end_turn(if interrupted {
                    "interrupted"
                } else if failed {
                    "error"
                } else {
                    "completed"
                });
                // A settings rejection or a provider error stays on screen.
                if !self.ui.rejected && (interrupted || !failed) {
                    self.ui.notice = if interrupted {
                        "Run interrupted."
                    } else {
                        "Run complete."
                    }
                    .into();
                }
                self.stats_id = Some(self.send(json!({"type":"get_session_stats"}))?);
                self.verify()
            }
            Some("extension_error") => {
                let error = message["error"].as_str().unwrap_or("unknown error");
                self.ui.notice = format!("AED's Pi extension failed: {}", clip(error));
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn handle_response(&mut self, message: &Value) -> Result<()> {
        let id = &message["id"];
        if self
            .config
            .as_ref()
            .is_some_and(|config| *id == config.waiting.as_str())
        {
            return self.config_reply(message);
        }
        if self.starting.as_ref().is_some_and(|(wait, _)| id == wait) {
            let (_, prompt) = self.starting.take().expect("starting");
            match response_data(message) {
                Ok(data) => {
                    let disposition = data["disposition"].as_str().unwrap_or_default();
                    self.resumable = true;
                    if disposition == "started" {
                        self.running = true;
                        self.turn_settings = Some(self.confirmed.clone());
                        self.ui.begin_turn(&prompt);
                    } else {
                        self.ui.begin_turn(&prompt);
                        self.ui.turn_result = Some(disposition.to_owned());
                        self.ui.notice = format!("Pi {disposition} the prompt without a run.");
                    }
                }
                Err(error) => self.ui.reject(prompt, format!("Prompt rejected. {error}")),
            }
            return Ok(());
        }
        if self.abort_id.as_ref().is_some_and(|wait| id == wait) {
            self.abort_id = None;
            if let Err(error) = response_data(message) {
                self.ui.notice = format!("Interrupt rejected. {error}");
            }
            return Ok(());
        }
        if self.stats_id.as_ref().is_some_and(|wait| id == wait) {
            self.stats_id = None;
            if let Ok(data) = response_data(message) {
                self.ui.usage_total = Usage::native("get_session_stats.tokens", &data["tokens"]);
            }
        }
        Ok(())
    }

    fn handle_extension(&mut self, message: &Value, deck: Option<&Deck>) -> Result<()> {
        let method = message["method"].as_str().unwrap_or_default();
        let title = message["title"].as_str().unwrap_or_default();
        let id = message["id"].clone();
        match method {
            "setStatus" if message["statusKey"] == "aed" => {
                let status: Value = message["statusText"]
                    .as_str()
                    .and_then(|text| serde_json::from_str(text).ok())
                    .unwrap_or_default();
                if status["event"] == "ready" {
                    ensure!(
                        status["protocol"] == PROTOCOL,
                        "AED's Pi extension speaks a different protocol"
                    );
                    ensure!(
                        status["sessionId"] == self.session_id.as_str(),
                        "Pi opened a different session than requested"
                    );
                    let tools = status["tools"].as_array();
                    ensure!(
                        AED_TOOLS.iter().all(|name| {
                            tools.is_some_and(|tools| tools.iter().any(|tool| tool == name))
                        }),
                        "Pi did not activate AED's tools"
                    );
                    self.version = status["version"].as_str().map(str::to_owned);
                    self.extension_ready = true;
                }
                Ok(())
            }
            // Pi takes model and level in separate commands, and reads them
            // when a model request starts; the extension holds each request
            // here so none runs on half a change.
            "input" if title == "aed:turn" => {
                self.held_turns.push(id);
                self.release_turns()
            }
            "input"
                if title
                    .strip_prefix("aed:")
                    .is_some_and(|tool| AED_TOOLS.contains(&tool)) =>
            {
                let tool = &title[4..];
                let payload: Value = message["placeholder"]
                    .as_str()
                    .and_then(|text| serde_json::from_str(text).ok())
                    .unwrap_or_default();
                let (ok, text) = match deck {
                    Some(deck) if payload["protocol"] == PROTOCOL => {
                        let status = crate::session::status(deck, &self.state(deck), NOTE);
                        let arguments = payload.get("arguments").cloned().unwrap_or(json!({}));
                        self.ui.tool_call(tool, &arguments, deck, status)
                    }
                    Some(_) => (
                        false,
                        "AED's Pi extension speaks a different protocol.".into(),
                    ),
                    None => (false, "AED is starting.".into()),
                };
                let value = json!({"ok":ok,"text":text}).to_string();
                self.pipe
                    .send(json!({"type":"extension_ui_response","id":id,"value":value}))
            }
            "confirm" if title == "aed:approve" => {
                let request: Value = message["message"]
                    .as_str()
                    .and_then(|text| serde_json::from_str(text).ok())
                    .unwrap_or_default();
                if !self.running || request["protocol"] != PROTOCOL {
                    return self
                        .pipe
                        .send(json!({"type":"extension_ui_response","id":id,"confirmed":false}));
                }
                let tool = request["toolName"].as_str().unwrap_or("unknown");
                let summary = crate::session::summarize(&request["input"], &["command", "path"]);
                self.ui.approvals.push_back(Approval {
                    id,
                    description: format!("Tool {tool}\n{summary}"),
                    can_accept: true,
                    input: Value::Null,
                });
                Ok(())
            }
            // Other dialogs come from no extension AED loaded; they are cancelled.
            "select" | "confirm" | "input" | "editor" => self
                .pipe
                .send(json!({"type":"extension_ui_response","id":id,"cancelled":true})),
            _ => Ok(()),
        }
    }

    /// Takes what Pi recorded for one assistant response.
    fn observe(&mut self, reply: &Value) {
        if let (Some(provider), Some(model)) = (reply["provider"].as_str(), reply["model"].as_str())
        {
            let observed = Capability {
                model: format!("{provider}/{model}"),
                effort: reply["thinkingLevel"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            };
            self.calls_since_confirm += 1;
            self.observation_count += 1;
            // The first response after a confirmation may have started before it.
            let settled = self.config.is_none() && self.calls_since_confirm >= 2;
            // Pi records the level each response used, so a response on the
            // confirmed model at another level is a mismatch too.
            let mismatch = observed.model != self.confirmed.model
                || (!observed.effort.is_empty() && observed.effort != self.confirmed.effort);
            if mismatch && settled && !self.observed_mismatch {
                self.ui.notice = format!(
                    "Pi used {} / {} while confirmed for {} / {}.",
                    observed.model, observed.effort, self.confirmed.model, self.confirmed.effort
                );
            }
            self.observed_mismatch = mismatch && (settled || self.observed_mismatch);
            self.observed = Some(observed);
            self.served = reply["responseModel"].as_str().map(str::to_owned);
        }
        if let Some(usage) = Usage::native("message.usage", &reply["usage"]) {
            self.ui.usage_latest = Some(usage);
        }
        match reply["stopReason"].as_str() {
            Some("error") => self.report("error", false, reply["errorMessage"].as_str()),
            Some("aborted") => {}
            _ => self.host_issue = None,
        }
        let text: Vec<&str> = reply["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect();
        if self.running && !text.is_empty() {
            self.ui.finish_message(&text.join("\n\n"));
        }
    }

    /// Pi reports provider failures as text without a code, so AED keeps
    /// them unclassified and they do not pause the deck.
    fn report(&mut self, native: &str, retrying: bool, detail: Option<&str>) {
        let issue = HostIssue {
            kind: "other",
            native: native.to_owned(),
            retrying,
        };
        self.ui.notice = match detail {
            Some(detail) => format!("{} {}", issue.notice("Pi"), clip(detail)),
            None => issue.notice("Pi"),
        };
        self.host_issue = Some(issue);
    }
}

/// Host text shown to the operator, on one line and bounded.
fn clip(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(300)
        .collect()
}

impl Agent for Live {
    fn name(&self) -> &'static str {
        "PI"
    }

    fn ui(&self) -> &Session {
        &self.ui
    }

    fn ui_mut(&mut self) -> &mut Session {
        &mut self.ui
    }

    fn ready(&self) -> bool {
        !self.running && self.starting.is_none() && self.queued.is_none()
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
            self.confirmed
                .model
                .split_once('/')
                .map_or("unreported", |(provider, _)| provider)
        )];
        if let Some(version) = &self.version {
            lines.push(format!("Pi  {version}"));
        }
        if let Some(observed) = &self.observed {
            lines.push(format!(
                "Last response  {} / {}",
                observed.model, observed.effort
            ));
        }
        if let Some(served) = &self.served {
            lines.push(format!("Provider-reported model  {served}"));
        }
        if let Some(issue) = &self.host_issue {
            lines.push(issue.notice("Pi"));
        }
        lines.push("Pi reports no account or rate-limit details over RPC.".into());
        lines
    }

    fn refresh_provider_details(&mut self) -> Result<()> {
        Ok(())
    }

    fn activity(&self) -> Activity {
        if self.host_issue.as_ref().is_some_and(HostIssue::blocks_work) {
            Activity::Blocked
        } else if (self.running || self.starting.is_some()) && self.ui.approvals.is_empty() {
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
        } else if self.starting.is_some() {
            "starting"
        } else if self.queued.is_some() {
            "configuring"
        } else {
            "idle"
        };
        HostState {
            host: "pi",
            phase,
            applies_at: Boundary::NextModelCall,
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
            unguarded_switches: 0,
            host_issue: self.host_issue.clone(),
            activity: self.activity(),
            observed_mismatch: self.observed_mismatch,
            last_switch: None,
            native_id: self.resumable.then(|| self.session_id.clone()),
            host_version: self.version.clone(),
        }
    }

    fn submit(&mut self, deck: &Deck, prompt: String) -> Result<()> {
        ensure!(self.ready(), "Pi already has an active request");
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
            bail!("Pi did not confirm its settings in time; closing the managed session");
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
        if self.config.is_none() && self.confirmed != target && self.refused.is_none() && !exhausted
        {
            self.begin_config(target.clone())?;
        }
        if self.config.is_none()
            && !self.running
            && self.starting.is_none()
            && let Some(prompt) = self.queued.take()
        {
            if exhausted {
                self.ui.reject(
                    prompt,
                    "Exhausted while configuring. Recharge before resubmitting.",
                );
            } else if self.confirmed == target {
                self.send_prompt(prompt)?;
            } else {
                self.ui.reject(prompt, self.ui.notice.clone());
            }
        }
        Ok(())
    }

    fn decide(&mut self, approve: bool) -> Result<()> {
        if let Some(approval) = self.ui.approvals.pop_front() {
            self.pipe.send(json!({"type":"extension_ui_response",
                "id":approval.id,"confirmed":approve}))?;
            self.ui.note_decision(&approval, approve);
        }
        Ok(())
    }

    fn interrupt(&mut self) -> Result<()> {
        if self.running && self.abort_id.is_none() {
            self.abort_id = Some(self.send(json!({"type":"abort"}))?);
            self.ui.notice = "Interrupt requested.".into();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(provider: &str, id: &str, levels: &[&str]) -> Model {
        Model {
            provider: provider.into(),
            id: id.into(),
            name: id.into(),
            thinking_levels: levels.iter().map(|level| (*level).into()).collect(),
        }
    }

    #[test]
    fn tiers_use_pi_references_and_reported_levels() {
        let catalog = [
            model("one", "big", &["off", "low", "high"]),
            model("one", "small", &["off"]),
            model("two", "small", &["off"]),
            model("two", "none", &[]),
        ];
        let tiers = select_tiers(&catalog, &["big".into(), "two/small".into()]).unwrap();
        assert_eq!(tiers[0].model, "one/big");
        assert_eq!(tiers[0].efforts, ["off", "low", "high"]);
        assert_eq!(tiers[1].model, "two/small");
        let ambiguous = select_tiers(&catalog, &["small".into()]).unwrap_err();
        assert!(
            ambiguous.to_string().contains("provider/small"),
            "{ambiguous}"
        );
        assert!(select_tiers(&catalog, &["two/none".into()]).is_err());
        assert!(select_tiers(&catalog, &["missing".into()]).is_err());
    }

    #[test]
    fn the_extension_is_private_and_filled_in() {
        let extension = Extension::write().unwrap();
        let source = std::fs::read_to_string(&extension.path).unwrap();
        assert!(!source.contains("__AED_"));
        assert!(source.contains(&serde_json::to_string(STATUS_DESCRIPTION).unwrap()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&extension.path), 0o600);
            assert_eq!(mode(&extension.dir), 0o700);
        }
        let (path, dir) = (extension.path.clone(), extension.dir.clone());
        drop(extension);
        assert!(!path.exists() && !dir.exists());
    }

    #[test]
    fn reported_state_names_pi_references() {
        let state = json!({"model":{"provider":"p","id":"m"},"thinkingLevel":"low"});
        assert_eq!(
            reported(&state).unwrap(),
            Capability {
                model: "p/m".into(),
                effort: "low".into()
            }
        );
        assert!(reported(&json!({"thinkingLevel":"low"})).is_err());
    }
}
