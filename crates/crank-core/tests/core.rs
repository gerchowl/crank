//! Facade acceptance for devices and workouts (#34 B1, ADR-0001 §4) on the simulator.
use crank_core::{ApiError, Core, CoreConfig, DeviceMode, DeviceRole, EngineHost, ErrorCode};
use crank_devices::sim::SimConfig;
use crank_engine::VirtualClock;
use std::{path::Path, sync::Arc};

fn config(dir: &Path) -> CoreConfig {
    CoreConfig {
        data_dir: dir.into(),
        devices: DeviceMode::Sim(SimConfig::default()),
        clock: Some(Arc::new(VirtualClock::new(1))),
        engine_host: EngineHost::Task,
    }
}
fn code(e: &ApiError) -> ErrorCode {
    e.code
}

#[tokio::test(start_paused = true)]
async fn scan_pair_forget_and_links_on_the_sim() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(config(dir.path())).unwrap();
    let info = core.core_ready().await.unwrap();
    assert!(info.sim, "sim is a runtime config: no hardware is touched");
    assert!(info.schema_version >= 1);

    let found = core.devices_scan(None).await.unwrap();
    assert_eq!(found.len(), 2);
    assert!(found.iter().all(|d| !d.paired));
    let trainer = found.iter().find(|d| d.trainer).unwrap().clone();
    let strap = found.iter().find(|d| d.heart_rate).unwrap().clone();

    let t = core
        .device_pair(trainer.id.clone(), DeviceRole::Trainer)
        .await
        .unwrap();
    assert_eq!(
        (t.role, t.id.as_str()),
        (DeviceRole::Trainer, trainer.id.as_str())
    );
    // Pairing releases the device: it can be paired again and scanned again.
    core.device_pair(trainer.id.clone(), DeviceRole::Trainer)
        .await
        .unwrap();
    core.device_pair(strap.id.clone(), DeviceRole::HeartRate)
        .await
        .unwrap();
    assert!(
        core.devices_scan(None)
            .await
            .unwrap()
            .iter()
            .all(|d| d.paired)
    );

    let links = core.device_links().await.unwrap();
    assert_eq!(links.len(), 2);
    assert!(links.iter().all(|l| l.device.is_some() && l.link.is_none()));

    // Forgetting is per role.
    core.device_forget(DeviceRole::HeartRate).await.unwrap();
    let links = core.device_links().await.unwrap();
    assert!(links[0].device.is_some() && links[1].device.is_none());
    assert_eq!(
        code(&core.device_forget(DeviceRole::HeartRate).await.unwrap_err()),
        ErrorCode::NotFound
    );
}

#[tokio::test(start_paused = true)]
async fn pairing_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    {
        let core = Core::open(config(dir.path())).unwrap();
        core.device_pair("trainer".into(), DeviceRole::Trainer)
            .await
            .unwrap();
    }
    let core = Core::open(config(dir.path())).unwrap();
    let links = core.device_links().await.unwrap();
    assert_eq!(links[0].device.as_ref().unwrap().id, "trainer");
}

#[tokio::test(start_paused = true)]
async fn invalid_requests_are_typed_errors() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(config(dir.path())).unwrap();
    assert_eq!(
        code(
            &core
                .device_pair(String::new(), DeviceRole::Trainer)
                .await
                .unwrap_err()
        ),
        ErrorCode::InvalidInput
    );
    assert_eq!(
        code(&core.workout_get("nope".into()).await.unwrap_err()),
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn built_in_workouts_list_and_compile() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(config(dir.path())).unwrap();
    let list = core.workouts_list().await.unwrap();
    assert!(list.len() >= 3);
    for w in &list {
        let d = core.workout_get(w.id.clone()).await.unwrap();
        assert_eq!(d.workout.id, w.id);
        assert!(!d.compiled.blocks.is_empty(), "{}", w.id);
        assert_eq!(w.error, None, "{}", w.id);
        assert_eq!(Some(d.compiled.total_s), w.total_s);
        assert!(!d.dsl.is_empty());
    }
    let check = core
        .workout_get("builtin-sensor-check".into())
        .await
        .unwrap();
    assert_eq!(check.compiled.blocks.len(), 3);
    assert!((check.compiled.total_s - 180.0).abs() < 1e-9);
}

#[test]
fn a_second_core_on_the_same_data_dir_gets_a_typed_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let _first = Core::open(config(dir.path())).unwrap();
    let err = Core::open(config(dir.path())).err().expect("lock is held");
    assert_eq!(err.code, ErrorCode::Conflict);
    assert!(err.message.contains("ride.lock"), "{}", err.message);
}

/// Child half of the two-process test: only runs when the parent sets the data dir.
#[test]
fn lock_contender_child() {
    let Ok(dir) = std::env::var("CRANK_LOCK_CHILD_DIR") else {
        return;
    };
    let err = Core::open(config(Path::new(&dir)))
        .err()
        .expect("lock is held");
    assert_eq!(err.code, ErrorCode::Conflict);
}
#[test]
fn another_process_cannot_take_ride_lock() {
    let dir = tempfile::tempdir().unwrap();
    let _owner = Core::open(config(dir.path())).unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "lock_contender_child", "--nocapture"])
        .env("CRANK_LOCK_CHILD_DIR", dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "child: {status}");
}

/// The editor's commands (#111): parse gives fresh core-owned ids, print is canonical and
/// round-trips, a bad text is an answer with its span, and compile refuses what the domain does.
#[tokio::test]
async fn the_editor_parses_prints_and_compiles_drafts() {
    use crank_core::{DslParse, Workout};
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(config(dir.path())).unwrap();
    let parse = |text: &str| core.parse_dsl(text.into(), 250.0);

    let DslParse::Parsed { nodes, spans, .. } = parse("\"Warm-up\" 90s 50%; 2x(1m 100%, 1m 50%)")
        .await
        .unwrap()
    else {
        panic!("parses");
    };
    // Each node's head, in pre-order, in UTF-16 offsets (ADR-0011 §2.3): label excluded, a
    // repeat's count without its body.
    let span = |offset, length| crank_core::NodeSpan { offset, length };
    assert_eq!(spans, [span(10, 7), span(19, 2), span(22, 7), span(31, 6)]);
    let ids = |nodes: &[crank_core::WorkoutNode]| {
        serde_json::to_value(nodes)
            .unwrap()
            .to_string()
            .split("\"id\":\"")
            .skip(1)
            .map(|s| s.split('"').next().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let first = ids(&nodes);
    assert_eq!(
        first.len(),
        4,
        "a repeat, its two steps and the warm-up: {first:?}"
    );
    assert!(first.iter().all(|id| id.starts_with("dsl-")), "{first:?}");
    let text = core.print_dsl(Vec::new(), nodes.clone()).await.unwrap();
    assert_eq!(text, "\"Warm-up\" 1m30s 50%\n2x(1m 100%, 1m 50%)");
    let DslParse::Parsed { nodes: again, .. } = parse(&text).await.unwrap() else {
        panic!("canonical text parses");
    };
    let second = ids(&again);
    assert!(
        second.iter().all(|id| !first.contains(id)),
        "ids are never reused: {second:?}"
    );
    assert_eq!(
        core.print_dsl(Vec::new(), again).await.unwrap(),
        text,
        "the round trip is byte-identical"
    );

    // "5m 900%": the problem's span selects the offending token.
    assert_eq!(
        serde_json::to_value(parse("3m 60%\n5m 900%").await.unwrap()).unwrap(),
        serde_json::json!({"outcome": "invalid", "problem": {
            "message": "900 % FTP is implausible (max 400 %)", "offset": 10, "length": 4,
            "fixes": []}})
    );
    // ADR-0011 §2.5: a misspelt keyword's checked fix, its tree with fresh ids from the core's
    // own id source; and §2.8: an unused variable's hint with its checked Remove fix.
    let DslParse::Invalid { problem } = parse("5m rmap 50-75%").await.unwrap() else {
        panic!("a typo")
    };
    let [fix] = problem.fixes.as_slice() else {
        panic!("one fix")
    };
    assert_eq!(
        (fix.label.as_str(), fix.result.text.as_str()),
        ("ramp", "5m ramp 50-75%")
    );
    assert_eq!(fix.edits.len(), 1);
    assert_eq!((fix.edits[0].offset, fix.edits[0].length), (3, 4));
    assert!(
        ids(&fix.result.nodes)
            .iter()
            .all(|id| id.starts_with("dsl-") && !first.contains(id))
    );
    let DslParse::Parsed { hints, .. } = parse("$x = 5m\n\n5m 50%").await.unwrap() else {
        panic!("parses")
    };
    assert_eq!(hints.len(), 1);
    assert_eq!(hints[0].message, "$x is declared but not used");
    // The declaration's line goes; the blank line after it stays.
    assert_eq!(hints[0].fixes[0].result.text, "\n5m 50%");

    let workout = |nodes| Workout {
        id: "draft".into(),
        name: "Draft".into(),
        ftp: 250.0,
        nodes,
        vars: Vec::new(),
    };
    let view = core.compile_workout(workout(nodes)).await.unwrap();
    assert_eq!(view.blocks.len(), 5);
    assert!((view.total_s - 330.0).abs() < 1e-9, "{}", view.total_s);
    // Compile refusals the editor can reach from a text that parses.
    for text in ["100000x(1s 50%, 1s 50%)", "200h 50%"] {
        let DslParse::Parsed { nodes, .. } = parse(text).await.unwrap() else {
            panic!("{text} parses");
        };
        let err = core.compile_workout(workout(nodes)).await.unwrap_err();
        assert_eq!(
            code(&err),
            ErrorCode::InvalidInput,
            "{text}: {}",
            err.message
        );
    }
}

/// ADR-0008 §2.5, §2.12: the compiled view carries each declaration's value with its text and
/// says which block ends are pinned; `inline_var` inlines one variable or refuses as a whole.
#[tokio::test]
async fn the_editor_sees_values_pins_and_inlines() {
    use crank_core::{DslParse, Unit, VarView, Workout};
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(config(dir.path())).unwrap();
    let text = "$thr = 95%\n$on = 4m\n$rest = $on / 2\n\n\"Warm-up\" 10m ramp 45%-auto\n\"On\" $on $thr\n\"Off\" $rest 50%";
    let DslParse::Parsed { nodes, vars, .. } = core.parse_dsl(text.into(), 250.0).await.unwrap()
    else {
        panic!("parses");
    };
    let workout = Workout {
        id: "draft".into(),
        name: "Draft".into(),
        ftp: 250.0,
        nodes: nodes.clone(),
        vars: vars.clone(),
    };
    let view = core.compile_workout(workout).await.unwrap();
    let v = |name: &str, unit, value, expr: &str| VarView {
        name: name.into(),
        unit,
        value: Some(value),
        expr: expr.into(),
    };
    assert_eq!(
        view.vars,
        [
            v("thr", Unit::Pct, 95.0, "95%"),
            v("on", Unit::Seconds, 240.0, "4m"),
            v("rest", Unit::Seconds, 120.0, "$on / 2"),
        ]
    );
    // The warm-up's end is pinned to the next block's start; no other end is.
    let pins: Vec<_> = view
        .blocks
        .iter()
        .map(|b| (b.pinned_from, b.pinned_to))
        .collect();
    assert_eq!(pins, [(false, true), (false, false), (false, false)]);

    let inlined = core
        .inline_var(vars.clone(), nodes.clone(), "on".into(), 250.0)
        .await
        .unwrap();
    assert_eq!(
        core.print_dsl(inlined.vars, inlined.nodes).await.unwrap(),
        "$thr = 95%\n$rest = 4m / 2\n\n\"Warm-up\" 10m ramp 45%-auto\n\"On\" 4m $thr\n\"Off\" $rest 50%"
    );
    let err = core
        .inline_var(vars, nodes, "nope".into(), 250.0)
        .await
        .unwrap_err();
    assert_eq!(code(&err), ErrorCode::InvalidInput);
    assert_eq!(err.message, "Unknown variable '$nope'");
}
