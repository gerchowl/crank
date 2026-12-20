//! The engine's side of the observed resume after a trainer loss (ADR-0002 §6.1, #807): the
//! silence hold (§6.1.4), the observe window (§6.1.1) and the decision it ends with, judged by
//! the shared predicate [`crate::erg::resume::evaluate`] (§6.1.2).
//!
//! `Observe` is the state of one loss, from the loss to its decision:
//!
//! * **Hold** (silence path): 8 ticks without page 25 on a `Ready` link while the last command
//!   is `Erg { w > 0 }`. The engine keeps that command and sends no `SetMode` until samples
//!   return (the window opens) or `release_after_s` after the last page 25 (the hold expires:
//!   the fallback, with the §7.4 release if it is on).
//! * **Away**: the trainer is gone and nothing waits on it: a lost link until its `Ready`
//!   (with the connect's `ConnectEcho`), or a silence without a hold until samples return.
//! * **Window**: no `SetMode` while it is open; it ends with the observed resume, or the
//!   fallback at once on a failed clause, or at [`T_OBSERVE_TICKS`] without a decision.
//!
//! The decision is a [`TrainerResume`]: the `trainer resume` log line (§6.1.5), and the value
//! the record metric `resume` and `RideStatus.trainerResume` (#808) are to be built from
//! (`Engine::last_resume`).
use crate::erg::resume::{self, Input, Reading, Reason};
use crate::ticks::LOSS_TICKS;
use crank_devices::{MonoTime, ObservationSource, TrainerObservation, TrainerSample};

/// `T_observe`: an open window without a decision falls back after this many ticks (2 s,
/// `LOSS_TICKS`; ADR-0002 §6.1.1).
pub const T_OBSERVE_TICKS: u64 = LOSS_TICKS as u64;

/// `T_gap_max`, µs: P0 fails on a longer gap (the last page 25 before the loss to the first one
/// of the new epoch; ADR-0002 §6.1.2). **Provisional until HIL check 11d (#806) measures it**
/// (§6.1.6: the largest gap confirmed together with every smaller one). 5 s is the second of
/// 11d's gaps, chosen on the safe side: a shorter bound only sends more reconnects down today's
/// path. The engine part (#807) is held from merging until 11d sets this value.
pub const T_GAP_MAX_US: u64 = 5_000_000;

/// How a loss began (§6.1.5 `cause`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// The link was lost (`Link(Lost)` or another transition away from `Ready`).
    Disconnect,
    /// 8 ticks without page 25 on a `Ready` link.
    Silence,
}
impl Cause {
    /// The §6.1.5 name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disconnect => "disconnect",
            Self::Silence => "silence",
        }
    }
}

/// What a loss ended in (§6.1.5 `path`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Path {
    /// The observed resume: `Erg { T_echo }`, no soft start (§6.1.2).
    Observed,
    /// The fallback: today's `Erg { 0 }` and soft start (§6.1.3).
    SoftStart,
}
impl Path {
    /// The §6.1.5 name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Observed => "observed",
            Self::SoftStart => "soft_start",
        }
    }
}

/// The decision a trainer loss ended with: the fields of the `trainer resume` log line
/// (ADR-0002 §6.1.5), kept for the record metric `resume` and `RideStatus.trainerResume`
/// (#808).
#[derive(Clone, Debug, PartialEq)]
pub struct TrainerResume {
    /// The session tick of the decision.
    pub tick: u64,
    /// How the loss began.
    pub cause: Cause,
    /// The gap, µs: the last page 25 before the loss to the first page 25 of the new epoch;
    /// `None` when either is unknown (a decision before the first sample of the epoch).
    pub gap_us: Option<u64>,
    /// Observed resume or fallback.
    pub path: Path,
    /// The first failed clause; `None` on the observed resume.
    pub reason: Option<Reason>,
    /// The echoed ERG target, W; `None` without an ERG echo.
    pub echo_w: Option<f64>,
    /// The page-25 samples the decision was judged on.
    pub samples: usize,
    /// Their mean power, W; `None` without a power value.
    pub mean_power_w: Option<f64>,
    /// Their lowest cadence, rpm (no cadence counts as 0); `None` without a sample.
    pub min_cadence_rpm: Option<u8>,
}
impl TrainerResume {
    /// Emit the `trainer resume` line (info).
    pub(crate) fn log(&self) {
        tracing::info!(
            cause = self.cause.as_str(),
            gap_ms = self.gap_us.map(|g| g / 1000),
            path = self.path.as_str(),
            reason = self.reason.map(Reason::as_str),
            echo_w = self.echo_w,
            samples = self.samples,
            mean_power_w = self.mean_power_w,
            min_cadence_rpm = self.min_cadence_rpm,
            "trainer resume"
        );
    }
}

/// What the engine knew at the loss.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Loss {
    /// P0's state part at the loss: an ERG block current, the last mode sent `Erg { w > 0 }`,
    /// no §7.4 release, no rider pause.
    pub(crate) eligible: bool,
    /// The last page 25 before the loss.
    pub(crate) last_page25: Option<MonoTime>,
    /// P1's set, quarter-watts: every ERG target sent no earlier than the last delivered one.
    pub(crate) targets: Vec<u16>,
    /// The decision is already made, whatever the return shows (a hold that expired, a silence
    /// on a command that was no ERG target).
    pub(crate) decided: Option<Reason>,
}

/// The connect's observe step, as `TrainerEvent::ConnectEcho` reports it (§6.1.1).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ConnectEcho {
    pub(crate) echo: Option<TrainerObservation>,
    pub(crate) samples: Vec<TrainerSample>,
}

/// The state of one trainer loss (see the module docs).
#[derive(Clone, Debug, Default)]
pub(crate) enum Observe {
    /// No loss is being decided.
    #[default]
    Idle,
    /// The silence hold: the last command is kept until tick `until`.
    Hold { loss: Loss, until: u64 },
    /// The trainer is gone: a lost link (with its connect echo once reported), or a silence
    /// already decided.
    Away {
        loss: Loss,
        cause: Cause,
        connect: Option<ConnectEcho>,
    },
    /// The observe window, open since tick `opened`.
    Window {
        loss: Loss,
        cause: Cause,
        opened: u64,
        echo: Option<TrainerObservation>,
        readings: Vec<Reading>,
    },
}

/// What the engine does on a tick, after [`Observe::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    /// Control as usual.
    Control,
    /// Send no `SetMode` (the hold or an open window).
    Quiet,
    /// The fallback now: the epoch reset of a link transition, then control as usual.
    Fallback,
    /// The silence hold expired: the fallback, with the §7.4 release when it is on.
    HoldExpired,
    /// The observed resume at this target, quarter-watts.
    Resume(u16),
}

/// The facts of one tick that the window reads.
pub(crate) struct TickFacts<'a> {
    /// The session tick.
    pub(crate) tick: u64,
    /// P0's state part now: an ERG block current, no §7.4 release, no rider pause.
    pub(crate) eligible_now: bool,
    /// This tick's page-16 and page-25 reports of the current epoch, in arrival order.
    pub(crate) readings: &'a [Reading],
    /// This tick's page-71 replies, in order.
    pub(crate) echoes: &'a [TrainerObservation],
    /// `ErgTuning::reengage_rpm`.
    pub(crate) reengage_rpm: u8,
}

fn first_page25(readings: &[Reading]) -> Option<MonoTime> {
    readings.iter().find(|r| r.page25).map(|r| r.at)
}

fn gap_us(loss: &Loss, readings: &[Reading]) -> Option<u64> {
    let (from, to) = (loss.last_page25?, first_page25(readings)?);
    Some(to.0.saturating_sub(from.0))
}

impl Observe {
    /// Whether a loss is being decided.
    pub(crate) fn idle(&self) -> bool {
        matches!(self, Self::Idle)
    }
    /// Whether the engine keeps the ride paused for the trainer regardless of cadence: the
    /// hold or an open window (the ride resumes only after the decision, §6 step 3).
    pub(crate) fn deciding(&self) -> bool {
        matches!(self, Self::Hold { .. } | Self::Window { .. })
    }
    /// The loss being decided, if any.
    fn loss(&self) -> Option<&Loss> {
        match self {
            Self::Idle => None,
            Self::Hold { loss, .. } | Self::Away { loss, .. } | Self::Window { loss, .. } => {
                Some(loss)
            }
        }
    }
    /// A link transition away from `Ready` was applied: the trainer is away. `loss` is taken
    /// (the facts as they stand before the transition) only when no loss is being decided:
    /// a second transition within one loss keeps the first loss's facts (P0 is "at the loss").
    pub(crate) fn link_away(&mut self, loss: Loss) {
        let loss = self.loss().cloned().unwrap_or(loss);
        *self = Self::Away {
            loss,
            cause: Cause::Disconnect,
            connect: None,
        };
    }
    /// The connect's observe step was reported (just before its `Ready`).
    pub(crate) fn connect_echo(&mut self, echo: ConnectEcho) {
        if let Self::Away { connect, .. } = self {
            *connect = Some(echo);
        }
    }
    /// A `Ready` was applied at tick `k`: the disconnect path decides whether a window opens
    /// (§6.1.1). It opens only when P0's state part and P1 hold and the connect samples are
    /// not empty and all pass P2 and P3; otherwise the fallback is decided at once, and the
    /// `Ready` tick sends today's `Erg { 0 }`. `None` while nothing is decided now.
    pub(crate) fn ready(
        &mut self,
        k: u64,
        eligible_now: bool,
        reengage_rpm: u8,
    ) -> Option<TrainerResume> {
        if !matches!(self, Self::Away { .. }) {
            return None;
        }
        let Self::Away {
            loss,
            cause,
            connect,
        } = std::mem::take(self)
        else {
            return None;
        };
        let connect = connect.unwrap_or(ConnectEcho {
            echo: None,
            samples: Vec::new(),
        });
        let gate: Vec<Reading> = connect.samples.iter().map(Reading::from).collect();
        let clauses = loss.decided.map_or_else(
            || {
                // P0's state part and P1 alone: no reading is judged yet.
                resume::evaluate(&Input {
                    eligible: loss.eligible && eligible_now,
                    gap_us: 0,
                    gap_max_us: None,
                    echo: connect.echo.as_ref(),
                    targets_quarter_w: &loss.targets,
                    readings: &[],
                    reengage_rpm,
                })
            },
            Err,
        );
        let reason = match clauses {
            Err(Reason::TooFewSamples) if gate.is_empty() => Reason::TooFewSamples,
            Err(Reason::TooFewSamples) => match resume::pedalling(&gate, reengage_rpm) {
                Ok(()) => {
                    *self = Self::Window {
                        loss,
                        cause,
                        opened: k,
                        echo: connect.echo,
                        readings: Vec::new(),
                    };
                    return None;
                }
                Err(r) => r,
            },
            Err(r) => r,
            // Unreachable: without readings the predicate never decides.
            Ok(_) => Reason::TooFewSamples,
        };
        Some(decision(
            k,
            cause,
            None,
            Err(reason),
            connect.echo.as_ref(),
            &gate,
        ))
    }
    /// The silence tick (`LOSS_TICKS` without page 25) at tick `k` with the link `Ready`. With
    /// `held` (the last command is `Erg { w > 0 }`) and `until` after `k` the hold begins;
    /// otherwise the silence is today's: the trainer is away and the return is the fallback.
    /// `true` when the hold began (the engine then keeps its command).
    pub(crate) fn silence(&mut self, k: u64, until: u64, held: bool, loss: Loss) -> bool {
        if !self.idle() {
            return false;
        }
        if held && until > k {
            *self = Self::Hold { loss, until };
            return true;
        }
        let decided = Some(if held {
            Reason::HoldExpired
        } else {
            Reason::NotEligible
        });
        *self = Self::Away {
            loss: Loss { decided, ..loss },
            cause: Cause::Silence,
            connect: None,
        };
        false
    }
    /// A tick of the silence hold (ADR-0002 §6.1.4).
    fn hold(&mut self, loss: Loss, until: u64, f: &TickFacts<'_>) -> (Gate, Option<TrainerResume>) {
        if !f.eligible_now {
            // A rider pause or a block change during the hold: never hold the command
            // against them. The fallback now; the return is logged when it comes.
            *self = Self::Away {
                loss: Loss {
                    decided: Some(Reason::NotEligible),
                    ..loss
                },
                cause: Cause::Silence,
                connect: None,
            };
            (Gate::Fallback, None)
        } else if first_page25(f.readings).is_some() {
            *self = Self::Window {
                loss,
                cause: Cause::Silence,
                opened: f.tick,
                echo: None,
                readings: Vec::new(),
            };
            self.step(f)
        } else if f.tick >= until {
            *self = Self::Away {
                loss: Loss {
                    decided: Some(Reason::HoldExpired),
                    ..loss
                },
                cause: Cause::Silence,
                connect: None,
            };
            (Gate::HoldExpired, None)
        } else {
            *self = Self::Hold { loss, until };
            (Gate::Quiet, None)
        }
    }
    /// A tick after a silence decided at the silence tick (or when its hold ended).
    fn silence_away(
        &mut self,
        loss: Loss,
        connect: Option<ConnectEcho>,
        f: &TickFacts<'_>,
    ) -> (Gate, Option<TrainerResume>) {
        // A silence decided at the silence tick (or when its hold ended): the engine
        // already runs today's path; the return is only logged.
        if first_page25(f.readings).is_some() {
            let reason = loss.decided.unwrap_or(Reason::NotEligible);
            let gap = gap_us(&loss, f.readings);
            let page25: Vec<Reading> = f.readings.iter().filter(|r| r.page25).copied().collect();
            let d = decision(f.tick, Cause::Silence, gap, Err(reason), None, &page25);
            (Gate::Control, Some(d))
        } else {
            *self = Self::Away {
                loss,
                cause: Cause::Silence,
                connect,
            };
            (Gate::Control, None)
        }
    }
    /// Tick `k`, before control: what the engine does, and the decision if one was made.
    pub(crate) fn step(&mut self, f: &TickFacts<'_>) -> (Gate, Option<TrainerResume>) {
        match std::mem::take(self) {
            Self::Idle => (Gate::Control, None),
            Self::Hold { loss, until } => self.hold(loss, until, f),
            Self::Away {
                loss,
                cause: Cause::Silence,
                connect,
            } => self.silence_away(loss, connect, f),
            away @ Self::Away { .. } => {
                *self = away;
                (Gate::Control, None)
            }
            Self::Window {
                loss,
                cause,
                opened,
                mut echo,
                mut readings,
            } => {
                readings.extend_from_slice(f.readings);
                if cause == Cause::Silence && echo.is_none() {
                    // The first page-71 reply in the window (§6.1.4).
                    let since = first_page25(&readings).map_or(MonoTime(u64::MAX), |at| at);
                    echo = f
                        .echoes
                        .iter()
                        .find(|o| o.source == ObservationSource::Page71Echo && o.at >= since)
                        .cloned();
                }
                let gap = gap_us(&loss, &readings);
                let verdict = resume::evaluate(&Input {
                    eligible: loss.eligible && f.eligible_now,
                    gap_us: gap.unwrap_or(0),
                    gap_max_us: Some(T_GAP_MAX_US),
                    echo: echo.as_ref(),
                    targets_quarter_w: &loss.targets,
                    readings: &readings,
                    reengage_rpm: f.reengage_rpm,
                });
                let expired = f.tick.saturating_sub(opened) >= T_OBSERVE_TICKS;
                let waiting_echo = cause == Cause::Silence && echo.is_none();
                let end = match verdict {
                    // The echo may still come: only P2 and P3 end the window before it does.
                    Err(Reason::NoEcho) if waiting_echo => {
                        match resume::pedalling(&readings, f.reengage_rpm) {
                            Err(r) => Some(Err(r)),
                            Ok(()) => expired.then_some(Err(Reason::NoEcho)),
                        }
                    }
                    Err(Reason::TooFewSamples) => expired.then_some(Err(Reason::TooFewSamples)),
                    v => Some(v),
                };
                let Some(end) = end else {
                    *self = Self::Window {
                        loss,
                        cause,
                        opened,
                        echo,
                        readings,
                    };
                    return (Gate::Quiet, None);
                };
                let page25: Vec<Reading> = readings.iter().filter(|r| r.page25).copied().collect();
                let d = decision(f.tick, cause, gap, end, echo.as_ref(), &page25);
                let gate = match end {
                    Ok(q) => Gate::Resume(q),
                    Err(_) => Gate::Fallback,
                };
                (gate, Some(d))
            }
        }
    }
}

fn decision(
    tick: u64,
    cause: Cause,
    gap_us: Option<u64>,
    end: Result<u16, Reason>,
    echo: Option<&TrainerObservation>,
    page25: &[Reading],
) -> TrainerResume {
    let echo_w = echo.and_then(|e| match e.control {
        Some(crank_devices::ObservedControl::Erg { quarter_w }) => Some(f64::from(quarter_w) / 4.0),
        _ => None,
    });
    let powers: Vec<f64> = page25
        .iter()
        .filter_map(|r| r.power_w.map(f64::from))
        .collect();
    #[expect(clippy::cast_precision_loss, reason = "a window holds a few samples")]
    let mean_power_w =
        (!powers.is_empty()).then(|| powers.iter().sum::<f64>() / powers.len() as f64);
    TrainerResume {
        tick,
        cause,
        gap_us,
        path: if end.is_ok() {
            Path::Observed
        } else {
            Path::SoftStart
        },
        reason: end.err(),
        echo_w,
        samples: page25.len(),
        mean_power_w,
        min_cadence_rpm: page25.iter().map(|r| r.cadence_rpm.unwrap_or(0)).min(),
    }
}
