//! #832: btleplug 0.13.5 on `CoreBluetooth`, modelled at the [`crate::Handles`] seam as its
//! source behaves, under every sequence that was thought to strand a reconnect: a scan that
//! rediscovers the trainer after a drop, the keeper's retry scan after a ride end, a radio
//! power-off, an empty retrieve while the trainer advertises, and a strap drop beside a
//! connected trainer. Every connect goes through the production [`resolve`] and drivers.
//!
//! The model keeps btleplug's three maps of a peripheral and changes them where its source does:
//! - `internal`: the `CoreBluetooth` thread's entry, holding the sender of one notification
//!   channel (`corebluetooth/internal.rs`). A drop (`on_peripheral_disconnect`) or a power-off
//!   (`on_adapter_powered_off`) removes it; a discovery (`on_discovered_peripheral`) or a
//!   retrieve (`retrieve_peripherals`) creates it only when there is none, with a new channel.
//! - `handles` and `manager`: the adapter task's handles and its `AdapterManager`, the listing
//!   (`corebluetooth/adapter.rs`, `common/adapter_manager.rs`). `DeviceDisconnected` removes the
//!   id from both: `AdapterManager::emit` removes a disconnected peripheral. `DeviceDiscovered`
//!   adds a new handle over the new channel only when the manager does not list the id, else
//!   it drops the channel. `RetrievedPeripherals` gives the handle in `handles`, else a new one
//!   over the new channel, else nothing.
//!
//! A handle is live while `internal` holds the sender of its channel. A connect through a handle
//! that is not live connects and takes writes (they go by UUID) but hears nothing (btleplug#413).
//!
//! #832 assumed that the manager keeps a disconnected id. [`Bt::premise_832`] runs the model that
//! way: the first test's sequence then strands the reconnect, which is what that test detects.
use super::*;
use crate::central::{
    HrPeripherals, Opened, OpenedHr, PeripheralHr, PeripheralTrainer, Peripherals, SharedScan,
    resolve,
};
use crate::{Advertisement, FEC_SERVICE, HRS_SERVICE, HrTransport};
use futures_util::{StreamExt as _, stream::BoxStream};
use std::collections::{HashMap, HashSet};

const NEO: &str = "neo";
const STRAP: &str = "strap";

/// One notification channel of a peripheral: the trainer behind it ([`Fake`]), or the strap's
/// heart-rate notifications.
struct Channel {
    trainer: Arc<Fake>,
    strap: mpsc::UnboundedSender<Notification>,
    strap_rx: Mutex<Option<mpsc::UnboundedReceiver<Notification>>>,
}

/// btleplug's state for the peripherals, as the module docs describe it.
#[derive(Default)]
struct Bt {
    /// The `CoreBluetooth` thread's entries: id → the channel whose sender it holds.
    internal: HashMap<&'static str, usize>,
    /// The adapter task's handles.
    handles: HashMap<&'static str, Arc<Handle>>,
    /// The `AdapterManager`: what `peripherals()` lists.
    manager: HashMap<&'static str, Arc<Handle>>,
    channels: Vec<Arc<Channel>>,
    /// Peripherals with a link up.
    linked: HashSet<&'static str>,
    powered_off: bool,
    /// The next retrieve gives nothing and changes nothing (the radio is resetting).
    refuse_retrieve: bool,
    /// Run the model as #832 assumed btleplug behaves: a disconnect leaves the id listed.
    premise_832: bool,
    retrieves: usize,
}

/// One peripheral handle (btleplug's `Peripheral`): the id and the channel it reads.
struct Handle {
    id: &'static str,
    channel: usize,
    model: Model,
    connects: AtomicUsize,
}

#[derive(Clone)]
struct Model {
    clock: Arc<dyn Clock>,
    bt: Arc<Mutex<Bt>>,
}
impl Model {
    fn new() -> Self {
        Self {
            clock: Arc::new(MonotonicClock::default()),
            bt: Arc::default(),
        }
    }
    fn premise_832(self) -> Self {
        self.bt.lock().unwrap().premise_832 = true;
        self
    }
    fn channel(&self, at: usize) -> Arc<Channel> {
        self.bt.lock().unwrap().channels[at].clone()
    }
    /// The channel `internal` holds the sender of for `id`: where the peripheral's
    /// notifications now go.
    fn current(&self, id: &str) -> Arc<Channel> {
        let at = self.bt.lock().unwrap().internal[id];
        self.channel(at)
    }
    /// The channel the handle `peripherals()` lists for `id` reads.
    fn listed_channel(&self, id: &str) -> Option<usize> {
        self.bt.lock().unwrap().manager.get(id).map(|h| h.channel)
    }
    fn new_channel(&self, bt: &mut Bt) -> usize {
        let (strap, strap_rx) = mpsc::unbounded_channel();
        bt.channels.push(Arc::new(Channel {
            trainer: Fake::new(self.clock.clone()),
            strap,
            strap_rx: Mutex::new(Some(strap_rx)),
        }));
        bt.channels.len() - 1
    }
    fn new_handle(&self, id: &'static str, channel: usize) -> Arc<Handle> {
        Arc::new(Handle {
            id,
            channel,
            model: self.clone(),
            connects: AtomicUsize::new(0),
        })
    }
    /// A scan sees `id` (`didDiscoverPeripheral`): `on_discovered_peripheral`, then the
    /// adapter's `DeviceDiscovered`.
    fn discover(&self, id: &'static str) {
        let mut bt = self.bt.lock().unwrap();
        if bt.powered_off || bt.internal.contains_key(id) {
            return; // nothing seen, or `DeviceUpdated` (names only)
        }
        let channel = self.new_channel(&mut bt);
        bt.internal.insert(id, channel);
        if !bt.manager.contains_key(id) {
            let handle = self.new_handle(id, channel);
            bt.manager.insert(id, handle.clone());
            bt.handles.insert(id, handle);
        } // else the adapter drops the channel's receiver
    }
    /// `retrieve_peripherals([id])`: the thread's half, then `RetrievedPeripherals`.
    fn retrieve(&self, id: &'static str) -> Option<Arc<Handle>> {
        let mut bt = self.bt.lock().unwrap();
        bt.retrieves += 1;
        if bt.powered_off || std::mem::take(&mut bt.refuse_retrieve) {
            return None;
        }
        let fresh = if bt.internal.contains_key(id) {
            None
        } else {
            let channel = self.new_channel(&mut bt);
            bt.internal.insert(id, channel);
            Some(channel)
        };
        let handle = if let Some(handle) = bt.handles.get(id).cloned() {
            handle
        } else if let Some(channel) = fresh {
            let handle = self.new_handle(id, channel);
            bt.handles.insert(id, handle.clone());
            handle
        } else {
            return None;
        };
        bt.manager.entry(id).or_insert_with(|| handle.clone());
        Some(handle)
    }
    /// The link to `id` drops (`didDisconnectPeripheral`): the driver reading the current
    /// channel sees the loss, then `on_peripheral_disconnect` and `DeviceDisconnected`.
    fn lose(&self, id: &'static str) {
        let channel = {
            let mut bt = self.bt.lock().unwrap();
            let Some(at) = bt.internal.remove(id) else {
                return;
            };
            bt.linked.remove(id);
            bt.handles.remove(id);
            if !bt.premise_832 {
                bt.manager.remove(id);
            }
            bt.channels[at].clone()
        };
        let _ = channel.trainer.sender.send(Err(DeviceError::Disconnected));
        let _ = channel.strap.send(Err(DeviceError::Disconnected));
    }
    /// The radio is switched off (`on_adapter_powered_off`): every link drops.
    fn power_off(&self) {
        let ids: Vec<_> = self.bt.lock().unwrap().internal.keys().copied().collect();
        for id in ids {
            self.lose(id);
        }
        self.bt.lock().unwrap().powered_off = true;
    }
    fn power_on(&self) {
        self.bt.lock().unwrap().powered_off = false;
    }
}
impl Advertisements for Model {
    /// A running scan sees both devices every 100 ms while the radio is on, and each sighting
    /// is a `didDiscoverPeripheral` ([`Model::discover`]).
    fn advertisements(&self) -> BoxStream<'static, Advertisement> {
        let model = self.clone();
        let ticks = stream::unfold((), |()| async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Some(((), ()))
        });
        ticks
            .flat_map(move |()| {
                let on = !model.bt.lock().unwrap().powered_off;
                let seen: Vec<_> = [(NEO, FEC_SERVICE), (STRAP, HRS_SERVICE)]
                    .into_iter()
                    .filter(|_| on)
                    .map(|(id, service)| {
                        model.discover(id);
                        Advertisement {
                            device: DeviceRef(id.into()),
                            name: None,
                            services: vec![service],
                        }
                    })
                    .collect();
                stream::iter(seen)
            })
            .boxed()
    }
}
impl crate::Handles for Model {
    type Handle = Arc<Handle>;
    fn listed(
        &self,
        dev: &DeviceRef,
    ) -> BoxFuture<'static, Result<Option<Arc<Handle>>, DeviceError>> {
        let listed = self.bt.lock().unwrap().manager.get(dev.0.as_str()).cloned();
        Box::pin(async move { Ok(listed) })
    }
    fn retrieve(
        &self,
        listed: &Arc<Handle>,
    ) -> BoxFuture<'static, Result<Option<Arc<Handle>>, DeviceError>> {
        let handle = self.retrieve(listed.id);
        Box::pin(async move { Ok(handle) })
    }
}
impl Handle {
    /// The connect's answer: the live channel, `None` for a handle that is not live (it
    /// connects and hears nothing), or the error btleplug gives with no internal entry.
    fn link(&self) -> Result<Option<Arc<Channel>>, DeviceError> {
        self.connects.fetch_add(1, Ordering::SeqCst);
        let mut bt = self.model.bt.lock().unwrap();
        let Some(&at) = bt.internal.get(self.id) else {
            return Err(DeviceError::ConnectFailed(
                "Peripheral no longer available".into(),
            ));
        };
        bt.linked.insert(self.id);
        Ok((at == self.channel).then(|| bt.channels[at].clone()))
    }
    fn live(&self) -> Option<Arc<Channel>> {
        let bt = self.model.bt.lock().unwrap();
        (bt.internal.get(self.id) == Some(&self.channel) && bt.linked.contains(self.id))
            .then(|| bt.channels[self.channel].clone())
    }
    /// The app's disconnect (`cancelPeripheralConnection`): on a link up, the thread's
    /// `on_peripheral_disconnect` and `DeviceDisconnected`. Otherwise it is answered at once and
    /// changes nothing the model keeps.
    fn release(&self) -> Option<Arc<Channel>> {
        let live = self.live();
        if live.is_some() {
            let mut bt = self.model.bt.lock().unwrap();
            bt.internal.remove(self.id);
            bt.linked.remove(self.id);
            bt.handles.remove(self.id);
            if !bt.premise_832 {
                bt.manager.remove(self.id);
            }
        }
        live
    }
}
impl FecTransport for Handle {
    fn connect(
        &self,
        dev: DeviceRef,
        clock: Arc<dyn Clock>,
    ) -> BoxFuture<'static, Result<(DeviceInfo, Notifications), DeviceError>> {
        match self.link() {
            Ok(Some(channel)) => channel.trainer.connect(dev, clock),
            Ok(None) => {
                let silent: Notifications = stream::pending().boxed();
                Box::pin(async move { Ok((DeviceInfo::default(), silent)) })
            }
            Err(error) => Box::pin(async move { Err(error) }),
        }
    }
    fn write(&self, bytes: [u8; 13]) -> BoxFuture<'static, Result<(), DeviceError>> {
        match self.live() {
            Some(channel) => channel.trainer.write(bytes),
            None => Box::pin(async { Ok(()) }),
        }
    }
    fn disconnect(&self) -> BoxFuture<'static, Result<(), DeviceError>> {
        match self.release() {
            Some(channel) => FecTransport::disconnect(&channel.trainer),
            None => Box::pin(async { Ok(()) }),
        }
    }
}
impl HrTransport for Handle {
    fn connect(
        &self,
        _: DeviceRef,
        _: Arc<dyn Clock>,
    ) -> BoxFuture<'static, Result<(DeviceInfo, Notifications), DeviceError>> {
        let notifications: Result<Notifications, DeviceError> = match self.link() {
            Ok(Some(channel)) => {
                let rx = channel.strap_rx.lock().unwrap().take();
                Ok(rx.map_or_else(
                    || stream::pending::<Notification>().boxed(),
                    |rx| {
                        stream::unfold(rx, |mut rx| async move { Some((rx.recv().await?, rx)) })
                            .boxed()
                    },
                ))
            }
            Ok(None) => Ok(stream::pending::<Notification>().boxed()),
            Err(error) => Err(error),
        };
        Box::pin(async move { notifications.map(|n| (DeviceInfo::default(), n)) })
    }
    fn disconnect(&self) -> BoxFuture<'static, Result<(), DeviceError>> {
        self.release();
        Box::pin(async { Ok(()) })
    }
}

/// The production connect path ([`resolve`] over the shared scan) on the modelled central:
/// one instance per process, as `crank-core` holds one `BleCentral`.
#[derive(Clone)]
struct Through(SharedScan<Model>);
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
impl HrPeripherals for Through {
    fn open_hr(&self, dev: &DeviceRef) -> OpenedHr {
        let (source, dev) = (self.0.clone(), dev.clone());
        Box::pin(async move {
            let handle = resolve(&source, &dev, None, crate::RESOLVE_SCAN).await?;
            let transport: Arc<dyn HrTransport> = handle;
            Ok((transport, None))
        })
    }
}

/// The central as the factory builds it: the model and its one shared scan.
struct Central {
    model: Model,
    through: Through,
}
impl Central {
    fn new(model: Model) -> Self {
        let through = Through(SharedScan::new(model.clone()));
        Self { model, through }
    }
    /// A scan of the central's shared scan (the UI's or the keeper's retry scan) that runs
    /// until it has seen `id`.
    async fn scan_until_seen(&self, id: &str) {
        let mut ads = self.through.0.advertisements();
        while let Some(ad) = ads.next().await {
            if ad.device.0 == id {
                return;
            }
        }
    }
    /// The supervised production trainer driver, and its link to the trainer.
    async fn trainer(&self) -> TrainerLink {
        let clock = self.model.clock.clone();
        Reconnecting::new(
            PeripheralTrainer {
                peripherals: self.through.clone(),
                clock: clock.clone(),
                cleanup: ConnectCleanup::new(),
            },
            clock,
            RideGate::new(true),
        )
        .connect(&DeviceRef(NEO.into()), rider())
        .await
        .unwrap()
    }
    /// The supervised production strap driver, and its link to the strap.
    async fn strap(&self) -> HeartRateLink {
        let clock = self.model.clock.clone();
        ReconnectingHr::new(
            PeripheralHr {
                peripherals: self.through.clone(),
                clock: clock.clone(),
                cleanup: ConnectCleanup::new(),
            },
            clock,
            RideGate::new(true),
        )
        .connect(&DeviceRef(STRAP.into()))
        .await
        .unwrap()
    }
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
/// The trainer sends a page 25 on its current channel: true if it reaches the consumer.
async fn trainer_pages_flow(model: &Model, link: &mut TrainerLink) -> bool {
    let channel = model.current(NEO);
    let page = frame([25, 1, 90, 0, 0, 200, 0, 0x30]);
    channel
        .trainer
        .sender
        .send(Ok((model.clock.now(), page)))
        .unwrap();
    settle().await;
    std::iter::from_fn(|| link.events.try_recv().ok())
        .any(|e| matches!(e, TrainerEvent::Sample(s) if s.power_w == Some(200)))
}
/// The strap sends 80 bpm on its current channel: true if it reaches the consumer within a
/// minute (a reconnect may still be under way).
async fn strap_samples_flow(model: &Model, link: &mut HeartRateLink) -> bool {
    tokio::time::timeout(Duration::from_mins(1), async {
        loop {
            let current = model.bt.lock().unwrap().internal.get(STRAP).copied();
            if let Some(at) = current {
                let _ = model
                    .channel(at)
                    .strap
                    .send(Ok((model.clock.now(), vec![0x00, 80])));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            while let Ok(event) = link.events.try_recv() {
                if matches!(event, HrEvent::Sample(s) if s.bpm == Some(80)) {
                    return;
                }
            }
        }
    })
    .await
    .is_ok()
}

/// A scan rediscovers the trainer after the drop, before the reconnect's first attempt (the
/// UI's scan, the keeper's, or the strap's fallback scan): the reconnect connects through the
/// handle that rediscovery built, and the trainer's pages flow.
#[tokio::test(start_paused = true)]
async fn a_scan_that_rediscovers_the_trainer_after_a_drop_leaves_the_reconnect_a_live_handle() {
    let central = Central::new(Model::new());
    let model = &central.model;
    model.discover(NEO);
    let mut link = central.trainer().await;
    until_ready(&mut link).await.expect("first Ready");
    let first = model.listed_channel(NEO).unwrap();

    model.lose(NEO);
    model.discover(NEO);
    let rediscovered = model.listed_channel(NEO).expect("listed again");
    assert_ne!(rediscovered, first);

    let events = until_ready(&mut link).await.expect("Ready after the drop");
    assert!(
        events.contains(&TrainerEvent::Reconnecting { attempt: 1 }),
        "{events:?}"
    );
    assert!(
        !events.contains(&TrainerEvent::Fault(DeviceError::NotFound)),
        "{events:?}"
    );
    assert!(trainer_pages_flow(model, &mut link).await, "pages flow");
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
}

/// #832 as filed, for contrast: if a disconnect left the id listed, the rediscovery's channel
/// would be dropped and every later retrieve would give nothing, so the reconnect would fail
/// `NotFound` for ever. The test above detects that state; btleplug 0.13.5 does not reach it.
#[tokio::test(start_paused = true)]
async fn under_the_832_premise_the_same_sequence_strands_the_reconnect() {
    let central = Central::new(Model::new().premise_832());
    let model = &central.model;
    model.discover(NEO);
    let mut link = central.trainer().await;
    until_ready(&mut link).await.expect("first Ready");

    model.lose(NEO);
    model.discover(NEO);
    let mut events = Vec::new();
    while !events.contains(&TrainerEvent::Reconnecting { attempt: 4 }) {
        events.push(link.events.recv().await.expect("the loop goes on"));
    }
    assert!(
        !events.contains(&TrainerEvent::Link(LinkState::Ready)),
        "{events:?}"
    );
    let faults = events
        .iter()
        .filter(|e| **e == TrainerEvent::Fault(DeviceError::NotFound))
        .count();
    assert_eq!(faults, 3, "{events:?}");
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
}

/// The keeper's sequence outside a ride: the ride ends (the app disconnects the trainer), the
/// keeper's retry scan sees the trainer, and the next connect gets a live handle.
#[tokio::test(start_paused = true)]
async fn after_a_ride_end_the_keeper_scan_then_a_connect_gets_a_live_handle() {
    let central = Central::new(Model::new());
    let model = &central.model;
    model.discover(NEO);
    let mut ride = central.trainer().await;
    until_ready(&mut ride).await.expect("first Ready");
    ride.control.send(TrainerCommand::Disconnect).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while model.bt.lock().unwrap().internal.contains_key(NEO) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the ride end disconnects the trainer");

    central.scan_until_seen(NEO).await;
    let mut next = central.trainer().await;
    until_ready(&mut next).await.expect("Ready");
    assert!(trainer_pages_flow(model, &mut next).await, "pages flow");
    next.control.send(TrainerCommand::Disconnect).await.unwrap();
}

/// A radio power-off drops the trainer and the strap together. While it is off, every attempt
/// fails `NotFound` (nothing listed, the fallback scan sees nothing). Once it is back, each
/// reconnect's own fallback scan rediscovers its device and both links come back live.
#[tokio::test(start_paused = true)]
async fn after_a_radio_power_off_trainer_and_strap_come_back_through_the_fallback_scan() {
    let central = Central::new(Model::new());
    let model = &central.model;
    model.discover(NEO);
    model.discover(STRAP);
    let mut trainer = central.trainer().await;
    until_ready(&mut trainer).await.expect("first Ready");
    let mut strap = central.strap().await;
    assert!(strap_samples_flow(model, &mut strap).await, "strap first");

    model.power_off();
    let mut events = Vec::new();
    while !events.contains(&TrainerEvent::Reconnecting { attempt: 3 }) {
        events.push(trainer.events.recv().await.expect("the loop goes on"));
    }
    assert!(
        events.contains(&TrainerEvent::Fault(DeviceError::NotFound)),
        "{events:?}"
    );

    model.power_on();
    until_ready(&mut trainer).await.expect("trainer Ready");
    assert!(trainer_pages_flow(model, &mut trainer).await, "pages flow");
    assert!(
        strap_samples_flow(model, &mut strap).await,
        "heart rate flows"
    );
    trainer
        .control
        .send(TrainerCommand::Disconnect)
        .await
        .unwrap();
}

/// One retrieve gives nothing while the trainer advertises (the radio resetting): the lookup
/// falls back to its scan, which sees the trainer, and the second lookup of the same attempt
/// gets a live handle.
#[tokio::test(start_paused = true)]
async fn an_empty_retrieve_while_the_trainer_advertises_does_not_strand_the_reconnect() {
    let central = Central::new(Model::new());
    let model = &central.model;
    model.discover(NEO);
    let mut link = central.trainer().await;
    until_ready(&mut link).await.expect("first Ready");

    model.lose(NEO);
    model.discover(NEO);
    model.bt.lock().unwrap().refuse_retrieve = true;
    let events = until_ready(&mut link).await.expect("Ready after the drop");
    assert!(
        !events.contains(&TrainerEvent::Fault(DeviceError::NotFound)),
        "{events:?}"
    );
    assert!(
        events.contains(&TrainerEvent::Reconnecting { attempt: 1 })
            && !events.contains(&TrainerEvent::Reconnecting { attempt: 2 }),
        "{events:?}"
    );
    assert_eq!(
        model.bt.lock().unwrap().retrieves,
        3,
        "the first connect's, then two"
    );
    assert!(trainer_pages_flow(model, &mut link).await, "pages flow");
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
}

/// The strap drops and a scan rediscovers it while the trainer stays connected: the strap
/// reconnects through a live handle and its heart rate flows, and the trainer's link is
/// untouched (nothing cleared the central).
#[tokio::test(start_paused = true)]
async fn a_strap_drop_with_a_rediscovery_reconnects_the_strap_and_leaves_the_trainer_up() {
    let central = Central::new(Model::new());
    let model = &central.model;
    model.discover(NEO);
    model.discover(STRAP);
    let mut trainer = central.trainer().await;
    until_ready(&mut trainer).await.expect("first Ready");
    let mut strap = central.strap().await;
    assert!(strap_samples_flow(model, &mut strap).await, "strap first");
    let first = model.listed_channel(STRAP).unwrap();

    model.lose(STRAP);
    model.discover(STRAP);
    assert!(
        strap_samples_flow(model, &mut strap).await,
        "heart rate flows"
    );
    assert_ne!(model.listed_channel(STRAP), Some(first));
    let trainer_handle = model.bt.lock().unwrap().manager[NEO].clone();
    assert_eq!(trainer_handle.connects.load(Ordering::SeqCst), 1);
    assert!(
        trainer_pages_flow(model, &mut trainer).await,
        "trainer pages"
    );
    trainer
        .control
        .send(TrainerCommand::Disconnect)
        .await
        .unwrap();
}
