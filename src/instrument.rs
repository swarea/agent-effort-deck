//! Operator instruments: how an operator's actions become charge over time.

use crate::engine::{Deck, Tuning};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Charge in one log.
pub const LOG_PERCENT: f64 = 35.0;
/// The firebox holds three logs' worth of fuel, burning or waiting.
pub const FIREBOX_PERCENT: f64 = 3.0 * LOG_PERCENT;
/// Seconds before a new log catches.
pub const IGNITION_SECONDS: f64 = 3.0;
/// A log laid on a fire that is still burning catches from its embers.
pub const EMBER_IGNITION_SECONDS: f64 = 1.0;
/// Fuel above this is still alight, if only as embers: a new log catches
/// from it.
pub const EMBER_PERCENT: f64 = 0.05;
/// A fire with less fuel than this has burned down to embers.
pub const EMBERS_BELOW: f64 = 1.0;
/// Burning fuel releases charge with this time constant, as a share of the cycle.
const BURN_SHARE_OF_CYCLE: f64 = 25.0 / 90.0;
/// Charge the clockwork's spring can store.
pub const SPRING_PERCENT: f64 = 120.0;
/// Charge one turn adds to a slack spring; a tighter spring takes less.
const TURN_PERCENT: f64 = 8.0;
/// The pump's chamber refills in this many seconds after a stroke: a
/// person's pace, the same at every cycle length.
pub const PUMP_REFILL_SECONDS: f64 = 0.4;
/// Charge the accumulator's tank holds.
pub const TANK_PERCENT: f64 = 120.0;
/// Charge one stroke pumps into the tank.
const CHARGE_PERCENT: f64 = 10.0;
/// With the valve open the tank discharges with this time constant, as a
/// share of the cycle: a full tank delivers most of its charge in a few
/// seconds.
const DISCHARGE_SHARE_OF_CYCLE: f64 = 10.0 / 90.0;
/// The regulator limits flow to what the open valve delivers at this pressure.
const METERED_PRESSURE: f64 = 20.0;
/// A tank leaks with this time constant, as a share of the cycle, whether
/// or not the valve is open: a reserve held for long loses some of itself.
const LEAK_SHARE_OF_CYCLE: f64 = 3.0;
/// The governor releases the spring at this share of the working drain rate.
const GOVERNOR_SHARE: f64 = 0.9;
/// An open damper burns the fire this much faster.
const DAMPER_FACTOR: f64 = 2.0;
/// The fastest a held key turns the clockwork's key.
pub const RATCHET: Duration = Duration::from_millis(90);
const FLYWHEEL_DRAG: f64 = 0.18;
const FLYWHEEL_GENERATOR: f64 = 3.0;
const FLYWHEEL_KICK: f64 = 0.19;
const FLYWHEEL_STOP: f64 = 0.0001;
const FLYWHEEL_TURNS_PER_SECOND: f64 = 1.6;
/// Pointer speed, in drive widths per second, that matches a rotor at full
/// speed: a swipe across the drive in about a third of a second.
const HAND_AT_FULL_SPEED: f64 = 3.0;
/// How firmly the pointer holds the rim: the share of the difference in
/// speed closed per drive width of contact is 1 - e^-GRIP. A quick swipe
/// across the drive from rest stores about what four taps do, so the
/// mouse and the keyboard work the same rotor at a similar cost.
const GRIP: f64 = 1.5;
/// Seconds of one full swing, there and back: a person's timing, the same
/// at every cycle length.
pub const SWING_SECONDS: f64 = 2.0;
/// The bob's speed one push adds, as a share of the widest swing. A push
/// as the bob passes the bottom moving away adds all of it to the swing;
/// one at the end of a swing adds little, and one against it takes away.
const PUSH: f64 = 0.24;
/// The swing dies away with this time constant, as a share of the cycle.
const SWING_DECAY_SHARE: f64 = 0.3;
/// Output at the widest swing, as a multiple of the working drain.
const SWING_GENERATOR: f64 = 2.5;
const SWING_STOP: f64 = 0.0001;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Pump,
    Stove,
    Clockwork,
    Flywheel,
    Accumulator,
    Pendulum,
}

impl Kind {
    /// The instrument F5 switches to.
    pub fn next(self) -> Self {
        match self {
            Self::Pump => Self::Stove,
            Self::Stove => Self::Clockwork,
            Self::Clockwork => Self::Flywheel,
            Self::Flywheel => Self::Accumulator,
            Self::Accumulator => Self::Pendulum,
            Self::Pendulum => Self::Pump,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Pump => "pump",
            Self::Stove => "stove",
            Self::Clockwork => "clockwork",
            Self::Flywheel => "flywheel",
            Self::Accumulator => "accumulator",
            Self::Pendulum => "pendulum",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "pump" => Some(Self::Pump),
            "stove" => Some(Self::Stove),
            "clockwork" => Some(Self::Clockwork),
            "flywheel" => Some(Self::Flywheel),
            "accumulator" => Some(Self::Accumulator),
            "pendulum" => Some(Self::Pendulum),
            _ => None,
        }
    }
}

/// What an operator action did, for the instrument's feedback.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Response {
    Accepted,
    Full,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Valve {
    Shut,
    Open,
    Metered,
}

impl Valve {
    pub fn label(self) -> &'static str {
        match self {
            Self::Shut => "Valve shut",
            Self::Open => "Valve open",
            Self::Metered => "Valve metered",
        }
    }
}

/// Time at the regulated flow rate before the tank can no longer sustain it.
fn metering_time(stored: f64, discharge: f64, leak: f64) -> f64 {
    let cap = METERED_PRESSURE / discharge;
    leak * ((stored - METERED_PRESSURE).max(0.0) / (METERED_PRESSURE + cap * leak)).ln_1p()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "instrument", rename_all = "snake_case")]
pub enum Instrument {
    /// Each stroke supplies its charge at once, as much as the chamber
    /// has refilled since the last one.
    Pump {
        stroke_percent: f64,
        /// How full the chamber is, 0–1.
        #[serde(default = "full_chamber")]
        chamber: f64,
    },
    /// Logs burn down and supply charge over time.
    Stove {
        fuel_percent: f64,
        /// Seconds until each waiting log catches.
        kindling: Vec<f64>,
        burn_seconds: f64,
        /// An open damper burns the fuel twice as fast and twice as hot.
        #[serde(default)]
        damper_open: bool,
        /// Charge released by the last advance, per second.
        output_per_second: f64,
    },
    /// Winding stores charge in a spring; a governor releases it at a
    /// constant rate.
    Clockwork {
        stored_percent: f64,
        release_per_second: f64,
        output_per_second: f64,
        /// Turns of the key so far, which set its drawn position.
        #[serde(default)]
        turns: u64,
    },
    /// Impulses add angular speed. Drag slows the rotor and generator output
    /// falls with the square of speed.
    Flywheel {
        speed: f64,
        turn: f64,
        drag_seconds: f64,
        full_output: f64,
        output_per_second: f64,
    },
    /// Strokes pump charge into a tank. It reaches the deck only through a
    /// valve the operator opens, faster the fuller the tank; a closed tank
    /// keeps its charge as a reserve, leaking slowly.
    Accumulator {
        stored_percent: f64,
        #[serde(default)]
        valve_open: bool,
        /// Older records only stored whether the valve was open.
        #[serde(default)]
        metered: bool,
        discharge_seconds: f64,
        leak_seconds: f64,
        /// Charge released by the last advance, per second.
        output_per_second: f64,
    },
    /// A push changes the bob's speed by a fixed amount in one direction,
    /// so its effect depends on where the bob is in its swing. The swing
    /// keeps its period whatever its width, dies away slowly, and drives a
    /// generator whose output grows with the square of its width.
    Pendulum {
        /// The widest point of the swing, 0–1.
        amplitude: f64,
        /// Where the bob is in its swing, 0–1: it passes the bottom moving
        /// away at 0 and coming back at 0.5.
        phase: f64,
        decay_seconds: f64,
        full_output: f64,
        output_per_second: f64,
    },
}

/// Where the bob is and how fast it moves, both as shares of the widest
/// swing, and where one push would leave the swing.
fn pushed(amplitude: f64, phase: f64) -> (f64, f64) {
    let (sin, cos) = (phase * std::f64::consts::TAU).sin_cos();
    let (place, speed) = (amplitude * sin, amplitude * cos + PUSH);
    let width = place.hypot(speed);
    let phase = (place.atan2(speed) / std::f64::consts::TAU).rem_euclid(1.0);
    (width.min(1.0), phase)
}

/// Constant and zero output advance up to their next mechanical boundary.
/// Approximate the stove's exponential release using its exact integral over
/// short spans. Scale spans for slow burns so catch-up work stays bounded.
pub fn advance(deck: &mut Deck, instrument: &mut Instrument, elapsed: Duration, drain: f64) {
    let mut left = elapsed;
    let drain_per_second = 100.0 / deck.tuning().cycle_seconds * drain;
    while !left.is_zero() {
        let span = instrument.next_span(left, drain_per_second);
        let inflow = instrument.release(span);
        deck.advance_with(span, drain, inflow);
        left -= span;
    }
}

fn full_chamber() -> f64 {
    1.0
}

impl Instrument {
    pub fn new(kind: Kind, tuning: Tuning) -> Self {
        match kind {
            Kind::Pump => Self::Pump {
                stroke_percent: tuning.stroke_percent,
                chamber: 1.0,
            },
            Kind::Stove => Self::Stove {
                fuel_percent: 0.0,
                kindling: Vec::new(),
                burn_seconds: tuning.cycle_seconds * BURN_SHARE_OF_CYCLE,
                damper_open: false,
                output_per_second: 0.0,
            },
            Kind::Clockwork => Self::Clockwork {
                stored_percent: 0.0,
                release_per_second: 100.0 / tuning.cycle_seconds * GOVERNOR_SHARE,
                output_per_second: 0.0,
                turns: 0,
            },
            Kind::Flywheel => Self::Flywheel {
                speed: 0.0,
                turn: 0.0,
                drag_seconds: tuning.cycle_seconds * FLYWHEEL_DRAG,
                full_output: 100.0 / tuning.cycle_seconds * FLYWHEEL_GENERATOR,
                output_per_second: 0.0,
            },
            Kind::Accumulator => Self::Accumulator {
                stored_percent: 0.0,
                valve_open: false,
                metered: false,
                discharge_seconds: tuning.cycle_seconds * DISCHARGE_SHARE_OF_CYCLE,
                leak_seconds: tuning.cycle_seconds * LEAK_SHARE_OF_CYCLE,
                output_per_second: 0.0,
            },
            Kind::Pendulum => Self::Pendulum {
                amplitude: 0.0,
                phase: 0.0,
                decay_seconds: tuning.cycle_seconds * SWING_DECAY_SHARE,
                full_output: 100.0 / tuning.cycle_seconds * SWING_GENERATOR,
                output_per_second: 0.0,
            },
        }
    }

    fn next_span(&self, remaining: Duration, drain_per_second: f64) -> Duration {
        let seconds = match self {
            Self::Clockwork {
                stored_percent,
                release_per_second,
                ..
            } if *stored_percent > 0.0 => stored_percent / release_per_second,
            Self::Stove {
                fuel_percent,
                kindling,
                burn_seconds,
                damper_open,
                ..
            } => {
                let ignition = kindling.iter().copied().fold(f64::INFINITY, f64::min);
                if *fuel_percent == 0.0 {
                    ignition
                } else {
                    let burn = if *damper_open {
                        burn_seconds / DAMPER_FACTOR
                    } else {
                        *burn_seconds
                    };
                    let mut span = ignition.min((burn / 1000.0).max(0.05));
                    let output = fuel_percent / burn;
                    if output > drain_per_second && drain_per_second > 0.0 {
                        // Split where the stove switches from net supply to net drain.
                        let balance = burn * (output / drain_per_second).ln();
                        if balance > 1e-9 {
                            span = span.min(balance);
                        }
                    }
                    span
                }
            }
            Self::Pendulum {
                amplitude,
                decay_seconds,
                full_output,
                ..
            } if *amplitude > 0.0 => {
                let until_rest = decay_seconds * (amplitude / SWING_STOP).ln();
                if drain_per_second == 0.0 {
                    until_rest
                } else {
                    let output = full_output * amplitude * amplitude;
                    let crossing = decay_seconds / 2.0 * (output / drain_per_second).ln();
                    let span = (decay_seconds / 500.0).max(0.05).min(until_rest);
                    if crossing > 1e-9 {
                        span.min(crossing)
                    } else {
                        span
                    }
                }
            }
            Self::Flywheel {
                speed,
                drag_seconds,
                full_output,
                ..
            } if *speed > 0.0 => {
                let until_rest = drag_seconds * (speed / FLYWHEEL_STOP).ln();
                if drain_per_second == 0.0 {
                    // Monotone supply with a frozen grace clock needs no subdivision.
                    until_rest
                } else {
                    let output = full_output * speed * speed;
                    let crossing = drag_seconds / 2.0 * (output / drain_per_second).ln();
                    let span = (drag_seconds / 500.0).max(0.05).min(until_rest);
                    if crossing > 1e-9 {
                        span.min(crossing)
                    } else {
                        span
                    }
                }
            }
            Self::Accumulator {
                stored_percent,
                valve_open: true,
                metered,
                discharge_seconds,
                leak_seconds,
                ..
            } if *stored_percent > 1e-9 && drain_per_second > 0.0 => {
                if *metered && *stored_percent > METERED_PRESSURE + 1e-9 {
                    let regulated =
                        metering_time(*stored_percent, *discharge_seconds, *leak_seconds);
                    return Duration::from_secs_f64(regulated.max(1e-9)).min(remaining);
                }
                let rate = 1.0 / discharge_seconds + 1.0 / leak_seconds;
                let mut span = (1.0 / rate / 1000.0).max(0.05);
                let output = stored_percent / discharge_seconds;
                if output > drain_per_second {
                    // Split where the tank switches from net supply to net drain.
                    let balance = (output / drain_per_second).ln() / rate;
                    if balance > 1e-9 {
                        span = span.min(balance);
                    }
                }
                span
            }
            _ => return remaining,
        };
        if seconds >= remaining.as_secs_f64() {
            remaining
        } else {
            Duration::from_secs_f64(seconds.max(1e-9)).min(remaining)
        }
    }

    pub fn valid(&self) -> bool {
        let positive = |value: f64| value.is_finite() && value > 0.0;
        match self {
            Self::Pump {
                stroke_percent,
                chamber,
            } => (0.1..=100.0).contains(stroke_percent) && (0.0..=1.0).contains(chamber),
            Self::Stove {
                fuel_percent,
                kindling,
                burn_seconds,
                output_per_second,
                ..
            } => {
                (0.0..=FIREBOX_PERCENT + 1e-9).contains(fuel_percent)
                    && kindling.len() <= 3
                    && fuel_percent + kindling.len() as f64 * LOG_PERCENT <= FIREBOX_PERCENT + 1e-9
                    && kindling
                        .iter()
                        .all(|wait| (0.0..=IGNITION_SECONDS).contains(wait))
                    && (BURN_SHARE_OF_CYCLE..=86_400.0 * BURN_SHARE_OF_CYCLE).contains(burn_seconds)
                    && output_per_second.is_finite()
            }
            Self::Clockwork {
                stored_percent,
                release_per_second,
                output_per_second,
                ..
            } => {
                (0.0..=SPRING_PERCENT).contains(stored_percent)
                    && positive(*release_per_second)
                    && output_per_second.is_finite()
            }
            Self::Flywheel {
                speed,
                turn,
                drag_seconds,
                full_output,
                output_per_second,
            } => {
                (0.0..=1.0).contains(speed)
                    && (0.0..1.0).contains(turn)
                    && (FLYWHEEL_DRAG..=86_400.0 * FLYWHEEL_DRAG).contains(drag_seconds)
                    && (100.0 / 86_400.0 * FLYWHEEL_GENERATOR..=100.0 * FLYWHEEL_GENERATOR)
                        .contains(full_output)
                    && (0.0..=*full_output).contains(output_per_second)
            }
            Self::Accumulator {
                stored_percent,
                valve_open,
                metered,
                discharge_seconds,
                leak_seconds,
                output_per_second,
                ..
            } => {
                (0.0..=TANK_PERCENT).contains(stored_percent)
                    && (!metered || *valve_open)
                    && positive(*discharge_seconds)
                    && positive(*leak_seconds)
                    && output_per_second.is_finite()
                    && *output_per_second >= 0.0
            }
            Self::Pendulum {
                amplitude,
                phase,
                decay_seconds,
                full_output,
                output_per_second,
            } => {
                (0.0..=1.0).contains(amplitude)
                    && (0.0..1.0).contains(phase)
                    && (SWING_DECAY_SHARE..=86_400.0 * SWING_DECAY_SHARE).contains(decay_seconds)
                    && (100.0 / 86_400.0 * SWING_GENERATOR..=100.0 * SWING_GENERATOR)
                        .contains(full_output)
                    && (0.0..=*full_output).contains(output_per_second)
            }
        }
    }

    pub fn kind(&self) -> Kind {
        match self {
            Self::Pump { .. } => Kind::Pump,
            Self::Stove { .. } => Kind::Stove,
            Self::Clockwork { .. } => Kind::Clockwork,
            Self::Flywheel { .. } => Kind::Flywheel,
            Self::Accumulator { .. } => Kind::Accumulator,
            Self::Pendulum { .. } => Kind::Pendulum,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Pump { .. } => "PUMP",
            Self::Stove { .. } => "STOVE",
            Self::Clockwork { .. } => "CLOCKWORK",
            Self::Flywheel { .. } => "FLYWHEEL",
            Self::Accumulator { .. } => "ACCUMULATOR",
            Self::Pendulum { .. } => "PENDULUM",
        }
    }

    /// The verb on the instrument's control.
    pub fn action(&self) -> &'static str {
        match self {
            Self::Pump { .. } => "PUMP",
            Self::Stove { .. } => "ADD LOG",
            Self::Clockwork { .. } => "WIND",
            Self::Flywheel { .. } => "SPIN",
            Self::Accumulator { .. } => "CHARGE",
            Self::Pendulum { .. } => "PUSH",
        }
    }

    pub fn actuate(&mut self, deck: &mut Deck) -> Response {
        match self {
            Self::Pump {
                stroke_percent,
                chamber,
            } => {
                // Strokes faster than the chamber refills deliver less, so
                // the pump's rate has a ceiling however fast it is worked.
                deck.supply(*stroke_percent * *chamber);
                *chamber = 0.0;
                Response::Accepted
            }
            Self::Stove {
                fuel_percent,
                kindling,
                ..
            } => {
                let loaded = *fuel_percent + kindling.len() as f64 * LOG_PERCENT;
                if loaded + LOG_PERCENT > FIREBOX_PERCENT + 1e-9 {
                    return Response::Full;
                }
                // Keeping a fire going pays: a log catches sooner on embers
                // than in a cold firebox.
                kindling.push(if *fuel_percent > EMBER_PERCENT {
                    EMBER_IGNITION_SECONDS
                } else {
                    IGNITION_SECONDS
                });
                Response::Accepted
            }
            Self::Clockwork {
                stored_percent,
                turns,
                ..
            } => {
                let slack = 1.0 - *stored_percent / SPRING_PERCENT;
                if slack < 0.01 {
                    return Response::Full;
                }
                *stored_percent = (*stored_percent + TURN_PERCENT * slack).min(SPRING_PERCENT);
                *turns += 1;
                Response::Accepted
            }
            Self::Flywheel { speed, .. } => {
                if *speed >= 1.0 {
                    return Response::Full;
                }
                *speed = (*speed + FLYWHEEL_KICK).min(1.0);
                Response::Accepted
            }
            Self::Accumulator { stored_percent, .. } => {
                if *stored_percent > TANK_PERCENT - 0.01 {
                    return Response::Full;
                }
                *stored_percent = (*stored_percent + CHARGE_PERCENT).min(TANK_PERCENT);
                Response::Accepted
            }
            Self::Pendulum {
                amplitude, phase, ..
            } => {
                let (width, at) = pushed(*amplitude, *phase);
                if *amplitude >= 1.0 && width >= 1.0 {
                    return Response::Full;
                }
                (*amplitude, *phase) = (width, at);
                Response::Accepted
            }
        }
    }

    /// A pointer dragged along the drive for `fraction` of its width while
    /// moving at `hand` drive widths per second. The drive turns the rotor
    /// through a freewheel: moving forward faster than the rim pulls the
    /// rotor toward the pointer's speed, and slower movement slips. Moving
    /// backward brakes. Longer contact acts more strongly. A pointer held
    /// still does nothing.
    pub fn drive(&mut self, fraction: f64, hand: f64) -> bool {
        let Self::Flywheel { speed, .. } = self else {
            return false;
        };
        if fraction == 0.0 || !fraction.is_finite() {
            return false;
        }
        let grip = -(-fraction.abs() * GRIP).exp_m1();
        let next = if fraction > 0.0 {
            let hand = (hand / HAND_AT_FULL_SPEED).clamp(0.0, 1.0);
            *speed + (hand - *speed).max(0.0) * grip
        } else {
            *speed * (1.0 - grip)
        }
        .clamp(0.0, 1.0);
        let moved = next != *speed;
        *speed = next;
        moved
    }

    pub fn valve(&self) -> Option<Valve> {
        match self {
            Self::Accumulator {
                valve_open: false, ..
            } => Some(Valve::Shut),
            Self::Accumulator { metered: true, .. } => Some(Valve::Metered),
            Self::Accumulator { .. } => Some(Valve::Open),
            _ => None,
        }
    }

    /// The instrument's second control, if it has one.
    pub fn secondary(&self) -> Option<&'static str> {
        match self {
            Self::Stove {
                damper_open: true, ..
            } => Some("DAMPER OPEN"),
            Self::Stove { .. } => Some("DAMPER SHUT"),
            Self::Accumulator { metered: true, .. } => Some("VALVE METERED"),
            Self::Accumulator {
                valve_open: true, ..
            } => Some("VALVE OPEN"),
            Self::Accumulator { .. } => Some("VALVE SHUT"),
            _ => None,
        }
    }

    pub fn operate_secondary(&mut self) {
        match self {
            Self::Stove { damper_open, .. } => *damper_open = !*damper_open,
            Self::Accumulator {
                valve_open,
                metered,
                ..
            } => {
                (*valve_open, *metered) = match (*valve_open, *metered) {
                    (false, _) => (true, false),
                    (true, false) => (true, true),
                    (true, true) => (false, false),
                };
            }
            _ => {}
        }
    }

    /// A held key keeps working this instrument: the clockwork winds while
    /// its key is held. Others take one action per press.
    pub fn winds_while_held(&self) -> bool {
        matches!(self, Self::Clockwork { .. })
    }

    /// Charge stored in the instrument and not yet supplied.
    pub fn stored_percent(&self) -> f64 {
        match self {
            Self::Pump { .. } => 0.0,
            Self::Stove {
                fuel_percent,
                kindling,
                ..
            } => fuel_percent + kindling.len() as f64 * LOG_PERCENT,
            Self::Clockwork { stored_percent, .. } | Self::Accumulator { stored_percent, .. } => {
                *stored_percent
            }
            Self::Flywheel {
                speed,
                drag_seconds,
                full_output,
                ..
            } => {
                full_output * drag_seconds * (speed.powi(2) - FLYWHEEL_STOP.powi(2)).max(0.0) / 2.0
            }
            Self::Pendulum {
                amplitude,
                decay_seconds,
                full_output,
                ..
            } => {
                full_output * decay_seconds * (amplitude.powi(2) - SWING_STOP.powi(2)).max(0.0)
                    / 2.0
            }
        }
    }

    /// Charge the operator's next action would add to what the instrument
    /// supplies, or None when it would be refused. A clockwork turn gives
    /// less as the spring tightens; a flywheel tap gives more the faster
    /// the rotor already turns.
    pub fn next_gain(&self) -> Option<f64> {
        match self {
            Self::Pump {
                stroke_percent,
                chamber,
            } => Some(stroke_percent * chamber),
            Self::Stove { .. } => (self.stored_percent() + LOG_PERCENT <= FIREBOX_PERCENT + 1e-9)
                .then_some(LOG_PERCENT),
            Self::Clockwork { stored_percent, .. } => {
                let slack = 1.0 - stored_percent / SPRING_PERCENT;
                (slack >= 0.01).then_some(TURN_PERCENT * slack)
            }
            Self::Flywheel {
                speed,
                drag_seconds,
                full_output,
                ..
            } => {
                let energy = |s: f64| full_output * drag_seconds * s * s / 2.0;
                (*speed < 1.0).then(|| energy((speed + FLYWHEEL_KICK).min(1.0)) - energy(*speed))
            }
            Self::Accumulator { stored_percent, .. } => (*stored_percent <= TANK_PERCENT - 0.01)
                .then(|| CHARGE_PERCENT.min(TANK_PERCENT - stored_percent)),
            // Negative when a push now would work against the swing.
            Self::Pendulum {
                amplitude,
                phase,
                decay_seconds,
                full_output,
                ..
            } => {
                let energy = |a: f64| full_output * decay_seconds * a * a / 2.0;
                let (width, _) = pushed(*amplitude, *phase);
                (*amplitude < 1.0 || width < 1.0).then(|| energy(width) - energy(*amplitude))
            }
        }
    }

    /// Advances the instrument alone and supplies what it released.
    #[cfg(test)]
    pub fn advance(&mut self, deck: &mut Deck, elapsed: Duration) {
        let released = self.release(elapsed);
        if released > 0.0 {
            deck.supply(released);
        }
    }

    /// Advances the instrument in real time and returns the charge it
    /// released, for the caller to supply.
    pub fn release(&mut self, elapsed: Duration) -> f64 {
        if let Self::Pump { chamber, .. } = self {
            *chamber = (*chamber + elapsed.as_secs_f64() / PUMP_REFILL_SECONDS).min(1.0);
            return 0.0;
        }
        if let Self::Accumulator {
            stored_percent,
            valve_open,
            metered,
            discharge_seconds,
            leak_seconds,
            output_per_second,
        } = self
        {
            // The tank empties through the valve and the leak together; the
            // valve's share of what leaves reaches the deck.
            let seconds = elapsed.as_secs_f64();
            let through_valve = if *valve_open {
                1.0 / *discharge_seconds
            } else {
                0.0
            };
            let mut supplied = 0.0;
            let mut remaining = seconds;
            if *metered && *stored_percent > METERED_PRESSURE {
                let cap = METERED_PRESSURE / *discharge_seconds;
                let regulated = seconds.min(metering_time(
                    *stored_percent,
                    *discharge_seconds,
                    *leak_seconds,
                ));
                let left = (*stored_percent + cap * *leak_seconds)
                    * -(-regulated / *leak_seconds).exp_m1();
                *stored_percent = (*stored_percent - left).max(METERED_PRESSURE);
                supplied = cap * regulated;
                remaining -= regulated;
            }
            let rate = through_valve + 1.0 / *leak_seconds;
            let left = *stored_percent * -(-remaining * rate).exp_m1();
            *stored_percent = (*stored_percent - left).max(0.0);
            supplied += left * through_valve / rate;
            if seconds > 0.0 {
                *output_per_second = supplied / seconds;
            }
            return supplied;
        }
        if let Self::Clockwork {
            stored_percent,
            release_per_second,
            output_per_second,
            ..
        } = self
        {
            let seconds = elapsed.as_secs_f64();
            let released = stored_percent.min(*release_per_second * seconds);
            *stored_percent -= released;
            if seconds > 0.0 {
                *output_per_second = released / seconds;
            }
            return released;
        }
        if let Self::Pendulum {
            amplitude,
            phase,
            decay_seconds,
            full_output,
            output_per_second,
        } = self
        {
            // The flywheel's decay, with a swing that keeps its period.
            let seconds = elapsed.as_secs_f64();
            let start = *amplitude;
            if start == 0.0 {
                *output_per_second = 0.0;
                return 0.0;
            }
            let limit = (*decay_seconds * (start / SWING_STOP).ln()).max(0.0);
            let decay = -seconds.min(limit) / *decay_seconds;
            let charge =
                *full_output * start.powi(2) * *decay_seconds * -(2.0 * decay).exp_m1() / 2.0;
            *phase = (*phase + seconds / SWING_SECONDS).rem_euclid(1.0);
            *amplitude = if seconds + 1e-9 >= limit {
                0.0
            } else {
                start * decay.exp()
            };
            if seconds > 0.0 {
                *output_per_second = (charge / seconds).min(*full_output);
            }
            return charge;
        }
        if let Self::Flywheel {
            speed,
            turn,
            drag_seconds,
            full_output,
            output_per_second,
        } = self
        {
            let seconds = elapsed.as_secs_f64();
            let start = *speed;
            let limit = (*drag_seconds * (start / FLYWHEEL_STOP).ln()).max(0.0);
            let moving = seconds.min(limit);
            let decay = -moving / *drag_seconds;
            let charge =
                *full_output * start.powi(2) * *drag_seconds * -(2.0 * decay).exp_m1() / 2.0;
            *turn = (*turn - FLYWHEEL_TURNS_PER_SECOND * start * *drag_seconds * decay.exp_m1())
                .rem_euclid(1.0);
            *speed = if seconds + 1e-9 >= limit {
                0.0
            } else {
                start * decay.exp()
            };
            if seconds > 0.0 {
                *output_per_second = (charge / seconds).min(*full_output);
            }
            return charge;
        }
        let Self::Stove {
            fuel_percent,
            kindling,
            burn_seconds,
            damper_open,
            output_per_second,
        } = self
        else {
            return 0.0;
        };
        let burn_seconds = if *damper_open {
            *burn_seconds / DAMPER_FACTOR
        } else {
            *burn_seconds
        };
        let total = elapsed.as_secs_f64();
        let mut left = total;
        let mut released = 0.0;
        // Each iteration consumes the remainder or at least one pending
        // ignition. The bounded firebox puts a hard limit on these splits.
        for _ in 0..=kindling.len() {
            if left <= 0.0 {
                break;
            }
            let next = kindling.iter().copied().fold(f64::INFINITY, f64::min);
            let span = next.min(left);
            let burned = *fuel_percent * -(-span / burn_seconds).exp_m1();
            *fuel_percent -= burned;
            released += burned;
            left -= span;
            for wait in kindling.iter_mut() {
                *wait -= span;
            }
            let caught = kindling.iter().filter(|wait| **wait <= 1e-9).count();
            kindling.retain(|wait| *wait > 1e-9);
            *fuel_percent += caught as f64 * LOG_PERCENT;
        }
        if *fuel_percent < 1e-6 {
            *fuel_percent = 0.0;
        }
        if total > 0.0 {
            *output_per_second = released / total;
        }
        released
    }

    /// Fuel in the firebox as a share of its capacity, 0–1.
    pub fn load(&self) -> f64 {
        match self {
            Self::Pump { .. } => 0.0,
            Self::Stove {
                fuel_percent,
                kindling,
                ..
            } => (fuel_percent + kindling.len() as f64 * LOG_PERCENT) / FIREBOX_PERCENT,
            Self::Clockwork { stored_percent, .. } => stored_percent / SPRING_PERCENT,
            Self::Flywheel { speed, .. } => *speed,
            Self::Accumulator { stored_percent, .. } => stored_percent / TANK_PERCENT,
            Self::Pendulum { amplitude, .. } => *amplitude,
        }
    }

    /// Charge the instrument is releasing now, per second.
    pub fn output_per_second(&self) -> f64 {
        match self {
            Self::Flywheel {
                output_per_second, ..
            } => *output_per_second,
            Self::Pump { .. } => 0.0,
            Self::Stove {
                output_per_second, ..
            }
            | Self::Clockwork {
                output_per_second, ..
            }
            | Self::Accumulator {
                output_per_second, ..
            }
            | Self::Pendulum {
                output_per_second, ..
            } => *output_per_second,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deck() -> Deck {
        Deck::demo(Tuning {
            initial_percent: 10.0,
            ..Tuning::default()
        })
        .unwrap()
    }

    #[test]
    fn a_push_is_worth_what_its_timing_makes_it() {
        let tuning = Tuning::default();
        let mut deck = deck();
        let mut swing = Instrument::new(Kind::Pendulum, tuning);
        assert_eq!(swing.actuate(&mut deck), Response::Accepted);
        let start = swing.load();
        assert!((start - PUSH).abs() < 1e-9);
        let at = |swing: &Instrument, seconds: f64| {
            let mut later = swing.clone();
            later.release(Duration::from_secs_f64(seconds));
            later
        };
        // A full swing later the bob passes the bottom moving away again:
        // the push adds its whole amount. Half a swing later it comes back
        // and the same push takes from the swing; at the end of a swing it
        // does little either way.
        let with = at(&swing, SWING_SECONDS).next_gain().unwrap();
        let against = at(&swing, SWING_SECONDS / 2.0).next_gain().unwrap();
        let end = at(&swing, SWING_SECONDS / 4.0).next_gain().unwrap();
        assert!(with > 0.0 && against < 0.0, "{with} {against}");
        assert!(end.abs() < with / 2.0, "{end} {with}");
        let mut timed = at(&swing, SWING_SECONDS);
        timed.actuate(&mut deck);
        let mut mistimed = at(&swing, SWING_SECONDS / 2.0);
        mistimed.actuate(&mut deck);
        assert!(timed.load() > 1.9 * start && mistimed.load() < 0.1 * start);
    }

    #[test]
    fn a_swing_keeps_its_period_and_releases_what_it_loses() {
        let tuning = Tuning::default();
        let mut deck = deck();
        let mut swing = Instrument::new(Kind::Pendulum, tuning);
        for _ in 0..3 {
            swing.actuate(&mut deck);
            swing.release(Duration::from_secs_f64(SWING_SECONDS));
        }
        let Instrument::Pendulum { phase, .. } = swing else {
            unreachable!()
        };
        assert!(phase.abs() < 1e-9 || (1.0 - phase) < 1e-9, "{phase}");
        let before = swing.stored_percent();
        let mut fine = swing.clone();
        let coarse = swing.release(Duration::from_secs(20));
        let fine_total: f64 = (0..2000)
            .map(|_| fine.release(Duration::from_millis(10)))
            .sum();
        assert!((coarse - fine_total).abs() < 1e-6, "{coarse} {fine_total}");
        assert!((before - swing.stored_percent() - coarse).abs() < 1e-6);
        assert!(swing.valid());
    }

    #[test]
    fn the_accumulator_holds_its_charge_until_the_valve_opens() {
        let tuning = Tuning::default();
        let mut tank = Instrument::new(Kind::Accumulator, tuning);
        let mut spare = deck();
        for _ in 0..12 {
            assert_eq!(tank.actuate(&mut spare), Response::Accepted);
        }
        assert_eq!(tank.stored_percent(), TANK_PERCENT);
        assert_eq!(tank.actuate(&mut spare), Response::Full);
        assert_eq!(tank.next_gain(), None);
        // Shut, it supplies nothing and loses a little to its leak.
        assert_eq!(tank.release(Duration::from_secs(30)), 0.0);
        let held = tank.stored_percent();
        let leak = tuning.cycle_seconds * LEAK_SHARE_OF_CYCLE;
        assert!((held - TANK_PERCENT * (-30.0 / leak).exp()).abs() < 1e-9);
        // Open, it delivers most of what it holds within a few time
        // constants, and the valve's share of everything that leaves.
        tank.operate_secondary();
        assert_eq!(tank.secondary(), Some("VALVE OPEN"));
        let mut split = tank.clone();
        let whole = tank.release(Duration::from_secs(30));
        let halves =
            split.release(Duration::from_secs(15)) + split.release(Duration::from_secs(15));
        assert!((whole - halves).abs() < 1e-9);
        let discharge = tuning.cycle_seconds * DISCHARGE_SHARE_OF_CYCLE;
        let share = (1.0 / discharge) / (1.0 / discharge + 1.0 / leak);
        assert!((whole - (held - tank.stored_percent()) * share).abs() < 1e-9);
        assert!(whole > 0.9 * held, "{whole} of {held}");
        // Supplying through `advance` matches the closed form.
        let mut board = deck();
        let mut advanced = Instrument::new(Kind::Accumulator, tuning);
        for _ in 0..4 {
            advanced.actuate(&mut board);
        }
        advanced.operate_secondary();
        let before = board.snapshot().charge_percent;
        advance(&mut board, &mut advanced, Duration::from_secs(5), 0.0);
        let mut reference = Instrument::new(Kind::Accumulator, tuning);
        for _ in 0..4 {
            reference.actuate(&mut deck());
        }
        reference.operate_secondary();
        let expected = reference.release(Duration::from_secs(5));
        assert!((board.snapshot().charge_percent - before - expected).abs() < 1e-6);
    }

    #[test]
    fn metering_holds_a_steady_flow_then_follows_pressure() {
        let mut board = deck();
        let mut tank = Instrument::new(Kind::Accumulator, Tuning::default());
        for _ in 0..12 {
            tank.actuate(&mut board);
        }
        tank.operate_secondary();
        let mut open = tank.clone();
        tank.operate_secondary();
        assert_eq!(tank.valve(), Some(Valve::Metered));
        let mut split = tank.clone();
        let short = Duration::from_secs(20);
        let long = Duration::from_secs(60);
        let first = split.release(short);
        assert!((first - 40.0).abs() < 1e-9);
        assert!(open.release(short) > first);
        assert!(open.stored_percent() < split.stored_percent());
        let whole = tank.release(long);
        let pieces = first + split.release(long - short);
        assert!((whole - pieces).abs() < 1e-9);
        assert!((tank.stored_percent() - split.stored_percent()).abs() < 1e-9);
        assert!(tank.stored_percent() < METERED_PRESSURE);
        tank.operate_secondary();
        assert_eq!(tank.valve(), Some(Valve::Shut));
        assert_eq!(tank.release(short), 0.0);
    }

    #[test]
    fn a_saved_open_accumulator_without_regulation_stays_open() {
        let mut tank = Instrument::new(Kind::Accumulator, Tuning::default());
        tank.operate_secondary();
        let mut saved = serde_json::to_value(&tank).unwrap();
        saved.as_object_mut().unwrap().remove("metered");
        let restored: Instrument = serde_json::from_value(saved).unwrap();
        assert_eq!(restored, tank);
    }

    #[test]
    fn working_the_pump_faster_than_it_refills_gains_nothing() {
        // Two seconds of strokes at different paces: what each delivers.
        let delivered = |every: f64| {
            let mut pump = Instrument::new(Kind::Pump, Tuning::default());
            let mut deck = deck();
            let mut total = 0.0;
            let mut time = 0.0;
            while time < 2.0 - 1e-9 {
                total += pump.next_gain().unwrap();
                assert_eq!(pump.actuate(&mut deck), Response::Accepted);
                pump.release(Duration::from_secs_f64(every));
                time += every;
            }
            total
        };
        let stroke = Tuning::default().stroke_percent;
        // A first stroke is always full.
        assert!((delivered(2.0) - stroke).abs() < 1e-9);
        let paced = delivered(PUMP_REFILL_SECONDS);
        let mashed = delivered(PUMP_REFILL_SECONDS / 4.0);
        assert!((paced - 5.0 * stroke).abs() < 1e-9, "{paced}");
        // Four times the presses add only the first stroke's head start.
        assert!(mashed < paced + stroke, "{mashed} vs {paced}");
    }

    #[test]
    fn logs_catch_late_burn_down_and_the_firebox_fills() {
        let tuning = Tuning::default();
        let mut stove = Instrument::new(Kind::Stove, tuning);
        let mut deck = deck();
        assert_eq!(stove.actuate(&mut deck), Response::Accepted);
        assert_eq!(stove.actuate(&mut deck), Response::Accepted);
        assert_eq!(stove.actuate(&mut deck), Response::Accepted);
        assert_eq!(stove.actuate(&mut deck), Response::Full);
        stove.advance(&mut deck, Duration::from_secs_f64(2.9));
        assert_eq!(deck.snapshot().charge_percent, 10.0);
        stove.advance(&mut deck, Duration::from_secs_f64(30.0));
        assert!(deck.snapshot().charge_percent > 60.0);
        assert!(stove.load() < 0.5);
        assert_eq!(stove.actuate(&mut deck), Response::Accepted);
    }

    #[test]
    fn winding_gets_harder_and_the_spring_runs_down_evenly() {
        let tuning = Tuning::default();
        let mut clock = Instrument::new(Kind::Clockwork, tuning);
        let mut deck = deck();
        clock.actuate(&mut deck);
        let first = clock.load();
        for _ in 0..20 {
            clock.actuate(&mut deck);
        }
        let before = clock.load();
        clock.actuate(&mut deck);
        assert!(
            clock.load() - before < first,
            "a tight spring takes less per turn"
        );
        // The release is flat: equal spans release equal charge.
        let start = deck.snapshot().charge_percent;
        clock.advance(&mut deck, Duration::from_secs(10));
        let one = deck.snapshot().charge_percent - start;
        clock.advance(&mut deck, Duration::from_secs(10));
        let two = deck.snapshot().charge_percent - start - one;
        assert!((one - two).abs() < 1e-9 && one > 0.0);
        while clock.actuate(&mut deck) == Response::Accepted {}
        assert!(clock.load() > 0.99);
    }

    #[test]
    fn the_deck_and_a_stove_agree_across_tick_sizes() {
        let tuning = Tuning {
            initial_percent: 4.0,
            cycle_seconds: 30.0,
            grace_seconds: 3.0,
            ..Tuning::default()
        };
        let run = |ticks: &[u64]| {
            let mut deck = Deck::demo(tuning).unwrap();
            let mut stove = Instrument::new(Kind::Stove, tuning);
            stove.actuate(&mut deck);
            stove.actuate(&mut deck);
            let mut spent = 0;
            let mut i = 0;
            while spent < 20_000 {
                let tick = ticks[i % ticks.len()].min(20_000 - spent);
                advance(&mut deck, &mut stove, Duration::from_millis(tick), 1.0);
                spent += tick;
                i += 1;
            }
            (deck.target(), deck.snapshot().charge_percent)
        };
        let steady = run(&[50]);
        // A stalled terminal used to let the deck downgrade before the fire's
        // charge for the same interval arrived.
        for ticks in [&[5_000][..], &[130, 7, 900, 2_400]] {
            let (target, charge) = run(ticks);
            assert_eq!(target, steady.0);
            assert!((charge - steady.1).abs() < 0.5, "{charge} vs {}", steady.1);
        }
    }

    #[test]
    fn an_open_damper_burns_hotter_and_shorter() {
        let tuning = Tuning::default();
        let burn = |open: bool| {
            let mut deck = deck();
            let mut stove = Instrument::new(Kind::Stove, tuning);
            stove.actuate(&mut deck);
            if open {
                stove.operate_secondary();
            }
            stove.advance(&mut deck, Duration::from_secs(13));
            (deck.snapshot().charge_percent, stove.stored_percent())
        };
        let (shut_charge, shut_left) = burn(false);
        let (open_charge, open_left) = burn(true);
        assert!(open_charge > shut_charge && open_left < shut_left);
        assert!((shut_charge + shut_left - (open_charge + open_left)).abs() < 1e-9);
    }

    #[test]
    fn stored_supply_survives_a_session_record() {
        let mut deck = deck();
        let mut stove = Instrument::new(Kind::Stove, Tuning::default());
        stove.actuate(&mut deck);
        stove.advance(&mut deck, Duration::from_secs(5));
        stove.actuate(&mut deck);
        stove.advance(&mut deck, Duration::from_millis(500));
        let text = serde_json::to_string(&stove).unwrap();
        let back: Instrument = serde_json::from_str(&text).unwrap();
        assert_eq!(back, stove);
        let Instrument::Stove { kindling, .. } = &back else {
            unreachable!()
        };
        assert_eq!(
            kindling.len(),
            1,
            "an unlit log keeps its remaining ignition time"
        );
    }

    #[test]
    fn a_log_catching_at_zero_gives_the_same_critical_time_at_any_frame_rate() {
        let tuning = Tuning {
            // Reaches 0.03% just as the first log catches, at three seconds.
            initial_percent: 3.0 * 100.0 / 90.0 + 0.03,
            ..Tuning::default()
        };
        let critical_at = |frame_ms: u64| {
            let mut deck = Deck::demo(tuning).unwrap();
            let mut stove = Instrument::new(Kind::Stove, tuning);
            stove.actuate(&mut deck);
            let mut now = 0;
            while now < 30_000 {
                advance(&mut deck, &mut stove, Duration::from_millis(frame_ms), 1.0);
                now += frame_ms;
                if matches!(
                    deck.snapshot().condition,
                    crate::engine::Condition::Critical { .. }
                ) {
                    return Some(now);
                }
            }
            None
        };
        let steady = critical_at(1);
        for frame in [16, 33, 50, 125] {
            let other = critical_at(frame);
            let apart = match (steady, other) {
                (Some(a), Some(b)) => a.abs_diff(b),
                (None, None) => 0,
                _ => u64::MAX,
            };
            assert!(apart <= 125, "{frame} ms frames: {other:?} vs {steady:?}");
        }
    }

    #[test]
    fn a_full_firebox_can_prepare_a_promotion_while_drain_is_paused() {
        let tuning = Tuning {
            cycle_seconds: 18.0,
            grace_seconds: 2.0,
            ..Tuning::default()
        };
        let mut deck = Deck::demo(tuning).unwrap();
        let mut stove = Instrument::new(Kind::Stove, tuning);
        advance(&mut deck, &mut stove, Duration::from_secs(20), 1.0);
        assert_eq!(deck.target().model, "Sonnet");
        for _ in 0..3 {
            assert_eq!(stove.actuate(&mut deck), Response::Accepted);
        }
        assert_eq!(stove.actuate(&mut deck), Response::Full);
        advance(&mut deck, &mut stove, Duration::from_millis(3_000), 0.0);
        assert_eq!(deck.target().model, "Sonnet");
        assert!((stove.stored_percent() - FIREBOX_PERCENT).abs() < 1e-8);
        advance(&mut deck, &mut stove, Duration::from_secs(2), 0.0);
        assert_eq!(deck.target().model, "Opus");
        assert!(stove.stored_percent() < FIREBOX_PERCENT - 18.0);
    }

    #[test]
    fn the_next_action_shows_resistance_and_momentum() {
        let mut deck = deck();
        let mut spring = Instrument::new(Kind::Clockwork, Tuning::default());
        let first = spring.next_gain().unwrap();
        for _ in 0..10 {
            spring.actuate(&mut deck);
        }
        assert!(spring.next_gain().unwrap() < first);
        let mut rotor = Instrument::new(Kind::Flywheel, Tuning::default());
        let from_rest = rotor.next_gain().unwrap();
        for _ in 0..3 {
            rotor.actuate(&mut deck);
        }
        assert!(rotor.next_gain().unwrap() > 4.0 * from_rest);
    }

    #[test]
    fn a_log_catches_sooner_on_a_burning_fire() {
        let mut deck = deck();
        let mut stove = Instrument::new(Kind::Stove, Tuning::default());
        stove.actuate(&mut deck);
        let Instrument::Stove { kindling, .. } = &stove else {
            unreachable!()
        };
        assert_eq!(kindling.as_slice(), [IGNITION_SECONDS]);
        stove.release(Duration::from_secs_f64(IGNITION_SECONDS + 1.0));
        stove.actuate(&mut deck);
        let Instrument::Stove { kindling, .. } = &stove else {
            unreachable!()
        };
        assert_eq!(kindling.as_slice(), [EMBER_IGNITION_SECONDS]);
    }

    #[test]
    fn flywheel_output_falls_with_speed_and_conserves_available_supply() {
        let mut flywheel = Instrument::new(Kind::Flywheel, Tuning::default());
        // A quick swipe across most of the drive.
        assert!(flywheel.drive(0.9, 4.5));
        let supply = flywheel.stored_percent();
        assert!(supply > 12.0 && supply < 18.0, "{supply}");
        let mut split = flywheel.clone();
        let first = split.release(Duration::from_secs(1));
        let second = split.release(Duration::from_secs(1));
        assert!(first > second);
        assert!((first + second - flywheel.release(Duration::from_secs(2))).abs() < 1e-9);
        assert!((supply - first - second - split.stored_percent()).abs() < 1e-9);
        assert!((flywheel.load() - split.load()).abs() < 1e-9);
        assert!(split.drive(-0.5, -2.5));
        assert!(split.stored_percent() < flywheel.stored_percent());
    }

    #[test]
    fn a_flywheel_freewheels_unless_the_hand_outruns_its_rim() {
        let speed = |instrument: &Instrument| instrument.load();
        let mut rotor = Instrument::new(Kind::Flywheel, Tuning::default());
        // A slow drag starts a resting rotor only up to the hand's speed.
        rotor.drive(0.5, 0.5);
        assert!(
            speed(&rotor) > 0.05 && speed(&rotor) <= 0.5 / 3.0,
            "{}",
            speed(&rotor)
        );
        rotor.drive(0.9, 4.5);
        rotor.drive(0.9, 4.5);
        let fast = speed(&rotor);
        assert!(fast > 0.85, "{fast}");
        // The same slow drag now slips on the faster rim.
        assert!(!rotor.drive(0.5, 0.5));
        assert_eq!(speed(&rotor), fast);
        // Dragging backward brakes, however slowly.
        assert!(rotor.drive(-0.6, -0.2));
        assert!(speed(&rotor) < fast * 0.5);
        assert!(!rotor.drive(0.0, 3.0));
    }

    #[test]
    fn unattended_catch_up_consumes_finite_supply_then_advances_the_rest() {
        for kind in [Kind::Pump, Kind::Stove, Kind::Clockwork, Kind::Flywheel] {
            let tuning = Tuning {
                cycle_seconds: 86_400.0,
                ..Tuning::default()
            };
            let mut deck = Deck::demo(tuning).unwrap();
            let mut instrument = Instrument::new(kind, tuning);
            instrument.actuate(&mut deck);
            advance(
                &mut deck,
                &mut instrument,
                Duration::from_secs(10 * 365 * 86_400),
                1.0,
            );
            assert_eq!(
                deck.snapshot().condition,
                crate::engine::Condition::Exhausted
            );
            assert_eq!(instrument.stored_percent(), 0.0);
        }
    }

    #[test]
    fn burning_is_independent_of_tick_size() {
        let tuning = Tuning::default();
        let (mut a, mut b) = (deck(), deck());
        let mut one = Instrument::new(Kind::Stove, tuning);
        let mut many = Instrument::new(Kind::Stove, tuning);
        one.actuate(&mut a);
        many.actuate(&mut b);
        one.advance(&mut a, Duration::from_secs(20));
        for _ in 0..400 {
            many.advance(&mut b, Duration::from_millis(50));
        }
        let delta = a.snapshot().charge_percent - b.snapshot().charge_percent;
        assert!(delta.abs() < 1e-6, "{delta}");
    }
}
