//! Scheduling bridge for app-core state and injected, synchronous providers.
//! No catalog, credential, transport, UI or history persistence is performed here.
pub mod isolated_history;

use chrono::{DateTime, Utc};
use quotra_app_core::{sample, CatalogEntry, ProviderState};
use quotra_core::UsageHistory;
use quotra_providers::ProviderSnapshot;
use std::{
    collections::HashSet,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender, SyncSender, TrySendError},
        Arc, Condvar, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub const REFRESH_INTERVAL: Duration = Duration::from_secs(60);
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(600);
pub const WARMUP_INTERVAL: Duration = Duration::from_secs(5);
pub const WARMUP_RETRIES: u8 = 24;

/// Both readings must advance consistently; monotonic time must never decrease.
pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> DateTime<Utc>;
    fn monotonic(&self) -> Duration;
}
pub struct SystemClock {
    start: Instant,
}
impl Default for SystemClock {
    fn default() -> Self {
        Self {
            start: Instant::now(),
        }
    }
}
impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
    fn monotonic(&self) -> Duration {
        self.start.elapsed()
    }
}

#[derive(Clone, Debug)]
pub struct CancellationToken(Arc<AtomicBool>);
impl CancellationToken {
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchError {
    NotConnected(String),
    Failed(String),
}
/// Implementations must poll cancellation and bound blocking operations for prompt shutdown.
/// Error messages are exposed to consumers; providers must redact secrets themselves.
pub trait UsageSource: Send + Sync + 'static {
    fn fetch(&self, cancellation: &CancellationToken) -> Result<ProviderSnapshot, FetchError>;
}

#[derive(Clone, Debug)]
pub struct StateView {
    pub providers: Vec<ProviderState>,
    /// Time of the most recent accepted provider completion, not a batch timestamp.
    pub last_refresh_at: Option<DateTime<Utc>>,
    pub last_sample_at: Option<DateTime<Utc>>,
}
#[derive(Clone, Debug)]
pub enum Event {
    StateChanged(StateView),
    Sampled(StateView),
}
enum Listener {
    Unbounded(Sender<Event>),
    Bounded(SyncSender<Event>),
}
impl Listener {
    fn send(&self, event: Event) -> bool {
        match self {
            Self::Unbounded(sender) => sender.send(event).is_ok(),
            Self::Bounded(sender) => match sender.try_send(event) {
                Ok(()) | Err(TrySendError::Full(_)) => true,
                Err(TrySendError::Disconnected(_)) => false,
            },
        }
    }
}
struct Slot {
    state: ProviderState,
    source: Option<Arc<dyn UsageSource>>,
    in_flight: bool,
    pending: bool,
}
impl Slot {
    fn clear_snapshot(&mut self) {
        self.state.clear_values();
        // App-core retains snapshot metadata when it clears readings. Do not
        // associate that metadata with the next source or revision.
        self.state.history_key = None;
        self.state
            .primary_label
            .clone_from(&self.state.catalog.primary_label);
        self.state
            .secondary_label
            .clone_from(&self.state.catalog.secondary_label);
    }
}
enum Sampling {
    Warmup { next: Duration, retries: u8 },
    Regular { next: Duration },
}
struct Inner {
    slots: Vec<Slot>,
    // None is a permanent, construction-time sampling opt-out. No history is
    // held or consulted by this coordinator in that mode.
    history: Option<Arc<UsageHistory>>,
    clock: Arc<dyn Clock>,
    cancel: CancellationToken,
    stopped: bool,
    next_refresh: Option<Duration>,
    sampling: Option<Sampling>,
    last_refresh_at: Option<DateTime<Utc>>,
    last_sample_at: Option<DateTime<Utc>>,
    listeners: Vec<Listener>,
    workers: Vec<JoinHandle<()>>,
}
struct Shared {
    inner: Mutex<Inner>,
    changed: Condvar,
}

impl Inner {
    fn view(&self) -> StateView {
        StateView {
            providers: self.slots.iter().map(|s| s.state.clone()).collect(),
            last_refresh_at: self.last_refresh_at,
            last_sample_at: self.last_sample_at,
        }
    }
    fn emit_state(&mut self) {
        let event = Event::StateChanged(self.view());
        self.listeners.retain(|s| s.send(event.clone()));
    }
    fn emit_sample(&mut self) {
        let event = Event::Sampled(self.view());
        self.listeners.retain(|s| s.send(event.clone()));
    }
    fn index(&self, id: &str) -> Option<usize> {
        self.slots
            .iter()
            .position(|s| s.state.catalog.id.eq_ignore_ascii_case(id))
    }
    fn wait(&self, now: Duration) -> Duration {
        if self
            .slots
            .iter()
            .any(|s| s.pending && !s.in_flight && s.source.is_some())
        {
            return Duration::ZERO;
        }
        let refresh = self.next_refresh.unwrap_or(now);
        if self.history.is_none() {
            return refresh.saturating_sub(now);
        }
        let sample = match &self.sampling {
            Some(Sampling::Warmup { next, .. } | Sampling::Regular { next }) => *next,
            None => now,
        };
        refresh.min(sample).saturating_sub(now)
    }
}

/// Owns the scheduler and worker handles. `tick` can instead be driven manually.
/// `shutdown` and drop join all retained handles and may block indefinitely. For UI
/// teardown, `shutdown_detached` requests cancellation but does not join threads.
pub struct Coordinator {
    shared: Arc<Shared>,
    scheduler: Option<JoinHandle<()>>,
}
impl Coordinator {
    /// Disabled catalog entries are omitted. IDs are matched ASCII case-insensitively;
    /// duplicate enabled IDs, duplicate sources, and sources without an enabled entry are errors.
    pub fn new(
        catalog: Vec<CatalogEntry>,
        sources: Vec<(String, Arc<dyn UsageSource>)>,
        history: Arc<UsageHistory>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, String> {
        Self::build(catalog, sources, Some(history), clock)
    }

    /// Construct without history sampling for the entire coordinator lifetime.
    /// No history is accepted or held, and no `Sampled` event is emitted.
    /// Provider state and fetch scheduling are otherwise unchanged. This does
    /// not prevent callers or sources from maintaining history independently.
    pub fn new_without_sampling(
        catalog: Vec<CatalogEntry>,
        sources: Vec<(String, Arc<dyn UsageSource>)>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, String> {
        Self::build(catalog, sources, None, clock)
    }

    fn build(
        catalog: Vec<CatalogEntry>,
        sources: Vec<(String, Arc<dyn UsageSource>)>,
        history: Option<Arc<UsageHistory>>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, String> {
        let mut ids = HashSet::new();
        let mut slots = Vec::new();
        for entry in catalog.into_iter().filter(|e| e.enabled) {
            if !ids.insert(entry.id.to_ascii_lowercase()) {
                return Err(format!("duplicate catalog id: {}", entry.id));
            }
            slots.push(Slot {
                state: ProviderState::new(entry, false),
                source: None,
                in_flight: false,
                pending: false,
            });
        }
        let mut seen = HashSet::new();
        for (id, source) in sources {
            if !seen.insert(id.to_ascii_lowercase()) {
                return Err(format!("duplicate source id: {id}"));
            }
            let slot = slots
                .iter_mut()
                .find(|s| s.state.catalog.id.eq_ignore_ascii_case(&id))
                .ok_or_else(|| format!("unknown source id: {id}"))?;
            slot.source = Some(source);
            slot.state.linked = true;
        }
        let inner = Inner {
            slots,
            history,
            clock,
            cancel: CancellationToken(Arc::new(AtomicBool::new(false))),
            stopped: false,
            next_refresh: None,
            sampling: None,
            last_refresh_at: None,
            last_sample_at: None,
            listeners: Vec::new(),
            workers: Vec::new(),
        };
        Ok(Self {
            shared: Arc::new(Shared {
                inner: Mutex::new(inner),
                changed: Condvar::new(),
            }),
            scheduler: None,
        })
    }
    /// Subsequent events, not an initial event. This legacy queue is unbounded;
    /// drain or drop it. Its sender remains connected until shared state is dropped,
    /// including when subscribed after shutdown; no events are sent after stop.
    pub fn subscribe(&self) -> Receiver<Event> {
        let (tx, rx) = mpsc::channel();
        self.shared
            .inner
            .lock()
            .unwrap()
            .listeners
            .push(Listener::Unbounded(tx));
        rx
    }
    /// Subscribe with a bounded queue. `capacity` must be greater than zero.
    /// Publishing never waits for the consumer: when full the new event is dropped,
    /// including `Sampled`. Queued events remain FIFO; they may be stale. Treat
    /// them as wakeups and read `state()` for the latest view. This is not suitable
    /// for consumers requiring every sample/event. No initial event is sent.
    ///
    /// # Panics
    /// Panics if `capacity` is zero.
    pub fn subscribe_bounded(&self, capacity: usize) -> Receiver<Event> {
        assert!(capacity > 0, "subscriber capacity must be positive");
        let (tx, rx) = mpsc::sync_channel(capacity);
        let mut inner = self.shared.inner.lock().unwrap();
        if !inner.stopped {
            inner.listeners.push(Listener::Bounded(tx));
        }
        rx
    }
    pub fn state(&self) -> StateView {
        self.shared.inner.lock().unwrap().view()
    }
    /// Invalidates outstanding results, clears the snapshot key, and restores
    /// catalog labels, then schedules a retry if a source is present. Prior
    /// copies cannot be revoked.
    pub fn clear_values(&self, id: &str) -> Result<(), String> {
        let mut inner = self.shared.inner.lock().unwrap();
        if inner.stopped {
            return Err("coordinator is stopped".into());
        }
        let i = inner
            .index(id)
            .ok_or_else(|| format!("unknown provider id: {id}"))?;
        let slot = &mut inner.slots[i];
        slot.clear_snapshot();
        slot.pending = slot.source.is_some();
        inner.emit_state();
        self.shared.changed.notify_all();
        Ok(())
    }
    /// Replaces/removes a source, invalidating old results and resetting snapshot
    /// metadata before scheduling the replacement. Prior copies cannot be revoked.
    pub fn set_source(&self, id: &str, source: Option<Arc<dyn UsageSource>>) -> Result<(), String> {
        let mut inner = self.shared.inner.lock().unwrap();
        if inner.stopped {
            return Err("coordinator is stopped".into());
        }
        let i = inner
            .index(id)
            .ok_or_else(|| format!("unknown provider id: {id}"))?;
        let slot = &mut inner.slots[i];
        slot.clear_snapshot();
        slot.state.linked = source.is_some();
        let previous_source = std::mem::replace(&mut slot.source, source);
        slot.pending = slot.source.is_some();
        inner.emit_state();
        self.shared.changed.notify_all();
        drop(inner);
        // User-defined destructors must not run under the coordinator mutex.
        drop(previous_source);
        Ok(())
    }
    /// Queue one immediate fetch per source. In-flight requests coalesce into one retry.
    /// Manual drivers must call `tick`; this does not shift the periodic deadline.
    pub fn request_refresh(&self) -> Result<(), String> {
        let mut inner = self.shared.inner.lock().unwrap();
        if inner.stopped {
            return Err("coordinator is stopped".into());
        }
        for slot in &mut inner.slots {
            if slot.source.is_some() {
                slot.pending = true;
            }
        }
        self.shared.changed.notify_all();
        Ok(())
    }
    /// Run one scheduling pass. Missed intervals are not replayed or backfilled.
    pub fn tick(&self) {
        tick(&self.shared);
    }
    /// Starts an optional background scheduler, including an immediate first tick.
    pub fn start(&mut self) -> Result<(), String> {
        if self.scheduler.is_some() {
            return Err("scheduler already started".into());
        }
        if self.shared.inner.lock().unwrap().stopped {
            return Err("coordinator is stopped".into());
        }
        let shared = self.shared.clone();
        self.scheduler = Some(
            thread::Builder::new()
                .name("quotra-scheduler".into())
                .spawn(move || loop {
                    tick(&shared);
                    let inner = shared.inner.lock().unwrap();
                    if inner.stopped {
                        break;
                    }
                    let delay = inner.wait(inner.clock.monotonic());
                    let (inner, _) = shared.changed.wait_timeout(inner, delay).unwrap();
                    if inner.stopped {
                        break;
                    }
                })
                .map_err(|e| format!("cannot start scheduler: {e}"))?,
        );
        Ok(())
    }
    /// Wake the background scheduler after advancing a fake clock.
    pub fn wake(&self) {
        // Pair notification with the scheduler's wait mutex to avoid a lost wakeup.
        let _inner = self.shared.inner.lock().unwrap();
        self.shared.changed.notify_all();
    }
    /// Cooperatively stop and join all retained handles, including the scheduler.
    /// May wait forever for an uncooperative source. Idempotent; after
    /// `shutdown_detached`, detached handles can no longer be joined here.
    /// No events are published after the stop is committed under the mutex.
    pub fn shutdown(&mut self) {
        let workers = self.stop();
        if let Some(handle) = self.scheduler.take() {
            let _ = handle.join();
        }
        for worker in workers {
            let _ = worker.join();
        }
    }
    /// Stop publishing, request cancellation, and detach all retained threads.
    /// This does not wait for or terminate a running `fetch`; it can run forever
    /// and retain its source and cancellation token. No later call to `shutdown`
    /// or drop will join the detached threads. Repeated calls are harmless.
    ///
    /// This is non-joining, not a hard real-time deadline: it acquires the shared
    /// mutex and may wait for an in-progress scheduling pass, clock, or sampling.
    /// Events already queued before the stop remain readable. Once the stop is
    /// committed under the mutex, no new event is published. Bounded subscribers
    /// close; legacy subscribers stay connected until shared state is dropped.
    pub fn shutdown_detached(&mut self) {
        let workers = self.stop();
        drop(self.scheduler.take());
        drop(workers);
    }
    fn stop(&self) -> Vec<JoinHandle<()>> {
        let mut inner = self.shared.inner.lock().unwrap();
        inner.stopped = true;
        inner.cancel.0.store(true, Ordering::Release);
        // Preserve the legacy receiver's existing connection lifetime.
        inner
            .listeners
            .retain(|listener| matches!(listener, Listener::Unbounded(_)));
        self.shared.changed.notify_all();
        std::mem::take(&mut inner.workers)
    }
}
impl Drop for Coordinator {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn tick(shared: &Arc<Shared>) {
    let mut inner = shared.inner.lock().unwrap();
    if inner.stopped {
        return;
    }
    // Completed handles need no lock while joining: is_finished means the thread exited.
    let mut index = 0;
    while index < inner.workers.len() {
        if inner.workers[index].is_finished() {
            let _ = inner.workers.swap_remove(index).join();
        } else {
            index += 1;
        }
    }
    let now = inner.clock.monotonic();
    let periodic = inner.next_refresh.is_none_or(|next| now >= next);
    if periodic {
        inner.next_refresh = Some(now.saturating_add(REFRESH_INTERVAL));
    }
    for i in 0..inner.slots.len() {
        let slot = &mut inner.slots[i];
        if slot.in_flight || (!periodic && !slot.pending) {
            continue;
        }
        let Some(source) = slot.source.clone() else {
            slot.pending = false;
            continue;
        };
        slot.pending = false;
        slot.in_flight = true;
        let revision = slot.state.revision();
        let cancel = inner.cancel.clone();
        // A blocked source retains only its source and token, not coordinator state,
        // history, listeners, or all other sources after the coordinator is dropped.
        let worker_shared = Arc::downgrade(shared);
        match thread::Builder::new()
            .name(format!("quotra-fetch-{i}"))
            .spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(|| source.fetch(&cancel)))
                    .unwrap_or_else(|_| Err(FetchError::Failed("provider panicked".into())));
                let Some(worker_shared) = worker_shared.upgrade() else {
                    return;
                };
                let mut inner = worker_shared.inner.lock().unwrap();
                inner.slots[i].in_flight = false;
                if !inner.stopped {
                    let now = inner.clock.now();
                    let state = &mut inner.slots[i].state;
                    let accepted = match result {
                        Ok(snapshot) => state.apply(revision, snapshot, now),
                        Err(FetchError::NotConnected(message)) => {
                            state.fail(revision, message, true)
                        }
                        Err(FetchError::Failed(message)) => state.fail(revision, message, false),
                    };
                    if accepted {
                        inner.last_refresh_at = Some(now);
                        inner.emit_state();
                    }
                }
                worker_shared.changed.notify_all();
            }) {
            Ok(handle) => inner.workers.push(handle),
            Err(e) => {
                let state = &mut inner.slots[i];
                state.in_flight = false;
                state
                    .state
                    .fail(revision, format!("could not start fetch: {e}"), false);
                inner.last_refresh_at = Some(inner.clock.now());
                inner.emit_state();
            }
        }
    }
    if inner.history.is_none() {
        return;
    }
    let phase = inner.sampling.take().unwrap_or(Sampling::Warmup {
        next: now,
        retries: 0,
    });
    inner.sampling = Some(match phase {
        Sampling::Warmup { next, retries } if now >= next => {
            let wall = inner.clock.now();
            let states: Vec<_> = inner.slots.iter().map(|s| s.state.clone()).collect();
            let recorded = sample(inner.history.as_ref().unwrap(), &states, wall);
            if recorded {
                inner.last_sample_at = Some(wall);
                inner.emit_sample();
            }
            // The initial attempt is not a retry; the next 24 are.
            if recorded || retries == WARMUP_RETRIES {
                Sampling::Regular {
                    next: now.saturating_add(SAMPLE_INTERVAL),
                }
            } else {
                Sampling::Warmup {
                    next: now.saturating_add(WARMUP_INTERVAL),
                    retries: retries + 1,
                }
            }
        }
        Sampling::Regular { next } if now >= next => {
            let wall = inner.clock.now();
            let states: Vec<_> = inner.slots.iter().map(|s| s.state.clone()).collect();
            if sample(inner.history.as_ref().unwrap(), &states, wall) {
                inner.last_sample_at = Some(wall);
                inner.emit_sample();
            }
            Sampling::Regular {
                next: now.saturating_add(SAMPLE_INTERVAL),
            }
        }
        other => other,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Weak;

    struct FixedClock;
    impl Clock for FixedClock {
        fn now(&self) -> DateTime<Utc> {
            DateTime::<Utc>::from_timestamp(0, 0).unwrap()
        }
        fn monotonic(&self) -> Duration {
            Duration::ZERO
        }
    }

    struct LockCheckingSource {
        shared: Weak<Shared>,
        unlocked: Arc<AtomicBool>,
    }
    impl UsageSource for LockCheckingSource {
        fn fetch(&self, _: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
            unreachable!("not fetched")
        }
    }
    impl Drop for LockCheckingSource {
        fn drop(&mut self) {
            let shared = self.shared.upgrade().unwrap();
            self.unlocked
                .store(shared.inner.try_lock().is_ok(), Ordering::SeqCst);
        }
    }

    #[test]
    fn replacing_idle_source_drops_it_outside_the_mutex() {
        let c = Coordinator::new(
            vec![CatalogEntry {
                id: "x".into(),
                ..Default::default()
            }],
            vec![],
            Arc::new(UsageHistory::new()),
            Arc::new(FixedClock),
        )
        .unwrap();
        let unlocked = Arc::new(AtomicBool::new(false));
        c.set_source(
            "x",
            Some(Arc::new(LockCheckingSource {
                shared: Arc::downgrade(&c.shared),
                unlocked: unlocked.clone(),
            })),
        )
        .unwrap();
        c.set_source("x", None).unwrap();
        assert!(unlocked.load(Ordering::SeqCst));
    }

    #[test]
    fn dropped_receivers_are_pruned_on_next_publication() {
        let mut c = Coordinator::new(
            vec![CatalogEntry {
                id: "x".into(),
                ..Default::default()
            }],
            vec![],
            Arc::new(UsageHistory::new()),
            Arc::new(FixedClock),
        )
        .unwrap();
        let a = c.subscribe();
        let b = c.subscribe_bounded(1);
        let live = c.subscribe_bounded(1);
        drop(a);
        drop(b);
        assert_eq!(c.shared.inner.lock().unwrap().listeners.len(), 3);
        c.clear_values("x").unwrap();
        assert_eq!(c.shared.inner.lock().unwrap().listeners.len(), 1);
        c.clear_values("x").unwrap(); // full but still subscribed
        assert_eq!(c.shared.inner.lock().unwrap().listeners.len(), 1);
        drop(live);
        c.clear_values("x").unwrap();
        assert!(c.shared.inner.lock().unwrap().listeners.is_empty());
        c.shutdown();
    }

    #[test]
    fn detached_late_completion_with_unchanged_revision_is_not_published() {
        struct Blocked {
            started: Sender<()>,
            release: Mutex<Receiver<()>>,
        }
        impl UsageSource for Blocked {
            fn fetch(&self, _: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
                self.started.send(()).unwrap();
                let _ = self.release.lock().unwrap().recv();
                Err(FetchError::Failed("late".into()))
            }
        }
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let source = Arc::new(Blocked {
            started: started_tx,
            release: Mutex::new(release_rx),
        });
        let mut c = Coordinator::new(
            vec![CatalogEntry {
                id: "x".into(),
                ..Default::default()
            }],
            vec![("x".into(), source)],
            Arc::new(UsageHistory::new()),
            Arc::new(FixedClock),
        )
        .unwrap();
        let legacy = c.subscribe();
        c.tick();
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        c.shutdown_detached();
        release_tx.send(()).unwrap();
        let inner = c.shared.inner.lock().unwrap();
        let (inner, _) = c
            .shared
            .changed
            .wait_timeout_while(inner, Duration::from_secs(3), |inner| {
                inner.slots[0].in_flight
            })
            .unwrap();
        assert!(!inner.slots[0].in_flight);
        assert!(inner.slots[0].state.error.is_none());
        assert!(inner.last_refresh_at.is_none());
        drop(inner);
        assert!(matches!(legacy.try_recv(), Err(mpsc::TryRecvError::Empty)));
    }

    #[test]
    fn disabled_sampling_many_synthetic_state_completions_never_start_sampler() {
        let c = Coordinator::new_without_sampling(
            vec![CatalogEntry {
                id: "x".into(),
                ..Default::default()
            }],
            vec![],
            Arc::new(FixedClock),
        )
        .unwrap();
        c.tick();
        {
            let inner = c.shared.inner.lock().unwrap();
            assert!(inner.history.is_none());
            assert!(inner.sampling.is_none());
            assert_eq!(inner.wait(Duration::ZERO), REFRESH_INTERVAL);
            assert_eq!(inner.wait(Duration::from_secs(5)), Duration::from_secs(55));
        }
        // Direct synthetic accepted state transitions, not 100,000 spawned fetches.
        for i in 0..100_000 {
            {
                let mut inner = c.shared.inner.lock().unwrap();
                let state = &mut inner.slots[0].state;
                let snapshot = ProviderSnapshot {
                    history_key: Some(format!("untrusted-{i}")),
                    primary: Some(quotra_providers::WindowUsage {
                        used: 0.5,
                        resets_at: None,
                    }),
                    ..Default::default()
                };
                assert!(state.apply(
                    state.revision(),
                    snapshot,
                    DateTime::<Utc>::from_timestamp(0, 0).unwrap()
                ));
            }
            c.tick();
        }
        let inner = c.shared.inner.lock().unwrap();
        assert!(inner.history.is_none());
        assert!(inner.sampling.is_none());
        assert!(inner.last_sample_at.is_none());
        assert_eq!(
            inner.slots[0].state.history_key.as_deref(),
            Some("untrusted-99999")
        );
    }

    #[test]
    fn disabled_sampling_detached_stop_discards_late_success() {
        struct Blocked {
            started: Sender<()>,
            release: Mutex<Receiver<()>>,
        }
        impl UsageSource for Blocked {
            fn fetch(&self, _: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
                self.started.send(()).unwrap();
                let _ = self.release.lock().unwrap().recv();
                Ok(ProviderSnapshot {
                    primary: Some(quotra_providers::WindowUsage {
                        used: 0.9,
                        resets_at: None,
                    }),
                    ..Default::default()
                })
            }
        }
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let mut c = Coordinator::new_without_sampling(
            vec![CatalogEntry {
                id: "x".into(),
                ..Default::default()
            }],
            vec![(
                "x".into(),
                Arc::new(Blocked {
                    started: started_tx,
                    release: Mutex::new(release_rx),
                }),
            )],
            Arc::new(FixedClock),
        )
        .unwrap();
        let rx = c.subscribe();
        c.tick();
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        c.shutdown_detached();
        release_tx.send(()).unwrap();
        let inner = c.shared.inner.lock().unwrap();
        let (inner, _) = c
            .shared
            .changed
            .wait_timeout_while(inner, Duration::from_secs(3), |inner| {
                inner.slots[0].in_flight
            })
            .unwrap();
        assert!(!inner.slots[0].in_flight);
        assert!(inner.stopped);
        assert!(inner.history.is_none());
        assert!(inner.last_sample_at.is_none());
        assert!(inner.last_refresh_at.is_none());
        assert!(inner.slots[0].state.primary.is_none());
        drop(inner);
        c.tick();
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
    }
}
