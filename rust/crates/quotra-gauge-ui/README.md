# quotra-gauge-ui

Reusable **naui Canvas** provider cell, integrated into all four cards of the experimental `quotra-widget`; see its README for integration and verification limits. This crate itself creates no window, reads no accounts, uses no tray or hotkey, and starts no timer. On Windows, naui 0.20.1 implements this Canvas with a WinUI 3 Grid and a Direct2D/DirectWrite composition drawing surface. The `paint` and geometry APIs can also be used directly without creating UI.

## Integration

Add `quotra-gauge-ui = { path = "../quotra-gauge-ui" }` to the consuming crate and regenerate that crate's lockfile. A typical UI construction (inside an existing naui `Ui` callback) is:

```rust,ignore
use naui::Color;
use quotra_gauge_ui::{Appearance, Cell, GaugeCell, Quota, Slot};

let model = Cell {
    name: "Example".into(), window_label: "주간".into(), monogram: "E".into(),
    accent: Color::rgb(0x8b, 0x9c, 0xff),
    primary: Quota { used: Some(0.25), forecast: "측정 중".into(), reset_short: "6일 4시간".into() },
    secondary: Quota { used: None, ..Quota::default() },
    selected: Slot::Primary, unknown_status: "조회 중".into(), ..Cell::default()
};
let control = GaugeCell::new(ui, model.clone(), Appearance::FollowCanvas)?;
row.append(control.widget());
// On data refresh: control.set_cell(updated_model);
// On host hover enter/exit: control.set_hovered(true/false);
// On an OS contrast-theme/color change: control.set_appearance(...);
```

`Quota.used` is **used fraction**, not remaining percentage. `None` or a non-finite value is unknown; finite values are clamped for fill. The selected slot determines the single rendered gauge. Change `selected` and the matching `window_label` together, or construct two cells to show both. The original WinUI cell displays only primary; secondary support here is an extension, not a claim of original parity. Provide preformatted, trusted forecast/status/reset text and the correct monogram. Never pass raw provider errors or secrets as display strings. Empty reset text becomes `정보 없음`. Unknown values render an empty track/text and use `unknown_status` in the accessibility label, distinct from known depleted `0%`. `set_cell` replaces the entire model, including `hovered`; retain the current hover value in updates.

`GaugeCell::widget()` exposes the actual `naui::Canvas`; `set_cell`, `set_hovered`, and `set_appearance` request redraw. The canvas initially has the original 232×66 DIP size; the host can change its sizing and the geometry scales in width. `paint(&mut Painter, &Cell, Appearance)` records draw commands directly, and `Geometry::new(width, remaining)` is independently inspectable. `Appearance::FollowCanvas` follows the Canvas light/dark appearance. High contrast is explicit: use `Appearance::HighContrast(ContrastColors { window, window_text, highlight, highlight_text })` with **current OS system colors**, and update it when contrast settings change. Never infer high contrast from light/dark alone. Canvas accessibility label contains name, quota window, hover/reset details and forecast, or the supplied unknown status; `set_cell` updates it. Host should expose equivalent details by keyboard/focus as well as hover and test the actual UI Automation tree with a screen reader.

Hover detection belongs to the host: call `set_hovered` with the cell's true enter/exit/hit-test result. naui's public `Canvas::on_pointer` reports moves, presses and releases but **not** pointer-enter/exit; its Windows backend consumes `PointerExited` internally. Do not implement a move-only hover that can stick on exit. The original uses cursor-to-cell coordinate hit testing on a 120 ms timer (`WidgetWindow.xaml.cs`), which the host may adopt if appropriate. This crate intentionally does not poll or access the desktop. A focus/keyboard path can call the same setter. The caller is responsible for clearing hover on exit, hide, deletion and focus changes.

## Compared with original

Sources inspected: `Controls/BatteryGauge.xaml[.cs]`, `Controls/ProviderCell.xaml[.cs]`, `Views/WidgetWindow.xaml.cs`, `Models/ProviderUsage.cs`, `Themes/Palette.cs`, `Themes/Theme.xaml`, and cached naui/naui-core/naui-windows 0.20.1 source.

* Cell: 232×66, 1 DIP border, padding 10×7, radius 4; 20 DIP header, 6 DIP gap, 24 DIP battery. Normal surface is transparent; hover uses Theme.xaml light `#FFFFFF/#E5E5E5`, dark `#2D2D2D/#393939` (background/border). Original background brush transition is 120 ms.
* Battery: 24 DIP high, body with 1 DIP outline/radius 5, inner padding 2, fill radius 2, 5 DIP terminal column containing a 3×8 DIP nub offset 2. Fill is left-to-right remaining, severity based on **used**: healthy <0.7, watch >=0.7, critical >=0.9. Light fills `#16834D/#946200/#C42B1C`; dark `#6CCB9A/#F0C168/#F28B82`. Light track/outline/on-fill/track-text: `#E5E5E5/#8A8A8A/#FFFFFF/#505050`; dark: `#383838/#777777/#102018/#C5C5C5`. Forecast normally, `남음 … · 리셋 …` on hover. Two separately colored copies of centered text are clipped at the fill boundary, as in the original.
* 20 DIP badge, 12% accent tint, theme badge colors, 11 DIP monogram/meta/battery text and 13 DIP title; fixed measured size on hover. Text is measured and ellipsized to available width. High contrast suppresses brand tint and severity hues and uses supplied system highlight/window colors.

## Exact omissions / differences

* The Windows Canvas uses Direct2D/DirectWrite drawing, not the original XAML `Border`/`TextBlock` visual tree. `Painter` only offers the platform default UI font and weight: **Malgun Gothic and SemiBold cannot be requested**. Baseline, antialiasing, stroke rounding, grapheme shaping and ellipsis may differ. Ellipsis truncates Unicode scalar values, not grapheme clusters; provide a pre-segmented first grapheme for `monogram`.
* Hover changes are immediate by default. Hosts can opt in to `set_hover_opacity` and drive it over time; `paint_with_hover_opacity` records the same surface-only opacity without UI. The widget host uses a 120 ms linear approximation of the original background brush transition, with immediate border and text changes; it is not the XAML brush animation. The host owns its timer, reset and teardown. There is no built-in pointer enter/exit, cursor polling, keyboard focus handler, status tooltip, reset-time calculation, forecast calculation, provider fetch, or auto-detection of high-contrast system colors. Host must provide these and sanitize text.
* We set the Canvas automation name, but have not verified the native UIA peer, focus behavior, contrast changes, DPI behavior, pixel output or screen-reader announcements. The original uses a provider automation name plus battery automation name and marks duplicate clipped text Raw; this implementation draws text, not native text elements. No visual or pixel parity claim is made.
* The original widget filters out providers without a primary reading; this component deliberately permits an unknown state and optional secondary. Non-finite used values are treated as unknown, whereas the original only guards non-finite battery level at drawing time.

## Deterministic verification

From this crate directory run `cargo test --locked --offline`. Tests use synthetic values and `naui::Painter` command recording, without starting naui, showing a window, manipulating the desktop, contacting accounts, or rasterizing screenshots. The widget's hidden synthetic smoke separately checks Canvas model updates and attached names on the UI thread; it does not verify actual rendering or input. A real screenshot remains future work; do not substitute a fabricated screenshot for it.
