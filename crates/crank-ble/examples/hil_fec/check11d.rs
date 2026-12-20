//! Check 11d (#806, ADR-0002 §6.1.6): BLE-only drops while pedalling. The host's Bluetooth goes
//! off for 2, 5, 15 and 40 s (`blueutil`, [`crate::bluetooth`]) while the rider holds 90 rpm at
//! ERG 150 W; after each reconnect the harness runs the observe step of §6.1.1 itself, records
//! the 3 s after it with no write, asks whether a page-54 request overwrites page 71's last-page
//! byte, and judges the §6.1.2 predicate ([`crank_engine::erg::resume`], the engine's own) live.
//!
//! The procedure (`rider.rs` `check11d`) stamps its events into the capture, so `analyse`
//! reproduces the live row: `# check11d <us> 01 <g>` (Bluetooth off for g s), `02` (on again),
//! `03`/`04` (the observe step ended with a page-71 reply, or none), `05`/`06` (the observed
//! resume, page 49 at 150 W, or the fallback: the release and the soft start), the link events
//! `# link <us> 01..07` of check 11b ([`crate::check11`]) and the rider's `# answer-held`.
//! [`judge`] is the one evaluation of a gap, live and offline; [`decide`] applies §6.1.6's
//! `T_gap_max` rule across runs (`hil_fec decide11d`).
use crate::{
    check10::{Question, answer_tag},
    check11::{CONNECTED, DETECTED, FAILED, GAVE_UP, LINK, READY, SEEN},
    frames::Note,
    partb::{Control, Sample, Speed, Status, mean, round1, secs},
    timeline::Timeline,
};
use crank_devices::{CommandStatus, FeState, MonoTime, ObservationSource, TrainerObservation};
use crank_engine::erg::resume::{self, Input, Reading, Reason};
use serde_json::{Value, json};
use std::time::Duration;

/// Tag of the procedure's own stamps.
pub const WINDOW: &str = "check11d";
/// Bluetooth off (`blueutil --power 0`), with the gap in seconds as a second byte.
pub const OFF: u8 = 1;
/// Bluetooth on again (`blueutil --power 1`), then the scan and the connect.
pub const ON: u8 = 2;
/// The observe step ended with a page-71 reply.
pub const ECHO: u8 = 3;
/// The observe step ended with none (three requests unanswered).
pub const NO_ECHO: u8 = 4;
/// The predicate held: page 49 at [`TARGET_W`], the observed resume under test.
pub const RESUMED: u8 = 5;
/// The predicate failed: the release, then the soft start back to [`TARGET_W`].
pub const FALLBACK: u8 = 6;
/// The gaps, s, in the order they are run.
pub const GAPS_S: [u8; 4] = [2, 5, 15, 40];
/// The ERG target throughout, W.
pub const TARGET_W: u16 = 150;
/// The ride at the target before the first gap.
pub const RIDE_IN: Duration = Duration::from_secs(30);
/// The window after the observe step with no write (page 25 and page 16 only).
pub const QUIET: Duration = Duration::from_secs(3);
/// The ride after the resume (or the soft start), and again after the answer.
pub const AFTER: Duration = Duration::from_secs(20);
/// `T_echo_wait` (ADR-0002 §6.1.1): how long one page-70 request for page 71 is awaited.
pub const ECHO_WAIT: Duration = Duration::from_millis(300);
/// The observe step's requests for page 71, at most (ADR-0002 §6.1.1).
pub const ECHO_REQUESTS: u32 = 3;
/// The handshake's writes are spaced like the writer's 4 Hz ticks (ADR-0002 §4.4): the page-54
/// request, then the page-71 request that reads whether it overwrote the last-page byte.
pub const SPACING: Duration = Duration::from_millis(250);

/// The rider's answer after each reconnect.
pub const HELD: Question = Question {
    key: "held",
    text: "Did the resistance stay the same while Bluetooth was off?",
    options: &["held", "dropped", "unsure"],
};

/// P3's cadence, rpm: `ErgTuning::reengage_rpm` at its default (45), as §6.1.6 asks.
pub fn reengage_rpm() -> u8 {
    crank_engine::ErgTuning::default().reengage_rpm
}

/// One gap's evaluation, live and offline ([`judge`]).
#[derive(Clone, Debug)]
pub struct Judged {
    /// The gap as P0 measures it, µs: the last page 25 before the drop to the first after it.
    pub gap_us: Option<u64>,
    /// The observe step's page-71 reply.
    pub echo: Option<Status>,
    /// The page-25 samples from the radio back on to the page-54 request.
    pub samples: Vec<Sample>,
    /// The page-16 frames of the same span.
    pub page16: Vec<Speed>,
    /// The §6.1.2 predicate: `Ok(T_echo)` in quarter-watts, else the first failed clause.
    pub verdict: Result<u16, Reason>,
}

/// The echo as the driver reports it ([`crank_ble::echo_control`]).
fn observation(s: &Status) -> TrainerObservation {
    TrainerObservation {
        at: MonoTime(s.at_us),
        source: ObservationSource::Page71Echo,
        control: Some(crank_ble::echo_control(s.page, s.echo)),
        status: Some(CommandStatus::from(s.result)),
        target_limit: None,
    }
}

/// The predicate's readings of page 25 and page 16, in arrival order.
fn readings(samples: &[Sample], page16: &[Speed]) -> Vec<Reading> {
    let mut r: Vec<(usize, Reading)> = samples
        .iter()
        .map(|s| {
            (
                s.pos,
                Reading {
                    at: MonoTime(s.at_us),
                    power_w: s.power,
                    cadence_rpm: s.cadence,
                    fe_state: Some(FeState::from(s.state)),
                    page25: true,
                },
            )
        })
        .chain(page16.iter().map(|p| {
            (
                p.pos,
                Reading {
                    at: MonoTime(p.at_us),
                    power_w: None,
                    cadence_rpm: None,
                    fe_state: Some(FeState::from(p.state)),
                    page25: false,
                },
            )
        }))
        .collect();
    r.sort_by_key(|(pos, _)| *pos);
    r.into_iter().map(|(_, r)| r).collect()
}

/// One gap of `tl`: from `on` (frame index of the radio back on, a note's `before`), the
/// observe step's reply is the first page 71 before `observed` (its `03`/`04` stamp), and the
/// window is every page 25 and page 16 before `end` (the page-54 request). The predicate runs
/// with P0 eligible (the last write before the drop was page 49 at [`TARGET_W`]), no
/// `T_gap_max`, P1's set {[`TARGET_W`]} and [`reengage_rpm`] (ADR-0002 §6.1.6).
pub fn judge(tl: &Timeline, on: usize, observed: usize, end: usize) -> Judged {
    let within = |pos: usize, to: usize| pos >= on && pos < to;
    let samples: Vec<Sample> = tl
        .samples()
        .iter()
        .filter(|s| within(s.pos, end))
        .copied()
        .collect();
    let page16: Vec<Speed> = tl
        .page16()
        .iter()
        .map(|(s, _)| *s)
        .filter(|s| within(s.pos, end))
        .collect();
    let echo = tl
        .statuses()
        .iter()
        .find(|s| within(s.pos, observed))
        .copied();
    let before = tl.samples().iter().rfind(|s| s.pos < on).map(|s| s.at_us);
    let gap_us = before
        .zip(samples.first())
        .map(|(b, a)| a.at_us.saturating_sub(b));
    let echoed = echo.as_ref().map(observation);
    let readings = readings(&samples, &page16);
    let verdict = resume::evaluate(&Input {
        eligible: true,
        gap_us: gap_us.unwrap_or(u64::MAX),
        gap_max_us: None,
        echo: echoed.as_ref(),
        targets_quarter_w: &[TARGET_W * 4],
        readings: &readings,
        reengage_rpm: reengage_rpm(),
    });
    Judged {
        gap_us,
        echo,
        samples,
        page16,
        verdict,
    }
}

/// The latest gap of a live capture ([`judge`]): its `02`, the `03`/`04` after it, and the
/// page-54 request after that.
///
/// # Errors
///
/// Which of them is missing.
pub fn judge_last(tl: &Timeline) -> Result<Judged, String> {
    let notes = tl.notes();
    let last = |codes: &[u8]| {
        notes
            .iter()
            .rfind(|n| n.tag == WINDOW && matches!(n.bytes[..], [c] if codes.contains(&c)))
    };
    let on = last(&[ON]).ok_or("no Bluetooth-on stamp")?;
    let observed = last(&[ECHO, NO_ECHO])
        .filter(|o| o.before >= on.before)
        .ok_or("no observe-step stamp after Bluetooth was back on")?;
    let end = tl
        .requests()
        .iter()
        .rfind(|r| r.page == 54 && r.pos >= observed.before)
        .ok_or("no page-54 request after the observe step")?;
    Ok(judge(tl, on.before, observed.before, end.pos))
}

/// A gap's stamps.
#[derive(Clone, Copy, Debug)]
struct Gap {
    g_s: u8,
    off: Stamp,
    on: Option<Stamp>,
    observed: Option<Stamp>,
    decision: Option<Stamp>,
}

/// A stamp's code, time, note index and frame place.
#[derive(Clone, Copy, Debug)]
struct Stamp {
    code: u8,
    at_us: u64,
    seq: usize,
    before: usize,
}

/// The gaps of `notes`, held to the procedure's order: per gap `01 g` (g the next of
/// [`GAPS_S`]), `02`, `03`|`04`, `05`|`06`; a gap that did not reconnect ends after `02` and is
/// the last.
fn gaps(notes: &[Note]) -> Result<Vec<Gap>, String> {
    let mut out: Vec<Gap> = Vec::new();
    for (seq, n) in notes.iter().enumerate().filter(|(_, n)| n.tag == WINDOW) {
        let stamp = |code| Stamp {
            code,
            at_us: n.at_us,
            seq,
            before: n.before,
        };
        let bad = || {
            format!(
                "contradictory {WINDOW} stamps: {:02X?} at {} us",
                n.bytes, n.at_us
            )
        };
        let next = GAPS_S.get(out.len()).copied();
        let closed = out.last().is_none_or(|p| p.decision.is_some());
        match (&n.bytes[..], out.last_mut()) {
            ([OFF, g], _) if closed && next == Some(*g) => {
                out.push(Gap {
                    g_s: *g,
                    off: stamp(OFF),
                    on: None,
                    observed: None,
                    decision: None,
                });
            }
            ([ON], Some(gap)) if gap.on.is_none() => gap.on = Some(stamp(ON)),
            ([c @ (ECHO | NO_ECHO)], Some(gap)) if gap.on.is_some() && gap.observed.is_none() => {
                gap.observed = Some(stamp(*c));
            }
            ([c @ (RESUMED | FALLBACK)], Some(gap))
                if gap.observed.is_some() && gap.decision.is_none() =>
            {
                gap.decision = Some(stamp(*c));
            }
            _ => return Err(bad()),
        }
    }
    Ok(out)
}

/// The legal link transitions of one gap: the drop, then the reconnect's phases (`connected`
/// optional) to the end: discovered, gave up or failed.
fn follows(prev: Option<u8>, code: u8) -> bool {
    match prev {
        None => code == DETECTED,
        Some(DETECTED) => matches!(code, SEEN | GAVE_UP | FAILED),
        Some(SEEN) => matches!(code, CONNECTED | READY | GAVE_UP | FAILED),
        Some(CONNECTED) => matches!(code, READY | GAVE_UP | FAILED),
        _ => false,
    }
}

/// The link stamps from note index `from` to `to`, held to [`follows`].
fn link(notes: &[Note], from: usize, to: usize) -> Result<Vec<Stamp>, String> {
    let mut out: Vec<Stamp> = Vec::new();
    for (seq, n) in notes.iter().enumerate().take(to).skip(from) {
        if n.tag != LINK {
            continue;
        }
        match n.bytes[..] {
            [code] if follows(out.last().map(|s| s.code), code) => out.push(Stamp {
                code,
                at_us: n.at_us,
                seq,
                before: n.before,
            }),
            _ => {
                return Err(format!(
                    "contradictory link stamps: {:02X?} at {} us",
                    n.bytes, n.at_us
                ));
            }
        }
    }
    Ok(out)
}

fn at(stamps: &[Stamp], code: u8) -> Option<Stamp> {
    stamps.iter().find(|s| s.code == code).copied()
}

/// What a gap shows, for the row and for [`decide`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The gap, s.
    pub g_s: u8,
    /// Confirms g (§6.1.6): echo page 49 at [`TARGET_W`] with `Pass`, FE state `InUse`, P4
    /// holding, and the rider's `held`.
    pub confirms: bool,
    /// Why it does not confirm while deciding nothing for g, a cause in the capture (ADR-0002
    /// §6.1.6): `unsure`, `no reconnect`, or [`NOT_RUN`].
    pub undecided: Option<&'static str>,
    /// A stale echo: page 49 at [`TARGET_W`] echoed while P2 or P4 fails or the rider answers
    /// `dropped`.
    pub stale: bool,
    /// The NEO reset its control: no echo, the power-on echo `0x30`, or FE state `READY`.
    pub reset: bool,
    /// The gap as P0 measures it, ms.
    pub gap_ms: Option<u64>,
}

/// The FE state code by the name [`FeState`] gives it (`InUse`, `Ready`, `Other(5)`, …).
fn fe_name(code: u8) -> String {
    format!("{:?}", FeState::from(code))
}

/// The page-71 status byte by the name [`CommandStatus`] gives it (`Pass`, `NotSupported`, …).
fn status_name(code: u8) -> String {
    format!("{:?}", CommandStatus::from(code))
}

/// Whether the page-54 request overwrote page 71's last-page byte: the first page 71 after it.
fn overwrite(tl: &Timeline, request54: usize, to: usize) -> String {
    match tl
        .statuses()
        .iter()
        .find(|s| s.pos > request54 && s.pos < to)
        .map(|s| s.page)
    {
        Some(54) => "yes".into(),
        Some(49) => "no".into(),
        Some(p) => format!("other (last page 0x{p:02X})"),
        None => "unknown".into(),
    }
}

/// One reconnected gap's row, validated against the stamps; `Err` names the breach.
#[allow(clippy::too_many_lines)]
fn reconnected(
    tl: &Timeline,
    gap: &Gap,
    links: &[Stamp],
    answer: Option<&str>,
) -> Result<(Value, Outcome), String> {
    let (Some(on), Some(observed), Some(decision)) = (gap.on, gap.observed, gap.decision) else {
        return Err("a reconnected gap without its observe step or its decision".into());
    };
    let ready = at(links, READY).ok_or("a reconnected gap without a discovered link")?;
    let request54 = tl
        .requests()
        .iter()
        .find(|r| r.pos >= ready.before && r.page == 54)
        .filter(|r| r.pos < decision.before)
        .ok_or("no page-54 request before the decision")?;
    let j = judge(tl, on.before, observed.before, request54.pos);
    if (observed.code == ECHO) != j.echo.is_some() {
        return Err(
            "contradictory: the observe step's stamp and its page-71 reply disagree".into(),
        );
    }
    if (decision.code == RESUMED) != j.verdict.is_ok() {
        return Err(format!(
            "contradictory: the decision stamp {:02X} and the predicate ({}) disagree",
            decision.code,
            j.verdict.map_or_else(Reason::as_str, |_| "holds")
        ));
    }
    let first = tl.writes().iter().find(|w| w.pos >= decision.before);
    let wanted = if decision.code == RESUMED {
        Control::Erg(f64::from(TARGET_W))
    } else {
        Control::Resistance(0.0)
    };
    if first.is_none_or(|w| w.control != wanted) {
        return Err(format!(
            "the first write after the decision {:02X} is not {wanted:?}",
            decision.code
        ));
    }
    let target = f64::from(TARGET_W);
    let readings = readings(&j.samples, &j.page16);
    let share = resume::band_share(&readings, target);
    let mut states: Vec<u8> = j
        .samples
        .iter()
        .map(|s| s.state)
        .chain(j.page16.iter().map(|s| s.state))
        .collect();
    states.sort_unstable();
    states.dedup();
    let mut limits: Vec<u8> = j.samples.iter().map(|s| s.target_limit).collect();
    limits.sort_unstable();
    limits.dedup();
    let echo_w = j
        .echo
        .filter(|e| e.page == 49)
        .map(|e| f64::from(u16::from_le_bytes([e.echo[2], e.echo[3]])) / 4.0);
    let echo_ok = j
        .echo
        .is_some_and(|e| e.page == 49 && e.result == 0 && echo_w == Some(target));
    let in_use = states.iter().all(|s| *s == 3) && !states.is_empty();
    let p4 = share.is_some_and(|s| s >= resume::POWER_SHARE);
    let reset = j.echo.is_none_or(|e| e.page == 0x30) || states.contains(&2);
    let outcome = Outcome {
        g_s: gap.g_s,
        confirms: echo_ok && in_use && p4 && answer == Some("held"),
        undecided: (answer == Some("unsure")).then_some("unsure"),
        stale: echo_ok && (!in_use || !p4 || answer == Some("dropped")),
        reset,
        gap_ms: j.gap_us.map(|u| u / 1000),
    };
    let phase = |code: u8| at(links, code).map(|s| round1(secs(s.at_us.saturating_sub(on.at_us))));
    let first25 = j.samples.first().map(|s| round1(secs(s.at_us - on.at_us)));
    let row = json!({
        "g_s": gap.g_s,
        "link": {
            "drop_after_off_s": at(links, DETECTED).map(|s| round1(secs(s.at_us.saturating_sub(gap.off.at_us)))),
            "seen_s": phase(SEEN),
            "connected_s": phase(CONNECTED),
            "discovered_s": phase(READY),
            "first_page25_s": first25,
        },
        "gap_s": j.gap_us.map(|u| round1(secs(u))),
        "echo": j.echo.map(|e| json!({
            "page": e.page,
            "status": status_name(e.result),
            "value_w": if e.page == 49 { echo_w.map_or(Value::Null, |w| json!(w)) } else { Value::Null },
            "sequence": e.sequence,
        })),
        "window": {
            "samples": j.samples.len(),
            "fe_states": states.iter().map(|s| fe_name(*s)).collect::<Vec<_>>(),
            "target_limits": limits,
            "mean_power_w": mean(j.samples.iter().filter_map(|s| s.power.map(f64::from))).map(round1),
            "within_band_pct": share.map(|s| round1(s * 100.0)),
            "lowest_cadence_rpm": j.samples.iter().map(|s| s.cadence.unwrap_or(0)).min(),
        },
        "predicate": j.verdict.map_or_else(Reason::as_str, |_| "holds"),
        "path": if decision.code == RESUMED { "observed" } else { "soft_start" },
        "answer": answer,
        "overwrite_54": overwrite(tl, request54.pos, decision.before),
        "confirms": outcome.confirms,
        "stale_echo": outcome.stale,
        "reset": outcome.reset,
    });
    Ok((row, outcome))
}

/// The gap's row in the verdict.
fn summary(row: &Value) -> String {
    let g = &row["g_s"];
    if row["reconnect"] == json!("none") {
        return format!("{g} s: no reconnect within 60 s");
    }
    let echo = row["echo"].as_object().map_or_else(
        || "no echo".to_string(),
        |e| {
            format!(
                "echo page {} {} {} W",
                e["page"],
                e["status"].as_str().unwrap_or("?"),
                e["value_w"]
            )
        },
    );
    let w = &row["window"];
    format!(
        "{g} s: gap {} s, {echo}, {}, {} % in band, {} W, min {} rpm, predicate {}, rider {}, 54 overwrites 71: {}",
        row["gap_s"],
        w["fe_states"]
            .as_array()
            .map(|a| a
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("/"))
            .unwrap_or_default(),
        w["within_band_pct"],
        w["mean_power_w"],
        w["lowest_cadence_rpm"],
        row["predicate"].as_str().unwrap_or("?"),
        row["answer"].as_str().unwrap_or("no answer"),
        row["overwrite_54"].as_str().unwrap_or("?")
    )
}

/// The result of check 11d from the capture's timeline.
pub fn check11d(tl: &Timeline) -> Value {
    let method = "stamps validated first (per gap 01 g in the order 2/5/15/40 s, 02, 03|04, 05|06; the link stamps as a state machine; the drop between 01 and 02 with no trainer frame after it; no control write from 01 to the decision; the first write after it page 49 at 150 W (05) or page 48 at 0 % (06); the last write before the first gap page 49 at 150 W), else unknown; per gap: the observe step's first page-71 reply, the page 25/16 from 02 to the page-54 request, the gap from the last page 25 before the drop to the first after it, the ADR-0002 §6.1.2 predicate (crank_engine::erg::resume, P0 eligible, no T_gap_max, P1 set {150 W}, reengage 45 rpm), which must agree with 05/06, the rider's answer, and the first page 71 after the page-54 request (last page 0x36: overwritten, 0x31: not)";
    let unknown = |why: String| json!({ "method": method, "gaps": Value::Null, "verdict": format!("unknown: {why}") });
    match rows(tl) {
        Ok((rows, _)) if rows.is_empty() => unknown("the capture has no gap".into()),
        Ok((rows, _)) => {
            let verdict = rows.iter().map(summary).collect::<Vec<_>>().join("; ");
            json!({ "method": method, "gaps": rows, "verdict": verdict })
        }
        Err(why) => unknown(why),
    }
}

/// Every gap's row and outcome, validated.
fn rows(tl: &Timeline) -> Result<(Vec<Value>, Vec<Outcome>), String> {
    let notes = tl.notes();
    let gaps = gaps(notes)?;
    let erg = Control::Erg(f64::from(TARGET_W));
    if let Some(first) = gaps.first()
        && tl
            .writes()
            .iter()
            .rfind(|w| w.pos < first.off.before)
            .is_none_or(|w| w.control != erg)
    {
        return Err("the last write before the first gap is not page 49 at 150 W".into());
    }
    let answers: Vec<(usize, String)> = notes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.tag == answer_tag(HELD.key))
        .map(|(i, n)| (i, String::from_utf8_lossy(&n.bytes).into_owned()))
        .collect();
    let mut rows = Vec::new();
    let mut outcomes = Vec::new();
    for (k, gap) in gaps.iter().enumerate() {
        let next = gaps.get(k + 1).map_or(notes.len(), |g| g.off.seq);
        let links = link(notes, gap.off.seq, next)?;
        let detected = at(&links, DETECTED).ok_or("a gap without its drop")?;
        let Some(on) = gap.on else {
            return Err("a gap whose Bluetooth was never switched on again".into());
        };
        if detected.seq > on.seq {
            return Err("contradictory: the drop is stamped after Bluetooth was back on".into());
        }
        if links.iter().any(|l| l.code != DETECTED && l.seq < on.seq) {
            return Err("contradictory: a reconnect phase before Bluetooth was back on".into());
        }
        if tl.rx_between(detected.before, on.before) > 0 {
            return Err("contradictory: trainer frames after the drop".into());
        }
        let end = gap.decision.map_or(next, |d| d.seq);
        // Up to the decision; a gap without one (no reconnect) is the last, and only the closing
        // release follows it.
        let until = gap.decision.map_or_else(
            || tl.closing_release().map_or(usize::MAX, |w| w.pos),
            |d| d.before,
        );
        if let Some(w) = tl
            .writes()
            .iter()
            .find(|w| w.pos >= gap.off.before && w.pos < until)
        {
            return Err(format!(
                "{:?} at {} s, between Bluetooth off and the decision",
                w.control,
                round1(secs(w.at_us))
            ));
        }
        let mine: Vec<&(usize, String)> = answers
            .iter()
            .filter(|(i, _)| *i > end && *i < next)
            .collect();
        if answers.iter().any(|(i, _)| *i > gap.off.seq && *i < end) || mine.len() > 1 {
            return Err(format!("contradictory answers to the {} s gap", gap.g_s));
        }
        let answer = mine.first().map(|(_, a)| a.as_str());
        if at(&links, GAVE_UP).is_some() {
            if gap.observed.is_some() || k + 1 < gaps.len() {
                return Err("contradictory: the run went on after a reconnect that gave up".into());
            }
            rows.push(json!({ "g_s": gap.g_s, "reconnect": "none" }));
            outcomes.push(Outcome {
                g_s: gap.g_s,
                confirms: false,
                undecided: Some("no reconnect"),
                stale: false,
                reset: false,
                gap_ms: None,
            });
            continue;
        }
        let (row, outcome) = reconnected(tl, gap, &links, answer)?;
        rows.push(row);
        outcomes.push(outcome);
    }
    Ok((rows, outcomes))
}

/// The gap outcomes of a completed check 11d capture's text (`decide11d`); `Err` when the run did
/// not complete, its stamps do not validate, or it stops short of its gaps without a gap that had
/// no reconnect ([`reached`]).
pub fn outcomes(text: &str) -> Result<Vec<Outcome>, String> {
    let outcome = crate::partb::outcome_in(text);
    if outcome.as_deref() != Some(crate::partb::COMPLETED) {
        return Err(format!(
            "procedure {}",
            outcome.as_deref().unwrap_or("without an outcome line")
        ));
    }
    let tl = Timeline::parse(text)?;
    let outcomes = rows(&tl)?.1;
    reached(&outcomes)?;
    Ok(outcomes)
}

/// The cause of a gap a completed run never reached: an earlier gap gave up its reconnect, which
/// ends the run (ADR-0002 §6.1.6 names "a reconnect that never came" as a cause in the capture).
pub const NOT_RUN: &str = "not run (an earlier gap had no reconnect)";

/// The run's identity: its page-81 serial(s) and when it finished (Unix s). Two captures with the
/// same identity are one run (a copy), whatever their paths.
pub fn identity(text: &str) -> (Vec<[u8; 4]>, Option<u64>) {
    let mut serials: Vec<[u8; 4]> = crate::partb::serials(&crate::frames::parse_capture(text))
        .into_iter()
        .map(|(_, s)| s)
        .collect();
    serials.sort_unstable();
    serials.dedup();
    (serials, crate::partb::finished_in(text))
}

/// `Err` naming the first two captures of `texts` (in run order) that are the same run: the
/// same page-81 serial(s) and the same finished stamp.
///
/// # Errors
///
/// Which runs are one.
pub fn distinct(texts: &[&str]) -> Result<(), String> {
    let ids: Vec<_> = texts.iter().map(|t| identity(t)).collect();
    for (i, a) in ids.iter().enumerate() {
        if let Some(j) = ids[i + 1..].iter().position(|b| a.1.is_some() && a == b) {
            return Err(format!(
                "runs {} and {} are the same run (same trainer serial and finished stamp)",
                i + 1,
                i + j + 2
            ));
        }
    }
    Ok(())
}

/// §6.1.6's decision over the runs of check 11d.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    /// The gaps confirmed: by both of the first two runs, or (where they disagree and the
    /// disagreement has a cause in the capture) by the third.
    pub confirmed: Vec<u8>,
    /// `T_gap_max` as the gap s: the largest g confirmed together with every smaller g.
    pub t_gap_max_s: Option<u8>,
    /// `T_gap_max` measured as P0 does: the shortest gap of a confirming run at that g, ms.
    pub t_gap_max_ms: Option<u64>,
    /// Gaps the two runs disagree on with a cause in the capture (`unsure`, `no reconnect`) and
    /// no third run yet: a third run of them may be asked.
    pub third_run_for: Vec<u8>,
    /// No echo, the power-on echo or `READY` after every gap: the NEO resets its control on a
    /// BLE-only drop, §6.1 is withdrawn.
    pub premise_refuted: bool,
    /// A stale echo after some gap (FM-STEADY-28): §6.1 is amended with the numbers.
    pub stale_echo: bool,
}

/// §6.1.6's `T_gap_max` rule over `runs` (the first two, and a third if one was run).
///
/// A g is confirmed when both of the first two runs confirm it. Where they disagree, it is
/// confirmed only by a third run that confirms it, and only when the run that did not confirm has
/// a cause in its capture (an `unsure` answer, no reconnect, or [`NOT_RUN`]: a gap after one
/// without a reconnect, which ended that run); otherwise not. `T_gap_max` is the largest g
/// confirmed together with every smaller g, so a result that is not monotone stays below the
/// smallest g not confirmed, and there is none when 2 s is not confirmed.
///
/// # Errors
///
/// A run that is not a complete run's outcomes ([`reached`]): [`NOT_RUN`] is a cause in the
/// capture only when the run's last gap ended with no reconnect.
pub fn decide(runs: &[Vec<Outcome>]) -> Result<Decision, String> {
    /// The run's outcome at g; a gap the run never reached ([`reached`]) is [`NOT_RUN`].
    fn of(run: Option<&Vec<Outcome>>, g: u8) -> Option<Outcome> {
        let run = run?;
        Some(run.iter().find(|o| o.g_s == g).cloned().unwrap_or(Outcome {
            g_s: g,
            confirms: false,
            undecided: Some(NOT_RUN),
            stale: false,
            reset: false,
            gap_ms: None,
        }))
    }
    for (i, run) in runs.iter().enumerate() {
        reached(run).map_err(|why| format!("run {}: {why}", i + 1))?;
    }
    let mut confirmed = Vec::new();
    let mut third_run_for = Vec::new();
    for g in GAPS_S {
        let (a, b) = (of(runs.first(), g), of(runs.get(1), g));
        let yes = |o: &Option<Outcome>| o.as_ref().is_some_and(|o| o.confirms);
        match (yes(&a), yes(&b)) {
            (true, true) => confirmed.push(g),
            (true, false) | (false, true) => {
                let failing = if yes(&a) { b } else { a };
                if failing.is_some_and(|o| o.undecided.is_some()) {
                    match runs.get(2) {
                        Some(third) if yes(&of(Some(third), g)) => confirmed.push(g),
                        Some(_) => {}
                        None => third_run_for.push(g),
                    }
                }
            }
            (false, false) => {}
        }
    }
    let t_gap_max_s = GAPS_S
        .iter()
        .take_while(|g| confirmed.contains(*g))
        .last()
        .copied();
    let shortest_ms = t_gap_max_s.and_then(|g| {
        runs.iter()
            .filter_map(|r| of(Some(r), g))
            .filter(|o| o.confirms)
            .filter_map(|o| o.gap_ms)
            .min()
    });
    let reconnected: Vec<&Outcome> = runs
        .iter()
        .flatten()
        .filter(|o| o.undecided != Some("no reconnect"))
        .collect();
    Ok(Decision {
        confirmed,
        t_gap_max_s,
        t_gap_max_ms: shortest_ms,
        third_run_for,
        premise_refuted: !reconnected.is_empty() && reconnected.iter().all(|o| o.reset),
        stale_echo: runs.iter().flatten().any(|o| o.stale),
    })
}

/// `Ok` when `run` holds the outcomes of a run that reached its gaps in the procedure's order:
/// the first gaps of [`GAPS_S`], each once, and fewer than all of them only when the last one
/// ended with no reconnect (which ends the run, ADR-0002 §6.1.6). Anything else (a capture cut
/// short for another reason, say by hand) is refused rather than read as gaps [`NOT_RUN`].
///
/// # Errors
///
/// Which gap is out of order, or that the run stops early after a gap that reconnected.
pub fn reached(run: &[Outcome]) -> Result<(), String> {
    for (k, o) in run.iter().enumerate() {
        if GAPS_S.get(k) != Some(&o.g_s) {
            return Err(format!(
                "its gap {} is {} s, not {}: gaps run {GAPS_S:?} s in that order",
                k + 1,
                o.g_s,
                GAPS_S.get(k).map_or("none".into(), |g| format!("{g} s"))
            ));
        }
        let gave_up = o.undecided == Some("no reconnect");
        if gave_up && k + 1 < run.len() {
            return Err(format!(
                "it goes on after the {} s gap, which had no reconnect and ends a run",
                o.g_s
            ));
        }
    }
    match run.last() {
        Some(last) if run.len() < GAPS_S.len() && last.undecided != Some("no reconnect") => {
            Err(format!(
                "it ends after the {} s gap, which reconnected: the capture is cut short, so the {} s gap is missing, not {NOT_RUN}",
                last.g_s,
                GAPS_S[run.len()]
            ))
        }
        None => Err("it has no gaps: the capture is cut short".into()),
        _ => Ok(()),
    }
}

/// The decision as JSON, with its one-line reading.
pub fn decision_json(d: &Decision) -> Value {
    let line = if d.premise_refuted {
        "the NEO resets its control on a BLE-only drop: ADR-0002 §6.1 is withdrawn (§6.1.6)".into()
    } else {
        let t = d.t_gap_max_s.map_or_else(
            || "no T_gap_max (2 s not confirmed): the observed resume does not ship".to_string(),
            |g| {
                format!(
                    "T_gap_max = {g} s ({} ms as P0 measures it)",
                    d.t_gap_max_ms.map_or("?".into(), |m| m.to_string())
                )
            },
        );
        let stale = if d.stale_echo {
            "; a stale echo was seen (FM-STEADY-28): amend §6.1 with the numbers"
        } else {
            ""
        };
        let third = if d.third_run_for.is_empty() {
            String::new()
        } else {
            format!("; a third run may confirm {:?} s", d.third_run_for)
        };
        format!("{t}; confirmed {:?} s{stale}{third}", d.confirmed)
    };
    json!({
        "confirmed_s": d.confirmed,
        "t_gap_max_s": d.t_gap_max_s,
        "t_gap_max_ms": d.t_gap_max_ms,
        "third_run_for_s": d.third_run_for,
        "premise_refuted": d.premise_refuted,
        "stale_echo": d.stale_echo,
        "line": line,
    })
}

/// Check number, check, result and ADR-0002 section of check 11d's row.
pub fn cells(v: &Value) -> (&'static str, &'static str, String, &'static str) {
    let result = v["verdict"].as_str().unwrap_or("no verdict").to_string();
    ("11d", "BLE-only drops while pedalling", result, "§6.1")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(g_s: u8, confirms: bool) -> Outcome {
        Outcome {
            g_s,
            confirms,
            undecided: None,
            stale: false,
            reset: false,
            gap_ms: Some(u64::from(g_s) * 1000 + 4000),
        }
    }

    fn run(confirms: [bool; 4]) -> Vec<Outcome> {
        GAPS_S.iter().zip(confirms).map(|(g, c)| o(*g, c)).collect()
    }

    #[test]
    fn t_gap_max_is_the_largest_gap_confirmed_with_every_smaller_one() {
        let d = decide(&[run([true; 4]), run([true; 4])]).unwrap();
        assert_eq!((d.t_gap_max_s, d.t_gap_max_ms), (Some(40), Some(44_000)));
        assert_eq!(d.confirmed, GAPS_S);
        let d = decide(&[run([true, true, false, false]), run([true; 4])]).unwrap();
        assert_eq!(d.t_gap_max_s, Some(5));
        assert!(d.third_run_for.is_empty(), "no cause, no third run");
        // T_gap_max as P0 measures it: the shortest gap of a confirming run at that g.
        let mut fast = run([true; 4]);
        fast[1].gap_ms = Some(8_700);
        let d = decide(&[run([true, true, false, false]), fast]).unwrap();
        assert_eq!((d.t_gap_max_s, d.t_gap_max_ms), (Some(5), Some(8_700)));
    }

    #[test]
    fn a_result_that_is_not_monotone_stays_below_the_smallest_failing_gap() {
        // 2 s fails, 5 s and more hold: no T_gap_max, the observed resume does not ship.
        let d = decide(&[
            run([false, true, true, true]),
            run([false, true, true, true]),
        ])
        .unwrap();
        assert_eq!(d.confirmed, [5, 15, 40]);
        assert_eq!((d.t_gap_max_s, d.t_gap_max_ms), (None, None));
        // 15 s fails, 40 s holds: T_gap_max 5 s.
        let d = decide(&[
            run([true, true, false, true]),
            run([true, true, false, true]),
        ])
        .unwrap();
        assert_eq!(d.t_gap_max_s, Some(5));
        let line =
            decision_json(&decide(&[run([false; 4]), run([false; 4])]).unwrap())["line"].clone();
        assert!(
            line.as_str().is_some_and(|l| l.starts_with("no T_gap_max")),
            "{line}"
        );
    }

    #[test]
    fn runs_that_disagree_confirm_only_through_a_third_run_with_a_cause() {
        let unsure = |g| Outcome {
            undecided: Some("unsure"),
            ..o(g, false)
        };
        let mut second = run([true; 4]);
        second[2] = unsure(15);
        // Disagreement on 15 s with a cause: not confirmed, a third run may be asked.
        let d = decide(&[run([true; 4]), second.clone()]).unwrap();
        assert_eq!(
            (d.t_gap_max_s, d.third_run_for.clone()),
            (Some(5), vec![15])
        );
        // A third run that confirms 15 s confirms it.
        let d = decide(&[run([true; 4]), second.clone(), run([true; 4])]).unwrap();
        assert_eq!((d.t_gap_max_s, d.third_run_for.clone()), (Some(40), vec![]));
        // A third run that does not confirm it leaves it unconfirmed.
        let d = decide(&[
            run([true; 4]),
            second.clone(),
            run([true, true, false, true]),
        ])
        .unwrap();
        assert_eq!(d.t_gap_max_s, Some(5));
        // A disagreement without a cause (a plain `dropped`, say) is not rescued by a third run.
        let mut plain = run([true; 4]);
        plain[2] = o(15, false);
        let d = decide(&[run([true; 4]), plain, run([true; 4])]).unwrap();
        assert_eq!((d.t_gap_max_s, d.third_run_for), (Some(5), vec![]));
        // No reconnect is a cause too, and a missing run decides nothing.
        let mut lost = run([true; 4]);
        lost[3] = Outcome {
            undecided: Some("no reconnect"),
            gap_ms: None,
            ..o(40, false)
        };
        let d = decide(&[run([true; 4]), lost]).unwrap();
        assert_eq!(d.third_run_for, vec![40]);
        assert_eq!(decide(&[run([true; 4])]).unwrap().t_gap_max_s, None);
    }

    #[test]
    fn gaps_after_a_reconnect_that_never_came_can_be_confirmed_by_a_third_run() {
        // Run 2 gave up at 15 s, so it never ran 40 s: both have a cause in its capture.
        let gave_up = vec![
            o(2, true),
            o(5, true),
            Outcome {
                undecided: Some("no reconnect"),
                gap_ms: None,
                ..o(15, false)
            },
        ];
        let d = decide(&[run([true; 4]), gave_up.clone()]).unwrap();
        assert_eq!((d.t_gap_max_s, d.third_run_for), (Some(5), vec![15, 40]));
        let d = decide(&[run([true; 4]), gave_up.clone(), run([true; 4])]).unwrap();
        assert_eq!(
            (d.t_gap_max_s, d.confirmed.clone()),
            (Some(40), GAPS_S.to_vec())
        );
        // A third run that confirms only 15 s leaves 40 s unconfirmed: T_gap_max 15 s.
        let d = decide(&[
            run([true; 4]),
            gave_up.clone(),
            run([true, true, true, false]),
        ])
        .unwrap();
        assert_eq!(d.t_gap_max_s, Some(15));
        // Neither run reached 40 s: no disagreement, nothing a third run can rescue.
        let d = decide(&[gave_up.clone(), gave_up]).unwrap();
        assert_eq!((d.t_gap_max_s, d.third_run_for), (Some(5), vec![]));
    }

    /// [`NOT_RUN`] is a cause only after a gap that had no reconnect (#814): a run cut short after
    /// a gap that reconnected, gaps out of order, or a run that goes on after giving up is refused,
    /// and the error names the run.
    #[test]
    fn a_missing_gap_is_not_run_only_after_a_gap_without_a_reconnect() {
        let gave_up = |g| Outcome {
            undecided: Some("no reconnect"),
            gap_ms: None,
            ..o(g, false)
        };
        let truncated = vec![o(2, true), o(5, true)];
        let e = decide(&[run([true; 4]), truncated]).expect_err("cut short");
        assert_eq!(
            e,
            format!(
                "run 2: it ends after the 5 s gap, which reconnected: the capture is cut short, so the 15 s gap is missing, not {NOT_RUN}"
            )
        );
        let e = decide(&[vec![], run([true; 4])]).expect_err("no gaps");
        assert!(e.starts_with("run 1: it has no gaps"), "{e}");
        let e = decide(&[run([true; 4]), vec![o(2, true), o(15, true)]]).expect_err("order");
        assert!(e.starts_with("run 2: its gap 2 is 15 s, not 5 s"), "{e}");
        let e = decide(&[run([true; 4]), vec![gave_up(2), o(5, true)]]).expect_err("went on");
        assert!(e.contains("goes on after the 2 s gap"), "{e}");
        // A run that gave up at its last gap reached: the rest are not run.
        assert!(decide(&[run([true; 4]), vec![o(2, true), gave_up(5)]]).is_ok());
        assert_eq!(reached(&[o(2, true), gave_up(5)]), Ok(()));
        assert_eq!(reached(&run([true; 4])), Ok(()));
    }

    #[test]
    fn two_captures_of_one_run_are_refused() {
        let capture = |serial: u8, finished: u64| {
            let mut f = [0xa4, 9, 0x4e, 5, 0x51, 0xff, 0xff, 1, serial, 0, 0, 0, 0];
            f[12] = f[..12].iter().fold(0, |x, v| x ^ v);
            format!(
                "{} rx {}\n{}{finished}\n",
                100,
                crate::frames::hex(&f),
                crate::partb::FINISHED
            )
        };
        let (a, b, c) = (capture(7, 1_000), capture(7, 2_000), capture(8, 1_000));
        assert_eq!(distinct(&[&a, &b, &c]), Ok(()));
        let copy = a.clone();
        assert_eq!(
            distinct(&[&a, &b, &copy]),
            Err("runs 1 and 3 are the same run (same trainer serial and finished stamp)".into())
        );
    }

    #[test]
    fn resets_after_every_gap_refute_the_premise_and_a_stale_echo_is_flagged() {
        let reset = |g| Outcome {
            reset: true,
            ..o(g, false)
        };
        let all: Vec<Outcome> = GAPS_S.iter().map(|g| reset(*g)).collect();
        let d = decide(&[all.clone(), all.clone()]).unwrap();
        assert!(d.premise_refuted && d.t_gap_max_s.is_none());
        let mut one_held = all.clone();
        one_held[0] = o(2, true);
        assert!(!decide(&[all.clone(), one_held]).unwrap().premise_refuted);
        let mut stale = run([true; 4]);
        stale[1] = Outcome {
            stale: true,
            ..o(5, false)
        };
        let d = decide(&[run([true; 4]), stale]).unwrap();
        assert!(d.stale_echo && !d.premise_refuted);
        assert_eq!(d.t_gap_max_s, Some(2));
        assert!(
            decision_json(&d)["line"]
                .as_str()
                .is_some_and(|l| l.contains("FM-STEADY-28"))
        );
    }
}
