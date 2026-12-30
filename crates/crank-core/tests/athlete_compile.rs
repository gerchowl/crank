//! ADR-0009 §2.1.4 (#751): workouts compile with the athlete snapshot's HR max, resting HR and weight, not with
//! hidden reference values. HR-bearing steps (`140bpm` targets, `hr<N` recovery ends) use HR max (measured, else the
//! age prior, else `prior::HR_MAX_FALLBACK_BPM`) and resting HR (measured, else `prior::HR_REST_FALLBACK_BPM`); a
//! value that is not measured is named in a warning, and the `hr<` range check is an error only against a measured
//! bound. Also the core-level LTHR < HR max checks of ADR-0009 §2.1.1 through the commands.
use crank_core::{
    ApiError, CompiledView, Core, CoreConfig, DeviceMode, DeviceRole, DslParse, EngineHost,
    ErrorCode, HistoryEntry, Workout, WorkoutDraft,
};
use crank_devices::sim::SimConfig;
use crank_domain::athlete::AthleteParam;
use crank_domain::workout::Severity;
use crank_engine::VirtualClock;
use std::{path::Path, sync::Arc};

const MARK: &str = "HR plan assumes";

fn config(dir: &Path) -> CoreConfig {
    CoreConfig {
        data_dir: dir.into(),
        devices: DeviceMode::Sim(SimConfig::default()),
        clock: Some(Arc::new(VirtualClock::new(1))),
        engine_host: EngineHost::Task,
    }
}

/// The rider's age, which HR max's prior needs; no command sets it yet (onboarding), so the test writes it.
fn set_age(dir: &Path, age: u32) {
    let db = rusqlite::Connection::open(dir.join("crank.db")).expect("open db");
    db.execute(
        "INSERT INTO athlete_profile (id, age) VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET age = excluded.age",
        [age],
    )
    .expect("set age");
}

async fn workout(core: &Core, text: &str) -> Workout {
    let DslParse::Parsed { nodes, vars, .. } =
        core.parse_dsl(text.into(), 250.).await.expect("parse")
    else {
        panic!("{text} parses");
    };
    Workout {
        id: "draft".into(),
        name: "HR draft".into(),
        ftp: 250.,
        nodes,
        vars,
    }
}

async fn compile(core: &Core, text: &str) -> CompiledView {
    core.compile_workout(workout(core, text).await)
        .await
        .expect("compiles")
}

/// The compiler's HR inversion (`compile.rs` `power_for_hr`), W.
fn power_for_hr(bpm: f64, ftp: f64, max_hr: f64, rest_hr: f64) -> f64 {
    ((bpm - (rest_hr + 12.)) / ((max_hr * 0.9).round() - (rest_hr + 12.)) * ftp).max(0.)
}

fn assumed(view: &CompiledView) -> Vec<(Severity, String)> {
    view.issues
        .iter()
        .filter(|i| i.message.starts_with(MARK))
        .map(|i| (i.severity, i.message.clone()))
        .collect()
}

fn recovery_issue(view: &CompiledView) -> Option<(Severity, String)> {
    view.issues
        .iter()
        .find(|i| i.message.starts_with("HR recovery target"))
        .map(|i| (i.severity, i.message.clone()))
}

fn close(a: f64, b: f64) -> bool {
    // Blocks carry power rounded to 0.1 W.
    (a - b).abs() <= 0.05 + 1e-9
}

/// Measured HR max and resting HR: an HR target inverts at them, in the preview and in the loaded ride, and no
/// warning names them.
#[tokio::test(start_paused = true)]
async fn an_hr_step_compiles_at_the_measured_snapshot_values_without_a_warning() {
    let dir = tempfile::tempdir().expect("temp dir");
    let core = Core::open(config(dir.path())).expect("core");
    core.athlete_set("hr_max".into(), 180., Some(3.))
        .await
        .expect("HR max");
    core.athlete_set("hr_rest".into(), 55., Some(3.))
        .await
        .expect("resting HR");
    core.athlete_set("weight".into(), 70., Some(1.))
        .await
        .expect("weight");
    let expected = power_for_hr(140., 250., 180., 55.);
    // The reference (190 / 50) would give another power.
    assert!(!close(expected, power_for_hr(140., 250., 190., 50.)));

    let view = compile(&core, "5m 50%, 10m 140bpm, 5m 40%").await;
    assert!(close(view.blocks[1].power_from, expected), "{view:?}");
    assert_eq!(assumed(&view), []);

    // The same values reach the ride: saved, loaded, planned.
    let found = core.devices_scan(None).await.expect("scan");
    let trainer = found.iter().find(|d| d.trainer).expect("sim trainer");
    core.device_pair(trainer.id.clone(), DeviceRole::Trainer)
        .await
        .expect("pair trainer");
    let w = workout(&core, "5m 50%, 10m 140bpm, 5m 40%").await;
    let id = core
        .workout_save(
            None,
            WorkoutDraft {
                name: w.name,
                ftp: w.ftp,
                nodes: w.nodes,
                vars: w.vars,
            },
        )
        .await
        .expect("save");
    let ride = core.ride_load(Some(id)).await.expect("load").ride_id;
    let plan = core.ride_plan(ride).await.expect("plan");
    assert!(
        close(plan.compiled.blocks[1].power_from, expected),
        "{plan:?}"
    );
    assert_eq!(assumed(&plan.compiled), []);
}

/// HR max from the age prior, from nothing, or resting HR unset: the HR step compiles at the prior or the named
/// fallback and a warning says which values it assumed. A workout without HR steps gets no such warning.
#[tokio::test(start_paused = true)]
async fn an_hr_step_at_a_prior_or_fallback_compiles_with_a_warning_naming_the_values() {
    let dir = tempfile::tempdir().expect("temp dir");
    let core = Core::open(config(dir.path())).expect("core");
    let text = "5m 50%, 10m 140bpm, 5m 40%";

    // No age, nothing set: both fallbacks.
    let view = compile(&core, text).await;
    assert!(close(
        view.blocks[1].power_from,
        power_for_hr(140., 250., 190., 60.)
    ));
    assert_eq!(
        assumed(&view),
        [(
            Severity::Warning,
            "HR plan assumes HR max 190 (default) / resting 60 (default)".to_owned()
        )]
    );

    // Age 40: HR max is Tanaka's 208 − 0.7 × 40 = 180, an estimate.
    set_age(dir.path(), 40);
    let view = compile(&core, text).await;
    assert!(close(
        view.blocks[1].power_from,
        power_for_hr(140., 250., 180., 60.)
    ));
    assert_eq!(
        assumed(&view),
        [(
            Severity::Warning,
            "HR plan assumes HR max 180 (estimated) / resting 60 (default)".to_owned()
        )]
    );

    // A measured HR max is named without a mark; resting HR is still the fallback.
    core.athlete_set("hr_max".into(), 185., Some(3.))
        .await
        .expect("HR max");
    let view = compile(&core, text).await;
    assert!(close(
        view.blocks[1].power_from,
        power_for_hr(140., 250., 185., 60.)
    ));
    assert_eq!(
        assumed(&view),
        [(
            Severity::Warning,
            "HR plan assumes HR max 185 / resting 60 (default)".to_owned()
        )]
    );

    // An `hr<` recovery end is HR-bearing too.
    let view = compile(&core, "5m 80%, hr<120 2m..4m 40%").await;
    assert_eq!(assumed(&view).len(), 1, "{view:?}");

    // No HR step: nothing assumed, nothing said.
    let view = compile(&core, "5m 50%, 10m 80%, 5m 40%").await;
    assert_eq!(assumed(&view), []);
}

/// `hr<N` outside resting HR to HR max is an error against a measured bound and a warning against a prior or
/// fallback one; saving refuses only the error.
#[tokio::test(start_paused = true)]
async fn hr_recovery_outside_the_range_is_an_error_only_against_measured_values() {
    let dir = tempfile::tempdir().expect("temp dir");
    let core = Core::open(config(dir.path())).expect("core");
    set_age(dir.path(), 40);
    let save = |text: &'static str| {
        let core = core.clone();
        async move {
            let w = workout(&core, text).await;
            core.workout_save(
                None,
                WorkoutDraft {
                    name: w.name,
                    ftp: w.ftp,
                    nodes: w.nodes,
                    vars: w.vars,
                },
            )
            .await
        }
    };
    let low = "5m 80%, hr<58 2m..4m 40%";
    let high = "5m 80%, hr<182 2m..4m 40%";

    // Resting HR is the fallback 60, HR max the prior 180: both are warnings, and both save.
    for text in [low, high] {
        let view = compile(&core, text).await;
        assert_eq!(
            recovery_issue(&view).map(|i| i.0),
            Some(Severity::Warning),
            "{text}: {view:?}"
        );
        save(text).await.expect("a warning does not refuse");
    }

    // Measured: errors, and saving refuses them.
    core.athlete_set("hr_rest".into(), 60., Some(3.))
        .await
        .expect("resting HR");
    core.athlete_set("hr_max".into(), 180., Some(3.))
        .await
        .expect("HR max");
    let refused = |r: Result<String, ApiError>| r.expect_err("refused");
    for (text, message) in [
        (low, "HR recovery target 58 bpm is outside 60–180"),
        (high, "HR recovery target 182 bpm is outside 60–180"),
    ] {
        let view = compile(&core, text).await;
        assert_eq!(
            recovery_issue(&view),
            Some((Severity::Error, message.to_owned())),
            "{text}"
        );
        let err = refused(save(text).await);
        assert_eq!(
            (err.code, err.message.as_str()),
            (ErrorCode::InvalidInput, message)
        );
    }

    // Only the measured bound refuses: resting HR measured, HR max back to its prior.
    core.athlete_clear("hr_max".into()).await.expect("clear");
    assert_eq!(
        recovery_issue(&compile(&core, low).await).map(|i| i.0),
        Some(Severity::Error)
    );
    assert_eq!(
        recovery_issue(&compile(&core, high).await).map(|i| i.0),
        Some(Severity::Warning)
    );
}

/// A prior HR max is no bound for LTHR (ADR-0009 §2.1.1: "below HR max when both are set" means a measured HR
/// max): an LTHR above the age prior is accepted through `athlete_set`.
#[tokio::test(start_paused = true)]
async fn a_measured_lthr_above_a_prior_hr_max_is_accepted() {
    let dir = tempfile::tempdir().expect("temp dir");
    let core = Core::open(config(dir.path())).expect("core");
    set_age(dir.path(), 60); // HR max prior 208 − 42 = 166
    core.athlete_set("lthr".into(), 170., Some(4.))
        .await
        .expect("LTHR above a prior HR max");
    let model = core.athlete_model().await.expect("model");
    let value = |p: AthleteParam| {
        model
            .params
            .iter()
            .find(|s| s.param == p)
            .and_then(|s| s.resolved)
            .map(|r| (r.value, r.source))
    };
    assert_eq!(value(AthleteParam::Lthr).map(|v| v.0), Some(170.));
    let hr_max = value(AthleteParam::HrMax).expect("HR max prior");
    assert!(close(hr_max.0, 166.), "{hr_max:?}");
    assert_eq!(hr_max.1, crank_domain::athlete::Source::Prior);
}

/// `athlete_revert` checks the copied value against the current model: an old LTHR at or above today's measured
/// HR max is refused, and nothing is written.
#[tokio::test(start_paused = true)]
async fn athlete_revert_is_refused_when_the_copy_breaks_lthr_below_hr_max() {
    let dir = tempfile::tempdir().expect("temp dir");
    let core = Core::open(config(dir.path())).expect("core");
    core.athlete_set("lthr".into(), 178., Some(4.))
        .await
        .expect("LTHR");
    let old = match &core.athlete_history("lthr".into()).await.expect("history")[0] {
        HistoryEntry::Estimate(e) => e.id,
        h @ HistoryEntry::Cleared { .. } => panic!("expected the LTHR row: {h:?}"),
    };
    core.athlete_set("lthr".into(), 165., Some(4.))
        .await
        .expect("LTHR");
    core.athlete_set("hr_max".into(), 175., Some(3.))
        .await
        .expect("HR max above the current LTHR");
    let err = core.athlete_revert(old).await.expect_err("refused");
    assert_eq!(err.code, ErrorCode::InvalidInput, "{}", err.message);
    let history = core.athlete_history("lthr".into()).await.expect("history");
    assert_eq!(history.len(), 2, "nothing written: {history:?}");
}
