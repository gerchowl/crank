//! Writer, advisory lock and binary codec (ADR-0001 §6).
use crate::{Chunk, EndCause, JsonColumn, NewRide, RideSummaryJson, Sample, StoreError};
use rusqlite::{Connection, Transaction, params};
use rusqlite_migration::{M, Migrations};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};
/// Forward-only migrations; the schema version is their count.
const MIGRATIONS: [&str; 6] = [
    include_str!("../migrations/0001_initial.sql"),
    include_str!("../migrations/0002_device_platform_id_unique.sql"),
    include_str!("../migrations/0003_health_check_result.sql"),
    include_str!("../migrations/0004_route.sql"),
    include_str!("../migrations/0005_athlete_model.sql"),
    include_str!("../migrations/0006_ride_analysis.sql"),
];
/// Newest `user_version` this build reads or writes: derived from [`MIGRATIONS`], so adding a
/// migration cannot leave the read-only schema check behind (#166).
pub(crate) const SCHEMA_VERSION: u32 = {
    assert!(MIGRATIONS.len() <= u32::MAX as usize);
    #[allow(clippy::cast_possible_truncation)] // checked just above
    {
        MIGRATIONS.len() as u32
    }
};
type Job = Box<dyn FnOnce(&mut Writer) + Send>;
/// Owns the worker thread and the advisory `ride.lock`.
///
/// The lock lives here, not on the worker thread: if a job panics the worker
/// unwinds and dies, but the lock stays held until the `Store` is dropped.
/// Releasing it while `Store` is alive would let another process acquire
/// ownership and abort, via recovery, a ride this process still believes is
/// live. Every later write reports `WorkerStopped` instead.
pub(crate) struct WriterHandle {
    sender: Option<SyncSender<Job>>,
    thread: Option<JoinHandle<()>>,
    /// The rides crash recovery closed at open.
    recovered: Vec<String>,
    /// Declared last so it is released after `Drop` has joined the worker.
    _lock: File,
}
impl WriterHandle {
    pub(crate) fn open(dir: &Path) -> Result<Self, StoreError> {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("ride.lock"))?;
        lock.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => StoreError::LockBusy,
            TryLockError::Error(e) => StoreError::Io(e),
        })?;
        let path = dir.join("crank.db");
        let (sender, receiver) = mpsc::sync_channel::<Job>(64);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("crank-store-writer".into())
            .spawn(move || {
                let init = || -> Result<(Writer, Vec<String>), StoreError> {
                    let mut db = Connection::open(path)?;
                    db.pragma_update(None, "journal_mode", "WAL")?;
                    db.pragma_update(None, "synchronous", "FULL")?;
                    db.pragma_update(None, "foreign_keys", true)?;
                    Migrations::new(MIGRATIONS.iter().map(|sql| M::up(sql)).collect())
                        .to_latest(&mut db)?;
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_err(|e| StoreError::InvalidInput(e.to_string()))?;
                    let now = i64::try_from(now.as_secs())
                        .map_err(|e| StoreError::InvalidInput(e.to_string()))?;
                    // Only a newly acquired lock owner may close unfinished rides.
                    let recovered = db
                        .prepare("SELECT id FROM ride WHERE ended_at IS NULL")?
                        .query_map([], |r| r.get(0))?
                        .collect::<Result<Vec<String>, _>>()?;
                    db.execute(
                        "UPDATE ride SET ended_at=?1,state='aborted',end_cause=?2
                         WHERE ended_at IS NULL",
                        params![now, EndCause::Recovered.as_column()],
                    )?;
                    Ok((Writer { db, active: None }, recovered))
                };
                match init() {
                    Ok((mut writer, recovered)) => {
                        if ready_tx.send(Ok(recovered)).is_ok() {
                            for job in receiver {
                                job(&mut writer);
                            }
                        }
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
            })?;
        let mut handle = Self {
            sender: Some(sender),
            thread: Some(thread),
            recovered: Vec::new(),
            _lock: lock,
        };
        handle.recovered = ready_rx.recv().map_err(|_| StoreError::WorkerStopped)??;
        Ok(handle)
    }
    pub(crate) fn recovered(&self) -> &[String] {
        &self.recovered
    }
    pub(crate) fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Writer) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let (sender, receiver) = mpsc::sync_channel(1);
        self.sender
            .as_ref()
            .ok_or(StoreError::WorkerStopped)?
            .send(Box::new(move |w| {
                let _ = sender.send(f(w));
            }))
            .map_err(|_| StoreError::WorkerStopped)?;
        receiver.recv().map_err(|_| StoreError::WorkerStopped)?
    }
}
impl Drop for WriterHandle {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
pub(crate) struct Writer {
    pub(crate) db: Connection,
    active: Option<Active>,
}
struct Active {
    id: String,
    started_at: i64,
    next_s: u32,
    metrics: BTreeMap<String, Vec<(Option<f32>, bool)>>,
}
impl Writer {
    pub(crate) fn start(&mut self, ride: NewRide) -> Result<(), StoreError> {
        let metrics: BTreeMap<_, _> = ride
            .metrics
            .iter()
            .map(|m| (m.clone(), Vec::with_capacity(60)))
            .collect();
        if self.active.is_some()
            || ride.id.is_empty()
            || metrics.is_empty()
            || metrics.len() != ride.metrics.len()
            || metrics.keys().any(String::is_empty)
            || ride.record_version == 0
        {
            return Err(StoreError::InvalidInput(
                "live ride, empty id, invalid metric set, or record version 0".into(),
            ));
        }
        self.db.execute(
            // `kind` by migration 0005's back-fill rule (ADR-0009 §2.5), so no ride after it is left without
            // one: the core's free ride has workout id `free-ride`, anything else this path starts is a workout (no
            // path starts a route ride yet). #705's `RideKind` replaces the rule with the kind the core rides.
            "INSERT INTO ride(id,started_at,workout_json,compiled_json,
             trainer_device_id,hr_device_id,telemetry_source,kind,athlete_json,record_version)
             VALUES (?1,?2,?3,?4,?5,?6,?7,
             CASE WHEN json_extract(?3, '$.id') = 'free-ride' THEN 'free' ELSE 'workout' END,?8,?9)",
            params![
                ride.id,
                ride.started_at,
                ride.workout.as_str(),
                ride.compiled.as_str(),
                ride.trainer_device_id,
                ride.hr_device_id,
                ride.telemetry_source,
                ride.athlete.as_str(),
                ride.record_version
            ],
        )?;
        self.active = Some(Active {
            id: ride.id,
            started_at: ride.started_at,
            next_s: 0,
            metrics,
        });
        Ok(())
    }
    pub(crate) fn append(
        &mut self,
        id: &str,
        second: u32,
        samples: Vec<Sample>,
    ) -> Result<(), StoreError> {
        let active = self
            .active
            .as_mut()
            .filter(|a| a.id == id)
            .ok_or_else(|| StoreError::InvalidInput("ride is not live".into()))?;
        let mut sorted = samples;
        sorted.sort_by(|a, b| a.metric.cmp(&b.metric));
        if second != active.next_s
            || second == u32::MAX
            || sorted.len() != active.metrics.len()
            || !sorted.iter().map(|s| &s.metric).eq(active.metrics.keys())
            || sorted
                .iter()
                .any(|s| s.value.is_some_and(|v| !v.is_finite()))
        {
            return Err(StoreError::InvalidInput(
                "expected next session second and complete, finite metric set".into(),
            ));
        }
        for (sample, values) in sorted.iter().zip(active.metrics.values_mut()) {
            values.push((sample.value, sample.estimated));
        }
        active.next_s += 1;
        if active.next_s.is_multiple_of(5) {
            let result = (|| {
                let tx = self.db.transaction()?;
                flush(&tx, active)?;
                tx.commit()?;
                Ok::<_, StoreError>(())
            })();
            if let Err(e) = result {
                for values in active.metrics.values_mut() {
                    values.pop();
                }
                active.next_s -= 1;
                return Err(e);
            }
        }
        if active.next_s.is_multiple_of(60) {
            for values in active.metrics.values_mut() {
                values.clear();
            }
        }
        Ok(())
    }
    /// Replace `metric`'s value of the already appended `second` of the live ride `id`.
    pub(crate) fn amend(
        &mut self,
        id: &str,
        second: u32,
        metric: &str,
        value: Option<f32>,
    ) -> Result<(), StoreError> {
        let active = self
            .active
            .as_mut()
            .filter(|a| a.id == id)
            .ok_or_else(|| StoreError::InvalidInput("ride is not live".into()))?;
        let invalid = || {
            StoreError::InvalidInput(
                "expected an appended second, a metric of the ride and a finite value".into(),
            )
        };
        if second >= active.next_s || value.is_some_and(|v| !v.is_finite()) {
            return Err(invalid());
        }
        let next_s = active.next_s;
        let values = active.metrics.get_mut(metric).ok_or_else(invalid)?;
        // The buffer holds the seconds of the current minute; an earlier minute is stored whole.
        let buffered_from = next_s - u32::try_from(values.len()).map_err(|_| invalid())?;
        if second >= buffered_from {
            let i = usize::try_from(second - buffered_from).map_err(|_| invalid())?;
            let old = std::mem::replace(&mut values[i].0, value);
            let result = (|| {
                let tx = self.db.transaction()?;
                flush(&tx, active)?;
                tx.commit()?;
                Ok::<_, StoreError>(())
            })();
            if result.is_err()
                && let Some(v) = active.metrics.get_mut(metric)
            {
                v[i].0 = old;
            }
            return result;
        }
        let start = second / 60 * 60;
        let tx = self.db.transaction()?;
        let mut data: Vec<u8> = tx.query_row(
            "SELECT data FROM ride_chunk WHERE ride_id=?1 AND metric=?2 AND start_s=?3",
            params![id, metric, start],
            |r| r.get(0),
        )?;
        let at = usize::try_from(second - start).map_err(|_| invalid())? * 4;
        data.get_mut(at..at + 4)
            .ok_or_else(|| StoreError::CorruptChunk("chunk shorter than its seconds".into()))?
            .copy_from_slice(&value.unwrap_or(f32::NAN).to_le_bytes());
        tx.execute(
            "UPDATE ride_chunk SET data=?4 WHERE ride_id=?1 AND metric=?2 AND start_s=?3",
            params![id, metric, start, data],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn finish(
        &mut self,
        id: &str,
        ended: i64,
        summary: &RideSummaryJson,
        cause: EndCause,
    ) -> Result<(), StoreError> {
        let active = self
            .active
            .as_ref()
            .filter(|a| a.id == id)
            .ok_or_else(|| StoreError::InvalidInput("ride is not live".into()))?;
        if ended < active.started_at {
            return Err(StoreError::InvalidInput("end precedes start".into()));
        }
        let tx = self.db.transaction()?;
        flush(&tx, active)?;
        tx.execute(
            "UPDATE ride SET ended_at=?1,state='finished',summary_json=?2,end_cause=?3 WHERE id=?4",
            params![ended, summary.as_str(), cause.as_column(), id],
        )?;
        tx.commit()?;
        self.active = None;
        Ok(())
    }
    /// Close the live ride `id` as aborted: flush what is buffered, no summary. For a ride whose
    /// engine can no longer finish it (#331).
    pub(crate) fn abort(&mut self, id: &str, ended: i64) -> Result<(), StoreError> {
        let active = self
            .active
            .as_ref()
            .filter(|a| a.id == id)
            .ok_or_else(|| StoreError::InvalidInput("ride is not live".into()))?;
        let tx = self.db.transaction()?;
        flush(&tx, active)?;
        tx.execute(
            "UPDATE ride SET ended_at=?1,state='aborted',end_cause=?2 WHERE id=?3",
            params![
                ended.max(active.started_at),
                EndCause::Forced.as_column(),
                id
            ],
        )?;
        tx.commit()?;
        self.active = None;
        Ok(())
    }
}
fn flush(tx: &Transaction<'_>, active: &Active) -> Result<(), StoreError> {
    let mut stmt = tx.prepare_cached(
        "INSERT INTO ride_chunk VALUES (?1,?2,?3,?4,?5,?6)
         ON CONFLICT(ride_id,metric,start_s) DO UPDATE
         SET n=excluded.n,data=excluded.data,estimated=excluded.estimated",
    )?;
    for (metric, values) in &active.metrics {
        if values.is_empty() {
            continue;
        }
        let mut data = Vec::with_capacity(values.len() * 4);
        let mut estimated = vec![0_u8; values.len().div_ceil(8)];
        for (i, (value, flag)) in values.iter().enumerate() {
            data.extend_from_slice(&value.unwrap_or(f32::NAN).to_le_bytes());
            if *flag {
                estimated[i / 8] |= 1 << (i % 8);
            }
        }
        stmt.execute(params![
            active.id,
            metric,
            (active.next_s - 1) / 60 * 60,
            u8::try_from(values.len()).map_err(|e| StoreError::InvalidInput(e.to_string()))?,
            data,
            estimated
        ])?;
    }
    Ok(())
}
pub(crate) fn decode(
    start_s: u32,
    n: usize,
    data: &[u8],
    estimated: &[u8],
) -> Result<Chunk, StoreError> {
    let invalid = || StoreError::CorruptChunk("invalid alignment, count, payload, or mask".into());
    if !start_s.is_multiple_of(60)
        || !(1..=60).contains(&n)
        || data.len() != n * 4
        || estimated.len() != n.div_ceil(8)
    {
        return Err(invalid());
    }
    if !n.is_multiple_of(8) && estimated[n / 8] >> (n % 8) != 0 {
        return Err(invalid());
    }
    let values = data
        .chunks_exact(4)
        .map(|b| {
            let v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            if v.is_infinite() {
                Err(invalid())
            } else {
                Ok((!v.is_nan()).then_some(v))
            }
        })
        .collect::<Result<_, _>>()?;
    Ok(Chunk {
        start_s,
        values,
        estimated: (0..n)
            .map(|i| estimated[i / 8] & (1 << (i % 8)) != 0)
            .collect(),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;
    use proptest::prelude::*;
    #[test]
    fn an_owner_open_leaves_the_database_at_the_newest_schema() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_owner(dir.path()).unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(usize::try_from(SCHEMA_VERSION), Ok(MIGRATIONS.len()));
    }
    #[test]
    fn worker_panic_keeps_the_ride_lock_until_store_drops() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_owner(dir.path()).unwrap();
        let lock = || {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(dir.path().join("ride.lock"))
                .unwrap();
            file.try_lock().map(|()| file)
        };
        // Test-only fault injection: a job that panics on the writer thread.
        let panicked: Result<(), _> = store.write(|_| panic!("injected writer panic"));
        assert!(matches!(panicked, Err(StoreError::WorkerStopped)));
        assert!(matches!(lock(), Err(TryLockError::WouldBlock)));
        assert!(matches!(
            Store::open_owner(dir.path()),
            Err(StoreError::LockBusy)
        ));
        let write = store.put_setting("k", crate::SettingJson::parse(r#"{"v":1}"#).unwrap());
        assert!(matches!(write, Err(StoreError::WorkerStopped)));
        drop(store);
        assert!(lock().is_ok());
    }
    proptest! {
        #[test]
        fn arbitrary_float_bits_preserved(bits in proptest::collection::vec(any::<u32>(),1..=60)) {
            let values:Vec<_> = bits.into_iter().map(f32::from_bits).filter(|v| !v.is_infinite()).collect();
            prop_assume!(!values.is_empty());
            let data:Vec<_> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
            let decoded = decode(0,values.len(),&data,&vec![0;values.len().div_ceil(8)]).unwrap();
            for (actual,expected) in decoded.values.iter().zip(values) { prop_assert_eq!(actual.map(f32::to_bits),(!expected.is_nan()).then_some(expected.to_bits())); }
        }
    }
    #[test]
    fn malformed_chunks_are_typed_errors() {
        for (start, n, data, mask) in [
            (1, 1, vec![0; 4], vec![0]),
            (0, 0, vec![], vec![]),
            (0, 61, vec![0; 244], vec![0; 8]),
            (0, 1, vec![0; 3], vec![0]),
            (0, 1, vec![0; 4], vec![2]),
            (0, 1, f32::INFINITY.to_le_bytes().to_vec(), vec![0]),
        ] {
            assert!(matches!(
                decode(start, n, &data, &mask),
                Err(StoreError::CorruptChunk(_))
            ));
        }
    }
}
