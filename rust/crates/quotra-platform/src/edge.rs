//! State machine ported from `Quotra.WinUI/Interop/EdgeWatcher.cs`.
//!
//! Coordinates and monitor bounds are physical pixels, matching the source.
//! The caller supplies monotonic milliseconds and the monitor under the cursor.

#[derive(Debug, Clone)]
pub struct EdgeWatcher {
    pub edge_band: f64,
    pub rearm_distance: f64,
    pub shake_distance: f64,
    pub shake_window_ms: i64,
    pub shake_slack: f64,
    pub shake_count: u32,
    armed: bool,
    direction: i8,
    anchor_x: f64,
    reversals: u32,
    stroke_at: Option<i64>,
}

impl Default for EdgeWatcher {
    fn default() -> Self {
        Self {
            edge_band: 6.0,
            rearm_distance: 48.0,
            shake_distance: 40.0,
            shake_window_ms: 1000,
            shake_slack: 22.0,
            shake_count: 2,
            armed: true,
            direction: 0,
            anchor_x: 0.0,
            reversals: 0,
            stroke_at: None,
        }
    }
}

impl EdgeWatcher {
    /// Returns true once per gesture, until the cursor leaves the rearm band.
    /// The timestamp must use a monotonic clock, not a wall clock.
    pub fn consider(&mut self, x: i32, y: i32, monitor_top: i32, now_ms: i64) -> bool {
        let offset_y = (i64::from(y) - i64::from(monitor_top)) as f64;
        if offset_y < -1.0 || offset_y > self.edge_band + self.shake_slack {
            self.reset_gesture();
            if offset_y > self.edge_band + self.rearm_distance {
                self.armed = true;
            }
            return false;
        }
        if !self.armed {
            return false;
        }
        let x = f64::from(x);
        if self.stroke_at.map_or(true, |last| now_ms.saturating_sub(last) > self.shake_window_ms) {
            self.reset_gesture();
            self.anchor_x = x;
            self.stroke_at = Some(now_ms);
            return false;
        }
        let dx = x - self.anchor_x;
        if self.direction == 0 {
            if dx.abs() >= self.shake_distance {
                self.direction = if dx > 0.0 { 1 } else { -1 };
                self.anchor_x = x;
                self.stroke_at = Some(now_ms);
            }
            return false;
        }
        let sign = if dx > 0.0 { 1 } else if dx < 0.0 { -1 } else { 0 };
        if sign == self.direction {
            self.anchor_x = x;
            self.stroke_at = Some(now_ms);
            return false;
        }
        if dx.abs() < self.shake_distance {
            return false;
        }
        self.direction = -self.direction;
        self.anchor_x = x;
        self.stroke_at = Some(now_ms);
        self.reversals += 1;
        if self.reversals >= self.shake_count {
            self.reset_gesture();
            self.armed = false;
            return true;
        }
        false
    }

    fn reset_gesture(&mut self) {
        self.direction = 0;
        self.reversals = 0;
        self.stroke_at = None;
    }

    pub fn rearm(&mut self) {
        self.armed = true;
        self.reset_gesture();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shake(w: &mut EdgeWatcher, start: i64, top: i32) -> bool {
        assert!(!w.consider(0, top, top, start));
        assert!(!w.consider(40, top, top, start + 100));
        assert!(!w.consider(0, top, top, start + 200));
        w.consider(40, top, top, start + 300)
    }

    #[test]
    fn needs_two_direction_reversals_and_rearms_only_after_leaving() {
        let mut w = EdgeWatcher::default();
        assert!(shake(&mut w, 0, 0));
        assert!(!shake(&mut w, 400, 0));
        // 54 pixels is the threshold, and the source requires strictly greater.
        assert!(!w.consider(0, 54, 0, 800));
        assert!(!shake(&mut w, 900, 0));
        assert!(!w.consider(0, 55, 0, 1300));
        assert!(shake(&mut w, 1400, 0));
    }

    #[test]
    fn timeout_resets_partial_gesture() {
        let mut w = EdgeWatcher::default();
        assert!(!w.consider(0, 0, 0, 0));
        assert!(!w.consider(40, 0, 0, 100));
        assert!(!w.consider(0, 0, 0, 1200));
        assert!(!w.consider(40, 0, 0, 1300));
        assert!(!w.consider(0, 0, 0, 1400));
        assert!(w.consider(40, 0, 0, 1500));
    }

    #[test]
    fn boundaries_and_nonprimary_monitor_top_are_supported() {
        let mut w = EdgeWatcher::default();
        assert!(shake(&mut w, 10, -900));
        w.rearm();
        assert!(!w.consider(0, -902, -900, 1000));
        assert!(!w.consider(40, -872, -900, 1100)); // inside slack boundary
        assert!(!w.consider(0, -871, -900, 1200)); // outside clears it
        assert!(!w.consider(40, -900, -900, 1300));
    }

    #[test]
    fn too_short_movements_do_not_count() {
        let mut w = EdgeWatcher::default();
        for (i, x) in [0, 39, 0, 39, 0, 39].into_iter().enumerate() {
            assert!(!w.consider(x, 0, 0, (i as i64) * 100));
        }
    }
}
