#![cfg_attr(windows, windows_subsystem = "windows")]
//! Windows quota widget.
use naui::{Orientation, Padding, Settings, Sizing, TextColor, TextStyle, Theme};
use quotra_app_core::{CatalogEntry, ProviderState};

#[cfg(windows)] mod native;
#[cfg(windows)] mod sources;
#[cfg(windows)] mod claude_desktop;
#[cfg(windows)] mod persistence;
#[cfg(windows)] mod popup;
#[cfg(windows)] mod menu;
#[cfg(windows)] mod edge_lifecycle;
#[cfg(windows)] mod forecast;
#[cfg(windows)] mod gauge;
#[cfg(windows)] mod delivery;
#[cfg(windows)] mod key_probe;
#[cfg(windows)] mod in_owner_probe;
#[cfg(windows)] mod owned_probe;
#[cfg(windows)] mod isolated_close_probe;
#[cfg(windows)] mod key_lifecycle;
#[cfg(windows)] mod credentials;
#[cfg(windows)] mod synthetic_controller;
#[cfg(windows)] mod tray_icon;
#[cfg(windows)] mod dock;

fn catalog() -> Result<Vec<CatalogEntry>, serde_json::Error> {
    quotra_app_core::parse_catalog(include_str!("../assets/providers.json"))
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Options { pub(crate) smoke: bool, pub(crate) desktop_shell: bool, pub(crate) live: bool, pub(crate) demo: bool, pub(crate) rust_credentials: bool, pub(crate) app: bool, pub(crate) startup: Option<StartupCommand>, pub(crate) claude_home: Option<std::path::PathBuf> }
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StartupCommand { Enable, Disable, Status }
fn options(args: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut result = Options { smoke: false, desktop_shell: false, live: false, demo: false, rust_credentials: false, app: false, startup: None, claude_home: None };
    let mut had_arguments = false;
    for arg in args {
        had_arguments = true;
        match arg.as_str() {
            "--smoke-test" => result.smoke = true,
            "--desktop-shell" => result.desktop_shell = true,
            "--live" => result.live = true,
            "--demo" => result.demo = true,
            "--rust-credentials" => result.rust_credentials = true,
            "--app" => result.app = true,
            "--startup-enable" | "--startup-disable" | "--startup-status" => {
                if result.startup.is_some() { return Err("only one startup command is allowed".into()); }
                result.startup = Some(match arg.as_str() { "--startup-enable" => StartupCommand::Enable, "--startup-disable" => StartupCommand::Disable, _ => StartupCommand::Status });
            }
            _ if arg.starts_with("--claude-home=") => {
                let path = std::path::PathBuf::from(&arg[14..]);
                if !path.is_absolute() || result.claude_home.is_some() { return Err("--claude-home requires one absolute path".into()); }
                result.claude_home = Some(path);
            }
            _ => return Err("unknown argument".into()),
        }
    }
    if !had_arguments {
        result.live = true;
        result.app = true;
        result.desktop_shell = true;
    }
    if result.smoke && (result.desktop_shell || result.live || result.demo || result.app || result.rust_credentials || result.claude_home.is_some()) {
        return Err("--smoke-test cannot be combined with --desktop-shell, --live, --demo, --rust-credentials or --app".into());
    }
    if result.demo && (result.live || result.rust_credentials) {
        return Err("--demo is synthetic-only and cannot be combined with --live".into());
    }
    if result.rust_credentials && !result.live {
        return Err("--rust-credentials requires --live".into());
    }
    if result.claude_home.is_some() && (!result.live || result.demo || result.startup.is_some()) {
        return Err("--claude-home requires --live and cannot be used with demo or startup commands".into());
    }
    if result.startup.is_some() && (result.smoke || result.desktop_shell || result.live || result.demo || result.app || result.rust_credentials) {
        return Err("startup commands cannot be combined with app modes".into());
    }
    Ok(result)
}

fn quota(label: &str, usage: Option<quotra_providers::WindowUsage>) -> String {
    match usage.filter(|u| u.used.is_finite()) {
        None => format!("{label}  ──────────  --"),
        Some(u) => {
            let remaining = (1.0 - u.used.clamp(0.0, 1.0)) * 100.0;
            let filled = (remaining / 10.0).round() as usize;
            format!("{label}  {}{}  {:.0}%", "■".repeat(filled), "□".repeat(10-filled), remaining)
        }
    }
}
fn card_text(s: &ProviderState, enabled: bool) -> (String, String, String) {
    // Only permit known labels; provider snapshots must not inject arbitrary
    // server text or secrets into the window.
    let label = |s: &str| match s { "월간" => "월간", "주간" => "주간", "5시간" => "5시간", "1시간" => "1시간", "세션" => "세션", _ => "사용량" };
    let primary = quota(label(&s.primary_label), s.primary.clone());
    let secondary = quota(label(&s.secondary_label), s.secondary.clone());
    let status = if !enabled { "--live 필요".to_owned() }
        else if s.error.is_some() { "조회 오류 · 이전 값일 수 있음".to_owned() }
        else if !s.linked { "등록 안 됨".to_owned() }
        else if s.updated_at.is_some() { "연결됨".to_owned() }
        else { s.status_text().to_owned() };
    (primary, secondary, status)
}

// Only reconstruct known numeric notes and fixed diagnostics: arbitrary provider
// or server strings can contain secrets and must never be displayed directly.
fn card_detail(s: &ProviderState, enabled: bool) -> String {
    if !enabled { return "실제 조회는 --live로 명시적으로 허용".into(); }
    if let Some(err) = &s.error {
        let e = err.to_lowercase();
        return if e.contains("403") || e.contains("permission") || e.contains("권한") || e.contains("거부") {
            "접근 권한 또는 로그인 상태 확인".into()
        } else if e.contains("429") || e.contains("rate limit") || e.contains("제한") {
            "요청 제한 · 다음 갱신까지 기다리세요".into()
        } else if e.contains("refresh") || e.contains("로그인") || e.contains("credential") || e.contains("토큰") || e.contains("키가") {
            "로그인 또는 자격 증명 확인".into()
        } else if e.contains("network") || e.contains("네트워크") || e.contains("timeout") {
            "네트워크 확인 후 다시 시도".into()
        } else { "조회 실패 · 잠시 후 다시 시도".into() };
    }
    if !s.linked {
        return match s.catalog.id.as_str() {
            "claude" => "Claude 데스크톱 또는 Claude Code 로그인 확인",
            "codex" => "Codex 로그인 확인",
            _ => "저장된 API 키 연결 필요 · 설정 미지원",
        }.into();
    }
    if s.catalog.id.eq_ignore_ascii_case("commandcode") {
        if let Some(rest) = s.note.strip_prefix("월간 크레딧 ") {
            if let Some((amount, _)) = rest.split_once(" 남음") {
                if !amount.is_empty() && amount.len() <= 32 && amount.bytes().all(|b| b.is_ascii_digit() || b == b'.' || b == b'/') {
                    return format!("월간 크레딧 {amount} 남음{}", if s.primary.is_none() { " · 총량 미확인" } else { "" });
                }
            }
        }
    }
    if s.updated_at.is_some() && s.primary.is_none() && s.secondary.is_none() { "사용률 정보 없음".into() } else { String::new() }
}

#[cfg(windows)]
#[derive(Clone)]
struct Card { id: String, demo: bool, primary: naui::Label, secondary: naui::Label, status: naui::Label, detail: naui::Label, forecast: forecast::ForecastControl }
#[cfg(windows)]
impl Card {
    fn render(&self, state: &ProviderState, enabled: bool, history: &quotra_core::UsageHistory, now: chrono::DateTime<chrono::FixedOffset>) {
        if self.forecast.stopped() { return; }
        let (primary, secondary, status) = card_text(state, enabled);
        self.primary.set_text(&primary);
        self.secondary.set_text(&secondary);
        self.status.set_text(&status);
        self.detail.set_text(&card_detail(state, enabled));
        self.forecast.set_model(gauge::model(state, enabled, now));
        let model = if self.demo { forecast::demo_model(state, history, now) } else { forecast::production_model(state, history, now) };
        self.forecast.render(&model);
    }
}
fn main() -> naui::Result<()> {
    // The destructive accepted-close experiment must run in its own process;
    // it intentionally shuts down naui's task registry.
    #[cfg(windows)] if std::env::args().skip(1).eq([isolated_close_probe::ARG]) {
        return owned_probe::accepted_close_blocker();
    }
    let options = options(std::env::args().skip(1)).map_err(|e| naui::Error::new("parse arguments", e))?;
    #[cfg(windows)] if options.smoke {
        let exe = std::env::current_exe().map_err(|e| naui::Error::new("find close probe executable", e.to_string()))?;
        isolated_close_probe::run(&exe).map_err(|e| naui::Error::new("isolated close blocker", e))?;
    }
    if let Some(command) = options.startup {
        #[cfg(windows)] {
            let registry = quotra_app_services::startup::StartupRegistration::new(quotra_app_services::startup::WindowsRustStartupRegistry);
            let exe = std::env::current_exe().map_err(|e| naui::Error::new("startup executable", e.to_string()))?;
            let status = startup_action(&registry, command, &exe).map_err(|e| naui::Error::new("startup registration", e.to_string()))?;
            eprintln!("QuotraRust startup: {status}");
            return Ok(());
        }
        #[cfg(not(windows))] { let _ = command; return Err(naui::Error::new("startup registration", "Windows only")); }
    }
    #[cfg(windows)] if !options.smoke {
        if options.live && options.app {
            use std::os::windows::process::CommandExt;
            if let (Ok(exe), Some(root)) = (std::env::current_exe(), std::env::var_os("SystemRoot")) {
                let script = exe.with_file_name("notify-update.ps1");
                if script.is_file() {
                    let powershell = std::path::PathBuf::from(root)
                        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
                    let _ = std::process::Command::new(powershell)
                        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "RemoteSigned", "-File"])
                        .arg(script)
                        .args(["-CurrentVersion", env!("CARGO_PKG_VERSION")])
                        .creation_flags(0x08000000)
                        .spawn();
                }
            }
        }
        return dock::run(options);
    }
    let entries = catalog().map_err(|e| naui::Error::new("load bundled catalog", e.to_string()))?;
    #[cfg(windows)] let smoke_result = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    #[cfg(windows)] let reported = smoke_result.clone();
    let is_smoke = options.smoke;
    naui::run(Settings::new("quotra-rust-preview"), move |ui| {
        let window = ui.window("Quotra", 974.0, 142.0)?;
        window.set_theme(Theme::Dark)?;
        let root = ui.stack(Orientation::Vertical)?;
        root.set_spacing(4.0);
        root.set_padding(Padding::all(6.0));
        let row = ui.flow()?;
        row.set_sizing(Sizing::fill_width());
        row.set_spacing(8.0, 8.0);
        #[cfg(windows)] let mut cards = Vec::new();
        let mut count = 0;
        for provider in entries.iter().filter(|p| p.enabled) {
            let cell = ui.stack(Orientation::Vertical)?;
            cell.set_sizing(Sizing::new().width(naui::Length::Fixed(232.0)));
            cell.set_spacing(1.0);
            #[cfg(windows)] let gauge = quotra_gauge_ui::GaugeCell::new(ui, gauge::model(&ProviderState::new(provider.clone(), false), false, chrono::Local::now().fixed_offset()), quotra_gauge_ui::Appearance::FollowCanvas)?;
            let primary = ui.label("")?;
            primary.set_color(TextColor::Accent);
            let secondary = ui.label("")?;
            let forecast_label = ui.label("")?;
            forecast_label.set_style(TextStyle::Caption);
            // Hover text can be longer than the fixed card width. Let the card
            // grow and the enclosing scroll view handle overflow, rather than clip.
            forecast_label.set_wrap(true);
            let status = ui.label("")?;
            status.set_color(TextColor::Secondary);
            status.set_style(TextStyle::Caption);
            let detail = ui.label("")?;
            detail.set_color(TextColor::Secondary);
            detail.set_style(TextStyle::Caption);
            detail.set_wrap(true);
            #[cfg(windows)] cell.append(gauge.widget());
            cell.append(&primary); cell.append(&forecast_label); cell.append(&secondary); cell.append(&status); cell.append(&detail);
            // The Canvas paints the visible identity, gauge, forecast and hover text.
            // Keep the semantic labels for the existing tests and accessibility
            // readbacks, but do not duplicate them in the compact bar.
            primary.set_visible(false); forecast_label.set_visible(false); secondary.set_visible(false); status.set_visible(false); detail.set_visible(false);
            #[cfg(windows)] let forecast = forecast::ForecastControl::new(ui, &window, options.smoke, &cell, forecast_label, primary.clone(), gauge)?;
            row.append(&cell);
            #[cfg(windows)] cards.push(Card { id: provider.id.clone(), demo: options.demo, primary, secondary, status, detail, forecast });
            count += 1;
        }
        if count == 0 { row.append(&ui.label("표시할 프로바이더가 없습니다")?); }
        root.append(&row);
        if options.rust_credentials {
            let mode = ui.label("Rust 자격 증명 모드 · 키 설정 UI 미지원")?;
            mode.set_wrap(true);
            root.append(&mode);
        }
        // Report the preference without changing the framework-owned backdrop.
        let background_status = ui.label("")?;
        background_status.set_wrap(true);
        background_status.set_visible(options.smoke);
        if options.smoke { root.append(&background_status); }
        #[cfg(windows)] if options.smoke { owned_probe::smoke(ui)?; key_probe::hidden_smoke(ui)?; }
        let controls = ui.flow()?;
        controls.set_sizing(Sizing::fill_width());
        controls.set_spacing(6.0, 4.0);
        let pin = ui.button("고정")?;
        if options.app || options.demo { controls.append(&pin); }
        let topmost = ui.button("항상 위")?;
        let theme = ui.button("테마")?;
        if options.app || options.demo { controls.append(&topmost); controls.append(&theme); }
        let hide = ui.button("숨김")?;
        if options.app || options.demo { controls.append(&hide); }
        let settings = ui.button("설정")?;
        controls.append(&settings);
        let refresh = ui.button("새로고침")?;
        controls.append(&refresh);
        let exit = ui.button("종료")?; controls.append(&exit);
        let notice = ui.label(if options.demo { "시연용 데이터 · Rust 포트 실제 실행" } else { "" })?;
        notice.set_wrap(true);
        notice.set_style(TextStyle::Caption);
        notice.set_color(TextColor::Secondary);
        root.append(&controls);
        root.append(&notice);
        let scroll = ui.scroll()?;
        scroll.set_sizing(Sizing::fill());
        scroll.set_policy(naui::ScrollPolicy::Auto, naui::ScrollPolicy::Auto);
        scroll.set_child(&root);
        window.set_child(&scroll);
        #[cfg(windows)] native::install(ui, &window, &root, &exit, &pin, &topmost, &theme, &hide, &settings, &refresh, &notice, &background_status, entries, cards, options.clone(), reported.clone())?;
        #[cfg(not(windows))] { let _ = (ui, exit, count, options); return Err(naui::Error::new("start preview", "Windows only")); }
        #[cfg(windows)] Ok(())
    })?;
    #[cfg(windows)] if is_smoke && !smoke_result.load(std::sync::atomic::Ordering::Acquire) {
        return Err(naui::Error::new("run hidden smoke", "UI, synthetic provider, or sampling checks did not complete"));
    }
    Ok(())
}

#[cfg(windows)]
fn startup_action<R: quotra_app_services::startup::StartupRegistry>(registry: &quotra_app_services::startup::StartupRegistration<R>, command: StartupCommand, exe: &std::path::Path) -> std::io::Result<&'static str> {
    match command {
        StartupCommand::Enable => registry.set_rust_enabled(true, Some(exe))?,
        StartupCommand::Disable => registry.set_rust_enabled(false, None)?,
        StartupCommand::Status => {},
    }
    Ok(if registry.command()?.is_some() { "enabled (a value is present; command may differ)" } else { "disabled" })
}

#[cfg(test)] mod tests {
    use super::*;
    #[test] fn bundled_catalog() { assert_eq!(catalog().unwrap().iter().filter(|p| p.enabled).count(), 4); }
    #[test] fn isolated_modes() {
        let default = options([]).unwrap();
        assert!(default.live && default.app && default.desktop_shell);
        assert!(!options(["--live".into()]).unwrap().rust_credentials);
        assert!(options(["--rust-credentials".into()]).is_err());
        assert!(options(["--smoke-test".into(), "--live".into(), "--rust-credentials".into()]).is_err());
        assert!(options(["--live".into(), "--rust-credentials".into()]).unwrap().rust_credentials);
        assert!(options(["--smoke-test".into(), "--live".into()]).is_err());
        assert!(options(["--smoke-test".into(), "--desktop-shell".into()]).is_err());
        assert!(options(["--smoke-test".into(), "--app".into()]).is_err());
        assert!(options(["--unknown".into()]).is_err());
        assert!(options(["--live".into(), "--claude-home=relative".into()]).is_err());
        assert!(options(["--claude-home=C:\\trusted".into()]).is_err());
        #[cfg(windows)] {
            let parsed = options(["--live".into(), "--claude-home=C:\\trusted".into()]).unwrap();
            assert!(parsed.claude_home.unwrap().is_absolute());
            assert!(options(["--live".into(), "--claude-home=C:\\one".into(), "--claude-home=C:\\two".into()]).is_err());
        }
        #[cfg(windows)] {
            assert!(options([isolated_close_probe::ARG.into(), "--live".into()]).is_err());
            assert!(options([isolated_close_probe::ARG.into(), "--smoke-test".into()]).is_err());
        }
        assert!(!options(["synthetic-private-argument".into()]).unwrap_err().contains("synthetic-private-argument"));
        assert_eq!(options(["--startup-enable".into()]).unwrap().startup, Some(StartupCommand::Enable));
        assert!(options(["--startup-enable".into(), "--live".into()]).is_err());
        assert!(options(["--startup-enable".into(), "--startup-disable".into()]).is_err());
    }
    #[cfg(windows)]
    #[test] fn startup_commands_only_change_the_fake_rust_entry() {
        use quotra_app_services::startup::{StartupRegistration, StartupRegistry, RUST_VALUE_NAME, VALUE_NAME};
        use std::{cell::{Cell, RefCell}, collections::BTreeMap, ffi::{OsStr, OsString}, io, rc::Rc};
        struct Fake { values: Rc<RefCell<BTreeMap<&'static str, OsString>>>, fail: Cell<bool> }
        impl StartupRegistry for Fake {
            fn read(&self) -> io::Result<Option<OsString>> { if self.fail.get() { return Err(io::Error::other("read failure")); } Ok(self.values.borrow().get(RUST_VALUE_NAME).cloned()) }
            fn write(&self, value: &OsStr) -> io::Result<()> { if self.fail.get() { return Err(io::Error::other("write failure")); } self.values.borrow_mut().insert(RUST_VALUE_NAME, value.into()); Ok(()) }
            fn delete(&self) -> io::Result<()> { if self.fail.get() { return Err(io::Error::other("delete failure")); } self.values.borrow_mut().remove(RUST_VALUE_NAME); Ok(()) }
        }
        assert_ne!(VALUE_NAME, RUST_VALUE_NAME);
        let values = Rc::new(RefCell::new(BTreeMap::from([(VALUE_NAME, OsString::from("original command"))])));
        let registry = StartupRegistration::new(Fake { values: values.clone(), fail: Cell::new(false) });
        let exe = std::env::current_exe().unwrap().parent().unwrap().join("Quotra Rust.exe");
        assert_eq!(startup_action(&registry, StartupCommand::Status, &exe).unwrap(), "disabled");
        assert!(startup_action(&registry, StartupCommand::Enable, &exe).unwrap().starts_with("enabled"));
        let expected = format!("\"{}\" --app --live --desktop-shell", exe.display());
        assert_eq!(values.borrow().get(RUST_VALUE_NAME), Some(&OsString::from(expected)));
        assert_eq!(values.borrow().get(VALUE_NAME), Some(&OsString::from("original command")));
        registry.registry().fail.set(true);
        assert!(startup_action(&registry, StartupCommand::Enable, &exe).is_err());
        assert!(startup_action(&registry, StartupCommand::Disable, &exe).is_err());
        assert!(startup_action(&registry, StartupCommand::Status, &exe).is_err());
        registry.registry().fail.set(false);
        assert_eq!(startup_action(&registry, StartupCommand::Disable, &exe).unwrap(), "disabled");
        assert_eq!(startup_action(&registry, StartupCommand::Disable, &exe).unwrap(), "disabled");
        assert_eq!(values.borrow().get(VALUE_NAME), Some(&OsString::from("original command")));
    }
    #[test] fn quota_displays_remaining_and_unknown_distinctly() {
        use quotra_providers::WindowUsage;
        assert!(quota("월간", Some(WindowUsage {used: 0.25, resets_at: None})).ends_with("75%"));
        assert!(quota("월간", None).ends_with("--"));
        assert!(quota("월간", Some(WindowUsage {used: 1.0, resets_at: None})).ends_with("0%"));
    }
    #[test] fn provider_status_and_details_are_safe_and_not_inferred_from_windows() {
        let entry = CatalogEntry { id: "commandcode".into(), ..Default::default() };
        let mut state = ProviderState::new(entry, true);
        assert_eq!(card_text(&state, true).2, "조회 중");
        let snapshot = quotra_providers::ProviderSnapshot { note: Some("월간 크레딧 12.5 남음 · 월간 총량을 확인할 수 없어 사용률을 표시하지 않습니다".into()), ..Default::default() };
        assert!(state.apply(state.revision(), snapshot, chrono::Utc::now()));
        assert_eq!(card_text(&state, true).2, "연결됨");
        assert_eq!(card_detail(&state, true), "월간 크레딧 12.5 남음 · 총량 미확인");
        state.primary_label = "secret-key-123".into();
        state.note = "월간 크레딧 secret-key-123 남음".into();
        assert!(!format!("{:?} {}", card_text(&state, true), card_detail(&state, true)).contains("secret-key-123"));
        state.error = Some("HTTP 403 secret-key-123".into());
        assert_eq!(card_detail(&state, true), "접근 권한 또는 로그인 상태 확인");
        assert!(!card_detail(&state, true).contains("secret-key-123"));
        let rev = state.revision();
        assert!(state.fail(rev, "private-token".into(), true));
        assert_eq!(card_text(&state, true).2, "등록 안 됨");
        assert!(!card_detail(&state, true).contains("private-token"));
        assert_eq!(card_text(&state, false).2, "--live 필요");
    }
}
