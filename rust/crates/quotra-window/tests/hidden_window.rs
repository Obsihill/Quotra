#![cfg(windows)]
//! Desktop-independent in the sense that every synthetic window is hidden for
//! its entire lifetime: no ShowWindow(SW_SHOW*) and no user window mutation.
use quotra_window::{
    centered_top, cursor_monitor, monitor_from_point, primary_monitor, widget_client_size, Size,
    WidgetWindow,
};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, GetDpiForWindow, GetThreadDpiAwarenessContext,
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    DPI_AWARENESS_CONTEXT_UNAWARE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

struct Hidden(HWND);
impl Hidden {
    fn new() -> Self {
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW | WS_EX_TRANSPARENT,
                class.as_ptr(),
                class.as_ptr(),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                320,
                200,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        assert!(!hwnd.is_null(), "CreateWindowExW failed: {}", unsafe {
            windows_sys::Win32::Foundation::GetLastError()
        });
        assert_eq!(unsafe { IsWindowVisible(hwnd) }, 0);
        Self(hwnd)
    }
    fn style(&self, index: WINDOW_LONG_PTR_INDEX) -> u32 {
        unsafe { GetWindowLongPtrW(self.0, index) as u32 }
    }
}
impl Drop for Hidden {
    fn drop(&mut self) {
        assert_ne!(unsafe { DestroyWindow(self.0) }, 0);
    }
}
struct Restore(windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT);
impl Drop for Restore {
    fn drop(&mut self) {
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}

#[test]
fn hidden_window_chrome_placement_and_visibility() {
    let old = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    assert!(!old.is_null());
    let _restore = Restore(old);
    let hidden = Hidden::new();
    let widget = unsafe { WidgetWindow::from_raw(hidden.0) }.unwrap();
    let before_context = unsafe { GetThreadDpiAwarenessContext() };
    let monitor = primary_monitor().unwrap();
    assert_ne!(
        unsafe { AreDpiAwarenessContextsEqual(before_context, GetThreadDpiAwarenessContext()) },
        0
    );
    assert!(monitor.is_primary);
    assert!(monitor.dpi > 0);
    assert_eq!(
        monitor_from_point(monitor.bounds.left, monitor.bounds.top).unwrap(),
        monitor
    );
    assert!(cursor_monitor().unwrap().dpi > 0);
    assert!(!widget.is_visible().unwrap());
    widget.configure_chrome(false).unwrap();
    let style = hidden.style(GWL_STYLE);
    let ex = hidden.style(GWL_EXSTYLE);
    assert_eq!(
        style & (WS_CAPTION | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX),
        0
    );
    assert_eq!(
        ex & (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW),
        WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW
    );
    assert_eq!(
        ex & (WS_EX_APPWINDOW | WS_EX_TRANSPARENT | WS_EX_TOPMOST),
        0
    );
    assert!(!widget.is_visible().unwrap());
    let size = widget_client_size(2, 0.0, 0.0, monitor.dpi).unwrap();
    let actual = widget.place(monitor, size, 14.0).unwrap();
    assert_eq!(actual.requested_client, size);
    assert_eq!(actual.actual_client, size);
    assert_eq!(unsafe { GetDpiForWindow(hidden.0) }, monitor.dpi);
    assert_eq!(
        actual.actual_outer,
        centered_top(
            monitor,
            Size {
                width: actual.actual_outer.right - actual.actual_outer.left,
                height: actual.actual_outer.bottom - actual.actual_outer.top
            },
            14.0
        )
        .unwrap()
    );
    assert!(!widget.is_visible().unwrap());
    widget.set_topmost(true).unwrap();
    assert_ne!(hidden.style(GWL_EXSTYLE) & WS_EX_TOPMOST, 0);
    assert!(!widget.is_visible().unwrap());
    widget.set_topmost(false).unwrap();
    assert_eq!(hidden.style(GWL_EXSTYLE) & WS_EX_TOPMOST, 0);
    widget.hide().unwrap();
    widget.hide().unwrap();
    assert!(!widget.is_visible().unwrap());
    // This is optional on unsupported systems, but on success it executes the
    // actual DWM attribute. The HRESULT is retained and printed on failure.
    if let Err(e) = widget.round_corners() {
        eprintln!("DWM rounded corner unavailable: {e}");
    }
    assert!(!widget.is_visible().unwrap());
}

#[test]
fn rejects_null_and_non_per_monitor_window() {
    assert!(unsafe { WidgetWindow::from_raw(null_mut()) }.is_err());
    let old = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_UNAWARE) };
    assert!(!old.is_null());
    let _restore = Restore(old);
    let unaware_context = unsafe { GetThreadDpiAwarenessContext() };
    assert!(primary_monitor().unwrap().dpi > 0);
    assert_ne!(
        unsafe { AreDpiAwarenessContextsEqual(unaware_context, GetThreadDpiAwarenessContext()) },
        0
    );
    let hidden = Hidden::new();
    assert!(unsafe { WidgetWindow::from_raw(hidden.0) }.is_err());
    assert_eq!(unsafe { IsWindowVisible(hidden.0) }, 0);
}
