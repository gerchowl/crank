//! The ride record on `crank-store`, and the summary written when a ride finishes
//! (ADR-0001 §5–6). The engine calls the recorder synchronously on its task.
use crate::analysis::Executor;
use crate::dto::{BlockSummary, RideSummary};
use crank_domain::analysis::{RideInput, RideKind, analyse};
use crank_domain::athlete::AthleteSnapshot;
use crank_domain::record::BlockEnd;
use crank_domain::workout::{CompiledWorkout, Workout};
use crank_engine::{
    BLOCK_METRIC, METRICS, RECORD_VERSION, RecordError, RideFinish, RideRecorder, SecondRow,
};
use crank_store::{
    CompiledJson, EndCause, JsonColumn, NewRide, RideAthleteJson, RideSummaryJson, RideWorkoutJson,
    Sample, Store, StoreError,
};
use std::sync::Arc;

/// The record metric of [`SecondRow`]'s block end ([`METRICS`]'s last).
const BLOCK_END_METRIC: &str = METRICS[9];
use std::time::{SystemTime, UNIX_EPOCH};

/// UTC Unix seconds now.
pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// Everything a ride record needs besides its seconds.
pub(crate) struct RideMeta {
    pub(crate) id: String,
    pub(crate) workout: Workout,
    pub(crate) compiled: CompiledWorkout,
    /// The athlete model frozen at load: stored as `ride.athlete_json` (ADR-0009 §2.1.4).
    pub(crate) athlete: AthleteSnapshot,
    pub(crate) trainer_device_id: Option<String>,
    pub(crate) hr_device_id: Option<String>,
    pub(crate) telemetry_source: &'static str,
}

/// [`RideRecorder`] over the store; keeps the seconds to summarize them at the end, and queues
/// the ride's analysis once its record is closed (ADR-0009 §2.2.1, trigger 1).
pub(crate) struct StoreRecorder {
    store: Arc<Store>,
    meta: RideMeta,
    rows: Vec<SecondRow>,
    analysis: Executor,
}
impl StoreRecorder {
    pub(crate) fn new(store: Arc<Store>, meta: RideMeta, analysis: Executor) -> Self {
        Self {
            store,
            meta,
            rows: Vec::new(),
            analysis,
        }
    }
}
fn record_error(e: &StoreError) -> RecordError {
    RecordError(e.to_string())
}
impl RideRecorder for StoreRecorder {
    fn start(&mut self, metrics: &[&str]) -> Result<(), RecordError> {
        let m = &self.meta;
        let compiled = with_version(&m.compiled, 1).and_then(|v| CompiledJson::parse(&v));
        self.store
            .start_ride(NewRide {
                id: m.id.clone(),
                started_at: unix_now(),
                workout: RideWorkoutJson::new(&m.workout).map_err(|e| record_error(&e))?,
                compiled: compiled.map_err(|e| record_error(&e))?,
                athlete: RideAthleteJson::new(&m.athlete).map_err(|e| record_error(&e))?,
                trainer_device_id: m.trainer_device_id.clone(),
                hr_device_id: m.hr_device_id.clone(),
                telemetry_source: m.telemetry_source.into(),
                // The engine's metrics plus the block cursor of each second (the engine
                // is the single source of truth for which block a second belongs to).
                metrics: metrics
                    .iter()
                    .copied()
                    .chain([BLOCK_METRIC])
                    .map(str::to_owned)
                    .collect(),
                record_version: RECORD_VERSION,
            })
            .map_err(|e| record_error(&e))
    }
    fn append_second(&mut self, session_s: u32, row: &SecondRow) -> Result<(), RecordError> {
        let samples = METRICS
            .iter()
            .zip(row.values())
            .map(|(metric, value)| Sample {
                metric: (*metric).to_owned(),
                value,
                estimated: false,
            })
            .chain([Sample {
                metric: BLOCK_METRIC.to_owned(),
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "block indices are far below 2^24"
                )]
                value: row.block.map(|b| b as f32),
                estimated: false,
            }])
            .collect();
        self.store
            .append_second(&self.meta.id, session_s, samples)
            .map_err(|e| record_error(&e))?;
        self.rows.push(*row);
        Ok(())
    }
    fn set_block_end(&mut self, session_s: u32, end: BlockEnd) -> Result<(), RecordError> {
        self.store
            .amend_second(
                &self.meta.id,
                session_s,
                BLOCK_END_METRIC,
                Some(f32::from(end.code())),
            )
            .map_err(|e| record_error(&e))?;
        if let Some(c) = usize::try_from(session_s)
            .ok()
            .and_then(|i| self.rows.get_mut(i))
            .and_then(|r| r.control.as_mut())
        {
            c.block_end = Some(end);
        }
        Ok(())
    }
    fn finish(&mut self, how: RideFinish) -> Result<(), RecordError> {
        let summary = summarize(&self.rows, &self.meta);
        let json = with_version(&summary, SUMMARY_VERSION)
            .and_then(|v| RideSummaryJson::parse(&v))
            .map_err(|e| record_error(&e))?;
        self.store
            .finish_ride(&self.meta.id, unix_now(), json, end_cause(how))
            .map_err(|e| record_error(&e))?;
        self.analysis.ride_ended(&self.meta.id);
        Ok(())
    }
}
/// The ride's end cause for how the engine finished it (ADR-0009 §2.3.2): the engine's `Stop`
/// is the rider's End (the app quitting, `Core::shutdown`, ends the ride the same way). A forced
/// end is written by `Store::abort_ride`, a crash by the store's recovery; no path ends a ride
/// for safety yet (#762).
fn end_cause(how: RideFinish) -> EndCause {
    match how {
        RideFinish::Completed => EndCause::Completed,
        RideFinish::Stopped => EndCause::RiderEnd,
    }
}
/// The `v` of a stored `ride.summary_json` (#718). 2: the values of the domain analysis (NP run by
/// run, paused seconds in the duration only, a metric below its coverage minimum `null`). 1: the
/// summary before it, whose NP and averages joined power across gaps and pauses. Both decode to
/// the same [`RideSummary`] and readers show them alike (`core.rs` `Core::rides_list`); the
/// ride's `ride_analysis` (#719) is what tells them apart and replaces a v1 figure.
const SUMMARY_VERSION: u32 = 2;

/// Serialize `value` as a JSON object with the `v` envelope `version` of the store's columns.
fn with_version<T: serde::Serialize>(value: &T, version: u32) -> Result<String, StoreError> {
    let invalid = |reason: String| StoreError::InvalidInput(reason);
    let mut v = serde_json::to_value(value).map_err(|e| invalid(e.to_string()))?;
    v.as_object_mut()
        .ok_or_else(|| invalid("not an object".into()))?
        .insert("v".into(), version.into());
    Ok(v.to_string())
}

/// The free ride's workout id (`core.rs` starts it; the store's kind rule reads the same id).
const FREE_RIDE_ID: &str = "free-ride";

/// The summary of a ride's seconds: the values of the domain analysis
/// (`crank_domain::analysis::analyse`, ADR-0009 §2.3.1), so the stored summary and the analysis
/// agree (§2.3.1.1: NP run by run, paused seconds in the duration only, a metric below its
/// coverage minimum absent). Per block, the analysis interval of each compiled block.
pub(crate) fn summarize(rows: &[SecondRow], meta: &RideMeta) -> RideSummary {
    let a = analyse(&RideInput {
        seconds: rows.iter().map(SecondRow::record_second).collect(),
        record_version: RECORD_VERSION,
        blocks: meta.compiled.blocks.clone(),
        athlete: Some(meta.athlete),
        workout_ftp_w: Some(meta.workout.ftp),
        kind: if meta.workout.id == FREE_RIDE_ID {
            RideKind::Free
        } else {
            RideKind::Workout
        },
    });
    RideSummary {
        duration_s: f64::from(a.duration_s),
        avg_power_w: a.avg_power_w.value().copied(),
        np_w: a.np_w.value().copied(),
        avg_hr_bpm: a.hr_avg_bpm.value().copied(),
        kj: a.work_kj.value().copied().unwrap_or(0.0),
        blocks: a
            .intervals
            .iter()
            .map(|i| BlockSummary {
                index: i.block,
                planned_s: i.planned_s,
                planned_w: i.planned_w,
                actual_s: f64::from(i.riding_s),
                actual_w: i.stats.avg_power_w,
            })
            .collect(),
        avg_power_why: a.avg_power_w.reason(),
        np_why: a.np_w.reason(),
        avg_hr_why: a.hr_avg_bpm.reason(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crank_domain::analysis::run_wise_np;
    use crank_domain::workout::{FlatBlock, Phase, normalized_power};

    fn block(start_s: f64, dur_s: f64, w: f64) -> FlatBlock {
        FlatBlock {
            path: vec![],
            iteration: vec![],
            node_id: String::new(),
            start_s,
            dur_s,
            power_from: w,
            power_to: w,
            phase: Phase::Work,
            dur_range_s: None,
            pinned_from: false,
            pinned_to: false,
            ranged: None,
        }
    }
    fn meta(blocks: Vec<FlatBlock>) -> RideMeta {
        RideMeta {
            id: "r".into(),
            workout: Workout {
                id: "w".into(),
                name: "w".into(),
                ftp: 250.0,
                vars: Vec::new(),
                nodes: vec![],
            },
            compiled: CompiledWorkout {
                blocks,
                total_s: 0.0,
                total_range_s: [0.0, 0.0],
                tss: 0.0,
                intensity_factor: 0.0,
                time_in_zone_s: [0; 7],
                issues: vec![],
                tss_range: None,
                ranged_groups: Vec::new(),
            },
            athlete: AthleteSnapshot::default(),
            trainer_device_id: None,
            hr_device_id: None,
            telemetry_source: "test",
        }
    }
    /// A riding second (it has a workout position) in `block`.
    fn row(power: Option<f32>, hr: Option<f32>, block: Option<u32>) -> SecondRow {
        SecondRow {
            power,
            hr,
            block,
            workout_s: Some(0.0),
            ..SecondRow::default()
        }
    }
    /// A paused second: no riding tick, so no block and no workout position.
    fn paused(power: Option<f32>, hr: Option<f32>) -> SecondRow {
        SecondRow {
            power,
            hr,
            ..SecondRow::default()
        }
    }

    #[test]
    fn summary_attributes_seconds_by_the_engines_block_and_skips_gaps() {
        let mut rows = vec![row(Some(100.0), Some(120.0), Some(0)); 40];
        rows.extend(vec![row(None, Some(140.0), Some(0)); 10]);
        rows.extend(vec![paused(Some(900.0), Some(200.0)); 5]);
        rows.extend(vec![row(Some(300.0), Some(160.0), Some(1)); 40]);
        let s = summarize(
            &rows,
            &meta(vec![block(0.0, 50.0, 150.0), block(50.0, 40.0, 250.0)]),
        );
        // Paused seconds are in the duration only (ADR-0009 §2.3.1.1).
        assert!((s.duration_s - 95.0).abs() < f64::EPSILON);
        assert!((s.avg_power_w.unwrap() - 200.0).abs() < 1e-9);
        assert!((s.avg_hr_bpm.unwrap() - 140.0).abs() < 1e-9);
        assert!((s.kj - 16.0).abs() < 1e-9);
        assert_eq!(s.blocks.len(), 2);
        // The pause belongs to the block whose lap was open (block 0), but is no riding second.
        assert!((s.blocks[0].actual_s - 50.0).abs() < f64::EPSILON);
        assert!((s.blocks[0].actual_w.unwrap() - 100.0).abs() < 1e-9);
        assert!((s.blocks[1].actual_s - 40.0).abs() < f64::EPSILON);
        assert!((s.blocks[1].actual_w.unwrap() - 300.0).abs() < 1e-9);
        assert!((s.blocks[1].planned_w - 250.0).abs() < 1e-9);
    }

    #[test]
    fn the_summary_np_never_spans_a_gap() {
        // ADR-0009 §2.8 "Gaps and pauses": a 10 s dropout in the middle of a ride. The old summary
        // joined the power across the gap, so 30 s windows mixed both sides.
        let mut rows = vec![row(Some(100.0), None, None); 60];
        rows.extend(vec![row(None, None, None); 10]);
        rows.extend(vec![row(Some(300.0), None, None); 60]);
        let s = summarize(&rows, &meta(vec![]));
        let trace: Vec<Option<f64>> = rows.iter().map(|r| r.power.map(f64::from)).collect();
        let runwise = run_wise_np(&trace).unwrap().unwrap();
        let joined: Vec<f64> = trace.iter().flatten().copied().collect();
        let joined = normalized_power(&joined).unwrap();
        let np = s.np_w.unwrap();
        assert!((np - runwise).abs() < 1e-9, "{np} vs {runwise}");
        assert!(
            (np - joined).abs() > 1.0,
            "{np} equals the joined trace's {joined}"
        );
    }

    #[test]
    fn power_below_coverage_has_no_averages_but_its_work() {
        // 59 s of power: below the 60 s minimum of a power metric (§2.3.1.1).
        let rows = vec![row(Some(200.0), Some(130.0), None); 59];
        let s = summarize(&rows, &meta(vec![]));
        assert!(s.avg_power_w.is_none() && s.np_w.is_none());
        assert!((s.kj - 11.8).abs() < 1e-9);
        assert!((s.avg_hr_bpm.unwrap() - 130.0).abs() < 1e-9);
    }

    #[test]
    fn the_sim_walks_short_ride_has_no_average_power_and_says_why() {
        // The shape of the e2e MVP walk's ride (mvp.e2e.mjs, #256): 30 s recorded, 18 s riding,
        // a 3 s pause, 9 s riding, the strap lost for the last 3 s. Every riding second has power,
        // but 27 s is under a power metric's 60 s minimum (ADR-0009 §2.3.1.1), so average power
        // and NP are missing with the reason, while HR (24 of 27 s, ≥ 60 %) and work are shown.
        let mut rows = vec![row(Some(155.0), Some(75.0), Some(0)); 18];
        rows.extend(vec![paused(None, None); 3]);
        rows.extend(vec![row(Some(200.0), Some(94.0), Some(1)); 6]);
        rows.extend(vec![row(Some(230.0), None, Some(1)); 3]);
        let s = summarize(
            &rows,
            &meta(vec![block(0.0, 60.0, 150.0), block(60.0, 60.0, 240.0)]),
        );
        assert!((s.duration_s - 30.0).abs() < f64::EPSILON);
        assert_eq!(s.avg_power_w, None);
        assert_eq!(s.avg_power_why.as_deref(), Some("power for 0:27 of 0:27"));
        assert_eq!(s.np_w, None);
        assert_eq!(s.np_why.as_deref(), Some("power for 0:27 of 0:27"));
        assert!(s.avg_hr_bpm.is_some() && s.avg_hr_why.is_none());
        assert!((s.kj - 4.68).abs() < 1e-9);
        // A minute of the same riding gives the number, and no reason.
        let rows = vec![row(Some(155.0), Some(75.0), Some(0)); 60];
        let s = summarize(&rows, &meta(vec![block(0.0, 60.0, 150.0)]));
        assert!((s.avg_power_w.unwrap() - 155.0).abs() < 1e-9);
        assert_eq!(s.avg_power_why, None);
    }

    #[test]
    fn a_skip_does_not_misplace_seconds() {
        // 10 s in block 0, a skip, then 20 s in block 1 of a 30 s + 30 s plan. The
        // workout position keeps counting through the skip, so only the engine's block index is right.
        let mut rows = vec![row(Some(100.0), None, Some(0)); 10];
        rows.extend(vec![row(Some(200.0), None, Some(1)); 20]);
        let s = summarize(
            &rows,
            &meta(vec![block(0.0, 30.0, 100.0), block(30.0, 30.0, 200.0)]),
        );
        assert!((s.blocks[0].actual_s - 10.0).abs() < f64::EPSILON);
        assert!((s.blocks[1].actual_s - 20.0).abs() < f64::EPSILON);
        assert!((s.blocks[0].actual_w.unwrap() - 100.0).abs() < 1e-9);
        assert!((s.blocks[1].actual_w.unwrap() - 200.0).abs() < 1e-9);
        // Skipping twice: a block that was skipped through has no seconds, no power.
        let mut rows = vec![row(Some(100.0), None, Some(0)); 5];
        rows.extend(vec![row(Some(300.0), None, Some(2)); 7]);
        let plan = vec![
            block(0.0, 30.0, 100.0),
            block(30.0, 30.0, 200.0),
            block(60.0, 30.0, 300.0),
        ];
        let s = summarize(&rows, &meta(plan));
        let secs: Vec<f64> = s.blocks.iter().map(|b| b.actual_s).collect();
        assert_eq!(secs, [5.0, 0.0, 7.0]);
        assert!(s.blocks[1].actual_w.is_none());
    }

    #[test]
    fn the_summary_envelope_is_version_2() {
        let s = summarize(&[], &meta(vec![]));
        let json = with_version(&s, SUMMARY_VERSION).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["v"], 2);
        // A version-1 summary, which has no reasons, decodes to the same shape without them.
        let mut old = v.clone();
        old["v"] = 1.into();
        for k in ["avgPowerWhy", "npWhy", "avgHrWhy"] {
            old.as_object_mut().unwrap().remove(k);
        }
        let s = RideSummary {
            avg_power_why: None,
            np_why: None,
            avg_hr_why: None,
            ..s
        };
        assert_eq!(serde_json::from_value::<RideSummary>(old).unwrap(), s);
    }

    #[test]
    fn an_empty_ride_has_no_averages() {
        let s = summarize(&[], &meta(vec![]));
        assert!(s.avg_power_w.is_none() && s.np_w.is_none() && s.avg_hr_bpm.is_none());
        assert!(s.kj.abs() < f64::EPSILON && s.blocks.is_empty());
    }

    /// #761 (ADR-0009 §2.3.2): the rider's ± per second goes through the store and back
    /// unchanged, at both bounds and between them, beside the adjusted target. The metric has
    /// been in the version-2 record since #717 and the store keeps metrics by name, so no
    /// schema migration comes with it; a version-1 record (`tests/record_v1.rs`) has none.
    #[test]
    fn the_riders_adjustment_round_trips_through_the_store() {
        use crank_domain::record::ComplianceClass;
        use crank_engine::{SecondControl, decode_record};
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open_owner(dir.path()).unwrap());
        let analysis = crate::analysis::Owner::new(store.clone());
        let mut rec = StoreRecorder::new(
            store.clone(),
            meta(vec![block(0.0, 600.0, 200.0)]),
            Executor::clone(&analysis),
        );
        rec.start(&METRICS).unwrap();
        let rows: Vec<SecondRow> = [-50_i8, -45, -5, 0, 5, 20, 25]
            .iter()
            .map(|pct| SecondRow {
                power: Some(190.0),
                workout_s: Some(1.0),
                block: Some(0),
                control: Some(SecondControl {
                    target_w: Some(200.0 * (1.0 + f32::from(*pct) / 100.0)),
                    compliance: ComplianceClass::Within,
                    adj_rider_pct: f32::from(*pct),
                    adj_coach_pct: 0.0,
                    block_end: None,
                }),
                ..SecondRow::default()
            })
            .collect();
        for (s, row) in (0..).zip(&rows) {
            rec.append_second(s, row).unwrap();
        }
        rec.finish(RideFinish::Completed).unwrap();
        let record = store.record("r").unwrap().expect("the ride's record");
        assert_eq!(record.record_version, 2);
        let back = decode_record(record.record_version, &record.metrics).unwrap();
        assert_eq!(back, rows);
        let adj: Vec<_> = back
            .iter()
            .map(|r| r.control.map(|c| c.adj_rider_pct))
            .collect();
        assert_eq!(
            adj,
            [-50.0, -45.0, -5.0, 0.0, 5.0, 20.0, 25.0]
                .map(Some)
                .to_vec()
        );
    }
}
