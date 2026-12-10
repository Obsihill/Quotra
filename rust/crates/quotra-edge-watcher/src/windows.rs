use crate::{CursorSource, Monitor, MonitorSource, Point, Rect};
use std::{io, mem::size_of};
use windows_sys::Win32::{
    Foundation::{POINT, RECT},
    Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST},
    UI::{
        HiDpi::{
            GetDpiForMonitor, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
        },
        WindowsAndMessaging::GetCursorPos,
    },
};

/// No windows, hooks, cursor changes, or process-wide DPI changes are made.
#[derive(Clone, Copy, Debug, Default)]
pub struct WindowsProbe;

// Win32 virtualization depends on the caller's thread context. Restore the
// previous context even if a query fails. All calls here are synchronous.
struct DpiGuard(DPI_AWARENESS_CONTEXT);
impl DpiGuard {
    fn enter() -> io::Result<Self> {
        let old =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if old.is_null() {
            Err(io::Error::last_os_error())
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

impl CursorSource for WindowsProbe {
    fn cursor(&mut self) -> io::Result<Point> {
        let _dpi = DpiGuard::enter()?;
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Point { x: pt.x, y: pt.y })
    }
}
impl MonitorSource for WindowsProbe {
    fn monitor_at(&mut self, point: Point) -> io::Result<Monitor> {
        let _dpi = DpiGuard::enter()?;
        let h = unsafe {
            MonitorFromPoint(
                POINT {
                    x: point.x,
                    y: point.y,
                },
                MONITOR_DEFAULTTONEAREST,
            )
        };
        if h.is_null() {
            return Err(io::Error::other("MonitorFromPoint returned no monitor"));
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(h, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // Mirrors ScreenInfo's best-effort GetDpiForMonitor / 96 fallback.
        let (mut x, mut y) = (0, 0);
        let dpi = if unsafe { GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut x, &mut y) } >= 0 && x > 0
        {
            x
        } else {
            96
        };
        Ok(Monitor {
            bounds: rect(info.rcMonitor),
            work: rect(info.rcWork),
            dpi,
            is_primary: info.dwFlags & 1 != 0,
        })
    }
}
