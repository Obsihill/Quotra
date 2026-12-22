//! Stdio adapter. Only default-profile commands perform home discovery.
use chrono::Utc;
use quotra_claude::credential_file::{CredentialPathProvider, SystemPaths};
use quotra_statusline::{display_line, Bridge, MAX_INPUT_BYTES};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    path::PathBuf,
};

fn message(text: &str) {
    let _ = writeln!(io::stderr().lock(), "{text}");
}

// Never forward terminal control, bidirectional controls, or unbounded model text.
fn safe_line(line: &str) -> String {
    let mut out = String::new();
    for c in line.chars() {
        let unsafe_char = c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
        let c = if unsafe_char { ' ' } else { c };
        if out.len() + c.len_utf8() > 512 {
            break;
        }
        out.push(c);
    }
    out
}

fn input() -> Result<String, ()> {
    let mut bytes = Vec::new();
    io::stdin()
        .lock()
        .take((MAX_INPUT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(());
    }
    String::from_utf8(bytes).map_err(|_| ())
}

fn collect(home: PathBuf) -> i32 {
    match Bridge::new(home, "explicit-collection-only") {
        Ok(bridge) => render(Some(bridge)),
        Err(_) => {
            message("statusline: invalid home");
            2
        }
    }
}

fn run(args: Vec<OsString>) -> i32 {
    // Rigid syntax avoids silently selecting a default home or command.
    let action = args.first().and_then(|s| s.to_str()).unwrap_or("");
    match action {
        #[cfg(windows)]
        "remove-auto" if args.len() == 1 => {
            let Ok(path) = SystemPaths.credential_path() else { return 4; };
            let Ok(exe) = std::env::current_exe() else { return 4; };
            let (Some(home), Some(app)) = (path.parent(), exe.parent()) else { return 4; };
            match quotra_statusline::bundled_bridge(home, app).and_then(|b| b.remove_auto()) {
                Ok(_) => 0,
                Err(_) => 4,
            }
        }
        "display" if args.len() == 1 => render(None),
        "collect" if args.len() == 3 && args[1] == "--home" => {
            collect(PathBuf::from(&args[2]))
        }
        "collect-default" if args.len() == 1 => {
            match SystemPaths.credential_path().ok().and_then(|path| path.parent().map(PathBuf::from)) {
                Some(home) => collect(home),
                None => render(None),
            }
        }
        "install" | "remove"
            if args.len() == 5 && args[1] == "--home" && args[3] == "--command" =>
        {
            let Some(command) = args[4].to_str() else {
                message("statusline: invalid arguments");
                return 2;
            };
            let bridge = match Bridge::new(PathBuf::from(&args[2]), command) {
                Ok(bridge) => bridge,
                Err(_) => {
                    message("statusline: invalid arguments");
                    return 2;
                }
            };
            let result = if action == "install" {
                bridge.install()
            } else {
                bridge.remove()
            };
            if result.is_err() {
                message("statusline: settings operation failed");
                4
            } else {
                0
            }
        }
        _ => {
            message("statusline: invalid arguments");
            2
        }
    }
}

fn render(bridge: Option<Bridge>) -> i32 {
    let input = match input() {
        Ok(input) => input,
        Err(_) => {
            message("statusline: invalid input");
            return 3;
        }
    };
    let line = match display_line(&input) {
        Ok(line) => safe_line(&line),
        Err(_) => {
            message("statusline: invalid input");
            return 3;
        }
    };
    if let Some(bridge) = bridge {
        if bridge.collect(&input, Utc::now()).is_err() {
            // Display is useful even without credentials or a valid session.
            message("statusline: collection unavailable");
        }
    }
    if writeln!(io::stdout().lock(), "{line}").is_err() {
        return 5;
    }
    0
}

fn guarded(f: impl FnOnce() -> i32 + std::panic::UnwindSafe) -> i32 {
    // Do not let a panic hook print sensitive panic payloads or filesystem paths.
    std::panic::set_hook(Box::new(|_| {}));
    match std::panic::catch_unwind(f) {
        Ok(code) => code,
        Err(_) => {
            message("statusline: internal failure");
            70
        }
    }
}

fn main() {
    let code = guarded(|| run(std::env::args_os().skip(1).collect()));
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    #[test]
    fn panic_payload_is_not_logged() {
        const CHILD: &str = "QUOTRA_STATUSLINE_TEST_PANIC_CHILD";
        if std::env::var_os(CHILD).is_some() {
            assert_eq!(super::guarded(|| panic!("SYNTHETIC-PANIC-SECRET")), 70);
            return;
        }
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::panic_payload_is_not_logged",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(result.status.success());
        assert!(!String::from_utf8_lossy(&result.stdout).contains("SYNTHETIC-PANIC-SECRET"));
        assert!(!String::from_utf8_lossy(&result.stderr).contains("SYNTHETIC-PANIC-SECRET"));
        assert!(String::from_utf8_lossy(&result.stderr).contains("statusline: internal failure"));
    }
}
