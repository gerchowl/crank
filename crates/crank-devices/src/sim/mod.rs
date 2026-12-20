//! Deterministic simulated trainer and heart-rate strap (ADR-0002 §3, port of the
//! trainer/rider part of `shared/src/sim.ts`, #67).
//!
//! [`SimRig`] owns one seeded rider + trainer model ([`SimCore`]) and hands out a
//! [`SimTrainer`] (`TrainerDriver`) and a [`SimHeart`] (`HeartRateDriver`) over it. A
//! single task advances the model on the injected [`Clock`] in fixed 250 ms ticks and
//! stamps every event with its grid time (`start + k·250 ms`), so the output depends
//! only on the seed, the commands and the fault plan, never on scheduling.
//!
//! Observable behaviour follows the FE-C driver in `crank-ble`: one sample per tick, by
//! default as the NEO interleaves its pages (four page-25 ticks, each a `Sample` with power and
//! cadence plus its page-25 `Observed`, then one page-16 tick with speed and distance only;
//! [`SimTelemetry`], #437), one `Delivered` per mode once all its components are written, a page-71 echo
//! every `T_poll` = 1 s while a controlled mode is active (SIM alternates wind and
//! track), and `SetRider` on a live link is a protocol fault. A lost link follows the
//! sequence of the real stack, `Reconnecting<FecTrainer>` (#206, ADR-0002 §6): `Lost`,
//! then per attempt after [`reconnect_backoff`] a `Reconnecting { attempt }` plus a
//! `Fault` while the outage lasts, then `Connecting`, the connect's observe step
//! (`ConnectEcho`, ADR-0002 §6.1.1), `Ready`, and no control mode (the engine re-issues
//! `SetMode`); commands sent meanwhile are discarded. A [`SimFault::Dropout`] is a power cycle:
//! the trainer comes back in its power-on state, echoing page 48 at 0 % with no page 25 in the
//! step. A [`SimFault::LinkDrop`] drops only the BLE link: the trainer keeps applying its control
//! through the gap and echoes it, with the step's page 25 (or, `stale_echo`, it falls back to its
//! standalone mode while its echo still names the last control page). The strap
//! follows the same sequence through `HrEvent`. A connect while a loss is still in
//! progress fails with `ConnectFailed`, as the real stack's first connect does; losses
//! that overlap in time are one outage (their schedules would otherwise interleave). The
//! rig's epoch is its first connect, so nothing is down at it: a loss at `at: 0` never
//! refuses a connect at that instant, whichever device connects first, and starts with the
//! first tick (`Lost` right after `Ready`).
//! A link attached after the stepping task has idled starts at the present: the idle gap is
//! not replayed to it.
//! Writer tick allocation and keep-alives (#43) are not modelled.
//!
//! **Differs from the real stack:** the sim has no ride gate. `Reconnecting<FecTrainer>`
//! only retries while a ride is active (`RideGate`, #206); the sim reconnects after every
//! outage, as if one always were. Taking a ride-active input is part of the wiring (#208).
//!
//! Known limits: derived metrics, the metric bus, coach hooks and full `RideSim`
//! parity (`simulator.json` beyond the raw power, cadence, speed, HR and RR streams)
//! are covered by #203. Trainer power in ERG is independent of cadence except in the
//! injected [`SimFault::ErgSpiral`]; non-ERG modes use the rider's
//! [`SimRider::free_power_w`] (`Resistance` scales it by `0.5 + pct/100`).
mod core;
mod rng;
pub use self::core::{DT, Drive, HrReading, SimCore, SimRider, Tick};
pub use self::rng::Rng;

use crate::{
    Clock, DeviceError, DeviceInfo, DeviceRef, DriverKind, FeState, HeartRateDriver, HeartRateLink,
    HrEvent, HrSample, LinkState, MonoTime, ObservationSource, ObservedControl, ProtocolErrorKind,
    RiderConfig, TargetLimit, TrainerCaps, TrainerCommand, TrainerDriver, TrainerEvent,
    TrainerLink, TrainerObservation, TrainerSample, TrainerStatus,
    phase::{self, ConnectPhase, Via},
};
use futures_util::future::BoxFuture;
use smallvec::SmallVec;
use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::sync::mpsc;

const TICK_US: u64 = 250_000;
const POLL_TICKS: u64 = 4;
/// [`SimTelemetry::Interleaved`]: tick `k` is a page-16 tick when `k % PAGE_CYCLE_TICKS` is
/// the last of the cycle.
const PAGE_CYCLE_TICKS: u64 = 5;
/// Cadence below which an ERG target spirals (ADR-0002 §7.4 release threshold), rpm.
pub const SPIRAL_ONSET_RPM: f64 = 40.0;
const DIP: Duration = Duration::from_secs(4);

/// One control component the trainer echoes on page 71 (ADR-0002 §4.4.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimComponent {
    /// Page 49.
    Erg,
    /// Page 48.
    Resistance,
    /// Page 50.
    Wind,
    /// Page 51.
    Track,
}
impl SimComponent {
    fn of(c: ObservedControl) -> Option<Self> {
        Some(match c {
            ObservedControl::Erg { .. } => Self::Erg,
            ObservedControl::Resistance { .. } => Self::Resistance,
            ObservedControl::Wind { .. } => Self::Wind,
            ObservedControl::Track { .. } => Self::Track,
            ObservedControl::NotControl(_) => return None,
        })
    }
}

/// How a component's page-71 echo misbehaves inside a fault window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EchoFault {
    /// The echo reports the value applied this long ago.
    Lag(Duration),
    /// The echo repeats the value applied when the window opened.
    Stuck,
    /// No echo is produced for the component.
    Silent,
    /// Control writes for the component are not applied; the echo reports the old value.
    DropWrites,
}

/// Scheduled test fault; times are measured from the rig's first connection. Configured in
/// [`SimConfig::faults`], or a loss started at the present by [`SimRig::inject`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SimFault {
    /// Trainer link lost at `at` for `down`, as by a power cycle: the trainer recovers with no
    /// control mode and its power-on echo (page 48 at 0 %), no page 25 in the observe step.
    Dropout {
        /// Start.
        at: Duration,
        /// Outage length.
        down: Duration,
    },
    /// Only the BLE link is lost at `at` for `down` (HIL check 11d's drop, ADR-0002 §6.1.6): the
    /// trainer keeps applying its control mode through the gap, its observe step echoes it and
    /// carries the reconnect tick's page 25. With `stale_echo` the trainer instead leaves its
    /// control for its standalone mode at the drop while the echo still names the last control
    /// page (FM-STEADY-28). Overlapping it with a [`SimFault::Dropout`] makes one power cycle.
    LinkDrop {
        /// Start.
        at: Duration,
        /// Outage length.
        down: Duration,
        /// The trainer leaves its control at the drop; the echo is stale.
        stale_echo: bool,
    },
    /// Component echo fault in `[from, until)`.
    Echo {
        /// Affected component.
        component: SimComponent,
        /// Behaviour.
        fault: EchoFault,
        /// Window start.
        from: Duration,
        /// Window end.
        until: Duration,
    },
    /// Rider stops pedalling in `[from, until)`: cadence and power go to zero.
    CadenceStall {
        /// Window start.
        from: Duration,
        /// Window end.
        until: Duration,
    },
    /// Cadence is forced to `dip_rpm` for four seconds at `from`. In ERG with a positive
    /// target, a dip below [`SPIRAL_ONSET_RPM`] spirals (constant torque, falling
    /// cadence) until the mode leaves ERG (ADR-0002 §7).
    ErgSpiral {
        /// Dip start.
        from: Duration,
        /// Cadence during the dip.
        dip_rpm: f64,
    },
    /// Heart-rate strap link lost at `at` for `down`.
    HrLoss {
        /// Start.
        at: Duration,
        /// Outage length.
        down: Duration,
    },
}

/// A link loss [`SimRig::inject`] can start: the trainer's ([`SimFault::Dropout`]) or the
/// strap's ([`SimFault::HrLoss`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimLoss {
    /// The trainer link.
    Trainer,
    /// The heart-rate strap link.
    Strap,
}

/// Which FE-C pages the simulated trainer's samples stand for (#437).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SimTelemetry {
    /// As the NEO sends them: in every five ticks, four page-25 samples (power, cadence,
    /// accumulated power, event count, status, target limit) and then one page-16 sample
    /// (speed, distance). The HIL captures of #44 Part A show about 3.8 page-25 frames per
    /// page-16 frame (`docs/hil/captures/latency.fecap`: 916 to 242).
    #[default]
    Interleaved,
    /// Every field in every sample, one per tick: no real trainer does this.
    Combined,
}

/// Simulator configuration.
#[derive(Clone, Debug)]
pub struct SimConfig {
    /// Rider physiology.
    pub rider: SimRider,
    /// Mass used until a trainer connection supplies [`RiderConfig`].
    pub default_rider: RiderConfig,
    /// RNG seed.
    pub seed: u32,
    /// Capabilities advertised on connect.
    pub caps: TrainerCaps,
    /// Faults to inject. Overlapping trainer losses ([`SimFault::Dropout`],
    /// [`SimFault::LinkDrop`]) and overlapping [`SimFault::HrLoss`]es are merged into one outage
    /// when the rig is built.
    pub faults: Vec<SimFault>,
    /// Page layout of the trainer samples.
    pub telemetry: SimTelemetry,
    /// How long a trainer connect takes, phase by phase.
    pub trainer_latency: SimLatency,
    /// How long a strap connect takes, phase by phase.
    pub heart_latency: SimLatency,
}

/// The connect latency of a simulated device (ADR-0002 §5.1.8): a delay per phase on the
/// rig's clock, each reported as it is entered ([`crate::phase`]), a device that never
/// answers, or one that does not advertise. The default connects at once, as the sim always
/// did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SimLatency {
    /// Finding the peripheral: a nonzero delay stands for a scan (`via=scan`), zero for an
    /// adapter lookup.
    pub resolve: Duration,
    /// GATT connect and discovery.
    pub gatt: Duration,
    /// Trainer only, page 55 to the page-54 reply; a strap has no handshake and ignores it.
    pub handshake: Duration,
    /// The device is found, but its GATT connect never answers: the connect never ends.
    pub never_answers: bool,
    /// The device does not advertise (asleep, or held by another central): its connect fails
    /// `NotFound` once `resolve` has passed, and a scan does not list it
    /// ([`SimRig::advertises`]).
    pub not_advertising: bool,
}
impl SimLatency {
    /// Wait out each phase of a connect and report it; never returns when the device never
    /// answers.
    async fn connect(self, clock: &dyn Clock, handshake: bool) -> Result<(), DeviceError> {
        let wait = |d: Duration| {
            let at = MonoTime(clock.now().0 + u64::try_from(d.as_micros()).unwrap_or(u64::MAX));
            (!d.is_zero()).then(|| clock.sleep_until(at))
        };
        if let Some(sleep) = wait(self.resolve) {
            sleep.await;
        }
        if self.not_advertising {
            return Err(DeviceError::NotFound);
        }
        let via = if self.resolve.is_zero() {
            Via::Lookup
        } else {
            Via::Scan
        };
        phase::report(ConnectPhase::Gatt(via));
        if self.never_answers {
            std::future::pending::<()>().await;
        }
        if let Some(sleep) = wait(self.gatt) {
            sleep.await;
        }
        phase::report(ConnectPhase::Identity);
        if handshake {
            phase::report(ConnectPhase::Handshake);
            if let Some(sleep) = wait(self.handshake) {
                sleep.await;
            }
        }
        Ok(())
    }
}
impl Default for SimConfig {
    fn default() -> Self {
        Self {
            rider: SimRider::default(),
            default_rider: RiderConfig {
                rider_kg: 72.0,
                bike_kg: 9.0,
                wheel_m: 2.096,
            },
            seed: 1,
            caps: TrainerCaps {
                erg: true,
                sim: true,
                resistance: true,
                max_resistance_n: Some(1000),
                max_target_w: 16383,
            },
            faults: Vec::new(),
            telemetry: SimTelemetry::default(),
            trainer_latency: SimLatency::default(),
            heart_latency: SimLatency::default(),
        }
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "FE-C reports f32; narrowing is the wire format"
)]
fn to_f32(x: f64) -> f32 {
    x as f32
}
/// Reconnect delay before attempt `attempt` (1-based): 0.5, 1, 2, 4 s, then 5 s
/// (ADR-0002 §6). Mirrors `crank_ble::reconnect::backoff`, which this crate cannot
/// depend on; `crank-ble` tests assert the two agree.
#[must_use]
pub fn reconnect_backoff(attempt: u32) -> Duration {
    Duration::from_millis(match attempt {
        0 | 1 => 500,
        2 => 1_000,
        3 => 2_000,
        4 => 4_000,
        _ => 5_000,
    })
}
/// Times (µs from the rig epoch) of the reconnect attempts after a loss at `at` that
/// lasts `down`, and the time the link is back. The supervisor of #206 waits
/// `reconnect_backoff(n)` before attempt `n`, counted from the previous failed
/// attempt (the sim's connect fails instantly), and the first attempt at or after
/// `at + down` succeeds.
fn outage(at: Duration, down: Duration) -> (Vec<u64>, u64) {
    let (start, end) = (us(at), us(at + down));
    let (mut attempts, mut t) = (Vec::new(), start);
    loop {
        t += us(reconnect_backoff(
            u32::try_from(attempts.len() + 1).unwrap_or(u32::MAX),
        ));
        attempts.push(t);
        if t >= end {
            return (attempts, t);
        }
    }
}
/// Merge outages of one device that overlap: a loss that starts before the previous one has
/// recovered extends it. Without this two schedules would interleave their attempts. A merged
/// trainer outage is a power cycle if either was one.
fn merge_outages(faults: Vec<SimFault>) -> Vec<SimFault> {
    let (mut losses, mut out): (Vec<SimFault>, Vec<SimFault>) =
        faults.into_iter().partition(|f| f.outage().is_some());
    losses.sort_by_key(|f| f.outage().map(|(at, _, _)| at));
    for trainer in [true, false] {
        let mut cur: Option<SimFault> = None;
        for &f in &losses {
            let Some((at, _, of_trainer)) = f.outage() else {
                continue;
            };
            if of_trainer != trainer {
                continue;
            }
            cur = Some(match cur {
                Some(c) if c.overlaps(at) => c.merge(f),
                Some(c) => {
                    out.push(c);
                    f
                }
                None => f,
            });
        }
        out.extend(cur);
    }
    out
}
impl SimFault {
    /// A link loss's start, length and whether it is the trainer's.
    fn outage(&self) -> Option<(Duration, Duration, bool)> {
        match *self {
            Self::Dropout { at, down } | Self::LinkDrop { at, down, .. } => Some((at, down, true)),
            Self::HrLoss { at, down } => Some((at, down, false)),
            _ => None,
        }
    }
    /// A loss starting at `at` begins before this one has recovered.
    fn overlaps(&self, at: Duration) -> bool {
        self.outage()
            .is_some_and(|(a, d, _)| us(at) < outage(a, d).1)
    }
    /// This loss extended by `other`, which starts no earlier.
    fn merge(self, other: Self) -> Self {
        let (Some((at, down, _)), Some((o_at, o_down, _))) = (self.outage(), other.outage()) else {
            return self;
        };
        let down = (at + down).max(o_at + o_down).saturating_sub(at);
        match (self, other) {
            (Self::HrLoss { .. }, _) => Self::HrLoss { at, down },
            (Self::LinkDrop { stale_echo: a, .. }, Self::LinkDrop { stale_echo: b, .. }) => {
                Self::LinkDrop {
                    at,
                    down,
                    stale_echo: a || b,
                }
            }
            _ => Self::Dropout { at, down },
        }
    }
}
/// A page-71 reply with status `Pass` naming `control`.
fn page71(at: MonoTime, control: ObservedControl) -> TrainerObservation {
    TrainerObservation {
        at,
        source: ObservationSource::Page71Echo,
        control: Some(control),
        status: Some(crate::CommandStatus::Pass),
        target_limit: None,
    }
}
fn outage_error() -> DeviceError {
    DeviceError::ConnectFailed("simulated outage".into())
}
fn us(d: Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap_or(u64::MAX)
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct TrainerSide {
    /// Link generation; commands and closes from an older link are ignored.
    generation: u64,
    tx: Option<mpsc::Sender<TrainerEvent>>,
    history: [Vec<(u64, ObservedControl)>; 4],
    active: Option<SimComponent>,
    poll_next: Option<u64>,
    polls: u64,
    pending: Vec<TrainerCommand>,
    was_down: bool,
    acc_power: u32,
    /// Page-25 event counter, wrapping at 256.
    events: u8,
    dip_until: Option<u64>,
    spiral_basis: Option<f64>,
    spiral_done: bool,
    /// The component the trainer applied when its link dropped: what its echo names after a
    /// [`SimFault::LinkDrop`], also a stale one.
    held: Option<SimComponent>,
}
#[derive(Default)]
struct HeartSide {
    generation: u64,
    tx: Option<mpsc::Sender<HrEvent>>,
    rr: SmallVec<[u16; 4]>,
    was_down: bool,
}
struct World {
    cfg: SimConfig,
    core: SimCore,
    start: Option<MonoTime>,
    ticks: u64,
    running: bool,
    next_generation: u64,
    trainer: TrainerSide,
    heart: HeartSide,
}
#[derive(Default)]
struct Out {
    trainer: Vec<TrainerEvent>,
    heart: Vec<HrEvent>,
}

impl World {
    fn new(mut cfg: SimConfig) -> Self {
        cfg.faults = merge_outages(std::mem::take(&mut cfg.faults));
        let d = cfg.default_rider;
        Self {
            core: SimCore::new(
                cfg.rider,
                f64::from(d.rider_kg) + f64::from(d.bike_kg),
                cfg.seed,
            ),
            cfg,
            start: None,
            ticks: 0,
            running: false,
            next_generation: 0,
            trainer: TrainerSide::default(),
            heart: HeartSide::default(),
        }
    }
    /// Microseconds since the rig's first connection (0 before it).
    fn rel(&self, now: MonoTime) -> u64 {
        self.start.map_or(0, |s| now.0.saturating_sub(s.0))
    }
    fn window(&self, rel: u64, pick: impl Fn(&SimFault) -> Option<(u64, u64)>) -> bool {
        self.cfg
            .faults
            .iter()
            .filter_map(pick)
            .any(|(from, until)| (from..until).contains(&rel))
    }
    fn trainer_down(&self, rel: u64) -> bool {
        self.window(rel, |f| match f.outage() {
            Some((at, down, true)) => Some((us(at), outage(at, down).1)),
            _ => None,
        })
    }
    /// The trainer outage that ended in the tick at `rel`, if any.
    fn trainer_back(&self, rel: u64) -> Option<SimFault> {
        self.cfg.faults.iter().copied().find(|f| match f.outage() {
            Some((at, down, true)) => {
                let back = outage(at, down).1;
                back <= rel && rel < back + TICK_US
            }
            _ => false,
        })
    }
    /// `Reconnecting`/failed-attempt pairs due in `(prev, rel]` for the given losses.
    fn reconnects(&self, prev: u64, rel: u64, trainer: bool) -> Vec<(u32, bool)> {
        let mut due = Vec::new();
        for f in &self.cfg.faults {
            let (at, down) = match f.outage() {
                Some((at, down, of_trainer)) if of_trainer == trainer => (at, down),
                _ => continue,
            };
            let (attempts, back) = outage(at, down);
            for (i, t) in attempts.iter().enumerate() {
                if (prev + 1..=rel).contains(t) {
                    due.push((u32::try_from(i + 1).unwrap_or(u32::MAX), *t < back));
                }
            }
        }
        due
    }
    fn hr_down(&self, rel: u64) -> bool {
        self.window(rel, |f| match *f {
            SimFault::HrLoss { at, down } => Some((us(at), outage(at, down).1)),
            _ => None,
        })
    }
    fn echo_fault(&self, c: SimComponent, rel: u64) -> Option<(EchoFault, u64)> {
        self.cfg.faults.iter().find_map(|f| match *f {
            SimFault::Echo {
                component,
                fault,
                from,
                until,
            } if component == c && (us(from)..us(until)).contains(&rel) => Some((fault, us(from))),
            _ => None,
        })
    }
    fn latest(&self, c: SimComponent) -> Option<ObservedControl> {
        self.trainer.history[c as usize].last().map(|(_, v)| *v)
    }
    fn echo_value(&self, c: SimComponent, rel: u64) -> Option<ObservedControl> {
        let at_or_before = |t: u64| {
            self.trainer.history[c as usize]
                .iter()
                .rev()
                .find(|(ts, _)| *ts <= t)
                .map(|(_, v)| *v)
        };
        match self.echo_fault(c, rel) {
            None | Some((EchoFault::DropWrites, _)) => self.latest(c),
            Some((EchoFault::Lag(d), _)) => rel.checked_sub(us(d)).and_then(at_or_before),
            Some((EchoFault::Stuck, from)) => at_or_before(from),
            Some((EchoFault::Silent, _)) => None,
        }
    }
    fn apply(&mut self, cmd: TrainerCommand, rel: u64, out: &mut Out) {
        match cmd {
            TrainerCommand::SetMode { mode, seq } => match mode.grid_key() {
                Err(e) => out.trainer.push(TrainerEvent::Fault(e)),
                Ok(key) => {
                    for control in key {
                        let Some(c) = SimComponent::of(control) else {
                            continue;
                        };
                        let dropped =
                            matches!(self.echo_fault(c, rel), Some((EchoFault::DropWrites, _)));
                        if !dropped {
                            self.trainer.history[c as usize].push((rel, control));
                            self.trainer.active = Some(c);
                        }
                    }
                    // like the driver: `Delivered` once every page of the mode is written,
                    // for this command's sequence only
                    out.trainer.push(TrainerEvent::Delivered { mode, seq });
                    self.trainer
                        .poll_next
                        .get_or_insert(rel / TICK_US + POLL_TICKS);
                }
            },
            TrainerCommand::SetRider(_) => {
                out.trainer.push(TrainerEvent::Fault(DeviceError::Protocol {
                    kind: ProtocolErrorKind::UnexpectedPage,
                    detail: "rider changes require a new connection (#43)".into(),
                }));
            }
            TrainerCommand::Disconnect => {
                // while lost the link already reported `Lost` (ADR-0002 §6)
                if !self.trainer_down(rel) {
                    out.trainer.push(TrainerEvent::Link(LinkState::Lost));
                }
                self.trainer = TrainerSide::default();
            }
        }
    }
    /// Physical drive derived from what the trainer has applied (not from echoes).
    fn drive(&mut self, rel: u64) -> Drive {
        let rider = self.cfg.rider;
        let (mut target_w, mut grade_pct) = (rider.free_power_w, 0.0);
        match self.trainer.active {
            Some(SimComponent::Erg) => {
                if let Some(ObservedControl::Erg { quarter_w }) = self.latest(SimComponent::Erg) {
                    target_w = f64::from(quarter_w) / 4.0;
                }
            }
            Some(SimComponent::Resistance) => {
                if let Some(ObservedControl::Resistance { half_pct }) =
                    self.latest(SimComponent::Resistance)
                {
                    target_w = rider.free_power_w * (0.5 + f64::from(half_pct) / 200.0);
                }
            }
            Some(SimComponent::Wind | SimComponent::Track) => {
                if let Some(ObservedControl::Track {
                    grade_centi_pct, ..
                }) = self.latest(SimComponent::Track)
                {
                    grade_pct = f64::from(grade_centi_pct) / 100.0;
                }
            }
            None => {}
        }
        let erg = self.trainer.active == Some(SimComponent::Erg) && target_w > 0.0;
        let mut cadence_force = None;
        let stalled = self.window(rel, |f| match *f {
            SimFault::CadenceStall { from, until } => Some((us(from), us(until))),
            _ => None,
        });
        if stalled {
            target_w = 0.0;
            cadence_force = Some(0.0);
        }
        // injected dip, then spiral if the ERG torque cannot be turned over
        let dip = self.cfg.faults.iter().find_map(|f| match *f {
            SimFault::ErgSpiral { from, dip_rpm } if rel >= us(from) => Some((us(from), dip_rpm)),
            _ => None,
        });
        if let Some((from, dip_rpm)) = dip {
            let until = *self.trainer.dip_until.get_or_insert(from + us(DIP));
            if rel < until {
                cadence_force = Some(dip_rpm);
            } else if !erg {
                self.trainer.spiral_basis = None;
            } else if self.trainer.spiral_basis.is_none()
                && !self.trainer.spiral_done
                && self.core.cadence() < SPIRAL_ONSET_RPM
            {
                self.trainer.spiral_basis = Some(self.core.cadence().max(1.0));
            }
            if let Some(basis) = self.trainer.spiral_basis {
                if erg {
                    cadence_force = Some(0.0);
                    target_w *= (self.core.cadence() / basis).min(1.0);
                } else {
                    self.trainer.spiral_basis = None;
                    self.trainer.spiral_done = true;
                }
            }
        }
        Drive {
            target_w,
            grade_pct,
            cadence_pref: None,
            cadence_force,
        }
    }
    fn tick(&mut self, k: u64, start: MonoTime, out: &mut Out) {
        let (rel, at) = (k * TICK_US, MonoTime(start.0 + k * TICK_US));
        let down = self.trainer_down(rel);
        // A `LinkDrop` recovery reports its observe step after this tick's sample.
        let mut observe_step = None;
        if self.trainer.tx.is_some() {
            if down && !self.trainer.was_down {
                out.trainer.push(TrainerEvent::Link(LinkState::Lost));
                self.trainer.held = self.trainer.active;
                let stale = self.cfg.faults.iter().any(|f| {
                    matches!(*f, SimFault::LinkDrop { at, down, stale_echo: true }
                        if (us(at)..outage(at, down).1).contains(&rel))
                });
                if stale {
                    // standalone through the gap; the echo still names the last page
                    self.trainer.active = None;
                }
            }
            if down || self.trainer.was_down {
                for (attempt, failed) in self.reconnects(rel.saturating_sub(TICK_US), rel, true) {
                    out.trainer.push(TrainerEvent::Reconnecting { attempt });
                    if failed {
                        out.trainer.push(TrainerEvent::Fault(outage_error()));
                    }
                }
            }
            if !down && self.trainer.was_down {
                out.trainer.push(TrainerEvent::Link(LinkState::Connecting));
                if matches!(self.trainer_back(rel), Some(SimFault::LinkDrop { .. })) {
                    // Only the link dropped: the trainer kept (or, stale, left) its control.
                    let echo = self
                        .trainer
                        .held
                        .and_then(|c| self.latest(c))
                        .map(|control| page71(at, control));
                    observe_step = Some(echo);
                } else {
                    // A power cycle: the trainer is in its power-on state, page 48 at 0 %
                    // (ADR-0002 §6.1.1), and the engine must re-issue SetMode.
                    let (tx, acc, events) = (
                        self.trainer.tx.take(),
                        self.trainer.acc_power,
                        self.trainer.events,
                    );
                    self.trainer = TrainerSide {
                        generation: self.trainer.generation,
                        tx,
                        acc_power: acc,
                        events,
                        ..TrainerSide::default()
                    };
                    out.trainer.push(TrainerEvent::ConnectEcho {
                        echo: Some(page71(at, ObservedControl::Resistance { half_pct: 0 })),
                        samples: Vec::new(),
                    });
                    out.trainer.push(TrainerEvent::Link(LinkState::Ready));
                }
            }
            self.trainer.was_down = down;
            for cmd in std::mem::take(&mut self.trainer.pending) {
                if !down || cmd == TrainerCommand::Disconnect {
                    self.apply(cmd, rel, out);
                }
            }
        }
        let drive = self.drive(rel);
        let tick = self.core.step(drive);
        let target_limit = match (self.trainer.active, drive.cadence_force) {
            (Some(SimComponent::Erg), Some(_)) => TargetLimit::SpeedTooLow,
            (Some(SimComponent::Erg), None) => TargetLimit::AtTarget,
            _ => TargetLimit::Undetermined,
        };
        if let Some(echo) = observe_step {
            // The observe step: this tick's page 25 goes into the `ConnectEcho` only (it is no
            // sample of the new epoch), then `Ready`; a page 16 is passed on after it.
            let mut step = Out::default();
            self.emit_trainer(k, at, &tick, target_limit, &mut step);
            let mut samples = Vec::new();
            let mut rest = Vec::new();
            for e in step.trainer {
                match e {
                    TrainerEvent::Sample(s) if s.event_count.is_some() => samples.push(s),
                    TrainerEvent::Sample(s) => rest.push(TrainerEvent::Sample(s)),
                    _ => {}
                }
            }
            out.trainer
                .push(TrainerEvent::ConnectEcho { echo, samples });
            out.trainer.push(TrainerEvent::Link(LinkState::Ready));
            out.trainer.extend(rest);
        } else if self.trainer.tx.is_some() && !down {
            self.emit_trainer(k, at, &tick, target_limit, out);
        }
        self.emit_heart(rel, at, &tick, out);
    }
    fn emit_trainer(
        &mut self,
        k: u64,
        at: MonoTime,
        tick: &Tick,
        target_limit: TargetLimit,
        out: &mut Out,
    ) {
        let rel = k * TICK_US;
        if let (Some(p), Some(c), Some(s)) = (tick.power_w, tick.cadence_rpm, tick.speed_kmh) {
            let (page25, page16) = match self.cfg.telemetry {
                SimTelemetry::Combined => (true, true),
                SimTelemetry::Interleaved => {
                    let page16 = k % PAGE_CYCLE_TICKS == PAGE_CYCLE_TICKS - 1;
                    (!page16, page16)
                }
            };
            let mut sample = TrainerSample {
                at,
                power_w: None,
                cadence_rpm: None,
                speed_mps: None,
                distance_m: None,
                accumulated_power_w: None,
                event_count: None,
                status: TrainerStatus::default(),
                target_limit: TargetLimit::Undetermined,
                // The simulator emits telemetry only while the rider pedals, so its trainer
                // is always in use. A power-cycled trainer's `READY` belongs to the sim
                // dropout fault plans of the observed resume (#807, ADR-0002 §6.1.3).
                fe_state: Some(FeState::InUse),
            };
            if page16 {
                sample.speed_mps = Some(to_f32(s / 3.6));
                sample.distance_m = Some(to_f32((tick.distance_km * 1000.0) % 256.0));
            }
            if page25 {
                let power = core::saturate_u16(p);
                self.trainer.acc_power =
                    self.trainer.acc_power.wrapping_add(u32::from(power)) & 0xFFFF;
                self.trainer.events = self.trainer.events.wrapping_add(1);
                sample.power_w = Some(power);
                sample.cadence_rpm =
                    Some(u8::try_from(core::saturate_u16(c).min(254)).unwrap_or(u8::MAX));
                sample.accumulated_power_w = Some(self.trainer.acc_power);
                sample.event_count = Some(self.trainer.events);
                sample.target_limit = target_limit;
            }
            out.trainer.push(TrainerEvent::Sample(sample));
            if page25 {
                out.trainer.push(TrainerEvent::Observed(TrainerObservation {
                    at,
                    source: ObservationSource::Page25Flags,
                    control: None,
                    status: None,
                    target_limit: Some(target_limit),
                }));
            }
        }
        if self.trainer.poll_next.is_some_and(|due| k >= due) {
            self.trainer.poll_next = Some(k + POLL_TICKS);
            let order = match self.trainer.active {
                Some(SimComponent::Wind | SimComponent::Track) => {
                    [SimComponent::Wind, SimComponent::Track].to_vec()
                }
                Some(c) => vec![c],
                None => vec![],
            };
            if !order.is_empty() {
                let c = order[usize::try_from(self.trainer.polls).unwrap_or(0) % order.len()];
                self.trainer.polls += 1;
                if let Some(control) = self.echo_value(c, rel) {
                    out.trainer
                        .push(TrainerEvent::Observed(page71(at, control)));
                }
            }
        }
    }
    fn emit_heart(&mut self, rel: u64, at: MonoTime, tick: &Tick, out: &mut Out) {
        if self.heart.tx.is_some() {
            let hr_down = self.hr_down(rel);
            if hr_down && !self.heart.was_down {
                out.heart.push(HrEvent::Link(LinkState::Lost));
                self.heart.rr.clear();
            }
            if hr_down || self.heart.was_down {
                for (attempt, failed) in self.reconnects(rel.saturating_sub(TICK_US), rel, false) {
                    out.heart.push(HrEvent::Reconnecting { attempt });
                    if failed {
                        out.heart.push(HrEvent::Fault(outage_error()));
                    }
                }
            }
            if !hr_down && self.heart.was_down {
                out.heart.push(HrEvent::Link(LinkState::Connecting));
                out.heart.push(HrEvent::Link(LinkState::Ready));
            }
            self.heart.was_down = hr_down;
            if !hr_down {
                self.heart.rr.extend(tick.beats.iter().map(|b| b.1));
                if let Some(HrReading { bpm }) = tick.hr {
                    out.heart.push(HrEvent::Sample(HrSample {
                        at,
                        bpm,
                        rr_ms: std::mem::take(&mut self.heart.rr),
                        contact: Some(bpm.is_some()),
                    }));
                }
            }
        }
    }
}

/// One seeded rider shared by a simulated trainer and a simulated strap.
#[derive(Clone)]
pub struct SimRig {
    world: Arc<Mutex<World>>,
    clock: Arc<dyn Clock>,
}
impl SimRig {
    /// Build a rig; nothing runs until a driver connects.
    #[must_use]
    pub fn new(cfg: SimConfig, clock: Arc<dyn Clock>) -> Self {
        Self {
            world: Arc::new(Mutex::new(World::new(cfg))),
            clock,
        }
    }
    /// Trainer driver over this rig.
    #[must_use]
    pub fn trainer(&self) -> SimTrainer {
        SimTrainer(self.clone())
    }
    /// Heart-rate driver over this rig.
    #[must_use]
    pub fn heart(&self) -> SimHeart {
        SimHeart(self.clone())
    }
    /// Change the connect latency of the trainer (`trainer`) or the strap from the next
    /// connect on: a device that starts or stops advertising.
    pub fn set_latency(&self, trainer: bool, latency: SimLatency) {
        let mut w = lock(&self.world);
        if trainer {
            w.cfg.trainer_latency = latency;
        } else {
            w.cfg.heart_latency = latency;
        }
    }
    /// Whether the trainer (`trainer`) or the strap advertises now.
    #[must_use]
    pub fn advertises(&self, trainer: bool) -> bool {
        let w = lock(&self.world);
        let latency = if trainer {
            w.cfg.trainer_latency
        } else {
            w.cfg.heart_latency
        };
        !latency.not_advertising
    }
    /// Start a loss of `loss` now that lasts `down` (#668): `SimFault::Dropout { at, down }`
    /// or `SimFault::HrLoss { at, down }` with `at` the rig's present time, read and added
    /// to the plan under one lock. From there it is a scheduled fault like any in
    /// [`SimConfig::faults`]: the first tick at or after `at` reports `Lost`, the reconnect
    /// attempts follow [`reconnect_backoff`] and the link is back at the first attempt at or
    /// after `at + down`; a loss that overlaps one of its kind is merged into it. Returns
    /// the fault, or `None` (and adds nothing) before the rig's first connect, which is the
    /// epoch its times are measured from.
    #[must_use]
    pub fn inject(&self, loss: SimLoss, down: Duration) -> Option<SimFault> {
        let mut w = lock(&self.world);
        let start = w.start?;
        let at = Duration::from_micros(self.clock.now().0.saturating_sub(start.0));
        let fault = match loss {
            SimLoss::Trainer => SimFault::Dropout { at, down },
            SimLoss::Strap => SimFault::HrLoss { at, down },
        };
        let mut faults = std::mem::take(&mut w.cfg.faults);
        faults.push(fault);
        w.cfg.faults = merge_outages(faults);
        Some(fault)
    }
    /// Register a side and make sure the stepping task runs. Returns the epoch.
    fn attach(
        &self,
        f: impl FnOnce(&mut World) -> Result<(), DeviceError>,
    ) -> Result<(), DeviceError> {
        let spawn = {
            let mut w = lock(&self.world);
            f(&mut w)?;
            let now = self.clock.now();
            let start = *w.start.get_or_insert(now);
            let spawn = !std::mem::replace(&mut w.running, true);
            if spawn {
                // The stepping task idled while no link was attached: that gap is not
                // live time for the new link, so no stale tick or fault event from it is
                // replayed (#297).
                w.ticks = w.ticks.max(now.0.saturating_sub(start.0) / TICK_US);
            }
            spawn
        };
        if spawn {
            tokio::spawn(run(self.world.clone(), self.clock.clone()));
        }
        Ok(())
    }
}

async fn run(world: Arc<Mutex<World>>, clock: Arc<dyn Clock>) {
    loop {
        let wake = {
            let w = lock(&world);
            let start = w.start.map_or(0, |s| s.0);
            MonoTime(start + (w.ticks + 1) * TICK_US)
        };
        clock.sleep_until(wake).await;
        let now = clock.now();
        let (out, trainer_tx, heart_tx, generations) = {
            let mut w = lock(&world);
            // senders captured first: a Disconnect inside the batch still delivers `Lost`
            let (trainer_tx, heart_tx) = (w.trainer.tx.clone(), w.heart.tx.clone());
            let generations = (w.trainer.generation, w.heart.generation);
            let start = w.start.unwrap_or_default();
            let mut out = Out::default();
            while start.0 + (w.ticks + 1) * TICK_US <= now.0 {
                w.ticks += 1;
                let k = w.ticks;
                w.tick(k, start, &mut out);
            }
            (out, trainer_tx, heart_tx, generations)
        };
        let mut closed = (trainer_tx.is_none(), heart_tx.is_none());
        if let Some(tx) = trainer_tx {
            for e in out.trainer {
                if tx.send(e).await.is_err() {
                    closed.0 = true;
                    break;
                }
            }
        }
        if let Some(tx) = heart_tx {
            for e in out.heart {
                if tx.send(e).await.is_err() {
                    closed.1 = true;
                    break;
                }
            }
        }
        let mut w = lock(&world);
        // a receiver dropped by an older link must not tear down its successor
        if closed.0 && w.trainer.generation == generations.0 {
            w.trainer = TrainerSide::default();
        }
        if closed.1 && w.heart.generation == generations.1 {
            w.heart = HeartSide::default();
        }
        if w.trainer.tx.is_none() && w.heart.tx.is_none() {
            w.running = false;
            return;
        }
    }
}

fn info(model: &str) -> DeviceInfo {
    DeviceInfo {
        name: Some(format!("crank sim {model}")),
        model: Some(model.into()),
        serial: Some("0".into()),
        firmware: Some(env!("CARGO_PKG_VERSION").into()),
    }
}

/// Simulated FE-C-like trainer. One live link at a time.
pub struct SimTrainer(SimRig);
impl TrainerDriver for SimTrainer {
    fn kind(&self) -> DriverKind {
        DriverKind::Sim
    }
    fn connect(
        &self,
        _dev: &DeviceRef,
        rider: RiderConfig,
    ) -> BoxFuture<'static, Result<TrainerLink, DeviceError>> {
        let rig = self.0.clone();
        Box::pin(async move {
            let latency = lock(&rig.world).cfg.trainer_latency;
            latency.connect(rig.clock.as_ref(), true).await?;
            let (events, receiver) = mpsc::channel(256);
            let (commands, mut control) = mpsc::channel(64);
            let caps = lock(&rig.world).cfg.caps.clone();
            let mut generation = 0;
            for s in [LinkState::Connecting, LinkState::Ready] {
                events
                    .try_send(TrainerEvent::Link(s))
                    .map_err(|e| DeviceError::Gatt(e.to_string()))?;
            }
            let now = rig.clock.now();
            rig.attach(|w| {
                if w.trainer.tx.as_ref().is_some_and(|tx| !tx.is_closed()) {
                    return Err(DeviceError::AlreadyConnected);
                }
                if w.rel(now) > 0 && w.trainer_down(w.rel(now)) {
                    return Err(outage_error());
                }
                w.core
                    .set_mass_kg(f64::from(rider.rider_kg) + f64::from(rider.bike_kg));
                w.next_generation += 1;
                generation = w.next_generation;
                w.trainer = TrainerSide {
                    generation,
                    tx: Some(events),
                    ..TrainerSide::default()
                };
                Ok(())
            })?;
            let world = rig.world.clone();
            tokio::spawn(async move {
                // Only this link's generation may feed the trainer: after a newer
                // connect, a late command or the drop of this sender is stale.
                let push = |cmd| {
                    let mut w = lock(&world);
                    if w.trainer.generation == generation {
                        w.trainer.pending.push(cmd);
                    }
                };
                while let Some(cmd) = control.recv().await {
                    push(cmd);
                }
                push(TrainerCommand::Disconnect);
            });
            Ok(TrainerLink {
                info: info("trainer"),
                caps,
                control: commands,
                events: receiver,
                seq: crate::SeqSource::default(),
            })
        })
    }
}

/// Simulated heart-rate strap. One live link at a time.
pub struct SimHeart(SimRig);
impl HeartRateDriver for SimHeart {
    fn connect(&self, _dev: &DeviceRef) -> BoxFuture<'static, Result<HeartRateLink, DeviceError>> {
        let rig = self.0.clone();
        Box::pin(async move {
            let latency = lock(&rig.world).cfg.heart_latency;
            latency.connect(rig.clock.as_ref(), false).await?;
            let (events, receiver) = mpsc::channel(256);
            for s in [LinkState::Connecting, LinkState::Ready] {
                events
                    .try_send(HrEvent::Link(s))
                    .map_err(|e| DeviceError::Gatt(e.to_string()))?;
            }
            let now = rig.clock.now();
            rig.attach(|w| {
                if w.heart.tx.as_ref().is_some_and(|tx| !tx.is_closed()) {
                    return Err(DeviceError::AlreadyConnected);
                }
                if w.rel(now) > 0 && w.hr_down(w.rel(now)) {
                    return Err(outage_error());
                }
                w.next_generation += 1;
                w.heart = HeartSide {
                    generation: w.next_generation,
                    tx: Some(events),
                    ..HeartSide::default()
                };
                Ok(())
            })?;
            Ok(HeartRateLink {
                info: info("heart"),
                events: receiver,
            })
        })
    }
}
