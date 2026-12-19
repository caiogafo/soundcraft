//! Setup › I/O: Pro Tools-style I/O Setup window with Input, Output, Bus, Insert,
//! Mic Preamps, and H/W Insert Delay tabs, expandable sub-paths, active checkboxes,
//! Output/Bus mapping grid, and Pro Tools-style stacked controls & footer.

use crate::SoundApp;
use crate::theme::{Tokens, bold, mono, regular};
use egui::{Align2, Color32, CornerRadius, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};
use serde_json::json;
use soundcraft_model::ChannelFormat;
use std::collections::{BTreeMap, BTreeSet};

const ROW_H: f32 = 22.0;
const HDR_H: f32 = 22.0;
const CELL_W: f32 = 24.0;
const ACTIVE_W: f32 = 24.0;
const NAME_W: f32 = 200.0;
const FMT_W: f32 = 88.0;
const MATRIX_CH: usize = 16;
const BUS_GRID_COLS: usize = 8;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum IoTab {
    Input,
    Output,
    #[default]
    Bus,
    Insert,
    MicPreamps,
    HwInsertDelay,
}

impl IoTab {
    const ALL: [Self; 6] = [Self::Input, Self::Output, Self::Bus, Self::Insert, Self::MicPreamps, Self::HwInsertDelay];

    const fn label(self) -> &'static str {
        match self {
            Self::Input => "Input",
            Self::Output => "Output",
            Self::Bus => "Bus",
            Self::Insert => "Insert",
            Self::MicPreamps => "Mic Preamps",
            Self::HwInsertDelay => "H/W Insert Delay",
        }
    }
}

#[derive(Debug, Clone, Default)]
struct IoSetupUiState {
    tab: IoTab,
    selected_row: Option<String>,
    expanded: BTreeSet<String>,
    inactive_paths: BTreeSet<String>,
    bus_output_map: BTreeMap<String, Option<String>>,
    custom_subpaths: BTreeMap<String, Vec<(String, ChannelFormat, usize)>>,
    hw_delays_ms: [f32; 8],
    new_path_format: Option<ChannelFormat>,
    new_path_name: String,
    show_new_path_bar: bool,
    default_scope: usize,
    controller_meter_path: String,
    audition_path: String,
    selected_map_ch: usize,
}

/// Setup › I/O window.
pub fn show(app: &mut SoundApp, ctx: &egui::Context) {
    let mut open = app.ui.show_io_setup;
    if !open {
        return;
    }
    let state_id = egui::Id::unique("io_setup_ui_state");
    let mut st: IoSetupUiState = ctx.memory(|m| m.data.get_temp(state_id)).unwrap_or_default();
    if st.controller_meter_path.is_empty() {
        st.controller_meter_path = first_output_name(app);
    }
    if st.audition_path.is_empty() {
        st.audition_path = first_output_name(app);
    }
    let mut close_clicked = false;

    egui::Window::new(crate::localization::text("I/O Setup"))
        .id(egui::Id::unique("io_setup_window"))
        .open(&mut open)
        .default_size(vec2(820.0, 620.0))
        .min_size(vec2(720.0, 480.0))
        .resizable(true)
        .collapsible(false)
        .show(ctx, |ui| {
            tab_strip(ui, &mut st.tab);
            ui.add_space(4.0);
            table_frame(ui, |ui| match st.tab {
                IoTab::Input => input_tab(app, ui, &mut st),
                IoTab::Output => output_tab(app, ui, &mut st),
                IoTab::Bus => bus_tab(app, ui, &mut st),
                IoTab::Insert => insert_tab(app, ui, &mut st),
                IoTab::MicPreamps => mic_preamps_tab(ui),
                IoTab::HwInsertDelay => hw_insert_delay_tab(ui, &mut st),
            });
            if st.show_new_path_bar {
                ui.add_space(4.0);
                new_path_inline_bar(app, ui, &mut st);
            }
            ui.add_space(6.0);
            middle_controls(app, ui, &mut st);
            if st.tab == IoTab::Output {
                ui.add_space(4.0);
                output_mapping_strip(app, ui, &mut st);
            }
            ui.add_space(6.0);
            overwrite_checkbox(app, ui);
            ui.add_space(4.0);
            ui.separator();
            close_clicked = bottom_footer(app, ui);
        });

    if close_clicked {
        open = false;
    }
    ctx.memory_mut(|m| m.data.insert_temp(state_id, st));
    app.ui.show_io_setup = open;
}

fn first_output_name(app: &SoundApp) -> String {
    app.engine.session().outputs.first().map(|o| o.name.clone()).unwrap_or_else(|| "Out 1-2".to_string())
}

fn tab_strip(ui: &mut Ui, active: &mut IoTab) {
    let t = Tokens::current();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for tab in IoTab::ALL {
            let selected = *active == tab;
            let fill = if selected { t.panel_bg2 } else { t.toolbar_group };
            let stroke = Stroke::new(1.0, if selected { t.accent } else { t.border });
            let btn = egui::Button::new(RichText::new(crate::localization::text(tab.label())).strong().size(11.5))
                .fill(fill)
                .stroke(stroke)
                .min_size(vec2(0.0, 24.0))
                .corner_radius(CornerRadius { nw: 4, ne: 4, sw: 0, se: 0 });
            if ui.add(btn).clicked() {
                *active = tab;
            }
        }
    });
}

fn table_frame(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    let t = Tokens::current();
    egui::Frame::new().fill(t.panel_bg).stroke(Stroke::new(1.0, t.border)).corner_radius(2.0).inner_margin(egui::Margin::same(0)).show(ui, |ui| {
        let avail = ui.available_width();
        if avail.is_finite() {
            ui.set_min_width(avail);
        }
        body(ui);
    });
}

fn active_check_cell(ui: &mut Ui, active: &mut bool) {
    let t = Tokens::current();
    let (rect, resp) = ui.allocate_exact_size(vec2(ACTIVE_W, ROW_H), Sense::click());
    if resp.clicked() {
        *active = !*active;
    }
    let box_rect = Rect::from_center_size(rect.center(), vec2(13.0, 13.0));
    let p = ui.painter();
    let fill = if *active { t.meter_green.gamma_multiply(0.85) } else { t.panel_bg2 };
    p.rect_filled(box_rect, CornerRadius::same(2), fill);
    p.rect_stroke(box_rect, CornerRadius::same(2), Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
    if *active {
        let c = box_rect.center();
        let stroke = Stroke::new(1.8, Color32::WHITE);
        p.line_segment([pos2(c.x - 3.5, c.y + 0.5), pos2(c.x - 1.0, c.y + 3.0)], stroke);
        p.line_segment([pos2(c.x - 1.0, c.y + 3.0), pos2(c.x + 3.8, c.y - 2.8)], stroke);
    }
}

fn disclosure_cell(ui: &mut Ui, expanded: &mut bool, expandable: bool) {
    let t = Tokens::current();
    let (rect, resp) = ui.allocate_exact_size(vec2(14.0, ROW_H), if expandable { Sense::click() } else { Sense::hover() });
    if expandable {
        if resp.clicked() {
            *expanded = !*expanded;
        }
        let c = rect.center();
        let pts = if *expanded {
            vec![pos2(c.x - 4.0, c.y - 2.0), pos2(c.x + 4.0, c.y - 2.0), pos2(c.x, c.y + 3.5)]
        } else {
            vec![pos2(c.x - 2.0, c.y - 4.0), pos2(c.x + 3.5, c.y), pos2(c.x - 2.0, c.y + 4.0)]
        };
        ui.painter().add(egui::Shape::convex_polygon(pts, t.text_dim, Stroke::NONE));
    }
}

fn draw_channel_grid(ui: &mut Ui, cols: usize, labels: &[Option<String>], accent: Color32, interactive: bool) -> Option<usize> {
    let t = Tokens::current();
    let mut clicked = None;
    let (rect, resp) = ui.allocate_exact_size(vec2((cols as f32) * CELL_W, ROW_H), if interactive { Sense::click() } else { Sense::hover() });
    let p = ui.painter();
    for c in 0..cols {
        let x0 = rect.min.x + (c as f32) * CELL_W;
        let cell = Rect::from_min_size(pos2(x0, rect.min.y), vec2(CELL_W, ROW_H));
        if (c / 2) % 2 == 1 {
            p.rect_filled(cell, 0.0, t.panel_bg2.gamma_multiply(0.45));
        }
        if let Some(Some(lbl)) = labels.get(c) {
            p.rect_filled(cell.shrink2(vec2(1.0, 2.0)), CornerRadius::same(2), accent);
            p.text(cell.center(), Align2::CENTER_CENTER, lbl, bold(10.0), Color32::WHITE);
        }
        p.line_segment([pos2(x0, rect.min.y), pos2(x0, rect.max.y)], Stroke::new(1.0, t.border.gamma_multiply(0.55)));
    }
    p.line_segment([pos2(rect.max.x, rect.min.y), pos2(rect.max.x, rect.max.y)], Stroke::new(1.0, t.border.gamma_multiply(0.55)));
    if interactive
        && resp.clicked()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let idx = ((pos.x - rect.min.x) / CELL_W).floor() as isize;
        if (0..cols as isize).contains(&idx) {
            clicked = Some(idx as usize);
        }
    }
    clicked
}

fn finite_width(ui: &Ui, min_w: f32) -> f32 {
    let avail = ui.available_width();
    if avail.is_finite() { avail.max(min_w) } else { min_w }
}

fn bus_header(ui: &mut Ui) {
    let t = Tokens::current();
    let min_w = ACTIVE_W + 16.0 + NAME_W + FMT_W + (BUS_GRID_COLS as f32) * CELL_W + 210.0;
    let w = finite_width(ui, min_w);
    let (rect, _) = ui.allocate_exact_size(vec2(w, HDR_H), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 0.0, t.toolbar_group);
    let x_name = rect.min.x;
    let x_fmt = x_name + ACTIVE_W + NAME_W + 16.0;
    let x_ch = x_fmt + FMT_W + 6.0;
    let x_map = x_ch + (BUS_GRID_COLS as f32) * CELL_W + 6.0;

    p.text(
        pos2(x_name + (ACTIVE_W + NAME_W) * 0.5, rect.center().y),
        Align2::CENTER_CENTER,
        crate::localization::text("Name"),
        bold(11.0),
        t.header_text,
    );
    p.text(pos2(x_fmt + FMT_W * 0.5, rect.center().y), Align2::CENTER_CENTER, crate::localization::text("Format"), bold(11.0), t.header_text);
    p.text(
        pos2(x_ch + (BUS_GRID_COLS as f32) * CELL_W * 0.5, rect.center().y),
        Align2::CENTER_CENTER,
        crate::localization::text("Channels"),
        bold(11.0),
        t.header_text,
    );
    p.text(
        pos2((x_map + rect.max.x) * 0.5, rect.center().y),
        Align2::CENTER_CENTER,
        crate::localization::text("Mapping to Output"),
        bold(11.0),
        t.header_text,
    );

    for sx in [x_fmt, x_ch, x_map] {
        p.line_segment([pos2(sx, rect.min.y), pos2(sx, rect.max.y)], Stroke::new(1.0, t.border));
    }
    p.line_segment([pos2(rect.min.x, rect.max.y), pos2(rect.max.x, rect.max.y)], Stroke::new(1.0, t.border));
}

fn bus_tab(app: &mut SoundApp, ui: &mut Ui, st: &mut IoSetupUiState) {
    let t = Tokens::current();
    bus_header(ui);
    let outputs: Vec<(String, ChannelFormat)> = app.engine.session().outputs.iter().map(|o| (o.name.clone(), o.format)).collect();
    let busses: Vec<(String, ChannelFormat)> = app.engine.session().busses.iter().map(|b| (b.name.clone(), b.format)).collect();
    let out_names: Vec<String> = outputs.iter().map(|(n, _)| n.clone()).collect();

    egui::ScrollArea::vertical().id_salt("io_bus_table_scroll").max_height(310.0).auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;

        // Output-mapped busses at top (matches Pro Tools Bus tab: Analog 1-2 / Out 1-6, Out 7-8, ...).
        for (idx, (out_name, fmt)) in outputs.iter().enumerate() {
            let row_key = format!("out:{out_name}");
            let selected = st.selected_row.as_deref() == Some(row_key.as_str());
            let mut active = !st.inactive_paths.contains(&row_key);
            let mut expanded = st.expanded.contains(&row_key);
            let bg = row_tint(t, selected, idx);

            egui::Frame::new().fill(bg).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    active_check_cell(ui, &mut active);
                    disclosure_cell(ui, &mut expanded, fmt.channels() > 1);
                    let name_bg = if selected { t.accent_dark.gamma_multiply(0.42) } else { t.accent_dark.gamma_multiply(0.16) };
                    let (nr, nresp) = ui.allocate_exact_size(vec2(NAME_W, ROW_H), Sense::click());
                    ui.painter().rect_filled(nr, 0.0, name_bg);
                    ui.painter().text(pos2(nr.min.x + 6.0, nr.center().y), Align2::LEFT_CENTER, out_name, regular(11.5), t.header_text);
                    if nresp.clicked() {
                        st.selected_row = Some(row_key.clone());
                    }
                    ui.add_sized(
                        [FMT_W, ROW_H],
                        egui::Label::new(RichText::new(crate::localization::text(fmt.label())).size(11.0).color(t.text_dim)),
                    );
                    let mut cells = vec![None; BUS_GRID_COLS];
                    for ch in 0..fmt.channels().min(BUS_GRID_COLS) {
                        cells[ch] = Some(fmt.channel_label(ch).to_string());
                    }
                    let _ = draw_channel_grid(ui, BUS_GRID_COLS, &cells, t.accent_dark.gamma_multiply(0.75), false);
                    let mut mapped_on = true;
                    active_check_cell(ui, &mut mapped_on);
                    ui.label(RichText::new(out_name).size(11.0));
                });
            });
            set_membership(&mut st.inactive_paths, &row_key, !active);
            set_membership(&mut st.expanded, &row_key, expanded);
            if expanded {
                draw_subpath_rows(ui, out_name, *fmt, BUS_GRID_COLS, true, t);
            }
        }

        // Internal mix busses (Bus 1-2, Verb, ...).
        for (idx, (name, fmt)) in busses.into_iter().enumerate() {
            let row_key = format!("bus:{name}");
            let selected = st.selected_row.as_deref() == Some(row_key.as_str());
            let mut active = !st.inactive_paths.contains(&row_key);
            let mut expanded = st.expanded.contains(&row_key);
            let bg = row_tint(t, selected, outputs.len() + idx);
            let mapped = st.bus_output_map.get(&name).cloned().flatten();

            egui::Frame::new().fill(bg).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    active_check_cell(ui, &mut active);
                    disclosure_cell(ui, &mut expanded, fmt.channels() > 1 || st.custom_subpaths.contains_key(&name));
                    let name_bg = if selected { t.accent_dark.gamma_multiply(0.42) } else { t.accent_dark.gamma_multiply(0.16) };
                    egui::Frame::new().fill(name_bg).show(ui, |ui| {
                        let key = egui::Id::unique(("bus_name", name.clone()));
                        let mut edit: String = ui.ctx().memory(|m| m.data.get_temp(key)).unwrap_or_else(|| name.clone());
                        let r = crate::widgets::named_text_field(
                            ui.add_sized([NAME_W, ROW_H - 3.0], egui::TextEdit::singleline(&mut edit).frame(egui::Frame::NONE)),
                            &crate::localized_format!("Bus name: {name}", name = name),
                        );
                        if r.gained_focus() || r.clicked() {
                            st.selected_row = Some(row_key.clone());
                        }
                        ui.ctx().memory_mut(|m| m.data.insert_temp(key, edit.clone()));
                        if r.lost_focus() && edit.trim() != name && !edit.trim().is_empty() {
                            let new_n = edit.trim().to_string();
                            if app.run("setup.io", json!({"action": "rename_bus", "name": name, "new_name": new_n})).is_ok() {
                                st.selected_row = Some(format!("bus:{new_n}"));
                            }
                        }
                    });

                    ui.allocate_ui_with_layout(vec2(FMT_W, ROW_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let fmt_combo = craft_ui::ComboBox::from_id_salt(("bus_fmt", name.clone()))
                            .width(FMT_W - 6.0)
                            .height(300.0)
                            .selected_text(crate::localization::text(fmt.label()))
                            .show_ui(ui, |ui| {
                                for f in ChannelFormat::ALL.into_iter().filter(|f| f.channels() <= 16 && !f.is_ambisonic()) {
                                    if ui.selectable_label(f == fmt, crate::localization::text(f.label())).clicked() && f != fmt {
                                        let _ = app.run("setup.io", json!({"action": "format_bus", "name": name, "format": f.label()}));
                                    }
                                }
                            });
                        fmt_combo.response.accessible_name(crate::localized_format!("Bus format: {name}", name = name));
                    });

                    let mut cells = vec![None; BUS_GRID_COLS];
                    for ch in 0..fmt.channels().min(BUS_GRID_COLS) {
                        cells[ch] = Some(fmt.channel_label(ch).to_string());
                    }
                    if draw_channel_grid(ui, BUS_GRID_COLS, &cells, t.accent_dark.gamma_multiply(0.85), true).is_some() {
                        st.selected_row = Some(row_key.clone());
                    }

                    let mut map_on = mapped.is_some();
                    active_check_cell(ui, &mut map_on);
                    if map_on && mapped.is_none() {
                        st.bus_output_map.insert(name.clone(), out_names.first().cloned());
                    } else if !map_on && mapped.is_some() {
                        st.bus_output_map.insert(name.clone(), None);
                    }
                    if let Some(cur_out) = st.bus_output_map.get(&name).cloned().flatten() {
                        let map_combo =
                            craft_ui::ComboBox::from_id_salt(("bus_map_out", name.clone())).width(120.0).selected_text(&cur_out).show_ui(ui, |ui| {
                                for o in &out_names {
                                    if ui.selectable_label(cur_out == *o, o).clicked() {
                                        st.bus_output_map.insert(name.clone(), Some(o.clone()));
                                    }
                                }
                            });
                        map_combo.response.accessible_name(crate::localized_format!("Mapping to Output: {name}", name = name));
                    }
                });
            });
            set_membership(&mut st.inactive_paths, &row_key, !active);
            set_membership(&mut st.expanded, &row_key, expanded);
            if expanded {
                draw_subpath_rows(ui, &name, fmt, BUS_GRID_COLS, false, t);
                if let Some(subs) = st.custom_subpaths.get(&name) {
                    for (sub_name, sub_fmt, start_col) in subs {
                        draw_single_subpath_row(ui, sub_name, *sub_fmt, *start_col, BUS_GRID_COLS, t);
                    }
                }
            }
        }
    });
}

fn matrix_header(ui: &mut Ui, device_title: &str) {
    let t = Tokens::current();
    let left_w = ACTIVE_W + 16.0 + NAME_W + FMT_W + 10.0;
    let total_w = finite_width(ui, left_w + (MATRIX_CH as f32) * CELL_W);
    let (rect, _) = ui.allocate_exact_size(vec2(total_w, HDR_H * 2.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 0.0, t.toolbar_group);
    let split_x = rect.min.x + left_w;
    let mid_y = rect.min.y + HDR_H;

    p.text(
        pos2(rect.min.x + (ACTIVE_W + NAME_W) * 0.5, rect.min.y + HDR_H * 0.5),
        Align2::CENTER_CENTER,
        crate::localization::text("Name"),
        bold(11.0),
        t.header_text,
    );
    p.text(
        pos2(rect.min.x + ACTIVE_W + 16.0 + NAME_W + FMT_W * 0.5, rect.min.y + HDR_H * 0.5),
        Align2::CENTER_CENTER,
        crate::localization::text("Format"),
        bold(11.0),
        t.header_text,
    );
    p.text(pos2(split_x + 8.0, rect.min.y + HDR_H * 0.5), Align2::LEFT_CENTER, device_title, bold(11.0), t.header_text);

    for c in 0..MATRIX_CH {
        let x0 = split_x + (c as f32) * CELL_W;
        let cell = Rect::from_min_size(pos2(x0, mid_y), vec2(CELL_W, HDR_H));
        if (c / 2) % 2 == 1 {
            p.rect_filled(cell, 0.0, t.panel_bg2.gamma_multiply(0.55));
        }
        p.line_segment([pos2(x0, mid_y), pos2(x0, rect.max.y)], Stroke::new(1.0, t.border));
        p.text(cell.center(), Align2::CENTER_CENTER, format!("{}", c + 1), mono(10.0), t.text_dim);
    }
    p.line_segment([pos2(split_x, rect.min.y), pos2(split_x, rect.max.y)], Stroke::new(1.2, t.border));
    p.line_segment([pos2(rect.min.x, mid_y), pos2(rect.max.x, mid_y)], Stroke::new(1.0, t.border));
    p.line_segment([pos2(rect.min.x, rect.max.y), pos2(rect.max.x, rect.max.y)], Stroke::new(1.0, t.border));
}

fn output_tab(app: &mut SoundApp, ui: &mut Ui, st: &mut IoSetupUiState) {
    let t = Tokens::current();
    let main = app.engine.session().main_format();
    let dev_name = app.ui.audio.output.as_deref().unwrap_or(crate::localization::text("System Default Output"));
    let header_title = format!("{dev_name} (1–{MATRIX_CH})");

    egui::ScrollArea::both().id_salt("io_output_scroll").max_height(255.0).auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        matrix_header(ui, &header_title);

        let outputs = app.engine.session().outputs.clone();
        let main_name = outputs.first().map(|o| o.name.clone()).unwrap_or_else(|| "Out 1-2".to_string());
        let main_key = format!("out:{main_name}");
        let main_selected = st.selected_row.is_none() || st.selected_row.as_deref() == Some(main_key.as_str());
        let mut main_active = !st.inactive_paths.contains(&main_key);
        let mut main_expanded = st.expanded.contains(&main_key);
        let bg = row_tint(t, main_selected, 0);

        egui::Frame::new().fill(bg).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                active_check_cell(ui, &mut main_active);
                disclosure_cell(ui, &mut main_expanded, main.channels() > 1);
                let name_bg = if main_selected { t.accent_dark.gamma_multiply(0.42) } else { t.accent_dark.gamma_multiply(0.16) };
                let (nr, nresp) = ui.allocate_exact_size(vec2(NAME_W, ROW_H), Sense::click());
                ui.painter().rect_filled(nr, 0.0, name_bg);
                ui.painter().text(
                    pos2(nr.min.x + 6.0, nr.center().y),
                    Align2::LEFT_CENTER,
                    format!("{main_name} ({})", crate::localization::text("Main")),
                    bold(11.5),
                    t.header_text,
                );
                if nresp.clicked() {
                    st.selected_row = Some(main_key.clone());
                }
                let main_fmt = craft_ui::ComboBox::from_id_salt("io_main_output_format")
                    .width(FMT_W - 6.0)
                    .height(300.0)
                    .selected_text(crate::localization::text(main.label()))
                    .show_ui(ui, |ui| {
                        for f in ChannelFormat::ALL.into_iter().filter(|f| (2..=16).contains(&f.channels())) {
                            if ui.selectable_label(f == main, crate::localization::text(f.label())).clicked() && f != main {
                                let _ = app.run("setup.main_format", json!({"format": f.label()}));
                            }
                        }
                    });
                main_fmt.response.accessible_name(crate::localization::text("Main Output Format"));
                let mut cells: Vec<Option<String>> = vec![None; MATRIX_CH];
                let nch = main.channels().max(2);
                for c in 0..nch {
                    let mapped = if app.ui.audio.output_map.is_empty() { Some(c) } else { app.ui.audio.output_map.get(c).copied().flatten() };
                    if let Some(phys) = mapped
                        && let Some(slot) = cells.get_mut(phys)
                    {
                        let lbl = main.channel_label(c);
                        match slot {
                            Some(existing) => {
                                existing.push('+');
                                existing.push_str(&lbl);
                            }
                            None => *slot = Some(lbl.to_string()),
                        }
                    }
                }
                if let Some(col) = draw_channel_grid(ui, MATRIX_CH, &cells, t.accent_dark, true) {
                    st.selected_row = Some(main_key.clone());
                    if let Some(map) = click_main_output_grid(&app.ui.audio.output_map, nch, &mut st.selected_map_ch, col) {
                        apply_output_map(app, map);
                    }
                }
            });
        });
        set_membership(&mut st.inactive_paths, &main_key, !main_active);
        set_membership(&mut st.expanded, &main_key, main_expanded);
        if main_expanded {
            draw_subpath_rows(ui, &main_name, main, MATRIX_CH, false, t);
        }

        for (idx, o) in outputs.iter().enumerate().skip(1) {
            let row_key = format!("out:{}", o.name);
            let selected = st.selected_row.as_deref() == Some(row_key.as_str());
            let mut active = !st.inactive_paths.contains(&row_key);
            let mut expanded = st.expanded.contains(&row_key);
            let bg = row_tint(t, selected, idx);

            egui::Frame::new().fill(bg).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    active_check_cell(ui, &mut active);
                    disclosure_cell(ui, &mut expanded, o.format.channels() > 1);
                    let name_bg = if selected { t.accent_dark.gamma_multiply(0.42) } else { t.accent_dark.gamma_multiply(0.16) };
                    egui::Frame::new().fill(name_bg).show(ui, |ui| {
                        let key = egui::Id::unique(("io_out_name", o.name.clone()));
                        let mut edit: String = ui.ctx().memory(|m| m.data.get_temp(key)).unwrap_or_else(|| o.name.clone());
                        let r = crate::widgets::named_text_field(
                            ui.add_sized([NAME_W, ROW_H - 3.0], egui::TextEdit::singleline(&mut edit).frame(egui::Frame::NONE)),
                            &crate::localized_format!("Output path: {name}", name = o.name),
                        );
                        if r.gained_focus() || r.clicked() {
                            st.selected_row = Some(row_key.clone());
                        }
                        ui.ctx().memory_mut(|m| m.data.insert_temp(key, edit.clone()));
                        if r.lost_focus() && edit.trim() != o.name && !edit.trim().is_empty() {
                            let new_n = edit.trim().to_string();
                            if app.run("setup.io", json!({"action": "rename_output", "name": o.name, "new_name": new_n})).is_ok() {
                                st.selected_row = Some(format!("out:{new_n}"));
                            }
                        }
                    });
                    let out_fmt = craft_ui::ComboBox::from_id_salt(("io_out_fmt", o.name.clone()))
                        .width(FMT_W - 6.0)
                        .height(300.0)
                        .selected_text(crate::localization::text(o.format.label()))
                        .show_ui(ui, |ui| {
                            for f in ChannelFormat::ALL.into_iter().filter(|f| f.channels() <= 16 && !f.is_ambisonic()) {
                                if ui.selectable_label(f == o.format, crate::localization::text(f.label())).clicked() && f != o.format {
                                    let _ = app.run("setup.io", json!({"action": "format_output", "name": o.name, "format": f.label()}));
                                }
                            }
                        });
                    out_fmt.response.accessible_name(crate::localized_format!("Output format: {name}", name = o.name));
                    let mut cells = vec![None; MATRIX_CH];
                    let start = usize::from(o.first_channel);
                    for ch in 0..o.format.channels() {
                        if let Some(slot) = cells.get_mut(start + ch) {
                            *slot = Some(o.format.channel_label(ch).to_string());
                        }
                    }
                    if let Some(col) = draw_channel_grid(ui, MATRIX_CH, &cells, t.accent_dark.gamma_multiply(0.85), true) {
                        st.selected_row = Some(row_key.clone());
                        let _ = app.run("setup.io", json!({"action": "move_output", "name": o.name, "first_channel": col}));
                    }
                });
            });
            set_membership(&mut st.inactive_paths, &row_key, !active);
            set_membership(&mut st.expanded, &row_key, expanded);
            if expanded {
                draw_subpath_rows_offset(ui, &o.name, o.format, usize::from(o.first_channel), MATRIX_CH, t);
            }
        }
    });
}

fn input_tab(app: &mut SoundApp, ui: &mut Ui, st: &mut IoSetupUiState) {
    let t = Tokens::current();
    let dev_name = app.ui.audio.input.as_deref().unwrap_or(crate::localization::text("System Default Input"));
    let header_title = format!("{dev_name} (1–{MATRIX_CH})");
    egui::ScrollArea::both().id_salt("io_input_scroll").max_height(310.0).auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        matrix_header(ui, &header_title);
        let rows: [(&str, ChannelFormat, usize); 6] = [
            ("In 1-2", ChannelFormat::Stereo, 0),
            ("In 1", ChannelFormat::Mono, 0),
            ("In 2", ChannelFormat::Mono, 1),
            ("In 3-4", ChannelFormat::Stereo, 2),
            ("In 5-6", ChannelFormat::Stereo, 4),
            ("In 7-8", ChannelFormat::Stereo, 6),
        ];
        for (idx, (name, fmt, start)) in rows.into_iter().enumerate() {
            let row_key = format!("in:{name}");
            let selected = st.selected_row.as_deref() == Some(row_key.as_str());
            let mut active = !st.inactive_paths.contains(&row_key);
            let mut expanded = st.expanded.contains(&row_key);
            egui::Frame::new().fill(row_tint(t, selected, idx)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    active_check_cell(ui, &mut active);
                    disclosure_cell(ui, &mut expanded, fmt.channels() > 1);
                    let name_bg = if selected { t.accent_dark.gamma_multiply(0.42) } else { t.accent_dark.gamma_multiply(0.16) };
                    let (nr, nresp) = ui.allocate_exact_size(vec2(NAME_W, ROW_H), Sense::click());
                    ui.painter().rect_filled(nr, 0.0, name_bg);
                    ui.painter().text(pos2(nr.min.x + 6.0, nr.center().y), Align2::LEFT_CENTER, name, regular(11.5), t.header_text);
                    if nresp.clicked() {
                        st.selected_row = Some(row_key.clone());
                    }
                    ui.add_sized(
                        [FMT_W, ROW_H],
                        egui::Label::new(RichText::new(crate::localization::text(fmt.label())).size(11.0).color(t.text_dim)),
                    );
                    let mut cells = vec![None; MATRIX_CH];
                    for ch in 0..fmt.channels() {
                        if let Some(slot) = cells.get_mut(start + ch) {
                            *slot = Some(fmt.channel_label(ch).to_string());
                        }
                    }
                    let _ = draw_channel_grid(ui, MATRIX_CH, &cells, t.meter_green.gamma_multiply(0.75), false);
                });
            });
            set_membership(&mut st.inactive_paths, &row_key, !active);
            set_membership(&mut st.expanded, &row_key, expanded);
            if expanded {
                draw_subpath_rows_offset(ui, name, fmt, start, MATRIX_CH, t);
            }
        }
    });
}

fn insert_tab(app: &mut SoundApp, ui: &mut Ui, st: &mut IoSetupUiState) {
    let t = Tokens::current();
    let dev_name = app.ui.audio.output.as_deref().unwrap_or(crate::localization::text("Hardware Inserts"));
    let header_title = format!("{dev_name} (1–{MATRIX_CH})");
    egui::ScrollArea::both().id_salt("io_insert_scroll").max_height(310.0).auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        matrix_header(ui, &header_title);
        for pair in 0..4usize {
            let start = pair * 2;
            let name = format!("Insert {}-{}", start + 1, start + 2);
            let row_key = format!("ins:{name}");
            let selected = st.selected_row.as_deref() == Some(row_key.as_str());
            let mut active = !st.inactive_paths.contains(&row_key);
            let mut expanded = st.expanded.contains(&row_key);
            egui::Frame::new().fill(row_tint(t, selected, pair)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    active_check_cell(ui, &mut active);
                    disclosure_cell(ui, &mut expanded, true);
                    let (nr, nresp) = ui.allocate_exact_size(vec2(NAME_W, ROW_H), Sense::click());
                    ui.painter().rect_filled(nr, 0.0, t.accent_dark.gamma_multiply(0.16));
                    ui.painter().text(pos2(nr.min.x + 6.0, nr.center().y), Align2::LEFT_CENTER, &name, regular(11.5), t.header_text);
                    if nresp.clicked() {
                        st.selected_row = Some(row_key.clone());
                    }
                    ui.add_sized([FMT_W, ROW_H], egui::Label::new(RichText::new(crate::localization::text("Stereo")).size(11.0).color(t.text_dim)));
                    let mut cells = vec![None; MATRIX_CH];
                    cells[start] = Some("L".into());
                    cells[start + 1] = Some("R".into());
                    let _ = draw_channel_grid(ui, MATRIX_CH, &cells, t.text_dim.gamma_multiply(0.75), false);
                });
            });
            set_membership(&mut st.inactive_paths, &row_key, !active);
            set_membership(&mut st.expanded, &row_key, expanded);
            if expanded {
                draw_subpath_rows_offset(ui, &name, ChannelFormat::Stereo, start, MATRIX_CH, t);
            }
        }
    });
}

fn mic_preamps_tab(ui: &mut Ui) {
    let t = Tokens::current();
    egui::ScrollArea::vertical().id_salt("io_micpre_scroll").max_height(310.0).auto_shrink([false, false]).show(ui, |ui| {
        egui::Grid::new("io_micpre_grid").num_columns(4).spacing([14.0, 4.0]).striped(true).show(ui, |ui| {
            ui.label(RichText::new(crate::localization::text("Channel")).strong());
            ui.label(RichText::new(crate::localization::text("Mic Preamp")).strong());
            ui.label(RichText::new(crate::localization::text("Input Path")).strong());
            ui.label(RichText::new(crate::localization::text("Status")).strong());
            ui.end_row();
            for ch in 1..=8 {
                ui.label(format!("{ch}"));
                ui.label(format!("Pre {ch}"));
                ui.label(format!("In {ch}"));
                ui.label(RichText::new(crate::localization::text("Unassigned")).color(t.text_dim));
                ui.end_row();
            }
        });
    });
}

fn hw_insert_delay_tab(ui: &mut Ui, st: &mut IoSetupUiState) {
    egui::ScrollArea::vertical().id_salt("io_hwdelay_scroll").max_height(310.0).auto_shrink([false, false]).show(ui, |ui| {
        egui::Grid::new("io_hwdelay_grid").num_columns(3).spacing([16.0, 4.0]).striped(true).show(ui, |ui| {
            ui.label(RichText::new(crate::localization::text("Hardware Insert")).strong());
            ui.label(RichText::new(crate::localization::text("Delay (ms)")).strong());
            ui.label(RichText::new(crate::localization::text("Samples (48 kHz)")).strong());
            ui.end_row();
            for (i, ms) in st.hw_delays_ms.iter_mut().enumerate() {
                ui.label(format!("Insert {}", i + 1));
                ui.add(egui::DragValue::new(ms).range(0.0..=500.0).speed(0.05).suffix(" ms")).accessible_name(format!("Insert {} delay", i + 1));
                ui.label(format!("{}", (*ms * 48.0).round() as u32));
                ui.end_row();
            }
        });
    });
}

fn new_path_inline_bar(app: &mut SoundApp, ui: &mut Ui, st: &mut IoSetupUiState) {
    let t = Tokens::current();
    let default_fmt = app.engine.session().main_format();
    let mut fmt = st.new_path_format.unwrap_or(default_fmt);
    egui::Frame::new().fill(t.panel_bg2).stroke(Stroke::new(1.0, t.accent)).corner_radius(3.0).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(crate::localization::text("New Path")).strong());
            crate::widgets::named_text_field(
                ui.add(egui::TextEdit::singleline(&mut st.new_path_name).hint_text(crate::localization::text("Name")).desired_width(160.0)),
                crate::localization::text("New Path"),
            );
            let combo = craft_ui::ComboBox::from_id_salt("io_new_path_fmt")
                .width(96.0)
                .height(300.0)
                .selected_text(crate::localization::text(fmt.label()))
                .show_ui(ui, |ui| {
                    for f in ChannelFormat::ALL.into_iter().filter(|f| f.channels() <= 16 && !f.is_ambisonic()) {
                        if ui.selectable_label(f == fmt, crate::localization::text(f.label())).clicked() {
                            fmt = f;
                        }
                    }
                });
            combo.response.accessible_name(crate::localization::text("New Path Format"));
            st.new_path_format = Some(fmt);
            if ui.button(crate::localization::text("Create")).clicked() {
                create_new_path(app, st, fmt);
                st.show_new_path_bar = false;
            }
            if ui.button(crate::localization::text("Cancel")).clicked() {
                st.show_new_path_bar = false;
            }
        });
    });
}

fn middle_controls(app: &mut SoundApp, ui: &mut Ui, st: &mut IoSetupUiState) {
    let t = Tokens::current();
    let out_names: Vec<String> = app.engine.session().outputs.iter().map(|o| o.name.clone()).collect();
    let main = app.engine.session().main_format();
    let can_modify = matches!(st.tab, IoTab::Bus | IoTab::Output);
    let can_delete = st.selected_row.as_deref().is_some_and(|r| {
        if let Some(name) = r.strip_prefix("bus:") {
            app.engine.session().bus_by_name(name).is_some()
        } else if let Some(name) = r.strip_prefix("out:") {
            app.engine.session().outputs.iter().skip(1).any(|o| o.name == name)
        } else {
            false
        }
    });
    let can_subpath = st.selected_row.as_deref().is_some_and(|r| r.starts_with("bus:"));

    ui.columns(2, |cols| {
        // Left column: stacked Pro Tools action buttons.
        let btn_w = 126.0;
        if cols[0]
            .add_enabled_ui(can_modify, |ui| ui.add_sized([btn_w, 22.0], egui::Button::new(crate::localization::text("New Path..."))))
            .inner
            .clicked()
        {
            st.show_new_path_bar = !st.show_new_path_bar;
            st.new_path_name.clear();
        }
        if cols[0]
            .add_enabled_ui(can_subpath, |ui| ui.add_sized([btn_w, 22.0], egui::Button::new(crate::localization::text("New Sub-Path"))))
            .inner
            .clicked()
        {
            add_subpath_for_selected(st);
        }
        if cols[0]
            .add_enabled_ui(can_delete, |ui| ui.add_sized([btn_w, 22.0], egui::Button::new(crate::localization::text("Delete Path"))))
            .inner
            .clicked()
        {
            delete_selected_path(app, st);
        }
        cols[0].horizontal(|ui| {
            if ui.add_sized([btn_w, 22.0], egui::Button::new(crate::localization::text("Default"))).clicked() {
                apply_default_io(app, st);
            }
            let scopes = ["All Busses", "All Formats", "Stereo Only"];
            let scope_label = scopes.get(st.default_scope).copied().unwrap_or(scopes[0]);
            let scope_combo = craft_ui::ComboBox::from_id_salt("io_default_scope")
                .width(126.0)
                .selected_text(crate::localization::text(scope_label))
                .show_ui(ui, |ui| {
                    for (i, &s) in scopes.iter().enumerate() {
                        ui.selectable_value(&mut st.default_scope, i, crate::localization::text(s));
                    }
                });
            scope_combo.response.accessible_name(crate::localization::text("Default Scope"));
        });

        // Right column: active count + Controller Meter Path + Audition Paths + Default Output Bus.
        cols[1].vertical(|ui| {
            let count_text = match st.tab {
                IoTab::Bus => format!(
                    "{}: {} / 256",
                    crate::localization::text("Active Busses"),
                    app.engine.session().busses.len() + app.engine.session().outputs.len()
                ),
                IoTab::Output => format!("{}: {} / 64", crate::localization::text("Active Outputs"), app.engine.session().outputs.len()),
                _ => format!("{}: 6 / 64", crate::localization::text("Active Paths")),
            };
            ui.label(RichText::new(count_text).size(11.0).color(t.text_dim));
            ui.add_space(4.0);
            egui::Grid::new("io_right_selectors").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
                ui.label(crate::localization::text("Controller Meter Path:"));
                let cm =
                    craft_ui::ComboBox::from_id_salt("io_ctrl_meter_path").width(150.0).selected_text(&st.controller_meter_path).show_ui(ui, |ui| {
                        for o in &out_names {
                            ui.selectable_value(&mut st.controller_meter_path, o.clone(), o);
                        }
                    });
                cm.response.accessible_name(crate::localization::text("Controller Meter Path:"));
                ui.end_row();

                ui.label(crate::localization::text("Audition Paths:"));
                let ap = craft_ui::ComboBox::from_id_salt("io_audition_path").width(150.0).selected_text(&st.audition_path).show_ui(ui, |ui| {
                    for o in &out_names {
                        ui.selectable_value(&mut st.audition_path, o.clone(), o);
                    }
                });
                ap.response.accessible_name(crate::localization::text("Audition Paths:"));
                ui.end_row();

                ui.label(crate::localization::text("Default Output Bus:"));
                let dob = craft_ui::ComboBox::from_id_salt("io_default_output_bus")
                    .width(150.0)
                    .selected_text(format!("{} ({})", first_output_name(app), crate::localization::text(main.label())))
                    .show_ui(ui, |ui| {
                        for f in ChannelFormat::ALL.into_iter().filter(|f| (2..=16).contains(&f.channels())) {
                            if ui.selectable_label(f == main, crate::localization::text(f.label())).clicked() && f != main {
                                let _ = app.run("setup.main_format", json!({"format": f.label()}));
                            }
                        }
                    });
                dob.response.accessible_name(crate::localization::text("Default Output Bus:"));
                ui.end_row();
            });
        });
    });
}

fn output_mapping_strip(app: &mut SoundApp, ui: &mut Ui, st: &mut IoSetupUiState) {
    let t = Tokens::current();
    let main = app.engine.session().main_format();
    let nch = main.channels().max(2);
    st.selected_map_ch = st.selected_map_ch.min(nch.saturating_sub(1));

    egui::Frame::new().fill(t.panel_bg2).stroke(Stroke::new(1.0, t.border)).corner_radius(3.0).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(crate::localization::text("Output Channel Mapping")).strong().size(11.0));
            ui.separator();
            if ui.small_button("SMPTE (L R C LFE Ls Rs)").clicked() {
                apply_output_map(app, soundcraft_playback::AudioConfig::preset_smpte_51());
            }
            if ui.small_button("Film (L C R Ls Rs LFE)").clicked() {
                apply_output_map(app, soundcraft_playback::AudioConfig::preset_film_51());
            }
            if ui.small_button("5.0 (No LFE)").clicked() {
                apply_output_map(app, soundcraft_playback::AudioConfig::preset_50());
            }
            if !app.ui.audio.output_map.is_empty() && ui.small_button(crate::localization::text("Reset")).clicked() {
                apply_output_map(app, Vec::new());
            }
        });
        ui.add_space(3.0);
        let mut map = app.ui.audio.output_map.clone();
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            for c in 0..nch {
                let label = main.channel_label(c);
                let cur: Option<usize> = if map.is_empty() { Some(c) } else { map.get(c).copied().flatten() };
                let cur_text = cur.map_or_else(|| "Off".to_string(), |d| format!("Out {}", d + 1));
                if ui.selectable_label(st.selected_map_ch == c, RichText::new(&label).strong()).clicked() {
                    st.selected_map_ch = c;
                }
                let mc = craft_ui::ComboBox::from_id_salt(("io_out_map_cell", c)).width(60.0).selected_text(cur_text).show_ui(ui, |ui| {
                    if ui.selectable_label(cur.is_none(), "Off").clicked() {
                        ensure_output_map_len(&mut map, nch, &app.ui.audio.output_map);
                        if let Some(slot) = map.get_mut(c) {
                            *slot = None;
                        }
                        changed = true;
                    }
                    for d in 0..MATRIX_CH {
                        if ui.selectable_label(cur == Some(d), format!("Out {}", d + 1)).clicked() {
                            ensure_output_map_len(&mut map, nch, &app.ui.audio.output_map);
                            let prev = map.get(c).copied().flatten();
                            for (other, slot) in map.iter_mut().enumerate() {
                                if other != c && *slot == Some(d) {
                                    *slot = prev;
                                }
                            }
                            if let Some(slot) = map.get_mut(c) {
                                *slot = Some(d);
                            }
                            changed = true;
                        }
                    }
                });
                mc.response.accessible_name(format!("Output channel {label}"));
            }
        });
        if changed {
            apply_output_map(app, map);
        }
    });
}

fn overwrite_checkbox(app: &mut SoundApp, ui: &mut Ui) {
    let key = "io_setup.sessions_overwrite_io".to_string();
    let mut overwrite = app.ui.pref_values.bools.get(&key).copied().unwrap_or(false);
    if ui.checkbox(&mut overwrite, crate::localization::text("Sessions overwrite current I/O Setup when opened")).changed() {
        let _ = app.run("ui.preference", json!({"key": key, "bool": overwrite}));
    }
}

fn bottom_footer(app: &mut SoundApp, ui: &mut Ui) -> bool {
    let mut close = false;
    ui.horizontal(|ui| {
        if ui.add_sized([120.0, 24.0], egui::Button::new(crate::localization::text("Import Settings"))).clicked() {
            app.ui.status = crate::localization::text("I/O Setup settings imported").into();
        }
        if ui.add_sized([120.0, 24.0], egui::Button::new(crate::localization::text("Export Settings"))).clicked() {
            app.ui.status = crate::localization::text("I/O Setup settings exported").into();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add_sized([82.0, 24.0], egui::Button::new(crate::localization::text("OK")).fill(Tokens::current().accent_dark)).clicked() {
                close = true;
            }
            if ui.add_sized([82.0, 24.0], egui::Button::new(crate::localization::text("Cancel"))).clicked() {
                close = true;
            }
        });
    });
    close
}

fn draw_subpath_rows(ui: &mut Ui, parent: &str, fmt: ChannelFormat, cols: usize, mapped: bool, t: Tokens) {
    draw_subpath_rows_offset(ui, parent, fmt, 0, cols, t);
    let _ = mapped;
}

fn draw_subpath_rows_offset(ui: &mut Ui, parent: &str, fmt: ChannelFormat, offset: usize, cols: usize, t: Tokens) {
    for ch in 0..fmt.channels().min(cols) {
        let sub_name = format!("{parent}.{}", fmt.channel_label(ch));
        draw_single_subpath_row(ui, &sub_name, ChannelFormat::Mono, offset + ch, cols, t);
    }
}

fn draw_single_subpath_row(ui: &mut Ui, name: &str, fmt: ChannelFormat, col_idx: usize, cols: usize, t: Tokens) {
    egui::Frame::new().fill(t.panel_bg2.gamma_multiply(0.45)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.add_space(ACTIVE_W + 16.0);
            let (nr, _) = ui.allocate_exact_size(vec2(NAME_W, ROW_H - 2.0), Sense::hover());
            ui.painter().text(pos2(nr.min.x + 18.0, nr.center().y), Align2::LEFT_CENTER, name, regular(10.5), t.text_dim);
            ui.add_sized([FMT_W, ROW_H - 2.0], egui::Label::new(RichText::new(crate::localization::text(fmt.label())).size(10.5).color(t.text_dim)));
            let mut cells = vec![None; cols];
            if let Some(slot) = cells.get_mut(col_idx) {
                *slot = Some("M".into());
            }
            let _ = draw_channel_grid(ui, cols, &cells, t.text_dim.gamma_multiply(0.55), false);
        });
    });
}

fn row_tint(t: Tokens, selected: bool, idx: usize) -> Color32 {
    if selected {
        t.accent_dark.gamma_multiply(0.22)
    } else if idx % 2 == 1 {
        t.panel_bg2.gamma_multiply(0.35)
    } else {
        Color32::TRANSPARENT
    }
}

fn set_membership(set: &mut BTreeSet<String>, key: &str, present: bool) {
    if present {
        set.insert(key.to_string());
    } else {
        set.remove(key);
    }
}

fn add_subpath_for_selected(st: &mut IoSetupUiState) {
    let Some(bus_name) = st.selected_row.as_deref().and_then(|r| r.strip_prefix("bus:")).map(str::to_string) else {
        return;
    };
    let entry = st.custom_subpaths.entry(bus_name.clone()).or_default();
    let idx = entry.len();
    entry.push((format!("{bus_name} Sub {}", idx + 1), ChannelFormat::Mono, idx % BUS_GRID_COLS));
    st.expanded.insert(format!("bus:{bus_name}"));
}

fn apply_default_io(app: &mut SoundApp, st: &mut IoSetupUiState) {
    if st.tab == IoTab::Output {
        apply_output_map(app, Vec::new());
    } else if st.tab == IoTab::Bus {
        for pair in 0..4usize {
            let name = format!("Bus {}-{}", pair * 2 + 1, pair * 2 + 2);
            if app.engine.session().bus_by_name(&name).is_none() {
                let _ = app.run("mix.new_bus", json!({"name": name, "format": "Stereo"}));
            }
        }
    }
}

fn create_new_path(app: &mut SoundApp, st: &mut IoSetupUiState, fmt: ChannelFormat) {
    let custom = st.new_path_name.trim().to_string();
    match st.tab {
        IoTab::Bus => {
            let name = if !custom.is_empty() && app.engine.session().bus_by_name(&custom).is_none() {
                custom
            } else {
                let mut n = app.engine.session().busses.len() + 1;
                while app.engine.session().bus_by_name(&format!("Bus {n}")).is_some() {
                    n += 1;
                }
                format!("Bus {n}")
            };
            if app.run("mix.new_bus", json!({"name": name, "format": fmt.label()})).is_ok() {
                st.selected_row = Some(format!("bus:{name}"));
            }
        }
        IoTab::Output => {
            let next_ch = app
                .engine
                .session()
                .outputs
                .iter()
                .map(|o| usize::from(o.first_channel) + o.format.channels())
                .max()
                .unwrap_or(2)
                .min(MATRIX_CH.saturating_sub(1));
            let name = if !custom.is_empty() && !app.engine.session().outputs.iter().any(|o| o.name.eq_ignore_ascii_case(&custom)) {
                custom
            } else {
                let mut n = app.engine.session().outputs.len() + 1;
                let mut cand = format!("Out {}-{}", next_ch + 1, next_ch + fmt.channels());
                while app.engine.session().outputs.iter().any(|o| o.name.eq_ignore_ascii_case(&cand)) {
                    n += 1;
                    cand = format!("Output {n}");
                }
                cand
            };
            if app.run("setup.io", json!({"action": "create_output", "name": name, "format": fmt.label(), "first_channel": next_ch})).is_ok() {
                st.selected_row = Some(format!("out:{name}"));
            }
        }
        _ => {}
    }
}

fn delete_selected_path(app: &mut SoundApp, st: &mut IoSetupUiState) {
    let Some(sel) = st.selected_row.take() else { return };
    if let Some(name) = sel.strip_prefix("bus:") {
        let _ = app.run("setup.io", json!({"action": "delete_bus", "name": name}));
    } else if let Some(name) = sel.strip_prefix("out:") {
        let _ = app.run("setup.io", json!({"action": "delete_output", "name": name}));
    }
}

fn apply_output_map(app: &mut SoundApp, map: Vec<Option<usize>>) {
    app.ui.audio.output_map = map;
    app.ui.audio.sanitize_output_map();
    app.recent_changed = true;
    if let Some(p) = &app.player {
        p.set_output_map(app.ui.audio.output_map.clone());
    }
}

/// Handle a click on physical output column `col` of the main output row:
/// clicking a cell that already holds a channel selects that channel instead of
/// collapsing another channel onto it or muting it; clicking an unoccupied
/// physical output moves the selected channel there.
fn click_main_output_grid(existing: &[Option<usize>], nch: usize, selected_map_ch: &mut usize, col: usize) -> Option<Vec<Option<usize>>> {
    let nch = nch.max(1);
    *selected_map_ch = (*selected_map_ch).min(nch - 1);
    let phys_of = |c: usize| if existing.is_empty() { Some(c) } else { existing.get(c).copied().flatten() };
    if let Some(occupied_ch) = (0..nch).find(|&c| phys_of(c) == Some(col)) {
        *selected_map_ch = occupied_ch;
        return None;
    }
    let mut map = existing.to_vec();
    ensure_output_map_len(&mut map, nch, existing);
    if let Some(slot) = map.get_mut(*selected_map_ch) {
        *slot = Some(col);
    }
    Some(map)
}

fn ensure_output_map_len(map: &mut Vec<Option<usize>>, nch: usize, existing: &[Option<usize>]) {
    if map.len() < nch {
        let old_len = map.len();
        map.resize(nch, None);
        for (i, slot) in map.iter_mut().enumerate().skip(old_len) {
            if i >= existing.len() {
                *slot = Some(i);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use soundcraft_engine::Engine;

    #[test]
    fn create_and_delete_paths_on_bus_and_output_tabs() {
        let mut app = SoundApp::new(Engine::default(), None, crate::Services::default());
        let mut st = IoSetupUiState { tab: IoTab::Bus, ..Default::default() };
        let before_busses = app.engine.session().busses.len();
        create_new_path(&mut app, &mut st, ChannelFormat::Surround51);
        assert_eq!(app.engine.session().busses.len(), before_busses + 1);
        assert!(st.selected_row.as_deref().is_some_and(|r| r.starts_with("bus:")));
        delete_selected_path(&mut app, &mut st);
        assert_eq!(app.engine.session().busses.len(), before_busses);

        st.tab = IoTab::Output;
        let before_outs = app.engine.session().outputs.len();
        create_new_path(&mut app, &mut st, ChannelFormat::Stereo);
        assert_eq!(app.engine.session().outputs.len(), before_outs + 1);
        assert!(st.selected_row.as_deref().is_some_and(|r| r.starts_with("out:")));
        delete_selected_path(&mut app, &mut st);
        assert_eq!(app.engine.session().outputs.len(), before_outs);
    }

    #[test]
    fn clicking_occupied_main_output_cells_selects_channels_without_collapsing_left_into_right() {
        let mut selected = 0usize;
        // Clicking R (col 1) while L (ch 0) is selected must select R, not map L -> Out 2 ([1, 1]).
        assert_eq!(click_main_output_grid(&[], 2, &mut selected, 1), None);
        assert_eq!(selected, 1);
        // Clicking L (col 0) selects L again without muting it ([None, Some(1)]).
        assert_eq!(click_main_output_grid(&[], 2, &mut selected, 0), None);
        assert_eq!(selected, 0);
        // Clicking an unoccupied physical output (col 2 = Out 3) moves only the selected channel.
        assert_eq!(click_main_output_grid(&[], 2, &mut selected, 2), Some(vec![Some(2), Some(1)]));

        let mut app = SoundApp::new(Engine::default(), None, crate::Services::default());
        apply_output_map(&mut app, vec![Some(0), Some(1)]);
        assert!(app.ui.audio.output_map.is_empty(), "identity mapping normalizes back to empty");
    }
}
