//! Properties of auto ramps (ADR-0008 §5, #743): pin equivalence and continuity. The goldens
//! are in `auto_ramps.rs`; round trip and tiling with auto ramps are in `dsl_vars.rs` and
//! `compile.rs`, whose generators draw them.
use crank_domain::workout::{
    CompileOptions, CompiledWorkout, OnUnreachable, PowerTarget, Progression, RepeatNode, StepEnd,
    StepNode, ValidationKind, Workout, WorkoutNode, compile_workout,
};
use proptest::prelude::*;
use serde_json::Value;
use std::collections::HashMap;

const FTP: f64 = 200.0;

fn compile(nodes: Vec<WorkoutNode>) -> CompiledWorkout {
    let w = Workout {
        id: "w".into(),
        name: "w".into(),
        ftp: FTP,
        nodes,
        vars: Vec::new(),
    };
    compile_workout(&w, &CompileOptions::default()).expect("compiles")
}
fn is_auto_issue(kind: ValidationKind) -> bool {
    matches!(
        kind,
        ValidationKind::AutoRampNoNeighbour
            | ValidationKind::AutoRampUnplannedNeighbour
            | ValidationKind::AutoRampFacing
            | ValidationKind::AutoRampNotPinned
    )
}
fn step(id: &str, s: f64, target: PowerTarget) -> WorkoutNode {
    WorkoutNode::Step(StepNode {
        id: id.into(),
        label: None,
        end: StepEnd::Time { s: s.into() },
        target,
        cadence: None,
    })
}
/// A % FTP target and the power, % FTP, of its start and of its end.
fn pct_target() -> BoxedStrategy<(PowerTarget, [f64; 2])> {
    prop_oneof![
        (0u32..1500).prop_map(|v| {
            let v = f64::from(v) / 10.;
            (PowerTarget::PctFtp { value: v.into() }, [v, v])
        }),
        (0u32..900, 0u32..600).prop_map(|(lo, d)| {
            let (lo, hi) = (f64::from(lo) / 10., f64::from(lo + d) / 10.);
            // The midpoint ERG rides (`(lo + hi) / 2` in this range, as the compiler computes it).
            let mid = f64::midpoint(lo, hi);
            (
                PowerTarget::Range {
                    lo: lo.into(),
                    hi: hi.into(),
                },
                [mid, mid],
            )
        }),
        (0u32..1500, 0u32..1500).prop_map(|(a, b)| {
            let (a, b) = (f64::from(a) / 10., f64::from(b) / 10.);
            (
                PowerTarget::Ramp {
                    from: a.into(),
                    to: b.into(),
                },
                [a, b],
            )
        }),
    ]
    .boxed()
}
/// A top-level item with no progression, and the % FTP of its first played start and of its
/// last played end: a step (timed or HR recovery) or a repeat of steps, possibly with `!last`.
fn item() -> impl Strategy<Value = (WorkoutNode, [f64; 2])> {
    let leaf = (pct_target(), 1u32..600, any::<bool>())
        .prop_map(|((target, ends), s, hr)| {
            let mut n = step("s", f64::from(s), target);
            if hr && let WorkoutNode::Step(st) = &mut n {
                st.end = StepEnd::HrRecovery {
                    target_bpm: 118.,
                    min_s: 60.0.into(),
                    max_s: 240.0.into(),
                    on_unreachable: OnUnreachable::LowerPower,
                };
            }
            (n, ends)
        })
        .boxed();
    prop_oneof![
        leaf.clone(),
        (
            proptest::collection::vec(leaf, 1..4),
            1u32..4,
            any::<bool>()
        )
            .prop_map(|(children, count, skip)| {
                let first = children[0].1[0];
                // `!last` skips the last child (of two or more) on the final iteration.
                let last = if skip && children.len() > 1 {
                    children[children.len() - 2].1[1]
                } else {
                    children[children.len() - 1].1[1]
                };
                (
                    WorkoutNode::Repeat(RepeatNode {
                        id: "r".into(),
                        label: None,
                        count: f64::from(count).into(),
                        children: children.into_iter().map(|c| c.0).collect(),
                        progression: None,
                        skip_last_rest: skip.then_some(true),
                        until: None,
                    }),
                    [first, last],
                )
            }),
    ]
}
/// An auto ramp's written ends, % FTP or `None` for `auto`: start, end, or both pinned.
fn auto_form() -> impl Strategy<Value = (Option<f64>, Option<f64>)> {
    (0u32..1500, 0u8..3).prop_map(|(v, form)| {
        let v = f64::from(v) / 10.;
        match form {
            0 => (None, Some(v)),
            1 => (Some(v), None),
            _ => (None, None),
        }
    })
}
fn auto_target((from, to): (Option<f64>, Option<f64>)) -> PowerTarget {
    PowerTarget::AutoRamp {
        from: from.map(Into::into),
        to: to.map(Into::into),
    }
}
/// The compiled workout without the `pinned*` flags and the phases. ADR-0008 §2.4 classifies an
/// auto ramp by its number ends only, so its phase (and the cool-down warning, which follows
/// from phases) can differ from the explicit ramp's by design (`5m 50%, 30s ramp auto-auto,
/// 10m 95%` is warm-up, `30s ramp 50-95%` work); phases have their own goldens.
fn comparable(c: &CompiledWorkout) -> Value {
    let mut v = serde_json::to_value(c).expect("serialisable");
    for b in v["blocks"].as_array_mut().expect("blocks") {
        let b = b.as_object_mut().expect("block");
        for k in ["pinnedFrom", "pinnedTo", "phase"] {
            b.remove(k);
        }
    }
    v["issues"]
        .as_array_mut()
        .expect("issues")
        .retain(|i| i["kind"] != "missing_cooldown");
    v
}
/// Unique ids, so blocks can be traced to their source step.
fn number_ids(nodes: &mut [WorkoutNode], next: &mut usize) {
    for n in nodes {
        *next += 1;
        match n {
            WorkoutNode::Step(s) => s.id = format!("n{next}"),
            WorkoutNode::Repeat(r) => {
                r.id = format!("n{next}");
                number_ids(&mut r.children, next);
            }
        }
    }
}
/// Any target (auto ramps of every form twice as likely), any end, repeats with progression
/// and `!last`, up to three levels deep.
fn any_nodes() -> impl Strategy<Value = Vec<WorkoutNode>> {
    let target = prop_oneof![
        (0u32..150).prop_map(|v| PowerTarget::PctFtp {
            value: f64::from(v).into()
        }),
        (0u32..400).prop_map(|v| PowerTarget::Watts {
            value: f64::from(v).into()
        }),
        (0u32..100, 0u32..60).prop_map(|(lo, d)| PowerTarget::Range {
            lo: f64::from(lo).into(),
            hi: f64::from(lo + d).into()
        }),
        (0u32..150, 0u32..150).prop_map(|(a, b)| PowerTarget::Ramp {
            from: f64::from(a).into(),
            to: f64::from(b).into()
        }),
        (100u32..180).prop_map(|v| PowerTarget::Hr { bpm: f64::from(v) }),
        Just(PowerTarget::Free),
        auto_form().prop_map(auto_target),
        auto_form().prop_map(auto_target),
    ];
    let end = prop_oneof![
        (1u32..600).prop_map(|s| StepEnd::Time {
            s: f64::from(s).into()
        }),
        // At most 1 kJ: at 1 W that is 1,000 s, so 24 steps × 27 reps stay under the
        // 604,800 s trace bound.
        (1u32..=10).prop_map(|kj| StepEnd::Kj {
            kj: f64::from(kj) / 10.
        }),
        Just(StepEnd::Lap),
        Just(StepEnd::HrRecovery {
            target_bpm: 118.,
            min_s: 60.0.into(),
            max_s: 240.0.into(),
            on_unreachable: OnUnreachable::LowerPower
        }),
    ];
    let leaf = (target, end).prop_map(|(target, end)| {
        WorkoutNode::Step(StepNode {
            id: "s".into(),
            label: None,
            end,
            target,
            cadence: None,
        })
    });
    proptest::collection::vec(
        leaf.prop_recursive(3, 24, 3, |inner| {
            (
                proptest::collection::vec(inner, 1..4),
                1u32..4,
                proptest::option::of((-10i32..10, -5i32..5)),
                any::<bool>(),
            )
                .prop_map(|(children, count, prog, skip)| {
                    WorkoutNode::Repeat(RepeatNode {
                        id: "r".into(),
                        label: None,
                        count: f64::from(count).into(),
                        children,
                        progression: prog.map(|(w, p)| Progression {
                            watts_per_rep: Some(f64::from(w).into()),
                            pct_per_rep: Some(f64::from(p).into()),
                        }),
                        skip_last_rest: skip.then_some(true),
                        until: None,
                    })
                })
        }),
        1..6,
    )
    .prop_map(|mut nodes| {
        number_ids(&mut nodes, &mut 0);
        nodes
    })
}
/// The source target of every step id.
fn targets(nodes: &[WorkoutNode], out: &mut HashMap<String, PowerTarget>) {
    for n in nodes {
        match n {
            WorkoutNode::Step(s) => {
                out.insert(s.id.clone(), s.target.clone());
            }
            WorkoutNode::Repeat(r) => targets(&r.children, out),
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Pin equivalence (§5): a top-level pinned ramp outside any progressing repeat compiles as
    /// the same workout with each pinned end replaced by the neighbour's resolved value, the
    /// `pinned*` flags (and phases, see `comparable`) aside.
    #[test]
    fn a_pinned_ramp_compiles_as_its_resolved_explicit_ramp(
        before in proptest::collection::vec(item(), 1..4),
        after in proptest::collection::vec(item(), 1..4),
        form in auto_form(),
        s in 1u32..600,
    ) {
        let prev = before.last().map(|i| i.1[1]).expect("a block before");
        let next = after[0].1[0];
        let mut nodes: Vec<WorkoutNode> = before.iter().map(|i| i.0.clone()).collect();
        let at = nodes.len();
        nodes.push(step("auto", f64::from(s), auto_target(form)));
        nodes.extend(after.iter().map(|i| i.0.clone()));
        let auto = compile(nodes.clone());
        prop_assert!(!auto.issues.iter().any(|i| is_auto_issue(i.kind)), "{:?}", auto.issues);
        nodes[at] = step("auto", f64::from(s), PowerTarget::Ramp {
            from: form.0.unwrap_or(prev).into(),
            to: form.1.unwrap_or(next).into(),
        });
        prop_assert_eq!(comparable(&auto), comparable(&compile(nodes)));
    }

    /// Continuity (§5): on every occurrence, every pinned end whose neighbour can be pinned to
    /// (it exists, has planned power and its adjacent end is not `auto`) equals that
    /// neighbour's adjacent end exactly; the flags say which ends are written `auto`.
    #[test]
    fn every_resolved_pin_is_continuous(nodes in any_nodes()) {
        let c = compile(nodes.clone());
        let mut source = HashMap::new();
        targets(&nodes, &mut source);
        let planned = |i: usize| {
            !matches!(source[&c.blocks[i].node_id], PowerTarget::Free | PowerTarget::Hr { .. })
        };
        let n = c.blocks.len();
        for (i, b) in c.blocks.iter().enumerate() {
            let written = match &source[&b.node_id] {
                PowerTarget::AutoRamp { from, to } => (from.is_none(), to.is_none()),
                _ => (false, false),
            };
            prop_assert_eq!((b.pinned_from, b.pinned_to), written, "{}", b.node_id);
            if b.pinned_from && i > 0 && !c.blocks[i - 1].pinned_to && planned(i - 1) {
                prop_assert_eq!(b.power_from.to_bits(), c.blocks[i - 1].power_to.to_bits(), "block {}", i);
            }
            if b.pinned_to && i + 1 < n && !c.blocks[i + 1].pinned_from && planned(i + 1) {
                prop_assert_eq!(b.power_to.to_bits(), c.blocks[i + 1].power_from.to_bits(), "block {}", i);
            }
        }
    }
}
