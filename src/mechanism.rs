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
pub const LARGE_WIDTH: usize = 41;
/// Rows for a mechanism with room for a longer throw or a larger dial.
pub const LARGE_ROWS: usize = 6;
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

    fn line(&mut self, from: (f64, f64), to: (f64, f64)) {
        let dx = to.0 - from.0;
        let dy = to.1 - from.1;
        let steps = (dx.hypot(dy) * 2.0).ceil().max(1.0) as usize;
        for step in 0..=steps {
            let t = step as f64 / steps as f64;
            self.set(from.0 + dx * t, from.1 + dy * t);
        }
    }

    fn ellipse(&mut self, (x, y): (f64, f64), (rx, ry): (f64, f64)) {
        let steps = (TAU * rx.max(ry) * 2.0).ceil() as usize;
        for step in 0..steps {
            let (sin, cos) = (TAU * step as f64 / steps as f64).sin_cos();
            self.set(x + rx * cos, y + ry * sin);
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
fn compose_lines(picture: Vec<Line>, readouts: Vec<Line>) -> Vec<Line> {
    let offset = picture.len().saturating_sub(readouts.len()) / 2;
    let mut readouts = readouts.into_iter();
    picture
        .into_iter()
        .enumerate()
        .map(|(row, mut line)| {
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
    let tall = scale == 2;
    let (columns, rows) = if tall { (13, LARGE_ROWS) } else { (7, ROWS) };
    // Put the axle inside a cell. A radius of five dots fits the small
    // rim with room for its spokes at every angle.
    let centre = if tall { (11.0, 11.0) } else { (6.0, 6.0) };
    let radius = if tall { 10.5 } else { 5.0 };
    let mut face = Canvas::new(columns, rows);
    face.ellipse(centre, (radius, radius));
    let angle = if scene.motion { turn * TAU } else { 0.0 };
    let axle = if tall { 1.8 } else { 0.7 };
    for index in 0..3 {
        let (sin, cos) = (angle + index as f64 * TAU / 3.0).sin_cos();
        face.line(
            (centre.0 + axle * cos, centre.1 + axle * sin),
            (centre.0 + radius * cos, centre.1 + radius * sin),
        );
    }
    face.ellipse(centre, (axle, axle));
    let mut rim = Canvas::new(columns, rows);
    if tall {
        // Only the exposed side of the rear rim is visible from this angle.
        for step in 0..=48 {
            let angle = (step as f64 / 48.0 - 0.5) * std::f64::consts::PI;
            let (sin, cos) = angle.sin_cos();
            rim.set(centre.0 + 3.0 + radius * cos, centre.1 + 0.5 + radius * sin);
        }
    }
    let ink = if scene.contact {
        Tone::Accent
    } else {
        Tone::Bright
    };
    let rotor = (0..rows)
        .map(|row| {
            let mut line = Line::default();
            let front = face.row(row);
            let back = rim.row(row);
            // Contiguous spans cost less to print on each turn of the wheel.
            let edge = front.trim_end().chars().count();
            line.add(ink, front.chars().take(edge).collect::<String>());
            line.add(Tone::Quiet, back.chars().skip(edge).collect::<String>());
            line
        })
        .collect();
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
    compose_lines(rotor, vec![row0, row1, row2])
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
    let swing = if running && scene.motion {
        (scene.clock * TAU / 0.8).sin() * 0.55
    } else {
        0.0
    };
    let tone = if running { Tone::Bright } else { Tone::Quiet };
    let mut balance = Canvas::new(5 * scale, 3 * scale);
    let axle = (4.0 * s, 6.0 * s - 0.5);
    let (sin, cos) = swing.sin_cos();
    let end = (3.5 * s * cos, 3.5 * s * sin);
    balance.line(
        (axle.0 - end.0, axle.1 - end.1),
        (axle.0 + end.0, axle.1 + end.1),
    );
    balance.ellipse(axle, (2.8 * s, 2.8 * s));
    balance.set(axle.0, axle.1);
    let picture = (0..3 * scale)
        .map(|row| {
            let centre = row == (3 * scale - 1) / 2;
            let mut line = Line::new(Tone::Quiet, if centre { "╞═" } else { "  " });
            line.add(tone, spring.row(row));
            line.add(Tone::Quiet, if centre { "─" } else { " " });
            line.add(
                if running { Tone::Accent } else { Tone::Quiet },
                balance.row(row),
            );
            line
        })
        .collect();
    let mut row0 = if stored > 0.05 {
        let mut line = Line::new(Tone::Accent, format!("{stored:.0}"));
        line.add(Tone::Quiet, " · ");
        line
    } else {
        Line::default()
    };
    // The spring resists: each turn stores less than the last.
    match gain {
        Some(gain) => row0.add(Tone::Accent, format!("turn +{gain:.0}")),
        None => row0.add(Tone::Quiet, "full"),
    }
    let row1 = if running {
        Line::new(
            outpaces(output, scene.drain_per_second),
            format!("+{output:.1}%/s"),
        )
    } else {
        Line::default()
    };
    let row2 = if running && stored > 0.05 {
        Line::new(Tone::Quiet, format!("runs {:.0}s", stored / output))
    } else {
        Line::default()
    };
    compose_lines(picture, vec![row0, row1, row2])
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
    let height = if scale == 2 { LARGE_ROWS } else { ROWS };
    let slot_width = if scale == 2 { 6 } else { 3 };
    let inside = slot_width * 3;
    let flame_rows = height - 2;
    let base = (flame_rows * 4 - 1) as f64;
    let mut flames = Canvas::new(inside, flame_rows);
    for slot in 0..burning.min(3) {
        let centre = (slot * slot_width * 2 + slot_width) as f64 - 0.5;
        let share = (logs - slot as f64).clamp(0.0, 1.0);
        if fuel - slot as f64 * LOG_PERCENT <= EMBERS_BELOW {
            flames.set(centre - 1.0, base);
            flames.set(centre + 1.0, base);
            continue;
        }

        let variation = if scene.motion {
            flicker(slot, scene.clock)
        } else {
            0.5
        };
        let peak = (base * heat * (0.72 + 0.28 * variation) * share.sqrt()).max(1.0);
        let lean = if damper_open { 1.4 } else { variation - 0.5 };
        for step in 0..=(peak * 4.0).ceil() as usize {
            let rise = step as f64 / (peak * 4.0).ceil();
            let x = centre + lean * rise * rise;
            let edge = (slot_width as f64 * 0.49) * (1.0 - rise).sqrt();
            let y = base - peak * rise;
            flames.set(x - edge, y);
            flames.set(x + edge * 0.7, y);
        }
    }
    let mut picture = vec![Line::new(
        Tone::Quiet,
        format!("╭{}╮  ", "─".repeat(inside)),
    )];
    for row in 0..flame_rows {
        let mut line = Line::new(Tone::Quiet, "│");
        let fire = flames.row(row);
        for slot in 0..3 {
            if row + 1 == flame_rows && slot >= burning && slot < burning + kindling.len() {
                let log = if slot_width == 3 {
                    "┄┄ "
                } else {
                    " ┄┄┄┄ "
                };
                line.add(Tone::Quiet, log);
            } else {
                let part: String = fire
                    .chars()
                    .skip(slot * slot_width)
                    .take(slot_width)
                    .collect();
                line.add(Tone::Accent, part);
            }
        }
        line.add(Tone::Quiet, "│");
        line.add(
            Tone::Quiet,
            if row + 1 == flame_rows {
                if damper_open { "╱←" } else { "┤ " }
            } else {
                "  "
            },
        );
        picture.push(line);
    }
    let mut grate = Line::new(Tone::Quiet, "╰");
    for slot in 0..3 {
        let share = (logs - slot as f64).clamp(0.0, 1.0);
        let hot = (share * slot_width as f64).ceil() as usize;
        grate.add(Tone::Accent, "═".repeat(hot));
        grate.add(Tone::Quiet, "─".repeat(slot_width - hot));
    }
    grate.add(Tone::Quiet, "╯  ");
    picture.push(grate);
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
    compose_lines(picture, vec![row0, row1, row2])
}

fn pump(stroke_percent: f64, chamber_fill: f64, scene: &Scene, scale: usize) -> Vec<Line> {
    // The piston is driven in by a stroke and stays in while the handle is
    // held; released, it springs back over a third of a second.
    let pressed = match scene.since_stroke {
        _ if scene.held => 1.0,
        Some(since) if scene.motion => (1.0 - since / 0.35).max(0.0).powi(2),
        Some(since) if since < 0.165 => 1.0,
        _ => 0.0,
    };
    let (seal, chamber, travel) = if scale == 2 { (9, 13, 6) } else { (5, 8, 3) };
    let throw = (pressed * travel as f64).round() as usize;
    let piston = 1 + throw;
    let empty = ((1.0 - chamber_fill) * (chamber - piston) as f64).round() as usize;
    let fluid = chamber - piston - empty;
    let rim = |left, right| {
        Line::new(
            Tone::Quiet,
            format!(
                "{}{}{}{}",
                " ".repeat(seal),
                left,
                "─".repeat(chamber),
                right
            ),
        )
    };
    let mut shaft = Line::new(
        Tone::Bright,
        format!("{}╋{}", " ".repeat(throw), "━".repeat(seal - throw - 1)),
    );
    shaft.add(Tone::Quiet, "╂");
    shaft.add(Tone::Bright, format!("{}┃", "━".repeat(piston - 1)));
    shaft.add(Tone::Quiet, " ".repeat(empty));
    // The thin liquid strip leaves the glass and both seals legible.
    shaft.add(Tone::Charge, "▂".repeat(fluid));
    shaft.add(Tone::Quiet, "├─");
    shaft.add(
        if pressed > 0.2 {
            Tone::Charge
        } else {
            Tone::Quiet
        },
        if pressed > 0.2 { '▶' } else { '▷' },
    );
    let mut picture = vec![rim('╭', '╮'), shaft, rim('╰', '╯')];
    if scale == 2 {
        let wall = |rod| {
            let mut row = Line::new(Tone::Quiet, format!("{}│", " ".repeat(seal)));
            row.add(Tone::Quiet, " ".repeat(piston - 1));
            row.add(Tone::Bright, rod);
            row.add(Tone::Quiet, format!("{}│", " ".repeat(chamber - piston)));
            row
        };
        picture.insert(1, wall('│'));
        picture.insert(3, wall('│'));
        picture.push(Line::new(
            Tone::Quiet,
            format!("{}╧{}╧", " ".repeat(seal + 3), " ".repeat(chamber - 6)),
        ));
    }
    let width = seal + chamber + 4;
    for line in &mut picture {
        line.add(Tone::Plain, " ".repeat(width.saturating_sub(line.width())));
    }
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
            let duration = if holds >= 60.0 {
                format!("{:.0}m", holds / 60.0)
            } else {
                format!("{holds:.0}s")
            };
            (line, Line::new(Tone::Quiet, format!("stroke ~{duration}")))
        }
        _ => (Line::default(), Line::default()),
    };
    compose_lines(picture, vec![row0, row1, row2])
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

/// The pivot and centre mark stay put while the rod sweeps between them.
/// The space around the rod includes both extremes of the swing.
fn hanging_weight(columns: usize, scale: usize, angle: f64) -> Vec<Line> {
    let rows = ROWS * scale;
    let s = scale as f64;
    let mut canvas = Canvas::new(columns * scale, rows);
    let pivot = (columns as f64 * s - 0.5, 1.0);
    let bob = (
        pivot.0 + 8.0 * s * angle.sin(),
        pivot.1 + 8.0 * s * angle.cos(),
    );
    canvas.line((pivot.0 - 2.0 * s, pivot.1), (pivot.0 + 2.0 * s, pivot.1));
    canvas.line(pivot, bob);
    canvas.ellipse(bob, (1.4 * s, 1.4 * s));
    if scale == 2 {
        canvas.set(pivot.0, rows as f64 * 4.0 - 1.0);
    }
    (0..rows)
        .map(|row| Line::new(Tone::Bright, canvas.row(row)))
        .collect()
}

/// With reduced motion the bob stays centered and the timing readout remains live.
fn pendulum(
    amplitude: f64,
    phase: f64,
    (output, gain): (f64, Option<f64>),
    scene: &Scene,
    scale: usize,
) -> Vec<Line> {
    // The widest swing reaches about 50 degrees either side.
    let angle = if scene.motion {
        0.87 * amplitude * (phase * TAU).sin()
    } else {
        0.0
    };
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
    compose_lines(hanging_weight(9, scale, angle), vec![row0, row1, row2])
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
    let flowing = valve != Valve::Shut && output_per_second > 0.005;
    let inside = if scale == 2 { 16 } else { 9 };
    let rows = ROWS * scale;
    let window = rows - 2;
    let outlet = window.div_ceil(2) - 1;
    let level = load * window as f64;
    let mut tank = vec![Line::new(
        Tone::Quiet,
        format!("╭{}╮     ", "─".repeat(inside)),
    )];
    for row in 0..window {
        let depth = (level - (window - row - 1) as f64).clamp(0.0, 1.0);
        let mut line = Line::new(Tone::Quiet, "│");
        let surface = if depth < 0.125 {
            ' '
        } else if depth < 0.375 {
            '⠤'
        } else if depth < 0.625 {
            '⠒'
        } else if depth < 0.875 {
            '⠉'
        } else {
            '⠿'
        };
        if scale == 1 {
            // In a one-row window the fill travels along the vessel.
            let filled = (load * inside as f64).round() as usize;
            line.add(Tone::Accent, "⠶".repeat(filled));
            line.add(Tone::Quiet, "·".repeat(inside - filled));
        } else {
            line.add(Tone::Accent, surface.to_string().repeat(inside));
        }
        if row == outlet {
            line.add(Tone::Quiet, "├─");
            line.add(
                if valve == Valve::Shut {
                    Tone::Quiet
                } else {
                    Tone::Bright
                },
                match valve {
                    Valve::Shut => '⊗',
                    Valve::Open => '○',
                    Valve::Metered => '◐',
                },
            );
            line.add(Tone::Quiet, "─");
            line.add(
                if flowing { Tone::Charge } else { Tone::Quiet },
                if flowing { "▶ " } else { "  " },
            );
        } else {
            line.add(Tone::Quiet, "│     ");
        }
        tank.push(line);
    }
    tank.push(Line::new(
        Tone::Quiet,
        format!("╰{}╯     ", "─".repeat(inside)),
    ));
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
    compose_lines(tank, vec![row0, row1, row2])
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
                .find(|(_, text)| text.starts_with('+') && text.ends_with("%/s"))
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
            assert_eq!(large.len(), LARGE_ROWS, "{kind:?}");
            for line in &large {
                assert!(line.width() <= LARGE_WIDTH, "{kind:?} {}", line.width());
            }
        }
    }

    #[test]
    fn pump_seal_stays_fixed_while_the_rod_and_piston_move() {
        for scale in [1, 2] {
            let shaft = |held| {
                let scene = Scene {
                    held,
                    since_stroke: None,
                    ..scene()
                };
                pump(6.0, 0.65, &scene, scale)[scale]
                    .spans()
                    .iter()
                    .map(|(_, text)| text.as_str())
                    .collect::<String>()
            };
            let (idle, pressed) = (shaft(false), shaft(true));
            let column = |line: &str, part| line.chars().position(|cell| cell == part).unwrap();
            assert_eq!(column(&idle, '╂'), column(&pressed, '╂'));
            assert_eq!(column(&idle, '├'), column(&pressed, '├'));
            let travel = column(&pressed, '╋') - column(&idle, '╋');
            assert_eq!(travel, 3 * scale);
            assert_eq!(column(&pressed, '┃') - column(&idle, '┃'), travel);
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
