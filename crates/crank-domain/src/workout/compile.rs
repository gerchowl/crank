//! Frozen TS compiler port, ADR-0001 §3. Resource/finite-arithmetic divergences:
//! <https://github.com/gerchowl/crank/issues/160>.
use super::{
    Athlete, CompileError, CompileOptions, CompiledWorkout, FlatBlock, HrBases, HrBasis,
    MAX_NESTING_DEPTH, Num, Offset, Phase, PowerTarget, RangedGroup, RangedRep, RepeatNode,
    ResolveError, Severity, StepEnd, StepNode, Trigger, ValidationIssue, ValidationKind, Workout,
    WorkoutNode, resolve_vars,
};
use crate::js_round;

/// Reference trainer ceiling, watts.
pub const TRAINER_MAX_W: f64 = 2200.;
/// Expected manual-lap duration, seconds.
pub const LAP_EXPECTED_S: f64 = 300.;
/// Manual-lap duration range, seconds.
pub const LAP_RANGE_S: [f64; 2] = [30., 1800.];
/// Work intensity threshold, percentage points of FTP.
pub const WORK_THRESHOLD_PCT: f64 = 80.;
/// Consecutive watched seconds a ranged set's trigger must hold (ADR-0010 §2.4).
pub const TRIGGER_HOLD_S: f64 = 5.;
const MAX_VISITS: u32 = 100_000;
const MAX_SECONDS: u32 = 604_800;

fn finite(x: f64) -> Result<f64, CompileError> {
    if x.is_finite() {
        Ok(x)
    } else {
        Err(CompileError::InvalidArithmetic)
    }
}
fn input_finite(x: f64) -> Result<f64, CompileError> {
    finite(x).map_err(|_| CompileError::NonFinite)
}
/// A literal field's value; a reference left in the tree is refused (`resolve_vars` first).
fn lit(n: &Num) -> Result<f64, CompileError> {
    match n {
        Num::Lit(v) => Ok(*v),
        Num::Var { var } => Err(CompileError::Resolve(ResolveError::Unresolved {
            name: var.clone(),
        })),
    }
}
// JavaScript Math.max propagates NaN; f64::max ignores it.
fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.max(b)
    }
}
// Number-to-string conversion in JS discards the sign of zero.
fn display_number(value: f64) -> String {
    if value == 0. {
        "0".into()
    } else {
        value.to_string()
    }
}
// Compiler subset of athlete.ts; the wider athlete API belongs to #136.
fn power_for_hr(bpm: f64, ftp: f64, a: &Athlete) -> f64 {
    js_max(
        ((bpm - (a.rest_hr + 12.)) / (js_round(a.max_hr * 0.9) - (a.rest_hr + 12.))) * ftp,
        0.,
    )
}
/// Steady-state heart rate (bpm) for a sustained `power` in watts at threshold
/// `ftp`, with a soft cap below `max_hr`; port of `athlete.ts::hrSteady`.
/// Shared with the device simulator (`crank-devices::sim`, #67); no behaviour change.
#[must_use]
pub fn hr_steady(power: f64, ftp: f64, a: &Athlete) -> f64 {
    let raw =
        a.rest_hr + 12. + (js_round(a.max_hr * 0.9) - (a.rest_hr + 12.)) * (power.max(0.) / ftp);
    let knee = a.max_hr - 8.;
    if raw <= knee {
        raw
    } else {
        knee + 8. * (1. - libm::exp(-(raw - knee) / 8.))
    }
}
fn athlete_finite(a: &Athlete) -> Result<(), CompileError> {
    for x in [a.ftp, a.max_hr, a.rest_hr].into_iter().chain(a.weight_kg) {
        input_finite(x)?;
    }
    Ok(())
}
fn target_finite(t: &PowerTarget) -> Result<(), CompileError> {
    let values = match t {
        PowerTarget::PctFtp { value } | PowerTarget::Watts { value } => [lit(value)?, 0.],
        PowerTarget::Range { lo, hi } => [lit(lo)?, lit(hi)?],
        PowerTarget::Ramp { from, to } => [lit(from)?, lit(to)?],
        PowerTarget::AutoRamp { from, to } => [
            from.as_ref().map_or(Ok(0.), lit)?,
            to.as_ref().map_or(Ok(0.), lit)?,
        ],
        PowerTarget::Hr { bpm } => [*bpm, 0.],
        PowerTarget::Free => [0., 0.],
    };
    for x in values {
        input_finite(x)?;
    }
    Ok(())
}
/// Representative intensity, % FTP; ramps use their maximum, ranges their midpoint.
/// An auto ramp uses only its number ends, never a pinned one (ADR-0008 §2.4): its maximum,
/// or 0 for `ramp auto-auto`, which has none. HR inversion uses the supplied athlete. NaN/Infinity results from finite inputs
/// are retained for JavaScript-compatible intensity comparisons (e.g. zero FTP).
///
/// # Errors
/// Nonfinite input parameters return [`CompileError::NonFinite`]; a variable reference
/// [`CompileError::Resolve`] ([`resolve_vars`] first).
pub fn target_pct(t: &PowerTarget, ftp: f64, athlete: &Athlete) -> Result<f64, CompileError> {
    target_finite(t)?;
    input_finite(ftp)?;
    athlete_finite(athlete)?;
    Ok(match t {
        PowerTarget::PctFtp { value } => lit(value)?,
        PowerTarget::Watts { value } => lit(value)? / ftp * 100.,
        PowerTarget::Range { lo, hi } => {
            // Retain the TS addition order, including overflow used only in comparisons.
            let sum = lit(lo)? + lit(hi)?;
            sum / 2.
        }
        PowerTarget::Ramp { from, to } => lit(from)?.max(lit(to)?),
        PowerTarget::AutoRamp { from, to } => numbered_ends(from.as_ref(), to.as_ref())?
            .into_iter()
            .flatten()
            .fold(0., f64::max),
        PowerTarget::Hr { bpm } => power_for_hr(*bpm, ftp, athlete) / ftp * 100.,
        PowerTarget::Free => 50.,
    })
}
/// Start/end target watts with progression; HR and free targets ignore offsets.
///
/// An auto ramp ignores them too (it is never progressed, ADR-0008 §2.4). Its `auto` end has
/// no value without the timeline, so this returns the value drawn for an end that cannot be
/// pinned (§2.3): the other end, or 50 % FTP for `ramp auto-auto`. `compile_workout` replaces
/// every pinnable end with its neighbour's power.
///
/// # Errors
/// Nonfinite inputs/results return a typed error (see issue #160); a variable reference
/// [`CompileError::Resolve`] ([`resolve_vars`] first).
pub fn target_watts(
    t: &PowerTarget,
    ftp: f64,
    off: Offset,
    athlete: &Athlete,
) -> Result<[f64; 2], CompileError> {
    target_finite(t)?;
    for x in [ftp, off.watts, off.pct] {
        input_finite(x)?;
    }
    athlete_finite(athlete)?;
    let w = |p: f64| -> Result<f64, CompileError> {
        Ok(finite(((p + off.pct) / 100.) * ftp + off.watts)?.max(0.))
    };
    let pair = match t {
        PowerTarget::PctFtp { value } => [w(lit(value)?)?, w(lit(value)?)?],
        PowerTarget::Watts { value } => {
            let v = finite(lit(value)? + off.watts + (off.pct / 100.) * ftp)?.max(0.);
            [v, v]
        }
        PowerTarget::Range { lo, hi } => {
            let v = w(finite(lit(lo)? + lit(hi)?)? / 2.)?;
            [v, v]
        }
        PowerTarget::Ramp { from, to } => [w(lit(from)?)?, w(lit(to)?)?],
        PowerTarget::AutoRamp { from, to } => {
            // The same arithmetic as an explicit ramp's end with no progression.
            let w = |p: f64| -> Result<f64, CompileError> {
                Ok(finite(((p + 0.) / 100.) * ftp + 0.)?.max(0.))
            };
            match numbered_ends(from.as_ref(), to.as_ref())? {
                [Some(a), Some(b)] => [w(a)?, w(b)?],
                [Some(v), None] | [None, Some(v)] => [w(v)?, w(v)?],
                [None, None] => [0.5 * ftp, 0.5 * ftp],
            }
        }
        PowerTarget::Hr { bpm } => {
            let v = finite(power_for_hr(*bpm, ftp, athlete))?;
            [v, v]
        }
        PowerTarget::Free => [0.5 * ftp, 0.5 * ftp],
    };
    for x in pair {
        finite(x)?;
    }
    Ok(pair)
}
/// Work classification with the reference default athlete and 80% FTP threshold.
/// HR, free and HR-recovery steps never receive progression. An auto ramp is classified by its
/// number ends only, so `ramp auto-auto` is never work (ADR-0008 §2.4); it is never progressed
/// either way.
///
/// # Errors
/// Nonfinite input parameters return a typed error; NaN intensity compares false.
pub fn is_work_step(s: &StepNode, ftp: f64) -> Result<bool, CompileError> {
    Ok(!matches!(s.end, StepEnd::HrRecovery { .. })
        && !matches!(s.target, PowerTarget::Free | PowerTarget::Hr { .. })
        && !is_bridge(&s.target)
        && target_pct(&s.target, ftp, &Athlete::default())? >= WORK_THRESHOLD_PCT)
}
/// The number ends of an auto ramp, `None` where it is `auto`.
fn numbered_ends(from: Option<&Num>, to: Option<&Num>) -> Result<[Option<f64>; 2], CompileError> {
    Ok([from.map(lit).transpose()?, to.map(lit).transpose()?])
}
/// `ramp auto-auto`: no number end, so it takes no part in phase classification (§2.4).
const fn is_bridge(t: &PowerTarget) -> bool {
    matches!(
        t,
        PowerTarget::AutoRamp {
            from: None,
            to: None
        }
    )
}
fn issue(
    issues: &mut Vec<ValidationIssue>,
    kind: ValidationKind,
    severity: Severity,
    id: Option<&str>,
    message: String,
) {
    issues.push(ValidationIssue {
        kind,
        severity,
        node_id: id.map(str::to_owned),
        message,
    });
}
struct Raw<'a> {
    step: &'a StepNode,
    path: Vec<usize>,
    iteration: Vec<usize>,
    off: Offset,
    ranged: Option<RangedRep>,
}
/// One instance of a ranged repeat as flattened (ADR-0010 §2.6).
struct Group<'a> {
    node: &'a RepeatNode,
    trigger: &'a Trigger,
    path: Vec<usize>,
    iteration: Vec<usize>,
    min: usize,
    max: usize,
    /// Its raws are `first..end`.
    first: usize,
    end: usize,
    /// Per rep, the raw played last in it (the second-last child's with `!last`), if any.
    decisions: Vec<Option<usize>>,
}
impl Group<'_> {
    /// Whether block `i` (`b`) belongs to this instance and is left out when it rides its
    /// `min`: a rep from `min` on, or with `!last` what rep `min` plays after its decision.
    fn drops_at_min(&self, i: usize, b: &FlatBlock) -> bool {
        if !(self.first..self.end).contains(&i) {
            return false;
        }
        let Some(&k) = b.iteration.get(self.iteration.len()) else {
            return false;
        };
        k >= self.min
            || (k + 1 == self.min
                && self.skips_last_rest()
                && self
                    .decisions
                    .get(k)
                    .copied()
                    .flatten()
                    .is_some_and(|d| i > d))
    }
    /// `!last` on a set with a rest to skip.
    fn skips_last_rest(&self) -> bool {
        self.node.skip_last_rest == Some(true) && self.node.children.len() > 1
    }
    /// The instance as `CompiledWorkout::ranged_groups` lists it.
    fn output(&self) -> RangedGroup {
        RangedGroup {
            path: self.path.clone(),
            iteration: self.iteration.clone(),
            node_id: self.node.id.clone(),
            min: self.min,
            max: self.max,
            trigger: self.trigger.clone(),
            skip_last_rest: self.skips_last_rest(),
        }
    }
}
/// A ranged group being flattened: its index in `Flatten::groups`, its `min` and `max`.
type GroupRef = (usize, usize, usize);
/// Which bound a ranged repeat is expanded to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum At {
    /// `count`, the maximum: the compile every gate sees (ADR-0010 §2.6).
    Max,
    /// `min`, for the lower ends of the length and TSS ranges (§2.8).
    Min,
}
struct Flatten<'a> {
    raws: Vec<Raw<'a>>,
    groups: Vec<Group<'a>>,
    issues: Vec<ValidationIssue>,
    visits: u32,
    ftp: f64,
    at: At,
}
/// A ranged repeat's `min`, when it is a whole number ≥ 1 below `count`; otherwise the issue
/// to report (a tree built or deserialised directly: the parser refuses such text).
fn range_min(r: &RepeatNode, count: f64) -> Result<Option<Result<f64, String>>, CompileError> {
    let Some(u) = &r.until else {
        return Ok(None);
    };
    let min = input_finite(lit(&u.min)?)?;
    Ok(Some(if min.fract() == 0. && min >= 1. && min < count {
        Ok(min)
    } else {
        Err(format!(
            "Repeat range must be whole numbers with 1 ≤ min < max (got {}..{})",
            display_number(min),
            display_number(count)
        ))
    }))
}
/// The droppable rep of rep `k` (0-based) of a ranged group `min..max` at `depth`: every rep
/// beyond `min`, and with `!last` (`skipped_last`: the child is the one `!last` drops) the
/// last child of rep `min` (ADR-0010 §2.6).
fn droppable(
    k: usize,
    min: usize,
    max: usize,
    skipped_last: bool,
    depth: usize,
) -> Option<RangedRep> {
    (k >= min || (skipped_last && k + 1 == min)).then_some(RangedRep {
        group_depth: depth,
        rep: k,
        min,
        max,
    })
}
/// Whole repeat counts as `usize`, bounded by the caller to `MAX_VISITS`.
fn reps(n: f64) -> usize {
    let mut k = 0usize;
    let mut f = 0.;
    while f < n {
        k += 1;
        f += 1.;
    }
    k
}
impl<'a> Flatten<'a> {
    /// The count a repeat is expanded to and, for a ranged one at the maximum, its new group
    /// (index, `min`, `max`); `None` after reporting a range that is not `1 ≤ min < max`.
    fn bounds(
        &mut self,
        r: &'a RepeatNode,
        count: f64,
        path: &[usize],
        iteration: &[usize],
    ) -> Result<Option<(f64, Option<GroupRef>)>, CompileError> {
        let min = match range_min(r, count)? {
            None => None,
            Some(Ok(min)) => Some(min),
            Some(Err(message)) => {
                issue(
                    &mut self.issues,
                    ValidationKind::InvalidRepeatCount,
                    Severity::Error,
                    Some(&r.id),
                    message,
                );
                return Ok(None);
            }
        };
        // A ranged repeat is expanded to its maximum, or to its minimum for the
        // lower ends of the ranges (ADR-0010 §2.6, §2.8).
        let count = match (min, self.at) {
            (Some(min), At::Min) => min,
            _ => count,
        };
        let until = r.until.as_ref().filter(|_| self.at == At::Max);
        let group = min.zip(until).map(|(min, until)| {
            self.groups.push(Group {
                node: r,
                trigger: &until.trigger,
                path: path.to_vec(),
                iteration: iteration.to_vec(),
                min: reps(min),
                max: reps(count),
                first: self.raws.len(),
                end: self.raws.len(),
                decisions: Vec::new(),
            });
            (self.groups.len() - 1, reps(min), reps(count))
        });
        Ok(Some((count, group)))
    }
    fn visit(
        &mut self,
        n: &'a WorkoutNode,
        path: Vec<usize>,
        iteration: Vec<usize>,
        off: Offset,
        ranged: Option<RangedRep>,
    ) -> Result<(), CompileError> {
        self.visits += 1;
        if self.visits > MAX_VISITS {
            return Err(CompileError::ExpansionLimit);
        }
        match n {
            WorkoutNode::Step(s) => self.raws.push(Raw {
                step: s,
                path,
                iteration,
                // A pinned ramp is never progressed: its pinned end follows the progressed
                // neighbour, its number end stays as written (ADR-0008 §2.4).
                off: if is_work_step(s, self.ftp)?
                    && !matches!(s.target, PowerTarget::AutoRamp { .. })
                {
                    off
                } else {
                    Offset::default()
                },
                ranged,
            }),
            WorkoutNode::Repeat(r) => {
                if iteration.len() >= MAX_NESTING_DEPTH {
                    return Err(CompileError::NestingTooDeep);
                }
                let count = input_finite(lit(&r.count)?)?;
                if count.fract() != 0. || count < 1. {
                    issue(
                        &mut self.issues,
                        ValidationKind::InvalidRepeatCount,
                        Severity::Error,
                        Some(&r.id),
                        format!(
                            "Repeat count must be a whole number ≥ 1 (got {})",
                            display_number(count)
                        ),
                    );
                    return Ok(());
                }
                if r.children.is_empty() {
                    issue(
                        &mut self.issues,
                        ValidationKind::EmptyRepeat,
                        Severity::Error,
                        Some(&r.id),
                        "Repeat has no steps".into(),
                    );
                    return Ok(());
                }
                if count > f64::from(MAX_VISITS) {
                    return Err(CompileError::ExpansionLimit);
                }
                let Some((count, group)) = self.bounds(r, count, &path, &iteration)? else {
                    return Ok(());
                };
                let progression = r.progression.clone().unwrap_or_default();
                let watts = input_finite(progression.watts_per_rep.as_ref().map_or(Ok(0.), lit)?)?;
                let pct = input_finite(progression.pct_per_rep.as_ref().map_or(Ok(0.), lit)?)?;
                // Bounded conversion via iteration avoids unchecked float-to-integer casts.
                let mut rep = 0u32;
                while f64::from(rep) < count {
                    let next = Offset {
                        watts: finite(off.watts + f64::from(rep) * watts)?,
                        pct: finite(off.pct + f64::from(rep) * pct)?,
                    };
                    let skips_last = r.skip_last_rest == Some(true) && r.children.len() > 1;
                    let rep_start = self.raws.len();
                    let mut decision = None;
                    for (ci, c) in r.children.iter().enumerate() {
                        let last = ci == r.children.len() - 1;
                        if f64::from(rep) >= count - 1. && skips_last && last {
                            continue;
                        }
                        if skips_last && last {
                            decision = self.raws.len().checked_sub(1);
                        }
                        let mut p = path.clone();
                        p.push(ci);
                        let mut it = iteration.clone();
                        it.push(rep as usize);
                        // The outermost group that may drop the block names it.
                        let droppable = group.and_then(|(_, min, max)| {
                            droppable(rep as usize, min, max, skips_last && last, iteration.len())
                        });
                        self.visit(c, p, it, next, ranged.or(droppable))?;
                    }
                    if let Some((g, ..)) = group {
                        if !skips_last || f64::from(rep) >= count - 1. {
                            decision = self.raws.len().checked_sub(1);
                        }
                        self.groups[g]
                            .decisions
                            .push(decision.filter(|d| *d >= rep_start));
                    }
                    rep += 1;
                }
                if let Some((g, ..)) = group {
                    self.groups[g].end = self.raws.len();
                }
            }
        }
        Ok(())
    }
}
fn phases(raws: &[Raw<'_>], ftp: f64) -> Result<Vec<Phase>, CompileError> {
    let mut work = raws
        .iter()
        .map(|r| is_work_step(r.step, ftp))
        .collect::<Result<Vec<_>, _>>()?;
    if !work.contains(&true) && !raws.is_empty() {
        let pcts = raws
            .iter()
            .map(|r| target_pct(&r.step.target, ftp, &Athlete::default()))
            .collect::<Result<Vec<_>, _>>()?;
        // `ramp auto-auto` neither sets the strongest value nor becomes work (ADR-0008 §2.4).
        let max = pcts
            .iter()
            .zip(raws)
            .filter(|(_, r)| !is_bridge(&r.step.target))
            .map(|(p, _)| *p)
            .fold(f64::NEG_INFINITY, js_max);
        for (i, p) in pcts.iter().enumerate() {
            work[i] = *p >= max * 0.95
                && !matches!(raws[i].step.target, PowerTarget::Free)
                && !is_bridge(&raws[i].step.target);
        }
    }
    let first = work.iter().position(|w| *w);
    let last = work.iter().rposition(|w| *w);
    Ok(raws
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let label = r.step.label.as_deref().unwrap_or("").to_lowercase();
            if matches!(r.step.target, PowerTarget::Free) {
                Phase::Free
            } else if label.contains("warm") {
                Phase::Warmup
            } else if label.contains("cool") {
                Phase::Cooldown
            } else if matches!(r.step.end, StepEnd::HrRecovery { .. }) {
                Phase::Recovery
            } else if work[i] {
                Phase::Work
            } else if first.is_some_and(|f| i < f) {
                Phase::Warmup
            } else if last.is_some_and(|l| i > l) {
                Phase::Cooldown
            } else {
                Phase::Recovery
            }
        })
        .collect())
}
struct Timeline<'a> {
    ftp: f64,
    athlete: &'a Athlete,
    bases: HrBases,
    tau: f64,
    hr: f64,
    total: f64,
    range: [f64; 2],
    issues: Vec<ValidationIssue>,
}
impl Timeline<'_> {
    fn diagnostic(
        &mut self,
        kind: ValidationKind,
        severity: Severity,
        s: &StepNode,
        message: String,
    ) {
        issue(&mut self.issues, kind, severity, Some(&s.id), message);
    }
    fn duration(
        &mut self,
        s: &StepNode,
        pf: f64,
        pt: f64,
    ) -> Result<(f64, Option<[f64; 2]>), CompileError> {
        let mut range = None;
        let dur = match &s.end {
            StepEnd::Time { s: seconds } => {
                let seconds = input_finite(lit(seconds)?)?;
                if seconds <= 0. {
                    self.diagnostic(
                        ValidationKind::InvalidDuration,
                        Severity::Error,
                        s,
                        "Duration must be > 0".into(),
                    );
                }
                seconds
            }
            StepEnd::Kj { kj } => {
                let kj = input_finite(*kj)?;
                if kj <= 0. {
                    self.diagnostic(
                        ValidationKind::InvalidKilojoules,
                        Severity::Error,
                        s,
                        "kJ target must be > 0".into(),
                    );
                }
                finite(kj * 1000.)? / (finite(pf + pt)? / 2.).max(1.)
            }
            StepEnd::Lap => {
                range = Some(LAP_RANGE_S);
                LAP_EXPECTED_S
            }
            StepEnd::HrRecovery {
                target_bpm,
                min_s,
                max_s,
                ..
            } => {
                let (target_bpm, min_s, max_s) = (*target_bpm, lit(min_s)?, lit(max_s)?);
                for x in [target_bpm, min_s, max_s] {
                    input_finite(x)?;
                }
                if min_s > max_s {
                    self.diagnostic(
                        ValidationKind::ReversedRecoveryBounds,
                        Severity::Error,
                        s,
                        "HR recovery: min duration exceeds max".into(),
                    );
                }
                let below = target_bpm <= self.athlete.rest_hr;
                let above = target_bpm >= self.athlete.max_hr;
                if below || above {
                    // An error only against a measured bound (ADR-0009 §2.1.4): a prior or a fallback is no
                    // reason to refuse the rider's workout.
                    let measured = (below && self.bases.rest_hr == HrBasis::Measured)
                        || (above && self.bases.max_hr == HrBasis::Measured);
                    self.diagnostic(
                        ValidationKind::RecoveryTargetOutsideRange,
                        if measured {
                            Severity::Error
                        } else {
                            Severity::Warning
                        },
                        s,
                        format!(
                            "HR recovery target {} bpm is outside {}–{}",
                            display_number(target_bpm),
                            display_number(self.athlete.rest_hr),
                            display_number(self.athlete.max_hr)
                        ),
                    );
                }
                let hr_inf = hr_steady(pf, self.ftp, self.athlete);
                let est = if hr_inf >= target_bpm - 1. {
                    self.diagnostic(ValidationKind::UnreachableRecovery,Severity::Warning,s,format!("HR < {} is likely unreachable at {} W (steady HR ≈ {}); block will run to its max",display_number(target_bpm),display_number(js_round(pf)),display_number(js_round(hr_inf))));
                    max_s
                } else if self.hr <= target_bpm {
                    min_s
                } else {
                    self.tau * ((self.hr - hr_inf) / (target_bpm - hr_inf)).ln()
                };
                // An infinite estimate is capped by the finite bounds in TS.
                // NaN propagates through Math.min/Math.max rather than choosing a bound.
                if est.is_nan() {
                    return Err(CompileError::InvalidArithmetic);
                }
                range = Some([min_s.min(max_s), min_s.max(max_s)]);
                max_s.min(min_s.max(est))
            }
        };
        let dur = finite(dur)?.max(0.);
        if dur > f64::from(MAX_SECONDS) {
            return Err(CompileError::TraceLimit);
        }
        Ok((dur, range))
    }
    fn block(
        &mut self,
        r: Raw<'_>,
        phase: Phase,
        [pf, pt]: [f64; 2],
        [pinned_from, pinned_to]: [bool; 2],
    ) -> Result<FlatBlock, CompileError> {
        let s = r.step;
        let avg = finite(pf + pt)? / 2.;
        let (dur, range) = self.duration(s, pf, pt)?;
        let max = TRAINER_MAX_W.min(4. * self.ftp);
        if pf.max(pt) > max {
            self.diagnostic(
                ValidationKind::ExcessivePower,
                Severity::Error,
                s,
                format!(
                    "Target {} W exceeds max {} W",
                    display_number(js_round(pf.max(pt))),
                    display_number(js_round(max))
                ),
            );
        } else if pf.max(pt) > 1.5 * self.ftp && dur > 60. {
            self.diagnostic(
                ValidationKind::LongSprint,
                Severity::Warning,
                s,
                format!(
                    "{} % FTP for {} s is beyond sprint range",
                    display_number(js_round((pf.max(pt) / self.ftp) * 100.)),
                    display_number(js_round(dur))
                ),
            );
        }
        // TS can carry a NaN HR state at zero FTP even when no HR end uses it.
        // Do not reject unused state: zero-FTP golden vectors are valid diagnostics.
        let hr_end = hr_steady(avg, self.ftp, self.athlete);
        let tau = if hr_end > self.hr { 35. } else { self.tau };
        self.hr = hr_end + (self.hr - hr_end) * (-dur / tau).exp();
        let start = self.total;
        self.total = finite(start + dur)?;
        if dur > 0. && self.total <= start {
            return Err(CompileError::TimelinePrecision);
        }
        for (i, total) in self.range.iter_mut().enumerate() {
            *total = finite(*total + range.map_or(dur, |r| r[i]))?;
        }
        Ok(FlatBlock {
            path: r.path,
            iteration: r.iteration,
            node_id: s.id.clone(),
            start_s: start,
            dur_s: dur,
            power_from: finite(pf * 10.).map(|p| js_round(p) / 10.)?,
            power_to: finite(pt * 10.).map(|p| js_round(p) / 10.)?,
            phase,
            dur_range_s: range,
            pinned_from,
            pinned_to,
            ranged: r.ranged,
        })
    }
}
/// Resolve every pinned end of a flat sequence with ADR-0008 §2.2's rule: a pinned start
/// takes the previous block's end power, a pinned end the next block's start power.
/// `pins[i]` says which ends of block `i` are pinned. An end is pinned only when its
/// neighbour's adjacent end is not (§2.3, which the caller ensures; such an end is left as it
/// is), so every end is one look-up, with no chain and no order dependence. This is the one
/// rule the compiler uses; the ride overlay's re-pinning after `repeat_once` (§2.13.1, #745)
/// is to use it too.
pub(crate) fn repin(powers: &mut [[f64; 2]], pins: &[[bool; 2]]) {
    for i in 0..powers.len().min(pins.len()) {
        if pins[i][0] && i > 0 && !pins[i - 1][1] {
            powers[i][0] = powers[i - 1][1];
        }
        if pins[i][1] && i + 1 < pins.len() && !pins[i + 1][0] {
            powers[i][1] = powers[i + 1][0];
        }
    }
}
/// Why a pinned end of an auto ramp cannot take its neighbour's power (ADR-0008 §2.3).
enum Unpinnable {
    /// No block on that side.
    Nothing,
    /// The neighbour is `free`.
    Free,
    /// The neighbour has a heart-rate target.
    Hr,
    /// The neighbour's adjacent end is `auto` too; reported by the ramp whose end is pinned.
    Facing,
    /// The neighbour's power did not compute: its block returns the error.
    Failed,
}
/// The written `auto` ends of an auto ramp (`[start, end]`); none for any other target, and
/// none for an auto ramp without one (refused as [`ValidationKind::AutoRampNotPinned`]).
const fn written_pins(t: &PowerTarget) -> [bool; 2] {
    match t {
        PowerTarget::AutoRamp { from, to } if from.is_none() || to.is_none() => {
            [from.is_none(), to.is_none()]
        }
        _ => [false, false],
    }
}
/// The text a facing issue names a ramp by: its label, or its step as compiled (a variable as
/// its value, so inlining a variable never changes the issue).
fn ramp_name(r: &Raw<'_>) -> String {
    r.step.label.clone().unwrap_or_else(|| {
        super::dsl::print_node(&WorkoutNode::Step(StepNode {
            label: None,
            ..r.step.clone()
        }))
    })
}
/// A block's `[start, end]` power, watts, or the error its block returns.
type Power = Result<[f64; 2], CompileError>;
/// Every block's `[start, end]` power with its pinned ends resolved, and its `pinned*` flags.
/// A power that fails stays the error of its own block, so the first error in timeline order
/// is the one returned, as without pins.
fn pinned_powers(
    raws: &[Raw<'_>],
    ftp: f64,
    athlete: &Athlete,
    issues: &mut Vec<ValidationIssue>,
) -> (Vec<Power>, Vec<[bool; 2]>) {
    let mut powers: Vec<_> = raws
        .iter()
        .map(|r| target_watts(&r.step.target, ftp, r.off, athlete))
        .collect();
    let pinned = pin(raws, &mut powers, issues);
    (powers, pinned)
}
/// Resolve the pinned ends of `raws` in place of the values [`target_watts`] drew for them and
/// report each end that cannot be pinned (ADR-0008 §2.2–§2.3), once per node and kind.
/// Returns the written `auto` ends of every block (`FlatBlock.pinned_from` / `pinned_to`).
fn pin(
    raws: &[Raw<'_>],
    powers: &mut [Power],
    issues: &mut Vec<ValidationIssue>,
) -> Vec<[bool; 2]> {
    let written: Vec<[bool; 2]> = raws.iter().map(|r| written_pins(&r.step.target)).collect();
    let mut seen: Vec<(*const StepNode, ValidationKind)> = Vec::new();
    let mut report = |r: &Raw<'_>, kind: ValidationKind, message: String| {
        let key = (std::ptr::from_ref(r.step), kind);
        if !seen.contains(&key) {
            seen.push(key);
            issue(issues, kind, Severity::Error, Some(&r.step.id), message);
        }
    };
    // The neighbour `j` of an end of block `i` (`side` 0: start, 1: end), if it can be pinned.
    let neighbour = |i: usize, j: Option<usize>, side: usize| -> Result<(), Unpinnable> {
        let Some(j) = j.filter(|j| *j < raws.len()) else {
            return Err(Unpinnable::Nothing);
        };
        match raws[j].step.target {
            PowerTarget::Free => Err(Unpinnable::Free),
            PowerTarget::Hr { .. } => Err(Unpinnable::Hr),
            _ if written[j][1 - side] => Err(Unpinnable::Facing),
            _ if powers[j].is_err() || powers[i].is_err() => Err(Unpinnable::Failed),
            _ => Ok(()),
        }
    };
    let mut ok = vec![[false, false]; raws.len()];
    for (i, r) in raws.iter().enumerate() {
        if let PowerTarget::AutoRamp {
            from: Some(_),
            to: Some(_),
        } = r.step.target
        {
            report(
                r,
                ValidationKind::AutoRampNotPinned,
                "Ramp has no 'auto' end".into(),
            );
        }
        for side in 0..2 {
            if !written[i][side] {
                continue;
            }
            let j = if side == 0 {
                i.checked_sub(1)
            } else {
                Some(i + 1)
            };
            let (kind, message) = match neighbour(i, j, side) {
                Ok(()) => {
                    ok[i][side] = true;
                    continue;
                }
                Err(Unpinnable::Failed) => continue,
                // The pair is reported once, by the ramp whose end is pinned.
                Err(Unpinnable::Facing) if side == 0 => continue,
                Err(Unpinnable::Facing) => {
                    let next = &raws[i + 1];
                    let message = if std::ptr::eq(next.step, r.step) {
                        "This ramp is pinned to itself across the repeat: its 'auto' end meets its own 'auto' start in the next iteration — give one of them a number".to_owned()
                    } else {
                        format!(
                            "This ramp's 'auto' end meets the 'auto' start of the next ramp ('{}') — give one of these ends a number",
                            ramp_name(next)
                        )
                    };
                    (ValidationKind::AutoRampFacing, message)
                }
                Err(Unpinnable::Nothing) if side == 0 => (
                    ValidationKind::AutoRampNoNeighbour,
                    "Ramp start 'auto' has no block before it — give the start a number, e.g. ramp 40%-auto".to_owned(),
                ),
                Err(Unpinnable::Nothing) => (
                    ValidationKind::AutoRampNoNeighbour,
                    "Ramp end 'auto' has no block after it — give the end a number, e.g. ramp auto-40%".to_owned(),
                ),
                Err(Unpinnable::Free) => (
                    ValidationKind::AutoRampUnplannedNeighbour,
                    "Ramp 'auto' cannot follow or lead into a free ride block: it has no planned power".to_owned(),
                ),
                Err(Unpinnable::Hr) => (
                    ValidationKind::AutoRampUnplannedNeighbour,
                    "Ramp 'auto' cannot follow or lead into a heart-rate block: its power is set during the ride".to_owned(),
                ),
            };
            report(r, kind, message);
        }
    }
    // A failed power stays an error at its own block; its value here is never used.
    let mut values: Vec<[f64; 2]> = powers
        .iter()
        .map(|p| p.as_ref().map_or([f64::NAN; 2], |p| *p))
        .collect();
    repin(&mut values, &ok);
    for (i, p) in powers.iter_mut().enumerate() {
        let Ok(p) = p else { continue };
        *p = values[i];
        // An unpinnable end is drawn at the other end (§2.3); `target_watts` already did so
        // for a ramp with a number end, and drew 50 % FTP for `auto-auto`, which follows a
        // resolved other end.
        match (written[i], ok[i]) {
            ([true, true], [true, false]) => p[1] = p[0],
            ([true, true], [false, true]) => p[0] = p[1],
            _ => {}
        }
    }
    written
}
/// A ranged set's bounds as its messages name them, `3..10`.
fn set_text(g: &Group<'_>) -> String {
    format!("{}..{}", g.min, g.max)
}
/// A ranged set's trigger as written, values resolved: `hr>=170`.
fn trigger_text(t: &Trigger) -> Result<(f64, String), CompileError> {
    let Trigger::HrAtLeast { bpm } = t;
    let bpm = input_finite(lit(bpm)?)?;
    Ok((bpm, format!("hr>={}", display_number(bpm))))
}
/// Refuse every pinned ramp end whose neighbour depends on how many reps of a ranged set are
/// ridden (ADR-0010 §2.2), once per node: (1) a pinned start on the block played first after
/// the set, (2) a pinned end on the block played last in a rep. Each message names the power
/// to write instead: the written power of the block that is its neighbour at the set's
/// minimum, without progression.
fn ranged_pins(
    raws: &[Raw<'_>],
    groups: &[Group<'_>],
    written: &[[bool; 2]],
    ftp: f64,
    athlete: &Athlete,
    issues: &mut Vec<ValidationIssue>,
) {
    let mut seen: Vec<*const StepNode> = Vec::new();
    // The neighbour's written power at `side` (0 start, 1 end) as % FTP: a pinned auto-ramp
    // end as written, `None` for an end the compiler derives or a target without a planned
    // power (`free`, a heart-rate target: ADR-0008's `AutoRampUnplannedNeighbour`).
    let written_pct = |i: usize, side: usize| -> Option<Num> {
        let r = raws.get(i)?;
        match &r.step.target {
            PowerTarget::AutoRamp { from, to } => {
                return if side == 0 { from.clone() } else { to.clone() };
            }
            PowerTarget::Free | PowerTarget::Hr { .. } => return None,
            _ => {}
        }
        let w = target_watts(&r.step.target, ftp, Offset::default(), athlete).ok()?[side];
        (ftp > 0.).then(|| Num::Lit(w / ftp * 100.))
    };
    // ` (e.g. 'ramp 55%-120%')` when the power to write is known.
    let example = |fixed: Option<PowerTarget>| {
        fixed.map_or_else(String::new, |t| {
            format!(" (e.g. '{}')", super::dsl::print_target(&t))
        })
    };
    let mut report = |r: &Raw<'_>, message: String| {
        let key = std::ptr::from_ref(r.step);
        if !seen.contains(&key) {
            seen.push(key);
            issue(
                issues,
                ValidationKind::PinAcrossRangedRep,
                Severity::Error,
                Some(&r.step.id),
                message,
            );
        }
    };
    for g in groups {
        if g.end > g.first
            && let Some(after) = raws.get(g.end)
            && written[g.end][0]
            && let PowerTarget::AutoRamp { to, .. } = &after.step.target
        {
            let fixed = written_pct(g.end - 1, 1).map(|from| PowerTarget::AutoRamp {
                from: Some(from),
                to: to.clone(),
            });
            report(
                after,
                format!(
                    "'{}' starts after a ranged set ({} reps), so its start would depend on how many reps are ridden. Write its start power{} or pin its end instead.",
                    super::dsl::print_target(&after.step.target),
                    set_text(g),
                    example(fixed)
                ),
            );
        }
        for d in g.decisions.iter().flatten() {
            if !written[*d][1] {
                continue;
            }
            let r = &raws[*d];
            let PowerTarget::AutoRamp { from, .. } = &r.step.target else {
                continue;
            };
            let fixed = written_pct(d + 1, 0).map(|to| PowerTarget::AutoRamp {
                from: from.clone(),
                to: Some(to),
            });
            report(
                r,
                format!(
                    "'{}' can end a rep of a ranged set ({} reps), so its end would depend on whether the set goes on. Write its end power{} or pin its start instead.",
                    super::dsl::print_target(&r.step.target),
                    set_text(g),
                    example(fixed)
                ),
            );
        }
    }
}
/// `TriggerOutsideRange` (ADR-0010 §2.6): the trigger's bpm outside the athlete's resting and
/// maximum HR, the check `RecoveryTargetOutsideRange` makes, with its severity rule (ADR-0009
/// §2.1.4): an error only against a measured bound, a warning against a prior or a fallback;
/// once per node.
fn trigger_range(
    groups: &[Group<'_>],
    athlete: &Athlete,
    bases: HrBases,
    issues: &mut Vec<ValidationIssue>,
) -> Result<(), CompileError> {
    let mut seen: Vec<&str> = Vec::new();
    for g in groups {
        let (bpm, _) = trigger_text(g.trigger)?;
        let below = bpm <= athlete.rest_hr;
        let above = bpm >= athlete.max_hr;
        if (below || above) && !seen.contains(&g.node.id.as_str()) {
            seen.push(&g.node.id);
            let measured = (below && bases.rest_hr == HrBasis::Measured)
                || (above && bases.max_hr == HrBasis::Measured);
            issue(
                issues,
                ValidationKind::TriggerOutsideRange,
                if measured {
                    Severity::Error
                } else {
                    Severity::Warning
                },
                Some(&g.node.id),
                format!(
                    "HR trigger {} bpm is outside {}–{}",
                    display_number(bpm),
                    display_number(athlete.rest_hr),
                    display_number(athlete.max_hr)
                ),
            );
        }
    }
    Ok(())
}
/// `TriggerNotWatched` (ADR-0010 §2.4, §2.6): the trigger is watched only in work blocks of
/// reps `min` and later, and must hold [`TRIGGER_HOLD_S`] consecutive seconds, so a set whose
/// watched reps have no run of adjacent work blocks that long (each at its longest) could
/// never latch; once per node. Ranged sets nested inside it count at their minimum (the
/// shortest path), so a trigger is accepted only if it is watchable however they end.
fn not_watched(
    groups: &[Group<'_>],
    blocks: &[FlatBlock],
    issues: &mut Vec<ValidationIssue>,
) -> Result<(), CompileError> {
    let mut seen: Vec<&str> = Vec::new();
    for g in groups {
        let depth = g.iteration.len();
        let (mut run, mut best) = (0_f64, 0_f64);
        for (i, b) in blocks.iter().enumerate().take(g.end).skip(g.first) {
            if b.iteration.get(depth).is_none_or(|k| k + 1 < g.min)
                || groups
                    .iter()
                    .any(|inner| inner.iteration.len() > depth && inner.drops_at_min(i, b))
            {
                continue;
            }
            if b.phase == Phase::Work {
                run += b.dur_range_s.map_or(b.dur_s, |r| r[1]);
                best = best.max(run);
            } else {
                run = 0.;
            }
        }
        if best < TRIGGER_HOLD_S && !seen.contains(&g.node.id.as_str()) {
            seen.push(&g.node.id);
            let (_, trigger) = trigger_text(g.trigger)?;
            issue(
                issues,
                ValidationKind::TriggerNotWatched,
                Severity::Error,
                Some(&g.node.id),
                format!(
                    "'{trigger}' is watched only during work (≥ {} % FTP) from rep {} on and must hold {} s: this set has no such work",
                    display_number(WORK_THRESHOLD_PCT),
                    g.min,
                    display_number(TRIGGER_HOLD_S)
                ),
            );
        }
    }
    Ok(())
}
/// The Coggan power zone (0 = Z1 … 6 = Z7) of `power` at `ftp`, both W: the upper bounds of
/// Z1–Z6 are 55, 75, 90, 105, 120 and 150 % of FTP, each rounded to a whole watt, a bound
/// belonging to the zone above (convention, Allen, Coggan & `McGregor`, *Training and Racing
/// with a Power Meter*). Compiled `time_in_zone_s` and the ride analysis share it.
#[must_use]
pub fn power_zone(power: f64, ftp: f64) -> usize {
    [0.55, 0.75, 0.9, 1.05, 1.2, 1.5, 8.]
        .iter()
        .position(|p| power < js_round(p * ftp))
        .unwrap_or(6)
}
/// Normalized power, watts, from a 1 Hz trace (30 s rolling fourth-power mean).
/// Short traces use their arithmetic mean.
///
/// # Errors
/// Nonfinite inputs/arithmetic or more than `u32::MAX` windows fail explicitly.
pub fn normalized_power(power: &[f64]) -> Result<f64, CompileError> {
    let mut roll = 0.;
    let mut s4 = 0.;
    let mut count = 0u32;
    for (i, p) in power.iter().enumerate() {
        input_finite(*p)?;
        roll = finite(roll + p)?;
        if i >= 30 {
            roll = finite(roll - power[i - 30])?;
        }
        if i >= 29 {
            s4 = finite(s4 + (roll / 30.).powi(4))?;
            count = count.checked_add(1).ok_or(CompileError::TraceLimit)?;
        }
    }
    if power.is_empty() {
        Ok(0.)
    } else if power.len() < 30 {
        let n = u32::try_from(power.len()).map_err(|_| CompileError::TraceLimit)?;
        finite(roll / f64::from(n))
    } else {
        finite((s4 / f64::from(count)).powf(0.25))
    }
}
fn power_trace(blocks: &[FlatBlock]) -> Result<(Vec<f64>, Vec<usize>), CompileError> {
    let mut trace = Vec::new();
    let mut owner = Vec::new();
    for (bi, b) in blocks.iter().enumerate() {
        let n = js_round(b.dur_s);
        let existing = u32::try_from(trace.len()).map_err(|_| CompileError::TraceLimit)?;
        if n + f64::from(existing) > f64::from(MAX_SECONDS) {
            return Err(CompileError::TraceLimit);
        }
        let mut k = 0u32;
        while f64::from(k) < n {
            trace.push(finite(
                b.power_from + (b.power_to - b.power_from) * ((f64::from(k) + 0.5) / n.max(1.)),
            )?);
            owner.push(bi);
            k += 1;
        }
    }
    Ok((trace, owner))
}
fn reserve_diagnostic(
    trace: &[f64],
    owner: &[usize],
    blocks: &[FlatBlock],
    ftp: f64,
    issues: &mut Vec<ValidationIssue>,
) -> Result<(), CompileError> {
    let mut reserve = 20_000.;
    let mut minimum = f64::INFINITY;
    let mut min_i = 0;
    for (i, p) in trace.iter().enumerate() {
        reserve = finite(if *p > ftp {
            reserve - (p - ftp)
        } else {
            20_000. - (20_000. - reserve) * (-(ftp - p) / 20_000.).exp()
        })?;
        if reserve < minimum {
            minimum = reserve;
            min_i = i;
        }
    }
    if minimum < 3000. {
        let pct = display_number(js_round(minimum / 20_000. * 100.));
        let (kind, severity, message) = if minimum < 0. {
            (
                ValidationKind::DepletedReserve,
                Severity::Error,
                format!("W'bal drops to {pct} % — not sustainable as prescribed"),
            )
        } else {
            (
                ValidationKind::LowReserve,
                Severity::Warning,
                format!("W'bal drops to {pct} % — very hard, little reserve"),
            )
        };
        issue(
            issues,
            kind,
            severity,
            owner
                .get(min_i)
                .and_then(|i| blocks.get(*i))
                .map(|b| b.node_id.as_str()),
            message,
        );
    }
    Ok(())
}
/// Whether any step has an HR target or an `hr<` end, so its plan depends on HR max and resting HR.
fn hr_bearing(raws: &[Raw<'_>]) -> bool {
    raws.iter().any(|r| {
        matches!(r.step.target, PowerTarget::Hr { .. })
            || matches!(r.step.end, StepEnd::HrRecovery { .. })
    })
}
/// The whole-workout warning that an HR-bearing step was planned at an HR max or resting HR that is not measured,
/// naming the values: "HR plan assumes HR max 180 (estimated) / resting 60 (default)" (ADR-0009 §2.1.4). Nothing
/// when the workout has no HR-bearing step or both are measured.
fn hr_assumed(hr_bearing: bool, a: &Athlete, bases: HrBases, issues: &mut Vec<ValidationIssue>) {
    if !hr_bearing || (bases.max_hr == HrBasis::Measured && bases.rest_hr == HrBasis::Measured) {
        return;
    }
    let named = |value: f64, basis: HrBasis| {
        let value = display_number(js_round(value));
        match basis {
            HrBasis::Measured => value,
            HrBasis::Estimated => format!("{value} (estimated)"),
            HrBasis::Default => format!("{value} (default)"),
        }
    };
    issue(
        issues,
        ValidationKind::HrReferencesAssumed,
        Severity::Warning,
        None,
        format!(
            "HR plan assumes HR max {} / resting {}",
            named(a.max_hr, bases.max_hr),
            named(a.rest_hr, bases.rest_hr)
        ),
    );
}
/// Flatten and estimate a workout using the frozen reference algorithms (ADR-0001 §3).
/// Invalid prescriptions remain typed diagnostics; unsafe arithmetic/size returns an error.
/// HR-bearing steps use `opts.athlete`'s HR max and resting HR; `opts.hr_bases` says whether each is measured,
/// which decides the severity of `RecoveryTargetOutsideRange` and whether `HrReferencesAssumed` is reported
/// (ADR-0009 §2.1.4).
/// Limits: 32 enclosing repeats, 100,000 expanded node visits (each visit to a repeat
/// or step counts once, including revisits of the same source node; skipped children
/// are not visited), 604,800 duration seconds per block and
/// rounded trace samples overall. Finite-input divergences, including precision loss:
/// <https://github.com/gerchowl/crank/issues/160>. No clock, I/O or global state.
///
/// # Extreme values
/// Distinct classes, all documented here (#160). The frozen TS compiler has no bounds and may
/// hang or allocate without limit; none of the following changes a frozen vector.
/// - *Invalid prescriptions* (zero or negative FTP, out-of-range targets) are typed diagnostics
///   in `issues`, never errors. Comparison-only NaN/Infinity produced by finite inputs
///   (including watts/HR percentages at zero FTP) keeps JS semantics, and `Math.max`
///   propagates NaN during phase classification.
/// - [`CompileError::NonFinite`] is reserved for supplied numbers that are NaN or infinite.
/// - [`CompileError::InvalidArithmetic`] is nonfinite arithmetic *needed for output* from finite
///   inputs: overflow or undefined calculations, where TS may emit NaN or infinity. Example:
///   FTP 0, a hard step, then an HR-recovery step: TS reports NaN `durS`/`totalS`; this
///   returns the error. Guards also bound intermediates before their consumers, such as
///   expanded progression offsets that rest/HR targets would discard, so these remain safety
///   divergences even when TS eventually emits finite data. Public helpers validate supplied
///   athlete and offset parameters even when a target does not consume them.
/// - An infinite HR-recovery estimate is clamped to the finite duration bounds as in TS; an
///   unused NaN HR state does not reject an otherwise finite compile.
/// - Positive durations that cannot advance the `f64` timeline are
///   [`CompileError::TimelinePrecision`].
/// - Diagnostic text normalises signed zero to `0` as JS does; other extreme finite values use
///   Rust shortest-decimal formatting, which can differ from JS exponent notation.
///
/// # Variables
/// [`resolve_vars`] runs first when the workout declares or uses a variable; its refusal is
/// [`CompileError::Resolve`] (repeats nested too deep stay [`CompileError::NestingTooDeep`]).
///
/// # Errors
/// Returns [`CompileError`] for nonfinite inputs, nonfinite arithmetic needed in output,
/// unresolved variables, or exceeded safety bounds. Comparison-only NaN/Infinity retains
/// TS semantics.
pub fn compile_workout(
    w: &Workout,
    opts: &CompileOptions,
) -> Result<CompiledWorkout, CompileError> {
    // Variables first (ADR-0008 §2.13); a tree without any is compiled exactly as before.
    let resolved;
    let w = if w.vars.is_empty() && !super::vars::has_refs(&w.nodes) {
        w
    } else {
        resolved = resolve_vars(w).map_err(|e| match e {
            ResolveError::NestingTooDeep { .. } => CompileError::NestingTooDeep,
            e => CompileError::Resolve(e),
        })?;
        &resolved
    };
    let mut compiled = compile_at(w, opts, At::Max)?;
    if !compiled.ranged_groups.is_empty() {
        // The lower ends of the ranges: the same compiler with every ranged instance at its
        // `min` (ADR-0010 §2.8); its issues are not the workout's, which are the maximum's.
        let min = compile_at(w, opts, At::Min)?;
        compiled.total_range_s[0] = min.total_range_s[0];
        // §2.8's ordering (every count in between inside the range) holds only for a workout
        // that rides: one with an Error can invert it (a short low rep between hard blocks
        // lowers the NP windows across its seams, refused by `TriggerNotWatched`), so a refused
        // workout has no TSS range.
        if !compiled
            .issues
            .iter()
            .any(|i| i.severity == Severity::Error)
        {
            compiled.tss_range = Some([min.tss, compiled.tss]);
        }
    }
    Ok(compiled)
}
/// The ranged-set checks that read the flattened tree, before its timeline: the pins across a
/// set's end (ADR-0010 §2.2) and the trigger's range (§2.6).
fn ranged_before_timeline(
    flat: &mut Flatten<'_>,
    pinned: &[[bool; 2]],
    athlete: &Athlete,
    bases: HrBases,
) -> Result<(), CompileError> {
    ranged_pins(
        &flat.raws,
        &flat.groups,
        pinned,
        flat.ftp,
        athlete,
        &mut flat.issues,
    );
    trigger_range(&flat.groups, athlete, bases, &mut flat.issues)
}
/// [`compile_workout`] of a resolved workout with every ranged repeat expanded to `at`.
fn compile_at(w: &Workout, opts: &CompileOptions, at: At) -> Result<CompiledWorkout, CompileError> {
    input_finite(w.ftp)?;
    let a = opts.athlete.clone().unwrap_or_default();
    athlete_finite(&a)?;
    let tau = input_finite(opts.usual_tau_s.unwrap_or(55.))?;
    let mut flat = Flatten {
        raws: Vec::new(),
        groups: Vec::new(),
        issues: Vec::new(),
        visits: 0,
        ftp: w.ftp,
        at,
    };
    if w.ftp <= 0. {
        issue(
            &mut flat.issues,
            ValidationKind::InvalidFtp,
            Severity::Error,
            None,
            "FTP must be positive".into(),
        );
    }
    for (i, n) in w.nodes.iter().enumerate() {
        flat.visit(n, vec![i], vec![], Offset::default(), None)?;
    }
    let hr_bearing = hr_bearing(&flat.raws);
    let phases = phases(&flat.raws, w.ftp)?;
    let (powers, pinned) = pinned_powers(&flat.raws, w.ftp, &a, &mut flat.issues);
    ranged_before_timeline(&mut flat, &pinned, &a, opts.hr_bases)?;
    let mut timeline = Timeline {
        ftp: w.ftp,
        athlete: &a,
        bases: opts.hr_bases,
        tau,
        hr: a.rest_hr + 10.,
        total: 0.,
        range: [0., 0.],
        issues: flat.issues,
    };
    let mut blocks = Vec::new();
    for (((r, p), power), pinned) in flat.raws.into_iter().zip(phases).zip(powers).zip(pinned) {
        blocks.push(timeline.block(r, p, power?, pinned)?);
    }
    not_watched(&flat.groups, &blocks, &mut timeline.issues)?;
    let (trace, owner) = power_trace(&blocks)?;
    let np = normalized_power(&trace)?;
    let intensity = if w.ftp > 0. { finite(np / w.ftp)? } else { 0. };
    let seconds = u32::try_from(trace.len()).map_err(|_| CompileError::TraceLimit)?;
    let tss = if w.ftp > 0. {
        finite(((f64::from(seconds) * np * intensity) / (w.ftp * 3600.)) * 100.)?
    } else {
        0.
    };
    let mut tiz = [0u32; 7];
    for p in &trace {
        tiz[power_zone(*p, w.ftp)] += 1;
    }
    reserve_diagnostic(&trace, &owner, &blocks, w.ftp, &mut timeline.issues)?;
    if w.nodes.is_empty() {
        issue(
            &mut timeline.issues,
            ValidationKind::EmptyWorkout,
            Severity::Error,
            None,
            "Workout is empty".into(),
        );
    } else if timeline.total > 1200.
        && blocks
            .iter()
            .rev()
            .take_while(|b| b.phase == Phase::Cooldown)
            .map(|b| b.dur_s)
            .sum::<f64>()
            < 180.
    {
        issue(
            &mut timeline.issues,
            ValidationKind::MissingCooldown,
            Severity::Warning,
            None,
            "No cool-down (≥ 3 min easy) at the end".into(),
        );
    }
    hr_assumed(hr_bearing, &a, opts.hr_bases, &mut timeline.issues);
    Ok(CompiledWorkout {
        blocks,
        total_s: timeline.total,
        total_range_s: timeline.range,
        tss: js_round(finite(tss * 10.)?) / 10.,
        intensity_factor: js_round(finite(intensity * 1000.)?) / 1000.,
        time_in_zone_s: tiz,
        issues: timeline.issues,
        tss_range: None,
        ranged_groups: flat.groups.iter().map(Group::output).collect(),
    })
}
