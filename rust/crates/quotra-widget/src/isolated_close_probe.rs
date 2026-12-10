//! Process boundary for the deliberately destructive, synthetic close probe.
use std::{path::Path, process::{Command, Stdio}, thread, time::{Duration, Instant}};

pub const ARG: &str = "--synthetic-accepted-close-blocker";

pub fn run(exe: &Path) -> Result<(), String> {
    let mut child = Command::new(exe).arg(ARG).stdin(Stdio::null()).spawn()
        .map_err(|e| format!("could not start synthetic close probe: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("synthetic close probe failed: {status}")),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("synthetic close probe timed out and was killed".into());
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("could not wait for synthetic close probe: {e}"));
            }
        }
    }
}
