//! The connect sequence's observe step (ADR-0002 §6.1.1, #805): page 71 is requested
//! before anything else is written, at most three times, and reported as one
//! `ConnectEcho` just before `Link(Ready)`; no control page precedes `Ready`.
use super::*;
use crate::driver::{ECHO_REQUESTS, ECHO_WAIT_US};

/// A page-25 frame: 200 W at 90 rpm, FE state `state` (byte 7 bits 4–6), at target.
fn page25(event_count: u8, state: u8) -> Vec<u8> {
    frame([25, event_count, 90, 0, 0, 200, 0, state << 4])
}
/// A page-16 frame: 8 m/s, FE state `state`, with the lap bit set (it must not leak in).
fn page16(state: u8) -> Vec<u8> {
    frame([16, 25, 0, 10, 0x40, 0x1f, 0xff, 0x80 | (state << 4)])
}
/// What the writes were, as (page, requested page) pairs: page 70 names what it requests.
fn written(fake: &Fake) -> Vec<(u8, Option<u8>)> {
    fake.writes
        .lock()
        .unwrap()
        .iter()
        .map(|(_, p)| (p[4], (p[4] == 70).then_some(p[10])))
        .collect()
}
fn request_times(fake: &Fake) -> Vec<u64> {
    fake.writes
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, p)| p[4] == 70 && p[10] == 71)
        .map(|(at, _)| at.0)
        .collect()
}
/// Every event of a fresh link up to and including its `Link(Ready)`.
fn until_ready(link: &mut TrainerLink) -> Vec<TrainerEvent> {
    let mut events = Vec::new();
    while let Ok(event) = link.events.try_recv() {
        let ready = event == TrainerEvent::Link(LinkState::Ready);
        events.push(event);
        if ready {
            return events;
        }
    }
    panic!("no Ready in {events:?}");
}
fn connect_echo(events: &[TrainerEvent]) -> (Option<TrainerObservation>, Vec<TrainerSample>) {
    let echoes: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            TrainerEvent::ConnectEcho { echo, samples } => Some((echo.clone(), samples.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(echoes.len(), 1, "one ConnectEcho per connect: {events:?}");
    echoes.into_iter().next().unwrap()
}
fn driver(fake: &Arc<Fake>) -> FecTrainer {
    FecTrainer::new(Arc::new(fake.clone()), fake.clock.clone())
}

/// The order of writes: the request for page 71 first, then page 55, then the request for
/// page 54; the answered request is not repeated. The echo is reported just before `Ready`.
#[tokio::test(start_paused = true)]
async fn page_71_is_requested_before_page_55_and_page_54_and_reported_before_ready() {
    let fake = Fake::new(Arc::new(MonotonicClock::default()));
    let start = fake.clock.now().0;
    let mut link = driver(&fake)
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .unwrap();
    assert_eq!(written(&fake), [(70, Some(71)), (55, None), (70, Some(54))]);
    let request = fake.writes.lock().unwrap()[0].1;
    assert_eq!(request[9], 0x81, "times = 1, acknowledged replies");
    assert_eq!(request[11], 1, "a data-page request");
    assert_eq!(request_times(&fake), [start]);
    let events = until_ready(&mut link);
    assert_eq!(events[0], TrainerEvent::Link(LinkState::Connecting));
    let n = events.len();
    assert!(
        matches!(events[n - 2], TrainerEvent::ConnectEcho { .. }),
        "{events:?}"
    );
    let (echo, samples) = connect_echo(&events);
    let echo = echo.expect("the fake answers the first request");
    assert_eq!(echo.source, ObservationSource::Page71Echo);
    assert_eq!(echo.status, Some(CommandStatus::Pass));
    // A fresh NEO's power-on state: page 48 at 0 %, not our page 49 (§6.1.1, P1 fails).
    assert_eq!(
        echo.control,
        Some(ObservedControl::Resistance { half_pct: 0 })
    );
    assert!(samples.is_empty());
    // With no page 25 the step runs to its 0.9 s bound; page 55 follows it.
    let page55 = fake.writes.lock().unwrap()[1].0.0;
    assert_eq!(page55 - start, ECHO_REQUESTS * ECHO_WAIT_US);
}

/// Three unanswered requests at most, `T_echo_wait` apart, then `echo: None`; the step ends
/// 0.9 s after its first request and the handshake goes on.
#[tokio::test(start_paused = true)]
async fn three_unanswered_requests_give_no_echo() {
    let fake = Fake::new(Arc::new(MonotonicClock::default()));
    fake.lost_echoes.store(usize::MAX, Ordering::SeqCst);
    let start = fake.clock.now().0;
    let mut link = driver(&fake)
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .unwrap();
    assert_eq!(
        written(&fake),
        [
            (70, Some(71)),
            (70, Some(71)),
            (70, Some(71)),
            (55, None),
            (70, Some(54))
        ]
    );
    assert_eq!(
        request_times(&fake),
        [start, start + ECHO_WAIT_US, start + 2 * ECHO_WAIT_US]
    );
    assert_eq!(
        fake.writes.lock().unwrap()[3].0.0 - start,
        ECHO_REQUESTS * ECHO_WAIT_US
    );
    let (echo, samples) = connect_echo(&until_ready(&mut link));
    assert_eq!(echo, None);
    assert!(samples.is_empty());
}

/// A lost request is repeated, and the first answer ends the requests: two lost, the third
/// answered, gives three requests and an echo; one lost gives two.
#[tokio::test(start_paused = true)]
async fn a_lost_request_is_repeated_until_answered() {
    for (lost, requests) in [(1, 2), (2, 3)] {
        let fake = Fake::new(Arc::new(MonotonicClock::default()));
        fake.lost_echoes.store(lost, Ordering::SeqCst);
        let mut link = driver(&fake)
            .connect(&DeviceRef("fake".into()), rider())
            .await
            .unwrap();
        assert_eq!(request_times(&fake).len(), requests, "{lost} lost");
        let (echo, _) = connect_echo(&until_ready(&mut link));
        assert!(echo.is_some(), "{lost} lost");
    }
}

/// Page 25 during the step goes into the `ConnectEcho` (with its FE state), never out as a
/// `Sample` or `Observed`; a copy of the reply is ignored; the step ends as soon as it has the
/// echo and a page 25. A page 16 is passed on as in the rest of the handshake.
#[tokio::test(start_paused = true)]
async fn page_25_in_the_step_is_reported_with_the_echo_and_ends_it() {
    let fake = Fake::new(Arc::new(MonotonicClock::default()));
    let start = fake.clock.now();
    let driver = driver(&fake);
    let connecting = tokio::spawn(driver.connect(&DeviceRef("fake".into()), rider()));
    settle().await;
    // Answered at once: no second request.
    assert_eq!(written(&fake), [(70, Some(71))]);
    // A copy of the reply one slot later, naming another page: ignored.
    tokio::time::advance(Duration::from_millis(100)).await;
    fake.sender
        .send(Ok((
            fake.clock.now(),
            reply(pages(sim(1.0)).unwrap()[0], 0),
        )))
        .unwrap();
    settle().await;
    tokio::time::advance(Duration::from_millis(50)).await;
    fake.sender.send(Ok((fake.clock.now(), page16(3)))).unwrap();
    settle().await;
    tokio::time::advance(Duration::from_millis(50)).await;
    let page25_at = fake.clock.now();
    fake.sender.send(Ok((page25_at, page25(7, 3)))).unwrap();
    settle().await;
    let mut link = connecting.await.unwrap().unwrap();
    assert_eq!(written(&fake), [(70, Some(71)), (55, None), (70, Some(54))]);
    // The step ended on the page 25, well before 0.9 s; page 55 keeps the 250 ms spacing
    // after the request.
    let page55 = fake.writes.lock().unwrap()[1].0.0;
    assert_eq!(page55, start.0 + 250_000);
    let events = until_ready(&mut link);
    let (echo, samples) = connect_echo(&events);
    let echo = echo.unwrap();
    assert_eq!(echo.at, start);
    assert_eq!(
        echo.control,
        Some(ObservedControl::Resistance { half_pct: 0 })
    );
    assert_eq!(samples.len(), 1);
    assert_eq!(samples[0].at, page25_at);
    assert_eq!(samples[0].event_count, Some(7));
    assert_eq!(samples[0].power_w, Some(200));
    assert_eq!(samples[0].fe_state, Some(FeState::InUse));
    let page25_out = events.iter().any(|e| {
        matches!(e, TrainerEvent::Sample(s) if s.has_page25())
            || matches!(e, TrainerEvent::Observed(_))
    });
    assert!(!page25_out, "{events:?}");
    let page16_out: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            TrainerEvent::Sample(s) if s.distance_m.is_some() => Some(s.fe_state),
            _ => None,
        })
        .collect();
    assert_eq!(page16_out, [Some(FeState::InUse)]);
    link.control.send(TrainerCommand::Disconnect).await.unwrap();
    tick().await;
}

/// No control page (48–51) is written before `Ready`, under any number of lost requests and
/// with telemetry arriving: the connect's only writes are page 55 and page-70 requests.
#[tokio::test(start_paused = true)]
async fn no_control_page_is_written_before_ready() {
    for lost in 0..=4 {
        let fake = Fake::new(Arc::new(MonotonicClock::default()));
        fake.lost_echoes.store(lost, Ordering::SeqCst);
        fake.sender
            .send(Ok((fake.clock.now(), page25(1, 3))))
            .unwrap();
        let link = driver(&fake)
            .connect(&DeviceRef("fake".into()), rider())
            .await
            .unwrap();
        let writes = written(&fake);
        assert!(
            writes.iter().all(|(page, _)| matches!(page, 55 | 70)),
            "{lost} lost: {writes:?}"
        );
        assert!(request_times(&fake).len() <= 3, "{lost} lost: {writes:?}");
        // Nothing is written after `Ready` either until the engine's first `SetMode`.
        let count = writes.len();
        for _ in 0..8 {
            tick().await;
        }
        assert_eq!(written(&fake).len(), count);
        drop(link);
    }
}

/// `fe_state` is page 16's and page 25's byte 7 bits 4–6, without the lap bit, on every
/// sample of those pages; reserved codes are kept.
#[test]
fn fe_state_is_decoded_from_page_16_and_page_25() {
    let expected = [
        (0, FeState::Other(0)),
        (1, FeState::Asleep),
        (2, FeState::Ready),
        (3, FeState::InUse),
        (4, FeState::Finished),
        (5, FeState::Other(5)),
        (7, FeState::Other(7)),
    ];
    for (code, state) in expected {
        for bytes in [page25(0, code), page16(code)] {
            let samples: Vec<_> = receive(MonoTime(1), &bytes)
                .into_iter()
                .filter_map(|e| match e {
                    TrainerEvent::Sample(s) => Some(s),
                    _ => None,
                })
                .collect();
            assert_eq!(samples.len(), 1);
            assert_eq!(
                samples[0].fe_state,
                Some(state),
                "page {} code {code}",
                bytes[4]
            );
        }
    }
    // Page 25 with the lap bit set and FE state `READY`.
    let lap = frame([25, 0, 90, 0, 0, 200, 0, 0x80 | (2 << 4)]);
    assert!(matches!(
        receive(MonoTime(1), &lap)[0],
        TrainerEvent::Sample(ref s) if s.fe_state == Some(FeState::Ready)
    ));
}

/// Advance virtual time to `us` after `start`, in 50 ms steps, letting the connect run.
async fn advance_to(fake: &Fake, start: u64, us: u64) {
    while fake.clock.now().0 < start + us {
        tokio::time::advance(Duration::from_millis(50)).await;
        settle().await;
    }
}

/// A link drop inside the observe step (#811): the transport's `Err(Disconnected)` on the
/// notification stream (as `gatt.rs` reports a peripheral's disconnect) fails the connect with
/// it, the peripheral is released once, nothing after the step is written, and the driver
/// admits a new connect.
#[tokio::test(start_paused = true)]
async fn a_link_drop_in_the_observe_step_fails_the_connect_and_releases_it() {
    let fake = Fake::new(Arc::new(MonotonicClock::default()));
    fake.lost_echoes.store(usize::MAX, Ordering::SeqCst);
    let start = fake.clock.now().0;
    let driver = driver(&fake);
    let connecting = tokio::spawn(driver.connect(&DeviceRef("fake".into()), rider()));
    // Between the second and the third request.
    advance_to(&fake, start, 400_000).await;
    assert_eq!(written(&fake), [(70, Some(71)), (70, Some(71))]);
    fake.sender.send(Err(DeviceError::Disconnected)).unwrap();
    settle().await;
    let error = connecting.await.unwrap().err().expect("the connect fails");
    assert_eq!(error, DeviceError::Disconnected);
    assert_eq!(fake.disconnects.load(Ordering::SeqCst), 1);
    assert_eq!(written(&fake), [(70, Some(71)), (70, Some(71))]);
    // Admission is free again: the next connect reaches the (spent) fake transport.
    let again = driver
        .connect(&DeviceRef("fake".into()), rider())
        .await
        .err();
    assert_eq!(
        again,
        Some(DeviceError::ConnectFailed("transport reused".into()))
    );
}

/// A write error inside the observe step (#811), on the first request and on a repeated one:
/// the connect fails with the write's error, the peripheral is released once, and nothing
/// else is written.
#[tokio::test(start_paused = true)]
async fn a_write_error_in_the_observe_step_fails_the_connect_and_releases_it() {
    for failing in [0, 1] {
        let fake = Fake::new(Arc::new(MonotonicClock::default()));
        fake.lost_echoes.store(usize::MAX, Ordering::SeqCst);
        let start = fake.clock.now().0;
        fake.fail.store(failing == 0, Ordering::SeqCst);
        let connecting = tokio::spawn(driver(&fake).connect(&DeviceRef("fake".into()), rider()));
        settle().await;
        if failing == 1 {
            assert_eq!(written(&fake), [(70, Some(71))]);
            fake.fail.store(true, Ordering::SeqCst);
            advance_to(&fake, start, ECHO_WAIT_US).await;
        }
        let error = connecting.await.unwrap().err().expect("the connect fails");
        assert_eq!(
            error,
            DeviceError::Gatt("write rejected".into()),
            "request {failing}"
        );
        assert_eq!(
            fake.disconnects.load(Ordering::SeqCst),
            1,
            "request {failing}"
        );
        assert_eq!(
            written(&fake),
            vec![(70, Some(71)); failing],
            "request {failing}"
        );
    }
}

/// A page 71 that arrives after the observe step but before `Ready` (#811) is a late reply to
/// the step's requests: it describes the trainer before this connect. It is not the echo (the
/// step ended without one and says so), and it is not passed on as an `Observed`, which the
/// following machine would take as a reply of the new link (ADR-0002 §6.1.1: the step's
/// result is reported once, as `ConnectEcho`). The same holds for a late copy after an echo.
#[tokio::test(start_paused = true)]
async fn a_page_71_after_the_observe_step_and_before_ready_is_ignored() {
    for answered in [false, true] {
        let fake = Fake::new(Arc::new(MonotonicClock::default()));
        if !answered {
            fake.lost_echoes.store(usize::MAX, Ordering::SeqCst);
        }
        let start = fake.clock.now().0;
        let connecting = tokio::spawn(driver(&fake).connect(&DeviceRef("fake".into()), rider()));
        // The step ends at 0.9 s and page 55 goes out; the page-54 request is 0.25 s later.
        advance_to(&fake, start, OBSERVE_US + 50_000).await;
        let requests = if answered { 1 } else { 3 };
        let mut expected = vec![(70, Some(71)); requests];
        expected.push((55, None));
        assert_eq!(written(&fake), expected, "answered {answered}");
        let late = fake.clock.now();
        fake.sender.send(Ok((late, frame(POWER_ON_ECHO)))).unwrap();
        settle().await;
        advance_to(&fake, start, OBSERVE_US + 300_000).await;
        let mut link = connecting.await.unwrap().unwrap();
        let events = until_ready(&mut link);
        let (echo, _) = connect_echo(&events);
        assert_eq!(echo.is_some(), answered, "{events:?}");
        assert!(echo.is_none_or(|e| e.at != late), "{events:?}");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, TrainerEvent::Observed(_))),
            "answered {answered}: {events:?}"
        );
        // After `Ready` the reader passes page 71 on as before.
        fake.sender
            .send(Ok((fake.clock.now(), frame(POWER_ON_ECHO))))
            .unwrap();
        settle().await;
        assert!(matches!(
            link.events.try_recv(),
            Ok(TrainerEvent::Observed(o)) if o.source == ObservationSource::Page71Echo
        ));
        link.control.send(TrainerCommand::Disconnect).await.unwrap();
        tick().await;
    }
}
