#[cfg(windows)]
use std::io::Read;
use std::{
    env, fs,
    io::Write,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
#[cfg(windows)]
fn publish_marker(name: &str, contents: impl AsRef<[u8]>) {
    let pending = format!("{name}.part");
    fs::write(&pending, contents).unwrap();
    fs::rename(pending, name).unwrap();
}
// This fixture intentionally leaves its child running to test job cleanup after
// both parent exit and cancellation; Windows jobs own its lifecycle.
#[allow(clippy::zombie_processes)]
fn main() {
    let args: Vec<_> = env::args_os().collect();
    match args[1].to_str().unwrap() {
        "args" => {
            assert_eq!(args[3], "space value");
            assert_eq!(args[4], "quote\"and\\");
            assert_eq!(args[5], "");
            assert_eq!(args[6], "한글");
            assert_eq!(env::var("SYNTHETIC_ONLY").unwrap(), "yes");
            assert!(env::var_os("CODEX_HOME").is_none());
            fs::write(&args[2], "ok").unwrap();
            std::process::exit(7);
        }
        "tree" | "tree-exit" => {
            let child = env::current_exe().unwrap();
            let mut command = Command::new(child);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x08000000); // CREATE_NO_WINDOW
            }
            command
                .arg("grandchild")
                .arg(&args[2])
                .arg(&args[3])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let until = Instant::now() + Duration::from_secs(5);
            while !std::path::Path::new(&args[2]).exists() && Instant::now() < until {
                thread::sleep(Duration::from_millis(5));
            }
            assert!(std::path::Path::new(&args[2]).exists());
            if args[1] == "tree-exit" {
                return;
            }
            thread::sleep(Duration::from_secs(10));
        }
        #[cfg(windows)]
        "pipe-probe" => {
            use windows::Win32::{Foundation::HANDLE, System::Threading::SetEvent};
            let raw = args[2].to_str().unwrap().parse::<usize>().unwrap();
            // The parent checks its unrelated inheritable event remains unsignalled.
            let _ = unsafe { SetEvent(HANDLE(raw as *mut _)) };
            let mut data = Vec::new();
            std::io::stdin().read_to_end(&mut data).unwrap();
            assert_eq!(data, b"{\"id\":1,\"method\":\"fixture\"}\n");
            std::io::stderr().write_all(b"discarded").unwrap();
            std::io::stdout()
                .write_all(b"{\"id\":1,\"result\":42}\n")
                .unwrap();
        }
        #[cfg(windows)]
        "event-probe" => {
            use windows::Win32::System::{
                Console::{GetStdHandle, STD_OUTPUT_HANDLE},
                Threading::SetEvent,
            };
            unsafe {
                SetEvent(GetStdHandle(STD_OUTPUT_HANDLE).unwrap()).unwrap();
            }
        }
        "pipe-silent" => {}
        #[cfg(windows)]
        "helper-idle" => {
            // Deliberately single-purpose: after publishing readiness this process
            // does not create processes or open files until it exits.
            publish_marker("helper-ready", "ready");
            thread::sleep(Duration::from_secs(30));
        }
        #[cfg(windows)]
        "helper-source-absent" => {
            use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::WriteFile};
            let raw = args[2].to_str().unwrap().parse::<usize>().unwrap();
            assert!(unsafe { WriteFile(HANDLE(raw as *mut _), Some(b"y"), None, None) }.is_err());
            fs::write("observer-done", "source not inherited").unwrap();
        }
        #[cfg(windows)]
        "helper-diagnostic"
        | "helper-diagnostic-clear"
        | "helper-diagnostic-extra"
        | "helper-diagnostic-handle-only"
        | "helper-diagnostic-slots" => {
            use windows::Win32::{
                Foundation::{CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE},
                Storage::FileSystem::WriteFile,
                System::{
                    Console::{
                        GetStdHandle, SetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
                        STD_OUTPUT_HANDLE,
                    },
                    Threading::GetCurrentProcess,
                },
            };
            let stdout = if args[1] == "helper-diagnostic-handle-only" {
                HANDLE(args[2].to_str().unwrap().parse::<usize>().unwrap() as *mut _)
            } else {
                unsafe { GetStdHandle(STD_OUTPUT_HANDLE).unwrap() }
            };
            if args[1] != "helper-diagnostic-handle-only" {
                let slots = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
                    .map(|slot| unsafe { GetStdHandle(slot).unwrap().0 as usize });
                fs::write(
                    "stdio-values",
                    format!("{} {} {}", slots[0], slots[1], slots[2]),
                )
                .unwrap();
            }
            if args[1] == "helper-diagnostic-extra" {
                let mut extra = HANDLE::default();
                unsafe {
                    DuplicateHandle(
                        GetCurrentProcess(),
                        stdout,
                        GetCurrentProcess(),
                        &mut extra,
                        0,
                        false,
                        DUPLICATE_SAME_ACCESS,
                    )
                    .unwrap();
                }
                fs::write("extra-value", (extra.0 as usize).to_string()).unwrap();
            }
            unsafe { WriteFile(stdout, Some(b"x"), None, None).unwrap() };
            publish_marker("diagnostic-ready", (stdout.0 as usize).to_string());
            let until = Instant::now() + Duration::from_secs(25);
            let wait = |name: &str| {
                while !std::path::Path::new(name).exists() && Instant::now() < until {
                    thread::sleep(Duration::from_millis(5));
                }
                assert!(std::path::Path::new(name).exists(), "missing {name}");
            };
            wait("close-target");
            if args[1] == "helper-diagnostic-clear" {
                unsafe { SetStdHandle(STD_OUTPUT_HANDLE, HANDLE::default()).unwrap() };
            }
            unsafe { CloseHandle(stdout).unwrap() };
            publish_marker("diagnostic-closed", "closed");
            wait("close-extra");
            let values = fs::read_to_string("close-extra").unwrap();
            for value in values.split_whitespace() {
                let value = value.parse::<usize>().unwrap();
                unsafe { CloseHandle(HANDLE(value as *mut _)).unwrap() };
            }
            publish_marker("extra-closed", "closed");
            wait("confirm-target");
            fs::write("target-confirmed", "alive after read").unwrap();
            wait("exit-target");
        }
        #[cfg(windows)]
        "helper-stdio-only" => {
            use windows::Win32::{
                Foundation::{CloseHandle, HANDLE},
                Storage::FileSystem::{ReadFile, WriteFile},
                System::Console::{
                    GetStdHandle, SetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
                    STD_OUTPUT_HANDLE,
                },
            };
            // No out-of-band handle values, snapshots or scratch markers: this
            // target knows only its ordinary stdio slots and this byte protocol.
            let [input, output, error] = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
                .map(|slot| unsafe { GetStdHandle(slot).unwrap() });
            unsafe {
                WriteFile(output, Some(b"o"), None, None).unwrap();
                WriteFile(error, Some(b"e"), None, None).unwrap();
            }
            let read_byte = || {
                let mut byte = [0];
                let mut count = 0;
                unsafe { ReadFile(input, Some(&mut byte), Some(&mut count), None).unwrap() };
                assert_eq!(count, 1);
                byte[0]
            };
            assert_eq!(read_byte(), b'c');
            unsafe {
                SetStdHandle(STD_OUTPUT_HANDLE, HANDLE::default()).unwrap();
                CloseHandle(output).unwrap();
                WriteFile(error, Some(b"c"), None, None).unwrap();
            }
            assert_eq!(read_byte(), b'x');
            unsafe { WriteFile(error, Some(b"y"), None, None).unwrap() };
            assert_eq!(read_byte(), b'q');
        }
        #[cfg(windows)]
        "helper-three-pipe" => {
            use windows::Win32::{
                Foundation::{CloseHandle, HANDLE},
                Storage::FileSystem::{ReadFile, WriteFile},
                System::Console::{
                    GetStdHandle, SetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
                    STD_OUTPUT_HANDLE,
                },
            };
            // Test instrumentation only: these are the three listed handles in
            // the helper table. They are not a general child startup protocol.
            let listed: Vec<usize> = fs::read_to_string("listed-values")
                .unwrap()
                .split_whitespace()
                .map(|s| s.parse().unwrap())
                .collect();
            assert_eq!(listed.len(), 3);
            let slots = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
                .map(|slot| unsafe { GetStdHandle(slot).unwrap() });
            let mut values = listed.clone();
            values.extend(slots.iter().map(|h| h.0 as usize));
            values.sort_unstable();
            values.dedup();
            assert_eq!(
                values.len(),
                6,
                "fixture expects distinct listed/slot handles"
            );
            // Retain only the actual stdin/stderr slots for this handshake.
            unsafe {
                CloseHandle(HANDLE(listed[0] as *mut _)).unwrap();
                CloseHandle(HANDLE(listed[2] as *mut _)).unwrap();
                WriteFile(slots[1], Some(b"o"), None, None).unwrap();
                WriteFile(slots[2], Some(b"e"), None, None).unwrap();
            }
            publish_marker(
                "three-ready",
                format!(
                    "{} {} {}",
                    slots[0].0 as usize, slots[1].0 as usize, slots[2].0 as usize
                ),
            );
            let until = Instant::now() + Duration::from_secs(25);
            let wait = |name: &str| {
                while !std::path::Path::new(name).exists() && Instant::now() < until {
                    thread::sleep(Duration::from_millis(5));
                }
                assert!(std::path::Path::new(name).exists(), "missing {name}");
            };
            wait("three-close-slot");
            unsafe {
                SetStdHandle(STD_OUTPUT_HANDLE, HANDLE::default()).unwrap();
                CloseHandle(slots[1]).unwrap();
            }
            publish_marker("three-slot-closed", "slot closed");
            wait("three-close-listed");
            unsafe { CloseHandle(HANDLE(listed[1] as *mut _)).unwrap() };
            publish_marker("three-listed-closed", "listed closed");
            let mut byte = [0];
            let mut count = 0;
            unsafe { ReadFile(slots[0], Some(&mut byte), Some(&mut count), None).unwrap() };
            assert_eq!((count, byte), (1, *b"x"));
            unsafe { WriteFile(slots[2], Some(b"y"), None, None).unwrap() };
            publish_marker("three-handshake", "input after EOF");
            wait("three-exit");
        }
        #[cfg(windows)]
        "helper-target" => {
            use windows::Win32::{
                Foundation::{CloseHandle, HANDLE},
                Storage::FileSystem::WriteFile,
                System::{
                    Console::{GetStdHandle, STD_OUTPUT_HANDLE},
                    Threading::SetEvent,
                },
            };
            let unwanted = args[2].to_str().unwrap().parse::<usize>().unwrap();
            // The numeric value may have been reused for an unrelated handle in
            // this process. The parent checks the specific event, not whether
            // SetEvent happens to succeed on whatever now occupies that value.
            let _ = unsafe { SetEvent(HANDLE(unwanted as *mut _)) };
            let stdout = unsafe { GetStdHandle(STD_OUTPUT_HANDLE).unwrap() };
            unsafe { WriteFile(stdout, Some(b"x"), None, None).unwrap() };
            publish_marker("target-ready", (stdout.0 as usize).to_string());
            let until = Instant::now() + Duration::from_secs(20);
            while !std::path::Path::new("close-target").exists() && Instant::now() < until {
                thread::sleep(Duration::from_millis(5));
            }
            assert!(std::path::Path::new("close-target").exists());
            unsafe { CloseHandle(stdout).unwrap() };
            publish_marker("target-closed", "closed stdout");
            while !std::path::Path::new("exit-target").exists() && Instant::now() < until {
                thread::sleep(Duration::from_millis(5));
            }
            assert!(std::path::Path::new("exit-target").exists());
        }
        #[cfg(windows)]
        "leaked-writer-probe" => {
            use windows::Win32::{
                Foundation::{CloseHandle, HANDLE},
                Storage::FileSystem::WriteFile,
            };
            let raw = args[2].to_str().unwrap().parse::<usize>().unwrap();
            let writer = HANDLE(raw as *mut _);
            // The parent passes the value only as test instrumentation. An
            // unrestricted inheriting spawn obtains this writer even without it.
            unsafe { WriteFile(writer, Some(b"x"), None, None).unwrap() };
            fs::write("ready", "writer inherited").unwrap();
            let until = Instant::now() + Duration::from_secs(20);
            while !std::path::Path::new("close").exists() && Instant::now() < until {
                thread::sleep(Duration::from_millis(5));
            }
            assert!(std::path::Path::new("close").exists());
            unsafe { CloseHandle(writer).unwrap() };
            fs::write("closed", "writer closed").unwrap();
            while !std::path::Path::new("exit").exists() && Instant::now() < until {
                thread::sleep(Duration::from_millis(5));
            }
            assert!(std::path::Path::new("exit").exists());
        }
        "ov-hang" => {
            fs::write(&args[2], "ready").unwrap();
            thread::sleep(Duration::from_secs(30));
        }
        #[cfg(windows)]
        "ov-close-stdout-hang" | "ov-close-stdout-handshake" => {
            use windows::Win32::{
                Foundation::{CloseHandle, HANDLE},
                System::Console::{GetStdHandle, SetStdHandle, STD_OUTPUT_HANDLE},
            };
            // Close the child's inherited stdout before publishing the marker;
            // it remains alive and must not touch stdout after this point.
            unsafe {
                let stdout = GetStdHandle(STD_OUTPUT_HANDLE).unwrap();
                SetStdHandle(STD_OUTPUT_HANDLE, HANDLE::default()).unwrap();
                CloseHandle(stdout).unwrap();
            }
            fs::write(&args[2], "stdout closed").unwrap();
            if args[1] == "ov-close-stdout-handshake" {
                let mut byte = [0];
                std::io::stdin().read_exact(&mut byte).unwrap();
                assert_eq!(byte, [b'x']);
                fs::write(&args[3], "alive after EOF").unwrap();
            }
            thread::sleep(Duration::from_secs(30));
        }
        "ov-emit" => {
            std::io::stdout()
                .write_all(b"{\"id\":1,\"result\":42}\n")
                .unwrap();
        }
        #[cfg(windows)]
        "ov-consume" => {
            let expected = b"{\"id\":1,\"method\":\"fixture\"}\n";
            let mut request = [0; b"{\"id\":1,\"method\":\"fixture\"}\n".len()];
            std::io::stdin().read_exact(&mut request).unwrap();
            assert_eq!(&request, expected);
            fs::write(&args[2], "received").unwrap();
        }
        #[cfg(windows)]
        "ov-rpc-fragmented"
        | "ov-rpc-flood"
        | "ov-rpc-notifications"
        | "ov-rpc-partial-hang"
        | "ov-rpc-tree" => {
            let expected = b"{\"id\":1,\"method\":\"fixture\"}\n";
            let mut request = [0; b"{\"id\":1,\"method\":\"fixture\"}\n".len()];
            std::io::stdin().read_exact(&mut request).unwrap();
            assert_eq!(&request, expected);
            fs::write(&args[2], "received").unwrap();
            let mut output = std::io::stdout().lock();
            if args[1] == "ov-rpc-tree" {
                let mut command = Command::new(env::current_exe().unwrap());
                use std::os::windows::process::CommandExt;
                command
                    .creation_flags(0x08000000)
                    .arg("grandchild")
                    .arg(&args[3])
                    .arg(&args[4])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                let until = Instant::now() + Duration::from_secs(5);
                while !std::path::Path::new(&args[3]).exists() && Instant::now() < until {
                    thread::sleep(Duration::from_millis(5));
                }
                assert!(std::path::Path::new(&args[3]).exists());
                output.write_all(b"{\"id\":1,\"result\":42}\n").unwrap();
                thread::sleep(Duration::from_secs(30));
            } else if args[1] == "ov-rpc-flood" {
                loop {
                    if output.write_all(&[b'x'; 4096]).is_err() {
                        break;
                    }
                }
            } else if args[1] == "ov-rpc-notifications" {
                loop {
                    if output.write_all(b"{\"method\":\"notice\"}\n").is_err() {
                        break;
                    }
                }
            } else if args[1] == "ov-rpc-partial-hang" {
                output.write_all(b"{\"id\":1").unwrap();
                output.flush().unwrap();
                thread::sleep(Duration::from_secs(30));
            } else {
                output
                    .write_all(b"{\"method\":\"notice\"}\n{\"id\":1,")
                    .unwrap();
                thread::sleep(Duration::from_millis(30));
                output.write_all(b"\"result\":42}\n").unwrap();
                thread::sleep(Duration::from_millis(100));
            }
        }
        "pipe-flood" => {
            let mut output = std::io::stdout().lock();
            output.write_all(&[b'x'; 4096]).unwrap();
            fs::write(&args[2], "ready").unwrap();
            loop {
                if output.write_all(&[b'x'; 4096]).is_err() {
                    break;
                }
            }
        }
        "grandchild" => {
            fs::write(&args[2], "ready").unwrap();
            thread::sleep(Duration::from_millis(1800));
            fs::write(&args[3], "survived").unwrap();
        }
        _ => panic!("unknown synthetic fixture mode"),
    }
}
