#![cfg(windows)]

#[path = "../src/isolated_close_probe.rs"]
mod isolated_close_probe;

#[test]
fn accepted_hidden_child_close_shuts_naui_tasks_with_live_owner() {
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_quotra-widget"));
    isolated_close_probe::run(exe).expect("isolated accepted-close blocker regression");
}
