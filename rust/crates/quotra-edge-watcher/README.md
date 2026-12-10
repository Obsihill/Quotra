# quotra-edge-watcher

Standalone polling adapter around the existing `quotra-platform::edge::EdgeWatcher` state machine. It does not create windows, register hooks, move the cursor, change system settings, or start automatically. `start_windows()` explicitly starts a worker; no actual widget integration is performed by this crate.

## Original behavior and integration

Compared with `src/Quotra.WinUI/Interop/EdgeWatcher.cs`, `ScreenInfo.cs`, `App.xaml.cs` and `Views/WidgetWindow.xaml.cs`:

* The original listens to both a 45 ms dispatcher timer and a low-level mouse hook; this port deliberately polls **only** at 45 ms by default. Fast motion occurring entirely between polls can be missed. There are no global hooks.
* The nearest monitor is selected per sample with `MonitorFromPoint(..., MONITOR_DEFAULTTONEAREST)`. The zone is measured from the full monitor's top, **not** the work area: offsets -1 through 28 physical pixels inclusive. The threshold is 40 physical pixels; an initial stroke and two qualifying reversals within a per-stroke 1000 ms window trigger once. Continuing in the same direction updates the anchor and timer. Leaving the zone clears the partial gesture; after a trigger the cursor must go strictly beyond 54 pixels below the monitor top to rearm, or the consumer can request explicit rearm. Monitor changes do not themselves reset a gesture, matching the original.
* Screen positions and rectangles are physical pixels. The worker temporarily switches **its own thread** to per-monitor-v2 DPI awareness around Win32 reads, then restores the previous context; failure is reported rather than silently returning virtualized coordinates. Bounds/work area, effective DPI and primary status are included in each event as `quotra_window::Monitor`. `GetDpiForMonitor` is best-effort with a 96-DPI fallback on an HRESULT failure; Microsoft warns it is not the preferred API for per-monitor-aware threads, so DPI metadata can be inaccurate on some configurations. Thresholds match C# and are **not** DPI-scaled. The consumer should use its window-aware DPI query for final placement if available. Negative coordinates, per-monitor top edges and different DPI values work in synthetic tests, but real mixed-DPI behavior is not verified here.
* Original triggers are sent to `TryShowPopup`: pinned widgets and already-open/animating popups ignore them; otherwise the popup is placed on the event's monitor, shown without activation, and set topmost. The watcher itself does not examine pinned status, foreground/fullscreen windows, or topmost status; nor does the original watcher suppress events for fullscreen applications. Widget policy, placement, animation, visibility, z-order, and UI-thread dispatch are the integrating application's responsibility. Respecting fullscreen therefore means **no invented suppression**; a topmost popup may cover a fullscreen window as in the original.
* Clock values are monotonic elapsed time, unlike the original `DateTimeOffset.Now`; this intentionally avoids wall-clock adjustments. Cursor and monitor errors skip the sample without resetting state, like the original. Repeated identical errors emit one `ProbeFailed`; recovery emits `ProbeRecovered`.

## API

```rust,no_run
# #[cfg(windows)] fn example() -> std::io::Result<()> {
use quotra_edge_watcher::{start_windows, Event};
let (mut watcher, events) = start_windows()?;
// On a UI timer, drain events without blocking the message loop:
while let Ok(event) = events.try_recv() {
    match event {
        Event::Triggered(trigger) => {
            // Check pinned/open state, then place/show using trigger.monitor.
            // Do that work on the UI thread, not the watcher thread.
            let _ = trigger;
        }
        Event::ProbeFailed(message) => eprintln!("edge probe: {message}"),
        Event::ProbeRecovered => {},
    }
}
watcher.rearm(); // optional: explicit latch reset
watcher.stop();  // request only; a sample already in progress may emit an event
// On later UI ticks, watcher.try_join() returns Some(result) once finished.
# Ok(()) }
```

`Watcher::start(Sampler::new(cursor, monitors, clock, gesture), interval)` supports injected `CursorSource`, `MonitorSource`, and monotonic `Clock` implementations. For fully deterministic tests call `Sampler::tick()` directly. The worker sends events over an unbounded standard channel, so consumers must drain it. Stop/rearm are nonblocking requests; stop wakes a waiting worker immediately. `try_join` never waits and reports a worker panic. Dropping the handle requests stop and detaches instead of joining; a custom source that blocks can delay shutdown indefinitely. A stop request can race with an in-flight sample, so disregard queued events after shutdown if needed. Dropping the receiver is not a shutdown request; retain/drop or stop the handle.

## Safety and verification

`cargo test --offline` builds the actual Windows adapter on Windows, but tests exercise **only injected synthetic fixtures**; they do not call Windows cursor/monitor APIs, create windows, register hooks, or alter cursor/system state. Fixtures cover boundaries, timeout, noise, errors, explicit/automatic rearm, channel lifecycle and negative-origin mixed-DPI monitor metadata. Native Win32 queries, actual display changes, mixed-DPI monitor placement, fullscreen interaction and interactive responsiveness still require a separately authorized real-desktop integration test. Building requires the sibling `quotra-platform` and `quotra-window` crates.
