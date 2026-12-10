//! Win32 widget placement and chrome helpers. No windows are created or shown
//! merely by importing this crate; the application owns its window and lifecycle.
//!
//! Geometry uses **physical** screen pixels and half-open rectangles. DPI is
//! dots per inch (96 = 100%). See README for WinUI integration and limitations.

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Size {
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Monitor {
    pub bounds: Rect,
    pub work: Rect,
    pub dpi: u32,
    pub is_primary: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GeometryError;
impl std::fmt::Display for GeometryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid or overflowing widget geometry")
    }
}
impl std::error::Error for GeometryError {}

/// Original widget minimum client size, expanded to measured XAML size and
/// scaled with ceiling, as in WidgetWindow.PlaceOnMonitor.
pub fn widget_client_size(
    provider_count: usize,
    measured_width_dip: f64,
    measured_height_dip: f64,
    dpi: u32,
) -> Result<Size, GeometryError> {
    if dpi == 0
        || !measured_width_dip.is_finite()
        || !measured_height_dip.is_finite()
        || measured_width_dip < 0.0
        || measured_height_dip < 0.0
    {
        return Err(GeometryError);
    }
    let width_dip = if provider_count == 0 {
        340.0
    } else {
        let count = u32::try_from(provider_count).map_err(|_| GeometryError)?;
        14.0 + f64::from(count) * 232.0 + f64::from(count - 1) * 9.0
    };
    fn dimension(dip: f64, dpi: u32) -> Result<i32, GeometryError> {
        let value = (dip * f64::from(dpi) / 96.0).ceil();
        if !(1.0..=f64::from(i32::MAX)).contains(&value) {
            return Err(GeometryError);
        }
        Ok(value as i32)
    }
    Ok(Size {
        width: dimension(width_dip.max(measured_width_dip), dpi)?,
        height: dimension(80.0_f64.max(measured_height_dip), dpi)?,
    })
}

/// Top-centers on the *monitor* (matching ScreenInfo.CenterX), starting at the
/// work area's top plus a DIP gap. Clamp the resulting outer rectangle to the
/// work area; an oversized axis is anchored at that area's start, not resized.
/// Unlike the original this explicitly clamps to the work area.
pub fn centered_top(
    monitor: Monitor,
    outer: Size,
    top_gap_dip: f64,
) -> Result<Rect, GeometryError> {
    let b = monitor.bounds;
    let w = monitor.work;
    if b.right <= b.left
        || b.bottom <= b.top
        || w.right <= w.left
        || w.bottom <= w.top
        || outer.width <= 0
        || outer.height <= 0
        || monitor.dpi == 0
        || !top_gap_dip.is_finite()
        || top_gap_dip < 0.0
    {
        return Err(GeometryError);
    }
    let gap = (top_gap_dip * f64::from(monitor.dpi) / 96.0).round_ties_even();
    if gap > f64::from(i32::MAX) {
        return Err(GeometryError);
    }
    let clamp_axis = |value: i64, start: i32, end: i32, size: i32| -> i64 {
        let start = i64::from(start);
        let max = (i64::from(end) - i64::from(size)).max(start);
        value.clamp(start, max)
    };
    let center = i64::from(b.left) + (i64::from(b.right) - i64::from(b.left)) / 2;
    let x = clamp_axis(
        center - i64::from(outer.width / 2),
        w.left,
        w.right,
        outer.width,
    );
    let y = clamp_axis(i64::from(w.top) + gap as i64, w.top, w.bottom, outer.height);
    Ok(Rect {
        left: i32::try_from(x).map_err(|_| GeometryError)?,
        top: i32::try_from(y).map_err(|_| GeometryError)?,
        right: i32::try_from(x + i64::from(outer.width)).map_err(|_| GeometryError)?,
        bottom: i32::try_from(y + i64::from(outer.height)).map_err(|_| GeometryError)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn monitor() -> Monitor {
        Monitor {
            bounds: Rect {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1080,
            },
            work: Rect {
                left: -1920,
                top: 40,
                right: -100,
                bottom: 1080,
            },
            dpi: 144,
            is_primary: false,
        }
    }
    #[test]
    fn original_dimensions_and_measured_expansion() {
        assert_eq!(
            widget_client_size(0, 0.0, 0.0, 96).unwrap(),
            Size {
                width: 340,
                height: 80
            }
        );
        assert_eq!(
            widget_client_size(4, 0.0, 0.0, 144).unwrap(),
            Size {
                width: 1454,
                height: 120
            }
        );
        assert_eq!(
            widget_client_size(1, 300.2, 90.1, 120).unwrap(),
            Size {
                width: 376,
                height: 113
            }
        );
    }
    #[test]
    fn negative_monitor_coordinates_and_workarea_clamping() {
        let m = monitor();
        assert_eq!(
            centered_top(
                m,
                Size {
                    width: 800,
                    height: 100
                },
                14.0
            )
            .unwrap(),
            Rect {
                left: -1360,
                top: 61,
                right: -560,
                bottom: 161
            }
        );
        assert_eq!(
            centered_top(
                m,
                Size {
                    width: 1900,
                    height: 2000
                },
                14.0
            )
            .unwrap(),
            Rect {
                left: -1920,
                top: 40,
                right: -20,
                bottom: 2040
            }
        );
    }
    #[test]
    fn clamp_honors_work_area_and_dotnet_even_rounding() {
        let m = Monitor {
            bounds: Rect {
                left: 0,
                top: 0,
                right: 1000,
                bottom: 600,
            },
            work: Rect {
                left: 300,
                top: 0,
                right: 1000,
                bottom: 590,
            },
            dpi: 120,
            is_primary: true,
        };
        assert_eq!(
            centered_top(
                m,
                Size {
                    width: 600,
                    height: 50
                },
                2.0
            )
            .unwrap(),
            Rect {
                left: 300,
                top: 2,
                right: 900,
                bottom: 52
            }
        );
    }
    #[test]
    fn invalid_and_overflowing_inputs_rejected() {
        assert!(widget_client_size(usize::MAX, 0.0, 0.0, 96).is_err());
        assert!(widget_client_size(0, f64::NAN, 0.0, 96).is_err());
        assert!(widget_client_size(0, 0.0, -1.0, 96).is_err());
        assert!(centered_top(
            monitor(),
            Size {
                width: 0,
                height: 2
            },
            14.0
        )
        .is_err());
        assert!(centered_top(
            monitor(),
            Size {
                width: 1,
                height: 2
            },
            f64::INFINITY
        )
        .is_err());
        assert!(centered_top(
            Monitor {
                bounds: Rect {
                    left: i32::MAX - 1,
                    right: i32::MAX,
                    top: 0,
                    bottom: 1
                },
                work: Rect {
                    left: i32::MAX - 1,
                    right: i32::MAX,
                    top: 0,
                    bottom: 1
                },
                dpi: 96,
                is_primary: false
            },
            Size {
                width: 100,
                height: 1
            },
            0.0
        )
        .is_err());
    }
}
