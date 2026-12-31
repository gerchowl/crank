//! Downsampling of a 1 Hz series into fixed time buckets (ADR-0009 §2.4.2).
//!
//! A span of `to_s − from_s` seconds is cut into buckets of `⌈span / max_points⌉` whole
//! seconds, so there are at most `max_points` of them and exactly one per second when the span
//! is no longer than `max_points`. Each bucket holds the min, max and mean of the samples that
//! have data in it and their count `n` (the mean is their sum over `n`, never over the bucket's
//! width), and `missing`, the count of its samples without data; a bucket with no data is `None`.
//! Nothing is interpolated: a second without data adds to `missing` and to nothing else.
//!
//! **A bucket is a gap iff it is `None` or its `missing` is above 0, on both axes.** A second
//! without data still has its position (on session time its index, on workout time its recorded
//! `workout_s`), so it lands in its bucket and is counted there. A consumer breaks its line at a
//! gap, so a gap stays a gap at any zoom (DESIGN §18.7 rule 17). The count is exact, where
//! comparing `n` with the bucket's width is not: on workout time (riding ticks / 4) a second that
//! a pause or a resume cuts ends on a fractional position, so two seconds can end in one 1 s
//! bucket and a bucket with a dropped second can still hold its width of seconds with data.
//! A paused second has no workout position: on workout time it is in no bucket and is neither
//! `n` nor `missing` (a pause takes no room); on session time it is a second like any other.
//!
//! [`downsample`] is the one rule for stored traces (`ride_series`, #721) and the live trace's
//! backfill (#599), so a stored ride and the live ride draw the same vertices.

/// The most buckets one series may have (ADR-0009 §2.4.2).
pub const MAX_BUCKETS: u32 = 2_000;

/// The samples of one bucket: those with data, summarised, and the count of those without.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bucket {
    /// Smallest value.
    pub min: f64,
    /// Largest value.
    pub max: f64,
    /// Mean value; always within `min..=max`.
    pub mean: f64,
    /// Samples with data in the bucket (at least 1); the mean is over these.
    pub n: u32,
    /// Samples in the bucket without data (no value, or a non-finite one). Above 0, the
    /// bucket holds a gap (module docs).
    pub missing: u32,
}

/// A downsampled series ([`downsample`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Downsampled {
    /// Start of the span, s.
    pub from_s: u32,
    /// End of the span, s.
    pub to_s: u32,
    /// Width of every bucket but possibly the last, s (at least 1).
    pub bucket_s: u32,
    /// The buckets in order; `None` where no sample has data.
    pub buckets: Vec<Option<Bucket>>,
}
impl Downsampled {
    /// Width of bucket `k`, s: `bucket_s`, except the last, which ends at `to_s`. 0 for a `k`
    /// past the end.
    #[must_use]
    pub fn width(&self, k: usize) -> u32 {
        let Ok(k) = u32::try_from(k) else { return 0 };
        let start = self.from_s.saturating_add(k.saturating_mul(self.bucket_s));
        self.to_s.saturating_sub(start).min(self.bucket_s)
    }
}

/// Why [`downsample`] refused its arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownsampleError {
    /// `max_points` is 0 or above [`MAX_BUCKETS`].
    MaxPoints(u32),
    /// `to_s` is before `from_s`.
    Span {
        /// Start, s.
        from_s: u32,
        /// End, s.
        to_s: u32,
    },
}
impl std::fmt::Display for DownsampleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MaxPoints(n) => write!(f, "max_points {n} is not in 1..={MAX_BUCKETS}"),
            Self::Span { from_s, to_s } => write!(f, "to_s {to_s} is before from_s {from_s}"),
        }
    }
}
impl std::error::Error for DownsampleError {}

/// The bucket width for a span: `⌈span_s / max_points⌉`, at least 1 s (`max_points` 0 counts
/// as 1).
#[must_use]
pub fn bucket_width(span_s: u32, max_points: u32) -> u32 {
    span_s.div_ceil(max_points.max(1)).max(1)
}

#[derive(Clone, Copy)]
struct Acc {
    min: f64,
    max: f64,
    sum: f64,
    n: u32,
    missing: u32,
}
impl Acc {
    const EMPTY: Self = Self {
        min: f64::INFINITY,
        max: f64::NEG_INFINITY,
        sum: 0.0,
        n: 0,
        missing: 0,
    };
}

/// Downsample `samples` over the span `from_s..to_s` into at most `max_points` buckets.
///
/// Each sample is `(end, value)`: `end` is where its second ends on the chosen axis (session
/// second `s` ends at `s + 1`; on the workout axis, the second's recorded `workout_s`), `value`
/// its value. A sample belongs to the bucket `k` with `from_s + k·w < end ≤ from_s + (k+1)·w`
/// (`w` the bucket width); samples outside `from_s < end ≤ to_s`, with a non-finite `end`
/// (a paused second on the workout axis) are in no bucket; a sample in a bucket without a finite
/// value counts in its `missing`. Samples need not be in order.
///
/// # Errors
/// [`DownsampleError::MaxPoints`] for `max_points` outside `1..=MAX_BUCKETS`;
/// [`DownsampleError::Span`] when `to_s < from_s`.
pub fn downsample(
    samples: impl IntoIterator<Item = (f64, Option<f64>)>,
    from_s: u32,
    to_s: u32,
    max_points: u32,
) -> Result<Downsampled, DownsampleError> {
    if max_points == 0 || max_points > MAX_BUCKETS {
        return Err(DownsampleError::MaxPoints(max_points));
    }
    if to_s < from_s {
        return Err(DownsampleError::Span { from_s, to_s });
    }
    let span = to_s - from_s;
    let w = bucket_width(span, max_points);
    let count = span.div_ceil(w);
    let mut acc: Vec<Acc> = vec![Acc::EMPTY; count as usize];
    let (from, to, wf) = (f64::from(from_s), f64::from(to_s), f64::from(w));
    for (end, value) in samples {
        if !(end.is_finite() && end > from && end <= to) {
            continue;
        }
        // `end − from` is in (0, span], so the index is in 0..count.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a non-negative whole number below `count`, itself a u32"
        )]
        let k = (((end - from) / wf).ceil() as usize)
            .saturating_sub(1)
            .min(acc.len() - 1);
        let a = &mut acc[k];
        match value.filter(|v| v.is_finite()) {
            Some(v) => {
                a.min = a.min.min(v);
                a.max = a.max.max(v);
                a.sum += v;
                a.n += 1;
            }
            None => a.missing += 1,
        }
    }
    let buckets = acc
        .into_iter()
        .map(|a| {
            (a.n > 0).then(|| Bucket {
                min: a.min,
                max: a.max,
                // The rounded quotient of n equal values can land one ulp past them.
                mean: (a.sum / f64::from(a.n)).clamp(a.min, a.max),
                n: a.n,
                missing: a.missing,
            })
        })
        .collect();
    Ok(Downsampled {
        from_s,
        to_s,
        bucket_s: w,
        buckets,
    })
}

/// The samples of a 1 Hz session series, second `s` at index `s`: `(s + 1, value)` for
/// [`downsample`] on the session axis.
pub fn session_samples(
    values: impl IntoIterator<Item = Option<f64>>,
) -> impl Iterator<Item = (f64, Option<f64>)> {
    (0_u32..).zip(values).map(|(s, v)| (f64::from(s) + 1.0, v))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn session(values: &[Option<f64>], from: u32, to: u32, max: u32) -> Downsampled {
        downsample(session_samples(values.iter().copied()), from, to, max).unwrap()
    }

    /// The one gap rule (module docs).
    fn gap(b: Option<Bucket>) -> bool {
        b.is_none_or(|b| b.missing > 0)
    }

    /// A bucket with data, as `downsample` yields it.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "compared with `downsample`'s `Option<Bucket>` buckets"
    )]
    fn bucket(min: f64, max: f64, mean: f64, n: u32, missing: u32) -> Option<Bucket> {
        Some(Bucket {
            min,
            max,
            mean,
            n,
            missing,
        })
    }

    #[test]
    fn refuses_max_points_outside_the_bound_and_a_reversed_span() {
        assert_eq!(downsample([], 0, 10, 0), Err(DownsampleError::MaxPoints(0)));
        assert_eq!(
            downsample([], 0, 10, MAX_BUCKETS + 1),
            Err(DownsampleError::MaxPoints(MAX_BUCKETS + 1))
        );
        assert_eq!(
            downsample([], 5, 4, 10),
            Err(DownsampleError::Span { from_s: 5, to_s: 4 })
        );
        let empty = downsample([], 4, 4, 10).unwrap();
        assert!(empty.buckets.is_empty());
        assert_eq!(empty.bucket_s, 1);
    }

    #[test]
    fn a_gap_is_an_empty_bucket_or_a_missing_second_never_a_bridge() {
        // 0..6 s at 2 s buckets: [10, none | none, NaN | 30, 40].
        let v = [Some(10.), None, None, Some(f64::NAN), Some(30.), Some(40.)];
        let d = session(&v, 0, 6, 3);
        assert_eq!(d.bucket_s, 2);
        assert_eq!(
            d.buckets,
            vec![
                bucket(10., 10., 10., 1, 1),
                None,
                bucket(30., 40., 35., 2, 0)
            ]
        );
        let gaps: Vec<bool> = d.buckets.iter().copied().map(gap).collect();
        assert_eq!(gaps, [true, true, false]);
    }

    #[test]
    fn the_last_bucket_ends_at_to_s() {
        // 5 s at 2 points: 3 s buckets, the last 2 s wide and full.
        let v = [Some(1.); 5];
        let d = session(&v, 0, 5, 2);
        assert_eq!((d.bucket_s, d.buckets.len()), (3, 2));
        assert_eq!((d.width(0), d.width(1), d.width(2)), (3, 2, 0));
        assert_eq!(d.buckets[1], bucket(1., 1., 1., 2, 0));
    }

    #[test]
    fn a_window_takes_only_its_seconds() {
        let v: Vec<Option<f64>> = (0..10).map(|s| Some(f64::from(s))).collect();
        let d = session(&v, 3, 6, 10);
        let means: Vec<f64> = d.buckets.iter().map(|b| b.unwrap().mean).collect();
        assert_eq!(means, vec![3., 4., 5.]);
    }

    #[test]
    fn workout_positions_bucket_by_where_the_second_ends_and_a_pause_takes_none() {
        // Workout time is riding ticks / 4: a paused second has no position (NaN) and takes no
        // room, with or without data; a skip does not move it (it keeps counting), so no
        // workout time is left empty.
        let samples = [
            (1.0, Some(100.)),
            (2.0, Some(110.)),
            (3.0, Some(120.)),
            (f64::NAN, Some(0.)),
            (f64::NAN, None),
            (4.0, Some(200.)),
            (5.0, Some(210.)),
            (6.0, Some(220.)),
        ];
        let d = downsample(samples, 0, 6, 2).unwrap();
        assert_eq!(d.bucket_s, 3);
        assert_eq!(
            d.buckets,
            vec![
                bucket(100., 120., 110., 3, 0),
                bucket(200., 220., 210., 3, 0)
            ],
            "the pause shifts nothing and is no gap on this axis"
        );
    }

    #[test]
    fn on_workout_time_a_second_cut_by_a_pause_can_share_a_bucket() {
        // A pause after 2 ticks of second 10 and a resume: that second ends at 10.5, the next
        // riding second at 10.75. Both end in (10, 11]: one 1 s bucket with n = 2 > its width.
        let d = downsample([(10.5, Some(1.)), (10.75, Some(3.))], 0, 12, 2_000).unwrap();
        assert_eq!(d.bucket_s, 1);
        assert_eq!(d.buckets[10], bucket(1., 3., 2., 2, 0));
        assert!(d.buckets[10].unwrap().n > d.width(10));
        assert!(
            d.buckets[..10]
                .iter()
                .chain(&d.buckets[11..])
                .all(Option::is_none)
        );
    }

    #[test]
    fn on_workout_time_a_dropout_in_a_full_bucket_is_still_a_gap() {
        // The architect's worked example (#721 review, 2026-12-31): bucket (8, 12] holds the
        // seconds ending at 9, 10, 10.5 (cut by a pause), 10.75 and 11.75, the last without data.
        // n = 4 = the width, so comparing n with the width would draw across the dropout;
        // `missing` = 1 marks it.
        let samples = [
            (9.0, Some(100.)),
            (10.0, Some(110.)),
            (10.5, Some(120.)),
            (10.75, Some(130.)),
            (11.75, None),
        ];
        let d = downsample(samples, 8, 12, 1).unwrap();
        assert_eq!(d.bucket_s, 4);
        assert_eq!(d.buckets, vec![bucket(100., 130., 115., 4, 1)]);
        assert_eq!(d.buckets[0].unwrap().n, d.width(0));
        assert!(gap(d.buckets[0]), "the dropout is a gap");
    }

    #[test]
    fn on_workout_time_a_dropout_inside_a_bucket_is_a_gap() {
        // 12 riding seconds at workout positions 1..=12, 4 s buckets. Power drops out for the 3
        // seconds ending at 6, 7 and 8: they keep their positions but have no data.
        let samples = (1..=12_u32).map(|e| {
            let v = (!(6..=8).contains(&e)).then_some(f64::from(e));
            (f64::from(e), v)
        });
        let d = downsample(samples, 0, 12, 3).unwrap();
        assert_eq!(d.bucket_s, 4);
        let counts: Vec<(u32, u32)> = d
            .buckets
            .iter()
            .map(|b| b.map(|b| (b.n, b.missing)).unwrap())
            .collect();
        assert_eq!(counts, vec![(4, 0), (1, 3), (4, 0)]);
        let gaps: Vec<bool> = d.buckets.iter().copied().map(gap).collect();
        assert_eq!(gaps, [false, true, false]);
    }

    #[test]
    fn the_mean_counts_only_the_seconds_with_data() {
        // [10, 30, none, none] in one 4 s bucket: mean 20 over n = 2, not 10 over the width.
        let d = session(&[Some(10.), Some(30.), None, None], 0, 4, 1);
        assert_eq!(d.buckets, vec![bucket(10., 30., 20., 2, 2)]);
    }

    #[test]
    fn the_mean_of_equal_values_stays_within_them() {
        let d = session(&[Some(0.1); 3], 0, 3, 1);
        let b = d.buckets[0].unwrap();
        assert!(b.min <= b.mean && b.mean <= b.max, "{b:?}");
    }

    fn value() -> impl Strategy<Value = Option<f64>> {
        prop_oneof![
            3 => (-2_000.0..2_000.0_f64).prop_map(Some),
            1 => Just(None),
            1 => Just(Some(f64::NAN)),
        ]
    }

    fn series() -> impl Strategy<Value = Vec<Option<f64>>> {
        prop::collection::vec(value(), 0..6_000)
    }

    proptest! {
        #[test]
        fn buckets_are_bounded_ordered_and_count_every_second(
            v in series(),
            from in 0_u32..100,
            extra in 0_u32..7_000,
            max in 1_u32..=MAX_BUCKETS,
        ) {
            let to = from + extra;
            let d = session(&v, from, to, max);
            prop_assert!(u32::try_from(d.buckets.len()).unwrap() <= max);
            prop_assert_eq!(u32::try_from(d.buckets.len()).unwrap(), (to - from).div_ceil(d.bucket_s));
            // Each bucket's own seconds with and without data, from the series itself.
            let mut sums = vec![(0.0_f64, 0_u32, 0_u32); d.buckets.len()];
            for (s, x) in v.iter().enumerate() {
                let s = u32::try_from(s).unwrap();
                if s >= from && s < to {
                    let k = ((s - from) / d.bucket_s) as usize;
                    match x.filter(|x| x.is_finite()) {
                        Some(x) => {
                            sums[k].0 += x;
                            sums[k].1 += 1;
                        }
                        None => sums[k].2 += 1,
                    }
                }
            }
            for (k, b) in d.buckets.iter().enumerate() {
                let (sum, n, missing) = sums[k];
                prop_assert_eq!(b.map_or(0, |b| b.n), n);
                prop_assert_eq!(b.is_none(), n == 0);
                if let Some(b) = b {
                    prop_assert_eq!(b.missing, missing);
                    prop_assert!(b.min <= b.mean && b.mean <= b.max, "{:?}", b);
                    prop_assert!(b.n + b.missing <= d.width(k));
                    let mean = sum / f64::from(n);
                    prop_assert!((b.mean - mean).abs() <= 1e-9 * mean.abs().max(1.0), "{} vs {}", b.mean, mean);
                }
                // Within the series, a gap is exactly a bucket with a second without data.
                let within = (from + d.bucket_s * u32::try_from(k).unwrap() + d.width(k)) as usize <= v.len();
                if within {
                    prop_assert_eq!(gap(*b), missing > 0);
                }
            }
        }

        #[test]
        fn on_workout_time_a_bucket_is_a_gap_exactly_when_a_second_without_data_is_in_it(
            seconds in prop::collection::vec(
                (prop_oneof![
                    4 => Just(1.0),
                    1 => Just(0.25),
                    1 => Just(0.5),
                    1 => Just(0.75),
                    1 => Just(0.0),
                ], value()),
                1..3_000,
            ),
            max in 1_u32..=MAX_BUCKETS,
        ) {
            // Every riding second advances the position by at most 1 s (less when a pause cuts
            // it); a step of 0 is a paused second, with no position. Some have no data. The span
            // ends at the last position ceiled, as `ride_series` does.
            let mut pos = 0.0_f64;
            let samples: Vec<(f64, Option<f64>)> = seconds
                .iter()
                .map(|&(step, v)| {
                    if step == 0.0 {
                        (f64::NAN, v)
                    } else {
                        pos += step;
                        (pos, v)
                    }
                })
                .collect();
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "test positions")]
            let to = pos.ceil() as u32;
            let d = downsample(samples.iter().copied(), 0, to, max).unwrap();
            let w = f64::from(d.bucket_s);
            for k in 0..d.buckets.len() {
                let lo = w * f64::from(u32::try_from(k).unwrap());
                let inside = |e: f64| e > lo && e <= (lo + w).min(f64::from(to));
                let with = samples.iter().filter(|(e, v)| inside(*e) && v.is_some_and(f64::is_finite)).count();
                let without = samples.iter().filter(|(e, v)| inside(*e) && !v.is_some_and(f64::is_finite)).count();
                let b = d.buckets[k];
                prop_assert_eq!(b.map_or(0, |b| b.n) as usize, with);
                prop_assert_eq!(b.map_or(0, |b| b.missing) as usize, if with == 0 { 0 } else { without });
                // A bucket of the ride holds at least one second, so `None` means every one of
                // its seconds lacks data.
                prop_assert!(with + without >= 1, "bucket {} holds no second", k);
                prop_assert_eq!(gap(b), without > 0, "bucket {}", k);
            }
        }

        #[test]
        fn a_span_within_max_points_is_the_series_itself(
            v in series(),
            max in 1_u32..=MAX_BUCKETS,
        ) {
            let to = u32::try_from(v.len()).unwrap().min(max);
            let d = session(&v, 0, to, max);
            prop_assert_eq!(d.bucket_s, 1);
            for (s, b) in d.buckets.iter().enumerate() {
                let want = v[s].filter(|x| x.is_finite());
                prop_assert_eq!(b.map(|b| (b.min, b.max, b.mean, b.n, b.missing)), want.map(|x| (x, x, x, 1, 0)));
            }
        }
    }
}
