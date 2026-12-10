//! Selection and credential actions for synthetic fixtures only, not live UI.
use crate::credentials::{CredentialMode, Pending};
use quotra_credential_store::RawStore;
use quotra_provider_settings::{Action, Error, Provider};
use quotra_providers::http::Transport;
use quotra_runtime::Coordinator;
use zeroize::Zeroizing;
use std::time::Instant;

fn index(provider: Provider) -> usize {
    match provider { Provider::CommandCode => 0, Provider::OpenCode => 1 }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Notice {
    pub provider: Provider,
    pub action: Action,
    pub result: Result<bool, Error>,
}
struct InFlight { action: Action, epoch: u64, pending: Pending, deadline: Option<Instant> }

// Not Send: CredentialMode carries the serialized UI-thread restriction. An
// epoch controls presentation only; the mode ticket controls source recovery.
pub struct Controller<R: RawStore + Send + Sync + 'static, T: Transport + Send + Sync + 'static> {
    mode: CredentialMode<R, T>,
    coordinator: Coordinator,
    selected: Option<Provider>,
    epoch: u64,
    pending: [Option<InFlight>; 2],
    stopped: bool,
    deadline_failed: bool,
}

impl Controller<crate::key_probe::FakeStore, crate::key_probe::FakeTransport> {
    pub fn new_synthetic(mode: CredentialMode<crate::key_probe::FakeStore, crate::key_probe::FakeTransport>, coordinator: Coordinator) -> Self {
        Self::create(mode, coordinator)
    }
}
impl<R: RawStore + Send + Sync + 'static, T: Transport + Send + Sync + 'static> Controller<R, T> {
    fn create(mode: CredentialMode<R, T>, coordinator: Coordinator) -> Self {
        Self { mode, coordinator, selected: None, epoch: 0, pending: [None, None], stopped: false, deadline_failed: false }
    }
    #[cfg(test)]
    pub fn new_test(mode: CredentialMode<R, T>, coordinator: Coordinator) -> Self { Self::create(mode, coordinator) }

    fn advance(&mut self) -> Result<(), Error> {
        self.check_deadlines(Instant::now())?;
        if self.stopped || self.deadline_failed { return Err(Error::Unavailable); }
        let Some(next) = self.epoch.checked_add(1) else { self.shutdown(); return Err(Error::Unavailable); };
        self.epoch = next;
        Ok(())
    }
    /// Change or resume selection. Old in-flight notices cannot target the new view.
    pub fn select(&mut self, provider: Provider) -> Result<(), Error> {
        self.advance()?;
        self.selected = Some(provider);
        Ok(())
    }
    /// Dismiss the view, not a promise to interrupt already-submitted work.
    pub fn cancel(&mut self) -> Result<(), Error> {
        self.advance()?;
        self.selected = None;
        Ok(())
    }
    pub fn start(&mut self, action: Action, key: Option<Zeroizing<String>>) -> Result<(), Error> {
        self.start_inner(action, key, None, None)
    }
    /// A bounded wakeup from the worker; reconciliation still happens on the UI thread.
    pub fn start_notifying(&mut self, action: Action, key: Option<Zeroizing<String>>, notify: impl FnMut() -> bool + Send + 'static) -> Result<(), Error> {
        self.start_inner(action, key, Some(Box::new(notify)), None)
    }
    /// Caller must arrange an independent UI-thread deadline check. Accepted
    /// posts do not prove that either callback will actually be delivered.
    pub fn start_notifying_until(&mut self, action: Action, key: Option<Zeroizing<String>>, deadline: Instant, notify: impl FnMut() -> bool + Send + 'static) -> Result<(), Error> {
        self.start_inner(action, key, Some(Box::new(notify)), Some(deadline))
    }
    fn start_inner(&mut self, action: Action, key: Option<Zeroizing<String>>, notify: Option<Box<dyn FnMut() -> bool + Send>>, deadline: Option<Instant>) -> Result<(), Error> {
        let now = Instant::now();
        self.check_deadlines(now)?;
        if self.stopped || self.deadline_failed { return Err(Error::Unavailable); }
        if deadline.is_some_and(|deadline| now >= deadline) { return Err(Error::Unavailable); }
        let provider = self.selected.ok_or(Error::Unavailable)?;
        let i = index(provider);
        if self.pending[i].is_some() { return Err(Error::Unavailable); }
        let work = match self.mode.begin(&self.coordinator, provider, action, key) {
            Ok(work) => work,
            Err(Error::Unavailable) => { self.shutdown(); return Err(Error::Unavailable); }
            Err(e) => return Err(e),
        };
        let pending = match match notify { Some(notify) => work.submit_notifying(notify), None => work.submit() } {
            Ok(pending) => pending,
            Err(e) => { self.shutdown(); return Err(e); }
        };
        self.pending[i] = Some(InFlight { action, epoch: self.epoch, pending, deadline });
        Ok(())
    }
    /// Fixed-size UI-thread check: latch failure and close admission without
    /// waiting for a worker, taking a mutex, draining jobs or posting a wake.
    /// Full shutdown is separate; already-admitted work can still finish.
    pub fn check_deadlines(&mut self, now: Instant) -> Result<(), Error> {
        if self.deadline_failed { return Err(Error::Unavailable); }
        if self.stopped { return Ok(()); }
        if self.pending.iter().flatten().any(|entry| entry.deadline.is_some_and(|deadline| now >= deadline)) {
            self.deadline_failed = true;
            self.selected = None;
            self.mode.close_admission();
            return Err(Error::Unavailable);
        }
        Ok(())
    }
    /// Poll on the UI thread even while dismissed, to reconcile source lifecycle.
    /// Stale notices are suppressed, but completed mutations still reinstall the
    /// source and schedule a refresh, including an indeterminate mutation.
    pub fn poll(&mut self) -> Result<Vec<Notice>, Error> {
        self.check_deadlines(Instant::now())?;
        if self.stopped { return Ok(Vec::new()); }
        let mut notices = Vec::new();
        for provider in [Provider::CommandCode, Provider::OpenCode] {
            let i = index(provider);
            let Some(entry) = self.pending[i].as_mut() else { continue; };
            let completion = match entry.pending.poll() {
                Ok(Some(value)) => value,
                Ok(None) => continue,
                Err(e) => { self.shutdown(); return Err(e); }
            };
            let entry = self.pending[i].take().expect("pending entry invariant");
            let Some(result) = self.mode.complete(&self.coordinator, completion) else {
                self.shutdown(); return Err(Error::Unavailable);
            };
            if self.selected == Some(provider) && self.epoch == entry.epoch {
                notices.push(Notice { provider, action: entry.action, result });
            }
        }
        Ok(notices)
    }
    pub fn shutdown(&mut self) {
        if self.stopped { return; }
        self.stopped = true;
        self.selected = None;
        self.mode.stop();
        self.pending = [None, None];
        self.coordinator.shutdown_detached();
    }
    pub fn coordinator(&self) -> &Coordinator { &self.coordinator }
    #[cfg(test)]
    pub fn source_for_test(&self, provider: Provider) -> std::sync::Arc<dyn quotra_runtime::UsageSource> { self.mode.source(provider) }
    pub fn has_pending(&self) -> bool { self.pending.iter().any(Option::is_some) }
    #[cfg(test)]
    pub fn pending_for_test(&self, provider: Provider) -> Option<(&Pending, Option<Instant>)> {
        self.pending[index(provider)].as_ref().map(|entry| (&entry.pending, entry.deadline))
    }
}
impl<R: RawStore + Send + Sync + 'static, T: Transport + Send + Sync + 'static> Drop for Controller<R, T> {
    fn drop(&mut self) { self.shutdown(); }
}
