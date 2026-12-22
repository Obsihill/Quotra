use super::*;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;

#[test]
fn hidden_window_dispatches_messages_and_tears_down() {
    let (sink, receiver) = SystemMessageSink::start(ShellOptions::window_only()).unwrap();
    assert_eq!(sink.hotkey_status(), RegistrationStatus::Disabled);
    assert_eq!(sink.tray_status(), RegistrationStatus::Disabled);
    let hwnd = sink.hwnd() as HWND;
    assert!(!hwnd.is_null());
    unsafe {
        assert_ne!(IsWindow(hwnd), 0);
        assert_eq!(IsWindowVisible(hwnd), 0);
        let styles = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        assert_eq!(
            styles & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE),
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
        );
        // Safe synthetic notifications only: no popup or real registration.
        SendMessageW(hwnd, WM_HOTKEY, HOTKEY_ID as usize, 0);
        SendMessageW(hwnd, WM_SETTINGCHANGE, 0, 0);
        SendMessageW(hwnd, WM_DISPLAYCHANGE, 0, 0);
        SendMessageW(hwnd, TRAY_CALLBACK, TRAY_ID as usize, WM_LBUTTONUP as isize);
        SendMessageW(hwnd, TRAY_CALLBACK, TRAY_ID as usize, WM_MOUSEMOVE as isize);
        SendMessageW(hwnd, sink.state.taskbar_created, 0, 0);
    }
    assert_eq!(
        receiver.try_iter().collect::<Vec<_>>(),
        vec![
            ShellEvent::ToggleRequested,
            ShellEvent::SystemThemeChanged,
            ShellEvent::DisplayChanged,
            ShellEvent::TrayCommandRequested(TrayCommand::ToggleWidget),
        ]
    );
    assert_eq!(sink.tray_status(), RegistrationStatus::Disabled);
    assert!(!sink.run_at_startup_enabled());
    sink.set_run_at_startup_enabled(true);
    assert!(sink.run_at_startup_enabled());
    let weak = Rc::downgrade(&sink.state);
    drop(sink);
    assert_eq!(unsafe { IsWindow(hwnd) }, 0);
    assert!(weak.upgrade().is_none());
    assert_eq!(receiver.try_recv(), Err(mpsc::TryRecvError::Disconnected));
}

#[test]
fn menus_have_current_order_labels_and_checked_state() {
    for startup in [false, true] {
        let menu = build_menu(startup).unwrap();
        let handle = menu.0;
        assert_eq!(unsafe { GetMenuItemCount(handle) }, 5);
        let ids = [1, 4, 5, 0, 3];
        for (index, id) in ids.into_iter().enumerate() {
            assert_eq!(unsafe { GetMenuItemID(handle, index as i32) }, id);
        }
        assert_ne!(
            unsafe { GetMenuState(handle, 3, MF_BYPOSITION) } & MF_SEPARATOR,
            0
        );
        let flags =
            unsafe { GetMenuState(handle, TrayCommand::ToggleRunAtStartup as u32, MF_BYCOMMAND) };
        assert_eq!(flags & MF_CHECKED != 0, startup);
        let labels = [
            "위젯 표시 / 숨기기",
            "Windows 로그인 시 실행",
            "Claude 연결 상태",
            "종료",
        ];
        for (id, expected) in [1, 4, 5, 3].into_iter().zip(labels) {
            let mut buffer = [0u16; 128];
            let len = unsafe {
                GetMenuStringW(
                    handle,
                    id,
                    buffer.as_mut_ptr(),
                    buffer.len() as i32,
                    MF_BYCOMMAND,
                )
            };
            assert_eq!(
                String::from_utf16(&buffer[..len as usize]).unwrap(),
                expected
            );
        }
        drop(menu);
        assert_eq!(unsafe { IsMenu(handle) }, 0);
    }
}

#[test]
fn failed_icon_load_is_reported_and_retried_after_taskbar_created() {
    let mut options = ShellOptions::window_only();
    // An invalid path causes LoadImageW to fail before Shell_NotifyIconW.
    options.icon_path = Some(PathBuf::from(r"?:\invalid\quotra.ico"));
    let (sink, receiver) = SystemMessageSink::start(options).unwrap();
    assert!(matches!(
        sink.tray_status(),
        RegistrationStatus::Failed(Win32Failure {
            operation: "LoadImageW",
            ..
        })
    ));
    assert!(matches!(
        receiver.try_recv(),
        Ok(ShellEvent::TrayIconFailed(Win32Failure {
            operation: "LoadImageW",
            ..
        }))
    ));
    unsafe {
        SendMessageW(sink.hwnd() as HWND, sink.state.taskbar_created, 0, 0);
    }
    assert!(matches!(
        receiver.try_recv(),
        Ok(ShellEvent::TrayIconFailed(Win32Failure {
            operation: "LoadImageW",
            ..
        }))
    ));
}

#[test]
fn rejects_nul_in_icon_path_without_creating_window() {
    let mut options = ShellOptions::window_only();
    options.icon_path = Some(PathBuf::from(OsString::from_wide(&[65, 0, 66])));
    assert!(matches!(
        SystemMessageSink::start(options),
        Err(Win32Failure {
            operation: "icon path contains NUL",
            ..
        })
    ));
}

#[test]
fn posted_message_is_delivered_by_the_thread_message_pump() {
    let (sink, receiver) = SystemMessageSink::start(ShellOptions::window_only()).unwrap();
    let hwnd = sink.hwnd() as HWND;
    unsafe {
        assert_ne!(PostMessageW(hwnd, WM_DISPLAYCHANGE, 0, 0), 0);
        let mut msg = MSG::default();
        assert_ne!(
            PeekMessageW(
                &mut msg,
                hwnd,
                WM_DISPLAYCHANGE,
                WM_DISPLAYCHANGE,
                PM_REMOVE
            ),
            0
        );
        DispatchMessageW(&msg);
    }
    assert_eq!(receiver.try_recv(), Ok(ShellEvent::DisplayChanged));
}

#[test]
fn loaded_file_icon_is_destroyed_with_the_sink_without_adding_a_tray() {
    let (sink, _receiver) = SystemMessageSink::start(ShellOptions::window_only()).unwrap();
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/test.ico");
    let path = wide(path.as_os_str()).unwrap();
    let icon = unsafe { LoadImageW(null_mut(), path.as_ptr(), IMAGE_ICON, 0, 0, LR_LOADFROMFILE) };
    assert!(!icon.is_null());
    sink.state.icon.set(icon);
    // No NIM_ADD: just exercise cleanup of the independently owned HICON.
    drop(sink);
    let mut info = ICONINFO::default();
    let still_valid = unsafe { GetIconInfo(icon, &mut info) };
    if still_valid != 0 {
        unsafe {
            windows_sys::Win32::Graphics::Gdi::DeleteObject(info.hbmMask);
            windows_sys::Win32::Graphics::Gdi::DeleteObject(info.hbmColor);
        }
    }
    assert_eq!(still_valid, 0);
}

#[test]
fn external_window_destruction_detaches_owned_state() {
    let (sink, receiver) = SystemMessageSink::start(ShellOptions::window_only()).unwrap();
    let hwnd = sink.hwnd() as HWND;
    let weak = Rc::downgrade(&sink.state);
    unsafe {
        assert_ne!(DestroyWindow(hwnd), 0);
    }
    assert_eq!(sink.hwnd(), 0);
    assert_eq!(unsafe { IsWindow(hwnd) }, 0);
    assert_eq!(Rc::strong_count(&sink.state), 1);
    drop(sink);
    assert!(weak.upgrade().is_none());
    assert_eq!(receiver.try_recv(), Err(mpsc::TryRecvError::Disconnected));
}

#[test]
fn repeated_windows_are_isolated_and_release_state() {
    for _ in 0..25 {
        let (a, rx_a) = SystemMessageSink::start(ShellOptions::window_only()).unwrap();
        let (b, rx_b) = SystemMessageSink::start(ShellOptions::window_only()).unwrap();
        unsafe {
            SendMessageW(a.hwnd() as HWND, WM_HOTKEY, 1, 0);
        }
        assert_eq!(rx_a.try_recv(), Ok(ShellEvent::ToggleRequested));
        assert_eq!(rx_b.try_recv(), Err(mpsc::TryRecvError::Empty));
        let a_hwnd = a.hwnd() as HWND;
        let b_hwnd = b.hwnd() as HWND;
        let weak_a = Rc::downgrade(&a.state);
        let weak_b = Rc::downgrade(&b.state);
        drop(a);
        assert_eq!(unsafe { IsWindow(a_hwnd) }, 0);
        assert_ne!(unsafe { IsWindow(b_hwnd) }, 0);
        drop(b);
        assert_eq!(unsafe { IsWindow(b_hwnd) }, 0);
        assert!(weak_a.upgrade().is_none());
        assert!(weak_b.upgrade().is_none());
    }
}
