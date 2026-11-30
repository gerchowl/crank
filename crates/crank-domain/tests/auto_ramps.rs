//! Auto ramps pinned to the neighbouring block (ADR-0008 §2.1–§2.5, §2.14; #743): syntax and
//! printing, pin resolution per occurrence, progression and phase, and the `AutoRamp*` issues.
//! The properties of §5 are in `auto_ramp_properties.rs`.
//!
//! Kinds, phases and the `pinned*` flags are read from the serialised contract, so this file
//! also builds against a tree without auto ramps and fails there at run time.
use crank_domain::workout::{
    CompileOptions, CompiledWorkout, DslDoc, DslError, PowerTarget, StepEnd, StepNode, Workout,
    WorkoutNode, compile_workout, parse_dsl, print_dsl,
};
use serde_json::{Value, json};

/// FTP 200 W: 1 % FTP is 2 W.
const FTP: f64 = 200.0;

fn parse(text: &str) -> Result<DslDoc, DslError> {
    let mut next = 0;
    parse_dsl(text, FTP, &mut || {
        next += 1;
        format!("n{next}")
    })
}
fn workout(nodes: Vec<WorkoutNode>) -> Workout {
    Workout {
        id: "w".into(),
        name: "w".into(),
        ftp: FTP,
        nodes,
        vars: Vec::new(),
    }
}
fn compile_doc(doc: &DslDoc) -> CompiledWorkout {
    let w = Workout {
        vars: doc.vars.clone(),
        ..workout(doc.nodes.clone())
    };
    compile_workout(&w, &CompileOptions::default()).expect("compiles")
}
fn compile(text: &str) -> CompiledWorkout {
    compile_doc(&parse(text).unwrap_or_else(|e| panic!("{text}: {e}")))
}
/// Each block as `(power_from, power_to, phase, pinned_from, pinned_to)`.
fn blocks(c: &CompiledWorkout) -> Vec<(f64, f64, String, bool, bool)> {
    c.blocks
        .iter()
        .map(|b| {
            let v = serde_json::to_value(b).expect("serialisable");
            let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
            (
                b.power_from,
                b.power_to,
                v["phase"].as_str().expect("phase").to_owned(),
                flag("pinnedFrom"),
                flag("pinnedTo"),
            )
        })
        .collect()
}
/// Each issue as `(kind, severity, node_id, message)`.
fn issues(c: &CompiledWorkout) -> Vec<(String, String, Option<String>, String)> {
    c.issues
        .iter()
        .map(|i| {
            let v = serde_json::to_value(i).expect("serialisable");
            (
                v["kind"].as_str().expect("kind").to_owned(),
                v["severity"].as_str().expect("severity").to_owned(),
                i.node_id.clone(),
                i.message.clone(),
            )
        })
        .collect()
}
fn auto_issues(c: &CompiledWorkout) -> Vec<(String, String, Option<String>, String)> {
    issues(c)
        .into_iter()
        .filter(|i| i.0.starts_with("auto_ramp"))
        .collect()
}
/// `(power_from, power_to)` of every block.
fn powers(c: &CompiledWorkout) -> Vec<(f64, f64)> {
    c.blocks
        .iter()
        .map(|b| (b.power_from, b.power_to))
        .collect()
}
fn phases(c: &CompiledWorkout) -> Vec<String> {
    blocks(c).into_iter().map(|b| b.2).collect()
}

// ---- syntax and printing (§2.1, §2.11, §2.14) ------------------------------------------------

#[test]
fn the_three_forms_parse_and_print_as_written() {
    for (text, from, to) in [
        ("5m ramp auto-75%", json!(null), json!(75.0)),
        ("5m ramp 45%-auto", json!(45.0), json!(null)),
        ("5m ramp auto-auto", json!(null), json!(null)),
        ("5m ramp 45.125%-auto", json!(45.125), json!(null)),
    ] {
        let doc = parse(text).unwrap_or_else(|e| panic!("{text}: {e}"));
        let v = serde_json::to_value(&doc.nodes[0]).expect("serialisable");
        assert_eq!(
            v["target"],
            json!({"kind": "auto_ramp", "from": from, "to": to}),
            "{text}"
        );
        assert_eq!(print_dsl(&doc.vars, &doc.nodes), text);
    }
}

#[test]
fn auto_is_case_insensitive_and_prints_lower_case() {
    let doc = parse("5m RAMP Auto-75%, 5m ramp 45%-AUTO").expect("parses");
    assert_eq!(
        print_dsl(&doc.vars, &doc.nodes),
        "5m ramp auto-75%\n5m ramp 45%-auto"
    );
}

#[test]
fn a_variable_end_beside_auto_keeps_its_name() {
    let text = "$wu = 45%\n$cd = 40%\n\n10m ramp $wu-auto\n5m 95%\n5m ramp auto-$cd";
    let doc = parse(text).expect("parses");
    assert_eq!(print_dsl(&doc.vars, &doc.nodes), text);
    let c = compile_doc(&doc);
    assert_eq!(powers(&c), [(90.0, 190.0), (190.0, 190.0), (190.0, 80.0)]);
}

#[test]
fn a_workout_without_auto_prints_and_compiles_as_before() {
    let text = "\"Warm-up\" 8m ramp 45-75% 90rpm\n3m 60%\n\"VO2 sets\" 3x[+5w](5x(30s 125%, 15s 50%), \"Recover\" hr<118 2m..4m 40%)\n\"Threshold\" 2x[!last](4m 95% 90-95rpm, 2m 55%)\n\"Cool-down\" 5m ramp 60-40%";
    let doc = parse(text).expect("parses");
    assert_eq!(print_dsl(&doc.vars, &doc.nodes), text);
    let c = compile_doc(&doc);
    let json = serde_json::to_string(&c).expect("serialisable");
    assert!(!json.contains("pinned"), "{json}");
    assert!(blocks(&c).iter().all(|b| !b.3 && !b.4));
}

#[test]
fn a_compiled_block_stored_before_pins_reads_unchanged() {
    let stored = json!({
        "path": [0], "iteration": [], "nodeId": "a", "startS": 0.0, "durS": 60.0,
        "powerFrom": 100.0, "powerTo": 150.0, "phase": "warmup"
    });
    let block: crank_domain::workout::FlatBlock =
        serde_json::from_value(stored.clone()).expect("reads");
    assert_eq!(serde_json::to_value(&block).expect("serialisable"), stored);
}

fn error(text: &str) -> (String, String, (usize, usize)) {
    let e = parse(text).expect_err(text);
    let kind = serde_json::to_value(&e.kind).expect("serialisable")["kind"]
        .as_str()
        .expect("kind")
        .to_owned();
    (kind, e.message, (e.offset, e.length))
}
fn at(text: &str, needle: &str) -> (usize, usize) {
    let i = text
        .find(needle)
        .unwrap_or_else(|| panic!("{needle} in {text}"));
    (
        text[..i].encode_utf16().count(),
        needle.encode_utf16().count(),
    )
}

#[test]
fn every_auto_parse_error_has_its_kind_message_and_span() {
    let rows: [(&str, &str, &str, &str); 9] = [
        (
            "5m ramp 45-auto",
            "missing_percent",
            "Write the % on the number in a ramp with 'auto', e.g. ramp 45%-auto",
            "45-auto",
        ),
        (
            "5m ramp auto-75",
            "missing_percent",
            "Write the % on the number in a ramp with 'auto', e.g. ramp auto-75%",
            "auto-75",
        ),
        (
            "5m auto",
            "auto_outside_ramp",
            "'auto' is only a ramp end, e.g. ramp auto-75%",
            "auto",
        ),
        (
            "5m auto-80%",
            "auto_outside_ramp",
            "'auto' is only a ramp end, e.g. ramp auto-75%",
            "auto",
        ),
        (
            "5m 60%-Auto",
            "auto_outside_ramp",
            "'auto' is only a ramp end, e.g. ramp auto-75%",
            "Auto",
        ),
        (
            "$a = 50%\n5m $a-auto",
            "auto_outside_ramp",
            "'auto' is only a ramp end, e.g. ramp auto-75%",
            "auto",
        ),
        (
            "$p = 250w\n5m ramp $p-auto",
            "variable_type_mismatch",
            "'$p' is in watts; a ramp is in % FTP",
            "$p-auto",
        ),
        (
            "5m ramp 450%-auto",
            "implausible_power",
            "450 % FTP is implausible (max 400 %)",
            "450%-auto",
        ),
        (
            "5m ramp auto-$nope",
            "unknown_variable",
            "Unknown variable '$nope' — declare it before the first block, e.g. $nope = 95%",
            "$nope",
        ),
    ];
    for (text, kind, message, needle) in rows {
        assert_eq!(
            error(text),
            (kind.to_owned(), message.to_owned(), at(text, needle)),
            "{text}"
        );
    }
}

// ---- pin resolution, one golden per neighbour case (§2.2) ------------------------------------

#[test]
fn a_steady_step_in_percent_and_in_watts() {
    let c = compile("5m 50%, 2m ramp auto-90%, 3m 150w, 2m ramp 60%-auto, 5m 55w");
    assert_eq!(
        powers(&c),
        [
            (100.0, 100.0),
            (100.0, 180.0),
            (150.0, 150.0),
            (120.0, 55.0),
            (55.0, 55.0)
        ]
    );
    let b = blocks(&c);
    assert_eq!((b[1].3, b[1].4), (true, false));
    assert_eq!((b[3].3, b[3].4), (false, true));
    assert!(auto_issues(&c).is_empty());
}

#[test]
fn a_range_gives_its_midpoint() {
    let c = compile("5m 50-70%, 2m ramp auto-90%, 2m ramp 30%-auto, 5m 41-46%");
    assert_eq!(
        powers(&c)[1..3],
        [(120.0, 180.0), (60.0, 87.0)],
        "{:?}",
        powers(&c)
    );
}

#[test]
fn an_explicit_ramp_gives_its_adjacent_end() {
    let c = compile("5m ramp 40-60%, 2m ramp auto-90%, 2m ramp 30%-auto, 5m ramp 70-50%");
    assert_eq!(powers(&c)[1..3], [(120.0, 180.0), (60.0, 140.0)]);
}

#[test]
fn an_auto_start_after_an_auto_ramps_number_end() {
    let c = compile("5m ramp 40-80%, 5m ramp auto-60%, 5m ramp auto-90%");
    assert_eq!(powers(&c), [(80.0, 160.0), (160.0, 120.0), (120.0, 180.0)]);
    assert!(auto_issues(&c).is_empty());
}

#[test]
fn a_bridge_between_two_steady_blocks() {
    let c = compile("5m 50%, 30s ramp auto-auto, 10m 95%");
    let b = blocks(&c);
    assert_eq!((b[1].0, b[1].1, b[1].3, b[1].4), (100.0, 190.0, true, true));
    assert!(auto_issues(&c).is_empty());
}

#[test]
fn a_repeat_after_gives_its_first_child_in_iteration_zero() {
    let c = compile("5m 50%, 2m ramp 40%-auto, 3x[+10w](4m 100%, 2m 50%), 5m 40%");
    assert_eq!(Some(c.blocks[1].power_to), Some(200.0));
}

#[test]
fn a_repeat_before_gives_the_last_played_block() {
    // `!last` skips the last child on the final iteration: the second-last child is played last.
    let c = compile("3x[!last](4m 100%, 2m 50%), 5m ramp auto-40%");
    assert_eq!(c.blocks.last().map(|b| b.power_from), Some(200.0));
    let c = compile("3x(4m 100%, 2m 50%), 5m ramp auto-40%");
    assert_eq!(c.blocks.last().map(|b| b.power_from), Some(100.0));
    // Progression included: the last iteration's progressed power (200 W + 2 × 5 W).
    let c = compile("3x[+5w](2m 50%, 4m 100%), 5m ramp auto-40%");
    assert_eq!(c.blocks.last().map(|b| b.power_from), Some(210.0));
}

#[test]
fn an_auto_ramp_as_a_repeats_first_child() {
    let c = compile("5m 60%, 3x(1m ramp auto-120%, 2m 50%), 5m 40%");
    let starts: Vec<f64> = c.blocks.iter().map(|b| b.power_from).collect();
    // Iteration 0 from the block before the repeat, later ones from the previous rest.
    assert_eq!(
        starts,
        [120.0, 120.0, 100.0, 100.0, 100.0, 100.0, 100.0, 80.0]
    );
}

#[test]
fn an_auto_ramp_as_a_repeats_last_child() {
    let c = compile("5m 50%, 3x(4m 100%, 2m ramp 60%-auto), 5m 40%");
    let ramps: Vec<(f64, f64)> = c.blocks[2..7]
        .iter()
        .step_by(2)
        .map(|b| (b.power_from, b.power_to))
        .collect();
    // Earlier iterations lead into the next iteration's first child, the last one into the cool-down.
    assert_eq!(ramps, [(120.0, 200.0), (120.0, 200.0), (120.0, 80.0)]);
}

#[test]
fn with_last_the_final_ramp_meets_the_block_after_the_repeat() {
    let c = compile("3x[!last](4m 100%, 1m ramp 100%-auto, 2m 50%), 5m 40%");
    let ramps: Vec<(f64, f64)> = c
        .blocks
        .iter()
        .filter(|b| b.dur_s.to_bits() == 60.0_f64.to_bits())
        .map(|b| (b.power_from, b.power_to))
        .collect();
    // Iteration 2's rest is skipped, so its ramp meets the cool-down.
    assert_eq!(ramps, [(200.0, 100.0), (200.0, 100.0), (200.0, 80.0)]);
}

#[test]
fn an_hr_recovery_neighbour_gives_its_planned_power() {
    let c = compile(
        "5m 100%, hr<118 2m..4m 40%, 2m ramp auto-60%, 2m ramp 90%-auto, hr<118 2m..4m 45%",
    );
    assert_eq!(powers(&c)[2], (80.0, 120.0));
    assert_eq!(powers(&c)[3], (180.0, 90.0));
}

#[test]
fn a_pinned_ramp_is_never_progressed() {
    // The number end (90 % = 180 W) stays as written; the pinned end follows the progressed
    // 4 min (+10 W and +2 % per rep).
    let c = compile("5m 50%, 3x[+10w, +2%](1m ramp 90%-auto, 4m 100%), 5m 40%");
    let ramps: Vec<(f64, f64)> = c.blocks[1..7]
        .iter()
        .step_by(2)
        .map(|b| (b.power_from, b.power_to))
        .collect();
    assert_eq!(ramps, [(180.0, 200.0), (180.0, 214.0), (180.0, 228.0)]);
    let starts: Vec<f64> = c.blocks[2..7]
        .iter()
        .step_by(2)
        .map(|b| b.power_from)
        .collect();
    assert_eq!(starts, [200.0, 214.0, 228.0]);
}

// ---- phase from the number ends only (§2.4) -------------------------------------------------

#[test]
fn phase_comes_from_the_number_ends_only() {
    // `ramp 90%-auto` is work, as an explicit ramp's maximum would be.
    assert_eq!(
        phases(&compile("5m 50%, 2m ramp 90%-auto, 5m 60%")),
        ["warmup", "work", "cooldown"]
    );
    // `ramp 40%-auto` is easy although its pinned end is 100 %.
    assert_eq!(
        phases(&compile("5m 50%, 2m ramp 40%-auto, 5m 100%, 5m 40%")),
        ["warmup", "warmup", "work", "cooldown"]
    );
    // `ramp auto-auto` is never work, also between two work blocks.
    assert_eq!(
        phases(&compile("5m 85%, 1m ramp auto-auto, 5m 100%, 5m 40%")),
        ["work", "recovery", "work", "cooldown"]
    );
    assert_eq!(
        phases(&compile("5m 50%, 1m ramp auto-auto, 5m 100%, 5m 40%")),
        ["warmup", "warmup", "work", "cooldown"]
    );
}

#[test]
fn a_label_still_forces_the_phase() {
    assert_eq!(
        phases(&compile("\"Warm\" 5m ramp 90%-auto, 5m 100%, 5m 40%")),
        ["warmup", "work", "cooldown"]
    );
    assert_eq!(
        phases(&compile("5m 100%, \"Cool\" 5m ramp auto-auto, 5m 40%")),
        ["work", "cooldown", "cooldown"]
    );
    assert_eq!(
        phases(&compile(
            "5m 50%, \"Warm-up\" 5m ramp 40%-auto, 5m 100%, 5m 40%"
        )),
        ["warmup", "warmup", "work", "cooldown"]
    );
}

#[test]
fn every_bridge_before_the_only_work_block_is_warm_up() {
    let c = compile("10m 50%, 3x(4m 60%, 1m ramp auto-auto), 5m 90%");
    assert_eq!(
        phases(&c),
        [
            "warmup", "warmup", "warmup", "warmup", "warmup", "warmup", "warmup", "work"
        ]
    );
    let ramps: Vec<(f64, f64)> = c.blocks[2..7]
        .iter()
        .step_by(2)
        .map(|b| (b.power_from, b.power_to))
        .collect();
    assert_eq!(ramps, [(120.0, 120.0), (120.0, 120.0), (120.0, 180.0)]);
}

#[test]
fn the_95_percent_fallback_counts_number_ends_only() {
    // No block at 80 %: the ramp counts as 70 % and is work with the 72 %.
    let c = compile("10m 50%, 2m ramp 70%-auto, 5m 72%");
    assert_eq!(phases(&c), ["warmup", "work", "work"]);
    assert_eq!(powers(&c)[1], (140.0, 144.0));
    // `ramp auto-auto` takes no part: it neither sets the strongest value nor becomes work.
    let c = compile("10m 50%, 2m ramp auto-auto, 5m 72%");
    assert_eq!(phases(&c), ["warmup", "warmup", "work"]);
    // A pinned end never counts: `ramp 30%-auto` counts as 30 %, not as the 72 % it meets.
    let c = compile("10m 50%, 2m ramp 30%-auto, 5m 72%");
    assert_eq!(phases(&c), ["warmup", "warmup", "work"]);
}

// ---- errors (§2.3) ---------------------------------------------------------------------------

fn issue(kind: &str, node: &str, message: &str) -> (String, String, Option<String>, String) {
    (
        kind.into(),
        "error".into(),
        Some(node.into()),
        message.into(),
    )
}

#[test]
fn a_facing_pair_is_reported_once_on_the_first_ramp_naming_the_second() {
    let c = compile("5m ramp 40%-auto, 5m ramp auto-auto, 10m 95%");
    let first = c.blocks[0].node_id.clone();
    assert_eq!(
        auto_issues(&c),
        [issue(
            "auto_ramp_facing",
            &first,
            "This ramp's 'auto' end meets the 'auto' start of the next ramp ('5m ramp auto-auto') — give one of these ends a number"
        )]
    );
    let c = compile("5m ramp 40%-auto, \"Bridge\" 5m ramp auto-auto, 10m 95%");
    assert!(
        auto_issues(&c)[0].3.contains("('Bridge')"),
        "{:?}",
        auto_issues(&c)
    );
}

#[test]
fn a_ramp_pinned_to_itself_across_a_repeat_is_reported_once() {
    let c = compile("5m 50%, 3x(1m ramp auto-auto), 5m 40%");
    let ramp = c.blocks[1].node_id.clone();
    assert_eq!(
        auto_issues(&c),
        [issue(
            "auto_ramp_facing",
            &ramp,
            "This ramp is pinned to itself across the repeat: its 'auto' end meets its own 'auto' start in the next iteration — give one of them a number"
        )]
    );
}

#[test]
fn a_facing_pair_across_the_iteration_boundary_names_the_other_node() {
    let c = compile("5m 50%, 3x(1m ramp auto-80%, 2m ramp 50%-auto), 5m 40%");
    let second = c.blocks[2].node_id.clone();
    assert_eq!(
        auto_issues(&c),
        [issue(
            "auto_ramp_facing",
            &second,
            "This ramp's 'auto' end meets the 'auto' start of the next ramp ('1m ramp auto-80%') — give one of these ends a number"
        )]
    );
    // The seams to the blocks around the repeat still resolve.
    assert_eq!(Some(c.blocks[1].power_from), Some(100.0));
    assert_eq!(Some(c.blocks[6].power_to), Some(80.0));
}

#[test]
fn no_block_before_the_first_or_after_the_last() {
    let c = compile("5m ramp auto-80%, 5m 50%");
    let id = c.blocks[0].node_id.clone();
    assert_eq!(
        auto_issues(&c),
        [issue(
            "auto_ramp_no_neighbour",
            &id,
            "Ramp start 'auto' has no block before it — give the start a number, e.g. ramp 40%-auto"
        )]
    );
    // Drawn at its other end (display only, §2.3).
    assert_eq!(powers(&c)[0], (160.0, 160.0));
    let c = compile("5m 50%, 5m ramp 80%-auto");
    let id = c.blocks[1].node_id.clone();
    assert_eq!(
        auto_issues(&c),
        [issue(
            "auto_ramp_no_neighbour",
            &id,
            "Ramp end 'auto' has no block after it — give the end a number, e.g. ramp auto-40%"
        )]
    );
    assert_eq!(powers(&c)[1], (160.0, 160.0));
    // The last iteration's end of a repeat that ends the workout.
    let c = compile("5m 50%, 3x(4m 100%, 2m ramp 60%-auto)");
    assert_eq!(auto_issues(&c).len(), 1);
    assert_eq!(Some(c.blocks[6].power_to), Some(120.0));
    assert_eq!(Some(c.blocks[4].power_to), Some(200.0));
}

#[test]
fn free_and_heart_rate_neighbours_have_no_planned_power() {
    let free = "Ramp 'auto' cannot follow or lead into a free ride block: it has no planned power";
    let hr = "Ramp 'auto' cannot follow or lead into a heart-rate block: its power is set during the ride";
    for (text, at, message) in [
        ("5m free, 5m ramp auto-80%, 5m 50%", 1, free),
        ("5m 50%, 5m ramp 80%-auto, 5m free", 1, free),
        ("5m 140bpm, 5m ramp auto-80%, 5m 50%", 1, hr),
        ("5m 50%, 5m ramp 80%-auto, hr<118 2m..4m 140bpm", 1, hr),
    ] {
        let c = compile(text);
        let id = c.blocks[at].node_id.clone();
        assert_eq!(
            auto_issues(&c),
            [issue("auto_ramp_unplanned_neighbour", &id, message)],
            "{text}"
        );
        assert_eq!(powers(&c)[at], (160.0, 160.0), "{text}");
    }
    // A bridge with one end resolved is drawn flat at it; with none at 50 % FTP.
    let c = compile("5m free, 1m ramp auto-auto, 5m 60%");
    assert_eq!(powers(&c)[1], (120.0, 120.0));
    let c = compile("5m free, 1m ramp auto-auto, 5m free");
    assert_eq!(powers(&c)[1], (100.0, 100.0));
    assert_eq!(auto_issues(&c).len(), 1, "once per node and kind");
}

#[test]
fn an_auto_ramp_without_an_auto_end_is_refused() {
    let mut w = workout(vec![WorkoutNode::Step(StepNode {
        id: "x".into(),
        label: None,
        end: StepEnd::Time { s: 300.0.into() },
        target: PowerTarget::Ramp {
            from: 40.0.into(),
            to: 80.0.into(),
        },
        cadence: None,
    })]);
    let mut v = serde_json::to_value(&w).expect("serialisable");
    v["nodes"][0]["target"] = json!({"kind": "auto_ramp", "from": 40, "to": 80});
    w = serde_json::from_value(v).expect("an auto ramp with two numbers deserialises");
    let c = compile_workout(&w, &CompileOptions::default()).expect("compiles");
    assert_eq!(
        auto_issues(&c),
        [issue("auto_ramp_not_pinned", "x", "Ramp has no 'auto' end")]
    );
    assert_eq!(powers(&c), [(80.0, 160.0)]);
}
