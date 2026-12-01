//! Operator instruments: how an operator's actions become charge over time.

use crate::engine::{Deck, Tuning};
use serde::Serialize;
use std::time::Duration;

/// Charge in one log.
pub const LOG_PERCENT: f64 = 35.0;
/// The firebox holds three logs' worth of fuel, burning or waiting.
pub const FIREBOX_PERCENT: f64 = 3.0 * LOG_PERCENT;
/// Seconds before a new log catches.
pub const IGNITION_SECONDS: f64 = 3.0;
/// Burning fuel releases charge with this time constant, as a share of the cycle.
const BURN_SHARE_OF_CYCLE: f64 = 25.0 / 90.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Pump,
    Stove,
}

impl Kind {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "pump" => Some(Self::Pump),
            "stove" => Some(Self::Stove),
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

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "instrument", rename_all = "snake_case")]
pub enum Instrument {
    /// Each stroke supplies its charge at once.
    Pump { stroke_percent: f64 },
    /// Logs burn down and supply charge over time.
    Stove {
        fuel_percent: f64,
        /// Seconds until each waiting log catches.
        kindling: Vec<f64>,
        burn_seconds: f64,
        /// Charge released by the last advance, per second.
        output_per_second: f64,
    },
}

impl Instrument {
    pub fn new(kind: Kind, tuning: Tuning) -> Self {
        match kind {
            Kind::Pump => Self::Pump {
                stroke_percent: tuning.stroke_percent,
            },
            Kind::Stove => Self::Stove {
                fuel_percent: 0.0,
                kindling: Vec::new(),
                burn_seconds: tuning.cycle_seconds * BURN_SHARE_OF_CYCLE,
                output_per_second: 0.0,
            },
        }
    }

    pub fn kind(&self) -> Kind {
        match self {
            Self::Pump { .. } => Kind::Pump,
            Self::Stove { .. } => Kind::Stove,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Pump { .. } => "PUMP",
            Self::Stove { .. } => "STOVE",
        }
    }

    /// The verb on the instrument's control.
    pub fn action(&self) -> &'static str {
        match self {
            Self::Pump { .. } => "PUMP",
            Self::Stove { .. } => "ADD LOG",
        }
    }

    pub fn actuate(&mut self, deck: &mut Deck) -> Response {
        match self {
            Self::Pump { stroke_percent } => {
                deck.supply(*stroke_percent);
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
                kindling.push(IGNITION_SECONDS);
                Response::Accepted
            }
        }
    }

    /// Advances the instrument in real time and supplies what it released.
    pub fn advance(&mut self, deck: &mut Deck, elapsed: Duration) {
        let Self::Stove {
            fuel_percent,
            kindling,
            burn_seconds,
            output_per_second,
        } = self
        else {
            return;
        };
        let total = elapsed.as_secs_f64();
        let mut left = total;
        let mut released = 0.0;
        // Burn piecewise between ignitions so the result is independent of tick size.
        while left > 0.0 {
            let next = kindling.iter().copied().fold(f64::INFINITY, f64::min);
            let span = next.min(left);
            let burned = *fuel_percent * (1.0 - (-span / *burn_seconds).exp());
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
        if released > 0.0 {
            deck.supply(released);
        }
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
