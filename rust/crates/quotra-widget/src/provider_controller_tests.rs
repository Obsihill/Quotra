use super::*;
use crate::synthetic_controller::{Controller, Notice};

type Fixture = Controller<Raw, Http>;
fn fixture() -> (Fixture, Raw, Http) {
    let (mode, coordinator, raw, http) = setup();
    (Controller::new_test(mode, coordinator), raw, http)
}
fn await_state(c: &Fixture, predicate: impl Fn(&crate::credentials::Pending) -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !c.pending_for_test(Provider::OpenCode).is_some_and(|(p, _)| predicate(p)) {
        assert!(Instant::now() < end, "synthetic pending state timeout");
        thread::yield_now();
    }
}
fn drain<R: RawStore + Send + Sync + 'static, T: Transport + Send + Sync + 'static>(c: &mut Controller<R, T>) -> Vec<Notice> {
    let end = Instant::now() + Duration::from_secs(5);
    let mut notices = Vec::new();
    while c.has_pending() {
        notices.extend(c.poll().unwrap());
        assert!(Instant::now() < end, "synthetic controller timeout");
        thread::sleep(Duration::from_millis(2));
    }
    notices
}
fn action(c: &mut Fixture, a: Action, key: Option<&str>) -> Result<bool, Error> {
    c.start(a, key.map(|s| Zeroizing::new(s.into()))).unwrap();
    let notices = drain(c);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].action, a);
    notices[0].result
}

#[test]
fn both_choices_route_all_actions_and_refresh_only_the_matching_provider() {
    let (mut c, raw, _) = fixture();
    assert!(c.start(Action::Inspect, None).is_err());
    for p in [Provider::CommandCode, Provider::OpenCode] {
        c.select(p).unwrap();
        assert_eq!(action(&mut c, Action::Inspect, None), Ok(false));
        assert_eq!(action(&mut c, Action::Connect, Some(A)), Ok(true));
        wait(c.coordinator(), p, |s| s.primary.is_some());
        assert_eq!(action(&mut c, Action::Inspect, None), Ok(true));
        assert_eq!(action(&mut c, Action::VerifySaved, None), Ok(true));
        assert_eq!(action(&mut c, Action::Disconnect, None), Ok(true));
        wait(c.coordinator(), p, |s| !s.linked && s.primary.is_none());
        assert_eq!(action(&mut c, Action::Inspect, None), Ok(false));
    }
    assert_eq!(raw.0.lock().unwrap().writes, 4);
    c.shutdown();
}

#[test]
fn indeterminate_results_are_visible_and_reconcile_without_retry() {
    for failure in [1, 2] {
        for a in [Action::Connect, Action::Disconnect] {
            let (mut c, raw, _) = fixture();
            c.select(Provider::OpenCode).unwrap();
            assert_eq!(action(&mut c, Action::Connect, Some(A)), Ok(true));
            wait(c.coordinator(), Provider::OpenCode, |s| s.primary.is_some());
            raw.0.lock().unwrap().failure = failure;
            assert_eq!(action(&mut c, a, (a == Action::Connect).then_some(B)), Err(Error::Indeterminate));
            let expected = if a == Action::Disconnect && failure == 2 { None }
                else if a == Action::Connect && failure == 2 { Some(0.8) } else { Some(0.2) };
            wait(c.coordinator(), Provider::OpenCode, |s| match expected {
                None => !s.linked && s.primary.is_none(),
                Some(v) => s.primary.as_ref().is_some_and(|x| (x.used - v).abs() < 1e-9),
            });
            assert_eq!(raw.0.lock().unwrap().writes, 2);
            c.shutdown();
        }
    }
}

#[test]
fn cancel_and_reselection_suppress_stale_notice_but_reconcile_admitted_mutation() {
    let (mut c, raw, http) = fixture();
    c.select(Provider::OpenCode).unwrap();
    let (entered, release) = http.pause();
    c.start(Action::Connect, Some(Zeroizing::new(A.into()))).unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    for _ in 0..10 { c.coordinator().tick(); assert!(!c.coordinator().state().providers.iter().find(|s| s.catalog.id == "opencode-go").unwrap().linked); }
    c.cancel().unwrap();
    assert!(c.start(Action::Inspect, None).is_err());
    c.select(Provider::CommandCode).unwrap();
    c.start(Action::Inspect, None).unwrap();
    c.select(Provider::OpenCode).unwrap(); // A -> B -> A must remain stale
    assert!(c.start(Action::Inspect, None).is_err());
    release.send(()).unwrap();
    assert!(drain(&mut c).is_empty());
    assert_eq!(raw.0.lock().unwrap().writes, 1);
    wait(c.coordinator(), Provider::OpenCode, |s| s.primary.is_some());
    assert_eq!(action(&mut c, Action::Inspect, None), Ok(true));
    c.shutdown();
}

#[test]
fn early_wake_reselection_reconciles_only_after_confirmed_repost() {
    for close_on_retry in [false, true] {
        let (mut c, raw, _) = fixture();
        c.select(Provider::OpenCode).unwrap();
        let (entered, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let mut attempts = 0;
        c.start_notifying(Action::Connect, Some(Zeroizing::new(A.into())), move || {
            attempts += 1;
            let _ = entered.send(attempts);
            if attempts == 1 { return wait.recv_timeout(Duration::from_secs(5)).is_ok(); }
            !close_on_retry
        }).unwrap();
        assert_eq!(ready.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        assert!(c.poll().unwrap().is_empty());
        assert!(c.has_pending());
        c.cancel().unwrap();
        c.select(Provider::CommandCode).unwrap();
        c.select(Provider::OpenCode).unwrap();
        assert!(!c.coordinator().state().providers.iter().find(|p| p.catalog.id == "opencode-go").unwrap().linked);
        release.send(()).unwrap();
        assert!(ready.recv_timeout(Duration::from_secs(5)).unwrap() >= 2);
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            match c.poll() {
                Ok(notices) => {
                    assert!(notices.is_empty());
                    if !c.has_pending() { assert!(!close_on_retry); break; }
                }
                Err(Error::Unavailable) => { assert!(close_on_retry); break; }
                Err(_) => panic!("unexpected synthetic controller error"),
            }
            assert!(Instant::now() < end, "synthetic wake timeout");
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(raw.0.lock().unwrap().writes, 1);
        assert_eq!(c.coordinator().state().providers.iter().find(|p| p.catalog.id == "opencode-go").unwrap().linked, !close_on_retry);
        if close_on_retry { assert!(c.select(Provider::OpenCode).is_err()); }
        c.shutdown();
    }
}

#[test]
fn accepted_but_discarded_wake_times_out_without_reconciliation() {
    let (mut c, raw, _) = fixture();
    c.select(Provider::OpenCode).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let (accepted, received) = mpsc::channel();
    // Simulate a dispatcher that accepts the post but never runs its callback.
    c.start_notifying_until(Action::Connect, Some(Zeroizing::new(A.into())), deadline, move || {
        accepted.send(()).unwrap(); true
    }).unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    await_state(&c, |p| p.ready_for_test());
    assert_eq!(c.check_deadlines(deadline - Duration::from_nanos(1)), Ok(()));
    assert!(c.has_pending());
    assert_eq!(raw.0.lock().unwrap().writes, 1);
    assert!(!c.coordinator().state().providers.iter().find(|p| p.catalog.id == "opencode-go").unwrap().linked);
    assert_eq!(c.check_deadlines(deadline), Err(Error::Unavailable));
    assert_eq!(c.poll(), Err(Error::Unavailable));
    assert_eq!(c.check_deadlines(deadline), Err(Error::Unavailable));
    assert!(c.select(Provider::OpenCode).is_err());
    assert!(c.start(Action::Inspect, None).is_err());
    assert!(!c.coordinator().state().providers.iter().find(|p| p.catalog.id == "opencode-go").unwrap().linked);
    c.shutdown();
    assert_eq!(c.poll(), Err(Error::Unavailable));
}

#[test]
fn early_retry_exhaustion_is_observed_by_independent_deadline_check() {
    let (mut c, raw, _) = fixture();
    c.select(Provider::OpenCode).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let (entered, ready) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let mut attempts = 0;
    c.start_notifying_until(Action::Connect, Some(Zeroizing::new(A.into())), deadline, move || {
        attempts += 1;
        entered.send(attempts).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).is_ok()
    }).unwrap();
    for attempt in 1..=MAX_WAKE_ATTEMPTS {
        assert_eq!(ready.recv_timeout(Duration::from_secs(5)).unwrap(), attempt);
        assert!(c.poll().unwrap().is_empty());
        release.send(()).unwrap();
    }
    await_state(&c, |p| p.closed_for_test());
    // No further wake is sent after the eighth accepted early post.
    assert!(ready.try_recv().is_err());
    assert_eq!(raw.0.lock().unwrap().writes, 1);
    assert!(c.has_pending());
    assert_eq!(c.check_deadlines(deadline), Err(Error::Unavailable));
    assert_eq!(c.poll(), Err(Error::Unavailable));
    assert!(!c.coordinator().state().providers.iter().find(|p| p.catalog.id == "opencode-go").unwrap().linked);
    c.shutdown();
}

#[test]
fn old_deadline_does_not_fault_completed_or_later_work() {
    let (mut c, _, _) = fixture();
    c.select(Provider::OpenCode).unwrap();
    let first = Instant::now() + Duration::from_secs(60);
    let second = first + Duration::from_secs(60);
    let (wake, received) = mpsc::channel();
    c.start_notifying_until(Action::Inspect, None, first, move || wake.send(()).is_ok()).unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    await_state(&c, |p| p.ready_for_test());
    assert_eq!(c.poll().unwrap().len(), 1);
    assert_eq!(c.check_deadlines(first), Ok(()));
    let (wake, received) = mpsc::channel();
    c.start_notifying_until(Action::Inspect, None, second, move || wake.send(()).is_ok()).unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    await_state(&c, |p| p.ready_for_test());
    assert_eq!(c.check_deadlines(first), Ok(()));
    assert_eq!(c.poll().unwrap().len(), 1);
    c.shutdown();
}

#[test]
fn deadline_closes_admission_while_fake_verification_is_blocked() {
    let (mut c, raw, http) = fixture();
    c.select(Provider::OpenCode).unwrap();
    let (entered, release) = http.pause();
    let deadline = Instant::now() + Duration::from_secs(60);
    let (wake, received) = mpsc::channel();
    c.start_notifying_until(Action::Connect, Some(Zeroizing::new(A.into())), deadline, move || wake.send(()).is_ok()).unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(c.check_deadlines(deadline), Err(Error::Unavailable));
    assert_eq!(raw.0.lock().unwrap().writes, 0);
    release.send(()).unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(raw.0.lock().unwrap().writes, 0);
    assert_eq!(c.poll(), Err(Error::Unavailable));
    c.shutdown();
}

#[test]
fn deadline_during_admitted_write_suppresses_queued_and_late_work() {
    #[derive(Clone)] struct Blocking { raw: Raw, gate: Gate }
    impl RawReader for Blocking {
        fn read(&self, p: Target) -> Result<Option<Zeroizing<Vec<u8>>>, ReadError> { self.raw.read(p) }
    }
    impl RawStore for Blocking {
        fn write(&self, p: Target, blob: &[u8]) -> Result<(), Indeterminate> {
            let (entered, release) = self.gate.lock().unwrap().take().ok_or(Indeterminate)?;
            entered.send(()).map_err(|_| Indeterminate)?;
            release.recv_timeout(Duration::from_secs(5)).map_err(|_| Indeterminate)?;
            self.raw.write(p, blob)
        }
        fn delete(&self, p: Target) -> Result<(), Indeterminate> { self.raw.delete(p) }
    }
    let raw = Raw::default();
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let backend = Blocking { raw: raw.clone(), gate: Arc::new(Mutex::new(Some((entered_tx, release_rx)))) };
    let mode = CredentialMode::new(backend, Http::default()).unwrap();
    let catalog = ["commandcode", "opencode-go"].into_iter().map(|id| CatalogEntry { id: id.into(), ..Default::default() }).collect();
    let sources = [Provider::CommandCode, Provider::OpenCode].into_iter().map(|p| (id(p).into(), mode.source(p))).collect();
    let coordinator = Coordinator::new_without_sampling(catalog, sources, Arc::new(SystemClock::default())).unwrap();
    let mut c = Controller::new_test(mode, coordinator);
    let deadline = Instant::now() + Duration::from_secs(60);
    let (wake, received) = mpsc::channel();
    c.select(Provider::OpenCode).unwrap();
    c.start_notifying_until(Action::Connect, Some(Zeroizing::new(A.into())), deadline, move || wake.send(()).is_ok()).unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    c.select(Provider::CommandCode).unwrap();
    c.start(Action::Connect, Some(Zeroizing::new(B.into()))).unwrap();
    assert_eq!(c.check_deadlines(deadline), Err(Error::Unavailable));
    assert_eq!(raw.0.lock().unwrap().writes, 0);
    release.send(()).unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(raw.0.lock().unwrap().writes, 1);
    assert!(!raw.0.lock().unwrap().values.contains_key(&Target::CommandCode));
    assert_eq!(c.poll(), Err(Error::Unavailable));
    for provider in ["commandcode", "opencode-go"] {
        assert!(!c.coordinator().state().providers.iter().find(|p| p.catalog.id == provider).unwrap().linked);
    }
    c.shutdown();
}

#[test]
fn suspended_source_discards_old_completion_until_controller_resumes_it() {
    struct Notify { source: Arc<dyn UsageSource>, done: mpsc::Sender<()> }
    impl UsageSource for Notify {
        fn fetch(&self, cancel: &quotra_runtime::CancellationToken) -> Result<quotra_providers::ProviderSnapshot, quotra_runtime::FetchError> {
            let value = self.source.fetch(cancel); let _ = self.done.send(()); value
        }
    }
    let (mode, coordinator, _, http) = setup();
    let (done, old_done) = mpsc::channel();
    let mut c = Controller::new_test(mode, coordinator);
    c.select(Provider::OpenCode).unwrap();
    assert_eq!(action(&mut c, Action::Connect, Some(A)), Ok(true));
    wait(c.coordinator(), Provider::OpenCode, |s| s.primary.is_some());
    // Use the same underlying source but observe completion of the old fetch.
    let wrapped = Arc::new(Notify { source: c.source_for_test(Provider::OpenCode), done });
    c.coordinator().set_source("opencode-go", Some(wrapped)).unwrap();
    let (old_entered, old_release) = http.pause();
    c.coordinator().tick(); old_entered.recv_timeout(Duration::from_secs(5)).unwrap();
    let (new_entered, new_release) = http.pause();
    c.start(Action::Connect, Some(Zeroizing::new(B.into()))).unwrap();
    new_entered.recv_timeout(Duration::from_secs(5)).unwrap();
    old_release.send(()).unwrap(); old_done.recv_timeout(Duration::from_secs(5)).unwrap();
    for _ in 0..30 {
        c.coordinator().tick();
        let state = c.coordinator().state();
        let p = state.providers.iter().find(|p| p.catalog.id == "opencode-go").unwrap();
        assert!(!p.linked && p.primary.is_none());
        thread::sleep(Duration::from_millis(2));
    }
    new_release.send(()).unwrap();
    assert_eq!(drain(&mut c), [Notice { provider: Provider::OpenCode, action: Action::Connect, result: Ok(true) }]);
    wait(c.coordinator(), Provider::OpenCode, |s| s.primary.as_ref().is_some_and(|v| (v.used - 0.8).abs() < 1e-9));
    c.shutdown();
}

#[test]
fn stop_during_admitted_write_suppresses_late_results_without_claiming_cancellation() {
    #[derive(Clone)] struct Blocking { raw: Raw, gate: Gate, finished: mpsc::Sender<()> }
    impl RawReader for Blocking {
        fn read(&self, p: Target) -> Result<Option<Zeroizing<Vec<u8>>>, ReadError> { self.raw.read(p) }
    }
    impl RawStore for Blocking {
        fn write(&self, p: Target, blob: &[u8]) -> Result<(), Indeterminate> {
            let (entered, release) = self.gate.lock().unwrap().take().ok_or(Indeterminate)?;
            entered.send(()).map_err(|_| Indeterminate)?;
            release.recv_timeout(Duration::from_secs(5)).map_err(|_| Indeterminate)?;
            let result = self.raw.write(p, blob); let _ = self.finished.send(()); result
        }
        fn delete(&self, p: Target) -> Result<(), Indeterminate> { self.raw.delete(p) }
    }
    let raw = Raw::default();
    let (entered_tx, entered) = mpsc::channel(); let (release, release_rx) = mpsc::channel();
    let (finished_tx, finished) = mpsc::channel();
    let backend = Blocking { raw: raw.clone(), gate: Arc::new(Mutex::new(Some((entered_tx, release_rx)))), finished: finished_tx };
    let mode = CredentialMode::new(backend, Http::default()).unwrap();
    let catalog = ["commandcode", "opencode-go"].into_iter().map(|id| CatalogEntry { id: id.into(), ..Default::default() }).collect();
    let sources = [Provider::CommandCode, Provider::OpenCode].into_iter().map(|p| (id(p).into(), mode.source(p))).collect();
    let coordinator = Coordinator::new_without_sampling(catalog, sources, Arc::new(SystemClock::default())).unwrap();
    let mut c = Controller::new_test(mode, coordinator);
    c.select(Provider::OpenCode).unwrap();
    c.start(Action::Connect, Some(Zeroizing::new(A.into()))).unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    c.select(Provider::CommandCode).unwrap(); c.start(Action::Inspect, None).unwrap();
    let before = Instant::now(); c.shutdown();
    assert!(before.elapsed() < Duration::from_secs(2));
    assert!(c.poll().unwrap().is_empty());
    assert!(c.select(Provider::OpenCode).is_err());
    assert!(c.start(Action::Inspect, None).is_err());
    assert_eq!(raw.0.lock().unwrap().writes, 0);
    release.send(()).unwrap(); finished.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(raw.0.lock().unwrap().writes, 1);
    assert!(c.poll().unwrap().is_empty());
}
