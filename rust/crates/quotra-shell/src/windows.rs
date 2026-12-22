use crate::{RegistrationStatus, ShellEvent, TrayCommand, Win32Failure};
use std::cell::{Cell, RefCell};
use std::ffi::{c_void, OsStr};
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::{mpsc, OnceLock};
use windows_sys::Win32::Foundation::{
    GetLastError, SetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, VK_F9,
};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const HOTKEY_ID: i32 = 1;
const TRAY_ID: u32 = 1;
const TRAY_CALLBACK: u32 = WM_APP + 1;
const CLASS: &[u16] = &[
    81, 117, 111, 116, 114, 97, 46, 83, 121, 115, 116, 101, 109, 77, 101, 115, 115, 97, 103, 101,
    115, 46, 82, 117, 115, 116, 46, 49, 0,
];
const TITLE: &[u16] = &[
    81, 117, 111, 116, 114, 97, 46, 83, 121, 115, 116, 101, 109, 77, 101, 115, 115, 97, 103, 101,
    115, 0,
];
const TASKBAR_CREATED: &[u16] = &[
    84, 97, 115, 107, 98, 97, 114, 67, 114, 101, 97, 116, 101, 100, 0,
];

fn wide(value: &OsStr) -> Result<Vec<u16>, Win32Failure> {
    let mut out: Vec<u16> = value.encode_wide().collect();
    if out.contains(&0) {
        return Err(Win32Failure {
            operation: "icon path contains NUL",
            code: None,
        });
    }
    out.push(0);
    Ok(out)
}
fn text(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}
fn last_error(operation: &'static str) -> Win32Failure {
    let code = unsafe { GetLastError() };
    Win32Failure {
        operation,
        code: (code != 0).then_some(code),
    }
}
fn clear_error() {
    unsafe { SetLastError(0) }
}

/// Configuration. `new` mirrors the original application's hotkey and tray.
#[derive(Clone, Debug)]
pub struct ShellOptions {
    /// Icon loaded from disk using LR_LOADFROMFILE. None disables the tray.
    pub icon_path: Option<PathBuf>,
    pub register_hotkey: bool,
    /// Initial check state; the shell does not modify the startup setting.
    pub run_at_startup: bool,
}
impl ShellOptions {
    pub fn new(icon_path: impl Into<PathBuf>) -> Self {
        Self {
            icon_path: Some(icon_path.into()),
            register_hotkey: true,
            run_at_startup: false,
        }
    }
    /// Hidden message window only: no global hotkey and no notification icon.
    pub fn window_only() -> Self {
        Self {
            icon_path: None,
            register_hotkey: false,
            run_at_startup: false,
        }
    }
}

struct State {
    hwnd: Cell<HWND>,
    alive: Cell<bool>,
    sender: mpsc::Sender<ShellEvent>,
    startup: Cell<bool>,
    startup_reader: Cell<Option<fn() -> Option<bool>>>,
    hotkey: RefCell<RegistrationStatus>,
    tray: RefCell<RegistrationStatus>,
    tray_added: Cell<bool>,
    icon: Cell<HICON>,
    icon_path: Option<Vec<u16>>,
    taskbar_created: u32,
}
impl State {
    fn event(&self, e: ShellEvent) {
        let _ = self.sender.send(e);
    }

    fn notify_data(&self, hwnd: HWND) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ID,
            ..Default::default()
        }
    }

    fn add_tray(&self, hwnd: HWND) {
        if !self.alive.get() || self.tray_added.get() {
            return;
        }
        let Some(path) = &self.icon_path else {
            return;
        };
        if self.icon.get().is_null() {
            clear_error();
            let icon =
                unsafe { LoadImageW(null_mut(), path.as_ptr(), IMAGE_ICON, 0, 0, LR_LOADFROMFILE) };
            if icon.is_null() {
                self.tray_failure(last_error("LoadImageW"));
                return;
            }
            self.icon.set(icon);
        }
        let mut data = self.notify_data(hwnd);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = TRAY_CALLBACK;
        data.hIcon = self.icon.get();
        // NOTIFYICONDATAW is packed on x86; avoid creating an unaligned reference.
        let tip = text("Quotra · 사용량 위젯");
        for (i, unit) in tip.into_iter().enumerate() {
            unsafe {
                std::ptr::addr_of_mut!(data.szTip)
                    .cast::<u16>()
                    .add(i)
                    .write_unaligned(unit)
            };
        }
        clear_error();
        if unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0 {
            self.tray_added.set(true);
            *self.tray.borrow_mut() = RegistrationStatus::Active;
            self.event(ShellEvent::TrayIconAdded);
        } else {
            self.tray_failure(last_error("Shell_NotifyIconW(NIM_ADD)"));
        }
    }
    fn tray_failure(&self, failure: Win32Failure) {
        *self.tray.borrow_mut() = RegistrationStatus::Failed(failure.clone());
        self.event(ShellEvent::TrayIconFailed(failure));
    }
    fn cleanup(&self, hwnd: HWND) {
        // Set flags before calling Win32: window destruction can be reentrant.
        if !self.alive.replace(false) {
            return;
        }
        let was_hotkey = matches!(*self.hotkey.borrow(), RegistrationStatus::Active);
        if was_hotkey {
            unsafe {
                UnregisterHotKey(hwnd, HOTKEY_ID);
            }
        }
        if self.tray_added.replace(false) {
            let data = self.notify_data(hwnd);
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &data);
            }
        }
        let icon = self.icon.replace(null_mut());
        if !icon.is_null() {
            unsafe {
                DestroyIcon(icon);
            }
        }
    }
}

/// Owns the hidden, top-level tool window and its registrations.
///
/// Keep and drop it on its creating thread; the thread must pump Windows messages.
/// The `Receiver` returned by `start` can be moved to a worker that dispatches
/// events to the UI thread. The borrowed HWND must not be destroyed externally.
pub struct SystemMessageSink {
    state: Rc<State>,
    _thread_affinity: PhantomData<Rc<()>>,
}
impl SystemMessageSink {
    /// Window creation failures are fatal. A hotkey or icon failure is nonfatal
    /// (matching the original); inspect the status and/or icon failure event.
    pub fn start(
        options: ShellOptions,
    ) -> Result<(Self, mpsc::Receiver<ShellEvent>), Win32Failure> {
        let path = options
            .icon_path
            .as_deref()
            .map(|p| wide(p.as_os_str()))
            .transpose()?;
        register_class()?;
        clear_error();
        let taskbar_created = unsafe { RegisterWindowMessageW(TASKBAR_CREATED.as_ptr()) };
        if taskbar_created == 0 {
            return Err(last_error("RegisterWindowMessageW"));
        }
        let (sender, receiver) = mpsc::channel();
        let state = Rc::new(State {
            hwnd: Cell::new(null_mut()),
            alive: Cell::new(true),
            sender,
            startup: Cell::new(options.run_at_startup),
            startup_reader: Cell::new(None),
            hotkey: RefCell::new(RegistrationStatus::Disabled),
            tray: RefCell::new(RegistrationStatus::Disabled),
            tray_added: Cell::new(false),
            icon: Cell::new(null_mut()),
            icon_path: path,
            taskbar_created,
        });
        let instance = unsafe { GetModuleHandleW(null()) };
        if instance.is_null() {
            return Err(last_error("GetModuleHandleW"));
        }
        clear_error();
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                CLASS.as_ptr(),
                TITLE.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                Rc::as_ptr(&state) as *const c_void,
            )
        };
        if hwnd.is_null() {
            return Err(last_error("CreateWindowExW"));
        }
        let sink = Self {
            state,
            _thread_affinity: PhantomData,
        };
        if options.register_hotkey {
            clear_error();
            let status =
                if unsafe { RegisterHotKey(hwnd, HOTKEY_ID, MOD_CONTROL | MOD_ALT, VK_F9 as u32) }
                    != 0
                {
                    RegistrationStatus::Active
                } else {
                    RegistrationStatus::Failed(last_error("RegisterHotKey"))
                };
            *sink.state.hotkey.borrow_mut() = status;
        }
        sink.state.add_tray(hwnd);
        Ok((sink, receiver))
    }
    pub fn hotkey_status(&self) -> RegistrationStatus {
        self.state.hotkey.borrow().clone()
    }
    pub fn tray_status(&self) -> RegistrationStatus {
        self.state.tray.borrow().clone()
    }
    pub fn set_startup_reader(&self, read: fn() -> Option<bool>) {
        self.state.startup_reader.set(Some(read));
    }

    pub fn set_run_at_startup_enabled(&self, enabled: bool) {
        self.state.startup.set(enabled);
    }
    pub fn run_at_startup_enabled(&self) -> bool {
        self.state.startup.get()
    }
    /// Non-owning native HWND, valid only while the sink is alive.
    pub fn hwnd(&self) -> isize {
        self.state.hwnd.get() as isize
    }
}
impl Drop for SystemMessageSink {
    fn drop(&mut self) {
        let hwnd = self.state.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        self.state.cleanup(hwnd);
        unsafe {
            DestroyWindow(hwnd);
        }
    }
}

fn register_class() -> Result<(), Win32Failure> {
    static CLASS_RESULT: OnceLock<Result<(), Win32Failure>> = OnceLock::new();
    CLASS_RESULT
        .get_or_init(|| {
            clear_error();
            let instance = unsafe { GetModuleHandleW(null()) };
            if instance.is_null() {
                return Err(last_error("GetModuleHandleW"));
            }
            let class = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: instance,
                lpszClassName: CLASS.as_ptr(),
                ..Default::default()
            };
            clear_error();
            if unsafe { RegisterClassW(&class) } == 0 {
                Err(last_error("RegisterClassW"))
            } else {
                Ok(())
            }
        })
        .clone()
}

// The HWND owns one Rc strong reference stored in GWLP_USERDATA. Every message
// takes another reference, so nested modal menu dispatch and destruction cannot
// free state beneath an active window procedure.
unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Never unwind across the Windows ABI. No user code is called here.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        dispatch(hwnd, msg, wparam, lparam)
    })) {
        Ok(result) => result,
        Err(_) if msg == WM_NCCREATE => 0,
        Err(_) => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
unsafe fn dispatch(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let create = &*(lparam as *const CREATESTRUCTW);
        let ptr = create.lpCreateParams as *const State;
        if ptr.is_null() {
            return 0;
        }
        Rc::increment_strong_count(ptr);
        clear_error();
        let old = SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        if old == 0 && GetLastError() != 0 {
            drop(Rc::from_raw(ptr));
            return 0;
        }
        (*ptr).hwnd.set(hwnd);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    Rc::increment_strong_count(ptr);
    let state = Rc::from_raw(ptr);
    if msg == WM_NCDESTROY {
        state.cleanup(hwnd);
        state.hwnd.set(null_mut());
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Rc::from_raw(ptr)); // release the window's reference
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    if !state.alive.get() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    match msg {
        WM_HOTKEY => {
            state.event(ShellEvent::ToggleRequested);
            0
        }
        WM_SETTINGCHANGE => {
            state.event(ShellEvent::SystemThemeChanged);
            0
        }
        WM_DISPLAYCHANGE => {
            state.event(ShellEvent::DisplayChanged);
            0
        }
        m if m == state.taskbar_created => {
            state.tray_added.set(false);
            state.add_tray(hwnd);
            0
        }
        TRAY_CALLBACK => {
            match lparam as u32 {
                WM_LBUTTONUP => {
                    state.event(ShellEvent::TrayCommandRequested(TrayCommand::ToggleWidget))
                }
                WM_RBUTTONUP => show_tray_menu(&state, hwnd),
                _ => {}
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

struct Menu(HMENU);
impl Drop for Menu {
    fn drop(&mut self) {
        unsafe {
            DestroyMenu(self.0);
        }
    }
}
fn build_menu(startup: bool) -> Option<Menu> {
    let handle = unsafe { CreatePopupMenu() };
    if handle.is_null() {
        return None;
    }
    let menu = Menu(handle);
    let items = [
        (
            MF_STRING,
            TrayCommand::ToggleWidget as usize,
            Some("위젯 표시 / 숨기기"),
        ),
        (
            MF_STRING | if startup { MF_CHECKED } else { 0 },
            TrayCommand::ToggleRunAtStartup as usize,
            Some("Windows 로그인 시 실행"),
        ),
        (MF_STRING, TrayCommand::ClaudeStatus as usize, Some("Claude 연결 상태")),
        (MF_SEPARATOR, 0, None),
        (MF_STRING, TrayCommand::Exit as usize, Some("종료")),
    ];
    for (flags, id, label) in items {
        let label = label.map(text);
        if unsafe {
            AppendMenuW(
                handle,
                flags,
                id,
                label.as_ref().map_or(null(), |v| v.as_ptr()),
            )
        } == 0
        {
            return None;
        }
    }
    Some(menu)
}
#[cfg(test)]
mod tests;

fn show_tray_menu(state: &State, hwnd: HWND) {
    if let Some(enabled) = state.startup_reader.get().and_then(|read| read()) {
        state.startup.set(enabled);
    }
    let Some(menu) = build_menu(state.startup.get()) else {
        return;
    };
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) } == 0 {
        return;
    }
    unsafe {
        SetForegroundWindow(hwnd);
    }
    let selected = unsafe {
        TrackPopupMenuEx(
            menu.0,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            hwnd,
            null(),
        )
    };
    if state.alive.get() {
        unsafe {
            PostMessageW(hwnd, WM_NULL, 0, 0);
        }
        if let Ok(command) = TrayCommand::try_from(selected as u32) {
            state.event(ShellEvent::TrayCommandRequested(command));
        }
    }
}
