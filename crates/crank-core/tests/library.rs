//! The workout library's save loop (#110, DESIGN §5.7): a new draft, save, update, list,
//! delete, persistence across a reopen, the refusals, and riding a saved workout by its id.
use crank_core::{
    Core, CoreConfig, DeviceMode, DeviceRole, DslParse, EngineHost, ErrorCode, VarDecl,
    WorkoutDraft, WorkoutNode,
};
use crank_devices::sim::SimConfig;
use crank_domain::workout::Severity;
use crank_engine::VirtualClock;
use std::{path::Path, sync::Arc};

const SENSOR_CHECK: &str = "builtin-sensor-check";

fn config(dir: &Path) -> CoreConfig {
    CoreConfig {
        data_dir: dir.into(),
        devices: DeviceMode::Sim(SimConfig::default()),
        clock: Some(Arc::new(VirtualClock::new(1))),
        engine_host: EngineHost::Task,
    }
}

async fn parsed(core: &Core, dsl: &str) -> (Vec<VarDecl>, Vec<WorkoutNode>) {
    match core
        .parse_dsl(dsl.into(), 250.0)
        .await
        .expect("parse_dsl answers")
    {
        DslParse::Parsed { vars, nodes, .. } => (vars, nodes),
        DslParse::Invalid { problem } => panic!("{dsl}: {problem:?}"),
    }
}

async fn draft(core: &Core, name: &str, dsl: &str) -> WorkoutDraft {
    let (vars, nodes) = parsed(core, dsl).await;
    WorkoutDraft {
        name: name.into(),
        ftp: 250.0,
        nodes,
        vars,
    }
}

#[tokio::test(start_paused = true)]
async fn save_update_list_delete_and_survive_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(config(dir.path())).unwrap();
    let builtins = core.workouts_list().await.unwrap();
    assert!(builtins.iter().all(|w| w.builtin));

    // A new workout starts empty, at the reference FTP; empty is not saveable.
    let new = core.workout_new().await.unwrap();
    assert!(new.nodes.is_empty());
    assert_eq!(new.name, "New workout");
    let empty = core.workout_save(None, new).await.unwrap_err();
    assert_eq!(empty.code, ErrorCode::InvalidInput);
    assert_eq!(empty.message, "Workout is empty");

    // Save as new: listed after the built-ins, the name trimmed, its tree and text kept.
    let id = core
        .workout_save(
            None,
            draft(&core, "  Openers  ", "\"Go\" 2m 70%, \"Easy\" 1m 50%").await,
        )
        .await
        .unwrap();
    assert!(!id.starts_with("builtin-"), "{id}");
    let list = core.workouts_list().await.unwrap();
    assert_eq!(list.len(), builtins.len() + 1);
    let mine = list.last().unwrap();
    assert_eq!(
        (mine.id.as_str(), mine.name.as_str()),
        (id.as_str(), "Openers")
    );
    assert!(!mine.builtin);
    assert_eq!((mine.total_s, mine.error.as_deref()), (Some(180.0), None));
    let d = core.workout_get(id.clone()).await.unwrap();
    assert!(!d.builtin);
    assert_eq!(d.workout.id, id);
    assert_eq!(d.dsl, "\"Go\" 2m 70%\n\"Easy\" 1m 50%");
    assert_eq!(d.compiled.blocks.len(), 2);

    // Save (an update) keeps the id and the place in the list.
    let again = core
        .workout_save(
            Some(id.clone()),
            draft(&core, "Openers v2", "\"Go\" 3m 70%").await,
        )
        .await
        .unwrap();
    assert_eq!(again, id);
    // A second save as new is a second workout.
    let other = core
        .workout_save(None, draft(&core, "Openers v2", "\"Go\" 3m 70%").await)
        .await
        .unwrap();
    assert_ne!(other, id);
    let names: Vec<_> = core.workouts_list().await.unwrap()[builtins.len()..]
        .iter()
        .map(|w| (w.id.clone(), w.name.clone()))
        .collect();
    assert_eq!(
        names,
        [
            (id.clone(), "Openers v2".into()),
            (other.clone(), "Openers v2".into())
        ]
    );

    // Delete one; it is gone everywhere, and a second delete is not found.
    core.workout_delete(other.clone()).await.unwrap();
    assert_eq!(
        core.workout_get(other.clone()).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    assert_eq!(
        core.workout_delete(other.clone()).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    // Updating a workout that is gone does not bring it back.
    assert_eq!(
        core.workout_save(Some(other.clone()), draft(&core, "Back", "1m 50%").await)
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );

    // Reopen on the same data dir: the saved workout is there, as saved.
    drop(core);
    let core = Core::open(config(dir.path())).unwrap();
    let list = core.workouts_list().await.unwrap();
    assert_eq!(list.len(), builtins.len() + 1);
    let d = core.workout_get(id.clone()).await.unwrap();
    assert_eq!(d.workout.name, "Openers v2");
    assert_eq!(d.dsl, "\"Go\" 3m 70%");
}

/// ADR-0008 §2.6: unused variables are kept. A draft's declarations, used or not, are stored
/// with its tree, read back after a reopen, and kept by an outline edit (#731), which prints
/// the edited tree with them and reads that text back.
#[tokio::test(start_paused = true)]
async fn declarations_used_or_not_survive_save_reopen_and_an_outline_edit() {
    const TEXT: &str = "$spare = 5w\n$sst = 90%\n\n\"Go\" 5m $sst\n\"Easy\" 1m 50%";
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(config(dir.path())).unwrap();
    let id = core
        .workout_save(None, draft(&core, "Vars", TEXT).await)
        .await
        .unwrap();
    assert_eq!(core.workout_get(id.clone()).await.unwrap().dsl, TEXT);

    drop(core);
    let core = Core::open(config(dir.path())).unwrap();
    let d = core.workout_get(id.clone()).await.unwrap();
    assert_eq!(d.dsl, TEXT, "the declarations are stored with the tree");
    let names: Vec<_> = d.workout.vars.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(names, ["spare", "sst"]);

    // An outline edit: delete the last block, print the tree with the workout's
    // declarations, read it back and save what was read.
    let mut edited = d.workout.nodes.clone();
    edited.pop();
    let printed = core
        .print_dsl(d.workout.vars.clone(), edited)
        .await
        .unwrap();
    assert_eq!(printed, "$spare = 5w\n$sst = 90%\n\n\"Go\" 5m $sst");
    core.workout_save(Some(id.clone()), draft(&core, "Vars", &printed).await)
        .await
        .unwrap();
    let d = core.workout_get(id).await.unwrap();
    assert_eq!(d.dsl, printed, "the unused $spare is kept");

    // A tree whose declarations were left out still refuses, typed, rather than storing
    // a tree that cannot compile.
    let (_, nodes) = parsed(&core, TEXT).await;
    let refused = core
        .workout_save(
            None,
            WorkoutDraft {
                name: "No vars".into(),
                ftp: 250.0,
                nodes,
                vars: Vec::new(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::InvalidInput);
    assert!(refused.message.contains("sst"), "{}", refused.message);
}

#[tokio::test(start_paused = true)]
async fn save_and_delete_refuse_what_the_library_does_not_take() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(config(dir.path())).unwrap();
    let refused = |r: Result<String, crank_core::ApiError>| r.unwrap_err();

    for name in ["", "   "] {
        let e = refused(
            core.workout_save(None, draft(&core, name, "1m 50%").await)
                .await,
        );
        assert_eq!(
            (e.code, e.message.as_str()),
            (ErrorCode::InvalidInput, "a workout needs a name")
        );
    }
    let long = "x".repeat(121);
    let e = refused(
        core.workout_save(None, draft(&core, &long, "1m 50%").await)
            .await,
    );
    assert_eq!(e.code, ErrorCode::InvalidInput);
    // 120 characters (not bytes) is the limit.
    core.workout_save(None, draft(&core, &"é".repeat(120), "1m 50%").await)
        .await
        .unwrap();

    // Built-ins are read-only.
    let e = refused(
        core.workout_save(
            Some(SENSOR_CHECK.into()),
            draft(&core, "Mine", "1m 50%").await,
        )
        .await,
    );
    assert_eq!(e.code, ErrorCode::InvalidInput);
    assert!(e.message.contains("read-only"), "{}", e.message);
    assert_eq!(
        core.workout_delete(SENSOR_CHECK.into())
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidInput
    );
    assert_eq!(
        core.workout_get(SENSOR_CHECK.into())
            .await
            .unwrap()
            .workout
            .name,
        "Sensor check (3 min)"
    );

    // An error-severity issue is refused with its message, as ride_load refuses it; a
    // warning is saved.
    let mut bad = draft(&core, "No FTP", "1m 50%").await;
    bad.ftp = 0.0;
    let e = refused(core.workout_save(None, bad).await);
    assert_eq!(
        (e.code, e.message.as_str()),
        (ErrorCode::InvalidInput, "FTP must be positive")
    );
    let warned = draft(&core, "Long, no cool-down", "25m 60%").await;
    let id = core.workout_save(None, warned).await.unwrap();
    let issues = core.workout_get(id).await.unwrap().compiled.issues;
    assert!(
        !issues.is_empty() && issues.iter().all(|i| i.severity == Severity::Warning),
        "{issues:?}"
    );

    // A tree that does not compile at all (a nonfinite FTP) is refused.
    let mut nan = draft(&core, "NaN", "1m 50%").await;
    nan.ftp = f64::NAN;
    assert_eq!(
        refused(core.workout_save(None, nan).await).code,
        ErrorCode::InvalidInput
    );

    // Nothing refused was stored: the list has the built-ins and the two saved above.
    assert_eq!(
        core.workouts_list()
            .await
            .unwrap()
            .iter()
            .filter(|w| !w.builtin)
            .count(),
        2
    );
}

#[tokio::test(start_paused = true)]
async fn ride_this_loads_the_saved_workout_by_its_id() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(config(dir.path())).unwrap();
    let found = core.devices_scan(None).await.unwrap();
    let trainer = found.iter().find(|d| d.trainer).unwrap();
    core.device_pair(trainer.id.clone(), DeviceRole::Trainer)
        .await
        .unwrap();
    let id = core
        .workout_save(None, draft(&core, "Short", "\"Go\" 1m 60%").await)
        .await
        .unwrap();
    let loaded = core.ride_load(Some(id.clone())).await.unwrap();
    assert_eq!(loaded.workout_id.as_deref(), Some(id.as_str()));
    assert!(core.ride_status().await.unwrap().status.loaded);
}

/// ADR-0008 §2.8 "Checks": the parser checks a value where a block uses it, so an unused
/// declaration may hold one no literal can write. A workout saved with it opens, compiles and
/// loads; its view shows the value as none.
#[tokio::test(start_paused = true)]
async fn an_unused_value_too_large_to_show_never_refuses_the_workout() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(config(dir.path())).unwrap();
    let found = core.devices_scan(None).await.unwrap();
    let trainer = found.iter().find(|d| d.trainer).unwrap();
    core.device_pair(trainer.id.clone(), DeviceRole::Trainer)
        .await
        .unwrap();
    let text = "$big = 100000000000000000000000000000000000w\n\n10m 50%";
    let id = core
        .workout_save(None, draft(&core, "Big", text).await)
        .await
        .unwrap();
    let detail = core.workout_get(id.clone()).await.unwrap();
    assert_eq!(detail.compiled.vars.len(), 1);
    assert_eq!(detail.compiled.vars[0].value, None);
    let view = core.compile_workout(detail.workout.clone()).await.unwrap();
    assert_eq!(view.vars[0].value, None);
    let loaded = core.ride_load(Some(id.clone())).await.unwrap();
    assert_eq!(loaded.workout_id.as_deref(), Some(id.as_str()));
}

/// #110: a loaded ride runs, and shows, the workout as loaded: editing or deleting the library
/// workout afterwards leaves the ride's plan unchanged, before and after Start.
#[tokio::test(start_paused = true)]
async fn editing_or_deleting_the_workout_leaves_the_loaded_ride_alone() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(config(dir.path())).unwrap();
    let found = core.devices_scan(None).await.unwrap();
    let trainer = found.iter().find(|d| d.trainer).unwrap();
    core.device_pair(trainer.id.clone(), DeviceRole::Trainer)
        .await
        .unwrap();
    let id = core
        .workout_save(
            None,
            draft(&core, "Two", "\"A\" 1m 60%, \"B\" 1m 70%").await,
        )
        .await
        .unwrap();
    let ride = core.ride_load(Some(id.clone())).await.unwrap().ride_id;
    let plan = core.ride_plan(ride.clone()).await.unwrap();
    assert_eq!(
        (plan.ride_id.as_str(), plan.workout.name.as_str()),
        (ride.as_str(), "Two")
    );
    assert_eq!(plan.compiled.blocks.len(), 2);

    // Loaded, not started: an edit changes the library, not the ride.
    core.workout_save(
        Some(id.clone()),
        draft(&core, "Three", "\"A\" 1m 60%, \"B\" 1m 70%, \"C\" 1m 50%").await,
    )
    .await
    .unwrap();
    assert_eq!(
        core.workout_get(id.clone())
            .await
            .unwrap()
            .compiled
            .blocks
            .len(),
        3
    );
    assert_eq!(core.ride_plan(ride.clone()).await.unwrap(), plan);

    // Started, then the workout deleted: the ride still has its plan.
    core.ride_start().await.unwrap();
    core.workout_delete(id.clone()).await.unwrap();
    assert_eq!(core.ride_plan(ride.clone()).await.unwrap(), plan);
    // Another id is not found.
    assert_eq!(
        core.ride_plan("ride-other".into()).await.unwrap_err().code,
        ErrorCode::NotFound
    );
}

/// #793: a workout saved with a variable at one FTP lists, opens and is refused by
/// `ride_load` exactly as its literal twin is after the rider's FTP falls (`$p = 700w`:
/// 280 % at 250 W, 412 % at 170 W). Plausibility is the parser's input check (ADR-0008 §2.8),
/// never a refusal to compile a stored workout; the load refuses the real limit.
#[tokio::test(start_paused = true)]
async fn a_variable_workout_survives_an_ftp_drop_as_its_literal_twin_does() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(config(dir.path())).unwrap();
    let found = core.devices_scan(None).await.unwrap();
    let trainer = found.iter().find(|d| d.trainer).unwrap();
    core.device_pair(trainer.id.clone(), DeviceRole::Trainer)
        .await
        .unwrap();
    core.athlete_set("ftp".into(), 250., None).await.unwrap();
    let with_var = core
        .workout_save(
            None,
            draft(&core, "Var", "$p = 700w\n\n5s $p, 10m 50%").await,
        )
        .await
        .unwrap();
    let with_lit = core
        .workout_save(None, draft(&core, "Lit", "5s 700w, 10m 50%").await)
        .await
        .unwrap();
    core.athlete_set("ftp".into(), 170., None).await.unwrap();

    let list = core.workouts_list().await.expect("the library lists");
    let row = |id: &str| list.iter().find(|w| w.id == id).expect("listed").clone();
    let (v, l) = (row(&with_var), row(&with_lit));
    assert_eq!((v.error.as_deref(), l.error.as_deref()), (None, None));
    assert_eq!((v.total_s, v.tss, v.ftp), (l.total_s, l.tss, l.ftp));

    let v = core.workout_get(with_var.clone()).await.expect("opens");
    let l = core.workout_get(with_lit.clone()).await.expect("opens");
    // Node ids differ (each parse numbers its own); everything else is the same.
    let without_ids = |d: &crank_core::WorkoutDetail| -> Vec<_> {
        d.compiled
            .issues
            .iter()
            .map(|i| (i.kind, i.severity, i.message.clone()))
            .collect()
    };
    assert_eq!(without_ids(&v), without_ids(&l));
    let blocking: Vec<_> = v
        .compiled
        .issues
        .iter()
        .filter(|i| i.severity == Severity::Error)
        .map(|i| i.message.as_str())
        .collect();
    assert_eq!(blocking, ["Target 700 W exceeds max 680 W"]);

    // What the rider sees on Ride this: the same refusal, the device limit at 4 × FTP.
    let refusal = |id: String| async {
        let e = core.ride_load(Some(id)).await.unwrap_err();
        (e.code, e.message)
    };
    let expected = (
        ErrorCode::InvalidInput,
        "Target 700 W exceeds max 680 W".to_owned(),
    );
    assert_eq!(refusal(with_var).await, expected);
    assert_eq!(refusal(with_lit).await, expected);
}

/// #793: a stored workout that does not compile (only a tree written by another build can be
/// one: saving refuses it) is a row of its own with the reason, never a failure of the whole
/// library; opening it answers the same reason and deleting it still works.
#[tokio::test(start_paused = true)]
async fn a_stored_workout_that_does_not_compile_is_an_error_row() {
    use crank_domain::workout::{Num, PowerTarget, StepEnd, StepNode, Workout};
    let dir = tempfile::tempdir().unwrap();
    {
        let store = crank_store::Store::open_owner(dir.path()).unwrap();
        let broken = Workout {
            id: "workout-broken".into(),
            name: "Broken".into(),
            ftp: 250.,
            nodes: vec![WorkoutNode::Step(StepNode {
                id: "s1".into(),
                label: None,
                end: StepEnd::Time { s: 60.0.into() },
                target: PowerTarget::PctFtp {
                    value: Num::var("gone"),
                },
                cadence: None,
            })],
            vars: Vec::new(),
        };
        store
            .insert_workout(
                crank_store::WorkoutTreeJson::new(&broken).unwrap(),
                "1m $gone".into(),
                1,
            )
            .unwrap();
    }
    let core = Core::open(config(dir.path())).unwrap();
    let ok = core
        .workout_save(None, draft(&core, "Fine", "1m 50%").await)
        .await
        .unwrap();

    let list = core.workouts_list().await.expect("the library lists");
    let broken = list
        .iter()
        .find(|w| w.id == "workout-broken")
        .expect("listed");
    assert_eq!((broken.name.as_str(), broken.builtin), ("Broken", false));
    assert_eq!((broken.total_s, broken.tss), (None, None));
    let reason = broken.error.clone().expect("its reason");
    // The app's design fixture shows this text (workoutsBackend.ts `BROKEN`).
    assert_eq!(
        reason,
        "stored workout \"workout-broken\" does not compile: workout does not compile: \
         Resolve: Unknown variable '$gone'"
    );
    let fine = list.iter().find(|w| w.id == ok).expect("listed");
    assert_eq!(fine.error, None);
    assert!(list.iter().filter(|w| w.builtin).all(|w| w.error.is_none()));

    let e = core.workout_get("workout-broken".into()).await.unwrap_err();
    assert_eq!((e.code, e.message), (ErrorCode::Storage, reason));
    core.workout_delete("workout-broken".into()).await.unwrap();
    assert!(
        core.workouts_list()
            .await
            .unwrap()
            .iter()
            .all(|w| w.id != "workout-broken")
    );
}

/// The text of each span of `d`'s nodes in its `dsl` (UTF-16 offsets).
fn heads(d: &crank_core::WorkoutDetail) -> Vec<String> {
    let units: Vec<u16> = d.dsl.encode_utf16().collect();
    d.spans
        .iter()
        .map(|s| {
            let (from, len) = (s.offset as usize, s.length as usize);
            String::from_utf16(&units[from..from + len]).expect("a span on chars")
        })
        .collect()
}

/// ADR-0011 §2.3: `workout_get` answers the head span of each node in its text, as parsing that
/// text answers them, for the built-ins and the rider's workouts; a target the athlete's FTP has
/// since made implausible does not stop it (positions do not depend on the FTP), while the
/// editor's own parse at that FTP still reports it.
#[tokio::test(start_paused = true)]
async fn workout_get_answers_each_nodes_span_in_its_text() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(config(dir.path())).unwrap();
    core.athlete_set("ftp".into(), 250., None).await.unwrap();
    for w in core.workouts_list().await.unwrap() {
        let d = core.workout_get(w.id.clone()).await.unwrap();
        let DslParse::Parsed { spans, .. } = core.parse_dsl(d.dsl.clone(), 250.).await.unwrap()
        else {
            panic!("{} reads back", w.id)
        };
        assert!(!d.spans.is_empty(), "{}", w.id);
        assert_eq!(d.spans, spans, "{}", w.id);
    }
    let id = core
        .workout_save(
            None,
            draft(
                &core,
                "Sets",
                "$on = 1m\n\n\"Go 🚲\" 2m 70%, 3x[!last](\"On\" $on 120%, 1m 50%)",
            )
            .await,
        )
        .await
        .unwrap();
    let d = core.workout_get(id).await.unwrap();
    assert_eq!(heads(&d), ["2m 70%", "3x[!last]", "$on 120%", "1m 50%"]);

    let hard = core
        .workout_save(None, draft(&core, "Hard", "5s 700w, 10m 50%").await)
        .await
        .unwrap();
    core.athlete_set("ftp".into(), 170., None).await.unwrap();
    let d = core.workout_get(hard).await.expect("opens");
    assert_eq!(heads(&d), ["5s 700w", "10m 50%"]);
    assert!(matches!(
        core.parse_dsl(d.dsl.clone(), 170.).await.unwrap(),
        DslParse::Invalid { .. }
    ));
}

/// A tree that compiles can print to a text that does not read back (printing rounds to what
/// the DSL writes: a 0.4 s step prints `0s`, which the parser refuses). `workout_get` still
/// answers it, with no spans, so the editor and a ride (Ride.tsx reads `workout_get`) open it.
#[tokio::test(start_paused = true)]
async fn workout_get_answers_a_tree_whose_text_does_not_read_back_without_spans() {
    use crank_domain::workout::{Num, StepEnd};
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(config(dir.path())).unwrap();
    let mut d = draft(&core, "Blip", "1s 120%, 10m 50%").await;
    let WorkoutNode::Step(s) = &mut d.nodes[0] else {
        panic!("a step")
    };
    s.end = StepEnd::Time { s: Num::Lit(0.4) };
    let id = core.workout_save(None, d).await.expect("it compiles");
    let got = core.workout_get(id).await.expect("it loads");
    assert!(got.dsl.starts_with("0s 120%"), "{}", got.dsl);
    assert!(matches!(
        core.parse_dsl(got.dsl.clone(), 250.).await.unwrap(),
        DslParse::Invalid { .. }
    ));
    assert!(got.spans.is_empty());
    assert_eq!(
        got.compiled.blocks.len(),
        2,
        "its compiled view is answered"
    );
}
