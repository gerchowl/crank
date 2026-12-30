//! The resume predicate of the observed resume after a link drop (ADR-0002 §6.1.2, amendment
//! #801): whether the trainer still holds crank's ERG target under a pedalling rider, judged
//! from what it reports when it comes back.
//!
//! [`evaluate`] is a pure function of the facts the engine (#807) and HIL check 11d (#806,
//! `hil_fec check11d`) both have: whether the engine was eligible at the loss (P0), the gap, the
//! page-71 echo (P1) and the readings of the observe window (P2–P4, and whether there are enough
//! of them to decide). It decides nothing about *when* the window closes; that is the engine's
//! observe window (§6.1.1). The first failed clause is named with §6.1.5's `reason` names
//! ([`Reason::as_str`]).
use crank_devices::{
    CommandStatus, FeState, MonoTime, ObservedControl, TrainerObservation, TrainerSample,
};

/// P4's share: at least this fraction of the window's page-25 power values must be within the
/// band ([`band_w`]) of the echoed target. Check 9's "followed" rule (`docs/hil/part-b.md`).
pub const POWER_SHARE: f64 = 0.8;
/// P4's band, relative: ±10 % of the echoed target (check 9's "followed" rule).
pub const BAND_FRACTION: f64 = 0.1;
/// P4's band floor, W: below 100 W, ±10 % is narrower than the spread of single page-25 values.
pub const BAND_FLOOR_W: f64 = 10.0;
/// A window decides only with at least this many page-25 samples (§6.1.1, as §4.4.1).
pub const MIN_SAMPLES: usize = 3;
/// ... spanning at least this long, µs (§6.1.1: "3 page-25 samples spanning ≥ 1 s").
pub const MIN_SPAN_US: u64 = 1_000_000;

/// One page-16 or page-25 report of the observe window, as the predicate reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    /// Arrival time.
    pub at: MonoTime,
    /// Instantaneous power, W (page 25); `None` when unavailable or not on this page.
    pub power_w: Option<u16>,
    /// Cadence, rpm (page 25); `None` when unavailable or not on this page.
    pub cadence_rpm: Option<u8>,
    /// The FE state (pages 16 and 25); `None` on a page without one.
    pub fe_state: Option<FeState>,
    /// A page-25 report: the only kind P3, P4 and the sample count read.
    pub page25: bool,
}

impl From<&TrainerSample> for Reading {
    fn from(s: &TrainerSample) -> Self {
        Self {
            at: s.at,
            power_w: s.power_w,
            cadence_rpm: s.cadence_rpm,
            fe_state: s.fe_state,
            page25: s.event_count.is_some(),
        }
    }
}

/// What the predicate is judged on.
#[derive(Clone, Copy, Debug)]
pub struct Input<'a> {
    /// P0's state part, from the engine at the loss: an ERG block was current, the last mode
    /// sent was `Erg { w > 0 }`, no §7.4 release and no user pause were in force, and no
    /// transition after the loss has made a non-ERG block current.
    pub eligible: bool,
    /// The gap as P0 measures it: the last page 25 before the loss to the first page 25 of the
    /// new epoch, µs.
    pub gap_us: u64,
    /// `T_gap_max`, µs; `None` judges without a bound (HIL check 11d, which measures it).
    pub gap_max_us: Option<u64>,
    /// P1's echo: the connect echo (silence path: the first page-71 reply in the window).
    pub echo: Option<&'a TrainerObservation>,
    /// P1's set, on the 0.25 W grid: every ERG target the engine sent no earlier than the last
    /// `Delivered` page 49 before the loss (quarter-watts, as [`ObservedControl::Erg`]).
    pub targets_quarter_w: &'a [u16],
    /// The window's page-16 and page-25 reports, in arrival order.
    pub readings: &'a [Reading],
    /// P3's cadence, rpm: `ErgTuning::reengage_rpm`.
    pub reengage_rpm: u8,
}

/// The first failed clause, named as the `trainer resume` log's `reason` (§6.1.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// P0: no engaged ERG at the loss.
    NotEligible,
    /// P0: the gap is longer than `T_gap_max`.
    GapTooLong,
    /// P1: no page-71 reply.
    NoEcho,
    /// P1: the echo names another page than 49 (another central, the power-on state).
    EchoNotErg,
    /// P1: the echo's status is not `Pass`.
    EchoStatus,
    /// P1: the echoed value is no target the trainer can hold.
    EchoMismatch,
    /// P2: a report not `IN_USE`.
    FeState,
    /// P3: a page 25 below the re-engage cadence (no cadence counts as 0).
    Cadence,
    /// P4: fewer than [`POWER_SHARE`] of the power values within the band.
    Power,
    /// The window holds too few page-25 samples to decide ([`MIN_SAMPLES`] over
    /// [`MIN_SPAN_US`]).
    TooFewSamples,
    /// The silence hold ended without a decision (§6.1.4). The engine's, never [`evaluate`]'s.
    HoldExpired,
}

impl Reason {
    /// The §6.1.5 `reason` name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotEligible => "not_eligible",
            Self::GapTooLong => "gap_too_long",
            Self::NoEcho => "no_echo",
            Self::EchoNotErg => "echo_not_erg",
            Self::EchoStatus => "echo_status",
            Self::EchoMismatch => "echo_mismatch",
            Self::FeState => "fe_state",
            Self::Cadence => "cadence",
            Self::Power => "power",
            Self::TooFewSamples => "too_few_samples",
            Self::HoldExpired => "hold_expired",
        }
    }
}

/// P4's half-width around `target_w`: ±max(10 %, 10 W).
#[must_use]
pub fn band_w(target_w: f64) -> f64 {
    (target_w * BAND_FRACTION).max(BAND_FLOOR_W)
}

/// The share of the page-25 power values of `readings` within [`band_w`] of `target_w`; an
/// unavailable power counts as outside. `None` without a page-25 reading.
#[must_use]
pub fn band_share(readings: &[Reading], target_w: f64) -> Option<f64> {
    let band = band_w(target_w);
    let powers: Vec<Option<u16>> = readings
        .iter()
        .filter(|r| r.page25)
        .map(|r| r.power_w)
        .collect();
    if powers.is_empty() {
        return None;
    }
    let within = powers
        .iter()
        .filter(|p| p.is_some_and(|w| (f64::from(w) - target_w).abs() <= band))
        .count();
    #[allow(clippy::cast_precision_loss)] // counts of a few dozen samples
    Some(within as f64 / powers.len() as f64)
}

/// Enough page-25 readings to decide: [`MIN_SAMPLES`] spanning [`MIN_SPAN_US`].
#[must_use]
pub fn decides(readings: &[Reading]) -> bool {
    let p25: Vec<MonoTime> = readings.iter().filter(|r| r.page25).map(|r| r.at).collect();
    match (p25.first(), p25.last()) {
        (Some(first), Some(last)) => {
            p25.len() >= MIN_SAMPLES && last.0.saturating_sub(first.0) >= MIN_SPAN_US
        }
        _ => false,
    }
}

/// P2 and P3 alone: every report of `readings` is `IN_USE` (P2) and every page 25 has a cadence
/// of at least `reengage_rpm` (P3; no cadence counts as 0). The engine's observe window ends at
/// once when they fail, whatever else it still waits for (§6.1.1), and gates its opening on the
/// connect samples with them.
///
/// # Errors
///
/// [`Reason::FeState`] or [`Reason::Cadence`], in that order.
pub fn pedalling(readings: &[Reading], reengage_rpm: u8) -> Result<(), Reason> {
    if readings
        .iter()
        .any(|r| r.fe_state.is_some_and(|s| s != FeState::InUse))
    {
        return Err(Reason::FeState);
    }
    if readings
        .iter()
        .filter(|r| r.page25)
        .any(|r| r.cadence_rpm.is_none_or(|c| c < reengage_rpm))
    {
        return Err(Reason::Cadence);
    }
    Ok(())
}

/// The §6.1.2 predicate: `Ok(T_echo)` (quarter-watts) when every clause holds, else the first
/// failed one, in the order P0, P1, P2, P3, then whether the window decides at all, then P4
/// (a window too small to decide never reaches the power clause; a P2 or P3 breach ends it at
/// once whatever its size, §6.1.1).
///
/// # Errors
///
/// The first failed clause.
pub fn evaluate(input: &Input<'_>) -> Result<u16, Reason> {
    if !input.eligible {
        return Err(Reason::NotEligible);
    }
    if input.gap_max_us.is_some_and(|max| input.gap_us > max) {
        return Err(Reason::GapTooLong);
    }
    let echo = input.echo.ok_or(Reason::NoEcho)?;
    let Some(ObservedControl::Erg { quarter_w }) = echo.control else {
        return Err(Reason::EchoNotErg);
    };
    if echo.status != Some(CommandStatus::Pass) {
        return Err(Reason::EchoStatus);
    }
    if !input.targets_quarter_w.contains(&quarter_w) {
        return Err(Reason::EchoMismatch);
    }
    pedalling(input.readings, input.reengage_rpm)?;
    if !decides(input.readings) {
        return Err(Reason::TooFewSamples);
    }
    let target_w = f64::from(quarter_w) / 4.0;
    if band_share(input.readings, target_w).is_none_or(|s| s < POWER_SHARE) {
        return Err(Reason::Power);
    }
    Ok(quarter_w)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crank_devices::ObservationSource;

    const SEC: u64 = 1_000_000;

    fn echo(control: ObservedControl, status: CommandStatus) -> TrainerObservation {
        TrainerObservation {
            at: MonoTime(0),
            source: ObservationSource::Page71Echo,
            control: Some(control),
            status: Some(status),
            target_limit: None,
        }
    }

    fn erg_echo(watts: u16) -> TrainerObservation {
        echo(
            ObservedControl::Erg {
                quarter_w: watts * 4,
            },
            CommandStatus::Pass,
        )
    }

    fn p25(at_ms: u64, power: u16, cadence: u8) -> Reading {
        Reading {
            at: MonoTime(at_ms * 1000),
            power_w: Some(power),
            cadence_rpm: Some(cadence),
            fe_state: Some(FeState::InUse),
            page25: true,
        }
    }

    /// Page 25 every 0.35 s for 3 s at `power` and 90 rpm.
    fn window(power: u16) -> Vec<Reading> {
        (0..9).map(|i| p25(i * 350, power, 90)).collect()
    }

    /// An owned [`Input`]: every clause holds by default ([`case`]).
    struct Case {
        eligible: bool,
        gap_us: u64,
        gap_max_us: Option<u64>,
        echo: Option<TrainerObservation>,
        targets: Vec<u16>,
        readings: Vec<Reading>,
    }

    /// ERG 150 W echoed and held at 90 rpm after a 3 s gap, `T_gap_max` 10 s.
    fn case() -> Case {
        Case {
            eligible: true,
            gap_us: 3 * SEC,
            gap_max_us: Some(10 * SEC),
            echo: Some(erg_echo(150)),
            targets: vec![600],
            readings: window(150),
        }
    }

    impl Case {
        fn judge(&self) -> Result<u16, Reason> {
            evaluate(&Input {
                eligible: self.eligible,
                gap_us: self.gap_us,
                gap_max_us: self.gap_max_us,
                echo: self.echo.as_ref(),
                targets_quarter_w: &self.targets,
                readings: &self.readings,
                reengage_rpm: 45,
            })
        }
    }

    /// The default case with `readings`.
    fn with(readings: Vec<Reading>) -> Result<u16, Reason> {
        Case { readings, ..case() }.judge()
    }

    #[test]
    fn every_clause_holding_resumes_at_the_echo() {
        assert_eq!(case().judge(), Ok(600));
        // Without a bound (check 11d), any gap is eligible.
        let unbounded = Case {
            gap_us: u64::MAX,
            gap_max_us: None,
            ..case()
        };
        assert_eq!(unbounded.judge(), Ok(600));
    }

    #[test]
    fn p0_fails_alone() {
        let c = |eligible, gap_us| {
            Case {
                eligible,
                gap_us,
                ..case()
            }
            .judge()
        };
        assert_eq!(c(false, SEC), Err(Reason::NotEligible));
        assert_eq!(c(true, 10 * SEC + 1), Err(Reason::GapTooLong));
        assert_eq!(c(true, 10 * SEC), Ok(600));
    }

    #[test]
    fn p1_fails_alone() {
        let c = |echo: Option<TrainerObservation>| Case { echo, ..case() }.judge();
        assert_eq!(c(None), Err(Reason::NoEcho));
        // The NEO's power-on state: last page 0x30 (48), echo FF FF FF 00.
        let power_on = echo(
            ObservedControl::Resistance { half_pct: 0 },
            CommandStatus::Pass,
        );
        assert_eq!(c(Some(power_on)), Err(Reason::EchoNotErg));
        let other = echo(ObservedControl::NotControl(54), CommandStatus::Pass);
        assert_eq!(c(Some(other)), Err(Reason::EchoNotErg));
        for status in [
            CommandStatus::Fail,
            CommandStatus::NotSupported,
            CommandStatus::Rejected,
            CommandStatus::Pending,
            CommandStatus::Other(9),
        ] {
            let e = echo(ObservedControl::Erg { quarter_w: 600 }, status);
            assert_eq!(c(Some(e)), Err(Reason::EchoStatus));
        }
        let off_grid = echo(ObservedControl::Erg { quarter_w: 601 }, CommandStatus::Pass);
        assert_eq!(c(Some(off_grid)), Err(Reason::EchoMismatch));
        // A newer target that reached the NEO while its acknowledgement was lost is in the set.
        let t = |targets: Vec<u16>| Case { targets, ..case() }.judge();
        assert_eq!(t(vec![560, 600]), Ok(600));
        assert_eq!(t(vec![560]), Err(Reason::EchoMismatch));
    }

    #[test]
    fn p2_fails_alone_on_any_report_page_16_included() {
        for state in [
            FeState::Ready,
            FeState::Asleep,
            FeState::Finished,
            FeState::Other(7),
        ] {
            let mut r = window(150);
            r[4].fe_state = Some(state);
            assert_eq!(with(r), Err(Reason::FeState));
            // A page 16 carries the FE state too.
            let mut r = window(150);
            r.push(Reading {
                at: MonoTime(1_000_000),
                power_w: None,
                cadence_rpm: None,
                fe_state: Some(state),
                page25: false,
            });
            assert_eq!(with(r), Err(Reason::FeState));
        }
    }

    #[test]
    fn p3_fails_alone_on_one_slow_or_blank_sample() {
        let mut r = window(150);
        r[3].cadence_rpm = Some(44);
        assert_eq!(with(r.clone()), Err(Reason::Cadence));
        r[3].cadence_rpm = None;
        assert_eq!(with(r.clone()), Err(Reason::Cadence));
        r[3].cadence_rpm = Some(45);
        assert_eq!(with(r), Ok(600));
        // A page 16 has no cadence and is not a page-25 sample.
        let mut r = window(150);
        r.push(Reading {
            at: MonoTime(500_000),
            power_w: None,
            cadence_rpm: None,
            fe_state: Some(FeState::InUse),
            page25: false,
        });
        assert_eq!(with(r), Ok(600));
    }

    #[test]
    fn p4_fails_alone_and_its_band_has_a_10_w_floor() {
        // 150 W: ±15 W. 7 of 9 within is 78 % < 80 %.
        let mut r = window(150);
        r[0].power_w = Some(120);
        r[1].power_w = Some(166);
        assert_eq!(with(r.clone()), Err(Reason::Power));
        r[1].power_w = Some(165);
        assert_eq!(with(r.clone()), Ok(600));
        r[1].power_w = None;
        assert_eq!(with(r), Err(Reason::Power));
        // 60 W: ±10 W (10 % would be 6 W).
        let at60 = |readings| {
            Case {
                echo: Some(erg_echo(60)),
                targets: vec![240],
                readings,
                ..case()
            }
            .judge()
        };
        let mut r = window(60);
        r[0].power_w = Some(70);
        r[1].power_w = Some(50);
        assert_eq!(at60(r.clone()), Ok(240));
        r[1].power_w = Some(49);
        r[2].power_w = Some(71);
        assert_eq!(at60(r), Err(Reason::Power));
    }

    #[test]
    fn a_window_too_small_to_decide_never_resumes() {
        let r = window(150);
        assert_eq!(with(r[..2].to_vec()), Err(Reason::TooFewSamples));
        // Three samples within 0.7 s span less than 1 s.
        assert_eq!(with(r[..3].to_vec()), Err(Reason::TooFewSamples));
        assert_eq!(with(r[..4].to_vec()), Ok(600));
        assert_eq!(with(Vec::new()), Err(Reason::TooFewSamples));
        // A slow sample ends a small window as P3, not as too few.
        let mut r = window(150);
        r[0].cadence_rpm = Some(10);
        assert_eq!(with(r[..1].to_vec()), Err(Reason::Cadence));
    }

    #[test]
    fn the_sample_count_the_span_and_the_power_share_hold_at_their_boundaries() {
        // Three samples over exactly 1 s decide (the span is "≥ 1 s").
        let three = vec![p25(0, 150, 90), p25(500, 150, 90), p25(1000, 150, 90)];
        assert!(decides(&three));
        assert_eq!(with(three), Ok(600));
        // Two samples never decide, however long they span.
        let two = vec![p25(0, 150, 90), p25(2000, 150, 90)];
        assert!(!decides(&two));
        assert_eq!(with(two), Err(Reason::TooFewSamples));
        // Exactly 8 of 10 in the band is the 80 % P4 asks for; 7 of 10 is not.
        let mut ten: Vec<Reading> = (0..10).map(|i| p25(i * 350, 150, 90)).collect();
        ten[0].power_w = Some(100);
        ten[1].power_w = Some(100);
        assert_eq!(band_share(&ten, 150.0), Some(0.8));
        assert_eq!(with(ten.clone()), Ok(600));
        ten[2].power_w = Some(100);
        assert_eq!(with(ten), Err(Reason::Power));
    }

    #[test]
    fn the_first_failed_clause_is_named() {
        let mut r = window(80);
        r[0].fe_state = Some(FeState::Ready);
        r[1].cadence_rpm = Some(0);
        let no_echo = Case {
            echo: None,
            readings: r.clone(),
            ..case()
        };
        assert_eq!(no_echo.judge(), Err(Reason::NoEcho));
        assert_eq!(with(r.clone()), Err(Reason::FeState));
        r[0].fe_state = Some(FeState::InUse);
        assert_eq!(with(r.clone()), Err(Reason::Cadence));
        r[1].cadence_rpm = Some(90);
        assert_eq!(with(r), Err(Reason::Power));
    }

    #[test]
    fn reasons_use_the_log_names() {
        let names: Vec<&str> = [
            Reason::NotEligible,
            Reason::GapTooLong,
            Reason::NoEcho,
            Reason::EchoNotErg,
            Reason::EchoStatus,
            Reason::EchoMismatch,
            Reason::FeState,
            Reason::Cadence,
            Reason::Power,
            Reason::TooFewSamples,
            Reason::HoldExpired,
        ]
        .iter()
        .map(|r| r.as_str())
        .collect();
        assert_eq!(
            names,
            [
                "not_eligible",
                "gap_too_long",
                "no_echo",
                "echo_not_erg",
                "echo_status",
                "echo_mismatch",
                "fe_state",
                "cadence",
                "power",
                "too_few_samples",
                "hold_expired"
            ]
        );
    }

    #[test]
    fn a_reading_of_a_sample_keeps_what_the_predicate_reads() {
        let s = TrainerSample {
            at: MonoTime(5),
            power_w: Some(150),
            cadence_rpm: Some(90),
            speed_mps: None,
            distance_m: None,
            accumulated_power_w: Some(1),
            event_count: Some(3),
            status: crank_devices::TrainerStatus::default(),
            target_limit: crank_devices::TargetLimit::AtTarget,
            fe_state: Some(FeState::InUse),
        };
        assert_eq!(Reading::from(&s), p25(0, 150, 90).with_at(5));
        let page16 = TrainerSample {
            event_count: None,
            ..s
        };
        assert!(!Reading::from(&page16).page25);
    }

    impl Reading {
        fn with_at(mut self, at: u64) -> Self {
            self.at = MonoTime(at);
            self
        }
    }
}
