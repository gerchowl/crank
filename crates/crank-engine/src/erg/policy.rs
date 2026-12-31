//! [`ErgPolicy`]: the control policy of ADR-0002 §7, as decided.
//!
//! Per tick the policy answers one question, "what mode do we want now?":
//!
//! 0. **User pause** (DESIGN §5.2, #264): `Resistance { 0 }`, the same 0 % resistance command
//!    as a release (ADR-0002 §7.4); a soft start is owed on resume.
//! 1. **Free / no block** (§7.9): `Free` (explicit flat-road SIM). Leaving it owes a soft start.
//! 2. **Release** (§7.4): cadence < `release_rpm` for `release_after_s` with a target > 0 →
//!    `Resistance { 0 }`; cadence ≥ `reengage_rpm` for `reengage_after_s` re-engages with a soft
//!    start. The block timer is not touched. The four values and the switch are the ride's
//!    [`ErgTuning`] (ADR-0001 §7.2; defaults 30 rpm / 5 s and 45 rpm / 1.5 s, #589).
//! 3. **Soft start** (§7.5, #231): owed at ride start (#250: a start is a reconnect), after a
//!    loss epoch, after leaving free/SIM, after a release and after a user pause. Until a pedalling sample: `Erg { 0 }`; then five 1 Hz steps from the 3 s power
//!    to the block target. A running ramp holds its last step while samples are missing and
//!    restarts from the then-current 3 s power. The debt survives a Free block: a loss during
//!    `Free` is repaid when the next ERG block starts (§7.5 item 5, #218).
//! 4. **Target**: the block line (ramps move once per second, §7.3) times (1 + the rider's
//!    intensity offset), rounded to 1 W ([`crate::intensity`], §7 item 1, #761). A change of
//!    the offset is a §7.8 (b) discontinuity: 5 s of settle from the tick it applies, the
//!    first ERG tick after the press (not a paused, released, free or skipped one). A soft
//!    start running when it changes continues at its progress towards the new target, as a
//!    block change does (DESIGN §17.3).
//! 5. **Health cap** (DESIGN §15.2): every ERG command is clamped to `capW`, the ramp from an
//!    above-cap origin included: the cap is on actual power, so the soft start may not
//!    command what the rider happens to be producing.
use crate::control::{PolicyContext, PolicyStatus, SOFT_START_TICKS, TargetPolicy};
use crate::erg::TrainerFollowing;
use crate::erg::compliance::{
    ADJUST_SETTLE_TICKS, Accumulator, BLOCK_SETTLE_TICKS, ENGAGE_SETTLE_TICKS, TickCause, TickFacts,
};
use crate::intensity::controlled_line;
use crate::ticks::TICKS_PER_SECOND;
use crate::tuning::{ErgTuning, ticks};
use crank_devices::ControlMode;
use crank_domain::workout::{FlatBlock, Phase};

/// The §7.4 release criteria of one ride, from its [`ErgTuning`], in ticks.
#[derive(Clone, Copy, Debug)]
struct Release {
    enabled: bool,
    below_rpm: u8,
    below_ticks: u64,
    reengage_rpm: u8,
    reengage_ticks: u64,
}

#[derive(Clone, Copy, Debug)]
struct Ramp {
    start: u64,
    origin: f64,
}
/// The block the policy last saw.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Previous {
    /// None yet.
    Nothing,
    /// An ERG block: its index and its end target, W.
    Erg { index: usize, end_w: f64 },
    /// A free block, or a ride without blocks. Leaving it owes a soft start, which settles the
    /// next ERG block (§7.8 c), so its target is no boundary discontinuity.
    Free,
}

/// The ERG policy. Stateful: one per ride.
#[derive(Debug)]
pub struct ErgPolicy {
    link_epoch: u64,
    /// A soft start is owed (see the module docs).
    owed: bool,
    /// The block target the owed soft start is heading for, set on a tick that sends ERG while
    /// one is owed and cleared at the start of every `desired` (#329).
    soft_target: Option<u16>,
    ramp: Option<Ramp>,
    release: Release,
    released: bool,
    /// A release (§7.4) is in force or its re-engage has not settled yet: from the release
    /// until the soft start after its re-engage is over and its settle has run out. Its
    /// seconds are class 5 (ADR-0009 §2.3.2), not settling.
    after_release: bool,
    low: u64,
    high: u64,
    /// The block of the last tick that was not paused by the rider.
    previous: Previous,
    /// The controlled target of the last ERG tick accounted.
    last_target: Option<f64>,
    /// The rider's intensity offset of the last tick seen, percent.
    rider_pct: i8,
    /// Settle seconds are excluded from compliance: ticks `settle.0 .. settle.1`.
    settle: (u64, u64),
    compliance: Accumulator,
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "value is rounded and clamped into 0..=u16::MAX first"
)]
fn watts(w: f64, max: u16) -> u16 {
    w.round().clamp(0.0, f64::from(max)) as u16
}
#[expect(clippy::cast_precision_loss, reason = "tick counts fit f64 exactly")]
fn seconds(ticks: u64) -> f64 {
    (ticks / TICKS_PER_SECOND) as f64
}

impl Default for ErgPolicy {
    /// A policy with the default tuning.
    fn default() -> Self {
        Self::new(&ErgTuning::default())
    }
}

impl ErgPolicy {
    /// A policy at ride start. **A ride start is a reconnect** (ADR-0002 §7.5 and §7.8 c as
    /// amended 2026-10-14, #250): the soft start is owed from the first tick, so `Erg { 0 }`
    /// is held until the first pedalling sample, then the 5 s ramp runs from the 3 s power,
    /// and the 10 s of settle are excluded from compliance. A first block that is free or
    /// SIM sends no ERG; the debt is repaid at the next ERG block (§7.5 item 5).
    ///
    /// `tuning` sets the §7.4 release; it is expected validated
    /// ([`Tuning::validate`](crate::tuning::Tuning::validate), which the engine's `Load` does).
    #[must_use]
    pub fn new(tuning: &ErgTuning) -> Self {
        Self {
            link_epoch: 0,
            owed: true,
            soft_target: None,
            ramp: None,
            release: Release {
                enabled: tuning.release_enabled,
                below_rpm: tuning.release_rpm,
                below_ticks: ticks(tuning.release_after_s),
                reengage_rpm: tuning.reengage_rpm,
                reengage_ticks: ticks(tuning.reengage_after_s),
            },
            released: false,
            after_release: false,
            low: 0,
            high: 0,
            previous: Previous::Nothing,
            last_target: None,
            rider_pct: 0,
            settle: (0, 0),
            compliance: Accumulator::default(),
        }
    }
    /// A policy with nothing owed, for tests of the block line alone.
    #[cfg(test)]
    pub(crate) fn settled() -> Self {
        Self {
            owed: false,
            ..Self::default()
        }
    }
    /// A discontinuity: ticks `from..until` are settle, joined to a window still running.
    fn settle(&mut self, now: u64, from: u64, until: u64) {
        self.settle = if now < self.settle.1 {
            (self.settle.0.min(from), self.settle.1.max(until))
        } else {
            (from, until)
        };
    }
    /// The rider's ± changed the target (§7.8 b): 5 s of settle from this tick, the first
    /// that applies the new offset (ADR-0002 §7 item 1: "from the tick it applies"). Called
    /// only on ticks that apply an ERG target: a press while paused, released, in a free
    /// block or with no control sendable is taken by the engine but applies, and starts its
    /// settle, on the first ERG tick after it.
    fn track_offset(&mut self, ctx: &PolicyContext<'_>) {
        if ctx.rider_pct != self.rider_pct {
            self.rider_pct = ctx.rider_pct;
            self.settle(ctx.tick, ctx.tick, ctx.tick + ADJUST_SETTLE_TICKS);
        }
    }
    /// Release / re-engage on held cadence (§7.4). The release criterion is judged against
    /// what is *applied on the trainer*, not against the policy's own target, owed or flow
    /// state: whenever the last command is a non-zero `Erg` and cadence (unknown counts as
    /// 0) stays below the release cadence for the release dwell, release (architect decision,
    /// round 5; ADR-0002 §7.4, §7.5 "no torque on a rider who is not pedalling"). A release is
    /// left only by the re-engage cadence held for its dwell, in any block kind, and then by
    /// the §7.5 soft start. With the release switched off (`release_enabled = false`) it never
    /// starts.
    fn update_release(&mut self, ctx: &PolicyContext<'_>, in_erg: bool) {
        let cadence = ctx.cadence_rpm;
        let r = self.release;
        if self.released {
            self.high = if cadence.is_some_and(|c| c >= r.reengage_rpm) {
                self.high + 1
            } else {
                0
            };
            if self.high >= r.reengage_ticks {
                self.released = false;
                // Re-engaged outside ERG (a free block, a pause): the soft start that follows
                // is owed for leaving ERG, a settle of its own (class 4), not the release's.
                if !in_erg {
                    self.after_release = false;
                }
                self.owed = true;
                self.ramp = None;
                self.low = 0;
            }
        } else if in_erg && r.enabled {
            let torque =
                matches!(ctx.last_sent, Some(ControlMode::Erg { target_w }) if target_w > 0);
            self.low = if torque && cadence.is_none_or(|c| c < r.below_rpm) {
                self.low + 1
            } else {
                0
            };
            if self.low >= r.below_ticks {
                self.released = true;
                self.after_release = true;
                self.high = 0;
            }
        }
    }
    /// Leaving ERG (a free or SIM block) owes a soft start on return. A release is *kept*:
    /// it is left only through §7.4 (the re-engage criterion).
    fn leave_erg(&mut self) {
        self.owed = true;
        self.ramp = None;
        self.low = 0;
    }
    /// Account tick `ctx.tick` for compliance. `target_w` is the controlled target the
    /// rider was given, `None` outside ERG.
    fn account(&mut self, ctx: &PolicyContext<'_>, target_w: Option<f64>) {
        self.account_tick(ctx, target_w, true);
    }
    /// [`Self::account`]; without `engaged` no control could be sent on the tick, so an ERG
    /// tick nothing else excludes is settling: the target has not been applied (ADR-0009
    /// §2.3.2, class 4).
    fn account_tick(&mut self, ctx: &PolicyContext<'_>, target_w: Option<f64>, engaged: bool) {
        let settling = self.owed || (self.settle.0..self.settle.1).contains(&ctx.tick);
        if self.after_release && !self.released && !settling {
            self.after_release = false;
        }
        let cause = if !ctx.riding {
            TickCause::Paused
        } else if target_w.is_none() {
            TickCause::NoTarget
        } else if ctx.following == TrainerFollowing::NotFollowing {
            TickCause::NotFollowing
        } else if ctx.following == TrainerFollowing::Suspect {
            TickCause::Suspect
        } else if self.after_release {
            TickCause::Released
        } else if settling || !engaged {
            TickCause::Settling
        } else {
            TickCause::Erg
        };
        if target_w.is_some() {
            self.last_target = target_w;
        }
        self.compliance.tick(
            ctx.tick,
            TickFacts {
                cause,
                power_3s_w: ctx.power_3s_w,
                target_w,
            },
        );
    }
}

/// The block line at the context's tick with the rider's offset (§7 item 1), rounded to 1 W
/// and clamped to the cap and the driver's range (§7.3, DESIGN §15.2), and that bound.
fn line_target(ctx: &PolicyContext<'_>, block: &FlatBlock) -> (f64, u16) {
    let frac = if block.dur_s > 0.0 {
        (seconds(ctx.block_elapsed_ticks) / block.dur_s).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let line = block.power_from + (block.power_to - block.power_from) * frac;
    let max = bound(ctx);
    (adjusted(ctx, line, max), max)
}
/// The cap in force, or the driver's range without one.
fn bound(ctx: &PolicyContext<'_>) -> u16 {
    ctx.cap_w
        .map_or(ctx.max_target_w, |c| c.min(ctx.max_target_w))
}
/// A planned target with the rider's offset, rounded and clamped to `max`. The coach's change
/// is 0 until #248 applies one.
fn adjusted(ctx: &PolicyContext<'_>, planned_w: f64, max: u16) -> f64 {
    f64::from(watts(controlled_line(planned_w, ctx.rider_pct, 0.0), max))
}

impl TargetPolicy for ErgPolicy {
    fn desired(&mut self, ctx: &PolicyContext<'_>) -> Option<ControlMode> {
        self.soft_target = None;
        // A link epoch (any applied transition, or 8 silent ticks) forgets what was learned
        // on the old link and owes a soft start (#231: 0 W until a new-epoch sample with
        // cadence > 0, then five steps). It never re-engages by itself: a release is left
        // only by the §7.4 re-engage criterion, and then by the §7.5 soft start.
        if ctx.link_epoch != self.link_epoch {
            self.link_epoch = ctx.link_epoch;
            self.owed = true;
            self.ramp = None;
            self.low = 0;
            self.high = 0;
        }
        if ctx.user_paused {
            // DESIGN §5.2 "Paused (user)": "While paused the trainer is at 0 % resistance;
            // ERG re-engages with the soft start" (#264). The command is ADR-0002 §7.4's
            // `Resistance { 0 }`; resume owes the §7.5 soft start (0 W until a pedalling
            // sample, then the ramp; settle excluded, §7.8 c). A release is kept and left
            // only by §7.4, also while paused.
            self.leave_erg();
            self.update_release(ctx, false);
            self.account(ctx, None);
            return Some(ControlMode::Resistance { pct: 0.0 });
        }
        let Some(block) = ctx.block.filter(|b| b.phase != Phase::Free) else {
            // On the boundary tick from an ERG block the engine has already advanced the index,
            // but the tick is the ERG block's (its record second is that block's): it keeps
            // that block's target, as an ERG boundary keeps the previous end (below).
            let erg_tail = (ctx.block_elapsed_ticks == 0
                && matches!(self.previous, Previous::Erg { index, .. } if index != ctx.block_index))
            .then_some(self.last_target)
            .flatten();
            self.account(ctx, erg_tail);
            self.previous = Previous::Free;
            self.leave_erg();
            self.update_release(ctx, false);
            return Some(ControlMode::Free);
        };
        // A block boundary is a discontinuity when its start target differs from the
        // previous block's end target (ADR-0002 §7.8 a). The first block has no previous
        // block; its ride start is the §7.8 c engagement of the soft start owed from `new`
        // (#250). At the boundary tick the engine has already
        // advanced the index (the new target is sent on it, §7.2) but the tick is still the
        // old block's: compliance keeps its target.
        let boundary = ctx.block_elapsed_ticks == 0;
        // The boundary tick from a free block is still the free block's: no ERG target.
        let from_free = self.previous == Previous::Free && boundary;
        let mut previous_end = None;
        if let Previous::Erg { index, end_w: end } = self.previous
            && index != ctx.block_index
        {
            if (block.power_from - end).abs() >= 0.5 {
                let first = ctx.tick + u64::from(boundary);
                self.settle(ctx.tick, first, first + BLOCK_SETTLE_TICKS);
            }
            previous_end = boundary.then_some(end);
        }
        self.previous = Previous::Erg {
            index: ctx.block_index,
            end_w: block.power_to,
        };
        let (target, max) = line_target(ctx, block);
        // The rider's offset scales both ends alike, so the planned targets decide the boundary.
        let shown = previous_end.map_or(target, |e| adjusted(ctx, e, max));

        self.update_release(ctx, true);
        if self.released {
            self.account(ctx, (!from_free).then_some(shown));
            return Some(ControlMode::Resistance { pct: 0.0 });
        }
        // From here the tick applies an ERG target: a changed offset applies, and settles, now.
        self.track_offset(ctx);

        let mut command = target;
        if self.owed {
            self.soft_target = Some(watts(target, max));
            if ctx.flow_start.is_none() {
                // No torque for a rider who is not pedalling (§7.4, #231). A ramp already
                // running holds its last step.
                self.ramp = None;
                self.account(ctx, (!from_free).then_some(shown));
                return if matches!(ctx.last_sent, Some(ControlMode::Erg { .. })) {
                    None
                } else {
                    Some(ControlMode::Erg { target_w: 0 })
                };
            }
            let ramp = if let Some(r) = self.ramp {
                r
            } else {
                self.settle(ctx.tick, ctx.tick, ctx.tick + ENGAGE_SETTLE_TICKS);
                let r = Ramp {
                    start: ctx.tick,
                    origin: ctx.power_3s_w.unwrap_or(0.0),
                };
                self.ramp = Some(r);
                r
            };
            // `saturating_sub`: a ramp starts at or before the current tick by construction (one
            // policy per ride, ticks only grow), but the engine actor never dies on arithmetic.
            let age = ctx.tick.saturating_sub(ramp.start);
            if age >= SOFT_START_TICKS {
                self.owed = false;
                self.ramp = None;
            } else {
                let step = seconds(age).floor();
                command = ramp.origin + (target - ramp.origin) * (step / 5.0);
            }
        }
        self.account(ctx, (!from_free).then_some(shown));
        Some(ControlMode::Erg {
            target_w: watts(command, max),
        })
    }
    fn skipped(&mut self, ctx: &PolicyContext<'_>) {
        // No control this tick (the link is not ready, or the previous ride's end mode is still
        // owed): the second still lands in a bucket. In an ERG block it keeps the block's
        // target, so it is never read as a free second (ADR-0009 §2.3.2 self-paced rule).
        // Nothing is applied on the trainer, so a changed offset does not settle yet.
        let target = ctx
            .block
            .filter(|b| b.phase != Phase::Free && !ctx.user_paused)
            .map(|b| line_target(ctx, b).0);
        self.account_tick(ctx, target, false);
    }
    fn status(&self) -> PolicyStatus {
        PolicyStatus {
            released: self.released,
            compliance: self.compliance.tally(),
            last_second: self.compliance.last_second(),
            soft_start_target_w: self.soft_target,
        }
    }
}
