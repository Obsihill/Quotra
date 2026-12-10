//! Bounded runtime-to-dispatcher wakeups. Events are hints, not state snapshots.
use quotra_runtime::Event;
use std::{sync::{atomic::{AtomicBool, Ordering}, mpsc::{Receiver, RecvTimeoutError, SyncSender}, Arc}, time::Duration};

pub const CAPACITY: usize = 1;
const POLL: Duration = Duration::from_millis(100);

/// The UI thread checks this before handling a possibly queued wakeup.
pub fn deliver_if_running(stopped: &AtomicBool, f: impl FnOnce()) {
    if !stopped.load(Ordering::Acquire) { f(); }
}

/// At most one outstanding dispatcher callback. Never waits for the UI on shutdown.
pub fn forward(rx: Receiver<Event>, ack: Receiver<()>, stopped: Arc<AtomicBool>, mut post: impl FnMut() -> bool) {
    while !stopped.load(Ordering::Acquire) {
        match rx.recv_timeout(POLL) {
            Ok(_) => {
                if stopped.load(Ordering::Acquire) || !post() { break; }
                loop {
                    if stopped.load(Ordering::Acquire) { return; }
                    match ack.recv_timeout(POLL) {
                        Ok(()) => break,
                        Err(RecvTimeoutError::Timeout) => {},
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {},
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// Acknowledges even on early return. The UI callback must first check stopped.
pub struct Ack(pub SyncSender<()>);
impl Drop for Ack { fn drop(&mut self) { let _ = self.0.try_send(()); } }
