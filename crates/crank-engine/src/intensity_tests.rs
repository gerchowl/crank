//! The rider's ERG intensity ± (DESIGN §5.2, ADR-0002 §7 item 1, owner ruling 2026-12-30,
//! #761): the step and its bounds, the composition with the coach's change, the states that
//! take or refuse the command, the ERG target that follows, the cap, the soft start, blocks and
//! the record. On the manual-clock rig of `tests.rs`.
use crate::control::{PolicyContext, TargetPolicy};
use crate::engine::{CommandError, EngineCmd, RideSetup};
use crate::erg::{ErgPolicy, TrainerFollowing};
use crate::intensity::{
    IntensityStep::{self, Down, Up},
    MAX_PCT, MIN_PCT, RiderOffset, STEP_PCT, controlled_line,
};
use crate::tests::{Recorder, Rig, block, erg, rig};
use crank_devices::{ControlMode, LinkState};
use crank_domain::record::ComplianceClass as C;
use crank_domain::workout::{FlatBlock, Phase};
use proptest::prelude::*;
use std::sync::Arc;

fn work(dur_s: f64, w: f64) -> FlatBlock {
    block(dur_s, w, w, Phase::Work)
}
fn press(r: &mut Rig, step: IntensityStep) -> Result<(), CommandError> {
    r.engine.command(EngineCmd::Intensity(step))
}
/// Ticks `from..=to`: a sample of `w` W at 90 rpm on each, processed one by one.
fn ride(r: &mut Rig, from: u64, to: u64, w: u16) {
    for k in from..=to {
        r.sample(k, w, 90);
        r.heart(k, 140);
        r.through(k);
    }
}
/// A started ride of `blocks` after 6 s at `w` W: its start soft start (5 s) is over.
fn riding(blocks: Vec<FlatBlock>, w: u16) -> Rig {
    let mut r = rig();
    r.load(blocks);
    r.start();
    ride(&mut r, 0, 23, w);
    r.modes();
    r
}
fn setup(blocks: Vec<FlatBlock>, cap_w: Option<u16>, assessment: bool) -> RideSetup {
    RideSetup {
        blocks,
        recorder: Box::new(Recorder(Arc::default())),
        cap_w,
        tuning: crate::Tuning::default(),
        athlete: Box::default(),
        assessment,
    }
}

// -- the step and its bounds --

#[test]
fn ten_presses_down_and_five_up_reach_the_bounds_and_one_more_is_refused() {
    let mut o = RiderOffset::ZERO;
    for n in 1..=10 {
        o = o.step(Down).expect("within the bounds");
        assert_eq!(o.pct(), -5 * n);
    }
    assert_eq!(o.pct(), MIN_PCT);
    assert_eq!(o.step(Down), None);
    let mut o = RiderOffset::ZERO;
    for _ in 0..5 {
        o = o.step(Up).expect("within the bounds");
    }
    assert_eq!(o.pct(), MAX_PCT);
    assert_eq!(o.step(Up), None);
    assert_eq!((STEP_PCT, MIN_PCT, MAX_PCT), (5, -50, 25));
}

fn steps() -> impl Strategy<Value = Vec<IntensityStep>> {
    prop::collection::vec(prop_oneof![Just(Up), Just(Down)], 0..64)
}
proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]
    /// Any sequence of presses keeps the offset a multiple of the step within the bounds; a
    /// refused press is one past a bound and changes nothing; an accepted one moves one step.
    #[test]
    fn every_press_sequence_stays_on_the_grid_within_the_bounds(presses in steps()) {
        let mut o = RiderOffset::ZERO;
        for p in presses {
            let before = o.pct();
            if let Some(next) = o.step(p) {
                let delta = if p == Up { STEP_PCT } else { -STEP_PCT };
                prop_assert_eq!(next.pct(), before + delta);
                o = next;
            } else {
                prop_assert_eq!(before, if p == Up { MAX_PCT } else { MIN_PCT });
            }
            prop_assert!((MIN_PCT..=MAX_PCT).contains(&o.pct()));
            prop_assert_eq!(o.pct() % STEP_PCT, 0);
        }
    }
    /// ADR-0002 §7 item 1: the rider's offset and the coach's change add, as percentages of the
    /// planned target; neither applies to the other's result.
    #[test]
    fn the_rider_offset_and_the_coach_change_add(
        planned in 0.0..2000.0f64,
        presses in -10i8..=5,
        coach in -10.0..=5.0f64,
    ) {
        let rider = presses * STEP_PCT;
        let both = controlled_line(planned, rider, coach);
        let want = planned * (1.0 + (f64::from(rider) + coach) / 100.0);
        prop_assert!((both - want).abs() < 1e-9);
        // additive, not multiplicative: (1 + r)(1 + c) differs by r·c
        let chained = controlled_line(controlled_line(planned, rider, 0.0), 0, coach);
        let rc = planned * f64::from(rider) * coach / 10_000.0;
        prop_assert!((chained - both - rc).abs() < 1e-6);
        prop_assert!(both >= 0.0, "the lowest sum, −60 %, stays above 0 W");
        prop_assert!((controlled_line(planned, 0, 0.0) - planned).abs() < 1e-12);
    }
}

// -- where the command is taken and refused --

#[test]
fn the_command_is_refused_before_start_after_the_end_and_without_a_ride() {
    let mut r = rig();
    assert_eq!(press(&mut r, Down), Err(CommandError::NotLoaded));
    r.load(vec![work(600.0, 200.0)]);
    assert_eq!(press(&mut r, Down), Err(CommandError::WrongState));
    assert_eq!(r.status().rider_pct, 0);
    r.start();
    ride(&mut r, 0, 3, 200);
    assert_eq!(press(&mut r, Down), Ok(()));
    r.engine.command(EngineCmd::Stop).expect("stop");
    assert_eq!(press(&mut r, Up), Err(CommandError::WrongState));
    assert_eq!(r.status().rider_pct, -5, "kept for the summary");
}

#[test]
fn an_assessment_refuses_the_command_and_its_target_is_untouched() {
    let mut r = rig();
    r.engine
        .command(EngineCmd::Load(setup(vec![work(600.0, 200.0)], None, true)))
        .expect("load");
    r.start();
    ride(&mut r, 0, 7, 200);
    r.modes();
    assert_eq!(press(&mut r, Up), Err(CommandError::IntensityNotAllowed));
    assert_eq!(press(&mut r, Down), Err(CommandError::IntensityNotAllowed));
    ride(&mut r, 8, 15, 200);
    assert!(r.modes().is_empty(), "still 200 W, nothing re-sent");
    assert_eq!(r.status().rider_pct, 0);
}

#[test]
fn a_press_at_a_bound_is_refused_and_changes_nothing() {
    let mut r = riding(vec![work(600.0, 200.0)], 200);
    for _ in 0..5 {
        press(&mut r, Up).expect("up to +25 %");
    }
    assert_eq!(press(&mut r, Up), Err(CommandError::IntensityAtBound));
    assert_eq!(r.status().rider_pct, 25);
    ride(&mut r, 24, 24, 200);
    assert_eq!(r.modes(), vec![erg(250)]);
    for _ in 0..15 {
        press(&mut r, Down).expect("down to −50 %");
    }
    assert_eq!(press(&mut r, Down), Err(CommandError::IntensityAtBound));
    assert_eq!(r.status().rider_pct, -50);
    ride(&mut r, 25, 25, 100);
    assert_eq!(r.modes(), vec![erg(100)]);
}

// -- the target follows --

#[test]
fn each_press_moves_the_erg_target_by_five_percent_of_the_plan_on_the_next_tick() {
    let mut r = riding(vec![work(600.0, 200.0)], 200);
    press(&mut r, Down).expect("−5 %");
    assert_eq!(r.status().rider_pct, -5);
    ride(&mut r, 24, 24, 200);
    assert_eq!(r.modes(), vec![erg(190)]);
    press(&mut r, Down).expect("−10 %");
    press(&mut r, Up).expect("−5 %");
    press(&mut r, Up).expect("0 %");
    press(&mut r, Up).expect("+5 %");
    ride(&mut r, 25, 25, 190);
    assert_eq!(
        r.modes(),
        vec![erg(210)],
        "presses between two ticks: one write"
    );
}

#[test]
fn the_offset_scales_a_ramp_along_its_line() {
    let mut r = riding(vec![block(100.0, 100.0, 300.0, Phase::Work)], 100);
    press(&mut r, Down).expect("−10 %");
    press(&mut r, Down).expect("−10 %");
    // the line moves once per second (§7.3): at tick 199 the block is 50 s in, the line at
    // 200 W and the target at 180 W
    ride(&mut r, 24, 199, 180);
    let last = r.modes().last().copied();
    assert_eq!(last, Some(erg(180)), "200 W × 0.9");
}

#[test]
fn the_offset_composes_under_the_health_cap() {
    let mut r = rig();
    r.engine
        .command(EngineCmd::Load(setup(
            vec![work(600.0, 170.0)],
            Some(180),
            false,
        )))
        .expect("load");
    r.start();
    ride(&mut r, 0, 23, 170);
    r.modes();
    press(&mut r, Up).expect("+5 %");
    ride(&mut r, 24, 24, 170);
    assert_eq!(r.modes(), vec![erg(179)], "170 W × 1.05 = 178.5 W, rounded");
    press(&mut r, Up).expect("+10 %");
    ride(&mut r, 25, 25, 179);
    assert_eq!(r.modes(), vec![erg(180)], "187 W clamped to the 180 W cap");
    for k in 26..60 {
        r.sample(k, 180, 90);
        r.through(k);
        assert!(
            r.modes()
                .iter()
                .all(|m| matches!(m, ControlMode::Erg { target_w } if *target_w <= 180))
        );
    }
}

#[test]
fn the_offset_carries_across_blocks() {
    let mut r = riding(vec![work(10.0, 200.0), work(600.0, 300.0)], 200);
    press(&mut r, Down).expect("−10 %");
    press(&mut r, Down).expect("−10 %");
    ride(&mut r, 24, 38, 180);
    assert_eq!(r.modes(), vec![erg(180)]);
    // the second block's first tick, 10 s of workout in
    ride(&mut r, 39, 41, 270);
    assert_eq!(r.modes(), vec![erg(270)], "the next block's 300 W, −10 %");
    assert_eq!(r.status().rider_pct, -10);
}

// -- paused, released, free, reconnecting: taken, applied when ERG next applies --

#[test]
fn a_press_while_paused_is_taken_and_the_resume_soft_starts_to_the_adjusted_target() {
    let mut r = riding(vec![work(600.0, 200.0)], 200);
    r.engine.command(EngineCmd::Pause).expect("pause");
    ride(&mut r, 24, 31, 150);
    assert_eq!(r.modes(), vec![ControlMode::Resistance { pct: 0.0 }]);
    press(&mut r, Up).expect("taken while paused");
    ride(&mut r, 32, 35, 150);
    assert!(r.modes().is_empty(), "nothing sent while paused");
    r.engine.command(EngineCmd::Resume).expect("resume");
    ride(&mut r, 36, 63, 150);
    assert_eq!(
        r.modes(),
        vec![erg(150), erg(162), erg(174), erg(186), erg(198), erg(210)],
        "the soft start from 150 W to 200 W × 1.05"
    );
}

#[test]
fn a_press_in_a_free_block_applies_at_the_next_erg_block() {
    let mut r = riding(
        vec![block(10.0, 0.0, 0.0, Phase::Free), work(600.0, 200.0)],
        200,
    );
    press(&mut r, Down).expect("taken in a free block");
    // the soft start's origin, the 3 s power, is below the target
    ride(&mut r, 24, 38, 150);
    assert_eq!(r.modes(), Vec::<ControlMode>::new(), "still free");
    ride(&mut r, 39, 70, 190);
    let modes = r.modes();
    assert_eq!(modes.last(), Some(&erg(190)), "200 W − 5 %: {modes:?}");
    assert!(
        modes
            .iter()
            .all(|m| matches!(m, ControlMode::Erg { target_w } if *target_w <= 190)),
        "the soft start heads for the adjusted target: {modes:?}"
    );
}

#[test]
fn a_press_while_released_is_taken_and_applies_after_the_re_engage() {
    let mut r = riding(vec![work(600.0, 200.0)], 200);
    // cadence below the release for its 5 s dwell
    for k in 24..56 {
        r.sample(k, 100, 20);
        r.through(k);
    }
    assert!(r.status().erg_released);
    press(&mut r, Down).expect("taken while released");
    ride(&mut r, 56, 116, 190);
    assert!(!r.status().erg_released);
    assert_eq!(r.modes().last(), Some(&erg(190)));
}

#[test]
fn a_press_during_a_reconnect_is_taken_and_applies_once_the_trainer_is_back() {
    let mut r = riding(vec![work(600.0, 200.0)], 200);
    r.link(LinkState::Lost);
    r.through(24);
    press(&mut r, Up).expect("taken during a reconnect");
    assert_eq!(r.status().rider_pct, 5);
    r.link(LinkState::Connecting);
    r.link(LinkState::Ready);
    ride(&mut r, 25, 76, 210);
    assert_eq!(r.modes().last(), Some(&erg(210)));
}

#[test]
fn a_press_during_the_soft_start_continues_the_ramp_at_its_progress() {
    let mut r = riding(vec![work(600.0, 200.0)], 200);
    r.engine.command(EngineCmd::Pause).expect("pause");
    // 4 s at 100 W: the 3 s power, the ramp's origin, is 100 W
    ride(&mut r, 24, 39, 100);
    r.engine.command(EngineCmd::Resume).expect("resume");
    // two 1 Hz steps of the ramp from 100 W to 200 W
    ride(&mut r, 40, 47, 100);
    assert_eq!(
        r.modes(),
        vec![ControlMode::Resistance { pct: 0.0 }, erg(100), erg(120)]
    );
    press(&mut r, Down).expect("−5 % mid-ramp");
    ride(&mut r, 48, 67, 100);
    // origin 100 W, target 190 W: steps 2..4 of 5, then the target; no jump
    assert_eq!(r.modes(), vec![erg(136), erg(154), erg(172), erg(190)]);
}

// -- the record --

#[test]
fn the_record_carries_the_offset_and_the_adjusted_target_and_the_press_settles_five_seconds() {
    let mut r = riding(vec![work(600.0, 200.0)], 200);
    ride(&mut r, 24, 79, 200);
    press(&mut r, Down).expect("−5 %");
    ride(&mut r, 80, 159, 190);
    press(&mut r, Up).expect("0 %");
    press(&mut r, Up).expect("+5 %");
    ride(&mut r, 160, 239, 210);
    r.engine.command(EngineCmd::Stop).expect("stop");
    let rows = r.rows();
    let control = |s: usize| rows[s].1.control.expect("version 2");
    for s in 10..20 {
        assert_eq!(
            (control(s).adj_rider_pct, control(s).target_w),
            (0.0, Some(200.0))
        );
        assert_eq!(control(s).compliance, C::Within);
    }
    for s in 20..40 {
        assert_eq!(
            (control(s).adj_rider_pct, control(s).target_w),
            (-5.0, Some(190.0))
        );
    }
    for s in 40..60 {
        assert_eq!(
            (control(s).adj_rider_pct, control(s).target_w),
            (5.0, Some(210.0))
        );
    }
    let classes: Vec<_> = rows
        .iter()
        .map(|(_, row)| row.control.unwrap().compliance)
        .collect();
    for start in [20, 40] {
        assert!(
            classes[start..start + 5].iter().all(|c| *c == C::Settling),
            "§7.8 b: 5 s of settle after a press: {classes:?}"
        );
        assert!(
            classes[start + 5..start + 20]
                .iter()
                .all(|c| *c == C::Within),
            "{classes:?}"
        );
    }
}

// -- the boundary tick, the recorded bound, the settle's start (review of #844) --

#[test]
fn the_boundary_tick_records_the_previous_block_end_with_the_offset_rounded() {
    // 213 W × 1.05 = 223.65 W: the boundary tick keeps the old block's end target (§7.8 a),
    // with the offset and rounded to 1 W like every other tick, and the trainer is sent 224 W.
    let mut r = riding(vec![work(10.0, 213.0), work(600.0, 300.0)], 213);
    press(&mut r, Up).expect("+5 %");
    ride(&mut r, 24, 79, 224);
    let modes = r.modes();
    assert_eq!(modes, vec![erg(224), erg(315)], "{modes:?}");
    r.engine.command(EngineCmd::Stop).expect("stop");
    let targets: Vec<_> = r
        .rows()
        .iter()
        .map(|(_, row)| row.control.expect("version 2").target_w)
        .collect();
    assert_eq!(
        targets[9],
        Some(224.0),
        "the old block's last second: {targets:?}"
    );
    assert_eq!(targets[10], Some(315.0), "{targets:?}");
    assert!(
        targets[6..]
            .iter()
            .all(|t| t.is_some_and(|w| w.fract() == 0.0)),
        "every recorded target is whole watts: {targets:?}"
    );
}

#[test]
fn the_recorded_target_never_exceeds_the_health_cap() {
    // 170 W then 175 W under a 180 W cap, +25 % (212.5 W, 218.75 W): the sum is clamped (§7
    // item 1), so the record holds the cap on every second, the boundary second included.
    let mut r = rig();
    let mut capped = setup(
        vec![work(10.0, 170.0), work(600.0, 175.0)],
        Some(180),
        false,
    );
    capped.recorder = Box::new(Recorder(r.log.clone()));
    r.engine.command(EngineCmd::Load(capped)).expect("load");
    r.start();
    ride(&mut r, 0, 23, 170);
    for _ in 0..5 {
        press(&mut r, Up).expect("up to +25 %");
    }
    ride(&mut r, 24, 79, 180);
    r.engine.command(EngineCmd::Stop).expect("stop");
    let targets: Vec<_> = r
        .rows()
        .iter()
        .filter_map(|(_, row)| row.control.expect("version 2").target_w)
        .collect();
    assert!(targets.len() >= 19, "{targets:?}");
    assert!(targets.iter().all(|w| *w <= 180.0), "{targets:?}");
    assert_eq!(targets.last(), Some(&180.0));
}

/// The policy alone at tick `k` of a 200 W block, the rider producing `w` W.
fn policy_ctx(b: &FlatBlock, k: u64, rider_pct: i8, max: u16, w: f64) -> PolicyContext<'_> {
    PolicyContext {
        block: Some(b),
        block_index: 0,
        block_elapsed_ticks: k,
        tick: k,
        link_epoch: 0,
        flow_start: Some(0),
        power_3s_w: Some(w),
        cadence_rpm: Some(90),
        last_sent: None,
        riding: true,
        user_paused: false,
        following: TrainerFollowing::Following,
        max_target_w: max,
        cap_w: None,
        rider_pct,
    }
}

#[test]
fn the_recorded_target_never_exceeds_the_trainers_range() {
    // 190 W × 1.25 = 237.5 W on a trainer that takes at most 200 W: the compliance target,
    // which the record writes, is the clamped sum, the same as the command.
    let b = work(600.0, 190.0);
    let mut p = ErgPolicy::settled();
    for k in 0..8 {
        let sent = p.desired(&policy_ctx(&b, k, MAX_PCT, 200, 200.0));
        assert_eq!(sent, Some(erg(200)));
    }
    let last = p.status().last_second.expect("a closed second");
    assert_eq!(last.target_w, Some(200.0));
}

#[test]
fn a_press_settles_from_the_first_erg_tick_that_applies_it_not_from_the_press() {
    // ADR-0002 §7 item 1: 5 s of settle "from the tick it applies". The offset changes on tick
    // 8 while no control can be sent (`skipped`, nothing reaches the trainer); with no soft
    // start owed (the same link), ERG applies it on tick 40, and its settle runs 40..60. Were
    // it started at the press, it would be over by tick 28 and seconds 10..14 counted.
    let b = work(600.0, 200.0);
    let mut p = ErgPolicy::settled();
    for k in 0..8 {
        p.desired(&policy_ctx(&b, k, 0, 2000, 200.0));
    }
    for k in 8..40 {
        p.skipped(&policy_ctx(&b, k, -5, 2000, 190.0));
    }
    let mut classes = vec![];
    for k in 40..100 {
        assert_eq!(
            p.desired(&policy_ctx(&b, k, -5, 2000, 190.0)),
            Some(erg(190))
        );
        if k % 4 == 3 {
            classes.push(p.status().last_second.expect("a second").class);
        }
    }
    assert_eq!(&classes[..5], &[C::Settling; 5], "{classes:?}");
    assert!(classes[5..].iter().all(|c| *c == C::Within), "{classes:?}");
}
