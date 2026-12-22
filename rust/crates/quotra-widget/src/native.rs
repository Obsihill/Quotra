//! UI-thread integration for the explicitly experimental preview.
use crate::{Card, Options};
use quotra_app_core::CatalogEntry;
use quotra_runtime::{Clock, Coordinator};
use naui::{Button, CloseResponse, Label, Theme, Ui, Window};
use naui::windows::Widget as _;
use quotra_shell::{RegistrationStatus, ShellEvent, ShellOptions, SystemMessageSink, TrayCommand};
use quotra_window::{cursor_monitor, primary_monitor, widget_client_size, Monitor, WidgetWindow};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows_core::Interface;
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, GetWindowRect, GetWindowLongPtrW,
    PostMessageW, SendMessageW, SetForegroundWindow, SetWindowPos, TrackPopupMenuEx, GWL_EXSTYLE, GWL_STYLE,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_DISPLAYCHANGE,
    WM_HOTKEY, WM_LBUTTONUP, WM_NULL, WM_SETTINGCHANGE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    WS_CAPTION, WS_EX_APPWINDOW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
    WS_THICKFRAME,
};

const GAP_DIP: f64 = 14.0;
const HEIGHT_DIP: f64 = 142.0; // cell + compact action row + notice
const REFRESH_REQUESTED: &str = "새로고침 요청됨 · 결과는 각 카드에 표시";

// Fixed text only: this describes the configured source, not whether a key
// exists. Opening settings must not inspect a store or initiate a refresh.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum KeySource {
    #[default]
    NoLive,
    OriginalVault,
    RustTargets,
}
impl KeySource {
    fn from_options(options: &Options) -> Self {
        if !options.live { Self::NoLive }
        else if options.rust_credentials { Self::RustTargets }
        else { Self::OriginalVault }
    }
    fn notice(self) -> &'static str {
        match self {
            Self::NoLive => "프로바이더 키 설정 미지원 · 이 동작은 키를 읽거나 변경하지 않음\n실제 조회 꺼짐",
            Self::OriginalVault => "프로바이더 키 설정 미지원 · 이 동작은 키를 읽거나 변경하지 않음\nCommand Code / OpenCode Go 조회: 기존 보관함",
            Self::RustTargets => "프로바이더 키 설정 미지원 · 이 동작은 키를 읽거나 변경하지 않음\nCommand Code / OpenCode Go 조회: Rust 대상만 · 기존 보관함 대체 조회 없음",
        }
    }
}

fn error(context: &'static str, err: impl std::fmt::Display) -> naui::Error {
    naui::Error::new(context, err.to_string())
}

// A wrapper never escapes this call. The window remains alive and on the UI
// thread; no callback here may close it while the non-owning HWND is borrowed.
pub(crate) fn with_widget<T>(
    window: &Window,
    f: impl FnOnce(&WidgetWindow) -> naui::Result<T>,
) -> naui::Result<T> {
    let native_window = window.backend().native_window();
    let native = native_window
        .cast::<naui_winui3::IWindowNative>()
        .map_err(|e| error("get IWindowNative", e))?;
    let hwnd = unsafe { native.WindowHandle() }.map_err(|e| error("get widget HWND", e))?;
    let widget =
        unsafe { WidgetWindow::from_raw(hwnd.0) }.map_err(|e| error("borrow widget HWND", e))?;
    f(&widget)
}

// Fail closed if a queued pointer delegate outlives a hide or the HWND.
pub(crate) fn hover_window_visible(window: &Window) -> bool {
    matches!(with_widget(window, |w| w.is_visible().map_err(|e| error("check hover visibility", e))), Ok(true))
}

fn verify_hidden_chrome(window: &Window) -> naui::Result<()> {
    let native_window = window.backend().native_window();
    let native = native_window
        .cast::<naui_winui3::IWindowNative>()
        .map_err(|e| error("get IWindowNative", e))?;
    let hwnd = unsafe { native.WindowHandle() }.map_err(|e| error("get widget HWND", e))?;
    // The live HWND belongs to this UI thread; these reads do not alter it.
    let style = unsafe { GetWindowLongPtrW(hwnd.0, GWL_STYLE) } as u32;
    let ex = unsafe { GetWindowLongPtrW(hwnd.0, GWL_EXSTYLE) } as u32;
    let forbidden = WS_CAPTION | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;
    let required_ex = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
    if style & forbidden != 0
        || ex & required_ex != required_ex
        || ex & (WS_EX_APPWINDOW | WS_EX_TRANSPARENT) != 0
    {
        return Err(error(
            "verify hidden chrome",
            format!("style={style:#x}, exstyle={ex:#x}"),
        ));
    }
    with_widget(window, |w| {
        match w
            .is_visible()
            .map_err(|e| error("check smoke visibility", e))?
        {
            false => Ok(()),
            true => Err(error(
                "check smoke visibility",
                "window unexpectedly visible",
            )),
        }
    })
}

fn place(window: &Window, count: usize, monitor: Monitor) -> naui::Result<()> {
    // Flow containers wrap at the available work-area width; overflow scrolls.
    let work_width = f64::from(monitor.work.right - monitor.work.left) * 96.0 / f64::from(monitor.dpi);
    let work_height = f64::from(monitor.work.bottom - monitor.work.top) * 96.0 / f64::from(monitor.dpi);
    let width = (count as f64 * 240.0 + 14.0).max(420.0).min(work_width.max(340.0));
    let size = widget_client_size(0, width, HEIGHT_DIP.min((work_height - GAP_DIP).max(80.0)), monitor.dpi)
        .map_err(|e| error("size widget", e))?;
    with_widget(window, |widget| {
        let actual = widget
            .place(monitor, size, GAP_DIP)
            .map_err(|e| error("place widget", e))?;
        eprintln!(
            "widget placement: dpi={} requested={:?} actual_client={:?} actual_outer={:?}",
            monitor.dpi, size, actual.actual_client, actual.actual_outer
        );
        Ok(())
    })
}

/// Remove the WinUI-presented title bar as well as the Win32 caption. The native
/// style alone leaves the AppWindow presenter's title bar visible.
pub(crate) fn configure_presenter(window: &Window) -> naui::Result<()> {
    use naui_winui3::Microsoft::UI::Windowing::OverlappedPresenter;
    use naui_winui3::Microsoft::UI::Xaml::Window as XamlWindow;
    let xaml = window
        .backend()
        .native_window()
        .cast::<XamlWindow>()
        .map_err(|e| error("cast XAML window", e))?;
    xaml.SetExtendsContentIntoTitleBar(true)
        .map_err(|e| error("extend content into title bar", e))?;
    let app = xaml.AppWindow().map_err(|e| error("get AppWindow", e))?;
    if let Ok(icon) = crate::tray_icon::icon_path() {
        let _ = app.SetIcon(&windows_core::HSTRING::from(icon.as_os_str()));
    }
    if let Ok(presenter) = app.Presenter() {
        if let Ok(overlapped) = presenter.cast::<OverlappedPresenter>() {
            overlapped
                .SetBorderAndTitleBar(false, false)
                .map_err(|e| error("remove presenter chrome", e))?;
            let _ = overlapped.SetIsResizable(false);
            let _ = overlapped.SetIsMaximizable(false);
            let _ = overlapped.SetIsMinimizable(false);
        }
    }
    if let Ok(title) = app.TitleBar() {
        let _ = title.SetExtendsContentIntoTitleBar(true);
    }
    Ok(())
}

/// naui draws a private XAML title bar. Collapse that first row after the window
/// has realized its content so the widget is only the painted bar. This is a
/// rendering-only change; the HWND, its no-activate style and content remain.
pub(crate) fn hide_naui_titlebar(window: &Window) -> naui::Result<bool> {
    use naui_winui3::Microsoft::UI::Xaml::Controls::Grid;
    use naui_winui3::Microsoft::UI::Xaml::{
        FrameworkElement, GridLength, GridUnitType, Visibility,
    };
    let xaml = window
        .backend()
        .native_window()
        .cast::<naui_winui3::Microsoft::UI::Xaml::Window>()
        .map_err(|e| error("cast XAML window", e))?;
    let Some(content) = xaml.Content().ok() else { return Ok(false); };
    let root = content.cast::<Grid>().map_err(|e| error("cast window root", e))?;
    let children = root.Children().map_err(|e| error("get window children", e))?;
    if children.Size().unwrap_or(0) < 3 { return Ok(false); }
    let bar = children.GetAt(0).map_err(|e| error("get title bar", e))?;
    let bar = bar.cast::<FrameworkElement>().map_err(|e| error("cast title bar", e))?;
    bar.SetVisibility(Visibility::Collapsed).map_err(|e| error("collapse title bar", e))?;
    if let Ok(definitions) = root.RowDefinitions() {
        if let Ok(row) = definitions.GetAt(0) {
            row.SetHeight(GridLength { Value: 0.0, GridUnitType: GridUnitType::Pixel })
                .map_err(|e| error("zero title bar row", e))?;
        }
    }
    Ok(true)
}

struct NativeMenu(isize);
impl Drop for NativeMenu {
    fn drop(&mut self) {
        if self.0 != 0 { unsafe { DestroyMenu(self.0 as _); } }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn build_context_menu(bridge: &Rc<RefCell<Bridge>>) -> Option<NativeMenu> {
    let (pinned, topmost) = { let b = bridge.borrow(); (b.pinned, b.topmost) };
    let handle = unsafe { CreatePopupMenu() };
    if handle.is_null() { return None; }
    let menu = NativeMenu(handle as isize);
    let items = [
        (MF_STRING | if pinned { MF_CHECKED } else { 0 }, 1, "고정"),
        (MF_STRING | if topmost { MF_CHECKED } else { 0 }, 2, "항상 위"),
        (MF_STRING, 3, "테마 전환"),
        (MF_STRING, 4, "지금 새로고침"),
        (MF_SEPARATOR, 0, ""),
        (MF_STRING, 5, "숨기기"),
        (MF_STRING, 6, "종료"),
    ];
    for (flags, id, label) in items {
        let text = wide(label);
        let pointer = if label.is_empty() { std::ptr::null() } else { text.as_ptr() };
        if unsafe { AppendMenuW(handle, flags, id, pointer) } == 0 { return None; }
    }
    Some(menu)
}

fn invoke_control(bridge: &Rc<RefCell<Bridge>>, id: usize) {
    let button = {
        let b = bridge.borrow();
        let Some(controls) = &b.controls else { return; };
        match id { 1 => controls.pin.clone(), 2 => controls.topmost.clone(), 3 => controls.theme.clone(), 4 => controls.refresh.clone(), 5 => controls.hide.clone(), 6 => controls.exit.clone(), _ => return }
    };
    button.click();
}

fn show_context_menu(window: &Window, bridge: &Rc<RefCell<Bridge>>) -> naui::Result<()> {
    if bridge.borrow().stopped { return Ok(()); }
    let Some(menu) = build_context_menu(bridge) else { return Err(error("create context menu", "CreatePopupMenu/AppendMenu failed")); };
    let native = window.backend().native_window().cast::<naui_winui3::IWindowNative>()
        .map_err(|e| error("get IWindowNative", e))?;
    let hwnd = unsafe { native.WindowHandle() }.map_err(|e| error("get context menu owner", e))?;
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) } == 0 {
        return Err(error("read context menu position", std::io::Error::last_os_error()));
    }
    unsafe { SetForegroundWindow(hwnd.0); }
    let selected = unsafe {
        TrackPopupMenuEx(menu.0 as _, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, hwnd.0, std::ptr::null())
    };
    eprintln!("context menu: at ({}, {}) selected={selected}", point.x, point.y);
    unsafe { PostMessageW(hwnd.0, WM_NULL, 0, 0); }
    if selected > 0 { invoke_control(bridge, selected as usize); }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Toggle,
    Hotkey,
    Display,
    Theme,
    Exit,
    SettingsUnavailable,
    StartupUnavailable,
    Diagnostic,
}
fn action(event: &ShellEvent) -> Action {
    match event {
        ShellEvent::ToggleRequested => Action::Hotkey,
        ShellEvent::TrayCommandRequested(TrayCommand::ToggleWidget) => Action::Toggle,
        ShellEvent::DisplayChanged => Action::Display,
        ShellEvent::SystemThemeChanged => Action::Theme,
        ShellEvent::TrayCommandRequested(TrayCommand::Exit) => Action::Exit,
        ShellEvent::TrayCommandRequested(TrayCommand::ProviderSettings) => {
            Action::SettingsUnavailable
        }
        ShellEvent::TrayCommandRequested(TrayCommand::ToggleRunAtStartup) => {
            Action::StartupUnavailable
        }
        ShellEvent::TrayCommandRequested(TrayCommand::ClaudeStatus)
        | ShellEvent::TrayIconAdded | ShellEvent::TrayIconFailed(_) => Action::Diagnostic,
    }
}

#[derive(Default)]
struct Bridge {
    stopped: bool,
    key_source: KeySource,
    sink: Option<SystemMessageSink>,
    worker: Option<JoinHandle<()>>,
    closer: Option<naui::ChannelCloser>,
    coordinator: Option<Coordinator>,
    credential_mode: Option<crate::sources::RealCredentialMode>,
    runtime_worker: Option<JoinHandle<()>>,
    runtime_closer: Option<naui::ChannelCloser>,
    runtime_stop: Option<Arc<AtomicBool>>,
    demo_clock: Option<Arc<crate::sources::SyntheticClock>>,
    demo_timer: Option<naui::Timer>,
    titlebar_timer: Option<naui::Timer>,
    watchdog_stop: Option<std::sync::mpsc::Sender<()>>,
    watchdog: Option<JoinHandle<()>>,
    edge: Option<crate::edge_lifecycle::Watcher>,
    edge_generation: Option<crate::edge_lifecycle::Ticket>,
    edge_worker: Option<JoinHandle<()>>,
    edge_closer: Option<naui::ChannelCloser>,
    popup_stop: Option<std::sync::mpsc::Sender<()>>,
    popup_worker: Option<JoinHandle<()>>,
    popup_closer: Option<naui::ChannelCloser>,
    popup_epoch: Option<Instant>,
    popup_watch: crate::popup::PopupWatch,
    menu: crate::menu::MenuState,
    menu_panel: Option<naui::Stack>,
    persistence: Option<crate::persistence::Persistence>,
    pinned: bool,
    topmost: bool,
    theme: quotra_app_services::ThemeMode,
    edge_healthy: bool,
    notice: Option<Label>,
    cards: Vec<Card>,
    controls: Option<Controls>,
}

#[derive(Clone)]
struct Controls {
    pin: Button,
    topmost: Button,
    theme: Button,
    hide: Button,
    refresh: Button,
    exit: Button,
}
impl Bridge {
    fn clear_hover(&self) { for card in &self.cards { card.forecast.clear_hover(); } }
    fn menu_now(&self) -> Duration { self.popup_epoch.map(|e| e.elapsed()).unwrap_or_default() }
    fn menu_set(panel: &Option<naui::Stack>, visible: bool) -> bool {
        let Some(panel) = panel else { return false; };
        // naui rearranges the parent Stack but ignores SetVisibility errors.
        // Read back the actual native property before trusting the transition.
        panel.set_visible(visible);
        use naui_winui3::Microsoft::UI::Xaml::Visibility;
        panel.backend().native_element().Visibility().is_ok_and(|v|
            v == if visible { Visibility::Visible } else { Visibility::Collapsed })
    }
    fn menu_open(&mut self, now: Duration) -> bool {
        let panel = &self.menu_panel;
        let ok = self.menu.open(now, &mut self.popup_watch, |v| Self::menu_set(panel, v));
        if !ok { let _ = Self::menu_set(panel, false); }
        ok
    }
    fn menu_close(&mut self, now: Duration) -> bool {
        let panel = &self.menu_panel;
        self.menu.close(now, &mut self.popup_watch, |v| Self::menu_set(panel, v))
    }
    fn menu_cancel(&mut self) -> bool {
        let panel = &self.menu_panel;
        self.menu.cancel(&mut self.popup_watch, |v| Self::menu_set(panel, v))
    }
    fn menu_expire(&mut self, now: Duration) -> bool {
        !self.menu.expired(now) || self.menu_close(now)
    }
    // Shared by the dispatcher and the synthetic lifecycle regression. A
    // queued timer must never probe or retract after any of these guards change.
    fn edge_is_healthy(&self) -> bool {
        self.edge_healthy && self.edge.as_ref().is_none_or(|watcher|
            self.edge_generation.is_some_and(|ticket| watcher.current(ticket)))
    }
    fn edge_ticket_current(&self, ticket: crate::edge_lifecycle::Ticket) -> bool {
        !self.stopped && self.edge_is_healthy() && self.edge_generation == Some(ticket)
            && self.edge.as_ref().is_some_and(|watcher| watcher.current(ticket))
    }
    fn popup_should_probe(&self) -> bool {
        !self.stopped && !self.pinned && self.edge_is_healthy() && self.popup_watch.active()
    }
    fn popup_tick(&mut self, now: Duration, inside: bool) -> bool {
        if self.menu.is_open() { false } else { self.popup_watch.tick(now, inside) }
    }
    // A queued edge trigger can arrive after a probe failure. Recovery must
    // not activate a watch started while the edge watcher was unhealthy.
    fn arm_popup_watch(&mut self, cleaned: bool, now: Duration) {
        if cleaned && !self.stopped && !self.pinned && self.edge_is_healthy() {
            self.popup_watch.start(now);
        }
    }
    fn popup_probe_failed(&mut self) { self.popup_watch.stop(); }
    fn edge_probe_failed(&mut self) {
        self.edge_healthy = false;
        self.popup_watch.stop();
    }
    fn edge_probe_recovered(&mut self, ticket: crate::edge_lifecycle::Ticket) {
        self.edge_generation = Some(ticket);
        self.edge_healthy = true;
    }
    fn arm_edge_popup_watch(&mut self, cleaned: bool, now: Duration, ticket: Option<crate::edge_lifecycle::Ticket>) {
        if ticket.is_none_or(|ticket| self.edge_ticket_current(ticket)) {
            self.arm_popup_watch(cleaned, now);
        }
    }
    // UI thread only. Dropping the sink disconnects the receiver; the worker
    // only posts nonblocking dispatcher work and never waits for the UI thread.
    fn stop(&mut self) {
        if self.stopped { return; }
        self.stopped = true;
        if !self.menu_cancel() { eprintln!("settings panel cleanup failed; actions disabled"); }
        if let Some(mut mode) = self.credential_mode.take() { mode.stop(); }
        for card in &self.cards { card.forecast.stop(); }
        if let Some(stop) = self.runtime_stop.take() { stop.store(true, Ordering::Release); }
        if let Some(timer) = self.demo_timer.take() { timer.cancel(); }
        if let Some(timer) = self.titlebar_timer.take() { timer.cancel(); }
        self.popup_watch.stop();
        if let Some(closer) = self.popup_closer.take() { closer.close(); }
        if let Some(stop) = self.popup_stop.take() { let _ = stop.send(()); }
        if let Some(worker) = self.popup_worker.take() { let _ = worker.join(); }
        if let Some(closer) = self.edge_closer.take() { closer.close(); }
        if let Some(watcher) = self.edge.take() { watcher.stop(); }
        // Do not block the UI on a probe in progress.
        self.edge_worker.take();
        if let Some(stop) = self.watchdog_stop.take() { let _ = stop.send(()); }
        if let Some(watchdog) = self.watchdog.take() {
            if watchdog.join().is_err() { eprintln!("smoke watchdog panicked"); }
        }
        if let Some(closer) = self.runtime_closer.take() { closer.close(); }
        if let Some(mut coordinator) = self.coordinator.take() {
            coordinator.shutdown_detached();
            drop(coordinator);
        }
        // The receiver might be waiting for an unprocessed dispatcher callback.
        self.runtime_worker.take();
        self.sink.take();
        if let Some(worker) = self.worker.take() {
            if worker.join().is_err() {
                eprintln!("shell receiver worker panicked");
            }
        }
        if let Some(closer) = self.closer.take() {
            closer.close();
        }
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop();
    }
}

fn theme_label(theme: quotra_app_services::ThemeMode) -> &'static str {
    match theme {
        quotra_app_services::ThemeMode::Auto => "테마: 시스템",
        quotra_app_services::ThemeMode::Light => "테마: 밝음",
        quotra_app_services::ThemeMode::Dark => "테마: 어두움",
    }
}

// The preference is retained, but naui owns the existing backdrop and the
// pinned projection has no DesktopAcrylicBackdrop. Do not label it applied.
fn background_status(saved_acrylic: Option<bool>) -> &'static str {
    match saved_acrylic {
        Some(true) => "반투명 배경 설정: 켬 · 미적용 (기본 배경)",
        Some(false) => "반투명 배경 설정: 끔 · 미적용 (기본 배경)",
        None => "반투명 배경 미지원 · 설정 확인 불가 (기본 배경)",
    }
}

fn theme_value(theme: quotra_app_services::ThemeMode) -> Theme {
    match theme {
        quotra_app_services::ThemeMode::Auto => Theme::System,
        quotra_app_services::ThemeMode::Light => Theme::Light,
        quotra_app_services::ThemeMode::Dark => Theme::Dark,
    }
}

// Only called on the UI thread for an active, explicitly enabled app popup.
fn cursor_inside(window: &Window) -> naui::Result<bool> {
    let native = window.backend().native_window().cast::<naui_winui3::IWindowNative>()
        .map_err(|e| error("get IWindowNative", e))?;
    let hwnd = unsafe { native.WindowHandle() }.map_err(|e| error("get widget HWND", e))?;
    let mut point = POINT::default();
    let mut rect = RECT::default();
    if unsafe { GetCursorPos(&mut point) } == 0 || unsafe { GetWindowRect(hwnd.0, &mut rect) } == 0 {
        return Err(error("popup cursor probe", std::io::Error::last_os_error()));
    }
    Ok(point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom)
}

fn edge_should_show(pinned: bool, visible: bool, stopped: bool) -> bool {
    !pinned && !visible && !stopped
}

fn report(bridge: &Rc<RefCell<Bridge>>, message: &str) {
    eprintln!("{message}");
    let label = bridge.borrow().notice.clone();
    if let Some(label) = label { label.set_text(message); }
}

// Both entry points share the same UI-thread guard and fixed-category notice.
// This does not open an editor, create a worker, or inspect credential state.
fn settings_unavailable(bridge: &Rc<RefCell<Bridge>>) {
    let message = {
        let b = bridge.borrow();
        if b.stopped { return; }
        b.key_source.notice()
    };
    report(bridge, message);
}

fn popup(window: &Window, count: usize, monitor: Monitor, bridge: &Rc<RefCell<Bridge>>, ticket: Option<crate::edge_lifecycle::Ticket>) -> naui::Result<()> {
    if ticket.is_some_and(|ticket| !bridge.borrow().edge_ticket_current(ticket)) { return Ok(()); }
    let visible = with_widget(window, |w| w.is_visible().map_err(|e| error("read visibility", e)))?;
    let b = bridge.borrow();
    let show = edge_should_show(b.pinned, visible, b.stopped);
    drop(b);
    if show {
        // Invalidate a previous menu/watch even if the HWND became hidden
        // outside our own hide handlers. Never rearm after failed cleanup.
        let cleaned = bridge.borrow_mut().menu_cancel();
        if !cleaned { report(bridge, "설정 메뉴 닫기 실패 · 자동 숨김 중지"); }
        place(window, count, monitor)?;
        slide_in(window)?;
        let mut b = bridge.borrow_mut();
        if let Some(epoch) = b.popup_epoch { b.arm_edge_popup_watch(cleaned, epoch.elapsed(), ticket); }
    }
    Ok(())
}

/// Show the popup at rest, then slide it down from just above its resting
/// position. Moving the top-level HWND from a short-lived thread avoids relying
/// on a dispatcher timer; a failed move converges on the resting position.
fn slide_in(window: &Window) -> naui::Result<()> {
    let native = window.backend().native_window().cast::<naui_winui3::IWindowNative>()
        .map_err(|e| error("get slide HWND", e))?;
    let hwnd = unsafe { native.WindowHandle() }.map_err(|e| error("get slide HWND", e))?;
    let mut rest = RECT::default();
    if unsafe { GetWindowRect(hwnd.0, &mut rest) } == 0 {
        return Err(error("read slide rest rect", std::io::Error::last_os_error()));
    }
    let height = rest.bottom - rest.top;
    let start_y = rest.top - height - 12;
    unsafe {
        SetWindowPos(hwnd.0, std::ptr::null_mut(), rest.left, start_y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
    if let Err(e) = with_widget(window, |w| w.show_no_activate(true).map_err(|e| error("show edge popup", e))) {
        unsafe { SetWindowPos(hwnd.0, std::ptr::null_mut(), rest.left, rest.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE); }
        return Err(e);
    }
    let handle = hwnd.0 as usize;
    let left = rest.left;
    let target = rest.top;
    let spawned = thread::Builder::new().name("quotra-slide".into()).spawn(move || {
        let start = Instant::now();
        loop {
            let elapsed = start.elapsed().as_secs_f64();
            let t = (elapsed / 0.22).clamp(0.0, 1.0);
            let eased = 1.0 - (1.0 - t).powi(3);
            let y = (start_y as f64 + (target - start_y) as f64 * eased).round() as i32;
            if unsafe { SetWindowPos(handle as _, std::ptr::null_mut(), left, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) } == 0 {
                unsafe { SetWindowPos(handle as _, std::ptr::null_mut(), left, target, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE); }
                break;
            }
            if t >= 1.0 { break; }
            thread::sleep(Duration::from_millis(16));
        }
    });
    if spawned.is_err() {
        unsafe { SetWindowPos(hwnd.0, std::ptr::null_mut(), rest.left, rest.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE); }
    }
    Ok(())
}

// Installation occurs after runtime workers start. If attachment fails, shut
// down that work before propagating the initialization error.
fn finish_menu_install(bridge: &Rc<RefCell<Bridge>>, result: naui::Result<()>) -> naui::Result<()> {
    if result.is_err() { bridge.borrow_mut().stop(); }
    result
}

fn run_action(
    window: &Window,
    count: usize,
    event: ShellEvent,
    bridge: &Rc<RefCell<Bridge>>,
) -> naui::Result<()> {
    match action(&event) {
        Action::Hotkey if !bridge.borrow().pinned => {
            let monitor = cursor_monitor().or_else(|_| primary_monitor()).map_err(|e| error("select monitor", e))?;
            popup(window, count, monitor, bridge, None)?;
        }
        Action::Hotkey | Action::Toggle => {
            let visible = with_widget(window, |w| {
                w.is_visible().map_err(|e| error("read visibility", e))
            })?;
            if visible {
                let cleaned = bridge.borrow_mut().menu_cancel();
                if !cleaned { report(bridge, "설정 메뉴 닫기 실패 · 자동 숨김 중지"); }
                with_widget(window, |w| w.hide().map_err(|e| error("hide widget", e)))?;
                bridge.borrow().clear_hover();
                bridge.borrow_mut().popup_watch.stop();
            } else {
                let monitor = cursor_monitor()
                    .or_else(|_| primary_monitor())
                    .map_err(|e| error("select monitor", e))?;
                let pinned = bridge.borrow().pinned;
                if !pinned {
                    popup(window, count, monitor, bridge, None)?;
                } else {
                    place(window, count, monitor)?;
                    let topmost = bridge.borrow().topmost;
                    with_widget(window, |w| {
                        w.show_no_activate(topmost)
                            .map_err(|e| error("show widget", e))
                    })?;
                }
            }
        }
        Action::Display => place(
            window,
            count,
            primary_monitor().map_err(|e| error("select primary monitor", e))?,
        )?,
        Action::Theme => window.set_theme(theme_value(bridge.borrow().theme))?,
        Action::Exit => {
            bridge.borrow_mut().stop();
            window.close();
        }
        Action::SettingsUnavailable => {
            settings_unavailable(bridge)
        }
        Action::StartupUnavailable => {
            report(bridge, "자동 시작 미지원 · 레지스트리 변경 없음")
        }
        Action::Diagnostic => eprintln!("shell event: {event:?}"),
    }
    Ok(())
}

// This fixture's identity and history exist only in memory, and are not derived
// from any runtime provider. It exercises the actual card label and event handlers.
fn synthetic_forecast_control(cards: &[Card]) -> bool {
    use quotra_core::{UsageHistory, UsageWindow};
    use quotra_forecast_ui::{present, ForecastView, PresentationPolicy, UnknownReason};
    let Some(card) = cards.iter().find(|c| c.id == "commandcode") else { return false; };
    let other_text: Vec<_> = cards.iter().filter(|c| c.id != "commandcode").map(|c| c.forecast.text()).collect();
    let key_a = "commandcode-monthly-0123456789ABCDEF-individual-pro";
    let key_b = "commandcode-monthly-FEDCBA9876543210-individual-pro";

    let now = chrono::DateTime::from_timestamp(1_700_000_600, 0).unwrap();
    let history = UsageHistory::new();
    let start = now - chrono::Duration::minutes(10);
    history.record(key_a, UsageWindow::Primary, 0.1, start.fixed_offset());
    let mut state = quotra_app_core::ProviderState::new(CatalogEntry { id: "commandcode".into(), ..Default::default() }, true);
    state.apply(state.revision(), quotra_providers::ProviderSnapshot {
        primary: Some(quotra_providers::WindowUsage { used: 0.1, resets_at: Some(now + chrono::Duration::hours(3)) }),
        history_key: Some(key_a.into()), note: Some("synthetic-secret".into()), ..Default::default()
    }, start);
    let policy = PresentationPolicy::default();
    let first = present(&state, &history, Some(key_a), start.fixed_offset(), &policy);
    if !matches!(first.forecast, ForecastView::Unknown { reason: UnknownReason::InsufficientSamples, .. }) { return false; }
    card.forecast.render(&first);
    if card.forecast.text() != "측정 중" { return false; }
    history.record(key_a, UsageWindow::Primary, 0.2, now.fixed_offset());
    state.apply(state.revision(), quotra_providers::ProviderSnapshot {
        primary: Some(quotra_providers::WindowUsage { used: 0.2, resets_at: Some(now + chrono::Duration::hours(3)) }),
        history_key: Some(key_a.into()), note: Some("synthetic-secret".into()), ..Default::default()
    }, now);
    let model = present(&state, &history, Some(key_a), now.fixed_offset(), &policy);
    if !matches!(model.forecast, ForecastView::Known(_)) || model.default_text == "측정 중" { return false; }
    card.forecast.render(&model);
    if card.forecast.text() != model.default_text || card.forecast.canvas_name().ok().as_deref() != Some(card.forecast.model().accessible_label().as_str()) { return false; }
    if card.forecast.smoke_hover(true).is_err() || card.forecast.text() != model.hover_text || !model.hover_text.contains("리셋") || !card.forecast.model().hovered || card.forecast.model().display_text() != model.hover_text { return false; }
    // Account change while hovered must replace the old forecast and hover text.
    state.history_key = Some(key_b.into());
    let mismatch = present(&state, &history, Some(key_a), now.fixed_offset(), &policy);
    if !matches!(mismatch.forecast, ForecastView::Unknown { reason: UnknownReason::IdentityMismatch, .. }) { return false; }
    card.forecast.render(&mismatch);
    if card.forecast.text() != mismatch.hover_text || !card.forecast.model().hovered { return false; }
    if card.forecast.smoke_hover(false).is_err() || card.forecast.text() != "측정 중" || card.forecast.model().hovered { return false; }
    // The same clear path is used by every explicit hide, including when no
    // pointer-exit event arrives from XAML.
    if card.forecast.smoke_hover(true).is_err() { return false; }
    card.forecast.clear_hover();
    if card.forecast.model().hovered || card.forecast.text() != "측정 중" { return false; }
    let no_identity = crate::forecast::production_model(&state, &history, now.fixed_offset());
    card.forecast.render(&no_identity);
    card.forecast.text() == "예측 미지원"
        && cards.iter().filter(|c| c.id != "commandcode").map(|c| c.forecast.text()).eq(other_text)
        && !format!("{} {} {} {}", model.default_text, model.hover_text, model.tooltip, model.accessibility_text).contains("synthetic-secret")
        && synthetic_production_control(card)
}

// Separate no-sampling production wiring, with an entirely in-memory source.
// Called only by the hidden smoke; no real pointer, services or settings.
fn synthetic_production_control(card: &Card) -> bool {
    use quotra_runtime::{CancellationToken, FetchError, UsageSource};
    struct Source;
    impl UsageSource for Source {
        fn fetch(&self, _: &CancellationToken) -> Result<quotra_providers::ProviderSnapshot, FetchError> {
            Ok(quotra_providers::ProviderSnapshot {
                primary: Some(quotra_providers::WindowUsage { used: 0.4, resets_at: None }),
                history_key: Some("synthetic-secret-history-key".into()), ..Default::default()
            })
        }
    }
    let history = crate::persistence::fresh_history();
    let source = crate::sources::wrap_source("commandcode", Arc::new(Source));
    let clock = Arc::new(crate::sources::SyntheticClock::new());
    let mut runtime = match crate::sources::build_coordinator(
        vec![CatalogEntry { id: "commandcode".into(), ..Default::default() }],
        vec![("commandcode".into(), source)], history.clone(), clock.clone(), false,
    ) { Ok(runtime) => runtime, Err(_) => return false };
    let rx = runtime.subscribe();
    runtime.tick();
    let state = match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(quotra_runtime::Event::StateChanged(state)) => state,
        _ => { runtime.shutdown(); return false; }
    };
    let p = &state.providers[0];
    card.render(p, true, &history, clock.now().fixed_offset());
    let valid = p.primary.as_ref().is_some_and(|p| (p.used - 0.4).abs() < 1e-9)
        && p.history_key.is_none() && state.last_sample_at.is_none()
        && Arc::strong_count(&history) == 1 && history.total_samples() == 0
        && card.forecast.text() == "예측 미지원"
        && !format!("{state:?}").contains("synthetic-secret-history-key");
    runtime.shutdown();
    valid && rx.try_iter().all(|event| !matches!(event, quotra_runtime::Event::Sampled(_)))
}

// Exercise actual Canvas replacement using only synthetic secondary/error states.
fn synthetic_canvas_states(cards: &[Card]) -> bool {
    use quotra_gauge_ui::Slot;
    let Some(card) = cards.iter().find(|c| c.id == "claude") else { return false; };
    let others: Vec<_> = cards.iter().filter(|c| c.id != "claude").map(|c| c.forecast.canvas_name().ok()).collect();
    let now = chrono::DateTime::from_timestamp(1_700_000_600, 0).unwrap();
    let history = quotra_core::UsageHistory::new();
    let mut state = quotra_app_core::ProviderState::new(CatalogEntry { id: "claude".into(), ..Default::default() }, true);
    state.secondary_label = "5시간".into();
    state.secondary = Some(quotra_providers::WindowUsage { used: 0.2, resets_at: None });
    state.updated_at = Some(now);
    state.error = Some("403 synthetic-secret".into());
    card.render(&state, true, &history, now.fixed_offset());
    let model = card.forecast.model();
    let name = card.forecast.canvas_name().unwrap_or_default();
    if model.selected != Slot::Secondary || model.secondary.used != Some(0.2)
        || model.secondary.forecast != "예측 미지원" || !name.contains("80%")
        || name != model.accessible_label() || name.contains("synthetic-secret")
        || !card.status.text().contains("조회 오류") || card.detail.text() != "접근 권한 또는 로그인 상태 확인" { return false; }
    state.primary = Some(quotra_providers::WindowUsage { used: f64::NAN, resets_at: None });
    state.secondary = None;
    card.render(&state, true, &history, now.fixed_offset());
    let model = card.forecast.model();
    let name = card.forecast.canvas_name().unwrap_or_default();
    model.selected == Slot::Primary && model.primary.used.is_none()
        && name == model.accessible_label() && name.contains("조회 오류") && !name.contains("80%")
        && cards.iter().filter(|c| c.id != "claude").map(|c| c.forecast.canvas_name().ok()).eq(others)
}

fn smoke_finish(window: &Window, bridge: &Rc<RefCell<Bridge>>, progress: &Rc<Cell<u8>>, smoke_ok: &Arc<AtomicBool>, flag: u8) {
    progress.set(progress.get() | flag);
    if progress.get() == 31 {
        eprintln!("native-winui-smoke: all four synthetic provider labels, canvas models and samples verified; shell registration disabled; shutting down");
        // Stop must cancel a timer that actually has work pending, not just an
        // already-settled animation.
        let pending = bridge.borrow().cards.iter().find(|c| c.id == "opencode-go")
            .is_some_and(|c| c.forecast.smoke_hover(true).is_ok() && c.forecast.smoke_animation().2);
        if !pending { eprintln!("native-winui-smoke: could not start stop probe"); bridge.borrow_mut().stop(); window.close(); return; }
        bridge.borrow_mut().stop();
        // A queued pointer delegate after stop must not change any control.
        let stopped_ok = bridge.borrow().cards.iter().all(|card| {
            let before = (card.primary.text(), card.secondary.text(), card.status.text(), card.detail.text(), card.forecast.text(), card.forecast.canvas_name().ok(), card.forecast.model().hovered);
            let invoked = card.forecast.smoke_hover(true).is_ok();
            let mut late = quotra_app_core::ProviderState::new(CatalogEntry { id: card.id.clone(), ..Default::default() }, true);
            late.primary = Some(quotra_providers::WindowUsage { used: 0.99, resets_at: None });
            let now = chrono::DateTime::from_timestamp(1_700_000_600, 0).unwrap().fixed_offset();
            card.render(&late, true, &quotra_core::UsageHistory::new(), now);
            invoked && before == (card.primary.text(), card.secondary.text(), card.status.text(), card.detail.text(), card.forecast.text(), card.forecast.canvas_name().ok(), card.forecast.model().hovered)
                && !card.forecast.model().hovered && card.forecast.smoke_animation().0 == 0.0 && !card.forecast.smoke_animation().2
        });
        if !stopped_ok { eprintln!("native-winui-smoke: stopped callback mutated UI"); window.close(); return; }
        smoke_ok.store(true, Ordering::Release);
        window.close();
    }
}

// Actual UI dispatcher timers and Canvas state, but only synthetic delegates on
// a never-shown window. Delays leave room for a busy dispatcher; no input is sent.
fn smoke_animation(ui: &Ui, window: &Window, bridge: &Rc<RefCell<Bridge>>, progress: &Rc<Cell<u8>>, smoke_ok: &Arc<AtomicBool>) -> naui::Result<()> {
    let card = bridge.borrow().cards.iter().find(|c| c.id == "opencode-go").map(|c| c.forecast.clone())
        .ok_or_else(|| error("synthetic hover animation", "missing card"))?;
    card.smoke_hover(true).map_err(|e| error("synthetic hover enter", e))?;
    let (opacity, _, active) = card.smoke_animation();
    if opacity != 0.0 || !active { return Err(error("synthetic hover enter", "transition did not start")); }
    card.smoke_hover(false).and_then(|_| card.smoke_hover(true)).map_err(|e| error("synthetic hover reversal", e))?;
    if !card.smoke_animation().2 || !card.model().hovered { return Err(error("synthetic hover reversal", "transition did not remain active")); }
    let tasks = ui.tasks();
    let next_tasks = tasks.clone();
    let window = window.downgrade();
    let bridge = bridge.clone();
    let progress = progress.clone();
    let smoke_ok = smoke_ok.clone();
    tasks.after(Duration::from_millis(350), move || {
        let Some(window) = window.upgrade() else { return; };
        let (opacity, ticks, active) = card.smoke_animation();
        if !matches!(with_widget(&window, |w| w.is_visible().map_err(|e| error("check smoke visibility", e))), Ok(false))
            || opacity != 1.0 || ticks == 0 || active || !card.model().hovered || card.smoke_hover(false).is_err() {
            eprintln!("native-winui-smoke: hover enter animation failed: {opacity}, {ticks}, {active}");
            bridge.borrow_mut().stop(); window.close(); return;
        }
        let later_window = window.downgrade();
        let later_tasks = next_tasks.clone();
        next_tasks.after(Duration::from_millis(350), move || {
            let Some(window) = later_window.upgrade() else { return; };
            let (opacity, exit_ticks, active) = card.smoke_animation();
            if !matches!(with_widget(&window, |w| w.is_visible().map_err(|e| error("check smoke visibility", e))), Ok(false))
                || opacity != 0.0 || exit_ticks <= ticks || active || card.model().hovered || card.smoke_hover(true).is_err() {
                eprintln!("native-winui-smoke: hover exit animation failed: {opacity}, {exit_ticks}, {active}");
                bridge.borrow_mut().stop(); window.close(); return;
            }
            card.clear_hover();
            if card.smoke_animation().0 != 0.0 || card.model().hovered {
                eprintln!("native-winui-smoke: hide reset failed");
                bridge.borrow_mut().stop(); window.close(); return;
            }
            let last_window = window.downgrade();
            later_tasks.after(Duration::from_millis(80), move || {
                let Some(window) = last_window.upgrade() else { return; };
                let (opacity, _, active) = card.smoke_animation();
                if opacity != 0.0 || active || card.model().hovered {
                    eprintln!("native-winui-smoke: hide timer did not settle");
                    bridge.borrow_mut().stop(); window.close(); return;
                }
                card.smoke_allow_hidden(false);
                let hidden_ignored = card.smoke_hover(true).is_ok()
                    && !card.model().hovered && card.smoke_animation().0 == 0.0 && !card.smoke_animation().2;
                card.smoke_allow_hidden(true);
                if !hidden_ignored {
                    eprintln!("native-winui-smoke: hidden delegate changed hover");
                    bridge.borrow_mut().stop(); window.close(); return;
                }
                eprintln!("native-winui-smoke: synthetic Canvas hover timer enter/exit and hide reset verified");
                smoke_finish(&window, &bridge, &progress, &smoke_ok, 4);
            });
        });
    });
    Ok(())
}

// Inline rather than a native flyout: naui's PopupMenu has no checked
// open/close lifecycle, and Popover close/reshow is asynchronous. These
// commands use the existing non-secret handlers; no credential editor exists.
fn install_inline_menu(ui: &Ui, window: &Window, root: &naui::Stack, bridge: &Rc<RefCell<Bridge>>,
    targets: [&Button; 3], smoke: bool) -> naui::Result<()> {
    let toggle = ui.button("설정 메뉴 열기 / 닫기")?;
    let panel = ui.stack(naui::Orientation::Vertical)?;
    panel.set_spacing(4.0);
    let theme_item = ui.button("테마 전환")?;
    let top_item = ui.button("항상 위 전환")?;
    let refresh_item = ui.button("지금 새로고침")?;
    let dismiss = ui.button("메뉴 닫기")?;
    panel.append(&theme_item); panel.append(&top_item); panel.append(&refresh_item); panel.append(&dismiss);
    // Stack insertion has no Result; a refused/failed native append is silent.
    if panel.len() != 4 { return Err(error("initialize settings menu", "menu items not attached")); }
    if !Bridge::menu_set(&Some(panel.clone()), false) { return Err(error("initialize settings menu", "collapse failed")); }
    // Keep the entry at the start of the scroll view, not below all cards.
    let old_len = root.len();
    root.insert(0, &toggle); root.insert(1, &panel);
    if root.len() != old_len + 2 { return Err(error("initialize settings menu", "menu not attached")); }
    bridge.borrow_mut().menu_panel = Some(panel.clone());
    let weak_bridge = Rc::downgrade(bridge);
    let weak_window = window.downgrade();
    toggle.on_click(move || {
        let (Some(bridge), Some(window)) = (weak_bridge.upgrade(), weak_window.upgrade()) else { return; };
        if !smoke && !hover_window_visible(&window) { return; }
        let ok = { let mut b = bridge.borrow_mut();
            if b.stopped { return; }
            let now = b.menu_now();
            if b.menu.is_open() { b.menu_close(now) } else { b.menu_open(now) }
        };
        if !ok { report(&bridge, "설정 메뉴 오류 · 자동 숨김 중지"); }
    });
    for (item, target) in [(&theme_item, targets[0]), (&top_item, targets[1]), (&refresh_item, targets[2])] {
        let weak_bridge = Rc::downgrade(bridge);
        let weak_window = window.downgrade();
        let target = target.clone();
        item.on_click(move || {
            let (Some(bridge), Some(window)) = (weak_bridge.upgrade(), weak_window.upgrade()) else { return; };
            if !smoke && !hover_window_visible(&window) { return; }
            let (admitted, ok) = { let mut b = bridge.borrow_mut();
                if b.stopped || !b.menu.is_open() { return; }
                let now = b.menu_now();
                let expired = b.menu.expired(now);
                let ok = b.menu_close(now);
                (!expired && ok, ok)
            };
            if !ok { report(&bridge, "설정 메뉴 오류 · 자동 숨김 중지"); }
            if admitted { target.click(); }
        });
    }
    let weak_bridge = Rc::downgrade(bridge);
    dismiss.on_click(move || {
        let Some(bridge) = weak_bridge.upgrade() else { return; };
        let ok = { let mut b = bridge.borrow_mut();
            if b.stopped || !b.menu.is_open() { return; }
            let now = b.menu_now(); b.menu_close(now)
        };
        if !ok { report(&bridge, "설정 메뉴 오류 · 자동 숨김 중지"); }
    });
    if smoke {
        use naui_winui3::Microsoft::UI::Xaml::Visibility;
        let visibility = || panel.backend().native_element().Visibility().ok();
        bridge.borrow_mut().popup_watch.start(Duration::ZERO);
        toggle.click();
        if !bridge.borrow().menu.is_open() || visibility() != Some(Visibility::Visible) { return Err(error("settings menu smoke", "open failed")); }
        if bridge.borrow_mut().popup_tick(Duration::from_secs(10), false) { return Err(error("settings menu smoke", "watch did not pause")); }
        if !bridge.borrow_mut().menu_close(Duration::from_secs(10)) { return Err(error("settings menu smoke", "resume failed")); }
        let early = bridge.borrow_mut().popup_tick(Duration::from_millis(13999), false);
        let due = bridge.borrow_mut().popup_tick(Duration::from_secs(14), false);
        if early || !due {
            return Err(error("settings menu smoke", "resume deadline failed"));
        }
        { let mut b = bridge.borrow_mut();
            b.popup_watch.start(Duration::ZERO);
            b.popup_tick(Duration::from_millis(100), true);
            b.popup_tick(Duration::from_millis(200), false);
        }
        toggle.click();
        let retracted = bridge.borrow_mut().popup_tick(Duration::from_secs(10), false);
        let closed = bridge.borrow_mut().menu_close(Duration::from_secs(10));
        if retracted || !closed {
            return Err(error("settings menu smoke", "post-entry pause failed"));
        }
        let early = bridge.borrow_mut().popup_tick(Duration::from_millis(10001), false);
        let due = bridge.borrow_mut().popup_tick(Duration::from_millis(10351), false);
        if early || !due { return Err(error("settings menu smoke", "post-entry resume failed")); }
        bridge.borrow_mut().popup_watch.stop();
        toggle.click();
        let old_theme = bridge.borrow().theme;
        theme_item.click();
        if bridge.borrow().menu.is_open() || visibility() != Some(Visibility::Collapsed) || bridge.borrow().theme == old_theme {
            return Err(error("settings menu smoke", "theme action or close failed"));
        }
        let after = bridge.borrow().theme;
        theme_item.click();
        if bridge.borrow().theme != after { return Err(error("settings menu smoke", "stale action changed theme")); }
        toggle.click();
        if !bridge.borrow().menu.is_open() { return Err(error("settings menu smoke", "reopen failed")); }
        let cleaned = bridge.borrow_mut().menu_cancel();
        if !cleaned || visibility() != Some(Visibility::Collapsed) || bridge.borrow().popup_watch.active() {
            return Err(error("settings menu smoke", "hide cleanup failed"));
        }
        theme_item.click();
        if bridge.borrow().theme != after { return Err(error("settings menu smoke", "post-hide action changed theme")); }
        toggle.click();
        dismiss.click();
        if bridge.borrow().menu.is_open() || visibility() != Some(Visibility::Collapsed) { return Err(error("settings menu smoke", "dismiss failed")); }
        toggle.click();
        let expired_at = bridge.borrow().menu_now() + crate::menu::MAX_OPEN;
        if !bridge.borrow_mut().menu_expire(expired_at) || visibility() != Some(Visibility::Collapsed) {
            return Err(error("settings menu smoke", "expiry failed"));
        }
        theme_item.click();
        if bridge.borrow().theme != after { return Err(error("settings menu smoke", "expired action changed theme")); }
        toggle.click();
        let old_epoch = bridge.borrow().popup_epoch;
        bridge.borrow_mut().popup_epoch = Instant::now().checked_sub(crate::menu::MAX_OPEN + Duration::from_secs(1));
        theme_item.click();
        bridge.borrow_mut().popup_epoch = old_epoch;
        if bridge.borrow().menu.is_open() || bridge.borrow().theme != after || visibility() != Some(Visibility::Collapsed) {
            return Err(error("settings menu smoke", "late action was admitted"));
        }
        bridge.borrow_mut().popup_watch.start(Duration::ZERO);
        toggle.click();
        let top_before = bridge.borrow().topmost;
        top_item.click();
        if bridge.borrow().menu.is_open() || bridge.borrow().topmost == top_before {
            return Err(error("settings menu smoke", "topmost action failed"));
        }
        bridge.borrow_mut().popup_watch.stop();
        toggle.click(); refresh_item.click();
        if bridge.borrow().menu.is_open() || bridge.borrow().notice.as_ref().is_none_or(|label| label.text() != REFRESH_REQUESTED) {
            return Err(error("settings menu smoke", "refresh action failed"));
        }
        let mut stop_fixture = Bridge::default();
        stop_fixture.menu_panel = Some(panel.clone());
        stop_fixture.popup_watch.start(Duration::ZERO);
        if !stop_fixture.menu_open(Duration::ZERO) { return Err(error("settings menu smoke", "stop fixture open failed")); }
        stop_fixture.stop();
        if visibility() != Some(Visibility::Collapsed) || stop_fixture.popup_watch.active() || stop_fixture.menu.is_open() {
            return Err(error("settings menu smoke", "stop cleanup failed"));
        }
        bridge.borrow_mut().stopped = true;
        toggle.click(); theme_item.click();
        if bridge.borrow().menu.is_open() || bridge.borrow().theme != after { return Err(error("settings menu smoke", "post-stop callback changed state")); }
        bridge.borrow_mut().stopped = false;
        verify_hidden_chrome(window)?;
        eprintln!("native-winui-smoke: inline settings menu theme/topmost/refresh, expiry, pause/resume and hide/stop guards verified");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn install(
    ui: &Ui,
    window: &Window,
    root: &naui::Stack,
    exit: &Button,
    pin: &Button,
    topmost_button: &Button,
    theme_button: &Button,
    hide: &Button,
    settings: &Button,
    refresh: &Button,
    notice: &Label,
    background_label: &Label,
    entries: Vec<CatalogEntry>,
    cards: Vec<Card>,
    options: Options,
    smoke_ok: Arc<AtomicBool>,
) -> naui::Result<()> {
    let count = cards.len();
    with_widget(window, |w| {
        if w.is_visible()
            .map_err(|e| error("check initial visibility", e))?
        {
            return Err(error(
                "check initial visibility",
                "window unexpectedly visible",
            ));
        }
        w.configure_chrome(false)
            .map_err(|e| error("configure chrome", e))?;
        if let Err(e) = w.round_corners() {
            eprintln!("optional rounded corners unavailable: {e}");
        }
        Ok(())
    })?;
    if let Err(e) = configure_presenter(window) {
        eprintln!("optional presenter chrome removal unavailable: {e}");
    }
    place(
        window,
        count,
        primary_monitor().map_err(|e| error("select primary monitor", e))?,
    )?;
    if options.smoke {
        verify_hidden_chrome(window)?;
    }

    let bridge = Rc::new(RefCell::new(Bridge::default()));
    { let mut b = bridge.borrow_mut(); b.pinned = true; b.key_source = KeySource::from_options(&options); b.notice = Some(notice.clone()); b.cards = cards.clone(); b.popup_epoch = Some(Instant::now());
        b.controls = Some(Controls { pin: pin.clone(), topmost: topmost_button.clone(), theme: theme_button.clone(), hide: hide.clone(), refresh: refresh.clone(), exit: exit.clone() });
    }
    // The private naui title bar is realized lazily when the window is shown.
    // Keep trying briefly, then stop without blocking window construction.
    {
        let weak_title = window.downgrade();
        let title_bridge = bridge.clone();
        let attempts = Rc::new(Cell::new(0u8));
        let timer = ui.tasks().every(Duration::from_millis(50), move || {
            if let Some(window) = weak_title.upgrade() {
                if hide_naui_titlebar(&window).ok() == Some(true) {
                    if let Some(timer) = title_bridge.borrow_mut().titlebar_timer.take() { timer.cancel(); }
                }
            }
            attempts.set(attempts.get().saturating_add(1));
            if attempts.get() >= 40 {
                if let Some(timer) = title_bridge.borrow_mut().titlebar_timer.take() { timer.cancel(); }
            }
        });
        bridge.borrow_mut().titlebar_timer = Some(timer);
    }
    // This entry is deliberately inert: no editor, credential access or worker
    // is started until its owned-window lifecycle is safe to implement.
    let settings_bridge = bridge.clone();
    settings.on_click(move || {
        settings_unavailable(&settings_bridge);
    });
    if options.smoke {
        // Synthetic presentation modes only: no live coordinator or store is
        // constructed here. Exercise the actual two entry paths for each one.
        for source in [KeySource::NoLive, KeySource::OriginalVault, KeySource::RustTargets] {
            bridge.borrow_mut().key_source = source;
            notice.set_text(""); settings.click();
            if notice.text() != source.notice() || !matches!(with_widget(window, |w| w.is_visible().map_err(|e| error("check settings visibility", e))), Ok(false)) {
                return Err(error("synthetic settings entry", "button or hidden-window check failed"));
            }
            notice.set_text("");
            run_action(window, count, ShellEvent::TrayCommandRequested(TrayCommand::ProviderSettings), &bridge)?;
            if notice.text() != source.notice() || !matches!(with_widget(window, |w| w.is_visible().map_err(|e| error("check settings visibility", e))), Ok(false)) {
                return Err(error("synthetic settings entry", "tray action or hidden-window check failed"));
            }
        }
        bridge.borrow_mut().key_source = KeySource::from_options(&options);
        // These provider-settings entry points only publish a notice, unlike
        // the separate inline menu. They must not change an active watch.
        // Drive the policy with synthetic times, not cursor input or a show.
        {
            let mut b = bridge.borrow_mut();
            b.pinned = false;
            b.edge_healthy = true;
            b.popup_watch.start(Duration::ZERO);
        }
        settings.click();
        run_action(window, count, ShellEvent::TrayCommandRequested(TrayCommand::ProviderSettings), &bridge)?;
        {
            let mut b = bridge.borrow_mut();
            if !b.popup_should_probe()
                || b.popup_watch.tick(Duration::from_millis(3999), false)
                || !b.popup_watch.tick(Duration::from_millis(4000), false) {
                return Err(error("synthetic settings popup", "notice changed the no-entry deadline"));
            }
            b.popup_watch.start(Duration::ZERO);
            if b.popup_watch.tick(Duration::from_millis(100), true)
                || b.popup_watch.tick(Duration::from_millis(200), false) {
                return Err(error("synthetic settings popup", "unexpected early leave"));
            }
        }
        settings.click();
        run_action(window, count, ShellEvent::TrayCommandRequested(TrayCommand::ProviderSettings), &bridge)?;
        {
            let mut b = bridge.borrow_mut();
            if !b.popup_should_probe()
                || b.popup_watch.tick(Duration::from_millis(549), false)
                || !b.popup_watch.tick(Duration::from_millis(550), false) {
                return Err(error("synthetic settings popup", "notice changed the leave deadline"));
            }
            b.popup_watch.stop();
            b.pinned = true;
            b.edge_healthy = false;
        }
        verify_hidden_chrome(window)?;
        eprintln!("native-winui-smoke: settings notices preserve synthetic popup deadlines on a hidden window");
        // Queued callbacks after stop must not publish even this fixed notice.
        bridge.borrow_mut().stopped = true;
        notice.set_text("synthetic stopped sentinel");
        settings.click();
        run_action(window, count, ShellEvent::TrayCommandRequested(TrayCommand::ProviderSettings), &bridge)?;
        if notice.text() != "synthetic stopped sentinel" { return Err(error("synthetic settings entry", "stopped callback changed notice")); }
        bridge.borrow_mut().stopped = false;
        notice.set_text("");
        eprintln!("native-winui-smoke: settings entry and tray action show mode-specific unavailable notices; stopped callbacks ignored");
    }
    if !options.smoke {
        let menu_bridge = bridge.clone();
        let weak_menu = window.downgrade();
        settings.on_click(move || {
            let Some(window) = weak_menu.upgrade() else { return; };
            if let Err(e) = show_context_menu(&window, &menu_bridge) { report(&menu_bridge, &e.to_string()); }
        });
        for card in &cards {
            let menu_bridge = bridge.clone();
            let weak_menu = window.downgrade();
            card.forecast.on_secondary_click(move || {
                let Some(window) = weak_menu.upgrade() else { return; };
                if let Err(e) = show_context_menu(&window, &menu_bridge) { report(&menu_bridge, &e.to_string()); }
            });
        }
    }
    if options.app {
        match crate::persistence::Persistence::default_stores().and_then(|(s, h)| crate::persistence::Persistence::load(s, h)) {
            Ok(p) => {
                let mut b = bridge.borrow_mut();
                b.pinned = p.settings.settings.pinned;
                b.topmost = p.settings.settings.always_on_top;
                b.theme = p.settings.settings.theme;
                if p.settings.settings.run_at_startup { eprintln!("saved startup preference is not applied; registry was not accessed"); }
                b.persistence = Some(p);
            }
            Err(e) => report(&bridge, &format!("저장소 오류 · 저장 중지: {e}")),
        }
    }
    let saved_acrylic = bridge.borrow().persistence.as_ref().map(|p| p.settings.settings.acrylic);
    background_label.set_text(background_status(saved_acrylic));
    if options.smoke {
        // Synthetic settings only: no backdrop transition, settings load,
        // pointer input, or window show is involved.
        for (value, expected) in [
            (Some(true), "반투명 배경 설정: 켬 · 미적용 (기본 배경)"),
            (Some(false), "반투명 배경 설정: 끔 · 미적용 (기본 배경)"),
            (None, "반투명 배경 미지원 · 설정 확인 불가 (기본 배경)"),
        ] {
            background_label.set_text(background_status(value));
            if background_label.text() != expected {
                return Err(error("background status", "synthetic label readback failed"));
            }
        }
        background_label.set_text(background_status(None));
        verify_hidden_chrome(window)?;
        eprintln!("native-winui-smoke: unsupported background status read back on hidden window");
    }
    window.set_theme(theme_value(bridge.borrow().theme))?;
    pin.set_text(if bridge.borrow().pinned { "고정: 켬" } else { "고정: 끔" });
    topmost_button.set_text(if bridge.borrow().topmost { "항상 위: 켬" } else { "항상 위: 끔" });
    theme_button.set_text(theme_label(bridge.borrow().theme));
    let top_bridge = bridge.clone();
    let weak_top = window.downgrade();
    let top_label = topmost_button.clone();
    topmost_button.on_click(move || {
        let Some(window) = weak_top.upgrade() else { return; };
        let (stopped, next, popup) = { let b = top_bridge.borrow(); (b.stopped, !b.topmost, b.popup_watch.active()) };
        if stopped { return; }
        if !popup {
            if let Err(e) = with_widget(&window, |w| w.set_topmost(next).map_err(|e| error("set topmost", e))) { report(&top_bridge, &e.to_string()); return; }
        }
        let saved = { let mut b = top_bridge.borrow_mut(); b.topmost = next;
            b.persistence.as_mut().map(|p| { p.settings.settings.always_on_top = next; p.save_settings() }) };
        top_label.set_text(if next { "항상 위: 켬" } else { "항상 위: 끔" });
        match saved { Some(Ok(())) => report(&top_bridge, "항상 위 설정 저장됨"), Some(Err(e)) => report(&top_bridge, &format!("설정 저장 실패: {e}")), None => report(&top_bridge, "저장소 비활성 · 설정은 저장되지 않음") }
    });
    let theme_bridge = bridge.clone();
    let weak_theme = window.downgrade();
    let theme_button_label = theme_button.clone();
    theme_button.on_click(move || {
        let Some(window) = weak_theme.upgrade() else { return; };
        let next = { let b = theme_bridge.borrow(); if b.stopped { return; }
            match b.theme { quotra_app_services::ThemeMode::Auto => quotra_app_services::ThemeMode::Light, quotra_app_services::ThemeMode::Light => quotra_app_services::ThemeMode::Dark, quotra_app_services::ThemeMode::Dark => quotra_app_services::ThemeMode::Auto } };
        if let Err(e) = window.set_theme(theme_value(next)) { report(&theme_bridge, &e.to_string()); return; }
        let saved = { let mut b = theme_bridge.borrow_mut(); b.theme = next;
            b.persistence.as_mut().map(|p| { p.settings.settings.theme = next; p.save_settings() }) };
        theme_button_label.set_text(theme_label(next));
        match saved { Some(Ok(())) => report(&theme_bridge, "테마 설정 저장됨"), Some(Err(e)) => report(&theme_bridge, &format!("설정 저장 실패: {e}")), None => report(&theme_bridge, "저장소 비활성 · 설정은 저장되지 않음") }
    });
    let pin_bridge = bridge.clone();
    let weak_pin = window.downgrade();
    let pin_label = pin.clone();
    pin.on_click(move || {
        let Some(window) = weak_pin.upgrade() else { return; };
        let (pinned, save_result) = {
            let mut b = pin_bridge.borrow_mut();
            if b.stopped { return; }
            b.pinned = !b.pinned;
            if !b.menu_cancel() { eprintln!("settings panel cleanup failed; actions disabled"); }
            let pinned = b.pinned;
            let result = b.persistence.as_mut().map(|p| { p.settings.settings.pinned = pinned; p.save_settings() });
            (pinned, result)
        };
        pin_label.set_text(if pinned { "고정: 켬" } else { "고정: 끔" });
        match save_result {
            Some(Err(e)) => report(&pin_bridge, &format!("고정 설정 저장 실패: {e}")),
            Some(Ok(())) => report(&pin_bridge, if pinned { "고정됨" } else { "고정 해제됨" }),
            None => report(&pin_bridge, "저장소 비활성 · 설정은 저장되지 않음"),
        }
        let (healthy, topmost) = {
            let b = pin_bridge.borrow();
            if let Some(watcher) = &b.edge { watcher.rearm(); }
            (b.edge_is_healthy(), b.topmost)
        };
        if !pinned && healthy {
            if let Err(e) = with_widget(&window, |w| w.hide().map_err(|e| error("hide unpinned widget", e))) { report(&pin_bridge, &e.to_string()); } else { pin_bridge.borrow().clear_hover(); }
        } else {
            if !pinned { report(&pin_bridge, "엣지 감시 비활성 · 복구를 위해 표시 유지"); }
            if let Err(e) = with_widget(&window, |w| w.show_no_activate(topmost).map_err(|e| error("show widget", e))) { report(&pin_bridge, &e.to_string()); }
        }
    });
    let weak_hide = window.downgrade();
    let hide_bridge = bridge.clone();
    hide.on_click(move || {
        let (stopped, healthy, pinned) = { let b = hide_bridge.borrow(); (b.stopped, b.edge_is_healthy(), b.pinned) };
        if stopped { return; }
        if pinned || !healthy {
            report(&hide_bridge, if pinned { "먼저 고정 해제하세요" } else { "엣지 감시 비활성 · 복구를 위해 표시 유지" });
            return;
        }
        if let Some(window) = weak_hide.upgrade() {
            let cleaned = hide_bridge.borrow_mut().menu_cancel();
            if !cleaned { report(&hide_bridge, "설정 메뉴 닫기 실패 · 자동 숨김 중지"); }
            if let Err(e) = with_widget(&window, |w| w.hide().map_err(|e| error("hide widget", e))) { report(&hide_bridge, &e.to_string()); }
            else { hide_bridge.borrow().clear_hover(); hide_bridge.borrow_mut().popup_watch.stop(); }
        }
    });
    let smoke_progress = Rc::new(Cell::new(0u8));
    let initial_history = crate::persistence::fresh_history();
    let (mut coordinator, fake_clock, history, credential_mode): (_, _, _, _) = if options.demo {
        let (coordinator, clock, history) = crate::sources::demo_coordinator(entries)
            .map_err(|e| error("construct demo runtime", e))?;
        (coordinator, Some(clock), history, None)
    } else {
        crate::sources::coordinator(entries, options.live, options.smoke, options.rust_credentials, initial_history)
            .map_err(|e| error("construct runtime", e))?
    };
    bridge.borrow_mut().credential_mode = credential_mode;
    bridge.borrow_mut().demo_clock = fake_clock.clone().filter(|_| options.demo);
    let refresh_bridge = bridge.clone();
    refresh.on_click(move || {
        let message = {
            let b = refresh_bridge.borrow();
            if b.stopped { return; }
            if !(options.live || options.smoke || options.demo) { "실제 조회는 --live 필요" }
            else if b.coordinator.as_ref().is_some_and(|c| c.request_refresh().is_ok()) { REFRESH_REQUESTED }
            else { "새로고침 요청 실패" }
        };
        report(&refresh_bridge, message);
    });
    for state in &coordinator.state().providers {
        if let Some(card) = cards.iter().find(|c| c.id.eq_ignore_ascii_case(&state.catalog.id)) {
            card.render(state, options.live || options.smoke || options.demo, &history, chrono::Local::now().fixed_offset());
        }
    }
    let initial_canvas_names: Vec<_> = cards.iter().map(|c| (c.id.clone(), c.forecast.canvas_name().ok())).collect();
    let rx = coordinator.subscribe_bounded(crate::delivery::CAPACITY);
    let ui_thread = thread::current().id();
    let weak_runtime_window = window.downgrade();
    let runtime_bridge = bridge.clone();
    let runtime_progress = smoke_progress.clone();
    let runtime_ok = smoke_ok.clone();
    let runtime_history = history.clone();
    let advanced = Rc::new(Cell::new(false));
    let checked_sample = Cell::new(None);
    let smoke_refresh = refresh.clone();
    let refresh_notice = notice.clone();
    let refresh_before: RefCell<Option<Vec<(String, String)>>> = RefCell::new(None);
    let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel(1);
    let stopped = Arc::new(AtomicBool::new(false));
    bridge.borrow_mut().runtime_stop = Some(stopped.clone());
    let ui_stopped = stopped.clone();
    let runtime_sender = ui.tasks().channel(move |()| {
        let _ack = crate::delivery::Ack(ack_tx.clone());
        crate::delivery::deliver_if_running(&ui_stopped, || {
        let Some(window) = weak_runtime_window.upgrade() else { return; };
        if runtime_bridge.borrow().stopped { return; }
        // Events can wait in the dispatcher while a newer account snapshot is accepted.
        // Always render the coordinator's latest state, not a queued older payload.
        let Some(state) = runtime_bridge.borrow().coordinator.as_ref().map(|c| c.state()) else { return; };
        let now = fake_clock.as_ref().map(|c| c.now().fixed_offset()).unwrap_or_else(|| chrono::Local::now().fixed_offset());

        for provider in &state.providers {
            if let Some(card) = cards.iter().find(|c| c.id.eq_ignore_ascii_case(&provider.catalog.id)) {
                card.render(provider, options.live || options.smoke || options.demo, &runtime_history, now);
            }
        }
        if options.smoke {
            let expected = [("opencode-go", "75%", 0.25), ("commandcode", "50%", 0.50), ("codex", "40%", 0.60), ("claude", "65%", 0.35)];
            let ready = expected.iter().all(|(id, _, _)| state.providers.iter().any(|s| s.catalog.id == *id && s.primary.is_some() && s.error.is_none()));
            if ready {
                let valid = thread::current().id() == ui_thread
                    && matches!(with_widget(&window, |w| w.is_visible().map_err(|e| error("check smoke visibility", e))), Ok(false))
                    && expected.iter().all(|(id, pct, used)| cards.iter().find(|c| c.id == *id).is_some_and(|c| {
                        let model = c.forecast.model();
                        c.primary.text().ends_with(pct) && c.status.text() == "연결됨"
                            && model.selected == quotra_gauge_ui::Slot::Primary
                            && model.primary.used.is_some_and(|v| (v - used).abs() < 1e-9)
                            && model.primary.forecast == "예측 미지원"
                            && c.forecast.canvas_name().ok().as_deref() == Some(model.accessible_label().as_str())
                            && model.accessible_label().contains(pct)
                            && initial_canvas_names.iter().find(|(initial_id, _)| initial_id == id).is_some_and(|(_, initial)| *initial != c.forecast.canvas_name().ok())
                    }))
                    && cards.iter().find(|c| c.id == "claude").is_some_and(|c| c.secondary.text().ends_with("80%"));
                if !valid {
                    eprintln!("native-winui-smoke: UI thread, visibility or rendered quota mismatch");
                    runtime_bridge.borrow_mut().stop(); window.close(); return;
                }
                if refresh_before.borrow().is_none() {
                    let before = state.providers.iter().map(|p| (p.catalog.id.clone(), p.history_key().to_owned())).collect();
                    *refresh_before.borrow_mut() = Some(before);
                    smoke_refresh.click();
                    if refresh_notice.text() != REFRESH_REQUESTED {
                        eprintln!("native-winui-smoke: refresh button did not request work");
                        runtime_bridge.borrow_mut().stop(); window.close();
                    }
                    return;
                }
                let refreshed = refresh_before.borrow().as_ref().is_some_and(|before| before.iter().all(|(id, key)| {
                    state.providers.iter().find(|p| p.catalog.id == *id).is_some_and(|p| p.history_key() != key)
                }));
                if !refreshed { return; }
                if !advanced.replace(true) {
                    eprintln!("native-winui-smoke: refresh button fetched all four synthetic sources");
                    if let Some(clock) = &fake_clock { clock.advance(); }
                    if let Some(c) = runtime_bridge.borrow().coordinator.as_ref() { c.wake(); }
                }
                if state.last_sample_at.is_some() {
                    let sample_state = &state;
                    let samples_match = expected.iter().all(|(id, _, used)| {
                        sample_state.providers.iter().find(|s| s.catalog.id == *id).is_some_and(|provider| {
                            history.points(provider.history_key(), quotra_core::UsageWindow::Primary)
                                .iter().any(|point| (point.used - used).abs() < 1e-9)
                        })
                    });
                    let claude_secondary = sample_state.providers.iter().find(|s| s.catalog.id == "claude").is_some_and(|provider| {
                        history.points(provider.history_key(), quotra_core::UsageWindow::Secondary)
                            .iter().any(|point| (point.used - 0.20).abs() < 1e-9)
                    });
                    // A warmup sample may precede some completions. Wait for the
                    // next sample instead of treating a partial one as a failure.
                    if !samples_match || !claude_secondary {
                        if checked_sample.get() != state.last_sample_at {
                            checked_sample.set(state.last_sample_at);
                            if let Some(clock) = &fake_clock { clock.advance(); }
                            if let Some(c) = runtime_bridge.borrow().coordinator.as_ref() { c.wake(); }
                        }
                        return;
                    }
                    if !synthetic_forecast_control(&cards) {
                        eprintln!("native-winui-smoke: synthetic forecast/hover/identity check failed");
                        runtime_bridge.borrow_mut().stop(); window.close(); return;
                    }
                    if !synthetic_canvas_states(&cards) {
                        eprintln!("native-winui-smoke: synthetic secondary/unknown/stale Canvas check failed");
                        runtime_bridge.borrow_mut().stop(); window.close(); return;
                    }
                    for provider in &state.providers {
                        if let Some(card) = cards.iter().find(|c| c.id == provider.catalog.id) {
                            card.render(provider, true, &runtime_history, now);
                        }
                    }
                    if let (Some(card), Some(provider)) = (cards.iter().find(|c| c.id == "commandcode"), state.providers.iter().find(|s| s.catalog.id == "commandcode")) {
                        card.render(provider, true, &runtime_history, now);
                        if card.forecast.text() != "예측 미지원" {
                            eprintln!("native-winui-smoke: runtime prediction must be unknown");
                            runtime_bridge.borrow_mut().stop(); window.close(); return;
                        }
                    }
                    eprintln!("native-winui-smoke: synthetic multi-sample forecast, hover/reset and account mismatch reached Command Code control");
                    eprintln!("native-winui-smoke: labels and primary samples: opencode-go=75%, commandcode=50%, codex=40%, claude=65%; Claude secondary=80%");
                    smoke_finish(&window, &runtime_bridge, &runtime_progress, &runtime_ok, 2);
                }
            }
        }
        });
    });
    bridge.borrow_mut().runtime_closer = Some(runtime_sender.closer());
    let runtime_worker = thread::Builder::new().name("quotra-runtime-receiver".into()).spawn(move || {
        crate::delivery::forward(rx, ack_rx, stopped, || runtime_sender.send(()).is_ok());
    }).map_err(|e| error("start runtime receiver", e))?;
    bridge.borrow_mut().runtime_worker = Some(runtime_worker);
    if options.demo {
        // Drive the real coordinator manually with an accelerated synthetic clock:
        // one tick advances ten minutes, so refresh, sampling and forecasts all run.
        coordinator.tick();
        let demo_bridge = bridge.clone();
        let timer = ui.tasks().every(Duration::from_millis(1200), move || {
            let b = demo_bridge.borrow();
            if b.stopped { return; }
            if let Some(clock) = &b.demo_clock { clock.advance_by(120); }
            if let Some(coordinator) = &b.coordinator { coordinator.tick(); }
        });
        if !timer.is_active() {
            return Err(error("start demo timer", "timer setup failed"));
        }
        bridge.borrow_mut().demo_timer = Some(timer);
    } else {
        coordinator.start().map_err(|e| error("start runtime scheduler", e))?;
    }
    bridge.borrow_mut().coordinator = Some(coordinator);
    if options.smoke {
        let result = install_inline_menu(ui, window, root, &bridge, [theme_button, topmost_button, refresh], options.smoke);
        finish_menu_install(&bridge, result)?;
    }
    if options.app {
        let weak = window.downgrade();
        let popup_bridge = bridge.clone();
        let sender = ui.tasks().channel(move |()| {
            let Some(window) = weak.upgrade() else { return; };
            let failed = { let mut b = popup_bridge.borrow_mut();
                let now = b.menu_now();
                !b.menu_expire(now) };
            if failed { report(&popup_bridge, "설정 메뉴 닫기 실패 · 자동 숨김 중지"); }
            let active = popup_bridge.borrow().popup_should_probe();
            if !active { return; }
            let inside = match cursor_inside(&window) {
                Ok(value) => value,
                Err(e) => { popup_bridge.borrow_mut().popup_probe_failed(); report(&popup_bridge, &format!("팝업 감시 오류 · 표시 유지: {e}")); return; }
            };
            let retract = { let mut b = popup_bridge.borrow_mut();
                let now = b.popup_epoch.map(|epoch| epoch.elapsed()).unwrap_or_default();
                b.popup_tick(now, inside) };
            if retract {
                match with_widget(&window, |w| w.hide().map_err(|e| error("hide edge popup", e))) {
                    Ok(()) => { popup_bridge.borrow().clear_hover(); popup_bridge.borrow_mut().popup_watch.stop(); },
                    Err(e) => { popup_bridge.borrow_mut().popup_watch.stop(); report(&popup_bridge, &e.to_string()); }
                }
            }
        });
        let (stop, stopped) = std::sync::mpsc::channel();
        let closer = sender.closer();
        let worker = thread::Builder::new().name("quotra-popup-timer".into()).spawn(move || {
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_millis(120)) {
                if sender.send(()).is_err() { break; }
            }
        }).map_err(|e| error("start popup timer", e))?;
        { let mut b = bridge.borrow_mut(); b.popup_stop = Some(stop); b.popup_worker = Some(worker); b.popup_closer = Some(closer); }
        match crate::edge_lifecycle::start_windows() {
            Ok((watcher, rx)) => {
                { let mut b = bridge.borrow_mut(); b.edge_generation = Some(watcher.initial_ticket()); b.edge = Some(watcher); b.edge_healthy = true; }
                let weak = window.downgrade();
                let edge_bridge = bridge.clone();
                let sender = ui.tasks().channel(move |event: crate::edge_lifecycle::Event| {
                    if edge_bridge.borrow().stopped { return; }
                    let Some(window) = weak.upgrade() else { return; };
                    match event {
                        crate::edge_lifecycle::Event::Triggered(t, ticket) => if let Err(e) = popup(&window, count, t.monitor, &edge_bridge, Some(ticket)) { report(&edge_bridge, &e.to_string()); },
                        crate::edge_lifecycle::Event::ProbeFailed(e) => {
                            edge_bridge.borrow_mut().edge_probe_failed();
                            report(&edge_bridge, &format!("엣지 감시 오류: {e}"));
                            let topmost = edge_bridge.borrow().topmost;
                            if let Err(e) = with_widget(&window, |w| w.show_no_activate(topmost).map_err(|e| error("show after edge failure", e))) { report(&edge_bridge, &e.to_string()); }
                        }
                        crate::edge_lifecycle::Event::ProbeRecovered(ticket) => {
                            edge_bridge.borrow_mut().edge_probe_recovered(ticket);
                            report(&edge_bridge, "엣지 감시 복구");
                        }
                    }
                });
                bridge.borrow_mut().edge_closer = Some(sender.closer());
                let worker = thread::Builder::new().name("quotra-edge-receiver".into()).spawn(move || {
                    for event in rx { if sender.send(event).is_err() { break; } }
                }).map_err(|e| error("start edge receiver", e))?;
                bridge.borrow_mut().edge_worker = Some(worker);
            }
            Err(e) => report(&bridge, &format!("엣지 감시 시작 실패: {e}")),
        }
    }
    let close_bridge = bridge.clone();
    window.on_close_request(move || {
        close_bridge.borrow_mut().stop();
        CloseResponse::Close
    });
    let exit_bridge = bridge.clone();
    let weak = window.downgrade();
    exit.on_click(move || {
        exit_bridge.borrow_mut().stop();
        if let Some(window) = weak.upgrade() {
            window.close();
        }
    });

    if options.smoke || options.desktop_shell {
        let shell_options = if options.smoke {
            ShellOptions::window_only()
        } else {
            crate::tray_icon::desktop_shell_options(crate::tray_icon::icon_path())
        };
        let (sink, rx) =
            SystemMessageSink::start(shell_options).map_err(|e| error("create shell bridge", e))?;
        eprintln!(
            "shell status: hotkey={:?}, tray={:?}",
            sink.hotkey_status(),
            sink.tray_status()
        );
        if options.smoke
            && (sink.hotkey_status() != RegistrationStatus::Disabled
                || sink.tray_status() != RegistrationStatus::Disabled)
        {
            return Err(error(
                "check smoke shell",
                "registration unexpectedly enabled",
            ));
        }
        let hwnd = sink.hwnd();
        bridge.borrow_mut().sink = Some(sink);
        let callback_bridge = bridge.clone();
        let shell_progress = smoke_progress.clone();
        let shell_ok = smoke_ok.clone();
        let weak = window.downgrade();
        let ui_thread = thread::current().id();
        let seen = Rc::new(Cell::new(0usize));
        let expected = [
            Action::Theme,
            Action::Hotkey,
            Action::Display,
            Action::Toggle,
        ];
        let sender = ui.tasks().channel(move |event: ShellEvent| {
            let Some(window) = weak.upgrade() else { return; };
            if callback_bridge.borrow().stopped { return; }
            if options.smoke {
                let index = seen.get();
                let hidden = with_widget(&window, |w| w.is_visible().map_err(|e| error("check smoke visibility", e)));
                let valid = thread::current().id() == ui_thread && index < expected.len()
                    && action(&event) == expected[index] && matches!(hidden, Ok(false));
                if !valid {
                    eprintln!("native-winui-smoke: event check failed at {index}: {event:?}; hidden={hidden:?}");
                    callback_bridge.borrow_mut().stop();
                    window.close();
                    return;
                }
                // Theme and placement are safe to exercise while hidden. Toggle
                // and exit are deliberately only mapped, never executed in smoke.
                if matches!(action(&event), Action::Theme | Action::Display) {
                    if let Err(e) = run_action(&window, count, event, &callback_bridge).and_then(|_| verify_hidden_chrome(&window)) {
                        eprintln!("native-winui-smoke: hidden event action failed: {e}");
                        callback_bridge.borrow_mut().stop();
                        window.close();
                        return;
                    }
                }
                seen.set(index + 1);
                if index + 1 == expected.len() {
                    eprintln!("native-winui-smoke: hidden window and {count} cells; 4 synthetic shell events on UI thread; hotkey/tray disabled");
                    smoke_finish(&window, &callback_bridge, &shell_progress, &shell_ok, 1);
                }
            } else if let Err(e) = run_action(&window, count, event, &callback_bridge) {
                eprintln!("shell event handling: {e}");
            }
        });
        bridge.borrow_mut().closer = Some(sender.closer());
        if options.smoke {
            let watchdog = sender.clone();
            let (stop, stop_rx) = std::sync::mpsc::channel();
            let handle = thread::Builder::new()
                .name("quotra-smoke-watchdog".into())
                .spawn(move || {
                    if matches!(stop_rx.recv_timeout(std::time::Duration::from_secs(15)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
                        let _ = watchdog.send(ShellEvent::TrayIconFailed(quotra_shell::Win32Failure {
                            operation: "smoke event timeout",
                            code: None,
                        }));
                    }
                })
                .map_err(|e| error("start smoke watchdog", e))?;
            bridge.borrow_mut().watchdog_stop = Some(stop);
            bridge.borrow_mut().watchdog = Some(handle);
        }
        let worker = thread::Builder::new()
            .name("quotra-shell-receiver".into())
            .spawn(move || {
                for event in rx {
                    if sender.send(event).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| error("start shell receiver", e))?;
        bridge.borrow_mut().worker = Some(worker);
        if options.smoke {
            // Exercise the real hidden sink and the regular UI message pump. The
            // tray callback is synthetic left-click only: no popup is displayed.
            // WM_SETTINGCHANGE is a pointer-bearing system message, so Windows
            // rejects PostMessage even with null lParam. Send on this owning UI
            // thread; the sink only enqueues the event, never calls app code.
            unsafe {
                SendMessageW(hwnd as _, WM_SETTINGCHANGE, 0, 0);
            }
            for (msg, wp, lp) in [
                (WM_HOTKEY, 1, 0),
                (WM_DISPLAYCHANGE, 0, 0),
                (WM_APP + 1, 1, WM_LBUTTONUP as isize),
            ] {
                if unsafe { PostMessageW(hwnd as _, msg, wp, lp) } == 0 {
                    let cause = std::io::Error::last_os_error();
                    bridge.borrow_mut().stop();
                    return Err(error(
                        "post smoke message",
                        format!("message {msg:#x}: {cause}"),
                    ));
                }
            }
        }
    }
    if options.smoke {
        let weak = window.downgrade();
        let overlay_bridge = bridge.clone();
        let overlay_progress = smoke_progress.clone();
        let overlay_ok = smoke_ok.clone();
        crate::in_owner_probe::smoke(ui, window, root, move |good| {
            let Some(window) = weak.upgrade() else { return; };
            if !good {
                eprintln!("native-winui-smoke: in-owner synthetic element probe failed");
                overlay_bridge.borrow_mut().stop(); window.close(); return;
            }
            eprintln!("native-winui-smoke: in-owner synthetic element cleanup and task continuity verified");
            smoke_finish(&window, &overlay_bridge, &overlay_progress, &overlay_ok, 16);
        })?;
        smoke_animation(ui, window, &bridge, &smoke_progress, &smoke_ok)?;
        let weak = window.downgrade();
        let dispatch_bridge = bridge.clone();
        let dispatch_progress = smoke_progress.clone();
        let dispatch_ok = smoke_ok.clone();
        crate::key_probe::dispatcher_smoke(ui, move |good| {
            let Some(window) = weak.upgrade() else { return; };
            if !good {
                eprintln!("native-winui-smoke: synthetic credential dispatcher failed");
                dispatch_bridge.borrow_mut().stop(); window.close(); return;
            }
            eprintln!("native-winui-smoke: synthetic credential worker UI dispatch, reconciliation and close verified");
            smoke_finish(&window, &dispatch_bridge, &dispatch_progress, &dispatch_ok, 8);
        })?;
    }
    let initially_visible = !options.smoke && { let b = bridge.borrow(); b.pinned || (options.app && !b.edge_is_healthy()) };
    if initially_visible {
        let topmost = bridge.borrow().topmost;
        if let Err(e) = with_widget(window, |w| {
            w.show_no_activate(topmost)
                .map_err(|e| error("show widget", e))
        }) {
            bridge.borrow_mut().stop();
            return Err(e);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_acrylic_is_reported_and_preserved_on_other_saves() {
        use quotra_app_services::{history::HistoryStore, settings::SettingsStore, ThemeMode};
        let dir = std::path::PathBuf::from(std::env::var_os("TMPDIR").unwrap())
            .join(format!("quotra-background-status-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("settings.json");
        let load = || crate::persistence::Persistence::load(
            SettingsStore::new(path.clone()), HistoryStore::new(dir.join("unused-history.json"))
        );
        assert!(background_status(None).contains("확인 불가"));
        let defaults = load().unwrap();
        assert!(defaults.settings.settings.acrylic);
        assert_eq!(background_status(Some(defaults.settings.settings.acrylic)), "반투명 배경 설정: 켬 · 미적용 (기본 배경)");
        assert!(!path.exists());
        for enabled in [true, false] {
            let original = format!("{{\"Acrylic\":{enabled}}}");
            std::fs::write(&path, &original).unwrap();
            let mut p = load().unwrap();
            assert_eq!(p.settings.settings.acrylic, enabled);
            let label = background_status(Some(p.settings.settings.acrylic));
            assert!(label.contains("미적용"));
            assert!(label.contains(if enabled { "켬" } else { "끔" }));
            assert_eq!(std::fs::read(&path).unwrap(), original.as_bytes());
            p.settings.settings.theme = ThemeMode::Dark;
            p.settings.settings.pinned = false;
            p.save_settings().unwrap();
            let reloaded = load().unwrap();
            assert_eq!(reloaded.settings.settings.acrylic, enabled);
            assert_eq!(reloaded.settings.settings.theme, ThemeMode::Dark);
            assert!(!reloaded.settings.settings.pinned);
        }
        let unknown = b"{\"Acrylic\":false,\"unknown\":\"synthetic\"}";
        std::fs::write(&path, unknown).unwrap();
        let mut p = load().unwrap();
        assert_eq!(background_status(Some(p.settings.settings.acrylic)), background_status(Some(false)));
        p.settings.settings.theme = ThemeMode::Light;
        assert!(p.save_settings().is_err());
        assert_eq!(std::fs::read(&path).unwrap(), unknown);
        std::fs::write(&path, b"{").unwrap();
        assert!(load().is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{");
        assert!(!dir.join("unused-history.json").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn recovered_generation_rejects_old_trigger_and_preserves_menu_cleanup() {
        let (watcher, producer_status) = crate::edge_lifecycle::synthetic_watcher();
        let old = watcher.initial_ticket();
        let new = crate::edge_lifecycle::synthetic_ticket(2);
        let newer = crate::edge_lifecycle::synthetic_ticket(4);
        let mut b = Bridge::default();
        b.edge = Some(watcher); b.edge_generation = Some(old); b.edge_healthy = true;
        assert!(b.edge_ticket_current(old));
        b.arm_edge_popup_watch(true, Duration::ZERO, Some(old));
        assert!(b.popup_should_probe());
        assert!(b.menu.open(Duration::ZERO, &mut b.popup_watch, |_| true));

        // The producer advances before either failure or recovery reaches UI.
        producer_status.store(3, Ordering::Release);
        assert!(!b.edge_ticket_current(old)); assert!(!b.popup_should_probe());
        producer_status.store(2, Ordering::Release);
        assert!(!b.edge_ticket_current(old)); assert!(!b.popup_should_probe());
        b.edge_probe_failed();
        b.edge_probe_recovered(new);
        assert!(!b.popup_should_probe());
        assert!(!b.edge_ticket_current(old));
        assert!(b.menu.close(Duration::from_secs(5), &mut b.popup_watch, |_| true));
        assert!(!b.popup_watch.active());
        b.arm_edge_popup_watch(true, Duration::from_secs(6), Some(old));
        assert!(!b.popup_watch.active());
        assert!(b.edge_ticket_current(new));
        b.arm_edge_popup_watch(false, Duration::from_secs(7), Some(new));
        assert!(!b.popup_watch.active()); // failed menu cleanup

        // Failure after trigger admission but before watch arming must also
        // prevent a stale watch, even if recovery has already been sampled.
        assert!(b.edge_ticket_current(new));
        producer_status.store(5, Ordering::Release);
        producer_status.store(4, Ordering::Release);
        b.arm_edge_popup_watch(true, Duration::from_secs(8), Some(new));
        assert!(!b.popup_watch.active());
        b.edge_probe_failed(); b.edge_probe_recovered(newer);
        b.pinned = true;
        b.arm_edge_popup_watch(true, Duration::from_secs(9), Some(newer));
        assert!(!b.popup_watch.active());
        b.pinned = false;
        b.arm_edge_popup_watch(true, Duration::from_secs(10), Some(newer));
        assert!(b.popup_should_probe());
        b.stop();
        assert!(!b.edge_ticket_current(newer));
        b.arm_edge_popup_watch(true, Duration::from_secs(11), Some(newer));
        assert!(!b.popup_watch.active());
    }
    #[test]
    fn stale_edge_trigger_cannot_arm_watch_during_failure() {
        let mut b = Bridge::default();
        b.edge_healthy = true;
        b.arm_popup_watch(true, Duration::ZERO);
        assert!(b.popup_watch.active());
        b.edge_probe_failed();
        // Model a trigger queued before failure, delivered after it. No window,
        // real cursor, watcher or dispatcher is involved.
        b.arm_popup_watch(true, Duration::from_secs(1));
        assert!(!b.popup_watch.active());
        b.edge_healthy = true;
        assert!(!b.popup_should_probe());
        assert!(!b.popup_tick(Duration::from_secs(30), false));

        b.arm_popup_watch(false, Duration::from_secs(31));
        assert!(!b.popup_watch.active()); // failed panel cleanup
        b.pinned = true;
        b.arm_popup_watch(true, Duration::from_secs(32));
        assert!(!b.popup_watch.active());
        b.pinned = false;
        b.arm_popup_watch(true, Duration::from_secs(33));
        assert!(b.popup_should_probe());
        b.stop();
        b.arm_popup_watch(true, Duration::from_secs(34));
        assert!(!b.popup_watch.active());
    }
    #[test]
    fn failed_inline_install_stops_started_work_before_returning_error() {
        let (stop, stopped) = std::sync::mpsc::channel();
        let runtime_stop = Arc::new(AtomicBool::new(false));
        let bridge = Rc::new(RefCell::new(Bridge::default()));
        bridge.borrow_mut().edge_healthy = true;
        bridge.borrow_mut().popup_stop = Some(stop);
        bridge.borrow_mut().runtime_stop = Some(runtime_stop.clone());
        bridge.borrow_mut().popup_watch.start(Duration::ZERO);
        assert!(finish_menu_install(&bridge, Ok(())).is_ok());
        assert!(!bridge.borrow().stopped);
        assert!(finish_menu_install(&bridge, Err(error("synthetic attachment", "refused"))).is_err());
        assert!(bridge.borrow().stopped);
        assert!(runtime_stop.load(Ordering::Acquire));
        assert!(!bridge.borrow().popup_watch.active());
        assert!(stopped.try_recv().is_ok());
        settings_unavailable(&bridge); // late callbacks are stopped
        assert!(!bridge.borrow().popup_should_probe());
    }
    #[test]
    fn settings_notice_cannot_resurrect_cancelled_popup_watch() {
        let bridge = Rc::new(RefCell::new(Bridge::default()));
        {
            let mut b = bridge.borrow_mut();
            b.edge_healthy = true;
            b.popup_watch.start(Duration::ZERO);
            assert!(b.popup_should_probe());
            b.popup_probe_failed();
        }
        // The notice is not an Opened/Closed pair. A fake "close" that called
        // start here would undo the failure's keep-visible recovery decision.
        settings_unavailable(&bridge);
        assert!(!bridge.borrow().popup_should_probe());
        assert!(!bridge.borrow_mut().popup_watch.tick(Duration::from_secs(30), false));

        {
            let mut b = bridge.borrow_mut();
            b.popup_watch.start(Duration::from_secs(31));
            b.edge_probe_failed();
            b.edge_healthy = true; // recovery does not rearm a cancelled watch
        }
        settings_unavailable(&bridge);
        assert!(!bridge.borrow().popup_should_probe());
        assert!(!bridge.borrow_mut().popup_watch.tick(Duration::from_secs(60), false));

        // Pin/manual hide/shutdown stop the watch; a late notice is harmless.
        for transition in 0..3 {
            {
                let mut b = bridge.borrow_mut();
                b.popup_watch.start(Duration::from_secs(61));
                match transition {
                    0 => { b.pinned = true; b.popup_watch.stop(); }
                    1 => { b.pinned = false; b.popup_watch.stop(); }
                    _ => b.stop(),
                }
            }
            settings_unavailable(&bridge);
            assert!(!bridge.borrow().popup_should_probe());
            assert!(!bridge.borrow_mut().popup_watch.tick(Duration::from_secs(90), false));
        }
    }
    #[test]
    fn lost_slide_tick_can_strand_visible_popup_when_probe_fails() {
        // A hypothetical literal port of the C# opening: rest y=14, height
        // 280, 12px margin at 96 DPI, on a monitor with top y=0. No HWND,
        // clock, scheduler or pointer is used. A lost tick leaves only 2px
        // on this monitor even though IsWindowVisible would report true.
        let (rest, height, margin, monitor_top) = (14, 280, 12, 0);
        let hidden_y = rest - height - margin;
        assert_eq!(hidden_y + height - monitor_top, 2);
        let visible = true;
        let mut bridge = Bridge::default();
        bridge.edge_healthy = true;
        bridge.popup_watch.start(Duration::ZERO);
        assert!(bridge.popup_should_probe());
        assert!(!edge_should_show(bridge.pinned, visible, bridge.stopped));

        // Cursor failure deliberately cancels auto-hide. Neither the stopped
        // watch nor a new edge trigger can restore a stranded visible HWND.
        bridge.popup_probe_failed();
        assert!(!bridge.popup_should_probe());
        assert!(!bridge.popup_watch.tick(Duration::from_secs(30), false));
        assert!(!edge_should_show(bridge.pinned, visible, bridge.stopped));

        // An edge-probe failure has the same stop rule; recovery does not
        // silently resurrect a previously cancelled popup watch.
        bridge.popup_watch.start(Duration::from_secs(31));
        bridge.edge_probe_failed();
        assert!(!bridge.popup_should_probe());
        bridge.edge_healthy = true;
        assert!(!bridge.popup_should_probe());
        assert!(!bridge.popup_watch.tick(Duration::from_secs(60), false));
        assert!(!edge_should_show(bridge.pinned, visible, bridge.stopped));

        // Queued watch callbacks are suppressed by pin and shutdown even if
        // a hypothetical animation still holds an old watch.
        bridge.popup_watch.start(Duration::from_secs(61));
        bridge.pinned = true;
        assert!(!bridge.popup_should_probe());
        bridge.pinned = false;
        bridge.stopped = true;
        assert!(!bridge.popup_should_probe());
    }
    #[test]
    fn settings_notice_is_fixed_and_matches_configured_key_source() {
        let args = |values: &[&str]| crate::options(values.iter().map(|s| (*s).to_owned())).unwrap();
        for (values, source, detail) in [
            (&[][..], KeySource::OriginalVault, "Command Code / OpenCode Go 조회: 기존 보관함"),
            (&["--app"][..], KeySource::NoLive, "실제 조회 꺼짐"),
            (&["--smoke-test"][..], KeySource::NoLive, "실제 조회 꺼짐"),
            (&["--live"][..], KeySource::OriginalVault, "Command Code / OpenCode Go 조회: 기존 보관함"),
            (&["--live", "--rust-credentials"][..], KeySource::RustTargets, "Command Code / OpenCode Go 조회: Rust 대상만 · 기존 보관함 대체 조회 없음"),
        ] {
            let selected = KeySource::from_options(&args(values));
            assert_eq!(selected, source);
            assert_eq!(selected.notice(), format!("프로바이더 키 설정 미지원 · 이 동작은 키를 읽거나 변경하지 않음\n{detail}"));
        }
    }
    #[test]
    fn slow_ui_shutdown_does_not_write_history_and_late_fetch_is_ignored() {
        use crate::{delivery, persistence::Persistence};
        use quotra_app_services::{history::HistoryStore, settings::SettingsStore};
        use quotra_core::{UsageHistory, UsageWindow};
        use quotra_providers::{ProviderSnapshot, WindowUsage};
        use quotra_runtime::{CancellationToken, FetchError, UsageSource};
        use std::{collections::VecDeque, sync::{mpsc, Mutex, atomic::AtomicU64}};

        const A: &str = "commandcode-monthly-0123456789ABCDEF-individual-pro";
        const B: &str = "commandcode-monthly-FEDCBA9876543210-individual-pro";
        struct FakeClock { origin: chrono::DateTime<chrono::Utc>, seconds: AtomicU64 }
        impl Clock for FakeClock {
            fn now(&self) -> chrono::DateTime<chrono::Utc> { self.origin + chrono::Duration::seconds(self.seconds.load(Ordering::SeqCst) as i64) }
            fn monotonic(&self) -> Duration { Duration::from_secs(self.seconds.load(Ordering::SeqCst)) }
        }
        struct Sequence(Mutex<VecDeque<ProviderSnapshot>>, ProviderSnapshot);
        impl UsageSource for Sequence {
            fn fetch(&self, _: &CancellationToken) -> Result<ProviderSnapshot, FetchError> { Ok(self.0.lock().unwrap().pop_front().unwrap_or_else(|| self.1.clone())) }
        }
        struct Stuck { started: mpsc::Sender<()>, release: Mutex<mpsc::Receiver<()>>, done: mpsc::Sender<()> }
        impl UsageSource for Stuck {
            fn fetch(&self, _: &CancellationToken) -> Result<ProviderSnapshot, FetchError> {
                self.started.send(()).unwrap();
                self.release.lock().unwrap().recv().unwrap();
                self.done.send(()).unwrap();
                Ok(ProviderSnapshot { note: Some("late".into()), ..Default::default() })
            }
        }
        fn wait_for(mut predicate: impl FnMut() -> bool) {
            let end = Instant::now() + Duration::from_secs(5);
            while !predicate() { assert!(Instant::now() < end, "timed out"); thread::sleep(Duration::from_millis(2)); }
        }
        let root = std::path::PathBuf::from(std::env::var_os("TMPDIR").unwrap()).join(format!("quotra-delivery-{}-{:?}", std::process::id(), thread::current().id()));
        std::fs::create_dir_all(&root).unwrap();
        let settings = SettingsStore::new(root.join("settings.json"));
        let history_store = HistoryStore::new(root.clone());
        let persistence = Persistence::load(settings, history_store.clone()).unwrap();
        let history = Arc::new(UsageHistory::new());

        let clock = Arc::new(FakeClock { origin: chrono::Utc::now(), seconds: AtomicU64::new(0) });
        let snapshot = |key: &str, used| ProviderSnapshot { history_key: Some(key.into()), primary: Some(WindowUsage { used, resets_at: None }), ..Default::default() };
        let source: Arc<dyn UsageSource> = Arc::new(Sequence(Mutex::new(vec![snapshot(A, 0.2), snapshot(B, 0.6)].into()), snapshot(B, 0.6)));
        let coordinator = Coordinator::new(vec![CatalogEntry { id: "commandcode".into(), ..Default::default() }], vec![("commandcode".into(), source)], history.clone(), clock.clone()).unwrap();
        let rx = coordinator.subscribe_bounded(delivery::CAPACITY);
        let probe = coordinator.subscribe_bounded(1);
        let (ui_tx, ui_rx) = mpsc::sync_channel(1);
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        let stopped = Arc::new(AtomicBool::new(false));
        let stop_flag = stopped.clone();
        let worker = thread::spawn(move || delivery::forward(rx, ack_rx, stop_flag, || ui_tx.try_send(()).is_ok()));
        coordinator.tick();
        wait_for(|| coordinator.state().providers[0].history_key() == A);
        ui_rx.recv_timeout(Duration::from_secs(5)).unwrap(); // UI stalls without acknowledging.
        clock.seconds.store(5, Ordering::SeqCst); coordinator.tick();
        assert_eq!(history.points(A, UsageWindow::Primary).len(), 1);
        coordinator.request_refresh().unwrap(); coordinator.tick();
        wait_for(|| coordinator.state().providers[0].history_key() == B);
        clock.seconds.store(605, Ordering::SeqCst); coordinator.tick();
        assert_eq!(history.points(B, UsageWindow::Primary).len(), 1);
        assert!(ui_rx.try_recv().is_err(), "no second UI callback while unacknowledged");
        assert!(matches!(probe.try_recv(), Ok(quotra_runtime::Event::StateChanged(_))));
        assert!(probe.try_recv().is_err(), "sample notifications dropped when full");
        // Process the stale wakeup against the latest state, not its payload.
        let current = coordinator.state();
        assert_eq!(current.providers[0].history_key(), B);
        assert!(crate::card_text(&current.providers[0], true).0.ends_with("40%"));
        ack_tx.send(()).unwrap();
        ui_rx.recv_timeout(Duration::from_secs(5)).unwrap(); // a second callback is queued but not run
        let (started_tx, started_rx) = mpsc::channel(); let (release_tx, release_rx) = mpsc::channel(); let (done_tx, done_rx) = mpsc::channel();
        coordinator.set_source("commandcode", Some(Arc::new(Stuck { started: started_tx, release: Mutex::new(release_rx), done: done_tx }))).unwrap();
        wait_for(|| { coordinator.tick(); started_rx.try_recv().is_ok() });
        let mut bridge = Bridge::default();
        bridge.coordinator = Some(coordinator);

        bridge.persistence = Some(persistence);
        bridge.runtime_stop = Some(stopped.clone());
        bridge.runtime_worker = Some(worker);
        let before = Instant::now(); bridge.stop();
        assert!(before.elapsed() < Duration::from_secs(2), "stop waited for stuck fetch or slow UI");
        // Queued callbacks use the same stopped guard as the UI closure.
        let mut deliveries = 0;
        delivery::deliver_if_running(&stopped, || deliveries += 1);
        assert_eq!(deliveries, 0);

        while probe.try_recv().is_ok() {}
        release_tx.send(()).unwrap(); done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(probe.recv_timeout(Duration::from_secs(1)), Err(mpsc::RecvTimeoutError::Disconnected)));
        assert_eq!(history.total_samples(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn synthetic_edge_trigger_rearms_and_obeys_popup_policy() {
        use quotra_edge_watcher::{Clock, CursorSource, Gesture, MonitorSource, Point, Rect, Sampler};
        use std::{collections::VecDeque, io, time::Duration};
        struct Cursor(VecDeque<Point>);
        impl CursorSource for Cursor { fn cursor(&mut self) -> io::Result<Point> { Ok(self.0.pop_front().unwrap()) } }
        struct MonitorFixture;
        impl MonitorSource for MonitorFixture {
            fn monitor_at(&mut self, _: Point) -> io::Result<Monitor> {
                let r = Rect { left: 0, top: 0, right: 1920, bottom: 1080 };
                Ok(Monitor { bounds: r, work: r, dpi: 96, is_primary: true })
            }
        }
        struct Time(u64);
        impl Clock for Time { fn now(&mut self) -> Duration { self.0 += 100; Duration::from_millis(self.0) } }
        let positions = [(0,0),(40,0),(0,0),(40,0), (0,0),(40,0),(0,0),(40,0), (0,55), (0,0),(40,0),(0,0),(40,0)];
        let cursor = Cursor(positions.into_iter().map(|(x,y)| Point { x,y }).collect());
        let mut sampler = Sampler::new(cursor, MonitorFixture, Time(0), Gesture::default());
        let results: Vec<_> = (0..13).map(|_| sampler.tick().unwrap()).collect();
        assert!(results[3].is_some());
        assert!(results[4..9].iter().all(Option::is_none));
        assert!(results[12].is_some());
        let points = [(0,0),(40,0),(0,0),(40,0), (0,0),(40,0),(0,0),(40,0)];
        let cursor = Cursor(points.into_iter().map(|(x,y)| Point { x,y }).collect());
        let mut explicit = Sampler::new(cursor, MonitorFixture, Time(0), Gesture::default());
        for _ in 0..3 { assert!(explicit.tick().unwrap().is_none()); }
        assert!(explicit.tick().unwrap().is_some());
        explicit.rearm();
        for _ in 0..3 { assert!(explicit.tick().unwrap().is_none()); }
        assert!(explicit.tick().unwrap().is_some());
        assert!(edge_should_show(false, false, false));
        assert!(!edge_should_show(true, false, false));
        assert!(!edge_should_show(false, true, false));
        assert!(!edge_should_show(false, false, true));
    }
    #[test]
    fn maps_all_shell_actions_without_executing_them() {
        assert_eq!(action(&ShellEvent::ToggleRequested), Action::Hotkey);
        assert_eq!(
            action(&ShellEvent::TrayCommandRequested(TrayCommand::ToggleWidget)),
            Action::Toggle
        );
        assert_eq!(action(&ShellEvent::DisplayChanged), Action::Display);
        assert_eq!(action(&ShellEvent::SystemThemeChanged), Action::Theme);
        assert_eq!(
            action(&ShellEvent::TrayCommandRequested(TrayCommand::Exit)),
            Action::Exit
        );
        assert_eq!(
            action(&ShellEvent::TrayCommandRequested(
                TrayCommand::ProviderSettings
            )),
            Action::SettingsUnavailable
        );
        assert_eq!(
            action(&ShellEvent::TrayCommandRequested(
                TrayCommand::ToggleRunAtStartup
            )),
            Action::StartupUnavailable
        );
        assert_eq!(action(&ShellEvent::TrayIconAdded), Action::Diagnostic);
    }
}
