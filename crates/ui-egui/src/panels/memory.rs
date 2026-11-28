use super::{SoundApp, Ui, json, mono};

/// One recallable memory-location row: number button, editable name, comments, time, length, kind and delete.
fn memory_location_row(app: &mut SoundApp, ui: &mut Ui, index: usize, n: u32, name: &str, comments: &str, loc: &str, len: &str, kind: &str) {
    if ui.button(n.to_string()).on_hover_text(crate::localization::text("Recall")).clicked() {
        app.ui.memory_focus = true;
        app.ui.memory_cursor = Some(index);
        app.ui.memory_anchor = Some(index);
        app.ui.memory_selected = vec![n];
        let _ = app.run("markers.recall", json!({"number": n}));
    }
    let key = egui::Id::unique(("mem_name", n));
    let mut edit: String = ui.ctx().memory(|m| m.data.get_temp(key)).unwrap_or_else(|| name.to_string());
    let r = crate::widgets::named_text_field(ui.add(egui::TextEdit::singleline(&mut edit).desired_width(130.0)), crate::localization::text("Name"));
    if r.changed() {
        ui.ctx().memory_mut(|m| m.data.insert_temp(key, edit.clone()));
    }
    if r.lost_focus() && edit != name {
        let _ = app.run("markers.edit", json!({"number": n, "rename": edit}));
        ui.ctx().memory_mut(|m| m.data.remove::<String>(key));
    }
    let ckey = egui::Id::unique(("mem_comments", n));
    let mut cedit: String = ui.ctx().memory(|m| m.data.get_temp(ckey)).unwrap_or_else(|| comments.to_string());
    let cr =
        crate::widgets::named_text_field(ui.add(egui::TextEdit::singleline(&mut cedit).desired_width(160.0)), crate::localization::text("Comments"));
    if cr.changed() {
        ui.ctx().memory_mut(|m| m.data.insert_temp(ckey, cedit.clone()));
    }
    if cr.lost_focus() && cedit != comments {
        let _ = app.run("markers.edit", json!({"number": n, "comments": cedit}));
        ui.ctx().memory_mut(|m| m.data.remove::<String>(ckey));
    }
    ui.label(egui::RichText::new(loc).font(mono(11.0)));
    ui.label(egui::RichText::new(len).font(mono(11.0)));
    ui.label(crate::localization::text(kind));
    if crate::widgets::close_button(ui, "Delete marker").clicked() {
        let _ = app.run("markers.delete", json!({"number": n}));
    }
    ui.end_row();
}

pub(crate) fn memory_locations(app: &mut SoundApp, ui: &mut Ui) {
    ui.horizontal(|ui| {
        if ui.button(crate::localization::text("+ Marker")).clicked() {
            let _ = app.run("markers.add", json!({}));
        }
        if ui.button(crate::localization::text("+ Selection")).clicked() {
            let _ = app.run("markers.add", json!({"kind": "selection"}));
        }
    });
    let rows: Vec<(u32, String, String, String, String, String)> = {
        let s = app.engine.session();
        let f = |x: i64| s.format_position(x, s.edit.main_counter);
        s.markers
            .iter()
            .map(|m| {
                let kind = match m.kind {
                    soundcraft_model::MarkerKind::Marker => "marker",
                    soundcraft_model::MarkerKind::Selection => "selection",
                    soundcraft_model::MarkerKind::None => "none",
                };
                let len = if m.kind == soundcraft_model::MarkerKind::Selection { f(m.end - m.start) } else { String::new() };
                (m.number, m.name.clone(), m.comments.clone(), f(m.start), len, kind.to_string())
            })
            .collect()
    };
    egui::ScrollArea::vertical().show(ui, |ui| {
        egui::Grid::new("mem_grid").striped(true).num_columns(7).show(ui, |ui| {
            for h in ["#", "Name", "Comments", "Location", "Length", "Type", ""] {
                ui.label(egui::RichText::new(crate::localization::text(h)).strong());
            }
            ui.end_row();
            for (index, (n, name, comments, loc, len, kind)) in rows.iter().enumerate() {
                if app.ui.memory_scroll_to == Some(index) {
                    ui.scroll_to_rect(ui.min_rect(), Some(egui::Align::Center));
                    app.ui.memory_scroll_to = None;
                }
                memory_location_row(app, ui, index, *n, name, comments, loc, len, kind);
            }
        });
    });
}
