//! Drawn mechanisms: a small picture of each instrument's working parts.
//!
//! Every drawing reads the instrument's own state and changes nothing. The
//! flywheel turns at its simulated angle, the clockwork's balance swings
//! only while the governor releases, flames follow the stove's output and
//! the pump's piston follows the last stroke. With reduced motion each
//! drawing shows its state without movement.

use crate::{
    instrument::{
        EMBER_PERCENT, EMBERS_BELOW, FIREBOX_PERCENT, Instrument, LOG_PERCENT, PUMP_REFILL_SECONDS,
        Valve,
    },
    tui::{Line, Tone},
};
use std::f64::consts::TAU;

/// Rows a drawing occupies at its small scale.
pub const ROWS: usize = 3;
/// Columns a large drawing needs beside its gauge, readouts included.
pub const LARGE_WIDTH: usize = 44;
/// Columns a drawing needs, readouts included, to be worth showing.
pub const MIN_WIDTH: usize = 30;

/// What a drawing may know besides the instrument.
pub struct Scene {
    /// Seconds on a steady clock, for movement that has no state of its own.
    pub clock: f64,
    pub motion: bool,
    /// Seconds since a stroke was accepted from any pane.
    pub since_stroke: Option<f64>,
    /// The deck's current drain, in points per second.
    pub drain_per_second: f64,
    /// A pointer is held on the instrument's drive.
    pub contact: bool,
    /// The pump's handle is held down by a key or a pointer, where the
    /// terminal reports releases.
    pub held: bool,
}

/// Unicode Braille cells as a grid of dots, two across and four down per
/// cell. Terminal cells are about twice as tall as wide, so dots are close
/// to square and circles stay round.
struct Canvas {
    columns: usize,
    rows: usize,
    cells: Vec<u8>,
}

impl Canvas {
    fn new(columns: usize, rows: usize) -> Self {
        Self {
            columns,
            rows,
            cells: vec![0; columns * rows],
        }
    }

    fn set(&mut self, x: f64, y: f64) {
        let (x, y) = (x.round(), y.round());
        if x < 0.0 || y < 0.0 {
            return;
        }
        let (x, y) = (x as usize, y as usize);
        if x >= self.columns * 2 || y >= self.rows * 4 {
            return;
        }
        const BITS: [[u8; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];
        self.cells[(y / 4) * self.columns + x / 2] |= BITS[x % 2][y % 4];
    }

    fn line(&mut self, (x0, y0): (f64, f64), (x1, y1): (f64, f64)) {
        let steps = ((x1 - x0).abs().max((y1 - y0).abs()) * 2.0).ceil().max(1.0) as usize;
        for step in 0..=steps {
            let t = step as f64 / steps as f64;
            self.set(x0 + (x1 - x0) * t, y0 + (y1 - y0) * t);
        }
    }

    fn circle(&mut self, (cx, cy): (f64, f64), radius: f64) {
        let steps = (radius * 10.0).ceil() as usize;
        for step in 0..steps {
            let angle = TAU * step as f64 / steps as f64;
            self.set(cx + radius * angle.cos(), cy + radius * angle.sin());
        }
    }

    /// One row of cells; blank cells are spaces, so fonts that draw the
    /// empty Braille pattern visibly still show nothing.
    fn row(&self, row: usize) -> String {
        self.cells[row * self.columns..(row + 1) * self.columns]
            .iter()
            .map(|&bits| {
                if bits == 0 {
                    ' '
                } else {
                    char::from_u32(0x2800 + u32::from(bits)).unwrap_or(' ')
                }
            })
            .collect()
    }
}

/// A repeatable flicker in [0, 1) for a column at a moment.
fn flicker(column: usize, clock: f64) -> f64 {
    let tick = (clock * 9.0).floor() as u64;
    let mut hash = (column as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ tick;
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    hash ^= hash >> 32;
    (hash % 1000) as f64 / 1000.0
}

fn bar(share: f64, cells: usize) -> (String, String) {
    let filled = (share.clamp(0.0, 1.0) * cells as f64).round() as usize;
    ("▮".repeat(filled), "·".repeat(cells - filled))
}

/// The drawing beside its readouts, which sit centred on its rows.
fn compose(picture: Vec<(Tone, String)>, readouts: Vec<Line>) -> Vec<Line> {
    let offset = picture.len().saturating_sub(readouts.len()) / 2;
    let mut readouts = readouts.into_iter();
    picture
        .into_iter()
        .enumerate()
        .map(|(row, (tone, drawing))| {
            let mut line = Line::new(tone, drawing);
            line.add(Tone::Plain, "  ");
            if row >= offset
                && let Some(readout) = readouts.next()
            {
                line.append(readout);
            }
            line
        })
        .collect()
}

fn flywheel(
    speed: f64,
    turn: f64,
    (output, stored, gain): (f64, f64, Option<f64>),
    scene: &Scene,
    scale: usize,
) -> Vec<Line> {
    let s = scale as f64;
    let mut rotor = Canvas::new(6 * scale, 3 * scale);
    let centre = (6.0 * s - 0.5, 6.0 * s - 0.5);
    rotor.circle(centre, 5.3 * s);
    let angle = if scene.motion { turn * TAU } else { 0.0 };
    for spoke in 0..3 {
        let angle = angle + spoke as f64 * TAU / 3.0;
        let (sin, cos) = angle.sin_cos();
        rotor.line(
            (centre.0 + cos * 1.2 * s, centre.1 + sin * 1.2 * s),
            (centre.0 + cos * 4.6 * s, centre.1 + sin * 4.6 * s),
        );
    }
    rotor.set(centre.0, centre.1);
    // A hand on the drive takes the rim.
    let tone = if scene.contact {
        Tone::Accent
    } else {
        Tone::Bright
    };
    let (fast, slow) = bar(speed, 10);
    let mut row0 = Line::new(Tone::Accent, fast);
    row0.add(Tone::Quiet, slow);
    row0.add(Tone::Quiet, format!(" {:>3.0}%", speed * 100.0));
    let row1 = if output > 0.005 {
        Line::new(
            outpaces(output, scene.drain_per_second),
            format!("+{output:.1}%/s"),
        )
    } else {
        Line::new(Tone::Quiet, "at rest")
    };
    // What a tap would add now: more the faster the rotor turns.
    let mut row2 = if stored > 0.5 {
        Line::new(Tone::Quiet, format!("rotor {stored:.0} · "))
    } else {
        Line::default()
    };
    if let Some(gain) = gain {
        row2.add(Tone::Accent, format!("tap +{gain:.0}"));
    }
    compose(
        (0..3 * scale).map(|row| (tone, rotor.row(row))).collect(),
        vec![row0, row1, row2],
    )
}

fn clockwork(
    (stored, load, output, gain): (f64, f64, f64, Option<f64>),
    scene: &Scene,
    scale: usize,
) -> Vec<Line> {
    let s = scale as f64;
    // The mainspring: more coils, packed tighter, the more it holds. It
    // turns with what it stores, so it creeps round while it runs down.
    let mut spring = Canvas::new(6 * scale, 3 * scale);
    let centre = (6.0 * s - 0.5, 6.0 * s - 0.5);
    let coils = 1.0 + 3.0 * load;
    let offset = -stored * 0.08;
    let steps = (coils * 60.0 * s) as usize;
    for step in 0..=steps {
        let share = step as f64 / steps as f64;
        let angle = offset + share * coils * TAU;
        let radius = (0.8 + 4.6 * share) * s;
        spring.set(
            centre.0 + radius * angle.cos(),
            centre.1 + radius * angle.sin(),
        );
    }
    // The balance swings while the governor lets the spring out.
    let running = output > 0.005;
    let mut balance = Canvas::new(2 * scale, 3 * scale);
    let swing = if running && scene.motion {
        (scene.clock * TAU / 0.8).sin() * 0.55
    } else {
        0.0
    };
    let pivot = (2.0 * s - 0.5, 0.0);
    let bob = (
        pivot.0 + 9.0 * s * swing.sin(),
        pivot.1 + 9.0 * s * swing.cos(),
    );
    balance.line(pivot, bob);
    balance.circle(bob, s);
    let tone = if running { Tone::Bright } else { Tone::Quiet };
    let picture = (0..3 * scale)
        .map(|row| {
            let mut drawing = spring.row(row);
            drawing.push(if row == 3 * scale / 2 { '─' } else { ' ' });
            drawing.push_str(&balance.row(row));
            (tone, drawing)
        })
        .collect();
    let mut row0 = if stored > 0.05 {
        let mut line = Line::new(Tone::Accent, format!("{stored:.0}"));
        line.add(Tone::Quiet, " wound · ");
        line
    } else {
        Line::new(Tone::Quiet, "unwound · ")
    };
    // The spring resists: each turn stores less than the last.
    match gain {
        Some(gain) => row0.add(Tone::Accent, format!("turn +{gain:.0}")),
        None => row0.add(Tone::Quiet, "fully wound"),
    }
    let row1 = if running {
        Line::new(
            outpaces(output, scene.drain_per_second),
            format!("+{output:.1}%/s governed"),
        )
    } else {
        Line::default()
    };
    let row2 = if running && stored > 0.05 {
        Line::new(Tone::Quiet, format!("runs {:.0}s", stored / output))
    } else {
        Line::default()
    };
    compose(picture, vec![row0, row1, row2])
}

fn stove(
    fuel: f64,
    kindling: &[f64],
    burn_seconds: f64,
    damper_open: bool,
    output: f64,
    scene: &Scene,
    scale: usize,
) -> Vec<Line> {
    let logs = fuel / LOG_PERCENT;
    // Below the embers there is nothing left alight.
    let burning = if fuel > EMBER_PERCENT {
        logs.ceil() as usize
    } else {
        0
    };
    // Flames over the logs that burn, as tall as the fire is hot. A whole
    // log burning with the damper shut is a steady, middling flame.
    let steady = LOG_PERCENT / burn_seconds;
    let heat = (output / (steady * 2.0)).clamp(0.0, 1.0);
    // Each slot is four cells per scale, the log in the middle.
    let mut flames = Canvas::new(12 * scale, 2 * scale);
    let tallest = 8.0 * scale as f64;
    for slot in 0..burning.min(3) {
        for x in slot * 8 * scale + 2..(slot + 1) * 8 * scale - 2 {
            let mut height = heat * tallest;
            if scene.motion {
                height *= 0.6 + 0.4 * flicker(x, scene.clock);
            }
            if height < 0.5 && heat > 0.0 {
                height = 1.0;
            }
            for dot in 0..height.round() as usize {
                flames.set(x as f64, tallest - 1.0 - dot as f64);
            }
        }
    }
    let mut firebox = Line::default();
    for slot in 0..3 {
        let share = (logs - slot as f64).clamp(0.0, 1.0);
        firebox.add(Tone::Quiet, "▐");
        if slot < burning && fuel - slot as f64 * LOG_PERCENT <= EMBERS_BELOW {
            // What is left of a log glows low in the grate.
            firebox.add(Tone::Accent, "·".repeat(4 * scale - 2));
        } else if slot < burning {
            let glyph = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"]
                [((share * 8.0).ceil() as usize).clamp(1, 8) - 1];
            firebox.add(Tone::Accent, glyph.repeat(4 * scale - 2));
        } else if slot < burning + kindling.len() {
            firebox.add(Tone::Quiet, "▒".repeat(4 * scale - 2));
        } else {
            firebox.add(Tone::Quiet, " ".repeat(4 * scale - 2));
        }
        firebox.add(Tone::Quiet, "▌");
    }
    // Air drawn in under an open damper.
    firebox.add(
        Tone::Quiet,
        if damper_open && burning > 0 {
            "≋"
        } else {
            " "
        },
    );
    let stored = fuel + kindling.len() as f64 * LOG_PERCENT;
    // A fire burned down to embers still lights a new log in a second.
    let row0 = if fuel > EMBER_PERCENT && fuel <= EMBERS_BELOW {
        Line::new(Tone::Accent, "embers")
    } else if output > 0.005 {
        Line::new(
            outpaces(output, scene.drain_per_second),
            format!("+{output:.1}%/s"),
        )
    } else {
        Line::new(Tone::Quiet, "cold")
    };
    let row1 = if stored > 0.05 {
        let mut line = Line::new(Tone::Accent, format!("{stored:.0}"));
        line.add(Tone::Quiet, format!(" / {FIREBOX_PERCENT:.0} fuel"));
        line
    } else {
        Line::new(Tone::Quiet, "empty")
    };
    let row2 = match kindling.iter().copied().reduce(f64::min) {
        Some(wait) => Line::new(Tone::Quiet, format!("catching {:.0}s", wait.ceil())),
        None => Line::default(),
    };
    let mut picture: Vec<(Tone, String)> = (0..2 * scale)
        .map(|row| (Tone::Accent, flames.row(row)))
        .collect();
    picture.push((Tone::Plain, String::new()));
    let mut rows = compose(picture, vec![row0, row1, row2]);
    let mut bottom = firebox;
    bottom.add(Tone::Plain, " ");
    bottom.append(rows.pop().unwrap_or_default());
    rows.push(bottom);
    rows
}

fn pump(stroke_percent: f64, chamber_fill: f64, scene: &Scene, scale: usize) -> Vec<Line> {
    // The piston is driven in by a stroke and stays in while the handle is
    // held; released, it springs back over a third of a second.
    let pressed = match scene.since_stroke {
        _ if scene.held => 1.0,
        Some(since) if scene.motion => (1.0 - since / 0.35).max(0.0),
        Some(since) if since < 0.165 => 1.0,
        _ => 0.0,
    };
    let (rod, chamber) = (3 * scale, 8 * scale);
    let travel = (pressed * (chamber - 2) as f64).round() as usize;
    let mut middle = Line::default();
    middle.add(Tone::Bright, format!("{}╋", " ".repeat(travel)));
    middle.add(Tone::Bright, "━".repeat(rod));
    middle.add(Tone::Bright, "█");
    // The chamber behind the piston fills again after each stroke.
    let room = chamber - 1 - travel;
    let fluid = ((chamber_fill * room as f64).round() as usize).min(room);
    middle.add(Tone::Quiet, "░".repeat(room - fluid));
    middle.add(Tone::Charge, "▓".repeat(fluid));
    middle.add(Tone::Quiet, "┣");
    middle.add(
        if pressed > 0.2 {
            Tone::Charge
        } else {
            Tone::Quiet
        },
        "━▶",
    );
    let wall = |left, right| format!("{}{left}{}{right}", " ".repeat(rod), "─".repeat(chamber));
    let roof = wall('╭', '╮');
    let floor = wall('╰', '╯');
    let row0 = if chamber_fill < 0.995 {
        Line::new(
            Tone::Quiet,
            format!("refill +{:.1}", stroke_percent * chamber_fill),
        )
    } else {
        Line::new(Tone::Quiet, format!("+{stroke_percent:.0} a stroke"))
    };
    // How long one stroke holds the deck at the current drain, and how much
    // of that has passed: an estimate that changes with the drain.
    let (row1, row2) = match (scene.since_stroke, scene.drain_per_second) {
        (since, drain) if drain > 0.0 => {
            let holds = stroke_percent / drain;
            let elapsed = since.map_or(1.0, |since| since / holds);
            let (spent, left) = bar(elapsed, 5);
            let mut line = Line::new(Tone::Quiet, "pace ");
            line.add(
                if elapsed >= 1.0 {
                    Tone::Accent
                } else {
                    Tone::Plain
                },
                spent,
            );
            line.add(Tone::Quiet, left);
            (line, Line::new(Tone::Quiet, format!("stroke ~{holds:.0}s")))
        }
        _ => (Line::default(), Line::default()),
    };
    let mut rows = vec![
        Line::new(Tone::Quiet, roof),
        middle,
        Line::new(Tone::Quiet, floor),
    ];
    for (line, readout) in rows.iter_mut().zip([row0, row1, row2]) {
        let pad = (rod + chamber + 5).saturating_sub(line.width());
        line.add(Tone::Plain, " ".repeat(pad));
        line.append(readout);
    }
    rows
}

/// The instrument's working parts: `ROWS` lines at scale 1, larger at 2.
pub fn draw(instrument: &Instrument, scene: &Scene, scale: usize) -> Vec<Line> {
    match instrument {
        Instrument::Pump {
            stroke_percent,
            chamber,
        } => pump(*stroke_percent, *chamber, scene, scale),
        Instrument::Stove {
            fuel_percent,
            kindling,
            burn_seconds,
            damper_open,
            output_per_second,
        } => stove(
            *fuel_percent,
            kindling,
            *burn_seconds,
            *damper_open,
            *output_per_second,
            scene,
            scale,
        ),
        Instrument::Clockwork {
            stored_percent,
            output_per_second,
            ..
        } => clockwork(
            (
                *stored_percent,
                instrument.load(),
                *output_per_second,
                instrument.next_gain(),
            ),
            scene,
            scale,
        ),
        Instrument::Flywheel {
            speed,
            turn,
            output_per_second,
            ..
        } => flywheel(
            *speed,
            *turn,
            (
                *output_per_second,
                instrument.stored_percent(),
                instrument.next_gain(),
            ),
            scene,
            scale,
        ),
        Instrument::Pendulum {
            amplitude,
            phase,
            output_per_second,
            ..
        } => pendulum(
            *amplitude,
            *phase,
            (*output_per_second, instrument.next_gain()),
            scene,
            scale,
        ),
        Instrument::Accumulator {
            stored_percent,
            leak_seconds,
            output_per_second,
            ..
        } => accumulator(
            (*stored_percent, instrument.load(), *leak_seconds),
            instrument.valve().expect("accumulator valve"),
            *output_per_second,
            instrument.next_gain(),
            scene,
            scale,
        ),
    }
}

/// The bob hangs from its pivot. With reduced motion it stays centered
/// and the timing readout still tells the operator what a push would do.
fn pendulum(
    amplitude: f64,
    phase: f64,
    (output, gain): (f64, Option<f64>),
    scene: &Scene,
    scale: usize,
) -> Vec<Line> {
    let s = scale as f64;
    let mut frame = Canvas::new(6 * scale, 3 * scale);
    let pivot = (6.0 * s - 0.5, 0.5);
    let length = 9.0 * s;
    // The widest swing reaches about 50 degrees either side.
    let angle = if scene.motion {
        0.87 * amplitude * (phase * TAU).sin()
    } else {
        0.0
    };
    let bob = (
        pivot.0 + angle.sin() * length,
        pivot.1 + angle.cos() * length,
    );
    frame.line(pivot, bob);
    frame.circle(bob, 1.2 * s);
    frame.line((pivot.0 - 2.0 * s, pivot.1), (pivot.0 + 2.0 * s, pivot.1));
    frame.set(bob.0, bob.1);
    let (wide, narrow) = bar(amplitude, 10);
    let mut row0 = Line::new(Tone::Accent, wide);
    row0.add(Tone::Quiet, narrow);
    row0.add(Tone::Quiet, format!(" {:>3.0}%", amplitude * 100.0));
    let row1 = if output > 0.005 {
        Line::new(
            outpaces(output, scene.drain_per_second),
            format!("+{output:.1}%/s"),
        )
    } else {
        Line::new(Tone::Quiet, "at rest")
    };
    // What a push would do now: the operator's timing, read every frame.
    let row2 = match gain {
        Some(gain) if gain >= 0.5 => Line::new(Tone::Accent, format!("push now +{gain:.0}")),
        Some(gain) if gain <= -0.5 => Line::new(Tone::Warning, format!("push now −{:.0}", -gain)),
        Some(_) => Line::new(Tone::Quiet, "push now ±0"),
        None => Line::new(Tone::Quiet, "widest swing"),
    };
    compose(
        (0..3 * scale)
            .map(|row| (Tone::Bright, frame.row(row)))
            .collect(),
        vec![row0, row1, row2],
    )
}

/// How an output rate is shown: bright while it outpaces the drain and
/// so lifts the deck, plain while it only slows the fall.
pub fn outpaces(output: f64, drain_per_second: f64) -> Tone {
    if output > drain_per_second && output > 0.005 {
        Tone::Charge
    } else {
        Tone::Plain
    }
}

/// A tank with its pressure, the valve and what leaves through it.
fn accumulator(
    (stored_percent, load, leak_seconds): (f64, f64, f64),
    valve: Valve,
    output_per_second: f64,
    next_gain: Option<f64>,
    scene: &Scene,
    scale: usize,
) -> Vec<Line> {
    let inside = 10 * scale;
    let filled = ((load * inside as f64).round() as usize).min(inside);
    let flowing = valve != Valve::Shut && output_per_second > 0.005;
    let mut middle = Line::new(Tone::Quiet, "│");
    middle.add(Tone::Accent, "▓".repeat(filled));
    middle.add(Tone::Quiet, format!("{}├─", "░".repeat(inside - filled)));
    middle.add(
        if valve != Valve::Shut {
            Tone::Bright
        } else {
            Tone::Quiet
        },
        match valve {
            Valve::Shut => "⊗",
            Valve::Open => "○",
            Valve::Metered => "◐",
        },
    );
    middle.add(Tone::Quiet, "─");
    middle.add(
        if flowing { Tone::Charge } else { Tone::Quiet },
        if flowing { "━▶" } else { "  " },
    );
    let row0 = match next_gain {
        Some(gain) => Line::new(Tone::Quiet, format!("stroke +{gain:.0}")),
        None => Line::new(Tone::Accent, "tank full"),
    };
    let row1 = Line::new(Tone::Quiet, format!("{stored_percent:.0} held"));
    let row2 = if flowing {
        Line::new(
            outpaces(output_per_second, scene.drain_per_second),
            format!("out {output_per_second:.1}/s"),
        )
    } else if valve != Valve::Shut {
        Line::new(Tone::Quiet, valve.label())
    } else if stored_percent > 0.05 {
        Line::new(
            Tone::Quiet,
            format!("leak {:.1}/s", stored_percent / leak_seconds),
        )
    } else {
        Line::new(Tone::Quiet, "shut")
    };
    let mut rows = vec![Line::new(Tone::Quiet, format!("╭{}╮", "─".repeat(inside)))];
    let tank_side = || {
        let mut line = Line::new(Tone::Quiet, "│");
        line.add(Tone::Accent, "▓".repeat(filled));
        line.add(Tone::Quiet, format!("{}│", "░".repeat(inside - filled)));
        line
    };
    if scale == 2 {
        rows.push(tank_side());
    }
    rows.push(middle);
    if scale == 2 {
        rows.push(tank_side());
    }
    rows.push(Line::new(Tone::Quiet, format!("╰{}╯", "─".repeat(inside))));
    let first = (rows.len() - 3) / 2;
    for (line, readout) in rows[first..].iter_mut().zip([row0, row1, row2]) {
        let pad = (inside + 9).saturating_sub(line.width());
        line.add(Tone::Plain, " ".repeat(pad));
        line.append(readout);
    }
    rows
}

/// How often a drawing in motion needs a new frame, in milliseconds.
pub fn frame_interval(instrument: &Instrument, scene: &Scene) -> Option<u64> {
    match instrument {
        // The timing cue is a reading even with motion turned off.
        Instrument::Pendulum { amplitude, .. } => (*amplitude > 0.01).then_some(40),
        _ if !scene.motion => None,
        Instrument::Pump { .. } => scene
            .since_stroke
            .is_some_and(|since| since < PUMP_REFILL_SECONDS + 0.1)
            .then_some(40),
        Instrument::Flywheel { speed, .. } => (*speed > 0.02).then_some(40),
        Instrument::Stove {
            output_per_second, ..
        }
        | Instrument::Clockwork {
            output_per_second, ..
        }
        | Instrument::Accumulator {
            output_per_second, ..
        } => (*output_per_second > 0.005).then_some(100),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{engine::Tuning, instrument::Kind};

    fn scene() -> Scene {
        Scene {
            clock: 3.2,
            motion: true,
            since_stroke: Some(0.1),
            drain_per_second: 100.0 / 90.0,
            contact: false,
            held: false,
        }
    }

    #[test]
    fn an_output_rate_is_bright_only_while_it_lifts_the_deck() {
        // A wound clockwork's governor runs below the working drain and
        // above the idle drain.
        let mut clockwork = Instrument::new(Kind::Clockwork, Tuning::default());
        let mut deck = crate::engine::Deck::demo(Tuning::default()).unwrap();
        for _ in 0..5 {
            clockwork.actuate(&mut deck);
        }
        clockwork.release(std::time::Duration::from_secs(1));
        let tone = |drain_per_second: f64| {
            let scene = Scene {
                drain_per_second,
                ..scene()
            };
            draw(&clockwork, &scene, 1)
                .iter()
                .flat_map(|line| line.spans().iter())
                .find(|(_, text)| text.contains("governed"))
                .map(|(tone, _)| *tone)
        };
        assert!(tone(100.0 / 90.0) == Some(Tone::Plain));
        assert!(tone(0.25 * 100.0 / 90.0) == Some(Tone::Charge));
    }

    #[test]
    fn every_drawing_has_its_rows_and_stays_narrow() {
        for kind in [
            Kind::Pump,
            Kind::Stove,
            Kind::Clockwork,
            Kind::Flywheel,
            Kind::Accumulator,
            Kind::Pendulum,
        ] {
            let mut instrument = Instrument::new(kind, Tuning::default());
            // A swinging pendulum reaches its widest drawing.
            for _ in 0..5 {
                instrument.actuate(&mut crate::engine::Deck::demo(Tuning::default()).unwrap());
                instrument.release(std::time::Duration::from_secs_f64(0.5));
            }
            let lines = draw(&instrument, &scene(), 1);
            assert_eq!(lines.len(), ROWS);
            for line in &lines {
                assert!(line.width() <= MIN_WIDTH, "{kind:?} {}", line.width());
            }
            let large = draw(&instrument, &scene(), 2);
            assert!(large.len() >= ROWS && large.len() <= 2 * ROWS, "{kind:?}");
            for line in &large {
                assert!(line.width() <= LARGE_WIDTH, "{kind:?} {}", line.width());
            }
        }
    }

    #[test]
    fn braille_dots_land_in_their_cells() {
        let mut canvas = Canvas::new(2, 1);
        canvas.set(0.0, 0.0);
        canvas.set(3.0, 3.0);
        assert_eq!(canvas.row(0), "\u{2801}\u{2880}");
        canvas.set(9.0, 9.0);
        canvas.set(-1.0, 0.0);
        assert_eq!(canvas.row(0), "\u{2801}\u{2880}");
    }
}
