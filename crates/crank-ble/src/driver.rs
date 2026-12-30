//! Connection lifecycle and a single paced writer (ADR-0002 §§4.4, 6).
use crate::{
    Capture,
    pacing::{Pacer, request},
    telemetry::receive,
};
use crank_devices::{
    Clock, DeviceError, DeviceInfo, DeviceRef, DriverKind, LinkState, MonoTime, ProtocolErrorKind,
    RiderConfig, TrainerCaps, TrainerCommand, TrainerDriver, TrainerEvent, TrainerLink,
    phase::{self, ConnectPhase},
};
use crank_fec::{ControlPage, Page, decode, encode};
use futures_util::{StreamExt, future::BoxFuture, stream::BoxStream};
use std::{sync::Arc, time::Duration};
use tokio::sync::mpsc;

/// Tokio monotonic clock; clone the same epoch into every driver and engine.
#[derive(Clone)]
pub struct MonotonicClock(tokio::time::Instant);
impl Default for MonotonicClock {
    fn default() -> Self {
        Self(tokio::time::Instant::now())
    }
}
impl Clock for MonotonicClock {
    fn now(&self) -> MonoTime {
        MonoTime(u64::try_from(self.0.elapsed().as_micros()).unwrap_or(u64::MAX))
    }
    fn sleep_until(&self, at: MonoTime) -> BoxFuture<'static, ()> {
        let deadline = self.0 + Duration::from_micros(at.0);
        Box::pin(tokio::time::sleep_until(deadline))
    }
}
/// Timestamped, complete GATT notification payloads, preserving arrival order.
pub type Notifications = BoxStream<'static, Result<(MonoTime, Vec<u8>), DeviceError>>;
/// Injectable FE-C transport; connect must subscribe before returning.
pub trait FecTransport: Send + Sync + 'static {
    /// Connect, discover, subscribe fec2, and read identity.
    fn connect(
        &self,
        dev: DeviceRef,
        clock: Arc<dyn Clock>,
    ) -> BoxFuture<'static, Result<(DeviceInfo, Notifications), DeviceError>>;
    /// Write one complete frame to fec3 with response.
    fn write(&self, bytes: [u8; 13]) -> BoxFuture<'static, Result<(), DeviceError>>;
    /// Release the peripheral.
    fn disconnect(&self) -> BoxFuture<'static, Result<(), DeviceError>>;
}
/// Tracks the cleanups of cancelled connects, so that whoever cancelled one (a reconnect
/// supervisor shutting down) can wait until the peripheral has really been disconnected,
/// bounded, before it reports the link as released (ADR-0002 §7.9: "released" means
/// disconnected). Share one between a driver and the supervisor that cancels its connects.
#[derive(Clone)]
pub struct ConnectCleanup(Arc<tokio::sync::watch::Sender<usize>>);
impl Default for ConnectCleanup {
    fn default() -> Self {
        Self(Arc::new(tokio::sync::watch::channel(0).0))
    }
}
impl ConnectCleanup {
    /// A new, idle tracker.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    pub(crate) fn begin(&self) -> CleanupToken {
        self.0.send_modify(|n| *n += 1);
        CleanupToken(self.0.clone())
    }
    /// Resolves once no cancelled connect is still being cleaned up. Bounded: a cleanup
    /// is itself bounded (2 s), and this gives up shortly after it.
    pub async fn settled(&self) {
        let mut rx = self.0.subscribe();
        let _ = tokio::time::timeout(
            DISCONNECT_TIMEOUT + Duration::from_secs(1),
            rx.wait_for(|n| *n == 0),
        )
        .await;
    }
}
/// One cleanup in flight; ends when dropped.
pub(crate) struct CleanupToken(Arc<tokio::sync::watch::Sender<usize>>);
impl Drop for CleanupToken {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n = n.saturating_sub(1));
    }
}
/// Disconnects a half-open peripheral if setup is cancelled; shared with the HRS driver.
/// Armed before the transport's `connect`, because a cancellation during its
/// `discover_services`/`subscribe` leaves the peripheral connected. The disconnect is
/// bounded, and the admission guard is held until it ends and then freed.
pub(crate) struct ConnectGuard(
    pub(crate) Option<Cleanup>,
    pub(crate) Option<tokio::sync::OwnedMutexGuard<()>>,
    pub(crate) tokio::runtime::Handle,
    pub(crate) Option<CleanupToken>,
);
pub(crate) type Cleanup = Box<dyn FnOnce() -> BoxFuture<'static, Result<(), DeviceError>> + Send>;
impl Drop for ConnectGuard {
    fn drop(&mut self) {
        if let Some(cleanup) = self.0.take() {
            let (guard, token) = (self.1.take(), self.3.take());
            self.2.spawn(async move {
                let (_guard, _token) = (guard, token);
                if let Err(error) = disconnect_bounded(cleanup()).await {
                    tracing::warn!(%error, "cancelled connection cleanup failed");
                }
            });
        }
    }
}
/// FE-C trainer factory. Supply a separate transport for each live connection.
/// Cancelled setup retains admission until peripheral cleanup finishes.
/// Reconnection is a separate wrapper, [`crate::Reconnecting`] (ADR-0002 §6).
pub struct FecTrainer {
    transport: Arc<dyn FecTransport>,
    clock: Arc<dyn Clock>,
    capture: Option<Arc<Capture>>,
    connecting: Arc<tokio::sync::Mutex<()>>,
    cleanup: ConnectCleanup,
}
impl FecTrainer {
    /// Build a driver over btleplug, a test fake, or replay.
    pub fn new(transport: Arc<dyn FecTransport>, clock: Arc<dyn Clock>) -> Self {
        Self {
            transport,
            clock,
            capture: None,
            connecting: Arc::default(),
            cleanup: ConnectCleanup::default(),
        }
    }
    /// Report the cleanups of cancelled connects to `cleanup` (see [`ConnectCleanup`]).
    #[must_use]
    pub fn with_cleanup(mut self, cleanup: ConnectCleanup) -> Self {
        self.cleanup = cleanup;
        self
    }
    /// Whether a capture is attached.
    #[cfg(test)]
    pub(crate) fn has_capture(&self) -> bool {
        self.capture.is_some()
    }
    /// Attach a TRACE capture. Diagnostic failures emit Fault and never stop BLE.
    #[must_use]
    pub fn with_capture(mut self, capture: Arc<Capture>) -> Self {
        self.capture = Some(capture);
        self
    }
}
/// ADR-0002 §6.1.5 (#799): the connect echo, or `none`, at debug, passed on unchanged.
fn logged(event: TrainerEvent) -> TrainerEvent {
    let TrainerEvent::ConnectEcho { echo, samples } = &event else {
        return event;
    };
    if let Some(e) = echo {
        tracing::debug!(control = ?e.control, status = ?e.status, samples = samples.len(), "connect echo");
    } else {
        tracing::debug!(echo = "none", samples = samples.len(), "connect echo");
    }
    event
}

impl TrainerDriver for FecTrainer {
    fn kind(&self) -> DriverKind {
        DriverKind::FeC
    }
    fn connect(
        &self,
        dev: &DeviceRef,
        rider: RiderConfig,
    ) -> BoxFuture<'static, Result<TrainerLink, DeviceError>> {
        let (transport, clock, capture, guard, dev, tracker) = (
            self.transport.clone(),
            self.clock.clone(),
            self.capture.clone(),
            self.connecting.clone(),
            dev.clone(),
            self.cleanup.clone(),
        );
        Box::pin(async move {
            let guard = guard
                .try_lock_owned()
                .map_err(|_| DeviceError::AlreadyConnected)?;
            let config = encode(&ControlPage::UserConfig {
                rider_kg: rider.rider_kg,
                bike_kg: rider.bike_kg,
                wheel_m: rider.wheel_m,
            })
            .map_err(|e| crate::protocol(e, ProtocolErrorKind::Encode))?;
            // Armed before the connect: dropped during its service discovery or subscribe,
            // the peripheral is still connected and must be disconnected.
            let release = transport.clone();
            let mut cleanup = ConnectGuard(
                Some(Box::new(move || release.disconnect())),
                Some(guard),
                tokio::runtime::Handle::current(),
                Some(tracker.begin()),
            );
            let (info, mut notifications) = match transport.connect(dev, clock.clone()).await {
                Ok(connected) => connected,
                Err(error) => {
                    // The transport cleans up after its own failure.
                    cleanup.0 = None;
                    return Err(error);
                }
            };
            phase::report(ConnectPhase::Handshake);
            let (events, receiver) = mpsc::channel(256);
            let (commands, control) = mpsc::channel(64);
            let result = handshake(
                &transport,
                &clock,
                capture.as_ref(),
                &events,
                &mut notifications,
                config,
            )
            .await;
            let (connect_echo, caps) = match result {
                Ok(done) => done,
                Err(error) => {
                    let disconnected = disconnect_bounded(transport.disconnect()).await;
                    cleanup.0 = None;
                    return Err(disconnected.err().map_or(error.clone(), |other| {
                        DeviceError::ConnectFailed(format!("{error}; disconnect failed: {other}"))
                    }));
                }
            };
            emit(&events, logged(connect_echo)).await?;
            emit(&events, TrainerEvent::Link(LinkState::Ready)).await?;
            let guard = cleanup.1.take();
            cleanup.0 = None;
            let writer_transport = transport.clone();
            tokio::spawn(async move {
                let _guard = guard;
                let mut reader = tokio::spawn(read(notifications, events.clone(), capture.clone()));
                let result = tokio::select! {
                    result = run(control, events.clone(), transport.clone(), clock, capture) => result,
                    result = &mut reader => result.map_err(|e| DeviceError::Gatt(e.to_string())),
                };
                if !reader.is_finished() {
                    reader.abort();
                    let _ = reader.await;
                }
                if let Err(error) = result {
                    let _ = emit(&events, TrainerEvent::Fault(error)).await;
                }
                if let Err(error) = disconnect_bounded(writer_transport.disconnect()).await {
                    let _ = emit(&events, TrainerEvent::Fault(error)).await;
                }
                let _ = emit(&events, TrainerEvent::Link(LinkState::Lost)).await;
            });
            Ok(TrainerLink {
                info,
                caps,
                control: commands,
                events: receiver,
                seq: crank_devices::SeqSource::default(),
            })
        })
    }
}
/// The connect sequence after subscribing (ADR-0002 §§4.4, 6.1.1): `Link(Connecting)`, the
/// observe step, page 55 and the page-54 request, then page 54. The `ConnectEcho` to report
/// just before `Ready`, and the trainer's capabilities.
async fn handshake(
    transport: &Arc<dyn FecTransport>,
    clock: &Arc<dyn Clock>,
    capture: Option<&Arc<Capture>>,
    events: &mpsc::Sender<TrainerEvent>,
    notifications: &mut Notifications,
    config: [u8; 13],
) -> Result<(TrainerEvent, TrainerCaps), DeviceError> {
    emit(events, TrainerEvent::Link(LinkState::Connecting)).await?;
    // The observe step goes first: nothing crank writes on this link may overwrite page 71's
    // last-page byte before it is read (ADR-0002 §6.1.1).
    let observed = observe(transport, clock, capture, events, notifications).await?;
    configure(
        transport,
        clock,
        capture,
        events,
        config,
        observed.last_write,
    )
    .await?;
    let caps = capabilities(clock, capture, events, notifications).await?;
    Ok((observed.connect_echo(), caps))
}
/// The handshake's writes are spaced like the writer's 4 Hz ticks (ADR-0002 §4.4).
const WRITE_SPACING_US: u64 = 250_000;
/// After the observe step: page 55 (rider config), then the page-70 request for page 54,
/// each [`WRITE_SPACING_US`] after the write before it (`last_write`, the step's last).
async fn configure(
    transport: &Arc<dyn FecTransport>,
    clock: &Arc<dyn Clock>,
    capture: Option<&Arc<Capture>>,
    events: &mpsc::Sender<TrainerEvent>,
    config: [u8; 13],
    last_write: u64,
) -> Result<(), DeviceError> {
    clock
        .sleep_until(MonoTime(last_write + WRITE_SPACING_US))
        .await;
    write(transport, clock, capture, config, events).await?;
    clock
        .sleep_until(MonoTime(clock.now().0 + WRITE_SPACING_US))
        .await;
    write(transport, clock, capture, request(54)?, events).await
}
/// After [`configure`]: wait up to 2 s for page 54, passing every other frame on as events,
/// except page 71. Nothing after the observe step requests page 71, so a page 71 before
/// `Ready` is a late reply to the step's requests: it describes the trainer before this
/// connect, is reported only through `ConnectEcho`, and a late copy is ignored like an early
/// one (ADR-0002 §6.1.1, #811).
async fn capabilities(
    clock: &Arc<dyn Clock>,
    capture: Option<&Arc<Capture>>,
    events: &mpsc::Sender<TrainerEvent>,
    notifications: &mut Notifications,
) -> Result<TrainerCaps, DeviceError> {
    let deadline = MonoTime(clock.now().0 + 2_000_000);
    loop {
        tokio::select! {
            record = notifications.next() => {
                let (at, bytes) = record.ok_or(DeviceError::Disconnected)??;
                if let Err(error) = record_capture(capture, at, true, &bytes) {
                    events.try_send(TrainerEvent::Fault(error)).map_err(|e| DeviceError::Gatt(e.to_string()))?;
                }
                match decode(&bytes).map(|frame| frame.page) {
                    Ok(Page::Capabilities(p)) => {
                        // 0xFFFF as "unavailable" is tentative pending HIL #44: the NEO reports 200 N
                        // and never sent it (Part A, ADR-0002 §4.2).
                        break Ok(TrainerCaps { erg: p.modes & 2 != 0, sim: p.modes & 4 != 0,
                            resistance: p.modes & 1 != 0, max_resistance_n: (p.max_resistance_n != 0xffff).then_some(p.max_resistance_n), max_target_w: 16383 });
                    }
                    Ok(Page::CommandStatus(p)) => {
                        tracing::debug!(page = p.last_page, sequence = p.sequence, status = p.status,
                            "late connect echo ignored");
                        continue;
                    }
                    _ => {}
                }
                for event in receive(at, &bytes) { events.try_send(event).map_err(|e| DeviceError::Gatt(e.to_string()))?; }
            }
            () = clock.sleep_until(deadline) => break Err(crate::protocol("page 54 timed out", ProtocolErrorKind::UnexpectedPage)),
        }
    }
}
/// `T_echo_wait`: how long the observe step waits for the reply to one page-70 request for
/// page 71 (ADR-0002 §6.1.1). A reply arrives within 0.12 s when it arrives at all (#44
/// Part A, n = 317), so 0.3 s keeps margin.
pub(crate) const ECHO_WAIT_US: u64 = 300_000;
/// The observe step's page-70 requests for page 71, at most (ADR-0002 §6.1.1): a request is
/// lost independently with p ≈ 7.8 %, so three misses in a row have p ≈ 5×10⁻⁴.
pub(crate) const ECHO_REQUESTS: u64 = 3;
/// What the observe step saw: the [`TrainerEvent::ConnectEcho`] it reports, and when it last
/// wrote.
struct Observed {
    echo: Option<crank_devices::TrainerObservation>,
    samples: Vec<crank_devices::TrainerSample>,
    last_write: u64,
}
impl Observed {
    fn connect_echo(&self) -> TrainerEvent {
        TrainerEvent::ConnectEcho {
            echo: self.echo.clone(),
            samples: self.samples.clone(),
        }
    }
}
/// The observe step of the connect sequence (ADR-0002 §6.1.1): request page 71 (a page-70
/// request, `times` = 1) up to [`ECHO_REQUESTS`] times, each waiting [`ECHO_WAIT_US`] for the
/// reply, and collect page 25. It ends when it has the echo and at least one page 25, or
/// [`ECHO_REQUESTS`] × [`ECHO_WAIT_US`] (0.9 s) after its first request, whichever is first.
///
/// The first page-71 reply is the echo and a later one (a copy) is ignored, also one that
/// arrives after the step but before `Ready` (the handshake drops it); page-25 samples
/// are kept for the `ConnectEcho` only, never sent as `Sample`/`Observed` events, since they
/// are not samples of the new epoch. Every other frame is passed on as in the rest of the
/// handshake. The step writes nothing but the requests: no control page and no page 55.
async fn observe(
    transport: &Arc<dyn FecTransport>,
    clock: &Arc<dyn Clock>,
    capture: Option<&Arc<Capture>>,
    events: &mpsc::Sender<TrainerEvent>,
    notifications: &mut Notifications,
) -> Result<Observed, DeviceError> {
    let start = clock.now().0;
    let deadline = start + ECHO_REQUESTS * ECHO_WAIT_US;
    let mut observed = Observed {
        echo: None,
        samples: Vec::new(),
        last_write: start,
    };
    let mut sent = 0;
    loop {
        if observed.echo.is_some() && !observed.samples.is_empty() {
            break;
        }
        let now = clock.now().0;
        if now >= deadline {
            break;
        }
        // Request again only while unanswered, each `T_echo_wait` after the step started.
        let requesting = observed.echo.is_none() && sent < ECHO_REQUESTS;
        if requesting && now >= start + sent * ECHO_WAIT_US {
            write(transport, clock, capture, request(71)?, events).await?;
            observed.last_write = clock.now().0;
            sent += 1;
            continue;
        }
        let wake = if requesting {
            start + sent * ECHO_WAIT_US
        } else {
            deadline
        };
        tokio::select! {
            record = notifications.next() => {
                let (at, bytes) = record.ok_or(DeviceError::Disconnected)??;
                if let Err(error) = record_capture(capture, at, true, &bytes) {
                    events.try_send(TrainerEvent::Fault(error)).map_err(|e| DeviceError::Gatt(e.to_string()))?;
                }
                match decode(&bytes).map(|frame| frame.page) {
                    Ok(Page::CommandStatus(p)) => {
                        if observed.echo.is_none() {
                            tracing::debug!(page = p.last_page, sequence = p.sequence, status = p.status,
                                echo = ?p.echo, "connect echo");
                            observed.echo = Some(crate::telemetry::echo_observation(at, p));
                        }
                    }
                    Ok(Page::Trainer(_)) => {
                        for event in receive(at, &bytes) {
                            if let TrainerEvent::Sample(sample) = event {
                                observed.samples.push(sample);
                            }
                        }
                    }
                    _ => {
                        for event in receive(at, &bytes) {
                            events.try_send(event).map_err(|e| DeviceError::Gatt(e.to_string()))?;
                        }
                    }
                }
            }
            () = clock.sleep_until(MonoTime(wake)) => {}
        }
    }
    if observed.echo.is_none() {
        tracing::debug!(requests = sent, "connect echo: none");
    }
    Ok(observed)
}
/// Longest a transport may take to disconnect before the driver gives up on it and ends its
/// stream anyway: a platform disconnect (btleplug) can hang, and the consumer's end of the
/// stream, which means "released", must not hang with it.
pub(crate) const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// `disconnect`, bounded by [`DISCONNECT_TIMEOUT`].
pub(crate) async fn disconnect_bounded(
    disconnect: BoxFuture<'static, Result<(), DeviceError>>,
) -> Result<(), DeviceError> {
    tokio::time::timeout(DISCONNECT_TIMEOUT, disconnect)
        .await
        .unwrap_or_else(|_| Err(DeviceError::Gatt("disconnect timed out".into())))
}
async fn emit(events: &mpsc::Sender<TrainerEvent>, event: TrainerEvent) -> Result<(), DeviceError> {
    events
        .send(event)
        .await
        .map_err(|_| DeviceError::Disconnected)
}
fn record_capture(
    capture: Option<&Arc<Capture>>,
    at: MonoTime,
    rx: bool,
    bytes: &[u8],
) -> Result<(), DeviceError> {
    if tracing::enabled!(tracing::Level::TRACE)
        && let Some(capture) = capture
    {
        capture.record(at, rx, bytes).map_err(|e| {
            capture.warn_failed(&e);
            DeviceError::Capture(e.to_string())
        })?;
    }
    Ok(())
}
async fn write(
    transport: &Arc<dyn FecTransport>,
    clock: &Arc<dyn Clock>,
    capture: Option<&Arc<Capture>>,
    bytes: [u8; 13],
    events: &mpsc::Sender<TrainerEvent>,
) -> Result<(), DeviceError> {
    if let Err(error) = record_capture(capture, clock.now(), false, &bytes) {
        emit(events, TrainerEvent::Fault(error)).await?;
    }
    transport.write(bytes).await
}
async fn read(
    mut notifications: Notifications,
    events: mpsc::Sender<TrainerEvent>,
    capture: Option<Arc<Capture>>,
) {
    while let Some(record) = notifications.next().await {
        match record {
            Ok((at, bytes)) => {
                if let Err(e) = record_capture(capture.as_ref(), at, true, &bytes) {
                    let _ = emit(&events, TrainerEvent::Fault(e)).await;
                }
                for event in receive(at, &bytes) {
                    if emit(&events, event).await.is_err() {
                        return;
                    }
                }
            }
            Err(error) => {
                let _ = emit(&events, TrainerEvent::Fault(error)).await;
                break;
            }
        }
    }
}
async fn run(
    mut commands: mpsc::Receiver<TrainerCommand>,
    events: mpsc::Sender<TrainerEvent>,
    transport: Arc<dyn FecTransport>,
    clock: Arc<dyn Clock>,
    capture: Option<Arc<Capture>>,
) -> Result<(), DeviceError> {
    let mut pacer = Pacer::default();
    // The sequence of the `SetMode` that set `pacer.mode`: a `Delivered` reports only what
    // was written, so a mode replaced before its last page is never confirmed (#345).
    let mut seq = None;
    let mut tick = 0;
    let start = clock.now().0;
    let mut last_write = start;
    let mut next = start + 250_000;
    loop {
        clock.sleep_until(MonoTime(next)).await;
        let mut now = clock.now().0;
        if now < next {
            // An always-early clock still busy-loops, but yields cooperatively.
            // Such a misbehaving clock is a test or fault condition, not a real clock.
            tokio::task::yield_now().await;
            continue;
        }
        while now.saturating_sub(last_write) < 250_000 {
            clock
                .sleep_until(MonoTime(last_write.saturating_add(250_000)))
                .await;
            now = clock.now().0;
            tokio::task::yield_now().await;
        }
        tick = tick.max(
            now.saturating_sub(start)
                .saturating_div(250_000)
                .saturating_sub(1),
        );
        next += 250_000;
        next = next.max(start.saturating_add((tick + 2).saturating_mul(250_000)));
        for _ in 0..commands.len() {
            let Ok(command) = commands.try_recv() else {
                break;
            };
            match command {
                TrainerCommand::SetMode { mode, seq: next } => match pacer.set(mode, tick) {
                    Ok(()) => seq = Some(next),
                    Err(error) => emit(&events, TrainerEvent::Fault(error)).await?,
                },
                TrainerCommand::SetRider(_) => {
                    emit(
                        &events,
                        TrainerEvent::Fault(crate::protocol(
                            "rider changes require a new connection (#43)",
                            ProtocolErrorKind::UnexpectedPage,
                        )),
                    )
                    .await?;
                }
                TrainerCommand::Disconnect => return Ok(()),
            }
        }
        if commands.is_closed() || events.is_closed() {
            return Ok(());
        }
        if let Some(frame) = pacer.tick(tick)? {
            last_write = clock.now().0;
            write(&transport, &clock, capture.as_ref(), frame, &events).await?;
            // `Delivered { mode, seq }` means every page of the mode is on the trainer: a SIM
            // pair is delivered by its second page, not its first (#250 round 2). Page 70
            // is the data-page request, not a control page.
            if frame[4] != 70
                && pacer.delivered()
                && let (Some(mode), Some(seq)) = (pacer.mode, seq)
            {
                emit(&events, TrainerEvent::Delivered { mode, seq }).await?;
            }
        }
        tick += 1;
    }
}
