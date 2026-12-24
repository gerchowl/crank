//! Ranged repeats in the domain (ADR-0010 §2.2, §2.3, §2.6, §2.8, §2.11; #746): syntax,
//! canonical printing and errors, compiling at the maximum, the length and TSS ranges, the
//! `PinAcrossRangedRep` seams, `TriggerOutsideRange` and `TriggerNotWatched`, and the gates
//! that run on the maximum. The round-trip properties are in `dsl.rs` and `dsl_vars.rs`.
use crank_domain::workout::{
    CompileError, CompileOptions, CompiledWorkout, DslDoc, DslError, DslErrorKind as K, HrBases,
    HrBasis, Num, PowerTarget, RangedRep, RepeatNode, Severity, StepEnd, StepNode, Trigger, Until,
    ValidationKind as V, Workout, WorkoutNode, compile_workout, parse_dsl, print_dsl,
};
use proptest::prelude::*;
use serde_json::{Value, json};

/// A ranged-repeat golden: its text, the node the issue names, the message.
type Golden = (&'static str, fn(&[WorkoutNode]) -> String, String);
/// Exact float equality, as bit patterns (the compiler is deterministic).
fn bits(a: [f64; 2]) -> [u64; 2] {
    a.map(f64::to_bits)
}
/// The ADR's goldens are at FTP 280 W.
const FTP: f64 = 280.0;

fn parse(text: &str) -> Result<DslDoc, DslError> {
    let mut next = 0;
    parse_dsl(text, FTP, &mut || {
        next += 1;
        format!("n{next}")
    })
}
fn doc(text: &str) -> DslDoc {
    parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}
fn error(text: &str) -> DslError {
    parse(text).expect_err(text)
}
fn workout(doc: &DslDoc) -> Workout {
    Workout {
        id: "w".into(),
        name: "w".into(),
        ftp: FTP,
        nodes: doc.nodes.clone(),
        vars: doc.vars.clone(),
    }
}
fn compile_nodes(nodes: &[WorkoutNode]) -> Result<CompiledWorkout, CompileError> {
    compile_workout(
        &workout(&DslDoc {
            vars: Vec::new(),
            nodes: nodes.to_vec(),
        }),
        &CompileOptions::default(),
    )
}
fn compile(text: &str) -> CompiledWorkout {
    compile_workout(&workout(&doc(text)), &CompileOptions::default())
        .unwrap_or_else(|e| panic!("{text}: {e}"))
}
/// Each issue of `kind` as `(severity, node_id, message)`.
fn issues_of(c: &CompiledWorkout, kind: V) -> Vec<(Severity, Option<String>, String)> {
    c.issues
        .iter()
        .filter(|i| i.kind == kind)
        .map(|i| (i.severity, i.node_id.clone(), i.message.clone()))
        .collect()
}
fn id(node: &WorkoutNode) -> String {
    match node {
        WorkoutNode::Step(s) => s.id.clone(),
        WorkoutNode::Repeat(r) => r.id.clone(),
    }
}
fn repeat(node: &WorkoutNode) -> &RepeatNode {
    match node {
        WorkoutNode::Repeat(r) => r,
        WorkoutNode::Step(_) => panic!("not a repeat"),
    }
}

// ---- syntax, printing and parse errors (§2.3, §2.11) -------------------------------------------

#[test]
fn a_ranged_repeat_reads_into_until_and_prints_canonically() {
    let d = doc("3..10X[!LAST, +5w, HR>=170](30s 120%, 15s 50%)");
    let r = repeat(&d.nodes[0]);
    assert_eq!(r.count, Num::Lit(10.0));
    assert_eq!(
        r.until,
        Some(Until {
            min: Num::Lit(3.0),
            trigger: Trigger::HrAtLeast {
                bpm: Num::Lit(170.0)
            },
        })
    );
    // The range in the count position, the trigger first, then today's options in order.
    assert_eq!(
        print_dsl(&d.vars, &d.nodes),
        "3..10x[hr>=170, +5w, !last](30s 120%, 15s 50%)"
    );
    // The tree's JSON (`RepeatNode.until`, tagged `Trigger`).
    assert_eq!(
        serde_json::to_value(r).expect("serialisable")["until"],
        json!({"min": 3.0, "trigger": {"kind": "hr_at_least", "bpm": 170.0}})
    );
}

#[test]
fn the_owners_example_round_trips() {
    let text = "\"Warm-up\" 10m ramp 45-70%\n\"VO2 HR sets\" 3x(\"Pump\" 3..10x[hr>=170, !last](30s 120%, 15s 50%), \"Long rest\" 4m 40%)\n\"Cool-down\" 8m ramp 55-40%";
    let d = doc(text);
    assert_eq!(print_dsl(&d.vars, &d.nodes), text);
}

#[test]
fn variables_bound_a_range_with_adr_0008s_spacing_rule() {
    let decls = "$lo = 3\n$hi = 10\n$hrv = 170\n\n";
    for (body, min, max) in [
        (
            "$lo..10x[hr>=$hrv](30s 120%, 15s 50%)",
            Num::var("lo"),
            Num::Lit(10.0),
        ),
        (
            "3..$hi x[hr>=170](30s 120%, 15s 50%)",
            Num::Lit(3.0),
            Num::var("hi"),
        ),
        (
            "$lo..$hi x[hr>=$hrv](30s 120%, 15s 50%)",
            Num::var("lo"),
            Num::var("hi"),
        ),
    ] {
        let text = format!("{decls}{body}");
        let d = doc(&text);
        let r = repeat(&d.nodes[0]);
        assert_eq!(r.count, max, "{body}");
        assert_eq!(r.until.as_ref().map(|u| &u.min), Some(&min), "{body}");
        assert_eq!(print_dsl(&d.vars, &d.nodes), text);
    }
    // A number upper end takes its `x` glued, as `3x(…)` does; spaced, it is refused.
    for (text, fix) in [
        ("$lo = 3\n$lo..10 x[hr>=170](30s 120%)", "$lo..10x(…)"),
        ("3..10 x[hr>=170](30s 120%)", "3..10x(…)"),
    ] {
        let e = error(text);
        assert_eq!(e.kind, K::MissingUnit, "{text}");
        assert_eq!(
            e.message,
            format!("Write the 'x' right after the number: {fix}")
        );
    }
    // A variable upper end takes it spaced: `$lo..$hix` names the variable `hix`.
    let e = error("$lo = 3\n$hi = 10\n$lo..$hix[hr>=170](30s 120%)");
    assert_eq!(e.kind, K::UnknownVariable);
    let e = error("$lo = 3\n$hi = 10\n$lo..$hi[hr>=170](30s 120%)");
    assert_eq!(
        (e.kind, e.message.as_str()),
        (
            K::MissingUnit,
            "'$lo..$hi' needs ' x' for a repeat: $lo..$hi x(…)"
        )
    );
    // A bpm variable must be a plain number.
    let e = error("$hrv = 170%\n3..10x[hr>=$hrv](30s 120%)");
    assert_eq!(e.kind, K::VariableTypeMismatch);
}

/// ADR-0010 §2.11: each row's kind, message and highlighted text.
#[test]
fn each_error_row_has_its_kind_message_and_span() {
    let rows: [(&str, K, &str, &str); 5] = [
        (
            "3..10x(30s 120%, 15s 50%)",
            K::RangeWithoutTrigger,
            "A rep range needs an end condition, e.g. 3..10x[hr>=170](…)",
            "3..10x",
        ),
        (
            "10x[hr>=170](30s 120%)",
            K::TriggerWithoutRange,
            "'hr>=170' needs a rep range, e.g. 3..10x[hr>=170](…)",
            "hr>=170",
        ),
        (
            "5..5x[hr>=170](30s 120%)",
            K::InvalidRepRange { min: 5.0, max: 5.0 },
            "A rep range needs min below max (5..5); write 5x(…) for a fixed count",
            "5..5x",
        ),
        (
            "3..10x[hr>=170, hr>=175](30s 120%)",
            K::DuplicateTrigger,
            "A repeat has one end condition ('hr>=170'); remove 'hr>=175'",
            "hr>=175",
        ),
        (
            "$lo = 6\n$lo..5x[hr>=170](30s 120%)",
            K::InvalidRepRange { min: 6.0, max: 5.0 },
            "A rep range needs min below max (6..5); write 5x(…) for a fixed count",
            "$lo..5x",
        ),
    ];
    for (text, kind, message, selected) in rows {
        let e = error(text);
        let start = text.find(selected).expect("selected text");
        assert_eq!(e.kind, kind, "{text}");
        assert_eq!(e.message, message, "{text}");
        assert_eq!((e.offset, e.length), (start, selected.len()), "{text}");
    }
    // The spaced form selects the range and its `x`.
    let text = "$lo = 5\n$hi = 5\n$lo..$hi x[hr>=170](30s 120%)";
    let e = error(text);
    assert_eq!(e.kind, K::InvalidRepRange { min: 5.0, max: 5.0 });
    let start = text.find("$lo..$hi x").expect("range");
    assert_eq!((e.offset, e.length), (start, "$lo..$hi x".len()));
    // A minimum below one is today's count error, selecting the bound.
    let e = error("0..3x[hr>=170](30s 120%)");
    assert_eq!(
        (e.kind, e.offset, e.length),
        (K::InvalidRepeatCount { count: 0.0 }, 0, 1)
    );
}

#[test]
fn texts_that_parse_today_keep_their_meaning() {
    // Words today's grammar already reads are untouched by the range rules.
    for text in [
        "hr<118 2m..4m 40%",
        "3x[+5w, !last](30s 120%, 15s 50%)",
        "$n = 3\n\n$n x(30s 120%)",
    ] {
        let d = doc(text);
        assert_eq!(print_dsl(&d.vars, &d.nodes), text);
    }
    // An unknown option keeps today's message.
    let e = error("3..10x[hr>170](30s 120%)");
    assert_eq!(e.kind, K::UnknownRepeatOption);
}

// ---- compiling at the maximum (§2.6) and the ranges (§2.8) -------------------------------------

/// `c` without what ADR-0010 adds: `ranged`, `rangedGroups`, `tssRange`, the range's lower
/// length bound and the three new issue kinds.
fn without_ranged(c: &CompiledWorkout) -> Value {
    let mut v = serde_json::to_value(c).expect("serialisable");
    let o = v.as_object_mut().expect("object");
    o.remove("rangedGroups");
    o.remove("tssRange");
    o["totalRangeS"][0] = Value::Null;
    for b in o["blocks"].as_array_mut().expect("blocks") {
        b.as_object_mut().expect("block").remove("ranged");
    }
    let new = [
        "pin_across_ranged_rep",
        "trigger_outside_range",
        "trigger_not_watched",
    ];
    o["issues"]
        .as_array_mut()
        .expect("issues")
        .retain(|i| !new.contains(&i["kind"].as_str().unwrap_or("")));
    v
}
/// `nodes` with every ranged repeat fixed at a count `pick(min, max)`.
fn fixed(nodes: &[WorkoutNode], pick: &mut impl FnMut(f64, f64) -> f64) -> Vec<WorkoutNode> {
    nodes
        .iter()
        .map(|n| match n {
            WorkoutNode::Step(_) => n.clone(),
            WorkoutNode::Repeat(r) => {
                let mut r = r.clone();
                if let Some(u) = r.until.take() {
                    let (min, max) = (
                        u.min.lit().expect("literal"),
                        r.count.lit().expect("literal"),
                    );
                    r.count = Num::Lit(pick(min, max));
                }
                r.children = fixed(&r.children, pick);
                WorkoutNode::Repeat(r)
            }
        })
        .collect()
}

#[test]
fn droppable_reps_and_the_group_are_marked() {
    let c = compile("10m 50%, 2..4x[hr>=170, !last](30s 120%, 15s 50%), 5m 40%");
    let ranged: Vec<Option<RangedRep>> = c.blocks.iter().map(|b| b.ranged).collect();
    let r = |rep| {
        Some(RangedRep {
            group_depth: 0,
            rep,
            min: 2,
            max: 4,
        })
    };
    // Rep 1 whole, rep 2 but its last child (dropped when the set ends there), reps 3 and 4.
    assert_eq!(
        ranged,
        vec![None, None, None, None, r(1), r(2), r(2), r(3), None]
    );
    let g = serde_json::to_value(&c.ranged_groups).expect("serialisable");
    assert_eq!(
        g,
        json!([{"path": [1], "iteration": [], "nodeId": "n2", "min": 2, "max": 4,
            "trigger": {"kind": "hr_at_least", "bpm": 170.0}, "skipLastRest": true}])
    );
    // Each enclosing iteration is its own instance; the outermost droppable group names a
    // block.
    let c = compile("3x(2..3x[hr>=170](30s 120%, 15s 50%), 4m 40%)");
    let groups: Vec<_> = c
        .ranged_groups
        .iter()
        .map(|g| g.iteration.clone())
        .collect();
    assert_eq!(groups, vec![vec![0], vec![1], vec![2]]);
    let c = compile("2..3x[hr>=170](30s 50%, 2..3x[hr>=160](30s 120%, 15s 50%))");
    // The outer instance and one inner instance per outer rep.
    assert_eq!(c.ranged_groups.len(), 4);
    for b in &c.blocks {
        let outer = b.iteration[0];
        let expected = if outer >= 2 {
            Some((0, outer))
        } else if b.iteration.len() == 2 && b.iteration[1] >= 2 {
            Some((1, b.iteration[1]))
        } else {
            None
        };
        assert_eq!(b.ranged.map(|r| (r.group_depth, r.rep)), expected, "{b:?}");
    }
}

#[test]
fn a_ranged_workout_compiles_as_its_maximum_with_ranges_from_its_minimum() {
    let text = "\"Warm-up\" 10m ramp 45-70%\n3x(\"Pump\" 3..10x[hr>=170, !last](30s 120%, 15s 50%), \"Long rest\" 4m 40%)\n\"Cool-down\" 8m ramp 55-40%";
    let d = doc(text);
    let c = compile(text);
    let at_max = compile_nodes(&fixed(&d.nodes, &mut |_, max| max)).expect("compiles");
    let at_min = compile_nodes(&fixed(&d.nodes, &mut |min, _| min)).expect("compiles");
    assert_eq!(without_ranged(&c), without_ranged(&at_max));
    assert_eq!(c.tss_range, Some([at_min.tss, at_max.tss]));
    assert_eq!(bits(c.tss_bounds()), bits([at_min.tss, at_max.tss]));
    assert_eq!(
        bits(c.total_range_s),
        bits([at_min.total_range_s[0], at_max.total_range_s[1]])
    );
    // ADR-0010 §2.3: the owner's sets alone take 18:00 to 33:45.
    let sets = compile("3x(3..10x[hr>=170, !last](30s 120%, 15s 50%), 4m 40%)");
    assert_eq!(bits(sets.total_range_s), bits([1080.0, 2025.0]));
    assert!(c.tss_range.is_some_and(|[lo, hi]| lo < hi));
    // Without ranged repeats nothing new is set or written.
    let plain = compile("10m 50%, 3x(30s 120%, 15s 50%)");
    assert_eq!((plain.tss_range, plain.ranged_groups.len()), (None, 0));
    assert_eq!(bits(plain.tss_bounds()), bits([plain.tss, plain.tss]));
    let v = serde_json::to_value(&plain).expect("serialisable");
    for key in ["tssRange", "rangedGroups"] {
        assert!(v.get(key).is_none(), "{key}");
    }
    assert!(
        v["blocks"]
            .as_array()
            .expect("blocks")
            .iter()
            .all(|b| b.get("ranged").is_none())
    );
}

#[test]
fn variables_in_a_range_resolve_before_compiling() {
    let c = compile("$lo = 3\n$hrv = 170\n\n$lo..10x[hr>=$hrv](30s 120%, 15s 50%)");
    let g = &c.ranged_groups[0];
    assert_eq!((g.min, g.max), (3, 10));
    assert_eq!(
        g.trigger,
        Trigger::HrAtLeast {
            bpm: Num::Lit(170.0)
        }
    );
    assert_eq!(c.blocks.len(), 20);
}

#[test]
fn a_tree_with_a_range_that_is_not_min_below_max_is_an_issue() {
    let step = WorkoutNode::Step(StepNode {
        id: "s".into(),
        label: None,
        end: StepEnd::Time { s: Num::Lit(30.0) },
        target: PowerTarget::PctFtp {
            value: Num::Lit(120.0),
        },
        cadence: None,
    });
    for (min, max) in [(5.0, 5.0), (0.0, 5.0), (2.5, 5.0)] {
        let nodes = vec![WorkoutNode::Repeat(RepeatNode {
            id: "r".into(),
            label: None,
            count: Num::Lit(max),
            children: vec![step.clone()],
            progression: None,
            skip_last_rest: None,
            until: Some(Until {
                min: Num::Lit(min),
                trigger: Trigger::HrAtLeast {
                    bpm: Num::Lit(170.0),
                },
            }),
        })];
        let c = compile_nodes(&nodes).expect("compiles");
        assert_eq!(
            issues_of(&c, V::InvalidRepeatCount),
            vec![(
                Severity::Error,
                Some("r".into()),
                format!("Repeat range must be whole numbers with 1 ≤ min < max (got {min}..{max})")
            )],
            "{min}..{max}"
        );
    }
}

// ---- validations (§2.2, §2.4, §2.6) ------------------------------------------------------------

#[test]
fn pins_across_a_ranged_sets_end_are_refused_with_the_adr_goldens() {
    let start = |ramp: &str, fix: &str| {
        format!(
            "'{ramp}' starts after a ranged set (3..10 reps), so its start would depend on how many reps are ridden. Write its start power (e.g. '{fix}') or pin its end instead."
        )
    };
    let end = |ramp: &str, fix: &str| {
        format!(
            "'{ramp}' can end a rep of a ranged set (3..10 reps), so its end would depend on whether the set goes on. Write its end power (e.g. '{fix}') or pin its start instead."
        )
    };
    let cases: [Golden; 4] = [
        (
            "10m 50%, 3..10x[hr>=170, +5w, !last](30s 120%, 15s 50%), 2m ramp auto-40%",
            |n| id(&n[2]),
            start("ramp auto-40%", "ramp 120%-40%"),
        ),
        (
            "3..10x[hr>=170](30s 120%, 15s ramp 50%-auto)",
            |n| id(&repeat(&n[0]).children[1]),
            end("ramp 50%-auto", "ramp 50%-120%"),
        ),
        (
            "3..10x[hr>=170, !last](30s 120%, 10s ramp 100%-auto, 15s 50%)",
            |n| id(&repeat(&n[0]).children[1]),
            end("ramp 100%-auto", "ramp 100%-50%"),
        ),
        (
            // The ADR writes the ramp without its duration, which no step may omit.
            "3x(3..10x[hr>=170, +5w](30s ramp auto-120%, 15s 50%))",
            |n| id(&repeat(&repeat(&n[0]).children[0]).children[0]),
            start("ramp auto-120%", "ramp 50%-120%"),
        ),
    ];
    for (text, node, message) in cases {
        let d = doc(text);
        let c = compile(text);
        assert_eq!(
            issues_of(&c, V::PinAcrossRangedRep),
            vec![(Severity::Error, Some(node(&d.nodes)), message)],
            "{text}"
        );
    }
}

#[test]
fn a_pin_suggests_its_neighbours_written_power_or_nothing() {
    let start = |fix: &str| {
        format!(
            "'ramp auto-40%' starts after a ranged set (3..10 reps), so its start would depend on how many reps are ridden. Write its start power{fix} or pin its end instead."
        )
    };
    // The neighbour is an auto ramp whose end is pinned: that pinned end, not 0 %.
    let c = compile("10m 50%, 3..10x[hr>=170](30s 120%, 15s ramp auto-50%), 2m ramp auto-40%");
    assert_eq!(
        issues_of(&c, V::PinAcrossRangedRep),
        vec![(
            Severity::Error,
            Some("n5".into()),
            start(" (e.g. 'ramp 50%-40%')")
        )]
    );
    // A neighbour without a planned power: no suggestion.
    let c = compile("10m 50%, 3..10x[hr>=170](30s 120%, 15s free), 2m ramp auto-40%");
    assert_eq!(
        issues_of(&c, V::PinAcrossRangedRep),
        vec![(Severity::Error, Some("n5".into()), start(""))]
    );
}

#[test]
fn pins_whose_neighbour_does_not_depend_on_the_reps_compile_as_adr_0008_says() {
    let powers = |c: &CompiledWorkout| -> Vec<[f64; 2]> {
        c.blocks
            .iter()
            .map(|b| [b.power_from, b.power_to])
            .collect()
    };
    // A pinned start on a rep's first child: the block before the set, then the previous rep.
    let c = compile("5m 50%, 3..4x[hr>=170](30s ramp auto-120%, 15s 50%), 5m 40%");
    assert_eq!(c.blocks[1].power_from.to_bits(), 140.0_f64.to_bits());
    assert_eq!(c.blocks[3].power_from.to_bits(), 140.0_f64.to_bits());
    // A pin between two children of one rep.
    let c2 = compile("3..4x[hr>=170](30s 120%, 10s ramp auto-50%, 15s 50%), 5m 40%");
    assert_eq!(c2.blocks[1].power_from.to_bits(), 336.0_f64.to_bits());
    // A pinned end on the block before the set.
    let c3 = compile("5m ramp 50%-auto, 3..4x[hr>=170](30s 120%, 15s 50%)");
    assert_eq!(c3.blocks[0].power_to.to_bits(), 336.0_f64.to_bits());
    // With `!last`, a pinned end on the last child: played only when another rep follows.
    let c4 = compile("5m 50%, 3..4x[hr>=170, !last](30s 120%, 15s ramp 50%-auto), 5m 60%");
    assert_eq!(c4.blocks[2].power_to.to_bits(), 336.0_f64.to_bits());
    for c in [&c, &c2, &c3, &c4] {
        assert_eq!(
            issues_of(c, V::PinAcrossRangedRep),
            vec![],
            "{:?}",
            powers(c)
        );
        assert!(
            c.issues.iter().all(|i| i.severity != Severity::Error),
            "{:?}",
            c.issues
        );
    }
}

#[test]
fn a_trigger_outside_the_athletes_hr_is_an_error_on_the_repeat() {
    for bpm in ["50", "190", "0"] {
        let text = format!("3..10x[hr>={bpm}](30s 120%, 15s 50%)");
        let c = compile(&text);
        assert_eq!(
            issues_of(&c, V::TriggerOutsideRange),
            vec![(
                Severity::Error,
                Some("n1".into()),
                format!("HR trigger {bpm} bpm is outside 50–190")
            )],
            "{text}"
        );
    }
    // Against an estimated or default bound it is a warning, as for `hr<` (ADR-0009 §2.1.4).
    for bases in [
        HrBases {
            max_hr: HrBasis::Estimated,
            rest_hr: HrBasis::Measured,
        },
        HrBases {
            max_hr: HrBasis::Default,
            rest_hr: HrBasis::Measured,
        },
    ] {
        let text = "3..10x[hr>=195](30s 120%, 15s 50%)";
        let c = compile_workout(
            &workout(&doc(text)),
            &CompileOptions {
                hr_bases: bases,
                ..CompileOptions::default()
            },
        )
        .expect("compiles");
        assert_eq!(
            issues_of(&c, V::TriggerOutsideRange),
            vec![(
                Severity::Warning,
                Some("n1".into()),
                "HR trigger 195 bpm is outside 50–190".to_owned()
            )],
            "{bases:?}"
        );
    }
    // Once per node, though the node has an instance per enclosing iteration.
    let c = compile("3x(3..10x[hr>=195](30s 120%, 15s 50%))");
    assert_eq!(issues_of(&c, V::TriggerOutsideRange).len(), 1);
    assert_eq!(
        issues_of(
            &compile("3..10x[hr>=189](30s 120%)"),
            V::TriggerOutsideRange
        ),
        vec![]
    );
}

#[test]
fn a_set_whose_trigger_cannot_be_watched_is_an_error_on_the_repeat() {
    let message = "'hr>=170' is watched only during work (≥ 80 % FTP) from rep 3 on and must hold 5 s: this set has no such work";
    for text in [
        // No work block in the set (work before it keeps the easy-ride fallback, where the
        // strongest blocks are work, out of play).
        "3..10x[hr>=170](30s 70%, 15s 50%), 5m 100%",
        // Work, but shorter than the hold.
        "3..10x[hr>=170](4s 120%, 15s 50%)",
        // Separated by a rest: the run resets.
        "3..10x[hr>=170](3s 120%, 15s 50%, 3s 110%, 15s 50%)",
        // Work labelled as warm-up is not work.
        "3..10x[hr>=170](\"warm\" 30s 120%, 15s 50%)",
    ] {
        let c = compile(text);
        assert_eq!(
            issues_of(&c, V::TriggerNotWatched),
            vec![(Severity::Error, Some("n1".into()), message.to_owned())],
            "{text}"
        );
    }
    for text in [
        "3..10x[hr>=170](30s 120%, 15s 50%)",
        // Adjacent work blocks keep the run (§2.4).
        "3..10x[hr>=170](3s 120%, 3s 110%, 15s 50%)",
        // Across the boundary of two reps.
        "3..10x[hr>=170](3s 120%, 15s 50%, 3s 110%)",
        "3..10x[hr>=170](5s 120%, 15s 50%)",
        // In an easy ride the strongest blocks are the compiler's work (its phase), so they
        // are watched.
        "3..10x[hr>=170](30s 70%, 15s 50%)",
    ] {
        assert_eq!(
            issues_of(&compile(text), V::TriggerNotWatched),
            vec![],
            "{text}"
        );
    }
}

#[test]
fn a_nested_ranged_set_counts_at_its_minimum_for_an_outer_trigger() {
    let message = "'hr>=170' is watched only during work (≥ 80 % FTP) from rep 2 on and must hold 5 s: this set has no such work";
    for text in [
        // At its maximum the inner set gives 6 s of work; at its minimum, 3 s.
        "2..3x[hr>=170](1..2x[hr>=160](3s 120%), 30s 50%)",
        // With `!last`, the inner set at its minimum leaves out its last child.
        "2..3x[hr>=170](1..2x[hr>=160, !last](3s 120%, 3s 110%), 30s 50%)",
    ] {
        assert_eq!(
            issues_of(&compile(text), V::TriggerNotWatched),
            vec![(Severity::Error, Some("n1".into()), message.to_owned())],
            "{text}"
        );
    }
    // Watchable on the shortest path.
    let text = "2..3x[hr>=170](2..3x[hr>=160](3s 120%), 30s 50%)";
    assert_eq!(
        issues_of(&compile(text), V::TriggerNotWatched),
        vec![],
        "{text}"
    );
}

/// ADR-0010 §2.8: `tss_range` is the TSS of the shortest and the longest plan, sorted, and not
/// a bound. An added rep changes the 30 s NP windows across its seams, so the shortest plan can
/// score above the longest and a count in between can land outside the pair (documented
/// behaviour; the falsifier's two counterexamples, both without an issue).
#[test]
fn the_tss_range_is_the_shortest_and_longest_plans_sorted_and_not_a_bound() {
    let at = |text: &str, count: f64| -> f64 {
        compile_nodes(&fixed(&doc(text).nodes, &mut |_, _| count))
            .expect("compiles")
            .tss
    };
    // The shortest plan scores above the longest: the pair is sorted.
    let text = "30s 200%, 1..2x[hr>=170](6s 80%), 30s 200%";
    let c = compile(text);
    assert_eq!(c.issues, vec![], "{text}");
    assert_eq!((at(text, 1.0), at(text, 2.0)), (6.0, 5.7), "{text}");
    assert_eq!(c.tss_range.map(bits), Some(bits([5.7, 6.0])), "{text}");
    // A count in between lands outside the pair.
    let text = "30s 100%, 1..3x[hr>=170](6s 80%, 3s 0%), 30s 100%";
    let c = compile(text);
    assert_eq!(c.issues, vec![], "{text}");
    assert_eq!(c.tss_range.map(bits), Some(bits([1.6, 1.6])), "{text}");
    assert_eq!(at(text, 2.0).to_bits(), 1.5_f64.to_bits(), "{text}");
    // A refused workout has its sorted pair too (`TriggerNotWatched` here; 149.4 at 1 rep,
    // 149.1 at 3).
    let text = "300s 300%, 1..3x[hr>=170](3s 0%), 300s 300%";
    let c = compile(text);
    assert_eq!(issues_of(&c, V::TriggerNotWatched).len(), 1, "{text}");
    assert_eq!(c.tss_range.map(bits), Some(bits([149.1, 149.4])), "{text}");
}

// ---- gates on the maximum (§2.6) ---------------------------------------------------------------

#[test]
fn every_gate_runs_on_the_maximum() {
    // W'bal: the minimum keeps a reserve, the maximum depletes it.
    let text = "10m 50%, 2..12x[hr>=170](60s 150%, 30s 50%), 10m 40%";
    let d = doc(text);
    let c = compile(text);
    let at_min = compile_nodes(&fixed(&d.nodes, &mut |min, _| min)).expect("compiles");
    assert_eq!(issues_of(&at_min, V::DepletedReserve), vec![]);
    assert_eq!(issues_of(&c, V::DepletedReserve).len(), 1);
    // The health-cap start guard (#218) checks every compiled block's target: rep 10's
    // progressed power is among them.
    let c = compile("3..10x[hr>=170, +5w](30s 120%, 15s 50%)");
    let top = c.blocks.iter().map(|b| b.power_to).fold(0.0, f64::max);
    assert_eq!(top.to_bits(), (336.0_f64 + 9.0 * 5.0).to_bits());
    // Expansion and trace limits count the maximum.
    assert_eq!(
        compile_workout(
            &workout(&doc("2..400x[hr>=170](2..400x[hr>=170](30s 120%, 1s 50%))")),
            &CompileOptions::default()
        ),
        Err(CompileError::ExpansionLimit)
    );
    assert_eq!(
        compile_workout(
            &workout(&doc("1..200x[hr>=170](1h 120%)")),
            &CompileOptions::default()
        ),
        Err(CompileError::TraceLimit)
    );
}

// ---- stored data (§4) --------------------------------------------------------------------------

#[test]
fn stored_trees_and_compiled_snapshots_read_unchanged() {
    // A repeat stored before ranged repeats existed has no `until`.
    let stored = json!({"type": "repeat", "id": "r", "label": null, "count": 3.0,
        "children": [{"type": "step", "id": "s", "label": null,
            "end": {"kind": "time", "s": 30.0}, "target": {"kind": "pct_ftp", "value": 120.0},
            "cadence": null}],
        "progression": null, "skipLastRest": null});
    let node: WorkoutNode = serde_json::from_value(stored).expect("reads");
    assert_eq!(repeat(&node).until, None);
    // A compiled snapshot without the new fields reads with none set, and writes back as it
    // was read.
    let mut snapshot = serde_json::to_value(compile("10m 50%, 3x(30s 120%, 15s 50%)")).expect("ok");
    for key in ["tssRange", "rangedGroups"] {
        assert!(
            snapshot
                .as_object_mut()
                .expect("object")
                .remove(key)
                .is_none()
        );
    }
    let back: CompiledWorkout = serde_json::from_value(snapshot.clone()).expect("reads");
    assert_eq!((back.tss_range, back.ranged_groups.len()), (None, 0));
    assert_eq!(serde_json::to_value(&back).expect("ok"), snapshot);
    // A ranged snapshot round-trips with its new fields.
    let c = compile("3..10x[hr>=170, !last](30s 120%, 15s 50%)");
    let back: CompiledWorkout =
        serde_json::from_value(serde_json::to_value(&c).expect("ok")).expect("reads");
    assert_eq!(back, c);
}

// ---- properties (§4.2) -------------------------------------------------------------------------

fn step_node() -> impl Strategy<Value = WorkoutNode> {
    let target = prop_oneof![
        (0..=160u32).prop_map(|p| PowerTarget::PctFtp {
            value: Num::Lit(f64::from(p))
        }),
        (30..=150u32, 30..=150u32).prop_map(|(a, b)| PowerTarget::Ramp {
            from: Num::Lit(f64::from(a)),
            to: Num::Lit(f64::from(b))
        }),
        (0..=500u32).prop_map(|w| PowerTarget::Watts {
            value: Num::Lit(f64::from(w))
        }),
    ];
    let end = prop_oneof![
        // Short steps often: a rep of a few seconds is where NP windows cross its seams.
        2 => (1..=10u32).prop_map(|s| StepEnd::Time { s: Num::Lit(f64::from(s)) }),
        3 => (1..=600u32).prop_map(|s| StepEnd::Time { s: Num::Lit(f64::from(s)) }),
        1 => (1..=50u32).prop_map(|kj| StepEnd::Kj { kj: f64::from(kj) }),
        1 => Just(StepEnd::Lap),
    ];
    (end, target, proptest::option::of(Just("warm".to_owned()))).prop_map(|(end, target, label)| {
        WorkoutNode::Step(StepNode {
            id: "s".into(),
            label,
            end,
            target,
            cadence: None,
        })
    })
}
/// Workouts with ranged and fixed repeats, nested, with progression and `!last`.
fn ranged_tree() -> impl Strategy<Value = Vec<WorkoutNode>> {
    let node = step_node().prop_recursive(3, 24, 3, |inner| {
        (
            proptest::collection::vec(inner, 1..=3),
            1..=5u32,
            proptest::option::of(0..=4u32),
            proptest::option::of(-10..=10i32),
            any::<bool>(),
        )
            .prop_map(|(children, a, b, prog, skip)| {
                // `b` adds a range above `a`; none is a fixed count.
                let (count, until) = match b {
                    Some(b) => (
                        a + b + 1,
                        Some(Until {
                            min: Num::Lit(f64::from(a)),
                            trigger: Trigger::HrAtLeast {
                                bpm: Num::Lit(170.0),
                            },
                        }),
                    ),
                    None => (a, None),
                };
                WorkoutNode::Repeat(RepeatNode {
                    id: "r".into(),
                    label: None,
                    count: Num::Lit(f64::from(count)),
                    children,
                    progression: prog.map(|w| crank_domain::workout::Progression {
                        watts_per_rep: Some(Num::Lit(f64::from(w))),
                        pct_per_rep: None,
                    }),
                    skip_last_rest: skip.then_some(true),
                    until,
                })
            })
    });
    proptest::collection::vec(node, 1..=4)
}
/// The shape of §2.8's counterexamples: blocks around a ranged set of short reps from 0 % up,
/// often with a work block that can be watched. The blocks around it are often short and hard
/// (where the shortest plan can score above the longest) or hard ones W'bal allows.
fn seam_tree() -> impl Strategy<Value = Vec<WorkoutNode>> {
    let step = |s: std::ops::RangeInclusive<u32>, p: std::ops::RangeInclusive<u32>| {
        (s, p).prop_map(|(s, p)| {
            WorkoutNode::Step(StepNode {
                id: "s".into(),
                label: None,
                end: StepEnd::Time {
                    s: Num::Lit(f64::from(s)),
                },
                target: PowerTarget::PctFtp {
                    value: Num::Lit(f64::from(p)),
                },
                cadence: None,
            })
        })
    };
    let long = move || {
        prop_oneof![
            step(1..=600, 0..=300),
            step(1..=60, 120..=300),
            step(30..=600, 90..=115),
        ]
    };
    (
        long(),
        proptest::collection::vec(step(1..=10, 0..=300), 1..=3),
        proptest::option::weighted(0.8, (step(5..=30, 80..=300), 0..=3usize)),
        1..=3u32,
        1..=4u32,
        any::<bool>(),
        long(),
    )
        .prop_map(|(before, mut children, work, min, more, skip, after)| {
            if let Some((w, at)) = work {
                children.insert(at.min(children.len()), w);
            }
            vec![
                before,
                WorkoutNode::Repeat(RepeatNode {
                    id: "r".into(),
                    label: None,
                    count: Num::Lit(f64::from(min + more)),
                    children,
                    progression: None,
                    skip_last_rest: skip.then_some(true),
                    until: Some(Until {
                        min: Num::Lit(f64::from(min)),
                        trigger: Trigger::HrAtLeast {
                            bpm: Num::Lit(170.0),
                        },
                    }),
                }),
                after,
            ]
        })
}
/// 2048 cases, or `PROPTEST_CASES` when set (for a long run).
fn cases() -> ProptestConfig {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(2048);
    ProptestConfig::with_cases(cases)
}
fn ok_or_bound(c: Result<CompiledWorkout, CompileError>) -> Option<CompiledWorkout> {
    match c {
        // The documented safety bounds, not a range question.
        Err(CompileError::TraceLimit | CompileError::ExpansionLimit) => None,
        c => Some(c.expect("compiles")),
    }
}

proptest! {
    #![proptest_config(cases())]

    /// `compile(ranged)` equals `compile` with `count = max` in every field but the new ones;
    /// `total_range_s[0]` is the all-min compile's. `tss_range` (ADR-0010 §2.8) is the all-min
    /// and all-max compiles' TSS, sorted, so `lo <= hi`; without ranged repeats it is `None`
    /// and the bounds are `[tss, tss]`. It is not a bound on counts in between (see
    /// `the_tss_range_is_the_shortest_and_longest_plans_sorted_and_not_a_bound`).
    #[test]
    fn a_ranged_compile_is_its_maximum_with_ranges_from_its_minimum(
        nodes in prop_oneof![ranged_tree(), seam_tree()],
    ) {
        let Some(c) = ok_or_bound(compile_nodes(&nodes)) else { return Ok(()) };
        let at_max = compile_nodes(&fixed(&nodes, &mut |_, max| max)).expect("compiles");
        prop_assert_eq!(without_ranged(&c), without_ranged(&at_max));
        let at_min = compile_nodes(&fixed(&nodes, &mut |min, _| min)).expect("compiles");
        prop_assert_eq!(bits(c.total_range_s), bits([at_min.total_range_s[0], at_max.total_range_s[1]]));
        let [lo, hi] = c.tss_bounds();
        prop_assert!(lo <= hi, "{} > {}", lo, hi);
        prop_assert_eq!(c.tss_range.is_some(), !c.ranged_groups.is_empty());
        if c.tss_range.is_some() {
            let mut ends = [at_min.tss, at_max.tss];
            ends.sort_by(f64::total_cmp);
            prop_assert_eq!(bits([lo, hi]), bits(ends));
        } else {
            prop_assert_eq!(bits([lo, hi]), bits([c.tss, c.tss]));
        }
    }
}
