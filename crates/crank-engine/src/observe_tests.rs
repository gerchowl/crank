//! The observed resume after a trainer loss (ADR-0002 §6.1, #807), tick by tick on the manual
//! clock: the observe window on the disconnect path, the silence hold, each predicate clause
//! failing alone, and the decision's log fields. The golden traces over the simulator are in
//! `tests/scenarios.rs`.
use crate::engine::{EngineCmd, PauseReason, RideState};
use crate::erg::resume::Reason;
use crate::observe::{Cause, Path, T_OBSERVE_TICKS, TrainerResume};
use crate::tests::{Rig, block, erg, rig};
use crate::ticks::TICK_US;
use crate::tuning::ErgTuning;
use crank_devices::{
    CommandStatus, ControlMode, FeState, LinkState, MonoTime, ObservationSource, ObservedControl,
    TargetLimit, TrainerEvent, TrainerObservation, TrainerSample, TrainerStatus,
};
use crank_domain::workout::Phase;

const RESISTANCE_0: ControlMode = ControlMode::Resistance { pct: 0.0 };

/// A page 25 at `power` and `cadence` reporting `fe`, stamped at the start of tick `k`.
fn p25(k: u64, power: u16, cadence: u8, fe: FeState) -> TrainerSample {
    TrainerSample {
        at: MonoTime(k * TICK_US + 1),
        power_w: Some(power),
        cadence_rpm: Some(cadence),
        speed_mps: None,
        distance_m: None,
        accumulated_power_w: Some(0),
        event_count: Some(0),
        status: TrainerStatus::default(),
        target_limit: TargetLimit::AtTarget,
        fe_state: Some(fe),
    }
}
/// A page-71 reply naming `control` with `status`.
fn page71(k: u64, control: ObservedControl, status: CommandStatus) -> TrainerObservation {
    TrainerObservation {
        at: MonoTime(k * TICK_US + 2),
        source: ObservationSource::Page71Echo,
        control: Some(control),
        status: Some(status),
        target_limit: None,
    }
}
fn erg_echo(k: u64, w: u16) -> TrainerObservation {
    page71(
        k,
        ObservedControl::Erg { quarter_w: w * 4 },
        CommandStatus::Pass,
    )
}

impl Rig {
    fn trainer(&mut self, e: TrainerEvent) {
        self.events.try_send(e).unwrap();
        self.engine.drain();
    }
    fn p25(&mut self, k: u64, power: u16, cadence: u8, fe: FeState) {
        self.trainer(TrainerEvent::Sample(p25(k, power, cadence, fe)));
    }
    /// Page 25 at `power`, 90 rpm, `IN_USE` in ticks `from..to`.
    fn riding(&mut self, from: u64, to: u64, power: u16) {
        for k in from..to {
            self.p25(k, power, 90, FeState::InUse);
        }
    }
    fn decision(&self) -> Option<TrainerResume> {
        self.engine.last_resume().cloned()
    }
    fn path_reason(&self) -> Option<(Path, Option<Reason>)> {
        self.decision().map(|d| (d.path, d.reason))
    }
}

/// A 200 W block, ridden at 200 W and 90 rpm through tick 39: the start's soft start is over,
/// `Erg { 200 }` is delivered and steady.
fn steady(erg_tuning: ErgTuning) -> Rig {
    let mut r = rig();
    r.load_tuned(vec![block(600.0, 200.0, 200.0, Phase::Work)], erg_tuning);
    r.start();
    r.riding(0, 40, 200);
    r.through(39);
    assert_eq!(
        r.modes(),
        vec![erg(200)],
        "the start ramps from 200 W to 200 W"
    );
    r.delivered(erg(200));
    assert_eq!(r.state(), RideState::Riding);
    r
}

/// The link drops after tick 39 and is back, applied on tick 44, with this observe step.
fn reconnect(r: &mut Rig, echo: Option<TrainerObservation>, samples: Vec<TrainerSample>) {
    r.link(LinkState::Lost);
    r.through(41);
    r.reconnecting(1);
    r.link(LinkState::Connecting);
    r.through(43);
    r.trainer(TrainerEvent::ConnectEcho { echo, samples });
    r.link(LinkState::Ready);
    assert!(r.modes().is_empty(), "nothing while the link is down");
}

/// The connect step of a trainer still holding 200 W under a pedalling rider.
fn good_step() -> Vec<TrainerSample> {
    vec![p25(43, 200, 90, FeState::InUse)]
}

#[test]
fn the_observed_resume_sends_the_echoed_target_after_a_window_without_set_mode() {
    let mut r = steady(ErgTuning::default());
    reconnect(&mut r, Some(erg_echo(43, 200)), good_step());
    r.riding(44, 60, 200);
    // The window opens on the Ready tick 44; three page 25 spanning ≥ 1 s are there on tick 48.
    r.through(47);
    assert!(r.modes().is_empty(), "no SetMode while the window is open");
    assert_eq!(r.state(), RideState::Paused(PauseReason::TrainerLost));
    assert_eq!(r.decision(), None);
    r.through(48);
    assert_eq!(
        r.modes(),
        vec![erg(200)],
        "Erg {{ T_echo }}, never Erg {{ 0 }}"
    );
    assert_eq!(r.state(), RideState::Riding);
    let d = r.decision().expect("decided");
    assert_eq!(
        d,
        TrainerResume {
            tick: 48,
            cause: Cause::Disconnect,
            gap_us: Some(44 * TICK_US - 39 * TICK_US),
            path: Path::Observed,
            reason: None,
            echo_w: Some(200.0),
            samples: 5,
            mean_power_w: Some(200.0),
            min_cadence_rpm: Some(90),
        }
    );
    // No soft start follows: the line is held.
    r.through(59);
    assert!(r.modes().is_empty());
    assert_eq!(r.status().soft_start_target_w, None);
}

/// The window's fallback: `Erg { 0 }` on tick `at` and nothing before it, then the soft start
/// from the first pedalling sample after it.
fn assert_fallback_at(r: &mut Rig, at: u64, reason: Reason) {
    r.through(at - 1);
    assert!(r.modes().is_empty(), "nothing before the decision");
    r.through(at);
    assert_eq!(
        r.modes(),
        vec![erg(0)],
        "the fallback's Erg {{ 0 }} on tick {at}"
    );
    assert_eq!(r.path_reason(), Some((Path::SoftStart, Some(reason))));
    assert_eq!(r.decision().map(|d| d.tick), Some(at));
}

#[test]
fn p0_failing_alone_falls_back() {
    // A gap above T_gap_max: the first window sample decides.
    let mut r = steady(ErgTuning::default());
    r.link(LinkState::Lost);
    r.through(70);
    r.link(LinkState::Connecting);
    r.trainer(TrainerEvent::ConnectEcho {
        echo: Some(erg_echo(70, 200)),
        samples: vec![p25(70, 200, 90, FeState::InUse)],
    });
    r.link(LinkState::Ready);
    r.riding(71, 90, 200);
    assert_fallback_at(&mut r, 71, Reason::GapTooLong);
    // The soft start then runs as today.
    r.through(72);
    assert_eq!(r.modes(), vec![erg(200)]);
    assert!(r.status().soft_start_target_w.is_some());

    // Not eligible: the rider paused before the loss (the last command is Resistance { 0 }).
    let mut r = steady(ErgTuning::default());
    r.engine.command(EngineCmd::Pause).unwrap();
    r.through(39 + 1);
    assert_eq!(r.modes(), vec![RESISTANCE_0]);
    r.engine.command(EngineCmd::Resume).unwrap();
    reconnect(&mut r, Some(erg_echo(43, 200)), good_step());
    r.riding(44, 60, 200);
    r.through(44);
    assert_eq!(
        r.modes(),
        vec![erg(200)],
        "today's path: the soft start at once"
    );
    assert_eq!(
        r.path_reason(),
        Some((Path::SoftStart, Some(Reason::NotEligible)))
    );
}

#[test]
fn p1_failing_alone_falls_back_on_the_ready_tick() {
    let echoes = [
        (None, Reason::NoEcho),
        (
            Some(page71(
                43,
                ObservedControl::Resistance { half_pct: 0 },
                CommandStatus::Pass,
            )),
            Reason::EchoNotErg,
        ),
        (
            Some(page71(
                43,
                ObservedControl::Erg { quarter_w: 800 },
                CommandStatus::Fail,
            )),
            Reason::EchoStatus,
        ),
        (Some(erg_echo(43, 180)), Reason::EchoMismatch),
    ];
    for (echo, reason) in echoes {
        let mut r = steady(ErgTuning::default());
        reconnect(&mut r, echo, good_step());
        r.riding(44, 60, 200);
        r.through(44);
        // No window: today's Ready tick, which with a pedalling sample is the soft start's
        // first step.
        assert_eq!(r.modes(), vec![erg(200)], "{reason:?}");
        assert!(r.status().soft_start_target_w.is_some(), "{reason:?}");
        assert_eq!(
            r.path_reason(),
            Some((Path::SoftStart, Some(reason))),
            "{reason:?}"
        );
    }
}

#[test]
fn p2_failing_alone_falls_back_at_once() {
    let mut r = steady(ErgTuning::default());
    reconnect(&mut r, Some(erg_echo(43, 200)), good_step());
    r.riding(44, 46, 200);
    r.p25(46, 200, 90, FeState::Ready);
    r.riding(47, 60, 200);
    assert_fallback_at(&mut r, 46, Reason::FeState);
}

#[test]
fn a_slow_sample_ends_the_window_at_once_with_erg_0() {
    let mut r = steady(ErgTuning::default());
    reconnect(&mut r, Some(erg_echo(43, 200)), good_step());
    r.riding(44, 45, 200);
    r.p25(45, 200, 44, FeState::InUse);
    r.riding(46, 70, 200);
    assert_fallback_at(&mut r, 45, Reason::Cadence);
    // The engagement then runs from the first pedalling sample after it (#231).
    r.through(46);
    assert_eq!(r.modes(), vec![erg(200)]);
    assert_eq!(r.decision().and_then(|d| d.min_cadence_rpm), Some(44));
}

#[test]
fn p4_failing_alone_falls_back_when_the_window_decides() {
    // The trainer is not holding 200 W: the rider produces 150 W (outside ±20 W).
    let mut r = steady(ErgTuning::default());
    reconnect(
        &mut r,
        Some(erg_echo(43, 200)),
        vec![p25(43, 150, 90, FeState::InUse)],
    );
    r.riding(44, 60, 150);
    assert_fallback_at(&mut r, 48, Reason::Power);
}

#[test]
fn a_window_without_enough_samples_falls_back_at_t_observe() {
    let mut r = steady(ErgTuning::default());
    reconnect(&mut r, Some(erg_echo(43, 200)), good_step());
    r.riding(44, 46, 200);
    assert_fallback_at(&mut r, 44 + T_OBSERVE_TICKS, Reason::TooFewSamples);
}

#[test]
fn without_pedalling_evidence_there_is_no_window_and_erg_0_goes_out_on_the_ready_tick() {
    for (samples, reason) in [
        (Vec::new(), Reason::TooFewSamples),
        (vec![p25(43, 200, 30, FeState::InUse)], Reason::Cadence),
        (vec![p25(43, 200, 90, FeState::Ready)], Reason::FeState),
    ] {
        let mut r = steady(ErgTuning::default());
        reconnect(&mut r, Some(erg_echo(43, 200)), samples);
        r.through(44);
        assert_eq!(r.modes(), vec![erg(0)], "{reason:?}: no added delay");
        assert_eq!(
            r.path_reason(),
            Some((Path::SoftStart, Some(reason))),
            "{reason:?}"
        );
    }
}

#[test]
fn a_newer_target_whose_acknowledgement_was_lost_with_the_link_resumes() {
    // A 200 W block, then a 220 W block from tick 40: Erg { 220 } is sent on tick 40 and the
    // link drops before its `Delivered`. The NEO may hold either.
    let mut r = rig();
    r.load(vec![
        block(10.0, 200.0, 200.0, Phase::Work),
        block(600.0, 220.0, 220.0, Phase::Work),
    ]);
    r.start();
    r.riding(0, 41, 200);
    r.through(30);
    r.delivered(erg(200));
    r.through(40);
    assert_eq!(r.modes().last(), Some(&erg(220)), "sent, not delivered");
    r.link(LinkState::Lost);
    r.through(42);
    r.link(LinkState::Connecting);
    r.trainer(TrainerEvent::ConnectEcho {
        echo: Some(erg_echo(42, 220)),
        samples: vec![p25(42, 220, 90, FeState::InUse)],
    });
    r.link(LinkState::Ready);
    r.riding(43, 60, 220);
    r.through(47);
    assert_eq!(r.modes(), vec![erg(220)]);
    assert_eq!(r.path_reason(), Some((Path::Observed, None)));
}

#[test]
fn a_soft_start_in_flight_at_the_drop_runs_on_from_the_echo() {
    // The start's soft start from 100 W: 100, 120, 140 W, then the drop. The NEO holds 140 W.
    let mut r = rig();
    r.load(vec![block(600.0, 200.0, 200.0, Phase::Work)]);
    r.start();
    r.riding(0, 12, 100);
    r.through(11);
    assert_eq!(r.modes(), vec![erg(100), erg(120), erg(140)]);
    r.delivered(erg(140));
    r.link(LinkState::Lost);
    r.through(13);
    r.link(LinkState::Connecting);
    r.trainer(TrainerEvent::ConnectEcho {
        echo: Some(erg_echo(13, 140)),
        samples: vec![p25(13, 140, 90, FeState::InUse)],
    });
    r.link(LinkState::Ready);
    r.riding(14, 60, 140);
    r.through(18);
    // Not restarted from 0 W: Erg { 140 } and five 1 Hz steps from there to the line.
    assert_eq!(r.modes(), vec![erg(140)]);
    assert_eq!(r.status().soft_start_target_w, Some(200));
    r.through(40);
    assert_eq!(
        r.modes(),
        vec![erg(152), erg(164), erg(176), erg(188), erg(200)]
    );
}

#[test]
fn a_rider_pause_during_the_window_falls_back_at_once() {
    let mut r = steady(ErgTuning::default());
    reconnect(&mut r, Some(erg_echo(43, 200)), good_step());
    r.riding(44, 60, 200);
    r.through(45);
    r.engine.command(EngineCmd::Pause).unwrap();
    r.through(46);
    assert_eq!(r.modes(), vec![RESISTANCE_0]);
    assert_eq!(
        r.path_reason(),
        Some((Path::SoftStart, Some(Reason::NotEligible)))
    );
}

/// `steady`, then page 25 stops after tick 39: the silence tick is 47.
fn silent(erg_tuning: ErgTuning) -> Rig {
    let mut r = steady(erg_tuning);
    r.through(46);
    assert_eq!(r.state(), RideState::Riding);
    r.through(47);
    assert_eq!(r.state(), RideState::Paused(PauseReason::TrainerLost));
    r
}

#[test]
fn the_silence_hold_ends_at_release_after_s_with_the_release() {
    // release_after_s 5 s: the hold ends on tick 39 + 20 = 59.
    let mut r = silent(ErgTuning::default());
    assert_eq!(
        r.status().commanded,
        Some(erg(200)),
        "the hold keeps the command"
    );
    r.through(58);
    assert!(r.modes().is_empty(), "no SetMode during the hold");
    r.through(59);
    assert_eq!(r.modes(), vec![RESISTANCE_0], "the §7.4 release");
    assert!(r.status().erg_released);
    // The return is the fallback, logged when the samples come back.
    r.riding(70, 80, 150);
    r.through(70);
    assert_eq!(
        r.decision().map(|d| (d.cause, d.path, d.reason)),
        Some((Cause::Silence, Path::SoftStart, Some(Reason::HoldExpired)))
    );
}

#[test]
fn the_silence_hold_ends_at_release_after_s_without_the_release() {
    let tuning = ErgTuning {
        release_enabled: false,
        release_after_s: 3.0,
        ..ErgTuning::default()
    };
    // 3 s: the hold ends on tick 39 + 12 = 51.
    let mut r = silent(tuning);
    r.through(50);
    assert!(r.modes().is_empty());
    r.through(51);
    assert_eq!(r.modes(), vec![erg(0)], "today's reset and Erg {{ 0 }}");
    assert!(!r.status().erg_released);
}

#[test]
fn a_dwell_shorter_than_the_silence_has_no_hold() {
    let tuning = ErgTuning {
        release_enabled: false,
        release_after_s: 1.0,
        ..ErgTuning::default()
    };
    let mut r = steady(tuning);
    r.through(47);
    assert_eq!(
        r.modes(),
        vec![erg(0)],
        "the silence tick sends Erg {{ 0 }} as today"
    );
}

#[test]
fn samples_returning_within_the_hold_resume_with_no_write() {
    let mut r = silent(ErgTuning::default());
    // The rider rides on at 200 W; page 25 is back on tick 50, the keep-alive's echo on 51.
    r.riding(50, 70, 200);
    r.trainer(TrainerEvent::Observed(erg_echo(51, 200)));
    r.through(53);
    assert!(r.modes().is_empty());
    assert_eq!(r.state(), RideState::Paused(PauseReason::TrainerLost));
    r.through(54);
    // The trainer holds the command the hold kept: nothing to send, and the ride resumes.
    assert!(r.modes().is_empty());
    assert_eq!(r.state(), RideState::Riding);
    let d = r.decision().expect("decided");
    assert_eq!(
        (d.cause, d.path, d.reason, d.gap_us),
        (
            Cause::Silence,
            Path::Observed,
            None,
            Some((50 - 39) * TICK_US)
        )
    );
}

#[test]
fn samples_returning_within_the_hold_without_an_echo_fall_back_at_t_observe() {
    let mut r = silent(ErgTuning::default());
    r.riding(50, 70, 200);
    assert_fallback_at(&mut r, 50 + T_OBSERVE_TICKS, Reason::NoEcho);
}

#[test]
fn a_link_transition_during_the_window_decides_the_loss() {
    // The window of the silence path is open (page 25 back on tick 50) when a `Ready` is
    // applied: the link went away and came back without a connect echo, so P1 fails and the
    // fallback's Erg { 0 } goes out on that tick. Never a quiet window after an epoch reset.
    let mut r = silent(ErgTuning::default());
    r.riding(50, 70, 200);
    r.through(51);
    assert!(r.modes().is_empty(), "the window is open");
    r.link(LinkState::Ready);
    r.through(52);
    assert_eq!(r.modes(), vec![erg(0)]);
    assert_eq!(
        r.path_reason(),
        Some((Path::SoftStart, Some(Reason::NoEcho)))
    );
    assert_eq!(r.decision().map(|d| d.tick), Some(52));
}

#[test]
fn a_slow_return_within_the_hold_falls_back_at_once() {
    let mut r = silent(ErgTuning::default());
    r.p25(50, 120, 30, FeState::InUse);
    assert_fallback_at(&mut r, 50, Reason::Cadence);
}

#[test]
fn a_rider_pause_during_the_hold_is_applied_at_once() {
    let mut r = silent(ErgTuning::default());
    r.through(49);
    r.engine.command(EngineCmd::Pause).unwrap();
    r.through(50);
    assert_eq!(r.modes(), vec![RESISTANCE_0]);
}

#[test]
fn a_disconnect_during_the_hold_keeps_the_loss_and_its_echo_decides() {
    let mut r = silent(ErgTuning::default());
    r.link(LinkState::Lost);
    r.through(52);
    r.link(LinkState::Connecting);
    r.trainer(TrainerEvent::ConnectEcho {
        echo: Some(erg_echo(52, 200)),
        samples: vec![p25(52, 200, 90, FeState::InUse)],
    });
    r.link(LinkState::Ready);
    r.riding(53, 70, 200);
    r.through(57);
    assert_eq!(r.modes(), vec![erg(200)]);
    assert_eq!(
        r.decision().map(|d| (d.cause, d.path)),
        Some((Cause::Disconnect, Path::Observed))
    );
}

#[test]
fn reasons_and_paths_use_the_log_names() {
    assert_eq!(Cause::Disconnect.as_str(), "disconnect");
    assert_eq!(Cause::Silence.as_str(), "silence");
    assert_eq!(Path::Observed.as_str(), "observed");
    assert_eq!(Path::SoftStart.as_str(), "soft_start");
}
