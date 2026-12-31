//! `ride_series`: a stored ride's traces, downsampled (ADR-0009 §2.4.2).
//!
//! The record is read whole ([`crank_store::Store::record`]), decoded by the engine's one
//! decoder ([`crank_engine::decode_record`]) and each asked metric downsampled by the domain's
//! one rule ([`crank_domain::series::downsample`]).
use crate::dto::{MetricSeries, RecordMetric, RideSeries, SeriesAbsence, SeriesAxis, SeriesBucket};
use crate::error::{ApiError, ErrorCode};
use crank_domain::series::{Bucket, MAX_BUCKETS, downsample, session_samples};
use crank_engine::{SecondRow, decode_record};
use crank_store::StoredRecord;

/// What `ride_series` was asked for, checked ([`Request::new`]).
pub(crate) struct Request {
    metrics: Vec<RecordMetric>,
    axis: SeriesAxis,
    from_s: u32,
    to_s: Option<u32>,
    max_points: u32,
}

fn invalid(message: String) -> ApiError {
    ApiError::new(ErrorCode::InvalidInput, message)
}

/// A whole second on the axis: `round_up` takes the ceiling, otherwise the floor.
fn whole_second(name: &str, v: f64, round_up: bool) -> Result<u32, ApiError> {
    let w = if round_up { v.ceil() } else { v.floor() };
    if !(w.is_finite() && (0.0..=f64::from(u32::MAX)).contains(&w)) {
        return Err(invalid(format!(
            "{name} {v} is not a time in 0..={} s",
            u32::MAX
        )));
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "checked to be a whole number in 0..=u32::MAX"
    )]
    Ok(w as u32)
}

impl Request {
    /// Check the arguments before the store is read.
    ///
    /// # Errors
    /// `InvalidInput` for no metric, a repeated one, one `ride_series` does not draw (naming
    /// it), a `max_points` outside `1..=2000`, a time that is not a finite second in
    /// `0..=u32::MAX`, or `to_s` before `from_s`.
    pub(crate) fn new(
        metrics: Vec<RecordMetric>,
        axis: SeriesAxis,
        from_s: f64,
        to_s: Option<f64>,
        max_points: u32,
    ) -> Result<Self, ApiError> {
        if metrics.is_empty() {
            return Err(invalid("ride_series needs at least one metric".into()));
        }
        for (i, m) in metrics.iter().enumerate() {
            if metrics[..i].contains(m) {
                return Err(invalid(format!("metric {} is asked twice", name(*m))));
            }
            if let Some(why) = refused(*m) {
                return Err(invalid(format!(
                    "metric {} cannot be drawn: {why}",
                    name(*m)
                )));
            }
        }
        if max_points == 0 || max_points > MAX_BUCKETS {
            return Err(invalid(format!(
                "max_points {max_points} is not in 1..={MAX_BUCKETS}"
            )));
        }
        let from = whole_second("from_s", from_s, false)?;
        let to = to_s.map(|t| whole_second("to_s", t, true)).transpose()?;
        if let Some(to) = to.filter(|t| *t < from) {
            return Err(invalid(format!("to_s {to} is before from_s {from}")));
        }
        Ok(Self {
            metrics,
            axis,
            from_s: from,
            to_s: to,
            max_points,
        })
    }
}

/// The stored name of a metric (its wire name).
fn name(m: RecordMetric) -> &'static str {
    match m {
        RecordMetric::Power => "power",
        RecordMetric::Cadence => "cadence",
        RecordMetric::Speed => "speed",
        RecordMetric::Hr => "hr",
        RecordMetric::WorkoutS => "workout_s",
        RecordMetric::TargetW => "target_w",
        RecordMetric::Compliance => "compliance",
        RecordMetric::AdjRiderPct => "adj_rider_pct",
        RecordMetric::AdjCoachPct => "adj_coach_pct",
        RecordMetric::BlockEnd => "block_end",
        RecordMetric::Block => "block",
    }
}

/// Why `ride_series` does not draw `m`, if it does not.
fn refused(m: RecordMetric) -> Option<&'static str> {
    match m {
        RecordMetric::Compliance | RecordMetric::BlockEnd | RecordMetric::Block => {
            Some("it is a code, whose min and mean mean nothing")
        }
        RecordMetric::WorkoutS => Some("it is the workout axis, not a measure"),
        RecordMetric::Power
        | RecordMetric::Cadence
        | RecordMetric::Speed
        | RecordMetric::Hr
        | RecordMetric::TargetW
        | RecordMetric::AdjRiderPct
        | RecordMetric::AdjCoachPct => None,
    }
}

/// The value of `m` in `row`, `None` without one (a version-2 metric of a version-1 record has
/// none: [`recorded`] tells that case apart). Only metrics [`refused`] lets through are asked.
fn value(m: RecordMetric, row: &SecondRow) -> Option<f32> {
    match m {
        RecordMetric::Power => row.power,
        RecordMetric::Cadence => row.cadence,
        RecordMetric::Speed => row.speed,
        RecordMetric::Hr => row.hr,
        RecordMetric::TargetW => row.control.and_then(|c| c.target_w),
        RecordMetric::AdjRiderPct => row.control.map(|c| c.adj_rider_pct),
        RecordMetric::AdjCoachPct => row.control.map(|c| c.adj_coach_pct),
        RecordMetric::WorkoutS
        | RecordMetric::Compliance
        | RecordMetric::BlockEnd
        | RecordMetric::Block => None,
    }
}

/// Whether a record of `version` holds `m`.
fn recorded(m: RecordMetric, version: u32) -> bool {
    !matches!(
        m,
        RecordMetric::TargetW | RecordMetric::AdjRiderPct | RecordMetric::AdjCoachPct
    ) || version >= 2
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "record values are f32: min and max convert back exactly, the mean rounds"
)]
fn bucket(b: Bucket) -> SeriesBucket {
    SeriesBucket {
        min: b.min as f32,
        max: b.max as f32,
        mean: b.mean as f32,
        n: b.n,
        missing: b.missing,
    }
}

/// The series of ride `ride_id` from its `record`.
///
/// # Errors
/// `Storage` for a record the decoder refuses (an unknown version, metrics of different
/// lengths, an invalid code).
pub(crate) fn series(
    ride_id: String,
    record: &StoredRecord,
    req: &Request,
) -> Result<RideSeries, ApiError> {
    let rows = if record.metrics.is_empty() {
        Vec::new()
    } else {
        decode_record(record.record_version, &record.metrics).map_err(|e| {
            ApiError::new(
                ErrorCode::Storage,
                format!("ride {ride_id:?}: the record: {}", e.0),
            )
        })?
    };
    let end = |row: &SecondRow| row.workout_s.map_or(f64::NAN, f64::from);
    let to_s = req.to_s.unwrap_or_else(|| {
        let last = match req.axis {
            SeriesAxis::Session => u32::try_from(rows.len()).unwrap_or(u32::MAX),
            SeriesAxis::Workout => {
                let max = rows
                    .iter()
                    .map(end)
                    .filter(|w| w.is_finite())
                    .fold(0.0_f64, f64::max);
                // A finite f32 position, ceiled, clamped into the u32 range.
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "clamped to 0..=u32::MAX first"
                )]
                let s = max.ceil().clamp(0.0, f64::from(u32::MAX)) as u32;
                s
            }
        };
        last.max(req.from_s)
    });
    // `Request::new` checked both arguments, so neither call below refuses them.
    let internal = |e: crank_domain::series::DownsampleError| {
        ApiError::new(ErrorCode::Internal, e.to_string())
    };
    let grid =
        downsample(std::iter::empty(), req.from_s, to_s, req.max_points).map_err(internal)?;
    let last = grid
        .buckets
        .len()
        .checked_sub(1)
        .map_or(0, |k| grid.width(k));
    let mut series = Vec::with_capacity(req.metrics.len());
    for &m in &req.metrics {
        if !recorded(m, record.record_version) {
            series.push(MetricSeries {
                metric: m,
                buckets: None,
                absent: Some(SeriesAbsence::NotRecorded),
            });
            continue;
        }
        let values = rows.iter().map(|r| value(m, r).map(f64::from));
        let d = match req.axis {
            SeriesAxis::Session => {
                downsample(session_samples(values), req.from_s, to_s, req.max_points)
            }
            SeriesAxis::Workout => downsample(
                rows.iter().map(end).zip(values),
                req.from_s,
                to_s,
                req.max_points,
            ),
        }
        .map_err(internal)?;
        series.push(MetricSeries {
            metric: m,
            buckets: Some(d.buckets.into_iter().map(|b| b.map(bucket)).collect()),
            absent: None,
        });
    }
    Ok(RideSeries {
        ride_id,
        axis: req.axis,
        from_s: f64::from(req.from_s),
        to_s: f64::from(to_s),
        bucket_s: f64::from(grid.bucket_s),
        last_bucket_s: f64::from(last),
        series,
    })
}
