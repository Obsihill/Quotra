//! Pure popup timeout policy, using a monotonic clock supplied by the caller.
use std::time::Duration;

const ENTER_GRACE: Duration = Duration::from_secs(4);
const LEAVE_GRACE: Duration = Duration::from_millis(350);

#[derive(Default, Debug)]
pub struct PopupWatch {
    started: Option<Duration>,
    entered: bool,
    outside_since: Option<Duration>,
}
impl PopupWatch {
    pub fn start(&mut self, now: Duration) {
        *self = Self { started: Some(now), entered: false, outside_since: None };
    }
    pub fn stop(&mut self) { *self = Self::default(); }
    pub fn active(&self) -> bool { self.started.is_some() }
    /// Closing a menu resets the deadlines without erasing prior entry, and
    /// never starts a watch that was cancelled for safety.
    pub fn resume_after_menu(&mut self, now: Duration) {
        if self.started.is_some() {
            self.started = Some(now);
            self.outside_since = None;
        }
    }
    /// Caller stops this watch on pin, manual hide, failure or shutdown. A
    /// failed cursor probe does not advance the policy and is handled separately.
    pub fn tick(&mut self, now: Duration, inside: bool) -> bool {
        let Some(started) = self.started else { return false; };
        if inside {
            self.entered = true;
            self.outside_since = None;
            false
        } else if !self.entered {
            now.saturating_sub(started) >= ENTER_GRACE
        } else if let Some(since) = self.outside_since {
            now.saturating_sub(since) >= LEAVE_GRACE
        } else {
            self.outside_since = Some(now);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ms(n: u64) -> Duration { Duration::from_millis(n) }
    #[test]
    fn no_entry_waits_four_seconds_and_stop_cancels() {
        let mut p = PopupWatch::default();
        p.start(ms(100));
        assert!(!p.tick(ms(4099), false));
        assert!(p.tick(ms(4100), false));
        p.stop();
        assert!(!p.tick(ms(9999), false));
    }
    #[test]
    fn entry_then_leave_requires_continuous_grace_and_reentry_resets() {
        let mut p = PopupWatch::default(); p.start(ms(0));
        assert!(!p.tick(ms(100), true));
        assert!(!p.tick(ms(200), false));
        assert!(!p.tick(ms(549), false));
        assert!(!p.tick(ms(550), true));
        assert!(!p.tick(ms(600), false));
        assert!(p.tick(ms(950), false));
        p.start(ms(1000));
        assert!(!p.tick(ms(1001), false));
    }
}
