//! A standalone naui Canvas port of Quotra's provider battery cell.
//! No windows, account access, timers or desktop integration are created here.

use naui::{Align, Canvas, Color, Painter, Path, Point, Rect, Sizing, Ui};
use std::{cell::RefCell, rc::Rc};

pub const CELL_WIDTH: f64 = 232.0;
pub const CELL_HEIGHT: f64 = 66.0;
pub const GAUGE_HEIGHT: f64 = 24.0;
pub const HOVER_TRANSITION_MS: u64 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Healthy,
    Watch,
    Critical,
}

/// Used fraction, not remaining fraction. Invalid inputs have no severity.
pub fn severity(used: Option<f64>) -> Option<Severity> {
    used.filter(|v| v.is_finite()).map(|v| {
        if v >= 0.9 {
            Severity::Critical
        } else if v >= 0.7 {
            Severity::Watch
        } else {
            Severity::Healthy
        }
    })
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Quota {
    /// Used fraction, not percent. None, NaN, and infinities are unknown.
    pub used: Option<f64>,
    /// Forecast shown when not hovered. Supplied by the host (e.g. "측정 중").
    pub forecast: String,
    /// Short reset duration, without the prefix (e.g. "6일 4시간"); empty means unknown.
    pub reset_short: String,
}
impl Quota {
    pub fn remaining(&self) -> Option<f64> {
        self.used
            .filter(|v| v.is_finite())
            .map(|v| (1.0 - v).clamp(0.0, 1.0))
    }
    pub fn hover_text(&self) -> String {
        match self.remaining() {
            Some(value) => format!(
                "남음 {:.0}% · 리셋 {}",
                (value * 100.0).round_ties_even(),
                if self.reset_short.trim().is_empty() {
                    "정보 없음"
                } else {
                    self.reset_short.trim()
                }
            ),
            None => String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Primary,
    Secondary,
}

#[derive(Debug, Clone)]
pub struct Cell {
    pub name: String,
    pub window_label: String,
    /// Caller supplies the first grapheme, uppercased, or "Q". This avoids guessing Unicode segmentation.
    pub monogram: String,
    /// Brand color; alpha multiplies the original 0.12 brand tint opacity.
    pub accent: Color,
    pub accent_alpha: f64,
    pub primary: Quota,
    pub secondary: Quota,
    pub selected: Slot,
    /// Status for an unknown value (e.g. "조회 중"), not raw server text.
    pub unknown_status: String,
    pub hovered: bool,
}
impl Cell {
    pub fn quota(&self) -> &Quota {
        match self.selected {
            Slot::Primary => &self.primary,
            Slot::Secondary => &self.secondary,
        }
    }
    pub fn accessible_label(&self) -> String {
        let q = self.quota();
        let detail = if q.remaining().is_some() {
            [q.hover_text(), q.forecast.trim().to_owned()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ")
        } else {
            self.unknown_status.trim().to_owned()
        };
        [self.name.trim(), self.window_label.trim(), detail.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
    }
    pub fn display_text(&self) -> String {
        let q = self.quota();
        if self.hovered {
            q.hover_text()
        } else if q.remaining().is_some() {
            q.forecast.clone()
        } else {
            String::new()
        }
    }
}
impl Default for Cell {
    fn default() -> Self {
        Self {
            name: String::new(),
            window_label: String::new(),
            monogram: "Q".into(),
            accent: Color::rgb(0x8b, 0x9c, 0xff),
            accent_alpha: 1.0,
            primary: Quota::default(),
            secondary: Quota::default(),
            selected: Slot::Primary,
            unknown_status: String::new(),
            hovered: false,
        }
    }
}

/// OS contrast colors MUST be read by the host and refreshed on system changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContrastColors {
    pub window: Color,
    pub window_text: Color,
    pub highlight: Color,
    pub highlight_text: Color,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    FollowCanvas,
    Light,
    Dark,
    HighContrast(ContrastColors),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub track: Color,
    pub outline: Color,
    pub on_fill: Color,
    pub secondary: Color,
    pub primary: Color,
    pub muted: Color,
    pub hover: Color,
    pub hover_border: Color,
    pub badge: Color,
    pub badge_border: Color,
    pub healthy: Color,
    pub watch: Color,
    pub critical: Color,
    pub contrast: bool,
}
const fn rgb(v: u32) -> Color {
    Color::rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}
impl Palette {
    pub fn for_appearance(appearance: Appearance, canvas_dark: bool) -> Self {
        let dark = match appearance {
            Appearance::FollowCanvas => canvas_dark,
            Appearance::Dark => true,
            _ => false,
        };
        if let Appearance::HighContrast(c) = appearance {
            return Self {
                track: c.window,
                outline: c.window_text,
                on_fill: c.highlight_text,
                secondary: c.window_text,
                primary: c.window_text,
                muted: c.window_text,
                hover: c.window,
                hover_border: c.highlight,
                badge: c.window,
                badge_border: c.window_text,
                healthy: c.highlight,
                watch: c.highlight,
                critical: c.highlight,
                contrast: true,
            };
        }
        if dark {
            Self {
                track: rgb(0x383838),
                outline: rgb(0x777777),
                on_fill: rgb(0x102018),
                secondary: rgb(0xc5c5c5),
                primary: rgb(0xf5f5f5),
                muted: rgb(0xa6a6a6),
                hover: rgb(0x2d2d2d),
                hover_border: rgb(0x393939),
                badge: rgb(0x333333),
                badge_border: rgb(0x424242),
                healthy: rgb(0x6ccb9a),
                watch: rgb(0xf0c168),
                critical: rgb(0xf28b82),
                contrast: false,
            }
        } else {
            Self {
                track: rgb(0xe5e5e5),
                outline: rgb(0x8a8a8a),
                on_fill: rgb(0xffffff),
                secondary: rgb(0x505050),
                primary: rgb(0x1a1a1a),
                muted: rgb(0x646464),
                hover: rgb(0xffffff),
                hover_border: rgb(0xe5e5e5),
                badge: rgb(0xfafafa),
                badge_border: rgb(0xe0e0e0),
                healthy: rgb(0x16834d),
                watch: rgb(0x946200),
                critical: rgb(0xc42b1c),
                contrast: false,
            }
        }
    }
    pub fn fill(self, severity: Severity) -> Color {
        match severity {
            Severity::Healthy => self.healthy,
            Severity::Watch => self.watch,
            Severity::Critical => self.critical,
        }
    }
}

/// Logical-pixel layout. Negative and non-finite widths collapse safely.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    pub surface: Rect,
    pub badge: Rect,
    pub gauge: Rect,
    pub body: Rect,
    pub inner: Rect,
    pub nub: Rect,
    pub fill: Rect,
}
impl Geometry {
    pub fn new(width: f64, remaining: Option<f64>) -> Self {
        let w = if width.is_finite() {
            width.max(0.0)
        } else {
            0.0
        };
        let content_w = (w - 22.0).max(0.0);
        let body_w = (content_w - 5.0).max(0.0);
        let inner_w = (body_w - 6.0).max(0.0);
        let level = remaining
            .filter(|v| v.is_finite())
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        Self {
            surface: Rect::new(0.0, 0.0, w, CELL_HEIGHT),
            badge: Rect::new(11.0, 8.0, 20.0_f64.min(content_w), 20.0),
            gauge: Rect::new(11.0, 34.0, content_w, 24.0),
            body: Rect::new(11.0, 34.0, body_w, 24.0),
            inner: Rect::new(14.0, 37.0, inner_w, 18.0),
            nub: Rect::new(
                11.0 + body_w + 2.0,
                42.0,
                3.0_f64.min((content_w - body_w - 2.0).max(0.0)),
                8.0,
            ),
            fill: Rect::new(14.0, 37.0, inner_w * level, 18.0),
        }
    }
}

fn rounded(r: Rect, radius: f64, square_left: bool) -> Path {
    let (x, y, w, h) = (r.x, r.y, r.width.max(0.0), r.height.max(0.0));
    let k = 0.552_284_749_830_793_6;
    let a = if square_left {
        0.0
    } else {
        radius.min(w / 2.0).min(h / 2.0)
    };
    let b = radius.min(w / 2.0).min(h / 2.0);
    Path::new()
        .move_to(Point::new(x + a, y))
        .line_to(Point::new(x + w - b, y))
        .cubic_to(
            Point::new(x + w - b + k * b, y),
            Point::new(x + w, y + b - k * b),
            Point::new(x + w, y + b),
        )
        .line_to(Point::new(x + w, y + h - b))
        .cubic_to(
            Point::new(x + w, y + h - b + k * b),
            Point::new(x + w - b + k * b, y + h),
            Point::new(x + w - b, y + h),
        )
        .line_to(Point::new(x + a, y + h))
        .cubic_to(
            Point::new(x + a - k * a, y + h),
            Point::new(x, y + h - a + k * a),
            Point::new(x, y + h - a),
        )
        .line_to(Point::new(x, y + a))
        .cubic_to(
            Point::new(x, y + a - k * a),
            Point::new(x + a - k * a, y),
            Point::new(x + a, y),
        )
        .close()
}
fn filled(p: &mut Painter, r: Rect, rad: f64, c: Color, square_left: bool) {
    if r.width > 0.0 && r.height > 0.0 {
        p.fill_path(&rounded(r, rad, square_left), c);
    }
}
fn outlined(p: &mut Painter, r: Rect, radius: f64, bg: Color, border: Color) {
    filled(p, r, radius, bg, false);
    if r.width > 1.0 && r.height > 1.0 {
        let inset = Rect::new(r.x + 0.5, r.y + 0.5, r.width - 1.0, r.height - 1.0);
        p.stroke_path(&rounded(inset, (radius - 0.5).max(0.0), false), border, 1.0);
    }
}

/// Character-based approximation of XAML CharacterEllipsis; does not split UTF-8 bytes.
fn ellipsize(p: &Painter, text: &str, size: f64, max_width: f64) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    if p.text_width(text, size) <= max_width {
        return text.to_owned();
    }
    let ellipsis = "…";
    if p.text_width(ellipsis, size) > max_width {
        return String::new();
    }
    let mut end = text.len();
    while end > 0 {
        end = text[..end]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0);
        let candidate = format!("{}{}", &text[..end], ellipsis);
        if p.text_width(&candidate, size) <= max_width {
            return candidate;
        }
    }
    ellipsis.into()
}

/// Record all drawing commands into a naui Painter. Safe to use without a window.
pub fn paint(p: &mut Painter, cell: &Cell, appearance: Appearance) {
    paint_with_hover_opacity(p, cell, appearance, if cell.hovered { 1.0 } else { 0.0 });
}

/// Paint with an independently animated background; hover text and border remain immediate.
pub fn paint_with_hover_opacity(p: &mut Painter, cell: &Cell, appearance: Appearance, opacity: f64) {
    let pal = Palette::for_appearance(appearance, p.is_dark());
    let q = cell.quota();
    let g = Geometry::new(p.width(), q.remaining());
    // Clip the complete cell to the actual Canvas size, including very narrow layouts.
    p.save();
    p.clip_rect(Rect::new(0.0, 0.0, p.width().max(0.0), p.height().max(0.0)));
    let opacity = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 0.0 };
    if opacity > 0.0 {
        p.save();
        p.set_opacity(opacity);
        filled(p, g.surface, 4.0, pal.hover, false);
        p.restore();
    }
    if cell.hovered && g.surface.width > 1.0 && g.surface.height > 1.0 {
        let r = g.surface;
        let inset = Rect::new(r.x + 0.5, r.y + 0.5, r.width - 1.0, r.height - 1.0);
        p.stroke_path(&rounded(inset, 3.5, false), pal.hover_border, 1.0);
    }
    outlined(p, g.badge, 4.0, pal.badge, pal.badge_border);
    if !pal.contrast && cell.accent_alpha.is_finite() {
        p.save();
        p.set_opacity(0.12 * cell.accent_alpha.clamp(0.0, 1.0));
        filled(
            p,
            Rect::new(
                g.badge.x + 1.0,
                g.badge.y + 1.0,
                (g.badge.width - 2.0).max(0.0),
                18.0,
            ),
            3.0,
            cell.accent,
            false,
        );
        p.restore();
    }
    p.set_text_align(Align::Center);
    p.text(
        &cell.monogram,
        Point::new(g.badge.x + g.badge.width / 2.0, 12.5),
        11.0,
        pal.secondary,
    );
    let content_end = 11.0 + g.gauge.width;
    let meta_width = p
        .text_width(&cell.window_label, 11.0)
        .min(64.0)
        .min((content_end - 39.0).max(0.0));
    let name_x = 39.0;
    let name_width = (content_end
        - name_x
        - if meta_width > 0.0 {
            meta_width + 8.0
        } else {
            0.0
        })
    .max(0.0);
    p.set_text_align(Align::Start);
    p.text(
        &ellipsize(p, &cell.name, 13.0, name_width),
        Point::new(name_x, 11.5),
        13.0,
        pal.primary,
    );
    p.set_text_align(Align::End);
    p.text(
        &ellipsize(p, &cell.window_label, 11.0, meta_width),
        Point::new(content_end, 12.5),
        11.0,
        pal.muted,
    );
    outlined(p, g.body, 5.0, pal.track, pal.outline);
    filled(p, g.nub, 2.0, pal.outline, true);
    if let Some(s) = severity(q.used) {
        filled(p, g.fill, 2.0, pal.fill(s), false);
    }
    let text = cell.display_text();
    let text_left = g.inner.x + 5.0;
    let text_width = (g.inner.width - 10.0).max(0.0);
    let visible_text = ellipsize(p, &text, 11.0, text_width);
    let boundary = (g.fill.x + g.fill.width).clamp(text_left, text_left + text_width);
    // The same centered text is drawn twice with complementary clips at the fill edge.
    p.set_text_align(Align::Center);
    let at = Point::new(text_left + text_width / 2.0, g.body.y + 6.5);
    for (left, width, color) in [
        (text_left, boundary - text_left, pal.on_fill),
        (boundary, text_left + text_width - boundary, pal.secondary),
    ] {
        if width > 0.0 {
            p.save();
            p.clip_rect(Rect::new(left, g.inner.y, width, g.inner.height));
            p.text(&visible_text, at, 11.0, color);
            p.restore();
        }
    }
    p.restore();
}

/// A real naui Canvas control; integration owns pointer-exit/hit testing and data.
#[derive(Clone)]
pub struct GaugeCell {
    canvas: Canvas,
    state: Rc<RefCell<(Cell, Appearance, Option<f64>)>>,
}
impl GaugeCell {
    pub fn new(ui: &Ui, cell: Cell, appearance: Appearance) -> naui::Result<Self> {
        let canvas = ui.canvas()?;
        canvas.set_sizing(Sizing::fixed(CELL_WIDTH, CELL_HEIGHT));
        canvas.set_accessible_label(Some(&cell.accessible_label()));
        let state = Rc::new(RefCell::new((cell, appearance, None)));
        let draw = state.clone();
        canvas.on_draw(move |p| {
            let state = draw.borrow();
            let opacity = state.2.unwrap_or(if state.0.hovered { 1.0 } else { 0.0 });
            paint_with_hover_opacity(p, &state.0, state.1, opacity);
        });
        Ok(Self { canvas, state })
    }
    pub fn widget(&self) -> &Canvas {
        &self.canvas
    }
    pub fn set_cell(&self, cell: Cell) {
        self.canvas
            .set_accessible_label(Some(&cell.accessible_label()));
        self.state.borrow_mut().0 = cell;
        self.canvas.redraw();
    }
    pub fn set_hovered(&self, hovered: bool) {
        if self.state.borrow().0.hovered != hovered {
            self.state.borrow_mut().0.hovered = hovered;
            self.canvas.redraw();
        }
    }
    pub fn set_appearance(&self, appearance: Appearance) {
        self.state.borrow_mut().1 = appearance;
        self.canvas.redraw();
    }
    /// Host-managed animation progress; callers must stop and reset on hide/drop.
    pub fn set_hover_opacity(&self, opacity: f64) {
        let opacity = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 0.0 };
        if self.state.borrow().2 != Some(opacity) {
            self.state.borrow_mut().2 = Some(opacity);
            self.canvas.redraw();
        }
    }
    pub fn hover_opacity(&self) -> f64 {
        let state = self.state.borrow();
        state.2.unwrap_or(if state.0.hovered { 1.0 } else { 0.0 })
    }
}
