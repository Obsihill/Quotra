//! Never-shown, synthetic-only in-owner element probe; not an editor API.
use std::{cell::{Cell, RefCell}, collections::HashMap, rc::{Rc, Weak}, sync::Arc, time::{Duration, Instant}};
use naui::windows::Widget as _;
use naui_winui3::Microsoft::UI::Xaml::{Controls::{Button as NativeButton, Grid, PasswordBox}, RoutedEventHandler};
use windows_core::{HSTRING, Interface};
use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindow, IsWindowVisible};

use crate::key_probe::{FakeStore, FakeTransport, FakeWriteGate, DUMMY};
use crate::synthetic_controller::Controller;
use quotra_provider_settings::{Action, Provider};
use zeroize::Zeroizing;
type FakeController = Controller<FakeStore, FakeTransport>;
fn failed() -> naui::Error { naui::Error::new("in-owner synthetic probe", "fixture check failed") }
fn failed_at(stage: &'static str) -> naui::Error { naui::Error::new("in-owner synthetic probe", stage) }
thread_local! {
    static TARGETS: RefCell<HashMap<u64, Weak<State>>> = RefCell::new(HashMap::new());
    static NEXT: Cell<u64> = const { Cell::new(0) };
}
struct State {
    field: PasswordBox,
    active: Cell<bool>, faulted: Cell<bool>, fail_clear: Cell<bool>,
    callbacks: Cell<u32>, submissions: Cell<u32>, result: Cell<Option<bool>>,
    controller: Option<RefCell<FakeController>>,
    waker: RefCell<Option<naui::Sender<()>>>,
    failed_wake: RefCell<Option<naui::Sender<Signal>>>,
    wake_calls: Cell<u32>, notices: RefCell<Vec<crate::synthetic_controller::Notice>>,
    deadline: Cell<Option<Instant>>, simulate_lost_wake: Cell<bool>,
}
impl State {
    fn clear(&self) -> bool {
        !self.fail_clear.get() && self.field.SetPassword(&HSTRING::new()).is_ok()
            && self.field.Password().is_ok_and(|p| p.is_empty())
    }
    fn event(&self, submit: bool) {
        self.callbacks.set(self.callbacks.get() + 1);
        let valid = self.active.get() && !self.faulted.get();
        // Compare only the fixed dummy in WinRT; never convert field contents to a Rust String.
        let candidate = submit && valid && self.field.Password().is_ok_and(|p| p == DUMMY);
        if !submit { self.active.set(false); }
        if !self.clear() {
            self.active.set(false); self.faulted.set(true);
            if let Some(controller) = &self.controller { controller.borrow_mut().shutdown(); }
            self.result.set(Some(false)); return;
        }
        let ok = if submit && candidate {
            let admitted = self.controller.as_ref().is_none_or(|c| {
                let Some(waker) = self.waker.borrow().clone() else { return false; };
                let failed_wake = self.failed_wake.borrow().clone();
                let Some(deadline) = self.deadline.get() else { return false; };
                let simulate_loss = self.simulate_lost_wake.get();
                c.borrow_mut().start_notifying_until(Action::Connect, Some(Zeroizing::new(DUMMY.into())), deadline, move || {
                    let posted = if simulate_loss {
                        if let Some(signal) = &failed_wake { let _ = signal.send(Signal::LostAccepted); }
                        true
                    } else { waker.send(()).is_ok() };
                    if !posted { if let Some(signal) = &failed_wake { let _ = signal.send(Signal::FailedWake); } }
                    posted
                }).is_ok()
            });
            if admitted { self.submissions.set(self.submissions.get() + 1); }
            admitted
        } else if !submit && valid {
            self.controller.as_ref().is_none_or(|c| c.borrow_mut().cancel().is_ok())
        } else { false };
        self.result.set(Some(ok));
    }
}
fn dispatch(id: u64, submit: bool) {
    // No XAML references cross threads and no panic may cross a WinRT ABI.
    let _ = std::panic::catch_unwind(|| {
        let target = TARGETS.with(|m| m.borrow().get(&id).and_then(Weak::upgrade));
        if let Some(target) = target { target.event(submit); }
    });
}
fn panel(stack: &naui::Stack) -> naui::Result<Grid> {
    stack.backend().native_element().cast().map_err(|_| failed())
}
fn size(stack: &naui::Stack) -> naui::Result<u32> {
    panel(stack)?.Children().and_then(|c| c.Size()).map_err(|_| failed())
}
struct Fixture {
    parent: naui::Stack, host: naui::Stack, index: u32, id: u64, state: Rc<State>,
    submit: naui::Button, dismiss: naui::Button,
    submit_native: NativeButton, dismiss_native: NativeButton,
    submit_handler: Option<RoutedEventHandler>, dismiss_handler: Option<RoutedEventHandler>,
    submit_token: Option<i64>, dismiss_token: Option<i64>, attached: bool,
    wake_closer: Option<naui::ChannelCloser>,
}
impl Fixture {
    fn open(ui: &naui::Ui, parent: &naui::Stack, inject_failure: Option<Rc<Cell<bool>>>, controller: Option<FakeController>) -> naui::Result<Self> {
        let host = ui.stack(naui::Orientation::Vertical)?;
        let field = ui.password_input()?;
        let submit = ui.button("Synthetic submit")?;
        let dismiss = ui.button("Synthetic dismiss")?;
        host.append(&field); host.append(&submit); host.append(&dismiss);
        if size(&host)? != 3 { return Err(failed()); }
        let state = Rc::new(State { field: field.backend().native_element().cast().map_err(|_| failed())?, active: Cell::new(true), faulted: Cell::new(false), fail_clear: Cell::new(false), callbacks: Cell::new(0), submissions: Cell::new(0), result: Cell::new(None), controller: controller.map(RefCell::new), waker: RefCell::new(None), failed_wake: RefCell::new(None), wake_calls: Cell::new(0), notices: RefCell::new(Vec::new()), deadline: Cell::new(None), simulate_lost_wake: Cell::new(false) });
        let submit_native: NativeButton = submit.backend().native_element().cast().map_err(|_| failed())?;
        let dismiss_native: NativeButton = dismiss.backend().native_element().cast().map_err(|_| failed())?;
        let index = size(parent)?;
        let id = NEXT.with(|n| { let id = n.get(); n.set(id.checked_add(1).expect("synthetic ids exhausted")); id });
        TARGETS.with(|m| { m.borrow_mut().insert(id, Rc::downgrade(&state)); });
        let mut fixture = Self { parent: parent.clone(), host: host.clone(), index, id, state, submit, dismiss, submit_native, dismiss_native, submit_handler: None, dismiss_handler: None, submit_token: None, dismiss_token: None, attached: false, wake_closer: None };
        let submit_handler = RoutedEventHandler::new(move |_, _| { dispatch(id, true); Ok(()) });
        fixture.submit_token = Some(fixture.submit_native.Click(&submit_handler).map_err(|_| failed())?);
        fixture.submit_handler = Some(submit_handler);
        let dismiss_handler = RoutedEventHandler::new(move |_, _| { dispatch(id, false); Ok(()) });
        fixture.dismiss_token = Some(fixture.dismiss_native.Click(&dismiss_handler).map_err(|_| failed())?);
        fixture.dismiss_handler = Some(dismiss_handler);
        parent.append(&host);
        fixture.attached = true;
        if size(parent)? != index + 1 || !fixture.at_index()? { return Err(failed()); }
        if let Some(audit) = inject_failure {
            fixture.state.field.SetPassword(&HSTRING::from(DUMMY)).map_err(|_| failed())?;
            fixture.close()?;
            fixture.invoke_late()?;
            if fixture.state.callbacks.get() != 0 || !fixture.state.field.Password().map_err(|_| failed())?.is_empty() { return Err(failed()); }
            audit.set(true);
            return Err(failed_at("injected after attach"));
        }
        Ok(fixture)
    }
    fn at_index(&self) -> naui::Result<bool> {
        let element = panel(&self.parent)?.Children().and_then(|c| c.GetAt(self.index)).map_err(|_| failed())?;
        Ok(element == self.host.backend().native_element())
    }
    fn invoke_late(&self) -> naui::Result<()> {
        use naui_winui3::Microsoft::UI::Xaml::RoutedEventArgs;
        for handler in [&self.submit_handler, &self.dismiss_handler].into_iter().flatten() {
            handler.Invoke(None::<&windows_core::IInspectable>, None::<&RoutedEventArgs>).map_err(|_| failed())?;
        }
        Ok(())
    }
    fn close_wake(&mut self) {
        if let Some(closer) = self.wake_closer.take() { closer.close(); }
        self.state.waker.borrow_mut().take();
        self.state.failed_wake.borrow_mut().take();
    }
    fn close(&mut self) -> naui::Result<()> {
        self.state.active.set(false);
        self.close_wake();
        if let Some(controller) = &self.state.controller { controller.borrow_mut().shutdown(); }
        if !self.state.clear() { self.state.faulted.set(true); return Err(failed()); }
        if let Some(token) = self.submit_token {
            self.submit_native.RemoveClick(token).map_err(|_| failed())?;
            self.submit_token = None;
        }
        if let Some(token) = self.dismiss_token {
            self.dismiss_native.RemoveClick(token).map_err(|_| failed())?;
            self.dismiss_token = None;
        }
        if self.attached {
            if size(&self.parent)? != self.index + 1 || !self.at_index()? { return Err(failed()); }
            // The controls are still attached and the registry still resolves the id:
            // these automation invokes verify that native unsubscription took effect.
            let callbacks = self.state.callbacks.get();
            self.submit.click(); self.dismiss.click();
            if self.state.callbacks.get() != callbacks { return Err(failed()); }
        }
        TARGETS.with(|m| { m.borrow_mut().remove(&self.id); });
        if self.attached {
            self.parent.remove(self.index as usize);
            if size(&self.parent)? != self.index { return Err(failed()); }
            self.attached = false;
        }
        Ok(())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        // Best effort only on an unexpected smoke failure; no real values enter this fixture.
        let _ = self.close();
        TARGETS.with(|m| { m.borrow_mut().remove(&self.id); });
    }
}
fn exercise(ui: &naui::Ui, parent: &naui::Stack) -> naui::Result<()> {
    let baseline = size(parent)?;
    let targets = TARGETS.with(|m| m.borrow().len());
    let audited = Rc::new(Cell::new(false));
    if Fixture::open(ui, parent, Some(audited.clone()), None).is_ok() || !audited.get()
        || size(parent)? != baseline || TARGETS.with(|m| m.borrow().len()) != targets {
        return Err(failed_at("injected open failure cleanup"));
    }
    for cycle in 0..4 {
        let mut f = Fixture::open(ui, parent, None, None).map_err(|_| failed_at("open"))?;
        if size(parent)? != baseline + 1 { return Err(failed_at("attach")); }
        f.state.field.SetPassword(&HSTRING::from(DUMMY)).map_err(|_| failed_at("put dummy"))?;
        f.submit.click();
        if f.state.result.get() != Some(true) || f.state.submissions.get() != 1 || !f.state.field.Password().map_err(|_| failed())?.is_empty() { return Err(failed_at("submit callback or clear")); }
        f.state.field.SetPassword(&HSTRING::from(DUMMY)).map_err(|_| failed())?;
        if cycle <= 1 {
            f.state.fail_clear.set(true);
            if cycle == 0 { f.dismiss.click(); } else { f.submit.click(); }
            if f.state.result.get() != Some(false) || !f.state.faulted.get() || f.state.submissions.get() != 1
                || f.state.field.Password().map_err(|_| failed())?.is_empty()
                || f.close().is_ok() || size(parent)? != baseline + 1 { return Err(failed_at("injected clear failure")); }
            f.state.fail_clear.set(false);
            f.submit.click();
            if f.state.result.get() != Some(false) || f.state.submissions.get() != 1 || !f.state.field.Password().map_err(|_| failed())?.is_empty() { return Err(failed_at("faulted submit retry")); }
        } else {
            f.dismiss.click();
            if f.state.result.get() != Some(true) || !f.state.field.Password().map_err(|_| failed())?.is_empty() { return Err(failed_at("dismiss")); }
        }
        let callbacks = f.state.callbacks.get();
        f.close().map_err(|_| failed_at("close"))?;
        f.invoke_late()?;
        f.submit.click(); f.dismiss.click();
        if f.state.callbacks.get() != callbacks || f.state.submissions.get() != 1 || size(parent)? != baseline
            || TARGETS.with(|m| m.borrow().len()) != targets { return Err(failed_at("late events or detach")); }
    }
    Ok(())
}
// A gate is released even if a smoke assertion or watchdog fails. This is not
// a hard bound on backend calls, scheduler delays, locks or process termination.
struct ReleaseGate(Arc<FakeWriteGate>);
impl Drop for ReleaseGate { fn drop(&mut self) { self.0.release(); } }

fn fake_controller(raw: FakeStore) -> naui::Result<FakeController> {
    let mode = crate::credentials::CredentialMode::new_synthetic(raw, FakeTransport).map_err(|_| failed())?;
    let catalog = ["commandcode", "opencode-go"].into_iter().map(|id| quotra_app_core::CatalogEntry { id: id.into(), ..Default::default() }).collect();
    let sources = [("commandcode".into(), mode.source(Provider::CommandCode)), ("opencode-go".into(), mode.source(Provider::OpenCode))].into_iter().collect();
    let coordinator = quotra_runtime::Coordinator::new_without_sampling(catalog, sources, Arc::new(quotra_runtime::SystemClock::default())).map_err(|_| failed())?;
    let mut controller = Controller::new_synthetic(mode, coordinator);
    controller.select(Provider::OpenCode).map_err(|_| failed())?;
    Ok(controller)
}

#[derive(Clone, Copy)]
enum Signal { Start, Entered, Delivered(bool), FailedWake, LostAccepted, Deadline, Cleaned }

// Confirms that naui actually releases the closed channel's receiving closure.
struct HandlerDrop(Rc<Cell<bool>>);
impl Drop for HandlerDrop { fn drop(&mut self) { self.0.set(true); } }

// This driver is synthetic smoke infrastructure, not a production editor. Its
// only UI-thread completion poll runs inside the naui channel callback. An
// independent one-shot timer checks the deadline without polling the worker.
// The worker and fake gate post signals; no UI-thread sleep or periodic poll. Gate
// release and other short lock acquisitions are not strict nonblocking bounds.
struct Driver {
    ui: naui::Ui, parent: naui::Stack, baseline: u32, targets: usize,
    stage: usize, fixture: Option<Fixture>, raw: Option<FakeStore>, gate: Option<ReleaseGate>,
    signals: Option<naui::Sender<Signal>>, closer: Option<naui::ChannelCloser>,
    handler_dropped: Option<Rc<Cell<bool>>>,
    lost_accepted: bool,
    finished: Option<Box<dyn FnOnce(bool)>>, ui_thread: std::thread::ThreadId,
}
impl Driver {
    fn start(&mut self) -> naui::Result<()> {
        if self.stage == 0 {
            // Clearing must succeed before any credential work can be admitted.
            let raw = FakeStore::default();
            let mut f = Fixture::open(&self.ui, &self.parent, None, Some(fake_controller(raw.clone())?))?;
            f.state.field.SetPassword(&HSTRING::from(DUMMY)).map_err(|_| failed())?;
            f.state.fail_clear.set(true);
            f.submit.click();
            if f.state.result.get() != Some(false) || !f.state.faulted.get() || f.state.submissions.get() != 0
                || raw.writes().map_err(|_| failed())? != 0 || f.state.controller.as_ref().ok_or_else(failed)?.borrow().has_pending()
                || f.close().is_ok() || size(&self.parent)? != self.baseline + 1 { return Err(failed_at("clear before admission")); }
            f.state.fail_clear.set(false);
            f.submit.click();
            if f.state.result.get() != Some(false) || f.state.submissions.get() != 0
                || !f.state.field.Password().map_err(|_| failed())?.is_empty() { return Err(failed_at("faulted admission retry")); }
            f.close()?; f.invoke_late()?;
            if size(&self.parent)? != self.baseline || TARGETS.with(|m| m.borrow().len()) != self.targets { return Err(failed_at("clear admission cleanup")); }
        }
        let raw = FakeStore::default();
        let gate = Arc::new(FakeWriteGate::default());
        self.gate = Some(ReleaseGate(gate.clone()));
        raw.gate_writes(gate.clone()).map_err(|_| failed())?;
        let signal = self.signals.as_ref().ok_or_else(failed)?.clone();
        let entered = signal.clone();
        gate.on_enter(move || { let _ = entered.send(Signal::Entered); }).map_err(|_| failed())?;
        let mut f = Fixture::open(&self.ui, &self.parent, None, Some(fake_controller(raw.clone())?))?;
        let target = Rc::downgrade(&f.state);
        let ui_thread = self.ui_thread;
        let dropped = Rc::new(Cell::new(false));
        let audit = HandlerDrop(dropped.clone());
        self.handler_dropped = Some(dropped);
        let waker = self.ui.tasks().channel(move |()| {
            let _keep_audit = &audit;
            let good = if let Some(state) = target.upgrade() {
                state.wake_calls.set(state.wake_calls.get() + 1);
                let result = state.controller.as_ref().and_then(|c| {
                    let mut c = c.borrow_mut();
                    c.poll().ok().map(|notices| (notices, c.has_pending()))
                });
                if let Some((notices, pending)) = result {
                    state.notices.borrow_mut().extend(notices);
                    if pending && std::thread::current().id() == ui_thread { return; }
                    std::thread::current().id() == ui_thread
                } else { false }
            } else { false };
            let _ = signal.send(Signal::Delivered(good));
        });
        f.wake_closer = Some(waker.closer());
        *f.state.waker.borrow_mut() = Some(waker);
        *f.state.failed_wake.borrow_mut() = self.signals.clone();
        let timeout = if self.stage == 4 { Duration::from_secs(1) } else { Duration::from_secs(5) };
        f.state.deadline.set(Some(Instant::now().checked_add(timeout).ok_or_else(failed)?));
        f.state.simulate_lost_wake.set(self.stage == 4);
        self.lost_accepted = false;
        let target = Rc::downgrade(&f.state);
        let timer_signal = self.signals.as_ref().ok_or_else(failed)?.clone();
        self.ui.tasks().after(timeout + Duration::from_millis(250), move || {
            if let Some(state) = target.upgrade() {
                if state.controller.as_ref().is_some_and(|c| c.borrow_mut().check_deadlines(Instant::now()).is_err()) {
                    let _ = timer_signal.send(Signal::Deadline);
                }
            }
        });
        f.state.field.SetPassword(&HSTRING::from(DUMMY)).map_err(|_| failed())?;
        f.submit.click();
        if f.state.result.get() != Some(true) || f.state.submissions.get() != 1
            || !f.state.field.Password().map_err(|_| failed())?.is_empty()
            || !f.state.controller.as_ref().ok_or_else(failed)?.borrow().has_pending() { return Err(failed_at("dispatch submit")); }
        self.raw = Some(raw);
        self.fixture = Some(f);
        Ok(())
    }
    fn entered(&mut self) -> naui::Result<()> {
        let f = self.fixture.as_mut().ok_or_else(failed)?;
        let raw = self.raw.as_ref().ok_or_else(failed)?;
        let gate = &self.gate.as_ref().ok_or_else(failed)?.0;
        let state = f.state.clone();
        let controller = state.controller.as_ref().ok_or_else(failed)?;
        if !gate.entered() || raw.writes().map_err(|_| failed())? != 0
            || controller.borrow().coordinator().state().providers.iter().find(|p| p.catalog.id == "opencode-go").is_none_or(|p| p.linked) { return Err(failed_at("entered and suspended")); }
        f.state.field.SetPassword(&HSTRING::from(DUMMY)).map_err(|_| failed())?;
        f.submit.click();
        if f.state.result.get() != Some(false) || f.state.submissions.get() != 1
            || !f.state.field.Password().map_err(|_| failed())?.is_empty() { return Err(failed_at("duplicate admission")); }
        match self.stage {
            0 | 4 => {},
            1 => {
                f.state.field.SetPassword(&HSTRING::from(DUMMY)).map_err(|_| failed())?;
                f.dismiss.click();
                if f.state.result.get() != Some(true) || f.state.active.get() || !controller.borrow().has_pending()
                    || !f.state.field.Password().map_err(|_| failed())?.is_empty() { return Err(failed_at("dismiss before completion")); }
                // Reselection must not allow the old notice to target this view.
                controller.borrow_mut().select(Provider::OpenCode).map_err(|_| failed())?;
            },
            2 => {
                f.state.field.SetPassword(&HSTRING::from(DUMMY)).map_err(|_| failed())?;
                f.state.fail_clear.set(true); f.dismiss.click();
                if f.state.result.get() != Some(false) || !f.state.faulted.get() || controller.borrow().has_pending()
                    || f.close().is_ok() || size(&self.parent)? != self.baseline + 1 { return Err(failed_at("clear failure shutdown")); }
            },
            3 => {
                // A queued wake is discarded; the worker's actual later post
                // is rejected after cleanup, despite its already-admitted write.
                let sender = f.state.waker.borrow().clone().ok_or_else(failed)?;
                if sender.send(()).is_err() { return Err(failed_at("queue wake")); }
                f.close_wake();
                if sender.send(()).is_ok() { return Err(failed_at("closed wake accepted")); }
                f.close()?;
                f.invoke_late()?;
                if f.state.wake_calls.get() != 0 || size(&self.parent)? != self.baseline { return Err(failed_at("closed wake cleanup")); }
            },
            _ => return Err(failed()),
        }
        gate.release();
        Ok(())
    }
    fn delivered(&mut self, good: bool) -> naui::Result<()> {
        use quotra_credential_store::{Provider as Target, RawReader};
        use crate::synthetic_controller::Notice;
        if self.stage > 1 || !good { return Err(failed_at("unexpected dispatcher delivery")); }
        let f = self.fixture.as_ref().ok_or_else(failed)?;
        let raw = self.raw.as_ref().ok_or_else(failed)?;
        let expected = if self.stage == 0 { vec![Notice { provider: Provider::OpenCode, action: Action::Connect, result: Ok(true) }] } else { Vec::new() };
        let controller = f.state.controller.as_ref().ok_or_else(failed)?.borrow();
        if f.state.wake_calls.get() == 0 || *f.state.notices.borrow() != expected || controller.has_pending()
            || raw.writes().map_err(|_| failed())? != 1 || raw.read(Target::OpenCodeGo).map_err(|_| failed())?.is_none()
            || controller.coordinator().state().providers.iter().find(|p| p.catalog.id == "opencode-go").is_none_or(|p| !p.linked) { return Err(failed_at("dispatcher reconciliation or notice")); }
        drop(controller);
        self.next()
    }
    fn failed_wake(&mut self) -> naui::Result<()> {
        if !(2..=3).contains(&self.stage) { return Err(failed_at("unexpected failed wake")); }
        let f = self.fixture.as_mut().ok_or_else(failed)?;
        let raw = self.raw.as_ref().ok_or_else(failed)?;
        let controller = f.state.controller.as_ref().ok_or_else(failed)?;
        if raw.writes().map_err(|_| failed())? != 1 || f.state.wake_calls.get() != 0
            || !f.state.notices.borrow().is_empty() || controller.borrow().has_pending()
            || controller.borrow_mut().select(Provider::OpenCode).is_ok() { return Err(failed_at("late failed wake")); }
        f.state.fail_clear.set(false);
        self.next()
    }
    fn deadline(&mut self) -> naui::Result<()> {
        if self.stage != 4 || !self.lost_accepted { return Err(failed_at("unexpected deadline")); }
        let f = self.fixture.as_ref().ok_or_else(failed)?;
        let raw = self.raw.as_ref().ok_or_else(failed)?;
        let mut controller = f.state.controller.as_ref().ok_or_else(failed)?.borrow_mut();
        if raw.writes().map_err(|_| failed())? != 1 || f.state.wake_calls.get() != 0
            || !f.state.notices.borrow().is_empty() || !controller.has_pending()
            || controller.poll().is_ok() || controller.select(Provider::OpenCode).is_ok()
            || controller.coordinator().state().providers.iter().find(|p| p.catalog.id == "opencode-go").is_none_or(|p| p.linked) {
            return Err(failed_at("lost accepted wake deadline"));
        }
        drop(controller);
        self.next()
    }
    fn next(&mut self) -> naui::Result<()> {
        let mut f = self.fixture.take().ok_or_else(failed)?;
        let callbacks = f.state.callbacks.get();
        f.close()?; f.invoke_late()?; f.submit.click(); f.dismiss.click();
        if f.state.callbacks.get() != callbacks || size(&self.parent)? != self.baseline
            || TARGETS.with(|m| m.borrow().len()) != self.targets { return Err(failed_at("dispatch event cleanup")); }
        self.raw.take(); self.gate.take();
        // Channel close deregisters its UI-local closure on a later pump.
        let sender = self.signals.as_ref().ok_or_else(failed)?.clone();
        self.ui.tasks().after(Duration::from_millis(30), move || { let _ = sender.send(Signal::Cleaned); });
        Ok(())
    }
    fn cleaned(&mut self) -> naui::Result<()> {
        if !self.handler_dropped.take().is_some_and(|flag| flag.get()) { return Err(failed_at("channel handler retained")); }
        self.stage += 1;
        if self.stage == 5 { self.finish(true); Ok(()) } else { self.start() }
    }
    fn event(&mut self, signal: Signal) -> naui::Result<()> {
        if std::thread::current().id() != self.ui_thread { return Err(failed_at("wrong thread")); }
        match signal { Signal::Start => self.start(), Signal::Entered => self.entered(), Signal::Delivered(ok) => self.delivered(ok), Signal::FailedWake => self.failed_wake(), Signal::LostAccepted => { if self.stage != 4 || self.lost_accepted { return Err(failed_at("unexpected accepted wake")); } self.lost_accepted = true; Ok(()) }, Signal::Deadline => self.deadline(), Signal::Cleaned => self.cleaned() }
    }
    fn finish(&mut self, good: bool) {
        if self.finished.is_none() { return; }
        if !good { eprintln!("in-owner dispatch: failed or timed out at synthetic stage {}", self.stage); }
        if let Some(gate) = self.gate.take() { drop(gate); }
        if let Some(mut f) = self.fixture.take() { let _ = f.close(); }
        self.raw.take();
        if let Some(closer) = self.closer.take() { closer.close(); }
        self.signals.take();
        if good { eprintln!("native-winui-smoke: in-owner worker dispatcher, stale, closed and lost wakes, deadline and checked cleanup verified"); }
        if let Some(done) = self.finished.take() { done(good); }
    }
}

fn exercise_worker(ui: &naui::Ui, parent: &naui::Stack, finished: impl FnOnce(bool) + 'static) -> naui::Result<()> {
    let tasks = ui.tasks();
    let driver = Rc::new(RefCell::new(Driver {
        ui: ui.clone(), parent: parent.clone(), baseline: size(parent)?, targets: TARGETS.with(|m| m.borrow().len()),
        stage: 0, fixture: None, raw: None, gate: None, signals: None, closer: None, handler_dropped: None, lost_accepted: false,
        finished: Some(Box::new(finished)), ui_thread: std::thread::current().id(),
    }));
    let target = driver.clone();
    let sender = tasks.channel(move |signal| {
        let mut d = target.borrow_mut();
        if let Err(e) = d.event(signal) { eprintln!("in-owner dispatch: {e}"); d.finish(false); }
    });
    { let mut d = driver.borrow_mut(); d.closer = Some(sender.closer()); d.signals = Some(sender.clone()); }
    let weak = Rc::downgrade(&driver);
    tasks.after(Duration::from_secs(8), move || {
        if let Some(driver) = weak.upgrade() { driver.borrow_mut().finish(false); }
    });
    if sender.send(Signal::Start).is_err() {
        driver.borrow_mut().finish(false);
        return Err(failed());
    }
    Ok(())
}
/// Two actually delivered naui tasks bracket all element opens/closures.
pub fn smoke(ui: &naui::Ui, window: &naui::Window, parent: &naui::Stack, finished: impl FnOnce(bool) + 'static) -> naui::Result<()> {
    let native = window.backend().native_window();
    let content = native.Content().map_err(|_| failed())?;
    let hwnd = unsafe { native.cast::<naui_winui3::IWindowNative>().map_err(|_| failed())?.WindowHandle() }.map_err(|_| failed())?.0;
    if unsafe { IsWindow(hwnd) } == 0 || unsafe { IsWindowVisible(hwnd) } != 0 { return Err(failed()); }
    let ui = ui.clone(); let parent = parent.clone(); let tasks = ui.tasks(); let later = tasks.clone();
    let ui_thread = std::thread::current().id();
    tasks.after(Duration::from_millis(20), move || {
        let exercise_result = exercise(&ui, &parent);
        if let Err(ref e) = exercise_result { eprintln!("in-owner probe: {e}"); }
        if std::thread::current().id() != ui_thread || exercise_result.is_err()
            || unsafe { IsWindow(hwnd) == 0 || IsWindowVisible(hwnd) != 0 }
            || !native.Content().is_ok_and(|now| now == content) { finished(false); return; }
        let done = Rc::new(RefCell::new(Some(finished)));
        let next_done = done.clone();
        let started = exercise_worker(&ui, &parent, move |good| {
            later.after(Duration::from_millis(20), move || {
                let good = good && std::thread::current().id() == ui_thread
                    && unsafe { IsWindow(hwnd) != 0 && IsWindowVisible(hwnd) == 0 }
                    && native.Content().is_ok_and(|now| now == content);
                if let Some(done) = next_done.borrow_mut().take() { done(good); }
            });
        });
        if let Err(e) = started {
            eprintln!("in-owner dispatcher setup: {e}");
            if let Some(done) = done.borrow_mut().take() { done(false); }
        }
    });
    Ok(())
}
