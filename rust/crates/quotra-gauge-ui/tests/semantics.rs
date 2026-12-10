use naui::{Color, DrawCommand, Paint, Painter, Path, Rect};
use quotra_gauge_ui::{
    paint, paint_with_hover_opacity, severity, Appearance, Cell, ContrastColors, Geometry, Palette, Quota, Severity, Slot,
};

fn cell(used: Option<f64>) -> Cell {
    Cell {
        name: "Synthetic".into(),
        window_label: "주간".into(),
        monogram: "S".into(),
        primary: Quota {
            used,
            forecast: "측정 중".into(),
            reset_short: "6일 4시간".into(),
        },
        secondary: Quota {
            used: Some(0.9),
            forecast: "다음 예측".into(),
            reset_short: String::new(),
        },
        unknown_status: "조회 중".into(),
        ..Cell::default()
    }
}
fn color(c: u32) -> Color {
    Color::rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}
fn commands(c: &Cell, a: Appearance) -> Vec<DrawCommand> {
    let mut p =
        Painter::with_text_measure(232.0, 66.0, |s, size| s.chars().count() as f64 * size * 0.5);
    paint(&mut p, c, a);
    p.into_commands()
}
fn texts(commands: &[DrawCommand]) -> Vec<(&str, Color)> {
    commands
        .iter()
        .filter_map(|c| match c {
            DrawCommand::Text { text, color, .. } => Some((text.as_str(), *color)),
            _ => None,
        })
        .collect()
}
fn contains_fill(commands: &[DrawCommand], color: Color) -> bool {
    commands
        .iter()
        .any(|c| matches!(c,DrawCommand::Fill { paint:Paint::Color(actual), .. } if *actual==color))
}

#[test]
fn severity_uses_original_used_thresholds() {
    for (u, s) in [
        (0.0, Severity::Healthy),
        (0.699_999, Severity::Healthy),
        (0.7, Severity::Watch),
        (0.899_999, Severity::Watch),
        (0.9, Severity::Critical),
        (1.0, Severity::Critical),
        (-1.0, Severity::Healthy),
        (2.0, Severity::Critical),
    ] {
        assert_eq!(severity(Some(u)), Some(s));
    }
    for v in [
        None,
        Some(f64::NAN),
        Some(f64::INFINITY),
        Some(f64::NEG_INFINITY),
    ] {
        assert_eq!(severity(v), None);
    }
}
#[test]
fn palette_matches_original_theme_and_gauge_tokens() {
    let l = Palette::for_appearance(Appearance::Light, true);
    let d = Palette::for_appearance(Appearance::Dark, false);
    assert_eq!(
        (
            l.track,
            l.outline,
            l.on_fill,
            l.secondary,
            l.hover,
            l.hover_border,
            l.badge,
            l.badge_border
        ),
        (
            color(0xe5e5e5),
            color(0x8a8a8a),
            color(0xffffff),
            color(0x505050),
            color(0xffffff),
            color(0xe5e5e5),
            color(0xfafafa),
            color(0xe0e0e0)
        )
    );
    assert_eq!(
        (
            d.track,
            d.outline,
            d.on_fill,
            d.secondary,
            d.hover,
            d.hover_border,
            d.badge,
            d.badge_border
        ),
        (
            color(0x383838),
            color(0x777777),
            color(0x102018),
            color(0xc5c5c5),
            color(0x2d2d2d),
            color(0x393939),
            color(0x333333),
            color(0x424242)
        )
    );
    assert_eq!(
        (l.healthy, l.watch, l.critical),
        (color(0x16834d), color(0x946200), color(0xc42b1c))
    );
    assert_eq!(
        (d.healthy, d.watch, d.critical),
        (color(0x6ccb9a), color(0xf0c168), color(0xf28b82))
    );
    assert_eq!(Palette::for_appearance(Appearance::FollowCanvas, true), d);
    assert_eq!(Palette::for_appearance(Appearance::FollowCanvas, false), l);
}
#[test]
fn geometry_matches_xaml_at_232_dip_and_clamps() {
    let g = Geometry::new(232.0, Some(0.5));
    assert_eq!(g.surface, Rect::new(0.0, 0.0, 232.0, 66.0));
    assert_eq!(g.badge, Rect::new(11.0, 8.0, 20.0, 20.0));
    assert_eq!(g.gauge, Rect::new(11.0, 34.0, 210.0, 24.0));
    assert_eq!(g.body, Rect::new(11.0, 34.0, 205.0, 24.0));
    assert_eq!(g.inner, Rect::new(14.0, 37.0, 199.0, 18.0));
    assert_eq!(g.nub, Rect::new(218.0, 42.0, 3.0, 8.0));
    assert_eq!(g.fill, Rect::new(14.0, 37.0, 99.5, 18.0));
    assert_eq!(Geometry::new(232.0, Some(2.0)).fill.width, 199.0);
    assert_eq!(Geometry::new(232.0, Some(-2.0)).fill.width, 0.0);
    assert_eq!(Geometry::new(232.0, None).fill.width, 0.0);
    assert_eq!(Geometry::new(f64::NAN, Some(0.5)).fill.width, 0.0);
    assert_eq!(Geometry::new(-4.0, Some(0.5)).fill.width, 0.0);
}
#[test]
fn unknown_and_depleted_are_distinct_and_finite_values_clamp() {
    let mut c = cell(None);
    assert_eq!(c.primary.remaining(), None);
    assert_eq!(c.display_text(), "");
    assert_eq!(c.accessible_label(), "Synthetic · 주간 · 조회 중");
    c.hovered = true;
    assert_eq!(c.display_text(), "");
    for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        c.primary.used = Some(v);
        assert_eq!(c.primary.remaining(), None);
        assert_eq!(c.display_text(), "");
    }
    c.primary.used = Some(1.0);
    assert_eq!(c.primary.remaining(), Some(0.0));
    assert_eq!(c.display_text(), "남음 0% · 리셋 6일 4시간");
    assert!(c.accessible_label().contains("남음 0%"));
    c.primary.used = Some(-3.0);
    assert_eq!(c.primary.remaining(), Some(1.0));
    c.primary.used = Some(3.0);
    assert_eq!(c.primary.remaining(), Some(0.0));
}
#[test]
fn hover_and_secondary_change_text_not_geometry_or_accessible_semantics() {
    let mut c = cell(Some(0.25));
    assert_eq!(c.display_text(), "측정 중");
    let accessible = c.accessible_label();
    assert_eq!(
        accessible,
        "Synthetic · 주간 · 남음 75% · 리셋 6일 4시간 · 측정 중"
    );
    let g = Geometry::new(232.0, c.primary.remaining());
    c.hovered = true;
    assert_eq!(c.display_text(), "남음 75% · 리셋 6일 4시간");
    assert_eq!(c.accessible_label(), accessible);
    assert_eq!(g, Geometry::new(232.0, c.primary.remaining()));
    c.selected = Slot::Secondary;
    c.window_label = "세션".into();
    assert_eq!(c.display_text(), "남음 10% · 리셋 정보 없음");
    assert!(c.accessible_label().contains("다음 예측"));
    c.secondary.used = None;
    assert_eq!(c.display_text(), "");
    assert!(c.accessible_label().contains("조회 중"));
}
#[test]
fn rounded_percent_uses_bankers_rounding_like_math_round() {
    let mut q = Quota {
        used: Some(0.875),
        ..Quota::default()
    };
    assert_eq!(q.hover_text(), "남음 12% · 리셋 정보 없음");
    q.used = Some(0.625);
    assert_eq!(q.hover_text(), "남음 38% · 리셋 정보 없음");
}
#[test]
fn paint_splits_same_text_at_actual_fill_boundary() {
    let cmds = commands(&cell(Some(0.5)), Appearance::Dark);
    let labels = texts(&cmds);
    assert!(labels.contains(&("측정 중", color(0x102018))));
    assert!(labels.contains(&("측정 중", color(0xc5c5c5))));
    let left = Path::new().rect(Rect::new(19.0, 37.0, 94.5, 18.0));
    let right = Path::new().rect(Rect::new(113.5, 37.0, 94.5, 18.0));
    assert!(cmds.contains(&DrawCommand::Clip(left)));
    assert!(cmds.contains(&DrawCommand::Clip(right)));
    assert!(contains_fill(&cmds, color(0x6ccb9a)));
}
#[test]
fn paint_unknown_empty_and_hover_surface_and_palette_switch() {
    let unknown = commands(&cell(None), Appearance::Dark);
    assert!(!contains_fill(&unknown, color(0x6ccb9a)));
    assert!(!texts(&unknown).iter().any(|(s, _)| *s == "측정 중"));
    assert!(!contains_fill(&unknown, color(0x2d2d2d)));
    let mut c = cell(Some(0.9));
    c.hovered = true;
    let dark = commands(&c, Appearance::Dark);
    assert!(contains_fill(&dark, color(0x2d2d2d)));
    assert!(contains_fill(&dark, color(0xf28b82)));
    let light = commands(&c, Appearance::Light);
    assert!(contains_fill(&light, color(0xc42b1c)));
    assert!(texts(&dark).iter().any(|(s, _)| s.contains("남음 10%")));
}
#[test]
fn animated_surface_opacity_does_not_fade_border_or_text() {
    let mut c = cell(Some(0.5));
    c.hovered = true;
    let record = |opacity| {
        let mut p = Painter::new(232.0, 66.0);
        paint_with_hover_opacity(&mut p, &c, Appearance::Dark, opacity);
        p.into_commands()
    };
    for (input, expected) in [(0.25, 0.25), (2.0, 1.0)] {
        let cmds = record(input);
        assert!(cmds.iter().any(|cmd| matches!(cmd, DrawCommand::Fill { paint: Paint::Color(actual), opacity, .. } if *actual == color(0x2d2d2d) && *opacity == expected)));
        assert!(cmds.iter().any(|cmd| matches!(cmd, DrawCommand::Stroke { color: actual, opacity, .. } if *actual == color(0x393939) && *opacity == 1.0)));
        assert!(cmds.iter().any(|cmd| matches!(cmd, DrawCommand::Text { text, opacity, .. } if text.contains("남음") && *opacity == 1.0)));
    }
    for input in [0.0, -1.0, f64::NAN] {
        assert!(!contains_fill(&record(input), color(0x2d2d2d)));
    }
    c.hovered = false;
    let mut p = Painter::new(232.0, 66.0);
    paint_with_hover_opacity(&mut p, &c, Appearance::Dark, 0.5);
    let cmds = p.into_commands();
    assert!(contains_fill(&cmds, color(0x2d2d2d)));
    assert!(!cmds.iter().any(|cmd| matches!(cmd, DrawCommand::Stroke { color: actual, .. } if *actual == color(0x393939))));
}
#[test]
fn high_contrast_uses_host_system_colors_not_severity_or_brand() {
    let c = cell(Some(0.5));
    let contrast = ContrastColors {
        window: color(0x010203),
        window_text: color(0xfefdfc),
        highlight: color(0x112233),
        highlight_text: color(0xffffff),
    };
    let pal = Palette::for_appearance(Appearance::HighContrast(contrast), false);
    assert!(pal.contrast);
    assert_eq!(pal.healthy, contrast.highlight);
    assert_eq!(pal.critical, contrast.highlight);
    let cmds = commands(&c, Appearance::HighContrast(contrast));
    assert!(contains_fill(&cmds, contrast.highlight));
    assert!(!contains_fill(&cmds, c.accent));
    assert!(!contains_fill(&cmds, color(0x6ccb9a)));
    assert!(texts(&cmds).contains(&("측정 중", contrast.highlight_text)));
}
#[test]
fn long_text_is_ellipsized_and_narrow_or_invalid_width_does_not_panic() {
    let mut c = cell(Some(0.5));
    c.name = "synthetic very long provider name that will not fit".into();
    c.primary.forecast = "아주 긴 예측 텍스트를 배터리에 표시할 때 잘립니다 and more words".into();
    let cmds = commands(&c, Appearance::Light);
    assert!(texts(&cmds).iter().any(|(s, _)| s.ends_with('…')));
    for w in [0.0, 1.0, 20.0, 60.0, 232.0] {
        let mut p = Painter::new(w, 66.0);
        paint(&mut p, &c, Appearance::Light);
        let _ = p.into_commands();
    }
}
