//! The post-ride analysis executor (ADR-0009 §2.2.1, §2.2.5, §2.2.7).
//!
//! One worker task, fed by a queue of ride ids, runs each ride's analysis
//! (`crank_domain::analysis::analyse`) on a blocking thread, reads through the store's readers
//! and writes one ride's derived rows through its single writer in one transaction. Only the
//! lock owner runs it: [`Core`](crate::Core) always is one; a lock-less process (CLI, MCP) never
//! analyses and reads what is stored (ADR-0001 §9.4).
//!
//! Triggers, in priority order: (1) a ride's end, also by force, and every ride crash recovery
//! closed at open; (2) `analysis_rerun`; (3) the backfill: at start, every closed ride with no
//! analysis or one older than [`ANALYSIS_VERSION`], newest first, which waits while a ride is
//! loaded and never delays (1). Each queued id is analysed once: a failed ride is retried only by
//! a version bump or a rerun, never in a loop.
//!
//! After analyses, once nothing more is runnable, no ride is loaded and the backfill has drained,
//! the derived baselines (§2.2.5) are recomputed (the analysis-derived ones from one input set:
//! closed rides of the window with an `ok` analysis of this version) and replaced in one
//! transaction. Owing them is remembered only in memory, so at start the worker also owes them
//! when the store says they are stale ([`Store::baselines_owed`], #785): a process that quit
//! before a deferred refresh leaves them owed to the next start.
//!
//! Known limits (ADR-0009 §2.2.7, amended #719): the pause for a loaded ride falls between rides,
//! so an analysis already running when `ride_load` arrives finishes (a few ms). A ride whose record
//! the core could not close in time (`Closed::Unknown` after `STORE_TIMEOUT`) is not queued; once
//! closed (late, or by the next start's recovery) it has no analysis row, so the next start's
//! backlog or recovery queues it (tests `the_backfill_waits_while_a_ride_is_loaded…` and
//! `a_recovered_ride_is_analysed…`).
use crank_domain::analysis::{
    ANALYSIS_VERSION, BASELINE_WINDOW_S, Interval, RideInput, USUAL_TAU_FITS, analyse, hr_at_power,
    steady_erg_seconds, usual_tau,
};
use crank_domain::record::RecordSecond;
use crank_domain::workout::CompiledWorkout;
use crank_engine::{SecondRow, decode_record};
use crank_store::{AnalysisWrite, Baselines, JsonColumn, LapRow, Store, StoreError};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use tokio::sync::{Notify, watch};

/// The queue of ride ids, by trigger.
#[derive(Default)]
struct Queue {
    /// Rides that just ended, and rides crash recovery closed.
    ended: VecDeque<String>,
    /// `analysis_rerun`.
    rerun: VecDeque<String>,
    /// The backfill.
    backfill: VecDeque<String>,
    /// The ride being analysed.
    running: Option<String>,
    /// An analysis was written since the baselines were last computed.
    baselines_owed: bool,
    /// Analyses written per ride, for tests.
    #[cfg(test)]
    runs: std::collections::BTreeMap<String, u32>,
}
impl Queue {
    /// Queue `id` at the back of `tier` unless it is there already; drop it from the lower tiers.
    fn push(&mut self, tier: Tier, id: &str) {
        let (target, lower): (&mut VecDeque<String>, Vec<&mut VecDeque<String>>) = match tier {
            Tier::Ended => (&mut self.ended, vec![&mut self.rerun, &mut self.backfill]),
            Tier::Rerun => (&mut self.rerun, vec![&mut self.backfill]),
            Tier::Backfill => (&mut self.backfill, vec![]),
        };
        for l in lower {
            l.retain(|x| x != id);
        }
        if !target.iter().any(|x| x == id) {
            target.push_back(id.to_owned());
        }
    }
    fn queued(&self, id: &str) -> bool {
        self.running.as_deref() == Some(id)
            || [&self.ended, &self.rerun, &self.backfill]
                .iter()
                .any(|q| q.iter().any(|x| x == id))
    }
    /// Whether the baselines are owed and may be recomputed now; if so, they are no longer owed.
    /// Not while a ride is loaded, and not while the backfill is unfinished: the baselines read only
    /// rides analysed at this version, so a set built halfway through a version backfill would
    /// replace the full set with one of a few rides (#782 review). They are recomputed once the
    /// backfill drains.
    fn take_baselines(&mut self, loaded: bool) -> bool {
        let now = self.baselines_owed && !loaded && self.backfill.is_empty();
        if now {
            self.baselines_owed = false;
        }
        now
    }
    /// The next ride to analyse; the backfill only while no ride is loaded.
    fn next(&mut self, loaded: bool) -> Option<String> {
        let next = self
            .ended
            .pop_front()
            .or_else(|| self.rerun.pop_front())
            .or_else(|| (!loaded).then(|| self.backfill.pop_front()).flatten());
        self.running.clone_from(&next);
        next
    }
}
#[derive(Clone, Copy)]
enum Tier {
    Ended,
    Rerun,
    Backfill,
}

struct Shared {
    store: Arc<Store>,
    queue: Mutex<Queue>,
    /// Up while the worker is idle: nothing runnable left and no baseline refresh it may run now.
    /// A refresh deferred while a ride is loaded or the backfill is unfinished may still be owed.
    settled: watch::Sender<bool>,
}
impl Shared {
    fn queue(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The executor's handle: queues rides and answers whether one is queued. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Executor {
    shared: Arc<Shared>,
    wake: Arc<Notify>,
}
/// Wakes the worker when the last handle goes, so it ends and lets the store go.
struct Closer(Arc<Notify>);
impl Drop for Closer {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}
/// The core's own handle: the worker ends once it is dropped.
pub(crate) struct Owner {
    executor: Executor,
    _closer: Closer,
}
impl std::ops::Deref for Owner {
    type Target = Executor;
    fn deref(&self) -> &Executor {
        &self.executor
    }
}

impl Owner {
    /// A stopped executor over `store`, with the rides crash recovery closed queued first.
    pub(crate) fn new(store: Arc<Store>) -> Self {
        let mut queue = Queue::default();
        for id in store.recovered() {
            queue.push(Tier::Ended, id);
        }
        let wake = Arc::new(Notify::new());
        Self {
            executor: Executor {
                shared: Arc::new(Shared {
                    store,
                    queue: Mutex::new(queue),
                    settled: watch::channel(false).0,
                }),
                wake: wake.clone(),
            },
            _closer: Closer(wake),
        }
    }
}

impl Executor {
    /// Start the worker on the current runtime: it queues the backfill, then runs until the
    /// [`Owner`] is dropped. `loaded` is up while a ride is loaded. Without a runtime (a core
    /// opened outside one) nothing runs, and queued rides stay `pending`.
    pub(crate) fn start(&self, loaded: watch::Receiver<bool>) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::warn!("no async runtime: the ride analysis executor does not run");
            return;
        };
        runtime.spawn(worker(
            Arc::downgrade(&self.shared),
            self.wake.clone(),
            loaded,
        ));
    }
    /// A ride ended (finished, forced or recovered): analyse it first.
    pub(crate) fn ride_ended(&self, ride_id: &str) {
        self.push(Tier::Ended, ride_id);
    }
    /// `analysis_rerun`: analyse it before the backfill.
    pub(crate) fn rerun(&self, ride_id: &str) {
        self.push(Tier::Rerun, ride_id);
    }
    fn push(&self, tier: Tier, ride_id: &str) {
        self.shared.queue().push(tier, ride_id);
        self.shared.settled.send_replace(false);
        self.wake.notify_one();
    }
    /// Whether `ride_id` is queued or being analysed.
    pub(crate) fn queued(&self, ride_id: &str) -> bool {
        self.shared.queue().queued(ride_id)
    }
    /// Wait until the worker is idle (see `Shared::settled`): a deferred baseline refresh may
    /// still be owed.
    #[cfg(test)]
    pub(crate) async fn settled(&self) {
        let mut rx = self.shared.settled.subscribe();
        let _ = rx.wait_for(|s| *s).await;
    }
    /// Wait until `ride_id` has been analysed `n` times and the worker has settled; panics after
    /// 60 s (virtual on paused time, which a blocking analysis in flight does not advance).
    #[cfg(test)]
    pub(crate) async fn analysed(&self, ride_id: &str, n: u32) {
        let mut rx = self.shared.settled.subscribe();
        let wait = async {
            while !(self.runs(ride_id) >= n && *rx.borrow_and_update()) {
                if rx.changed().await.is_err() {
                    return;
                }
            }
        };
        if tokio::time::timeout(std::time::Duration::from_mins(1), wait)
            .await
            .is_err()
        {
            panic!("{ride_id} analysed {} times, not {n}", self.runs(ride_id));
        }
    }
    /// Analyses written for `ride_id` by this executor.
    #[cfg(test)]
    pub(crate) fn runs(&self, ride_id: &str) -> u32 {
        self.shared.queue().runs.get(ride_id).copied().unwrap_or(0)
    }
}

async fn worker(shared: Weak<Shared>, wake: Arc<Notify>, mut loaded: watch::Receiver<bool>) {
    let Some(store) = shared.upgrade().map(|s| s.store.clone()) else {
        return;
    };
    match tokio::task::spawn_blocking(move || store.analysis_backlog(ANALYSIS_VERSION)).await {
        Ok(Ok(backlog)) => {
            if let Some(s) = shared.upgrade() {
                let mut q = s.queue();
                for id in backlog {
                    if !q.queued(&id) {
                        q.push(Tier::Backfill, &id);
                    }
                }
            }
        }
        Ok(Err(error)) => tracing::warn!(%error, "the analysis backfill could not be listed"),
        Err(error) => tracing::warn!(%error, "listing the analysis backfill panicked"),
    }
    let Some(store) = shared.upgrade().map(|s| s.store.clone()) else {
        return;
    };
    match tokio::task::spawn_blocking(move || store.baselines_owed()).await {
        Ok(Ok(owed)) => {
            if let Some(s) = shared.upgrade() {
                s.queue().baselines_owed |= owed;
            }
        }
        Ok(Err(error)) => tracing::warn!(%error, "whether the baselines are stale is unknown"),
        Err(error) => tracing::warn!(%error, "checking the baselines panicked"),
    }
    loop {
        let Some(s) = shared.upgrade() else {
            return;
        };
        let next = s.queue().next(*loaded.borrow());
        if let Some(ride_id) = next {
            s.settled.send_replace(false);
            run(&s, ride_id).await;
            continue;
        }
        if s.queue().take_baselines(*loaded.borrow()) {
            s.settled.send_replace(false);
            refresh_baselines(&s).await;
            continue;
        }
        s.settled.send_replace(true);
        drop(s);
        tokio::select! {
            () = wake.notified() => {}
            changed = loaded.changed() => if changed.is_err() { return; },
        }
    }
}

/// Analyse `ride_id` and store the result (§2.2.7).
async fn run(s: &Shared, ride_id: String) {
    let (store, id) = (s.store.clone(), ride_id.clone());
    let write = match tokio::task::spawn_blocking(move || analyse_ride(&store, &id)).await {
        Ok(write) => write,
        // A panic is a bug, contained here: the ride fails, the worker moves on.
        Err(e) => AnalysisWrite::Failed(format!("the analysis panicked: {e}")),
    };
    if let AnalysisWrite::Failed(error) = &write {
        tracing::warn!(ride_id, %error, "ride analysis failed");
    }
    let (store, id) = (s.store.clone(), ride_id.clone());
    let stored = tokio::task::spawn_blocking(move || store_outcome(&store, &id, &write)).await;
    let mut q = s.queue();
    q.running = None;
    match stored {
        Ok(Ok(())) => {
            q.baselines_owed = true;
            #[cfg(test)]
            {
                *q.runs.entry(ride_id).or_default() += 1;
            }
        }
        // Not written (the store is gone or refused): the next start's backfill picks it up.
        Ok(Err(error)) => tracing::warn!(ride_id, %error, "the ride analysis was not stored"),
        Err(error) => tracing::warn!(ride_id, %error, "storing the ride analysis panicked"),
    }
}

/// Store `write` for `ride_id` (§2.2.7).
fn store_outcome(store: &Store, ride_id: &str, write: &AnalysisWrite) -> Result<(), StoreError> {
    store_with(
        |w| store.put_analysis(ride_id, w, crate::recorder::unix_now()),
        ride_id,
        write,
    )
}

/// Store `write` for `ride_id` through `put`. An analysis the store refuses deterministically
/// ([`StoreError::is_refusal`]: a constraint, a value it cannot encode) is stored instead as
/// `failed` with the refusal, so the ride is not re-analysed at every start. Any other error (a
/// full disk, an I/O error, a busy database, a stopped writer, the ride gone or open) stores
/// nothing: a previous analysis stays as it was, and a ride with none stays `pending` until the
/// next start's backfill (#784).
fn store_with(
    put: impl Fn(AnalysisWrite) -> Result<(), StoreError>,
    ride_id: &str,
    write: &AnalysisWrite,
) -> Result<(), StoreError> {
    let refused = match put(write.clone()) {
        Ok(()) => return Ok(()),
        Err(e) if e.is_refusal() => e,
        Err(e) => return Err(e),
    };
    if matches!(write, AnalysisWrite::Failed(_)) {
        return Err(refused);
    }
    tracing::warn!(ride_id, error = %refused, "the store refused the ride analysis");
    put(AnalysisWrite::Failed(format!(
        "the store refused the analysis: {refused}"
    )))
}

/// One ride's analysis, or why its record cannot be read.
fn analyse_ride(store: &Store, ride_id: &str) -> AnalysisWrite {
    match ride_input(store, ride_id) {
        Ok(input) => {
            let analysis = analyse(&input);
            let laps = laps(&analysis.intervals, &input.seconds);
            AnalysisWrite::Ok {
                analysis: Box::new(analysis),
                laps,
            }
        }
        Err(error) => AnalysisWrite::Failed(error),
    }
}

/// What the analysis of `ride_id` reads (§2.2.1): the decoded record, the compiled blocks, the
/// snapshot, the workout's FTP and the kind. A ride with no stored second at all (ended before
/// its first was written) has an empty record; a record that does not decode, a compiled
/// snapshot that does not, or a store error, is the error that fails the ride.
fn ride_input(store: &Store, ride_id: &str) -> Result<RideInput, String> {
    let read = |e: StoreError| format!("the store: {e}");
    let ride = store
        .ride(ride_id)
        .map_err(read)?
        .ok_or("the ride is gone")?;
    let record = store
        .record(ride_id)
        .map_err(read)?
        .ok_or("the ride is gone")?;
    let seconds = if record.metrics.is_empty() {
        Vec::new()
    } else {
        decode_record(record.record_version, &record.metrics)
            .map_err(|e| format!("the record: {}", e.0))?
            .iter()
            .map(SecondRow::record_second)
            .collect()
    };
    let compiled: CompiledWorkout = serde_json::from_str(ride.compiled.as_str())
        .map_err(|e| format!("the compiled workout: {e}"))?;
    Ok(RideInput {
        seconds,
        record_version: record.record_version,
        blocks: compiled.blocks,
        athlete: ride.athlete.map(|a| *a.snapshot()),
        workout_ftp_w: Some(ride.workout.workout().ftp),
        kind: ride.kind,
    })
}

/// The `lap` rows of the ridden intervals (§2.3.2), in ride order. An interval owns its seconds
/// from its first riding second up to the next block's (its riding and paused seconds); a lap's
/// workout position runs from the last one recorded before it (0 at the ride's start) to the last
/// one recorded in it.
fn laps(intervals: &[Interval], seconds: &[RecordSecond]) -> Vec<LapRow> {
    let position = |range: std::ops::Range<usize>| {
        seconds
            .get(range)?
            .iter()
            .rev()
            .find_map(|s| s.workout_s.filter(|w| w.is_finite()))
    };
    intervals
        .iter()
        .filter_map(|i| Some((i, i.start_s?)))
        .enumerate()
        .map(|(idx, (i, start))| {
            let end = start + i.riding_s + i.stats.paused_s;
            let at = |s: u32| usize::try_from(s).unwrap_or(usize::MAX);
            let (from, to) = (at(start), at(end));
            let workout_start_s = position(0..from).unwrap_or(0.);
            LapRow {
                idx: u32::try_from(idx).unwrap_or(u32::MAX),
                start_s: f64::from(start),
                end_s: f64::from(end),
                workout_start_s,
                workout_end_s: position(from..to).unwrap_or(workout_start_s),
                interval: i.clone(),
            }
        })
        .collect()
}

/// Recompute and replace the baselines (§2.2.5) from the stored rides.
async fn refresh_baselines(s: &Shared) {
    let store = s.store.clone();
    let done = tokio::task::spawn_blocking(move || {
        let now = crate::recorder::unix_now();
        let since = now - BASELINE_WINDOW_S;
        // One input set for the analysis-derived baselines: rides with an `ok` analysis of this
        // version (`Store::baseline_rides`); version-1 records add no steady ERG second (§2.3.2).
        // The usual τ reads the latest `recovery` fits.
        let steady: Vec<_> = store
            .baseline_rides(since, 2)?
            .iter()
            .filter_map(|id| ride_input(&store, id).ok())
            .map(|input| steady_erg_seconds(&input))
            .collect();
        let baselines = Baselines {
            hr_at_power: hr_at_power(&steady),
            usual_tau: usual_tau(&store.recovery_taus(USUAL_TAU_FITS)?),
            typical_power: store.typical_histogram("power", since)?,
            typical_hr: store.typical_histogram("hr", since)?,
        };
        store.put_baselines(baselines, now)
    })
    .await;
    match done {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(%error, "the baselines were not recomputed"),
        Err(error) => tracing::warn!(%error, "recomputing the baselines panicked"),
    }
}

#[cfg(test)]
#[path = "analysis_tests.rs"]
mod tests;
