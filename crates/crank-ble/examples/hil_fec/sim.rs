//! Deterministic trainer and rider for the Part B procedure tests (no hardware, paused time).
//!
//! The trainer answers like the NEO in Part A: page 25 every 350 ms, page 16 every 1.35 s,
//! a page-71 reply 100 ms after a page-70 request echoing the last control page. Power
//! follows the applied control with a first-order lag (0.8 s by default): ERG holds the
//! target down to 35 rpm and collapses below it, page 48 and SIM follow cadence (SIM through the road model, at the rider's
//! speed per rpm, [`Road::speed_per_rpm`]). The
//! rider moves cadence towards the last cue at 30 rpm/s; after `Descend` towards [`Pattern`].
//! A scan beside the connection (check 10) reports the trainer and another peripheral in turn.
use crate::{
    frames::{CPS_TAG, Cps, Note, Record, hex, page_of},
    rider::{Cue, Operator, Wire},
};
use crank_fec::{Page, decode};
use futures_util::stream::{BoxStream, StreamExt};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::time::Instant;

const STEP_US: u64 = 50_000;

/// What the simulated rider does.
#[derive(Clone, Copy, Debug)]
pub struct Plan {
    /// Answers the start confirmation.
    pub confirms: bool,
    /// Starts pedalling when cued.
    pub pedals: bool,
    /// Stops pedalling at this capture time, whatever the cue.
    pub stop_at_us: Option<u64>,
    /// The link drops at this capture time.
    pub drop_at_us: Option<u64>,
    /// Writes from this capture time reach the trainer but are never acknowledged.
    pub hang_from_us: Option<u64>,
    /// The trainer sends nothing from this capture time.
    pub silent_from_us: Option<u64>,
    /// The harness panics (once) when it reads telemetry at or after this capture time.
    pub panic_at_us: Option<u64>,
    /// How the rider lowers cadence after the check-9 cue.
    pub descent: Pattern,
    /// ERG holds the target down to this cadence and collapses in proportion below it
    /// (0: never collapses).
    pub erg_floor_rpm: f64,
    /// Instead of the floor: the share of an ERG target held by cadence, straight lines
    /// through `(rpm, share)` points in rising cadence, the end points held beyond them.
    pub erg_curve: Option<&'static [(f64, f64)]>,
    /// The rider already pedals at 90 rpm with this power when the procedure starts, and keeps
    /// it under page 48 and an ERG target of 0 W (0: the rider waits for the start cue).
    pub warm_w: f64,
    /// Time constant of the first-order lag of power behind the applied control, s.
    pub power_tau_s: f64,
    /// Page 25 reports cadence as unavailable (0xFF) from this capture time.
    pub cadence_unavailable_from_us: Option<u64>,
    /// The page-81 serial the trainer answers a request with (`None`: never answers one).
    pub serial: Option<u32>,
    /// The trainer notifies Cycling Power 2A63 once a second (`None`: it does not).
    pub cps: Option<CpsPlan>,
    /// Check 10's scan reports an advertisement every this long, alternately the trainer's and
    /// another peripheral's.
    pub advert_every_us: u64,
    /// Who advertises while the trainer is connected.
    pub advertisers: Advertisers,
    /// The scan stops by itself at this capture time.
    pub scan_ends_at_us: Option<u64>,
    /// The operator's typed answers, each given to the question that accepts it; a question no
    /// answer fits sees closed input.
    pub answers: &'static [&'static str],
    /// The operator answers at this capture time (at once when it has passed).
    pub answer_at_us: u64,
    /// The connect question's answer comes this much later than `answer_at_us`.
    pub connect_answer_after_us: u32,
    /// The rider's gear and how the trainer takes `Free` (by reference, so `Plan` stays small).
    pub road: &'static Road,
}

/// The rider's gear and how the trainer takes `Free` (check 12, ADR-0007 §3).
#[derive(Clone, Copy, Debug)]
pub struct Road {
    /// Road speed per rpm, m/s (`gear(g)`: 0.03 to 0.2, 10 to 65 km/h at 90 rpm). The road model
    /// follows it; ERG and page 48 ignore it.
    pub speed_per_rpm: f64,
    /// At the cue to this cadence the rider shifts to this speed per rpm (a gear shift).
    pub shift_at_cue: Option<(u8, f64)>,
    /// The trainer ignores pages 50 and 51 and keeps what was applied before them: check 12's
    /// non-releasing trainer.
    pub ignores_free: bool,
}

/// The default [`Road`]: 0.09 m/s per rpm (29 km/h at 90 rpm), no shift, a trainer that
/// takes `Free`.
pub const ROAD: Road = Road {
    speed_per_rpm: 0.09,
    shift_at_cue: None,
    ignores_free: false,
};

/// Check 11b's scripted dropout ([`Sim::with_dropout`]): unplugged, the trainer powers off once
/// the rider has stopped and boots when pedalling resumes.
#[derive(Clone, Copy, Debug)]
pub struct Dropout {
    /// The trainer powers off (frames stop, the link drops) this long after the cadence reaches 0
    /// following the stop cue (before it, the scripted rider is not off the pedals for good).
    pub off_after_us: u64,
    /// After the wake cue it advertises again this much later (`None`: it never comes back).
    pub boots_after_us: Option<u64>,
    /// A reconnect's connect, then its discovery, take this long each.
    pub connect_us: u64,
    /// See `connect_us`.
    pub discover_us: u64,
    /// The answer to the confirmation after the reconnect.
    pub confirms_again: bool,
    /// After the reconnect, another unit answers (its page-81 serial differs).
    pub other_trainer: bool,
    /// Check 11d: what the trainer does when the host's Bluetooth goes off ([`Sim`]'s
    /// [`Radio`]); `boots_after_us` is then how long after the radio is back on it advertises.
    pub radio_off: RadioOff,
    /// Check 11d: a page-70 request for page 54 overwrites page 71's last-page byte.
    pub request54_overwrites: bool,
}

/// What the simulated trainer does through a BLE-only drop (check 11d, ADR-0002 §6.1.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioOff {
    /// It keeps its ERG target and FE state `IN_USE`, and page 71 still names it.
    Holds,
    /// It resets its control: page 48 at 0 %, the power-on echo `0x30` `FF FF FF 00`, FE state
    /// `READY`.
    Resets,
    /// It drops the target while page 71 still names our page 49 (a stale echo): page 48 at
    /// 0 %, FE state `IN_USE`.
    Stale,
}

impl Default for Dropout {
    fn default() -> Self {
        Self {
            off_after_us: 8_000_000,
            boots_after_us: Some(4_000_000),
            connect_us: 700_000,
            discover_us: 1_200_000,
            confirms_again: true,
            other_trainer: false,
            radio_off: RadioOff::Holds,
            request54_overwrites: false,
        }
    }
}

/// Who check 10's scan can see while the trainer is connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Advertisers {
    /// The trainer and another peripheral.
    Both,
    /// Only another peripheral: the trainer is silent, or the host does not report it.
    Others,
    /// Nothing at all.
    Nobody,
}

/// How the simulated 2A63 differs from page 25.
#[derive(Clone, Copy, Debug)]
pub struct CpsPlan {
    /// Added to the power page 25 reports.
    pub offset_w: f64,
    /// Where the cumulative crank revolutions start (near 65 535 to cross the wrap).
    pub revs0: u16,
    /// Where the crank event time (1/1024 s) starts (near 65 535 to cross the wrap).
    pub time0: u16,
    /// Notifications without crank data (flags 0).
    pub no_crank: bool,
}

impl Default for CpsPlan {
    fn default() -> Self {
        Self {
            offset_w: 0.0,
            revs0: 0,
            time0: 0,
            no_crank: false,
        }
    }
}

impl Default for Plan {
    fn default() -> Self {
        Self {
            confirms: true,
            pedals: true,
            stop_at_us: None,
            drop_at_us: None,
            hang_from_us: None,
            silent_from_us: None,
            panic_at_us: None,
            descent: Pattern::Steps {
                rpm: 5.0,
                every_us: 10_000_000,
                hold_rpm: 0.0,
            },
            erg_floor_rpm: 35.0,
            erg_curve: None,
            warm_w: 0.0,
            power_tau_s: 0.8,
            cadence_unavailable_from_us: None,
            serial: Some(0x1234_5678),
            cps: Some(CpsPlan::default()),
            advert_every_us: 500_000,
            advertisers: Advertisers::Both,
            scan_ends_at_us: None,
            answers: &["seen", "stuck"],
            answer_at_us: 20_000_000,
            connect_answer_after_us: 0,
            road: &ROAD,
        }
    }
}

/// The rider's cadence goal after the check-9 cue, from 90 rpm.
#[derive(Clone, Copy, Debug)]
pub enum Pattern {
    /// Ignores the cue and holds 90 rpm.
    Hold,
    /// `rpm` lower every `every_us`, not below `hold_rpm`.
    Steps {
        /// Step size.
        rpm: f64,
        /// Step period.
        every_us: u64,
        /// Lowest goal.
        hold_rpm: f64,
    },
    /// Straight lines through `(µs after the cue, rpm)` points, then the last point held.
    Path(&'static [(u64, f64)]),
}

impl Pattern {
    #[allow(clippy::cast_precision_loss)]
    fn goal(self, after_us: u64) -> Option<f64> {
        match self {
            Self::Hold => None,
            Self::Steps {
                rpm,
                every_us,
                hold_rpm,
            } => Some((90.0 - rpm * (after_us / every_us) as f64).max(hold_rpm)),
            Self::Path(points) => {
                let next = points.iter().position(|p| p.0 > after_us);
                Some(match next {
                    Some(0) => points[0].1,
                    None => points.last().map_or(90.0, |p| p.1),
                    Some(i) => {
                        let ((t0, g0), (t1, g1)) = (points[i - 1], points[i]);
                        g0 + (g1 - g0) * (after_us - t0) as f64 / (t1 - t0) as f64
                    }
                })
            }
        }
    }
}

#[derive(Debug)]
enum Applied {
    Resistance(f64),
    Erg(f64),
    Sim,
}

struct State {
    at: u64,
    records: Vec<Record>,
    rx: Vec<Record>,
    applied: Applied,
    grade: f64,
    mass: f64,
    power: f64,
    cadence: f64,
    /// Speed per rpm, m/s: [`Road::speed_per_rpm`] until a shift.
    gear: f64,
    goal: f64,
    descend_from: Option<u64>,
    accumulated: u16,
    events: u8,
    seq: u8,
    last_control: [u8; 13],
    replies: Vec<u64>,
    serial_replies: Vec<u64>,
    cues: Vec<(u64, Cue)>,
    turns: f64,
    crank_event_us: u64,
    cps: Vec<Cps>,
    notes: Vec<Note>,
    /// Every record, cps line and note as the capture file holds it, in the order written.
    lines: Vec<String>,
    linked: bool,
    rebooted: bool,
    stopping: bool,
    still_since: Option<u64>,
    confirmations: u8,
    /// Page 16 and page 25 byte 7 (FE state in bits 4–6): `0x30` in use, `0x20` ready.
    fe_byte: u8,
    /// The handle the central gives for the trainer: bumped when it forgets its handles.
    handle: u32,
    /// The handle the harness connects through.
    held: u32,
    /// The handle whose notification channel died with the last link (`CoreBluetooth`): a link
    /// through it connects and takes writes, but delivers nothing (deviceplug/btleplug#413).
    dead: Option<u32>,
}

impl State {
    /// The link goes down: the held handle's notification channel with it.
    fn unlink(&mut self) {
        (self.linked, self.dead) = (false, Some(self.held));
    }

    /// The link is up and the trainer's frames reach the harness.
    fn delivers(&self) -> bool {
        self.linked && self.dead != Some(self.held)
    }
}

/// The simulator: a [`Wire`] and the rider's [`Operator`] in one.
pub struct Sim {
    plan: Plan,
    start: Instant,
    state: Mutex<State>,
    panicked: std::sync::atomic::AtomicBool,
    dropout: Option<Dropout>,
    /// Capture time from which the trainer is powered (`u64::MAX`: off).
    up_at: Arc<AtomicU64>,
}

fn emit(s: &mut State, at_us: u64, f: [u8; 13]) {
    let r = Record {
        at_us,
        rx: true,
        bytes: f.to_vec(),
    };
    s.lines.push(format!("{at_us} rx {}", hex(&r.bytes)));
    s.records.push(r.clone());
    s.rx.push(r);
}

/// Page 16 at `now` µs and `speed` m/s, with the elapsed time in 0.25 s as the NEO's page 16
/// counts it (so no two updates repeat).
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn page16(now: u64, speed: f64) -> [u8; 13] {
    let mm = ((speed * 1000.0) as u16).to_le_bytes();
    let elapsed = u8::try_from(now / 250_000 % 256).unwrap_or(0);
    checked([
        0xa4, 9, 0x4e, 5, 16, 25, elapsed, 0, mm[0], mm[1], 0xff, 0x30, 0,
    ])
}

/// `curve` (see [`Plan::erg_curve`]) at `rpm`.
fn share(curve: &[(f64, f64)], rpm: f64) -> f64 {
    let next = curve.iter().position(|p| p.0 > rpm);
    match next {
        Some(0) => curve[0].1,
        None => curve.last().map_or(1.0, |p| p.1),
        Some(i) => {
            let ((c0, s0), (c1, s1)) = (curve[i - 1], curve[i]);
            s0 + (s1 - s0) * (rpm - c0) / (c1 - c0)
        }
    }
}

fn checked(mut f: [u8; 13]) -> [u8; 13] {
    f[12] = f[..12].iter().fold(0, |x, v| x ^ v);
    f
}

impl Sim {
    /// A trainer at 0 % with the rider standing by.
    pub fn new(plan: Plan) -> Self {
        Self {
            plan,
            start: Instant::now(),
            state: Mutex::new(State {
                at: 0,
                records: Vec::new(),
                rx: Vec::new(),
                applied: Applied::Resistance(0.0),
                grade: 0.0,
                mass: 85.0,
                power: plan.warm_w,
                cadence: if plan.warm_w > 0.0 { 90.0 } else { 0.0 },
                gear: plan.road.speed_per_rpm,
                goal: if plan.warm_w > 0.0 { 90.0 } else { 0.0 },
                descend_from: None,
                accumulated: 0,
                events: 0,
                seq: 0,
                last_control: [0; 13],
                replies: Vec::new(),
                serial_replies: Vec::new(),
                cues: Vec::new(),
                turns: 0.0,
                crank_event_us: 0,
                cps: Vec::new(),
                notes: Vec::new(),
                lines: Vec::new(),
                linked: true,
                rebooted: false,
                stopping: false,
                still_since: None,
                confirmations: 0,
                fe_byte: 0x30,
                handle: 0,
                held: 0,
                dead: None,
            }),
            panicked: std::sync::atomic::AtomicBool::new(false),
            dropout: None,
            up_at: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Check 11c's cold trainer: no link and no frames until [`Sim::link_up`].
    pub fn cold(plan: Plan) -> Self {
        let sim = Self::new(plan);
        sim.lock().linked = false;
        sim
    }

    /// The cold start's connect: the link is up, and frames flow, from now.
    pub fn link_up(&self) {
        self.advance();
        self.lock().linked = true;
    }

    /// The same simulator with check 11b's dropout scripted.
    pub fn with_dropout(mut self, d: Dropout) -> Self {
        self.dropout = Some(d);
        self
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("sim lock")
    }

    fn elapsed(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_micros()).expect("fits")
    }

    /// Cues given so far.
    pub fn cues(&self) -> Vec<Cue> {
        self.lock().cues.iter().map(|(_, c)| *c).collect()
    }

    /// Capture time of the first `cue`.
    pub fn cue_at(&self, cue: Cue) -> Option<u64> {
        self.lock()
            .cues
            .iter()
            .find(|(_, c)| *c == cue)
            .map(|(at, _)| *at)
    }

    /// Bring the trainer and rider to the present.
    fn advance(&self) {
        let now = self.elapsed();
        let mut s = self.lock();
        while s.at + STEP_US <= now {
            s.at += STEP_US;
            self.step(&mut s);
        }
    }

    /// One 2A63 notification: power as page 25 reports it plus the plan's offset, and the
    /// crank counters (flags 0x20), which start at the plan's values and wrap at 16 bits.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn notify_cps(st: &mut State, c: CpsPlan, now: u64) {
        let revs = c.revs0.wrapping_add(st.turns.floor() as u16);
        let ticks = (st.crank_event_us as f64 * 1024.0 / 1e6).round() as u64;
        let time = c.time0.wrapping_add((ticks % 65_536) as u16);
        let watts = ((st.power + c.offset_w).round() as i16).to_le_bytes();
        let mut bytes = vec![if c.no_crank { 0 } else { 0x20 }, 0, watts[0], watts[1]];
        if !c.no_crank {
            bytes.extend(revs.to_le_bytes());
            bytes.extend(time.to_le_bytes());
        }
        st.lines.push(format!("{CPS_TAG}{now} {}", hex(&bytes)));
        st.cps.push(Cps { at_us: now, bytes });
    }

    /// Check 11b: lights out once the rider has stood still long enough after the stop cue; the
    /// link goes, and the trainer forgets what was applied.
    fn power_off(&self, st: &mut State, now: u64) {
        if let Some(d) = self.dropout
            && self.up_at.load(Ordering::SeqCst) <= now
        {
            st.still_since = if st.stopping && st.cadence < 1.0 {
                st.still_since.or(Some(now))
            } else {
                None
            };
            if st.still_since.is_some_and(|t| now >= t + d.off_after_us) {
                self.up_at.store(u64::MAX, Ordering::SeqCst);
                st.unlink();
                (st.applied, st.still_since) = (Applied::Resistance(0.0), None);
            }
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn step(&self, st: &mut State) {
        let now = st.at;
        let dt = STEP_US as f64 / 1e6;
        // A dropped link delivers nothing more, whatever the trainer does.
        let silent = self.plan.silent_from_us.is_some_and(|x| now >= x)
            || self.plan.drop_at_us.is_some_and(|x| now >= x);
        if self.plan.stop_at_us.is_some_and(|x| now >= x) {
            st.goal = 0.0;
        } else if let Some(goal) = st
            .descend_from
            .and_then(|from| self.plan.descent.goal(now - from))
        {
            st.goal = goal.max(0.0);
        }
        let delta = (st.goal - st.cadence).clamp(-30.0 * dt, 30.0 * dt);
        st.cadence += delta;
        let speed = st.cadence * st.gear;
        let follow = match st.applied {
            Applied::Erg(w) if w <= 0.0 && self.plan.warm_w > 0.0 => self.plan.warm_w,
            Applied::Resistance(_) if self.plan.warm_w > 0.0 => self.plan.warm_w,
            Applied::Erg(w) if self.plan.erg_curve.is_some() => {
                w * self.plan.erg_curve.map_or(1.0, |c| share(c, st.cadence))
            }
            Applied::Erg(w) if self.plan.erg_floor_rpm > 0.0 => {
                w * (st.cadence / self.plan.erg_floor_rpm).min(1.0)
            }
            Applied::Erg(w) => w,
            Applied::Resistance(pct) => st.cadence * (0.5 + pct / 50.0),
            Applied::Sim => {
                speed * st.mass * 9.81 * (st.grade / 100.0 + 0.004) + 0.51 * speed * speed * speed
            }
        };
        st.power += (follow - st.power) * (dt / self.plan.power_tau_s);
        if st.cadence < 1.0 {
            st.power = 0.0;
        }
        let turns = st.turns;
        st.turns += st.cadence / 60.0 * dt;
        if st.turns.floor() > turns.floor() {
            st.crank_event_us = now;
        }
        self.power_off(st, now);
        if silent || !st.delivers() {
            return;
        }
        if let Some(c) = self.plan.cps.filter(|_| now.is_multiple_of(1_000_000)) {
            Self::notify_cps(st, c, now);
        }
        if now.is_multiple_of(350_000) {
            st.events = st.events.wrapping_add(1);
            st.accumulated = st.accumulated.wrapping_add(st.power as u16);
            let watts = st.power.round() as u16;
            let acc = st.accumulated.to_le_bytes();
            let frame = checked([
                0xa4,
                9,
                0x4e,
                5,
                25,
                st.events,
                if self
                    .plan
                    .cadence_unavailable_from_us
                    .is_some_and(|x| now >= x)
                {
                    0xff
                } else {
                    st.cadence.round() as u8
                },
                acc[0],
                acc[1],
                (watts & 0xff) as u8,
                (watts >> 8) as u8,
                st.fe_byte,
                0,
            ]);
            emit(st, now, frame);
        }
        if now.is_multiple_of(1_350_000) {
            let mut f = page16(now, speed);
            f[11] = st.fe_byte;
            emit(st, now, checked(f));
        }
        while st.serial_replies.first().is_some_and(|due| *due <= now) {
            st.serial_replies.remove(0);
            let other = st.rebooted && self.dropout.is_some_and(|d| d.other_trainer);
            let serial = self.plan.serial.unwrap_or(0xffff_ffff) ^ u32::from(other);
            let [a, b, c, d] = serial.to_le_bytes();
            emit(
                st,
                now,
                checked([0xa4, 9, 0x4e, 5, 0x51, 0xff, 0xff, 1, a, b, c, d, 0]),
            );
        }
        while st.replies.first().is_some_and(|due| *due <= now) {
            st.replies.remove(0);
            let last = st.last_control;
            let frame = checked([
                0xa4, 9, 0x4f, 5, 71, last[4], st.seq, 0, last[8], last[9], last[10], last[11], 0,
            ]);
            emit(st, now, frame);
        }
    }
}

impl Wire for Sim {
    fn now_us(&self) -> u64 {
        self.advance();
        self.lock().at
    }
    async fn send(&self, frame: [u8; 13]) -> Option<String> {
        if self.record_tx(frame) {
            std::future::pending::<()>().await;
        }
        self.advance();
        let s = self.lock();
        (self.plan.drop_at_us.is_some_and(|x| s.at >= x) || !s.linked)
            .then(|| "not connected".into())
    }
    fn mark(&self) -> usize {
        self.advance();
        self.lock().rx.len()
    }
    fn since(&self, mark: usize) -> Vec<Record> {
        self.panic_once();
        self.lock().rx[mark..].to_vec()
    }
    fn dropped(&self) -> bool {
        self.panic_once();
        let s = self.lock();
        self.plan.drop_at_us.is_some_and(|x| s.at >= x) || !s.linked
    }
    fn records(&self) -> Vec<Record> {
        self.advance();
        self.lock().records.clone()
    }
    fn cps(&self) -> Vec<Cps> {
        self.advance();
        self.lock().cps.clone()
    }
    fn capture_text(&self) -> String {
        self.advance();
        self.text()
    }
    fn note(&self, tag: &str, bytes: &[u8]) -> Option<String> {
        self.advance();
        let mut s = self.lock();
        let at_us = s.at;
        let before = s.records.len();
        s.lines.push(format!("# {tag} {at_us} {}", hex(bytes)));
        s.notes.push(Note {
            tag: tag.into(),
            at_us,
            bytes: bytes.to_vec(),
            before,
        });
        None
    }
    async fn reconnect(&self) -> Option<String> {
        if self.dropout.is_none() {
            return Some("not scripted".into());
        }
        let held = self.lock().held;
        match crate::session::renewed(self, &held).await {
            Ok(handle) => self.connect_through(handle).await,
            Err(e) => Some(e.to_string()),
        }
    }
    fn adverts(&self) -> BoxStream<'static, bool> {
        let up_at = self.up_at.clone();
        let (plan, start) = (self.plan, self.start);
        let at = move |us: u64| start + Duration::from_micros(us);
        let first = self.elapsed() / plan.advert_every_us + 1;
        futures_util::stream::unfold(first, move |mut k| {
            let up_at = up_at.clone();
            async move {
                if plan.advertisers == Advertisers::Nobody && plan.scan_ends_at_us.is_none() {
                    std::future::pending::<()>().await;
                }
                loop {
                    let due = k * plan.advert_every_us;
                    if let Some(end) = plan.scan_ends_at_us.filter(|end| due >= *end) {
                        tokio::time::sleep_until(at(end)).await;
                        return None;
                    }
                    k += 1;
                    let mine = k % 2 == 0;
                    let powered = up_at.load(Ordering::SeqCst) <= due;
                    let shown = match plan.advertisers {
                        Advertisers::Both => powered || !mine,
                        Advertisers::Others => !mine,
                        Advertisers::Nobody => false,
                    };
                    if shown {
                        tokio::time::sleep_until(at(due)).await;
                        return Some((mine, k));
                    }
                }
            }
        })
        .boxed()
    }
}

/// The central's handles as btleplug 0.13 keeps them on `CoreBluetooth`: the handle stays the same
/// across a drop until the central forgets it.
impl crate::session::Handles for Sim {
    type Handle = u32;
    async fn forget(&self) -> crate::session::Result<()> {
        self.lock().handle += 1;
        Ok(())
    }
    async fn retrieve(&self, _stale: &u32) -> crate::session::Result<u32> {
        Ok(self.lock().handle)
    }
}

impl crate::bluetooth::Radio for Sim {
    /// The host's radio (check 11d): off drops the link and the trainer stops advertising to us,
    /// and it does what [`Dropout::radio_off`] says; on lets it advertise again after
    /// [`Dropout::boots_after_us`] (`None`: never).
    fn power(&self, on: bool) -> Result<(), String> {
        let d = self.dropout.ok_or("no dropout scripted")?;
        self.advance();
        let mut s = self.lock();
        if on {
            let up = d.boots_after_us.map_or(u64::MAX, |b| s.at + b);
            self.up_at.store(up, Ordering::SeqCst);
            return Ok(());
        }
        self.up_at.store(u64::MAX, Ordering::SeqCst);
        s.unlink();
        match d.radio_off {
            RadioOff::Holds => {}
            RadioOff::Resets => {
                (s.applied, s.fe_byte) = (Applied::Resistance(0.0), 0x20);
                s.last_control = checked([0xa4, 9, 0x4f, 5, 0x30, 0, 0, 0, 0xff, 0xff, 0xff, 0, 0]);
            }
            RadioOff::Stale => s.applied = Applied::Resistance(0.0),
        }
        Ok(())
    }
}

impl Sim {
    /// The handle the harness connects through ([`crate::session::Handles`]).
    pub fn held(&self) -> u32 {
        self.lock().held
    }

    /// A reconnect's connect through `handle`, once the trainer advertises again: the connect
    /// (stamped `# link 03`), the discovery, then the link is up with `handle` held. Through the
    /// handle held at the last drop it takes writes and delivers nothing (`CoreBluetooth`).
    pub async fn connect_through(&self, handle: u32) -> Option<String> {
        let Some(d) = self.dropout else {
            return Some("not scripted".into());
        };
        loop {
            let up = self.up_at.load(Ordering::SeqCst);
            if up != u64::MAX && self.now_us() >= up {
                break;
            }
            tokio::time::sleep(Duration::from_micros(STEP_US)).await;
        }
        tokio::time::sleep(Duration::from_micros(d.connect_us)).await;
        self.note(crate::check11::LINK, &[crate::check11::CONNECTED]);
        tokio::time::sleep(Duration::from_micros(d.discover_us)).await;
        self.advance();
        let mut s = self.lock();
        (s.linked, s.rebooted, s.held) = (true, true, handle);
        None
    }

    /// Bring the simulation to the present, and panic once if [`Plan::panic_at_us`] has passed:
    /// the harness reading telemetry or the link then panics.
    fn panic_once(&self) {
        self.advance();
        let now = self.lock().at;
        if self.plan.panic_at_us.is_some_and(|x| now >= x)
            && !self
                .panicked
                .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            panic!("simulated harness panic");
        }
    }

    /// Every tagged comment line so far (what the capture would hold).
    pub fn notes(&self) -> Vec<Note> {
        self.lock().notes.clone()
    }

    /// The capture so far as `hil_fec` writes it: every line in the order it was written.
    pub fn text(&self) -> String {
        self.lock().lines.iter().fold(String::new(), |mut t, l| {
            t.push_str(l);
            t.push('\n');
            t
        })
    }

    /// Record and apply a write; `true` when it will never be acknowledged.
    fn record_tx(&self, frame: [u8; 13]) -> bool {
        self.advance();
        let mut s = self.lock();
        // As `Session::send`: the frame is recorded before the write, a failed one too.
        let at = s.at;
        s.lines.push(format!("{at} tx {}", hex(&frame)));
        s.records.push(Record {
            at_us: at,
            rx: false,
            bytes: frame.to_vec(),
        });
        if self.plan.drop_at_us.is_some_and(|x| s.at >= x) || !s.linked {
            return false;
        }
        match decode(&frame).map(|f| f.page) {
            Ok(Page::TargetPower { watts }) => s.applied = Applied::Erg(f64::from(watts)),
            Ok(Page::BasicResistance { pct }) => {
                s.applied = Applied::Resistance(pct.map_or(0.0, f64::from));
            }
            Ok(Page::Track { .. } | Page::Wind { .. }) if self.plan.road.ignores_free => {}
            Ok(Page::Track { grade_pct, .. }) => {
                s.applied = Applied::Sim;
                s.grade = grade_pct.map_or(0.0, f64::from);
            }
            Ok(Page::Wind { .. }) => s.applied = Applied::Sim,
            Ok(Page::UserConfig {
                rider_kg, bike_kg, ..
            }) => {
                s.mass = f64::from(rider_kg.unwrap_or(75.0) + bike_kg.unwrap_or(10.0));
            }
            Ok(Page::Request { page: 71, .. }) => {
                s.seq = s.seq.wrapping_add(1);
                s.replies.push(at + 100_000);
            }
            Ok(Page::Request { page: 81, .. }) if self.plan.serial.is_some() => {
                s.serial_replies.push(at + 100_000);
            }
            Ok(Page::Request { page: 54, .. })
                if self.dropout.is_some_and(|d| d.request54_overwrites) =>
            {
                s.seq = s.seq.wrapping_add(1);
                s.last_control[4] = 54;
            }
            _ => {}
        }
        if matches!(page_of(&frame), Some(48..=51)) {
            s.seq = s.seq.wrapping_add(1);
            s.last_control = frame;
        }
        self.plan.hang_from_us.is_some_and(|x| at >= x)
    }
}

impl Operator for Sim {
    fn cue(&self, at_us: u64, cue: Cue) {
        let mut s = self.lock();
        s.cues.push((at_us, cue));
        if !self.plan.pedals {
            return;
        }
        match cue {
            Cue::Start | Cue::Steady | Cue::ColdStart => s.goal = s.goal.max(90.0),
            Cue::Cadence(rpm) => {
                (s.goal, s.descend_from) = (f64::from(rpm), None);
                if let Some((_, g)) = self.plan.road.shift_at_cue.filter(|(at, _)| *at == rpm) {
                    s.gear = g;
                }
            }
            Cue::Descend if !matches!(self.plan.descent, Pattern::Hold) => {
                s.descend_from = Some(at_us);
            }
            Cue::Descend
            | Cue::Phone
            | Cue::Unplug
            | Cue::Silent
            | Cue::StayInGear
            | Cue::BluetoothOff(_) => {}
            Cue::Stop | Cue::StopUnconfirmed | Cue::SilentUnconfirmed => {
                (s.goal, s.descend_from) = (0.0, None);
            }
            Cue::LightsOut => (s.goal, s.stopping) = (0.0, true),
            Cue::Wake => {
                (s.goal, s.stopping) = (60.0, false);
                if let Some(boot) = self.dropout.and_then(|d| d.boots_after_us)
                    && self.up_at.load(Ordering::SeqCst) == u64::MAX
                {
                    self.up_at.store(at_us + boot, Ordering::SeqCst);
                }
            }
        }
    }
    async fn confirm(&self, _: &str) -> bool {
        let mut s = self.lock();
        s.confirmations += 1;
        match self.dropout {
            Some(d) if s.confirmations > 1 => d.confirms_again,
            _ => self.plan.confirms,
        }
    }
    async fn ask(&self, _: &str, options: &'static [&'static str]) -> Option<&'static str> {
        let mut at_us = self.plan.answer_at_us;
        if options == crate::check10::CONNECT.options {
            at_us += u64::from(self.plan.connect_answer_after_us);
        }
        tokio::time::sleep_until(self.start + Duration::from_micros(at_us)).await;
        let given = self.plan.answers.iter().find(|a| options.contains(a))?;
        options.iter().copied().find(|o| o == given)
    }
}
