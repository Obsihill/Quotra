//! Fail-closed UI-thread credential coordination. No UI is connected yet.
use std::{collections::VecDeque, marker::PhantomData, rc::Rc, sync::{Arc, Condvar, Mutex, OnceLock, atomic::{AtomicBool, AtomicU8, Ordering}, mpsc}, thread};
use quotra_credential_bridge::Integration;
use quotra_credential_store::{Error as ReadError, Indeterminate, Provider as Target, RawReader, RawStore};
use quotra_provider_settings::{Action, Error, Provider};
use quotra_providers::{http::{Request, Response, Transport}, ProviderError};
use quotra_runtime::{Coordinator, UsageSource};
use zeroize::Zeroizing;

fn index(p: Provider) -> usize { match p { Provider::CommandCode => 0, Provider::OpenCode => 1 } }
fn id(p: Provider) -> &'static str { match p { Provider::CommandCode => "commandcode", Provider::OpenCode => "opencode-go" } }
fn mutation(a: Action) -> bool { matches!(a, Action::Connect | Action::Disconnect) }

// Admission is the linearization point, not entry to the native API. An admitted
// operation may enter/finish the backend after stop; it cannot be cancelled.
struct GuardedRaw<R> { inner: R, stopped: Arc<AtomicBool> }
impl<R> GuardedRaw<R> {
    fn admit(&self) -> bool { self.stopped.compare_exchange(false, false, Ordering::SeqCst, Ordering::SeqCst).is_ok() }
}
impl<R: RawReader> RawReader for GuardedRaw<R> {
    fn read(&self, p: Target) -> Result<Option<Zeroizing<Vec<u8>>>, ReadError> {
        if !self.admit() { return Err(ReadError::Unavailable); }
        self.inner.read(p)
    }
}
impl<R: RawStore> RawStore for GuardedRaw<R> {
    fn write(&self, p: Target, blob: &[u8]) -> Result<(), Indeterminate> {
        if !self.admit() { return Err(Indeterminate); }
        self.inner.write(p, blob)
    }
    fn delete(&self, p: Target) -> Result<(), Indeterminate> {
        if !self.admit() { return Err(Indeterminate); }
        self.inner.delete(p)
    }
}

struct GuardedTransport<T> { inner: T, stopped: Arc<AtomicBool> }
impl<T: Transport> Transport for GuardedTransport<T> {
    fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
        if self.stopped.compare_exchange(false, false, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return Err(ProviderError("Credential mode stopped".into()));
        }
        self.inner.get(request)
    }
}

#[derive(Clone)]
struct UiTicket { owner: Arc<()>, provider: Provider, action: Action, generation: u64 }
type Notify = Box<dyn FnMut() -> bool + Send>;
struct Job { ticket: UiTicket, key: Option<Zeroizing<String>>, reply: Reply }

// A consumer may run before the posting function returns. It must not consume
// the result until that specific post succeeds; if it ran early, post again.
// A bounded retry exhaustion is treated as a failed wake, not as success.
const WAITING: u8 = 0;
const POSTING: u8 = 1;
const EARLY_POLL: u8 = 2;
const READY: u8 = 3;
const CLOSED: u8 = 4;
const MAX_WAKE_ATTEMPTS: usize = 8;
struct Reply { sender: Option<mpsc::SyncSender<Completion>>, notify: Option<Notify>, queue: Arc<Queue>, state: Arc<AtomicU8>, finished: bool }
impl Reply {
    fn finish(mut self, completion: Completion) {
        let _ = self.sender.as_ref().expect("reply invariant").try_send(completion);
        self.sender.take();
        if let Some(notify) = self.notify.as_mut() {
            for attempt in 0..MAX_WAKE_ATTEMPTS {
                if self.queue.stopped.load(Ordering::SeqCst) {
                    // An admitted write may finish after shutdown. Signal its
                    // discarded result once if no post has yet been attempted.
                    self.state.store(CLOSED, Ordering::SeqCst);
                    if attempt == 0 {
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut *notify));
                    }
                    break;
                }
                self.state.store(POSTING, Ordering::SeqCst);
                let posted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut *notify)).unwrap_or(false);
                if !posted { break; }
                if self.state.compare_exchange(POSTING, READY, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                    self.finished = true;
                    return;
                }
                // The UI observed POSTING and will not receive this result yet.
            }
            self.state.store(CLOSED, Ordering::SeqCst);
            self.queue.stop();
        } else {
            self.state.store(READY, Ordering::SeqCst);
        }
        self.finished = true;
    }
}
impl Drop for Reply {
    fn drop(&mut self) {
        if self.finished { return; }
        self.state.store(CLOSED, Ordering::SeqCst);
        self.sender.take();
        if let Some(notify) = self.notify.take() {
            if !std::panic::catch_unwind(std::panic::AssertUnwindSafe(notify)).unwrap_or(false) {
                self.queue.stop();
            }
        }
    }
}
struct Queue { jobs: Mutex<VecDeque<Job>>, wake: Condvar, stopped: Arc<AtomicBool> }
const QUEUE_CAPACITY: usize = 2;
static REAL_WORKER_LEASE: OnceLock<Arc<AtomicBool>> = OnceLock::new();
struct WorkerLease(Arc<AtomicBool>);
impl WorkerLease {
    fn acquire(slot: Arc<AtomicBool>) -> Result<Self, Error> {
        slot.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).map_err(|_| Error::Unavailable)?;
        Ok(Self(slot))
    }
}
impl Drop for WorkerLease { fn drop(&mut self) { self.0.store(false, Ordering::SeqCst); } }
impl Queue {
    fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        // Disconnect and notify queued jobs outside the lock: a notification may
        // re-enter stop, and user-controlled callback/drop code must not hold it.
        let discarded = {
            let mut jobs = self.jobs.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *jobs)
        };
        self.wake.notify_all();
        drop(discarded);
    }
}

/// UI-thread-only. The worker serializes settings operations across both providers.
/// At most one operation per provider and two queued jobs are retained. Lost
/// completions leave sources suspended; no outcome is guessed.
pub struct CredentialMode<R, T> {
    #[allow(dead_code)]
    integration: Arc<Integration<GuardedRaw<R>, GuardedTransport<T>>>,
    sources: [Arc<dyn UsageSource>; 2],
    queue: Arc<Queue>,
    owner: Arc<()>,
    pending: [Option<u64>; 2],
    generation: [u64; 2],
    stopped: bool,
    _ui_thread_only: PhantomData<Rc<()>>,
}

impl<R: RawStore + Send + Sync + 'static, T: Transport + Send + Sync + 'static> CredentialMode<R, T> {
    #[cfg(test)]
    pub fn new(raw: R, transport: T) -> Result<Self, Error> {
        Self::create(raw, transport, None)
    }
    /// A second real-mode worker must not overlap a detached older worker.
    pub fn new_exclusive(raw: R, transport: T) -> Result<Self, Error> {
        Self::with_lease(raw, transport, REAL_WORKER_LEASE.get_or_init(|| Arc::new(AtomicBool::new(false))).clone())
    }
    fn with_lease(raw: R, transport: T, slot: Arc<AtomicBool>) -> Result<Self, Error> {
        Self::create(raw, transport, Some(WorkerLease::acquire(slot)?))
    }
    fn create(raw: R, transport: T, lease: Option<WorkerLease>) -> Result<Self, Error> {
        let stopped = Arc::new(AtomicBool::new(false));
        let integration = Arc::new(Integration::new(
            GuardedRaw { inner: raw, stopped: stopped.clone() },
            GuardedTransport { inner: transport, stopped: stopped.clone() },
        ));
        let sources = [
            crate::sources::wrap_source("commandcode", Arc::new(integration.command_code_source())),
            crate::sources::wrap_source("opencode-go", Arc::new(integration.opencode_source())),
        ];
        let queue = Arc::new(Queue { jobs: Mutex::new(VecDeque::new()), wake: Condvar::new(), stopped });
        let worker_queue = queue.clone();
        let worker_integration = integration.clone();
        thread::Builder::new().name("quotra-credential-worker".into()).spawn(move || {
            let _lease = lease;
            worker(worker_queue, worker_integration);
        }).map_err(|_| Error::Unavailable)?;
        Ok(Self { integration, sources, queue, owner: Arc::new(()), pending: [None; 2], generation: [0; 2], stopped: false, _ui_thread_only: PhantomData })
    }
    pub fn source(&self, provider: Provider) -> Arc<dyn UsageSource> { self.sources[index(provider)].clone() }

    /// Reserve on the UI thread; source removal happens before work can be run.
    #[allow(dead_code)]
    pub fn begin(&mut self, coordinator: &Coordinator, provider: Provider, action: Action, key: Option<Zeroizing<String>>) -> Result<Work, Error> {
        let i = index(provider);
        if self.stopped || self.queue.stopped.load(Ordering::SeqCst) || self.pending[i].is_some() { return Err(Error::Unavailable); }
        if (action == Action::Connect) != key.is_some() { return Err(Error::WrongAction); }
        if key.as_ref().is_some_and(|value| value.len() > quotra_credential_store::MAX_BLOB_BYTES - quotra_credential_store::MAGIC.len()) { return Err(Error::InvalidKey); }
        if mutation(action) { coordinator.set_source(id(provider), None).map_err(|_| Error::Unavailable)?; }
        let generation = self.generation[i].checked_add(1).ok_or(Error::Unavailable)?;
        self.generation[i] = generation;
        self.pending[i] = Some(generation);
        Ok(Work { queue: self.queue.clone(), ticket: UiTicket { owner: self.owner.clone(), provider, action, generation }, key })
    }

    /// Check our UI-owned ticket without touching the backend's potentially held lock.
    #[allow(dead_code)]
    pub fn complete(&mut self, coordinator: &Coordinator, completion: Completion) -> Option<Result<bool, Error>> {
        let ticket = &completion.ticket;
        let i = index(ticket.provider);
        if self.stopped || self.queue.stopped.load(Ordering::SeqCst) || !completion.deliverable || !Arc::ptr_eq(&self.owner, &ticket.owner) || self.pending[i] != Some(ticket.generation) { return None; }
        if mutation(ticket.action) && coordinator.set_source(id(ticket.provider), Some(self.sources[i].clone())).is_err() { return None; }
        self.pending[i] = None;
        Some(completion.result)
    }
    pub fn stop(&mut self) {
        if self.stopped { return; }
        self.stopped = true;
        self.queue.stop();
    }
    // Deadline detection does not wait for the queue, backend or worker.
    // Full stop/drain is separate and can acquire locks.
    pub(crate) fn close_admission(&self) {
        self.queue.stopped.store(true, Ordering::SeqCst);
    }
}

// The non-exclusive constructor in a normal build accepts only the private
// in-memory smoke types. Live mode remains exclusively leased.
impl CredentialMode<crate::key_probe::FakeStore, crate::key_probe::FakeTransport> {
    pub(crate) fn new_synthetic(raw: crate::key_probe::FakeStore, transport: crate::key_probe::FakeTransport) -> Result<Self, Error> {
        Self::create(raw, transport, None)
    }
}
impl<R, T> Drop for CredentialMode<R, T> { fn drop(&mut self) { self.queue.stop(); } }

fn worker<R: RawStore + Send + Sync + 'static, T: Transport + Send + Sync + 'static>(queue: Arc<Queue>, integration: Arc<Integration<GuardedRaw<R>, GuardedTransport<T>>>) {
    // Also close/drain the queue if a backend panics or the worker exits.
    struct CloseOnExit(Arc<Queue>);
    impl Drop for CloseOnExit { fn drop(&mut self) { self.0.stop(); } }
    let _close = CloseOnExit(queue.clone());
    loop {
        let job = {
            let Ok(mut jobs) = queue.jobs.lock() else { queue.stopped.store(true, Ordering::SeqCst); return; };
            while jobs.is_empty() && !queue.stopped.load(Ordering::SeqCst) {
                let Ok(next) = queue.wake.wait(jobs) else { queue.stopped.store(true, Ordering::SeqCst); return; };
                jobs = next;
            }
            if queue.stopped.load(Ordering::SeqCst) { return; }
            jobs.pop_front().expect("nonempty queue")
        };
        let Job { ticket, mut key, reply } = job;
        let result = if queue.stopped.load(Ordering::SeqCst) { Err(Error::Stale) } else {
            integration.settings().begin(ticket.provider, ticket.action).and_then(|settings_ticket| match ticket.action {
                Action::Connect => {
                    let key = std::mem::take(&mut **key.as_mut().expect("connect key invariant"));
                    integration.settings().connect(&settings_ticket, key).map(|_| true)
                }
                Action::Disconnect => integration.settings().disconnect(&settings_ticket).map(|_| true),
                Action::VerifySaved => integration.settings().verify_saved(&settings_ticket).map(|_| true),
                Action::Inspect => integration.settings().inspect(&settings_ticket),
            })
        };
        reply.finish(Completion { ticket, result, deliverable: true });
    }
}

/// A candidate stays zeroizing until handed to the single worker or dropped.
#[allow(dead_code)]
pub struct Work { queue: Arc<Queue>, ticket: UiTicket, key: Option<Zeroizing<String>> }
#[allow(dead_code)]
pub struct Pending { queue: Arc<Queue>, receiver: Option<mpsc::Receiver<Completion>>, state: Arc<AtomicU8> }
#[allow(dead_code)]
impl Pending {
    #[cfg(test)]
    pub(crate) fn ready_for_test(&self) -> bool { self.state.load(Ordering::SeqCst) == READY }
    #[cfg(test)]
    pub(crate) fn closed_for_test(&self) -> bool { self.queue.stopped.load(Ordering::SeqCst) }
    /// Poll only from the serialized UI thread; no backend or worker wait occurs.
    pub fn poll(&mut self) -> Result<Option<Completion>, Error> {
        if self.receiver.is_none() { return Err(Error::AlreadyUsed); }
        if self.queue.stopped.load(Ordering::SeqCst) {
            self.receiver.take();
            return Err(Error::Unavailable);
        }
        let receiver = self.receiver.as_ref().ok_or(Error::AlreadyUsed)?;
        loop {
            match self.state.load(Ordering::SeqCst) {
                READY => break,
                CLOSED => { self.receiver.take(); self.queue.stop(); return Err(Error::Unavailable); }
                POSTING => {
                    if self.state.compare_exchange(POSTING, EARLY_POLL, Ordering::SeqCst, Ordering::SeqCst).is_err() { continue; }
                    return Ok(None);
                }
                WAITING | EARLY_POLL => return Ok(None),
                _ => unreachable!("reply state invariant"),
            }
        }
        match receiver.try_recv() {
            Ok(completion) => { self.receiver.take(); Ok(Some(completion)) }
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => { self.receiver.take(); self.queue.stop(); Err(Error::Unavailable) }
        }
    }
}
#[allow(dead_code)]
impl Work {
    /// Submit without waiting for the worker. Failed submission leaves the UI
    /// ticket pending and any mutation source suspended, never guessed complete.
    pub fn submit(self) -> Result<Pending, Error> {
        self.enqueue(None)
    }
    /// Wake the UI after the result is queued, or after a job is discarded.
    /// The callback may run on the worker or the stopping thread; it must only
    /// post a nonblocking wakeup and must never access UI or credential values.
    /// It can be called again when a poll races a post; it must be repeatable.
    /// Admission is bounded by UI tickets; posting does not guarantee delivery.
    pub fn submit_notifying(self, notify: impl FnMut() -> bool + Send + 'static) -> Result<Pending, Error> {
        self.enqueue(Some(Box::new(notify)))
    }
    fn enqueue(self, notify: Option<Notify>) -> Result<Pending, Error> {
        let Work { queue, ticket, key } = self;
        let (reply, receiver) = mpsc::sync_channel(1);
        let state = Arc::new(AtomicU8::new(WAITING));
        {
            let Ok(mut jobs) = queue.jobs.lock() else {
                queue.stopped.store(true, Ordering::SeqCst);
                queue.wake.notify_all();
                return Err(Error::Unavailable);
            };
            if queue.stopped.load(Ordering::SeqCst) || jobs.len() >= QUEUE_CAPACITY { return Err(Error::Unavailable); }
            let reply = Reply { sender: Some(reply), notify, queue: queue.clone(), state: state.clone(), finished: false };
            jobs.push_back(Job { ticket, key, reply });
            queue.wake.notify_one();
        }
        Ok(Pending { queue, receiver: Some(receiver), state })
    }
    // Existing tests exercise waiting off-thread; production must use submit/poll.
    #[cfg(test)]
    pub fn run(self) -> Completion {
        let ticket = self.ticket.clone();
        let rejected = || Completion { ticket: ticket.clone(), result: Err(Error::Unavailable), deliverable: false };
        let Ok(mut pending) = self.submit() else { return rejected(); };
        match pending.receiver.take().unwrap().recv() {
            Ok(completion) => completion,
            Err(_) => { pending.queue.stop(); rejected() }
        }
    }
}
#[allow(dead_code)]
pub struct Completion { ticket: UiTicket, result: Result<bool, Error>, deliverable: bool }

#[cfg(test)]
#[path = "credentials_tests.rs"]
mod tests;
