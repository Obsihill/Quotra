use super::*;
use crate::key_lifecycle::{Bridge, Editor, Field};
use std::{cell::Cell, rc::Rc};

struct DummyField { filled: Cell<bool>, fail: Cell<bool> }
impl Field for Rc<DummyField> {
    fn candidate(&self) -> Result<Zeroizing<String>, ()> {
        if self.filled.get() { Ok(Zeroizing::new(A.into())) } else { Err(()) }
    }
    fn clear_checked(&self) -> Result<(), ()> {
        if self.fail.get() { return Err(()); }
        self.filled.set(false); Ok(())
    }
}
fn field() -> Rc<DummyField> { Rc::new(DummyField { filled: Cell::new(true), fail: Cell::new(false) }) }
fn complete<F: Field, W: crate::key_lifecycle::Worker>(editor: &mut Editor<F, W>) -> Result<bool, ()> {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = editor.poll()? { return Ok(result); }
        if Instant::now() >= end { return Err(()); }
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn editor_dismissal_during_worker_verification_clears_but_does_not_cancel_admitted_work() {
    for action in 0..3 {
        let (mode, c, raw, http) = setup();
        let f = field(); let mut editor = Editor::new(f.clone(), Bridge::new(mode, c));
        let (entered, release) = http.pause();
        editor.fake_activate().unwrap(); editor.submit().unwrap();
        assert!(!f.filled.get()); entered.recv_timeout(Duration::from_secs(5)).unwrap();
        f.filled.set(true);
        match action { 0 => editor.cancel(), 1 => editor.hide(), _ => editor.close() }.unwrap();
        assert!(!f.filled.get()); assert!(!editor.active); assert!(editor.pending);
        assert_eq!(raw.0.lock().unwrap().writes, 0);
        release.send(()).unwrap();
        assert_eq!(complete(&mut editor), Ok(true));
        assert_eq!(raw.0.lock().unwrap().writes, 1);
        editor.stop().unwrap(); editor.worker.coordinator.shutdown();
    }
}

#[test]
fn editor_clear_failure_and_inactive_submit_never_reserve_worker_or_mutate_store() {
    let (mode, c, raw, _) = setup();
    let f = field(); let mut editor = Editor::new(f.clone(), Bridge::new(mode, c));
    assert!(editor.submit().is_err()); assert!(!f.filled.get());
    editor.fake_activate().unwrap(); f.filled.set(true); f.fail.set(true);
    assert!(editor.submit().is_err()); assert!(editor.faulted);
    assert!(editor.fake_activate().is_err()); assert_eq!(raw.0.lock().unwrap().writes, 0);
    // No reservation was made: the backend can still inspect the fake store.
    assert_eq!(run(&mut editor.worker.mode, &editor.worker.coordinator, Provider::OpenCode, Action::Inspect, None), Ok(false));
    assert!(editor.stop().is_err()); editor.worker.coordinator.shutdown();
}

#[test]
fn editor_stop_during_admitted_write_suppresses_completion_but_write_can_finish() {
    #[derive(Clone)]
    struct Blocking { inner: Raw, gate: Gate, finished: mpsc::Sender<()> }
    impl RawReader for Blocking {
        fn read(&self, p: Target) -> Result<Option<Zeroizing<Vec<u8>>>, ReadError> { self.inner.read(p) }
    }
    impl RawStore for Blocking {
        fn write(&self, p: Target, blob: &[u8]) -> Result<(), Indeterminate> {
            let (entered, release) = self.gate.lock().unwrap().take().ok_or(Indeterminate)?;
            entered.send(()).map_err(|_| Indeterminate)?;
            release.recv_timeout(Duration::from_secs(5)).map_err(|_| Indeterminate)?;
            let result = self.inner.write(p, blob); let _ = self.finished.send(()); result
        }
        fn delete(&self, p: Target) -> Result<(), Indeterminate> { self.inner.delete(p) }
    }
    let raw = Raw::default();
    let (entered_tx, entered) = mpsc::channel(); let (release, release_rx) = mpsc::channel();
    let (finished_tx, finished) = mpsc::channel();
    let blocking = Blocking { inner: raw.clone(), gate: Arc::new(Mutex::new(Some((entered_tx, release_rx)))), finished: finished_tx };
    let mode = CredentialMode::new(blocking, Http::default()).unwrap();
    let catalog = ["commandcode", "opencode-go"].into_iter().map(|id| CatalogEntry { id: id.into(), ..Default::default() }).collect();
    let sources = [Provider::CommandCode, Provider::OpenCode].into_iter().map(|p| (id(p).into(), mode.source(p))).collect();
    let c = Coordinator::new(catalog, sources, Arc::new(UsageHistory::new()), Arc::new(SystemClock::default())).unwrap();
    let f = field(); let mut editor = Editor::new(f.clone(), Bridge::new(mode, c));
    editor.fake_activate().unwrap(); editor.submit().unwrap();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    f.filled.set(true); editor.stop().unwrap();
    assert!(!f.filled.get()); assert_eq!(editor.poll(), Ok(None));
    assert_eq!(raw.0.lock().unwrap().writes, 0);
    release.send(()).unwrap(); finished.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(raw.0.lock().unwrap().writes, 1);
    assert_eq!(editor.poll(), Ok(None)); assert!(editor.fake_activate().is_err());
    editor.worker.coordinator.shutdown();
}
