//! The ranged-repeat evaluator (ADR-0010 §2.4, §2.5, §2.7): a pure state machine per
//! instance of a ranged repeat, with no clock and no I/O. The engine (#748) feeds it one
//! second at a time ([`UntilEvaluator::feed`]) and asks it for the verdict at each decision
//! point ([`DecisionPoints`], [`UntilEvaluator::decide`]). Its state depends only on the
//! seconds and decisions it was given, so a replay or the simulator reproduces it exactly.
//!
//! [`hr_valid`] and [`HrLoss`] are the heart-rate validity and loss rules, shared with the
//! `hr<` step end of #224 (§2.7 "order of work").
use std::ops::Range;

use super::{
    CompileError, FlatBlock, Num, Phase, RangedGroup, ResolveError, TRIGGER_HOLD_S, Trigger,
};

/// Riding seconds without a valid heart rate after which HR counts as lost at a decision
/// point (ADR-0010 §2.5: "no valid HR second in the last 10 s").
pub const HR_LOSS_WINDOW_S: u32 = 10;

/// Whether `hr` is a valid heart-rate second: a finite, positive bpm. The 1 Hz HR the record
/// stores is NaN where no valid sample arrived (ADR-0009 §2.3.1.1, ADR-0010 §2.4), and a
/// zero or negative bpm is no reading either.
#[must_use]
pub fn hr_valid(hr: f64) -> bool {
    hr.is_finite() && hr > 0.
}

/// The heart-rate loss rule of ADR-0010 §2.5, shared with #224's `hr<` step end: HR is lost
/// when the engine is in its HR-loss state (ADR-0001 §5: HR metrics `null`) or no valid HR
/// second ([`hr_valid`]) arrived in the last [`HR_LOSS_WINDOW_S`] riding seconds.
///
/// It counts only riding seconds: workout time and the conditions stop together while paused
/// (§2.5 "Pause"), so a paused second is not pushed. The window is the last
/// [`HR_LOSS_WINDOW_S`] riding seconds of the **ride**, wherever a set began (architect
/// ruling in the #837 review): the engine keeps one `HrLoss` over the ride and hands a copy
/// to each instance's [`UntilEvaluator::new`].
///
/// [`HrLoss::default`] is the state before any riding second: fewer than
/// [`HR_LOSS_WINDOW_S`] riding seconds have passed, so the window cannot hold ten seconds
/// without a valid HR and HR is not lost by it. A strap absent from the start is the
/// engine's HR-loss state, which [`Self::lost`] also takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HrLoss {
    /// Riding seconds since the last valid HR second, saturating at [`HR_LOSS_WINDOW_S`].
    invalid_run: u32,
}
impl HrLoss {
    /// The state after `seconds` riding seconds without a valid HR (since the last valid
    /// one, or since the ride began); saturates at [`HR_LOSS_WINDOW_S`], past which more
    /// seconds change nothing.
    #[must_use]
    pub fn after_invalid(seconds: u32) -> Self {
        Self {
            invalid_run: seconds.min(HR_LOSS_WINDOW_S),
        }
    }
    /// Riding seconds since the last valid HR second, saturated at [`HR_LOSS_WINDOW_S`].
    #[must_use]
    pub fn invalid_seconds(&self) -> u32 {
        self.invalid_run
    }
    /// Records one riding second's heart rate (NaN for none).
    pub fn push(&mut self, hr: f64) {
        self.invalid_run = if hr_valid(hr) {
            0
        } else {
            (self.invalid_run + 1).min(HR_LOSS_WINDOW_S)
        };
    }
    /// Whether HR is lost now: `engine_lost` (the engine's HR-loss state) or the last
    /// [`HR_LOSS_WINDOW_S`] riding seconds all without a valid HR.
    #[must_use]
    pub fn lost(&self, engine_lost: bool) -> bool {
        engine_lost || self.invalid_run >= HR_LOSS_WINDOW_S
    }
}

/// One closed second as the evaluator sees it (ADR-0010 §2.7).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Second {
    /// A riding second of the instance.
    Riding {
        /// Its heart rate, bpm; NaN for none.
        hr: f64,
        /// The zero-based rep of the instance it belongs to.
        rep: usize,
        /// Whether its block is a work block (phase [`Phase::Work`], the compiler's
        /// classification, ADR-0010 §2.4).
        work: bool,
    },
    /// A paused second: not a riding second, so it advances nothing and resets the hold
    /// (§2.4, §2.5 "Pause").
    Paused,
}
impl Second {
    /// The riding second with heart rate `hr` in `block`, a block of `group`'s instance;
    /// `None` for a block outside the instance (DESIGN §17.1 `GroupId`: its `path` below the
    /// repeat node's and its enclosing `iteration`s equal).
    #[must_use]
    pub fn riding(hr: f64, group: &RangedGroup, block: &FlatBlock) -> Option<Self> {
        rep_of(group, block).map(|rep| Self::Riding {
            hr,
            rep,
            work: block.phase == Phase::Work,
        })
    }
}

/// The zero-based rep of `group`'s instance that `block` belongs to, if it belongs to it.
fn rep_of(group: &RangedGroup, block: &FlatBlock) -> Option<usize> {
    let depth = group.iteration.len();
    (block.path.len() > group.path.len()
        && block.path.starts_with(&group.path)
        && block.iteration.starts_with(&group.iteration))
    .then(|| block.iteration.get(depth).copied())
    .flatten()
}

/// The moment a trigger held (ADR-0010 §2.10 `condition_met`: the second and the value).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Latch {
    /// Zero-based index of the latching riding second among the instance's riding seconds
    /// (paused seconds are not counted); the engine maps it to its ride time.
    pub second: u32,
    /// Heart rate of the latching second, bpm.
    pub hr: f64,
}

/// The trigger's state after a second (ADR-0010 §2.7).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Status {
    /// Not held yet: the number of consecutive watched riding seconds with a valid HR meeting
    /// the trigger so far (below [`TRIGGER_HOLD_S`]).
    Running(u32),
    /// Held: latched once for the instance, never un-held (§2.4 "Hysteresis").
    Latched(Latch),
}

/// Why a ranged set ends at a decision point (ADR-0010 §2.5, §2.10). The rider's End set is
/// the engine's (`rider_end_set`, §2.9), never the evaluator's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EndReason {
    /// The trigger held (`condition_met`), reported whenever it has, also at `max`: the reps
    /// to the trigger are the set statistic of §2.10.
    ConditionMet(Latch),
    /// The rep was the instance's `max` and the trigger never held (`max_reached`).
    MaxReached,
    /// HR was lost at a decision point from rep `min` on, before `max` (`signal_lost`): the
    /// bound with less work (§2.5 "Principle").
    SignalLost,
}

/// The verdict at a decision point (ADR-0010 §2.7).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    /// Ride the next rep (or, under `!last`, this rep's last child).
    Continue,
    /// The set ends after this rep; under `!last` its last child is not started.
    End(EndReason),
}

/// The trigger state of one ranged-repeat instance (ADR-0010 §2.4, §2.5, §2.7). Each
/// instance (one per enclosing iteration) gets a new one, so it starts unlatched.
#[derive(Clone, Debug, PartialEq)]
pub struct UntilEvaluator {
    /// `hr>=N`: the trigger's bpm.
    bpm: f64,
    /// Fewest reps.
    min: usize,
    /// Most reps.
    max: usize,
    /// Consecutive watched seconds meeting the trigger.
    run: u32,
    /// Set once the trigger has held.
    latch: Option<Latch>,
    /// Riding seconds fed so far.
    riding: u32,
    /// The HR-loss window.
    loss: HrLoss,
}
impl UntilEvaluator {
    /// A fresh, unlatched evaluator for `group`'s instance. `loss` is the ride's HR-loss
    /// window at the instance's start ([`HrLoss`]): the window spans the last
    /// [`HR_LOSS_WINDOW_S`] riding seconds of the ride, so riding seconds before the set
    /// count toward a loss at its decision points (ADR-0010 §2.5); [`HrLoss::default`]
    /// before the ride's first riding second.
    ///
    /// # Errors
    ///
    /// [`CompileError::Resolve`] if the trigger still references a variable (a compiled
    /// group's values are resolved), [`CompileError::NonFinite`] if its bpm is not finite.
    pub fn new(group: &RangedGroup, loss: HrLoss) -> Result<Self, CompileError> {
        let Trigger::HrAtLeast { bpm } = &group.trigger;
        let bpm = match bpm {
            Num::Lit(v) if v.is_finite() => *v,
            Num::Lit(_) => return Err(CompileError::NonFinite),
            Num::Var { var } => {
                return Err(CompileError::Resolve(ResolveError::Unresolved {
                    name: var.clone(),
                }));
            }
        };
        Ok(Self {
            bpm,
            min: group.min,
            max: group.max,
            run: 0,
            latch: None,
            riding: 0,
            loss,
        })
    }

    /// Feeds one closed second and returns the trigger's state (ADR-0010 §2.4).
    ///
    /// A riding second is **watched** when it lies in a work block of rep `min` or later
    /// (1-based; `rep + 1 >= min`). A watched second with a valid HR ([`hr_valid`]) at or
    /// above the trigger extends the run; any other second (NaN, below, unwatched: a rest, a
    /// non-work block or a rep before `min`; or paused) resets it, so a run never spans two
    /// work blocks separated by a rest, while adjacent work blocks keep it. The trigger
    /// latches on the [`TRIGGER_HOLD_S`]th second of a run and stays latched. Every riding
    /// second also feeds the HR-loss window ([`HrLoss`]); a paused second feeds nothing.
    pub fn feed(&mut self, second: Second) -> Status {
        match second {
            Second::Paused => self.run = 0,
            Second::Riding { hr, rep, work } => {
                let index = self.riding;
                self.riding = self.riding.saturating_add(1);
                self.loss.push(hr);
                if self.latch.is_none() {
                    if work && rep + 1 >= self.min && hr_valid(hr) && hr >= self.bpm {
                        self.run += 1;
                        if f64::from(self.run) >= TRIGGER_HOLD_S {
                            self.latch = Some(Latch { second: index, hr });
                        }
                    } else {
                        self.run = 0;
                    }
                }
            }
        }
        self.status()
    }

    /// The trigger's state now.
    #[must_use]
    pub fn status(&self) -> Status {
        self.latch
            .map_or(Status::Running(self.run), Status::Latched)
    }

    /// Whether HR counts as lost now ([`HrLoss::lost`]), for the rider's "HR lost · set ends
    /// after this rep" sub-line (§2.5).
    #[must_use]
    pub fn hr_lost(&self, engine_lost: bool) -> bool {
        self.loss.lost(engine_lost)
    }

    /// The verdict at the decision point of zero-based rep `rep` (ADR-0010 §2.5), with
    /// `engine_lost` the engine's HR-loss state at that moment. With `k = rep + 1`, the set
    /// ends when the trigger has latched and `k >= min` ([`EndReason::ConditionMet`]), when
    /// `k >= max` ([`EndReason::MaxReached`]: never past `max`), or when `k >= min` and HR is
    /// lost ([`EndReason::SignalLost`]); otherwise it continues. A latch can only happen in
    /// rep `min` or later, so before `min` it continues. Under `!last` a latch inside rep
    /// `k`'s last child comes after rep `k`'s decision ([`DecisionPoints`]), so it counts at
    /// rep `k + 1`'s.
    #[must_use]
    pub fn decide(&self, rep: usize, engine_lost: bool) -> Verdict {
        let k = rep + 1;
        match self.latch {
            Some(latch) if k >= self.min => Verdict::End(EndReason::ConditionMet(latch)),
            _ if k >= self.max => Verdict::End(EndReason::MaxReached),
            _ if k >= self.min && self.loss.lost(engine_lost) => {
                Verdict::End(EndReason::SignalLost)
            }
            _ => Verdict::Continue,
        }
    }
}

/// Where each rep's decision is taken on the compiled timeline (ADR-0010 §2.5), as the index
/// of the block whose entry takes it: the first block after the rep (the next rep's first,
/// or the first after the instance), so the rep has ended or been skipped; under `!last`,
/// for every rep but the final one, the first block of the rep's last child, so a set that
/// ends there never starts that child. The final rep of a `!last` set has no last child in
/// the compiled maximum, so its decision is after it, as without `!last`.
///
/// The ride only moves forward through the compiled blocks (skips and suppressions remove
/// blocks, never reorder them, DESIGN §17.1), so a decision is due when the ride crosses its
/// block, whatever was removed in between ([`Self::due`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionPoints {
    /// Per zero-based rep, the block index whose entry takes its decision; strictly
    /// increasing.
    blocks: Vec<usize>,
    /// The instance's blocks.
    span: Range<usize>,
}
impl DecisionPoints {
    /// The decision points of `group`'s instance in the compiled `blocks` it was compiled
    /// with (at the maximum, ADR-0010 §2.6).
    #[must_use]
    pub fn new(group: &RangedGroup, blocks: &[FlatBlock]) -> Self {
        let child = group.path.len();
        let mut first = None;
        let mut end = 0;
        let mut rep_ends: Vec<usize> = Vec::new();
        let mut last_child_start: Vec<Option<(usize, usize)>> = Vec::new();
        for (i, b) in blocks.iter().enumerate() {
            let Some(rep) = rep_of(group, b) else {
                continue;
            };
            first.get_or_insert(i);
            end = i + 1;
            if rep_ends.len() <= rep {
                rep_ends.resize(rep + 1, i + 1);
                last_child_start.resize(rep + 1, None);
            }
            rep_ends[rep] = i + 1;
            let c = b.path[child];
            // The first block of the highest child index seen in this rep.
            if last_child_start[rep].is_none_or(|(lc, _)| c > lc) {
                last_child_start[rep] = Some((c, i));
            }
        }
        let first = first.unwrap_or(0);
        let final_rep = rep_ends.len().saturating_sub(1);
        let blocks = rep_ends
            .iter()
            .zip(&last_child_start)
            .enumerate()
            .map(|(rep, (&rep_end, start))| match start {
                Some((_, i)) if group.skip_last_rest && rep < final_rep => *i,
                _ => rep_end,
            })
            .collect();
        Self {
            blocks,
            span: first..end.max(first),
        }
    }

    /// The block index whose entry takes zero-based rep `rep`'s decision (`blocks.len()` for
    /// the end of the workout); `None` past the instance's reps.
    #[must_use]
    pub fn block(&self, rep: usize) -> Option<usize> {
        self.blocks.get(rep).copied()
    }

    /// The instance's blocks in the compiled timeline.
    #[must_use]
    pub fn span(&self) -> Range<usize> {
        self.span.clone()
    }

    /// The zero-based reps whose decisions are due when the ride moves from block `from` to
    /// block `to` (`blocks.len()` for the end of the workout), in order: those whose decision
    /// block lies in `from + 1 ..= to`. The engine asks [`UntilEvaluator::decide`] for each in
    /// turn and stops at the first [`Verdict::End`].
    #[must_use]
    pub fn due(&self, from: usize, to: usize) -> Range<usize> {
        let lo = self.blocks.partition_point(|&b| b <= from);
        let hi = self.blocks.partition_point(|&b| b <= to);
        lo..hi.max(lo)
    }
}
