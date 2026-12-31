//! `ride_series` through the facade over a real store (ADR-0009 §2.4.2): a stored ride's
//! series equals its record at one bucket per second, gaps stay gaps, the workout axis leaves
//! pauses out, a long ride stays within 2 000 buckets, and every refusal is typed.
use super::tests::{fake, open};
use super::*;
use crate::dto::{MetricSeries, SeriesAbsence, SeriesBucket};
use crank_domain::record::ComplianceClass;
use crank_engine::{METRICS, RideFinish, RideRecorder, SecondControl, SecondRow};

/// Record a closed ride of `rows` into the core's store (an executor that never runs).
fn record(core: &Core, id: &str, rows: &[SecondRow]) {
    let store = core.0.store.clone();
    let quiet = analysis::Owner::new(store.clone());
    let mut r = StoreRecorder::new(
        store,
        RideMeta {
            id: id.into(),
            workout: Workout {
                id: "w".into(),
                name: "w".into(),
                ftp: 250.,
                vars: Vec::new(),
                nodes: vec![],
            },
            compiled: CompiledWorkout {
                blocks: vec![],
                total_s: 0.,
                total_range_s: [0., 0.],
                tss: 0.,
                intensity_factor: 0.,
                time_in_zone_s: [0; 7],
                issues: vec![],
                tss_range: None,
                ranged_groups: Vec::new(),
            },
            athlete: AthleteSnapshot::default(),
            trainer_device_id: None,
            hr_device_id: None,
            telemetry_source: "test",
        },
        Executor::clone(&quiet),
    );
    r.start(&METRICS).unwrap();
    for (i, row) in rows.iter().enumerate() {
        r.append_second(u32::try_from(i).unwrap(), row).unwrap();
    }
    r.finish(RideFinish::Completed).unwrap();
}

/// Riding second `s` at workout position `w`: power and target vary with `s`, HR `hr`.
fn riding(s: u32, w: f32, hr: Option<f32>) -> SecondRow {
    #[expect(clippy::cast_precision_loss, reason = "test seconds")]
    let p = 150. + (s % 37) as f32 * 3.25;
    SecondRow {
        power: Some(p),
        cadence: Some(90.),
        speed: Some(9.5),
        hr,
        workout_s: Some(w),
        block: Some(0),
        control: Some(SecondControl {
            target_w: Some(200.),
            compliance: ComplianceClass::NoTarget,
            adj_rider_pct: 0.,
            adj_coach_pct: 0.,
            block_end: None,
        }),
    }
}
/// A paused second: no position, no data.
fn paused() -> SecondRow {
    SecondRow {
        control: Some(SecondControl {
            target_w: None,
            compliance: ComplianceClass::Paused,
            adj_rider_pct: 0.,
            adj_coach_pct: 0.,
            block_end: None,
        }),
        ..SecondRow::default()
    }
}
/// `n` riding seconds, workout time = session time, HR `hr`.
fn steady(n: u32, hr: Option<f32>) -> Vec<SecondRow> {
    (0..n)
        .map(|s| {
            #[expect(clippy::cast_precision_loss, reason = "test seconds")]
            let w = (s + 1) as f32;
            riding(s, w, hr)
        })
        .collect()
}

fn core() -> (tempfile::TempDir, Core) {
    let dir = tempfile::tempdir().unwrap();
    let core = open(dir.path(), &fake(vec![], false));
    (dir, core)
}

fn buckets(m: &MetricSeries) -> &[Option<SeriesBucket>] {
    m.buckets.as_deref().expect("a recorded series")
}
/// A one-second bucket of `v`, as the record holds it.
fn one(v: Option<f32>) -> Option<SeriesBucket> {
    v.map(|v| SeriesBucket {
        min: v,
        max: v,
        mean: v,
        n: 1,
        missing: 0,
    })
}

use RecordMetric::{AdjRiderPct, Cadence, Hr, Power, TargetW};

/// §2.4.2 and #599's acceptance: at one bucket per second the vertices are the record itself;
/// a gap (no HR for 10 s, a 20 s pause) stays a `null` bucket on session time.
#[tokio::test]
async fn a_stored_ride_round_trips_at_one_bucket_per_second() {
    let (_dir, core) = core();
    let mut rows = steady(120, Some(140.));
    for r in &mut rows[30..40] {
        r.hr = None;
    }
    rows.splice(60..60, std::iter::repeat_n(paused(), 20));
    record(&core, "r", &rows);

    let s = core
        .ride_series(
            "r".into(),
            vec![Power, Hr, Cadence, TargetW],
            SeriesAxis::Session,
            0.,
            None,
            2_000,
        )
        .await
        .unwrap();
    assert_eq!(
        (s.from_s, s.to_s, s.bucket_s, s.last_bucket_s),
        (0., 140., 1., 1.)
    );
    let metrics: Vec<RecordMetric> = s.series.iter().map(|m| m.metric).collect();
    assert_eq!(metrics, [Power, Hr, Cadence, TargetW], "in the order asked");
    let want =
        |f: fn(&SecondRow) -> Option<f32>| rows.iter().map(|r| one(f(r))).collect::<Vec<_>>();
    assert_eq!(buckets(&s.series[0]), want(|r| r.power));
    assert_eq!(buckets(&s.series[1]), want(|r| r.hr));
    assert_eq!(buckets(&s.series[2]), want(|r| r.cadence));
    assert_eq!(
        buckets(&s.series[3]),
        want(|r| r.control.and_then(|c| c.target_w))
    );
    assert!(buckets(&s.series[1])[30..40].iter().all(Option::is_none));
    assert!(buckets(&s.series[0])[60..80].iter().all(Option::is_none));
}

/// §2.4.1/§2.4.2 `axis: workout`: the pause has no workout position, so the blocks after it do
/// not shift; a window reads only its own span.
#[tokio::test]
#[expect(clippy::float_cmp, reason = "whole seconds, exact in f64")]
async fn the_workout_axis_leaves_the_pause_out() {
    let (_dir, core) = core();
    let mut rows = steady(120, Some(140.));
    rows.splice(60..60, std::iter::repeat_n(paused(), 20));
    record(&core, "r", &rows);
    let s = core
        .ride_series(
            "r".into(),
            vec![Power],
            SeriesAxis::Workout,
            0.,
            None,
            2_000,
        )
        .await
        .unwrap();
    assert_eq!(s.to_s, 120.);
    let riding: Vec<_> = rows
        .iter()
        .filter(|r| r.workout_s.is_some())
        .map(|r| one(r.power))
        .collect();
    assert_eq!(buckets(&s.series[0]), riding);

    let window = core
        .ride_series(
            "r".into(),
            vec![Power],
            SeriesAxis::Workout,
            100.,
            Some(110.),
            2_000,
        )
        .await
        .unwrap();
    assert_eq!(buckets(&window.series[0]), &riding[100..110]);
}

/// §2.4.2, DESIGN §18.7 rule 17 on workout time: a 3 s power dropout inside a 4 s bucket keeps
/// its positions and counts as `missing`, so the bucket is a gap.
#[tokio::test]
async fn a_dropout_inside_a_workout_bucket_is_a_gap() {
    let (_dir, core) = core();
    let mut rows = steady(40, Some(140.));
    for r in &mut rows[21..24] {
        r.power = None;
    }
    record(&core, "r", &rows);
    let s = core
        .ride_series("r".into(), vec![Power], SeriesAxis::Workout, 0., None, 10)
        .await
        .unwrap();
    assert_eq!((s.bucket_s, s.last_bucket_s), (4., 4.));
    let counts: Vec<(u32, u32)> = buckets(&s.series[0])
        .iter()
        .map(|b| b.map(|b| (b.n, b.missing)).unwrap())
        .collect();
    let mut want = [(4, 0); 10];
    want[5] = (1, 3);
    assert_eq!(
        counts, want,
        "(20, 24] holds one second with data and three without"
    );
}

/// The architect's worked example (#721 review, 2026-12-31) through a stored ride: on workout
/// time the bucket (8, 12] holds the seconds ending at 9, 10, 10.5 (cut by a pause), 10.75 and
/// 11.75, the last without power. n = 4 = the width, yet the bucket is a gap: `missing` = 1.
#[tokio::test]
async fn a_dropout_in_a_full_workout_bucket_is_a_gap() {
    let (_dir, core) = core();
    let mut rows: Vec<SecondRow> = (0..10_u32)
        .map(|s| {
            #[expect(clippy::cast_precision_loss, reason = "test seconds")]
            let w = (s + 1) as f32;
            riding(s, w, None)
        })
        .collect();
    rows.push(riding(10, 10.5, None));
    rows.push(paused());
    rows.push(riding(12, 10.75, None));
    let mut dropped = riding(13, 11.75, None);
    dropped.power = None;
    rows.push(dropped);
    rows.push(riding(14, 12.75, None));
    record(&core, "r", &rows);
    let s = core
        .ride_series(
            "r".into(),
            vec![Power],
            SeriesAxis::Workout,
            8.,
            Some(12.),
            1,
        )
        .await
        .unwrap();
    assert_eq!((s.bucket_s, s.last_bucket_s), (4., 4.));
    let b = buckets(&s.series[0])[0].expect("data in the bucket");
    assert_eq!((b.n, b.missing), (4, 1));
}

/// §2.4.2's bound: a 5 h ride is 2 000 buckets of 9 s, a 6 h ride 1 964 of 11 s (the last 7 s); every second is
/// counted once and the reply stays small.
#[tokio::test]
async fn a_long_ride_stays_within_two_thousand_buckets() {
    let (_dir, core) = core();
    let rows = steady(5 * 3_600, Some(140.));
    record(&core, "five", &rows);
    let s = core
        .ride_series(
            "five".into(),
            vec![Power, Hr, Cadence],
            SeriesAxis::Session,
            0.,
            None,
            2_000,
        )
        .await
        .unwrap();
    assert_eq!((s.bucket_s, s.last_bucket_s), (9., 9.));
    for m in &s.series {
        let b = buckets(m);
        assert_eq!(b.len(), 2_000);
        assert!(
            b.iter().all(|b| b.is_some_and(|b| b.n == 9)),
            "no gap in a steady ride"
        );
        assert_eq!(b.iter().flatten().map(|b| b.n).sum::<u32>(), 18_000);
    }
    let power = buckets(&s.series[0])[0].unwrap();
    assert_eq!((power.min, power.max), (150., 150. + 8. * 3.25));
    let wire = serde_json::to_string(&s).unwrap().len();
    // 6 000 buckets of ~57 bytes each (min, max, mean, n and missing as JSON): 340 KB today.
    assert!(wire < 400_000, "three metrics of a 5 h ride: {wire} bytes");

    let rows = steady(6 * 3_600, None);
    record(&core, "six", &rows);
    let s = core
        .ride_series(
            "six".into(),
            vec![Power],
            SeriesAxis::Session,
            0.,
            None,
            2_000,
        )
        .await
        .unwrap();
    assert_eq!((s.bucket_s, s.last_bucket_s), (11., 7.));
    assert_eq!(buckets(&s.series[0]).len(), 1_964);
}

/// A ride without a strap: its HR series is there, every bucket `null`.
#[tokio::test]
async fn a_ride_without_hr_has_an_empty_hr_series() {
    let (_dir, core) = core();
    record(&core, "r", &steady(300, None));
    let s = core
        .ride_series(
            "r".into(),
            vec![Hr, Power],
            SeriesAxis::Session,
            0.,
            None,
            100,
        )
        .await
        .unwrap();
    assert_eq!(s.series[0].absent, None);
    assert_eq!(buckets(&s.series[0]).len(), 100);
    assert!(buckets(&s.series[0]).iter().all(Option::is_none));
    assert!(buckets(&s.series[1]).iter().all(Option::is_some));
}

/// §2.3.2: a version-1 record holds no target or adjustment: those series are `null` with
/// their reason, not an error, and the others are drawn.
#[tokio::test]
async fn a_version_one_ride_has_no_target_series() {
    let (dir, core) = core();
    record(&core, "v1", &steady(60, Some(140.)));
    rusqlite::Connection::open(dir.path().join("crank.db"))
        .unwrap()
        .execute("UPDATE ride SET record_version=1 WHERE id='v1'", [])
        .unwrap();
    let s = core
        .ride_series(
            "v1".into(),
            vec![TargetW, Power, AdjRiderPct],
            SeriesAxis::Session,
            0.,
            None,
            2_000,
        )
        .await
        .unwrap();
    for i in [0, 2] {
        assert_eq!(s.series[i].buckets, None);
        assert_eq!(s.series[i].absent, Some(SeriesAbsence::NotRecorded));
    }
    assert_eq!(buckets(&s.series[1]).len(), 60);
}

#[tokio::test]
async fn an_unknown_ride_is_not_found() {
    let (_dir, core) = core();
    let e = core
        .ride_series(
            "nope".into(),
            vec![Power],
            SeriesAxis::Session,
            0.,
            None,
            2_000,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");
}

/// Every refusal is `InvalidInput` and comes before the store is read (the ride is unknown).
#[tokio::test]
async fn bad_arguments_are_refused_naming_what_is_wrong() {
    let (_dir, core) = core();
    let call = |metrics: Vec<RecordMetric>, from: f64, to: Option<f64>, max: u32| {
        core.ride_series("nope".into(), metrics, SeriesAxis::Session, from, to, max)
    };
    for (metrics, from, to, max, says) in [
        (vec![RecordMetric::Compliance], 0., None, 10, "compliance"),
        (
            vec![Power, RecordMetric::BlockEnd],
            0.,
            None,
            10,
            "block_end",
        ),
        (vec![RecordMetric::Block], 0., None, 10, "block"),
        (vec![RecordMetric::WorkoutS], 0., None, 10, "workout_s"),
        (vec![], 0., None, 10, "at least one metric"),
        (vec![Power, Power], 0., None, 10, "power is asked twice"),
        (vec![Power], 0., None, 0, "max_points 0"),
        (vec![Power], 0., None, 2_001, "max_points 2001"),
        (vec![Power], 10., Some(5.), 10, "before from_s"),
        (vec![Power], -1., None, 10, "from_s -1"),
        (vec![Power], f64::NAN, None, 10, "from_s NaN"),
        (vec![Power], 0., Some(f64::INFINITY), 10, "to_s inf"),
    ] {
        let e = call(metrics, from, to, max).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::InvalidInput, "{e:?}");
        assert!(e.message.contains(says), "{says}: {e:?}");
    }
}

/// A record the store or the decoder cannot read is `Storage`, never a series.
#[tokio::test]
async fn an_unreadable_record_is_a_storage_error() {
    let (dir, core) = core();
    record(&core, "version", &steady(60, None));
    record(&core, "chunk", &steady(120, None));
    record(&core, "code", &steady(60, None));
    let db = rusqlite::Connection::open(dir.path().join("crank.db")).unwrap();
    db.execute("UPDATE ride SET record_version=9 WHERE id='version'", [])
        .unwrap();
    // The store finds a hole: power's first minute is gone.
    db.execute(
        "DELETE FROM ride_chunk WHERE ride_id='chunk' AND metric='power' AND start_s=0",
        [],
    )
    .unwrap();
    // The decoder finds no compliance class 42.
    let data: Vec<u8> = std::iter::repeat_n(42_f32.to_le_bytes(), 60)
        .flatten()
        .collect();
    db.execute(
        "UPDATE ride_chunk SET data=?1 WHERE ride_id='code' AND metric='compliance'",
        [data],
    )
    .unwrap();
    for id in ["version", "chunk", "code"] {
        let e = core
            .ride_series(id.into(), vec![Power], SeriesAxis::Session, 0., None, 2_000)
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Storage, "{id}: {e:?}");
    }
}
