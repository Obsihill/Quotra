//! Bounded inline settings panel lifecycle, independent of native UI.
use std::time::Duration;
use crate::popup::PopupWatch;

pub const MAX_OPEN: Duration = Duration::from_secs(15);

#[derive(Default)]
pub struct MenuState { opened: Option<Duration>, faulted: bool }
impl MenuState {
    pub fn is_open(&self) -> bool { self.opened.is_some() }
    pub fn expired(&self, now: Duration) -> bool {
        self.opened.is_some_and(|at| now.saturating_sub(at) >= MAX_OPEN)
    }
    pub fn open(&mut self, now: Duration, watch: &mut PopupWatch, set: impl FnOnce(bool) -> bool) -> bool {
        if self.faulted || self.is_open() { return false; }
        if !set(true) { self.fail(watch); return false; }
        self.opened = Some(now);
        true
    }
    pub fn close(&mut self, now: Duration, watch: &mut PopupWatch, set: impl FnOnce(bool) -> bool) -> bool {
        if !self.is_open() { return !self.faulted; }
        self.opened = None;
        if !set(false) { self.fail(watch); return false; }
        watch.resume_after_menu(now);
        true
    }
    /// Hide/stop cancel the watch first; no future close may restart it.
    pub fn cancel(&mut self, watch: &mut PopupWatch, set: impl FnOnce(bool) -> bool) -> bool {
        watch.stop();
        let was_open = self.opened.take().is_some();
        if was_open && !set(false) { self.fail(watch); return false; }
        !self.faulted
    }
    fn fail(&mut self, watch: &mut PopupWatch) {
        self.opened = None;
        self.faulted = true;
        watch.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ms(n: u64) -> Duration { Duration::from_millis(n) }
    #[test]
    fn pause_close_preserves_entry_and_never_restarts_cancelled_watch() {
        let mut w = PopupWatch::default(); let mut m = MenuState::default();
        w.start(ms(0)); assert!(m.open(ms(50), &mut w, |_| true));
        assert!(m.close(ms(5000), &mut w, |_| true));
        assert!(!w.tick(ms(8999), false)); assert!(w.tick(ms(9000), false));
        w.start(ms(0)); assert!(!w.tick(ms(10), true)); assert!(!w.tick(ms(20), false));
        assert!(m.open(ms(30), &mut w, |_| true)); assert!(m.close(ms(10000), &mut w, |_| true));
        assert!(!w.tick(ms(10001), false)); assert!(!w.tick(ms(10350), false)); assert!(w.tick(ms(10351), false));
        assert!(m.open(ms(11000), &mut w, |_| true)); w.stop();
        assert!(m.close(ms(12000), &mut w, |_| true)); assert!(!w.active());
        // Hide invalidates the old open before a new popup starts. A late
        // close with no open panel cannot reset the new popup's deadline.
        w.start(ms(13000)); assert!(m.open(ms(13010), &mut w, |_| true));
        assert!(m.cancel(&mut w, |_| true));
        w.start(ms(14000)); assert!(m.close(ms(17000), &mut w, |_| panic!("closed panel touched")));
        assert!(w.tick(ms(18000), false));
    }
    #[test]
    fn expiration_cancel_and_failure_are_fail_closed() {
        let mut w = PopupWatch::default(); let mut m = MenuState::default(); w.start(ms(0));
        assert!(m.open(ms(100), &mut w, |_| true));
        assert!(!m.expired(ms(15099))); assert!(m.expired(ms(15100)));
        assert!(m.cancel(&mut w, |_| true)); assert!(!m.is_open() && !w.active());
        assert!(m.open(ms(20000), &mut w, |_| true)); w.start(ms(20000));
        assert!(!m.close(ms(20001), &mut w, |_| false));
        assert!(!m.is_open() && !w.active()); assert!(!m.open(ms(20002), &mut w, |_| true));
        let mut n = MenuState::default(); w.start(ms(0));
        assert!(!n.open(ms(1), &mut w, |_| false)); assert!(!w.active());
        assert!(!n.open(ms(2), &mut w, |_| true));
    }
}
