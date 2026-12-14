//! Derived baselines (ADR-0009 §2.2.5): values that describe the rider's recent rides, set no
//! prescription and are never written to the athlete model. Pure; the core feeds them from the
//! stored rides and stores them in `athlete_baseline`.
//!
//! Readings of §2.2.5 fixed here:
//! - A **steady ERG second** is a riding second of a version-2 record with a finite recorded target
//!   whose compliance class is counted (1–3: settling, releases, pauses, trainer verdicts and
//!   seconds without 3 s power are not steady), inside a block whose planned target is constant
//!   (not a ramp), from its 601st riding second on (HR on-kinetics, 09), with finite power and HR.
//!   A version-1 record cannot tell ERG seconds apart (§2.3.2) and adds none.
//! - Its band is its measured power, floored to 10 W ("HR at power").
//! - The spread of the usual τ is its interquartile range (quartiles by linear interpolation
//!   between order statistics, R's type 7).
//!
//! Library search (owner rule, 2026-11-14): `statrs` (MIT) has mean, variance and quantiles but
//! pulls `nalgebra` and `rand` for three formulas; `average` (MIT/Apache) has Welford's mean and
//! variance but no quantiles. Both rejected for size: Welford's update and a type-7 quantile are
//! a few lines each, checked by property tests against two-pass and sort references.
use super::RideInput;
use serde::{Deserialize, Serialize};

/// The width of an HR-at-power band, W.
pub const HR_AT_POWER_BAND_W: f64 = 10.;
/// A block's first riding seconds that are never steady (the first 10 min, HR on-kinetics).
pub const STEADY_BLOCK_SKIP_S: u32 = 600;
/// The window of HR at power and the typical distributions, s (90 days).
pub const BASELINE_WINDOW_S: i64 = 90 * 86_400;
/// How many of the latest recovery fits the usual τ reads.
pub const USUAL_TAU_FITS: usize = 20;

/// HR over one power band (`athlete_baseline` kind `hr_at_power`, ONBOARDING `hrAtPower`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct HrAtPowerBand {
    /// The band's lower edge, W (inclusive; the band is 10 W wide).
    pub band_lo_w: f64,
    /// Mean HR, bpm.
    pub mean_bpm: f64,
    /// Sample standard deviation, bpm; `None` from a single second.
    pub sd_bpm: Option<f64>,
    /// Steady ERG seconds in the band.
    pub n: u32,
    /// Rides they come from.
    pub rides: u32,
}

/// The usual HR-recovery τ (`athlete_baseline` kind `usual_tau`, #247).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct UsualTau {
    /// Median τ, s.
    pub median_s: f64,
    /// First quartile, s.
    pub q1_s: f64,
    /// Third quartile, s.
    pub q3_s: f64,
    /// Fits read.
    pub n: u32,
}

/// The steady ERG seconds of one ride as `(power W, HR bpm)` (module docs).
#[must_use]
pub fn steady_erg_seconds(input: &RideInput) -> Vec<(f64, f64)> {
    if input.record_version < 2 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let (mut block, mut into) = (None, 0_u32);
    for s in &input.seconds {
        if !s.riding() {
            continue;
        }
        if s.block != block {
            (block, into) = (s.block, 0);
        }
        into += 1;
        #[expect(
            clippy::float_cmp,
            reason = "a constant block has its two ends equal, both rounded to tenths at compile"
        )]
        let steady_block = s
            .block
            .and_then(|b| input.blocks.get(usize::try_from(b).ok()?))
            .is_some_and(|b| b.power_from == b.power_to);
        let erg = s
            .control
            .is_some_and(|c| c.target_w.is_some_and(f64::is_finite) && c.compliance.counted());
        if let (true, true, true, Some(p), Some(hr)) = (
            steady_block,
            erg,
            into > STEADY_BLOCK_SKIP_S,
            s.power.filter(|p| p.is_finite()),
            s.hr.filter(|h| h.is_finite()),
        ) {
            out.push((p, hr));
        }
    }
    out
}

/// Welford's running mean and variance.
#[derive(Clone, Copy, Default)]
struct Running {
    n: u32,
    mean: f64,
    m2: f64,
}
impl Running {
    fn push(&mut self, x: f64) {
        self.n += 1;
        let d = x - self.mean;
        self.mean += d / f64::from(self.n);
        self.m2 += d * (x - self.mean);
    }
    fn sd(&self) -> Option<f64> {
        (self.n > 1).then(|| (self.m2 / f64::from(self.n - 1)).sqrt())
    }
}

/// HR at power over the steady ERG seconds of each ride (§2.2.5), one band per 10 W with any
/// seconds, lowest first.
#[must_use]
pub fn hr_at_power(rides: &[Vec<(f64, f64)>]) -> Vec<HrAtPowerBand> {
    let mut bands: std::collections::BTreeMap<i64, (Running, u32)> =
        std::collections::BTreeMap::new();
    for ride in rides {
        let mut seen = std::collections::BTreeSet::new();
        for &(p, hr) in ride {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "a floored power, far inside i64"
            )]
            let k = (p / HR_AT_POWER_BAND_W).floor() as i64;
            let band = bands.entry(k).or_default();
            band.0.push(hr);
            if seen.insert(k) {
                band.1 += 1;
            }
        }
    }
    #[expect(clippy::cast_precision_loss, reason = "band indices are small")]
    bands
        .into_iter()
        .map(|(k, (r, rides))| HrAtPowerBand {
            band_lo_w: k as f64 * HR_AT_POWER_BAND_W,
            mean_bpm: r.mean,
            sd_bpm: r.sd(),
            n: r.n,
            rides,
        })
        .collect()
}

/// The type-7 quantile `q` (0–1) of sorted, finite `v`.
fn quantile(v: &[f64], q: f64) -> f64 {
    #[expect(clippy::cast_precision_loss, reason = "at most 20 values")]
    let h = (v.len() - 1) as f64 * q;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "0 ≤ h ≤ len − 1"
    )]
    let lo = h.floor() as usize;
    let hi = (lo + 1).min(v.len() - 1);
    #[expect(clippy::cast_precision_loss, reason = "at most 20 values")]
    let frac = h - lo as f64;
    v[lo] + (v[hi] - v[lo]) * frac
}

/// The usual τ of the latest fits, newest first: the first [`USUAL_TAU_FITS`] finite, positive
/// ones; `None` without one.
#[must_use]
pub fn usual_tau(newest_first: &[f64]) -> Option<UsualTau> {
    let mut v: Vec<f64> = newest_first
        .iter()
        .copied()
        .filter(|t| t.is_finite() && *t > 0.)
        .take(USUAL_TAU_FITS)
        .collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    Some(UsualTau {
        median_s: quantile(&v, 0.5),
        q1_s: quantile(&v, 0.25),
        q3_s: quantile(&v, 0.75),
        n: u32::try_from(v.len()).unwrap_or(u32::MAX),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::RideKind;
    use crate::record::{ComplianceClass, RecordControl, RecordSecond};
    use crate::workout::{FlatBlock, Phase};
    use proptest::prelude::*;

    fn block(from: f64, to: f64) -> FlatBlock {
        FlatBlock {
            path: vec![],
            iteration: vec![],
            node_id: String::new(),
            start_s: 0.,
            dur_s: 1800.,
            power_from: from,
            power_to: to,
            phase: Phase::Work,
            dur_range_s: None,
            pinned_from: false,
            pinned_to: false,
            ranged: None,
        }
    }
    fn erg(p: f64, hr: f64, block: u32, class: ComplianceClass) -> RecordSecond {
        RecordSecond {
            power: Some(p),
            hr: Some(hr),
            workout_s: Some(1.),
            block: Some(block),
            control: Some(RecordControl {
                target_w: Some(p),
                compliance: class,
                adj_rider_pct: 0.,
                adj_coach_pct: 0.,
                block_end: None,
            }),
            ..RecordSecond::default()
        }
    }
    fn ride(seconds: Vec<RecordSecond>, version: u32, blocks: Vec<FlatBlock>) -> RideInput {
        RideInput {
            seconds,
            record_version: version,
            blocks,
            athlete: None,
            workout_ftp_w: Some(250.),
            kind: RideKind::Workout,
        }
    }

    #[test]
    fn steady_seconds_start_after_ten_minutes_of_a_constant_counted_erg_block() {
        let mut s: Vec<_> = (0..700)
            .map(|_| erg(200., 140., 0, ComplianceClass::Within))
            .collect();
        // A pause inside the block does not count toward its 10 min.
        s.insert(
            100,
            RecordSecond {
                block: None,
                ..RecordSecond::default()
            },
        );
        s[650].control.as_mut().unwrap().compliance = ComplianceClass::Settling;
        s[651].hr = None;
        let steady = steady_erg_seconds(&ride(s.clone(), 2, vec![block(200., 200.)]));
        assert_eq!(
            steady.len(),
            100 - 2,
            "seconds 601..=700 of the block, less two"
        );
        assert!(steady_erg_seconds(&ride(s.clone(), 1, vec![block(200., 200.)])).is_empty());
        assert!(
            steady_erg_seconds(&ride(s, 2, vec![block(150., 250.)])).is_empty(),
            "a ramp is not steady"
        );
    }

    #[test]
    fn bands_floor_power_and_count_rides_once() {
        let bands = hr_at_power(&[
            vec![(199.9, 140.), (200., 150.), (209.9, 154.)],
            vec![(205., 152.)],
        ]);
        assert_eq!(bands.len(), 2);
        assert_eq!(
            (
                bands[0].band_lo_w,
                bands[0].n,
                bands[0].rides,
                bands[0].sd_bpm
            ),
            (190., 1, 1, None)
        );
        let b = &bands[1];
        assert_eq!((b.band_lo_w, b.n, b.rides), (200., 3, 2));
        assert!((b.mean_bpm - 152.).abs() < 1e-12);
        assert!((b.sd_bpm.unwrap() - 2.).abs() < 1e-12);
    }

    #[test]
    fn usual_tau_reads_the_latest_twenty_valid_fits() {
        assert_eq!(usual_tau(&[]), None);
        assert_eq!(usual_tau(&[f64::NAN, -1.]), None);
        let mut fits = vec![10., 20., 30., 40.];
        fits.extend(std::iter::repeat_n(1000., 30));
        let t = usual_tau(&fits).unwrap();
        assert_eq!(t.n, 20);
        assert_eq!((t.q1_s, t.median_s, t.q3_s), (1000., 1000., 1000.));
        let t = usual_tau(&[40., 10., 30., 20.]).unwrap();
        assert_eq!((t.q1_s, t.median_s, t.q3_s, t.n), (17.5, 25., 32.5, 4));
    }

    proptest! {
        #[test]
        fn welford_equals_the_two_pass_reference(xs in prop::collection::vec(40.0..220.0_f64, 1..200)) {
            let bands = hr_at_power(&[xs.iter().map(|hr| (200., *hr)).collect()]);
            #[expect(clippy::cast_precision_loss, reason = "test sizes")]
            let n = xs.len() as f64;
            let mean = xs.iter().sum::<f64>() / n;
            prop_assert!((bands[0].mean_bpm - mean).abs() < 1e-9);
            if xs.len() > 1 {
                let var = xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1.);
                prop_assert!((bands[0].sd_bpm.unwrap() - var.sqrt()).abs() < 1e-9);
            }
        }

        #[test]
        fn the_median_has_as_many_values_on_each_side(xs in prop::collection::vec(1.0..500.0_f64, 1..20)) {
            let t = usual_tau(&xs).unwrap();
            let below = xs.iter().filter(|x| **x < t.median_s).count();
            let above = xs.iter().filter(|x| **x > t.median_s).count();
            prop_assert!(below <= xs.len() / 2 && above <= xs.len() / 2);
            prop_assert!(t.q1_s <= t.median_s && t.median_s <= t.q3_s);
            let mut sorted = xs.clone();
            sorted.sort_by(f64::total_cmp);
            prop_assert!(sorted[0] <= t.q1_s && t.q3_s <= sorted[sorted.len() - 1]);
        }
    }
}
