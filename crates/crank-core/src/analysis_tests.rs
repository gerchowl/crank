//! The executor over a real store (ADR-0009 §2.8 "Core"): triggers and their priority, the
//! backfill waiting while a ride is loaded, a version bump, failures that are not retried, laps
//! and baselines.
use super::*;
use crate::recorder::{RideMeta, StoreRecorder};
use crank_domain::analysis::{RideKind, STEADY_BLOCK_SKIP_S};
use crank_domain::athlete::{AthleteSnapshot, Resolved, Source};
use crank_domain::record::ComplianceClass;
use crank_domain::workout::{FlatBlock, Phase, Workout};
use crank_engine::{METRICS, RideFinish, RideRecorder, SecondControl};
use crank_store::{Baselines, StoredOutcome};

fn block(w: f64, dur_s: f64) -> FlatBlock {
    FlatBlock {
        path: vec![0],
        iteration: vec![],
        node_id: "b".into(),
        start_s: 0.,
        dur_s,
        power_from: w,
        power_to: w,
        phase: Phase::Work,
        dur_range_s: None,
        pinned_from: false,
        pinned_to: false,
    }
}
fn ftp(w: f64) -> AthleteSnapshot {
    AthleteSnapshot {
        ftp: Some(Resolved {
            value: w,
            sd: 10.,
            source: Source::SelfReport,
            estimate_id: None,
        }),
        ..AthleteSnapshot::default()
    }
}
/// A riding ERG second at `w` (on target) and `hr`, in `block`.
fn erg(s: usize, w: f32, hr: f32, block: u32) -> SecondRow {
    SecondRow {
        power: Some(w),
        cadence: Some(90.),
        speed: Some(9.),
        hr: Some(hr),
        #[expect(clippy::cast_precision_loss, reason = "test seconds")]
        workout_s: Some((s + 1) as f32),
        block: Some(block),
        control: Some(SecondControl {
            target_w: Some(w),
            compliance: ComplianceClass::Within,
            adj_rider_pct: 0.,
            adj_coach_pct: 0.,
            block_end: None,
        }),
    }
}
/// Record a closed ride through the core's recorder (an executor that never runs, so nothing
/// is queued by it).
fn record(store: &Arc<Store>, id: &str, blocks: Vec<FlatBlock>, rows: &[SecondRow], at: f64) {
    let quiet = Owner::new(store.clone());
    let mut r = StoreRecorder::new(
        store.clone(),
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
                blocks,
                total_s: 0.,
                total_range_s: [0., 0.],
                tss: 0.,
                intensity_factor: 0.,
                time_in_zone_s: [0; 7],
                issues: vec![],
            },
            athlete: ftp(at),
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
fn steady(n: usize) -> Vec<SecondRow> {
    (0..n).map(|s| erg(s, 200., 140., 0)).collect()
}
fn store() -> (tempfile::TempDir, Arc<Store>) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_owner(dir.path()).unwrap());
    (dir, store)
}
fn raw(dir: &tempfile::TempDir) -> rusqlite::Connection {
    rusqlite::Connection::open(dir.path().join("crank.db")).unwrap()
}
/// Wait until `ex` has written `n` analyses of `id`.
async fn runs(ex: &Executor, id: &str, n: u32) {
    ex.analysed(id, n).await;
}

#[test]
fn ride_ends_come_before_reruns_and_the_backfill_waits_for_no_ride() {
    let mut q = Queue::default();
    q.push(Tier::Backfill, "a");
    q.push(Tier::Backfill, "b");
    q.push(Tier::Rerun, "a");
    q.push(Tier::Ended, "b");
    q.push(Tier::Ended, "b");
    assert!(q.queued("a") && q.queued("b") && !q.queued("c"));
    assert_eq!(q.next(true).as_deref(), Some("b"));
    assert!(q.queued("b"), "running is queued");
    assert_eq!(q.next(true).as_deref(), Some("a"));
    q.push(Tier::Backfill, "c");
    assert_eq!(
        q.next(true),
        None,
        "the backfill waits while a ride is loaded"
    );
    assert_eq!(q.next(false).as_deref(), Some("c"));
    assert_eq!(q.next(false), None);
}

/// §2.8 Core: backfill pauses while a ride is loaded; a ride end is analysed meanwhile; the
/// backfill resumes after the ride, newest first.
#[tokio::test]
async fn the_backfill_waits_while_a_ride_is_loaded_and_a_ride_end_does_not() {
    let (_dir, store) = store();
    for id in ["old-1", "old-2", "just-ended"] {
        record(&store, id, vec![block(200., 900.)], &steady(120), 250.);
    }
    let (loaded, rx) = watch::channel(true);
    let ex = Owner::new(store.clone());
    ex.start(rx);
    ex.settled().await;
    assert_eq!((ex.runs("old-1"), ex.runs("old-2")), (0, 0), "paused");
    assert!(ex.queued("old-1"), "still owed");
    ex.ride_ended("just-ended");
    ex.settled().await;
    assert_eq!(ex.runs("just-ended"), 1, "a ride end never waits");
    assert_eq!(ex.runs("old-1"), 0);
    assert_eq!(
        store.baselines().unwrap(),
        Baselines::default(),
        "no baselines while a ride is loaded and the backfill is unfinished"
    );
    loaded.send_replace(false);
    runs(&ex, "old-1", 1).await;
    runs(&ex, "old-2", 1).await;
    ex.settled().await;
    assert_eq!(
        store.baselines().unwrap().typical_power[0].seconds,
        360,
        "computed once the backfill drained, from all three rides"
    );
    assert_eq!(ex.runs("just-ended"), 1, "not in the backfill again");
    let a = store.analysis("old-1").unwrap().unwrap();
    assert_eq!(a.version, ANALYSIS_VERSION);
    assert!(matches!(a.outcome, StoredOutcome::Ok(Some(_))));
}

/// §2.2.7: a record that cannot be read fails that ride alone, once; a version bump re-runs an
/// analysis but not a ride that failed at this version; a rerun re-runs either.
#[tokio::test]
async fn a_version_bump_reruns_and_a_failed_ride_is_not_retried_in_a_loop() {
    let (dir, store) = store();
    record(&store, "good", vec![block(200., 900.)], &steady(120), 250.);
    record(&store, "bad", vec![block(200., 900.)], &steady(120), 250.);
    // A power chunk that does not decode (an infinite value in its first second).
    let db = raw(&dir);
    let mut data: Vec<u8> = db
        .query_row(
            "SELECT data FROM ride_chunk WHERE ride_id = 'bad' AND metric = 'power' AND start_s = 0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    data[..4].copy_from_slice(&f32::INFINITY.to_le_bytes());
    db.execute(
        "UPDATE ride_chunk SET data = ?1 WHERE ride_id = 'bad' AND metric = 'power' AND start_s = 0",
        [data],
    )
    .unwrap();
    let (_loaded, rx) = watch::channel(false);
    let first = Owner::new(store.clone());
    first.start(rx.clone());
    runs(&first, "good", 1).await;
    runs(&first, "bad", 1).await;
    first.settled().await;
    let bad = store.analysis("bad").unwrap().unwrap();
    let StoredOutcome::Failed(error) = bad.outcome else {
        panic!("{bad:?}")
    };
    assert!(error.contains("corrupt ride chunk"), "{error}");
    first.settled().await;
    assert_eq!((first.runs("good"), first.runs("bad")), (1, 1), "no loop");
    drop(first);

    // A restart after a version bump: `good` was analysed by an older version.
    raw(&dir)
        .execute(
            "UPDATE ride_analysis SET version = 1 WHERE ride_id = 'good'",
            [],
        )
        .unwrap();
    assert!(matches!(
        store.analysis("good").unwrap().unwrap().outcome,
        StoredOutcome::Ok(None)
    ));
    let second = Owner::new(store.clone());
    second.start(rx.clone());
    runs(&second, "good", 1).await;
    second.settled().await;
    assert_eq!(second.runs("bad"), 0, "failed at this version: not retried");
    assert_eq!(
        store.analysis("good").unwrap().unwrap().version,
        ANALYSIS_VERSION
    );
    second.rerun("bad");
    second.settled().await;
    assert_eq!(second.runs("bad"), 1, "a rerun retries it");
}

/// §2.2.1 trigger 1: a ride crash recovery closed is queued first; a ride with no stored second
/// is analysed, not failed.
#[tokio::test]
async fn a_recovered_ride_is_analysed_and_an_empty_record_is_not_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = Arc::new(Store::open_owner(dir.path()).unwrap());
        record(&store, "empty", vec![], &[], 250.);
        let quiet = Owner::new(store.clone());
        let mut r = StoreRecorder::new(
            store.clone(),
            RideMeta {
                id: "crashed".into(),
                workout: Workout {
                    id: "free-ride".into(),
                    name: "Free ride".into(),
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
                },
                athlete: ftp(250.),
                trainer_device_id: None,
                hr_device_id: None,
                telemetry_source: "test",
            },
            Executor::clone(&quiet),
        );
        r.start(&METRICS).unwrap();
        for s in 0..10_u32 {
            r.append_second(s, &erg(usize::try_from(s).unwrap(), 150., 120., 0))
                .unwrap();
        }
        // The process dies: no finish.
    }
    let store = Arc::new(Store::open_owner(dir.path()).unwrap());
    assert_eq!(store.recovered(), ["crashed".to_owned()]);
    let (_loaded, rx) = watch::channel(true);
    let ex = Owner::new(store.clone());
    assert!(ex.queued("crashed"), "queued at once, before the backfill");
    ex.start(rx);
    ex.settled().await;
    assert_eq!(
        ex.runs("crashed"),
        1,
        "analysed while a ride is loaded: a ride end"
    );
    let Some(StoredOutcome::Ok(Some(a))) = store.analysis("crashed").unwrap().map(|a| a.outcome)
    else {
        panic!("not analysed")
    };
    assert_eq!(a.duration_s, 10);
    assert_eq!(a.record_version, crank_domain::record::RECORD_VERSION);
    drop(ex);
    let ex = Owner::new(store.clone());
    let (_loaded, rx) = watch::channel(false);
    ex.start(rx);
    runs(&ex, "empty", 1).await;
    let Some(StoredOutcome::Ok(Some(a))) = store.analysis("empty").unwrap().map(|a| a.outcome)
    else {
        panic!("an empty record is analysed")
    };
    assert_eq!(a.duration_s, 0);
    assert!(a.np_w.value().is_none());
}

/// §2.3.2: a lap per ridden interval, with its session span and workout positions; the paused
/// seconds after a block's last riding second are its own.
#[test]
fn laps_cover_each_ridden_interval_in_order() {
    let mut rows: Vec<SecondRow> = (0..60).map(|s| erg(s, 200., 140., 0)).collect();
    rows.extend((0..5).map(|_| SecondRow::default()));
    rows.extend((60..90).map(|s| erg(s, 300., 150., 2)));
    let input = RideInput {
        seconds: rows.iter().map(SecondRow::record_second).collect(),
        record_version: 2,
        blocks: vec![block(200., 60.), block(250., 10.), block(300., 30.)],
        athlete: Some(ftp(250.)),
        workout_ftp_w: Some(250.),
        kind: RideKind::Workout,
    };
    let a = analyse(&input);
    let l = laps(&a.intervals, &input.seconds);
    assert_eq!(l.len(), 2, "the skipped block has no lap");
    assert_eq!(
        (
            l[0].idx,
            l[0].start_s,
            l[0].end_s,
            l[0].workout_start_s,
            l[0].workout_end_s
        ),
        (0, 0., 65., 0., 60.)
    );
    assert_eq!(
        (
            l[1].idx,
            l[1].start_s,
            l[1].end_s,
            l[1].workout_start_s,
            l[1].workout_end_s
        ),
        (1, 65., 95., 60., 90.)
    );
    assert_eq!(l[1].interval.block, 2);
}

/// §2.2.5: after the analyses, HR at power from steady ERG seconds, the typical histograms and
/// the usual τ are stored, at this analysis version.
#[tokio::test]
async fn the_baselines_are_recomputed_after_analyses() {
    let (dir, store) = store();
    let n = usize::try_from(STEADY_BLOCK_SKIP_S).unwrap() + 100;
    record(&store, "steady", vec![block(200., 1800.)], &steady(n), 250.);
    raw(&dir)
        .execute(
            "INSERT INTO recovery VALUES ('steady','b',0,'{}',42.0,X'')",
            [],
        )
        .unwrap();
    let (_loaded, rx) = watch::channel(false);
    let ex = Owner::new(store.clone());
    ex.start(rx);
    runs(&ex, "steady", 1).await;
    ex.settled().await;
    let b = store.baselines().unwrap();
    assert_eq!(b.hr_at_power.len(), 1, "{:?}", b.hr_at_power);
    let band = &b.hr_at_power[0];
    assert_eq!((band.band_lo_w, band.n, band.rides), (200., 100, 1));
    assert!((band.mean_bpm - 140.).abs() < 1e-9);
    assert_eq!(b.usual_tau.map(|t| (t.median_s, t.n)), Some((42., 1)));
    assert_eq!(b.typical_power.len(), 1);
    assert_eq!(b.typical_power[0].seconds, u32::try_from(n).unwrap());
    assert!(!b.typical_hr.is_empty());
}

/// #782 review: after a version bump, a ride analysed while a ride is loaded (the backfill paused)
/// never replaces the baselines with a set of the few re-analysed rides; they are recomputed, from
/// every ride, once the backfill drains.
#[tokio::test]
async fn the_baselines_wait_for_a_version_backfill_to_drain() {
    let (dir, store) = store();
    for id in ["r1", "r2", "r3"] {
        record(&store, id, vec![block(200., 900.)], &steady(120), 250.);
    }
    let (_loaded, rx) = watch::channel(false);
    let first = Owner::new(store.clone());
    first.start(rx);
    runs(&first, "r1", 1).await;
    runs(&first, "r3", 1).await;
    first.settled().await;
    let full = store.baselines().unwrap();
    assert_eq!(full.typical_power[0].seconds, 360);
    drop(first);

    raw(&dir)
        .execute("UPDATE ride_analysis SET version = 1", [])
        .unwrap();
    let (loaded, rx) = watch::channel(true);
    let ex = Owner::new(store.clone());
    ex.start(rx);
    ex.settled().await;
    ex.ride_ended("r1");
    runs(&ex, "r1", 1).await;
    assert_eq!(ex.runs("r2"), 0, "the backfill waits");
    assert_eq!(
        store.baselines().unwrap(),
        full,
        "not rebuilt from r1 alone"
    );
    loaded.send_replace(false);
    runs(&ex, "r2", 1).await;
    runs(&ex, "r3", 1).await;
    ex.settled().await;
    assert_eq!(store.baselines().unwrap(), full, "rebuilt from every ride");
}

/// #782 review: an analysis the store refuses is stored as `failed` with the refusal, once, and
/// is not re-run at the next start.
#[tokio::test]
async fn an_analysis_the_store_refuses_is_stored_as_failed_not_retried() {
    let (dir, store) = store();
    record(&store, "r", vec![block(200., 900.)], &steady(120), 250.);
    raw(&dir)
        .execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON ride_metric
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
        )
        .unwrap();
    let (_loaded, rx) = watch::channel(false);
    let ex = Owner::new(store.clone());
    ex.start(rx.clone());
    runs(&ex, "r", 1).await;
    let Some(StoredOutcome::Failed(error)) = store.analysis("r").unwrap().map(|a| a.outcome) else {
        panic!("not stored as failed")
    };
    assert!(error.contains("refused by the test"), "{error}");
    drop(ex);
    let restarted = Owner::new(store.clone());
    restarted.start(rx);
    restarted.settled().await;
    assert_eq!(restarted.runs("r"), 0, "not re-run at every start");
}
