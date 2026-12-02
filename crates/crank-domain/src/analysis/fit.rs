//! Set-level models over per-ride results: the CP fit (ADR-0009 §2.2.4) and the load trend
//! (§2.3.1.2 "Trends"). Pure; the core feeds them from the stored per-ride rows.
use serde::{Deserialize, Serialize};
use std::fmt;

/// One mean-maximal power point for the CP fit.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpPoint {
    /// Duration, s.
    pub duration_s: f64,
    /// Mean power over it, W.
    pub watts: f64,
}

/// A critical-power fit `P = CP + W′ · (1/t)` with standard errors from the residual variance.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpFit {
    /// Critical power, W.
    pub cp_w: f64,
    /// Its standard error, W.
    pub cp_se_w: f64,
    /// W′, J.
    pub w_prime_j: f64,
    /// Its standard error, J.
    pub w_prime_se_j: f64,
    /// Points fitted.
    pub n: u32,
}

/// Why a CP fit was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpFitError {
    /// Fewer than 3 points: two always fit exactly and give no error (\[leo2021\]).
    TooFewPoints,
    /// The points do not span 2 to 10 min (\[L22\]).
    ShortSpan,
    /// A point is not finite and positive, or the system is singular.
    Invalid,
}

impl fmt::Display for CpFitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooFewPoints => "a CP fit needs at least 3 points",
            Self::ShortSpan => "the points do not span 2 to 10 min",
            Self::Invalid => "a point is not finite and positive, or the fit is singular",
        })
    }
}
impl std::error::Error for CpFitError {}

/// The shortest duration the fit's points must reach down to, s (ADR-0009 §2.2.4, \[L22\]).
pub const CP_SPAN_SHORT_S: f64 = 120.;
/// The longest duration the fit's points must reach up to, s.
pub const CP_SPAN_LONG_S: f64 = 600.;

/// Ordinary least squares of power on `1/t` (ADR-0009 §2.2.4; evidence for the model and the
/// effort range, Leo et al. 2022, \[L22\]; closed form, linear in CP and W′, so no optimiser).
/// Standard errors: `s² = SSE / (n − 2)`, `se(W′) = √(s² / Sxx)`, `se(CP) = √(s² (1/n + x̄²/Sxx))`.
///
/// # Errors
/// Fewer than 3 points, points not reaching from ≤ 2 min to ≥ 10 min, or an invalid point or
/// singular system.
pub fn cp_fit(points: &[CpPoint]) -> Result<CpFit, CpFitError> {
    if points.iter().any(|p| {
        !(p.duration_s.is_finite() && p.duration_s > 0. && p.watts.is_finite() && p.watts > 0.)
    }) {
        return Err(CpFitError::Invalid);
    }
    let n = u32::try_from(points.len()).map_err(|_| CpFitError::Invalid)?;
    if n < 3 {
        return Err(CpFitError::TooFewPoints);
    }
    let shortest = points
        .iter()
        .map(|p| p.duration_s)
        .fold(f64::INFINITY, f64::min);
    let longest = points.iter().map(|p| p.duration_s).fold(0., f64::max);
    if shortest > CP_SPAN_SHORT_S || longest < CP_SPAN_LONG_S {
        return Err(CpFitError::ShortSpan);
    }
    let nf = f64::from(n);
    let x_mean = points.iter().map(|p| 1. / p.duration_s).sum::<f64>() / nf;
    let y_mean = points.iter().map(|p| p.watts).sum::<f64>() / nf;
    let (mut sxx, mut sxy) = (0., 0.);
    for p in points {
        let dx = 1. / p.duration_s - x_mean;
        sxx += dx * dx;
        sxy += dx * (p.watts - y_mean);
    }
    if sxx <= 0. {
        return Err(CpFitError::Invalid);
    }
    let w_prime = sxy / sxx;
    let cp = y_mean - w_prime * x_mean;
    let sse: f64 = points
        .iter()
        .map(|p| (p.watts - cp - w_prime / p.duration_s).powi(2))
        .sum();
    let s2 = sse / (nf - 2.);
    let fit = CpFit {
        cp_w: cp,
        cp_se_w: (s2 * (1. / nf + x_mean * x_mean / sxx)).sqrt(),
        w_prime_j: w_prime,
        w_prime_se_j: (s2 / sxx).sqrt(),
        n,
    };
    let all = [fit.cp_w, fit.cp_se_w, fit.w_prime_j, fit.w_prime_se_j];
    if all.iter().all(|v| v.is_finite()) {
        Ok(fit)
    } else {
        Err(CpFitError::Invalid)
    }
}

/// One day of the load trend.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadDay {
    /// Chronic training load (42-day constant).
    pub ctl: f64,
    /// Acute training load (7-day constant).
    pub atl: f64,
    /// Training stress balance: yesterday's CTL − ATL.
    pub tsb: f64,
}

/// The CTL time constant, days (generic convention, ADR-0009 §2.3.1.2 "Trends").
pub const CTL_DAYS: f64 = 42.;
/// The ATL time constant, days.
pub const ATL_DAYS: f64 = 7.;

/// CTL, ATL and TSB per day from each day's summed TSS, the first day being the day of the
/// first ride: `CTL_d = CTL_{d−1} + (TSS_d − CTL_{d−1})·(1 − e^(−1/42))` (ATL with 7), both 0
/// before the first day, `TSB_d = CTL_{d−1} − ATL_{d−1}`; the exact decay, not `1/τ`. A
/// descriptive trend with generic constants, never a prediction (13; \[busso2023\],
/// \[vermeire2022\]). A day without rides is 0, and so is a TSS that is not finite: a ride
/// without TSS "adds 0" (ADR-0009 §2.3.1.2 "Trends"; the caller counts such rides for the chart's
/// "n rides without TSS"), so one bad value can never spread through every later day.
#[must_use]
pub fn load_trend(daily_tss: &[f64]) -> Vec<LoadDay> {
    let ctl_gain = 1. - libm::exp(-1. / CTL_DAYS);
    let atl_gain = 1. - libm::exp(-1. / ATL_DAYS);
    let (mut ctl, mut atl) = (0., 0.);
    daily_tss
        .iter()
        .map(|&tss| {
            let tss = if tss.is_finite() { tss } else { 0. };
            let tsb = ctl - atl;
            ctl += (tss - ctl) * ctl_gain;
            atl += (tss - atl) * atl_gain;
            LoadDay { ctl, atl, tsb }
        })
        .collect()
}
