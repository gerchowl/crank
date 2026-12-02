//! The post-ride analysis's derived rows (ADR-0009 §2.2.3, migration 0006) and the derived
//! baselines (§2.2.5). `metrics_json` and its narrow tables are written from the same
//! [`RideAnalysis`] in one transaction: the narrow tables are projections, never a second
//! computation.
use crate::StoreError;
use crank_domain::analysis::{
    ANALYSIS_VERSION, Bin, HrAtPowerBand, Interval, Metric, MmpPoint, RideAnalysis, UsualTau,
};
use crank_domain::hr_zone::HrZoneModel;
use rusqlite::{Connection, OptionalExtension, Transaction, params};

/// The `v` of every JSON envelope this module writes (`metrics_json`, `lap.stats_json`,
/// `athlete_baseline.value_json`).
const ENVELOPE_V: u32 = 1;

/// One `lap` row (ADR-0001 §6): an analysis interval that was ridden, with where it lies in the
/// record.
#[derive(Clone, Debug, PartialEq)]
pub struct LapRow {
    /// Zero-based, in ride order.
    pub idx: u32,
    /// Session second of its first second.
    pub start_s: f64,
    /// Session second after its last second.
    pub end_s: f64,
    /// Workout position where it began.
    pub workout_start_s: f64,
    /// Workout position where it ended.
    pub workout_end_s: f64,
    /// The interval; stored whole as `stats_json`.
    pub interval: Interval,
}

/// What the executor stores for one ride (ADR-0009 §2.2.7).
#[derive(Clone, Debug)]
pub enum AnalysisWrite {
    /// The analysis, and the laps of its intervals.
    Ok {
        /// The whole analysis.
        analysis: Box<RideAnalysis>,
        /// Its ridden intervals.
        laps: Vec<LapRow>,
    },
    /// The ride's record could not be read, or the analysis panicked: the error text.
    Failed(String),
}

/// A stored `ride_analysis` row's result.
#[derive(Clone, Debug, PartialEq)]
pub enum StoredOutcome {
    /// Analysed; `None` when it is of another [`ANALYSIS_VERSION`] than this build's, which this
    /// build does not decode (the backfill replaces an older one).
    Ok(Option<Box<RideAnalysis>>),
    /// Failed, with the error.
    Failed(String),
}

/// A stored `ride_analysis` row.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredAnalysis {
    /// The analysis version it was computed at.
    pub version: u32,
    /// UTC Unix seconds.
    pub computed_at: i64,
    /// Its result.
    pub outcome: StoredOutcome,
}

/// The derived baselines (ADR-0009 §2.2.5), as one set.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Baselines {
    /// HR at power, lowest band first.
    pub hr_at_power: Vec<HrAtPowerBand>,
    /// The usual HR-recovery τ; `None` without a fit.
    pub usual_tau: Option<UsualTau>,
    /// The 90-day power histogram, 10 W bins.
    pub typical_power: Vec<Bin>,
    /// The 90-day HR histogram, 5 bpm bins.
    pub typical_hr: Vec<Bin>,
}

fn json<T: serde::Serialize>(value: &T) -> Result<String, StoreError> {
    let invalid = |reason: String| StoreError::InvalidInput(reason);
    let mut v = serde_json::to_value(value).map_err(|e| invalid(e.to_string()))?;
    let object = v
        .as_object_mut()
        .ok_or_else(|| invalid("not an object".into()))?;
    object.insert("v".into(), ENVELOPE_V.into());
    Ok(v.to_string())
}

/// The name a zone label is stored under (its serde name: `Z1`, `Z5a`, …).
fn zone_name<T: serde::Serialize>(label: &T) -> Result<String, StoreError> {
    serde_json::to_value(label)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .ok_or_else(|| StoreError::InvalidInput("a zone label that is not a name".into()))
}

/// The scalar metrics of `a` that are valid, by their `ride_metric` names.
fn scalars(a: &RideAnalysis) -> Vec<(&'static str, f64)> {
    let mut out = vec![
        ("duration_s", f64::from(a.duration_s)),
        ("riding_s", f64::from(a.riding_s)),
        ("moving_s", f64::from(a.moving_s)),
        ("self_paced_s", f64::from(a.self_paced_s)),
    ];
    let metrics: [(&'static str, &Metric<f64>); 15] = [
        ("work_kj", &a.work_kj),
        ("kj_per_kg", &a.kj_per_kg),
        ("avg_power_w", &a.avg_power_w),
        ("np_w", &a.np_w),
        ("intensity_factor", &a.intensity_factor),
        ("tss", &a.tss),
        ("variability_index", &a.variability_index),
        ("kj_above_cp", &a.kj_above_cp),
        ("hr_avg_bpm", &a.hr_avg_bpm),
        ("hr_peak_bpm", &a.hr_peak_bpm),
        ("efficiency_factor", &a.efficiency_factor),
        ("decoupling_pct", &a.decoupling_pct),
        ("cadence_avg_rpm", &a.cadence_avg_rpm),
        ("cadence_drift_rpm", &a.cadence_drift_rpm),
        ("on_target", &a.on_target),
    ];
    out.extend(
        metrics
            .into_iter()
            .filter_map(|(name, m)| m.value().map(|v| (name, *v))),
    );
    out.extend(a.wbal.value().map(|w| ("wbal_min_j", w.min_j)));
    out.extend(a.distance.value().map(|d| ("distance_m", d.metres)));
    out
}

/// Replace every derived row of `ride_id` with `write`, in `tx` (ADR-0009 §2.2.2).
pub(crate) fn put(
    tx: &Transaction<'_>,
    ride_id: &str,
    write: &AnalysisWrite,
    computed_at: i64,
) -> Result<(), StoreError> {
    let ended: Option<Option<i64>> = tx
        .query_row("SELECT ended_at FROM ride WHERE id=?1", [ride_id], |r| {
            r.get(0)
        })
        .optional()?;
    match ended {
        None => return Err(StoreError::NotFound(format!("ride {ride_id:?}"))),
        Some(None) => {
            return Err(StoreError::Conflict(format!(
                "ride {ride_id:?} is still open"
            )));
        }
        Some(Some(_)) => {}
    }
    for table in [
        "ride_metric",
        "ride_mmp",
        "ride_zone_time",
        "ride_hist",
        "lap",
    ] {
        tx.execute(&format!("DELETE FROM {table} WHERE ride_id=?1"), [ride_id])?;
    }
    let (status, error, metrics) = match write {
        AnalysisWrite::Ok { analysis, .. } => ("ok", None, Some(json(analysis.as_ref())?)),
        AnalysisWrite::Failed(e) => ("failed", Some(e.as_str()), None),
    };
    tx.execute(
        "INSERT INTO ride_analysis (ride_id,version,status,error,computed_at,metrics_json)
         VALUES (?1,?2,?3,?4,?5,?6)
         ON CONFLICT(ride_id) DO UPDATE SET version=excluded.version,status=excluded.status,
         error=excluded.error,computed_at=excluded.computed_at,metrics_json=excluded.metrics_json",
        params![
            ride_id,
            ANALYSIS_VERSION,
            status,
            error,
            computed_at,
            metrics
        ],
    )?;
    match write {
        AnalysisWrite::Ok { analysis, laps } => projections(tx, ride_id, analysis, laps),
        AnalysisWrite::Failed(_) => Ok(()),
    }
}

/// The narrow rows and laps of `a`, the projections of its `metrics_json` (§2.2.3).
fn projections(
    tx: &Transaction<'_>,
    ride_id: &str,
    a: &RideAnalysis,
    laps: &[LapRow],
) -> Result<(), StoreError> {
    let mut metric = tx.prepare_cached("INSERT INTO ride_metric VALUES (?1,?2,?3)")?;
    for (name, value) in scalars(a) {
        metric.execute(params![ride_id, name, value])?;
    }
    let mut mmp = tx.prepare_cached("INSERT INTO ride_mmp VALUES (?1,?2,?3,?4,?5,?6)")?;
    let curves: [(&str, &[MmpPoint]); 2] = [("all", &a.mmp), ("self_paced", &a.mmp_self_paced)];
    for (curve, points) in curves {
        for p in points {
            mmp.execute(params![
                ride_id,
                curve,
                p.duration_s,
                p.watts,
                p.start_s,
                p.self_paced
            ])?;
        }
    }
    let mut zone = tx.prepare_cached("INSERT INTO ride_zone_time VALUES (?1,?2,?3,?4)")?;
    if let Some(z) = a.power_zones_s.value() {
        for (i, seconds) in z.iter().enumerate() {
            zone.execute(params![
                ride_id,
                "power_coggan7",
                format!("Z{}", i + 1),
                seconds
            ])?;
        }
    }
    if let Some(hr) = a.hr_zones.value() {
        let scheme = match hr.model {
            HrZoneModel::Lthr => "hr_friel7",
            HrZoneModel::HrMax => "hr_max5",
        };
        for z in &hr.zones {
            zone.execute(params![ride_id, scheme, zone_name(&z.label)?, z.seconds])?;
        }
    }
    let mut hist = tx.prepare_cached("INSERT INTO ride_hist VALUES (?1,?2,?3,?4)")?;
    let histograms = [
        ("power", &a.histograms.power),
        ("hr", &a.histograms.hr),
        ("cadence", &a.histograms.cadence),
    ];
    for (name, h) in histograms {
        for b in h.value().into_iter().flatten().filter(|b| b.seconds > 0) {
            hist.execute(params![ride_id, name, b.lo, b.seconds])?;
        }
    }
    let mut lap = tx.prepare_cached("INSERT INTO lap VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)")?;
    for l in laps {
        let path = serde_json::to_string(&l.interval.path)
            .map_err(|e| StoreError::InvalidInput(e.to_string()))?;
        lap.execute(params![
            ride_id,
            l.idx,
            l.interval.node_id,
            path,
            l.start_s,
            l.end_s,
            l.workout_start_s,
            l.workout_end_s,
            json(&l.interval)?
        ])?;
    }
    Ok(())
}

/// A `ride_analysis` row: version, status, error, computed at, metrics.
type AnalysisRow = (u32, String, Option<String>, i64, Option<String>);

/// The stored analysis of `ride_id`, if any.
pub(crate) fn get(db: &Connection, ride_id: &str) -> Result<Option<StoredAnalysis>, StoreError> {
    let row: Option<AnalysisRow> = db
        .query_row(
            "SELECT version,status,error,computed_at,metrics_json FROM ride_analysis
             WHERE ride_id=?1",
            [ride_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((version, status, error, computed_at, metrics)) = row else {
        return Ok(None);
    };
    let invalid = |reason: String| StoreError::InvalidJson {
        table: "ride_analysis",
        column: "metrics_json",
        reason,
    };
    let outcome = match (status.as_str(), error, metrics) {
        ("failed", Some(e), _) => StoredOutcome::Failed(e),
        ("ok", _, Some(m)) if version == ANALYSIS_VERSION => StoredOutcome::Ok(Some(Box::new(
            serde_json::from_str(&m).map_err(|e| invalid(e.to_string()))?,
        ))),
        ("ok", _, Some(_)) => StoredOutcome::Ok(None),
        _ => return Err(invalid(format!("a {status} row without its result"))),
    };
    Ok(Some(StoredAnalysis {
        version,
        computed_at,
        outcome,
    }))
}

/// Closed rides with no analysis or one older than `version`, newest first.
pub(crate) fn backlog(db: &Connection, version: u32) -> Result<Vec<String>, StoreError> {
    Ok(db
        .prepare(
            "SELECT r.id FROM ride r LEFT JOIN ride_analysis a ON a.ride_id = r.id
             WHERE r.ended_at IS NOT NULL AND (a.ride_id IS NULL OR a.version < ?1)
             ORDER BY r.started_at DESC, r.id DESC",
        )?
        .query_map([version], |r| r.get(0))?
        .collect::<Result<_, _>>()?)
}

/// The baseline input set (ADR-0009 §2.2.5, amended #719): closed rides started at or after
/// `since` with an `ok` analysis of this build's version and a record of at least
/// `record_version`, newest first. Every analysis-derived baseline reads this one set (HR at power
/// with `record_version` 2, the typical histograms with any); the usual τ reads `recovery`.
pub(crate) fn baseline_rides(
    db: &Connection,
    since: i64,
    record_version: u32,
) -> Result<Vec<String>, StoreError> {
    Ok(db
        .prepare(
            "SELECT r.id FROM ride r JOIN ride_analysis a ON a.ride_id = r.id
             WHERE r.ended_at IS NOT NULL AND r.started_at >= ?1 AND r.record_version >= ?2
             AND a.status = 'ok' AND a.version = ?3
             ORDER BY r.started_at DESC, r.id DESC",
        )?
        .query_map(params![since, record_version, ANALYSIS_VERSION], |r| {
            r.get(0)
        })?
        .collect::<Result<_, _>>()?)
}

/// The summed `metric` histogram over the baseline input set of [`baseline_rides`] (any record
/// version).
pub(crate) fn typical(db: &Connection, metric: &str, since: i64) -> Result<Vec<Bin>, StoreError> {
    Ok(db
        .prepare(
            "SELECT h.bin_lo, SUM(h.seconds) FROM ride_hist h
             JOIN ride r ON r.id = h.ride_id JOIN ride_analysis a ON a.ride_id = h.ride_id
             WHERE h.metric = ?1 AND r.started_at >= ?2 AND r.ended_at IS NOT NULL
             AND a.status = 'ok' AND a.version = ?3
             GROUP BY h.bin_lo ORDER BY h.bin_lo",
        )?
        .query_map(params![metric, since, ANALYSIS_VERSION], |r| {
            Ok(Bin {
                lo: r.get(0)?,
                seconds: r.get(1)?,
            })
        })?
        .collect::<Result<_, _>>()?)
}

/// The latest `limit` valid HR-recovery τ fits (`recovery.tau_s`), newest ride first: a τ that
/// is not a finite, positive number is left out before the limit, so the limit counts valid fits.
pub(crate) fn recovery_taus(db: &Connection, limit: usize) -> Result<Vec<f64>, StoreError> {
    Ok(db
        .prepare(
            "SELECT c.tau_s FROM recovery c JOIN ride r ON r.id = c.ride_id
             WHERE typeof(c.tau_s) IN ('real', 'integer') AND c.tau_s > 0
             -- 9e999 reads as +Inf in SQLite: this leaves out an infinite tau (NaN is stored as NULL).
             AND c.tau_s < 9e999
             ORDER BY r.started_at DESC, c.ride_id DESC, c.node_id DESC, c.iteration DESC
             LIMIT ?1",
        )?
        .query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |r| r.get(0))?
        .collect::<Result<_, _>>()?)
}

/// Replace every baseline with `b`, in `tx`.
pub(crate) fn put_baselines(
    tx: &Transaction<'_>,
    b: &Baselines,
    computed_at: i64,
) -> Result<(), StoreError> {
    tx.execute("DELETE FROM athlete_baseline", [])?;
    let mut put = tx.prepare_cached("INSERT INTO athlete_baseline VALUES (?1,?2,?3,?4,?5)")?;
    let mut row = |kind: &str, key: String, value: String| -> Result<(), StoreError> {
        put.execute(params![kind, key, value, ANALYSIS_VERSION, computed_at])?;
        Ok(())
    };
    for band in &b.hr_at_power {
        row("hr_at_power", format!("{}", band.band_lo_w), json(band)?)?;
    }
    if let Some(t) = &b.usual_tau {
        row("usual_tau", "hr_recovery".into(), json(t)?)?;
    }
    for (key, bins) in [("power", &b.typical_power), ("hr", &b.typical_hr)] {
        if !bins.is_empty() {
            row(
                "typical_distribution",
                key.into(),
                json(&serde_json::json!({ "bins": bins }))?,
            )?;
        }
    }
    Ok(())
}

/// See [`crate::Store::baselines_owed`].
pub(crate) fn baselines_owed(db: &Connection) -> Result<bool, StoreError> {
    Ok(db.query_row(
        "SELECT EXISTS (SELECT 1 FROM athlete_baseline WHERE version <> ?1)
         OR EXISTS (SELECT 1 FROM ride_analysis a JOIN ride r ON r.id = a.ride_id
             WHERE r.ended_at IS NOT NULL AND a.status = 'ok' AND a.version = ?1
             AND a.computed_at > COALESCE((SELECT MAX(computed_at) FROM athlete_baseline), ?2))",
        params![ANALYSIS_VERSION, i64::MIN],
        |r| r.get(0),
    )?)
}

/// The `value_json` of a `typical_distribution` row.
#[derive(serde::Deserialize)]
struct Bins {
    bins: Vec<Bin>,
}

/// The stored baselines of this build's version (one of another version is not read).
pub(crate) fn baselines(db: &Connection) -> Result<Baselines, StoreError> {
    let mut out = Baselines::default();
    let mut stmt = db.prepare(
        "SELECT kind,key,value_json FROM athlete_baseline WHERE version=?1 ORDER BY kind,key",
    )?;
    let rows = stmt.query_map([ANALYSIS_VERSION], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (kind, key, value) = row?;
        let invalid = |e: serde_json::Error| StoreError::InvalidJson {
            table: "athlete_baseline",
            column: "value_json",
            reason: e.to_string(),
        };
        match (kind.as_str(), key.as_str()) {
            ("hr_at_power", _) => out
                .hr_at_power
                .push(serde_json::from_str(&value).map_err(invalid)?),
            ("usual_tau", _) => {
                out.usual_tau = Some(serde_json::from_str(&value).map_err(invalid)?);
            }
            ("typical_distribution", "power") => {
                out.typical_power = serde_json::from_str::<Bins>(&value).map_err(invalid)?.bins;
            }
            ("typical_distribution", _) => {
                out.typical_hr = serde_json::from_str::<Bins>(&value).map_err(invalid)?.bins;
            }
            _ => {}
        }
    }
    out.hr_at_power
        .sort_by(|a, b| a.band_lo_w.total_cmp(&b.band_lo_w));
    Ok(out)
}
