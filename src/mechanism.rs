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

/// Sample filled shapes on the Braille grid. Solid areas use quadrant blocks
/// and sparse areas retain their dot positions. At a boundary use the most
/// common ink so the silhouette sits on the terminal's own background.
fn filled_picture(
    columns: usize,
    rows: usize,
    scale: f64,
    sample: impl Fn(f64, f64) -> Option<Tone>,
) -> Vec<Line> {
    const QUADRANTS: [char; 16] = [
        ' ', '▘', '▝', '▀', '▖', '▌', '▞', '▛', '▗', '▚', '▐', '▜', '▄', '▙', '▟', '█',
    ];
    const BRAILLE: [u8; 8] = [1, 2, 8, 16, 4, 64, 32, 128];
    (0..rows)
        .map(|row| {
            let mut line = Line::default();
            let mut ink = Tone::Plain;
            let mut run = String::new();
            for column in 0..columns {
                let x = column as f64 * 2.0 + 0.5;
                let y = row as f64 * 4.0 + 0.5;
                let dots: [Option<Tone>; 8] = std::array::from_fn(|i| {
                    let dx = (i / 2 % 2) as f64;
                    let dy = (i / 4 * 2 + i % 2) as f64;
                    sample((x + dx) / scale, (y + dy) / scale)
                });
                let tone = dots
                    .iter()
                    .flatten()
                    .max_by_key(|tone| dots.iter().filter(|dot| dot.as_ref() == Some(tone)).count())
                    .copied()
                    .unwrap_or(Tone::Plain);
                if tone != ink && !run.is_empty() {
                    line.add(ink, std::mem::take(&mut run));
                }
                ink = tone;
                let glyph = match dots.iter().flatten().count() {
                    0 => ' ',
                    1..=3 => {
                        let mask = dots.iter().zip(BRAILLE).fold(0, |mask, (dot, bit)| {
                            mask | if dot.is_some() { bit } else { 0 }
                        });
                        char::from_u32(0x2800 + u32::from(mask)).expect("Braille cell")
                    }
                    _ => {
                        let mask = dots.chunks_exact(2).enumerate().fold(0, |mask, (i, pair)| {
                            mask | (usize::from(pair.iter().any(Option::is_some)) << i)
                        });
                        QUADRANTS[mask]
                    }
                };
                run.push(glyph);
            }
            line.add(ink, run);
            line
        })
        .collect()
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
    let angle = if scene.motion { turn * TAU } else { 0.0 };
    let spokes: [(f64, f64); 3] =
        std::array::from_fn(|index| (angle + index as f64 * TAU / 3.0).sin_cos());
    let rotor = filled_picture(10 * scale, 3 * scale, scale as f64, |x, y| {
        // The front face and the offset rear rim give the rotor depth.
        // Elliptical projection foreshortens the face along its axle.
        let u = (x - 9.0) / 5.7;
        let v = (y - 6.0) / 5.8;
        let face = u * u + v * v;
        if (0.55..=1.0).contains(&face) {
            return Some(if scene.contact {
                Tone::Accent
            } else if y < 6.0 {
                Tone::Bright
            } else {
                Tone::Quiet
            });
        }
        if face < 0.105 {
            return Some(Tone::Accent);
        }
        if face < 0.55
            && spokes.iter().any(|&(sin, cos)| {
                let along = u * cos + v * sin;
                let across = (u * sin - v * cos).abs();
                along > 0.0 && across < 0.15 - 0.08 * along
            })
        {
            return Some(Tone::Bright);
        }
        let back = (u - 0.41).powi(2) + (v - 0.12).powi(2);
        (x > 9.0 && (0.63..=1.0).contains(&back)).then_some(Tone::Quiet)
    });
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
    let balance = hanging_weight(7, scale, swing, (tone, Tone::Accent));
    let picture = balance
        .into_iter()
        .enumerate()
        .map(|(row, weight)| {
            let mut line = Line::new(tone, spring.row(row));
            line.add(tone, if row == 3 * scale / 2 { '─' } else { ' ' });
            line.append(weight);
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
    let tongues: [(f64, f64); 3] = std::array::from_fn(|slot| {
        let fluctuation = if scene.motion {
            flicker(slot, scene.clock)
        } else {
            0.5
        };
        (8.0 * heat * (0.8 + 0.2 * fluctuation), 0.5 + fluctuation)
    });
    let flames = filled_picture(12 * scale, 2 * scale, scale as f64, |x, y| {
        let slot = x as usize / 8;
        let (height, lean) = tongues[slot];
        if slot >= burning || height <= 0.0 {
            return None;
        }
        let up = (8.0 - y) / height.max(0.6);
        let centre = slot as f64 * 8.0 + 4.0 + up * if damper_open { lean } else { 0.0 };
        (up <= 1.0 && (x - centre).abs() < 2.2 * (1.0 - up * up)).then_some(if up < 0.38 {
            Tone::Warning
        } else {
            Tone::Accent
        })
    });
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
    let mut picture = flames;
    picture.push(Line::default());
    let mut rows = compose_lines(picture, vec![row0, row1, row2]);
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
        Some(since) if scene.motion => (1.0 - since / 0.35).max(0.0).powi(2),
        Some(since) if since < 0.165 => 1.0,
        _ => 0.0,
    };
    let travel = pressed * 8.0;
    let piston = 11.0 + travel;
    let fluid = 23.0 - (23.0 - piston) * chamber_fill;
    let picture = filled_picture(15 * scale, 3 * scale, scale as f64, |x, y| {
        let from_axis = (y - 6.0).abs();
        // The handle and rod share the piston's travel.
        if (1.0 + travel..=3.0 + travel).contains(&x) && from_axis <= 3.4
            || (2.0 + travel..=piston).contains(&x) && from_axis <= 1.1
            || (piston - 0.8..=piston + 0.8).contains(&x) && from_axis <= 2.2
        {
            return Some(Tone::Bright);
        }
        // The window exposes the chamber behind the piston. The inlet at
        // the right fills it while the handle returns.
        if (9.0..23.0).contains(&x) && from_axis <= 2.2 {
            return (x >= fluid).then_some(Tone::Charge);
        }
        let cap = x - x.clamp(10.0, 22.0);
        if cap * cap / 9.0 + from_axis * from_axis / 24.0 <= 1.0 {
            return Some(if y < 3.0 { Tone::Bright } else { Tone::Quiet });
        }
        if (24.0..=29.0).contains(&x) && from_axis <= 1.0 + (28.0 - x).max(0.0) * 0.12 {
            return Some(if pressed > 0.2 {
                Tone::Charge
            } else {
                Tone::Quiet
            });
        }
        // Mounts under the barrel make the fixed part legible as the rod moves.
        (y > 9.0 && ((10.0..=13.0).contains(&x) || (19.0..=23.0).contains(&x)))
            .then_some(Tone::Quiet)
    });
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

/// A rod and a solid bob with enough room for both ends of their swing.
fn hanging_weight(
    columns: usize,
    scale: usize,
    angle: f64,
    (rod, metal): (Tone, Tone),
) -> Vec<Line> {
    let (sin, cos) = angle.sin_cos();
    filled_picture(columns * scale, 3 * scale, scale as f64, |x, y| {
        let x = x - columns as f64;
        let y = y - 0.65;
        let along = x * sin + y * cos;
        let across = x * cos - y * sin;
        if (along - 8.9).powi(2) + across * across <= 1.6_f64.powi(2) {
            return Some(if along < 8.6 { rod } else { metal });
        }
        ((y.abs() < 0.35 && x.abs() < 2.5) || ((0.0..8.9).contains(&along) && across.abs() <= 0.65))
            .then_some(rod)
    })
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
    compose_lines(
        hanging_weight(9, scale, angle, (Tone::Bright, Tone::Accent)),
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
    let flowing = valve != Valve::Shut && output_per_second > 0.005;
    let mut tank = filled_picture(10 * scale, 3 * scale, scale as f64, |x, y| {
        let cap = (x - x.clamp(3.5, 16.5)) / 3.25;
        let rise = (y - 6.0) / 5.4;
        let shell = cap * cap + rise * rise;
        if shell > 1.0 {
            None
        } else if !(1.75..18.25).contains(&x) || shell >= 0.54 {
            Some(Tone::Quiet)
        } else if y > 10.0 - load * 8.0 {
            Some(Tone::Accent)
        } else {
            None
        }
    });
    let outlet = tank.len().div_ceil(2) - 1;
    tank[outlet].add(Tone::Quiet, "─");
    tank[outlet].add(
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
    tank[outlet].add(Tone::Quiet, "─");
    tank[outlet].add(
        if flowing { Tone::Charge } else { Tone::Quiet },
        if flowing { "━▶" } else { "  " },
    );
    for (row, line) in tank.iter_mut().enumerate() {
        if row != outlet {
            line.add(Tone::Plain, "     ");
        }
    }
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

    #[test]
    fn sparse_points_keep_braille_resolution_and_surfaces_fill_quadrants() {
        let picture = filled_picture(2, 1, 1.0, |x, y| {
            (x < 1.0 && y < 1.0 || x >= 2.0 && y >= 2.0).then_some(Tone::Charge)
        });
        assert_eq!(picture[0].spans()[0].1, "⠁▄");
    }
}
