#![cfg(windows)]

use std::{os::windows::process::CommandExt, process::{Command, Stdio}, thread, time::{Duration, Instant}};

// The completion gate includes in-owner worker dispatch, stale/closed wakes,
// receiver cleanup, and subsequent owner tasks. Bound a broken dispatcher.
#[test]
fn hidden_in_owner_dispatch_reconciles_and_cleans_up_with_owner_alive() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_quotra-widget"))
        .arg("--smoke-test")
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdin(Stdio::null())
        .spawn()
        .expect("start hidden synthetic smoke");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => { assert!(status.success(), "hidden smoke failed: {status}"); break; }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            Ok(None) => { let _ = child.kill(); let _ = child.wait(); panic!("hidden smoke timed out"); }
            Err(e) => { let _ = child.kill(); let _ = child.wait(); panic!("hidden smoke wait failed: {e}"); }
        }
    }
}
