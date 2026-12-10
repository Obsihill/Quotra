//! Compile-only integration exercise. Never constructs a Ui or shows a window.
use naui::{Orientation, Ui};
use quotra_gauge_ui::{Appearance, Cell, GaugeCell, Quota, Slot};

#[allow(dead_code)]
fn embed_in_naui(ui: &Ui) -> naui::Result<()> {
    let row = ui.stack(Orientation::Horizontal)?;
    let mut model = Cell {
        name: "Example".into(),
        window_label: "주간".into(),
        monogram: "E".into(),
        primary: Quota {
            used: Some(0.25),
            ..Quota::default()
        },
        ..Cell::default()
    };
    let gauge = GaugeCell::new(ui, model.clone(), Appearance::FollowCanvas)?;
    row.append(gauge.widget());
    gauge.set_hovered(true);
    model.hovered = true;
    model.selected = Slot::Secondary;
    model.window_label = "세션".into();
    gauge.set_cell(model);
    gauge.set_appearance(Appearance::Dark);
    Ok(())
}

#[test]
fn compile_only_never_starts_ui() {
    let _ = embed_in_naui as fn(&Ui) -> naui::Result<()>;
}
