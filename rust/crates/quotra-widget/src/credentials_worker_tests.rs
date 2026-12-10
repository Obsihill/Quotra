use super::*;

#[test]
fn stop_rejects_new_raw_and_transport_admissions() {
    let stopped = Arc::new(AtomicBool::new(true));
    let raw = Raw::default();
    let guarded = GuardedRaw { inner: raw.clone(), stopped: stopped.clone() };
    assert!(matches!(guarded.read(Target::OpenCodeGo), Err(ReadError::Unavailable)));
    assert!(guarded.write(Target::OpenCodeGo, b"synthetic-only").is_err());
    assert!(guarded.delete(Target::OpenCodeGo).is_err());
    assert_eq!(raw.0.lock().unwrap().writes, 0);
    let transport = GuardedTransport { inner: Http::default(), stopped };
    let request = Request { url: "https://opencode.ai/zen/go/v1/usage", bearer: A, user_agent: None, originator: None, account_id: None, timeout: Duration::from_secs(1) };
    assert!(transport.get(request).is_err());
}

#[test]
fn deadline_admission_close_does_not_acquire_the_queue_mutex() {
    let (mut mode, mut coordinator, _, _) = setup();
    let queue = mode.queue.clone();
    let (entered, ready) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let locked = queue.clone();
    let holder = thread::spawn(move || {
        let _guard = locked.jobs.lock().unwrap();
        entered.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).is_ok()
    });
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    mode.close_admission();
    assert!(queue.stopped.load(Ordering::SeqCst));
    let _ = release.send(());
    assert!(holder.join().unwrap(), "admission close waited for queue lock");
    assert!(mode.begin(&coordinator, Provider::OpenCode, Action::Inspect, None).is_err());
    mode.stop();
    coordinator.shutdown();
}

#[test]
fn oversized_candidate_is_rejected_before_reservation_or_mutation() {
    let (mut mode, mut c, raw, _) = setup();
    let size = quotra_credential_store::MAX_BLOB_BYTES - quotra_credential_store::MAGIC.len() + 1;
    let result = mode.begin(&c, Provider::OpenCode, Action::Connect, Some(Zeroizing::new("x".repeat(size))));
    assert!(matches!(result, Err(Error::InvalidKey)));
    assert_eq!(run(&mut mode, &c, Provider::OpenCode, Action::Inspect, None), Ok(false));
    assert_eq!(raw.0.lock().unwrap().writes, 0);
    mode.stop(); c.shutdown();
}

#[test]
fn submit_and_poll_do_not_wait_for_paused_verification() {
    let (mut mode, mut c, raw, http) = setup();
    let (entered, release) = http.pause();
    let work = mode.begin(&c, Provider::OpenCode, Action::Connect, Some(Zeroizing::new(A.into()))).ok().unwrap();
    let mut pending = work.submit().unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(pending.poll(), Ok(None)));
    assert_eq!(raw.0.lock().unwrap().writes, 0);
    release.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    let completion = loop {
        if let Some(value) = pending.poll().unwrap() { break value; }
        assert!(Instant::now() < end, "synthetic completion timeout");
        thread::sleep(Duration::from_millis(2));
    };
    assert!(matches!(pending.poll(), Err(Error::AlreadyUsed)));
    assert_eq!(mode.complete(&c, completion), Some(Ok(true)));
    assert_eq!(raw.0.lock().unwrap().writes, 1);
    mode.stop(); c.shutdown();
}

#[test]
fn notification_follows_queued_result_and_worker_is_not_ui_thread() {
    let (mut mode, mut c, raw, _) = setup();
    let ui = thread::current().id();
    let (tx, rx) = mpsc::channel();
    let work = mode.begin(&c, Provider::OpenCode, Action::Connect, Some(Zeroizing::new(A.into()))).unwrap();
    let mut pending = work.submit_notifying(move || tx.send(thread::current().id()).is_ok()).unwrap();
    assert_ne!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), ui);
    let end = Instant::now() + Duration::from_secs(5);
    let completion = loop {
        if let Some(completion) = pending.poll().unwrap() { break completion; }
        assert!(Instant::now() < end, "synthetic completion timeout");
        thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(mode.complete(&c, completion), Some(Ok(true)));
    assert_eq!(raw.0.lock().unwrap().writes, 1);
    assert!(c.state().providers.iter().find(|p| p.catalog.id == "opencode-go").unwrap().linked);
    mode.stop(); c.shutdown();
}

#[test]
fn failed_notification_fails_closed_after_mutation() {
    let (mut mode, mut c, raw, _) = setup();
    let work = mode.begin(&c, Provider::OpenCode, Action::Connect, Some(Zeroizing::new(A.into()))).unwrap();
    let mut pending = work.submit_notifying(|| false).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while !mode.queue.stopped.load(Ordering::SeqCst) {
        assert!(Instant::now() < end, "notification failure timeout");
        thread::sleep(Duration::from_millis(2));
    }
    assert!(matches!(pending.poll(), Err(Error::Unavailable)));
    assert_eq!(raw.0.lock().unwrap().writes, 1);
    assert!(!c.state().providers.iter().find(|p| p.catalog.id == "opencode-go").unwrap().linked);
    assert!(mode.begin(&c, Provider::CommandCode, Action::Inspect, None).is_err());
    mode.stop(); c.shutdown();
}

#[test]
fn independent_poll_cannot_reconcile_before_a_later_notification_failure() {
    let (mut mode, mut c, raw, _) = setup();
    let (entered, ready) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let work = mode.begin(&c, Provider::OpenCode, Action::Connect, Some(Zeroizing::new(A.into()))).unwrap();
    let mut pending = work.submit_notifying(move || { entered.send(()).unwrap(); wait.recv_timeout(Duration::from_secs(5)).unwrap(); false }).unwrap();
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(pending.poll(), Ok(None)));
    assert_eq!(raw.0.lock().unwrap().writes, 1);
    assert!(!c.state().providers.iter().find(|p| p.catalog.id == "opencode-go").unwrap().linked);
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !mode.queue.stopped.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "notification failure timeout");
        thread::sleep(Duration::from_millis(2));
    }
    assert!(matches!(pending.poll(), Err(Error::Unavailable)));
    assert!(!c.state().providers.iter().find(|p| p.catalog.id == "opencode-go").unwrap().linked);
    assert!(mode.begin(&c, Provider::OpenCode, Action::Inspect, None).is_err());
    mode.stop(); c.shutdown();
}

#[test]
fn early_poll_followed_by_panicking_notification_fails_closed() {
    let (mut mode, mut c, raw, _) = setup();
    let (entered, ready) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let work = mode.begin(&c, Provider::OpenCode, Action::Connect, Some(Zeroizing::new(A.into()))).unwrap();
    let mut pending = work.submit_notifying(move || {
        entered.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        panic!("synthetic wake panic");
    }).unwrap();
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(pending.poll(), Ok(None)));
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !mode.queue.stopped.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "panicking notification timeout");
        thread::yield_now();
    }
    assert!(matches!(pending.poll(), Err(Error::Unavailable)));
    assert_eq!(raw.0.lock().unwrap().writes, 1);
    assert!(!c.state().providers.iter().find(|p| p.catalog.id == "opencode-go").unwrap().linked);
    mode.stop(); c.shutdown();
}

#[test]
fn early_poll_reposts_until_a_confirmed_wake_and_reconciles_once() {
    let (mut mode, mut c, raw, _) = setup();
    let (entered, ready) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let mut attempts = 0;
    let work = mode.begin(&c, Provider::OpenCode, Action::Connect, Some(Zeroizing::new(A.into()))).unwrap();
    let mut pending = work.submit_notifying(move || {
        attempts += 1;
        entered.send(attempts).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap_or(false)
    }).unwrap();
    assert_eq!(ready.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
    assert!(matches!(pending.poll(), Ok(None)));
    assert!(matches!(pending.poll(), Ok(None)));
    release.send(true).unwrap();
    assert_eq!(ready.recv_timeout(Duration::from_secs(5)).unwrap(), 2);
    release.send(true).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while pending.state.load(Ordering::SeqCst) != READY {
        assert!(Instant::now() < end, "confirmed post timeout");
        thread::yield_now();
    }
    let completion = pending.poll().unwrap().unwrap();
    assert_eq!(mode.complete(&c, completion), Some(Ok(true)));
    assert!(matches!(pending.poll(), Err(Error::AlreadyUsed)));
    assert_eq!(raw.0.lock().unwrap().writes, 1);
    assert!(c.state().providers.iter().find(|p| p.catalog.id == "opencode-go").unwrap().linked);
    mode.stop(); c.shutdown();
}

#[test]
fn failed_retry_or_early_poll_exhaustion_never_publishes() {
    for exhaust in [false, true] {
        let (mut mode, mut c, raw, _) = setup();
        let (entered, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let mut attempts = 0;
        let work = mode.begin(&c, Provider::OpenCode, Action::Connect, Some(Zeroizing::new(A.into()))).unwrap();
        let mut pending = work.submit_notifying(move || {
            attempts += 1;
            entered.send(attempts).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap_or(false)
        }).unwrap();
        let count = if exhaust { MAX_WAKE_ATTEMPTS } else { 2 };
        for attempt in 1..=count {
            assert_eq!(ready.recv_timeout(Duration::from_secs(5)).unwrap(), attempt);
            assert!(matches!(pending.poll(), Ok(None)));
            release.send(exhaust || attempt == 1).unwrap();
        }
        let end = Instant::now() + Duration::from_secs(5);
        while !mode.queue.stopped.load(Ordering::SeqCst) {
            assert!(Instant::now() < end, "failed retry timeout");
            thread::yield_now();
        }
        assert!(matches!(pending.poll(), Err(Error::Unavailable)));
        assert_eq!(raw.0.lock().unwrap().writes, 1);
        assert!(!c.state().providers.iter().find(|p| p.catalog.id == "opencode-go").unwrap().linked);
        mode.stop(); c.shutdown();
    }
}

#[test]
fn shutdown_during_post_does_not_publish_an_admitted_write() {
    let (mut mode, mut c, raw, _) = setup();
    let (entered, ready) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let work = mode.begin(&c, Provider::OpenCode, Action::Connect, Some(Zeroizing::new(A.into()))).unwrap();
    let mut pending = work.submit_notifying(move || {
        entered.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).is_ok()
    }).unwrap();
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(pending.poll(), Ok(None)));
    mode.stop();
    release.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while pending.state.load(Ordering::SeqCst) != CLOSED {
        assert!(Instant::now() < end, "shutdown post timeout");
        thread::yield_now();
    }
    assert!(matches!(pending.poll(), Err(Error::Unavailable)));
    assert_eq!(raw.0.lock().unwrap().writes, 1);
    assert!(!c.state().providers.iter().find(|p| p.catalog.id == "opencode-go").unwrap().linked);
    c.shutdown();
}

#[test]
fn shutdown_during_successful_post_rejects_even_an_already_ready_reply() {
    let (mut mode, mut c, raw, _) = setup();
    let (entered, ready) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let work = mode.begin(&c, Provider::OpenCode, Action::Connect, Some(Zeroizing::new(A.into()))).unwrap();
    let mut pending = work.submit_notifying(move || {
        entered.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).is_ok()
    }).unwrap();
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    mode.stop();
    release.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while pending.state.load(Ordering::SeqCst) != READY {
        assert!(Instant::now() < end, "successful post timeout");
        thread::yield_now();
    }
    assert!(matches!(pending.poll(), Err(Error::Unavailable)));
    assert_eq!(raw.0.lock().unwrap().writes, 1);
    assert!(!c.state().providers.iter().find(|p| p.catalog.id == "opencode-go").unwrap().linked);
    c.shutdown();
}

#[test]
fn stopped_queue_disconnects_and_notifies_outside_its_lock() {
    let queue = Arc::new(Queue { jobs: Mutex::new(VecDeque::new()), wake: Condvar::new(), stopped: Arc::new(AtomicBool::new(false)) });
    let owner = Arc::new(());
    let (tx, rx) = mpsc::channel();
    let mut pending = Vec::new();
    for provider in [Provider::CommandCode, Provider::OpenCode] {
        let work = Work { queue: queue.clone(), ticket: UiTicket { owner: owner.clone(), provider, action: Action::Connect, generation: 1 }, key: Some(Zeroizing::new(A.into())) };
        let tx = tx.clone(); let queue = queue.clone();
        pending.push(work.submit_notifying(move || {
            let unlocked = queue.jobs.try_lock().is_ok();
            tx.send(unlocked).is_ok()
        }).unwrap());
    }
    queue.stop();
    for _ in 0..2 { assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap()); }
    for item in &mut pending { assert!(matches!(item.poll(), Err(Error::Unavailable))); }
}

#[test]
fn worker_panic_disconnects_and_wakes_the_waiting_ui() {
    struct PanicStore(Raw);
    impl RawReader for PanicStore {
        fn read(&self, p: Target) -> Result<Option<Zeroizing<Vec<u8>>>, ReadError> { self.0.read(p) }
    }
    impl RawStore for PanicStore {
        fn write(&self, _p: Target, _blob: &[u8]) -> Result<(), Indeterminate> { panic!("synthetic worker panic") }
        fn delete(&self, p: Target) -> Result<(), Indeterminate> { self.0.delete(p) }
    }
    let mut mode = CredentialMode::new(PanicStore(Raw::default()), Http::default()).unwrap();
    let catalog = ["commandcode", "opencode-go"].into_iter().map(|id| CatalogEntry { id: id.into(), ..Default::default() }).collect();
    let sources = [Provider::CommandCode, Provider::OpenCode].into_iter().map(|p| (id(p).into(), mode.source(p))).collect();
    let mut c = Coordinator::new_without_sampling(catalog, sources, Arc::new(SystemClock::default())).unwrap();
    let (tx, rx) = mpsc::channel();
    let work = mode.begin(&c, Provider::CommandCode, Action::Connect, Some(Zeroizing::new(A.into()))).ok().unwrap();
    let mut pending = work.submit_notifying(move || tx.send(()).is_ok()).unwrap();
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(pending.poll(), Err(Error::Unavailable)));
    assert!(mode.queue.stopped.load(Ordering::SeqCst));
    c.shutdown();
}

#[test]
fn stop_drains_and_notifies_even_when_the_queue_lock_is_poisoned() {
    let queue = Arc::new(Queue { jobs: Mutex::new(VecDeque::new()), wake: Condvar::new(), stopped: Arc::new(AtomicBool::new(false)) });
    let (wake_tx, wake_rx) = mpsc::channel();
    let work = Work { queue: queue.clone(), ticket: UiTicket { owner: Arc::new(()), provider: Provider::OpenCode, action: Action::Connect, generation: 1 }, key: Some(Zeroizing::new(A.into())) };
    let mut pending = work.submit_notifying(move || wake_tx.send(()).is_ok()).unwrap();
    let poison = queue.clone();
    assert!(std::thread::spawn(move || { let _guard = poison.jobs.lock().unwrap(); panic!("synthetic poison"); }).join().is_err());
    queue.stop();
    wake_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(pending.poll(), Err(Error::Unavailable)));
    assert!(queue.jobs.lock().err().unwrap().into_inner().is_empty());
}

#[test]
fn bounded_queue_rejects_overflow_and_stop_discards_queued_jobs() {
    // Deliberately construct the queue without a worker so capacity is deterministic.
    // Normal UI reservations are even stricter: one ticket per provider.
    let queue = Arc::new(Queue {
        jobs: Mutex::new(VecDeque::new()),
        wake: Condvar::new(),
        stopped: Arc::new(AtomicBool::new(false)),
    });
    let owner = Arc::new(());
    let make_work = || Work {
        queue: queue.clone(),
        ticket: UiTicket { owner: owner.clone(), provider: Provider::OpenCode, action: Action::Connect, generation: 1 },
        key: Some(Zeroizing::new(A.into())),
    };
    let mut first = make_work().submit().unwrap();
    let mut second = make_work().submit().unwrap();
    assert!(matches!(make_work().submit(), Err(Error::Unavailable)));
    assert_eq!(queue.jobs.lock().unwrap().len(), QUEUE_CAPACITY);
    queue.stop();
    assert!(queue.jobs.lock().unwrap().is_empty());
    assert!(matches!(first.poll(), Err(Error::Unavailable)));
    assert!(matches!(second.poll(), Err(Error::Unavailable)));
    assert!(matches!(make_work().submit(), Err(Error::Unavailable)));
}

#[test]
fn another_mode_cannot_accept_a_completion_with_matching_generation() {
    let (mut first, mut first_coordinator, _, _) = setup();
    let (mut second, mut second_coordinator, _, _) = setup();
    let first_work = first.begin(&first_coordinator, Provider::OpenCode, Action::Connect, Some(Zeroizing::new(A.into()))).ok().unwrap();
    let second_work = second.begin(&second_coordinator, Provider::OpenCode, Action::Connect, Some(Zeroizing::new(B.into()))).ok().unwrap();
    let completion = first_work.run();
    let foreign = Completion { ticket: completion.ticket.clone(), result: completion.result, deliverable: true };
    assert_eq!(second.complete(&second_coordinator, foreign), None);
    assert!(second.begin(&second_coordinator, Provider::OpenCode, Action::Inspect, None).is_err());
    for _ in 0..10 { second_coordinator.tick(); }
    assert!(!second_coordinator.state().providers.iter().find(|s| s.catalog.id == id(Provider::OpenCode)).unwrap().linked);
    assert_eq!(first.complete(&first_coordinator, completion), Some(Ok(true)));
    assert_eq!(second.complete(&second_coordinator, second_work.run()), Some(Ok(true)));
    first.stop(); second.stop(); first_coordinator.shutdown(); second_coordinator.shutdown();
}

fn queued(queue: &Queue) {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if !queue.jobs.lock().unwrap().is_empty() { return; }
        assert!(Instant::now() < end, "synthetic queue timeout");
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn stopped_during_admitted_write_returns_before_release_and_discards_other_provider() {
    #[derive(Clone)]
    struct Block { inner: Raw, gate: Gate }
    impl RawReader for Block {
        fn read(&self, p: Target) -> Result<Option<Zeroizing<Vec<u8>>>, ReadError> { self.inner.read(p) }
    }
    impl RawStore for Block {
        fn write(&self, p: Target, blob: &[u8]) -> Result<(), Indeterminate> {
            if let Some((entered, release)) = self.gate.lock().unwrap().take() {
                entered.send(()).unwrap();
                release.recv_timeout(Duration::from_secs(5)).map_err(|_| Indeterminate)?;
            }
            self.inner.write(p, blob)
        }
        fn delete(&self, p: Target) -> Result<(), Indeterminate> { self.inner.delete(p) }
    }
    let raw = Raw::default();
    let (entered, entering) = mpsc::channel(); let (release, released) = mpsc::channel();
    let block = Block { inner: raw.clone(), gate: Arc::new(Mutex::new(Some((entered, released)))) };
    let (stopped, stopped_rx) = mpsc::channel();
    let lease = Arc::new(AtomicBool::new(false));
    let ui_lease = lease.clone();
    let ui = thread::spawn(move || {
        let mut mode = CredentialMode::with_lease(block, Http::default(), ui_lease).unwrap();
        let catalog = ["commandcode", "opencode-go"].into_iter().map(|id| CatalogEntry { id: id.into(), ..Default::default() }).collect();
        let sources = [Provider::CommandCode, Provider::OpenCode].into_iter().map(|p| (id(p).into(), mode.source(p))).collect();
        let mut c = Coordinator::new(catalog, sources, Arc::new(UsageHistory::new()), Arc::new(SystemClock::default())).unwrap();
        let first = mode.begin(&c, Provider::OpenCode, Action::Connect, Some(Zeroizing::new(A.into()))).ok().unwrap();
        let first = thread::spawn(move || first.run());
        entering.recv_timeout(Duration::from_secs(5)).unwrap();
        // Reserving another provider must not touch the settings mutex held by the first write.
        let second = mode.begin(&c, Provider::CommandCode, Action::Connect, Some(Zeroizing::new(B.into()))).ok().unwrap();
        let second = thread::spawn(move || second.run());
        queued(&mode.queue);
        mode.stop();
        assert!(mode.queue.jobs.lock().unwrap().is_empty());
        assert_eq!(mode.complete(&c, second.join().unwrap()), None);
        assert!(mode.begin(&c, Provider::CommandCode, Action::Inspect, None).is_err());
        stopped.send(()).unwrap();
        assert_eq!(mode.complete(&c, first.join().unwrap()), None);
        c.shutdown();
    });
    // A timeout is failure, not evidence that cancellation interrupted the write.
    stopped_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(raw.0.lock().unwrap().writes, 0);
    assert!(CredentialMode::with_lease(raw.clone(), Http::default(), lease.clone()).is_err());
    release.send(()).unwrap();
    ui.join().unwrap();
    assert_eq!(raw.0.lock().unwrap().writes, 1);
    assert!(!raw.0.lock().unwrap().values.contains_key(&Target::CommandCode));
    let end = Instant::now() + Duration::from_secs(5);
    while lease.load(Ordering::SeqCst) {
        assert!(Instant::now() < end, "worker lease not released");
        thread::sleep(Duration::from_millis(2));
    }
    let mut replacement = CredentialMode::with_lease(raw, Http::default(), lease).unwrap();
    replacement.stop();
}

#[test]
fn worker_serializes_both_providers_and_stale_completion_cannot_reopen_source() {
    let (mut mode, mut c, raw, http) = setup();
    let (entered, release) = http.pause();
    let first = mode.begin(&c, Provider::OpenCode, Action::Connect, Some(Zeroizing::new(A.into()))).ok().unwrap();
    let first = thread::spawn(move || first.run());
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    let second = mode.begin(&c, Provider::CommandCode, Action::Connect, Some(Zeroizing::new(B.into()))).ok().unwrap();
    let second = thread::spawn(move || second.run());
    queued(&mode.queue);
    assert_eq!(raw.0.lock().unwrap().writes, 0);
    release.send(()).unwrap();
    let completion = first.join().unwrap();
    let stale = Completion { ticket: completion.ticket.clone(), result: completion.result, deliverable: true };
    assert_eq!(mode.complete(&c, completion), Some(Ok(true)));
    assert_eq!(mode.complete(&c, second.join().unwrap()), Some(Ok(true)));
    let next = mode.begin(&c, Provider::OpenCode, Action::Disconnect, None).ok().unwrap();
    assert_eq!(mode.complete(&c, stale), None);
    assert!(mode.begin(&c, Provider::OpenCode, Action::Inspect, None).is_err());
    assert_eq!(mode.complete(&c, next.run()), Some(Ok(true)));
    assert_eq!(raw.0.lock().unwrap().writes, 3);
    mode.stop(); c.shutdown();
}

#[test]
fn worker_panic_after_mutation_fails_closed_without_reinstalling_source() {
    struct PanicAfterWrite(Raw);
    impl RawReader for PanicAfterWrite {
        fn read(&self, p: Target) -> Result<Option<Zeroizing<Vec<u8>>>, ReadError> { self.0.read(p) }
    }
    impl RawStore for PanicAfterWrite {
        fn write(&self, p: Target, blob: &[u8]) -> Result<(), Indeterminate> {
            self.0.write(p, blob)?;
            panic!("synthetic backend panic after mutation")
        }
        fn delete(&self, p: Target) -> Result<(), Indeterminate> { self.0.delete(p) }
    }
    let raw = Raw::default();
    let mut mode = CredentialMode::new(PanicAfterWrite(raw.clone()), Http::default()).unwrap();
    let catalog = ["commandcode", "opencode-go"].into_iter().map(|id| CatalogEntry { id: id.into(), ..Default::default() }).collect();
    let sources = [Provider::CommandCode, Provider::OpenCode].into_iter().map(|p| (id(p).into(), mode.source(p))).collect();
    let mut c = Coordinator::new(catalog, sources, Arc::new(UsageHistory::new()), Arc::new(SystemClock::default())).unwrap();
    let work = mode.begin(&c, Provider::OpenCode, Action::Connect, Some(Zeroizing::new(A.into()))).ok().unwrap();
    assert_eq!(mode.complete(&c, work.run()), None);
    assert_eq!(raw.0.lock().unwrap().writes, 1);
    assert!(mode.begin(&c, Provider::OpenCode, Action::Inspect, None).is_err());
    for _ in 0..10 { c.tick(); }
    assert!(!c.state().providers.iter().find(|s| s.catalog.id == id(Provider::OpenCode)).unwrap().linked);
    mode.stop(); c.shutdown();
}
