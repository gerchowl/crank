//! #817: after a drop the production reconnect goes through a handle the central builds after
//! it, never the one held from before (ADR-0002 §6, btleplug#413). The central here is a worst
//! case at the [`crate::Handles`] seam: it lists the handle held from before the drop for ever,
//! so only the retrieve step reaches a live one. btleplug 0.13.5 itself unlists a dropped
//! peripheral (`btleplug_model.rs` models it as its source behaves). The trainer behind every
//! live handle is the faithful [`Fake`]. Also #799: a successful reconnect is logged once.
use super::*;
use crate::central::{Opened, PeripheralTrainer, Peripherals, SharedScan, resolve};
use futures_util::StreamExt as _;

/// One peripheral handle. A handle whose link has dropped is dead: a connect through it
/// succeeds and its writes go through (they go by UUID), but it never delivers a notification.
struct Handle {
    fake: Arc<Fake>,
    dead: AtomicBool,
    connects: AtomicUsize,
}
impl FecTransport for Handle {
    fn connect(
        &self,
        dev: DeviceRef,
        clock: Arc<dyn Clock>,
    ) -> BoxFuture<'static, Result<(DeviceInfo, Notifications), DeviceError>> {
        self.connects.fetch_add(1, Ordering::SeqCst);
        if self.dead.load(Ordering::SeqCst) {
            let silent: Notifications = stream::pending().boxed();
            return Box::pin(async move { Ok((DeviceInfo::default(), silent)) });
        }
        self.fake.connect(dev, clock)
    }
    fn write(&self, bytes: [u8; 13]) -> BoxFuture<'static, Result<(), DeviceError>> {
        if self.dead.load(Ordering::SeqCst) {
            return Box::pin(async { Ok(()) });
        }
        self.fake.write(bytes)
    }
    fn disconnect(&self) -> BoxFuture<'static, Result<(), DeviceError>> {
        if self.dead.load(Ordering::SeqCst) {
            return Box::pin(async { Ok(()) });
        }
        self.fake.disconnect()
    }
}

#[derive(Default)]
struct State {
    /// Every handle the central built; it lists the first for ever (the worst case: a listing
    /// that kept the handle held from before the drop).
    handles: Vec<Arc<Handle>>,
    /// The handle whose channel is live; none from a drop until a retrieve builds one.
    live: Option<usize>,
    /// Retrieve gives nothing: the host does not give the peripheral again yet.
    absent: bool,
    retrieves: usize,
}
/// The central: one trainer, `neo`, discovered by a scan before the first connect.
#[derive(Clone)]
struct Central {
    clock: Arc<dyn Clock>,
    state: Arc<Mutex<State>>,
}
impl Central {
    fn new(clock: Arc<dyn Clock>) -> Self {
        let central = Self {
            clock,
            state: Arc::default(),
        };
        central.build();
        central
    }
    /// A new handle with a live channel to the trainer.
    fn build(&self) -> usize {
        let mut state = self.state.lock().unwrap();
        state.handles.push(Arc::new(Handle {
            fake: Fake::new(self.clock.clone()),
            dead: AtomicBool::new(false),
            connects: AtomicUsize::new(0),
        }));
        let at = state.handles.len() - 1;
        state.live = Some(at);
        at
    }
    fn handle(&self, at: usize) -> Arc<Handle> {
        self.state.lock().unwrap().handles[at].clone()
    }
    /// The link drops: the live handle's channel dies with it and the driver sees the loss.
    fn drop_link(&self) {
        let at = self.state.lock().unwrap().live.take().expect("a live link");
        let handle = self.handle(at);
        handle.dead.store(true, Ordering::SeqCst);
        handle
            .fake
            .sender
            .send(Err(DeviceError::Disconnected))
            .unwrap();
    }
    fn absent(&self, absent: bool) {
        self.state.lock().unwrap().absent = absent;
    }
}
impl Advertisements for Central {
    /// The trainer is retrieved by its id, so no scan sees it in these tests.
    fn advertisements(&self) -> futures_util::stream::BoxStream<'static, crate::Advertisement> {
        stream::pending().boxed()
    }
}
impl crate::Handles for Central {
    type Handle = Arc<Handle>;
    /// The one trainer's id.
    type Id = &'static str;
    fn listed(
        &self,
        dev: &DeviceRef,
    ) -> BoxFuture<'static, Result<Option<Arc<Handle>>, DeviceError>> {
        let listed = (dev.0 == "neo").then(|| self.handle(0));
        Box::pin(async move { Ok(listed) })
    }
    fn id(_: &Arc<Handle>) -> &'static str {
        "neo"
    }
    fn retrieve(
        &self,
        _id: &&'static str,
    ) -> BoxFuture<'static, Result<Option<Arc<Handle>>, DeviceError>> {
        let live = {
            let mut state = self.state.lock().unwrap();
            state.retrieves += 1;
            if state.absent { None } else { Some(state.live) }
        };
        let handle = live.map(|live| self.handle(live.unwrap_or_else(|| self.build())));
        Box::pin(async move { Ok(handle) })
    }
}
/// The production connect path ([`resolve`] over the shared scan) on the modelled central.
#[derive(Clone)]
struct Through(SharedScan<Central>);
impl Peripherals for Through {
    fn open(&self, dev: &DeviceRef) -> Opened {
        let (source, dev) = (self.0.clone(), dev.clone());
        Box::pin(async move {
            let handle = resolve(&source, &dev, None, crate::RESOLVE_SCAN).await?;
            let transport: Arc<dyn FecTransport> = handle;
            Ok((transport, None))
        })
    }
    fn capture_dir(&self) -> Option<CaptureDir> {
        None
    }
}
/// The supervised production trainer driver over `central`, and its link to `neo`.
async fn ride(central: &Central) -> TrainerLink {
    let driver = Reconnecting::new(
        PeripheralTrainer {
            peripherals: Through(SharedScan::new(central.clone())),
            clock: central.clock.clone(),
            cleanup: ConnectCleanup::new(),
        },
        central.clock.clone(),
        RideGate::new(true),
    );
    driver
        .connect(&DeviceRef("neo".into()), rider())
        .await
        .unwrap()
}
/// The link's events up to and including the next `Link(Ready)`; `None` if a minute passes
/// without one.
async fn until_ready(link: &mut TrainerLink) -> Option<Vec<TrainerEvent>> {
    let mut events = Vec::new();
    tokio::time::timeout(Duration::from_mins(1), async {
        while let Some(event) = link.events.recv().await {
            let ready = event == TrainerEvent::Link(LinkState::Ready);
            events.push(event);
            if ready {
                return;
            }
        }
    })
    .await
    .ok()
    .map(|()| events)
}
fn page25() -> Vec<u8> {
    frame([25, 1, 90, 0, 0, 200, 0, 0x30])
}
/// A page 25 the trainer sends through `handle` reaches the consumer as a sample.
async fn delivers(link: &mut TrainerLink, handle: &Handle) -> bool {
    handle
        .fake
        .sender
        .send(Ok((handle.fake.clock.now(), page25())))
        .unwrap();
    settle().await;
    std::iter::from_fn(|| link.events.try_recv().ok())
        .any(|e| matches!(e, TrainerEvent::Sample(s) if s.power_w == Some(200)))
}

/// A connect through the handle held from before the drop is answered by nothing (page 54
/// timed out on every attempt, as the NEO showed it through the HIL tool, #816). With a central
/// that still lists that handle, the reconnect retrieves the trainer and connects through the new
/// handle: `Ready`, and the trainer's pages reach the consumer again.
#[tokio::test(start_paused = true)]
async fn a_reconnect_after_a_drop_goes_through_a_new_handle_and_pages_flow() {
    let infos = Arc::new(Mutex::new(Vec::new()));
    let _scoped = tracing::subscriber::set_default(Logged(tracing::Level::INFO, infos.clone()));
    let central = Central::new(Arc::new(MonotonicClock::default()));
    let mut link = ride(&central).await;
    until_ready(&mut link).await.expect("first Ready");
    assert!(delivers(&mut link, &central.handle(0)).await);

    central.drop_link();
    let events = until_ready(&mut link).await.expect("Ready after the drop");
    assert!(
        events.contains(&TrainerEvent::Link(LinkState::Lost)),
        "{events:?}"
    );
    assert!(
        events.contains(&TrainerEvent::Reconnecting { attempt: 1 }),
        "{events:?}"
    );
    let renewed = central.state.lock().unwrap().live.expect("a live handle");
    assert_ne!(renewed, 0, "a new handle");
    assert_eq!(central.handle(0).connects.load(Ordering::SeqCst), 1);
    assert!(
        delivers(&mut link, &central.handle(renewed)).await,
        "pages flow"
    );

    // #799: the success is logged once, at INFO, with the attempt and the gap.
    let reconnected: Vec<_> = infos
        .lock()
        .unwrap()
        .iter()
        .filter(|m| m.contains("trainer reconnected"))
        .cloned()
        .collect();
    assert_eq!(reconnected.len(), 1, "{reconnected:?}");
    assert!(reconnected[0].contains("attempt=1 "), "{reconnected:?}");
    assert!(reconnected[0].contains("gap_ms="), "{reconnected:?}");
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
}

/// While the host gives no handle for the trainer, every attempt fails `NotFound` and the loop
/// goes on at the §6 backoff: it never falls back to the handle held before the drop and never
/// gives up. Once the trainer is retrieved again, the reconnect goes through the new handle.
#[tokio::test(start_paused = true)]
async fn while_the_trainer_is_not_retrieved_the_loop_retries_and_never_reuses_the_old_handle() {
    let central = Central::new(Arc::new(MonotonicClock::default()));
    let mut link = ride(&central).await;
    until_ready(&mut link).await.expect("first Ready");
    central.absent(true);
    central.drop_link();
    let mut events = Vec::new();
    while !events.contains(&TrainerEvent::Reconnecting { attempt: 5 }) {
        events.push(link.events.recv().await.expect("the loop goes on"));
    }
    let faults = events
        .iter()
        .filter(|e| **e == TrainerEvent::Fault(DeviceError::NotFound))
        .count();
    assert_eq!(faults, 4, "one NotFound per failed attempt: {events:?}");
    assert!(central.state.lock().unwrap().retrieves >= 5);
    assert_eq!(
        central.handle(0).connects.load(Ordering::SeqCst),
        1,
        "the old handle is never connected through again"
    );

    central.absent(false);
    until_ready(&mut link).await.expect("Ready once retrieved");
    let renewed = central.state.lock().unwrap().live.expect("a live handle");
    assert_ne!(renewed, 0);
    assert!(
        delivers(&mut link, &central.handle(renewed)).await,
        "pages flow"
    );
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
}
