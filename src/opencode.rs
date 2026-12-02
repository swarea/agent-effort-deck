//! A managed OpenCode session over `opencode serve --stdio`. Experimental.
//!
//! AED starts OpenCode's own server privately on loopback, with a password
//! it generates. The server's stdio is AED's lease: it reports readiness
//! with its address, and closing its input shuts it down. Everything else
//! goes over the server's HTTP API (`http.rs`). Other processes of the same
//! user can read the password from the server's environment, so AED does
//! not assume it is the only client: it counts and undoes model selections
//! it did not make.
//!
//! OpenCode records a turn in flight and, at its next start, resumes one
//! that a shutdown cut off, outside any deck. Before AED ends the lease it
//! interrupts the session as a user would, which releases that record.
//!
//! The launch keeps the operator's native OpenCode configuration,
//! providers and sign-in, and adds one inline configuration document
//! (`OPENCODE_CONFIG_CONTENT`) that denies every external plugin and turns
//! automations off. OpenCode ranks inline policies below the user's own, so
//! AED does not rely on the deny: it reads the plugins the server reports
//! and refuses to govern while any plugin other than OpenCode's built-in
//! ones is loaded, at startup and whenever OpenCode reports a plugin or
//! configuration change. The session's own permission rules, which OpenCode
//! evaluates after the agent's, deny subagents, the agent's questions and
//! moving the session, and allow AED's two tools; AED reads them back from
//! the session. A turn OpenCode starts by itself, such as when background
//! work finishes, is shown and governed like the operator's own.
//!
//! AED sets a session's model and variant in one request and treats only a
//! read of the session as confirmation. OpenCode uses them from its next
//! model request, also inside a running turn. Each step reports the model
//! and variant OpenCode selected for it: that is OpenCode's selection, not
//! proof of what the provider executed.

mod http;

use crate::{
    engine::{Capability, Condition, Deck, Tier, Tuning},
    session::{
        Activity, Agent, Approval, Boundary, HostIssue, HostState, INSTRUCTIONS, Pipe,
        REQUEST_DESCRIPTION, RPC_TIMEOUT, STATUS_DESCRIPTION, Session, Usage,
    },
    store::{NativeEnvironment, NativeRouting, Record},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use http::{Endpoint, Events, Response, Socket};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::AtomicUsize,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

/// OpenCode's global configuration directory, which `--host-home` replaces.
const CONFIG_DIR: &str = "OPENCODE_CONFIG_DIR";
const NOTE: &str = "OpenCode applies a session's model and variant from its next model request, also inside a running turn, and AED confirms them by reading the session. observed_model and observed_effort are the model and variant OpenCode selected for each step. Effort as the provider executed it is not observable.";
/// The client MCP server AED hosts; OpenCode names its tools `aed_<tool>`.
const MCP_SERVER: &str = "aed";
const TOOLS: [(&str, &str); 2] = [
    ("status", "aed_status"),
    ("request_resources", "aed_request_resources"),
];
/// The title AED gives a new session, so OpenCode makes no title request on
/// another model.
const TITLE: &str = "Agent Effort Deck";
/// How long OpenCode may take to start and to list its providers' models.
const STARTUP: Duration = Duration::from_secs(30);

pub fn environment(selected: Option<&Path>) -> Result<NativeEnvironment> {
    // OpenCode follows the XDG base directories for its configuration.
    let default = crate::platform::env_path("XDG_CONFIG_HOME")
        .filter(|path| path.is_absolute())
        .map(|path| path.join("opencode"));
    NativeEnvironment::resolve_with(selected, CONFIG_DIR, default, ".config/opencode")
}

/// The session's own permission rules. OpenCode evaluates them after the
/// agent's, and the last matching rule decides, so they hold whatever the
/// agent's configuration says.
fn permissions() -> Value {
    json!([
        // A subagent runs in another session on a model it may choose.
        {"action":"subagent","resource":"*","effect":"deny"},
        // A question waits for an answer AED has no place to ask.
        {"action":"question","resource":"*","effect":"deny"},
        // A moved session reads the configuration of another directory,
        // whose project policies outrank AED's inline plugin deny.
        {"action":"opencode_session_move","resource":"*","effect":"deny"},
        {"action":"aed_status","resource":"*","effect":"allow"},
        {"action":"aed_request_resources","resource":"*","effect":"allow"},
    ])
}

/// AED's inline configuration, added to any the operator set: inline
/// statements later in one document win over earlier ones.
fn launch_config(inherited: Option<&str>) -> Result<String> {
    let mut config = match inherited {
        Some(text) => serde_json::from_str::<Value>(text)
            .ok()
            .filter(Value::is_object)
            .context("OPENCODE_CONFIG_CONTENT must be a JSON object for AED to add its policy")?,
        None => json!({}),
    };
    let policies = config
        .as_object_mut()
        .expect("object")
        .entry("policies")
        .or_insert_with(|| json!([]));
    policies
        .as_array_mut()
        .context("OPENCODE_CONFIG_CONTENT has unreadable policies")?
        .push(json!({"action":"plugin.use","resource":"*","effect":"deny"}));
    // Automations prompt sessions later, on models of their own.
    config["automations"] = json!(false);
    Ok(config.to_string())
}

/// The value of an OpenCode response: its `data` when it has one.
fn data(body: Value) -> Value {
    match body {
        Value::Object(mut object) if object.contains_key("data") => {
            object.remove("data").unwrap_or_default()
        }
        other => other,
    }
}

/// OpenCode's server, owned by AED for one session or catalog read.
struct Server {
    endpoint: Endpoint,
    /// The location query for location-scoped routes.
    location: String,
    directory: PathBuf,
    // Dropped last: closing the server's input ends its lease.
    pipe: Pipe,
}

impl Server {
    fn start(environment: &NativeEnvironment, shutdown: Option<Arc<AtomicUsize>>) -> Result<Self> {
        let password = format!(
            "{}{}",
            crate::store::new_session_id()?,
            crate::store::new_session_id()?
        )
        .replace('-', "");
        let mut command = crate::process::command("opencode");
        environment.apply(&mut command, CONFIG_DIR);
        command.args(["serve", "--stdio", "--hostname", "127.0.0.1", "--port", "0"]);
        let inherited = std::env::var("OPENCODE_CONFIG_CONTENT").ok();
        command
            .env(
                "OPENCODE_CONFIG_CONTENT",
                launch_config(inherited.as_deref())?,
            )
            // OpenCode removes it from the environment its tools inherit.
            .env("OPENCODE_PASSWORD", &password)
            .env_remove("OPENCODE_SERVER_PASSWORD");
        let mut pipe = Pipe::spawn("OpenCode", command, shutdown)?;
        // An OpenCode without `serve --stdio`, such as 1.x, prints its usage
        // instead of an address.
        let ready = pipe
            .next_until(Instant::now() + STARTUP, "its server address")
            .context(
                "OpenCode did not start a private server; AED needs `opencode serve --stdio`, \
                 as in OpenCode 2.4.1 (check opencode --version)",
            )?;
        let url = ready["url"]
            .as_str()
            .context("OpenCode did not report its server address")?;
        let directory = std::env::current_dir()?;
        Ok(Self {
            endpoint: Endpoint::new(url, &password)?,
            location: format!(
                "location%5Bdirectory%5D={}",
                http::query(&directory.to_string_lossy())
            ),
            directory,
            pipe,
        })
    }

    fn located(&self, path: &str) -> String {
        let separator = if path.contains('?') { '&' } else { '?' };
        format!("{path}{separator}{}", self.location)
    }

    /// A blocking request, for startup.
    fn call(&self, method: &str, target: &str, body: Option<&Value>) -> Result<Value> {
        let what = format!("{method} {}", target.split('?').next().unwrap_or(target));
        self.endpoint
            .request(method, target, body, RPC_TIMEOUT)?
            .ok(&what)
            .map(data)
    }

    /// The plugins OpenCode reports, once it has activated them: a location
    /// lists none before its first activation, and its catalog is
    /// incomplete until then. OpenCode's own CLI waits the same way.
    fn activated_plugins(&self) -> Result<Value> {
        let deadline = Instant::now() + STARTUP;
        loop {
            let plugins = self.call("GET", &self.located("/api/plugin"), None)?;
            if plugins
                .as_array()
                .is_some_and(|plugins| !plugins.is_empty())
            {
                return Ok(plugins);
            }
            ensure!(
                Instant::now() < deadline,
                "OpenCode did not activate its plugins in time"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }
}

fn external_plugins(plugins: &Value) -> Vec<String> {
    plugins
        .as_array()
        .into_iter()
        .flatten()
        .filter(|plugin| plugin["source"]["type"] != "builtin")
        .map(|plugin| {
            let source = &plugin["source"];
            source["path"]
                .as_str()
                .or(source["target"].as_str())
                .or(plugin["id"].as_str())
                .unwrap_or("unnamed")
                .to_owned()
        })
        .collect()
}

/// A model OpenCode offers, with the variants it lists for it.
#[derive(Serialize, Clone)]
pub struct Model {
    pub provider: String,
    pub id: String,
    pub name: String,
    pub variants: Vec<String>,
}

impl Model {
    /// OpenCode's own `provider/id` reference.
    pub fn reference(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }
}

fn parse_catalog(listed: &Value) -> Result<Vec<Model>> {
    listed
        .as_array()
        .context("OpenCode returned an unreadable model catalog")?
        .iter()
        .filter(|model| model["enabled"] != false)
        .map(|model| {
            let text = |field: &str| {
                model[field]
                    .as_str()
                    .map(str::to_owned)
                    .context("OpenCode returned an unreadable model catalog")
            };
            let (provider, id) = (text("providerID")?, text("id")?);
            Ok(Model {
                name: model["name"].as_str().unwrap_or(&id).to_owned(),
                variants: model["variants"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|variant| variant["id"].as_str().map(str::to_owned))
                    .collect(),
                provider,
                id,
            })
        })
        .collect()
}

/// Reads the catalog once the plugins that contribute providers are active.
fn catalog(server: &Server) -> Result<Vec<Model>> {
    let models = parse_catalog(&server.call("GET", &server.located("/api/model"), None)?)?;
    ensure!(
        !models.is_empty(),
        "OpenCode offers no models in the selected native environment; sign in or configure a provider in OpenCode"
    );
    Ok(models)
}

pub fn models(environment: &NativeEnvironment) -> Result<Vec<Model>> {
    let server = Server::start(environment, None)?;
    server.activated_plugins()?;
    catalog(&server)
}

/// Finds a model by OpenCode's `provider/id` reference, or by an ID that
/// only one provider offers.
fn find<'a>(models: &'a [Model], name: &str) -> Result<&'a Model> {
    if let Some(model) = models.iter().find(|model| model.reference() == name) {
        return Ok(model);
    }
    let mut matches = models.iter().filter(|model| model.id == name);
    let model = matches
        .next()
        .with_context(|| format!("OpenCode does not offer {name}; run aed models opencode"))?;
    ensure!(
        matches.next().is_none(),
        "more than one OpenCode provider offers {name}; name it as provider/{name}"
    );
    Ok(model)
}

fn select_tiers(models: &[Model], names: &[String]) -> Result<Vec<Tier>> {
    names
        .iter()
        .map(|name| {
            let model = find(models, crate::session::tier_model(name))?;
            ensure!(
                !model.variants.is_empty(),
                "{name} reports no variants for AED to govern"
            );
            Ok(Tier {
                model: model.reference(),
                efforts: crate::session::tier_efforts(name, &model.variants)?,
            })
        })
        .collect()
}

/// OpenCode's model reference for a capability.
fn model_ref(capability: &Capability) -> Result<Value> {
    let (provider, id) = capability
        .model
        .split_once('/')
        .context("the target model has no provider")?;
    Ok(json!({"providerID":provider,"id":id,"variant":capability.effort}))
}

/// A model reference as AED shows it; a missing variant is OpenCode's
/// `default`.
fn capability(reference: &Value) -> Option<Capability> {
    Some(Capability {
        model: format!(
            "{}/{}",
            reference["providerID"].as_str()?,
            reference["id"].as_str()?
        ),
        effort: reference["variant"]
            .as_str()
            .unwrap_or("default")
            .to_owned(),
    })
}

/// Token counts under OpenCode's names, one level of nesting kept as
/// `cache.read` and `cache.write`.
fn usage(source: &'static str, tokens: &Value) -> Option<Usage> {
    let mut fields = std::collections::BTreeMap::new();
    for (key, value) in tokens.as_object()? {
        if let Some(count) = value.as_u64() {
            fields.insert(key.clone(), count);
        } else if let Some(nested) = value.as_object() {
            for (inner, count) in nested {
                if let Some(count) = count.as_u64() {
                    fields.insert(format!("{key}.{inner}"), count);
                }
            }
        }
    }
    (!fields.is_empty()).then_some(Usage { source, fields })
}

/// AED's grouping of OpenCode's error types.
fn issue_kind(native: &str) -> &'static str {
    match native {
        "provider.rate-limit" => "rate_limit",
        "provider.chatgpt-limit"
        | "provider.chatgpt-workspace-limit"
        | "provider.free-limit"
        | "provider.quota" => "usage_limit",
        "provider.auth" => "auth",
        "provider.transport" | "provider.timeout" | "provider.unreachable" => "connection",
        "provider.internal" => "server_error",
        "provider.no-route" => "model_unavailable",
        _ => "other",
    }
}

/// A request for the worker: its tag, method, target and JSON body.
type Call = (u64, &'static str, String, Option<Value>);

/// Requests sent one at a time on a worker thread, so a slow server never
/// stops the instrument; replies come back in order with their tags.
struct Calls {
    sender: Option<Sender<Call>>,
    results: Receiver<(u64, Result<Response>)>,
    next: u64,
}

impl Calls {
    fn new(endpoint: Endpoint) -> Self {
        let (sender, requests) = mpsc::channel::<Call>();
        let (replies, results) = mpsc::channel();
        // Not joined: a request in flight ends with the server.
        thread::spawn(move || {
            for (tag, method, target, body) in requests {
                let result = endpoint.request(method, &target, body.as_ref(), RPC_TIMEOUT);
                if replies.send((tag, result)).is_err() {
                    break;
                }
            }
        });
        Self {
            sender: Some(sender),
            results,
            next: 0,
        }
    }

    fn send(&mut self, method: &'static str, target: String, body: Option<Value>) -> Result<u64> {
        self.next += 1;
        self.sender
            .as_ref()
            .expect("request worker")
            .send((self.next, method, target, body))
            .map_err(|_| anyhow!("OpenCode request worker stopped"))?;
        Ok(self.next)
    }
}

/// How long a settings change may take: its switch and its read each have
/// their own deadline on a worker that serves nothing else.
const CONFIG_DEADLINE: Duration = Duration::from_secs(2 * RPC_TIMEOUT.as_secs() + 1);
/// How long closing waits for OpenCode to settle an interrupted turn.
const SETTLE: Duration = Duration::from_secs(3);
/// How a turn OpenCode started by itself opens in the conversation.
const SELF_STARTED: &str = "(OpenCode started this turn itself)";

/// A settings change and the session read that confirms it.
struct Config {
    target: Capability,
    waiting: u64,
    /// Waiting for the switch, not yet the read.
    switching: bool,
    failed: bool,
    /// Only re-reads the session, without asking for a change.
    verify: bool,
    deadline: Instant,
}

pub struct Live {
    // Connections close before the server's lease ends.
    events: Events,
    tools: Socket,
    /// Prompts, interrupts, replies and checks.
    calls: Calls,
    /// Settings changes and the reads that confirm them, alone.
    settings: Calls,
    server: Server,
    session_id: String,
    /// The operator's prompt, until OpenCode answers the request.
    starting: Option<(u64, String)>,
    /// OpenCode accepted the prompt and has not yet started its turn.
    awaiting: Option<Instant>,
    /// A turn started after the operator's prompt was sent.
    own_started: bool,
    /// The operator's turn is open in the conversation: from its start or
    /// from OpenCode's answer, whichever comes first.
    turn_shown: bool,
    /// A turn is in flight, as OpenCode's events report it.
    running: bool,
    /// How the operator's turn ended, when it ended before OpenCode
    /// answered the prompt request.
    ended_early: Option<&'static str>,
    queued: Option<String>,
    config: Option<Config>,
    requested: Option<Capability>,
    confirmed: Capability,
    turn_settings: Option<Capability>,
    /// The model and variant OpenCode selected for its latest step.
    observed: Option<Capability>,
    observation_count: u64,
    steps_since_confirm: u32,
    observed_mismatch: bool,
    /// A target OpenCode did not apply. AED retries once the deck moves on.
    refused: Option<Capability>,
    /// Switches AED asked for whose selection events have not arrived.
    own_switches: VecDeque<Capability>,
    /// Model selections OpenCode reported that AED did not ask for.
    unguarded_switches: u64,
    /// A selection AED did not make arrived while a change was in flight,
    /// whose read may predate it: read the session again afterwards.
    reread: bool,
    interrupt: Option<u64>,
    /// Plugin list reads in flight, one per reported change: a read made
    /// while plugins reload may predate the plugin that triggers the next.
    plugin_checks: Vec<u64>,
    /// Tool names by call ID, from the step that started each call.
    tool_names: HashMap<String, String>,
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
        let server = Server::start(environment, Some(shutdown))?;
        // Subscribe first, so nothing the session does goes unseen.
        let events = server.endpoint.events("/api/event")?;
        let plugins = external_plugins(&server.activated_plugins()?);
        let models = catalog(&server)?;
        ensure!(
            plugins.is_empty(),
            "OpenCode loaded plugins AED cannot govern ({}); a policy in your OpenCode configuration allows them",
            plugins.join(", ")
        );
        let version = server
            .call("GET", "/api/info", None)
            .ok()
            .and_then(|info| info["version"].as_str().map(str::to_owned));
        let tools = server
            .endpoint
            .socket(&server.located(&format!("/api/experimental/client-mcp?name={MCP_SERVER}")))?;
        let mut ui = Session::default();
        // OpenCode initializes AED's MCP server and lists its tools; it
        // registers them once the list arrives. Attached servers are not in
        // OpenCode's MCP server list, so the list request is the evidence.
        let deadline = Instant::now() + RPC_TIMEOUT;
        let mut listed = false;
        while !listed {
            let message = tools
                .next_until(deadline)?
                .context("OpenCode did not list AED's tools")?;
            listed = message["method"] == "tools/list";
            answer_tool(&tools, &message, &mut ui, None, "")?;
        }
        let deck = match resume {
            Some(record) => {
                let recorded: Vec<_> = record.tiers.iter().map(|tier| tier.model.clone()).collect();
                let offered =
                    select_tiers(&models, &recorded).is_ok_and(|tiers| tiers == record.tiers);
                crate::session::resumed_deck(record, "OpenCode", offered, names, |names| {
                    select_tiers(&models, names)
                })?
            }
            None if names.is_empty() => {
                let default = server.call("GET", &server.located("/api/model/default"), None)?;
                let current = format!(
                    "{}/{}",
                    default["providerID"]
                        .as_str()
                        .context("OpenCode reported no default model")?,
                    default["id"]
                        .as_str()
                        .context("OpenCode reported no default model")?
                );
                let tiers = select_tiers(&models, std::slice::from_ref(&current)).with_context(|| {
                    format!("OpenCode's default model {current} has no variants to govern; choose --tiers from aed models opencode")
                })?;
                Deck::new(tiers, tuning)?
            }
            None => Deck::new(select_tiers(&models, names)?, tuning)?,
        };
        let target = deck.target();
        let session = match resume {
            None => server.call(
                "POST",
                "/api/session",
                Some(&json!({
                    "title": TITLE,
                    "location": {"directory": server.directory},
                    "model": model_ref(&target)?,
                    "permissions": permissions(),
                })),
            )?,
            Some(record) => {
                let route = format!("/api/session/{}", record.native_id);
                let session = server.call("GET", &route, None)?;
                let directory = session["location"]["directory"].as_str().unwrap_or("");
                ensure!(
                    crate::platform::same_directory(Path::new(directory), &server.directory),
                    "OpenCode keeps session {} in {directory}; resume it from there",
                    record.native_id
                );
                // The rules are stored with the session; AED sets its own
                // again, and the read below confirms them.
                server.call(
                    "PATCH",
                    &route,
                    Some(&json!({"permissions": permissions()})),
                )?;
                session
            }
        };
        let session_id = session["id"]
            .as_str()
            .context("OpenCode did not report the session")?
            .to_owned();
        if let Some(record) = resume {
            ensure!(
                session_id == record.native_id,
                "OpenCode opened a different session than requested"
            );
        }
        let calls = Calls::new(server.endpoint.clone());
        let settings = Calls::new(server.endpoint.clone());
        let mut live = Self {
            events,
            tools,
            calls,
            settings,
            server,
            session_id,
            starting: None,
            awaiting: None,
            own_started: false,
            turn_shown: false,
            running: false,
            ended_early: None,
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
            steps_since_confirm: 0,
            observed_mismatch: false,
            refused: None,
            own_switches: VecDeque::new(),
            unguarded_switches: 0,
            reread: false,
            interrupt: None,
            plugin_checks: Vec::new(),
            tool_names: HashMap::new(),
            version,
            resumable: resume.is_some(),
            host_issue: None,
            routing: NativeRouting::default(),
            ui,
        };
        // Creating a session selects its model without a selection event.
        if resume.is_none() {
            live.requested = Some(target.clone());
        }
        // Only a read of the session confirms; the creation reply is not one.
        let route = live.route("");
        let session = live.server.call("GET", &route, None)?;
        live.confirm_permissions(&session)?;
        live.confirmed = capability(&session["model"]).unwrap_or(Capability {
            model: String::new(),
            effort: String::new(),
        });
        if live.confirmed != target {
            live.begin_config(target.clone())?;
            let deadline = Instant::now() + RPC_TIMEOUT;
            while live.config.is_some() {
                let (tag, result) = live
                    .settings
                    .results
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .map_err(|_| anyhow!("OpenCode did not confirm the initial settings"))?;
                live.settings_result(tag, result)?;
            }
        }
        ensure!(
            live.confirmed == target,
            "OpenCode applied {} / {}, expected {} / {}",
            live.confirmed.model,
            live.confirmed.effort,
            target.model,
            target.effort
        );
        live.ui.rejected = false;
        live.ui.notice.clear();
        Ok((live, deck))
    }

    fn route(&self, rest: &str) -> String {
        format!("/api/session/{}{rest}", self.session_id)
    }

    /// The session keeps AED's rules last, where they decide.
    fn confirm_permissions(&self, session: &Value) -> Result<()> {
        let rules = session["permissions"].as_array();
        let ours = permissions();
        let ours = ours.as_array().expect("rules");
        ensure!(
            rules.is_some_and(|rules| rules.ends_with(ours)),
            "OpenCode did not keep AED's permission rules for the session; AED cannot govern it"
        );
        Ok(())
    }

    fn begin_config(&mut self, target: Capability) -> Result<()> {
        let verify = target == self.confirmed;
        let (waiting, switching) = if verify {
            (self.settings.send("GET", self.route(""), None)?, false)
        } else {
            let body = json!({"model": model_ref(&target)?});
            let tag = self
                .settings
                .send("POST", self.route("/model"), Some(body))?;
            self.requested = Some(target.clone());
            self.own_switches.push_back(target.clone());
            if self.own_switches.len() > 16 {
                self.own_switches.pop_front();
            }
            (tag, true)
        };
        self.config = Some(Config {
            target,
            waiting,
            switching,
            failed: false,
            verify,
            deadline: Instant::now() + CONFIG_DEADLINE,
        });
        Ok(())
    }

    /// Re-reads the session so a change from another path is visible.
    fn verify(&mut self) -> Result<()> {
        if self.config.is_none() {
            let target = self.confirmed.clone();
            self.begin_config(target)?;
        }
        Ok(())
    }

    fn config_reply(&mut self, result: Result<Response>) -> Result<()> {
        let read = self.route("");
        let config = self.config.as_mut().expect("config");
        if config.switching {
            if let Err(error) = result.and_then(|response| response.ok("Model switch")) {
                config.failed = true;
                self.ui.rejected = true;
                self.ui.notice = format!("Settings rejected. {}", clip(&format!("{error:#}")));
                self.refused = Some(config.target.clone());
                self.own_switches.pop_back();
            }
            config.switching = false;
            config.waiting = self.settings.send("GET", read, None)?;
            return Ok(());
        }
        let config = self.config.take().expect("config");
        let session = data(result?.ok("Session read")?);
        self.confirm_permissions(&session)?;
        let applied =
            capability(&session["model"]).context("OpenCode reported no session model")?;
        if config.verify && applied != self.confirmed {
            self.ui.notice = format!(
                "OpenCode settings drifted to {} / {}. Restoring the deck target.",
                applied.model, applied.effort
            );
        }
        // Only a change starts the count of steps that may predate it.
        if !config.verify || applied != self.confirmed {
            self.steps_since_confirm = 0;
        }
        self.confirmed = applied;
        // A selection from elsewhere during the change: this read may be
        // older than it, and a difference is that selection, not a refusal.
        if std::mem::take(&mut self.reread) {
            return self.verify();
        }
        if !config.verify && !config.failed && self.confirmed != config.target {
            self.ui.rejected = true;
            self.ui.notice = format!(
                "OpenCode applied {} / {}, not {} / {}.",
                self.confirmed.model,
                self.confirmed.effort,
                config.target.model,
                config.target.effort
            );
            self.refused = Some(config.target);
        }
        Ok(())
    }

    fn settings_result(&mut self, tag: u64, result: Result<Response>) -> Result<()> {
        if self
            .config
            .as_ref()
            .is_some_and(|config| config.waiting == tag)
        {
            return self.config_reply(result);
        }
        Ok(())
    }

    fn handle_result(&mut self, tag: u64, result: Result<Response>) -> Result<()> {
        if self.starting.as_ref().is_some_and(|(wait, _)| *wait == tag) {
            let (_, prompt) = self.starting.take().expect("starting");
            match result.and_then(|response| response.ok("Prompt")) {
                Ok(_) => {
                    self.resumable = true;
                    if !std::mem::take(&mut self.turn_shown) {
                        self.ui.begin_turn(&prompt);
                        self.turn_settings = Some(self.confirmed.clone());
                    }
                    if let Some(result) = self.ended_early.take() {
                        self.finish_turn(result);
                    } else if !self.own_started {
                        self.awaiting = Some(Instant::now());
                    }
                }
                Err(error) => self.ui.reject(
                    prompt,
                    format!("Prompt rejected. {}", clip(&format!("{error:#}"))),
                ),
            }
            return Ok(());
        }
        if self.interrupt == Some(tag) {
            self.interrupt = None;
            if let Err(error) = result.and_then(|response| response.ok("Interrupt")) {
                self.ui.notice = format!("Interrupt rejected. {}", clip(&format!("{error:#}")));
            }
            return Ok(());
        }
        if let Some(index) = self.plugin_checks.iter().position(|check| *check == tag) {
            self.plugin_checks.remove(index);
            let plugins = external_plugins(&data(result?.ok("Plugin list")?));
            ensure!(
                plugins.is_empty(),
                "OpenCode loaded plugins AED cannot govern ({}); closing the managed session",
                plugins.join(", ")
            );
            return Ok(());
        }
        // Permission replies and form cancellations: a failure is shown.
        if let Err(error) = result.and_then(|response| response.ok("Request")) {
            self.ui.notice = clip(&format!("{error:#}"));
        }
        Ok(())
    }

    fn send_prompt(&mut self, prompt: String) -> Result<()> {
        let tag = self.calls.send(
            "POST",
            self.route("/prompt"),
            Some(json!({"text": &prompt})),
        )?;
        self.starting = Some((tag, prompt));
        self.ended_early = None;
        self.own_started = false;
        self.turn_shown = false;
        Ok(())
    }

    fn handle_event(&mut self, event: Value, deck: Option<&Deck>) -> Result<()> {
        let kind = event["type"].as_str().unwrap_or_default();
        let data = &event["data"];
        // Server-wide changes that could bring in a plugin.
        if matches!(kind, "plugin.updated" | "config.updated") {
            let check = self
                .calls
                .send("GET", self.server.located("/api/plugin"), None)?;
            self.plugin_checks.push(check);
            return Ok(());
        }
        let session = data["sessionID"]
            .as_str()
            .or(data["form"]["sessionID"].as_str());
        if session != Some(self.session_id.as_str()) {
            return Ok(());
        }
        match kind {
            "session.model.selected" => {
                let selected = capability(&data["model"]);
                if let Some(position) = self
                    .own_switches
                    .iter()
                    .position(|own| Some(own) == selected.as_ref())
                {
                    self.own_switches.drain(..=position);
                } else {
                    // A selection AED did not make: count it and read what
                    // the session now uses, so the target is restored. A
                    // read already in flight may predate it.
                    self.unguarded_switches += 1;
                    if let Some(selected) = selected {
                        self.ui.notice = format!(
                            "OpenCode selected {} / {} without AED. Restoring the deck target.",
                            selected.model, selected.effort
                        );
                    }
                    if self.config.is_some() {
                        self.reread = true;
                    } else {
                        self.verify()?;
                    }
                }
            }
            "session.moved" => bail!(
                "OpenCode moved the session to {}; AED governs it only where it started. Closing the managed session",
                data["location"]["directory"]
                    .as_str()
                    .unwrap_or("another directory")
            ),
            "session.permissions" => {
                self.confirm_permissions(&json!({"permissions": data["permissions"]}))?;
            }
            "session.step.started" => self.observe(&data["model"]),
            "session.step.ended" => {
                if let Some(usage) = usage("session.step.ended.tokens", &data["tokens"]) {
                    self.ui.usage_latest = Some(usage);
                }
                if data["finish"] != "error" {
                    self.host_issue = None;
                }
            }
            // An interrupted step is the turn's end, not a provider problem.
            "session.step.failed" if data["error"]["type"] != "aborted" => {
                self.report(&data["error"], false)
            }
            "session.retry.scheduled" => self.report(&data["error"], true),
            "session.usage.updated" => {
                self.ui.usage_total = usage("session.usage.updated.tokens", &data["tokens"]);
            }
            "session.text.delta" if self.running => {
                if let Some(delta) = data["delta"].as_str() {
                    self.ui.append_output(delta);
                }
            }
            "session.text.ended" if self.running => {
                if let Some(text) = data["text"].as_str() {
                    self.ui.finish_message(text);
                }
            }
            "session.tool.input.started" => {
                if let (Some(id), Some(name)) = (data["id"].as_str(), data["name"].as_str()) {
                    self.tool_names.insert(id.to_owned(), name.to_owned());
                }
            }
            "session.tool.called" if self.running => {
                let name = data["id"]
                    .as_str()
                    .and_then(|id| self.tool_names.get(id))
                    .map_or("tool", String::as_str)
                    .to_owned();
                let detail = crate::session::summarize(
                    &data["input"],
                    &[
                        "command",
                        "filePath",
                        "path",
                        "pattern",
                        "query",
                        "url",
                        "capability",
                    ],
                );
                self.ui.note_tool(&name, &detail);
            }
            "permission.asked" => {
                let action = data["action"].as_str().unwrap_or("unknown");
                let resources: Vec<&str> = data["resources"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let summary = if resources.is_empty() || resources == ["*"] {
                    crate::session::summarize(&data["metadata"]["input"], &["command", "path"])
                } else {
                    resources.join(" ")
                };
                self.ui.approvals.push_back(Approval {
                    id: data["id"].clone(),
                    description: format!("Tool {action}\n{summary}"),
                    can_accept: true,
                    input: Value::Null,
                });
            }
            // A request answered elsewhere, such as one OpenCode rejected
            // with another in the same step, no longer waits for AED.
            "permission.replied" => {
                let id = &data["requestID"];
                self.ui.approvals.retain(|approval| approval.id != *id);
            }
            // Forms come from nothing AED governs, such as an MCP server's
            // elicitation; they are cancelled.
            "form.created" => {
                if let Some(form) = data["form"]["id"].as_str() {
                    let route = self.route(&format!("/form/{form}"));
                    self.calls.send("DELETE", route, None)?;
                    self.ui.notice =
                        "AED cancelled a form OpenCode asked the operator to fill in.".into();
                }
            }
            "session.execution.started" => {
                self.running = true;
                if self.starting.is_some() || self.awaiting.is_some() {
                    self.own_started = true;
                    self.awaiting = None;
                    // The turn can stream before OpenCode answers the prompt.
                    if let Some((_, prompt)) = &self.starting {
                        let prompt = prompt.clone();
                        self.ui.begin_turn(&prompt);
                        self.turn_settings = Some(self.confirmed.clone());
                        self.turn_shown = true;
                    }
                } else {
                    // Background work, such as a shell or a Code Mode job
                    // finishing, woke the session: a turn of its own, shown
                    // and governed like the operator's.
                    self.ui.begin_turn(SELF_STARTED);
                    self.turn_settings = Some(self.confirmed.clone());
                    if deck.is_some_and(|deck| deck.snapshot().condition == Condition::Exhausted) {
                        self.ui.notice =
                            "OpenCode started a turn while the deck is exhausted; AED interrupted it."
                                .into();
                        self.send_interrupt()?;
                    } else {
                        self.ui.notice = "OpenCode started a turn by itself.".into();
                    }
                }
            }
            "session.execution.succeeded" => self.end("completed"),
            "session.execution.failed" => {
                self.report(&data["error"], false);
                self.end("error");
            }
            "session.execution.interrupted" => self.end("interrupted"),
            _ => {}
        }
        Ok(())
    }

    /// A turn ended, as OpenCode reports it.
    fn end(&mut self, result: &'static str) {
        let was_running = std::mem::replace(&mut self.running, false);
        if self.starting.is_some() {
            // The operator's turn ended before its prompt reply; an earlier
            // turn's end says nothing about it.
            if self.own_started {
                self.ended_early = Some(result);
            }
            return;
        }
        if self.awaiting.is_some() || !was_running {
            return;
        }
        self.finish_turn(result);
    }

    fn finish_turn(&mut self, result: &'static str) {
        self.ui.approvals.clear();
        self.ui.end_turn(result);
        if !self.ui.rejected && result != "error" {
            self.ui.notice = if result == "interrupted" {
                "Turn interrupted."
            } else {
                "Turn complete."
            }
            .into();
        }
        // Read the settings again after every turn.
        let _ = self.verify();
    }

    /// Takes the model and variant OpenCode selected for one step.
    fn observe(&mut self, model: &Value) {
        let Some(observed) = capability(model) else {
            return;
        };
        self.steps_since_confirm += 1;
        self.observation_count += 1;
        // The first step after a confirmation may have started before it.
        let settled = self.config.is_none() && self.steps_since_confirm >= 2;
        let mismatch = observed != self.confirmed;
        if mismatch && settled && !self.observed_mismatch {
            self.ui.notice = format!(
                "OpenCode selected {} / {} for a step while confirmed for {} / {}.",
                observed.model, observed.effort, self.confirmed.model, self.confirmed.effort
            );
        }
        self.observed_mismatch = mismatch && (settled || self.observed_mismatch);
        self.observed = Some(observed);
    }

    fn send_interrupt(&mut self) -> Result<()> {
        if self.interrupt.is_none() {
            self.interrupt = Some(self.calls.send(
                "POST",
                self.route("/interrupt?resume=false"),
                None,
            )?);
        }
        Ok(())
    }

    fn report(&mut self, error: &Value, retrying: bool) {
        let native = error["type"].as_str().unwrap_or("unknown").to_owned();
        let issue = HostIssue {
            kind: issue_kind(&native),
            native,
            retrying,
        };
        self.ui.notice = match error["message"].as_str() {
            Some(detail) => format!("{} {}", issue.notice("OpenCode"), clip(detail)),
            None => issue.notice("OpenCode"),
        };
        self.host_issue = Some(issue);
    }
}

/// Answers one JSON-RPC message from OpenCode's MCP client.
fn answer_tool(
    tools: &Socket,
    message: &Value,
    ui: &mut Session,
    deck: Option<(&Deck, Value)>,
    session_id: &str,
) -> Result<()> {
    let Some(id) = message.get("id").filter(|id| !id.is_null()).cloned() else {
        return Ok(()); // a notification
    };
    let result = match message["method"].as_str().unwrap_or_default() {
        "initialize" => json!({
            "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "aed", "version": env!("CARGO_PKG_VERSION")},
            "instructions": INSTRUCTIONS,
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": [
            {"name": TOOLS[0].0, "description": STATUS_DESCRIPTION,
             "inputSchema": crate::session::empty_schema()},
            {"name": TOOLS[1].0, "description": REQUEST_DESCRIPTION,
             "inputSchema": crate::session::request_schema()},
        ]}),
        "tools/call" => {
            let params = &message["params"];
            let tool = TOOLS
                .iter()
                .find(|(name, _)| params["name"] == *name)
                .map(|(_, full)| *full);
            let caller = params["_meta"]["ai.opencode/sessionID"].as_str();
            let (ok, text) = match (tool, deck) {
                (None, _) => (false, "AED tool unavailable.".to_owned()),
                (Some(_), _) if caller.is_some_and(|caller| caller != session_id) => {
                    (false, "AED serves only the session it governs.".to_owned())
                }
                (Some(tool), Some((deck, status))) => {
                    let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
                    ui.tool_call(tool, &arguments, deck, status)
                }
                (Some(_), None) => (false, "AED is starting.".to_owned()),
            };
            json!({"content":[{"type":"text","text":text}],"isError":!ok})
        }
        _ => {
            return tools.send(&json!({"jsonrpc":"2.0","id":id,
                "error":{"code":-32601,"message":"Method not found"}}));
        }
    };
    tools.send(&json!({"jsonrpc":"2.0","id":id,"result":result}))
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
        "OPENCODE"
    }

    fn ui(&self) -> &Session {
        &self.ui
    }

    fn ui_mut(&mut self) -> &mut Session {
        &mut self.ui
    }

    fn ready(&self) -> bool {
        !self.running && self.starting.is_none() && self.awaiting.is_none() && self.queued.is_none()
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
            lines.push(format!("OpenCode  {version}"));
        }
        if let Some(observed) = &self.observed {
            lines.push(format!(
                "Last step  {} / {}",
                observed.model, observed.effort
            ));
        }
        if let Some(issue) = &self.host_issue {
            lines.push(issue.notice("OpenCode"));
        }
        lines.push("AED does not read OpenCode's account or rate-limit details.".into());
        lines
    }

    fn refresh_provider_details(&mut self) -> Result<()> {
        Ok(())
    }

    fn activity(&self) -> Activity {
        if self.host_issue.as_ref().is_some_and(HostIssue::blocks_work) {
            Activity::Blocked
        } else if (self.running || self.starting.is_some() || self.awaiting.is_some())
            && self.ui.approvals.is_empty()
        {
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
        } else if self.starting.is_some() || self.awaiting.is_some() {
            "starting"
        } else if self.queued.is_some() {
            "configuring"
        } else {
            "idle"
        };
        HostState {
            host: "opencode",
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
            unguarded_switches: self.unguarded_switches,
            host_issue: self.host_issue.clone(),
            activity: self.activity(),
            observed_mismatch: self.observed_mismatch,
            last_switch: None,
            native_id: self.resumable.then(|| self.session_id.clone()),
            host_version: self.version.clone(),
        }
    }

    fn submit(&mut self, deck: &Deck, prompt: String) -> Result<()> {
        ensure!(self.ready(), "OpenCode already has an active request");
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
        // The server's stdio carries nothing after its address; this
        // notices the server exiting.
        while self.server.pipe.try_next()?.is_some() {}
        for _ in 0..256 {
            match self.events.try_next()? {
                Some(event) => self.handle_event(event, Some(deck))?,
                None => break,
            }
        }
        for _ in 0..32 {
            match self.tools.try_next()? {
                Some(message) => {
                    let status = crate::session::status(deck, &self.state(deck), NOTE);
                    answer_tool(
                        &self.tools,
                        &message,
                        &mut self.ui,
                        Some((deck, status)),
                        &self.session_id,
                    )?;
                }
                None => break,
            }
        }
        while let Ok((tag, result)) = self.settings.results.try_recv() {
            self.settings_result(tag, result)?;
        }
        while let Ok((tag, result)) = self.calls.results.try_recv() {
            self.handle_result(tag, result)?;
        }
        if self
            .awaiting
            .is_some_and(|since| since.elapsed() >= RPC_TIMEOUT)
        {
            self.awaiting = None;
            self.ui.end_turn("not started");
            self.ui.notice = "OpenCode accepted the prompt but did not start a turn.".into();
        }
        if self
            .config
            .as_ref()
            .is_some_and(|config| Instant::now() >= config.deadline)
        {
            bail!("OpenCode did not confirm its settings in time; closing the managed session");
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
            let id = approval.id.as_str().unwrap_or_default().to_owned();
            self.calls.send(
                "POST",
                self.route(&format!("/permission/{id}/reply")),
                // A rejection without a message ends OpenCode's turn; with
                // one, the agent reads it and continues, as on other hosts.
                Some(if approve {
                    json!({"decision": "once"})
                } else {
                    json!({"decision": "reject", "message": "Declined by the AED operator."})
                }),
            )?;
            self.ui.note_decision(&approval, approve);
        }
        Ok(())
    }

    fn interrupt(&mut self) -> Result<()> {
        if (self.running || self.starting.is_some() || self.awaiting.is_some())
            && self.interrupt.is_none()
        {
            self.send_interrupt()?;
            self.ui.notice = "Interrupt requested.".into();
        }
        Ok(())
    }
}

impl Drop for Live {
    /// OpenCode keeps a turn in flight recorded, and its next server start
    /// resumes a turn that shutdown cut off, under whatever runs it then.
    /// Interrupting the session as a user releases the record, so AED does
    /// that on every way out, and waits briefly for OpenCode to settle.
    fn drop(&mut self) {
        let route = self.route("/interrupt?resume=false");
        let interrupted = self
            .server
            .endpoint
            .request("POST", &route, None, Duration::from_secs(2))
            .and_then(|response| response.ok("Interrupt"))
            .is_ok_and(|body| data(body)["interrupted"] == true);
        if !interrupted {
            return;
        }
        let deadline = Instant::now() + SETTLE;
        while let Ok(Some(event)) = self.events.next_until(deadline) {
            if event["data"]["sessionID"] == self.session_id.as_str()
                && matches!(
                    event["type"].as_str(),
                    Some(
                        "session.execution.interrupted"
                            | "session.execution.succeeded"
                            | "session.execution.failed"
                    )
                )
            {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(provider: &str, id: &str, variants: &[&str]) -> Model {
        Model {
            provider: provider.into(),
            id: id.into(),
            name: id.into(),
            variants: variants.iter().map(|variant| (*variant).into()).collect(),
        }
    }

    #[test]
    fn tiers_use_opencode_references_and_listed_variants() {
        let catalog = [
            model("one", "big", &["low", "high"]),
            model("one", "small", &["low"]),
            model("two", "small", &["high"]),
            model("two", "plain", &[]),
        ];
        let tiers = select_tiers(&catalog, &["big".into(), "two/small".into()]).unwrap();
        assert_eq!(tiers[0].model, "one/big");
        assert_eq!(tiers[0].efforts, ["low", "high"]);
        assert_eq!(tiers[1].model, "two/small");
        assert!(select_tiers(&catalog, &["small".into()]).is_err());
        assert!(select_tiers(&catalog, &["two/plain".into()]).is_err());
        assert!(select_tiers(&catalog, &["missing".into()]).is_err());
    }

    #[test]
    fn the_catalog_keeps_enabled_models_and_their_variants_in_order() {
        let listed = json!([
            {"id":"a","providerID":"p","name":"A","enabled":true,
             "variants":[{"id":"low","settings":{}},{"id":"high","settings":{}}]},
            {"id":"b","providerID":"p","name":"B","enabled":false,"variants":[]},
            {"id":"c","providerID":"q","name":"C","variants":[]},
        ]);
        let models = parse_catalog(&listed).unwrap();
        assert_eq!(
            models
                .iter()
                .map(|model| (model.reference(), model.variants.clone()))
                .collect::<Vec<_>>(),
            [
                ("p/a".to_owned(), vec!["low".to_owned(), "high".to_owned()]),
                ("q/c".to_owned(), vec![])
            ]
        );
    }

    #[test]
    fn a_missing_variant_is_opencodes_default() {
        assert_eq!(
            capability(&json!({"providerID":"p","id":"m"})).unwrap(),
            Capability {
                model: "p/m".into(),
                effort: "default".into()
            }
        );
        assert!(capability(&json!({"id":"m"})).is_none());
    }

    #[test]
    fn launch_config_adds_the_plugin_deny_after_inherited_policies() {
        let config: Value = serde_json::from_str(
            &launch_config(Some(
                r#"{"model":"p/m","policies":[{"action":"plugin.use","resource":"x","effect":"allow"}]}"#,
            ))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(config["model"], "p/m");
        assert_eq!(config["automations"], false);
        assert_eq!(config["policies"][1]["effect"], "deny");
        assert!(launch_config(Some("[1]")).is_err());
        assert!(launch_config(Some("// comment\n{}")).is_err());
    }

    #[test]
    fn only_builtin_plugins_are_governable() {
        let listed = json!([
            {"id":"opencode.plan","source":{"type":"builtin"}},
            {"id":"embedded","source":{"type":"sdk"}},
            {"id":"mine","source":{"type":"local","path":"/p/mine"}},
            {"id":"pkg","source":{"type":"package","target":"some-plugin"}},
        ]);
        assert_eq!(
            external_plugins(&listed),
            ["embedded", "/p/mine", "some-plugin"]
        );
    }

    #[test]
    fn usage_keeps_opencode_names() {
        let usage = usage(
            "x",
            &json!({"input":10,"output":2,"reasoning":0,"cache":{"read":5,"write":1}}),
        )
        .unwrap();
        assert_eq!(usage.fields["cache.read"], 5);
        assert_eq!(usage.fields["input"], 10);
    }
}
