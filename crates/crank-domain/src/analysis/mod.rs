//! Post-ride analysis of one ride (ADR-0009 §2.2.1, §2.3): every metric of §2.3.1.2 with the
//! gap rules of §2.3.1.1, the intervals, the self-paced rule of §2.3.2 and [`ANALYSIS_VERSION`].
//! Pure: [`analyse`] is a function of its [`RideInput`] alone.
//!
//! A metric that cannot be computed is [`Metric::Invalid`] on its own, with the reason; every
//! other metric is still computed (ADR-0009 decision 19, §2.2.7). Rolling windows never span a
//! gap or a pause. Evidence and convention per metric are on each field of [`RideAnalysis`].
//!
//! Readings of the ADR this module fixes (each documented where it applies):
//! - The steady part of EF, decoupling and cadence drift is the ride's riding seconds after the
//!   first 10 min; its halves split it by riding seconds.
//! - Durability's "fresh MMP" is the ride's own self-paced best over the whole ride (owner
//!   ruling, #718 round 2); a point after a checkpoint uses self-paced windows only.
//! - A ride in which no power zone holds 25 % of the (work-phase) seconds has no category,
//!   with the reason (owner ruling, #718 round 2).
//! - Work is valid with any power (its row of §2.3.1.2); MMP points and histograms carry their
//!   own rule; every other power metric needs the coverage minimum of §2.3.1.1.
//! - Histograms bin at their fixed widths directly, not through `histogram_from`, which widens
//!   a bin past 400 bins: `ride_hist` sums across rides only with fixed bins (§2.2.3).
//! - The ride's start time is not an input: no per-ride metric reads it (CTL/ATL are set level,
//!   [`load_trend`]).
//!
//! Not here yet: HR recoveries (§2.3.1.2), which need #719's usual-τ baseline and the recovery
//! steps' targets (#768).
mod baseline;
mod fit;
mod gaps;

pub use baseline::{
    BASELINE_WINDOW_S, HR_AT_POWER_BAND_W, HrAtPowerBand, STEADY_BLOCK_SKIP_S, USUAL_TAU_FITS,
    UsualTau, hr_at_power, steady_erg_seconds, usual_tau,
};
pub use fit::{
    ATL_DAYS, CP_SPAN_LONG_S, CP_SPAN_SHORT_S, CTL_DAYS, CpFit, CpFitError, CpPoint, LoadDay,
    cp_fit, load_trend,
};
pub use gaps::run_wise_np;

use crate::athlete::AthleteSnapshot;
use crate::hr_zone::{HrZoneLabel, HrZoneModel};
use crate::record::{BlockEnd, IntervalStats, RecordSecond, interval_stats};
use crate::workout::{FlatBlock, Phase, power_zone};
use gaps::{Windows, clock};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The version of [`analyse`]'s whole output (ADR-0009 §2.2.2). Bump it with any change of an
/// output (a formula, a validity rule, a bin width) and regenerate the golden fixture
/// (`just analysis-fixture`); the `analysis_golden` test fails otherwise.
///
/// 2 (#769 review): a value that is not finite is invalid, never `Ok`; a version-2 second
/// without its control metrics is not self-paced.
pub const ANALYSIS_VERSION: u32 = 2;

/// The MMP durations, s (ADR-0009 §2.3.1.2): 1–30 s, then 1–240 min.
pub const MMP_DURATIONS_S: [u32; 29] = [
    1, 2, 3, 5, 10, 15, 20, 30, 60, 120, 180, 240, 300, 360, 480, 600, 720, 900, 1200, 1800, 2400,
    3000, 3600, 4500, 5400, 7200, 9000, 10800, 14400,
];

/// What kind of ride this was (ADR-0009 §2.4.3; the store's `ride.kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum RideKind {
    /// A structured workout.
    Workout,
    /// A free ride.
    Free,
    /// An assessment (ADR-0004).
    Assessment,
    /// A route ride (ADR-0005).
    Route,
}

/// Everything one ride's analysis reads (ADR-0009 §2.2.1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RideInput {
    /// The decoded record, one row per session second, paused seconds included.
    pub seconds: Vec<RecordSecond>,
    /// The ride's `record_version` (ADR-0009 §2.3.2).
    pub record_version: u32,
    /// The compiled blocks the record's `block` indexes.
    pub blocks: Vec<FlatBlock>,
    /// The athlete snapshot frozen at load; `None` for a ride from before it (§2.1.4).
    pub athlete: Option<AthleteSnapshot>,
    /// The FTP inside the ride's `workout_json`: IF and TSS fall back to it without a snapshot.
    pub workout_ftp_w: Option<f64>,
    /// The ride's kind.
    pub kind: RideKind,
}

/// A metric's value, or why it has none (ADR-0009 §2.2.7): never 0 or a guess.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Metric<T> {
    /// Computed.
    Ok {
        /// The value.
        value: T,
        /// The share, 0–1, of the riding seconds with valid data of the metric's channel.
        coverage: f64,
    },
    /// Not valid for this ride.
    Invalid {
        /// Why, in words ("power for 0:41 of 1:00:00").
        reason: String,
    },
}

impl<T> Metric<T> {
    /// The value when valid.
    #[must_use]
    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Ok { value, .. } => Some(value),
            Self::Invalid { .. } => None,
        }
    }
    /// Why it has no value, `None` when it has one.
    #[must_use]
    pub fn reason(&self) -> Option<String> {
        match self {
            Self::Ok { .. } => None,
            Self::Invalid { reason } => Some(reason.clone()),
        }
    }
    /// The one constructor of a metric: a value or coverage that is not finite (a 0 / 0 on an
    /// all-zero ride) is invalid, never `Ok`, so a stored analysis always decodes (JSON has no
    /// NaN; ADR-0009 §2.2.7).
    fn of(coverage: f64, r: Result<T, String>) -> Self
    where
        T: Finite,
    {
        match r {
            Ok(value) if value.finite() && coverage.is_finite() => Self::Ok { value, coverage },
            Ok(_) => Self::Invalid {
                reason: "not a finite value".into(),
            },
            Err(reason) => Self::Invalid { reason },
        }
    }
    fn then<U: Finite>(&self, f: impl FnOnce(&T, f64) -> Result<U, String>) -> Metric<U> {
        match self {
            Self::Ok { value, coverage } => Metric::of(*coverage, f(value, *coverage)),
            Self::Invalid { reason } => Metric::Invalid {
                reason: reason.clone(),
            },
        }
    }
}

/// A value every number of which is finite: what [`Metric::of`] admits as `Ok`.
trait Finite {
    fn finite(&self) -> bool;
}
impl Finite for f64 {
    fn finite(&self) -> bool {
        self.is_finite()
    }
}
impl Finite for [u32; 7] {
    fn finite(&self) -> bool {
        true
    }
}
impl Finite for RideCategory {
    fn finite(&self) -> bool {
        true
    }
}
impl Finite for HrZoneTime {
    fn finite(&self) -> bool {
        true
    }
}
impl Finite for Distance {
    fn finite(&self) -> bool {
        self.metres.is_finite()
    }
}
impl Finite for WbalMin {
    fn finite(&self) -> bool {
        self.min_j.is_finite()
    }
}
impl Finite for Vec<Bin> {
    fn finite(&self) -> bool {
        self.iter().all(|b| b.lo.is_finite())
    }
}
/// Each point is a [`Metric`] of its own, checked when built.
impl Finite for Vec<DurabilityPoint> {
    fn finite(&self) -> bool {
        true
    }
}

/// One point of the MMP curve.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct MmpPoint {
    /// Duration, s.
    pub duration_s: u32,
    /// Best gap-free mean power, W.
    pub watts: f64,
    /// Session second the window starts at (the earliest of equal ones).
    pub start_s: u32,
    /// Every second of the window is self-paced (§2.3.2); only such a point feeds a fit.
    pub self_paced: bool,
}

/// W′ balance over the ride.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct WbalMin {
    /// Lowest balance, J.
    pub min_j: f64,
    /// The session second it was reached at.
    pub at_s: u32,
    /// Power gaps before it, through which the balance was held unchanged.
    pub gaps_spanned: u32,
}

/// Distance from the speed channel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct Distance {
    /// Σ finite speed × 1 s, m.
    pub metres: f64,
    /// Riding seconds without speed it excludes (never interpolated).
    pub excluded_s: u32,
}

/// A fixed-width histogram bin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct Bin {
    /// Inclusive lower edge, in the metric's unit.
    pub lo: f64,
    /// Riding seconds in it.
    pub seconds: u32,
}

/// Fixed-bin histograms (ADR-0009 §2.2.3 `ride_hist`): power 10 W, HR 5 bpm, cadence 5 rpm.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct Histograms {
    /// Power, 10 W bins.
    pub power: Metric<Vec<Bin>>,
    /// Heart rate, 5 bpm bins.
    pub hr: Metric<Vec<Bin>>,
    /// Cadence, 5 rpm bins.
    pub cadence: Metric<Vec<Bin>>,
}

/// Seconds in one HR zone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct ZoneSeconds {
    /// The zone.
    pub label: HrZoneLabel,
    /// Riding seconds in it.
    pub seconds: u32,
}

/// HR time in zone under the ride's references.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct HrZoneTime {
    /// Friel 7 (% LTHR) or five zones (% HR max).
    pub model: HrZoneModel,
    /// Seconds per zone, zones with seconds only, in table order.
    pub zones: Vec<ZoneSeconds>,
}

/// The ride's category (ADR-0009 §2.3.1.2, decision 14).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum RideCategory {
    /// Highest zone over the share: Z1.
    Recovery,
    /// Z2.
    Endurance,
    /// Z3.
    Tempo,
    /// Z4.
    Threshold,
    /// Z5.
    Vo2,
    /// Z6–Z7.
    Anaerobic,
    /// An assessment ride.
    Test,
}

/// One durability point: an MMP after a work checkpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct DurabilityPoint {
    /// The checkpoint, kJ/kg.
    pub kj_per_kg: u32,
    /// The MMP duration, s.
    pub duration_s: u32,
    /// The best self-paced mean after the checkpoint as % of the ride's own self-paced best.
    pub pct: Metric<f64>,
}

/// The statistics of one compiled block (ADR-0009 §2.3.2 "per-interval stats").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct Interval {
    /// Index into the compiled blocks.
    pub block: u32,
    /// Source step identity.
    pub node_id: String,
    /// Child indices from the root to the step (`u32`: TypeScript cannot carry `usize`, #271;
    /// the same reading as the engine's `LapBlock`).
    pub path: Vec<u32>,
    /// Enclosing repeat iterations.
    pub iteration: Vec<u32>,
    /// The block's phase.
    pub phase: Phase,
    /// Planned duration, s.
    pub planned_s: f64,
    /// Planned mean power, W.
    pub planned_w: f64,
    /// Session second of its first second; `None` when never ridden (skipped through).
    pub start_s: Option<u32>,
    /// Its riding seconds.
    pub riding_s: u32,
    /// Its statistics ([`interval_stats`], the engine's live lap statistics).
    pub stats: IntervalStats,
    /// Share of counted seconds within ±5 % of the target.
    pub on_target: Metric<f64>,
    /// How it ended; `None` without a recorded end.
    pub end: Option<BlockEnd>,
}

/// One ride's analysis (ADR-0009 §2.2.1), stored whole as `ride_analysis.metrics_json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct RideAnalysis {
    /// [`ANALYSIS_VERSION`] when computed.
    pub version: u32,
    /// The record version read.
    pub record_version: u32,
    /// All recorded seconds, paused included (definition).
    pub duration_s: u32,
    /// Seconds with a riding tick.
    pub riding_s: u32,
    /// Riding seconds with power > 0 or cadence > 0.
    pub moving_s: u32,
    /// Self-paced riding seconds (§2.3.2).
    pub self_paced_s: u32,
    /// Work Σ P · 1 s, kJ (definition); valid with any power.
    pub work_kj: Metric<f64>,
    /// Work per snapshot weight, kJ/kg (definition; the durability axis, 01).
    pub kj_per_kg: Metric<f64>,
    /// Mean power over valid power seconds, W.
    pub avg_power_w: Metric<f64>,
    /// Normalized power, run by run, W (convention, Allen & Coggan \[AC\]).
    pub np_w: Metric<f64>,
    /// NP / FTP (convention \[AC\]; FTP ≠ threshold, 03).
    pub intensity_factor: Metric<f64>,
    /// s × NP × IF / (FTP × 3600) × 100, s = valid power seconds (convention \[AC\]; \[vanerp2019\]).
    pub tss: Metric<f64>,
    /// NP / avg power (convention \[AC\]).
    pub variability_index: Metric<f64>,
    /// Distance from speed, gaps excluded.
    pub distance: Metric<Distance>,
    /// Best gap-free mean per duration over all riding seconds, each point flagged by §2.3.2's
    /// rule (definition); what Review draws.
    pub mmp: Vec<MmpPoint>,
    /// Best gap-free mean per duration over self-paced seconds only (§2.3.2): the curve the
    /// CP fit and durability read, so an ERG window that beats a self-paced effort does not
    /// hide it (decision 10; for CP/W′, evidence \[L22\]). Every point is `self_paced`.
    pub mmp_self_paced: Vec<MmpPoint>,
    /// W′ balance minimum, Skiba (evidence B, \[skiba2012\]); held through gaps (convention).
    pub wbal: Metric<WbalMin>,
    /// Σ max(0, P − CP), kJ (01).
    pub kj_above_cp: Metric<f64>,
    /// Seconds in Coggan's 7 power zones at the ride's FTP (convention \[AC\]).
    pub power_zones_s: Metric<[u32; 7]>,
    /// Mean heart rate, bpm (definition).
    pub hr_avg_bpm: Metric<f64>,
    /// Highest gap-free 5 s mean heart rate, bpm (definition).
    pub hr_peak_bpm: Metric<f64>,
    /// HR time in zone (convention, DESIGN §18.3 sources).
    pub hr_zones: Metric<HrZoneTime>,
    /// Histograms (definition).
    pub histograms: Histograms,
    /// NP / avg HR over the steady part (convention \[Fr\]; a trend at matched workouts only).
    pub efficiency_factor: Metric<f64>,
    /// (EF₁ − EF₂) / EF₁ × 100 over the steady part's halves, % (evidence B/C, 09); no verdict.
    pub decoupling_pct: Metric<f64>,
    /// Mean cadence over pedalling seconds, rpm.
    pub cadence_avg_rpm: Metric<f64>,
    /// Mean pedalling cadence of the steady part's 2nd half − its 1st, rpm (evidence C, 08).
    pub cadence_drift_rpm: Metric<f64>,
    /// Share of counted ERG seconds within ±5 % of the target (ADR-0002 §7.8).
    pub on_target: Metric<f64>,
    /// MMP 1, 5, 20 min after 10/20/30 kJ/kg (evidence B, \[mateomarch2025reliability\]).
    pub durability: Metric<Vec<DurabilityPoint>>,
    /// The ride's category (convention, this ADR).
    pub category: Metric<RideCategory>,
    /// Per compiled block, in block order.
    pub intervals: Vec<Interval>,
}

/// Coverage minimum of a power metric: share of riding seconds (convention, §2.3.1.1).
pub const POWER_COVERAGE: f64 = 0.5;
/// Coverage minimum of a power metric: valid seconds.
pub const POWER_MIN_S: u32 = 60;
/// Coverage minimum of an HR metric.
pub const HR_COVERAGE: f64 = 0.6;
/// Coverage minimum of a cadence metric.
pub const CADENCE_COVERAGE: f64 = 0.5;
/// The steady part starts after this many riding seconds (§2.3.1.2, EF and decoupling).
pub const STEADY_SKIP_S: u32 = 600;
/// The steady part must last this many riding seconds.
pub const STEADY_MIN_S: u32 = 1200;
/// The steady part's highest VI.
pub const STEADY_MAX_VI: f64 = 1.05;
/// The steady part's HR coverage minimum (decoupling's own, higher minimum).
pub const STEADY_HR_COVERAGE: f64 = 0.9;
/// The category's share of the work-phase seconds a zone must hold.
pub const CATEGORY_SHARE: f64 = 0.25;
/// Durability checkpoints, kJ/kg (01).
pub const DURABILITY_KJ_PER_KG: [u32; 3] = [10, 20, 30];
/// Durability MMP durations, s.
pub const DURABILITY_DURATIONS_S: [u32; 3] = [60, 300, 1200];

/// A second count as `u32`; a ride never has 2^32 seconds.
fn n32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// One channel's values over the session seconds: NaN where the second is paused or has no
/// finite value (§2.3.1.1 "per-metric valid seconds").
struct Channel {
    name: &'static str,
    v: Vec<f64>,
    valid: u32,
}

impl Channel {
    fn new(
        name: &'static str,
        s: &[RecordSecond],
        f: impl Fn(&RecordSecond) -> Option<f64>,
    ) -> Self {
        let v: Vec<f64> = s
            .iter()
            .map(|x| {
                f(x).filter(|v| v.is_finite() && x.riding())
                    .unwrap_or(f64::NAN)
            })
            .collect();
        let valid = n32(v.iter().filter(|v| v.is_finite()).count());
        Self { name, v, valid }
    }
    fn coverage(&self, riding: u32) -> f64 {
        if riding == 0 {
            0.
        } else {
            f64::from(self.valid) / f64::from(riding)
        }
    }
    /// The coverage gate: the coverage, or the reason it is below `share` (and `min_s`).
    fn gate(&self, riding: u32, share: f64, min_s: u32) -> Result<f64, String> {
        let cov = self.coverage(riding);
        if riding > 0 && cov >= share && self.valid >= min_s {
            Ok(cov)
        } else {
            Err(format!(
                "{} for {} of {}",
                self.name,
                clock(self.valid),
                clock(riding)
            ))
        }
    }
    fn values(&self) -> impl Iterator<Item = f64> + '_ {
        self.v.iter().copied().filter(|v| v.is_finite())
    }
    fn mean(&self) -> Result<f64, String> {
        mean(self.values()).ok_or_else(|| format!("no {}", self.name))
    }
    fn options(&self, range: std::ops::Range<usize>) -> Vec<Option<f64>> {
        self.v[range]
            .iter()
            .map(|v| v.is_finite().then_some(*v))
            .collect()
    }
}

fn mean(values: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, n) = values.fold((0., 0_u32), |(s, n), v| (s + v, n + 1));
    (n > 0).then(|| sum / f64::from(n))
}

fn np(power: &[Option<f64>]) -> Result<f64, String> {
    match run_wise_np(power) {
        Ok(Some(np)) => Ok(np),
        Ok(None) => Err("no 30 s of power without a gap".into()),
        Err(e) => Err(format!("normalized power: {e}")),
    }
}

fn snapshot_value(
    input: &RideInput,
    get: impl Fn(&AthleteSnapshot) -> Option<crate::athlete::Resolved>,
    name: &str,
) -> Result<f64, String> {
    let a = input
        .athlete
        .as_ref()
        .ok_or("no athlete snapshot (ridden before the athlete model)")?;
    get(a).map(|r| r.value).ok_or_else(|| format!("no {name}"))
}

/// The ride's FTP: the snapshot's, else the one its workout was compiled with (§2.1.4).
fn ride_ftp(input: &RideInput) -> Result<f64, String> {
    input
        .athlete
        .as_ref()
        .and_then(|a| a.ftp)
        .map(|r| r.value)
        .or(input.workout_ftp_w)
        .filter(|f| f.is_finite() && *f > 0.)
        .ok_or_else(|| "no FTP".into())
}

/// The self-paced seconds of a ride (ADR-0009 §2.3.2): in a version ≥ 2 record, a riding second
/// whose recorded target is NaN (no ERG target); a version ≥ 2 second without its control
/// metrics recorded is not self-paced, since nothing says it had no target. In a version-1
/// record, every riding second of a free or route ride and none of any other ride.
#[must_use]
pub fn self_paced(input: &RideInput) -> Vec<bool> {
    let whole = matches!(input.kind, RideKind::Free | RideKind::Route);
    input
        .seconds
        .iter()
        .map(|s| {
            s.riding()
                && if input.record_version >= 2 {
                    s.control
                        .is_some_and(|c| c.target_w.is_none_or(|t| !t.is_finite()))
                } else {
                    whole
                }
        })
        .collect()
}

fn histogram(ch: &Channel, width: f64, riding: u32) -> Metric<Vec<Bin>> {
    let mut bins: BTreeMap<i64, u32> = BTreeMap::new();
    for v in ch.values() {
        // Record values are means of device fields (u16 W, u8 bpm/rpm): well inside i64.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a floored record value, far inside i64"
        )]
        let k = (v / width).floor() as i64;
        *bins.entry(k).or_default() += 1;
    }
    let r = if bins.is_empty() {
        Err(format!("no {}", ch.name))
    } else {
        #[expect(clippy::cast_precision_loss, reason = "bin indices are small")]
        Ok(bins
            .into_iter()
            .map(|(k, seconds)| Bin {
                lo: k as f64 * width,
                seconds,
            })
            .collect())
    };
    Metric::of(ch.coverage(riding), r)
}

/// Analyse one ride (ADR-0009 §2.2.1): a pure function of `input`.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "one straight list of the §2.3.1.2 metrics, each a few lines"
)]
pub fn analyse(input: &RideInput) -> RideAnalysis {
    let s = &input.seconds;
    let len = s.len();
    let riding_mask: Vec<bool> = s.iter().map(RecordSecond::riding).collect();
    let riding = n32(riding_mask.iter().filter(|r| **r).count());
    let power = Channel::new("power", s, |x| x.power);
    let hr = Channel::new("HR", s, |x| x.hr);
    let cadence = Channel::new("cadence", s, |x| x.cadence);
    let speed = Channel::new("speed", s, |x| x.speed);
    let pace = self_paced(input);
    let ftp = ride_ftp(input);
    let all_power = power.options(0..len);

    let p_gate = power.gate(riding, POWER_COVERAGE, POWER_MIN_S);
    let p_cov = power.coverage(riding);
    let work_kj = Metric::of(
        p_cov,
        if power.valid == 0 {
            Err("no power".into())
        } else {
            Ok(power.values().sum::<f64>() / 1000.)
        },
    );
    let gated = |f: &dyn Fn() -> Result<f64, String>| -> Metric<f64> {
        match &p_gate {
            Ok(cov) => Metric::of(*cov, f()),
            Err(r) => Metric::Invalid { reason: r.clone() },
        }
    };
    let avg_power_w = gated(&|| power.mean());
    let np_w = gated(&|| np(&all_power));
    let intensity_factor = np_w.then(|np, _| ftp.clone().map(|f| np / f));
    let tss = intensity_factor.then(|i, _| {
        let (np, f) = (np_w.value().copied().unwrap_or(0.), ftp.clone()?);
        Ok(f64::from(power.valid) * np * i / (f * 3600.) * 100.)
    });
    let variability_index = np_w.then(|np, _| match avg_power_w.value() {
        Some(a) if *a > 0. => Ok(np / a),
        Some(_) => Err("average power is 0 W".into()),
        None => Err("no power".into()),
    });
    let kj_per_kg =
        work_kj.then(|w, _| snapshot_value(input, |a| a.weight, "weight").map(|kg| w / kg));

    let windows = Windows::new(&power.v, |_| true);
    let paced = Windows::new(&power.v, |i| pace[i]);
    let curve = |w: &Windows| -> Vec<MmpPoint> {
        MMP_DURATIONS_S
            .iter()
            .filter_map(|&d| {
                let du = usize::try_from(d).ok()?;
                w.best(du, 0).map(|(start, watts)| MmpPoint {
                    duration_s: d,
                    watts,
                    start_s: n32(start),
                    self_paced: paced.clean(start, du),
                })
            })
            .collect()
    };
    let mmp = curve(&windows);
    let mmp_self_paced = curve(&paced);

    let cp = snapshot_value(input, |a| a.cp, "CP");
    let w_prime = snapshot_value(input, |a| a.w_prime, "W′");
    let weight = snapshot_value(input, |a| a.weight, "weight");
    let wbal = match (&p_gate, &cp, &w_prime) {
        (Err(r), ..) | (_, Err(r), _) | (_, _, Err(r)) => Metric::Invalid { reason: r.clone() },
        (Ok(cov), Ok(cp), Ok(w0)) => Metric::of(*cov, wbal_min(&power.v, &riding_mask, *cp, *w0)),
    };
    let kj_above_cp = gated(&|| {
        let cp = cp.clone()?;
        Ok(power.values().map(|p| (p - cp).max(0.)).sum::<f64>() / 1000.)
    });
    let power_zones_s = match (&p_gate, &ftp) {
        (Err(r), _) | (_, Err(r)) => Metric::Invalid { reason: r.clone() },
        (Ok(cov), Ok(f)) => {
            let mut z = [0_u32; 7];
            for p in power.values() {
                z[power_zone(p, *f)] += 1;
            }
            Metric::of(*cov, Ok(z))
        }
    };

    let h_gate = hr.gate(riding, HR_COVERAGE, 0);
    let hr_metric = |f: &dyn Fn(f64) -> Result<f64, String>| -> Metric<f64> {
        match &h_gate {
            Ok(cov) => Metric::of(*cov, f(*cov)),
            Err(r) => Metric::Invalid { reason: r.clone() },
        }
    };
    let hr_avg_bpm = hr_metric(&|_| hr.mean());
    let hr_peak_bpm = hr_metric(&|_| {
        Windows::new(&hr.v, |_| true)
            .best(5, 0)
            .map(|(_, m)| m)
            .ok_or_else(|| "no 5 s of HR without a gap".into())
    });
    let hr_zones = match &h_gate {
        Err(r) => Metric::Invalid { reason: r.clone() },
        Ok(cov) => Metric::of(*cov, hr_zone_time(input, &hr)),
    };

    let histograms = Histograms {
        power: histogram(&power, 10., riding),
        hr: histogram(&hr, 5., riding),
        cadence: histogram(&cadence, 5., riding),
    };

    let steady = steady_part(&riding_mask);
    let (efficiency_factor, decoupling_pct) = ef_decoupling(&steady, &riding_mask, &power, &hr);
    let c_gate = cadence.gate(riding, CADENCE_COVERAGE, 0);
    let pedalling =
        |r: std::ops::Range<usize>| mean(cadence.v[r].iter().copied().filter(|c| *c > 0.));
    let cadence_avg_rpm = match &c_gate {
        Err(r) => Metric::Invalid { reason: r.clone() },
        Ok(cov) => Metric::of(*cov, pedalling(0..len).ok_or_else(|| "no pedalling".into())),
    };
    let cadence_drift_rpm = match (&c_gate, &steady) {
        (Err(r), _) | (_, Err(r)) => Metric::Invalid { reason: r.clone() },
        (Ok(cov), Ok((a, mid, b))) => {
            let half = |r: std::ops::Range<usize>| {
                let rid = n32(riding_mask[r.clone()].iter().filter(|x| **x).count());
                let with = n32(cadence.v[r.clone()]
                    .iter()
                    .filter(|v| v.is_finite())
                    .count());
                (f64::from(with) >= CADENCE_COVERAGE * f64::from(rid))
                    .then(|| pedalling(r))
                    .flatten()
                    .ok_or_else(|| "cadence below 50 % in a half of the steady part".to_owned())
            };
            Metric::of(
                *cov,
                half(*a..*mid).and_then(|c1| half(*mid..*b).map(|c2| c2 - c1)),
            )
        }
    };

    let on_target = on_target_of(
        input.record_version,
        s.iter().filter_map(|x| x.control).map(|c| c.compliance),
    );
    let distance = Metric::of(
        speed.coverage(riding),
        if speed.valid == 0 {
            Err("no speed".into())
        } else {
            Ok(Distance {
                metres: speed.values().sum(),
                excluded_s: riding - speed.valid,
            })
        },
    );
    let durability = match (&p_gate, &weight) {
        (Err(r), _) | (_, Err(r)) => Metric::Invalid { reason: r.clone() },
        (Ok(cov), Ok(kg)) => Metric::of(*cov, Ok(durability(&power, &paced, *kg, *cov))),
    };
    let category = match (&p_gate, input.kind) {
        (Err(r), _) => Metric::Invalid { reason: r.clone() },
        (Ok(cov), RideKind::Assessment) => Metric::of(*cov, Ok(RideCategory::Test)),
        (Ok(cov), _) => Metric::of(*cov, ftp.clone().and_then(|f| category(input, &power, f))),
    };

    RideAnalysis {
        version: ANALYSIS_VERSION,
        record_version: input.record_version,
        duration_s: n32(len),
        riding_s: riding,
        moving_s: n32((0..len)
            .filter(|&i| riding_mask[i] && (power.v[i] > 0. || cadence.v[i] > 0.))
            .count()),
        self_paced_s: n32(pace.iter().filter(|p| **p).count()),
        work_kj,
        kj_per_kg,
        avg_power_w,
        np_w,
        intensity_factor,
        tss,
        variability_index,
        distance,
        mmp,
        mmp_self_paced,
        wbal,
        kj_above_cp,
        power_zones_s,
        hr_avg_bpm,
        hr_peak_bpm,
        hr_zones,
        histograms,
        efficiency_factor,
        decoupling_pct,
        cadence_avg_rpm,
        cadence_drift_rpm,
        on_target,
        durability,
        category,
        intervals: intervals(input),
    }
}

/// Within ÷ counted over `classes` (ADR-0002 §7.8); coverage is counted ÷ (counted + excluded).
fn on_target_of(
    record_version: u32,
    classes: impl Iterator<Item = crate::record::ComplianceClass>,
) -> Metric<f64> {
    if record_version < 2 {
        return Metric::Invalid {
            reason: "not recorded".into(),
        };
    }
    let (mut within, mut counted, mut excluded) = (0_u32, 0_u32, 0_u32);
    for c in classes {
        within += u32::from(c == crate::record::ComplianceClass::Within);
        counted += u32::from(c.counted());
        excluded += u32::from(c.excluded());
    }
    if counted == 0 {
        return Metric::Invalid {
            reason: "no counted ERG seconds".into(),
        };
    }
    Metric::of(
        f64::from(counted) / f64::from(counted + excluded),
        Ok(f64::from(within) / f64::from(counted)),
    )
}

/// Skiba's balance over the riding seconds with power; held unchanged through gap and paused
/// seconds (§2.3.1.1, convention).
fn wbal_min(power: &[f64], riding: &[bool], cp: f64, w0: f64) -> Result<WbalMin, String> {
    let mut w = w0;
    let mut min = WbalMin {
        min_j: w0,
        at_s: 0,
        gaps_spanned: 0,
    };
    let (mut gaps, mut in_gap) = (0_u32, false);
    for (i, &p) in power.iter().enumerate() {
        if p.is_finite() {
            in_gap = false;
            w = crate::wbal::wbal_step(w, p, 1., cp, w0).map_err(|e| format!("W′bal: {e}"))?;
            if w < min.min_j {
                min = WbalMin {
                    min_j: w,
                    at_s: n32(i),
                    gaps_spanned: gaps,
                };
            }
        } else if riding[i] && !in_gap {
            in_gap = true;
            gaps += 1;
        }
    }
    if min.min_j.is_finite() {
        Ok(min)
    } else {
        Err("W′bal is not finite".into())
    }
}

fn hr_zone_time(input: &RideInput, hr: &Channel) -> Result<HrZoneTime, String> {
    let a = input
        .athlete
        .as_ref()
        .ok_or("no athlete snapshot (ridden before the athlete model)")?;
    let mut model = None;
    let mut zones: Vec<ZoneSeconds> = Vec::new();
    for v in hr.values() {
        let z = a.hr_zone(Some(v)).ok_or("no measured LTHR or HR max")?;
        model = Some(z.model);
        match zones.iter_mut().find(|e| e.label == z.label) {
            Some(e) => e.seconds += 1,
            None => zones.push(ZoneSeconds {
                label: z.label,
                seconds: 1,
            }),
        }
    }
    zones.sort_by_key(|z| z.label as u8);
    Ok(HrZoneTime {
        model: model.ok_or("no HR")?,
        zones,
    })
}

type Steady = Result<(usize, usize, usize), String>;

/// The steady part (§2.3.1.2): the session seconds from the 601st riding second to the end, as
/// (start, the start of its second half by riding seconds, end); it needs ≥ 20 min of riding.
fn steady_part(riding: &[bool]) -> Steady {
    let mut count = 0_u32;
    let mut start = None;
    for (i, r) in riding.iter().enumerate() {
        if *r {
            if count == STEADY_SKIP_S {
                start = Some(i);
            }
            count += 1;
        }
    }
    let total = count.saturating_sub(STEADY_SKIP_S);
    let short = || {
        format!(
            "steady part {} of the {} it needs after the first {}",
            clock(total),
            clock(STEADY_MIN_S),
            clock(STEADY_SKIP_S)
        )
    };
    let start = start.filter(|_| total >= STEADY_MIN_S).ok_or_else(short)?;
    let mut seen = 0;
    let mid = (start..riding.len())
        .find(|&i| {
            seen += u32::from(riding[i]);
            seen > total / 2
        })
        .unwrap_or(start);
    Ok((start, mid, riding.len()))
}

/// EF and decoupling over the steady part (§2.3.1.2): valid when it has ≥ 20 min of riding
/// after the first 10 min, power by the power coverage minimum, HR on ≥ 90 % of its riding
/// seconds and VI ≤ 1.05 on it. EF = NP / avg HR; decoupling = (EF₁ − EF₂) / EF₁ × 100 over its
/// halves (by riding seconds), each NP run by run.
fn ef_decoupling(
    steady: &Steady,
    riding: &[bool],
    power: &Channel,
    hr: &Channel,
) -> (Metric<f64>, Metric<f64>) {
    let ef = |r: std::ops::Range<usize>| -> Result<f64, String> {
        let np = np(&power.options(r.clone()))?;
        let h = mean(hr.v[r].iter().copied().filter(|v| v.is_finite())).ok_or("no HR")?;
        Ok(np / h)
    };
    let whole = steady.clone().and_then(|(a, mid, b)| {
        let rid = n32(riding[a..b].iter().filter(|r| **r).count());
        let with = |ch: &Channel| n32(ch.v[a..b].iter().filter(|v| v.is_finite()).count());
        let p = Channel {
            name: "power",
            v: power.v[a..b].to_vec(),
            valid: with(power),
        };
        let cov = p.gate(rid, POWER_COVERAGE, POWER_MIN_S)?;
        let h_cov = f64::from(with(hr)) / f64::from(rid);
        if h_cov < STEADY_HR_COVERAGE {
            return Err(format!(
                "HR for {} of the steady part's {}",
                clock(with(hr)),
                clock(rid)
            ));
        }
        let np = np(&power.options(a..b))?;
        let avg = p.mean()?;
        if avg <= 0. {
            return Err("average power over the steady part is 0 W".into());
        }
        let vi = np / avg;
        if !vi.is_finite() || vi > STEADY_MAX_VI {
            return Err(format!("not steady: VI {vi:.2} above 1.05"));
        }
        Ok((a, mid, b, cov.min(h_cov)))
    });
    match whole {
        Err(reason) => (
            Metric::Invalid {
                reason: reason.clone(),
            },
            Metric::Invalid { reason },
        ),
        Ok((a, mid, b, cov)) => (
            Metric::of(cov, ef(a..b)),
            Metric::of(
                cov,
                ef(a..mid).and_then(|e1| {
                    if e1 > 0. {
                        ef(mid..b).map(|e2| (e1 - e2) / e1 * 100.)
                    } else {
                        Err("EF of the first half is 0".into())
                    }
                }),
            ),
        ),
    }
}

fn durability(power: &Channel, paced: &Windows, kg: f64, cov: f64) -> Vec<DurabilityPoint> {
    let mut cum = 0.;
    let mut checkpoints = DURABILITY_KJ_PER_KG.map(|_| None::<usize>);
    for (i, p) in power.v.iter().enumerate() {
        if p.is_finite() {
            cum += p / 1000.;
            for (k, cp) in DURABILITY_KJ_PER_KG.iter().zip(checkpoints.iter_mut()) {
                if cp.is_none() && cum >= f64::from(*k) * kg {
                    *cp = Some(i + 1);
                }
            }
        }
    }
    let mut out = Vec::new();
    for (k, cp) in DURABILITY_KJ_PER_KG.iter().zip(checkpoints) {
        for d in DURABILITY_DURATIONS_S {
            let du = usize::try_from(d).unwrap_or(usize::MAX);
            let pct = match cp {
                None => Err(format!("the ride does not reach {k} kJ/kg")),
                Some(from) => paced
                    .best(du, 0)
                    .ok_or_else(|| format!("no self-paced {}", clock(d)))
                    .and_then(|(_, fresh)| {
                        if fresh > 0. {
                            Ok(fresh)
                        } else {
                            Err(format!("the ride's self-paced best {} is 0 W", clock(d)))
                        }
                    })
                    .and_then(|fresh| {
                        paced
                            .best(du, from)
                            .map(|(_, after)| after / fresh * 100.)
                            .ok_or_else(|| format!("no self-paced {} after {k} kJ/kg", clock(d)))
                    }),
            };
            out.push(DurabilityPoint {
                kj_per_kg: *k,
                duration_s: d,
                pct: Metric::of(cov, pct),
            });
        }
    }
    out
}

fn category(input: &RideInput, power: &Channel, ftp: f64) -> Result<RideCategory, String> {
    let work = |i: usize| {
        input.seconds[i]
            .block
            .and_then(|b| input.blocks.get(usize::try_from(b).ok()?))
            .is_some_and(|b| b.phase == Phase::Work)
    };
    let valid: Vec<usize> = (0..power.v.len())
        .filter(|&i| power.v[i].is_finite())
        .collect();
    let in_work: Vec<usize> = valid.iter().copied().filter(|&i| work(i)).collect();
    let seconds = if in_work.is_empty() { valid } else { in_work };
    let mut z = [0_u32; 7];
    for &i in &seconds {
        z[power_zone(power.v[i], ftp)] += 1;
    }
    let total = f64::from(n32(seconds.len()));
    let top = (0..7)
        .rev()
        .find(|&k| total > 0. && f64::from(z[k]) >= CATEGORY_SHARE * total)
        .ok_or("no power zone holds 25 % of the seconds")?;
    Ok(match top {
        0 => RideCategory::Recovery,
        1 => RideCategory::Endurance,
        2 => RideCategory::Tempo,
        3 => RideCategory::Threshold,
        4 => RideCategory::Vo2,
        _ => RideCategory::Anaerobic,
    })
}

/// Per-block statistics (§2.3.2). A second belongs to its recorded `block`; a paused second to
/// the block of the riding second before it, as the engine's open lap holds it (`lap.rs`).
fn intervals(input: &RideInput) -> Vec<Interval> {
    let mut owned: Vec<Vec<usize>> = vec![Vec::new(); input.blocks.len()];
    let mut current: Option<usize> = None;
    for (i, s) in input.seconds.iter().enumerate() {
        if s.riding() {
            current = s.block.and_then(|b| usize::try_from(b).ok());
        }
        if let Some(list) = current.and_then(|b| owned.get_mut(b)) {
            list.push(i);
        }
    }
    input
        .blocks
        .iter()
        .zip(owned)
        .enumerate()
        .map(|(b, (block, idx))| {
            let secs: Vec<_> = idx.iter().map(|&i| input.seconds[i].interval()).collect();
            let stats = interval_stats(&secs);
            Interval {
                block: n32(b),
                node_id: block.node_id.clone(),
                // A compiled workout is bounded far below u32 (its `MAX_SECONDS` of blocks), so
                // `n32`'s saturation never applies.
                path: block.path.iter().copied().map(n32).collect(),
                iteration: block.iteration.iter().copied().map(n32).collect(),
                phase: block.phase,
                planned_s: block.dur_s,
                planned_w: f64::midpoint(block.power_from, block.power_to),
                start_s: idx.first().map(|&i| n32(i)),
                riding_s: n32(secs.len()) - stats.paused_s,
                on_target: on_target_of(
                    input.record_version,
                    secs.iter().filter_map(|s| s.compliance),
                ),
                end: idx
                    .iter()
                    .find_map(|&i| input.seconds[i].control.and_then(|c| c.block_end)),
                stats,
            }
        })
        .collect()
}
