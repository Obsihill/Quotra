//! Never-shown synthetic ownership probe. Not an editor or production API.
use std::{cell::Cell, rc::Rc};
use naui::windows::Widget as _;
use naui_winui3::Microsoft::UI::Xaml::Controls::PasswordBox;
use windows_core::{HSTRING, Interface};
use windows_sys::Win32::{Foundation::{GetLastError, SetLastError, HWND}, UI::WindowsAndMessaging::{GetAncestor, GetWindow, GetWindowLongPtrW, IsWindow, IsWindowVisible, SendMessageW, SetWindowLongPtrW, GA_ROOTOWNER, GW_OWNER, GWLP_HWNDPARENT, GWL_EXSTYLE, GWL_STYLE, WS_POPUP, WS_EX_NOACTIVATE, WM_CLOSE}};

fn failed() -> naui::Error { naui::Error::new("synthetic owned-window smoke", "ownership, routing or cleanup check failed") }

// The generated projection maps a null WinRT object to an error, so use the
// same ABI getter to distinguish a successful null read from a getter failure.
fn content_is_null(window: &naui_winui3::Microsoft::UI::Xaml::Window) -> bool {
    let mut content = std::ptr::null_mut();
    let status = unsafe { (Interface::vtable(window).Content)(Interface::as_raw(window), &mut content) };
    if status.is_ok() && !content.is_null() {
        // SAFETY: a successful WinRT getter returns an owned interface reference.
        unsafe { drop(windows_core::IUnknown::from_raw(content)); }
    }
    status.is_ok() && content.is_null()
}

// Each guard is created immediately after its window, and closes through naui
// on early return too. Create the child after the owner so it drops first.
struct HiddenWindow { window: naui::Window, hwnd: HWND }
impl HiddenWindow {
    fn new(ui: &naui::Ui, title: &str) -> naui::Result<Self> {
        let window = ui.window(title, 240.0, 120.0)?;
        let hwnd = match window.backend().native_window().cast::<naui_winui3::IWindowNative>()
            .and_then(|native| unsafe { native.WindowHandle() }) {
            Ok(hwnd) => hwnd.0,
            Err(_) => { window.close(); return Err(failed()); }
        };
        let result = Self { window, hwnd };
        if !result.hidden() { return Err(failed()); }
        Ok(result)
    }
    fn hidden(&self) -> bool { unsafe { IsWindow(self.hwnd) != 0 && IsWindowVisible(self.hwnd) == 0 } }
}
impl Drop for HiddenWindow {
    fn drop(&mut self) { if unsafe { IsWindow(self.hwnd) } != 0 { self.window.close(); } }
}

// Deliberately private and fixture-restricted: both windows must already be
// same-thread, live, top-level and unowned. Reparenting or cycles are rejected.
fn bind(owner: &HiddenWindow, child: &HiddenWindow) -> naui::Result<()> {
    if owner.hwnd == child.hwnd || !owner.hidden() || !child.hidden() { return Err(failed()); }
    // from_raw verifies owning UI thread, top-level style and DPI awareness.
    // Both borrows end here, before any window can be closed or a setter called.
    unsafe { quotra_window::WidgetWindow::from_raw(owner.hwnd) }.map_err(|_| failed())?;
    unsafe { quotra_window::WidgetWindow::from_raw(child.hwnd) }.map_err(|_| failed())?;
    if unsafe { !GetWindow(owner.hwnd, GW_OWNER).is_null() || !GetWindow(child.hwnd, GW_OWNER).is_null() } { return Err(failed()); }
    unsafe { SetLastError(0); }
    let previous = unsafe { SetWindowLongPtrW(child.hwnd, GWLP_HWNDPARENT, owner.hwnd as isize) };
    if previous != 0 || unsafe { GetLastError() } != 0 { return Err(failed()); }
    if unsafe { GetWindow(child.hwnd, GW_OWNER) } != owner.hwnd
        || unsafe { GetAncestor(child.hwnd, GA_ROOTOWNER) } != owner.hwnd
        || !owner.hidden() || !child.hidden() { return Err(failed()); }
    Ok(())
}

fn popup_style(child: &HiddenWindow) -> naui::Result<()> {
    if !child.hidden() { return Err(failed()); }
    let old = unsafe { GetWindowLongPtrW(child.hwnd, GWL_STYLE) };
    unsafe { SetLastError(0); }
    let previous = unsafe { SetWindowLongPtrW(child.hwnd, GWL_STYLE, old | WS_POPUP as isize) };
    if previous != old || unsafe { GetLastError() } != 0
        || unsafe { GetWindowLongPtrW(child.hwnd, GWL_STYLE) } as u32 & WS_POPUP == 0 || !child.hidden() { return Err(failed()); }
    Ok(())
}

fn configure_owner(owner: &HiddenWindow) -> naui::Result<()> {
    let borrowed = unsafe { quotra_window::WidgetWindow::from_raw(owner.hwnd) }.map_err(|_| failed())?;
    borrowed.configure_chrome(false).map_err(|_| failed())?;
    if !owner.hidden() || unsafe { GetWindowLongPtrW(owner.hwnd, GWL_EXSTYLE) } as u32 & WS_EX_NOACTIVATE == 0 { return Err(failed()); }
    Ok(())
}

pub fn smoke(ui: &naui::Ui) -> naui::Result<()> {
    // Probe the unmodified naui style separately. On the observed host GW_OWNER
    // changes but GA_ROOTOWNER remains the child. Never accept a partial bind.
    let baseline_handles = Cell::new((std::ptr::null_mut(), std::ptr::null_mut()));
    let (direct_owner, root_owner, accepted) = {
        let owner = HiddenWindow::new(ui, "Synthetic default-style owner")?;
        let child = HiddenWindow::new(ui, "Synthetic default-style owned")?;
        baseline_handles.set((owner.hwnd, child.hwnd));
        configure_owner(&owner)?;
        let accepted = bind(&owner, &child).is_ok();
        let direct = unsafe { GetWindow(child.hwnd, GW_OWNER) } == owner.hwnd;
        let root = unsafe { GetAncestor(child.hwnd, GA_ROOTOWNER) } == owner.hwnd;
        if !owner.hidden() || !child.hidden() { return Err(failed()); }
        (direct, root, accepted)
    };
    let (baseline_owner, baseline_child) = baseline_handles.get();
    if unsafe { IsWindow(baseline_owner) != 0 || IsWindow(baseline_child) != 0 }
        || !direct_owner || accepted != root_owner { return Err(failed()); }
    eprintln!("native-winui-smoke: default-style GW_OWNER assigned, root-owner matches={root_owner}");

    // Exercise rollback on a synthetic setup failure after binding. Guards must
    // close both HWNDs, child first, without bypassing naui's backdrop teardown.
    let handles = Rc::new(Cell::new((std::ptr::null_mut(), std::ptr::null_mut())));
    let bound = Cell::new(false);
    let setup = (|| -> naui::Result<()> {
        let owner = HiddenWindow::new(ui, "Synthetic owner failure")?;
        let child = HiddenWindow::new(ui, "Synthetic owned failure")?;
        handles.set((owner.hwnd, child.hwnd));
        configure_owner(&owner)?;
        popup_style(&child)?;
        bind(&owner, &child)?;
        bound.set(true);
        Err(failed()) // injected failure after the relationship is installed
    })();
    let (old_owner, old_child) = handles.get();
    if setup.is_ok() || !bound.get() || old_owner.is_null() || old_child.is_null()
        || unsafe { IsWindow(old_owner) != 0 || IsWindow(old_child) != 0 } { return Err(failed()); }

    let owner = HiddenWindow::new(ui, "Synthetic no-activate owner")?;
    let child = HiddenWindow::new(ui, "Synthetic owned editor")?;
    configure_owner(&owner)?;
    if unsafe { GetWindowLongPtrW(child.hwnd, GWL_EXSTYLE) } as u32 & WS_EX_NOACTIVATE != 0 { return Err(failed()); }
    popup_style(&child)?;
    if bind(&owner, &owner).is_ok() { return Err(failed()); }
    bind(&owner, &child)?;

    if bind(&owner, &child).is_ok() || bind(&child, &owner).is_ok()
        || unsafe { GetWindow(child.hwnd, GW_OWNER) } != owner.hwnd { return Err(failed()); }

    let owner_button = ui.button("Synthetic owner action")?;
    owner.window.set_child(&owner_button);
    let root = ui.stack(naui::Orientation::Vertical)?;
    let field = ui.password_input()?;
    let child_button = ui.button("Synthetic owned action")?;
    root.append(&field); root.append(&child_button); child.window.set_child(&root);
    let control: PasswordBox = field.backend().native_element().cast().map_err(|_| failed())?;
    let owner_actions = Rc::new(Cell::new(0));
    let child_actions = Rc::new(Cell::new(0));
    let child_callbacks = Rc::new(Cell::new(0));
    let alive = Rc::new(Cell::new(true));
    { let count = owner_actions.clone(); owner_button.on_click(move || count.set(count.get() + 1)); }
    { let count = child_actions.clone(); let callbacks = child_callbacks.clone(); let alive = alive.clone(); child_button.on_click(move || {
        callbacks.set(callbacks.get() + 1);
        if alive.get() { count.set(count.get() + 1); }
    }); }
    let owner_close = Rc::new(Cell::new(0));
    { let count = owner_close.clone(); owner.window.on_close_request(move || {
        count.set(count.get() + 1); naui::CloseResponse::KeepOpen
    }); }
    let child_close = Rc::new(Cell::new(0));
    let inject_clear_failure = Rc::new(Cell::new(true));
    let permit_close = Rc::new(Cell::new(false));
    { let count = child_close.clone(); let inject = inject_clear_failure.clone(); let permit = permit_close.clone(); let alive = alive.clone(); let control = control.clone();
      child.window.on_close_request(move || {
        count.set(count.get() + 1);
        if inject.get() { return naui::CloseResponse::KeepOpen; }
        let cleared = control.SetPassword(&HSTRING::new()).is_ok() && control.Password().is_ok_and(|p| p.is_empty());
        if !cleared || !permit.get() { return naui::CloseResponse::KeepOpen; }
        alive.set(false);
        naui::CloseResponse::Close
      }); }
    owner_button.click();
    if owner_actions.get() != 1 || child_actions.get() != 0 || child_callbacks.get() != 0 { return Err(failed()); }
    child_button.click();
    if owner_actions.get() != 1 || child_actions.get() != 1 || child_callbacks.get() != 1 || !owner.hidden() || !child.hidden() { return Err(failed()); }
    control.SetPassword(&HSTRING::from("synthetic-only")).map_err(|_| failed())?;
    // Cancelled WM_CLOSE travels through the actual AppWindow Closing callback.
    // Never permit it here: with all naui windows hidden, its last-visible-window
    // heuristic can shut down naui tasks and tear down every window's content.
    unsafe { SendMessageW(owner.hwnd, WM_CLOSE, 0, 0); }

    if owner_close.get() != 1 || child_close.get() != 0 || !owner.hidden() || !child.hidden()
        || control.Password().map_err(|_| failed())?.is_empty()
        || unsafe { GetWindow(child.hwnd, GW_OWNER) } != owner.hwnd { return Err(failed()); }
    unsafe { SendMessageW(child.hwnd, WM_CLOSE, 0, 0); }
    if child_close.get() != 1 || owner_close.get() != 1 || !child.hidden()
        || control.Password().map_err(|_| failed())?.is_empty() { return Err(failed()); }
    inject_clear_failure.set(false);

    unsafe { SendMessageW(child.hwnd, WM_CLOSE, 0, 0); }
    if child_close.get() != 2 || !control.Password().map_err(|_| failed())?.is_empty() || !child.hidden() { return Err(failed()); }
    if unsafe { GetWindow(child.hwnd, GW_OWNER) } != owner.hwnd
        || unsafe { GetAncestor(child.hwnd, GA_ROOTOWNER) } != owner.hwnd { return Err(failed()); }

    // Close through naui automation after a checked clear; this is not WM_CLOSE.
    control.SetPassword(&HSTRING::from("synthetic-only")).map_err(|_| failed())?;
    permit_close.set(true);
    child.window.request_close();

    if child_close.get() != 3 || alive.get() || !control.Password().map_err(|_| failed())?.is_empty()
        || unsafe { IsWindow(child.hwnd) } != 0 || !owner.hidden() { return Err(failed()); }
    // A retained synthetic callback must be guarded independently of HWND close.
    child_button.click();
    if child_actions.get() != 1 || child_callbacks.get() != 2 { return Err(failed()); }
    owner_button.click();
    if owner_actions.get() != 2 || owner_close.get() != 1 { return Err(failed()); }
    owner.window.close();
    if unsafe { IsWindow(owner.hwnd) } != 0 { return Err(failed()); }
    eprintln!("native-winui-smoke: hidden owned HWND, isolated synthetic actions, cancelled WM_CLOSE and cleanup passed");
    Ok(())
}

/// Run only in a disposable child process: accepting WM_CLOSE intentionally
/// takes down naui's task registry despite another live, never-shown owner.
pub fn accepted_close_blocker() -> naui::Result<()> {
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    use std::time::{Duration, Instant};
    use naui_winui3::Microsoft::UI::Dispatching::{DispatcherQueue, DispatcherQueueHandler};
    use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, PostQuitMessage, TranslateMessage, MSG, PM_REMOVE, WM_QUIT};

    let passed = Arc::new(AtomicBool::new(false));
    let result = passed.clone();
    naui::run(naui::Settings::new("synthetic accepted close blocker"), move |ui| {
        let owner = HiddenWindow::new(ui, "Synthetic close owner")?;
        let child = HiddenWindow::new(ui, "Synthetic close child")?;
        configure_owner(&owner)?;
        popup_style(&child)?;
        bind(&owner, &child)?;
        let label = ui.label("synthetic owner content")?;
        owner.window.set_child(&label);
        child.window.set_child(&ui.label("synthetic child content")?);
        let owner_native = owner.window.backend().native_window();
        if owner_native.Content().is_err() || !owner.hidden() || !child.hidden() { return Err(failed()); }
        let owner_close = Rc::new(Cell::new(0));
        let child_close = Rc::new(Cell::new(0));
        { let count = owner_close.clone(); owner.window.on_close_request(move || { count.set(count.get() + 1); naui::CloseResponse::KeepOpen }); }
        { let count = child_close.clone(); child.window.on_close_request(move || { count.set(count.get() + 1); naui::CloseResponse::Close }); }
        let delivered = Rc::new(Cell::new(0));
        let sender = { let delivered = delivered.clone(); ui.tasks().channel(move |()| delivered.set(delivered.get() + 1)) };
        sender.send(()).map_err(|_| failed())?;
        let exit_ui = ui.clone();
        ui.tasks().after(Duration::from_millis(150), move || {
            // A real callback ran before the close, not merely an accepted post.
            let before = delivered.get() == 1 && sender.is_open() && owner.hidden() && child.hidden()
                && owner_native.Content().is_ok()
                && unsafe { GetWindow(child.hwnd, GW_OWNER) } == owner.hwnd
                && unsafe { GetAncestor(child.hwnd, GA_ROOTOWNER) } == owner.hwnd;
            // Queue another wake while this callback owns the UI thread.
            let queued = sender.send(()).is_ok();
            unsafe { SendMessageW(child.hwnd, WM_CLOSE, 0, 0); }
            let child_destroyed = unsafe { IsWindow(child.hwnd) } == 0;
            let owner_alive_hidden = owner.hidden();
            let owner_content_gone = content_is_null(&owner_native);
            let rejected = !sender.is_open() && sender.send(()).is_err();
            let routed = child_close.get() == 1 && owner_close.get() == 0;
            // Probe WinUI's underlying queue separately from naui's closed
            // Tasks. Pump only in this disposable test process, with a deadline.
            let native_delivered = Arc::new(AtomicBool::new(false));
            let flag = native_delivered.clone();
            let native_queued = DispatcherQueue::GetForCurrentThread().and_then(|queue| queue.TryEnqueue(&DispatcherQueueHandler::new(move || {
                flag.store(true, Ordering::Release);
                Ok(())
            }))).unwrap_or(false);
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut quit_seen = false;
            while native_queued && !native_delivered.load(Ordering::Acquire) && Instant::now() < deadline {
                let mut message = MSG::default();
                if unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
                    if message.message == WM_QUIT {
                        quit_seen = true;
                        unsafe { PostQuitMessage(message.wParam as i32); }
                        break;
                    }
                    unsafe { TranslateMessage(&message); DispatchMessageW(&message); }
                } else {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            let native_ran = native_delivered.load(Ordering::Acquire) && !quit_seen;
            let good = before && queued && child_destroyed && owner_alive_hidden && owner_content_gone && rejected && routed && native_queued && native_ran && delivered.get() == 1;
            eprintln!("accepted-close-blocker: before={before} queued={queued} child_destroyed={child_destroyed} owner_alive_hidden={owner_alive_hidden} owner_content_null={owner_content_gone} tasks_rejected={rejected} routed={routed} native_queue_ran={native_ran} delivered={}", delivered.get());
            // Deliberate teardown is isolated from the real smoke process.
            owner.window.close();
            exit_ui.quit();
            result.store(good, Ordering::Release);
        });
        Ok(())
    })?;
    if !passed.load(Ordering::Acquire) { return Err(failed()); }
    Ok(())
}
