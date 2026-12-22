//! The HTML-referenced AI Quota Bar UI. The visible surface is composed of
//! two small native windows (bar and detail flyout) so the desktop stays
//! visible around it; no decorative full-size backdrop is drawn.
use crate::Options;
use chrono::{DateTime, Utc};
use naui::{Align, Canvas, Color, Painter, Path, Point, Rect, Settings, Sizing, Theme, Window};
use naui::windows::Widget as _;
use quotra_app_core::{CatalogEntry, ProviderState};
use quotra_core::{ForecastOptions, ForecastStatus, UsageHistory, UsageWindow};
use quotra_runtime::{Clock, Coordinator};
use quotra_shell::{ShellEvent, ShellOptions, SystemMessageSink, TrayCommand};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, GetWindowRect, SetForegroundWindow,
    SetWindowPos, TrackPopupMenuEx, HWND_TOPMOST, MF_SEPARATOR, MF_STRING, SWP_NOACTIVATE,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_NULL,
};
use windows_core::Interface;

fn error(context: &'static str, detail: impl std::fmt::Display) -> naui::Error {
    naui::Error::new(context, detail.to_string())
}

const BAR_H: f64 = 54.0;
const TIP_W: f64 = 254.0;
const TIP_H: f64 = 184.0;
const GAP: f64 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level { Normal, Warning, Danger, Empty }

#[derive(Clone, Copy, Debug)]
enum Depletion {
    Unavailable,
    Collecting,
    Idle,
    Estimate { minutes: i64, rate: f64, resets_first: bool },
}

#[derive(Clone, Debug)]
struct Provider {
    id: String,
    name: String,
    session: Option<f64>,
    weekly: Option<f64>,
    reset_at: Option<DateTime<Utc>>,
    depletion: Depletion,
    statusline: bool,
    last_known: bool,
    desktop: Option<DesktopReading>,
}

#[derive(Clone, Copy, Debug)]
struct DesktopReading {
    captured_at: DateTime<Utc>,
    session_reset: Option<DateTime<Utc>>,
    weekly_reset: Option<DateTime<Utc>>,
}

impl DesktopReading {
    fn rows(self, now: DateTime<Utc>) -> [(&'static str, String); 3] {
        let countdown = |reset: Option<DateTime<Utc>>| reset.filter(|at| *at > now)
            .map(|at| format!("{} 후", reset_duration(((at - now).num_seconds() + 59) / 60)))
            .unwrap_or_else(|| "—".into());
        let age = match (now - self.captured_at).num_minutes() {
            0 => "방금".into(),
            minutes => format!("{minutes}분 전"),
        };
        [
            ("5시간 초기화", countdown(self.session_reset)),
            ("주간 초기화", countdown(self.weekly_reset)),
            ("마지막 측정", age),
        ]
    }
}
impl Provider {
    fn remaining(&self) -> Option<f64> { self.session.or(self.weekly) }
    fn level(&self) -> Level {
        let Some(value) = self.remaining() else { return Level::Empty; };
        if value <= 0.0 { Level::Empty }
        else if value <= 0.10 { Level::Danger }
        else if value <= 0.20 { Level::Warning }
        else { Level::Normal }
    }
    fn reset_minutes(&self, now: DateTime<Utc>) -> Option<i64> {
        let at = self.reset_at?;
        Some(((at - now).num_seconds() as f64 / 60.0).max(0.0).round() as i64)
    }
}

#[derive(Clone)]
struct Row { x: f64, width: f64, name_x: f64, battery_x: f64, remaining_right: f64 }

#[derive(Clone)]
struct Layout { width: f64, rows: Vec<Row>, pin_x: f64, scale: f64 }

fn text_width(text: &str, size: f64) -> f64 {
    // Reserve a little more than the average glyph width: provider names use
    // proportional fonts and can contain wide ASCII letters such as W and M.
    text.chars().map(|c| if c.is_ascii() { size * 0.72 } else { size * 1.05 }).sum()
}

fn compute_layout(providers: &[Provider]) -> Layout {
    let mut x = 4.0;
    let mut rows = Vec::new();
    for (index, provider) in providers.iter().enumerate() {
        let name_w = text_width(&provider.name, 17.0).max(20.0);
        let width = 18.0 + name_w + 10.0 + 33.0 + 12.0 + 43.0 + 8.0;
        let name_x = x + 10.0;
        let battery_x = name_x + name_w + 10.0;
        let remaining_right = battery_x + 33.0 + 12.0 + 43.0;
        rows.push(Row { x, width, name_x, battery_x, remaining_right });
        x += width;
        if index + 1 < providers.len() {
            x += 2.0;
        }
    }
    if providers.is_empty() { x = 226.0; }
    x += 3.0;
    let pin_x = x;
    x += 29.0 + 3.0;
    Layout { width: x.max(120.0), rows, pin_x, scale: 1.0 }
}

fn fit_scale(width: f64, work_width: i32, dpi: u32) -> f64 {
    if width <= 0.0 || !width.is_finite() || work_width <= 0 || dpi == 0 { return 1.0; }
    let available = (f64::from(work_width) * 96.0 / f64::from(dpi) - 16.0).max(1.0);
    (available / width).min(1.0)
}

#[cfg(test)]
mod layout_tests {
    use super::{fit_scale, has_visible_quota};
    use quotra_app_core::{CatalogEntry, ProviderState};
    use quotra_providers::WindowUsage;

    #[test]
    fn narrow_and_high_dpi_work_areas_fit_the_whole_bar() {
        for (pixels, dpi) in [(1366, 96), (1366, 144), (1920, 192), (800, 96)] {
            let logical_width = f64::from(pixels) * 96.0 / f64::from(dpi);
            let scale = fit_scale(1000.0, pixels, dpi);
            assert!(scale > 0.0 && scale <= 1.0);
            assert!(1000.0 * scale <= logical_width - 16.0 + f64::EPSILON);
        }
        assert_eq!(fit_scale(500.0, 1920, 96), 1.0);
    }

    #[test]
    fn only_linked_enabled_providers_with_finite_quota_are_visible() {
        let mut provider = ProviderState::new(CatalogEntry::default(), false);
        provider.primary = Some(WindowUsage { used: 0.25, resets_at: None });
        let now = chrono::Utc::now();
        assert!(!has_visible_quota(&provider, now));
        provider.linked = true;
        assert!(has_visible_quota(&provider, now));
        provider.primary.as_mut().unwrap().used = f64::NAN;
        assert!(!has_visible_quota(&provider, now));
        provider.secondary = Some(WindowUsage { used: 0.5, resets_at: None });
        assert!(has_visible_quota(&provider, now));
        provider.catalog.enabled = false;
        assert!(!has_visible_quota(&provider, now));
    }
}

fn has_visible_quota(provider: &ProviderState, now: DateTime<Utc>) -> bool {
    provider.catalog.enabled && provider.linked
        && [&provider.primary, &provider.secondary].iter().any(|usage| visible_window(provider, usage.as_ref(), now).is_some())
}

fn is_claude_statusline(provider: &ProviderState) -> bool {
    provider.catalog.id == "claude" && provider.note == quotra_claude_source::fallback::STATUSLINE_NOTE
}

fn is_claude_desktop(provider: &ProviderState) -> bool {
    provider.catalog.id == "claude" && provider.note == crate::claude_desktop::NOTE
}

fn claude_last_known(provider: &ProviderState) -> bool {
    provider.catalog.id == "claude"
        && (provider.error.is_some() || provider.note == quotra_claude_source::fallback::CACHED_NOTE)
}

fn visible_window<'a>(provider: &ProviderState, usage: Option<&'a quotra_providers::WindowUsage>, now: DateTime<Utc>) -> Option<&'a quotra_providers::WindowUsage> {
    let usage = usage.filter(|window| window.used.is_finite())?;
    if is_claude_desktop(provider) {
        let age = now - provider.updated_at?;
        if age < chrono::Duration::zero() || age > crate::claude_desktop::MAX_AGE
            || usage.resets_at.is_some_and(|at| at <= now) { return None; }
    } else if claude_last_known(provider) {
        if now - provider.updated_at? > quotra_claude::statusline::MAX_CACHE_AGE
            || usage.resets_at.is_none_or(|at| at <= now) { return None; }
    } else if is_claude_statusline(provider) {
        let captured = provider.updated_at?;
        if now - captured > quotra_claude::statusline::MAX_SAMPLE_AGE || usage.resets_at.is_none_or(|at| at <= now) {
            return None;
        }
    }
    Some(usage)
}

fn dark_palette() -> (Color, Color, Color, Color, Color, Color) {
    (Color::rgb(0x1e,0x1f,0x21), Color::rgb(0x29,0x2a,0x2c), Color::rgb(0xf5,0xf5,0xf5), Color::rgb(0xa8,0xa9,0xae), Color::rgb(0x30,0x30,0x33), Color::rgb(0x3a,0x3a,0x3d))
}
fn light_palette() -> (Color, Color, Color, Color, Color, Color) {
    (Color::rgb(0xfa,0xfa,0xfc), Color::rgb(0xd8,0xd8,0xdd), Color::rgb(0x20,0x20,0x20), Color::rgb(0x60,0x60,0x65), Color::rgb(0xf1,0xf1,0xf5), Color::rgb(0xe8,0xe8,0xed))
}
fn level_color(level: Level, dark: bool) -> Color {
    match (level, dark) {
        (Level::Normal, true) => Color::rgb(0x60,0xcd,0xff),
        (Level::Normal, false) => Color::rgb(0x00,0x67,0xc0),
        (Level::Warning, true) => Color::rgb(0xfc,0xe1,0x00),
        (Level::Warning, false) => Color::rgb(0x89,0x64,0x00),
        (Level::Danger, true) => Color::rgb(0xff,0x99,0xa4),
        (Level::Danger, false) => Color::rgb(0xc4,0x2b,0x1c),
        (Level::Empty, true) => Color::rgb(0x96,0x96,0x96),
        (Level::Empty, false) => Color::rgb(0x73,0x73,0x73),
    }
}
fn accent(dark: bool) -> Color { if dark { Color::rgb(0x60,0xcd,0xff) } else { Color::rgb(0x00,0x67,0xc0) } }

fn rounded(rect: Rect, radius: f64) -> Path {
    let (x, y, w, h) = (rect.x, rect.y, rect.width.max(0.0), rect.height.max(0.0));
    let r = radius.min(w / 2.0).min(h / 2.0);
    let k = 0.552_284_749_830_793_6;
    Path::new()
        .move_to(Point::new(x + r, y))
        .line_to(Point::new(x + w - r, y))
        .cubic_to(Point::new(x + w - r + k*r, y), Point::new(x+w, y+r-k*r), Point::new(x+w, y+r))
        .line_to(Point::new(x+w, y+h-r))
        .cubic_to(Point::new(x+w, y+h-r+k*r), Point::new(x+w-r+k*r, y+h), Point::new(x+w-r, y+h))
        .line_to(Point::new(x+r, y+h))
        .cubic_to(Point::new(x+r-k*r, y+h), Point::new(x, y+h-r+k*r), Point::new(x, y+h-r))
        .line_to(Point::new(x, y+r))
        .cubic_to(Point::new(x, y+r-k*r), Point::new(x+r-k*r, y), Point::new(x+r, y))
        .close()
}
fn fill_round(p: &mut Painter, rect: Rect, radius: f64, color: Color) {
    if rect.width > 0.0 && rect.height > 0.0 { p.fill_path(&rounded(rect, radius), color); }
}
fn stroke_round(p: &mut Painter, rect: Rect, radius: f64, color: Color, width: f64) {
    let inset = Rect::new(rect.x+0.5, rect.y+0.5, rect.width-1.0, rect.height-1.0);
    if inset.width > 0.0 && inset.height > 0.0 { p.stroke_path(&rounded(inset, radius), color, width); }
}
fn fill_rect(p: &mut Painter, rect: Rect, color: Color) {
    if rect.width > 0.0 && rect.height > 0.0 { p.fill_path(&Path::new().move_to(Point::new(rect.x,rect.y)).line_to(Point::new(rect.x+rect.width,rect.y)).line_to(Point::new(rect.x+rect.width,rect.y+rect.height)).line_to(Point::new(rect.x,rect.y+rect.height)).close(), color); }
}
fn stroke_line(p: &mut Painter, x1: f64, y1: f64, x2: f64, y2: f64, color: Color, width: f64) {
    p.stroke_path(&Path::new().move_to(Point::new(x1,y1)).line_to(Point::new(x2,y2)), color, width);
}

fn battery(p: &mut Painter, x: f64, y: f64, value: Option<f64>, color: Color, muted: Color) {
    let outline = Rect::new(x, y+2.0, 29.0, 14.0);
    p.stroke_path(&rounded(outline, 2.5), muted, 1.05);
    fill_round(p, Rect::new(x+30.0, y+7.0, 2.0, 4.0), 0.7, muted);
    if let Some(value) = value.filter(|v| v.is_finite()) {
        let width = 24.0 * value.clamp(0.0, 1.0);
        fill_round(p, Rect::new(x+2.5, y+4.5, width, 9.0), 0.8, color);
    }
}

fn draw_bar(p: &mut Painter, providers: &[Provider], layout: &Layout, state: &ViewState) {
    let dark = state.dark;
    let (surface, border, _fg, muted, hover, _divider) = if dark { dark_palette() } else { light_palette() };
    fill_round(p, Rect::new(0.0,0.0,layout.width,BAR_H), 12.0, surface);
    stroke_round(p, Rect::new(0.0,0.0,layout.width,BAR_H), 12.0, border, 1.0);
    if providers.is_empty() {
        p.set_text_align(Align::Center);
        p.text("연결된 쿼타가 없습니다", Point::new(layout.pin_x / 2.0, 19.0), 14.0, muted);
    }
    for (index, provider) in providers.iter().enumerate() {
        let Some(row) = layout.rows.get(index) else { continue; };
        let active = state.hovered == Some(index) || state.detail == Some(index);
        if active { fill_round(p, Rect::new(row.x,5.0,row.width,44.0), 7.0, hover); }
        p.set_text_align(Align::Start);
        let name_color = if dark { Color::rgb(0xe4,0xe4,0xe4) } else { Color::rgb(0x20,0x20,0x20) };
        p.text(&provider.name, Point::new(row.name_x, 18.0), 17.0, name_color);
        p.text(&provider.name, Point::new(row.name_x + 0.25, 18.0), 17.0, name_color);
        let level = provider.level();
        let color = if provider.last_known { muted } else { level_color(level, dark) };
        battery(p, row.battery_x, 18.0, provider.remaining(), color, muted);
        let remaining = provider.remaining().map(|v| format!("{:.0}%", (v*100.0).round())).unwrap_or_else(|| "—".into());
        p.set_text_align(Align::End);
        p.text(&remaining, Point::new(row.remaining_right, 18.0), 17.0, color);
        p.text(&remaining, Point::new(row.remaining_right + 0.25, 18.0), 17.0, color);
    }
    let pin_hover = state.hovered_pin;
    if pin_hover { fill_round(p, Rect::new(layout.pin_x,5.0,29.0,44.0), 7.0, hover); }
    draw_pin(p, layout.pin_x + 14.5, 27.0, state.pinned, accent(dark));
}

fn draw_pin(p: &mut Painter, cx: f64, cy: f64, pinned: bool, color: Color) {
    p.save();
    p.translate(cx, cy);
    if !pinned { p.rotate(-35.0_f64.to_radians()); }
    let path = Path::new()
        .move_to(Point::new(-2.0,-8.0)).line_to(Point::new(2.0,-8.0)).line_to(Point::new(1.0,-2.0))
        .line_to(Point::new(4.0,1.0)).line_to(Point::new(4.0,3.0)).line_to(Point::new(-4.0,3.0))
        .line_to(Point::new(-4.0,1.0)).line_to(Point::new(-1.0,-2.0)).close();
    p.stroke_path(&path, color, 1.2);
    stroke_line(p, 0.0, 3.0, 0.0, 9.0, color, 1.2);
    p.restore();
}

fn eta_text(provider: &Provider) -> String {
    if provider.remaining() == Some(0.0) { return "소진됨".into(); }
    match provider.depletion {
        Depletion::Estimate { minutes, .. } => format!("약 {}", reset_duration(minutes)),
        Depletion::Collecting => "측정 중".into(),
        Depletion::Idle => "소모 속도 낮음".into(),
        Depletion::Unavailable => "—".into(),
    }
}
fn reset_duration(minutes: i64) -> String {
    let minutes = minutes.max(0);
    let units = [(minutes / 1440, "일"), (minutes / 60 % 24, "시간"), (minutes % 60, "분")];
    if minutes == 0 { return "0분".into(); }
    units.into_iter().filter(|(value, _)| *value > 0)
        .map(|(value, unit)| format!("{value}{unit}"))
        .collect::<Vec<_>>().join(" ")
}
fn status_name(level: Level) -> &'static str {
    match level { Level::Normal => "정상", Level::Warning => "주의", Level::Danger => "소진 임박", Level::Empty => "소진" }
}
fn draw_tip(p: &mut Painter, provider: &Provider, state: &ViewState) {
    let dark = state.dark;
    let (surface, border, fg, muted, _hover, divider) = if dark { dark_palette() } else { light_palette() };
    fill_round(p, Rect::new(0.0,0.0,TIP_W,TIP_H), 8.0, surface);
    stroke_round(p, Rect::new(0.0,0.0,TIP_W,TIP_H), 8.0, border, 1.0);
    let level = provider.level();
    let color = level_color(level, dark);
    let status = if provider.session.is_none() && provider.weekly.is_none() { "조회 중" } else { status_name(level) };
    p.set_text_align(Align::Start);
    p.text(&provider.name, Point::new(12.0, 10.0), 13.0, fg);
    p.set_text_align(Align::End);
    let status = if state.demo { format!("예시 · {status}") }
        else if provider.desktop.is_some() { format!("데스크톱 · {status}") }
        else if provider.last_known { "마지막 측정값".to_owned() }
        else if matches!(provider.depletion, Depletion::Estimate { resets_first: true, .. }) { format!("초기화 우선 · {status}") }
        else if provider.statusline { format!("상태줄 · {status}") }
        else { status.to_owned() };
    p.text(&status, Point::new(TIP_W-12.0, 12.0), 11.0, color);
    p.set_text_align(Align::Start);
    let session_label = if provider.id == "claude" { "5시간 잔여량" } else { "세션 잔여량" };
    p.text(session_label, Point::new(12.0, 37.0), 11.0, muted);
    p.set_text_align(Align::End);
    p.text(&percent_text(provider.session), Point::new(TIP_W-12.0, 37.0), 11.0, fg);
    fill_round(p, Rect::new(12.0,58.0,TIP_W-24.0,4.0), 2.0, divider);
    fill_round(p, Rect::new(12.0,58.0,(TIP_W-24.0)*provider.session.unwrap_or_default().clamp(0.0,1.0),4.0), 2.0, color);
    p.set_text_align(Align::Start);
    p.text("주간 잔여량", Point::new(12.0, 67.0), 11.0, muted);
    p.set_text_align(Align::End);
    p.text(&percent_text(provider.weekly), Point::new(TIP_W-12.0, 67.0), 11.0, fg);
    fill_round(p, Rect::new(12.0,87.0,TIP_W-24.0,4.0), 2.0, divider);
    fill_round(p, Rect::new(12.0,87.0,(TIP_W-24.0)*provider.weekly.unwrap_or_default().clamp(0.0,1.0),4.0), 2.0, accent(dark));
    fill_rect(p, Rect::new(12.0,104.0,TIP_W-24.0,1.0), divider);
    let rate = match provider.depletion {
        Depletion::Estimate { rate, .. } => format_rate(rate),
        _ => "—".into(),
    };
    let rows = if let Some(reading) = provider.desktop {
        reading.rows(state.now)
    } else { [
        ("예상 소진까지", eta_text(provider)),
        ("쿼터 초기화", provider.reset_minutes(state.now).map(|m| format!("{} 후", reset_duration(m))).unwrap_or_else(|| "정보 없음".into())),
        ("현재 소모 속도", rate),
    ] };
    for (i, (label, value)) in rows.iter().enumerate() {
        let y = 115.0 + i as f64 * 21.0;
        p.set_text_align(Align::Start);
        p.text(label, Point::new(12.0,y), 11.0, muted);
        p.set_text_align(Align::End);
        p.text(value, Point::new(TIP_W-12.0,y), 11.0, fg);
    }
    p.set_text_align(Align::Start);

}
fn format_rate(rate: f64) -> String {
    if (rate.fract()).abs() < 0.05 { format!("{:.0}%p/h", rate) } else { format!("{:.1}%p/h", rate) }
}
fn percent_text(value: Option<f64>) -> String {
    value.map(|v| format!("{:.0}%", (v * 100.0).round())).unwrap_or_else(|| "—".into())
}

struct ViewState {
    providers: Vec<Provider>,
    now: DateTime<Utc>,
    pinned: bool,
    open: bool,
    dark: bool,
    hovered: Option<usize>,
    hovered_pin: bool,
    detail: Option<usize>,
    locked: bool,
    tip_hovered: bool,
    demo: bool,
}
impl ViewState {
    fn new(demo: bool, pinned: bool, dark: bool) -> Self {
        Self { providers: Vec::new(), now: Utc::now(), pinned, open: false, dark, hovered: None, hovered_pin: false, detail: None, locked: false, tip_hovered: false, demo }
    }
}

fn initial_providers(entries: &[CatalogEntry]) -> Vec<Provider> {
    entries.iter().filter(|entry| entry.enabled).map(|entry| Provider {
        id: entry.id.clone(), name: entry.name.clone(), session: None, weekly: None,
        reset_at: None, depletion: Depletion::Unavailable, statusline: false, last_known: false, desktop: None,
    }).collect()
}

fn provider_view(state: &ProviderState, history: Option<&LiveHistory>, now: DateTime<Utc>, demo: bool) -> Provider {
    let secondary = visible_window(state, state.secondary.as_ref(), now);
    let primary = visible_window(state, state.primary.as_ref(), now);
    let (session, weekly) = if state.catalog.id == "claude" {
        match state.primary_label.as_str() {
            "5시간" => (primary, None),
            _ => (secondary, primary),
        }
    } else {
        (secondary.or(primary), primary)
    };
    let desktop = state.updated_at.filter(|_| is_claude_desktop(state)).map(|captured_at| DesktopReading {
        captured_at,
        session_reset: session.and_then(|w| w.resets_at),
        weekly_reset: weekly.and_then(|w| w.resets_at),
    });
    let remaining = |window: &quotra_providers::WindowUsage| (1.0 - window.used).clamp(0.0, 1.0);
    let (session, weekly) = (session.map(remaining), weekly.map(remaining));
    let reset_at = secondary.or(primary).and_then(|u| u.resets_at);
    let depletion = if demo {
        let rate = crate::sources::demo_session_rate(&state.catalog.id);
        match session.or(weekly).filter(|_| rate > 0.0) {
            Some(remaining) => {
                let minutes = ((remaining * 6_000.0 / rate).round() as i64).max(1);
                let resets_first = reset_at.is_some_and(|at| (at - now).num_minutes() <= minutes);
                Depletion::Estimate { minutes, rate, resets_first }
            }
            None => Depletion::Unavailable,
        }
    } else {
        history.map_or(Depletion::Unavailable, |history| history.forecast(state, now))
    };
    Provider {
        id: state.catalog.id.clone(), name: state.catalog.name.clone(), session, weekly,
        reset_at, depletion, statusline: is_claude_statusline(state),
        last_known: claude_last_known(state) || desktop.is_some_and(|d| now - d.captured_at > quotra_claude::statusline::MAX_SAMPLE_AGE),
        desktop,
    }
}

fn live_account(state: &ProviderState) -> Option<&str> {
    if !state.linked { return None; }
    let key = state.history_key.as_deref()?;
    let prefix = match state.catalog.id.as_str() {
        "claude" => "claude-local-",
        "opencode-go" => "opencode-local-",
        "codex" if key.starts_with("codex-app-local-") => "codex-app-local-",
        "codex" => "codex-local-",
        _ => return None,
    };
    key.strip_prefix(prefix)?.parse::<u64>().ok()?;
    Some(key)
}

#[derive(Default)]
struct LiveHistory {
    account: String,
    windows: HashMap<UsageWindow, WindowHistory>,
}

#[derive(Default)]
struct WindowHistory {
    label: String,
    resets_at: Option<DateTime<Utc>>,
    latest: Option<quotra_core::UsagePoint>,
    points: UsageHistory,
}

impl LiveHistory {
    fn observe(&mut self, state: &ProviderState) {
        if !state.catalog.enabled || !state.linked || state.updated_at.is_none() || is_claude_desktop(state) {
            *self = Self::default();
            return;
        }
        if state.error.is_some() || claude_last_known(state) { return; }
        let Some(account) = live_account(state) else { return; };
        let Some(at) = state.updated_at else { return; };
        let at = at.fixed_offset();
        if self.account != account {
            self.account = account.into();
            self.windows.clear();
        }
        for (window, usage, label) in [
            (UsageWindow::Primary, &state.primary, &state.primary_label),
            (UsageWindow::Secondary, &state.secondary, &state.secondary_label),
        ] {
            let Some(usage) = usage.as_ref().filter(|usage| usage.used.is_finite()) else { continue; };
            let history = self.windows.entry(window).or_default();
            if let Some(last) = history.latest {
                if last.at >= at { continue; }
                let reset_changed = history.resets_at.zip(usage.resets_at).is_some_and(|(old, new)| {
                    // A relative countdown can shift by a few seconds between observations.
                    (old - new).abs() > chrono::Duration::seconds(5)
                });
                let crossed_reset = history.resets_at.is_some_and(|reset| last.at < reset && at >= reset);
                if history.label != *label || reset_changed || crossed_reset || usage.used < last.used {
                    *history = WindowHistory::default();
                }
            }
            history.label.clone_from(label);
            history.resets_at = history.resets_at.or(usage.resets_at);
            history.latest = Some(quotra_core::UsagePoint { at, used: usage.used });
            history.points.record(account, window, usage.used, at);
        }
    }

    fn forecast(&self, state: &ProviderState, now: DateTime<Utc>) -> Depletion {
        if state.error.is_some() || claude_last_known(state) || live_account(state) != Some(self.account.as_str()) {
            return Depletion::Unavailable;
        }
        let (window, usage) = if let Some(usage) = visible_window(state, state.secondary.as_ref(), now) {
            (UsageWindow::Secondary, usage)
        } else if let Some(usage) = visible_window(state, state.primary.as_ref(), now) {
            (UsageWindow::Primary, usage)
        } else {
            return Depletion::Unavailable;
        };
        let Some(history) = self.windows.get(&window) else { return Depletion::Collecting; };
        if history.latest.is_some_and(|point| state.updated_at.is_some_and(|at| at < point.at)) {
            return Depletion::Unavailable;
        }
        let options = ForecastOptions {
            // Require a normally scheduled poll while allowing a little fetch-time variation.
            min_span: chrono::Duration::seconds(45),
            ..ForecastOptions::default()
        };
        let points = history.points.points(&self.account, window);
        let reset = usage.resets_at.or(history.resets_at).filter(|at| *at > now);
        let result = quotra_core::compute(&points, usage.used, now.fixed_offset(), reset.map(|at| at.fixed_offset()), Some(&options));
        match result.status {
            ForecastStatus::Collecting => Depletion::Collecting,
            ForecastStatus::Idle => Depletion::Idle,
            ForecastStatus::Depleted => Depletion::Unavailable,
            _ => match result.time_left {
                Some(left) => Depletion::Estimate {
                    minutes: ((left.num_seconds() as f64 / 60.0).round() as i64).max(1),
                    rate: result.rate_per_hour * 100.0,
                    resets_first: result.status == ForecastStatus::ResetsFirst,
                },
                None => Depletion::Unavailable,
            },
        }
    }
}

#[cfg(test)]
#[path = "claude_live_tests.rs"]
mod claude_live_tests;

#[cfg(test)]
mod live_forecast_tests {
    use super::*;
    use chrono::Duration;
    use quotra_providers::WindowUsage;

    fn provider(id: &str, account: &str) -> ProviderState {
        let mut state = ProviderState::new(CatalogEntry {
            id: id.into(), enabled: true, ..CatalogEntry::default()
        }, true);
        state.history_key = Some(account.into());
        state
    }

    #[test]
    fn codex_first_increase_survives_an_error_and_reset_countdown_jitter() {
        let mut history = LiveHistory::default();
        let mut state = provider("codex", "codex-app-local-1");
        let now = Utc::now();
        let reset = now + Duration::minutes(12);
        state.updated_at = Some(now - Duration::minutes(2));
        state.primary = Some(WindowUsage { used: 0.22, resets_at: Some(reset) });
        history.observe(&state);

        state.error = Some("temporary lookup failure".into());
        history.observe(&state);
        assert!(matches!(history.forecast(&state, now), Depletion::Unavailable));

        state.error = None;
        state.updated_at = Some(now);
        state.primary = Some(WindowUsage { used: 0.23, resets_at: Some(reset + Duration::seconds(1)) });
        history.observe(&state);
        let view = provider_view(&state, Some(&history), now, false);
        assert!(matches!(view.depletion, Depletion::Estimate { resets_first: true, .. }));
        assert_eq!(eta_text(&view), "약 2시간 34분");

        state.primary.as_mut().unwrap().resets_at = Some(reset + Duration::hours(7));
        state.updated_at = Some(now + Duration::minutes(1));
        history.observe(&state);
        assert!(matches!(history.forecast(&state, state.updated_at.unwrap()), Depletion::Collecting));
    }

    #[test]
    fn opencode_without_a_reset_estimates_after_the_first_increase_and_starts_over_after_a_drop() {
        let mut history = LiveHistory::default();
        let mut state = provider("opencode-go", "opencode-local-1");
        let now = Utc::now();
        for (minutes, used) in [(-2, 0.09), (-1, 0.09), (0, 0.10)] {
            state.updated_at = Some(now + Duration::minutes(minutes));
            state.primary = Some(WindowUsage { used, resets_at: None });
            history.observe(&state);
        }
        assert_eq!(eta_text(&provider_view(&state, Some(&history), now, false)), "약 3시간");

        state.updated_at = Some(now + Duration::minutes(1));
        state.primary.as_mut().unwrap().used = 0.01;
        history.observe(&state);
        assert!(matches!(history.forecast(&state, state.updated_at.unwrap()), Depletion::Collecting));
    }

    #[test]
    fn claude_cache_is_labelled_excluded_from_forecasts_and_expires_on_reset() {
        let now = Utc::now();
        let mut state = provider("claude", "claude-local-1");
        state.note = quotra_claude_source::fallback::CACHED_NOTE.into();
        state.updated_at = Some(now - Duration::minutes(3));
        state.primary = Some(WindowUsage { used: 0.18, resets_at: Some(now + Duration::minutes(5)) });
        let mut history = LiveHistory::default();
        history.observe(&state);
        assert!(history.windows.is_empty());
        assert!(has_visible_quota(&state, now));
        let view = provider_view(&state, Some(&history), now, false);
        assert!(view.last_known);
        assert_eq!(percent_text(view.weekly), "82%");
        assert_eq!(eta_text(&view), "—");
        assert!(claude_status(&state).contains("마지막 측정값"));
        assert!(!has_visible_quota(&state, now + Duration::minutes(5)));
        state.fail(state.revision(), "Claude Code login missing".into(), true);
        assert!(!has_visible_quota(&state, now));
        assert!(claude_status(&state).contains("로그인"));
    }

    #[test]
    fn claude_statusline_forecasts_from_measured_windows_and_hides_stale_samples() {
        let mut history = LiveHistory::default();
        let mut state = provider("claude", "claude-local-1");
        state.note = quotra_claude_source::fallback::STATUSLINE_NOTE.into();
        let now = Utc::now();
        let reset = now + Duration::hours(5);
        state.primary_label = "5시간".into();
        for (minutes, used) in [(-1, 0.23), (0, 0.24)] {
            state.updated_at = Some(now + Duration::minutes(minutes));
            state.primary = Some(WindowUsage { used, resets_at: Some(reset) });
            history.observe(&state);
        }
        assert!(has_visible_quota(&state, now));
        let view = provider_view(&state, Some(&history), now, false);
        assert_eq!(percent_text(view.session), "76%");
        assert_eq!(view.weekly, None);
        assert_eq!(eta_text(&view), "약 1시간 16분");
        assert!(!has_visible_quota(&state, now + Duration::minutes(3)));

        state.primary_label = "주간".into();
        state.history_key = Some("claude-local-2".into());
        history.observe(&state);
        let view = provider_view(&state, Some(&history), now, false);
        assert_eq!(view.session, None);
        assert_eq!(percent_text(view.weekly), "76%");
        assert_eq!(eta_text(&view), "측정 중");
    }

    #[test]
    fn windows_keep_separate_baselines_and_account_changes_clear_them() {
        let mut history = LiveHistory::default();
        let mut state = provider("codex", "codex-app-local-1");
        let now = Utc::now();
        state.updated_at = Some(now - Duration::minutes(1));
        state.primary = Some(WindowUsage { used: 0.22, resets_at: None });
        state.secondary = Some(WindowUsage { used: 0.81, resets_at: None });
        history.observe(&state);
        state.updated_at = Some(now);
        state.primary.as_mut().unwrap().used = 0.23;
        history.observe(&state);
        assert!(matches!(history.forecast(&state, now), Depletion::Idle));
        state.secondary = None;
        assert_eq!(eta_text(&provider_view(&state, Some(&history), now, false)), "약 1시간 17분");

        state.history_key = Some("codex-app-local-2".into());
        history.observe(&state);
        assert!(matches!(history.forecast(&state, now), Depletion::Collecting));
    }
}

struct DockApp {
    ui: naui::Ui,
    state: Rc<RefCell<ViewState>>,
    bar: Window,
    tip: Window,
    bar_canvas: Canvas,
    tip_canvas: Canvas,
    layout: Rc<RefCell<Layout>>,
    coordinator: Option<Coordinator>,
    clock: Option<Arc<crate::sources::SyntheticClock>>,
    live_histories: HashMap<String, LiveHistory>,
    stop: Arc<AtomicBool>,
    runtime_closer: Option<naui::ChannelCloser>,
    runtime_worker: Option<JoinHandle<()>>,
    demo_timer: Option<naui::Timer>,
    watch_timer: Option<naui::Timer>,
    shell: Option<SystemMessageSink>,
    shell_closer: Option<naui::ChannelCloser>,
    shell_worker: Option<JoinHandle<()>>,
    edge: Option<crate::edge_lifecycle::Watcher>,
    edge_worker: Option<JoinHandle<()>>,
    persistence: Option<crate::persistence::Persistence>,
    stopped: bool,
    bar_visible: bool,
    tip_visible: bool,
    pointer_tip: bool,
    drag_offset: Option<(i32, i32)>,
    moved_to: Option<(i32, i32)>,
    detail_hide_since: Option<Instant>,
    bar_hide_since: Option<Instant>,
}

thread_local! {
    /// The event-loop callbacks hold weak references so a window can be hidden
    /// without owning the whole app. This slot is the UI-thread owner.
    static LIVE_DOCK: RefCell<Option<Rc<RefCell<DockApp>>>> = const { RefCell::new(None) };
}

impl DockApp {
    fn redraw_all(&self) {
        self.bar_canvas.redraw();
        self.tip_canvas.redraw();
    }
    fn open_from_edge(&mut self) {
        if self.stopped { return; }
        self.drag_offset = None;
        self.hide_tip();
        let (width, height) = {
            let layout = self.layout.borrow();
            (layout.width * layout.scale, BAR_H * layout.scale)
        };
        match configure_window(&self.bar, width, height, 0.0) {
            Ok(()) => self.moved_to = None,
            Err(e) => eprintln!("restore quota bar position failed: {e}"),
        }
        self.set_open(true);
        // Allow time to reach the centered bar after finishing the gesture.
        self.bar_hide_since = Some(Instant::now() + Duration::from_millis(700));
    }

    fn set_open(&mut self, open: bool) {
        let was = self.state.borrow().open;
        self.state.borrow_mut().open = open;
        if open {
            if !self.bar_visible {
                if let Err(e) = crate::native::with_widget(&self.bar, |w| w.show_no_activate(true).map_err(|e| error("show quota bar", e))) {
                    eprintln!("quota bar show failed: {e}");
                } else {
                    self.bar_visible = true;
                    let _ = crate::native::configure_presenter(&self.bar);
                    let _ = crate::native::hide_naui_titlebar(&self.bar);
                    schedule_titlebar(&self.ui, &self.bar);
                }
            }
        } else if self.bar_visible {
            self.hide_tip();
            if let Err(e) = crate::native::with_widget(&self.bar, |w| w.hide().map_err(|e| error("hide quota bar", e))) {
                eprintln!("quota bar hide failed: {e}");
            } else { self.bar_visible = false; }
            let mut state = self.state.borrow_mut();
            state.hovered = None; state.hovered_pin = false; state.locked = false; state.detail = None;
        }
        self.bar_hide_since = None;
        if was != open { self.redraw_all(); }
    }
    fn hide_tip(&mut self) {
        if self.tip_visible {
            if let Err(e) = crate::native::with_widget(&self.tip, |w| w.hide().map_err(|e| error("hide provider detail", e))) {
                eprintln!("provider detail hide failed: {e}");
            } else { self.tip_visible = false; }
        }
        self.state.borrow_mut().detail = None;
        self.state.borrow_mut().locked = false;
    }
    fn show_tip(&mut self, index: usize) {
        let Some(provider) = self.state.borrow().providers.get(index).cloned() else { return; };
        if self.state.borrow().detail == Some(index) && self.tip_visible { return; }
        self.state.borrow_mut().detail = Some(index);
        self.tip_canvas.redraw();
        if !self.tip_visible {
            if let Err(e) = crate::native::with_widget(&self.tip, |w| w.show_no_activate(true).map_err(|e| error("show provider detail", e))) {
                eprintln!("provider detail show failed: {e}");
            } else {
                self.tip_visible = true;
                let _ = crate::native::configure_presenter(&self.tip);
                let _ = crate::native::hide_naui_titlebar(&self.tip);
                schedule_titlebar(&self.ui, &self.tip);
            }
        }
        if let Err(e) = position_tip(&self.bar, &self.tip, &self.layout.borrow(), index) {
            eprintln!("provider detail position failed: {e}");
        }
        let _ = provider;
    }
    fn toggle_pin(&mut self) {
        let next = { let mut state = self.state.borrow_mut(); state.pinned = !state.pinned; state.pinned };
        if next { self.set_open(true); } else { self.bar_hide_since = Some(Instant::now()); }
        if let Some(p) = &mut self.persistence {
            p.settings.settings.pinned = next;
            if let Err(e) = p.save_settings() { eprintln!("settings save failed: {e}"); }
        }
        self.redraw_all();
    }
    fn toggle_theme(&mut self) {
        let next = { let mut state = self.state.borrow_mut(); state.dark = !state.dark; state.dark };
        let theme = if next { Theme::Dark } else { Theme::Light };
        let _ = self.bar.set_theme(theme);
        let _ = self.tip.set_theme(theme);
        if let Some(p) = &mut self.persistence {
            p.settings.settings.theme = if next { quotra_app_services::ThemeMode::Dark } else { quotra_app_services::ThemeMode::Light };
            if let Err(e) = p.save_settings() { eprintln!("settings save failed: {e}"); }
        }
        self.redraw_all();
    }
    fn request_refresh(&self) {
        if let Some(coordinator) = &self.coordinator {
            let _ = coordinator.request_refresh();
        }
    }
    fn refresh_from_runtime(&mut self) {
        let Some(coordinator) = &self.coordinator else { return; };
        let snapshot = coordinator.state();
        let now = self.clock.as_ref().map(|c| c.now()).unwrap_or_else(Utc::now);
        let demo = self.state.borrow().demo;
        if !demo {
            for provider in &snapshot.providers {
                self.live_histories.entry(provider.catalog.id.clone()).or_default().observe(provider);
            }
        }
        let providers: Vec<_> = snapshot.providers.iter()
            .filter(|p| has_visible_quota(p, now))
            .map(|p| provider_view(p, self.live_histories.get(&p.catalog.id), now, demo))
            .collect();
        let changed = {
            let mut state = self.state.borrow_mut();
            state.now = now;
            let changed = state.providers.iter().map(|p| &p.id).ne(providers.iter().map(|p| &p.id));
            state.providers = providers;
            changed
        };
        if changed {
            self.hide_tip();
            { let mut state = self.state.borrow_mut(); state.hovered = None; state.hovered_pin = false; }
            let mut layout = compute_layout(&self.state.borrow().providers);
            if let Ok(monitor) = quotra_window::primary_monitor() {
                layout.scale = fit_scale(layout.width, monitor.work.right.saturating_sub(monitor.work.left), monitor.dpi);
            }
            self.bar_canvas.set_sizing(Sizing::fixed(layout.width * layout.scale, BAR_H * layout.scale));
            if let Err(e) = configure_window(&self.bar, layout.width * layout.scale, BAR_H * layout.scale, 0.0) {
                eprintln!("resize quota bar failed: {e}");
            }
            if let Some((x, y)) = self.moved_to {
                move_bar(&self.bar, x, y);
            }
            *self.layout.borrow_mut() = layout;
        }
        let description = self.state.borrow().providers.iter().map(|p| {
            let suffix = if p.desktop.is_some() { " (데스크톱 마지막 측정값)" } else if p.last_known { " (마지막 측정값)" } else { "" };
            format!("{} 잔여량 {}{suffix}", p.name, percent_text(p.remaining()))
        }).collect::<Vec<_>>().join(", ");
        set_accessible_name(&self.bar_canvas, &description);
        self.redraw_all();
        let detail = self.state.borrow().detail;
        if let Some(index) = detail { self.show_tip(index); }
    }
    fn interaction_tick(&mut self) {
        if self.stopped { return; }
        let Ok((cursor, bar_rect, tip_rect)) = rects(&self.bar, &self.tip, self.bar_visible, self.tip_visible) else { return; };
        if let Some((dx, dy)) = self.drag_offset {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
            if self.bar_visible && unsafe { GetAsyncKeyState(VK_LBUTTON.into()) } < 0 {
                let position = (cursor.x - dx, cursor.y - dy);
                if move_bar(&self.bar, position.0, position.1) {
                    self.moved_to = Some(position);
                }
                return;
            }
            self.drag_offset = None;
        }
        let in_bar = self.bar_visible && inside(cursor, bar_rect);
        let in_tip = self.tip_visible && inside(cursor, tip_rect);
        self.pointer_tip = in_tip;
        if in_tip {
            self.state.borrow_mut().tip_hovered = true;
            self.detail_hide_since = None;
        } else { self.state.borrow_mut().tip_hovered = false; }
        if in_bar {
            self.bar_hide_since = None;
            let layout = self.layout.borrow();
            let logical_x = (cursor.x - bar_rect.left) as f64 * 96.0 / dpi_of(&self.bar) / layout.scale;
            let provider = layout.rows.iter().position(|row| logical_x >= row.x && logical_x < row.x + row.width);
            let pin = logical_x >= layout.pin_x && logical_x < layout.pin_x + 29.0;
            drop(layout);
            let changed = {
                let mut state = self.state.borrow_mut();
                let changed = state.hovered != provider || state.hovered_pin != pin;
                state.hovered = provider;
                state.hovered_pin = pin;
                changed
            };
            if changed { self.redraw_all(); }
        } else {
            let changed = { let mut state = self.state.borrow_mut(); let changed = state.hovered.is_some() || state.hovered_pin; state.hovered = None; state.hovered_pin = false; changed };
            if changed { self.redraw_all(); }
            if self.state.borrow().detail.is_some() && !self.state.borrow().locked && !in_tip {
                let since = *self.detail_hide_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_millis(160) { self.hide_tip(); self.redraw_all(); }
            }
        }
        if !self.state.borrow().pinned && self.state.borrow().open && !in_bar && !in_tip {
            let since = *self.bar_hide_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_millis(300) { self.set_open(false); }
        } else if in_bar || in_tip { self.bar_hide_since = None; }
    }
    fn toggle_bar(&mut self) {
        let open = self.state.borrow().open;
        self.set_open(!open);
    }
    fn stop(&mut self) {
        if self.stopped { return; }
        self.stopped = true;
        self.stop.store(true, Ordering::Release);
        if let Some(timer) = self.demo_timer.take() { timer.cancel(); }
        if let Some(timer) = self.watch_timer.take() { timer.cancel(); }
        if let Some(closer) = self.runtime_closer.take() { closer.close(); }
        if let Some(mut coordinator) = self.coordinator.take() { coordinator.shutdown_detached(); }
        if let Some(closer) = self.shell_closer.take() { closer.close(); }
        self.shell.take();
        if let Some(watcher) = self.edge.take() { watcher.stop(); }
        self.ui.quit();
    }
}

fn inside(point: POINT, rect: RECT) -> bool {
    point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
}

fn dpi_of(_window: &Window) -> f64 {
    quotra_window::primary_monitor().map(|m| f64::from(m.dpi)).unwrap_or(96.0)
}

fn rects(bar: &Window, tip: &Window, bar_visible: bool, tip_visible: bool) -> Result<(POINT, RECT, RECT), String> {
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) } == 0 { return Err("cursor probe failed".into()); }
    let get = |window: &Window, visible: bool| -> Result<RECT, String> {
        if !visible { return Ok(RECT { left: 0, top: 0, right: 0, bottom: 0 }); }
        let native = window.backend().native_window().cast::<naui_winui3::IWindowNative>().map_err(|e| e.to_string())?;
        let hwnd = unsafe { native.WindowHandle() }.map_err(|e| e.to_string())?;
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd.0, &mut rect) } == 0 { return Err("window rect failed".into()); }
        Ok(rect)
    };
    Ok((point, get(bar, bar_visible)?, get(tip, tip_visible)?))
}

fn schedule_titlebar(ui: &naui::Ui, window: &Window) {
    fn attempt(ui: naui::Ui, weak: naui::WeakWindow, count: u8) {
        if count >= 20 { return; }
        let next = ui.clone();
        ui.tasks().after(Duration::from_millis(50), move || {
            let Some(window) = weak.upgrade() else { return; };
            if crate::native::hide_naui_titlebar(&window).ok() == Some(true) { return; }
            attempt(next, weak, count + 1);
        });
    }
    attempt(ui.clone(), window.downgrade(), 0);
}

fn move_bar(bar: &Window, x: i32, y: i32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SWP_NOSIZE, SWP_NOZORDER};
    let Ok(native) = bar.backend().native_window().cast::<naui_winui3::IWindowNative>() else { return false; };
    let Ok(hwnd) = (unsafe { native.WindowHandle() }) else { return false; };
    unsafe { SetWindowPos(hwnd.0, std::ptr::null_mut(), x, y, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER) != 0 }
}

fn position_tip(bar: &Window, tip: &Window, layout: &Layout, index: usize) -> Result<(), String> {
    let Some(row) = layout.rows.get(index) else { return Ok(()); };
    let native = bar.backend().native_window().cast::<naui_winui3::IWindowNative>().map_err(|e| e.to_string())?;
    let bar_hwnd = unsafe { native.WindowHandle() }.map_err(|e| e.to_string())?;
    let mut bar_rect = RECT::default();
    if unsafe { GetWindowRect(bar_hwnd.0, &mut bar_rect) } == 0 { return Err("bar rect failed".into()); }
    let monitor = quotra_window::monitor_from_point(bar_rect.left + (bar_rect.right - bar_rect.left) / 2, bar_rect.top).map_err(|e| e.to_string())?;
    let scale = f64::from(monitor.dpi) / 96.0;
    let width = TIP_W * scale;
    let height = TIP_H * scale;
    let desired = bar_rect.left as f64 + (row.x + row.width / 2.0) * layout.scale * scale - width / 2.0;
    let min_left = monitor.work.left as f64 + 8.0;
    let max_left = (monitor.work.right as f64 - width - 8.0).max(min_left);
    let left = desired.clamp(min_left, max_left);
    let below = bar_rect.bottom as f64 + GAP * scale;
    let min_top = f64::from(monitor.work.top);
    let max_top = (f64::from(monitor.work.bottom) - height).max(min_top);
    let top = if below <= max_top { below } else { f64::from(bar_rect.top) - GAP * scale - height }
        .clamp(min_top, max_top);
    let native_tip = tip.backend().native_window().cast::<naui_winui3::IWindowNative>().map_err(|e| e.to_string())?;
    let tip_hwnd = unsafe { native_tip.WindowHandle() }.map_err(|e| e.to_string())?;
    if unsafe { SetWindowPos(tip_hwnd.0, HWND_TOPMOST, left.round() as i32, top.round() as i32, width.round() as i32, height.round() as i32, SWP_NOACTIVATE) } == 0 {
        return Err("place provider detail failed".into());
    }
    Ok(())
}

fn configure_window(window: &Window, width: f64, height: f64, gap: f64) -> naui::Result<()> {
    crate::native::configure_presenter(window)?;
    crate::native::with_widget(window, |w| {
        w.configure_chrome(true).map_err(|e| error("configure quota window", e))?;
        if let Err(e) = w.round_corners() { eprintln!("optional rounded corners unavailable: {e}"); }
        let monitor = quotra_window::primary_monitor().map_err(|e| error("select monitor", e))?;
        let scale = f64::from(monitor.dpi) / 96.0;
        let size = quotra_window::Size {
            width: (width * scale).ceil().max(1.0) as i32,
            height: (height * scale).ceil().max(1.0) as i32,
        };
        w.place(monitor, size, gap).map_err(|e| error("place quota window", e))?;
        Ok(())
    })
}

/// A WinUI Panel with a null Background does not hit-test. A fully transparent
/// brush keeps the Canvas pointer events without adding a visual layer.
fn make_hit_testable(canvas: &Canvas) {
    use naui_winui3::Microsoft::UI::Xaml::Controls::Panel;
    use naui_winui3::Microsoft::UI::Xaml::Media::SolidColorBrush;
    let Ok(panel) = canvas.backend().native_element().cast::<Panel>() else { return; };
    let Ok(brush) = SolidColorBrush::new() else { return; };
    if brush.SetColor(windows::UI::Color { A: 0, R: 0, G: 0, B: 0 }).is_err() { return; }
    let _ = panel.SetBackground(&brush);
}

fn set_accessible_name(canvas: &Canvas, name: &str) {
    use naui_winui3::Microsoft::UI::Xaml::{Automation::AutomationProperties, DependencyObject};
    if let Ok(element) = canvas.backend().native_element().cast::<DependencyObject>() {
        let _ = AutomationProperties::SetName(&element, &windows_core::HSTRING::from(name));
    }
}

fn wide(text: &str) -> Vec<u16> { text.encode_utf16().chain(std::iter::once(0)).collect() }

// Only display fixed messages. Never echo a provider error, path or account.
fn claude_status(provider: &ProviderState) -> &'static str {
    if provider.linked && provider.error.is_none() && provider.updated_at.is_some() {
        if is_claude_desktop(provider) {
            return "Claude 데스크톱에서 마지막으로 확인한 사용량입니다.\n앱에서 설정 → 사용량을 열면 새 값이 저장될 수 있습니다.";
        }
        if claude_last_known(provider) {
            return "최근 조회에 실패해 마지막 측정값을 표시합니다.\nClaude Code에서 새 응답을 받으면 다시 확인합니다.";
        }
        if is_claude_statusline(provider) {
            return "Claude Code 상태줄에서 사용량을 받았습니다.";
        }
        return "Claude Code 로그인으로 사용량을 조회했습니다.";
    }
    match provider.error.as_deref().unwrap_or(&provider.note) {
        crate::claude_desktop::MISSING | "Claude Code login missing" =>
            "Claude 데스크톱에 로그인하고 설정 → 사용량을 열어 보세요.\n앱에 저장된 최근 사용량을 1분마다 확인합니다. Claude Code 로그인도 지원합니다.",
        crate::claude_desktop::AMBIGUOUS =>
            "여러 Claude 프로필이나 조직의 사용량이 있어 표시를 중단했습니다.\n사용 중인 계정의 기록만 남으면 자동으로 다시 연결됩니다.",
        "Claude Code profile unavailable" => "Claude Code 로그인 경로를 확인하세요.",
        "Claude custom statusline" =>
            "기존 상태줄 설정을 유지했습니다. 사용량 조회에 실패했습니다.\nClaude Code 로그인과 상태줄 연동을 확인하세요.",
        "Claude statusline disabled" =>
            "상태줄 자동 연결이 꺼져 있습니다. Claude Code 설정을 확인하세요.",
        "Claude statusline setup unavailable" =>
            "상태줄을 등록할 수 없습니다. Claude Code의 settings.json과 Quotra 설치 파일을 확인하세요.",
        reason if reason.contains("refresh") || reason.contains("rejected") =>
            "Claude Code 로그인을 갱신하세요. 필요하면 /login을 실행하세요.",
        reason if reason.contains("rate limited") =>
            "일시적으로 조회 요청이 제한되었습니다. 잠시 후 자동으로 재시도합니다.",
        reason if reason.contains("network") => "네트워크 연결을 확인하세요. 잠시 후 자동으로 재시도합니다.",
        reason if reason.contains("binding") || reason.contains("changed") =>
            "Claude Code 로그인 변경을 감지했습니다. 다음 조회에서 다시 연결합니다.",
        _ => "Claude Code 사용량을 기다리는 중입니다.\n지원되는 구독으로 Claude Code에서 첫 응답을 받은 후 확인하세요.",
    }
}

fn startup_registration() -> quotra_app_services::startup::StartupRegistration<quotra_app_services::startup::WindowsRustStartupRegistry> {
    use quotra_app_services::startup::{StartupRegistration, WindowsRustStartupRegistry};
    StartupRegistration::new(WindowsRustStartupRegistry)
}

fn toggle_startup() -> std::io::Result<bool> {
    let registration = startup_registration();
    let enabled = registration.command()?.is_none();
    registration.set_rust_enabled(enabled, Some(&std::env::current_exe()?))?;
    Ok(registration.command()?.is_some())
}

fn show_menu(app: &Rc<RefCell<DockApp>>) {
    let (hwnd, pinned) = {
        let a = app.borrow();
        let native = a.bar.backend().native_window().cast::<naui_winui3::IWindowNative>();
        let Ok(native) = native else { return; };
        let Ok(hwnd) = (unsafe { native.WindowHandle() }) else { return; };
        let pinned = a.state.borrow().pinned;
        (hwnd, pinned)
    };
    let handle = unsafe { CreatePopupMenu() };
    if handle.is_null() { return; }
    struct Menu(HWND);
    impl Drop for Menu { fn drop(&mut self) { unsafe { DestroyMenu(self.0); } } }
    let _menu = Menu(handle);
    let items = [
        (MF_STRING, 1, if pinned { "고정 해제" } else { "고정" }),
        (MF_STRING, 2, "테마 전환"),
        (MF_STRING, 3, "지금 새로고침"),
        (MF_SEPARATOR, 0, ""),
        (MF_STRING, 4, "종료"),
    ];
    for (flags, id, label) in items {
        let text = wide(label);
        let pointer = if label.is_empty() { std::ptr::null() } else { text.as_ptr() };
        if unsafe { AppendMenuW(handle, flags, id, pointer) } == 0 { return; }
    }
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) } == 0 { return; }
    unsafe { SetForegroundWindow(hwnd.0); }
    let selected = unsafe { TrackPopupMenuEx(handle, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, hwnd.0, std::ptr::null()) };
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd.0, WM_NULL, 0, 0); }
    let mut a = app.borrow_mut();
    match selected as usize {
        1 => a.toggle_pin(),
        2 => a.toggle_theme(),
        3 => a.request_refresh(),
        4 => a.stop(),
        _ => {}
    }
}

pub fn run(options: Options) -> naui::Result<()> {
    let entries = crate::catalog().map_err(|e| naui::Error::new("load bundled catalog", e.to_string()))?;
    naui::run(Settings::new("quotra-dock"), move |ui| build(ui, options, entries))
}

fn build(ui: &naui::Ui, options: Options, entries: Vec<CatalogEntry>) -> naui::Result<()> {
    let demo = options.demo;
    let app_mode = options.app;
    let mut persistence = None;
    let mut pinned = true;
    let mut dark = true;
    if app_mode {
        match crate::persistence::Persistence::default_stores().and_then(|(s, h)| crate::persistence::Persistence::load(s, h)) {
            Ok(p) => {
                pinned = p.settings.settings.pinned;
                dark = !matches!(p.settings.settings.theme, quotra_app_services::ThemeMode::Light);
                persistence = Some(p);
            }
            Err(e) => eprintln!("settings unavailable: {e}"),
        }
    }
    let providers = if demo { initial_providers(&entries) } else { Vec::new() };
    let mut layout = compute_layout(&providers);
    if let Ok(monitor) = quotra_window::primary_monitor() {
        layout.scale = fit_scale(layout.width, monitor.work.right.saturating_sub(monitor.work.left), monitor.dpi);
    }
    let layout = Rc::new(RefCell::new(layout));
    let state = Rc::new(RefCell::new(ViewState::new(demo, pinned, dark)));
    state.borrow_mut().providers = providers;

    let bar = ui.window("Quotra", layout.borrow().width * layout.borrow().scale, BAR_H * layout.borrow().scale)?;
    let tip = ui.window("Quotra detail", TIP_W, TIP_H)?;
    let initial_theme = if dark { Theme::Dark } else { Theme::Light };
    bar.set_theme(initial_theme)?;
    tip.set_theme(initial_theme)?;
    let bar_canvas = ui.canvas()?;
    bar_canvas.set_sizing(Sizing::fixed(layout.borrow().width * layout.borrow().scale, BAR_H * layout.borrow().scale));
    bar.set_child(&bar_canvas);
    let tip_canvas = ui.canvas()?;
    tip_canvas.set_sizing(Sizing::fixed(TIP_W, TIP_H));
    tip.set_child(&tip_canvas);
    make_hit_testable(&bar_canvas);
    make_hit_testable(&tip_canvas);
    set_accessible_name(&bar_canvas, "Quotra 사용량");
    set_accessible_name(&tip_canvas, "프로바이더 사용량 상세");
    configure_window(&bar, layout.borrow().width * layout.borrow().scale, BAR_H * layout.borrow().scale, 0.0)?;
    configure_window(&tip, TIP_W, TIP_H, 0.0)?;

    let app = Rc::new(RefCell::new(DockApp {
        ui: ui.clone(), state: state.clone(), bar, tip,
        bar_canvas: bar_canvas.clone(), tip_canvas: tip_canvas.clone(), layout: layout.clone(),
        coordinator: None, clock: None, live_histories: Default::default(), stop: Arc::new(AtomicBool::new(false)),
        runtime_closer: None, runtime_worker: None, demo_timer: None, watch_timer: None, shell: None,
        shell_closer: None, shell_worker: None, edge: None, edge_worker: None, persistence,
        stopped: false, bar_visible: false, tip_visible: false,
        drag_offset: None, moved_to: None,
        pointer_tip: false, detail_hide_since: None, bar_hide_since: None,
    }));
    LIVE_DOCK.with(|slot| *slot.borrow_mut() = Some(app.clone()));

    {
        let draw_state = state.clone();
        let draw_layout = layout.clone();
        bar_canvas.on_draw(move |p| { let s = draw_state.borrow(); let layout = draw_layout.borrow(); p.save(); p.scale(layout.scale, layout.scale); draw_bar(p, &s.providers, &layout, &s); p.restore(); });
    }
    {
        let draw_state = state.clone();
        tip_canvas.on_draw(move |p| {
            let s = draw_state.borrow();
            if let Some(index) = s.detail { if let Some(provider) = s.providers.get(index) { draw_tip(p, provider, &s); } }
        });
    }
    {
        let weak = Rc::downgrade(&app);
        bar_canvas.on_pointer(move |event| {
            let Some(app) = weak.upgrade() else { return; };
            if event.button == Some(naui::PointerButton::Secondary) {
                // Open after release: opening on Down lets the same release pick
                // the first menu item and dismiss it immediately.
                if event.phase == naui::PointerPhase::Up { show_menu(&app); }
                return;
            }
            if event.phase != naui::PointerPhase::Down { return; }
            match event.button {
                Some(naui::PointerButton::Primary) => {
                    let layout = { let a = app.borrow(); let layout = a.layout.borrow().clone(); layout };
                    let x = event.point.x / layout.scale;
                    if x >= layout.pin_x && x < layout.pin_x + 29.0 {
                        app.borrow_mut().toggle_pin();
                        return;
                    }
                    if let Some(index) = layout.rows.iter().position(|row| x >= row.x && x < row.x + row.width) {
                        let locked = { let a = app.borrow(); a.state.borrow().locked && a.state.borrow().detail == Some(index) };
                        let mut a = app.borrow_mut();
                        if locked { a.hide_tip(); a.redraw_all(); }
                        else { a.state.borrow_mut().locked = true; a.show_tip(index); }
                    } else {
                        let mut a = app.borrow_mut();
                        if let Ok((cursor, bar, _)) = rects(&a.bar, &a.tip, true, false) {
                            a.hide_tip();
                            a.drag_offset = Some((cursor.x - bar.left, cursor.y - bar.top));
                        }
                    }
                }
                _ => {}
            }
        });
    }
    {
        let weak = Rc::downgrade(&app);
        tip_canvas.on_pointer(move |_| { if let Some(app) = weak.upgrade() { app.borrow_mut().state.borrow_mut().tip_hovered = true; } });
    }

    // Runtime wiring. Demo drives the real coordinator with an accelerated clock.
    let initial_history = crate::persistence::fresh_history();
    let (coordinator, clock) = if demo {
        let (coordinator, clock, _) = crate::sources::demo_coordinator(entries.clone()).map_err(|e| naui::Error::new("construct demo", e))?;
        (coordinator, Some(clock))
    } else {
        let (coordinator, clock, _, _) = crate::sources::coordinator(entries, options.live, false, options.rust_credentials, initial_history).map_err(|e| naui::Error::new("construct runtime", e))?;
        if let Some(home) = options.claude_home.as_ref() {
            let source = quotra_claude_source::StatuslineFallbackSource::for_widget(home.clone())
                .map_err(|_| naui::Error::new("configure Claude fallback", "invalid selected Claude home or HTTPS initialization failed"))?;
            coordinator.set_source("claude", Some(Arc::new(source)))
                .map_err(|_| naui::Error::new("configure Claude fallback", "Claude provider is unavailable"))?;
        }
        (coordinator, clock)
    };
    app.borrow_mut().clock = clock.clone();
    let rx = coordinator.subscribe_bounded(8);
    let stop = app.borrow().stop.clone();
    let weak_runtime = Rc::downgrade(&app);
    let sender = ui.tasks().channel(move |()| { if let Some(app) = weak_runtime.upgrade() { app.borrow_mut().refresh_from_runtime(); } });
    let runtime_closer = sender.closer();
    let runtime_stop = stop.clone();
    let runtime_worker = thread::Builder::new().name("quotra-dock-runtime".into()).spawn(move || {
        loop {
            if runtime_stop.load(Ordering::Acquire) { break; }
            match rx.recv_timeout(Duration::from_millis(120)) {
                Ok(_) => { if sender.send(()).is_err() { break; } }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }).map_err(|e| error("start runtime receiver", e))?;
    {
        let mut a = app.borrow_mut();
        a.coordinator = Some(coordinator);
        a.runtime_closer = Some(runtime_closer);
        a.runtime_worker = Some(runtime_worker);
    }
    if demo {
        app.borrow_mut().coordinator.as_ref().unwrap().tick();
        let weak_demo = Rc::downgrade(&app);
        let timer = ui.tasks().every(Duration::from_millis(1200), move || {
            if let Some(app) = weak_demo.upgrade() {
                let a = app.borrow();
                if a.stopped { return; }
                if let Some(clock) = &a.clock { clock.advance_by(30); }
                if let Some(c) = &a.coordinator { c.tick(); }
            }
        });
        app.borrow_mut().demo_timer = Some(timer);
    } else {
        app.borrow_mut().coordinator.as_mut().unwrap().start().map_err(|e| naui::Error::new("start runtime scheduler", e))?;
    }
    app.borrow_mut().refresh_from_runtime();

    {
        let weak_watch = Rc::downgrade(&app);
        let timer = ui.tasks().every(Duration::from_millis(50), move || {
            if let Some(app) = weak_watch.upgrade() { app.borrow_mut().interaction_tick(); }
        });
        app.borrow_mut().watch_timer = Some(timer);
    }

    if options.desktop_shell {
        let icon = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|p| p.join("assets").join("Quotra.ico")));
        let mut shell_options = icon.map(ShellOptions::new).unwrap_or_else(ShellOptions::window_only);
        shell_options.register_hotkey = true;
        match SystemMessageSink::start(shell_options) {
            Ok((sink, rx)) => {
                sink.set_startup_reader(|| startup_registration().command().ok().map(|v| v.is_some()));
                let weak_shell = Rc::downgrade(&app);
                let sender = ui.tasks().channel(move |event: ShellEvent| {
                    let Some(app) = weak_shell.upgrade() else { return; };
                    if matches!(event, ShellEvent::TrayCommandRequested(TrayCommand::ClaudeStatus)) {
                        let snapshot = app.borrow().coordinator.as_ref().map(|c| c.state());
                        let message = snapshot.as_ref().and_then(|s| s.providers.iter()
                            .find(|p| p.catalog.id == "claude")).map(claude_status)
                            .unwrap_or("Claude 연결 상태를 확인할 수 없습니다.");
                        unsafe {
                            use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION};
                            MessageBoxW(std::ptr::null_mut(), wide(message).as_ptr(), wide("Quotra · Claude 연결 상태").as_ptr(), MB_ICONINFORMATION);
                        }
                        return;
                    }
                    if matches!(event, ShellEvent::TrayCommandRequested(TrayCommand::ToggleRunAtStartup)) {
                        match toggle_startup() {
                            Ok(enabled) => {
                                if let Some(shell) = &app.borrow().shell { shell.set_run_at_startup_enabled(enabled); }
                            }
                            Err(_) => unsafe {
                                use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR};
                                MessageBoxW(std::ptr::null_mut(), wide("Windows 로그인 시 실행 설정을 변경하지 못했습니다.").as_ptr(), wide("Quotra").as_ptr(), MB_ICONERROR);
                            },
                        }
                        return;
                    }
                    let mut a = app.borrow_mut();
                    match event {
                        ShellEvent::ToggleRequested => a.toggle_bar(),
                        ShellEvent::TrayCommandRequested(TrayCommand::ToggleWidget) => a.toggle_bar(),
                        ShellEvent::TrayCommandRequested(TrayCommand::Exit) => a.stop(),
                        ShellEvent::DisplayChanged => { /* placed on the primary monitor */ }
                        ShellEvent::SystemThemeChanged => a.redraw_all(),
                        ShellEvent::TrayIconAdded => eprintln!("tray active"),
                        ShellEvent::TrayIconFailed(e) => eprintln!("tray failed: {e}"),
                        ShellEvent::TrayCommandRequested(_) => {}
                    }
                });
                let closer = sender.closer();
                let worker = thread::Builder::new().name("quotra-dock-shell".into()).spawn(move || {
                    for event in rx { if sender.send(event).is_err() { break; } }
                }).map_err(|e| error("start shell receiver", e))?;
                let mut a = app.borrow_mut();
                a.shell = Some(sink);
                a.shell_closer = Some(closer);
                a.shell_worker = Some(worker);
            }
            Err(e) => eprintln!("shell unavailable: {e}"),
        }
    }

    {
        match crate::edge_lifecycle::start_windows() {
            Ok((watcher, rx)) => {
                let weak_edge = Rc::downgrade(&app);
                let sender = ui.tasks().channel(move |event: crate::edge_lifecycle::Event| {
                    if let Some(app) = weak_edge.upgrade() {
                        match event {
                            crate::edge_lifecycle::Event::Triggered(_, _) => app.borrow_mut().open_from_edge(),
                            crate::edge_lifecycle::Event::ProbeFailed(e) => eprintln!("edge probe failed: {e}"),
                            crate::edge_lifecycle::Event::ProbeRecovered(_) => {}
                        }
                    }
                });
                let _closer = sender.closer();
                let worker = thread::Builder::new().name("quotra-dock-edge".into()).spawn(move || {
                    for event in rx { if sender.send(event).is_err() { break; } }
                }).map_err(|e| error("start edge receiver", e))?;
                let mut a = app.borrow_mut();
                a.edge = Some(watcher);
                a.edge_worker = Some(worker);
            }
            Err(e) => eprintln!("edge watcher unavailable: {e}"),
        }
    }

    Ok(())
}
