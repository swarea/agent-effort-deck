//! A read-only view of a managed session, for another pane or a script.
//!
//! It reads the session record and its lock file. It has no channel to the
//! session, so watching never changes the deck or the agent.

use crate::store::{self, Record};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Write},
    thread,
    time::Duration,
};

pub fn find(id: Option<&str>) -> Result<Record> {
    if let Some((host, id)) = id.and_then(|id| id.split_once(':')) {
        return store::read(host, id)?
            .with_context(|| format!("no managed session {host}:{id}; see aed sessions"));
    }
    let records = store::list()?;
    if let Some(id) = id {
        let mut matches = records.into_iter().filter(|record| record.native_id == id);
        let record = matches
            .next()
            .with_context(|| format!("no managed session {id}; see aed sessions"))?;
        ensure!(
            matches.next().is_none(),
            "session ID is ambiguous; use HOST:{id} from aed sessions"
        );
        return Ok(record);
    }

    let cwd = std::env::current_dir()?;
    let environments = [
        crate::Host::Claude,
        crate::Host::Codex,
        crate::Host::Pi,
        crate::Host::OpenCode,
        crate::Host::Copilot,
    ]
    .map(|host| Ok((host.name(), host.environment(None)?)))
    .into_iter()
    .collect::<Result<Vec<_>>>()?;
    let mut candidates: Vec<_> = records
        .into_iter()
        .filter(|record| {
            let environment = environments
                .iter()
                .find(|(name, _)| *name == record.host)
                .map(|(_, environment)| environment);
            record.cwd == cwd && environment.is_some() && record.environment.as_ref() == environment
        })
        .collect();
    let mut active = candidates
        .iter()
        .filter(|record| store::holder(&record.host, &record.native_id).is_some());
    if let Some(open) = active.next() {
        ensure!(
            active.next().is_none(),
            "more than one managed session is open here; choose HOST:ID from aed sessions"
        );
        return Ok(open.clone());
    }
    if candidates.is_empty() {
        bail!(
            "no managed session in the current directory and native environments; choose HOST:ID from aed sessions"
        );
    }
    Ok(candidates.remove(0))
}

fn snapshot(record: &Record) -> Value {
    let tier = record.tiers.get(record.deck.tier);
    json!({
        "host": record.host,
        "native_id": record.native_id,
        "open_in_process": store::holder(&record.host, &record.native_id),
        "updated_unix": record.updated_unix,
        "target": tier.map(|tier| json!({
            "model": tier.model,
            "effort": tier.efforts.get(record.deck.effort),
        })),
        "deck": record.deck,
        "instrument": record.instrument,
        "instrument_stored_percent": record.instrument_state.as_ref().map(|state| state.stored_percent()),
        "live": record.live,
    })
}

fn render(view: &Value) -> Vec<String> {
    let text = |value: &Value| value.as_str().unwrap_or("?").to_owned();
    let target = &view["target"];
    let deck = &view["deck"];
    let condition = text(&deck["condition"]["phase"]);
    let mut lines = vec![
        format!(
            "{}:{} · read-only",
            text(&view["host"]),
            text(&view["native_id"])
        ),
        format!(
            "TARGET  {} / {}   {:.0}%  {condition}",
            text(&target["model"]),
            text(&target["effort"]),
            deck["charge_percent"].as_f64().unwrap_or(0.0)
        ),
    ];
    let host = &view["live"]["host"];
    if host.is_object() {
        let mut line = format!(
            "HOST    {} / {}",
            text(&host["confirmed"]["model"]),
            text(&host["confirmed"]["effort"])
        );
        if host["pending"] == true {
            line.push_str(" · pending");
        }
        if let Some(model) = host["observed_model"].as_str() {
            line.push_str(&format!(" · served by {model}"));
        }
        line.push_str(&format!(" · {}", text(&host["activity"])));
        lines.push(line);
    }
    let instrument = text(&view["instrument"]).to_uppercase();
    lines.push(match view["instrument_stored_percent"].as_f64() {
        Some(stored) if stored > 0.05 => format!("{instrument}  {stored:.0} stored"),
        _ => instrument,
    });
    let request = &view["live"]["resource_request"];
    if request.is_object() {
        lines.push(format!(
            "REQUEST {} · {}s · {}",
            text(&request["capability"]),
            request["age_seconds"].as_u64().unwrap_or(0),
            text(&request["status"])
        ));
    }
    let age = store::now_unix().saturating_sub(view["updated_unix"].as_u64().unwrap_or(0));
    lines.push(match view["open_in_process"].as_u64() {
        Some(pid) => format!("open in AED (process {pid}) · saved {age}s ago · Ctrl+C stops"),
        None => format!("closed · saved {age}s ago · Ctrl+C stops"),
    });
    lines
}

pub fn run(id: Option<&str>, json_lines: bool, once: bool) -> Result<i32> {
    let mut record = find(id)?;
    let mut last = Value::Null;
    let mut out = io::stdout();
    loop {
        let view = snapshot(&record);
        if json_lines {
            if view != last {
                // The age changes every second; a JSON line is written only on change.
                writeln!(out, "{view}")?;
                out.flush()?;
            }
        } else {
            let lines = render(&view);
            // Redraw in place without taking over the terminal.
            if out.is_terminal() {
                write!(out, "\x1b[H\x1b[J")?;
            }
            for line in lines {
                let line: String = line.chars().filter(|ch| !ch.is_control()).collect();
                writeln!(out, "{line}")?;
            }
            out.flush()?;
        }
        if once {
            return Ok(0);
        }
        last = view;
        thread::sleep(Duration::from_millis(500));
        record = store::read(&record.host, &record.native_id)?
            .context("the session record was removed")?;
    }
}
