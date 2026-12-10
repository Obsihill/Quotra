use quotra_edge_watcher::*;
use std::{
    collections::VecDeque,
    io,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
struct Frame {
    point: Point,
    ms: u64,
    bad_cursor: bool,
    bad_monitor: bool,
}
struct Data {
    pending: VecDeque<Frame>,
    current: Frame,
}
#[derive(Clone)]
struct Fixture(Arc<Mutex<Data>>);
impl Fixture {
    fn new(frames: Vec<Frame>) -> Self {
        let first = *frames.first().unwrap();
        Self(Arc::new(Mutex::new(Data {
            pending: frames.into(),
            current: first,
        })))
    }
}
impl CursorSource for Fixture {
    fn cursor(&mut self) -> io::Result<Point> {
        let mut d = self.0.lock().unwrap();
        if let Some(next) = d.pending.pop_front() {
            d.current = next;
        }
        if d.current.bad_cursor {
            return Err(io::Error::other("synthetic cursor failure"));
        }
        Ok(d.current.point)
    }
}
impl MonitorSource for Fixture {
    fn monitor_at(&mut self, point: Point) -> io::Result<Monitor> {
        let d = self.0.lock().unwrap();
        if d.current.bad_monitor {
            return Err(io::Error::other("synthetic monitor failure"));
        }
        let (left, top, dpi, primary) = if point.x < 0 {
            (-1920, -900, 144, false)
        } else {
            (0, 0, 96, true)
        };
        Ok(Monitor {
            bounds: Rect {
                left,
                top,
                right: left + 1920,
                bottom: top + 1080,
            },
            work: Rect {
                left,
                top: top + 30,
                right: left + 1920,
                bottom: top + 1040,
            },
            dpi,
            is_primary: primary,
        })
    }
}
impl Clock for Fixture {
    fn now(&mut self) -> Duration {
        Duration::from_millis(self.0.lock().unwrap().current.ms)
    }
}
fn f(x: i32, y: i32, ms: u64) -> Frame {
    Frame {
        point: Point { x, y },
        ms,
        bad_cursor: false,
        bad_monitor: false,
    }
}
fn sampler(frames: Vec<Frame>) -> Sampler<Fixture, Fixture, Fixture> {
    let source = Fixture::new(frames);
    Sampler::new(source.clone(), source.clone(), source, Gesture::default())
}
fn collect(frames: Vec<Frame>) -> Vec<Trigger> {
    let n = frames.len();
    let mut s = sampler(frames);
    (0..n).filter_map(|_| s.tick().unwrap()).collect()
}
fn shake(start: i32, y: i32, t: u64) -> Vec<Frame> {
    vec![
        f(start, y, t),
        f(start + 40, y, t + 100),
        f(start, y, t + 200),
        f(start + 40, y, t + 300),
    ]
}

#[test]
fn multi_monitor_negative_origin_uses_monitor_not_work_top_or_dpi_scaling() {
    let events = collect(shake(-500, -900, 0));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].point, Point { x: -460, y: -900 });
    assert_eq!(events[0].monitor.bounds.top, -900);
    assert_eq!(events[0].monitor.work.top, -870);
    assert_eq!(events[0].monitor.dpi, 144);
    assert!(!events[0].monitor.is_primary);
    assert!(collect(shake(100, 0, 0))[0].monitor.is_primary);
}
#[test]
fn monitor_switch_preserves_gesture_and_reports_trigger_monitor() {
    let events = collect(vec![
        f(-20, -900, 0),
        f(20, 0, 100),
        f(-20, -900, 200),
        f(20, 0, 300),
    ]);
    assert_eq!(events.len(), 1);
    assert!(events[0].monitor.is_primary);
    assert_eq!(events[0].point, Point { x: 20, y: 0 });
}
#[test]
fn zone_and_rearm_strict_boundaries() {
    // Inclusive zone offset [-1,28], not [-2,29].
    assert_eq!(collect(shake(100, -1, 0)).len(), 1);
    assert_eq!(collect(shake(100, 28, 0)).len(), 1);
    assert!(collect(shake(100, -2, 0)).is_empty());
    assert!(collect(shake(100, 29, 0)).is_empty());
    let mut frames = shake(100, 0, 0);
    frames.push(f(100, 54, 400));
    frames.extend(shake(100, 0, 500));
    frames.push(f(100, 55, 900));
    frames.extend(shake(100, 0, 1000));
    assert_eq!(collect(frames).len(), 2);
}
#[test]
fn timeouts_and_direction_extension_match_original() {
    // Exactly 1000 ms is valid; a forward extension updates anchor and clock.
    assert_eq!(
        collect(vec![
            f(100, 0, 0),
            f(140, 0, 1000),
            f(150, 0, 1800),
            f(110, 0, 2800),
            f(150, 0, 3800)
        ])
        .len(),
        1
    );
    assert!(collect(vec![
        f(100, 0, 0),
        f(140, 0, 1001),
        f(100, 0, 1100),
        f(140, 0, 1200)
    ])
    .is_empty());
    assert!(collect(vec![
        f(100, 0, 0),
        f(139, 0, 100),
        f(100, 0, 200),
        f(139, 0, 300)
    ])
    .is_empty());
}
#[test]
fn leave_zone_clears_partial_stroke_and_manual_rearm_clears_latch() {
    let mut frames = vec![f(100, 0, 0), f(140, 0, 100), f(100, 29, 200)];
    frames.extend(shake(100, 0, 300));
    frames.extend(shake(100, 0, 700));
    let mut s = sampler(frames);
    for _ in 0..3 {
        assert!(s.tick().unwrap().is_none());
    }
    for _ in 0..3 {
        assert!(s.tick().unwrap().is_none());
    }
    assert!(s.tick().unwrap().is_some());
    s.rearm();
    for _ in 0..3 {
        assert!(s.tick().unwrap().is_none());
    }
    assert!(s.tick().unwrap().is_some());
}
#[test]
fn failures_skip_samples_without_losing_partial_gesture() {
    let mut c = f(120, 0, 150);
    c.bad_cursor = true;
    let mut m = f(120, 0, 170);
    m.bad_monitor = true;
    let mut s = sampler(vec![
        f(100, 0, 0),
        f(140, 0, 100),
        c,
        m,
        f(100, 0, 200),
        f(140, 0, 300),
    ]);
    assert!(s.tick().unwrap().is_none());
    assert!(s.tick().unwrap().is_none());
    assert!(s.tick().is_err());
    assert!(s.tick().is_err());
    assert!(s.tick().unwrap().is_none());
    assert!(s.tick().unwrap().is_some());
}
#[test]
fn channel_stop_join_and_explicit_rearm_are_nonblocking() {
    let source = Fixture::new(shake(100, 0, 0));
    let sample = Sampler::new(
        source.clone(),
        source.clone(),
        source.clone(),
        Gesture::default(),
    );
    let (mut handle, events) = Watcher::start(sample, Duration::from_millis(20)).unwrap();
    let first = events.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(first, Event::Triggered(_)));
    assert!(handle.rearm());
    // All frames remain at the edge: the second event requires explicit rearm.
    source.0.lock().unwrap().pending.extend(shake(100, 0, 500));
    let second = events.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(second, Event::Triggered(_)));
    handle.stop();
    let limit = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(result) = handle.try_join() {
            result.unwrap();
            break;
        }
        assert!(Instant::now() < limit, "worker did not stop");
        thread::sleep(Duration::from_millis(1));
    }
    assert!(!handle.rearm());
    assert!(handle.try_join().is_none());
}
#[test]
fn errors_are_reported_once_and_recovery_is_reported() {
    let mut bad = f(100, 0, 0);
    bad.bad_cursor = true;
    let (mut handle, events) = Watcher::start(
        sampler(vec![bad, bad, f(100, 0, 1)]),
        Duration::from_millis(2),
    )
    .unwrap();
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(2)).unwrap(),
        Event::ProbeFailed(_)
    ));
    assert_eq!(
        events.recv_timeout(Duration::from_secs(2)).unwrap(),
        Event::ProbeRecovered
    );
    handle.stop();
    let limit = Instant::now() + Duration::from_secs(2);
    while handle.try_join().is_none() {
        assert!(Instant::now() < limit);
        thread::yield_now();
    }
}
#[test]
fn stop_wakes_long_poll_wait_and_drop_closes_channel() {
    let mut bad = f(100, 0, 0);
    bad.bad_cursor = true;
    let (mut handle, events) =
        Watcher::start(sampler(vec![bad]), Duration::from_secs(3600)).unwrap();
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(2)).unwrap(),
        Event::ProbeFailed(_)
    ));
    handle.stop();
    let limit = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(result) = handle.try_join() {
            result.unwrap();
            break;
        }
        assert!(Instant::now() < limit, "stop did not wake the long wait");
        thread::yield_now();
    }
    let (handle, events) = Watcher::start(sampler(vec![bad]), Duration::from_secs(3600)).unwrap();
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(2)).unwrap(),
        Event::ProbeFailed(_)
    ));
    drop(handle);
    assert_eq!(
        events.recv_timeout(Duration::from_secs(2)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    );
}
#[test]
fn rejects_zero_interval_without_starting_worker() {
    assert!(Watcher::start(sampler(shake(100, 0, 0)), Duration::ZERO).is_err());
}
