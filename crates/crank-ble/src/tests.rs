//! Required #43 tests, using a virtual Tokio executor and a faithful transport.
use super::*;
use crate::{
    pacing::{Pacer, pages},
    telemetry::{echo, receive},
};
use crank_devices::*;
use futures_util::{future::BoxFuture, stream};
use proptest::prelude::*;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::mpsc;
mod ble147;
mod btleplug_model;
mod connect_echo;
mod end_to_end;
mod renewed_handle;

fn frame(page: [u8; 8]) -> Vec<u8> {
    let mut frame = vec![0xa4, 9, 0x4e, 5];
    frame.extend(page);
    frame.push(frame.iter().fold(0, |xor, b| xor ^ b));
    frame
}
/// A connect over [`Fake`], which sends no page 25, runs its observe step to the 0.9 s bound
/// (ADR-0002 §6.1.1): every later write and wake is that much later than before #805.
const OBSERVE_US: u64 = crate::driver::ECHO_REQUESTS * crate::driver::ECHO_WAIT_US;
/// Page 71 as a NEO reports it before any control page: page 48 at 0 %.
const POWER_ON_ECHO: [u8; 8] = [71, 48, 0, 0, 0xff, 0xff, 0xff, 0];
fn reply(control: [u8; 13], status: u8) -> Vec<u8> {
    frame([
        71,
        control[4],
        0,
        status,
        control[8],
        control[9],
        control[10],
        control[11],
    ])
}
fn sim(grade_pct: f32) -> ControlMode {
    ControlMode::Sim {
        grade_pct,
        crr: 0.004,
        wind: Wind::default(),
    }
}
/// `crank-devices` cannot depend on `crank-fec`, so its `CRR_MAX` is pinned to the codec here
/// (#237): the cap encodes, and the next representable Crr up is rejected by `grid_key` itself.
#[test]
fn crr_cap_is_the_codec_limit() {
    let sim_crr = |crr| ControlMode::Sim {
        grade_pct: 0.0,
        crr,
        wind: Wind::default(),
    };
    let track = pages(sim_crr(CRR_MAX)).unwrap()[1];
    assert_eq!(track[11], 254);
    assert!(
        crank_fec::encode(&crank_fec::ControlPage::Track {
            grade_pct: 0.0,
            crr: CRR_MAX
        })
        .is_ok()
    );
    for crr in [CRR_MAX.next_up(), 0.012_725, 0.01275] {
        assert!(
            matches!(
                pages(sim_crr(crr)),
                Err(DeviceError::Protocol { kind: ProtocolErrorKind::Encode, ref detail }) if detail.contains("crr") && detail.contains("outside its range")
            ),
            "{crr}"
        );
    }
    // the codec's own unit 255 rejection is what makes 254 the cap
    assert!(
        crank_fec::encode(&crank_fec::ControlPage::Track {
            grade_pct: 0.0,
            crr: 0.01275
        })
        .is_err()
    );
}
proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    #[test]
    fn echo_grid_cannot_drift(target in 0..=16383u16, resistance in 0.0..100.0f32,
        grade in -200.0..200.0f32, crr in 0.0..0.0127f32,
        cw in 0.0..1.86f32, speed in -127.0..127.0f32, drafting in 0.0..1.0f32) {
        for mode in [ControlMode::Erg { target_w: target }, ControlMode::Resistance { pct: resistance },
            ControlMode::Sim { grade_pct: grade, crr, wind: Wind { cw_kg_per_m: cw, speed_kmh: speed, drafting } }, ControlMode::Free] {
            let actual: Vec<_> = pages(mode).unwrap().into_iter().map(|p| echo(p[4], p[8..12].try_into().unwrap())).collect();
            prop_assert_eq!(actual, mode.grid_key().unwrap());
        }
    }
    #[test]
    fn arbitrary_notify_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..128), at in any::<u64>()) {
        runtime().block_on(async {
            let (fake, mut link) = link().await;
            while link.events.try_recv().is_ok() {}
            fake.sender.send(Ok((MonoTime(at), bytes))).unwrap();
            settle().await;
            let mut count = 0;
            while link.events.try_recv().is_ok() { count += 1; }
            assert!(count <= 2);
            // A valid successor proves that the real reader survived the bytes.
            fake.sender.send(Ok((MonoTime(at), reply(pages(sim(0.0)).unwrap()[0], 0)))).unwrap();
            settle().await;
            assert!(matches!(link.events.try_recv(), Ok(TrainerEvent::Observed(_))));
            link.control.send(TrainerCommand::Disconnect).await.unwrap();
            tick().await;
        });
    }
    #[test]
    fn poll_cadence_and_latency_under_arbitrary_erg_changes(changes in prop::collection::vec(prop::option::of(0..=16383u16), 8..128)) {
        let mut pacer = Pacer::default();
        for tick in 0..8 { prop_assert!(pacer.tick(tick).unwrap().is_none()); }
        pacer.set(ControlMode::Erg { target_w: 100 }, 8).unwrap();
        let mut previous_poll = None;
        let mut pending = None;
        let mut delivered = None;
        for (index, target) in changes.into_iter().enumerate() {
            let tick = u64::try_from(index).unwrap() + 8;
            if let Some(target_w) = target {
                pacer.set(ControlMode::Erg { target_w }, tick).unwrap();
                let since = pending.map_or(tick, |(since, _)| since);
                pending = (delivered != Some(target_w)).then_some((since, target_w));
            }
            if let Some(written) = pacer.tick(tick).unwrap() {
                if written[4] == 70 {
                    prop_assert_eq!(written[10], 71);
                    prop_assert_eq!((tick - 8) % 4, 0);
                    if let Some(last) = previous_poll { prop_assert_eq!(tick - last, 4); }
                    previous_poll = Some(tick);
                } else {
                    let quarter_w = u16::from_le_bytes([written[10], written[11]]);
                    if let Some((since, target)) = pending.take() {
                        prop_assert!(tick - since <= 1);
                        prop_assert_eq!(quarter_w, target * 4);
                    }
                    delivered = Some(quarter_w / 4);
                }
            }
            if let Some((since, _)) = pending { prop_assert!(tick - since <= 1); }
        }
    }
}
#[test]
fn adversarial_new_erg_target_before_every_tick_still_polls() {
    let mut pacer = Pacer::default();
    for tick in 0..100u16 {
        pacer
            .set(ControlMode::Erg { target_w: tick }, u64::from(tick))
            .unwrap();
        let p = pacer.tick(u64::from(tick)).unwrap().unwrap();
        if tick > 0 && tick % 4 == 0 {
            assert_eq!(p[4], 70);
        } else {
            assert_eq!(p[4], 49);
            assert_eq!(u16::from_le_bytes([p[10], p[11]]), tick * 4);
        }
    }
}
#[test]
fn sim_pair_is_atomic_even_when_poll_is_due() {
    let mut pacer = Pacer::default();
    pacer.set(sim(0.0), 0).unwrap();
    for tick in 0..4 {
        pacer.tick(tick).unwrap();
    }
    pacer
        .set(
            ControlMode::Sim {
                grade_pct: 3.0,
                crr: 0.005,
                wind: Wind {
                    speed_kmh: 2.0,
                    ..Wind::default()
                },
            },
            4,
        )
        .unwrap();
    assert_eq!(pacer.tick(4).unwrap().unwrap()[4], 50);
    assert_eq!(pacer.tick(5).unwrap().unwrap()[4], 51);
    assert_eq!(pacer.tick(6).unwrap().unwrap()[4], 70);
    assert_eq!(pacer.tick(8).unwrap().unwrap()[4], 70); // nominal grid, no drift
}
#[test]
fn coalescing_never_forgets_an_unsent_value_or_repeats_a_sent_value() {
    let mut pacer = Pacer::default();
    pacer.set(sim(0.0), 0).unwrap();
    assert_eq!(pacer.tick(0).unwrap().unwrap()[4], 50);
    pacer.set(sim(1.0), 1).unwrap();
    pacer.set(sim(1.0), 1).unwrap();
    assert_eq!(pacer.tick(1).unwrap().unwrap(), pages(sim(1.0)).unwrap()[1]);
    assert!(pacer.tick(2).unwrap().is_none());
}
#[test]
fn every_reply_is_observed_once_in_arrival_order_with_all_status_codes() {
    let control = pages(ControlMode::Erg { target_w: 200 }).unwrap()[0];
    for status in 0..=u8::MAX {
        let at = MonoTime(u64::from(status / 2)); // duplicate arrival times also survive
        for _ in 0..2 {
            let events = receive(at, &reply(control, status));
            assert_eq!(
                events,
                vec![TrainerEvent::Observed(TrainerObservation {
                    at,
                    source: ObservationSource::Page71Echo,
                    control: Some(ObservedControl::Erg { quarter_w: 800 }),
                    status: Some(expected_status(status)),
                    target_limit: None
                })]
            );
        }
    }
    for page in [55, 0, 255] {
        assert_eq!(echo(page, [0; 4]), ObservedControl::NotControl(page));
    }
}
type Notification = Result<(MonoTime, Vec<u8>), DeviceError>;
fn expected_status(byte: u8) -> CommandStatus {
    match byte {
        0 => CommandStatus::Pass,
        1 => CommandStatus::Fail,
        2 => CommandStatus::NotSupported,
        3 => CommandStatus::Rejected,
        4 => CommandStatus::Pending,
        other => CommandStatus::Other(other),
    }
}
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
}
struct Fake {
    sender: mpsc::UnboundedSender<Notification>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<Notification>>>,
    writes: Mutex<Vec<(MonoTime, [u8; 13])>>,
    last: Mutex<Option<[u8; 13]>>,
    clock: Arc<dyn Clock>,
    fail: AtomicBool,
    no_caps: AtomicBool,
    max_resistance_n: AtomicU16,
    disconnect_fail: AtomicBool,
    disconnects: AtomicUsize,
    /// Each GATT write takes this long (ms): a busy radio, so queued pages stay unwritten.
    write_delay_ms: AtomicU64,
    hold_disconnect: AtomicBool,
    hold_notifications: AtomicBool,
    notification_waiting: tokio::sync::Notify,
    notification_gate: tokio::sync::Semaphore,
    disconnect_gate: tokio::sync::Semaphore,
    /// The next `connect` is connected to the peripheral but hangs at this setup stage.
    hang_connect: Mutex<Option<&'static str>>,
    hung_at: Mutex<Vec<&'static str>>,
    /// This many page-70 requests for page 71 go unanswered (a lost request, ADR-0002 §6.1.1).
    lost_echoes: AtomicUsize,
}
impl Fake {
    fn new(clock: Arc<dyn Clock>) -> Arc<Self> {
        let (sender, receiver) = mpsc::unbounded_channel();
        Arc::new(Self {
            sender,
            receiver: Mutex::new(Some(receiver)),
            writes: Mutex::default(),
            last: Mutex::default(),
            clock,
            fail: AtomicBool::new(false),
            no_caps: AtomicBool::new(false),
            max_resistance_n: AtomicU16::new(1),
            disconnect_fail: AtomicBool::new(false),
            disconnects: AtomicUsize::new(0),
            write_delay_ms: AtomicU64::new(0),
            hold_disconnect: AtomicBool::new(false),
            hold_notifications: AtomicBool::new(false),
            notification_waiting: tokio::sync::Notify::new(),
            notification_gate: tokio::sync::Semaphore::new(0),
            disconnect_gate: tokio::sync::Semaphore::new(0),
            hang_connect: Mutex::default(),
            hung_at: Mutex::default(),
            lost_echoes: AtomicUsize::new(0),
        })
    }
}
impl FecTransport for Arc<Fake> {
    fn connect(
        &self,
        _: DeviceRef,
        _: Arc<dyn Clock>,
    ) -> BoxFuture<'static, Result<(DeviceInfo, Notifications), DeviceError>> {
        if let Some(stage) = self.hang_connect.lock().unwrap().take() {
            self.hung_at.lock().unwrap().push(stage);
            return Box::pin(std::future::pending());
        }
        let Some(rx) = self.receiver.lock().unwrap().take() else {
            return Box::pin(async { Err(DeviceError::ConnectFailed("transport reused".into())) });
        };
        let fake = self.clone();
        Box::pin(async move {
            let notifications: Notifications =
                Box::pin(stream::unfold((rx, fake), |(mut rx, fake)| async move {
                    let record = rx.recv().await?;
                    if fake.hold_notifications.load(Ordering::SeqCst) {
                        fake.notification_waiting.notify_one();
                        fake.notification_gate.acquire().await.unwrap().forget();
                    }
                    Some((record, (rx, fake)))
                }));
            Ok((DeviceInfo::default(), notifications))
        })
    }
    fn write(&self, bytes: [u8; 13]) -> BoxFuture<'static, Result<(), DeviceError>> {
        let fake = self.clone();
        Box::pin(async move {
            let delay = fake.write_delay_ms.load(Ordering::SeqCst);
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            if fake.fail.swap(false, Ordering::SeqCst) {
                return Err(DeviceError::Gatt("write rejected".into()));
            }
            fake.writes.lock().unwrap().push((fake.clock.now(), bytes));
            let notification =
                if bytes[4] == 70 && bytes[10] == 54 && !fake.no_caps.load(Ordering::SeqCst) {
                    let [lo, hi] = fake.max_resistance_n.load(Ordering::SeqCst).to_le_bytes();
                    Some(frame([54, 255, 255, 255, 255, lo, hi, 7]))
                } else if bytes[4] == 70 && bytes[10] == 71 {
                    let lost = fake
                        .lost_echoes
                        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                        .is_ok();
                    // Before any control page the NEO reports its power-on state: page 48
                    // at 0 %, echo `FF FF FF 00` (#44 Part A, ADR-0002 §4.4).
                    (!lost).then(|| {
                        fake.last
                            .lock()
                            .unwrap()
                            .map_or_else(|| frame(POWER_ON_ECHO), |last| reply(last, 0))
                    })
                } else {
                    *fake.last.lock().unwrap() = Some(bytes);
                    None
                };
            if let Some(bytes) = notification {
                fake.sender.send(Ok((fake.clock.now(), bytes))).unwrap();
            }
            Ok(())
        })
    }
    fn disconnect(&self) -> BoxFuture<'static, Result<(), DeviceError>> {
        let fake = self.clone();
        Box::pin(async move {
            fake.disconnects.fetch_add(1, Ordering::SeqCst);
            if fake.hold_disconnect.load(Ordering::SeqCst) {
                fake.disconnect_gate.acquire().await.unwrap().forget();
            }
            if fake.disconnect_fail.load(Ordering::SeqCst) {
                Err(DeviceError::Gatt("disconnect rejected".into()))
            } else {
                Ok(())
            }
        })
    }
}
fn rider() -> RiderConfig {
    RiderConfig {
        rider_kg: 75.0,
        bike_kg: 10.0,
        wheel_m: 0.7,
    }
}
async fn settle() {
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
}
async fn tick() {
    tokio::time::advance(Duration::from_millis(250)).await;
    settle().await;
}
async fn link() -> (Arc<Fake>, TrainerLink) {
    link_with_max_resistance(1).await
}
async fn link_with_max_resistance(max_resistance_n: u16) -> (Arc<Fake>, TrainerLink) {
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    let fake = Fake::new(clock.clone());
    fake.max_resistance_n
        .store(max_resistance_n, Ordering::SeqCst);
    let driver = FecTrainer::new(Arc::new(fake.clone()), clock);
    let link = driver
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .unwrap();
    settle().await;
    (fake, link)
}
/// Page 54 `0xFFFF` reads as "unavailable" (`None`); the NEO itself reports 200 N and
/// never sent `0xFFFF` (HIL #44 Part A), so the mapping is tentative (ADR-0002 §4.2).
#[tokio::test(start_paused = true)]
async fn page_54_max_resistance_0xffff_is_unavailable_and_other_values_are_kept() {
    let (_, link) = link_with_max_resistance(0xffff).await;
    assert_eq!(link.caps.max_resistance_n, None);
    let (_, link) = link_with_max_resistance(200).await;
    assert_eq!(link.caps.max_resistance_n, Some(200));
    let (_, link) = link_with_max_resistance(0xfffe).await;
    assert_eq!(link.caps.max_resistance_n, Some(0xfffe));
}
#[tokio::test(start_paused = true)]
async fn faithful_sim_transport_alternates_echoes_and_respects_four_hz() {
    let (fake, mut link) = link().await;
    assert!(link.caps.erg && link.caps.sim && link.caps.resistance);
    assert_eq!(
        fake.writes
            .lock()
            .unwrap()
            .iter()
            .map(|(_, p)| p[4])
            .collect::<Vec<_>>(),
        [70, 55, 70]
    );
    link.control
        .send(TrainerCommand::SetMode {
            mode: sim(2.0),
            seq: CommandSeq(1),
        })
        .await
        .unwrap();
    for _ in 0..40 {
        tick().await;
    }
    let writes = fake.writes.lock().unwrap().clone();
    for pair in writes.windows(2) {
        assert!(pair[1].0.0 - pair[0].0.0 >= 250_000);
    }
    let controls: Vec<_> = writes
        .iter()
        .skip(5)
        .filter(|(_, p)| p[4] == 50 || p[4] == 51)
        .collect();
    for pair in controls.windows(2) {
        assert_ne!(pair[0].1[4], pair[1].1[4]);
        assert_eq!(pair[1].0.0 - pair[0].0.0, 1_000_000);
    }
    let mut replies = Vec::new();
    while let Ok(event) = link.events.try_recv() {
        if let TrainerEvent::Observed(o) = event {
            replies.push(o.control.unwrap());
        }
    }
    assert!(replies.len() >= 8);
    for pair in replies.windows(2) {
        assert!(matches!(
            (pair[0], pair[1]),
            (ObservedControl::Wind { .. }, ObservedControl::Track { .. })
                | (ObservedControl::Track { .. }, ObservedControl::Wind { .. })
        ));
    }
}
/// `Delivered { mode }` is emitted once every page of the mode has been written (#250 round
/// 2): a SIM pair is on the trainer only after both page 50 and page 51.
#[tokio::test(start_paused = true)]
async fn delivered_waits_for_every_page_of_a_multi_page_mode() {
    let (fake, mut link) = link().await;
    while link.events.try_recv().is_ok() {}
    let mode = sim(2.0);
    let seq = link.seq.next();
    link.control
        .send(TrainerCommand::SetMode { mode, seq })
        .await
        .unwrap();
    let mut delivered_with = None;
    for _ in 0..24 {
        tick().await;
        while let Ok(event) = link.events.try_recv() {
            if event == (TrainerEvent::Delivered { mode, seq }) && delivered_with.is_none() {
                let pages: Vec<u8> = fake
                    .writes
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(_, p)| p[4])
                    .collect();
                delivered_with = Some(pages);
            }
        }
    }
    let pages = delivered_with.expect("delivered");
    assert!(pages.contains(&50) && pages.contains(&51), "{pages:?}");
}
/// The engine drops its sender right after `Delivered { Resistance { 0 } }` (the end mode,
/// ADR-0002 §7.9): the page is already on the trainer and the writer stops cleanly.
#[tokio::test(start_paused = true)]
async fn the_end_mode_is_written_when_the_sender_is_dropped_after_delivered() {
    let (fake, mut link) = link().await;
    while link.events.try_recv().is_ok() {}
    let mode = ControlMode::Resistance { pct: 0.0 };
    let seq = link.seq.next();
    link.control
        .send(TrainerCommand::SetMode { mode, seq })
        .await
        .unwrap();
    let mut delivered = false;
    for _ in 0..8 {
        tick().await;
        while let Ok(event) = link.events.try_recv() {
            delivered |= event == (TrainerEvent::Delivered { mode, seq });
        }
        if delivered {
            break;
        }
    }
    assert!(delivered);
    let TrainerLink { control, .. } = link;
    drop(control);
    for _ in 0..4 {
        tick().await;
    }
    assert!(
        fake.writes.lock().unwrap().iter().any(|(_, p)| p[4] == 48),
        "page 48 was written"
    );
}
/// #345: a `Delivered` reports only what was written. A SIM pair replaced by a resistance
/// before its second page is never confirmed; the replacing command is, with its own sequence,
/// and so is a second, equal command, which a late confirmation of the first never stands for.
#[tokio::test(start_paused = true)]
async fn delivered_confirms_only_the_command_whose_pages_were_written() {
    let (_fake, mut link) = link().await;
    while link.events.try_recv().is_ok() {}
    let send = |mode| {
        let seq = link.seq.next();
        (TrainerCommand::SetMode { mode, seq }, seq)
    };
    let (pair, pair_seq) = send(sim(2.0));
    link.control.send(pair).await.unwrap();
    // its first page goes out, then a resistance replaces it
    tick().await;
    let zero = ControlMode::Resistance { pct: 0.0 };
    let (first, first_seq) = send(zero);
    link.control.send(first).await.unwrap();
    let mut delivered = Vec::new();
    for _ in 0..8 {
        tick().await;
        while let Ok(event) = link.events.try_recv() {
            if let TrainerEvent::Delivered { seq, .. } = event {
                delivered.push(seq);
            }
        }
    }
    assert!(!delivered.contains(&pair_seq), "{delivered:?}");
    assert!(delivered.contains(&first_seq), "{delivered:?}");
    // the same mode again: confirmed by its own sequence from then on, never the old one
    let (second, second_seq) = send(zero);
    link.control.send(second).await.unwrap();
    delivered.clear();
    for _ in 0..12 {
        tick().await;
        while let Ok(event) = link.events.try_recv() {
            if let TrainerEvent::Delivered { seq, .. } = event {
                delivered.push(seq);
            }
        }
    }
    assert!(
        !delivered.is_empty() && delivered.iter().all(|s| *s == second_seq),
        "{delivered:?}"
    );
}
#[tokio::test(start_paused = true)]
async fn write_failure_faults_without_delivery_and_link_loss_stops_writer() {
    let (fake, mut link) = link().await;
    while link.events.try_recv().is_ok() {}
    fake.fail.store(true, Ordering::SeqCst);
    link.control
        .send(TrainerCommand::SetMode {
            mode: ControlMode::Erg { target_w: 200 },
            seq: CommandSeq(1),
        })
        .await
        .unwrap();
    tick().await;
    let mut events = Vec::new();
    while let Ok(event) = link.events.try_recv() {
        events.push(event);
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TrainerEvent::Fault(DeviceError::Gatt(_))))
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, TrainerEvent::Delivered { .. }))
    );
    assert!(events.contains(&TrainerEvent::Link(LinkState::Lost)));
    let count = fake.writes.lock().unwrap().len();
    for _ in 0..12 {
        tick().await;
    }
    assert_eq!(fake.writes.lock().unwrap().len(), count);
}
#[cfg(feature = "replay")]
#[tokio::test(start_paused = true)]
async fn synthetic_fecap_replays_through_real_driver_on_injected_clock() {
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    let replay = ReplayTrainer::new(
        include_str!("../../crank-fec/tests/fixtures/synthetic.fecap"),
        clock,
    )
    .unwrap();
    let mut link = replay
        .connect(&DeviceRef("replay".into()), rider())
        .await
        .unwrap();
    let mut observed = Vec::new();
    while let Some(event) = link.events.recv().await {
        if let TrainerEvent::Observed(o) = event {
            observed.push(o);
        }
    }
    let echoes: Vec<_> = observed
        .iter()
        .filter(|o| o.source == ObservationSource::Page71Echo)
        .collect();
    assert_eq!(echoes.len(), 1);
    assert_eq!(echoes[0].at, MonoTime(1_250_000));
    assert_eq!(
        echoes[0].control,
        Some(ObservedControl::Erg { quarter_w: 801 })
    );
    assert_eq!(echoes[0].status, Some(CommandStatus::Pending));
}

#[path = "../../crank-fec/tests/support/mod.rs"]
mod capture_reader;
#[test]
fn capture_writer_roundtrips_with_existing_codec_fixture_reader() {
    let dir = tempfile::tempdir().unwrap(); // RAII: removed even if an assertion panics (#201).
    let path = dir.path().join("roundtrip.fecap");
    let capture = Capture::create(&path, MonoTime(100)).unwrap();
    let records = [
        (MonoTime(100), true, vec![0, 1, 255]),
        (
            MonoTime(100),
            false,
            pages(ControlMode::Erg { target_w: 201 }).unwrap()[0].to_vec(),
        ),
        (
            MonoTime(200),
            true,
            reply(pages(ControlMode::Erg { target_w: 201 }).unwrap()[0], 0),
        ),
    ];
    for (at, rx, bytes) in &records {
        capture.record(*at, *rx, bytes).unwrap();
    }
    let text = std::fs::read_to_string(&path).unwrap();
    let expected: Vec<_> = records
        .iter()
        .map(|(at, rx, bytes)| (at.0 - 100, *rx, crank_fec::decode(bytes)))
        .collect();
    assert_eq!(capture_reader::replay(&text), expected);
    assert!(capture.record(MonoTime(99), true, &[0]).is_err());
    assert!(Capture::create(&path, MonoTime(0)).is_err());
}
#[tokio::test(start_paused = true)]
async fn receive_pipeline_preserves_duplicate_replies_and_transport_loss() {
    let (fake, mut link) = link().await;
    let control = pages(ControlMode::Resistance { pct: 10.0 }).unwrap()[0];
    let mut expected = Vec::new();
    for status in [4, 0, 255, 3, 0] {
        let at = MonoTime(123);
        fake.sender.send(Ok((at, reply(control, status)))).unwrap();
        expected.push((at, expected_status(status)));
    }
    settle().await;
    let mut actual = Vec::new();
    while let Ok(event) = link.events.try_recv() {
        if let TrainerEvent::Observed(o) = event {
            actual.push((o.at, o.status.unwrap()));
        }
    }
    assert_eq!(actual, expected);
    fake.sender.send(Err(DeviceError::Disconnected)).unwrap();
    settle().await;
    assert!(link.control.is_closed());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    #[test]
    fn sim_poll_lateness_is_bounded_during_pair_supersession(values in prop::collection::vec((0..100u16, 0..100u16), 32..128)) {
        let mut pacer = Pacer::default();
        let mut polls = 0u64;
        for (tick, (grade, wind)) in values.into_iter().enumerate() {
            let tick = u64::try_from(tick).unwrap();
            pacer.set(ControlMode::Sim { grade_pct: f32::from(grade), crr: 0.004,
                wind: Wind { speed_kmh: f32::from(wind), ..Wind::default() } }, tick).unwrap();
            if let Some(p) = pacer.tick(tick).unwrap()
                && p[4] == 70 {
                    polls += 1;
                    let due = polls * 4;
                    prop_assert!((due..=due + 2).contains(&tick));
                }
            prop_assert!(tick <= (polls + 1) * 4 + 2);
        }
    }
    #[test]
    fn unsuperseded_sim_pair_reaches_both_writes_within_two_ticks(at in 0..32u64) {
        let mut pacer = Pacer::default();
        pacer.set(sim(0.0), 0).unwrap();
        for tick in 0..at { pacer.tick(tick).unwrap(); }
        let mode = ControlMode::Sim { grade_pct: 3.0, crr: 0.005, wind: Wind { speed_kmh: 5.0, ..Wind::default() } };
        pacer.set(mode, at).unwrap();
        let mut writes: Vec<_> = (at..at + 2).filter_map(|tick| pacer.tick(tick).unwrap()).collect();
        writes.sort_by_key(|p| p[4]);
        prop_assert_eq!(writes, pages(mode).unwrap());
    }
}
#[test]
fn malformed_notifications_fault_but_do_not_consume_valid_successors() {
    let control = pages(ControlMode::Erg { target_w: 200 }).unwrap()[0];
    let mut corrupt = reply(control, 0);
    corrupt[12] ^= 1;
    assert!(matches!(
        receive(MonoTime(0), &corrupt).as_slice(),
        [TrainerEvent::Fault(DeviceError::Protocol {
            kind: ProtocolErrorKind::Checksum,
            ..
        })]
    ));
    assert!(matches!(
        receive(MonoTime(1), &[0]).as_slice(),
        [TrainerEvent::Fault(DeviceError::Protocol {
            kind: ProtocolErrorKind::Framing,
            ..
        })]
    ));
    assert!(matches!(
        receive(MonoTime(2), &reply(control, 0)).as_slice(),
        [TrainerEvent::Observed(_)]
    ));
}

#[tokio::test(start_paused = true)]
async fn real_writer_coalesces_adversarial_erg_changes_with_two_tick_latency() {
    let (fake, link) = link().await;
    for target_w in 100..200u16 {
        // Two updates before each tick: only the newest value may be written.
        for watts in [target_w + 1, target_w] {
            link.control
                .send(TrainerCommand::SetMode {
                    mode: ControlMode::Erg { target_w: watts },
                    seq: CommandSeq(1),
                })
                .await
                .unwrap();
        }
        let before = fake.writes.lock().unwrap().len();
        tick().await;
        let writes = fake.writes.lock().unwrap();
        assert_eq!(writes.len(), before + 1);
        let last = writes.last().unwrap().1;
        if last[4] == 49 {
            assert_eq!(u16::from_le_bytes([last[10], last[11]]), target_w * 4);
        } else {
            assert_eq!(last[4], 70);
        }
    }
}

struct Trace;
impl tracing::Subscriber for Trace {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, _: &tracing::Event<'_>) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}
#[tokio::test(start_paused = true)]
async fn trace_capture_failure_is_reported_without_misreporting_gatt_or_stopping_control() {
    enable_trace();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("capture-fault.fecap");
    let capture = Arc::new(Capture::create(&path, MonoTime(u64::MAX)).unwrap());
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    let fake = Fake::new(clock.clone());
    let driver = FecTrainer::new(Arc::new(fake.clone()), clock).with_capture(capture.clone());
    let mut link = driver
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .unwrap();
    settle().await;
    // Drain setup diagnostics: the next invalid-epoch append must emit its own fault.
    while link.events.try_recv().is_ok() {}
    link.control
        .send(TrainerCommand::SetMode {
            mode: ControlMode::Erg { target_w: 200 },
            seq: CommandSeq(1),
        })
        .await
        .unwrap();
    tick().await;
    let mut events = Vec::new();
    while let Ok(event) = link.events.try_recv() {
        events.push(event);
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TrainerEvent::Fault(DeviceError::Capture(_))))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TrainerEvent::Delivered { .. }))
    );
    assert!(!events.contains(&TrainerEvent::Link(LinkState::Lost)));
    assert_eq!(fake.writes.lock().unwrap().last().unwrap().1[4], 49);
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
    tick().await;
}

fn enable_trace() {
    static TRACE: std::sync::Once = std::sync::Once::new();
    TRACE.call_once(|| tracing::subscriber::set_global_default(Trace).unwrap());
}

#[tokio::test(start_paused = true)]
async fn cancelled_setup_holds_admission_until_disconnect_finishes() {
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    let fake = Fake::new(clock.clone());
    fake.hold_disconnect.store(true, Ordering::SeqCst);
    let driver = FecTrainer::new(Arc::new(fake.clone()), clock);
    let connecting = tokio::spawn(driver.connect(&DeviceRef("fake".into()), rider()));
    settle().await;
    assert_eq!(fake.writes.lock().unwrap().len(), 1);
    connecting.abort();
    assert!(connecting.await.err().unwrap().is_cancelled());
    settle().await;
    assert_eq!(fake.disconnects.load(Ordering::SeqCst), 1);
    let error = driver
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .err()
        .unwrap();
    assert_eq!(error, DeviceError::AlreadyConnected);
    fake.disconnect_gate.add_permits(1);
    settle().await;
}

#[tokio::test(start_paused = true)]
async fn cancelled_setup_disconnects_and_failed_cleanup_preserves_both_errors() {
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    let fake = Fake::new(clock.clone());
    let driver = FecTrainer::new(Arc::new(fake.clone()), clock.clone());
    let connecting = tokio::spawn(driver.connect(&DeviceRef("fake".into()), rider()));
    settle().await;
    assert_eq!(fake.writes.lock().unwrap().len(), 1); // connected, waiting after page 55
    connecting.abort();
    assert!(connecting.await.err().unwrap().is_cancelled());
    settle().await;
    assert_eq!(fake.disconnects.load(Ordering::SeqCst), 1);

    let fake = Fake::new(clock.clone());
    fake.no_caps.store(true, Ordering::SeqCst);
    fake.disconnect_fail.store(true, Ordering::SeqCst);
    let result = FecTrainer::new(Arc::new(fake.clone()), clock)
        .connect(&DeviceRef("fake".into()), rider())
        .await;
    let error = result.err().unwrap().to_string();
    assert!(error.contains("page 54 timed out"));
    assert!(error.contains("disconnect rejected"));
    assert_eq!(fake.disconnects.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn startup_capture_fault_is_nonfatal_and_rx_capture_keeps_arrival_time() {
    enable_trace();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("arrival.fecap");
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    let capture = Arc::new(Capture::create(&path, MonoTime(0)).unwrap());
    let fake = Fake::new(clock.clone());
    let driver =
        FecTrainer::new(Arc::new(fake.clone()), clock.clone()).with_capture(capture.clone());
    let mut link = driver
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .unwrap();
    while link.events.try_recv().is_ok() {}
    let at = clock.now();
    tokio::time::advance(Duration::from_millis(20)).await;
    let bytes = reply(pages(sim(0.0)).unwrap()[0], 0);
    fake.sender.send(Ok((at, bytes.clone()))).unwrap();
    settle().await;
    assert!(matches!(link.events.try_recv(), Ok(TrainerEvent::Observed(o)) if o.at == at));
    let records = capture_reader::replay(&std::fs::read_to_string(&path).unwrap());
    assert_eq!(
        records.last().unwrap(),
        &(at.0, true, crank_fec::decode(&bytes))
    );
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
    tick().await;
    std::fs::remove_file(&path).unwrap();

    // An invalid capture epoch fails the first setup append as well as later appends.
    let capture = Arc::new(Capture::create(&path, MonoTime(u64::MAX)).unwrap());
    let fake = Fake::new(clock.clone());
    let mut link = FecTrainer::new(Arc::new(fake.clone()), clock)
        .with_capture(capture)
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .unwrap();
    assert_eq!(fake.writes.lock().unwrap().len(), 3);
    let mut faults = 0;
    while let Ok(event) = link.events.try_recv() {
        if matches!(event, TrainerEvent::Fault(DeviceError::Capture(_))) {
            faults += 1;
        }
    }
    assert_eq!(faults, 5); // request 71, reply 71, page 55, request 54, reply 54
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
    tick().await;
}

struct WakeClock {
    base: MonotonicClock,
    early: AtomicBool,
    late_us: AtomicU64,
}
impl Clock for WakeClock {
    fn now(&self) -> MonoTime {
        self.base.now()
    }
    fn sleep_until(&self, at: MonoTime) -> BoxFuture<'static, ()> {
        if self.early.swap(false, Ordering::SeqCst) {
            Box::pin(async {})
        } else {
            self.base
                .sleep_until(MonoTime(at.0 + self.late_us.load(Ordering::SeqCst)))
        }
    }
}
#[tokio::test(start_paused = true)]
async fn early_wake_cannot_underflow_and_late_wakes_do_not_drift_the_tick_grid() {
    let clock = Arc::new(WakeClock {
        base: MonotonicClock::default(),
        early: AtomicBool::new(false),
        late_us: AtomicU64::new(20_000),
    });
    let fake = Fake::new(clock.clone());
    let link = FecTrainer::new(Arc::new(fake.clone()), clock.clone())
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .unwrap();
    clock.early.store(true, Ordering::SeqCst);
    settle().await;
    let epoch = clock.now().0;
    for i in 0..12u16 {
        link.control
            .send(TrainerCommand::SetMode {
                mode: ControlMode::Erg { target_w: i },
                seq: CommandSeq(1),
            })
            .await
            .unwrap();
        tokio::time::advance(Duration::from_micros(if i == 0 {
            270_000
        } else {
            250_000
        }))
        .await;
        settle().await;
        assert_eq!(
            fake.writes.lock().unwrap().last().unwrap().0.0,
            epoch + (u64::from(i) + 1) * 250_000 + 20_000
        );
    }
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
    tick().await;
}

#[tokio::test(start_paused = true)]
async fn recovering_from_a_late_wake_cannot_write_less_than_250ms_apart() {
    let clock = Arc::new(WakeClock {
        base: MonotonicClock::default(),
        early: AtomicBool::new(false),
        late_us: AtomicU64::new(0),
    });
    let fake = Fake::new(clock.clone());
    let link = FecTrainer::new(Arc::new(fake.clone()), clock.clone())
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .unwrap();
    clock.late_us.store(20_000, Ordering::SeqCst);
    settle().await;
    link.control
        .send(TrainerCommand::SetMode {
            mode: ControlMode::Erg { target_w: 100 },
            seq: CommandSeq(1),
        })
        .await
        .unwrap();
    // Remove jitter before the writer schedules the next nominal wake.
    clock.late_us.store(0, Ordering::SeqCst);
    tokio::time::advance(Duration::from_millis(270)).await;
    settle().await;
    let count = fake.writes.lock().unwrap().len();
    link.control
        .send(TrainerCommand::SetMode {
            mode: ControlMode::Erg { target_w: 200 },
            seq: CommandSeq(1),
        })
        .await
        .unwrap();
    tokio::time::advance(Duration::from_millis(230)).await;
    settle().await;
    assert_eq!(fake.writes.lock().unwrap().len(), count);
    tokio::time::advance(Duration::from_millis(20)).await;
    settle().await;
    {
        let writes = fake.writes.lock().unwrap();
        assert_eq!(writes.len(), count + 1);
        assert_eq!(writes[count].0.0 - writes[count - 1].0.0, 250_000);
    }
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
    tick().await;
}

async fn writer_sequence(modes: Vec<ControlMode>) -> usize {
    let (fake, link) = link().await;
    let epoch = fake.clock.now().0;
    let mut pending = std::collections::BTreeMap::new();
    let mut sent = std::collections::BTreeMap::new();
    let mut kind = None;
    let mut due = epoch + 1_250_000;
    let mut last_poll = None;
    let mut third_ticks = 0;
    for mode in modes.into_iter().map(Some).chain([None, None, None]) {
        if let Some(mode) = mode {
            let desired = pages(mode).unwrap();
            if kind != Some(desired[0][4]) {
                sent.clear();
            }
            kind = Some(desired[0][4]);
            pending.retain(|page, _| desired.iter().any(|p| p[4] == *page));
            for page in desired {
                if sent.get(&page[4]) == Some(&page) {
                    pending.remove(&page[4]);
                    continue;
                }
                // Coalescing changes only the value, never the first-pending time.
                let entry = pending
                    .entry(page[4])
                    .or_insert((page, fake.clock.now().0, None));
                entry.0 = page;
            }
            link.control
                .send(TrainerCommand::SetMode {
                    mode,
                    seq: CommandSeq(1),
                })
                .await
                .unwrap();
        }
        let before = fake.writes.lock().unwrap().len();
        tick().await;
        let writes = fake.writes.lock().unwrap();
        let current = fake.clock.now().0;
        for (at, page) in &writes[before..] {
            if page[4] == 70 {
                let deferred_pair = deferred_pair_poll(&writes[..before], at.0, due, last_poll);
                last_poll = Some(at.0);
                if deferred_pair {
                    // Only a poll already deferred by a pair permits the extra slot.
                    for (control, issued, deferred) in pending.values_mut() {
                        if matches!(control[4], 50 | 51)
                            && (at.0 == *issued + 250_000 || at.0 == *issued + 500_000)
                        {
                            *deferred = Some(at.0);
                        }
                    }
                }
                due += 1_000_000;
            } else {
                if let Some((desired, issued, deferred)) = pending.get(&page[4]) {
                    assert_eq!(page, desired); // writer must use the newest component
                    let budget = sim_budget(page[4], *issued, at.0, *deferred);
                    assert!(
                        at.0 - issued <= budget,
                        "page {}, issued {issued}, written {at:?}",
                        page[4]
                    );
                    third_ticks += usize::from(at.0 - issued > 500_000);
                    pending.remove(&page[4]);
                }
                sent.insert(page[4], *page);
            }
        }
        for (page, issued, deferred) in pending.values() {
            assert!(
                current - issued < sim_budget(page[4], *issued, current + 250_000, *deferred),
                "pending {pending:?}, now {current}, recent {:?}",
                writes.iter().rev().take(5).collect::<Vec<_>>()
            );
        }
        assert!(current <= due + 500_000, "now {current}, due {due}");
    }
    // Flush all three possible slots; the checks above enforce the conditional bound.
    assert!(pending.is_empty());
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
    tick().await;
    third_ticks
}
fn deferred_pair_poll(
    previous: &[(MonoTime, [u8; 13])],
    at: u64,
    due: u64,
    last: Option<u64>,
) -> bool {
    assert!(
        (due.saturating_sub(250_000)..=due + 500_000).contains(&at),
        "poll at {at}, due {due}"
    );
    if let Some(last) = last {
        assert!(at - last >= 500_000);
    }
    if at <= due {
        return false;
    }
    let pair = &previous[previous.len() - 2..];
    matches!([pair[0].1[4], pair[1].1[4]], [50, 51] | [51, 50])
        && pair[1].0.0 - pair[0].0.0 == 250_000
        && at - pair[1].0.0 == 250_000
}
#[tokio::test(start_paused = true)]
async fn deferred_poll_exercises_exactly_one_extra_sim_slot() {
    let mode = |value| ControlMode::Sim {
        grade_pct: value,
        crr: 0.004,
        wind: Wind {
            speed_kmh: value,
            ..Wind::default()
        },
    };
    let modes = [mode(0.0); 4]
        .into_iter()
        .chain([mode(1.0); 2])
        .chain([mode(2.0); 4])
        .collect();
    assert!(writer_sequence(modes).await > 0);
}
fn sim_budget(page: u8, issued: u64, written: u64, deferred: Option<u64>) -> u64 {
    if matches!(page, 50 | 51)
        && deferred.is_some_and(|poll| poll == issued + 250_000 || poll + 250_000 == written)
    {
        750_000
    } else {
        500_000
    }
}
#[test]
fn third_tick_requires_sim_and_a_deferred_poll_in_the_first_or_previous_slot() {
    assert_eq!(sim_budget(50, 0, 750_000, Some(250_000)), 750_000);
    assert_eq!(sim_budget(51, 0, 750_000, Some(500_000)), 750_000);
    for page in [48, 49] {
        assert_eq!(sim_budget(page, 0, 750_000, Some(250_000)), 500_000);
    }
    for poll in [None, Some(0), Some(750_000)] {
        assert_eq!(sim_budget(50, 0, 750_000, poll), 500_000);
    }
}
proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]
    #[test]
    fn real_writer_new_sim_every_tick_preserves_latency_and_poll_grid(values in prop::collection::vec((0..100u16, 0..100u16), 16..64)) {
        let modes = values.into_iter().map(|(grade, wind)| ControlMode::Sim {
            grade_pct: f32::from(grade), crr: 0.004,
            wind: Wind { speed_kmh: f32::from(wind), ..Wind::default() },
        }).collect();
        runtime().block_on(async { writer_sequence(modes).await; });
    }
    #[test]
    fn real_writer_mixed_modes_preserve_latency_and_poll_grid(values in prop::collection::vec((0..4u8, 0..100u16, 0..100u16), 16..64)) {
        let modes = values.into_iter().map(|(kind, a, b)| match kind {
            0 => ControlMode::Erg { target_w: a },
            1 => ControlMode::Resistance { pct: f32::from(a) },
            2 => ControlMode::Sim { grade_pct: f32::from(a), crr: 0.004, wind: Wind { speed_kmh: f32::from(b), ..Wind::default() } },
            _ => ControlMode::Free,
        }).collect();
        runtime().block_on(async { writer_sequence(modes).await; });
    }
}

#[test]
fn grade_updates_on_poll_ticks_do_not_reset_the_sim_component_phase() {
    let mut pacer = Pacer::default();
    let mut last = None;
    let mut replies = Vec::new();
    for tick in 0..48u64 {
        if tick % 4 == 0 {
            pacer
                .set(sim(f32::from(u16::try_from(tick).unwrap())), tick)
                .unwrap();
        }
        if let Some(p) = pacer.tick(tick).unwrap() {
            if p[4] == 70 {
                replies.push(last.unwrap());
            } else {
                last = Some(p[4]);
            }
        }
    }
    assert!(replies.len() >= 10);
    for pair in replies.windows(2) {
        assert_ne!(pair[0], pair[1]);
    }
}

#[tokio::test(start_paused = true)]
async fn older_track_deadline_survives_an_on_time_poll_and_new_wind() {
    let mode = |grade, wind| ControlMode::Sim {
        grade_pct: grade,
        crr: 0.004,
        wind: Wind {
            speed_kmh: wind,
            ..Wind::default()
        },
    };
    // t8: grade 96 first pending, t9: nominal poll, t10: wind changes,
    // t11: grade changes again. Track's original deadline survives both updates.
    let modes = [mode(0.0, 2.0); 8]
        .into_iter()
        .chain([mode(96.0, 2.0), mode(96.0, 0.0), mode(0.0, 0.0)])
        .collect();
    writer_sequence(modes).await;
}

#[test]
fn dropping_setup_outside_the_runtime_still_disconnects() {
    let rt = runtime();
    let (fake, setup) = rt.block_on(async {
        let clock = Arc::new(MonotonicClock::default());
        let fake = Fake::new(clock.clone());
        let mut setup = FecTrainer::new(Arc::new(fake.clone()), clock)
            .connect(&DeviceRef("fake".into()), rider());
        tokio::select! {
            biased;
            _ = &mut setup => panic!("setup must await its second tick"),
            () = tokio::task::yield_now() => {}
        }
        assert_eq!(fake.writes.lock().unwrap().len(), 1);
        (fake, setup)
    });
    assert!(tokio::runtime::Handle::try_current().is_err());
    drop(setup);
    rt.block_on(settle());
    assert_eq!(fake.disconnects.load(Ordering::SeqCst), 1);
}

struct AlwaysEarlyClock {
    base: MonotonicClock,
    enabled: AtomicBool,
    wakes: AtomicUsize,
    late_us: AtomicU64,
    early_deadline: AtomicU64,
}
impl Clock for AlwaysEarlyClock {
    fn now(&self) -> MonoTime {
        self.base.now()
    }
    fn sleep_until(&self, at: MonoTime) -> BoxFuture<'static, ()> {
        if self.enabled.load(Ordering::SeqCst) {
            self.early_deadline.store(at.0, Ordering::SeqCst);
            // Bound a broken writer so the regression fails rather than hanging.
            assert!(self.wakes.fetch_add(1, Ordering::SeqCst) < 100);
            Box::pin(async {})
        } else {
            self.base
                .sleep_until(MonoTime(at.0 + self.late_us.load(Ordering::SeqCst)))
        }
    }
}
#[tokio::test(start_paused = true)]
async fn always_early_clock_yields_to_other_tasks_and_cancellation() {
    let clock = Arc::new(AlwaysEarlyClock {
        base: MonotonicClock::default(),
        enabled: AtomicBool::new(false),
        wakes: AtomicUsize::new(0),
        late_us: AtomicU64::new(0),
        early_deadline: AtomicU64::new(0),
    });
    let fake = Fake::new(clock.clone());
    let link = FecTrainer::new(Arc::new(fake.clone()), clock.clone())
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .unwrap();
    clock.enabled.store(true, Ordering::SeqCst);
    settle().await;
    let wakes = clock.wakes.load(Ordering::SeqCst);
    assert!((1..100).contains(&wakes));
    assert_eq!(fake.writes.lock().unwrap().len(), 3);
    clock.enabled.store(false, Ordering::SeqCst);
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
    tick().await;
    assert_eq!(fake.disconnects.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn capture_accepts_rx_arriving_before_tx_but_processed_after_it() {
    enable_trace();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("interleave.fecap");
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    let fake = Fake::new(clock.clone());
    let capture = Arc::new(Capture::create(&path, MonoTime(0)).unwrap());
    let mut link = FecTrainer::new(Arc::new(fake.clone()), clock.clone())
        .with_capture(capture)
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .unwrap();
    settle().await; // Start the writer and arm its first 250 ms sleep.
    while link.events.try_recv().is_ok() {}
    let arrival = clock.now();
    let bytes = reply(pages(sim(0.0)).unwrap()[0], 0);
    fake.hold_notifications.store(true, Ordering::SeqCst);
    fake.sender.send(Ok((arrival, bytes.clone()))).unwrap();
    fake.notification_waiting.notified().await; // RX delivered, processing held.
    link.control
        .send(TrainerCommand::SetMode {
            mode: ControlMode::Erg { target_w: 100 },
            seq: CommandSeq(1),
        })
        .await
        .unwrap();
    tick().await;
    let (written_at, tx) = *fake.writes.lock().unwrap().last().unwrap();
    assert_eq!(tx[4], 49);
    assert!(written_at.0 > arrival.0);
    assert_eq!(
        (arrival.0, written_at.0),
        (OBSERVE_US + 250_000, OBSERVE_US + 500_000)
    );
    let before = std::fs::read_to_string(&path).unwrap();
    assert!(
        before
            .lines()
            .last()
            .unwrap()
            .starts_with(&format!("{} tx", written_at.0))
    );
    fake.hold_notifications.store(false, Ordering::SeqCst);
    fake.notification_gate.add_permits(1);
    settle().await;
    let mut observed = Vec::new();
    while let Ok(event) = link.events.try_recv() {
        assert!(!matches!(
            event,
            TrainerEvent::Fault(DeviceError::Capture(_))
        ));
        if let TrainerEvent::Observed(o) = event {
            observed.push(o);
        }
    }
    assert_eq!(observed.len(), 1);
    assert_eq!(observed[0].at, arrival);
    let text = std::fs::read_to_string(&path).unwrap();
    // Processing order is documented: the older RX stamp follows the later TX.
    assert!(text.starts_with(&before));
    assert_eq!(text.lines().count(), before.lines().count() + 1);
    assert!(
        text.lines()
            .last()
            .unwrap()
            .starts_with(&format!("{} rx", arrival.0))
    );
    let records = capture_reader::replay(&text);
    assert!(records.contains(&(arrival.0, true, crank_fec::decode(&bytes))));
    assert!(records.windows(2).all(|p| p[0].0 <= p[1].0));
    #[cfg(feature = "replay")]
    assert_eq!(replay_observation(&text).await, observed[0]);
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
    tick().await;
}

#[cfg(feature = "replay")]
async fn replay_observation(text: &str) -> TrainerObservation {
    let clock = Arc::new(MonotonicClock::default());
    let mut link = crate::replay::ReplayTrainer::new(text, clock)
        .unwrap()
        .connect(&DeviceRef("replay".into()), rider())
        .await
        .unwrap();
    let mut observations = Vec::new();
    while let Some(event) = link.events.recv().await {
        assert!(!matches!(event, TrainerEvent::Fault(_)));
        if let TrainerEvent::Observed(o) = event {
            observations.push(o);
        }
    }
    assert_eq!(observations.len(), 1);
    observations.remove(0)
}

#[tokio::test(start_paused = true)]
async fn always_early_spacing_sleep_yields_after_a_late_write() {
    let clock = Arc::new(AlwaysEarlyClock {
        base: MonotonicClock::default(),
        enabled: AtomicBool::new(false),
        wakes: AtomicUsize::new(0),
        late_us: AtomicU64::new(0),
        early_deadline: AtomicU64::new(0),
    });
    let fake = Fake::new(clock.clone());
    let link = FecTrainer::new(Arc::new(fake.clone()), clock.clone())
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .unwrap();
    clock.late_us.store(20_000, Ordering::SeqCst);
    settle().await; // First nominal wake is armed with 20 ms jitter.
    link.control
        .send(TrainerCommand::SetMode {
            mode: ControlMode::Erg { target_w: 100 },
            seq: CommandSeq(1),
        })
        .await
        .unwrap();
    clock.late_us.store(0, Ordering::SeqCst);
    tokio::time::advance(Duration::from_millis(270)).await;
    settle().await;
    let last_write = fake.writes.lock().unwrap().last().unwrap().0.0;
    assert_eq!(last_write, OBSERVE_US + 520_000);
    link.control
        .send(TrainerCommand::SetMode {
            mode: ControlMode::Erg { target_w: 200 },
            seq: CommandSeq(1),
        })
        .await
        .unwrap();
    clock.enabled.store(true, Ordering::SeqCst);
    tokio::time::advance(Duration::from_millis(230)).await;
    settle().await; // Outer nominal sleep finishes, inner spacing sleep wakes early.
    assert_eq!(clock.now().0, last_write + 230_000);
    assert_eq!(
        clock.early_deadline.load(Ordering::SeqCst),
        last_write + 250_000
    );
    assert!((1..100).contains(&clock.wakes.load(Ordering::SeqCst)));
    assert_eq!(fake.writes.lock().unwrap().len(), 4);
    clock.enabled.store(false, Ordering::SeqCst);
    tokio::time::advance(Duration::from_millis(20)).await;
    settle().await;
    assert_eq!(
        fake.writes.lock().unwrap().last().unwrap().0.0,
        last_write + 250_000
    );
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
    tick().await;
    assert_eq!(fake.disconnects.load(Ordering::SeqCst), 1);
}

/// A platform disconnect that never completes ends the trainer's stream anyway, after the
/// disconnect timeout and not before.
#[tokio::test(start_paused = true)]
async fn a_hanging_trainer_disconnect_does_not_hang_the_release() {
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    let fake = Fake::new(clock.clone());
    fake.hold_disconnect.store(true, Ordering::SeqCst);
    let inner = FecTrainer::new(Arc::new(fake.clone()), clock.clone());
    let mut link = Reconnecting::new(inner, clock, RideGate::new(true))
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .unwrap();
    settle().await;
    drop(link.control);
    let ended = Arc::new(AtomicBool::new(false));
    {
        let ended = ended.clone();
        tokio::spawn(async move {
            while link.events.recv().await.is_some() {}
            ended.store(true, Ordering::SeqCst);
        });
    }
    for _ in 0..90 {
        tokio::time::advance(Duration::from_millis(20)).await;
        settle().await;
    }
    assert!(!ended.load(Ordering::SeqCst), "1.8 s");
    for _ in 0..60 {
        tokio::time::advance(Duration::from_millis(20)).await;
        settle().await;
    }
    assert!(ended.load(Ordering::SeqCst), "3 s");
}
/// The real two-layer stack of production (`Reconnecting` over `FecTrainer` over a fake
/// transport): the event stream ends for the consumer only after the transport has
/// disconnected, whether the consumer drops the control channel or the event stream (#290).
#[tokio::test(start_paused = true)]
async fn a_supervised_trainer_is_released_only_after_its_disconnect() {
    for drop_control in [true, false] {
        let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
        let fake = Fake::new(clock.clone());
        let inner = FecTrainer::new(Arc::new(fake.clone()), clock.clone());
        let mut link = Reconnecting::new(inner, clock, RideGate::new(true))
            .connect(&DeviceRef("fake".into()), rider())
            .await
            .unwrap();
        settle().await;
        assert_eq!(fake.disconnects.load(Ordering::SeqCst), 0);
        // The disconnect takes a while: the stream must not end before it has finished.
        fake.hold_disconnect.store(true, Ordering::SeqCst);
        let ended = Arc::new(AtomicBool::new(false));
        let waiter = {
            let ended = ended.clone();
            tokio::spawn(async move {
                if drop_control {
                    drop(link.control);
                    while link.events.recv().await.is_some() {}
                } else {
                    crank_devices::release_events(&mut link.events).await;
                }
                ended.store(true, Ordering::SeqCst);
            })
        };
        // in small steps: the release poll sleeps between its checks
        for _ in 0..50 {
            tokio::time::advance(Duration::from_millis(20)).await;
            settle().await;
        }
        assert_eq!(fake.disconnects.load(Ordering::SeqCst), 1);
        assert!(
            !ended.load(Ordering::SeqCst),
            "drop_control={drop_control}: ended while the transport is still disconnecting"
        );
        fake.disconnect_gate.add_permits(1);
        tokio::time::timeout(Duration::from_secs(3), waiter)
            .await
            .expect("the trainer is released")
            .unwrap();
    }
}

/// #304: a shutdown that cancels a reconnect attempt mid-connect (during service discovery or
/// subscribe, the peripheral already connected) disconnects the peripheral before the trainer
/// is released (ADR-0002 §7.9: "released" means disconnected), whatever the disconnect takes.
#[tokio::test(start_paused = true)]
async fn a_shutdown_mid_connect_disconnects_before_the_trainer_is_released() {
    {
        let stage = "mid-setup";
        let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
        let fake = Fake::new(clock.clone());
        let cleanup = ConnectCleanup::new();
        let inner =
            FecTrainer::new(Arc::new(fake.clone()), clock.clone()).with_cleanup(cleanup.clone());
        let mut link = Reconnecting::new(inner, clock, RideGate::new(true))
            .with_cleanup(cleanup)
            .connect(&DeviceRef("fake".into()), rider())
            .await
            .unwrap();
        settle().await;
        // The link drops; the reconnect attempt gets stuck mid-connect.
        *fake.hang_connect.lock().unwrap() = Some(stage);
        fake.sender.send(Err(DeviceError::Disconnected)).unwrap();
        for _ in 0..80 {
            tokio::time::advance(Duration::from_millis(20)).await;
            settle().await;
        }
        assert_eq!(*fake.hung_at.lock().unwrap(), [stage]);
        assert_eq!(fake.disconnects.load(Ordering::SeqCst), 1, "the lost link");
        fake.hold_disconnect.store(true, Ordering::SeqCst);
        let released = Arc::new(AtomicBool::new(false));
        {
            let released = released.clone();
            tokio::spawn(async move {
                drop(link.control);
                while link.events.recv().await.is_some() {}
                released.store(true, Ordering::SeqCst);
            });
        }
        for _ in 0..25 {
            tokio::time::advance(Duration::from_millis(20)).await;
            settle().await;
        }
        assert_eq!(
            fake.disconnects.load(Ordering::SeqCst),
            2,
            "{stage}: the half-open peripheral is disconnected"
        );
        assert!(
            !released.load(Ordering::SeqCst),
            "{stage}: released while the disconnect is still running"
        );
        fake.disconnect_gate.add_permits(1);
        for _ in 0..10 {
            tokio::time::advance(Duration::from_millis(20)).await;
            settle().await;
        }
        assert!(released.load(Ordering::SeqCst), "{stage}");
    }
}
/// #304: a cancelled connect whose disconnect hangs frees the driver's admission after the
/// disconnect timeout, so a later connect is not refused with `AlreadyConnected` for ever.
#[tokio::test(start_paused = true)]
async fn a_hung_disconnect_of_a_cancelled_connect_frees_the_trainer_admission() {
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    let fake = Fake::new(clock.clone());
    fake.hold_disconnect.store(true, Ordering::SeqCst);
    let driver = FecTrainer::new(Arc::new(fake.clone()), clock);
    let dev = DeviceRef("fake".into());
    *fake.hang_connect.lock().unwrap() = Some("mid-setup");
    let attempt = tokio::spawn(driver.connect(&dev, rider()));
    settle().await;
    attempt.abort();
    tokio::time::advance(Duration::from_millis(100)).await;
    settle().await;
    assert_eq!(
        fake.disconnects.load(Ordering::SeqCst),
        1,
        "cleanup started"
    );
    assert_eq!(
        driver.connect(&dev, rider()).await.err(),
        Some(DeviceError::AlreadyConnected),
        "held while the cleanup runs"
    );
    for _ in 0..110 {
        tokio::time::advance(Duration::from_millis(20)).await;
        settle().await;
    }
    driver
        .connect(&dev, rider())
        .await
        .expect("the admission is free after the disconnect timeout");
}

fn capture_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .map(|d| d.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default()
}

#[tokio::test(start_paused = true)]
async fn a_connection_with_a_capture_dir_writes_its_own_readable_capture() {
    use crate::central::fec_trainer;
    enable_trace();
    let dir = tempfile::tempdir().unwrap();
    let captures = CaptureDir::new(dir.path().join("nested"));
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    let mut paths = Vec::new();
    for _ in 0..2 {
        let fake = Fake::new(clock.clone());
        let (trainer, _) = fec_trainer(
            Arc::new(fake),
            clock.clone(),
            ConnectCleanup::new(),
            Some(&captures),
        );
        assert!(trainer.has_capture());
        let link = trainer
            .connect(&DeviceRef("fake".into()), rider())
            .await
            .unwrap();
        settle().await;
        link.control.send(TrainerCommand::Disconnect).await.unwrap();
        tick().await;
        paths = capture_files(captures.path());
    }
    // One file per connection, none overwritten.
    assert_eq!(paths.len(), 2, "{paths:?}");
    for path in paths {
        assert_eq!(path.extension().unwrap(), "fecap");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# elapsed_us direction complete_frame_hex"));
        // The connection's own page-54 request went out and its replay input parses.
        assert!(text.lines().any(|l| l.contains(" tx ")), "{text}");
        #[cfg(feature = "replay")]
        crate::ReplayTrainer::new(&text, clock.clone()).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn a_connection_without_a_capture_dir_has_no_capture_sink() {
    use crate::central::fec_trainer;
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    let (trainer, path) = fec_trainer(
        Arc::new(Fake::new(clock.clone())),
        clock,
        ConnectCleanup::new(),
        None,
    );
    // Nothing is attached to write anywhere, whatever directory it would be.
    assert!(!trainer.has_capture());
    assert_eq!(path, None);
}

#[tokio::test(start_paused = true)]
async fn an_uncreatable_capture_dir_does_not_stop_the_connection() {
    use crate::central::fec_trainer;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a-file");
    std::fs::write(&file, b"").unwrap();
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    let (trainer, path) = fec_trainer(
        Arc::new(Fake::new(clock.clone())),
        clock,
        ConnectCleanup::new(),
        Some(&CaptureDir::new(file.join("sub"))),
    );
    assert_eq!(path, None);
    assert!(
        trainer
            .connect(&DeviceRef("fake".into()), rider())
            .await
            .is_ok()
    );
}

#[test]
fn a_capture_without_frames_is_discarded_and_one_with_frames_kept() {
    let dir = CaptureDir::new(tempfile::tempdir().unwrap().keep());
    let (empty, _capture) = dir.create(MonoTime(0)).unwrap();
    let (used, capture) = dir.create(MonoTime(0)).unwrap();
    capture.record(MonoTime(5), false, &[0xa4]).unwrap();
    CaptureDir::discard_if_empty(&empty);
    CaptureDir::discard_if_empty(&used);
    assert!(!empty.exists());
    assert!(used.exists());
}

/// Collects the message and fields of every event at one level.
struct Logged(tracing::Level, Arc<Mutex<Vec<String>>>);
impl tracing::Subscriber for Logged {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Fields(String);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn std::fmt::Debug) {
                let _ =
                    std::fmt::Write::write_fmt(&mut self.0, format_args!("{}={v:?} ", f.name()));
            }
        }
        if *event.metadata().level() == self.0 {
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            self.1.lock().unwrap().push(fields.0);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test(start_paused = true)]
async fn a_failing_capture_writer_warns_once_and_the_ride_goes_on() {
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let _scoped = tracing::subscriber::set_default(Logged(tracing::Level::WARN, warnings.clone()));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("failing.fecap");
    // An epoch in the future makes every record fail, as a full disk would.
    let capture = Arc::new(Capture::create(&path, MonoTime(u64::MAX)).unwrap());
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    let fake = Fake::new(clock.clone());
    let mut link = FecTrainer::new(Arc::new(fake.clone()), clock)
        .with_capture(capture)
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .unwrap();
    settle().await;
    for watts in [150, 200, 250] {
        link.control
            .send(TrainerCommand::SetMode {
                mode: ControlMode::Erg { target_w: watts },
                seq: CommandSeq(1),
            })
            .await
            .unwrap();
        tick().await;
    }
    // The commands still reached the trainer: the capture is a diagnostic only.
    assert_eq!(fake.writes.lock().unwrap().last().unwrap().1[4], 49);
    let mut events = Vec::new();
    while let Ok(event) = link.events.try_recv() {
        events.push(event);
    }
    assert!(!events.contains(&TrainerEvent::Link(LinkState::Lost)));
    let warned = warnings.lock().unwrap().clone();
    let failures: Vec<_> = warned
        .iter()
        .filter(|w| w.contains("capture write failed"))
        .collect();
    assert_eq!(failures.len(), 1, "{warned:?}");
    assert!(failures[0].contains("failing.fecap"), "{warned:?}");
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
    tick().await;
}

/// A central without an adapter: hands out a fake transport and a capture directory.
#[derive(Clone)]
struct FakePeripherals {
    transport: Arc<dyn FecTransport>,
    capture: Option<CaptureDir>,
}
impl crate::central::Peripherals for FakePeripherals {
    fn open(&self, _: &DeviceRef) -> crate::central::Opened {
        let transport = self.transport.clone();
        Box::pin(async move { Ok((transport, None)) })
    }
    fn capture_dir(&self) -> Option<CaptureDir> {
        self.capture.clone()
    }
}
fn peripheral_trainer(
    transport: Arc<dyn FecTransport>,
    capture: Option<CaptureDir>,
) -> crate::central::PeripheralTrainer<FakePeripherals> {
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    crate::central::PeripheralTrainer {
        peripherals: FakePeripherals { transport, capture },
        clock,
        cleanup: ConnectCleanup::new(),
    }
}

#[tokio::test(start_paused = true)]
async fn the_production_connect_path_captures_into_its_centrals_dir() {
    enable_trace();
    let dir = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    let driver = peripheral_trainer(
        Arc::new(Fake::new(clock)),
        Some(CaptureDir::new(dir.path())),
    );
    let link = driver
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .unwrap();
    settle().await;
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
    tick().await;
    let files = capture_files(dir.path());
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(std::fs::read_to_string(&files[0]).unwrap().contains(" tx "));
}

#[tokio::test(start_paused = true)]
async fn the_production_connect_path_without_a_dir_writes_no_file() {
    enable_trace();
    let dir = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    let driver = peripheral_trainer(Arc::new(Fake::new(clock)), None);
    let link = driver
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .unwrap();
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
    tick().await;
    assert!(capture_files(dir.path()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_connect_that_fails_before_any_frame_leaves_no_capture_file() {
    enable_trace();
    let dir = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = Arc::new(MonotonicClock::default());
    let fake = Fake::new(clock.clone());
    // The fake hands its notification stream out once: a second connect fails at the transport.
    let _used = fake.connect(DeviceRef("fake".into()), clock).await.unwrap();
    let driver = peripheral_trainer(Arc::new(fake), Some(CaptureDir::new(dir.path())));
    let result = driver.connect(&DeviceRef("fake".into()), rider()).await;
    assert!(matches!(result, Err(DeviceError::ConnectFailed(_))));
    assert!(capture_files(dir.path()).is_empty());
}
