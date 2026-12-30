//! The golden fixture pinning `ANALYSIS_VERSION` (ADR-0009 §2.2.2): a committed ride
//! (`fixtures/analysis/ride.json`) and its expected analysis (`fixtures/analysis/expected.json`).
//!
//! Changing an output without bumping `ANALYSIS_VERSION` fails here. `just analysis-fixture`
//! (`CRANK_WRITE_ANALYSIS_FIXTURE=1`) rewrites the expected file, and refuses while the version
//! is unchanged and the output differs: a changed output needs a bump. The ride is written from
//! [`ride`] only when the file is absent, so the input stays as committed.
use crank_domain::analysis::{ANALYSIS_VERSION, RideInput, RideKind, analyse};
use crank_domain::athlete::{AthleteSnapshot, Resolved, Source};
use crank_domain::record::{BlockEnd, ComplianceClass, RecordControl, RecordSecond};
use crank_domain::workout::{FlatBlock, Phase};
use serde_json::Value;
use std::path::PathBuf;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/analysis")
}

/// The golden ride's athlete snapshot.
fn athlete() -> AthleteSnapshot {
    let r = |v: f64| {
        Some(Resolved {
            value: v,
            sd: v * 0.05,
            source: Source::SelfReport,
            estimate_id: Some(1),
        })
    };
    AthleteSnapshot {
        ftp: r(280.),
        cp: r(290.),
        w_prime: r(18_000.),
        hr_max: r(188.),
        lthr: r(168.),
        weight: r(72.),
        ..AthleteSnapshot::default()
    }
}

/// The ride's compiled blocks.
fn plan() -> Vec<FlatBlock> {
    let mut blocks = Vec::new();
    let mut add = |id: &str, dur: f64, w: f64, phase| {
        let start = blocks.iter().map(|b: &FlatBlock| b.dur_s).sum();
        blocks.push(FlatBlock {
            path: vec![blocks.len()],
            iteration: vec![],
            node_id: id.into(),
            start_s: start,
            dur_s: dur,
            power_from: w,
            power_to: w,
            phase,
            dur_range_s: None,
            pinned_from: false,
            pinned_to: false,
            ranged: None,
        });
    };
    add("warm", 600., 150., Phase::Warmup);
    for k in 0..3 {
        add(&format!("on{k}"), 240., 300., Phase::Work);
        add(&format!("off{k}"), 120., 140., Phase::Recovery);
    }
    add("free", 720., 0., Phase::Free);
    blocks
}

/// 40 min: a 10 min warm-up, 3 × (4 min ERG at 300 W, 2 min easy), a free block; with a power
/// dropout inside an interval, a pause, an HR loss and speed gaps.
fn ride() -> RideInput {
    let (athlete, blocks) = (athlete(), plan());
    let mut seconds = Vec::new();
    let mut workout = 0.;
    for (b, block) in blocks.iter().enumerate() {
        let dur = blocks_dur(block);
        for k in 0..dur {
            let t = f64::from(u32::try_from(seconds.len()).expect("a short ride"));
            let free = block.phase == Phase::Free;
            // A deterministic wobble around the target, cadence and HR rising slowly.
            let wobble = ((t * 0.37).sin() * 6.).round();
            let p = if free {
                210. + ((t * 0.05).sin() * 25.).round()
            } else {
                block.power_from + wobble
            };
            let target = (!free).then_some(block.power_from);
            workout += 1.;
            seconds.push(RecordSecond {
                power: Some(p),
                cadence: Some(88. + (t * 0.11).cos().round()),
                speed: Some(7.5 + p / 100.),
                hr: Some((110. + p / 5. + t / 120.).round()),
                workout_s: Some(workout),
                block: Some(u32::try_from(b).expect("few blocks")),
                control: Some(RecordControl {
                    target_w: target,
                    compliance: target.map_or(ComplianceClass::NoTarget, |tw| {
                        if k < 5 {
                            ComplianceClass::Settling
                        } else {
                            ComplianceClass::of_power(Some(p), tw)
                        }
                    }),
                    adj_rider_pct: 0.,
                    adj_coach_pct: 0.,
                    block_end: (k + 1 == dur).then_some(BlockEnd::Completed),
                }),
            });
        }
    }
    // A 12 s power dropout in the second interval.
    for s in &mut seconds[1000..1012] {
        s.power = None;
        if let Some(c) = s.control.as_mut() {
            c.compliance = ComplianceClass::NoPower;
        }
    }
    // HR lost for 3 min in the free block, speed every 97th second.
    for s in &mut seconds[1900..2080] {
        s.hr = None;
    }
    for s in seconds.iter_mut().step_by(97) {
        s.speed = None;
    }
    // A 90 s pause after the warm-up.
    let pause = RecordSecond {
        power: None,
        cadence: Some(0.),
        speed: None,
        hr: Some(120.),
        workout_s: None,
        block: None,
        control: Some(RecordControl {
            target_w: None,
            compliance: ComplianceClass::Paused,
            adj_rider_pct: 0.,
            adj_coach_pct: 0.,
            block_end: None,
        }),
    };
    seconds.splice(600..600, vec![pause; 90]);
    RideInput {
        seconds,
        record_version: 2,
        blocks,
        athlete: Some(athlete),
        workout_ftp_w: Some(280.),
        kind: RideKind::Workout,
    }
}

/// A block's whole-second duration (the generator's blocks are whole seconds).
fn blocks_dur(b: &FlatBlock) -> u32 {
    let mut n = 0;
    while f64::from(n) < b.dur_s {
        n += 1;
    }
    n
}

/// Equal JSON, numbers to 1e-9 relative (`powf` is the platform's libm).
fn same(a: &Value, b: &Value, at: &str) -> Result<(), String> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (
                x.as_f64().unwrap_or(f64::NAN),
                y.as_f64().unwrap_or(f64::NAN),
            );
            if (x - y).abs() <= 1e-9 * x.abs().max(y.abs()).max(1.) {
                Ok(())
            } else {
                Err(format!("{at}: {x} vs {y}"))
            }
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => x
            .iter()
            .zip(y)
            .enumerate()
            .try_for_each(|(i, (x, y))| same(x, y, &format!("{at}[{i}]"))),
        (Value::Object(x), Value::Object(y)) if x.len() == y.len() => {
            x.iter().try_for_each(|(k, v)| {
                y.get(k)
                    .ok_or_else(|| format!("{at}.{k}: missing"))
                    .and_then(|w| same(v, w, &format!("{at}.{k}")))
            })
        }
        _ if a == b => Ok(()),
        _ => Err(format!("{at}: {a} vs {b}")),
    }
}

#[test]
fn the_golden_fixture_pins_the_analysis_version() {
    let (ride_path, expected_path) = (dir().join("ride.json"), dir().join("expected.json"));
    let write = std::env::var_os("CRANK_WRITE_ANALYSIS_FIXTURE").is_some();
    if write && !ride_path.exists() {
        std::fs::create_dir_all(dir()).unwrap();
        std::fs::write(&ride_path, serde_json::to_string(&ride()).unwrap() + "\n").unwrap();
    }
    let input: RideInput =
        serde_json::from_str(&std::fs::read_to_string(&ride_path).unwrap()).unwrap();
    let actual = serde_json::to_value(analyse(&input)).unwrap();
    let expected: Option<Value> = std::fs::read_to_string(&expected_path)
        .ok()
        .map(|s| serde_json::from_str(&s).unwrap());
    let diff = expected.as_ref().map(|e| same(&actual, e, "$"));
    let version = expected.as_ref().and_then(|e| e["version"].as_u64());
    if write {
        assert!(
            !(version == Some(u64::from(ANALYSIS_VERSION)) && matches!(diff, Some(Err(_)))),
            "the output changed at the same ANALYSIS_VERSION {ANALYSIS_VERSION}: bump it ({diff:?})"
        );
        std::fs::write(
            &expected_path,
            serde_json::to_string_pretty(&actual).unwrap() + "\n",
        )
        .unwrap();
        return;
    }
    assert_eq!(
        version,
        Some(u64::from(ANALYSIS_VERSION)),
        "ANALYSIS_VERSION changed: regenerate with `just analysis-fixture`"
    );
    if let Some(Err(e)) = diff {
        panic!("the analysis output changed without an ANALYSIS_VERSION bump: {e}");
    }
}
