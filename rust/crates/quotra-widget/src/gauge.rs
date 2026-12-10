//! Safe adapter from runtime provider state to the actual Canvas model.
use chrono::{DateTime, FixedOffset};
use quotra_app_core::ProviderState;
use quotra_gauge_ui::{Cell, Quota, Slot};
use quotra_providers::WindowUsage;

fn label(value: &str) -> &'static str {
    match value { "월간" => "월간", "주간" => "주간", "5시간" => "5시간", "1시간" => "1시간", "세션" => "세션", _ => "사용량" }
}
fn quota(value: &Option<WindowUsage>, now: DateTime<FixedOffset>) -> Quota {
    let used = value.as_ref().map(|u| u.used).filter(|u| u.is_finite()).map(|u| u.clamp(0.0, 1.0));
    let reset_short = value.as_ref().and_then(|u| u.resets_at).map(|at| {
        if at <= now.to_utc() { "곧 리셋".to_owned() } else { quotra_core::duration(at.fixed_offset() - now) }
    }).unwrap_or_else(|| "정보 없음".into());
    Quota { used, reset_short, forecast: String::new() }
}
/// Provider names/colors come from a closed mapping, never snapshot text.
pub fn model(state: &ProviderState, enabled: bool, now: DateTime<FixedOffset>) -> Cell {
    let (name, monogram, rgb) = match state.catalog.id.as_str() {
        "opencode-go" => ("OpenCode Go", "O", (0x91,0xa7,0xff)),
        "commandcode" => ("Command Code", "C", (0x9a,0x7b,0xff)),
        "codex" => ("ChatGPT", "C", (0x5f,0xd3,0xa8)),
        "claude" => ("Claude", "C", (0xd9,0x77,0x57)),
        _ => ("Provider", "Q", (0x8b,0x9c,0xff)),
    };
    let primary = quota(&state.primary, now);
    let mut secondary = quota(&state.secondary, now);
    secondary.forecast = "예측 미지원".into();
    // Retain both readings. When only secondary exists, surface it instead of
    // painting an empty primary while hiding a valid observation.
    let selected = if primary.used.is_none() && secondary.used.is_some() { Slot::Secondary } else { Slot::Primary };
    let window_label = if selected == Slot::Primary { label(&state.primary_label) } else { label(&state.secondary_label) };
    Cell { name: name.into(), monogram: monogram.into(), accent: naui::Color::rgb(rgb.0,rgb.1,rgb.2),
        window_label: window_label.into(), primary, secondary, selected,
        unknown_status: crate::card_text(state, enabled).2, ..Cell::default() }
}

#[cfg(test)] mod tests {
    use super::*;
    use quotra_app_core::CatalogEntry;
    #[test] fn sanitized_secondary_invalid_and_reset() {
        let now = DateTime::from_timestamp(1_700_000_000, 0).unwrap().fixed_offset();
        let mut s = ProviderState::new(CatalogEntry { id: "claude".into(), name: "secret".into(), ..Default::default() }, true);
        s.primary_label = "secret".into(); s.secondary_label = "5시간".into(); s.note = "secret".into();
        s.primary = Some(WindowUsage { used: f64::NAN, resets_at: None });
        s.secondary = Some(WindowUsage { used: 0.25, resets_at: Some(now.to_utc() + chrono::Duration::hours(2)) });
        let m = model(&s, true, now);
        assert_eq!(m.selected, Slot::Secondary); assert_eq!(m.window_label, "5시간");
        assert_eq!(m.primary.used, None); assert_eq!(m.secondary.used, Some(0.25));
        assert!(m.secondary.hover_text().contains("75%"));
        assert!(!format!("{m:?}").contains("secret"));
        s.secondary = None; let m = model(&s, false, now);
        assert_eq!(m.selected, Slot::Primary); assert_eq!(m.unknown_status, "--live 필요");
        s.primary = Some(WindowUsage { used: 1.0, resets_at: None });
        assert_eq!(model(&s, true, now).primary.remaining(), Some(0.0));
    }
}
