//! Compiler contract; seconds, watts and dimensionless training scores (ADR-0001 §3–4).
use serde::{Deserialize, Serialize};

/// Athlete parameters used for compile-time HR estimates. The core builds them from the ride's athlete snapshot
/// ([`crate::athlete::AthleteSnapshot::compile_options`], ADR-0009 §2.1.4); [`Athlete::default`] is the frozen
/// reference of the TS port, which the domain's own tests compile at.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct Athlete {
    /// Functional threshold power, watts; compilation overrides it with workout FTP.
    pub ftp: f64,
    /// Body mass, kilograms; `None` when the rider has not set it (never 0). Not used by compilation yet.
    pub weight_kg: Option<f64>,
    /// Maximum heart rate, beats per minute.
    pub max_hr: f64,
    /// Resting heart rate, beats per minute.
    pub rest_hr: f64,
}
impl Default for Athlete {
    fn default() -> Self {
        Self {
            ftp: 280.,
            weight_kg: Some(72.),
            max_hr: 190.,
            rest_hr: 50.,
        }
    }
}
/// How a heart-rate reference that compilation uses was obtained (ADR-0009 §2.1.4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum HrBasis {
    /// Measured or typed in by the rider: an `hr<` target outside it is an error.
    #[default]
    Measured,
    /// HR max's age prior (Tanaka): an `hr<` target outside it is a warning.
    Estimated,
    /// A named fallback of [`crate::athlete::prior`] for an unset value: an `hr<` target outside it is a warning.
    Default,
}
/// How the athlete's HR max and resting HR were obtained. The default (both measured) is the domain's reference
/// athlete as before ADR-0009 §2.1.4; the core passes the snapshot's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct HrBases {
    /// HR max's basis.
    pub max_hr: HrBasis,
    /// Resting HR's basis.
    pub rest_hr: HrBasis,
}
/// Optional physiological inputs; defaults match the frozen reference.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct CompileOptions {
    /// Athlete parameters; workout FTP always wins.
    pub athlete: Option<Athlete>,
    /// Usual HR recovery time constant, seconds (default 55).
    pub usual_tau_s: Option<f64>,
    /// How `athlete`'s HR max and resting HR were obtained: a value that is not measured is named in a
    /// [`ValidationKind::HrReferencesAssumed`] warning when the workout has an HR-bearing step, and an `hr<` target
    /// outside it is a warning, not an error (ADR-0009 §2.1.4).
    #[serde(default)]
    pub hr_bases: HrBases,
}
/// Additive repeat progression, applied only to work steps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct Offset {
    /// Additional watts.
    pub watts: f64,
    /// Additional percentage points of FTP.
    pub pct: f64,
}
/// Display phase, classified before progression changes intensity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Easy blocks before work, or explicitly labelled warm.
    Warmup,
    /// Work intensity, or the highest intensities in an easy ride.
    Work,
    /// Easy block between work or HR-triggered recovery.
    Recovery,
    /// Easy blocks after work, or explicitly labelled cool.
    Cooldown,
    /// Unconstrained riding.
    Free,
}
/// Flattened occurrence of a step; repeated occurrences retain the source identity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct FlatBlock {
    /// Zero-based child indices from the root to the source step.
    pub path: Vec<usize>,
    /// Zero-based enclosing repeat iterations.
    pub iteration: Vec<usize>,
    /// Source step identity.
    pub node_id: String,
    /// Start on the workout timeline, seconds.
    pub start_s: f64,
    /// Expected duration, seconds.
    pub dur_s: f64,
    /// Initial target, watts (rounded to tenths).
    pub power_from: f64,
    /// Final target, watts (rounded to tenths).
    pub power_to: f64,
    /// Display phase.
    pub phase: Phase,
    /// Open-ended duration bounds, seconds; omitted for fixed-duration steps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dur_range_s: Option<[f64; 2]>,
    /// The start is an `auto` end, pinned to the previous block's `power_to` (ADR-0008 §2.5);
    /// omitted when false, so a compiled snapshot without auto ramps is unchanged. The engine
    /// ignores it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned_from: bool,
    /// The end is an `auto` end, pinned to the next block's `power_from` (ADR-0008 §2.5);
    /// omitted when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned_to: bool,
    /// Set when the block belongs to a rep the ride may drop (ADR-0010 §2.6): every block of a
    /// rep beyond a ranged group's `min`, and with `!last` also the last child of rep `min`.
    /// Inside nested ranged groups it names the outermost group that may drop the block.
    /// Omitted when `None`, so a compiled snapshot without ranged repeats is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ranged: Option<RangedRep>,
}
/// The droppable rep a [`FlatBlock`] belongs to (ADR-0010 §2.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct RangedRep {
    /// Depth of the ranged repeat: its rep counter is `FlatBlock::iteration[group_depth]`.
    pub group_depth: usize,
    /// Zero-based rep within the group.
    pub rep: usize,
    /// Fewest reps of the group.
    pub min: usize,
    /// Most reps of the group (its compiled count).
    pub max: usize,
}
/// One instance of a ranged repeat on the compiled timeline (ADR-0010 §2.6): DESIGN §17.1's
/// `GroupId` (`path`, `iteration`), with its bounds and resolved trigger. Each enclosing
/// iteration is its own instance with its own trigger state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct RangedGroup {
    /// Child indices from the root to the ranged repeat node.
    pub path: Vec<usize>,
    /// Iterations of the repeats around it.
    pub iteration: Vec<usize>,
    /// The repeat node's identity.
    pub node_id: String,
    /// Fewest reps.
    pub min: usize,
    /// Most reps.
    pub max: usize,
    /// The end condition, its values resolved.
    pub trigger: super::Trigger,
    /// `!last`: the final rep drops its last child.
    pub skip_last_rest: bool,
}
/// Validation severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Invalid prescription.
    Error,
    /// Potentially unsuitable prescription.
    Warning,
}
/// Machine-readable prescription diagnostics; messages retain reference wording.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum ValidationKind {
    /// FTP is not positive.
    InvalidFtp,
    /// Repeat count is not a positive integer.
    InvalidRepeatCount,
    /// Repeat contains no children.
    EmptyRepeat,
    /// Time duration is not positive.
    InvalidDuration,
    /// Work target is not positive.
    InvalidKilojoules,
    /// Recovery minimum exceeds maximum.
    ReversedRecoveryBounds,
    /// Recovery HR threshold is outside the athlete's resting and maximum HR: an error against a measured bound, a
    /// warning against a prior or fallback one (ADR-0009 §2.1.4).
    RecoveryTargetOutsideRange,
    /// Recovery HR threshold is likely unreachable.
    UnreachableRecovery,
    /// Target exceeds the hardware or four-times-FTP ceiling.
    ExcessivePower,
    /// Sprint intensity lasts over 60 seconds.
    LongSprint,
    /// W′ reserve is negative.
    DepletedReserve,
    /// W′ reserve is below 15 percent.
    LowReserve,
    /// No root nodes.
    EmptyWorkout,
    /// A ride longer than 20 minutes lacks 180 seconds of final cooldown.
    MissingCooldown,
    /// A ramp's `auto` end has no block before (start) or after (end) it (ADR-0008 §2.3).
    AutoRampNoNeighbour,
    /// A ramp's `auto` end meets a block without planned power: `free` or a heart-rate target.
    AutoRampUnplannedNeighbour,
    /// A ramp's `auto` end meets the `auto` start of the next ramp (possibly itself, in the
    /// next iteration); reported on the ramp whose end is pinned.
    AutoRampFacing,
    /// An auto ramp with no `auto` end, only reachable by building or deserialising a tree.
    AutoRampNotPinned,
    /// The workout has an HR-bearing step (an HR target or an `hr<` end) and HR max or resting HR is not measured: the
    /// plan assumes the age prior or a named fallback, and the warning names the values (ADR-0009 §2.1.4).
    HrReferencesAssumed,
    /// A pinned ramp end whose neighbour depends on how many reps of a ranged set are ridden
    /// (ADR-0010 §2.2).
    PinAcrossRangedRep,
    /// A ranged set's heart-rate trigger is outside the athlete's resting and maximum HR: an
    /// error against a measured bound, a warning against a prior or a fallback (ADR-0009 §2.1.4).
    TriggerOutsideRange,
    /// A ranged set's watched reps have no work block, or no run of work as long as the
    /// trigger's hold (ADR-0010 §2.4).
    TriggerNotWatched,
}
/// Prescription diagnostic with a typed kind and human-readable reference message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct ValidationIssue {
    /// Machine-readable diagnosis.
    pub kind: ValidationKind,
    /// Error or warning.
    pub severity: Severity,
    /// Source identity, absent for whole-workout diagnostics.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    /// Display message; consumers should branch on kind.
    pub message: String,
}
/// Compiled timeline and estimated training load.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct CompiledWorkout {
    /// Ordered blocks tiling the expected timeline.
    pub blocks: Vec<FlatBlock>,
    /// Expected total duration, seconds.
    pub total_s: f64,
    /// Sum of lower and upper duration bounds, seconds; with ranged repeats the lower bound is
    /// the length with every ranged instance at its `min` (ADR-0010 §2.8).
    pub total_range_s: [f64; 2],
    /// Training stress score, rounded to tenths; at the maximum with ranged repeats.
    pub tss: f64,
    /// The TSS of the shortest plan (every ranged instance at its `min`) and of the longest
    /// (every one at its `max`), sorted ascending (ADR-0010 §2.8); `None` without ranged
    /// repeats, where `tss` is exact (see [`Self::tss_ends`]). Not a bound: an added rep
    /// changes the 30 s NP windows across its seams, so a count in between can land slightly
    /// outside it (`30s 100%, 1..3x[hr>=170](6s 80%, 3s 0%), 30s 100%`: 2 reps score 1.5, the
    /// pair is 1.6–1.6). Omitted when `None`, so a snapshot compiled before ranged repeats
    /// existed reads unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tss_range: Option<[f64; 2]>,
    /// Intensity factor (NP / FTP), rounded to thousandths.
    #[serde(rename = "if")]
    pub intensity_factor: f64,
    /// Rounded one-second trace sample counts in seven power zones.
    pub time_in_zone_s: [u32; 7],
    /// Prescription diagnostics in reference order.
    pub issues: Vec<ValidationIssue>,
    /// Every instance of a ranged repeat, in timeline order (ADR-0010 §2.6); omitted when
    /// empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ranged_groups: Vec<RangedGroup>,
}
impl CompiledWorkout {
    /// The two ends of the TSS range before the ride: [`Self::tss_range`], or `[tss, tss]` for
    /// a workout without ranged repeats. Ends, not bounds: a count in between can score
    /// outside them (ADR-0010 §2.8).
    #[must_use]
    pub fn tss_ends(&self) -> [f64; 2] {
        self.tss_range.unwrap_or([self.tss, self.tss])
    }
}
/// Compilation cannot safely produce finite, bounded output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum CompileError {
    /// A supplied numeric input is NaN or infinite.
    NonFinite,
    /// Finite inputs produce nonfinite arithmetic required in the output.
    InvalidArithmetic,
    /// Repeat nesting exceeds the DSL's bound.
    NestingTooDeep,
    /// More than 100,000 expanded node visits, counting repeats and step occurrences.
    /// A repeat with one child and 100,000 iterations requires 100,001 visits.
    ExpansionLimit,
    /// More than 604,800 rounded one-second samples, or duration seconds.
    TraceLimit,
    /// A positive duration cannot advance the floating-point timeline.
    TimelinePrecision,
    /// The workout's variables do not resolve (ADR-0008 §2.10): a tree built or deserialised
    /// directly with an unknown name, a mismatched type or a value its field cannot hold.
    Resolve(super::ResolveError),
}
impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Resolve(e) => write!(f, "Resolve: {e}"),
            _ => write!(f, "{self:?}"),
        }
    }
}
impl std::error::Error for CompileError {}
