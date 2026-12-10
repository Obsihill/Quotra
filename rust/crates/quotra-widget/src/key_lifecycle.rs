//! Synthetic-only lifecycle model. It is not connected to live credential mode.
use zeroize::Zeroizing;

pub trait Field {
    // Implementations must reject everything except their fixed synthetic fixture.
    fn candidate(&self) -> Result<Zeroizing<String>, ()>;
    fn clear_checked(&self) -> Result<(), ()>;
}
pub trait Worker {
    fn submit(&mut self, key: Zeroizing<String>) -> Result<(), ()>;
    fn poll(&mut self) -> Result<Option<bool>, ()>;
    fn stop(&mut self);
}

// Only instantiated by synthetic fixtures, never the live credential mode.
// Completions are applied on the calling UI thread.
pub struct Bridge<R, T> {
    pub mode: crate::credentials::CredentialMode<R, T>,
    pub coordinator: quotra_runtime::Coordinator,
    pending: Option<crate::credentials::Pending>,
}
impl<R, T> Bridge<R, T> {
    pub fn new(mode: crate::credentials::CredentialMode<R, T>, coordinator: quotra_runtime::Coordinator) -> Self {
        Self { mode, coordinator, pending: None }
    }
}
impl<R: quotra_credential_store::RawStore + Send + Sync + 'static, T: quotra_providers::http::Transport + Send + Sync + 'static> Worker for Bridge<R, T> {
    fn submit(&mut self, key: Zeroizing<String>) -> Result<(), ()> {
        let work = self.mode.begin(&self.coordinator, quotra_provider_settings::Provider::OpenCode, quotra_provider_settings::Action::Connect, Some(key)).map_err(|_| ())?;
        self.pending = Some(work.submit().map_err(|_| ())?);
        Ok(())
    }
    fn poll(&mut self) -> Result<Option<bool>, ()> {
        let pending = self.pending.as_mut().ok_or(())?;
        let Some(completion) = pending.poll().map_err(|_| ())? else { return Ok(None); };
        self.pending = None;
        match self.mode.complete(&self.coordinator, completion) {
            Some(Ok(value)) => Ok(Some(value)),
            _ => Err(()),
        }
    }
    fn stop(&mut self) { self.mode.stop(); self.pending = None; }
}

pub struct Editor<F, W> {
    pub field: F,
    pub worker: W,
    pub active: bool, // simulated activation, never OS focus or visibility
    pub closed: bool,
    pub stopped: bool,
    pub faulted: bool,
    pub pending: bool,
}
impl<F: Field, W: Worker> Editor<F, W> {
    pub fn new(field: F, worker: W) -> Self {
        Self { field, worker, active: false, closed: false, stopped: false, faulted: false, pending: false }
    }
    pub fn fake_activate(&mut self) -> Result<(), ()> {
        if self.closed || self.stopped || self.faulted { return Err(()); }
        self.active = true; Ok(())
    }
    fn clear(&mut self) -> Result<(), ()> {
        if self.field.clear_checked().is_err() { self.faulted = true; self.active = false; return Err(()); }
        Ok(())
    }
    pub fn submit(&mut self) -> Result<(), ()> {
        // Always attempt the checked clear, including invalid input and inactive state.
        let candidate = if self.active && !self.closed && !self.stopped && !self.faulted && !self.pending {
            self.field.candidate()
        } else { Err(()) };
        self.clear()?;
        let candidate = candidate?;
        if self.worker.submit(candidate).is_err() {
            // The worker may already have reserved a ticket and suspended a source.
            self.faulted = true; self.active = false;
            return Err(());
        }
        self.pending = true;
        Ok(())
    }
    pub fn poll(&mut self) -> Result<Option<bool>, ()> {
        if self.stopped || !self.pending { return Ok(None); }
        match self.worker.poll() {
            Ok(Some(result)) => { self.pending = false; Ok(Some(result)) }
            Ok(None) => Ok(None),
            Err(()) => { self.faulted = true; self.active = false; Err(()) }
        }
    }
    pub fn cancel(&mut self) -> Result<(), ()> { self.active = false; self.clear() }
    pub fn hide(&mut self) -> Result<(), ()> { self.active = false; self.clear() }
    pub fn close(&mut self) -> Result<(), ()> {
        self.active = false;
        self.clear()?;
        self.closed = true; Ok(())
    }
    pub fn stop(&mut self) -> Result<(), ()> {
        self.active = false; self.stopped = true;
        // Stop the worker even if clearing fails; an admitted write can still finish.
        self.worker.stop();
        self.clear()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};
    struct F { value: Cell<bool>, fail: Cell<bool>, clears: Cell<usize> }
    impl Field for Rc<F> {
        fn candidate(&self) -> Result<Zeroizing<String>, ()> {
            if self.value.get() { Ok(Zeroizing::new("synthetic-only".into())) } else { Err(()) }
        }
        fn clear_checked(&self) -> Result<(), ()> {
            self.clears.set(self.clears.get() + 1);
            if self.fail.get() { return Err(()); }
            self.value.set(false); Ok(())
        }
    }
    #[derive(Default)] struct W { submissions: usize, stops: usize }
    impl Worker for W {
        fn submit(&mut self, _: Zeroizing<String>) -> Result<(), ()> { self.submissions += 1; Ok(()) }
        fn poll(&mut self) -> Result<Option<bool>, ()> { Ok(Some(true)) }
        fn stop(&mut self) { self.stops += 1; }
    }
    fn make() -> (Rc<F>, Editor<Rc<F>, W>) {
        let f = Rc::new(F { value: Cell::new(true), fail: Cell::new(false), clears: Cell::new(0) });
        (f.clone(), Editor::new(f, W::default()))
    }
    #[test] fn lifecycle_guards_and_dismissal_do_not_cancel_admitted_work() {
        let (f, mut e) = make();
        assert!(e.submit().is_err()); assert!(!f.value.get());
        e.fake_activate().unwrap(); f.value.set(true); e.submit().unwrap();
        assert!(!f.value.get()); assert_eq!(e.worker.submissions, 1);
        f.value.set(true); assert!(e.submit().is_err()); assert!(!f.value.get());
        f.value.set(true); e.cancel().unwrap(); assert!(!f.value.get()); assert!(!e.active);
        assert_eq!(e.poll(), Ok(Some(true))); // cancel is not cancellation of the admitted job
        e.fake_activate().unwrap(); f.value.set(true); e.hide().unwrap(); assert!(!f.value.get());
        e.fake_activate().unwrap(); f.value.set(true); e.close().unwrap(); assert!(!f.value.get());
        assert!(e.fake_activate().is_err()); f.value.set(true); e.stop().unwrap(); assert!(!f.value.get());
        assert_eq!(e.worker.stops, 1); assert_eq!(f.clears.get(), 7);
    }
    #[test] fn failed_clear_fails_closed_and_stop_still_stops() {
        for which in 0..5 {
            let (f, mut e) = make(); e.fake_activate().unwrap(); f.fail.set(true);
            let result = match which { 0 => e.submit(), 1 => e.cancel(), 2 => e.hide(), 3 => e.close(), _ => e.stop() };
            assert!(result.is_err()); assert!(e.faulted); assert!(!e.active);
            assert_eq!(e.worker.submissions, 0); assert!(e.fake_activate().is_err());
            if which == 4 { assert_eq!(e.worker.stops, 1); }
            assert_eq!(f.clears.get(), 1);
        }
    }
    #[test] fn failed_submission_faults_and_never_leaves_input_in_field() {
        struct Rejected;
        impl Worker for Rejected {
            fn submit(&mut self, _: Zeroizing<String>) -> Result<(), ()> { Err(()) }
            fn poll(&mut self) -> Result<Option<bool>, ()> { Err(()) }
            fn stop(&mut self) {}
        }
        let f = Rc::new(F { value: Cell::new(true), fail: Cell::new(false), clears: Cell::new(0) });
        let mut e = Editor::new(f.clone(), Rejected);
        e.fake_activate().unwrap();
        assert!(e.submit().is_err()); assert!(e.faulted); assert!(!e.active);
        assert!(!f.value.get()); assert!(!e.pending); assert!(e.fake_activate().is_err());
    }
}
