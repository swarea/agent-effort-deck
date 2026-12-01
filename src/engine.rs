use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, time::Duration};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capability {
    pub model: String,
    pub effort: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tier {
    pub model: String,
    pub efforts: Vec<String>,
}

impl Tier {
    pub fn new(model: &str, efforts: &[&str]) -> Self {
        Self {
            model: model.into(),
            efforts: efforts.iter().map(|effort| (*effort).into()).collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tuning {
    pub cycle_seconds: f64,
    pub stroke_percent: f64,
    pub grace_seconds: f64,
    pub initial_percent: f64,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            cycle_seconds: 90.0,
            stroke_percent: 6.0,
            grace_seconds: 10.0,
            initial_percent: 100.0,
        }
    }
}

impl Tuning {
    pub fn validate(self) -> Result<()> {
        ensure!(
            (1.0..=86_400.0).contains(&self.cycle_seconds),
            "cycle must be 1–86400 seconds"
        );
        ensure!(
            (0.1..=100.0).contains(&self.stroke_percent),
            "stroke must be 0.1–100 percent"
        );
        ensure!(
            (0.1..=3600.0).contains(&self.grace_seconds),
            "grace must be 0.1–3600 seconds"
        );
        ensure!(
            (0.0..=100.0).contains(&self.initial_percent),
            "initial charge must be 0–100 percent"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum Condition {
    Available,
    Critical { seconds_left: f64 },
    Exhausted,
}

#[derive(Serialize)]
pub struct Snapshot {
    pub tier: usize,
    pub tier_count: usize,
    pub charge_percent: f64,
    pub condition: Condition,
    pub target: Capability,
    /// Progress toward promotion, 0–1, below the top tier.
    pub promotion: Option<f64>,
}

/// The deck's position, restored exactly when a managed session resumes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub tier: usize,
    #[serde(alias = "energy_percent")]
    pub charge_percent: f64,
    pub effort: usize,
    pub condition: Condition,
    pub surplus_percent: f64,
}

/// Charge supplied beyond full, in the top band, that promotes one tier.
/// With the default pump this is three strokes at full charge.
pub const PROMOTION_SURPLUS: f64 = 18.0;
pub const PROMOTION_FLOOR: f64 = 95.0;
/// Charge that ends a critical or exhausted state: one default pump stroke.
pub const RECOVERY_PERCENT: f64 = 5.0;
const HYSTERESIS: f64 = 2.0;

pub struct Deck {
    tiers: Vec<Tier>,
    tuning: Tuning,
    index: usize,
    charge: f64,
    effort: usize,
    condition: Condition,
    surplus: f64,
}

impl Deck {
    pub fn new(tiers: Vec<Tier>, tuning: Tuning) -> Result<Self> {
        tuning.validate()?;
        ensure!(!tiers.is_empty(), "at least one model tier is required");
        let mut seen = HashSet::new();
        for tier in &tiers {
            ensure!(
                !tier.model.is_empty() && seen.insert(&tier.model),
                "model tiers must be distinct and nonempty"
            );
            let unique: HashSet<_> = tier.efforts.iter().collect();
            ensure!(
                !tier.efforts.is_empty()
                    && unique.len() == tier.efforts.len()
                    && tier.efforts.iter().all(|effort| !effort.is_empty()),
                "{} requires a nonempty list of distinct efforts",
                tier.model
            );
        }
        let charge = tuning.initial_percent;
        let effort = ((charge / 100.0 * tiers[0].efforts.len() as f64) as usize)
            .min(tiers[0].efforts.len() - 1);
        let condition = if charge == 0.0 {
            Condition::Critical {
                seconds_left: tuning.grace_seconds,
            }
        } else {
            Condition::Available
        };
        Ok(Self {
            tiers,
            tuning,
            index: 0,
            charge,
            effort,
            condition,
            surplus: 0.0,
        })
    }

    pub fn restore(tiers: Vec<Tier>, tuning: Tuning, saved: Saved) -> Result<Self> {
        let mut deck = Self::new(tiers, tuning)?;
        ensure!(
            saved.tier < deck.tiers.len()
                && saved.effort < deck.tiers[saved.tier].efforts.len()
                && (0.0..=100.0).contains(&saved.charge_percent)
                && (0.0..PROMOTION_SURPLUS).contains(&saved.surplus_percent)
                && match saved.condition {
                    Condition::Critical { seconds_left } =>
                        (0.0..=tuning.grace_seconds).contains(&seconds_left)
                            && saved.charge_percent < RECOVERY_PERCENT,
                    Condition::Exhausted => saved.charge_percent < RECOVERY_PERCENT,
                    Condition::Available => true,
                },
            "saved deck state does not fit its tiers"
        );
        deck.index = saved.tier;
        deck.charge = saved.charge_percent;
        deck.effort = saved.effort;
        deck.condition = saved.condition;
        deck.surplus = saved.surplus_percent;
        Ok(deck)
    }

    /// Places a saved deck onto new tiers after the host's catalog changed:
    /// the same position, charge and condition, with the effort recomputed
    /// for the new tier from below, so nothing is refilled.
    pub fn rebase(tiers: Vec<Tier>, tuning: Tuning, saved: Saved) -> Result<Self> {
        let mut deck = Self::new(tiers, tuning)?;
        deck.index = saved.tier.min(deck.tiers.len() - 1);
        deck.charge = saved.charge_percent.clamp(0.0, 100.0);
        deck.condition = saved.condition;
        deck.effort = 0;
        deck.surplus = 0.0;
        deck.update_effort();
        Ok(deck)
    }

    pub fn save(&self) -> Saved {
        Saved {
            tier: self.index,
            charge_percent: self.charge,
            effort: self.effort,
            condition: self.condition,
            surplus_percent: self.surplus,
        }
    }

    pub fn tiers(&self) -> &[Tier] {
        &self.tiers
    }

    pub fn tuning(&self) -> Tuning {
        self.tuning
    }

    /// Orders targets by capability: a higher tier outranks any effort below it.
    pub fn rank(&self) -> usize {
        (self.tiers.len() - self.index) * 1000 + self.effort
    }

    pub fn demo(tuning: Tuning) -> Result<Self> {
        Self::new(
            vec![
                Tier::new("Opus", &["low", "medium", "high", "max"]),
                Tier::new("Sonnet", &["low", "medium", "high"]),
                Tier::new("Haiku", &["low"]),
            ],
            tuning,
        )
    }

    /// Advance at a constant net rate. Charge and grace use different clocks:
    /// inflow is supplied in real time, while `drain` scales the deck clock.
    pub fn advance_with(&mut self, elapsed: Duration, drain: f64, inflow: f64) {
        let mut left = elapsed.as_secs_f64();
        if left == 0.0 {
            return;
        }
        let rate = inflow / left - drain * 100.0 / self.tuning.cycle_seconds;
        while left > 0.0 {
            match self.condition {
                Condition::Available if rate >= 0.0 => {
                    if rate == 0.0 {
                        return;
                    }
                    let promotion = (100.0 - self.charge + PROMOTION_SURPLUS - self.surplus) / rate;
                    if self.index == 0 || left < promotion {
                        self.add_charge(left * rate);
                        return;
                    }
                    left -= promotion;
                    self.switch(self.index - 1);
                }
                Condition::Available => {
                    let zero = self.charge / -rate;
                    if left + 1e-9 < zero {
                        self.charge += left * rate;
                        if self.charge < PROMOTION_FLOOR {
                            self.surplus = 0.0;
                        }
                        self.update_effort();
                        return;
                    }
                    left = (left - zero).max(0.0);
                    self.charge = 0.0;
                    self.effort = 0;
                    self.surplus = 0.0;
                    self.condition = Condition::Critical {
                        seconds_left: self.tuning.grace_seconds,
                    };
                }
                Condition::Critical { seconds_left } => {
                    let expires = if drain > 0.0 {
                        seconds_left / drain
                    } else {
                        f64::INFINITY
                    };
                    let recovers = self.seconds_to_recover(rate);
                    let span = left.min(expires).min(recovers);
                    self.charge = (self.charge + span * rate).max(0.0);
                    left -= span;
                    if recovers <= span {
                        self.finish_recovery();
                    } else if expires <= span {
                        if self.index + 1 == self.tiers.len() {
                            self.condition = Condition::Exhausted;
                        } else {
                            self.switch(self.index + 1);
                        }
                    } else {
                        self.condition = Condition::Critical {
                            seconds_left: seconds_left - span * drain,
                        };
                        return;
                    }
                }
                Condition::Exhausted => {
                    let recovers = self.seconds_to_recover(rate);
                    let span = left.min(recovers);
                    self.charge = (self.charge + span * rate).max(0.0);
                    if recovers <= span {
                        self.finish_recovery();
                        left -= span;
                    } else {
                        return;
                    }
                }
            }
        }
    }

    fn seconds_to_recover(&self, rate: f64) -> f64 {
        if rate > 0.0 {
            (RECOVERY_PERCENT - self.charge).max(0.0) / rate
        } else {
            f64::INFINITY
        }
    }

    fn finish_recovery(&mut self) {
        self.condition = Condition::Available;
        self.charge = self.charge.max(RECOVERY_PERCENT);
        self.update_effort();
    }

    fn add_charge(&mut self, percent: f64) {
        let total = self.charge + percent;
        if self.index > 0 {
            self.surplus += (total - 100.0).max(0.0);
            if self.surplus >= PROMOTION_SURPLUS - 1e-9 {
                self.switch(self.index - 1);
                return;
            }
        }
        self.charge = total.min(100.0);
        if self.condition == Condition::Available || self.charge >= RECOVERY_PERCENT - 1e-9 {
            self.condition = Condition::Available;
            self.update_effort();
        }
    }

    pub fn supply(&mut self, percent: f64) {
        if !percent.is_finite() || percent <= 0.0 {
            return;
        }
        self.add_charge(percent);
    }

    fn switch(&mut self, index: usize) {
        self.index = index;
        self.charge = 100.0;
        self.effort = self.tier().efforts.len() - 1;
        self.condition = Condition::Available;
        self.surplus = 0.0;
    }

    fn update_effort(&mut self) {
        let count = self.tier().efforts.len();
        while self.effort > 0 && self.charge < effort_threshold(self.effort, count) {
            self.effort -= 1;
        }
        while self.effort + 1 < count
            && self.charge >= (effort_threshold(self.effort + 1, count) + HYSTERESIS).min(100.0)
        {
            self.effort += 1;
        }
    }

    pub fn tier(&self) -> &Tier {
        &self.tiers[self.index]
    }

    pub fn target(&self) -> Capability {
        Capability {
            model: self.tier().model.clone(),
            effort: self.tier().efforts[self.effort].clone(),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            tier: self.index + 1,
            tier_count: self.tiers.len(),
            charge_percent: self.charge,
            condition: self.condition,
            target: self.target(),
            promotion: (self.index > 0).then_some(self.surplus / PROMOTION_SURPLUS),
        }
    }
}

pub fn effort_threshold(index: usize, count: usize) -> f64 {
    100.0 * index as f64 / count as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new() -> Deck {
        Deck::demo(Tuning {
            cycle_seconds: 20.0,
            grace_seconds: 3.0,
            ..Tuning::default()
        })
        .unwrap()
    }

    fn advance(deck: &mut Deck, seconds: f64) {
        deck.advance_with(Duration::from_secs_f64(seconds), 1.0, 0.0);
    }

    #[test]
    fn grace_recovery_and_independent_ranges() {
        let mut deck = new();
        advance(&mut deck, 20.0);
        assert_eq!(
            deck.target(),
            Capability {
                model: "Opus".into(),
                effort: "low".into()
            }
        );
        assert_eq!(deck.condition, Condition::Critical { seconds_left: 3.0 });
        advance(&mut deck, 2.9);
        deck.supply(6.0);
        assert_eq!(deck.condition, Condition::Available);
        advance(&mut deck, 4.2);
        assert_eq!(deck.target().model, "Sonnet");
        assert_eq!(deck.target().effort, "high");
        assert_eq!(deck.charge, 100.0);
        advance(&mut deck, 23.0);
        assert_eq!(deck.target().effort, "low");
        assert_eq!(deck.charge, 100.0);
        advance(&mut deck, 90.0);
        assert_eq!(deck.condition, Condition::Exhausted);
        deck.supply(6.0);
        assert_eq!(deck.condition, Condition::Available);
        assert_eq!(deck.target().model, "Haiku");
    }

    #[test]
    fn extra_strokes_promote_and_leaving_the_top_band_clears_progress() {
        let mut deck = new();
        advance(&mut deck, 23.0);
        deck.supply(6.0);
        advance(&mut deck, 1.2);
        assert_eq!(deck.surplus, 0.0);
        deck.supply(6.0);
        assert_eq!(deck.surplus, 0.0);
        for _ in 0..2 {
            deck.supply(6.0);
        }
        assert_eq!(deck.target().model, "Sonnet");
        deck.supply(6.0);
        assert_eq!(deck.target().model, "Opus");
        assert_eq!(deck.charge, 100.0);
    }

    #[test]
    fn separates_falling_and_rising_thresholds() {
        let mut deck = new();
        advance(&mut deck, 5.2);
        assert_eq!(deck.target().effort, "high");
        deck.supply(2.0);
        assert_eq!(deck.target().effort, "high");
        deck.supply(1.0);
        assert_eq!(deck.target().effort, "max");
    }

    #[test]
    fn surplus_from_small_supplies_promotes_and_restore_is_exact() {
        let mut deck = new();
        advance(&mut deck, 23.0);
        assert_eq!(deck.target().model, "Sonnet");
        // A continuous source supplies many small additions at full charge.
        for _ in 0..17 {
            deck.supply(1.0);
        }
        assert_eq!(deck.target().model, "Sonnet");
        let saved = deck.save();
        let mut copy = Deck::restore(deck.tiers().to_vec(), deck.tuning(), saved).unwrap();
        assert_eq!(copy.save(), saved);
        copy.supply(1.0);
        assert_eq!(copy.target().model, "Opus");
        assert!(copy.rank() > deck.rank());
    }

    #[test]
    fn rebasing_keeps_position_and_charge_without_refilling() {
        let mut deck = new();
        advance(&mut deck, 23.0 + 12.0);
        let saved = deck.save();
        assert_eq!((saved.tier, saved.condition), (1, Condition::Available));
        let tiers = vec![
            Tier::new("A", &["low", "high"]),
            Tier::new("B", &["low", "medium", "high"]),
        ];
        let rebased = Deck::rebase(tiers, deck.tuning(), saved).unwrap();
        assert_eq!(rebased.target().model, "B");
        assert_eq!(rebased.snapshot().charge_percent, saved.charge_percent);
        assert_eq!(rebased.target().effort, "medium");
    }

    #[test]
    fn a_trickle_does_not_hold_off_the_downgrade() {
        let mut deck = new();
        advance(&mut deck, 20.0);
        assert!(matches!(deck.condition, Condition::Critical { .. }));
        // A slow source keeps supplying a little; the grace period still runs out.
        for _ in 0..31 {
            deck.supply(0.1);
            advance(&mut deck, 0.1);
        }
        assert_eq!(deck.target().model, "Sonnet");
        let mut deck = new();
        advance(&mut deck, 21.0);
        deck.supply(3.0);
        assert!(matches!(deck.condition, Condition::Critical { .. }));
        deck.supply(2.0);
        assert_eq!(deck.condition, Condition::Available);
        assert_eq!(deck.target().model, "Opus");
    }

    #[test]
    fn continuous_flow_crosses_recovery_and_downgrade_without_losing_time() {
        let check = |start, seconds: f64, supply_rate, drain, model, charge: f64| {
            for interval in [seconds, 0.05] {
                let mut deck = new();
                advance(&mut deck, start);
                for _ in 0..(seconds / interval).round() as usize {
                    deck.advance_with(
                        Duration::from_secs_f64(interval),
                        drain,
                        interval * supply_rate,
                    );
                }
                assert_eq!(deck.target().model, model);
                assert_eq!(deck.condition, Condition::Available);
                assert!((deck.charge - charge).abs() < 1e-8, "{}", deck.charge);
            }
        };
        // 4%/s net drain hits zero at 25s, grace expires at 28s, then 8% drains.
        check(0.0, 30.0, 1.0, 1.0, "Sonnet", 92.0);
        // 4%/s net supply recovers from critical at 1.25s, before grace expires.
        check(20.0, 4.0, 9.0, 1.0, "Opus", 16.0);
        // A provider block pauses deck time while the instrument can recover it.
        check(22.9, 4.0, 4.0, 0.0, "Opus", 16.0);
    }

    #[test]
    fn elapsed_time_crosses_multiple_boundaries() {
        let mut batch = new();
        let mut split = new();
        advance(&mut batch, 48.0);
        for _ in 0..480 {
            advance(&mut split, 0.1);
        }
        assert_eq!(batch.target(), split.target());
        assert!((batch.charge - split.charge).abs() < 1e-8);
    }
}
