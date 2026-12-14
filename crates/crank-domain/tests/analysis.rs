//! ADR-0009 §2.8: the ride analysis against hand-made records ("Domain (pure)", "Gaps and
//! pauses", "Self-paced rule").
use crank_domain::analysis::*;
use crank_domain::athlete::{AthleteSnapshot, Resolved, Source};
use crank_domain::hr_zone::HrZoneModel;
use crank_domain::record::{BlockEnd, ComplianceClass, RecordControl, RecordSecond};
use crank_domain::workout::*;
use proptest::prelude::*;

fn measured(value: f64) -> Resolved {
    Resolved {
        value,
        sd: value * 0.05,
        source: Source::SelfReport,
        estimate_id: Some(1),
    }
}
fn snapshot() -> AthleteSnapshot {
    AthleteSnapshot {
        ftp: Some(measured(250.)),
        cp: Some(measured(260.)),
        w_prime: Some(measured(20_000.)),
        hr_max: Some(measured(190.)),
        lthr: Some(measured(170.)),
        weight: Some(measured(70.)),
        ..AthleteSnapshot::default()
    }
}
/// A riding second at `p` W and `hr` bpm, 90 rpm, 8 m/s, recorded without an ERG target.
fn sec(p: Option<f64>, hr: Option<f64>) -> RecordSecond {
    RecordSecond {
        power: p,
        cadence: Some(90.),
        speed: Some(8.),
        hr,
        workout_s: Some(0.),
        control: Some(RecordControl {
            target_w: None,
            compliance: ComplianceClass::NoTarget,
            adj_rider_pct: 0.,
            adj_coach_pct: 0.,
            block_end: None,
        }),
        ..RecordSecond::default()
    }
}
fn paused() -> RecordSecond {
    RecordSecond {
        power: Some(900.),
        hr: Some(150.),
        ..RecordSecond::default()
    }
}
fn ride(seconds: Vec<RecordSecond>) -> RideInput {
    RideInput {
        seconds,
        record_version: 2,
        blocks: vec![],
        athlete: Some(snapshot()),
        workout_ftp_w: Some(250.),
        kind: RideKind::Free,
    }
}
fn constant(n: usize, p: f64, hr: f64) -> Vec<RecordSecond> {
    vec![sec(Some(p), Some(hr)); n]
}
fn v(m: &Metric<f64>) -> f64 {
    *m.value().unwrap_or_else(|| panic!("invalid: {m:?}"))
}
fn reason<T: std::fmt::Debug>(m: &Metric<T>) -> String {
    match m {
        Metric::Invalid { reason } => reason.clone(),
        Metric::Ok { .. } => panic!("valid: {m:?}"),
    }
}
fn near(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-9 * b.abs().max(1.), "{a} vs {b}");
}

#[test]
fn constant_power_ride() {
    let a = analyse(&ride(constant(3600, 200., 140.)));
    assert_eq!((a.duration_s, a.riding_s, a.moving_s), (3600, 3600, 3600));
    assert_eq!(a.version, ANALYSIS_VERSION);
    near(v(&a.work_kj), 720.);
    near(v(&a.kj_per_kg), 720. / 70.);
    near(v(&a.avg_power_w), 200.);
    near(v(&a.np_w), 200.);
    near(v(&a.intensity_factor), 0.8);
    // 1 h at IF 0.8 is 64 TSS.
    near(v(&a.tss), 64.);
    near(v(&a.variability_index), 1.);
    near(a.distance.value().unwrap().metres, 28_800.);
    // 200 W at FTP 250 is 80 %: Z3 (75–90 %).
    assert_eq!(a.power_zones_s.value().unwrap()[2], 3600);
    assert_eq!(a.category.value(), Some(&RideCategory::Tempo));
    // 140 bpm of LTHR 170 is 82 %: Friel Z2.
    let hz = a.hr_zones.value().unwrap();
    assert_eq!(hz.model, HrZoneModel::Lthr);
    assert_eq!(hz.zones.len(), 1);
    assert_eq!(hz.zones[0].seconds, 3600);
    near(v(&a.hr_avg_bpm), 140.);
    near(v(&a.hr_peak_bpm), 140.);
    near(v(&a.cadence_avg_rpm), 90.);
    near(v(&a.cadence_drift_rpm), 0.);
    near(v(&a.efficiency_factor), 200. / 140.);
    near(v(&a.decoupling_pct), 0.);
    // Below CP: no balance spent, no work above it.
    near(a.wbal.value().unwrap().min_j, 20_000.);
    near(v(&a.kj_above_cp), 0.);
    // Every MMP point up to the ride's length, all self-paced in a free ride.
    assert_eq!(a.mmp.len(), 23);
    assert!(
        a.mmp
            .iter()
            .all(|p| (p.watts - 200.).abs() < 1e-9 && p.self_paced)
    );
    assert_eq!(a.mmp, a.mmp_self_paced);
    let bins = a.histograms.power.value().unwrap();
    assert_eq!((bins[0].lo, bins[0].seconds), (200., 3600));
    // No ERG target: nothing counted.
    assert_eq!(reason(&a.on_target), "no counted ERG seconds");
    // 720 kJ is 10.3 kJ/kg: the 10 kJ/kg checkpoint, whose after-windows all fit except 20 min.
    let d = a.durability.value().unwrap();
    near(v(&d[0].pct), 100.);
    assert!(reason(&d[2].pct).contains("after 10 kJ/kg"));
    assert_eq!(reason(&d[3].pct), "the ride does not reach 20 kJ/kg");
}

#[test]
fn np_and_the_compiled_tss_agree_on_a_ride_that_rides_the_plan_exactly() {
    let step = |id: &str, s: f64, pct: f64| {
        WorkoutNode::Step(StepNode {
            id: id.into(),
            label: None,
            end: StepEnd::Time { s: Num::from(s) },
            target: PowerTarget::PctFtp {
                value: Num::from(pct),
            },
            cadence: None,
        })
    };
    let workout = Workout {
        id: "w".into(),
        name: "w".into(),
        ftp: 280.,
        vars: Vec::new(),
        nodes: vec![
            step("a", 600., 55.),
            step("b", 300., 105.),
            step("c", 180., 50.),
            step("d", 300., 110.),
            step("e", 600., 45.),
        ],
    };
    let compiled = compile_workout(&workout, &CompileOptions::default()).unwrap();
    let mut seconds = Vec::new();
    for (i, block) in compiled.blocks.iter().enumerate() {
        let n = block.dur_s.round();
        let mut k = 0.;
        while k < n {
            let p = block.power_from + (block.power_to - block.power_from) * ((k + 0.5) / n);
            seconds.push(RecordSecond {
                block: Some(u32::try_from(i).unwrap()),
                ..sec(Some(p), Some(150.))
            });
            k += 1.;
        }
    }
    let mut input = ride(seconds);
    input.athlete = None;
    input.workout_ftp_w = Some(280.);
    input.blocks = compiled.blocks.clone();
    input.kind = RideKind::Workout;
    let a = analyse(&input);
    assert!(
        (v(&a.tss) - compiled.tss).abs() < 0.05,
        "{:?} vs {}",
        a.tss,
        compiled.tss
    );
    assert!((v(&a.intensity_factor) - compiled.intensity_factor).abs() < 5e-4);
    assert_eq!(*a.power_zones_s.value().unwrap(), compiled.time_in_zone_s);
    // Two hard work blocks of 5 min over 10 min of work-phase seconds: 105 % and 110 % are Z5
    // (105–120 %), the highest zone over 25 %.
    assert_eq!(a.category.value(), Some(&RideCategory::Vo2));
    // Without a snapshot: no W′bal, no HR zones, no kJ/kg.
    assert!(reason(&a.wbal).contains("no athlete snapshot"));
    assert!(reason(&a.hr_zones).contains("no athlete snapshot"));
    assert!(reason(&a.kj_per_kg).contains("no athlete snapshot"));
    // Intervals follow the compiled blocks.
    assert_eq!(a.intervals.len(), 5);
    assert_eq!(a.intervals[1].node_id, "b");
    assert_eq!(a.intervals[1].riding_s, 300);
    near(a.intervals[1].stats.avg_power_w.unwrap(), 294.);
}

fn brute_mmp(p: &[f64], d: usize) -> Option<f64> {
    let len = f64::from(u32::try_from(d).expect("a short duration"));
    (0..=p.len().checked_sub(d)?)
        .filter(|&s| p[s..s + d].iter().all(|v| v.is_finite()))
        .map(|s| p[s..s + d].iter().sum::<f64>() / len)
        .fold(None, |b: Option<f64>, m| Some(b.map_or(m, |b| b.max(m))))
}

proptest! {
    #[test]
    fn mmp_equals_the_brute_force_reference(
        cells in prop::collection::vec(prop_oneof![
            8 => (0_u16..1500).prop_map(|p| Some(f64::from(p))),
            1 => Just(None),
            1 => Just(Some(-1.0)),
        ], 1..400)
    ) {
        // -1 marks a paused second: never in a window.
        let seconds: Vec<RecordSecond> = cells
            .iter()
            .map(|c| match c {
                Some(p) if *p < 0. => paused(),
                p => sec(*p, None),
            })
            .collect();
        let trace: Vec<f64> = cells
            .iter()
            .map(|c| c.filter(|p| *p >= 0.).unwrap_or(f64::NAN))
            .collect();
        let a = analyse(&ride(seconds));
        for d in MMP_DURATIONS_S {
            let got = a.mmp.iter().find(|p| p.duration_s == d).map(|p| p.watts);
            prop_assert_eq!(got, brute_mmp(&trace, usize::try_from(d).unwrap()), "d = {}", d);
        }
    }
}

#[test]
fn cp_fit_recovers_cp_and_w_prime_and_refuses_what_it_cannot_fit() {
    let (cp, wp) = (280., 18_000.);
    let noise = [3., -2., 1.5, -3.5, 2., -1., 0.5];
    let points: Vec<CpPoint> = [120., 180., 300., 420., 600., 720., 900.]
        .iter()
        .zip(noise)
        .map(|(&t, e)| CpPoint {
            duration_s: t,
            watts: cp + wp / t + e,
        })
        .collect();
    let f = cp_fit(&points).unwrap();
    assert_eq!(f.n, 7);
    assert!((f.cp_w - cp).abs() < 2. * f.cp_se_w + 1., "{f:?}");
    assert!(
        (f.w_prime_j - wp).abs() < 2. * f.w_prime_se_j + 300.,
        "{f:?}"
    );
    assert!(f.cp_se_w > 0. && f.w_prime_se_j > 0.);
    // Exact model points: no residual.
    let exact: Vec<CpPoint> = [120., 300., 600.]
        .iter()
        .map(|&t| CpPoint {
            duration_s: t,
            watts: cp + wp / t,
        })
        .collect();
    let f = cp_fit(&exact).unwrap();
    near(f.cp_w, cp);
    near(f.w_prime_j, wp);
    assert_eq!(cp_fit(&exact[..2]), Err(CpFitError::TooFewPoints));
    let short: Vec<CpPoint> = exact
        .iter()
        .map(|p| CpPoint {
            duration_s: p.duration_s / 2.,
            ..*p
        })
        .collect();
    assert_eq!(cp_fit(&short), Err(CpFitError::ShortSpan));
    let late: Vec<CpPoint> = exact
        .iter()
        .map(|p| CpPoint {
            duration_s: p.duration_s * 2.,
            ..*p
        })
        .collect();
    assert_eq!(cp_fit(&late), Err(CpFitError::ShortSpan));
    let mut bad = exact.clone();
    bad[1].watts = f64::NAN;
    assert_eq!(cp_fit(&bad), Err(CpFitError::Invalid));
}

#[test]
fn load_trend_uses_the_exact_decay() {
    let t = load_trend(&[100., 0., 50.]);
    let (c, a) = (1. - (-1f64 / 42.).exp(), 1. - (-1f64 / 7.).exp());
    near(t[0].ctl, 100. * c);
    near(t[0].atl, 100. * a);
    near(t[0].tsb, 0.);
    near(t[1].ctl, 100. * c * (1. - c));
    near(t[1].tsb, 100. * c - 100. * a);
    near(t[2].ctl, t[1].ctl + (50. - t[1].ctl) * c);
}

#[test]
fn a_nan_tss_never_spreads_through_the_load_trend() {
    let t = load_trend(&[100., f64::NAN, f64::INFINITY, 50.]);
    let zero = load_trend(&[100., 0., 0., 50.]);
    assert_eq!(t, zero);
    assert!(
        t.iter()
            .all(|d| d.ctl.is_finite() && d.atl.is_finite() && d.tsb.is_finite())
    );
}

// ---- Non-finite values are never Ok (#769 review) ----

/// Every `Ok` number of an analysis is finite, so its JSON decodes back (JSON has no NaN).
fn round_trips(a: &RideAnalysis) {
    let json = serde_json::to_string(a).expect("an analysis serializes");
    assert!(
        !json.contains("null,\"coverage\"") && !json.contains("\"value\":null"),
        "{json}"
    );
    let back: RideAnalysis = serde_json::from_str(&json).expect("a stored analysis decodes");
    assert_eq!(&back, a);
}

#[test]
fn an_all_zero_ride_has_no_nan_metric() {
    // A minute and more of coasting: power 0 W, no pedalling, HR present.
    let mut s = constant(2400, 0., 120.);
    for x in &mut s {
        x.cadence = Some(0.);
    }
    let a = analyse(&ride(s));
    round_trips(&a);
    near(v(&a.avg_power_w), 0.);
    near(v(&a.np_w), 0.);
    assert_eq!(reason(&a.variability_index), "average power is 0 W");
    assert_eq!(
        reason(&a.efficiency_factor),
        "average power over the steady part is 0 W"
    );
    assert_eq!(
        reason(&a.decoupling_pct),
        "average power over the steady part is 0 W"
    );
    assert_eq!(reason(&a.cadence_avg_rpm), "no pedalling");
    assert_eq!(a.moving_s, 0);
    let d = a.durability.value().unwrap();
    // 0 kJ never reaches a checkpoint.
    assert!(d.iter().all(|p| matches!(p.pct, Metric::Invalid { .. })));
}

#[test]
fn a_coasting_free_block_has_no_nan_metric() {
    // Hard work, then 25 min of coasting in a free block: the self-paced best is 0 W, so the
    // durability ratio would be x / 0.
    let mut s: Vec<RecordSecond> = (0..1800).map(|_| erg(300., Some(300.))).collect();
    s.extend(constant(1500, 0., 110.));
    let mut input = ride(s);
    input.athlete = Some(AthleteSnapshot {
        weight: Some(measured(50.)),
        ..snapshot()
    });
    let a = analyse(&input);
    round_trips(&a);
    let d = a.durability.value().unwrap();
    assert_eq!(reason(&d[0].pct), "the ride's self-paced best 1:00 is 0 W");
    assert!(a.mmp_self_paced.iter().all(|p| p.watts.abs() < 1e-9));
}

#[test]
fn a_version_2_second_without_control_is_not_self_paced() {
    let mut s = constant(120, 200., 140.);
    for x in &mut s[60..] {
        x.control = None;
    }
    let mask = self_paced(&ride(s));
    assert!(mask[..60].iter().all(|m| *m) && mask[60..].iter().all(|m| !*m));
}

// ---- Gaps and pauses (§2.3.1.1) ----

#[test]
fn a_10_s_dropout_inside_an_np_window_never_joins_the_trace() {
    let mut s = constant(300, 150., 140.);
    s[100..110].fill(sec(None, Some(140.)));
    for x in &mut s[110..] {
        x.power = Some(350.);
    }
    let a = analyse(&ride(s.clone()));
    let trace: Vec<Option<f64>> = s.iter().map(|x| x.power).collect();
    let reference = run_wise_np(&trace).unwrap().unwrap();
    let joined: Vec<f64> = trace.iter().flatten().copied().collect();
    near(v(&a.np_w), reference);
    assert!((v(&a.np_w) - normalized_power(&joined).unwrap()).abs() > 1.);
    // Same reference written out: two runs, 71 and 161 windows of constant power.
    let expect = ((71. * 150f64.powi(4) + 161. * 350f64.powi(4)) / 232.).powf(0.25);
    near(v(&a.np_w), expect);
}

#[test]
fn a_20_s_run_between_two_gaps_counts_for_average_and_work_not_np() {
    let mut s = constant(120, 200., 140.);
    s.extend(vec![sec(None, Some(140.)); 5]);
    s.extend(constant(20, 600., 140.));
    s.extend(vec![sec(None, Some(140.)); 5]);
    s.extend(constant(120, 200., 140.));
    let a = analyse(&ride(s));
    near(v(&a.np_w), 200.);
    near(v(&a.avg_power_w), (240. * 200. + 20. * 600.) / 260.);
    near(v(&a.work_kj), (240. * 200. + 20. * 600.) / 1000.);
    // MMP windows do not cross the gaps either: the 30 s best is 200 W (the 20 s run is short).
    let p30 = a.mmp.iter().find(|p| p.duration_s == 30).unwrap();
    near(p30.watts, 200.);
    let p20 = a.mmp.iter().find(|p| p.duration_s == 20).unwrap();
    near(p20.watts, 600.);
}

#[test]
fn power_below_its_coverage_invalidates_power_metrics_only() {
    let mut s = constant(1000, 200., 140.);
    for x in &mut s[..501] {
        x.power = None;
    }
    let a = analyse(&ride(s));
    for m in [
        &a.avg_power_w,
        &a.np_w,
        &a.intensity_factor,
        &a.tss,
        &a.kj_above_cp,
    ] {
        assert_eq!(reason(m), "power for 8:19 of 16:40");
    }
    assert!(matches!(a.category, Metric::Invalid { .. }));
    near(v(&a.work_kj), 499. * 0.2);
    near(v(&a.hr_avg_bpm), 140.);
    // Under 60 s of power is below it too, whatever the share.
    let a = analyse(&ride(constant(59, 200., 140.)));
    assert_eq!(reason(&a.avg_power_w), "power for 0:59 of 0:59");
}

#[test]
fn hr_loss_for_half_the_ride() {
    let full = analyse(&ride(constant(1200, 220., 150.)));
    let mut s = constant(1200, 220., 150.);
    for x in &mut s[600..] {
        x.hr = None;
    }
    let half = analyse(&ride(s.clone()));
    assert_eq!(reason(&half.hr_avg_bpm), "HR for 10:00 of 20:00");
    assert!(matches!(half.hr_zones, Metric::Invalid { .. }));
    // Every power metric unchanged.
    assert_eq!(
        (
            &half.np_w,
            &half.tss,
            &half.mmp,
            &half.power_zones_s,
            &half.wbal
        ),
        (
            &full.np_w,
            &full.tss,
            &full.mmp,
            &full.power_zones_s,
            &full.wbal
        )
    );
    // At 60 % coverage the HR metrics are valid again, with their coverage.
    for x in &mut s[600..720] {
        x.hr = Some(150.);
    }
    let a = analyse(&ride(s));
    assert_eq!(
        a.hr_avg_bpm,
        Metric::Ok {
            value: 150.,
            coverage: 0.6
        }
    );
}

#[test]
fn speed_gaps_are_excluded_from_distance_and_nothing_else() {
    let base = analyse(&ride(constant(600, 200., 140.)));
    let mut s = constant(600, 200., 140.);
    for i in (0..600).step_by(50) {
        s[i].speed = None;
    }
    let a = analyse(&ride(s));
    let d = a.distance.value().unwrap();
    near(d.metres, 588. * 8.);
    assert_eq!(d.excluded_s, 12);
    let mut a2 = a.clone();
    a2.distance = base.distance.clone();
    assert_eq!(a2, base);
}

#[test]
fn a_ride_with_no_power_at_all() {
    let a = analyse(&ride(vec![sec(None, Some(130.)); 900]));
    assert_eq!(reason(&a.work_kj), "no power");
    assert_eq!(reason(&a.np_w), "power for 0:00 of 15:00");
    assert!(a.mmp.is_empty() && a.mmp_self_paced.is_empty());
    assert_eq!(reason(&a.histograms.power), "no power");
    assert_eq!(a.moving_s, 900); // cadence
    near(v(&a.hr_avg_bpm), 130.);
}

#[test]
fn paused_seconds_count_in_duration_only() {
    let mut s = constant(1800, 200., 140.);
    s.splice(900..900, vec![paused(); 300]);
    let a = analyse(&ride(s));
    let b = analyse(&ride(constant(1800, 200., 140.)));
    assert_eq!((a.duration_s, a.riding_s), (2100, 1800));
    // TSS's s and every window exclude them: 900 W paused seconds change nothing.
    assert_eq!(
        (&a.tss, &a.np_w, &a.avg_power_w, &a.work_kj),
        (&b.tss, &b.np_w, &b.avg_power_w, &b.work_kj)
    );
    assert_eq!(a.hr_peak_bpm, b.hr_peak_bpm);
    let p = |a: &RideAnalysis, d| a.mmp.iter().find(|p| p.duration_s == d).map(|p| p.watts);
    assert_eq!(p(&a, 1), Some(200.));
    // No window spans the pause: the longest that fits is 900 s on either side.
    assert_eq!(p(&a, 900), Some(200.));
    assert_eq!(p(&a, 1200), None);
}

#[test]
fn w_prime_balance_is_held_across_a_gap() {
    // 60 s at CP + 100 W spends 6 kJ, a 30 s gap holds it, 60 s more spends 6 kJ more.
    let mut s = constant(60, 360., 150.);
    s.extend(vec![sec(None, Some(150.)); 30]);
    s.extend(constant(60, 360., 150.));
    s.extend(constant(600, 100., 120.));
    let a = analyse(&ride(s));
    let w = a.wbal.value().unwrap();
    near(w.min_j, 20_000. - 12_000.);
    assert_eq!((w.at_s, w.gaps_spanned), (149, 1));
    near(v(&a.kj_above_cp), 12.);
}

#[test]
fn a_metric_whose_function_errors_is_invalid_and_the_rest_is_ok() {
    // A power whose fourth power overflows: NP's domain function errors.
    let mut s = constant(600, 200., 140.);
    s[300].power = Some(1e80);
    let a = analyse(&ride(s));
    assert!(
        reason(&a.np_w).starts_with("normalized power:"),
        "{:?}",
        a.np_w
    );
    assert!(matches!(a.intensity_factor, Metric::Invalid { .. }));
    assert!(matches!(a.tss, Metric::Invalid { .. }));
    assert!(a.avg_power_w.value().is_some() && a.hr_avg_bpm.value().is_some());
    assert!(!a.mmp.is_empty());
}

// ---- Self-paced rule (§2.3.2) ----

fn erg(p: f64, target: Option<f64>) -> RecordSecond {
    RecordSecond {
        control: Some(RecordControl {
            target_w: target,
            compliance: target.map_or(ComplianceClass::NoTarget, |t| {
                ComplianceClass::of_power(Some(p), t)
            }),
            adj_rider_pct: 0.,
            adj_coach_pct: 0.,
            block_end: None,
        }),
        ..sec(Some(p), Some(140.))
    }
}

#[test]
fn self_paced_rule_by_record_version() {
    // A version-1 ERG ride: no self-paced point.
    let mut v1 = ride(constant(600, 250., 150.));
    v1.record_version = 1;
    v1.kind = RideKind::Workout;
    let a = analyse(&v1);
    assert_eq!(a.self_paced_s, 0);
    assert!(a.mmp.iter().all(|p| !p.self_paced) && a.mmp_self_paced.is_empty());
    assert_eq!(reason(&a.on_target), "not recorded");
    // A version-1 free ride: all.
    v1.kind = RideKind::Free;
    let a = analyse(&v1);
    assert_eq!(a.self_paced_s, 600);
    assert!(a.mmp.iter().all(|p| p.self_paced));
    // A version-2 ride: exactly its riding seconds without a target. The ERG part is harder, so
    // the overall curve's best is ERG and the self-paced curve keeps the self-paced effort.
    let mut s: Vec<RecordSecond> = (0..300).map(|_| erg(300., Some(300.))).collect();
    s.extend((0..300).map(|_| erg(280., None)));
    s.push(paused());
    let input = ride(s);
    let mask = self_paced(&input);
    assert_eq!(mask.iter().filter(|m| **m).count(), 300);
    assert!(mask[300..600].iter().all(|m| *m) && !mask[600]);
    let a = analyse(&input);
    let best = |c: &[MmpPoint], d| c.iter().find(|p| p.duration_s == d).cloned().unwrap();
    assert_eq!(
        (best(&a.mmp, 60).watts, best(&a.mmp, 60).self_paced),
        (300., false)
    );
    assert_eq!(
        (
            best(&a.mmp_self_paced, 60).watts,
            best(&a.mmp_self_paced, 60).start_s
        ),
        (280., 300)
    );
    assert!(!best(&a.mmp, 600).self_paced);
    assert!(
        a.mmp_self_paced
            .iter()
            .all(|p| p.duration_s <= 300 && p.self_paced)
    );
    near(v(&a.on_target), 1.);
}

// ---- Validity rules, each on its own ----

#[test]
fn each_validity_rule() {
    // FTP: none in the snapshot nor the workout.
    let mut i = ride(constant(600, 200., 140.));
    i.athlete = Some(AthleteSnapshot {
        ftp: None,
        ..snapshot()
    });
    i.workout_ftp_w = None;
    let a = analyse(&i);
    for m in [&a.intensity_factor, &a.tss] {
        assert_eq!(reason(m), "no FTP");
    }
    assert_eq!(reason(&a.power_zones_s), "no FTP");
    assert_eq!(reason(&a.category), "no FTP");
    // Weight.
    i.athlete = Some(AthleteSnapshot {
        weight: None,
        ..snapshot()
    });
    let a = analyse(&i);
    assert_eq!(reason(&a.kj_per_kg), "no weight");
    assert_eq!(reason(&a.durability), "no weight");
    // HR zones from a prior HR max only: none (decision 5); HR max alone gives five zones.
    let prior = Resolved {
        source: Source::Prior,
        estimate_id: None,
        ..measured(190.)
    };
    i.athlete = Some(AthleteSnapshot {
        lthr: None,
        hr_max: Some(prior),
        ..snapshot()
    });
    assert_eq!(reason(&analyse(&i).hr_zones), "no measured LTHR or HR max");
    i.athlete = Some(AthleteSnapshot {
        lthr: None,
        ..snapshot()
    });
    assert_eq!(
        analyse(&i).hr_zones.value().unwrap().model,
        HrZoneModel::HrMax
    );
    // CP for W′bal and kJ above CP.
    i.athlete = Some(AthleteSnapshot {
        cp: None,
        ..snapshot()
    });
    let a = analyse(&i);
    assert_eq!(
        (reason(&a.wbal), reason(&a.kj_above_cp)),
        ("no CP".into(), "no CP".into())
    );
    // An assessment is a test, whatever its zones.
    i.athlete = Some(snapshot());
    i.kind = RideKind::Assessment;
    assert_eq!(analyse(&i).category.value(), Some(&RideCategory::Test));
    // No zone holding 25 %: no category, with the reason (owner ruling, #718 round 2).
    let mut s = Vec::new();
    for p in [100., 160., 200., 240., 280.] {
        s.extend(constant(200, p, 140.));
    }
    let a = analyse(&ride(s));
    assert_eq!(
        reason(&a.category),
        "no power zone holds 25 % of the seconds"
    );
    // The highest zone over the share wins, not the one with most seconds.
    let mut s = constant(700, 150., 140.);
    s.extend(constant(300, 330., 160.));
    assert_eq!(
        analyse(&ride(s)).category.value(),
        Some(&RideCategory::Anaerobic)
    );
}

#[test]
fn steady_part_rules() {
    // Too short: 29 min of riding is 19 min after the first 10.
    let a = analyse(&ride(constant(29 * 60, 200., 140.)));
    assert_eq!(
        reason(&a.decoupling_pct),
        "steady part 19:00 of the 20:00 it needs after the first 10:00"
    );
    assert_eq!(a.efficiency_factor, a.decoupling_pct.clone());
    assert!(matches!(a.cadence_drift_rpm, Metric::Invalid { .. }));
    // Not steady: alternating 2 min at 100 and 300 W.
    let s: Vec<RecordSecond> = (0..2400)
        .map(|i| sec(Some(if i / 120 % 2 == 0 { 100. } else { 300. }), Some(140.)))
        .collect();
    assert!(reason(&analyse(&ride(s)).decoupling_pct).starts_with("not steady: VI"));
    // HR under 90 % of the steady part.
    let mut s = constant(2400, 200., 140.);
    for x in &mut s[2200..] {
        x.hr = None;
    }
    assert_eq!(
        reason(&analyse(&ride(s)).decoupling_pct),
        "HR for 26:40 of the steady part's 30:00"
    );
    // HR drifting up at the same power: positive decoupling, cadence drift by half.
    let s: Vec<RecordSecond> = (0..2400)
        .map(|i| {
            let mut x = sec(Some(200.), Some(if i < 1500 { 140. } else { 150. }));
            x.cadence = Some(if i < 1500 { 90. } else { 86. });
            x
        })
        .collect();
    let a = analyse(&ride(s));
    near(
        v(&a.decoupling_pct),
        (200. / 140. - 200. / 150.) / (200. / 140.) * 100.,
    );
    near(v(&a.cadence_drift_rpm), -4.);
}

#[test]
fn intervals_per_block_with_pauses_on_target_and_end() {
    let block = |id: &str, w: f64| FlatBlock {
        path: vec![0],
        iteration: vec![],
        node_id: id.into(),
        start_s: 0.,
        dur_s: 60.,
        power_from: w,
        power_to: w,
        phase: Phase::Work,
        dur_range_s: None,
        pinned_from: false,
        pinned_to: false,
        ranged: None,
    };
    let mut s: Vec<RecordSecond> = (0..60)
        .map(|i| RecordSecond {
            block: Some(0),
            ..erg(if i < 45 { 200. } else { 150. }, Some(200.))
        })
        .collect();
    s.push(RecordSecond {
        control: Some(RecordControl {
            target_w: None,
            compliance: ComplianceClass::Paused,
            adj_rider_pct: 0.,
            adj_coach_pct: 0.,
            block_end: None,
        }),
        ..paused()
    });
    if let Some(c) = s[59].control.as_mut() {
        c.block_end = Some(BlockEnd::Skipped);
    }
    s.extend((0..30).map(|_| RecordSecond {
        block: Some(2),
        ..erg(250., None)
    }));
    let mut input = ride(s);
    input.blocks = vec![block("a", 200.), block("b", 300.), block("c", 250.)];
    let a = analyse(&input);
    let [first, skipped, last] = &a.intervals[..] else {
        panic!("{:?}", a.intervals)
    };
    assert_eq!(
        (first.start_s, first.riding_s, first.stats.paused_s),
        (Some(0), 60, 1)
    );
    assert_eq!(first.end, Some(BlockEnd::Skipped));
    near(v(&first.on_target), 0.75);
    assert_eq!((skipped.start_s, skipped.riding_s), (None, 0));
    assert_eq!(
        (last.start_s, last.riding_s, &last.node_id),
        (Some(61), 30, &"c".to_owned())
    );
    assert_eq!(reason(&last.on_target), "no counted ERG seconds");
    near(v(&a.on_target), 0.75);
}

/// The cost of `analyse` on a 4 h ride (it runs in `finish` on the engine task, #769 review).
/// Run with `cargo nextest run -p crank-domain --release --run-ignored only analyse_a_4_h_ride`.
#[test]
#[ignore = "a timing measurement, not a check: run it by hand"]
fn analyse_a_4_h_ride() {
    let s: Vec<RecordSecond> = (0..4 * 3600)
        .map(|i| {
            let p = f64::from(150 + (i * 37) % 200);
            if i % 997 < 5 {
                sec(None, Some(140.))
            } else {
                erg(p, (i % 1800 < 900).then_some(200.))
            }
        })
        .collect();
    let mut input = ride(s);
    input.athlete = Some(AthleteSnapshot {
        weight: Some(measured(40.)),
        ..snapshot()
    });
    let start = std::time::Instant::now();
    let runs = 10;
    for _ in 0..runs {
        std::hint::black_box(analyse(std::hint::black_box(&input)));
    }
    println!("analyse, 4 h ride: {:?} per call", start.elapsed() / runs);
}
