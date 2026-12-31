//! The ranged-repeat evaluator `workout::until` (ADR-0010 §2.4, §2.5, §2.7; #747): the 5 s
//! hold and what resets it, the latch, the decision points (with `!last`), the HR-loss rule,
//! replay equality, and the goldens of the owner's example (§4.2 "Evaluator").
use crank_domain::workout::until::{
    DecisionPoints, EndReason, HR_LOSS_WINDOW_S, HrLoss, Latch, Second, Status, UntilEvaluator,
    Verdict, hr_valid,
};
use crank_domain::workout::{
    CompileError, CompileOptions, CompiledWorkout, Num, RangedGroup, Trigger, Workout,
    compile_workout, parse_dsl,
};
use proptest::prelude::*;

const FTP: f64 = 280.0;
const BPM: f64 = 170.0;

fn compile(text: &str) -> CompiledWorkout {
    let mut next = 0;
    let doc = parse_dsl(text, FTP, &mut || {
        next += 1;
        format!("n{next}")
    })
    .unwrap_or_else(|e| panic!("{text}: {e:?}"));
    let w = Workout {
        id: "w".into(),
        name: "w".into(),
        ftp: FTP,
        nodes: doc.nodes,
        vars: doc.vars,
    };
    compile_workout(&w, &CompileOptions::default()).unwrap_or_else(|e| panic!("{text}: {e}"))
}

fn group(min: usize, max: usize) -> RangedGroup {
    RangedGroup {
        path: vec![0],
        iteration: Vec::new(),
        node_id: "g".into(),
        min,
        max,
        trigger: Trigger::HrAtLeast { bpm: Num::Lit(BPM) },
        skip_last_rest: false,
    }
}
fn evaluator(min: usize, max: usize) -> UntilEvaluator {
    UntilEvaluator::new(&group(min, max), HrLoss::default()).expect("literal trigger")
}
fn work(hr: f64, rep: usize) -> Second {
    Second::Riding {
        hr,
        rep,
        work: true,
    }
}
fn rest(hr: f64, rep: usize) -> Second {
    Second::Riding {
        hr,
        rep,
        work: false,
    }
}
fn feed_all(ev: &mut UntilEvaluator, seconds: &[Second]) -> Vec<Status> {
    seconds.iter().map(|&s| ev.feed(s)).collect()
}

/// How a ride through one instance ended, from the reference driver.
#[derive(Debug, PartialEq)]
struct Ridden {
    /// 1-based rep after which the set ended.
    reps: usize,
    reason: EndReason,
    /// Indices of the compiled blocks the ride entered, in order.
    entered: Vec<usize>,
}

/// A reference driver of the engine's side of §2.5/§2.7 (#748 wires the real one): rides
/// `c`'s only ranged instance block by block, one riding second per second of each block,
/// HR from `hr(riding_second)`, asking the evaluator at each decision point. A block is
/// entered only if no decision before it ended the set.
fn ride(c: &CompiledWorkout, hr: impl Fn(u32) -> f64, engine_lost: impl Fn(u32) -> bool) -> Ridden {
    ride_from(c, HrLoss::default(), hr, engine_lost)
}
/// [`ride`], with `prior` the ride's HR-loss window when the set starts.
fn ride_from(
    c: &CompiledWorkout,
    prior: HrLoss,
    hr: impl Fn(u32) -> f64,
    engine_lost: impl Fn(u32) -> bool,
) -> Ridden {
    assert_eq!(c.ranged_groups.len(), 1, "one ranged instance");
    let g = &c.ranged_groups[0];
    let points = DecisionPoints::new(g, &c.blocks);
    let span = points.span();
    let mut ev = UntilEvaluator::new(g, prior).expect("compiled trigger");
    let mut entered = Vec::new();
    let mut second = 0_u32;
    let mut from = span.start;
    let decide = |ev: &UntilEvaluator, from: usize, to: usize, second: u32| {
        points
            .due(from, to)
            .find_map(|rep| match ev.decide(rep, engine_lost(second)) {
                Verdict::Continue => None,
                Verdict::End(reason) => Some((rep + 1, reason)),
            })
    };
    for i in span.clone() {
        if i > span.start
            && let Some((reps, reason)) = decide(&ev, from, i, second)
        {
            return Ridden {
                reps,
                reason,
                entered,
            };
        }
        entered.push(i);
        from = i;
        let b = &c.blocks[i];
        // One riding second per whole second of the block (the goldens use whole seconds).
        let mut t = 0.0;
        while t < b.dur_s {
            ev.feed(Second::riding(hr(second), g, b).expect("block of the instance"));
            second += 1;
            t += 1.0;
        }
    }
    let (reps, reason) =
        decide(&ev, from, span.end, second).expect("the last rep's decision ends the set");
    Ridden {
        reps,
        reason,
        entered,
    }
}

/// HR below the trigger until riding second `at`, then above it; `None`: never.
fn crossing(at: Option<u32>) -> impl Fn(u32) -> f64 {
    move |s| {
        if at.is_some_and(|a| s >= a) {
            175.0
        } else {
            150.0
        }
    }
}
fn never_lost(_: u32) -> bool {
    false
}
fn met(second: u32, hr: f64) -> EndReason {
    EndReason::ConditionMet(Latch { second, hr })
}

const OWNER: &str = "3..10x[hr>=170](30s 120%, 15s 50%)";
const OWNER_LAST: &str = "3..10x[hr>=170, !last](30s 120%, 15s 50%)";
/// Rep `k` (1-based) of the owner's example starts at riding second `(k - 1) · 45`.
fn rep_start(k: u32) -> u32 {
    (k - 1) * 45
}

// ---- Goldens: the owner's example (§4.2) ------------------------------------------------

#[test]
fn owner_example_hr_crossing_at_rep_2_ends_at_min() {
    // HR ≥ 170 from rep 2's first second: rep 2 is before `min` and is not watched, so the
    // hold starts in rep 3's work and latches on its 5th second; the set ends after rep 3.
    let r = ride(&compile(OWNER), crossing(Some(rep_start(2))), never_lost);
    assert_eq!((r.reps, r.reason), (3, met(rep_start(3) + 4, 175.0)));
    assert_eq!(r.entered.len(), 6, "3 reps of 2 blocks");
}

#[test]
fn owner_example_hr_crossing_at_rep_5_ends_at_5() {
    let r = ride(&compile(OWNER), crossing(Some(rep_start(5))), never_lost);
    assert_eq!((r.reps, r.reason), (5, met(rep_start(5) + 4, 175.0)));
    assert_eq!(r.entered.len(), 10);
}

#[test]
fn owner_example_hr_never_crossing_rides_max() {
    let r = ride(&compile(OWNER), crossing(None), never_lost);
    assert_eq!((r.reps, r.reason), (10, EndReason::MaxReached));
    assert_eq!(r.entered.len(), 20);
}

#[test]
fn owner_example_with_last_drops_the_final_rest() {
    // `!last`: rep 5's decision is taken when its rest would start; it ends there, so the
    // rest is never entered.
    let c = compile(OWNER_LAST);
    let r = ride(&c, crossing(Some(rep_start(5))), never_lost);
    assert_eq!((r.reps, r.reason), (5, met(rep_start(5) + 4, 175.0)));
    assert_eq!(r.entered.len(), 9, "rep 5's rest is not started");
    let last = &c.blocks[*r.entered.last().expect("entered")];
    assert_eq!(
        (last.iteration[0], last.path[1]),
        (4, 0),
        "rep 5's work block"
    );
    // Never crossing: ten reps, the final one without its rest (compiled away).
    let r = ride(&c, crossing(None), never_lost);
    assert_eq!(
        (r.reps, r.reason, r.entered.len()),
        (10, EndReason::MaxReached, 19)
    );
}

// ---- The hold and what resets it (§2.4) --------------------------------------------------

#[test]
fn latches_only_on_the_fifth_consecutive_watched_second() {
    let mut ev = evaluator(1, 3);
    let statuses = feed_all(&mut ev, &[work(170.0, 0); 5]);
    assert_eq!(
        statuses,
        [1, 2, 3, 4]
            .map(Status::Running)
            .into_iter()
            .chain([Status::Latched(Latch {
                second: 4,
                hr: 170.0
            })])
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_nan_paused_below_or_rest_second_resets_the_run() {
    for breaker in [
        work(f64::NAN, 0),
        work(f64::INFINITY, 0),
        work(0.0, 0),
        work(169.9, 0),
        Second::Paused,
        rest(180.0, 0),
    ] {
        let mut ev = evaluator(1, 3);
        let mut seconds = vec![work(175.0, 0); 4];
        seconds.push(breaker);
        seconds.extend([work(175.0, 0); 4]);
        let statuses = feed_all(&mut ev, &seconds);
        assert_eq!(statuses[4], Status::Running(0), "{breaker:?} resets");
        assert_eq!(
            ev.status(),
            Status::Running(4),
            "{breaker:?}: 4 + 4 never latch"
        );
        ev.feed(work(175.0, 0));
        assert!(
            matches!(ev.status(), Status::Latched(_)),
            "{breaker:?}: a fresh 5-second run latches"
        );
    }
}

#[test]
fn adjacent_work_blocks_keep_the_run() {
    // `30s 120%, 30s 110%`: two work blocks back to back are one run; the evaluator sees only
    // "work", so 3 s at the end of one and 2 s at the start of the next latch.
    let c = compile("3..10x[hr>=170](3s 120%, 3s 110%, 15s 50%)");
    let r = ride(&c, crossing(Some(0)), never_lost);
    assert_eq!((r.reps, r.reason), (3, met(2 * 21 + 4, 175.0)));
    // But a rest between two work blocks splits them: `4s 120%, 3s 50%, 4s 120%` never holds.
    let c = compile("3..10x[hr>=170](4s 120%, 3s 50%, 4s 120%, 15s 50%)");
    let r = ride(&c, crossing(Some(0)), never_lost);
    assert_eq!((r.reps, r.reason), (10, EndReason::MaxReached));
}

#[test]
fn hr_at_the_trigger_before_min_or_in_rests_never_latches() {
    let mut ev = evaluator(3, 10);
    // Reps 1 and 2 (0-based 0, 1): work, all above the trigger.
    feed_all(&mut ev, &[work(190.0, 0); 30]);
    feed_all(&mut ev, &[work(190.0, 1); 30]);
    assert_eq!(ev.status(), Status::Running(0));
    // Rests of rep 3 on, above the trigger.
    feed_all(&mut ev, &[rest(190.0, 2); 30]);
    assert_eq!(ev.status(), Status::Running(0));
    // The run starts only at rep 3's first work second: a run that began in rep 2 does not
    // carry over.
    let mut ev = evaluator(3, 10);
    feed_all(&mut ev, &[work(190.0, 1); 4]);
    assert_eq!(ev.feed(work(190.0, 2)), Status::Running(1));
}

#[test]
fn latch_is_once_per_instance() {
    let mut ev = evaluator(1, 3);
    feed_all(&mut ev, &[work(180.0, 0); 5]);
    let latched = ev.status();
    feed_all(
        &mut ev,
        &[
            work(f64::NAN, 1),
            Second::Paused,
            rest(100.0, 1),
            work(120.0, 2),
        ],
    );
    assert_eq!(ev.status(), latched, "nothing un-holds it");
    feed_all(&mut ev, &[work(200.0, 2); 10]);
    assert_eq!(ev.status(), latched, "the first latch is kept");
    // A new instance starts unlatched.
    assert_eq!(evaluator(1, 3).status(), Status::Running(0));
}

// ---- Decisions (§2.5) --------------------------------------------------------------------

#[test]
fn latch_in_rep_min_ends_at_min_and_never_past_max() {
    let mut ev = evaluator(3, 10);
    assert_eq!(ev.decide(0, false), Verdict::Continue);
    feed_all(&mut ev, &[work(175.0, 2); 5]);
    assert_eq!(
        ev.decide(1, false),
        Verdict::Continue,
        "before min it continues"
    );
    let latch = Latch {
        second: 4,
        hr: 175.0,
    };
    assert_eq!(
        ev.decide(2, false),
        Verdict::End(EndReason::ConditionMet(latch))
    );
    let fresh = evaluator(3, 10);
    assert_eq!(fresh.decide(8, false), Verdict::Continue);
    assert_eq!(fresh.decide(9, false), Verdict::End(EndReason::MaxReached));
}

#[test]
fn with_last_a_latch_in_rep_min_last_child_counts_one_rep_later() {
    // The last child is a work block: rep 3's decision is taken as it starts (not latched),
    // the latch comes inside it, and rep 4's decision (as its last child would start) ends
    // the set, so rep 4's last child is never started.
    let c = compile("3..10x[hr>=170, !last](15s 50%, 30s 120%)");
    let r = ride(&c, crossing(Some(rep_start(3) + 15)), never_lost);
    assert_eq!((r.reps, r.reason), (4, met(rep_start(3) + 15 + 4, 175.0)));
    assert_eq!(
        r.entered.len(),
        3 * 2 + 1,
        "rep 4's work (last child) is not started"
    );
    // Without `!last` the same latch ends the set at rep 3 (its decision is after its work).
    let c = compile("3..10x[hr>=170](15s 50%, 30s 120%)");
    let r = ride(&c, crossing(Some(rep_start(3) + 15)), never_lost);
    assert_eq!((r.reps, r.entered.len()), (3, 6));
}

#[test]
fn decision_points_of_a_set_with_and_without_last() {
    let c = compile(&format!("5m 50%, {OWNER}, 5m 50%"));
    let p = DecisionPoints::new(&c.ranged_groups[0], &c.blocks);
    assert_eq!(p.span(), 1..21);
    assert_eq!(
        (0..10).map(|k| p.block(k)).collect::<Vec<_>>(),
        (1..11).map(|k| Some(1 + 2 * k)).collect::<Vec<_>>()
    );
    assert_eq!(p.block(10), None);
    let c = compile(&format!("5m 50%, {OWNER_LAST}, 5m 50%"));
    let p = DecisionPoints::new(&c.ranged_groups[0], &c.blocks);
    assert_eq!(p.span(), 1..20);
    // Each rep's rest (its last child) takes its decision; the final rep's is after it.
    let mut want: Vec<_> = (0..9).map(|k| Some(2 + 2 * k)).collect();
    want.push(Some(20));
    assert_eq!((0..10).map(|k| p.block(k)).collect::<Vec<_>>(), want);
    // A move across removed blocks makes every decision in between due, in order.
    assert_eq!(p.due(1, 2), 0..1);
    assert_eq!(p.due(2, 3), 1..1);
    assert_eq!(p.due(3, 9), 1..4);
    assert_eq!(p.due(19, 20), 9..10);
}

#[test]
fn decision_points_per_nested_instance() {
    let c = compile("2x(2..3x[hr>=170](30s 120%, 15s 50%), 4m 40%)");
    assert_eq!(c.ranged_groups.len(), 2);
    let p0 = DecisionPoints::new(&c.ranged_groups[0], &c.blocks);
    let p1 = DecisionPoints::new(&c.ranged_groups[1], &c.blocks);
    assert_eq!((p0.span(), p1.span()), (0..6, 7..13));
    assert_eq!(
        (0..3).map(|k| p1.block(k)).collect::<Vec<_>>(),
        [Some(9), Some(11), Some(13)]
    );
    let b = &c.blocks[3];
    assert!(
        Second::riding(150.0, &c.ranged_groups[1], b).is_none(),
        "outside instance 2"
    );
    assert!(
        Second::riding(150.0, &c.ranged_groups[0], &c.blocks[6]).is_none(),
        "the long rest"
    );
}

// ---- HR loss (§2.5) ----------------------------------------------------------------------

#[test]
fn hr_lost_at_a_decision_point_from_min_on_ends_there() {
    // Strap gone from rep 4's first second: 45 invalid seconds by rep 4's decision.
    let hr = |s: u32| if s >= rep_start(4) { f64::NAN } else { 150.0 };
    let r = ride(&compile(OWNER), hr, never_lost);
    assert_eq!((r.reps, r.reason), (4, EndReason::SignalLost));
    // Lost during rep 2 (before min), still lost at rep 3's decision: ends at min.
    let hr = |s: u32| {
        if s >= rep_start(2) + 20 {
            f64::NAN
        } else {
            150.0
        }
    };
    let r = ride(&compile(OWNER), hr, never_lost);
    assert_eq!((r.reps, r.reason), (3, EndReason::SignalLost));
    // Lost during rep 2, back before rep 3's decision: the set continues.
    let hr = |s: u32| {
        if (rep_start(2)..rep_start(3) + 40).contains(&s) {
            f64::NAN
        } else {
            150.0
        }
    };
    let r = ride(&compile(OWNER), hr, never_lost);
    assert_eq!((r.reps, r.reason), (10, EndReason::MaxReached));
    // The engine's HR-loss state at a decision point counts too.
    let r = ride(&compile(OWNER), crossing(None), |s| s > rep_start(6));
    assert_eq!((r.reps, r.reason), (6, EndReason::SignalLost));
}

#[test]
fn hr_loss_window_is_ten_riding_seconds_without_a_valid_one() {
    let mut loss = HrLoss::default();
    for _ in 0..HR_LOSS_WINDOW_S - 1 {
        loss.push(f64::NAN);
    }
    assert!(!loss.lost(false));
    assert!(loss.lost(true), "the engine's HR-loss state");
    loss.push(0.0);
    assert!(loss.lost(false));
    loss.push(120.0);
    assert!(!loss.lost(false), "one valid second restores it");
    // Paused seconds do not count: 9 NaN, a pause, then the evaluator is not lost yet.
    let mut ev = evaluator(1, 5);
    feed_all(&mut ev, &[rest(f64::NAN, 0); 9]);
    ev.feed(Second::Paused);
    assert!(!ev.hr_lost(false));
    assert_eq!(ev.decide(1, false), Verdict::Continue);
    ev.feed(rest(f64::NAN, 1));
    assert!(ev.hr_lost(false));
    assert_eq!(ev.decide(1, false), Verdict::End(EndReason::SignalLost));
    // Before min, loss does not end the set.
    assert_eq!(evaluator(3, 5).decide(1, true), Verdict::Continue);
}

#[test]
fn hr_lost_before_the_set_counts_at_its_first_decision() {
    // The window is the ride's last 10 riding seconds (#837 ruling): a strap already dead
    // before a set of 6 s reps ends it at rep 1, not after 10 s of the set (rep 2).
    let c = compile("1..5x[hr>=170](6s 120%)");
    let dead = HrLoss::after_invalid(HR_LOSS_WINDOW_S);
    let r = ride_from(&c, dead, |_| f64::NAN, never_lost);
    assert_eq!(
        (r.reps, r.reason, r.entered.len()),
        (1, EndReason::SignalLost, 1)
    );
    // 4 dead seconds before the set + 6 in rep 1 = 10: lost at rep 1 too.
    let r = ride_from(&c, HrLoss::after_invalid(4), |_| f64::NAN, never_lost);
    assert_eq!((r.reps, r.reason), (1, EndReason::SignalLost));
    // 3 + 6 = 9: not yet; rep 2's decision has 15 and ends there.
    let r = ride_from(&c, HrLoss::after_invalid(3), |_| f64::NAN, never_lost);
    assert_eq!((r.reps, r.reason), (2, EndReason::SignalLost));
    // A fresh window (the ride's start) needs 10 seconds of the set itself.
    let r = ride(&c, |_| f64::NAN, never_lost);
    assert_eq!((r.reps, r.reason), (2, EndReason::SignalLost));
}

#[test]
fn hr_loss_saturates_at_the_window() {
    assert_eq!(
        HrLoss::after_invalid(u32::MAX),
        HrLoss::after_invalid(HR_LOSS_WINDOW_S)
    );
    assert_eq!(HrLoss::after_invalid(3).invalid_seconds(), 3);
    let mut loss = HrLoss::default();
    for _ in 0..HR_LOSS_WINDOW_S + 5 {
        loss.push(f64::NAN);
    }
    assert_eq!(loss, HrLoss::after_invalid(HR_LOSS_WINDOW_S));
}

#[test]
fn hr_validity() {
    assert!(hr_valid(60.0));
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -5.0] {
        assert!(!hr_valid(bad), "{bad}");
    }
}

#[test]
fn an_unresolved_or_non_finite_trigger_is_refused() {
    let mut g = group(1, 2);
    g.trigger = Trigger::HrAtLeast {
        bpm: Num::var("hrv"),
    };
    assert!(matches!(
        UntilEvaluator::new(&g, HrLoss::default()),
        Err(CompileError::Resolve(_))
    ));
    g.trigger = Trigger::HrAtLeast {
        bpm: Num::Lit(f64::NAN),
    };
    assert_eq!(
        UntilEvaluator::new(&g, HrLoss::default()),
        Err(CompileError::NonFinite)
    );
}

// ---- Properties (§4.2) -------------------------------------------------------------------

/// A random second of a set `min..max`: HR below, at or above the trigger, or NaN; work or
/// rest; any rep; or paused.
fn second(max: usize) -> impl Strategy<Value = Second> {
    let hr = prop_oneof![
        Just(f64::NAN),
        Just(BPM),
        150.0..169.9_f64,
        170.0..200.0_f64
    ];
    prop_oneof![
        1 => Just(Second::Paused),
        12 => (hr, 0..max, any::<bool>()).prop_map(|(hr, rep, work)| Second::Riding { hr, rep, work }),
    ]
}
fn set() -> impl Strategy<Value = (usize, usize, Vec<Second>)> {
    set_of(120)
}
/// A set `min..max` and fewer than `len` of its seconds.
fn set_of(len: usize) -> impl Strategy<Value = (usize, usize, Vec<Second>)> {
    (1_usize..5, 1_usize..5).prop_flat_map(move |(min, extra)| {
        let max = min + extra;
        (
            Just(min),
            Just(max),
            prop::collection::vec(second(max), 0..len),
        )
    })
}

/// The specification of §2.4, written directly: the first riding second that closes 5
/// consecutive watched, valid seconds at or above the trigger, with nothing else between.
fn spec_latch(min: usize, seconds: &[Second]) -> Option<Latch> {
    let mut run = 0;
    let mut riding = 0_u32;
    for s in seconds {
        match *s {
            Second::Riding { hr, rep, work } => {
                let holds = work && rep + 1 >= min && hr.is_finite() && hr > 0.0 && hr >= BPM;
                run = if holds { run + 1 } else { 0 };
                if run == 5 {
                    return Some(Latch { second: riding, hr });
                }
                riding += 1;
            }
            Second::Paused => run = 0,
        }
    }
    None
}

proptest! {
    #[test]
    fn latch_matches_the_hold_specification((min, max, seconds) in set()) {
        let mut ev = evaluator(min, max);
        feed_all(&mut ev, &seconds);
        let spec = spec_latch(min, &seconds);
        match spec {
            Some(l) => prop_assert_eq!(ev.status(), Status::Latched(l)),
            None => prop_assert!(matches!(ev.status(), Status::Running(n) if n < 5)),
        }
        // Seconds of reps before `min`, and rest seconds, can never latch on their own.
        let mut ev = evaluator(min, max);
        for s in &seconds {
            let unwatched = match *s {
                Second::Riding { hr, rep, work } if !work || rep + 1 < min => Second::Riding { hr, rep, work },
                Second::Riding { hr, rep, .. } => Second::Riding { hr, rep, work: false },
                Second::Paused => Second::Paused,
            };
            ev.feed(unwatched);
        }
        prop_assert_eq!(ev.status(), Status::Running(0));
    }

    #[test]
    fn verdicts_follow_the_decision_rule((min, max, seconds) in set(), rep in 0_usize..8, engine_lost in any::<bool>()) {
        let mut ev = evaluator(min, max);
        feed_all(&mut ev, &seconds);
        let k = rep + 1;
        let v = ev.decide(rep, engine_lost);
        if k >= max {
            prop_assert!(matches!(v, Verdict::End(_)), "never past max");
        }
        if k < min {
            prop_assert_eq!(v, Verdict::Continue, "before min it continues");
        }
        if k >= min {
            if let Status::Latched(l) = ev.status() {
                prop_assert_eq!(v, Verdict::End(EndReason::ConditionMet(l)));
            } else if k < max && ev.hr_lost(engine_lost) {
                prop_assert_eq!(v, Verdict::End(EndReason::SignalLost));
            } else if k < max {
                prop_assert_eq!(v, Verdict::Continue);
            }
        }
    }

    #[test]
    fn seconds_before_the_set_count_as_if_fed(
        // Short sets: a valid second in the set masks what came before it.
        (min, max, seconds) in set_of(12),
        before in prop::collection::vec(prop_oneof![4 => Just(f64::NAN), 1 => 60.0..200.0_f64], 0..30),
    ) {
        // The window handed in at the set's start gives the same verdicts as an evaluator fed
        // those preceding riding seconds itself (as seconds it never watches: nothing before
        // the set can latch), up to the latch's second index.
        let mut prior = HrLoss::default();
        for &hr in &before {
            prior.push(hr);
        }
        let mut handed = UntilEvaluator::new(&group(min, max), prior).expect("literal");
        let mut fed = evaluator(min, max);
        for &hr in &before {
            fed.feed(Second::Riding { hr, rep: 0, work: false });
        }
        feed_all(&mut handed, &seconds);
        feed_all(&mut fed, &seconds);
        let offset = u32::try_from(before.len()).unwrap();
        let shift = |v: Verdict| match v {
            Verdict::End(EndReason::ConditionMet(l)) => {
                Verdict::End(EndReason::ConditionMet(Latch { second: l.second + offset, ..l }))
            }
            other => other,
        };
        prop_assert_eq!(handed.hr_lost(false), fed.hr_lost(false));
        for rep in 0..max {
            for lost in [false, true] {
                prop_assert_eq!(shift(handed.decide(rep, lost)), fed.decide(rep, lost));
            }
        }
    }

    #[test]
    fn replay_gives_the_same_states_and_verdicts((min, max, seconds) in set(), split in 0_usize..120) {
        // Two evaluators fed the same seconds agree at every step, whether fed in one go or
        // resumed from a clone partway: the verdict depends only on the input seconds.
        let mut a = evaluator(min, max);
        let mut b = evaluator(min, max);
        let split = split.min(seconds.len());
        let first: Vec<_> = feed_all(&mut b, &seconds[..split]);
        let mut resumed = b.clone();
        let rest_b = feed_all(&mut resumed, &seconds[split..]);
        let all_a = feed_all(&mut a, &seconds);
        prop_assert_eq!(&all_a[..split], &first[..]);
        prop_assert_eq!(&all_a[split..], &rest_b[..]);
        prop_assert_eq!(&a, &resumed);
        for rep in 0..max {
            for lost in [false, true] {
                prop_assert_eq!(a.decide(rep, lost), resumed.decide(rep, lost));
            }
        }
    }

    #[test]
    fn a_ridden_set_ends_within_its_bounds_on_whole_reps(min in 1_usize..4, extra in 1_usize..4, at in proptest::option::of(0_u32..600), last in any::<bool>()) {
        let max = min + extra;
        let text = format!("5m 50%, {min}..{max}x[hr>=170{}](20s 120%, 10s 50%), 5m 50%", if last { ", !last" } else { "" });
        let c = compile(&text);
        let r = ride(&c, crossing(at), never_lost);
        prop_assert!((min..=max).contains(&r.reps));
        // Whole reps: every rep up to the last is entered in full, except `!last`'s rest.
        let per_rep = 2;
        let want = r.reps * per_rep - usize::from(last);
        prop_assert_eq!(r.entered.len(), want, "{}", text);
        if let EndReason::ConditionMet(l) = r.reason {
            let min = u32::try_from(min).unwrap();
            prop_assert!(l.second >= 30 * (min - 1) + 4, "latched before rep min's work");
        }
    }
}
