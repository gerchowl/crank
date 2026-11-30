//! Seconds, pauses and gaps (ADR-0009 §2.3.1.1): run-wise NP and gap-free rolling windows.
use crate::workout::{CompileError, normalized_power};

/// Normalized power over a 1 Hz trace with gaps, run by run (ADR-0009 §2.3.1.1).
///
/// `None` (or a non-finite value) is a gap or a paused second and ends a run. Each run of
/// at least 30 s is passed to [`normalized_power`] and contributes its 30 s windows to one
/// common fourth-power mean, `NP = (Σ_runs Σ_windows mean⁴ / total windows)^¼`, so no window
/// spans a gap; shorter runs add nothing to NP. `Ok(None)` when no run is 30 s long.
///
/// # Errors
/// [`normalized_power`]'s errors on a run, or a non-finite combination.
pub fn run_wise_np(power: &[Option<f64>]) -> Result<Option<f64>, CompileError> {
    let mut sum4 = 0.;
    let mut windows = 0_u32;
    let mut run = Vec::new();
    for v in power.iter().chain(std::iter::once(&None)) {
        if let Some(p) = v.filter(|p| p.is_finite()) {
            run.push(p);
            continue;
        }
        if run.len() >= 30 {
            let w = u32::try_from(run.len() - 29).map_err(|_| CompileError::TraceLimit)?;
            sum4 += normalized_power(&run)?.powi(4) * f64::from(w);
            windows = windows.checked_add(w).ok_or(CompileError::TraceLimit)?;
            if !sum4.is_finite() {
                return Err(CompileError::InvalidArithmetic);
            }
        }
        run.clear();
    }
    if windows == 0 {
        return Ok(None);
    }
    let np = (sum4 / f64::from(windows)).powf(0.25);
    if np.is_finite() {
        Ok(Some(np))
    } else {
        Err(CompileError::InvalidArithmetic)
    }
}

/// Gap-free rolling windows over a 1 Hz series by prefix sums: O(n) to build, O(n) per
/// duration (ADR-0009 §2.4.4). A window may hold only seconds that are `ok`.
pub(crate) struct Windows {
    sum: Vec<f64>,
    bad: Vec<u32>,
}

impl Windows {
    /// `values[i]` counts when `ok(i)`; any other second breaks every window over it.
    pub(crate) fn new(values: &[f64], ok: impl Fn(usize) -> bool) -> Self {
        let mut sum = Vec::with_capacity(values.len() + 1);
        let mut bad = Vec::with_capacity(values.len() + 1);
        let (mut s, mut b) = (0., 0_u32);
        sum.push(s);
        bad.push(b);
        for (i, v) in values.iter().enumerate() {
            if ok(i) && v.is_finite() {
                s += v;
            } else {
                b += 1;
            }
            sum.push(s);
            bad.push(b);
        }
        Self { sum, bad }
    }

    /// The best (highest-mean) `d`-second window starting at or after `from`, as (start, mean);
    /// the earliest of equal ones. `None` when no window fits.
    pub(crate) fn best(&self, d: usize, from: usize) -> Option<(usize, f64)> {
        let n = self.sum.len() - 1;
        if d == 0 || from + d > n {
            return None;
        }
        let mut best: Option<(usize, f64)> = None;
        for start in from..=n - d {
            let end = start + d;
            if self.bad[end] != self.bad[start] {
                continue;
            }
            let total = self.sum[end] - self.sum[start];
            if best.is_none_or(|(_, b)| total > b) {
                best = Some((start, total));
            }
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "a window is at most a ride's seconds, far below 2^52"
        )]
        best.map(|(s, total)| (s, total / d as f64))
    }

    /// Whether every second of `[start, start + d)` is `ok`.
    pub(crate) fn clean(&self, start: usize, d: usize) -> bool {
        self.bad[start + d] == self.bad[start]
    }
}

/// Seconds as `m:ss`, or `h:mm:ss` from an hour, for a metric's reason.
pub(crate) fn clock(s: u32) -> String {
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_reads_as_the_adr_writes_it() {
        assert_eq!(clock(41), "0:41");
        assert_eq!(clock(3600), "1:00:00");
        assert_eq!(clock(1250), "20:50");
    }

    #[test]
    fn one_run_is_plain_np_and_short_runs_add_nothing() {
        let trace: Vec<f64> = (0..90).map(|i| 100. + f64::from(i % 7) * 20.).collect();
        let one: Vec<Option<f64>> = trace.iter().copied().map(Some).collect();
        let plain = normalized_power(&trace).expect("np");
        let np = run_wise_np(&one).expect("ok").expect("np");
        assert!((np - plain).abs() < 1e-9);
        let mut gapped = one.clone();
        gapped.extend([None, Some(900.0), Some(900.0), None]);
        assert_eq!(run_wise_np(&gapped), run_wise_np(&one));
        assert_eq!(run_wise_np(&[Some(200.0); 29]), Ok(None));
        assert_eq!(
            run_wise_np(&[Some(1e80); 30]),
            Err(CompileError::InvalidArithmetic)
        );
    }

    #[test]
    fn windows_skip_bad_seconds() {
        let v = [1., 5., f64::NAN, 4., 4., 9.];
        let w = Windows::new(&v, |i| i != 5);
        assert_eq!(w.best(1, 0), Some((1, 5.0)));
        assert_eq!(w.best(2, 0), Some((3, 4.0)));
        assert_eq!(w.best(2, 4), None);
        assert_eq!(w.best(3, 0), None);
        assert!(w.clean(3, 2) && !w.clean(1, 2));
    }
}
