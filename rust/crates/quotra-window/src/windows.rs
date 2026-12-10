use crate::{centered_top, GeometryError, Monitor, Rect, Size};
use std::{ffi::c_void, fmt, marker::PhantomData, ptr::null_mut, rc::Rc};
use windows_sys::Win32::Foundation::{GetLastError, SetLastError, HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetAwarenessFromDpiAwarenessContext, GetDpiForWindow,
    GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DPI_AWARENESS_PER_MONITOR_AWARE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowError {
    Win32 { operation: &'static str, code: u32 },
    HResult { operation: &'static str, code: i32 },
    InvalidWindow(&'static str),
    Geometry,
}
impl fmt::Display for WindowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Win32 { operation, code } => write!(f, "{operation} failed (Win32 error {code})"),
            Self::HResult { operation, code } => {
                write!(f, "{operation} failed (HRESULT {:#x})", *code as u32)
            }
            Self::InvalidWindow(reason) => write!(f, "invalid widget window: {reason}"),
            Self::Geometry => f.write_str("invalid or overflowing widget geometry"),
        }
    }
}
impl std::error::Error for WindowError {}
impl From<GeometryError> for WindowError {
    fn from(_: GeometryError) -> Self {
        Self::Geometry
    }
}
fn error(operation: &'static str) -> WindowError {
    WindowError::Win32 {
        operation,
        code: unsafe { GetLastError() },
    }
}
fn clear_error() {
    unsafe { SetLastError(0) }
}

// Monitor APIs and SetWindowPos see physical pixels only in a per-monitor DPI
// context. Temporarily change the calling thread, and always restore it.
struct DpiGuard(DPI_AWARENESS_CONTEXT);
impl DpiGuard {
    fn enter() -> Result<Self, WindowError> {
        clear_error();
        let old =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if old.is_null() {
            Err(error("SetThreadDpiAwarenessContext"))
        } else {
            Ok(Self(old))
        }
    }
}
impl Drop for DpiGuard {
    fn drop(&mut self) {
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}
fn rect(r: RECT) -> Rect {
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

/// Retrieve the nearest monitor to a physical point. A tiny top-level per-monitor
/// aware STATIC window is created hidden and destroyed immediately to query that
/// monitor's effective DPI with GetDpiForWindow (never steals focus).
pub fn monitor_from_point(x: i32, y: i32) -> Result<Monitor, WindowError> {
    let _dpi = DpiGuard::enter()?;
    let handle = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
    if handle.is_null() {
        return Err(error("MonitorFromPoint"));
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    clear_error();
    if unsafe { GetMonitorInfoW(handle, &mut info) } == 0 {
        return Err(error("GetMonitorInfoW"));
    }
    let b = rect(info.rcMonitor);
    if b.right <= b.left || b.bottom <= b.top {
        return Err(WindowError::Geometry);
    }
    let center_x = i32::try_from(i64::from(b.left) + (i64::from(b.right) - i64::from(b.left)) / 2)
        .map_err(|_| WindowError::Geometry)?;
    let center_y = i32::try_from(i64::from(b.top) + (i64::from(b.bottom) - i64::from(b.top)) / 2)
        .map_err(|_| WindowError::Geometry)?;
    // STATIC is predefined; WS_VISIBLE is deliberately absent.
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    clear_error();
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            center_x,
            center_y,
            1,
            1,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
        )
    };
    if hwnd.is_null() {
        return Err(error("CreateWindowExW (DPI probe)"));
    }
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let result = if dpi == 0 {
        Err(error("GetDpiForWindow"))
    } else {
        Ok(Monitor {
            bounds: b,
            work: rect(info.rcWork),
            dpi,
            is_primary: info.dwFlags & 1 != 0,
        })
    };
    if unsafe { DestroyWindow(hwnd) } == 0 {
        return Err(error("DestroyWindow (DPI probe)"));
    }
    result
}
/// Primary display, matching the original's MonitorFromPoint(0, 0).
pub fn primary_monitor() -> Result<Monitor, WindowError> {
    monitor_from_point(0, 0)
}
/// Monitor nearest the current cursor, in physical coordinates.
pub fn cursor_monitor() -> Result<Monitor, WindowError> {
    let _dpi = DpiGuard::enter()?;
    let mut p = POINT::default();
    clear_error();
    if unsafe { GetCursorPos(&mut p) } == 0 {
        return Err(error("GetCursorPos"));
    }
    monitor_from_point(p.x, p.y)
}

/// Borrowed, thread-affine HWND. Does not own, create, destroy or show it.
pub struct WidgetWindow {
    hwnd: HWND,
    _thread_affinity: PhantomData<Rc<()>>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Placement {
    pub requested_client: Size,
    pub actual_client: Size,
    pub actual_outer: Rect,
}
impl WidgetWindow {
    /// # Safety
    /// `hwnd` must remain a live, valid, top-level window owned by the current
    /// thread for this object's whole lifetime, including reentrant callbacks.
    /// The caller must destroy it only after dropping this borrowed wrapper.
    pub unsafe fn from_raw(hwnd: HWND) -> Result<Self, WindowError> {
        if hwnd.is_null() || IsWindow(hwnd) == 0 {
            return Err(WindowError::InvalidWindow("not a live HWND"));
        }
        if GetWindowThreadProcessId(hwnd, null_mut()) != GetCurrentThreadId() {
            return Err(WindowError::InvalidWindow(
                "must be used on the HWND's owning thread",
            ));
        }
        if get_long(hwnd, GWL_STYLE)? as u32 & WS_CHILD != 0 {
            return Err(WindowError::InvalidWindow("must be top-level"));
        }
        if GetAwarenessFromDpiAwarenessContext(GetWindowDpiAwarenessContext(hwnd))
            != DPI_AWARENESS_PER_MONITOR_AWARE
        {
            return Err(WindowError::InvalidWindow("must be per-monitor DPI aware"));
        }
        Ok(Self {
            hwnd,
            _thread_affinity: PhantomData,
        })
    }
    fn check(&self) -> Result<(), WindowError> {
        if unsafe { IsWindow(self.hwnd) } == 0 {
            Err(WindowError::InvalidWindow("HWND was destroyed"))
        } else if unsafe { GetWindowThreadProcessId(self.hwnd, null_mut()) != GetCurrentThreadId() }
        {
            Err(WindowError::InvalidWindow("wrong thread"))
        } else {
            Ok(())
        }
    }
    /// Hide title/border/resize buttons and set NOACTIVATE + TOOLWINDOW. Remove
    /// APPWINDOW and TRANSPARENT. This changes Win32 styles, not WinUI's presenter.
    /// Changes can be partial if any subsequent Win32 call fails.
    pub fn configure_chrome(&self, topmost: bool) -> Result<(), WindowError> {
        self.check()?;
        let style = get_long(self.hwnd, GWL_STYLE)? as u32;
        let ex = get_long(self.hwnd, GWL_EXSTYLE)? as u32;
        set_long(
            self.hwnd,
            GWL_STYLE,
            (style & !(WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX)) as isize,
        )?;
        set_long(
            self.hwnd,
            GWL_EXSTYLE,
            ((ex | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW) & !(WS_EX_APPWINDOW | WS_EX_TRANSPARENT))
                as isize,
        )?;
        clear_error();
        if unsafe {
            SetWindowPos(
                self.hwnd,
                null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED
                    | SWP_NOACTIVATE
                    | SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOZORDER
                    | SWP_NOOWNERZORDER,
            )
        } == 0
        {
            return Err(error("SetWindowPos(SWP_FRAMECHANGED)"));
        }
        self.set_topmost(topmost)
    }
    /// Apply the original optional DWM rounded corner preference. Returns the
    /// actual HRESULT (e.g. unsupported Windows versions); does not hide failure.
    pub fn round_corners(&self) -> Result<(), WindowError> {
        self.check()?;
        let preference = DWMWCP_ROUND;
        let hr = unsafe {
            DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&preference as *const i32).cast::<c_void>(),
                std::mem::size_of_val(&preference) as u32,
            )
        };
        if hr < 0 {
            Err(WindowError::HResult {
                operation: "DwmSetWindowAttribute",
                code: hr,
            })
        } else {
            Ok(())
        }
    }
    /// Put the window in or out of the topmost band, without activation or
    /// altering its bounds. Explicit NOTOPMOST also fixes the original's off case.
    pub fn set_topmost(&self, enabled: bool) -> Result<(), WindowError> {
        self.check()?;
        clear_error();
        let after = if enabled {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        if unsafe {
            SetWindowPos(
                self.hwnd,
                after,
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER,
            )
        } == 0
        {
            Err(error("SetWindowPos(topmost)"))
        } else {
            Ok(())
        }
    }
    pub fn is_visible(&self) -> Result<bool, WindowError> {
        self.check()?;
        Ok(unsafe { IsWindowVisible(self.hwnd) != 0 })
    }
    pub fn hide(&self) -> Result<(), WindowError> {
        self.check()?;
        unsafe {
            ShowWindow(self.hwnd, SW_HIDE);
        }
        if self.is_visible()? {
            Err(WindowError::InvalidWindow(
                "window remained visible after SW_HIDE",
            ))
        } else {
            Ok(())
        }
    }
    /// Explicitly shows the window without activating it. Caller controls when
    /// to invoke this; configure_chrome provides persistent WS_EX_NOACTIVATE.
    pub fn show_no_activate(&self, topmost: bool) -> Result<(), WindowError> {
        self.check()?;
        self.set_topmost(topmost)?;
        unsafe {
            ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
        if self.is_visible()? {
            Ok(())
        } else {
            Err(WindowError::InvalidWindow(
                "window remained hidden after SW_SHOWNOACTIVATE",
            ))
        }
    }
    /// Place a desired client area in physical pixels. Outer frame is calculated
    /// at the destination DPI, then centered and clamped without activation.
    /// WM_DPICHANGED/app code can alter the result; inspect the returned actuals.
    pub fn place(
        &self,
        monitor: Monitor,
        client: Size,
        top_gap_dip: f64,
    ) -> Result<Placement, WindowError> {
        self.check()?;
        if client.width <= 0 || client.height <= 0 || monitor.dpi == 0 {
            return Err(WindowError::Geometry);
        }
        let _dpi = DpiGuard::enter()?;
        let style = get_long(self.hwnd, GWL_STYLE)? as u32;
        let ex = get_long(self.hwnd, GWL_EXSTYLE)? as u32;
        let mut outer = RECT {
            left: 0,
            top: 0,
            right: client.width,
            bottom: client.height,
        };
        let menu = unsafe { !GetMenu(self.hwnd).is_null() };
        clear_error();
        if unsafe { AdjustWindowRectExForDpi(&mut outer, style, menu as i32, ex, monitor.dpi) } == 0
        {
            return Err(error("AdjustWindowRectExForDpi"));
        }
        let width = outer
            .right
            .checked_sub(outer.left)
            .ok_or(WindowError::Geometry)?;
        let height = outer
            .bottom
            .checked_sub(outer.top)
            .ok_or(WindowError::Geometry)?;
        let target = centered_top(monitor, Size { width, height }, top_gap_dip)?;
        clear_error();
        if unsafe {
            SetWindowPos(
                self.hwnd,
                null_mut(),
                target.left,
                target.top,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
            )
        } == 0
        {
            return Err(error("SetWindowPos(place)"));
        }
        let mut actual_outer = RECT::default();
        let mut actual_client = RECT::default();
        clear_error();
        if unsafe { GetWindowRect(self.hwnd, &mut actual_outer) } == 0 {
            return Err(error("GetWindowRect"));
        }
        if unsafe { GetClientRect(self.hwnd, &mut actual_client) } == 0 {
            return Err(error("GetClientRect"));
        }
        let width = actual_client
            .right
            .checked_sub(actual_client.left)
            .ok_or(WindowError::Geometry)?;
        let height = actual_client
            .bottom
            .checked_sub(actual_client.top)
            .ok_or(WindowError::Geometry)?;
        Ok(Placement {
            requested_client: client,
            actual_client: Size { width, height },
            actual_outer: rect(actual_outer),
        })
    }
}
fn get_long(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX) -> Result<isize, WindowError> {
    clear_error();
    let result = unsafe { GetWindowLongPtrW(hwnd, index) } as isize;
    if result == 0 && unsafe { GetLastError() } != 0 {
        Err(error("GetWindowLongPtrW"))
    } else {
        Ok(result)
    }
}
fn set_long(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX, value: isize) -> Result<(), WindowError> {
    clear_error();
    let result = unsafe { SetWindowLongPtrW(hwnd, index, value as _) };
    if result == 0 && unsafe { GetLastError() } != 0 {
        Err(error("SetWindowLongPtrW"))
    } else {
        Ok(())
    }
}
