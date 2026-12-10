//! A hidden synthetic-only editor prototype. Never accepts a real credential.
use std::{cell::{Cell, RefCell}, rc::Rc, sync::{Arc, Mutex}, time::{Duration, Instant}};
use naui::windows::Widget as _;
use naui_winui3::Microsoft::UI::Xaml::{Controls::PasswordBox, DependencyObject, Markup::XamlReader};
use windows::Foundation::IPropertyValue;
use windows_core::{HSTRING, Interface};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, IsWindow, IsWindowVisible, SetWindowPos, GWL_EXSTYLE, WS_EX_NOACTIVATE, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER};
use zeroize::Zeroizing;
use crate::key_lifecycle::{Bridge, Editor, Field};
use quotra_credential_store::{Error as ReadError, Indeterminate, Provider as Target, RawReader, RawStore};
use quotra_providers::{http::{Request, Response, Transport}, ProviderError};

pub(crate) const DUMMY: &str = "synthetic-key-a";
fn failed() -> naui::Error { naui::Error::new("synthetic editor smoke", "hidden event or checked native clear failed") }

#[derive(Default)]
struct StoreState { values: std::collections::HashMap<Target, Zeroizing<Vec<u8>>>, writes: usize, write_gate: Option<Arc<FakeWriteGate>> }
#[derive(Clone, Default)]
pub(crate) struct FakeStore(Arc<Mutex<StoreState>>);
// Smoke-only synchronization: the worker enters the fake write before the UI
// dismisses. Timeout and the caller's release guard prevent an orphaned wait.
#[derive(Default)]
pub(crate) struct FakeWriteGate {
    entered: std::sync::atomic::AtomicBool,
    entered_notify: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    released: Mutex<bool>,
    wake: std::sync::Condvar,
}
impl FakeWriteGate {
    pub(crate) fn entered(&self) -> bool { self.entered.load(std::sync::atomic::Ordering::SeqCst) }
    pub(crate) fn on_enter(&self, notify: impl FnOnce() + Send + 'static) -> Result<(), ()> {
        *self.entered_notify.lock().map_err(|_| ())? = Some(Box::new(notify)); Ok(())
    }
    pub(crate) fn release(&self) {
        *self.released.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.wake.notify_all();
    }
    fn wait(&self) -> Result<(), Indeterminate> {
        let released = self.released.lock().map_err(|_| Indeterminate)?;
        self.entered.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(notify) = self.entered_notify.lock().map_err(|_| Indeterminate)?.take() { notify(); }
        let (released, _) = self.wake.wait_timeout_while(released, Duration::from_secs(5), |v| !*v).map_err(|_| Indeterminate)?;
        if *released { Ok(()) } else { Err(Indeterminate) }
    }
}
impl FakeStore {
    pub(crate) fn gate_writes(&self, gate: Arc<FakeWriteGate>) -> Result<(), ()> {
        self.0.lock().map_err(|_| ())?.write_gate = Some(gate); Ok(())
    }
    pub(crate) fn writes(&self) -> Result<usize, ()> { Ok(self.0.lock().map_err(|_| ())?.writes) }
}
impl RawReader for FakeStore {
    fn read(&self, p: Target) -> Result<Option<Zeroizing<Vec<u8>>>, ReadError> {
        self.0.lock().map(|s| s.values.get(&p).cloned()).map_err(|_| ReadError::Unavailable)
    }
}
impl RawStore for FakeStore {
    fn write(&self, p: Target, blob: &[u8]) -> Result<(), Indeterminate> {
        let gate = self.0.lock().map_err(|_| Indeterminate)?.write_gate.clone();
        if let Some(gate) = gate { gate.wait()?; }
        let mut state = self.0.lock().map_err(|_| Indeterminate)?;
        state.values.insert(p, Zeroizing::new(blob.to_vec())); state.writes += 1; Ok(())
    }
    fn delete(&self, p: Target) -> Result<(), Indeterminate> {
        let mut state = self.0.lock().map_err(|_| Indeterminate)?;
        state.values.remove(&p); state.writes += 1; Ok(())
    }
}
pub(crate) struct FakeTransport;
impl Transport for FakeTransport {
    fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
        if request.bearer != DUMMY { return Err(ProviderError("unexpected synthetic request".into())); }
        let body = match request.url {
            "https://opencode.ai/zen/go/v1/usage" => r#"{"usage":{"monthly":{"percent":20}}}"#,
            "https://api.commandcode.ai/alpha/whoami?limits=1" => r#"{"data":{"org":{"id":"test-org"}}}"#,
            "https://api.commandcode.ai/alpha/billing/credits?orgId=test-org" => r#"{"credits":{"monthlyCredits":60}}"#,
            "https://api.commandcode.ai/alpha/billing/subscriptions?orgId=test-org" => r#"{"planId":"individual-pro-v1","status":"active"}"#,
            _ => return Err(ProviderError("unexpected synthetic endpoint".into())),
        };
        Ok(Response { status: 200, body: body.into() })
    }
}
struct NativeField(PasswordBox);
impl Field for NativeField {
    fn candidate(&self) -> Result<Zeroizing<String>, ()> {
        // Never convert the native value into a Rust String. Equality gates the
        // operation to the fixed dummy; WinRT still holds its own native copies.
        if self.0.Password().map_err(|_| ())? != DUMMY { return Err(()); }
        Ok(Zeroizing::new(DUMMY.to_owned()))
    }
    fn clear_checked(&self) -> Result<(), ()> {
        self.0.SetPassword(&HSTRING::new()).map_err(|_| ())?;
        if !self.0.Password().map_err(|_| ())?.is_empty() { return Err(()); }
        Ok(())
    }
}
type Fixture = Editor<NativeField, Bridge<FakeStore, FakeTransport>>;
fn put_dummy(field: &PasswordBox) -> naui::Result<()> {
    field.SetPassword(&HSTRING::from(DUMMY)).map_err(|_| failed())
}
fn is_empty(field: &PasswordBox) -> naui::Result<bool> { Ok(field.Password().map_err(|_| failed())?.is_empty()) }

/// A never-shown window and synthetic handlers, with a fake activation bit.
/// Test automation clicks installed button handlers, not physical input.
pub fn hidden_smoke(ui: &naui::Ui) -> naui::Result<()> {
    let window = ui.window("Synthetic editor probe", 360.0, 180.0)?;
    let field = ui.password_input()?;
    let root = ui.stack(naui::Orientation::Vertical)?;
    let submit = ui.button("Submit synthetic")?;
    let cancel = ui.button("Cancel synthetic")?;
    let hide = ui.button("Hide synthetic")?;
    let stop = ui.button("Stop synthetic")?;
    root.append(&field); root.append(&submit); root.append(&cancel); root.append(&hide); root.append(&stop);
    window.set_child(&root);
    let native = window.backend().native_window().cast::<naui_winui3::IWindowNative>().map_err(|_| failed())?;
    let hwnd = unsafe { native.WindowHandle() }.map_err(|_| failed())?.0;
    if unsafe { IsWindow(hwnd) } == 0 || unsafe { IsWindowVisible(hwnd) } != 0
        || (unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_NOACTIVATE) != 0 { return Err(failed()); }
    let control: PasswordBox = field.backend().native_element().cast().map_err(|_| failed())?;
    // Reduced projection omits the enum accessor: use XAML to set Peek and
    // inspect the effective dependency property and masking character.
    let source: PasswordBox = XamlReader::Load(&HSTRING::from(
        r#"<PasswordBox xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation" PasswordRevealMode="Peek" />"#,
    )).and_then(|x| x.cast()).map_err(|_| failed())?;
    let prop = PasswordBox::PasswordRevealModeProperty().map_err(|_| failed())?;
    let source_obj: DependencyObject = source.cast().map_err(|_| failed())?;
    let obj: DependencyObject = control.cast().map_err(|_| failed())?;
    obj.SetValue(&prop, &source_obj.GetValue(&prop).map_err(|_| failed())?).map_err(|_| failed())?;
    let effective: IPropertyValue = obj.GetValue(&prop).and_then(|v| v.cast()).map_err(|_| failed())?;
    if effective.GetInt32().map_err(|_| failed())? != 0 || control.PasswordChar().map_err(|_| failed())?.is_empty() { return Err(failed()); }

    let raw = FakeStore::default();
    let mode = crate::credentials::CredentialMode::new_synthetic(raw.clone(), FakeTransport).map_err(|_| failed())?;
    let catalog = ["commandcode", "opencode-go"].into_iter().map(|id| quotra_app_core::CatalogEntry { id: id.into(), ..Default::default() }).collect();
    let sources = [("commandcode".to_owned(), mode.source(quotra_provider_settings::Provider::CommandCode)), ("opencode-go".to_owned(), mode.source(quotra_provider_settings::Provider::OpenCode))].into_iter().collect();
    let coordinator = quotra_runtime::Coordinator::new(catalog, sources, Arc::new(quotra_core::UsageHistory::new()), Arc::new(quotra_runtime::SystemClock::default())).map_err(|_| failed())?;
    let editor: Rc<RefCell<Fixture>> = Rc::new(RefCell::new(Editor::new(NativeField(control.clone()), Bridge::new(mode, coordinator))));
    // The result cells verify the installed callbacks actually ran. No secret
    // or raw error is passed to a label, log, panic, or file.
    let submit_result = Rc::new(Cell::new(None));
    let cancel_result = Rc::new(Cell::new(None));
    let hide_result = Rc::new(Cell::new(None));
    let stop_result = Rc::new(Cell::new(None));
    let close_result = Rc::new(Cell::new(None));
    { let e = editor.clone(); let r = submit_result.clone(); submit.on_click(move || r.set(Some(e.borrow_mut().submit().is_ok()))); }
    { let e = editor.clone(); let r = cancel_result.clone(); cancel.on_click(move || r.set(Some(e.borrow_mut().cancel().is_ok()))); }
    { let e = editor.clone(); let r = hide_result.clone(); hide.on_click(move || {
        let cleared = e.borrow_mut().hide().is_ok();
        // The HWND is already hidden. Request a real no-activate hide without
        // ever showing it; this cannot prove a visible-to-hidden transition.
        let hidden = cleared && unsafe { SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, SWP_HIDEWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER) } != 0;
        r.set(Some(hidden));
    }); }
    { let e = editor.clone(); let r = stop_result.clone(); stop.on_click(move || r.set(Some(e.borrow_mut().stop().is_ok()))); }
    { let e = editor.clone(); let r = close_result.clone(); window.on_close_request(move || {
        let ok = e.borrow_mut().close().is_ok(); r.set(Some(ok));
        if ok { naui::CloseResponse::Close } else { naui::CloseResponse::KeepOpen }
    }); }

    // Inactive and unexpected input paths must clear and never start work.
    put_dummy(&control)?; submit.click();
    if submit_result.get() != Some(false) || !is_empty(&control)? || editor.borrow().pending { return Err(failed()); }
    editor.borrow_mut().fake_activate().map_err(|_| failed())?;
    control.SetPassword(&HSTRING::from("other-synthetic-value")).map_err(|_| failed())?;
    submit.click();
    if submit_result.get() != Some(false) || !is_empty(&control)? || editor.borrow().pending { return Err(failed()); }
    put_dummy(&control)?; submit.click();
    if submit_result.get() != Some(true) || !is_empty(&control)? || !editor.borrow().pending { return Err(failed()); }
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(ok) = editor.borrow_mut().poll().map_err(|_| failed())? { if !ok { return Err(failed()); } break; }
        if Instant::now() >= end { return Err(failed()); }
        std::thread::sleep(Duration::from_millis(2)); // smoke only, not a production dispatcher
    }
    if raw.0.lock().map_err(|_| failed())?.writes != 1 { return Err(failed()); }
    put_dummy(&control)?; cancel.click();
    if cancel_result.get() != Some(true) || !is_empty(&control)? || editor.borrow().active { return Err(failed()); }
    editor.borrow_mut().fake_activate().map_err(|_| failed())?;
    put_dummy(&control)?; hide.click();
    if hide_result.get() != Some(true) || !is_empty(&control)? || editor.borrow().active || unsafe { IsWindowVisible(hwnd) } != 0 { return Err(failed()); }
    editor.borrow_mut().fake_activate().map_err(|_| failed())?;
    put_dummy(&control)?; stop.click();
    if stop_result.get() != Some(true) || !is_empty(&control)? || !editor.borrow().stopped { return Err(failed()); }
    put_dummy(&control)?; submit.click();
    if submit_result.get() != Some(false) || !is_empty(&control)? || raw.0.lock().map_err(|_| failed())?.writes != 1 { return Err(failed()); }
    put_dummy(&control)?; window.request_close();
    if close_result.get() != Some(true) || !editor.borrow().closed || !is_empty(&control)? || unsafe { IsWindow(hwnd) } != 0 { return Err(failed()); }
    editor.borrow_mut().worker.coordinator.shutdown();
    eprintln!("native-winui-smoke: synthetic editor handlers, worker and checked clears passed; activation and visibility not tested");
    controller_smoke(ui)?;
    Ok(())
}

/// A separate never-shown fixture. Buttons dispatch only fixed synthetic inputs;
/// neither this fixture nor its controller is constructed by production modes.
fn controller_smoke(ui: &naui::Ui) -> naui::Result<()> {
    use crate::synthetic_controller::{Controller, Notice};
    use quotra_provider_settings::{Action, Provider};

    let window = ui.window("Synthetic provider controller", 360.0, 180.0)?;
    let root = ui.stack(naui::Orientation::Vertical)?;
    let field = ui.password_input()?;
    let command = ui.button("Command Code synthetic")?;
    let opencode = ui.button("OpenCode synthetic")?;
    let connect = ui.button("Connect synthetic")?;
    let inspect = ui.button("Inspect synthetic")?;
    let verify = ui.button("Verify synthetic")?;
    let disconnect = ui.button("Disconnect synthetic")?;
    let cancel = ui.button("Cancel synthetic")?;
    root.append(&field);
    for button in [&command, &opencode, &connect, &inspect, &verify, &disconnect, &cancel] { root.append(button); }
    window.set_child(&root);
    let native = window.backend().native_window().cast::<naui_winui3::IWindowNative>().map_err(|_| failed())?;
    let hwnd = unsafe { native.WindowHandle() }.map_err(|_| failed())?.0;
    if unsafe { IsWindow(hwnd) } == 0 || unsafe { IsWindowVisible(hwnd) } != 0 { return Err(failed()); }
    let control: PasswordBox = field.backend().native_element().cast().map_err(|_| failed())?;
    let raw = FakeStore::default();
    let mode = crate::credentials::CredentialMode::new_synthetic(raw.clone(), FakeTransport).map_err(|_| failed())?;
    let catalog = ["commandcode", "opencode-go"].into_iter().map(|id| quotra_app_core::CatalogEntry { id: id.into(), ..Default::default() }).collect();
    let sources = [("commandcode".to_owned(), mode.source(Provider::CommandCode)), ("opencode-go".to_owned(), mode.source(Provider::OpenCode))].into_iter().collect();
    let coordinator = quotra_runtime::Coordinator::new_without_sampling(catalog, sources, Arc::new(quotra_runtime::SystemClock::default())).map_err(|_| failed())?;
    let controller = Rc::new(RefCell::new(Controller::new_synthetic(mode, coordinator)));
    let clicked = Rc::new(Cell::new(None));
    for (button, provider) in [(&command, Provider::CommandCode), (&opencode, Provider::OpenCode)] {
        let c = controller.clone(); let field = control.clone(); let result = clicked.clone();
        button.on_click(move || {
            let ok = NativeField(field.clone()).clear_checked().is_ok() && c.borrow_mut().select(provider).is_ok();
            if !ok { c.borrow_mut().shutdown(); }
            result.set(Some(ok));
        });
    }
    for (button, action) in [(&connect, Action::Connect), (&inspect, Action::Inspect), (&verify, Action::VerifySaved), (&disconnect, Action::Disconnect)] {
        let c = controller.clone(); let field = control.clone(); let result = clicked.clone();
        button.on_click(move || {
            let field = NativeField(field.clone());
            let key = if action == Action::Connect { field.candidate().map(Some) } else { Ok(None) };
            let cleared = field.clear_checked().is_ok();
            let ok = if cleared { key.and_then(|key| c.borrow_mut().start(action, key).map_err(|_| ())).is_ok() } else { false };
            if !cleared { c.borrow_mut().shutdown(); }
            result.set(Some(ok));
        });
    }
    { let c = controller.clone(); let field = control.clone(); let result = clicked.clone();
      cancel.on_click(move || {
          let ok = NativeField(field.clone()).clear_checked().is_ok() && c.borrow_mut().cancel().is_ok();
          if !ok { c.borrow_mut().shutdown(); }
          result.set(Some(ok));
      }); }
    let poll = |expected: Option<Notice>| -> naui::Result<()> {
        let end = Instant::now() + Duration::from_secs(5);
        let mut observed = Vec::new();
        loop {
            let mut c = controller.borrow_mut();
            observed.extend(c.poll().map_err(|_| failed())?);
            if !c.has_pending() { break; }
            drop(c);
            if Instant::now() >= end { return Err(failed()); }
            std::thread::sleep(Duration::from_millis(2)); // synthetic smoke only
        }
        if observed != expected.into_iter().collect::<Vec<_>>() { return Err(failed()); }
        Ok(())
    };
    macro_rules! click_checked { ($button:expr) => {{ clicked.set(None); $button.click(); if clicked.get() != Some(true) || !is_empty(&control)? { return Err(failed()); } }}; }
    // No selected provider and an unexpected field value must not submit work.
    put_dummy(&control)?; clicked.set(None); connect.click();
    if clicked.get() != Some(false) || !is_empty(&control)? || controller.borrow().has_pending() { return Err(failed()); }
    click_checked!(command);
    control.SetPassword(&HSTRING::from("other-synthetic-value")).map_err(|_| failed())?;
    clicked.set(None); connect.click();
    if clicked.get() != Some(false) || !is_empty(&control)? || controller.borrow().has_pending() || raw.0.lock().map_err(|_| failed())?.writes != 0 { return Err(failed()); }
    for (button, provider) in [(&command, Provider::CommandCode), (&opencode, Provider::OpenCode)] {
        click_checked!(button);
        click_checked!(inspect); poll(Some(Notice { provider, action: Action::Inspect, result: Ok(false) }))?;
        put_dummy(&control)?; click_checked!(connect); poll(Some(Notice { provider, action: Action::Connect, result: Ok(true) }))?;
        click_checked!(verify); poll(Some(Notice { provider, action: Action::VerifySaved, result: Ok(true) }))?;
        click_checked!(disconnect); poll(Some(Notice { provider, action: Action::Disconnect, result: Ok(true) }))?;
    }
    // Cancellation/reselection changes the presentation epoch even if the work
    // finished before polling. The admitted mutation is still reconciled.
    click_checked!(opencode); put_dummy(&control)?; click_checked!(connect);
    put_dummy(&control)?; click_checked!(cancel); click_checked!(opencode); poll(None)?;
    click_checked!(inspect); poll(Some(Notice { provider: Provider::OpenCode, action: Action::Inspect, result: Ok(true) }))?;
    if raw.0.lock().map_err(|_| failed())?.writes != 5 || unsafe { IsWindowVisible(hwnd) } != 0 { return Err(failed()); }
    controller.borrow_mut().shutdown();
    window.request_close();
    if unsafe { IsWindow(hwnd) } != 0 { return Err(failed()); }
    eprintln!("native-winui-smoke: synthetic provider choices, actions, cancellation and stale notice passed");
    Ok(())
}

/// Exercise the production-capable worker wakeup on the real UI dispatcher,
/// with only fake stores and fixed keys. Never opens or activates this window.
pub fn dispatcher_smoke(ui: &naui::Ui, finished: impl FnOnce(bool) + 'static) -> naui::Result<()> {
    use crate::synthetic_controller::{Controller, Notice};
    use quotra_provider_settings::{Action, Provider};
    let window = ui.window("Synthetic credential dispatcher", 240.0, 100.0)?;
    let label = ui.label("pending")?;
    window.set_child(&label);
    let native = window.backend().native_window().cast::<naui_winui3::IWindowNative>().map_err(|_| failed())?;
    let hwnd = unsafe { native.WindowHandle() }.map_err(|_| failed())?.0;
    if unsafe { IsWindow(hwnd) } == 0 || unsafe { IsWindowVisible(hwnd) } != 0 { return Err(failed()); }
    let raw = FakeStore::default();
    let mode = crate::credentials::CredentialMode::new_synthetic(raw.clone(), FakeTransport).map_err(|_| failed())?;
    let catalog = ["commandcode", "opencode-go"].into_iter().map(|id| quotra_app_core::CatalogEntry { id: id.into(), ..Default::default() }).collect();
    let sources = [("commandcode".into(), mode.source(Provider::CommandCode)), ("opencode-go".into(), mode.source(Provider::OpenCode))].into_iter().collect();
    let coordinator = quotra_runtime::Coordinator::new_without_sampling(catalog, sources, Arc::new(quotra_runtime::SystemClock::default())).map_err(|_| failed())?;
    let controller = Rc::new(RefCell::new(Controller::new_synthetic(mode, coordinator)));
    let callbacks = Rc::new(Cell::new(0usize));
    let closer: Rc<RefCell<Option<naui::ChannelCloser>>> = Rc::new(RefCell::new(None));
    let held_sender: Rc<RefCell<Option<naui::Sender<()>>>> = Rc::new(RefCell::new(None));
    let observed = Rc::new(RefCell::new(Vec::new()));
    let tasks = ui.tasks();
    let next_tasks = tasks.clone();
    let ui_thread = std::thread::current().id();
    let mut finished = Some(finished);
    let sender = {
        let controller = controller.clone(); let callbacks = callbacks.clone(); let closer = closer.clone(); let held_sender = held_sender.clone();
        tasks.channel(move |()| {
            callbacks.set(callbacks.get() + 1);
            let mut state = controller.borrow_mut();
            let result = state.poll();
            let valid_thread = std::thread::current().id() == ui_thread && unsafe { IsWindowVisible(hwnd) } == 0;
            if let Ok(notices) = &result { observed.borrow_mut().extend(notices.iter().copied()); }
            if result.is_ok() && state.has_pending() && valid_thread { return; }
            let good = result.is_ok() && valid_thread && !state.has_pending()
                && *observed.borrow() == vec![Notice { provider: Provider::CommandCode, action: Action::Connect, result: Ok(true) }]
                && state.coordinator().state().providers.iter().all(|p| p.linked)
                && raw.0.lock().is_ok_and(|s| s.writes == 2);
            label.set_text("synthetic completion");
            let good = good && label.text() == "synthetic completion";
            state.shutdown();
            drop(state);
            // Queue another wake while this handler owns the UI thread, then
            // close. The queued wake must be discarded and later posts rejected.
            let held = held_sender.borrow_mut().take();
            let queued = held.as_ref().is_some_and(|sender| sender.send(()).is_ok());
            if let Some(closer) = closer.borrow_mut().take() { closer.close(); }
            let rejected = held.as_ref().is_some_and(|sender| sender.send(()).is_err());
            drop(held);
            window.request_close();
            let good = good && queued && rejected && unsafe { IsWindow(hwnd) } == 0;
            let Some(done) = finished.take() else { return; };
            let count = callbacks.get();
            let callbacks = callbacks.clone();
            next_tasks.after(Duration::from_millis(50), move || done(good && callbacks.get() == count));
        })
    };
    *closer.borrow_mut() = Some(sender.closer());
    *held_sender.borrow_mut() = Some(sender.clone());
    let admitted = (|| -> naui::Result<()> {
        let mut state = controller.borrow_mut();
        for provider in [Provider::OpenCode, Provider::CommandCode] {
            state.select(provider).map_err(|_| failed())?;
            let sender = sender.clone();
            state.start_notifying(Action::Connect, Some(Zeroizing::new(DUMMY.into())), move || sender.send(()).is_ok()).map_err(|_| failed())?;
        }
        Ok(())
    })();
    if admitted.is_err() {
        controller.borrow_mut().shutdown();
        if let Some(closer) = closer.borrow_mut().take() { closer.close(); }
        held_sender.borrow_mut().take();
        return Err(failed());
    }
    drop(sender);
    Ok(())
}
