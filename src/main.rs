mod claude;
mod codex;
mod config;
mod control;
mod copilot;
mod engine;
mod input;
mod instrument;
mod mechanism;
mod opencode;
mod pi;
mod platform;
mod process;
mod session;
mod store;
mod tui;
mod watch;
mod writer;

use anyhow::{Context, Result, bail, ensure};
use engine::{Deck, Tuning};
use serde_json::json;
use std::{
    fs::OpenOptions,
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

const HELP: &str = "\
Agent Effort Deck • Govern agent capability with a terminal instrument

Usage
  aed [demo] [OPTIONS]             Open the credential-free instrument
  aed demo --json [OPTIONS]        Print the initial simulation state
  aed models [claude|codex|pi|opencode|copilot] [--json]
                                   List a host's advertised catalog (default: codex)
  aed run claude [OPTIONS]         Open a managed Claude Code session
  aed run codex [OPTIONS]          Open a managed Codex thread
  aed run pi [OPTIONS]             Open a managed Pi session (experimental)
  aed run opencode [OPTIONS]       Open a managed OpenCode session (experimental)
  aed run copilot [OPTIONS]        Open a managed Copilot CLI session (experimental)
  aed choose HOST [--save NAME] [--instrument KIND]
                                   Build a policy from a native catalog
                                   Also accepts --cycle, --grace and --idle-drain
  aed presets [--json]             List named tier policies
  aed looks                        List appearance looks for --look
  aed keys                         List actions and the keys bound to them
  aed sessions [--json]            List resumable managed sessions
  aed watch [HOST:ID] [--json] [--once]
                                   Follow a managed session read-only, from
                                   another pane or a script
  aed control [HOST:ID]            Operate an open session's instrument from
                                   another pane, after pairing with its code

Options
  --instrument pump|stove|clockwork|flywheel|accumulator|pendulum
                          Pump strokes charge at once, stove logs burn down
                          over time, a wound clockwork releases at a steady
                          rate, a flywheel supplies from momentum, an
                          accumulator holds charge for a burst or metered flow,
                          and a pendulum rewards pushes timed to its swing
                          (default: pump)
  --tiers MODEL,MODEL,...  Host model tiers in the order the deck uses them;
                          MODEL=LEVEL/LEVEL governs only those levels, lowest first
                          (default: one model from the current native configuration)
  --preset NAME            Use an ordered tier policy from aed/config.toml
  --host-home DIRECTORY   Use a native config directory for this invocation
                          (also supported by aed models and aed choose)
  --cycle SECONDS         Time to drain a full tier while the agent works (default: 90)
  --idle-drain PERCENT    Drain rate while the agent waits for the operator,
                          as a share of the working rate (default: 25)
  --stroke PERCENT        Charge per pump stroke (default: 6)
  --grace SECONDS         Zero-charge grace period (default: 10)
  --initial PERCENT       Initial charge (default: 100)
  --resume [SESSION]      Resume a managed session with its deck, by ID or
                          the latest for this host in this directory
  --fork-native SESSION   Fork a closed native Claude Code session into a new deck
  --events PATH           Write a new local JSON Lines file of resource and host events
  --label TEXT            Name the run in the event log's header
  --gauge auto|vertical|horizontal
  --palette auto|terminal|monochrome
  --gauge-fill solid|segments     Preview the other fill in the instrument with F6
  --look NAME             Lay a named look over your appearance settings
  --mechanism drawn|text  Draw the instrument's working parts, or describe
                          them in one line (default: drawn)
  --motion normal|reduced
  --instrument-only       Open the focused instrument view (F4 toggles it)
  --combined              Start with the instrument and conversation
  --compact              Keep the charge gauge horizontal
  --monochrome            Use the terminal's foreground color
  --reduced-motion        Remove the instrument animation
  --mouse, --no-mouse     Enable or disable mouse controls
  -h, --help              Show help
  -V, --version           Show version

Space works the instrument. Enter opens the agent prompt. Tab switches views.
F3 opens provider details. F4 toggles the focused instrument view.
F5 switches to the next instrument; whatever the current one stores is lost.
";

#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum Host {
    Claude,
    Codex,
    Pi,
    #[serde(rename = "opencode")]
    OpenCode,
    Copilot,
}

impl Host {
    fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Pi => "pi",
            Self::OpenCode => "opencode",
            Self::Copilot => "copilot",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        match name {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "pi" => Some(Self::Pi),
            "opencode" => Some(Self::OpenCode),
            "copilot" => Some(Self::Copilot),
            _ => None,
        }
    }

    fn environment(&self, selected: Option<&std::path::Path>) -> Result<store::NativeEnvironment> {
        match self {
            Self::Claude => claude::environment(selected),
            Self::Codex => codex::environment(selected),
            Self::Pi => pi::environment(selected),
            Self::OpenCode => opencode::environment(selected),
            Self::Copilot => copilot::environment(selected),
        }
    }
}

struct Options {
    tuning: Tuning,
    tiers: Vec<String>,
    preset: Option<String>,
    host_home: Option<PathBuf>,
    environment: Option<store::NativeEnvironment>,
    instrument: Option<instrument::Kind>,
    idle_drain_percent: Option<f64>,
    /// Resume a recorded session: by ID, or the latest here.
    resume: Option<Option<String>>,
    fork_native: Option<String>,
    /// Timing flags were given, which a resumed session keeps.
    policy_flags: bool,
    /// A resumed instrument's stored supply.
    instrument_state: Option<instrument::Instrument>,
    /// Holds a resumed session open against a second AED.
    lock: Option<store::Lock>,
    events: Option<PathBuf>,
    /// A short label for the run, recorded in the event log's header.
    label: Option<String>,
    appearance: config::Appearance,
    mouse: bool,
    /// Each look laid over the user's appearance, for F7 to cycle through.
    looks: Vec<(String, config::Appearance)>,
    /// Key bindings from the user configuration.
    keys: std::collections::BTreeMap<input::Action, Vec<String>>,
    json: bool,
}

pub const DEFAULT_IDLE_DRAIN: f64 = 25.0;

/// Presentation flags shared by every command that draws an instrument.
/// Returns false when `arg` is not one of them.
fn appearance_option<'a>(
    arg: &str,
    args: &mut impl Iterator<Item = &'a String>,
    appearance: &mut config::Appearance,
    mouse: &mut bool,
) -> Result<bool> {
    let mut value = || {
        args.next()
            .with_context(|| format!("missing value for {arg}"))
    };
    match arg {
        "--reduced-motion" => appearance.motion = config::Motion::Reduced,
        "--compact" => appearance.gauge = config::GaugeStyle::Horizontal,
        "--monochrome" => appearance.palette = config::Palette::Monochrome,
        "--instrument-only" => appearance.view = config::View::Instrument,
        "--combined" => appearance.view = config::View::Combined,
        "--no-mouse" => *mouse = false,
        "--mouse" => *mouse = true,
        "--gauge" => {
            appearance.gauge = match value()?.as_str() {
                "auto" => config::GaugeStyle::Auto,
                "vertical" => config::GaugeStyle::Vertical,
                "horizontal" => config::GaugeStyle::Horizontal,
                _ => bail!("--gauge must be auto, vertical or horizontal"),
            };
        }
        // Applied before the other flags by `with_look`.
        "--look" => {
            value()?;
        }
        "--mechanism" => {
            appearance.mechanism = match value()?.as_str() {
                "drawn" => config::MechanismStyle::Drawn,
                "text" => config::MechanismStyle::Text,
                _ => bail!("--mechanism must be drawn or text"),
            };
        }
        "--gauge-fill" => {
            appearance.gauge_fill = match value()?.as_str() {
                "solid" => config::GaugeFill::Solid,
                "segments" => config::GaugeFill::Segments,
                _ => bail!("--gauge-fill must be solid or segments"),
            };
        }
        "--palette" => {
            appearance.palette = match value()?.as_str() {
                "auto" => config::Palette::Auto,
                "terminal" => config::Palette::Terminal,
                "monochrome" => config::Palette::Monochrome,
                _ => bail!("--palette must be auto, terminal or monochrome"),
            };
        }
        "--motion" => {
            appearance.motion = match value()?.as_str() {
                "normal" => config::Motion::Normal,
                "reduced" => config::Motion::Reduced,
                _ => bail!("--motion must be normal or reduced"),
            };
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// Apply a presentation flag to the launched appearance and every F7 preview.
fn appearance_override<'a>(
    arg: &str,
    args: &mut (impl Iterator<Item = &'a String> + Clone),
    appearance: &mut config::Appearance,
    mouse: &mut bool,
    looks: &mut [(String, config::Appearance)],
) -> Result<bool> {
    let values = args.clone();
    if !appearance_option(arg, args, appearance, mouse)? {
        return Ok(false);
    }
    for (_, preview) in looks {
        appearance_option(arg, &mut values.clone(), preview, mouse)?;
    }
    Ok(true)
}

fn configured_looks(config: &config::Config) -> Vec<(String, config::Appearance)> {
    config
        .all_looks()
        .into_iter()
        .map(|(name, look)| {
            let mut appearance = config.appearance.clone();
            look.apply(&mut appearance);
            (name, appearance)
        })
        .collect()
}

/// The user's appearance with the look chosen by --look laid over it.
/// Individual flags still override both, wherever they appear.
fn with_look(args: &[String], config: &config::Config) -> Result<config::Appearance> {
    let mut appearance = config.appearance.clone();
    if let Some(at) = args.iter().position(|arg| arg == "--look") {
        let name = args.get(at + 1).context("missing value for --look")?;
        config
            .look(name)
            .with_context(|| format!("unknown look {name:?}; see aed looks"))?
            .apply(&mut appearance);
    }
    Ok(appearance)
}

fn parse_options(args: &[String], host: Option<Host>) -> Result<Options> {
    let live = host.is_some();
    let config = config::Config::load()?;
    let given = |flag: &str| args.iter().any(|arg| arg == flag);
    let mut options = Options {
        tuning: Tuning::default(),
        tiers: Vec::new(),
        preset: None,
        host_home: None,
        environment: None,
        instrument: None,
        idle_drain_percent: None,
        resume: None,
        fork_native: None,
        label: None,
        policy_flags: false,
        instrument_state: None,
        lock: None,
        events: None,
        appearance: with_look(args, &config)?,
        looks: configured_looks(&config),
        mouse: config.controls.mouse,
        keys: config.controls.keys.clone(),
        json: false,
    };
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        if matches!(
            arg.as_str(),
            "--cycle" | "--stroke" | "--grace" | "--initial" | "--idle-drain"
        ) {
            options.policy_flags = true;
        }
        if arg == "--resume" && live {
            let id = args.next_if(|next| !next.starts_with('-')).cloned();
            options.resume = Some(id);
            continue;
        }
        if appearance_override(
            arg,
            &mut args,
            &mut options.appearance,
            &mut options.mouse,
            &mut options.looks,
        )? {
            continue;
        }
        let mut value = || {
            args.next()
                .with_context(|| format!("missing value for {arg}"))
        };
        let number = |value: &str| -> Result<f64> {
            value
                .parse()
                .with_context(|| format!("enter a number for {arg}"))
        };
        match arg.as_str() {
            "--json" if !live => options.json = true,
            "--preset" if live => options.preset = Some(value()?.clone()),
            "--cycle" => options.tuning.cycle_seconds = number(value()?)?,
            "--stroke" => options.tuning.stroke_percent = number(value()?)?,
            "--grace" => options.tuning.grace_seconds = number(value()?)?,
            "--initial" => options.tuning.initial_percent = number(value()?)?,
            "--idle-drain" if live => {
                let percent = number(value()?)?;
                ensure!(
                    (0.0..=100.0).contains(&percent),
                    "--idle-drain must be 0–100 percent"
                );
                options.idle_drain_percent = Some(percent);
            }
            "--instrument" => {
                options.instrument = Some(instrument::Kind::parse(value()?).context(
                    "--instrument must be pump, stove, clockwork, flywheel, accumulator or pendulum",
                )?);
            }
            "--fork-native" if live => options.fork_native = Some(value()?.clone()),
            "--host-home" if live => options.host_home = Some(PathBuf::from(value()?)),
            "--tiers" if live => {
                options.tiers = value()?
                    .split(',')
                    .map(str::trim)
                    .map(str::to_owned)
                    .collect();
                ensure!(
                    options.tiers.iter().all(|tier| !tier.is_empty()),
                    "--tiers requires comma-separated model IDs"
                );
            }
            "--events" => options.events = Some(PathBuf::from(value()?)),
            "--label" => {
                let label = value()?.trim().to_owned();
                ensure!(
                    !label.is_empty() && label.len() <= 120 && !label.chars().any(char::is_control),
                    "--label takes up to 120 printable characters"
                );
                options.label = Some(label);
            }
            _ => bail!("unknown option {arg}; see aed --help"),
        }
    }
    if let Some(name) = &options.preset {
        ensure!(
            options.tiers.is_empty(),
            "choose either --preset or --tiers"
        );
        let preset = config
            .presets
            .get(name)
            .with_context(|| format!("unknown preset {name:?}; see aed presets"))?;
        ensure!(
            Some(preset.host) == host,
            "preset {name} is for {}; use aed run {} --preset {name}",
            preset.host.name(),
            preset.host.name()
        );
        options.tiers.clone_from(&preset.tiers);
        // A resumed session keeps its own instrument and stored supply.
        if options.instrument.is_none() && options.resume.is_none() {
            options.instrument = preset.instrument;
        }
    }
    if live {
        // [deck] sets every session's pace, a preset its own, and a flag
        // this run's.
        let preset = options
            .preset
            .as_ref()
            .and_then(|name| config.presets.get(name));
        for pace in [Some(config.deck), preset.map(config::Preset::pace)]
            .into_iter()
            .flatten()
        {
            if let Some(cycle) = pace.cycle.filter(|_| !given("--cycle")) {
                options.tuning.cycle_seconds = cycle;
            }
            if let Some(grace) = pace.grace.filter(|_| !given("--grace")) {
                options.tuning.grace_seconds = grace;
            }
            if let Some(percent) = pace.idle_drain.filter(|_| !given("--idle-drain")) {
                ensure!(
                    (0.0..=100.0).contains(&percent),
                    "idle_drain in aed/config.toml must be 0–100 percent"
                );
                options.idle_drain_percent = Some(percent);
            }
        }
    }
    options.tuning.validate()?;
    ensure!(
        !(options.json && options.events.is_some()),
        "--events records an interactive session"
    );
    ensure!(
        options.label.is_none() || options.events.is_some(),
        "--label names an --events log"
    );
    Ok(options)
}

fn run() -> Result<i32> {
    let mut args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{HELP}");
        return Ok(0);
    }
    if matches!(args.as_slice(), [arg] if arg == "-V" || arg == "--version") {
        println!("aed {}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }
    let host = match args.first().map(String::as_str) {
        Some("demo") => {
            args.remove(0);
            None
        }
        Some("run") => {
            let host = match args.get(1).map(String::as_str) {
                Some(name) => Host::parse(name).with_context(|| {
                    format!("aed run supports claude, codex, pi, opencode and copilot, not {name}")
                })?,
                None => bail!("usage: aed run claude|codex|pi|opencode|copilot [OPTIONS]"),
            };
            args.drain(..2);
            Some(host)
        }
        Some("models" | "choose") => {
            return catalog_command(&args);
        }
        Some("watch") => {
            let mut json = false;
            let mut once = false;
            let mut id = None;
            for arg in &args[1..] {
                match arg.as_str() {
                    "--json" => json = true,
                    "--once" => once = true,
                    value if !value.starts_with('-') && id.is_none() => id = Some(value),
                    _ => bail!("usage: aed watch [HOST:ID] [--json] [--once]"),
                }
            }
            return watch::run(id, json, once);
        }
        Some("control") => {
            let config = config::Config::load()?;
            let mut appearance = with_look(&args[1..], &config)?;
            let mut mouse = config.controls.mouse;
            let mut selector = None;
            let mut rest = args[1..].iter();
            let mut looks = configured_looks(&config);
            while let Some(arg) = rest.next() {
                if appearance_override(arg, &mut rest, &mut appearance, &mut mouse, &mut looks)? {
                    continue;
                }
                ensure!(
                    !arg.starts_with('-') && selector.is_none(),
                    "usage: aed control [HOST:ID | ID] [presentation options]"
                );
                selector = Some(arg.as_str());
            }
            return control::run(selector, &appearance, &looks, mouse, &config.controls.keys);
        }
        Some("keys") => {
            ensure!(args.len() == 1, "usage: aed keys");
            let config = config::Config::load()?;
            let keys = input::Keymap::new(&config.controls.keys)?;
            for action in input::Action::ALL {
                let bound = keys.labels(action);
                let bound = if bound.is_empty() {
                    "—".to_owned()
                } else {
                    bound.join(", ")
                };
                let pane = if action.instrument() {
                    "  ·  also in a controller"
                } else {
                    ""
                };
                println!("{:<16} {bound:<14} {}{pane}", action.name(), action.about());
            }
            println!("Ctrl+C always closes the session. Change keys in [controls.keys].");
            return Ok(0);
        }
        Some("looks") => {
            ensure!(args.len() == 1, "usage: aed looks");
            let config = config::Config::load()?;
            let mut names: Vec<(String, &str)> = config::builtin_looks()
                .into_iter()
                .filter(|(name, _)| !config.looks.contains_key(*name))
                .map(|(name, _)| (name.to_owned(), "built in"))
                .collect();
            names.extend(config.looks.keys().map(|name| (name.clone(), "yours")));
            names.sort();
            for (name, source) in names {
                let look = config.look(&name).expect("listed look");
                let about = look
                    .about
                    .unwrap_or_default()
                    .replace(char::is_control, " ");
                println!("{name:<12} {source:<9} {about}");
            }
            let keys = input::Keymap::new(&config.controls.keys)?;
            let cycle = keys
                .label(input::Action::NextLook)
                .map_or(String::new(), |key| {
                    format!(" Press {key} in a pane to cycle looks.")
                });
            println!("Preview with aed demo --look NAME.{cycle}");
            println!(
                "Set your starting appearance in [appearance] and add looks under [looks.NAME]."
            );
            return Ok(0);
        }
        Some("presets") => {
            let machine = matches!(&args[1..], [arg] if arg == "--json");
            ensure!(args.len() == 1 || machine, "usage: aed presets [--json]");
            let presets = config::Config::load()?.presets;
            if machine {
                println!("{}", serde_json::to_string_pretty(&presets)?);
            } else if presets.is_empty() {
                println!("No presets. Use aed choose HOST --save NAME or edit aed/config.toml.");
            } else {
                for (name, preset) in presets {
                    print!(
                        "{name}  {}  {}",
                        preset.host.name(),
                        preset.tiers.join(" → ")
                    );
                    if let Some(kind) = preset.instrument {
                        print!("  · {}", kind.name());
                    }
                    for (label, value, unit) in [
                        ("cycle", preset.cycle, "s"),
                        ("grace", preset.grace, "s"),
                        ("idle", preset.idle_drain, "%"),
                    ] {
                        if let Some(value) = value {
                            print!("  · {value}{unit} {label}");
                        }
                    }
                    println!();
                }
            }
            return Ok(0);
        }
        Some("sessions") => {
            let machine = matches!(&args[1..], [arg] if arg == "--json");
            ensure!(args.len() == 1 || machine, "usage: aed sessions [--json]");
            let records = store::list()?;
            let unstarted = if machine {
                Vec::new()
            } else {
                control::unstarted()
            };
            if machine {
                println!("{}", serde_json::to_string_pretty(&records)?);
            } else if records.is_empty() && unstarted.is_empty() {
                println!(
                    "No managed sessions. Start one with aed run claude, codex, pi, opencode or copilot."
                );
            } else {
                for record in records {
                    let tier = &record.tiers[record.deck.tier];
                    let age = store::now_unix().saturating_sub(record.updated_unix);
                    println!(
                        "{}:{}  {} / {} {:.0}%  {}  {} ago  {}{}",
                        record.host,
                        record.native_id,
                        tier.model,
                        tier.efforts[record.deck.effort],
                        record.deck.charge_percent,
                        if store::holder(&record.host, &record.native_id).is_some() {
                            "open"
                        } else {
                            "closed"
                        },
                        ago(age),
                        record.cwd.display(),
                        record.environment.as_ref().map_or_else(
                            || "  [native home unrecorded]".into(),
                            |environment| format!("  [{}]", environment.home.display()),
                        ),
                    );
                }
                // Open instances that cannot be resumed yet still accept a
                // controller.
                for instance in unstarted {
                    println!("{instance}  open in AED; aed control can pair with it");
                }
            }
            return Ok(0);
        }
        Some(arg) if !arg.starts_with('-') => bail!("unknown command; see aed --help"),
        _ => None,
    };
    let mut options = parse_options(&args, host)?;
    if options.json {
        let deck = Deck::demo(options.tuning)?;
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "mode":"simulation", "resources":deck.snapshot(), "tuning":options.tuning,
            }))?
        );
        return Ok(0);
    }
    if let Some(id) = &options.fork_native {
        ensure!(
            matches!(host, Some(Host::Claude)),
            "--fork-native is supported for Claude Code"
        );
        ensure!(
            options.resume.is_none(),
            "--fork-native creates a new deck and cannot be combined with --resume"
        );
        ensure!(
            id.len() == 36
                && id.bytes().enumerate().all(|(i, byte)| {
                    if [8, 13, 18, 23].contains(&i) {
                        byte == b'-'
                    } else {
                        byte.is_ascii_hexdigit()
                    }
                }),
            "--fork-native expects a native Claude Code session UUID"
        );
        ensure!(
            store::holder("claude", id).is_none(),
            "close the source AED session before forking it"
        );
    }
    options.environment = host
        .as_ref()
        .map(|host| host.environment(options.host_home.as_deref()))
        .transpose()?;
    let record = match (&host, &options.resume) {
        (_, None) => None,
        (Some(host), Some(id)) => {
            ensure!(
                !options.policy_flags,
                "a resumed session keeps its timing and idle drain"
            );
            let cwd = std::env::current_dir()?;
            let name = host.name();
            let environment = options.environment.as_ref().expect("live environment");
            let record = store::find(name, id.as_deref(), &cwd, environment)?;
            options.lock = Some(store::Lock::acquire(name, &record.native_id)?);
            // Read the last saved deck under the lock in case its previous owner
            // closed it between selection and acquisition.
            let record = store::find(name, Some(&record.native_id), &cwd, environment)?;
            ensure!(
                platform::same_directory(&record.cwd, &cwd),
                "session {} belongs to {}; resume it from there",
                record.native_id,
                record.cwd.display()
            );
            options.idle_drain_percent = Some(record.idle_drain_percent);
            options.instrument_state = record.instrument_state.clone();
            options.instrument = options
                .instrument
                .or_else(|| instrument::Kind::parse(&record.instrument));
            Some(record)
        }
        (None, Some(_)) => bail!("--resume applies to aed run claude|codex|pi|opencode|copilot"),
    };
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "interactive AED requires a terminal; try aed demo --json"
    );
    let signals = tui::Signals::new()?;
    let environment = options.environment.as_ref();
    type Managed = (Deck, Option<Box<dyn session::Agent>>);
    let started = (|| -> Result<Managed> {
        let session: Managed = match host {
            Some(Host::Claude) => {
                let (agent, deck) = claude::Live::start(
                    &options.tiers,
                    options.tuning,
                    record.as_ref(),
                    options.fork_native.as_deref(),
                    environment.expect("live environment"),
                    signals.flag(),
                )?;
                (deck, Some(Box::new(agent)))
            }
            Some(Host::Codex) => {
                let (agent, deck) = codex::Live::start(
                    &options.tiers,
                    options.tuning,
                    record.as_ref(),
                    environment.expect("live environment"),
                    signals.flag(),
                )?;
                (deck, Some(Box::new(agent)))
            }
            Some(Host::Pi) => {
                let (agent, deck) = pi::Live::start(
                    &options.tiers,
                    options.tuning,
                    record.as_ref(),
                    environment.expect("live environment"),
                    signals.flag(),
                )?;
                (deck, Some(Box::new(agent)))
            }
            Some(Host::OpenCode) => {
                let (agent, deck) = opencode::Live::start(
                    &options.tiers,
                    options.tuning,
                    record.as_ref(),
                    environment.expect("live environment"),
                    signals.flag(),
                )?;
                (deck, Some(Box::new(agent)))
            }
            Some(Host::Copilot) => {
                let (agent, deck) = copilot::Live::start(
                    &options.tiers,
                    options.tuning,
                    record.as_ref(),
                    environment.expect("live environment"),
                    signals.flag(),
                )?;
                (deck, Some(Box::new(agent)))
            }
            None => (Deck::demo(options.tuning)?, None),
        };
        Ok(session)
    })();
    if let Some(code) = signals.exit_code() {
        return Ok(code);
    }
    let (deck, agent) = started?;
    let log = options
        .events
        .as_ref()
        .map(|path| {
            let mut open = OpenOptions::new();
            open.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                open.mode(0o600);
            }
            open.open(path)
                .with_context(|| format!("create event file {}", path.display()))
        })
        .transpose()?;
    tui::run(deck, agent, options, log, &signals)
}

struct CatalogRow {
    id: String,
    label: String,
    efforts: Vec<String>,
    excludes_ultra: bool,
}

impl CatalogRow {
    fn description(&self) -> String {
        let efforts = match self.efforts.as_slice() {
            [] if self.excludes_ultra => "no governed effort".into(),
            [] => "effort unreported".into(),
            [fixed] => format!("{fixed} (fixed)"),
            _ => self.efforts.join("  "),
        };
        let note = if self.excludes_ultra {
            "  · ultra excluded"
        } else {
            ""
        };
        format!("{}  {efforts}{note}", self.label).replace(char::is_control, " ")
    }

    fn selectable(&self) -> bool {
        !self.efforts.is_empty()
            && !self.id.is_empty()
            && self.id.trim() == self.id
            && !self.id.contains([',', '='])
            && !self.id.chars().any(char::is_control)
    }
}

fn catalog_tiers(line: &str, rows: &[CatalogRow]) -> Result<Vec<String>> {
    let mut seen = std::collections::HashSet::new();
    line.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (number, efforts) = part
                .split_once('=')
                .map_or((part, None), |(number, levels)| (number, Some(levels)));
            let row = number
                .parse::<usize>()
                .ok()
                .and_then(|index| index.checked_sub(1))
                .and_then(|index| rows.get(index))
                .filter(|row| row.selectable())
                .context("Choose distinct numbered models with reported effort.")?;
            ensure!(
                seen.insert(&row.id),
                "Choose distinct numbered models. {} is already selected.",
                row.id
            );
            let Some(efforts) = efforts else {
                return Ok(row.id.clone());
            };
            let tier = format!("{}={efforts}", row.id);
            crate::session::tier_efforts(&tier, &row.efforts)?;
            Ok(tier)
        })
        .collect()
}

fn catalog_command(args: &[String]) -> Result<i32> {
    let choose = args[0] == "choose";
    let mut args = args[1..].iter().peekable();
    let host = match args.peek().and_then(|arg| Host::parse(arg)) {
        Some(host) => {
            args.next();
            host
        }
        None if !choose => Host::Codex,
        None => bail!("usage: aed choose HOST [OPTIONS]; see aed --help"),
    };
    let mut machine = false;
    let mut home = None;
    let mut save = None;
    let mut instrument = None;
    let mut pace = config::Pace::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" if !choose => machine = true,
            "--host-home" => {
                home = Some(PathBuf::from(
                    args.next().context("missing directory for --host-home")?,
                ))
            }
            "--save" if choose => save = Some(args.next().context("missing name for --save")?),
            "--instrument" if choose => {
                instrument = Some(
                    args.next()
                        .and_then(|name| instrument::Kind::parse(name))
                        .context(
                            "--instrument must be pump, stove, clockwork, flywheel, accumulator or pendulum",
                        )?,
                )
            }
            "--cycle" | "--grace" | "--idle-drain" if choose => {
                let value = args
                    .next()
                    .with_context(|| format!("missing value for {arg}"))?
                    .parse()
                    .with_context(|| format!("enter a number for {arg}"))?;
                match arg.as_str() {
                    "--cycle" => pace.cycle = Some(value),
                    "--grace" => pace.grace = Some(value),
                    _ => pace.idle_drain = Some(value),
                }
            }
            _ => bail!("unknown option {arg}; see aed --help"),
        }
    }
    if choose {
        let defaults = Tuning::default();
        Tuning {
            cycle_seconds: pace.cycle.unwrap_or(defaults.cycle_seconds),
            grace_seconds: pace.grace.unwrap_or(defaults.grace_seconds),
            ..defaults
        }
        .validate()?;
        ensure!(
            pace.idle_drain
                .is_none_or(|percent| (0.0..=100.0).contains(&percent)),
            "--idle-drain must be 0–100 percent"
        );
        ensure!(
            io::stdin().is_terminal() && io::stdout().is_terminal(),
            "aed choose needs an interactive terminal"
        );
    }
    let environment = host.environment(home.as_deref())?;
    let rows: Vec<CatalogRow> = match host {
        Host::Claude => {
            let models = claude::models(&environment)?;
            if machine {
                println!("{}", serde_json::to_string_pretty(&models)?);
                return Ok(0);
            }
            models
                .into_iter()
                .map(|model| {
                    // A preset keeps the host's alias so it follows the catalog.
                    // Writing the resolved ID in the file pins a model instead.
                    let label = match &model.resolved_model {
                        Some(resolved) if *resolved != model.value => {
                            format!("{} ({resolved})", model.value)
                        }
                        _ => model.value.clone(),
                    };
                    CatalogRow {
                        id: model.value,
                        label,
                        efforts: model.supported_effort_levels.unwrap_or_default(),
                        excludes_ultra: false,
                    }
                })
                .collect()
        }
        Host::Codex => {
            let models = codex::models(&environment)?;
            if machine {
                println!("{}", serde_json::to_string_pretty(&models)?);
                return Ok(0);
            }
            models
                .into_iter()
                .map(|model| {
                    let efforts = model.managed_efforts().map(str::to_owned).collect();
                    let excludes_ultra = model
                        .supported_reasoning_efforts
                        .iter()
                        .any(|effort| effort.reasoning_effort == "ultra");
                    let label = if model.is_default {
                        format!("{} (catalog default)", model.model)
                    } else {
                        model.model.clone()
                    };
                    CatalogRow {
                        id: model.model,
                        label,
                        efforts,
                        excludes_ultra,
                    }
                })
                .collect()
        }
        Host::Pi => {
            let models = pi::models(&environment)?;
            if machine {
                println!("{}", serde_json::to_string_pretty(&models)?);
                return Ok(0);
            }
            models
                .into_iter()
                .map(|model| {
                    let id = model.reference();
                    CatalogRow {
                        label: if model.name == model.id {
                            id.clone()
                        } else {
                            format!("{id} ({})", model.name)
                        },
                        id,
                        efforts: model.thinking_levels,
                        excludes_ultra: false,
                    }
                })
                .collect()
        }
        Host::OpenCode => {
            let models = opencode::models(&environment)?;
            if machine {
                println!("{}", serde_json::to_string_pretty(&models)?);
                return Ok(0);
            }
            models
                .into_iter()
                .map(|model| {
                    let id = model.reference();
                    CatalogRow {
                        label: if model.name == model.id {
                            id.clone()
                        } else {
                            format!("{id} ({})", model.name)
                        },
                        id,
                        efforts: model.variants,
                        excludes_ultra: false,
                    }
                })
                .collect()
        }
        Host::Copilot => {
            let models = copilot::models(&environment)?;
            if machine {
                println!("{}", serde_json::to_string_pretty(&models)?);
                return Ok(0);
            }
            models
                .into_iter()
                .map(|model| CatalogRow {
                    label: if model.name == model.id {
                        model.id.clone()
                    } else {
                        format!("{} ({})", model.id, model.name)
                    },
                    efforts: model.supported_reasoning_efforts,
                    id: model.id,
                    excludes_ultra: false,
                })
                .collect()
        }
    };
    if !choose {
        for row in &rows {
            println!("{}", row.description());
        }
        return Ok(0);
    }

    println!(
        "Advertised by {}. Execution access is checked by the host.",
        host.name()
    );
    for (index, row) in rows.iter().enumerate() {
        if row.selectable() {
            println!("{:>3}  {}", index + 1, row.description());
        } else {
            println!("  ·  {}", row.description());
        }
    }
    ensure!(
        rows.iter().any(CatalogRow::selectable),
        "the catalog contains no governable models"
    );
    println!("Use NUMBER=LEVEL/LEVEL to select and order efforts within a model.");
    let tiers = loop {
        print!("Tier numbers in order, or Enter to cancel > ");
        io::stdout().flush()?;
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        if line.trim().is_empty() {
            return Ok(0);
        }
        match catalog_tiers(&line, &rows) {
            Ok(choices) if !choices.is_empty() => break choices,
            Ok(_) => println!("Choose at least one numbered model."),
            Err(error) => println!("{}", error.to_string().replace(char::is_control, " ")),
        }
    };
    let quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
    let selection = if let Some(name) = save {
        config::save_preset(
            name,
            &config::Preset {
                host,
                tiers,
                instrument,
                cycle: pace.cycle,
                grace: pace.grace,
                idle_drain: pace.idle_drain,
            },
        )?;
        format!("--preset {name}")
    } else {
        let instrument = instrument.map_or(String::new(), |kind| {
            format!(" --instrument {}", kind.name())
        });
        let mut selection = format!("--tiers {}{instrument}", quote(&tiers.join(",")));
        for (flag, value) in [
            ("--cycle", pace.cycle),
            ("--grace", pace.grace),
            ("--idle-drain", pace.idle_drain),
        ] {
            if let Some(value) = value {
                selection.push_str(&format!(" {flag} {value}"));
            }
        }
        selection
    };
    let home = home.map_or_else(String::new, |path| {
        format!(
            " --host-home {}",
            quote(&path.to_string_lossy().replace(char::is_control, " "))
        )
    });
    println!("aed run {} {selection}{home}", host.name());
    Ok(0)
}

fn ago(seconds: u64) -> String {
    match seconds {
        0..=119 => format!("{seconds}s"),
        120..=7199 => format!("{}m", seconds / 60),
        7200..=172_799 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(code) => std::process::ExitCode::from(code as u8),
        Err(error) => {
            // Host errors can contain terminal escapes and are displayed as text.
            let message = format!("{error:#}").replace(char::is_control, " ");
            let _ = writeln!(io::stderr(), "aed: {message}");
            std::process::ExitCode::FAILURE
        }
    }
}
