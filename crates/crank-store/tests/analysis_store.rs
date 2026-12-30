//! ADR-0009 §2.8 "Store" (#719): migration 0006 on a v4 and a v5 database with rows, a failed 0006
//! leaving the database unchanged, the derived rows of one ride replaced atomically, the backfill
//! list, the rides crash recovery closed, and the baselines.
use crank_domain::analysis::{
    ANALYSIS_VERSION, Bin, HrAtPowerBand, RideAnalysis, RideInput, RideKind, UsualTau, analyse,
};
use crank_domain::athlete::AthleteSnapshot;
use crank_domain::record::RecordSecond;
use crank_domain::workout::{FlatBlock, Phase};
use crank_store::*;
use rusqlite::Connection;
use std::path::Path;

const WORKOUT_JSON: &str = r#"{"v":1,"id":"w","name":"Ride","ftp":250,"nodes":[]}"#;
const DERIVED: [&str; 6] = [
    "ride_analysis",
    "ride_metric",
    "ride_mmp",
    "ride_zone_time",
    "ride_hist",
    "lap",
];

fn start(store: &Store, id: &str, started_at: i64) {
    store
        .start_ride(NewRide {
            id: id.into(),
            started_at,
            workout: RideWorkoutJson::parse(WORKOUT_JSON).expect("test step"),
            compiled: CompiledJson::parse(r#"{"v":1}"#).expect("test step"),
            athlete: RideAthleteJson::new(&AthleteSnapshot::default()).expect("test step"),
            trainer_device_id: None,
            hr_device_id: None,
            telemetry_source: "sim".into(),
            metrics: vec!["power".into()],
            record_version: 1,
        })
        .expect("test step");
}
fn ride(store: &Store, id: &str, started_at: i64) {
    start(store, id, started_at);
    store
        .finish_ride(
            id,
            started_at + 60,
            RideSummaryJson::parse(r#"{"v":1}"#).expect("test step"),
            EndCause::Completed,
        )
        .expect("test step");
}
fn raw(dir: &Path) -> Connection {
    Connection::open(dir.join("crank.db")).expect("test step")
}
fn count(db: &Connection, table: &str, ride: &str) -> i64 {
    db.query_row(
        &format!("SELECT count(*) FROM {table} WHERE ride_id = ?1"),
        [ride],
        |r| r.get(0),
    )
    .expect("test step")
}
fn fixture(bytes: &[u8], extra: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("test step");
    std::fs::write(dir.path().join("crank.db"), bytes).expect("test step");
    raw(dir.path()).execute_batch(extra).expect("test step");
    dir
}
/// Every table's schema and rows, and `user_version`.
fn dump(db: &Connection) -> Vec<String> {
    let mut out = vec![format!(
        "user_version {}",
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .expect("test step")
    )];
    let tables: Vec<(String, Option<String>)> = db
        .prepare("SELECT name, sql FROM sqlite_master ORDER BY type, name")
        .expect("test step")
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("test step")
        .collect::<Result<_, _>>()
        .expect("test step");
    for (name, sql) in tables {
        out.push(format!("{name}: {sql:?}"));
        let Ok(mut rows) = db.prepare(&format!("SELECT * FROM \"{name}\" ORDER BY rowid")) else {
            continue;
        };
        let width = rows.column_count();
        out.extend(
            rows.query_map([], |r| {
                (0..width)
                    .map(|i| r.get::<_, rusqlite::types::Value>(i))
                    .collect::<Result<Vec<_>, _>>()
                    .map(|v| format!("{name} {v:?}"))
            })
            .expect("test step")
            .collect::<Result<Vec<_>, _>>()
            .expect("test step"),
        );
    }
    out
}

/// 0006 on a v4 database with rows (and, through 0005, its odd ones: a ride whose workout is not
/// JSON, a ride left open by a crash): the derived tables are there and empty, every ride is kept,
/// the open one closed by recovery and listed as recovered, and the backfill lists every closed
/// ride, newest first.
#[test]
fn migration_six_carries_a_v4_database_with_odd_rows_over() {
    let dir = fixture(
        include_bytes!("fixtures/v4.db"),
        "INSERT INTO ride (id, started_at, ended_at, state, workout_json, compiled_json, telemetry_source)
             VALUES ('broken-ride', 1700030000, 1700030060, 'finished', '{not json', '{}', 'sim');
         INSERT INTO ride (id, started_at, workout_json, compiled_json, telemetry_source)
             VALUES ('crashed', 1700040000, '{\"v\":1}', '{}', 'sim');",
    );
    let store = Store::open_owner(dir.path()).expect("test step");
    assert_eq!(store.schema_version().expect("test step"), 6);
    assert_eq!(store.recovered(), ["crashed".to_owned()]);
    assert_eq!(
        store.analysis_backlog(ANALYSIS_VERSION).expect("test step"),
        [
            "crashed",
            "broken-ride",
            "route-ride",
            "free-ride-1",
            "workout-ride"
        ]
    );
    assert_eq!(store.analysis("workout-ride").expect("test step"), None);
    assert_eq!(store.baselines().expect("test step"), Baselines::default());
    drop(store);
    let db = raw(dir.path());
    for table in DERIVED.iter().chain(&["athlete_baseline"]) {
        let n: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .expect("test step");
        assert_eq!(n, 0, "{table}");
    }
    let rides: i64 = db
        .query_row("SELECT count(*) FROM ride", [], |r| r.get(0))
        .expect("test step");
    assert_eq!(rides, 5);
}

/// 0006 on the v5 fixture leaves every v5 row as it was: only the new tables are added.
#[test]
fn migration_six_adds_only_its_tables_to_a_v5_database() {
    let dir = fixture(include_bytes!("fixtures/v5.db"), "");
    let before = dump(&raw(dir.path()));
    drop(Store::open_owner(dir.path()).expect("test step"));
    let after = dump(&raw(dir.path()));
    let added: Vec<_> = after.iter().filter(|l| !before.contains(l)).collect();
    let removed: Vec<_> = before.iter().filter(|l| !after.contains(l)).collect();
    assert_eq!(removed, [&"user_version 5".to_owned()]);
    assert!(added.contains(&&"user_version 6".to_owned()));
    for line in added.iter().filter(|l| !l.starts_with("user_version")) {
        let name = line.split(':').next().unwrap_or_default();
        assert!(
            DERIVED.contains(&name)
                || name == "athlete_baseline"
                || name.starts_with("ride_")
                || name.starts_with("sqlite_autoindex_"),
            "{line}"
        );
    }
}

/// A migration 0006 that fails (a v5 database that already has an `athlete_baseline` table)
/// leaves the database exactly as it was.
#[test]
fn a_failed_migration_six_leaves_the_v5_database_unchanged() {
    let dir = fixture(
        include_bytes!("fixtures/v5.db"),
        "CREATE TABLE athlete_baseline (x);",
    );
    let before = dump(&raw(dir.path()));
    assert!(before.contains(&"user_version 5".to_owned()));
    let failed = Store::open_owner(dir.path());
    assert!(
        matches!(failed, Err(StoreError::Migration(_))),
        "{:?}",
        failed.err()
    );
    assert_eq!(dump(&raw(dir.path())), before);
}

fn block(w: f64) -> FlatBlock {
    FlatBlock {
        path: vec![0],
        iteration: vec![],
        node_id: "n".into(),
        start_s: 0.,
        dur_s: 120.,
        power_from: w,
        power_to: w,
        phase: Phase::Work,
        dur_range_s: None,
        pinned_from: false,
        pinned_to: false,
        ranged: None,
    }
}
fn analysis(watts: f64) -> RideAnalysis {
    analyse(&RideInput {
        seconds: (0..120_u32)
            .map(|s| RecordSecond {
                power: Some(watts),
                cadence: Some(90.),
                hr: Some(140.),
                speed: Some(9.),
                workout_s: Some(f64::from(s + 1)),
                block: Some(0),
                control: None,
            })
            .collect(),
        record_version: 1,
        blocks: vec![block(watts)],
        athlete: None,
        workout_ftp_w: Some(250.),
        kind: RideKind::Workout,
    })
}
fn write(a: RideAnalysis) -> AnalysisWrite {
    let laps = vec![LapRow {
        idx: 0,
        start_s: 0.,
        end_s: 120.,
        workout_start_s: 0.,
        workout_end_s: 120.,
        interval: a.intervals[0].clone(),
    }];
    AnalysisWrite::Ok {
        analysis: Box::new(a),
        laps,
    }
}

/// §2.2.2: one ride's derived rows are replaced in one transaction: a rewrite replaces them, a
/// failed analysis leaves none, and a write that fails half-way leaves the rows before it.
#[test]
fn the_derived_rows_of_one_ride_are_replaced_atomically() {
    let dir = tempfile::tempdir().expect("test step");
    let store = Store::open_owner(dir.path()).expect("test step");
    ride(&store, "r", 1_000);
    ride(&store, "other", 2_000);
    store
        .put_analysis("other", write(analysis(150.)), 5)
        .expect("test step");
    let a = analysis(200.);
    store
        .put_analysis("r", write(a.clone()), 10)
        .expect("test step");
    let stored = store.analysis("r").expect("test step").expect("test step");
    assert_eq!((stored.version, stored.computed_at), (ANALYSIS_VERSION, 10));
    let StoredOutcome::Ok(Some(read)) = &stored.outcome else {
        panic!("{stored:?}")
    };
    assert_eq!(
        (read.duration_s, read.intervals.len(), read.mmp.len()),
        (a.duration_s, a.intervals.len(), a.mmp.len())
    );
    let db = raw(dir.path());
    let rows = |ride: &str| DERIVED.map(|t| count(&db, t, ride));
    let full = rows("r");
    assert!(full.iter().all(|n| *n > 0), "{full:?}");
    let np: f64 = db
        .query_row(
            "SELECT value FROM ride_metric WHERE ride_id='r' AND metric='np_w'",
            [],
            |r| r.get(0),
        )
        .expect("test step");
    assert_eq!(Some(&np), a.np_w.value());
    let curves: i64 = db
        .query_row(
            "SELECT count(DISTINCT curve) FROM ride_mmp WHERE ride_id='r'",
            [],
            |r| r.get(0),
        )
        .expect("test step");
    assert_eq!(
        curves, 1,
        "a version-1 workout ride has no self-paced curve"
    );

    // A write that fails at its last row (two laps with one index) changes nothing.
    let AnalysisWrite::Ok {
        analysis: b,
        mut laps,
    } = write(analysis(300.))
    else {
        unreachable!()
    };
    laps.push(laps[0].clone());
    let refused = store.put_analysis("r", AnalysisWrite::Ok { analysis: b, laps }, 20);
    assert!(matches!(refused, Err(StoreError::Sql(_))), "{refused:?}");
    assert_eq!(
        store.analysis("r").expect("test step").expect("test step"),
        stored
    );
    assert_eq!(rows("r"), full);

    store
        .put_analysis("r", AnalysisWrite::Failed("the record: x".into()), 30)
        .expect("test step");
    let failed = store.analysis("r").expect("test step").expect("test step");
    assert_eq!(
        failed.outcome,
        StoredOutcome::Failed("the record: x".into())
    );
    assert_eq!(&rows("r")[1..], [0; 5], "a failed ride has no narrow rows");
    assert!(
        rows("other").iter().all(|n| *n > 0),
        "another ride's rows stay"
    );

    assert!(matches!(
        store.put_analysis("nope", AnalysisWrite::Failed("x".into()), 1),
        Err(StoreError::NotFound(_))
    ));
    start(&store, "live", 3_000);
    assert!(matches!(
        store.put_analysis("live", AnalysisWrite::Failed("x".into()), 1),
        Err(StoreError::Conflict(_))
    ));
    // The backfill: closed rides with no row or an older one; a failed row of this version is not
    // retried.
    assert_eq!(
        store.analysis_backlog(ANALYSIS_VERSION).expect("test step"),
        Vec::<String>::new()
    );
    assert_eq!(
        store
            .analysis_backlog(ANALYSIS_VERSION + 1)
            .expect("test step"),
        ["other", "r"]
    );
}

#[test]
fn the_baselines_are_replaced_as_one_set() {
    let dir = tempfile::tempdir().expect("test step");
    let store = Store::open_owner(dir.path()).expect("test step");
    let first = Baselines {
        hr_at_power: vec![
            HrAtPowerBand {
                band_lo_w: 210.,
                mean_bpm: 150.,
                sd_bpm: Some(3.),
                n: 100,
                rides: 2,
            },
            HrAtPowerBand {
                band_lo_w: 50.,
                mean_bpm: 100.,
                sd_bpm: None,
                n: 1,
                rides: 1,
            },
        ],
        usual_tau: Some(UsualTau {
            median_s: 40.,
            q1_s: 35.,
            q3_s: 45.,
            n: 3,
        }),
        typical_power: vec![Bin {
            lo: 200.,
            seconds: 60,
        }],
        typical_hr: vec![],
    };
    store.put_baselines(first.clone(), 7).expect("test step");
    let mut sorted = first.clone();
    sorted.hr_at_power.reverse();
    assert_eq!(store.baselines().expect("test step"), sorted);
    store
        .put_baselines(Baselines::default(), 8)
        .expect("test step");
    assert_eq!(store.baselines().expect("test step"), Baselines::default());
}

/// #782 review: the JSON columns of 0006 refuse text that is not JSON.
#[test]
fn the_json_columns_refuse_text_that_is_not_json() {
    let dir = tempfile::tempdir().expect("test step");
    let store = Store::open_owner(dir.path()).expect("test step");
    ride(&store, "r", 1_000);
    drop(store);
    let db = raw(dir.path());
    for sql in [
        "INSERT INTO ride_analysis VALUES ('r', 2, 'ok', NULL, 1, 'not json')",
        "INSERT INTO athlete_baseline VALUES ('usual_tau', 'hr_recovery', 'not json', 2, 1)",
    ] {
        assert!(db.execute(sql, []).is_err(), "{sql}");
    }
    db.execute(
        "INSERT INTO ride_analysis VALUES ('r', 2, 'ok', NULL, 1, '{\"v\":1}')",
        [],
    )
    .expect("valid JSON is taken");
}

/// #782 review: the usual τ reads up to 20 *valid* fits: invalid ones are left out before the limit.
#[test]
fn recovery_taus_leave_out_invalid_fits_before_the_limit() {
    let dir = tempfile::tempdir().expect("test step");
    let store = Store::open_owner(dir.path()).expect("test step");
    ride(&store, "r", 1_000);
    let db = raw(dir.path());
    let insert = |iteration: i64, tau: rusqlite::types::Value| {
        db.execute(
            "INSERT INTO recovery VALUES ('r', 'n', ?1, '{}', ?2, X'')",
            rusqlite::params![iteration, tau],
        )
        .expect("test step");
    };
    for i in 0..25 {
        insert(
            i,
            rusqlite::types::Value::Real(10. + f64::from(u8::try_from(i).expect("small"))),
        );
    }
    // The newest fits (highest iteration) are invalid.
    insert(25, rusqlite::types::Value::Real(-1.));
    insert(26, rusqlite::types::Value::Real(0.));
    insert(27, rusqlite::types::Value::Real(f64::INFINITY));
    insert(28, rusqlite::types::Value::Text("x".into()));
    insert(29, rusqlite::types::Value::Null);
    let taus = store.recovery_taus(20).expect("test step");
    assert_eq!(taus.len(), 20);
    assert!((taus[0] - 34.).abs() < 1e-12, "{taus:?}");
    assert!(taus.iter().all(|t| t.is_finite() && *t > 0.));
}
