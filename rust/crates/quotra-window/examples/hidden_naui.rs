//! Optional Windows App SDK integration probe; never shows its WinUI window.
#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use quotra_window::{primary_monitor, widget_client_size, WidgetWindow};
    use windows_core::Interface;
    naui_windows::run_for_test(|ui| {
        let window = ui.window("Quotra hidden widget probe", 340.0, 80.0)?;
        let native = window
            .native_window()
            .cast::<naui_winui3::IWindowNative>()
            .expect("IWindowNative");
        // The native window remains alive until after the wrapper's last use.
        let hwnd = unsafe { native.WindowHandle() }.expect("HWND");
        let widget = unsafe { WidgetWindow::from_raw(hwnd.0) }.expect("per-monitor WinUI HWND");
        assert!(!widget.is_visible().expect("initial visibility"));
        widget
            .configure_chrome(false)
            .expect("configure hidden WinUI chrome");
        let monitor = primary_monitor().expect("primary monitor");
        let size = widget_client_size(0, 0.0, 0.0, monitor.dpi).unwrap();
        let placement = widget
            .place(monitor, size, 14.0)
            .expect("place hidden WinUI window");
        widget.set_topmost(true).expect("topmost");
        widget.set_topmost(false).expect("not topmost");
        widget.hide().expect("hide");
        assert!(!widget.is_visible().expect("visibility"));
        println!("hidden WinUI: dpi={}, placement={placement:?}", monitor.dpi);
        Ok(())
    })?;
    Ok(())
}
#[cfg(not(windows))]
fn main() {
    eprintln!("Windows only");
}
