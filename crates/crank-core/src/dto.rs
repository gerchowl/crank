//! Wire types of the facade (ADR-0001 §4.1: camelCase structs, `snake_case` enums,
//! seconds as `f64`, `Option` as `T | null`).
use crate::error::{ApiError, ErrorCode};
use crank_domain::athlete::{AthleteParam, AthleteSnapshot, Entry, Estimate, Resolved, Source};
use crank_domain::workout::{
    self, CompileError, CompiledWorkout, DslError, FlatBlock, Phase, Severity, Unit,
    ValidationIssue, ValidationKind, VarDecl, Workout, WorkoutNode, print_expr, var_values,
};
use crank_engine::{LinkStatus, StreamStatus, Tuning};
use crank_store::Proposal;
use serde::{Deserialize, Serialize};

/// What the running core is: answered by `core_ready`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CoreInfo {
    /// Application version.
    pub version: String,
    /// Devices are simulated (`--sim`): no hardware is touched.
    pub sim: bool,
    /// Store schema version.
    pub schema_version: u32,
}

/// The two device roles of a ride.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum DeviceRole {
    /// The smart trainer.
    Trainer,
    /// The heart-rate strap.
    HeartRate,
}
impl DeviceRole {
    /// The `device.kind` column value.
    pub(crate) fn kind(self) -> &'static str {
        match self {
            Self::Trainer => "trainer",
            Self::HeartRate => "hr",
        }
    }
}

/// What the rider is likely to do next, as the UI reports it (`links_intent`, ADR-0002
/// §5.1.2). The core owns every timer and decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LinkIntent {
    /// The window is visible and focused and shows a warm view (Today, Workouts, the Ready
    /// sheet): sent when it appears or gains focus, and again on rider input, at most once
    /// per 30 s. `ready` is the Ready sheet while no ride is loaded: it holds without input.
    Likely {
        /// The Ready sheet over a load in flight or failed.
        ready: bool,
    },
    /// The rider pressed Retry on a link chip: attempt every device now, scan continuously
    /// again and clear the `RiderRelease` latch.
    Retry,
    /// The window shows another view: the idle timer starts.
    Left,
    /// crank is no longer the frontmost app: the background grace starts.
    Background,
    /// Cool down now.
    Release {
        /// Why.
        reason: ReleaseReason,
    },
}

/// Why the keeper's links are released at once (ADR-0002 §5.1.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseReason {
    /// The window is minimised or the app is hidden.
    Hidden,
    /// The Mac is about to sleep; it also discards a loaded ride that has not started.
    Sleep,
    /// Settings → Devices is open: pairing needs the devices free.
    Devices,
    /// "Release trainer": also latches the trainer until a load or Retry, and discards a
    /// loaded ride that has not started. Refused during a started ride.
    RiderRelease,
}

/// The link phase of one paired device (ADR-0002 §5.1.1), as the link keeper reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum LinkPhase {
    /// Not connected, no attempt running.
    Cold,
    /// Resolving the peripheral (adapter lookup, then the shared scan).
    Searching,
    /// GATT connect, discovery, subscribe, DIS read and identity check.
    Connecting,
    /// Trainer only: page 55 written, the page-54 reply awaited.
    Handshake,
    /// Connected and checked; the keeper holds the link and writes nothing.
    Warm,
    /// The last attempt failed (not seen, connect failed, identity mismatch, timeout), or
    /// the warm link was lost; kept until the next attempt.
    NotFound,
    /// Handed to a ride: its live state is the ride stream's (`StreamFrame.links`,
    /// `device_links().link`), not the keeper's. Only the devices handed over at `ride_load`
    /// are `riding`; one that was not `warm` then stays the keeper's, in its own phase.
    Riding,
}

/// The latest telemetry of a warm link (ADR-0002 §5.1.3: the keeper reads only telemetry
/// while warm, for the chips).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum LinkSample {
    /// The trainer's last sample: each field is the last value it reported.
    Trainer {
        /// Instantaneous power, W.
        power_w: Option<u16>,
        /// Cadence, rpm.
        cadence_rpm: Option<u8>,
    },
    /// The strap's last sample.
    HeartRate {
        /// Heart rate, bpm; `null` when the strap reports none (no skin contact).
        bpm: Option<u8>,
    },
}

/// One paired device as the link keeper sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DeviceLinkView {
    /// Its phase.
    pub phase: LinkPhase,
    /// Its latest sample while `warm` and since it became `warm`; `null` in every other phase.
    pub sample: Option<LinkSample>,
}

/// The link keeper's complete state (ADR-0002 §5.1.4), as each [`LinkFrame`] carries it.
///
/// **One source per device.** A device in [`LinkPhase::Riding`] is held by the ride: read its
/// live state from the ride stream (`StreamFrame.links`). Every other device is read from here.
/// The rule is per device: during a ride whose strap missed the load, the trainer is `riding`
/// and the strap keeps its own phase (e.g. `not_found`). It holds from the hand-over on: a
/// device is `riding` as soon as a load is handed it, before any ride stream exists. Until
/// `ride_load` answers, `ride_status().load` ([`LoadProgress`], the keeper's phases) only
/// repeats `riding` and adds no progress information; from its answer on, the ride's
/// stream, once opened, carries the device's live state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LinkView {
    /// The trainer; `null` when none is paired.
    pub trainer: Option<DeviceLinkView>,
    /// The strap; `null` when none is paired.
    pub strap: Option<DeviceLinkView>,
}

/// The window's link channel (`links_open`): unique per process, owned by the window that
/// opened it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, specta::Type)]
pub struct LinksId(pub u32);

/// The link keeper's state with its number: one frame of the window's link channel
/// (`links_open`, ADR-0002 §5.1.4). It is the only way the keeper's state reaches the page:
/// `links_intent` answers nothing (#597).
///
/// Each frame is the complete state, so the latest wins: the page applies every frame it
/// receives, in order, and acks it. At most one frame is unacknowledged (`links_ack`): while
/// the window has not acknowledged the last one, changes are coalesced into the next, which
/// is again the complete state, so nothing is lost and there is no resync.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LinkFrame {
    /// The state's number: +1 per change of the keeper's state (a phase or a sample), the
    /// same for every window; `0` before the keeper has published. Its one use is the ack
    /// (`links_ack`). A channel sends only on change, so its frames' `seq`s increase but can
    /// skip the changes it coalesced. The state changes with the samples, a few times per
    /// second (FE-C pages at 4 Hz, a strap at about 1 Hz), so a `u32` does not wrap within a
    /// process's uptime: 2^32 changes at 10 per second take 13 years.
    pub seq: u32,
    /// The keeper's state.
    pub links: LinkView,
}

/// A window's snapshot channel (`ui_open`, ADR-0001 §4.3.5): a per-process counter from 1,
/// never reused, owned by the window that opened it.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, specta::Type,
)]
pub struct UiChannelId(pub u32);

/// One frame of a window's snapshot channel (ADR-0001 §4.3.2): the full current state and
/// the points from the channel's cursor.
///
/// The page, for each frame of the channel it holds and in arrival order, replaces `ride`,
/// `loading` and `devices`; per series replaces its points when `from` is 0 and appends them
/// otherwise; then acks with `ui_ack(channel, seq)`. Nothing else is sent until that ack.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct UiFrame {
    /// The channel the frame belongs to; the page acks with it.
    pub channel: UiChannelId,
    /// Per channel, from 0, +1 per frame (wrapping); the ack names it.
    pub seq: u32,
    /// The loaded ride, or the last ended one; `null` before any, after an unload, and from
    /// the start of a load until it installs its ride.
    pub ride: Option<RideView>,
    /// A `ride_load` is under way; its per-device progress is `devices`.
    pub loading: bool,
    /// Both roles, always.
    pub devices: DevicesView,
    /// The points from this channel's cursor.
    pub series: SeriesDelta,
}

/// The state part of a [`UiFrame`], as [`crate::Core::snapshot`] answers it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct UiState {
    /// As [`UiFrame::ride`].
    pub ride: Option<RideView>,
    /// As [`UiFrame::loading`].
    pub loading: bool,
    /// As [`UiFrame::devices`].
    pub devices: DevicesView,
}

/// The loaded ride, or the last ended one (ADR-0001 §4.3.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RideView {
    /// The id `ride_load` answered.
    pub id: String,
    /// `null` for a free ride.
    pub workout_id: Option<String>,
    /// The engine's status.
    pub status: StreamStatus,
    /// This tick's values, for the big numbers.
    pub live: LiveValues,
    /// `null` until the ride is over.
    pub ended: Option<RideEnding>,
    /// A bounded engine request timed out, or the ride in progress has not published its
    /// status for 1 s (#351); kept until the ride ends.
    pub engine_unresponsive: bool,
}

/// How a ride ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum RideEnding {
    /// The engine ended it.
    Finished,
    /// The core ended it by force, the engine stuck or gone (#331): recorded as aborted,
    /// without a summary.
    Forced,
}

/// The latest tick's values; each `null` while paused, lost, in a gap or not riding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LiveValues {
    /// Power, W.
    pub power_w: Option<u16>,
    /// Cadence, rpm.
    pub cadence_rpm: Option<u16>,
    /// Heart rate, bpm.
    pub hr_bpm: Option<u16>,
}

/// Both device roles (ADR-0001 §4.3.6): one source per device.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DevicesView {
    /// The trainer.
    pub trainer: DeviceView,
    /// The strap.
    pub strap: DeviceView,
}

/// One role: its pairing, the keeper's phase and, while a ride holds it, the ride's link.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DeviceView {
    /// `null` when nothing is paired for the role; each string cut to 64 bytes.
    pub paired: Option<PairedDevice>,
    /// The keeper's phase (ADR-0002 §5.1.1); `null` exactly when not paired.
    pub phase: Option<LinkPhase>,
    /// The ride's link state, from the same engine status as `ride.status`; set exactly when
    /// `phase` is `riding` (`connecting` until the load has installed its ride).
    pub link: Option<LinkStatus>,
    /// The keeper's latest sample while `warm`; `null` otherwise.
    pub sample: Option<LinkSample>,
}

/// The points of each series from the channel's cursor.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SeriesDelta {
    /// Power, W, 4 Hz.
    pub power: Points,
    /// Cadence, rpm, 2 Hz.
    pub cadence: Points,
    /// Heart rate, bpm, 2 Hz.
    pub hr: Points,
}

/// Up to 256 consecutive points of one series, oldest first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Points {
    /// Index of the first point, always the length the page holds; 0 starts the series again.
    pub from: u32,
    /// Session time, s.
    pub t: Vec<f64>,
    /// Workout time, s.
    pub w: Vec<f64>,
    /// The value: W, rpm or bpm.
    pub v: Vec<u16>,
}

/// The phases of a load in flight (`ride_status().load`, ADR-0002 §5.1.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LoadProgress {
    /// The trainer's phase. A load with no trainer paired fails at once
    /// (`device_unavailable`); until it answers the trainer reads `cold`.
    pub trainer: LinkPhase,
    /// The strap's phase; `null` when none is paired.
    pub strap: Option<LinkPhase>,
}

/// A peripheral seen by a scan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ScannedDevice {
    /// Host-local peripheral id: pass it to `device_pair`.
    pub id: String,
    /// Advertised name.
    pub name: Option<String>,
    /// Offers a trainer protocol.
    pub trainer: bool,
    /// Offers the Heart Rate Service.
    pub heart_rate: bool,
    /// Already remembered in any role.
    pub paired: bool,
}

/// A remembered pairing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PairedDevice {
    /// Role it is used in.
    pub role: DeviceRole,
    /// Host-local peripheral id.
    pub id: String,
    /// Advertised name.
    pub name: Option<String>,
    /// DIS serial, read when pairing.
    pub serial: Option<String>,
    /// DIS model, read when pairing.
    pub model: Option<String>,
}

/// A device whose identifiers the bug report maps to its role ([`crate::Core::known_devices`],
/// ADR-0003 §2.3). Desktop-side only: it never crosses to the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownDevice {
    /// Role it is paired in.
    pub role: DeviceRole,
    /// Host-local peripheral id (the `CoreBluetooth` UUID on macOS).
    pub platform_id: String,
    /// Advertised (local) name.
    pub name: Option<String>,
    /// DIS serial.
    pub serial: Option<String>,
}

/// One role's pairing and live link (`device_links`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DeviceLinkInfo {
    /// The role.
    pub role: DeviceRole,
    /// Who is paired for it.
    pub device: Option<PairedDevice>,
    /// Live link state of the loaded ride; `null` without a ride, and after it ends.
    pub link: Option<LinkStatus>,
    /// The link keeper's phase of the paired device (`riding` while a ride holds it, whose
    /// state is then `link`); `null` when none is paired.
    pub phase: Option<LinkPhase>,
}

/// A library workout in a list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WorkoutSummary {
    /// Stable id: pass it to `ride_load`.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Compiled duration, s; `None` for a workout that does not compile (`error`).
    pub total_s: Option<f64>,
    /// Estimated training stress; `None` for a workout that does not compile (`error`).
    pub tss: Option<f64>,
    /// The FTP it is compiled at, W: the athlete model's current FTP (ADR-0009 §2.1.4).
    pub ftp: f64,
    /// One of crank's own workouts: read-only, so editing it means a copy (DESIGN §5.7, #110).
    pub builtin: bool,
    /// Why a stored workout does not compile; `None` for one that does. One
    /// such workout is a row of its own and never fails the list (#793): `workout_get` answers
    /// the same reason, and `workout_delete` still removes it.
    pub error: Option<String>,
}

/// A workout with its compiled form.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WorkoutDetail {
    /// The workout tree.
    pub workout: Workout,
    /// Its DSL text.
    pub dsl: String,
    /// The compiled timeline.
    pub compiled: CompiledView,
    /// One of crank's own workouts: read-only (`workout_save` and `workout_delete` refuse its id).
    pub builtin: bool,
    /// The head span of each node of `workout` in `dsl`, in pre-order (ADR-0011 §2.3): the
    /// editor opens with them, to place compile issues on their block. Empty for no nodes, and
    /// empty for a tree that compiles but whose printed `dsl` does not read back (a 0.4 s step
    /// prints `0s`): the core logs a WARN for it and the workout still loads.
    pub spans: Vec<NodeSpan>,
}

/// What `workout_save` stores: a workout without its id, which the library owns (#110). The
/// editor's new workout starts as one (`workout_new`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WorkoutDraft {
    /// Display name: not blank, and at most 120 characters once trimmed.
    pub name: String,
    /// The FTP the editor previewed it at, W, stored as the informative `ftp_at_creation`;
    /// the library and `ride_load` compile it at the athlete model's FTP instead (ADR-0009
    /// §2.1.4).
    pub ftp: f64,
    /// The workout tree.
    pub nodes: Vec<WorkoutNode>,
    /// The tree's variable declarations, in order (ADR-0008 §2.6, §2.10), used or not: they
    /// are stored with the tree and printed with it.
    pub vars: Vec<VarDecl>,
}

/// One compiled block. The boundary owns this type: `crank-domain`'s `FlatBlock` indexes
/// with `usize`, which TypeScript cannot carry without precision loss, so indices are
/// converted with a checked cast (`TryFrom`) and a ride never silently truncates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WorkoutBlock {
    /// Child indices into the workout tree.
    pub path: Vec<u32>,
    /// Repeat counter of every enclosing repeat.
    pub iteration: Vec<u32>,
    /// Id of the source node.
    pub node_id: String,
    /// Start on the compiled timeline, s.
    pub start_s: f64,
    /// Planned duration, s.
    pub dur_s: f64,
    /// Target power at the start, W.
    pub power_from: f64,
    /// Target power at the end, W.
    pub power_to: f64,
    /// Display phase.
    pub phase: Phase,
    /// Shortest and longest duration for open-ended blocks, `null` otherwise.
    pub dur_range_s: Option<[f64; 2]>,
    /// `power_from` is an auto ramp's pinned start, taken from the block before (ADR-0008
    /// §2.5: the block list says "(auto)" after it).
    pub pinned_from: bool,
    /// `power_to` is an auto ramp's pinned end, taken from the block after.
    pub pinned_to: bool,
}
fn index(i: usize) -> Result<u32, ApiError> {
    u32::try_from(i).map_err(|_| ApiError::new(ErrorCode::Internal, "block index exceeds u32"))
}
impl TryFrom<&FlatBlock> for WorkoutBlock {
    type Error = ApiError;
    fn try_from(b: &FlatBlock) -> Result<Self, ApiError> {
        Ok(Self {
            path: b.path.iter().map(|i| index(*i)).collect::<Result<_, _>>()?,
            iteration: b
                .iteration
                .iter()
                .map(|i| index(*i))
                .collect::<Result<_, _>>()?,
            node_id: b.node_id.clone(),
            start_s: b.start_s,
            dur_s: b.dur_s,
            power_from: b.power_from,
            power_to: b.power_to,
            phase: b.phase,
            dur_range_s: b.dur_range_s,
            pinned_from: b.pinned_from,
            pinned_to: b.pinned_to,
        })
    }
}

/// A prescription diagnostic of the compiled workout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WorkoutIssue {
    /// Machine-readable diagnosis.
    pub kind: ValidationKind,
    /// Error or warning.
    pub severity: Severity,
    /// Source node, `null` for whole-workout diagnostics.
    pub node_id: Option<String>,
    /// Display message.
    pub message: String,
}
impl From<&ValidationIssue> for WorkoutIssue {
    fn from(i: &ValidationIssue) -> Self {
        Self {
            kind: i.kind,
            severity: i.severity,
            node_id: i.node_id.clone(),
            message: i.message.clone(),
        }
    }
}

/// A compiled workout as the UI sees it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CompiledView {
    /// Ordered blocks tiling the expected timeline.
    pub blocks: Vec<WorkoutBlock>,
    /// Expected total duration, s.
    pub total_s: f64,
    /// Sum of lower and upper duration bounds, s.
    pub total_range_s: [f64; 2],
    /// Training stress score.
    pub tss: f64,
    /// Intensity factor (NP / FTP).
    #[serde(rename = "if")]
    pub intensity_factor: f64,
    /// Seconds in each of seven power zones.
    pub time_in_zone_s: [u32; 7],
    /// Prescription diagnostics.
    pub issues: Vec<WorkoutIssue>,
    /// The FTP it was compiled at, W: the watts, TSS, IF and zones above assume it. A preview
    /// (the library, the editor) is at the athlete model's current FTP, a loaded ride at its
    /// frozen snapshot's (ADR-0009 §2.1.4).
    pub ftp_w: f64,
    /// The value of each of the workout's declarations, in order (ADR-0008 §2.12): the editor
    /// shows them beside the names and never evaluates an expression itself (§2.8).
    pub vars: Vec<VarView>,
}
impl CompiledView {
    /// The view of `c`, compiled at `ftp_w` from a workout with the declarations `vars`.
    ///
    /// # Errors
    /// `Internal` if a block index exceeds `u32`; `InvalidInput` if a declaration does not
    /// evaluate, which a compiled workout's never fail to (the compile resolved them first).
    pub fn new(c: &CompiledWorkout, ftp_w: f64, vars: &[VarDecl]) -> Result<Self, ApiError> {
        let values = var_values(vars).map_err(|e| ApiError::from(CompileError::Resolve(e)))?;
        Ok(Self {
            ftp_w,
            vars: vars
                .iter()
                .zip(values)
                .map(|(d, v)| VarView {
                    name: v.name,
                    unit: v.unit,
                    value: v.value,
                    expr: print_expr(&d.expr),
                })
                .collect(),
            blocks: c
                .blocks
                .iter()
                .map(WorkoutBlock::try_from)
                .collect::<Result<_, _>>()?,
            total_s: c.total_s,
            total_range_s: c.total_range_s,
            tss: c.tss,
            intensity_factor: c.intensity_factor,
            time_in_zone_s: c.time_in_zone_s,
            issues: c.issues.iter().map(WorkoutIssue::from).collect(),
        })
    }
}

/// Why a DSL text does not parse, as the editor shows it: the message, and the span of the
/// offending token to select. The boundary owns this type: `crank-domain`'s `DslError` holds
/// its span (and `DslErrorKind::NestingTooDeep` its bound) as `usize`, which TypeScript cannot
/// carry without precision loss, so the span is converted with a checked cast. The kind is not
/// carried: nothing in the UI branches on it (the editor shows the message, DESIGN §5.7).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DslProblem {
    /// Display text.
    pub message: String,
    /// UTF-16 offset of the offending token in the text, as in JavaScript strings.
    pub offset: u32,
    /// Its UTF-16 length; zero selects the end of the input.
    pub length: u32,
    /// The checked fixes of this problem (ADR-0011 §2.5): each one's whole fixed text parses;
    /// at most 3, and none for a text over 64 KiB or a problem whose intent is not in the text.
    pub fixes: Vec<DslFix>,
}
impl DslProblem {
    /// The boundary's problem of `e`, with its checked `fixes`.
    ///
    /// # Errors
    /// `Internal` if a span exceeds `u32`.
    pub fn new(e: &DslError, fixes: &[workout::DslFix]) -> Result<Self, ApiError> {
        Ok(Self {
            message: e.message.clone(),
            offset: utf16_u32(e.offset)?,
            length: utf16_u32(e.length)?,
            fixes: fixes
                .iter()
                .map(DslFix::try_from)
                .collect::<Result<_, _>>()?,
        })
    }
}

/// A replacement of a UTF-16 span of the text as parsed (ADR-0011 §2.3): length 0 inserts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DslEdit {
    /// UTF-16 offset of the replaced span.
    pub offset: u32,
    /// Its UTF-16 length.
    pub length: u32,
    /// The text put in its place; empty deletes the span.
    pub insert: String,
}

/// A fix the core has checked (ADR-0011 §2.3, §2.5): `edits` (sorted, neither overlapping nor
/// touching, in the original text's coordinates) give `result.text`, and `result` is its
/// parse, which the editor commits as one undo step without parsing again (§2.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DslFix {
    /// What the fix writes ("ramp", "hr>=170"), for "Did you mean ramp?"; for a hint's fix what
    /// it removes ("Remove $b, $a").
    pub label: String,
    /// The edits.
    pub edits: Vec<DslEdit>,
    /// The parse of the fixed text.
    pub result: FixedText,
}

/// The fixed text of a [`DslFix`] and its parse (ADR-0011 §2.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct FixedText {
    /// The text with the fix applied.
    pub text: String,
    /// Its workout tree; every node has a fresh id.
    pub nodes: Vec<WorkoutNode>,
    /// Its declarations, in order (ADR-0008 §2.6).
    pub vars: Vec<VarDecl>,
    /// The head span of each node, in pre-order of `nodes`.
    pub spans: Vec<NodeSpan>,
    /// Its hints, each without a fix: a fix's result is one level deep.
    pub hints: Vec<DslHint>,
}

/// What a hint is about (ADR-0011 §2.8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum DslHintKind {
    /// A declaration no block uses, directly or through a used declaration (ADR-0008 §2.6).
    UnusedVariable,
}

/// A hint on a text that parses (ADR-0011 §2.8): faint, never in the Summary, never blocking.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DslHint {
    /// What it is about.
    pub kind: DslHintKind,
    /// Display text ("$x is declared but not used"); it says why there is no fix when an
    /// answer could have offered one (past 3 Remove fixes, or a text over 64 KiB).
    pub message: String,
    /// UTF-16 offset of the declaration's `$name`.
    pub offset: u32,
    /// Its UTF-16 length.
    pub length: u32,
    /// Its checked Remove fix (removing the declaration and the unused ones that depend on
    /// it), or none.
    pub fixes: Vec<DslFix>,
}
impl TryFrom<&workout::DslFix> for DslFix {
    type Error = ApiError;
    fn try_from(f: &workout::DslFix) -> Result<Self, ApiError> {
        Ok(Self {
            label: f.label.clone(),
            edits: f
                .edits
                .iter()
                .map(|e| {
                    Ok(DslEdit {
                        offset: utf16_u32(e.offset)?,
                        length: utf16_u32(e.length)?,
                        insert: e.insert.clone(),
                    })
                })
                .collect::<Result<_, ApiError>>()?,
            result: FixedText {
                text: f.result.text.clone(),
                nodes: f.result.nodes.clone(),
                vars: f.result.vars.clone(),
                spans: NodeSpan::all(&f.result.spans)?,
                hints: DslHint::all(&f.result.hints)?,
            },
        })
    }
}
impl DslHint {
    /// The boundary's hints of `hints`, in their order.
    ///
    /// # Errors
    /// `Internal` if a span exceeds `u32`.
    pub fn all(hints: &[workout::DslHint]) -> Result<Vec<Self>, ApiError> {
        hints
            .iter()
            .map(|h| {
                Ok(Self {
                    kind: match h.kind {
                        workout::DslHintKind::UnusedVariable => DslHintKind::UnusedVariable,
                    },
                    message: h.message.clone(),
                    offset: utf16_u32(h.offset)?,
                    length: utf16_u32(h.length)?,
                    fixes: h
                        .fixes
                        .iter()
                        .map(DslFix::try_from)
                        .collect::<Result<_, _>>()?,
                })
            })
            .collect()
    }
}

/// The UTF-16 span of a node's head in its text (ADR-0011 §2.3): a step from its end token to
/// its last attribute, its label excluded; a repeat its count and options, not its body. The
/// boundary owns this type: `crank-domain`'s `NodeSpan` holds `usize`, which TypeScript cannot
/// carry without precision loss, so it is converted with a checked cast, as `DslProblem`'s span.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct NodeSpan {
    /// UTF-16 offset of the head in the text, as in JavaScript strings.
    pub offset: u32,
    /// Its UTF-16 length.
    pub length: u32,
}
impl TryFrom<&workout::NodeSpan> for NodeSpan {
    type Error = ApiError;
    fn try_from(s: &workout::NodeSpan) -> Result<Self, ApiError> {
        Ok(Self {
            offset: utf16_u32(s.offset)?,
            length: utf16_u32(s.length)?,
        })
    }
}
impl NodeSpan {
    /// The boundary's spans of `spans`, in their order.
    ///
    /// # Errors
    /// `Internal` if a span exceeds `u32`.
    pub fn all(spans: &[workout::NodeSpan]) -> Result<Vec<Self>, ApiError> {
        spans.iter().map(Self::try_from).collect()
    }
}
/// A UTF-16 offset or length of a DSL text as the boundary carries it.
fn utf16_u32(n: usize) -> Result<u32, ApiError> {
    u32::try_from(n).map_err(|_| ApiError::new(ErrorCode::Internal, "DSL span exceeds u32"))
}

/// Answer of `parse_dsl`. A text that does not parse is an answer, not a failed command:
/// the editor keeps the draft and shows the problem (DESIGN §5.7, #111).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum DslParse {
    /// The text parses; every node has a fresh id.
    Parsed {
        /// The workout tree.
        nodes: Vec<WorkoutNode>,
        /// The text's variable declarations, in order (ADR-0008 §2.6); empty for a text
        /// without variables.
        #[serde(default)]
        #[specta(optional)]
        vars: Vec<VarDecl>,
        /// The head span of each node, in pre-order of `nodes` (ADR-0011 §2.3).
        spans: Vec<NodeSpan>,
        /// One unused-variable hint per unused declaration, in order (ADR-0011 §2.8).
        hints: Vec<DslHint>,
    },
    /// The text does not parse.
    Invalid {
        /// The first problem in the text.
        problem: DslProblem,
    },
}

/// One declaration as the editor shows it (ADR-0008 §2.12): "$rest = $on / 2 · 2:00".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct VarView {
    /// The variable's name, without the `$`.
    pub name: String,
    /// Its type.
    pub unit: Unit,
    /// Its value to three decimals, in its unit (seconds for a duration); `None` for a value no
    /// literal can write, which an unused declaration may hold (ADR-0008 §2.8 "Checks").
    pub value: Option<f64>,
    /// Its expression as the canonical text prints it (`$on / 2`, `95%`).
    pub expr: String,
}

/// A workout tree with its declarations: the answer of `inline_var` (ADR-0008 §2.12).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DslTree {
    /// The declarations, in order.
    pub vars: Vec<VarDecl>,
    /// The workout tree.
    pub nodes: Vec<WorkoutNode>,
}

/// The workout a loaded ride runs, as the core took it at `ride_load` (#110): the ride screen
/// draws it (profile, blocks, targets, name), so editing or deleting the library workout after
/// the load never changes what the ride shows. Read with `ride_plan` by the frame's ride id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RidePlan {
    /// The ride it belongs to (`RideView.id`).
    pub ride_id: String,
    /// The workout as loaded; the free ride's has no steps.
    pub workout: Workout,
    /// Its compiled timeline, the blocks the engine runs, at the snapshot's FTP (`ftp_w`).
    pub compiled: CompiledView,
    /// The athlete model frozen at the load (ADR-0009 §2.1.4): the ride's FTP, CP, W′ and HR
    /// references. The ride reads its zones from it, never from Settings, so the live label
    /// and the stored ride (`ride.athlete_json`) agree; the HR zone uses only its measured
    /// (non-prior) LTHR, else HR max (`AthleteSnapshot::hr_refs`).
    pub athlete: AthleteSnapshotView,
    /// The rider tuning frozen at the load (ADR-0001 §7.2): the defaults, then the stored
    /// setting `"tuning"`, the values the ride's engine runs with. The ride screen names its
    /// ERG re-engage cadence from it, never from the defaults (#611).
    pub tuning: Tuning,
}

/// A row id of the athlete model as it crosses: `athlete_estimate.id` and
/// `athlete_proposal.id` are `i64` rowids, which TypeScript cannot carry without precision
/// loss, so they are converted with a checked cast.
fn row_id(id: i64) -> Result<u32, ApiError> {
    u32::try_from(id)
        .map_err(|_| ApiError::new(ErrorCode::Internal, format!("row id {id} exceeds u32")))
}

/// A resolved parameter value ([`Resolved`]) as it crosses the boundary.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedView {
    /// The value, in the parameter's unit.
    pub value: f64,
    /// Its standard deviation.
    pub sd: f64,
    /// Where it came from.
    pub source: Source,
    /// The estimate row it was read from; `null` for a prior no row holds.
    pub estimate_id: Option<u32>,
}
impl TryFrom<Resolved> for ResolvedView {
    type Error = ApiError;
    fn try_from(r: Resolved) -> Result<Self, ApiError> {
        Ok(Self {
            value: r.value,
            sd: r.sd,
            source: r.source,
            estimate_id: r.estimate_id.map(row_id).transpose()?,
        })
    }
}

/// The athlete model frozen at `ride_load` ([`AthleteSnapshot`], ADR-0009 §2.1.4): each
/// parameter resolved, or `null` when unset (never 0).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AthleteSnapshotView {
    /// Functional threshold power, W.
    pub ftp: Option<ResolvedView>,
    /// Critical power, W.
    pub cp: Option<ResolvedView>,
    /// W′, J.
    pub w_prime: Option<ResolvedView>,
    /// Peak one-second power, W.
    pub pmax: Option<ResolvedView>,
    /// Maximum heart rate, bpm.
    pub hr_max: Option<ResolvedView>,
    /// Lactate-threshold heart rate, bpm.
    pub lthr: Option<ResolvedView>,
    /// Resting heart rate, bpm.
    pub hr_rest: Option<ResolvedView>,
    /// Body weight, kg.
    pub weight: Option<ResolvedView>,
}
impl TryFrom<&AthleteSnapshot> for AthleteSnapshotView {
    type Error = ApiError;
    fn try_from(s: &AthleteSnapshot) -> Result<Self, ApiError> {
        let v = |r: Option<Resolved>| r.map(ResolvedView::try_from).transpose();
        Ok(Self {
            ftp: v(s.ftp)?,
            cp: v(s.cp)?,
            w_prime: v(s.w_prime)?,
            pmax: v(s.pmax)?,
            hr_max: v(s.hr_max)?,
            lthr: v(s.lthr)?,
            hr_rest: v(s.hr_rest)?,
            weight: v(s.weight)?,
        })
    }
}

/// A value row of a parameter's history ([`Estimate`], ADR-0009 §2.1.1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct EstimateView {
    /// The row: `athlete_revert` takes it.
    pub id: u32,
    /// The parameter.
    pub param: AthleteParam,
    /// The value, in the parameter's unit.
    pub value: f64,
    /// Its standard deviation, same unit.
    pub sd: f64,
    /// Where it came from.
    pub source: Source,
    /// How it was derived: `prior_v1`, `manual`, `ramp_v1_0.75`, ….
    pub method: String,
    /// The ride the value came from, if any.
    pub ride_id: Option<String>,
    /// The accepted proposal that wrote it, if any.
    pub proposal_id: Option<u32>,
    /// Number of efforts or rides behind it.
    pub n: u32,
    /// When the row was written, UTC Unix seconds.
    pub updated_at: f64,
}
impl TryFrom<&Estimate> for EstimateView {
    type Error = ApiError;
    fn try_from(e: &Estimate) -> Result<Self, ApiError> {
        Ok(Self {
            id: row_id(e.id)?,
            param: e.param,
            value: e.value,
            sd: e.sd,
            source: e.source,
            method: e.method.clone(),
            ride_id: e.ride_id.clone(),
            proposal_id: e.proposal_id.map(row_id).transpose()?,
            n: e.n,
            updated_at: unix_secs(e.updated_at),
        })
    }
}

/// One row of a parameter's history (`athlete_history`): a value, or a Clear of a parameter
/// with no prior (ADR-0009 §2.1.3), which "Use this value" (`athlete_revert`) refuses.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HistoryEntry {
    /// A value of the parameter.
    Estimate(EstimateView),
    /// The parameter was cleared and has no prior: unset from then on.
    Cleared {
        /// The row.
        id: u32,
        /// When the row was written, UTC Unix seconds.
        #[serde(rename = "updatedAt")]
        updated_at: f64,
    },
}
impl TryFrom<&Entry> for HistoryEntry {
    type Error = ApiError;
    fn try_from(e: &Entry) -> Result<Self, ApiError> {
        Ok(match e {
            Entry::Estimate(e) => Self::Estimate(EstimateView::try_from(e)?),
            Entry::Cleared(c) => Self::Cleared {
                id: row_id(c.id)?,
                updated_at: unix_secs(c.updated_at),
            },
        })
    }
}

/// One parameter of the athlete model (`athlete_model`, ADR-0009 §2.1.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AthleteParamState {
    /// The parameter.
    pub param: AthleteParam,
    /// What the model resolves it to: its newest row, else its prior, else `null` (unset,
    /// shown as "Not set").
    pub resolved: Option<ResolvedView>,
    /// The row `resolved` was read from (its source, method, ride and date); `null` for a prior
    /// no row holds and for an unset parameter.
    pub estimate: Option<EstimateView>,
}

/// One value of a proposal.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ProposedValueView {
    /// The parameter.
    pub param: AthleteParam,
    /// The proposed value, in the parameter's unit.
    pub value: f64,
    /// Its sd.
    pub sd: f64,
}

/// An open proposal (ADR-0009 §2.2.4): a value the analysis derived, waiting for the rider.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AthleteProposalView {
    /// The proposal (`athlete_proposal_accept` and `athlete_proposal_dismiss` take it, #720).
    pub id: u32,
    /// The ride that raised it.
    pub ride_id: String,
    /// The rule's method (`peak_hr_v1`, `cp_ols_v1`, …).
    pub method: String,
    /// One value, or two (CP and W′).
    pub values: Vec<ProposedValueView>,
    /// When it was raised, UTC Unix seconds.
    pub created_at: f64,
}
impl TryFrom<&Proposal> for AthleteProposalView {
    type Error = ApiError;
    fn try_from(p: &Proposal) -> Result<Self, ApiError> {
        Ok(Self {
            id: row_id(p.id)?,
            ride_id: p.ride_id.clone(),
            method: p.method.clone(),
            values: p
                .values
                .iter()
                .map(|v| ProposedValueView {
                    param: v.param,
                    value: v.value,
                    sd: v.sd,
                })
                .collect(),
            created_at: unix_secs(p.created_at),
        })
    }
}

/// The athlete model as Settings → Athlete model shows it (`athlete_model`, ADR-0009 §2.1.3):
/// the current value per parameter, the prior for an unset one, and the open proposals.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AthleteModel {
    /// Every parameter, in ADR-0009 §2.1.1's order.
    pub params: Vec<AthleteParamState>,
    /// The open proposals, oldest first.
    pub proposals: Vec<AthleteProposalView>,
}

#[expect(clippy::cast_precision_loss, reason = "UTC seconds are far below 2^53")]
fn unix_secs(unix: i64) -> f64 {
    unix as f64
}

/// Answer of `ride_load`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RideLoaded {
    /// Id the ride record will have once started.
    pub ride_id: String,
    /// Workout, `null` for a free ride.
    pub workout_id: Option<String>,
    /// A strap is connected; without one the ride runs without heart rate.
    pub hr_linked: bool,
}

/// Answer of `ride_end`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RideEnded {
    /// The ride's id; `null` for a ride that never started and was only unloaded.
    pub ride_id: Option<String>,
    /// The engine could not end the ride (stuck or gone) and the core ended it by force: the
    /// ride is recorded as aborted, without a summary, and its data may be incomplete.
    pub forced: bool,
}

/// The ride's state (`ride_status`): the engine's status, and the load in flight, if any.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RideStatusView {
    /// `ride_load` is under way (devices connecting, the ride being built), with each
    /// device's phase; `null` otherwise. The other commands answer as before.
    pub load: Option<LoadProgress>,
    /// The loaded ride's status, the last finished ride's, or idle.
    pub status: StreamStatus,
}

/// How a stored ride ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum RideOutcome {
    /// Still recording.
    Open,
    /// Ended by the rider or the workout.
    Finished,
    /// Closed by crash recovery.
    Aborted,
}

/// Planned vs actual for one block.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct BlockSummary {
    /// Index into the compiled blocks.
    pub index: u32,
    /// Planned duration, s.
    pub planned_s: f64,
    /// Planned mean power, W.
    pub planned_w: f64,
    /// Seconds actually ridden in the block.
    pub actual_s: f64,
    /// Mean power ridden in it, `null` if none was recorded.
    pub actual_w: Option<f64>,
}

/// The minimal summary written when a ride finishes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RideSummary {
    /// Recorded session seconds.
    pub duration_s: f64,
    /// Mean power, W.
    pub avg_power_w: Option<f64>,
    /// Normalized power, W.
    pub np_w: Option<f64>,
    /// Mean heart rate, bpm.
    pub avg_hr_bpm: Option<f64>,
    /// Work done, kJ.
    pub kj: f64,
    /// Planned vs actual per block.
    pub blocks: Vec<BlockSummary>,
    /// Why average power is missing, in words ("power for 0:27 of 0:27"): a metric below its
    /// coverage is shown as missing with the reason (ADR-0009 decision 19, §2.3.1.1). `null` when
    /// it has a value, and in a version-1 summary.
    #[serde(default)]
    pub avg_power_why: Option<String>,
    /// Why normalized power is missing; as for average power.
    #[serde(default)]
    pub np_why: Option<String>,
    /// Why average heart rate is missing; as for average power.
    #[serde(default)]
    pub avg_hr_why: Option<String>,
}

/// A stored ride (`rides_list`, `ride_summary`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RideRecord {
    /// Ride id.
    pub id: String,
    /// UTC Unix seconds at start.
    pub started_at: f64,
    /// UTC Unix seconds at end.
    pub ended_at: Option<f64>,
    /// How it ended.
    pub outcome: RideOutcome,
    /// Ridden workout's id, `null` for a free ride.
    pub workout_id: Option<String>,
    /// Ridden workout's name.
    pub workout_name: String,
    /// The summary; `null` while open or aborted.
    pub summary: Option<RideSummary>,
}

/// Where a ride's analysis stands (`ride_analysis`, ADR-0009 §2.2.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisStatus {
    /// Queued or being analysed, or not analysed by this build yet.
    Pending,
    /// Analysed.
    Ok,
    /// The record could not be read, or the analysis failed (§2.2.7).
    Failed,
}

/// A ride's stored analysis (`ride_analysis`, ADR-0009 §2.2.6).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RideAnalysisView {
    /// Ride id.
    pub ride_id: String,
    /// Where it stands.
    pub status: AnalysisStatus,
    /// The analysis version of the stored row, if any.
    pub version: Option<u32>,
    /// UTC Unix seconds the stored row was computed at, if any.
    pub computed_at: Option<f64>,
    /// Why it failed, for `failed`.
    pub error: Option<String>,
    /// The stored analysis of this build's version, also while a rerun is pending.
    pub analysis: Option<crank_domain::analysis::RideAnalysis>,
}
impl RideAnalysisView {
    /// The view of `stored`, `pending` while `queued`.
    pub(crate) fn of(
        ride_id: String,
        queued: bool,
        stored: Option<crank_store::StoredAnalysis>,
    ) -> Self {
        use crank_store::StoredOutcome;
        let mut view = Self {
            ride_id,
            status: AnalysisStatus::Pending,
            version: None,
            computed_at: None,
            error: None,
            analysis: None,
        };
        let Some(stored) = stored else {
            return view;
        };
        view.version = Some(stored.version);
        #[expect(clippy::cast_precision_loss, reason = "UTC seconds are far below 2^53")]
        {
            view.computed_at = Some(stored.computed_at as f64);
        }
        view.status = match stored.outcome {
            StoredOutcome::Ok(Some(a)) => {
                view.analysis = Some(*a);
                AnalysisStatus::Ok
            }
            // Another version's: an older one is owed a re-analysis by this build.
            StoredOutcome::Ok(None)
                if stored.version < crank_domain::analysis::ANALYSIS_VERSION =>
            {
                AnalysisStatus::Pending
            }
            StoredOutcome::Ok(None) => AnalysisStatus::Ok,
            StoredOutcome::Failed(e) => {
                view.error = Some(e);
                AnalysisStatus::Failed
            }
        };
        if queued {
            view.status = AnalysisStatus::Pending;
        }
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crank_domain::workout::Phase;

    #[test]
    fn block_indices_are_checked_not_truncated() {
        let mut b = FlatBlock {
            path: vec![1, 2],
            iteration: vec![0],
            node_id: "n".into(),
            start_s: 0.0,
            dur_s: 1.0,
            power_from: 100.0,
            power_to: 100.0,
            phase: Phase::Work,
            dur_range_s: None,
            pinned_from: false,
            pinned_to: false,
            ranged: None,
        };
        assert_eq!(WorkoutBlock::try_from(&b).unwrap().path, [1, 2]);
        if let Ok(big) = usize::try_from(u64::from(u32::MAX) + 1) {
            b.path = vec![big];
            assert_eq!(
                WorkoutBlock::try_from(&b).unwrap_err().code,
                ErrorCode::Internal
            );
            b.path = vec![1];
            b.iteration = vec![big];
            assert_eq!(
                WorkoutBlock::try_from(&b).unwrap_err().code,
                ErrorCode::Internal
            );
        }
    }
}
