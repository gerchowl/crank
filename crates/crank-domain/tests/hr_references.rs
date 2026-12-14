//! ADR-0009 §2.1.4 (#751): HR-bearing steps compile at the athlete passed in; an HR max or resting HR that is not
//! measured is named in an `HrReferencesAssumed` warning, and an `hr<` target outside resting HR to HR max is an error
//! only against a measured bound.
use crank_domain::workout::{
    Athlete, CompileOptions, CompiledWorkout, HrBases, HrBasis, Severity, ValidationKind, Workout,
    compile_workout, parse_dsl,
};

const FTP: f64 = 250.;

fn compile(text: &str, max_hr: (f64, HrBasis), rest_hr: (f64, HrBasis)) -> CompiledWorkout {
    let mut next = 0;
    let doc = parse_dsl(text, FTP, &mut || {
        next += 1;
        format!("n{next}")
    })
    .expect("parses");
    let workout = Workout {
        id: "w".into(),
        name: "w".into(),
        ftp: FTP,
        nodes: doc.nodes,
        vars: doc.vars,
    };
    compile_workout(
        &workout,
        &CompileOptions {
            athlete: Some(Athlete {
                ftp: FTP,
                weight_kg: None,
                max_hr: max_hr.0,
                rest_hr: rest_hr.0,
            }),
            usual_tau_s: None,
            hr_bases: HrBases {
                max_hr: max_hr.1,
                rest_hr: rest_hr.1,
            },
        },
    )
    .expect("compiles")
}

fn of(c: &CompiledWorkout, kind: ValidationKind) -> Vec<(Severity, &str)> {
    c.issues
        .iter()
        .filter(|i| i.kind == kind)
        .map(|i| (i.severity, i.message.as_str()))
        .collect()
}

const M: HrBasis = HrBasis::Measured;
const E: HrBasis = HrBasis::Estimated;
const D: HrBasis = HrBasis::Default;

#[test]
fn an_hr_target_inverts_at_the_athlete_passed_in() {
    // power_for_hr: (bpm − (rest + 12)) / (round(0.9 max) − (rest + 12)) × FTP
    // Blocks carry power rounded to 0.1 W.
    let c = compile("10m 140bpm", (180., M), (55., M));
    assert!(
        (c.blocks[0].power_from - 73. / 95. * FTP).abs() <= 0.05 + 1e-9,
        "{c:?}"
    );
    let c = compile("10m 140bpm", (190., M), (50., M));
    assert!(
        (c.blocks[0].power_from - 78. / 109. * FTP).abs() <= 0.05 + 1e-9,
        "{c:?}"
    );
}

#[test]
fn measured_values_give_no_warning() {
    for text in ["10m 140bpm", "5m 80%, hr<120 2m..4m 40%"] {
        let c = compile(text, (180., M), (55., M));
        assert_eq!(of(&c, ValidationKind::HrReferencesAssumed), [], "{text}");
    }
}

#[test]
fn a_prior_or_fallback_is_named_in_one_warning() {
    for (max, rest, message) in [
        (
            (180., E),
            (60., D),
            "HR plan assumes HR max 180 (estimated) / resting 60 (default)",
        ),
        (
            (190., D),
            (60., D),
            "HR plan assumes HR max 190 (default) / resting 60 (default)",
        ),
        (
            (185., M),
            (60., D),
            "HR plan assumes HR max 185 / resting 60 (default)",
        ),
        // Shown rounded: Tanaka's estimate for a 39-year-old is 180.7.
        (
            (180.7, E),
            (52., M),
            "HR plan assumes HR max 181 (estimated) / resting 52",
        ),
    ] {
        for text in ["5m 50%, 10m 140bpm", "5m 80%, hr<120 2m..4m 40%"] {
            let c = compile(text, max, rest);
            assert_eq!(
                of(&c, ValidationKind::HrReferencesAssumed),
                [(Severity::Warning, message)],
                "{text}"
            );
        }
    }
    // No HR-bearing step: nothing assumed.
    let c = compile("5m 50%, 10m 80%", (180., E), (60., D));
    assert_eq!(of(&c, ValidationKind::HrReferencesAssumed), []);
}

#[test]
fn hr_recovery_outside_the_range_is_an_error_only_against_a_measured_bound() {
    let low = "5m 80%, hr<58 2m..4m 40%";
    let high = "5m 80%, hr<182 2m..4m 40%";
    let severity = |text, max, rest| {
        of(
            &compile(text, max, rest),
            ValidationKind::RecoveryTargetOutsideRange,
        )
        .into_iter()
        .map(|i| i.0)
        .collect::<Vec<_>>()
    };
    // Below resting HR: the resting HR's basis decides.
    assert_eq!(severity(low, (180., M), (60., M)), [Severity::Error]);
    assert_eq!(severity(low, (180., M), (60., D)), [Severity::Warning]);
    assert_eq!(severity(low, (180., E), (60., M)), [Severity::Error]);
    // Above HR max: HR max's basis decides.
    assert_eq!(severity(high, (180., M), (60., D)), [Severity::Error]);
    assert_eq!(severity(high, (180., E), (60., M)), [Severity::Warning]);
    assert_eq!(severity(high, (180., D), (60., M)), [Severity::Warning]);
    // Inside: nothing.
    assert_eq!(
        severity("5m 80%, hr<120 2m..4m 40%", (180., M), (60., M)),
        []
    );
    // The message names the bounds the plan used.
    assert_eq!(
        of(
            &compile(low, (180., M), (60., M)),
            ValidationKind::RecoveryTargetOutsideRange
        ),
        [(
            Severity::Error,
            "HR recovery target 58 bpm is outside 60–180"
        )]
    );
}

#[test]
fn default_options_keep_the_reference_behaviour() {
    // `CompileOptions::default()` is the frozen reference athlete, treated as measured: no warning, and an `hr<` outside
    // 50–190 stays an error.
    let mut next = 0;
    let doc = parse_dsl("5m 80%, hr<45 2m..4m 40%", FTP, &mut || {
        next += 1;
        format!("n{next}")
    })
    .expect("parses");
    let w = Workout {
        id: "w".into(),
        name: "w".into(),
        ftp: FTP,
        nodes: doc.nodes,
        vars: doc.vars,
    };
    let c = compile_workout(&w, &CompileOptions::default()).expect("compiles");
    assert_eq!(of(&c, ValidationKind::HrReferencesAssumed), []);
    assert_eq!(
        of(&c, ValidationKind::RecoveryTargetOutsideRange)
            .into_iter()
            .map(|i| i.0)
            .collect::<Vec<_>>(),
        [Severity::Error]
    );
}
