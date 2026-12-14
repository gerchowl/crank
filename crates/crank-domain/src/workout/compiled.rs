//! Compiler contract; seconds, watts and dimensionless training scores (ADR-0001 §3–4).
use serde::{Deserialize, Serialize};

/// Reference athlete parameters used for compile-time HR estimates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct Athlete {
    /// Functional threshold power, watts; compilation overrides it with workout FTP.
    pub ftp: f64,
    /// Body mass, kilograms.
    pub weight_kg: f64,
    /// Maximum heart rate, beats per minute.
    pub max_hr: f64,
    /// Resting heart rate, beats per minute.
    pub rest_hr: f64,
}
impl Default for Athlete {
    fn default() -> Self {
        Self {
            ftp: 280.,
            weight_kg: 72.,
            max_hr: 190.,
            rest_hr: 50.,
        }
    }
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
    /// Recovery HR threshold is outside the athlete's resting and maximum HR.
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
    /// A pinned ramp end whose neighbour depends on how many reps of a ranged set are ridden
    /// (ADR-0010 §2.2).
    PinAcrossRangedRep,
    /// A ranged set's heart-rate trigger is outside the athlete's resting and maximum HR.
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
    /// The TSS with every ranged instance at its `min` and at its `max` (ADR-0010 §2.8);
    /// `None` without ranged repeats, where `tss` is exact (see [`Self::tss_bounds`]). Omitted
    /// when `None`, so a snapshot compiled before ranged repeats existed reads unchanged.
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
    /// The TSS range before the ride: [`Self::tss_range`], or `[tss, tss]` for a workout
    /// without ranged repeats.
    #[must_use]
    pub fn tss_bounds(&self) -> [f64; 2] {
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
