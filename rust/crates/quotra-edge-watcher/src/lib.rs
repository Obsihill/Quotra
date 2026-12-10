//! Polling adapter for the pure `quotra-platform` top-edge gesture detector.
//! Importing this crate has no side effects. See README for integration and safety.

use std::{
    io,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub use quotra_platform::edge::EdgeWatcher as Gesture;
pub use quotra_window::{Monitor, Rect};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::WindowsProbe;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

/// All coordinates and bounds are physical screen pixels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Trigger {
    pub point: Point,
    pub monitor: Monitor,
}

/// A source may return an error; failed samples do not advance/reset the gesture.
pub trait CursorSource {
    fn cursor(&mut self) -> io::Result<Point>;
}
pub trait MonitorSource {
    fn monitor_at(&mut self, point: Point) -> io::Result<Monitor>;
}
/// Implementations must return monotonically nondecreasing elapsed time.
pub trait Clock {
    fn now(&mut self) -> Duration;
}

pub struct MonotonicClock(Instant);
impl Default for MonotonicClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}
impl Clock for MonotonicClock {
    fn now(&mut self) -> Duration {
        self.0.elapsed()
    }
}

/// Synchronous, deterministic single-tick adapter. It never creates a thread.
pub struct Sampler<C, M, T> {
    pub gesture: Gesture,
    pub cursor: C,
    pub monitors: M,
    pub clock: T,
}
impl<C: CursorSource, M: MonitorSource, T: Clock> Sampler<C, M, T> {
    pub fn new(cursor: C, monitors: M, clock: T, gesture: Gesture) -> Self {
        Self {
            gesture,
            cursor,
            monitors,
            clock,
        }
    }
    pub fn tick(&mut self) -> io::Result<Option<Trigger>> {
        let point = self.cursor.cursor()?;
        let monitor = self.monitors.monitor_at(point)?;
        let millis = self.clock.now().as_millis().min(i64::MAX as u128) as i64;
        Ok(self
            .gesture
            .consider(point.x, point.y, monitor.bounds.top, millis)
            .then_some(Trigger { point, monitor }))
    }
    pub fn rearm(&mut self) {
        self.gesture.rearm();
    }
}

/// Events are delivered from the poll thread; UI work belongs on the UI thread.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Event {
    Triggered(Trigger),
    ProbeFailed(String),
    ProbeRecovered,
}

enum Command {
    Stop,
    Rearm,
}
/// A cooperative, nonblocking control handle. Dropping it requests stop and
/// detaches; use `try_join` to observe thread completion without blocking.
pub struct Watcher {
    commands: mpsc::Sender<Command>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Watcher {
    /// Starts immediately on a worker thread. `interval` must be nonzero.
    /// The event channel is unbounded; the consumer must drain it regularly.
    pub fn start<C, M, T>(
        mut sampler: Sampler<C, M, T>,
        interval: Duration,
    ) -> io::Result<(Self, mpsc::Receiver<Event>)>
    where
        C: CursorSource + Send + 'static,
        M: MonitorSource + Send + 'static,
        T: Clock + Send + 'static,
    {
        if interval.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "poll interval must be nonzero",
            ));
        }
        let (commands, rx) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("quotra-edge-watcher".into())
            .spawn(move || {
                let mut last_error: Option<String> = None;
                loop {
                    match sampler.tick() {
                        Ok(trigger) => {
                            if last_error.take().is_some()
                                && tx.send(Event::ProbeRecovered).is_err()
                            {
                                break;
                            }
                            if let Some(trigger) = trigger {
                                if tx.send(Event::Triggered(trigger)).is_err() {
                                    break;
                                }
                            }
                        }
                        Err(error) => {
                            let message = error.to_string();
                            if last_error.as_ref() != Some(&message) {
                                if tx.send(Event::ProbeFailed(message.clone())).is_err() {
                                    break;
                                }
                                last_error = Some(message);
                            }
                        }
                    }
                    match rx.recv_timeout(interval) {
                        Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Ok(Command::Rearm) => sampler.rearm(),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
            })?;
        Ok((
            Self {
                commands,
                thread: Some(thread),
            },
            events,
        ))
    }
    /// Request stop; the current sample may complete and emit an event first.
    pub fn stop(&self) {
        let _ = self.commands.send(Command::Stop);
    }
    /// Explicitly rearm and clear any partial stroke on the worker.
    pub fn rearm(&self) -> bool {
        self.commands.send(Command::Rearm).is_ok()
    }
    /// Returns `None` until finished (or after it was already joined).
    pub fn try_join(&mut self) -> Option<thread::Result<()>> {
        if self.thread.as_ref().is_some_and(|t| t.is_finished()) {
            self.thread.take().map(|t| t.join())
        } else {
            None
        }
    }
}
impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Polls real Windows cursor/monitor APIs. Starting is explicit.
#[cfg(windows)]
pub fn start_windows() -> io::Result<(Watcher, mpsc::Receiver<Event>)> {
    Watcher::start(
        Sampler::new(
            WindowsProbe,
            WindowsProbe,
            MonotonicClock::default(),
            Gesture::default(),
        ),
        Duration::from_millis(45),
    )
}
