//! Widget-owned edge polling: invalidate queued triggers at the sampling boundary.
use quotra_edge_watcher::{Clock, CursorSource, Gesture, MonitorSource, MonotonicClock, Sampler, Trigger, WindowsProbe};
use std::{io, sync::{atomic::{AtomicU64, Ordering}, mpsc, Arc}, thread, time::Duration};

// Even values identify healthy generations; odd values identify failures.
// Generations never wrap: exhaustion permanently fails closed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ticket(u64);
#[derive(Debug)]
pub enum Event {
    Triggered(Trigger, Ticket),
    ProbeFailed(String),
    ProbeRecovered(Ticket),
}

struct Producer<C, M, T> {
    sampler: Sampler<C, M, T>,
    status: Arc<AtomicU64>,
    last_error: Option<String>,
    exhausted: bool,
}
impl<C: CursorSource, M: MonitorSource, T: Clock> Producer<C, M, T> {
    fn new(sampler: Sampler<C, M, T>, status: Arc<AtomicU64>) -> Self {
        Self { sampler, status, last_error: None, exhausted: false }
    }
    fn tick(&mut self) -> Vec<Event> {
        if self.exhausted { return Vec::new(); }
        match self.sampler.tick() {
            Ok(trigger) => {
                let mut events = Vec::new();
                if self.last_error.take().is_some() {
                    let healthy = self.status.load(Ordering::Acquire) & !1;
                    self.status.store(healthy, Ordering::Release);
                    events.push(Event::ProbeRecovered(Ticket(healthy)));
                }
                if let Some(trigger) = trigger {
                    events.push(Event::Triggered(trigger, Ticket(self.status.load(Ordering::Acquire))));
                }
                events
            }
            Err(error) => {
                // Invalidate at the producer, not after the receiver has drained
                // its potentially delayed queue. Never carry a partial shake over
                // a failed sample, including the first recovered sample.
                if self.last_error.is_none() {
                    let previous = self.status.load(Ordering::Acquire);
                    let Some(next) = previous.checked_add(2) else {
                        self.status.store(u64::MAX, Ordering::Release);
                        self.exhausted = true;
                        self.sampler.rearm();
                        return vec![Event::ProbeFailed("edge lifecycle generation exhausted".into())];
                    };
                    self.status.store(next | 1, Ordering::Release);
                }
                self.sampler.rearm();
                let message = error.to_string();
                if self.last_error.as_ref() == Some(&message) { Vec::new() } else {
                    self.last_error = Some(message.clone());
                    vec![Event::ProbeFailed(message)]
                }
            }
        }
    }
}

enum Command { Stop, Rearm }
pub struct Watcher { commands: mpsc::Sender<Command>, status: Arc<AtomicU64> }
impl Watcher {
    pub fn initial_ticket(&self) -> Ticket { Ticket(0) }
    pub fn current(&self, ticket: Ticket) -> bool {
        ticket.0 & 1 == 0 && self.status.load(Ordering::Acquire) == ticket.0
    }
    pub fn rearm(&self) -> bool { self.commands.send(Command::Rearm).is_ok() }
    pub fn stop(&self) { let _ = self.commands.send(Command::Stop); }
}
impl Drop for Watcher { fn drop(&mut self) { self.stop(); } }

#[cfg(test)]
pub fn synthetic_watcher() -> (Watcher, Arc<AtomicU64>) {
    let (commands, _receiver) = mpsc::channel();
    let status = Arc::new(AtomicU64::new(0));
    (Watcher { commands, status: status.clone() }, status)
}
#[cfg(test)]
pub fn synthetic_ticket(value: u64) -> Ticket { Ticket(value) }

fn start<C, M, T>(sampler: Sampler<C, M, T>, interval: Duration) -> io::Result<(Watcher, mpsc::Receiver<Event>)>
where C: CursorSource + Send + 'static, M: MonitorSource + Send + 'static, T: Clock + Send + 'static {
    if interval.is_zero() { return Err(io::Error::new(io::ErrorKind::InvalidInput, "poll interval must be nonzero")); }
    let (commands, rx) = mpsc::channel();
    let (tx, events) = mpsc::channel();
    let status = Arc::new(AtomicU64::new(0));
    let worker_status = status.clone();
    thread::Builder::new().name("quotra-edge-watcher".into()).spawn(move || {
        let mut producer = Producer::new(sampler, worker_status);
        loop {
            for event in producer.tick() { if tx.send(event).is_err() { return; } }
            if producer.exhausted { break; }
            match rx.recv_timeout(interval) {
                Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Ok(Command::Rearm) => producer.sampler.rearm(),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    })?;
    Ok((Watcher { commands, status }, events))
}

pub fn start_windows() -> io::Result<(Watcher, mpsc::Receiver<Event>)> {
    start(Sampler::new(WindowsProbe, WindowsProbe, MonotonicClock::default(), Gesture::default()), Duration::from_millis(45))
}

#[cfg(test)]
mod tests {
    use super::*;
    use quotra_edge_watcher::{Monitor, Point, Rect};
    use std::{collections::VecDeque, sync::Mutex};

    #[derive(Clone, Copy)]
    enum Frame { Point(i32), Fail }
    struct Cursor(VecDeque<Frame>);
    impl CursorSource for Cursor {
        fn cursor(&mut self) -> io::Result<Point> {
            match self.0.pop_front().expect("unexpected sample") {
                Frame::Point(x) => Ok(Point { x, y: 0 }),
                Frame::Fail => Err(io::Error::other("synthetic failure")),
            }
        }
    }
    struct MonitorFixture;
    impl MonitorSource for MonitorFixture {
        fn monitor_at(&mut self, _: Point) -> io::Result<Monitor> {
            let r = Rect { left: 0, top: 0, right: 1920, bottom: 1080 };
            Ok(Monitor { bounds: r, work: r, dpi: 96, is_primary: true })
        }
    }
    struct Time(u64);
    impl Clock for Time { fn now(&mut self) -> Duration { self.0 += 100; Duration::from_millis(self.0) } }
    fn producer(frames: &[Frame]) -> Producer<Cursor, MonitorFixture, Time> {
        Producer::new(Sampler::new(Cursor(frames.iter().copied().collect()), MonitorFixture, Time(0), Gesture::default()), Arc::new(AtomicU64::new(0)))
    }
    #[test]
    fn failure_invalidates_queued_trigger_and_resets_partial_stroke() {
        use Frame::{Fail, Point as P};
        let mut p = producer(&[P(0), P(40), P(0), P(40), Fail, Fail, P(0), P(40), P(0), P(40)]);
        for _ in 0..3 { assert!(p.tick().is_empty()); }
        let old = match p.tick().pop().unwrap() { Event::Triggered(_, t) => t, _ => panic!("expected old trigger") };
        assert_eq!(p.status.load(Ordering::Acquire), old.0);
        assert!(matches!(p.tick().as_slice(), [Event::ProbeFailed(_)]));
        assert_ne!(p.status.load(Ordering::Acquire), old.0);
        assert!(p.tick().is_empty());
        let recovered = match p.tick().pop().unwrap() { Event::ProbeRecovered(t) => t, _ => panic!("expected recovery") };
        assert_ne!(recovered, old);
        for _ in 0..2 { assert!(p.tick().is_empty()); }
        assert!(matches!(p.tick().as_slice(), [Event::Triggered(_, t)] if *t == recovered));

        // Unlike the shared watcher's sampler, a failed sample clears an
        // in-progress gesture; recovery cannot complete the old stroke.
        let mut p = producer(&[P(0), P(40), P(0), Fail, P(40), P(0), P(40), P(0)]);
        for _ in 0..3 { assert!(p.tick().is_empty()); }
        assert!(matches!(p.tick().as_slice(), [Event::ProbeFailed(_)]));
        assert!(matches!(p.tick().as_slice(), [Event::ProbeRecovered(_)]));
        assert!(p.tick().is_empty()); assert!(p.tick().is_empty());
        assert!(matches!(p.tick().as_slice(), [Event::Triggered(_, _)]));
    }
    #[test]
    fn generation_exhaustion_is_permanently_unhealthy() {
        let mut p = producer(&[Frame::Fail, Frame::Point(0)]);
        p.status.store(u64::MAX - 1, Ordering::Release);
        assert!(matches!(p.tick().as_slice(), [Event::ProbeFailed(e)] if e.contains("exhausted")));
        assert_eq!(p.status.load(Ordering::Acquire), u64::MAX);
        assert!(p.tick().is_empty());
    }
    // Actual worker/receiver with synthetic, gate-controlled sampling. A
    // queued trigger is retained while failure and recovery happen upstream.
    #[test]
    fn worker_invalidates_before_receiver_dispatch_and_accepts_new_generation() {
        struct Gated { rx: Mutex<mpsc::Receiver<Frame>> }
        impl CursorSource for Gated {
            fn cursor(&mut self) -> io::Result<Point> {
                match self.rx.lock().unwrap().recv().unwrap() {
                    Frame::Point(x) => Ok(Point { x, y: 0 }),
                    Frame::Fail => Err(io::Error::other("synthetic failure")),
                }
            }
        }
        let (tx, rx) = mpsc::channel();
        let sampler = Sampler::new(Gated { rx: Mutex::new(rx) }, MonitorFixture, Time(0), Gesture::default());
        let (watcher, events) = start(sampler, Duration::from_millis(1)).unwrap();
        let recv = || events.recv_timeout(Duration::from_secs(3)).unwrap();
        for x in [0, 40, 0, 40] { tx.send(Frame::Point(x)).unwrap(); }
        let old = match recv() { Event::Triggered(_, t) => t, _ => panic!("expected trigger") };
        assert!(watcher.current(old));
        tx.send(Frame::Fail).unwrap();
        assert!(matches!(recv(), Event::ProbeFailed(_)));
        assert!(!watcher.current(old));
        tx.send(Frame::Point(0)).unwrap();
        let new = match recv() { Event::ProbeRecovered(t) => t, _ => panic!("expected recovery") };
        assert!(!watcher.current(old)); assert!(watcher.current(new));
        for x in [40, 0, 40] { tx.send(Frame::Point(x)).unwrap(); }
        assert!(matches!(recv(), Event::Triggered(_, t) if t == new));
        // Wake any pending fake cursor call after requesting cooperative stop.
        watcher.stop(); tx.send(Frame::Point(0)).unwrap();
    }
}
