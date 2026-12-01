mod claude;
mod codex;
mod engine;
mod instrument;
mod session;
mod store;
mod tui;
mod watch;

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
  aed models [claude|codex] [--json]  List a host's advertised catalog (default: codex)
  aed run claude [OPTIONS]         Open a managed Claude Code session
  aed run codex [OPTIONS]          Open a managed Codex thread
  aed sessions [--json]            List resumable managed sessions
  aed watch [SESSION] [--json]     Follow a managed session read-only, from
                                   another pane or a script

Options
  --instrument pump|stove|clockwork
                          Pump strokes charge at once, stove logs burn down
                          over time, a wound clockwork releases at a steady
                          rate (default: pump)
  --tiers MODEL,MODEL,...  Host model tiers, in descending order
                          (default: one model from the current native configuration)
  --host-home DIRECTORY   Use a native config directory for this invocation
                          (also supported by aed models)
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
  --compact               Keep the charge gauge horizontal
  --monochrome            Use the terminal's foreground color
  --reduced-motion        Remove the instrument animation
  --no-mouse              Use keyboard controls and keep terminal mouse selection
  -h, --help              Show help
  -V, --version           Show version

Space works the instrument. Enter opens the agent prompt. Tab switches views.
";

enum Host {
    Claude,
    Codex,
}

impl Host {
    fn environment(&self, selected: Option<&std::path::Path>) -> Result<store::NativeEnvironment> {
        match self {
            Self::Claude => claude::environment(selected),
            Self::Codex => codex::environment(selected),
        }
    }
}

struct Options {
    tuning: Tuning,
    tiers: Vec<String>,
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
    reduced_motion: bool,
    compact: bool,
    monochrome: bool,
    no_mouse: bool,
    json: bool,
}

pub const DEFAULT_IDLE_DRAIN: f64 = 25.0;

fn parse_options(args: &[String], live: bool) -> Result<Options> {
    let mut options = Options {
        tuning: Tuning::default(),
        tiers: Vec::new(),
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
        reduced_motion: false,
        compact: false,
        monochrome: false,
        no_mouse: false,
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
            "--reduced-motion" => options.reduced_motion = true,
            "--compact" => options.compact = true,
            "--monochrome" => options.monochrome = true,
            "--no-mouse" => options.no_mouse = true,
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
                options.instrument = Some(
                    instrument::Kind::parse(value()?)
                        .context("--instrument must be pump, stove or clockwork")?,
                );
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
                Some("claude") => Host::Claude,
                Some("codex") => Host::Codex,
                Some(other) => bail!("aed run supports claude and codex, not {other}"),
                None => bail!("usage: aed run claude|codex [OPTIONS]"),
            };
            args.drain(..2);
            Some(host)
        }
        Some("models") => {
            args.remove(0);
            let claude = args.first().is_some_and(|arg| arg == "claude");
            if matches!(args.first().map(String::as_str), Some("claude" | "codex")) {
                args.remove(0);
            }
            let mut machine = false;
            let mut home = None;
            let mut args = args.iter();
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--json" => machine = true,
                    "--host-home" => {
                        home = Some(PathBuf::from(
                            args.next().context("missing value for --host-home")?,
                        ))
                    }
                    _ => bail!("usage: aed models [claude|codex] [--json] [--host-home DIRECTORY]"),
                }
            }
            let host = if claude { Host::Claude } else { Host::Codex };
            let environment = host.environment(home.as_deref())?;
            let rows: Vec<(String, Vec<String>)> = if claude {
                let models = claude::models(&environment)?;
                if machine {
                    println!("{}", serde_json::to_string_pretty(&models)?);
                    return Ok(0);
                }
                models
                    .into_iter()
                    .map(|model| {
                        let name = match &model.resolved_model {
                            Some(id) if *id != model.value => format!("{} ({id})", model.value),
                            _ => model.value,
                        };
                        (name, model.supported_effort_levels.unwrap_or_default())
                    })
                    .collect()
            } else {
                let models = codex::models(&environment)?;
                if machine {
                    println!("{}", serde_json::to_string_pretty(&models)?);
                    return Ok(0);
                }
                models
                    .into_iter()
                    .map(|model| {
                        let efforts = model
                            .supported_reasoning_efforts
                            .into_iter()
                            .map(|entry| entry.reasoning_effort)
                            .collect();
                        (model.model, efforts)
                    })
                    .collect()
            };
            for (model, efforts) in rows {
                let levels = if efforts.is_empty() {
                    "effort unreported".into()
                } else {
                    efforts.join("  ")
                };
                println!("{model}  {levels}");
            }
            return Ok(0);
        }
        Some("watch") => {
            let rest = &args[1..];
            let json_lines = rest.iter().any(|arg| arg == "--json");
            let ids: Vec<_> = rest.iter().filter(|arg| *arg != "--json").collect();
            ensure!(ids.len() <= 1, "usage: aed watch [SESSION] [--json]");
            return watch::run(ids.first().map(|id| id.as_str()), json_lines);
        }
        Some("sessions") => {
            let machine = matches!(&args[1..], [arg] if arg == "--json");
            ensure!(args.len() == 1 || machine, "usage: aed sessions [--json]");
            let records = store::list()?;
            if machine {
                println!("{}", serde_json::to_string_pretty(&records)?);
            } else if records.is_empty() {
                println!("No managed sessions. Start one with aed run claude or aed run codex.");
            } else {
                for record in records {
                    let tier = &record.tiers[record.deck.tier];
                    let age = store::now_unix().saturating_sub(record.updated_unix);
                    println!(
                        "{}  {}  {} / {} {:.0}%  {} ago  {}",
                        record.native_id,
                        record.host,
                        tier.model,
                        tier.efforts[record.deck.effort],
                        record.deck.charge_percent,
                        ago(age),
                        record.cwd.display()
                    );
                }
            }
            return Ok(0);
        }
        Some(arg) if !arg.starts_with('-') => bail!("unknown command; see aed --help"),
        _ => None,
    };
    let mut options = parse_options(&args, host.is_some())?;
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
            let name = match host {
                Host::Claude => "claude",
                Host::Codex => "codex",
            };
            let environment = options.environment.as_ref().expect("live environment");
            let record = store::find(name, id.as_deref(), &cwd, environment)?;
            options.lock = Some(store::Lock::acquire(name, &record.native_id)?);
            // Read the last saved deck under the lock in case its previous owner
            // closed it between selection and acquisition.
            let record = store::find(name, Some(&record.native_id), &cwd, environment)?;
            ensure!(
                record.cwd == cwd,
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
        (None, Some(_)) => bail!("--resume applies to aed run claude|codex"),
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
