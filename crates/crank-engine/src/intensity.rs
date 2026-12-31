//! The rider's ERG intensity ± (DESIGN §5.2, ADR-0002 §7 item 1; owner ruling 2026-12-30,
//! #761).
//!
//! The rider moves a cumulative offset in steps of [`STEP_PCT`], within
//! [`MIN_PCT`]`..=`[`MAX_PCT`] (10 presses down, 5 up). The engine owns the step and the
//! bounds: a command carries a direction, never a value, so no client can send an offset the
//! design does not allow, and a press at a bound is refused
//! ([`CommandError::IntensityAtBound`](crate::CommandError::IntensityAtBound)).
//!
//! The offset composes with the coach's change by addition, as ADR-0002 §7 item 1 states:
//! controlled target = block target × (1 + rider offset + coach change), then rounded and
//! clamped to the health cap and the trainer's range by the policy ([`controlled_line`]).

/// One press of Intensity − / + (DESIGN §7.2). On the wire `"up"` / `"down"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum IntensityStep {
    /// Intensity +: harder by one step.
    Up,
    /// Intensity −: easier by one step.
    Down,
}

/// The size of one step, percent of the planned target.
pub const STEP_PCT: i8 = 5;
/// The lowest offset, percent: ten presses down.
pub const MIN_PCT: i8 = -50;
/// The highest offset, percent: five presses up.
pub const MAX_PCT: i8 = 25;

/// The rider's cumulative offset, percent of the planned target: always a multiple of
/// [`STEP_PCT`] within [`MIN_PCT`]`..=`[`MAX_PCT`] (only [`RiderOffset::step`] changes it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RiderOffset(i8);

impl RiderOffset {
    /// No adjustment.
    pub const ZERO: Self = Self(0);
    /// The offset, percent.
    #[must_use]
    pub fn pct(self) -> i8 {
        self.0
    }
    /// The offset one step on, or `None` at the bound in that direction.
    #[must_use]
    pub fn step(self, step: IntensityStep) -> Option<Self> {
        let next = match step {
            IntensityStep::Up => self.0.checked_add(STEP_PCT)?,
            IntensityStep::Down => self.0.checked_sub(STEP_PCT)?,
        };
        (MIN_PCT..=MAX_PCT).contains(&next).then_some(Self(next))
    }
}

/// ADR-0002 §7 item 1 before its rounding and clamp: the planned target `planned_w` with the
/// rider's offset and the coach's change, both percent of the planned target, added. The coach's
/// change is 0 until the engine applies one (#248).
#[must_use]
pub fn controlled_line(planned_w: f64, rider_pct: i8, coach_pct: f64) -> f64 {
    planned_w * (1.0 + (f64::from(rider_pct) + coach_pct) / 100.0)
}
