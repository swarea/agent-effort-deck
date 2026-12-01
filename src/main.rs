mod claude;
mod codex;
mod engine;
mod session;
mod tui;

use anyhow::{Context, Result, bail, ensure};
use engine::{Deck, Tuning};
use serde_json::json;
use std::{
    fs::OpenOptions,
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

const HELP: &str = "\
Agent Effort Deck • Govern agent capability with a terminal pump

Usage
  aed [demo] [OPTIONS]             Open the credential-free pump
  aed demo --json [OPTIONS]        Print the initial simulation state
  aed models [claude|codex] [--json]  List a host's model catalog (default: codex)
  aed run claude [OPTIONS]         Open a new managed Claude Code session
  aed run codex [OPTIONS]          Open a new managed Codex thread

Options
  --tiers MODEL,MODEL,...  Host model tiers, in descending order
                          (Claude Code default: opus,sonnet,haiku;
                           Codex default: the host default model only)
  --cycle SECONDS         Time to drain a full tier (default: 90)
  --stroke PERCENT        Charge per stroke (default: 6)
  --grace SECONDS         Zero-charge grace period (default: 10)
  --initial PERCENT       Initial charge (default: 100)
  --events PATH           Write a new local JSON Lines file of resource and host events
  --reduced-motion        Remove the pump stroke animation
  --no-mouse              Use keyboard controls and keep terminal mouse selection
  -h, --help              Show help
  -V, --version           Show version

Space pumps. Enter opens the agent prompt. Tab switches between pump and response.
";

enum Host {
    Claude,
    Codex,
}

#[derive(Default)]
struct Options {
    tuning: Tuning,
    tiers: Vec<String>,
    events: Option<PathBuf>,
    reduced_motion: bool,
    no_mouse: bool,
    json: bool,
}

fn parse_options(args: &[String], live: bool) -> Result<Options> {
    let mut options = Options::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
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
            "--no-mouse" => options.no_mouse = true,
            "--cycle" => options.tuning.cycle_seconds = number(value()?)?,
            "--stroke" => options.tuning.stroke_percent = number(value()?)?,
            "--grace" => options.tuning.grace_seconds = number(value()?)?,
            "--initial" => options.tuning.initial_percent = number(value()?)?,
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
            _ => bail!("unknown option {arg}; see aed --help"),
        }
    }
    options.tuning.validate()?;
    ensure!(
        !(options.json && options.events.is_some()),
        "--events records an interactive session"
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
                _ => bail!("usage: aed run claude|codex [OPTIONS]"),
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
            let machine = matches!(args.as_slice(), [arg] if arg == "--json");
            ensure!(
                args.is_empty() || machine,
                "usage: aed models [claude|codex] [--json]"
            );
            let rows: Vec<(String, Vec<String>)> = if claude {
                let models = claude::models()?;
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
                let models = codex::models()?;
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
                println!("{model}  {}", efforts.join("  "));
            }
            return Ok(0);
        }
        Some(arg) if !arg.starts_with('-') => bail!("unknown command; see aed --help"),
        _ => None,
    };
    let options = parse_options(&args, host.is_some())?;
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
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "interactive AED requires a terminal; try aed demo --json"
    );
    let mut signals = tui::Signals::new()?;
    let (deck, agent): (Deck, Option<Box<dyn session::Agent>>) = match host {
        Some(Host::Claude) => {
            let (agent, deck) = claude::Live::start(&options.tiers, options.tuning)?;
            (deck, Some(Box::new(agent)))
        }
        Some(Host::Codex) => {
            let (agent, deck) = codex::Live::start(&options.tiers, options.tuning)?;
            (deck, Some(Box::new(agent)))
        }
        None => (Deck::demo(options.tuning)?, None),
    };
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
    tui::run(deck, agent, options, log, &mut signals)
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
