//! Forecast rendering. No production source currently proves the adapter's identity contract.
use chrono::{DateTime, FixedOffset};
use naui::{Label, Stack, TextColor};
use naui::windows::Widget as NativeWidget;
use naui_winui3::Microsoft::UI::Xaml::Input::PointerEventHandler;
use quotra_app_core::ProviderState;
use quotra_core::UsageHistory;
use quotra_forecast_ui::{present, CellModel, ForecastView, PresentationPolicy, UnknownReason, UsageSeverity};
use std::{cell::{Cell, RefCell}, collections::HashMap, rc::{Rc, Weak}, time::{Duration, Instant}};

const HOVER_DURATION: Duration = Duration::from_millis(120);
const HOVER_TICK: Duration = Duration::from_millis(16);

struct Transition { from: f64, target: f64, started: Instant }
impl Transition {
    fn value(&self, now: Instant) -> f64 {
        let t = now.saturating_duration_since(self.started).as_secs_f64() / HOVER_DURATION.as_secs_f64();
        self.from + (self.target - self.from) * t.clamp(0.0, 1.0)
    }
    fn done(&self, now: Instant) -> bool { now.saturating_duration_since(self.started) >= HOVER_DURATION }
}

/// Even a well-formed Command Code key does not prove account association, absence
/// of collisions, or binding to the fetch. Per-observation keys are never attested.
pub fn production_model(state: &ProviderState, history: &UsageHistory, now: DateTime<FixedOffset>) -> CellModel {
    let mut model = present(state, history, None, now, &PresentationPolicy::default());
    if matches!(model.forecast, ForecastView::Unknown { reason: UnknownReason::MissingIdentity, .. }) {
        // "Measuring" would imply a prediction will appear when enough samples
        // arrive. Production has no attested identity, regardless of sample count.
        model.default_text = "예측 미지원".into();
        model.tooltip.push_str("\n계정 연동 미확인 · 예측 미지원");
        model.accessibility_text = format!("{} · 예측 미지원", model.hover_text);
    }
    model
}

/// Demo-only presentation. The series are generated in this process and the
/// fixed `demo-*` keys are supplied by the demo source, so the identity is known
/// for the lifetime of the demo. This is never used for real provider data.
pub fn demo_model(state: &ProviderState, history: &UsageHistory, now: DateTime<FixedOffset>) -> CellModel {
    present(state, history, Some(state.history_key()), now, &PresentationPolicy::default())
}

// Delegate closures contain only a numeric id, not non-Send XAML objects. WinUI
// invokes pointer events on the owning UI thread; a wrong-thread callback finds no
// thread-local entry. Weak references prevent an element/delegate/reference cycle.
thread_local! {
    static TARGETS: RefCell<HashMap<u64, Weak<Hover>>> = RefCell::new(HashMap::new());
    static NEXT: Cell<u64> = const { Cell::new(0) };
}
struct Hover {
    id: u64,
    label: Label,
    hovered: Cell<bool>,
    texts: RefCell<(String, String)>,
    gauge: quotra_gauge_ui::GaugeCell,
    model: RefCell<quotra_gauge_ui::Cell>,
    stopped: Cell<bool>,
    window: naui::WeakWindow,
    smoke_allow_hidden: Cell<bool>,
    tasks: naui::Tasks,
    timer: RefCell<Option<naui::Timer>>,
    transition: RefCell<Option<Transition>>,
    ticks: Cell<u64>,
}
impl Hover {
    fn select(self: &Rc<Self>, hovered: bool) {
        if self.stopped.get() { return; }
        let changed = self.hovered.get() != hovered;
        self.hovered.set(hovered);
        self.model.borrow_mut().hovered = hovered;
        self.gauge.set_hovered(hovered);
        if changed {
            let now = Instant::now();
            let from = self.transition.borrow().as_ref().map_or_else(|| self.gauge.hover_opacity(), |t| t.value(now));
            self.gauge.set_hover_opacity(from);
            *self.transition.borrow_mut() = Some(Transition { from, target: if hovered { 1.0 } else { 0.0 }, started: now });
            if !self.timer.borrow().as_ref().is_some_and(naui::Timer::is_active) {
                let weak = Rc::downgrade(self);
                let timer = self.tasks.every(HOVER_TICK, move || {
                    if let Some(hover) = weak.upgrade() { hover.tick(); }
                });
                if timer.is_active() {
                    *self.timer.borrow_mut() = Some(timer);
                } else {
                    self.transition.borrow_mut().take();
                    self.gauge.set_hover_opacity(if hovered { 1.0 } else { 0.0 });
                    self.timer.borrow_mut().take();
                }
            }
        }
        let texts = self.texts.borrow();
        self.label.set_text(if hovered { &texts.1 } else { &texts.0 });
    }
    fn tick(&self) {
        let now = Instant::now();
        let frame = self.transition.borrow().as_ref().map(|t| (t.value(now), t.done(now)));
        if let Some((opacity, done)) = frame {
            self.ticks.set(self.ticks.get().saturating_add(1));
            self.gauge.set_hover_opacity(opacity);
            if done { self.transition.borrow_mut().take(); }
        }
        if self.transition.borrow().is_none() {
            if let Some(timer) = self.timer.borrow_mut().take() { timer.cancel(); }
        }
    }
    fn reset(&self) {
        self.hovered.set(false);
        self.model.borrow_mut().hovered = false;
        self.gauge.set_hovered(false);
        self.gauge.set_hover_opacity(0.0);
        self.transition.borrow_mut().take();
        self.label.set_text(&self.texts.borrow().0);
        // Keep a pending timer until its next tick: repeated hide/show cannot
        // accumulate cancelled native timers. The tick cancels itself if idle.
    }
}
impl Drop for Hover {
    fn drop(&mut self) {
        if let Some(timer) = self.timer.get_mut().take() { timer.cancel(); }
        TARGETS.with(|m| { m.borrow_mut().remove(&self.id); });
    }
}
fn dispatch(id: u64, hovered: bool) {
    // Do not unwind through a WinRT delegate.
    let _ = std::panic::catch_unwind(|| {
        let target = TARGETS.with(|m| m.borrow().get(&id).and_then(Weak::upgrade));
        if let Some(target) = target {
            if target.stopped.get() { return; }
            if !target.smoke_allow_hidden.get()
                && !target.window.upgrade().is_some_and(|w| crate::native::hover_window_visible(&w))
            {
                target.reset();
                return;
            }
            target.select(hovered);
        }
    });
}

#[derive(Clone)]
pub struct ForecastControl {
    hover: Rc<Hover>,
    entered: PointerEventHandler,
    exited: PointerEventHandler,
    primary: Label,
}
impl ForecastControl {
    pub fn new(ui: &naui::Ui, window: &naui::Window, smoke: bool, cell: &Stack, label: Label, primary: Label, gauge: quotra_gauge_ui::GaugeCell) -> naui::Result<Self> {
        let id = NEXT.with(|n| { let id = n.get(); n.set(id.checked_add(1).expect("hover ids exhausted")); id });
        gauge.set_hover_opacity(0.0);
        let hover = Rc::new(Hover { id, label, hovered: Cell::new(false), texts: RefCell::new(Default::default()), gauge, model: RefCell::new(Default::default()), stopped: Cell::new(false), window: window.downgrade(), smoke_allow_hidden: Cell::new(smoke), tasks: ui.tasks(), timer: RefCell::new(None), transition: RefCell::new(None), ticks: Cell::new(0) });
        TARGETS.with(|m| { m.borrow_mut().insert(id, Rc::downgrade(&hover)); });
        let entered = PointerEventHandler::new(move |_, _| { dispatch(id, true); Ok(()) });
        let exited = PointerEventHandler::new(move |_, _| { dispatch(id, false); Ok(()) });
        let element = cell.backend().native_element();
        element.PointerEntered(&entered).map_err(|e| naui::Error::new("install pointer entered", e.to_string()))?;
        element.PointerExited(&exited).map_err(|e| naui::Error::new("install pointer exited", e.to_string()))?;
        element.PointerCanceled(&exited).map_err(|e| naui::Error::new("install pointer canceled", e.to_string()))?;
        element.PointerCaptureLost(&exited).map_err(|e| naui::Error::new("install pointer capture lost", e.to_string()))?;
        Ok(Self { hover, entered, exited, primary })
    }
    pub fn render(&self, model: &CellModel) {
        if self.hover.stopped.get() { return; }
        {
            let mut cell = self.hover.model.borrow_mut();
            cell.primary.used = model.remaining.map(|remaining| 1.0 - remaining);
            cell.primary.forecast = model.default_text.clone();
            if let Some((_, reset)) = model.hover_text.split_once(" · 리셋 ") {
                cell.primary.reset_short = reset.to_owned();
            }
            self.hover.gauge.set_cell(cell.clone());
        }
        *self.hover.texts.borrow_mut() = (model.default_text.clone(), model.hover_text.clone());
        self.hover.select(self.hover.hovered.get());
        self.hover.label.set_tooltip(Some(&model.tooltip));
        self.primary.set_tooltip(Some(&model.tooltip));
        self.hover.gauge.widget().set_tooltip(Some(&model.tooltip));
        self.hover.label.set_accessible_label(Some(&model.accessibility_text));
        self.primary.set_color(match model.severity {
            Some(UsageSeverity::Watch) => TextColor::Warning,
            Some(UsageSeverity::Critical) => TextColor::Danger,
            _ => TextColor::Accent,
        });
    }
    /// Synthetic delegate invocation only: no cursor, input injection or shown window.
    pub fn smoke_hover(&self, entered: bool) -> windows_core::Result<()> {
        if entered { self.entered.Invoke(None, None) } else { self.exited.Invoke(None, None) }
    }
    pub fn smoke_allow_hidden(&self, allow: bool) { self.hover.smoke_allow_hidden.set(allow); }
    pub fn text(&self) -> String { self.hover.label.text() }
    pub fn set_model(&self, mut model: quotra_gauge_ui::Cell) {
        if self.hover.stopped.get() { return; }
        model.hovered = self.hover.hovered.get();
        self.hover.gauge.set_cell(model.clone());
        *self.hover.model.borrow_mut() = model;
    }
    pub fn clear_hover(&self) { if !self.hover.stopped.get() { self.hover.reset(); } }
    /// Installs a secondary-button callback on the cell's Canvas. Manual pointer
    /// events only reach user callbacks; no context menu is opened by the crate.
    pub fn on_secondary_click(&self, mut f: impl FnMut() + 'static) {
        self.hover.gauge.widget().on_pointer(move |event| {
            if event.phase == naui::PointerPhase::Down && event.button == Some(naui::PointerButton::Secondary) {
                f();
            }
        });
    }
    pub fn stop(&self) {
        self.clear_hover();
        self.hover.stopped.set(true);
        if let Some(timer) = self.hover.timer.borrow_mut().take() { timer.cancel(); }
    }
    pub fn stopped(&self) -> bool { self.hover.stopped.get() }
    pub fn canvas_name(&self) -> windows_core::Result<String> {
        use naui_winui3::Microsoft::UI::Xaml::{Automation::AutomationProperties, DependencyObject};
        use windows_core::Interface;
        let element = self.hover.gauge.widget().backend().native_element().cast::<DependencyObject>()?;
        Ok(AutomationProperties::GetName(&element)?.to_string())
    }
    pub fn model(&self) -> quotra_gauge_ui::Cell { self.hover.model.borrow().clone() }
    pub fn smoke_animation(&self) -> (f64, u64, bool) {
        (self.hover.gauge.hover_opacity(), self.hover.ticks.get(), self.hover.timer.borrow().as_ref().is_some_and(naui::Timer::is_active))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quotra_app_core::CatalogEntry;
    use quotra_core::UsageWindow;
    use quotra_forecast_ui::{ForecastView, UnknownReason};
    #[test]
    fn hover_transition_uses_120ms_and_reverses_from_current_value() {
        let start = Instant::now();
        let enter = Transition { from: 0.0, target: 1.0, started: start };
        assert_eq!(enter.value(start), 0.0);
        assert_eq!(enter.value(start + Duration::from_millis(60)), 0.5);
        assert!(!enter.done(start + Duration::from_millis(119)));
        assert!(enter.done(start + HOVER_DURATION));
        assert_eq!(enter.value(start + Duration::from_secs(1)), 1.0);
        let at = start + Duration::from_millis(60);
        let exit = Transition { from: enter.value(at), target: 0.0, started: at };
        assert_eq!(exit.value(at), 0.5);
        assert_eq!(exit.value(at + Duration::from_millis(60)), 0.25);
        assert_eq!(exit.value(at + HOVER_DURATION), 0.0);
        assert_eq!(exit.value(start), 0.5);
    }
    #[test]
    fn production_never_attests_even_valid_command_and_never_reads_other_accounts() {
        let now = DateTime::from_timestamp(1_700_000_600, 0).unwrap();
        let a = "commandcode-monthly-0123456789ABCDEF-individual-pro";
        let b = "commandcode-monthly-0123456789ABCDE0-individual-pro";
        let h = UsageHistory::new();
        h.record(a, UsageWindow::Primary, 0.1, (now - chrono::Duration::minutes(10)).fixed_offset());
        h.record(a, UsageWindow::Primary, 0.2, now.fixed_offset());

        for (id, key) in [("commandcode", a), ("commandcode", b), ("claude", "claude-observation-0"), ("codex", "codex-observation-0"), ("opencode-go", "opencode-go-observation-0")] {
            let mut s = ProviderState::new(CatalogEntry { id: id.into(), ..Default::default() }, true);
            s.apply(s.revision(), quotra_providers::ProviderSnapshot { primary: Some(quotra_providers::WindowUsage { used: 0.2, resets_at: None }), history_key: Some(key.into()), ..Default::default() }, now);
            let model = production_model(&s, &h, now.fixed_offset());
            assert!(matches!(model.forecast, ForecastView::Unknown { reason: UnknownReason::MissingIdentity, .. }));
            assert_eq!(model.default_text, "예측 미지원");
            assert!(model.tooltip.contains("계정 연동 미확인"));
            assert!(!format!("{} {} {}", model.default_text, model.hover_text, model.tooltip).contains(key));
        }
    }
}
