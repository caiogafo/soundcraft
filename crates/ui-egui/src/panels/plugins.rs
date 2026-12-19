use super::{Color32, Sense, SoundApp, Stroke, Tokens, Ui, json, mono, pos2, vec2};
use crate::theme::regular;
use std::collections::BTreeMap;

pub(crate) fn plugin_default_width(id: &str) -> f32 {
    match id {
        "eq_7band" | "channel_strip" => 640.0,
        "eq_1band" | "spectral_sculptor" => 480.0,
        "lkfs_meter" => 380.0,
        _ => 400.0,
    }
}

/// Draw plugin windows for instrument and insert slots that still exist, removing closed ones from the list.
pub(super) fn plugin_windows(app: &mut SoundApp, ctx: &egui::Context) {
    let wins = app.ui.plugin_windows.clone();
    let mut keep = Vec::new();
    for (tid, slot) in wins {
        let instrument = slot == soundcraft_mix::INSTRUMENT_SLOT;
        let Some((tname, ins)) = app.engine.session().track(tid).and_then(|t| {
            let ins = if instrument { t.instrument.clone() } else { t.mixer.inserts.get(slot).cloned().flatten() };
            ins.map(|i| (t.name.clone(), i))
        }) else {
            continue;
        };
        let Some(info) = crate::mix_window::plugin_info(&ins.plugin) else { continue };
        let place = if instrument { "instrument".to_string() } else { char::from(b'a'.saturating_add(slot as u8)).to_string() };
        let default_w = plugin_default_width(info.id);
        let mut open = true;
        let shown = egui::Window::new(format!("{tname} · {place} · {}", info.name))
            .id(egui::Id::unique(("plugin", tid.0, slot)))
            .open(&mut open)
            .default_width(default_w)
            .default_pos(egui::pos2((ctx.content_rect().width() - default_w - 40.0).max(20.0), 100.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if !instrument {
                        ui.label(egui::RichText::new(&ins.preset).color(Tokens::current().text_dim));
                        let label = crate::localization::text(if ins.bypass { "BYPASSED" } else { "Bypass" });
                        if ui.button(label).clicked() {
                            let _ = app.run("mix.insert_bypass", json!({"track": tid.0, "slot": slot}));
                        }
                        ui.menu_button(crate::localization::text("Presets v"), |ui| preset_menu(app, ui, tid, slot, info, &ins));
                    }
                    if soundcraft_mix::is_third_party(&ins.plugin) {
                        let open = app.player.as_ref().is_some_and(|p| p.editor_open(tid, slot));
                        let available = app.player.as_ref().is_some_and(|p| p.has_editor(tid, slot));
                        let label = crate::localization::text(if open { "Close Plugin Editor" } else { "Open Plugin Editor" });
                        let resp = ui.add_enabled(available, egui::Button::new(label));
                        let resp = if available {
                            resp
                        } else {
                            resp.on_disabled_hover_text(crate::localization::text("This plugin has no editor of its own, or it is not loaded"))
                        };
                        if resp.clicked()
                            && let Some(p) = &app.player
                        {
                            if open {
                                p.close_editor(tid, slot);
                            } else if let Err(e) = p.open_editor(tid, slot) {
                                app.ui.status = format!("{}: {}", info.name, crate::localization::error_text(&e.to_string()));
                            }
                        }
                    }
                });
                let is_third = soundcraft_mix::is_third_party(&ins.plugin);
                if instrument && is_third {
                    ui.label(
                        egui::RichText::new(crate::localization::text("Load and edit sounds in the plugin's own editor."))
                            .color(Tokens::current().text_dim),
                    );
                    if app.player.as_ref().is_some_and(|p| p.has_editor(tid, slot)) {
                        return;
                    }
                }
                if instrument && ins.plugin == crate::sampler_window::SAMPLER {
                    crate::sampler_window::sample_strip(app, ui, tid, &ins);
                    ui.add_space(4.0);
                }

                let mut params = ins.params.clone();
                let gr = app.meters.get(&tid).map_or(0.0, |m| if !instrument && slot < m.slot_gr.len() { m.slot_gr[slot] } else { m.gr });
                let sr = app.engine.session().sample_rate.as_f64() as f32;
                let salt = tid.0.wrapping_mul(31).wrapping_add(slot as u64);
                let localize = !is_third;
                if info.id == "spectral_denoise" {
                    denoise_learn_bar(app, ui);
                }
                let changes = render_plugin_controls(ui, salt, info, &mut params, gr, app.is_playing(), localize, sr);
                if !changes.is_empty() {
                    if is_third && let Some(p) = &app.player {
                        for (k, v) in &changes {
                            p.editor_set_param(tid, slot, k, *v);
                        }
                    }
                    if instrument {
                        for (k, v) in changes {
                            let _ = app.run("mix.instrument_param", json!({"track": tid.0, "param": k, "value": v}));
                        }
                    } else {
                        let map: serde_json::Map<String, serde_json::Value> = changes.into_iter().map(|(k, v)| (k, json!(v))).collect();
                        let _ = app.run("mix.insert_params", json!({"track": tid.0, "slot": slot, "params": map}));
                    }
                }
            });
        if open && shown.is_some() {
            keep.push((tid, slot));
        }
    }
    app.ui.plugin_windows = keep;
}

/// Shared visual plugin controls for both Insert/Instrument windows and AudioSuite.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_plugin_controls(
    ui: &mut Ui,
    salt: u64,
    info: &soundcraft_dsp::PluginInfo,
    params: &mut BTreeMap<String, f32>,
    gr_db: f32,
    playing: bool,
    localize: bool,
    sample_rate: f32,
) -> Vec<(String, f32)> {
    let mut changes = Vec::new();
    match info.id {
        "eq_7band" => {
            eq7_editor(ui, salt, info, params, sample_rate, &mut changes);
            return changes;
        }
        "eq_1band" => {
            eq1_editor(ui, salt, info, params, sample_rate, &mut changes);
            return changes;
        }
        "spectral_sculptor" => {
            spectral_editor(ui, salt, info, params, &mut changes);
            return changes;
        }
        "lkfs_meter" => {
            lkfs_editor(ui, salt, info, params, playing, &mut changes);
            return changes;
        }
        "channel_strip" => {
            channel_strip_editor(ui, salt, info, params, gr_db, localize, &mut changes);
            return changes;
        }
        _ => {}
    }

    if matches!(info.id, "compressor" | "maximizer" | "true_peak_limiter" | "expander_gate" | "de_esser" | "vox_rider" | "wave_rider") {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                dynamics_curve(ui, info.id, params);
            });
            gr_meter(ui, gr_db);
        });
        ui.add_space(4.0);
    } else if matches!(info.id, "declick" | "mouth_declick" | "spectral_denoise") {
        ui.horizontal(|ui| {
            gr_meter(ui, gr_db);
        });
        ui.add_space(4.0);
    } else if info.id == "saturator" {
        saturator_curve(ui, params);
        ui.add_space(4.0);
    }

    egui::ScrollArea::vertical().show(ui, |ui| {
        let mut knobs: Vec<&soundcraft_dsp::ParamInfo> = Vec::new();
        let mut others: Vec<&soundcraft_dsp::ParamInfo> = Vec::new();
        for p in info.params {
            if p.choices.is_empty() && p.unit != soundcraft_dsp::Unit::Toggle {
                knobs.push(p);
            } else {
                others.push(p);
            }
        }
        if !others.is_empty() {
            ui.horizontal_wrapped(|ui| {
                for p in &others {
                    let v = param_val(params, info, p.id);
                    let mut x = v;
                    let label_text = if localize { crate::localization::text(p.name) } else { p.name };
                    if !p.choices.is_empty() {
                        let mut idx = x.round().max(0.0) as usize;
                        let selected = p.choices.get(idx).copied().unwrap_or("?");
                        let selected_text = if localize { crate::localization::text(selected) } else { selected };
                        ui.label(label_text);
                        craft_ui::ComboBox::from_id_salt(("pc", salt, p.id)).selected_text(selected_text).show_ui(ui, |ui| {
                            for (i, c) in p.choices.iter().enumerate() {
                                let choice_text = if localize { crate::localization::text(c) } else { c };
                                ui.selectable_value(&mut idx, i, choice_text);
                            }
                        });
                        x = idx as f32;
                    } else {
                        let mut on = x >= 0.5;
                        crate::widgets::checkbox(ui, &mut on, label_text);
                        x = if on { 1.0 } else { 0.0 };
                    }
                    if (x - v).abs() > 1e-6 {
                        push_change(params, &mut changes, p.id, x);
                    }
                }
            });
            ui.add_space(4.0);
        }
        ui.horizontal_wrapped(|ui| {
            for p in &knobs {
                let v = param_val(params, info, p.id);
                let label_text = if localize { crate::localization::text(p.name) } else { p.name };
                if let Some(next) = knob(ui, ("pk", salt, p.id), label_text, p, v, Tokens::current().accent, 34.0) {
                    push_change(params, &mut changes, p.id, next);
                }
            }
        });
    });
    changes
}

fn push_change(params: &mut BTreeMap<String, f32>, changes: &mut Vec<(String, f32)>, id: &str, value: f32) {
    params.insert(id.to_string(), value);
    changes.push((id.to_string(), value));
}

fn find_param(info: &soundcraft_dsp::PluginInfo, id: &str) -> Option<&'static soundcraft_dsp::ParamInfo> {
    info.params.iter().find(|p| p.id == id)
}

fn param_val(params: &BTreeMap<String, f32>, info: &soundcraft_dsp::PluginInfo, id: &str) -> f32 {
    params.get(id).copied().unwrap_or_else(|| find_param(info, id).map_or(0.0, |p| p.default))
}

/// Rotary knob with arc indicator, Alt-click reset, and value readout.
fn knob(
    ui: &mut Ui,
    _salt: impl std::hash::Hash,
    label: &str,
    info: &soundcraft_dsp::ParamInfo,
    value: f32,
    color: Color32,
    size: f32,
) -> Option<f32> {
    let t = Tokens::current();
    let mut out = None;
    ui.vertical(|ui| {
        ui.set_width((size + 26.0).max(56.0));
        ui.label(egui::RichText::new(label).font(regular(10.0)).color(t.text_dim));
        let (r, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click_and_drag());
        let resp = resp.on_hover_text(format!("{label}: {}", info.format(value)));
        let norm = info.to_normalized(value);
        if (resp.clicked() && ui.input(|i| i.modifiers.alt)) || resp.double_clicked() {
            out = Some(info.default);
        } else if resp.dragged() {
            let dy = -resp.drag_delta().y;
            let fine = ui.input(|i| i.modifiers.shift || i.modifiers.ctrl || i.modifiers.command);
            let sens = if fine { 0.0012 } else { 0.005 };
            let next_norm = (norm + dy * sens).clamp(0.0, 1.0);
            let next = info.from_normalized(next_norm);
            if (next - value).abs() > 1e-6 {
                out = Some(next);
            }
        } else if resp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll.abs() > 0.1 {
                let next_norm = (norm + scroll * 0.0015).clamp(0.0, 1.0);
                let next = info.from_normalized(next_norm);
                if (next - value).abs() > 1e-6 {
                    out = Some(next);
                }
            }
        }
        let c = r.center();
        let rad = size * 0.44;
        let start_a = std::f32::consts::PI * 0.75;
        let sweep = std::f32::consts::PI * 1.5;
        let angle = start_a + norm * sweep;
        let p = ui.painter();
        p.circle_filled(c, rad, Color32::from_rgb(38, 42, 48));
        p.circle_stroke(c, rad, Stroke::new(1.5, Color32::from_rgb(70, 76, 86)));
        let arc_pts = |a0: f32, a1: f32, steps: usize, rr: f32| -> Vec<egui::Pos2> {
            (0..=steps)
                .map(|i| {
                    let a = a0 + (a1 - a0) * (i as f32 / steps as f32);
                    pos2(c.x + a.cos() * rr, c.y + a.sin() * rr)
                })
                .collect()
        };
        p.add(egui::Shape::line(arc_pts(start_a, start_a + sweep, 20, rad + 2.5), Stroke::new(2.0, Color32::from_rgb(52, 58, 66))));
        let bipolar = info.min < 0.0 && info.max > 0.0;
        let origin_norm = if bipolar { info.to_normalized(0.0) } else { 0.0 };
        let origin_a = start_a + origin_norm * sweep;
        if (angle - origin_a).abs() > 0.02 {
            let (a0, a1) = if angle >= origin_a { (origin_a, angle) } else { (angle, origin_a) };
            p.add(egui::Shape::line(arc_pts(a0, a1, 20, rad + 2.5), Stroke::new(2.2, color)));
        }
        let tip = pos2(c.x + angle.cos() * (rad * 0.78), c.y + angle.sin() * (rad * 0.78));
        p.line_segment([c, tip], Stroke::new(2.0, Color32::from_rgb(230, 235, 240)));
        p.circle_filled(c, 2.2, color);
        ui.label(egui::RichText::new(info.format(value)).font(mono(9.5)).color(t.text));
    });
    out
}

fn eq_freq_to_x(r: egui::Rect, freq: f32) -> f32 {
    let t = (freq.clamp(20.0, 20_000.0) / 20.0).ln() / 1000.0f32.ln();
    r.min.x + t.clamp(0.0, 1.0) * r.width()
}

fn eq_x_to_freq(r: egui::Rect, x: f32) -> f32 {
    let t = ((x - r.min.x) / r.width().max(1.0)).clamp(0.0, 1.0);
    20.0 * 1000.0f32.powf(t)
}

fn eq_db_to_y(r: egui::Rect, db: f32, max_db: f32) -> f32 {
    r.center().y - (db.clamp(-max_db, max_db) / max_db) * r.height() * 0.5
}

fn eq_y_to_db(r: egui::Rect, y: f32, max_db: f32) -> f32 {
    ((r.center().y - y) / (r.height().max(1.0) * 0.5)) * max_db
}

fn draw_eq_grid(ui: &Ui, r: egui::Rect, max_db: f32) {
    let p = ui.painter();
    p.rect_filled(r, 4.0, Color32::from_rgb(12, 16, 20));
    p.rect_stroke(r, 4.0, Stroke::new(1.0, Color32::from_rgb(55, 65, 75)), egui::StrokeKind::Inside);
    for (f, lbl) in [(50.0, "50"), (100.0, "100"), (200.0, "200"), (500.0, "500"), (1000.0, "1k"), (2000.0, "2k"), (5000.0, "5k"), (10000.0, "10k")] {
        let x = eq_freq_to_x(r, f);
        p.line_segment([pos2(x, r.min.y), pos2(x, r.max.y)], Stroke::new(1.0, Color32::from_rgb(28, 35, 42)));
        p.text(pos2(x + 2.0, r.max.y - 11.0), egui::Align2::LEFT_TOP, lbl, mono(9.0), Color32::from_rgb(95, 110, 125));
    }
    let step = if max_db > 24.0 { 12.0 } else { 6.0 };
    let mut db = -max_db + step;
    while db < max_db {
        let y = eq_db_to_y(r, db, max_db);
        let col = if db.abs() < 0.1 { Color32::from_rgb(65, 78, 90) } else { Color32::from_rgb(28, 35, 42) };
        p.line_segment([pos2(r.min.x, y), pos2(r.max.x, y)], Stroke::new(1.0, col));
        db += step;
    }
}

/// Non-convex filled area between an EQ curve and the 0 dB line using a clean triangle strip.
fn draw_eq_fill(ui: &Ui, pts: &[egui::Pos2], zero_y: f32, color: Color32) {
    if pts.len() < 2 {
        return;
    }
    let mut mesh = egui::Mesh::default();
    let uv = egui::epaint::WHITE_UV;
    for (i, &pt) in pts.iter().enumerate() {
        let base = (i * 2) as u32;
        mesh.vertices.push(egui::epaint::Vertex { pos: pt, uv, color });
        mesh.vertices.push(egui::epaint::Vertex { pos: pos2(pt.x, zero_y), uv, color });
        if i + 1 < pts.len() {
            mesh.indices.extend_from_slice(&[base, base + 1, base + 2, base + 1, base + 3, base + 2]);
        }
    }
    ui.painter().add(egui::Shape::mesh(mesh));
}

fn eq1_editor(
    ui: &mut Ui,
    salt: u64,
    info: &soundcraft_dsp::PluginInfo,
    params: &mut BTreeMap<String, f32>,
    sample_rate: f32,
    changes: &mut Vec<(String, f32)>,
) {
    let t = Tokens::current();
    let max_db = 24.0;
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width().max(320.0), 170.0), Sense::click_and_drag());
    draw_eq_grid(ui, r, max_db);

    let n = 180;
    let freqs: Vec<f32> = (0..n).map(|i| 20.0 * 1000f32.powf(i as f32 / (n - 1) as f32)).collect();
    let plist: Vec<(&str, f32)> = params.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    let resp_db = soundcraft_dsp::eq1_response(&plist, &freqs, sample_rate);
    let pts: Vec<egui::Pos2> = resp_db.iter().enumerate().map(|(i, &db)| pos2(eq_freq_to_x(r, freqs[i]), eq_db_to_y(r, db, max_db))).collect();
    let zero_y = eq_db_to_y(r, 0.0, max_db);
    draw_eq_fill(ui, &pts, zero_y, Color32::from_rgba_unmultiplied(80, 155, 245, 42));
    ui.painter().add(egui::Shape::line(pts, Stroke::new(2.0, Color32::from_rgb(110, 185, 255))));

    let freq = param_val(params, info, "freq");
    let gain = param_val(params, info, "gain");
    let q = param_val(params, info, "q");
    let nx = eq_freq_to_x(r, freq);
    let ny = eq_db_to_y(r, gain, max_db);
    ui.painter().circle_filled(pos2(nx, ny), 6.0, Color32::from_rgb(110, 185, 255));
    ui.painter().circle_stroke(pos2(nx, ny), 6.0, Stroke::new(1.5, Color32::WHITE));

    if resp.dragged()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let nf = eq_x_to_freq(r, pos.x).clamp(20.0, 20_000.0);
        let ng = eq_y_to_db(r, pos.y, max_db).clamp(-24.0, 24.0);
        push_change(params, changes, "freq", nf);
        push_change(params, changes, "gain", ng);
    }
    if resp.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll.abs() > 0.1 {
            let nq = (q * (1.0 + scroll * 0.004)).clamp(0.1, 10.0);
            push_change(params, changes, "q", nq);
        }
    }

    ui.add_space(6.0);
    if let Some(tp) = find_param(info, "type") {
        let cur = param_val(params, info, "type").round() as usize;
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("TYPE").font(regular(10.0)).color(t.text_dim));
            for (idx, choice) in tp.choices.iter().enumerate() {
                if ui.selectable_label(cur == idx, crate::localization::text(choice)).clicked() {
                    push_change(params, changes, "type", idx as f32);
                }
            }
        });
    }
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        for (pid, lbl, col) in [
            ("freq", "FREQ", Color32::from_rgb(110, 185, 255)),
            ("gain", "GAIN", Color32::from_rgb(90, 165, 245)),
            ("q", "Q", Color32::from_rgb(130, 210, 160)),
            ("output_gain", "OUTPUT", t.accent),
        ] {
            if let Some(p) = find_param(info, pid) {
                let v = param_val(params, info, pid);
                if let Some(next) = knob(ui, ("eq1", salt, pid), lbl, p, v, col, 38.0) {
                    push_change(params, changes, pid, next);
                }
            }
        }
    });
}

fn eq7_editor(
    ui: &mut Ui,
    salt: u64,
    info: &soundcraft_dsp::PluginInfo,
    params: &mut BTreeMap<String, f32>,
    sample_rate: f32,
    changes: &mut Vec<(String, f32)>,
) {
    let t = Tokens::current();
    let max_db = 24.0;
    let bands: [(&str, &str, &str, Option<&str>, Color32); 7] = [
        ("HPF", "hpf_freq", "hpf_on", None, Color32::from_rgb(155, 165, 180)),
        ("LF", "low_shelf_freq", "low_shelf_gain", Some("low_shelf_q"), Color32::from_rgb(225, 85, 95)),
        ("LMF", "low_mid_freq", "low_mid_gain", Some("low_mid_q"), Color32::from_rgb(235, 150, 60)),
        ("MF", "mid_freq", "mid_gain", Some("mid_q"), Color32::from_rgb(235, 205, 65)),
        ("HMF", "high_mid_freq", "high_mid_gain", Some("high_mid_q"), Color32::from_rgb(80, 195, 120)),
        ("HF", "high_shelf_freq", "high_shelf_gain", Some("high_shelf_q"), Color32::from_rgb(80, 155, 235)),
        ("LPF", "lpf_freq", "lpf_on", None, Color32::from_rgb(165, 120, 230)),
    ];

    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width().max(420.0), 190.0), Sense::click_and_drag());
    draw_eq_grid(ui, r, max_db);

    let n = 220;
    let freqs: Vec<f32> = (0..n).map(|i| 20.0 * 1000f32.powf(i as f32 / (n - 1) as f32)).collect();
    let plist: Vec<(&str, f32)> = params.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    let resp_db = soundcraft_dsp::eq7_response(&plist, &freqs, sample_rate);
    let pts: Vec<egui::Pos2> = resp_db.iter().enumerate().map(|(i, &db)| pos2(eq_freq_to_x(r, freqs[i]), eq_db_to_y(r, db, max_db))).collect();
    let zero_y = eq_db_to_y(r, 0.0, max_db);
    draw_eq_fill(ui, &pts, zero_y, Color32::from_rgba_unmultiplied(120, 170, 220, 36));
    ui.painter().add(egui::Shape::line(pts, Stroke::new(2.2, Color32::from_rgb(225, 235, 245))));

    let drag_key = egui::Id::unique(("eq7_drag_band", salt));
    let mut active_band: Option<usize> = ui.ctx().memory(|m| m.data.get_temp(drag_key));

    let node_pos = |params: &BTreeMap<String, f32>, idx: usize| -> egui::Pos2 {
        let (_, f_id, g_id, _, _) = bands[idx];
        let f = param_val(params, info, f_id);
        let y = if idx == 0 || idx == 6 { zero_y } else { eq_db_to_y(r, param_val(params, info, g_id), max_db) };
        pos2(eq_freq_to_x(r, f), y)
    };

    if resp.drag_started()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        active_band = (0..7).min_by(|&a, &b| node_pos(params, a).distance(pos).total_cmp(&node_pos(params, b).distance(pos)));
        ui.ctx().memory_mut(|m| m.data.insert_temp(drag_key, active_band));
    }
    if resp.drag_stopped() {
        active_band = None;
        ui.ctx().memory_mut(|m| m.data.remove::<Option<usize>>(drag_key));
    }
    if resp.dragged()
        && let Some(idx) = active_band
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let (_, f_id, g_id, _, _) = bands[idx];
        let nf = eq_x_to_freq(r, pos.x);
        if let Some(fp) = find_param(info, f_id) {
            let cf = nf.clamp(fp.min, fp.max);
            push_change(params, changes, f_id, cf);
            if idx == 0 || idx == 6 {
                push_change(params, changes, g_id, 1.0);
            } else {
                let ng = eq_y_to_db(r, pos.y, max_db).clamp(-24.0, 24.0);
                push_change(params, changes, g_id, ng);
            }
        }
    }
    if resp.hovered()
        && let Some(pos) = ui.input(|i| i.pointer.hover_pos())
    {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll.abs() > 0.1
            && let Some(idx) = (0..7).min_by(|&a, &b| node_pos(params, a).distance(pos).total_cmp(&node_pos(params, b).distance(pos)))
            && let Some(q_id) = bands[idx].3
            && let Some(qp) = find_param(info, q_id)
        {
            let cur_q = param_val(params, info, q_id);
            let nq = (cur_q * (1.0 + scroll * 0.004)).clamp(qp.min, qp.max);
            push_change(params, changes, q_id, nq);
        }
    }

    for (idx, &(lbl, _, _, _, col)) in bands.iter().enumerate() {
        let p = node_pos(params, idx);
        let active = if idx == 0 {
            param_val(params, info, "hpf_on") >= 0.5
        } else if idx == 6 {
            param_val(params, info, "lpf_on") >= 0.5
        } else {
            true
        };
        let fill_col = if active { col } else { col.gamma_multiply(0.35) };
        ui.painter().circle_filled(p, 6.0, fill_col);
        ui.painter().circle_stroke(p, 6.0, Stroke::new(1.5, Color32::WHITE));
        ui.painter().text(pos2(p.x, p.y - 11.0), egui::Align2::CENTER_BOTTOM, lbl, mono(8.5), fill_col);
    }

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if let Some(p) = find_param(info, "input_gain") {
            let v = param_val(params, info, "input_gain");
            if let Some(next) = knob(ui, ("eq7", salt, "in"), "INPUT", p, v, t.accent, 30.0) {
                push_change(params, changes, "input_gain", next);
            }
        }
        ui.separator();
        for (lbl, on_id, freq_id, slope_id, col) in
            [("HPF", "hpf_on", "hpf_freq", "hpf_slope", bands[0].4), ("LPF", "lpf_on", "lpf_freq", "lpf_slope", bands[6].4)]
        {
            ui.vertical(|ui| {
                let mut on = param_val(params, info, on_id) >= 0.5;
                if ui.selectable_label(on, lbl).clicked() {
                    on = !on;
                    push_change(params, changes, on_id, if on { 1.0 } else { 0.0 });
                }
                if let Some(sp) = find_param(info, slope_id) {
                    let cur = param_val(params, info, slope_id).round() as usize;
                    let mut idx = cur;
                    let sel = sp.choices.get(idx).copied().unwrap_or("12 dB/oct");
                    craft_ui::ComboBox::from_id_salt(("eq7s", salt, slope_id)).width(76.0).selected_text(sel).show_ui(ui, |ui| {
                        for (i, c) in sp.choices.iter().enumerate() {
                            ui.selectable_value(&mut idx, i, *c);
                        }
                    });
                    if idx != cur {
                        push_change(params, changes, slope_id, idx as f32);
                    }
                }
            });
            if let Some(fp) = find_param(info, freq_id) {
                let v = param_val(params, info, freq_id);
                if let Some(next) = knob(ui, ("eq7", salt, freq_id), "FREQ", fp, v, col, 30.0) {
                    push_change(params, changes, freq_id, next);
                }
            }
            ui.separator();
        }
        if let Some(p) = find_param(info, "output_gain") {
            let v = param_val(params, info, "output_gain");
            if let Some(next) = knob(ui, ("eq7", salt, "out"), "OUTPUT", p, v, t.accent, 30.0) {
                push_change(params, changes, "output_gain", next);
            }
        }
    });

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        for &(lbl, f_id, g_id, q_opt, col) in &bands[1..=5] {
            ui.group(|ui| {
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new(lbl).font(mono(10.5)).color(col));
                    if let Some(q_id) = q_opt
                        && let Some(qp) = find_param(info, q_id)
                    {
                        let v = param_val(params, info, q_id);
                        if let Some(next) = knob(ui, ("eq7", salt, q_id), "Q", qp, v, col, 28.0) {
                            push_change(params, changes, q_id, next);
                        }
                    }
                    if let Some(fp) = find_param(info, f_id) {
                        let v = param_val(params, info, f_id);
                        if let Some(next) = knob(ui, ("eq7", salt, f_id), "FREQ", fp, v, col, 28.0) {
                            push_change(params, changes, f_id, next);
                        }
                    }
                    if let Some(gp) = find_param(info, g_id) {
                        let v = param_val(params, info, g_id);
                        if let Some(next) = knob(ui, ("eq7", salt, g_id), "GAIN", gp, v, col, 32.0) {
                            push_change(params, changes, g_id, next);
                        }
                    }
                });
            });
        }
    });
}

fn spectral_editor(ui: &mut Ui, salt: u64, info: &soundcraft_dsp::PluginInfo, params: &mut BTreeMap<String, f32>, changes: &mut Vec<(String, f32)>) {
    let max_db = 48.0;
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width().max(340.0), 170.0), Sense::click_and_drag());
    draw_eq_grid(ui, r, max_db);

    let freq = param_val(params, info, "freq");
    let q = param_val(params, info, "q");
    let gain = param_val(params, info, "gain");
    let harmonics = (param_val(params, info, "harmonics").round() as usize).clamp(1, 5);
    let solo = param_val(params, info, "solo_band") >= 0.5;

    let col = if solo { Color32::from_rgb(245, 200, 75) } else { Color32::from_rgb(100, 210, 200) };
    let nx = eq_freq_to_x(r, freq);
    let bw_px = (r.width() / (q * 3.0).max(1.0)).clamp(4.0, r.width() * 0.4);
    ui.painter().rect_filled(egui::Rect::from_center_size(pos2(nx, r.center().y), vec2(bw_px, r.height())), 0.0, col.gamma_multiply(0.15));
    for h in 0..harmonics {
        let hf = freq * (h + 1) as f32;
        if hf <= 20_000.0 {
            let hx = eq_freq_to_x(r, hf);
            let hg = if h == 0 { gain } else { gain * 0.7f32.powi(h as i32) };
            let hy = eq_db_to_y(r, hg, max_db);
            ui.painter().line_segment([pos2(hx, eq_db_to_y(r, 0.0, max_db)), pos2(hx, hy)], Stroke::new(2.0, col));
            ui.painter().circle_filled(pos2(hx, hy), if h == 0 { 6.0 } else { 4.0 }, col);
        }
    }
    if resp.dragged()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let nf = eq_x_to_freq(r, pos.x).clamp(20.0, 20_000.0);
        let ng = eq_y_to_db(r, pos.y, max_db).clamp(-48.0, 12.0);
        push_change(params, changes, "freq", nf);
        push_change(params, changes, "gain", ng);
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let mut s = solo;
        if ui.selectable_label(s, "Solo Frequency").clicked() {
            s = !s;
            push_change(params, changes, "solo_band", if s { 1.0 } else { 0.0 });
        }
    });
    ui.horizontal(|ui| {
        for (pid, lbl) in [("freq", "FREQUENCY"), ("q", "PRECISION (Q)"), ("gain", "ATTENUATION"), ("harmonics", "HARMONICS")] {
            if let Some(p) = find_param(info, pid) {
                let v = param_val(params, info, pid);
                if let Some(next) = knob(ui, ("spec", salt, pid), lbl, p, v, col, 36.0) {
                    push_change(params, changes, pid, next);
                }
            }
        }
    });
}

fn lkfs_editor(
    ui: &mut Ui,
    salt: u64,
    info: &soundcraft_dsp::PluginInfo,
    params: &mut BTreeMap<String, f32>,
    playing: bool,
    changes: &mut Vec<(String, f32)>,
) {
    if playing {
        ui.ctx().request_repaint();
    }
    let [m, s_lufs, i_lufs, tp, max_m, lra, max_s] = soundcraft_dsp::live_lkfs_ext();
    let target_idx = param_val(params, info, "target").round() as usize;
    let target_val = [-24.0f32, -23.0, -16.0, -14.0, -12.0].get(target_idx).copied().unwrap_or(-24.0);
    let fmt = |v: f32| if v <= -120.0 { "-inf".to_string() } else { format!("{v:>6.1}") };

    ui.horizontal(|ui| {
        if let Some(tp_param) = find_param(info, "target") {
            let mut idx = target_idx;
            let sel = tp_param.choices.get(idx).copied().unwrap_or("-24 LKFS");
            ui.label("Target");
            craft_ui::ComboBox::from_id_salt(("lkfs_tgt", salt)).selected_text(sel).show_ui(ui, |ui| {
                for (i, c) in tp_param.choices.iter().enumerate() {
                    ui.selectable_value(&mut idx, i, *c);
                }
            });
            if idx != target_idx {
                push_change(params, changes, "target", idx as f32);
            }
        }
        if ui.button("Reset").clicked() {
            // Send 1.0 (not overwritten by 0.0 in the same map) so LkfsMeter::set_param resets!
            push_change(params, changes, "reset", 1.0);
        } else if param_val(params, info, "reset") >= 0.5 {
            // Re-arm the momentary toggle on the next frame so subsequent clicks fire again.
            push_change(params, changes, "reset", 0.0);
        }
    });
    ui.add_space(6.0);
    let tp_col = if tp > -1.0 { Color32::from_rgb(235, 85, 85) } else { Color32::from_rgb(120, 215, 140) };
    let i_col = if (i_lufs - target_val).abs() <= 1.0 {
        Color32::from_rgb(110, 220, 140)
    } else if i_lufs > target_val + 1.0 {
        Color32::from_rgb(235, 165, 70)
    } else {
        Color32::from_rgb(120, 190, 245)
    };
    egui::Grid::new(("lkfs_grid", salt)).num_columns(2).spacing([20.0, 6.0]).show(ui, |ui| {
        ui.label("Momentary (400 ms)");
        ui.label(egui::RichText::new(format!("{} LKFS", fmt(m))).font(mono(16.0)).color(Color32::WHITE));
        ui.end_row();
        ui.label("Short-Term (3 s)");
        ui.label(egui::RichText::new(format!("{} LKFS", fmt(s_lufs))).font(mono(16.0)).color(Color32::WHITE));
        ui.end_row();
        ui.label("Integrated (Gated)");
        ui.label(egui::RichText::new(format!("{} LKFS", fmt(i_lufs))).font(mono(18.0)).color(i_col));
        ui.end_row();
        ui.label("Loudness Range (LRA)");
        ui.label(egui::RichText::new(format!("{lra:>6.1} LU")).font(mono(14.0)).color(Color32::from_rgb(175, 205, 235)));
        ui.end_row();
        ui.label("Max Momentary");
        ui.label(egui::RichText::new(format!("{} LKFS", fmt(max_m))).font(mono(14.0)).color(Color32::from_gray(190)));
        ui.end_row();
        ui.label("Max Short-Term");
        ui.label(egui::RichText::new(format!("{} LKFS", fmt(max_s))).font(mono(14.0)).color(Color32::from_gray(190)));
        ui.end_row();
        ui.label("True Peak (4x)");
        ui.label(egui::RichText::new(format!("{} dBTP", fmt(tp))).font(mono(16.0)).color(tp_col));
        ui.end_row();
    });
    ui.add_space(6.0);
    let (bar_r, _) = ui.allocate_exact_size(vec2(ui.available_width().max(260.0), 16.0), Sense::hover());
    ui.painter().rect_filled(bar_r, 3.0, Color32::from_rgb(20, 24, 28));
    let frac = ((s_lufs + 60.0) / 60.0).clamp(0.0, 1.0);
    ui.painter().rect_filled(egui::Rect::from_min_size(bar_r.min, vec2(bar_r.width() * frac, bar_r.height())), 3.0, i_col);
    let tgt_x = bar_r.min.x + ((target_val + 60.0) / 60.0).clamp(0.0, 1.0) * bar_r.width();
    ui.painter().line_segment([pos2(tgt_x, bar_r.min.y), pos2(tgt_x, bar_r.max.y)], Stroke::new(2.0, Color32::WHITE));
}

fn gr_meter(ui: &mut Ui, gr_db: f32) {
    ui.vertical(|ui| {
        ui.label(egui::RichText::new("GR").font(mono(9.5)).color(Color32::from_gray(170)));
        let (r, _) = ui.allocate_exact_size(vec2(16.0, 96.0), Sense::hover());
        ui.painter().rect_filled(r, 3.0, Color32::from_rgb(16, 20, 24));
        let frac = (gr_db / 24.0).clamp(0.0, 1.0);
        let h = r.height() * frac;
        if h > 0.5 {
            ui.painter().rect_filled(egui::Rect::from_min_size(r.min, vec2(r.width(), h)), 2.0, Color32::from_rgb(235, 140, 60));
        }
        ui.label(egui::RichText::new(format!("-{gr_db:.1}")).font(mono(9.0)).color(Color32::from_rgb(235, 165, 90)));
    });
}

/// Folder for a plugin's user presets.
fn preset_dir(app: &SoundApp, plugin: &str) -> Option<std::path::PathBuf> {
    app.preset_dir.as_ref().map(|d| d.join(crate::preset_folder_name(plugin)))
}

/// Factory default plus user presets for a plugin insert; user presets need a desktop preset directory.
fn preset_menu(
    app: &mut SoundApp,
    ui: &mut Ui,
    tid: soundcraft_model::TrackId,
    slot: usize,
    info: &soundcraft_dsp::PluginInfo,
    ins: &soundcraft_model::Insert,
) {
    if ui.button(crate::localization::text("<factory default>")).clicked() {
        let defaults: serde_json::Map<String, serde_json::Value> = info.params.iter().map(|p| (p.id.to_string(), json!(p.default))).collect();
        let _ = app.run("mix.insert_params", json!({"track": tid.0, "slot": slot, "params": defaults, "preset": "<factory default>"}));
        ui.close();
    }
    let Some(dir) = preset_dir(app, info.id) else {
        ui.label(crate::localization::text("User presets need the desktop app."));
        return;
    };
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .map(|rd| rd.flatten().filter_map(|e| e.path().file_stem().and_then(std::ffi::OsStr::to_str).map(str::to_string)).collect())
        .unwrap_or_default();
    names.sort();
    for n in &names {
        if ui.button(n).clicked() {
            if let Ok(text) = std::fs::read_to_string(dir.join(format!("{n}.json")))
                && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
            {
                let params: serde_json::Map<String, serde_json::Value> = v
                    .get("params")
                    .and_then(serde_json::Value::as_object)
                    .into_iter()
                    .flatten()
                    .filter(|(k, val)| info.params.iter().any(|pi| pi.id == k.as_str()) && val.as_f64().is_some_and(f64::is_finite))
                    .map(|(k, val)| (k.clone(), val.clone()))
                    .collect();
                let _ = app.run("mix.insert_params", json!({"track": tid.0, "slot": slot, "params": params, "preset": n}));
            }
            ui.close();
        }
    }
    ui.separator();
    let key = egui::Id::unique(("preset_name", tid.0, slot));
    let mut name: String = ui.ctx().memory(|m| m.data.get_temp(key)).unwrap_or_else(|| format!("{} preset", info.name));
    ui.horizontal(|ui| {
        crate::widgets::named_text_field(
            ui.add(egui::TextEdit::singleline(&mut name).desired_width(140.0)),
            crate::localization::text("Preset name"),
        );
        if ui.button(crate::localization::text("Save")).clicked() {
            let clean = soundcraft_engine::io::sanitize_name(&name);
            let body = json!({"format": "soundcraft-plugin-preset", "plugin": info.id, "params": ins.params});
            let ok = std::fs::create_dir_all(&dir).is_ok() && std::fs::write(dir.join(format!("{clean}.json")), body.to_string()).is_ok();
            app.ui.status = if ok {
                crate::localized_format!("Saved preset {clean}", clean = clean)
            } else {
                crate::localization::text("Could not save the preset").into()
            };
            if ok {
                let _ = app.run("mix.insert_params", json!({"track": tid.0, "slot": slot, "params": {}, "preset": clean}));
            }
        }
    });
    ui.ctx().memory_mut(|m| m.data.insert_temp(key, name));
}

fn dynamics_curve(ui: &mut Ui, id: &str, params: &BTreeMap<String, f32>) {
    let t = Tokens::current();
    let (r, _) = ui.allocate_exact_size(vec2(260.0, 110.0), Sense::hover());
    ui.painter().rect_filled(r, 4.0, Color32::from_rgb(14, 18, 22));
    ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
    let inner = r.shrink(6.0);
    let to_xy = |in_db: f32, out_db: f32| {
        let x = inner.min.x + ((in_db + 60.0) / 60.0).clamp(0.0, 1.0) * inner.width();
        let y = inner.max.y - ((out_db + 60.0) / 60.0).clamp(0.0, 1.0) * inner.height();
        pos2(x, y)
    };
    for db in [-45.0_f32, -30.0, -15.0] {
        let p0 = to_xy(db, -60.0);
        let p1 = to_xy(db, 0.0);
        ui.painter().line_segment([p0, p1], Stroke::new(1.0, Color32::from_gray(28)));
        let h0 = to_xy(-60.0, db);
        let h1 = to_xy(0.0, db);
        ui.painter().line_segment([h0, h1], Stroke::new(1.0, Color32::from_gray(28)));
    }
    ui.painter().line_segment([to_xy(-60.0, -60.0), to_xy(0.0, 0.0)], Stroke::new(1.0, Color32::from_gray(48)));
    let get = |k: &str, def: f32| params.get(k).copied().unwrap_or(def);
    let thresh = match id {
        "maximizer" => get("threshold", 0.0),
        "true_peak_limiter" => (get("ceiling", -1.0) - get("drive", 0.0)).clamp(-60.0, 0.0),
        "vox_rider" | "wave_rider" => get("target", -18.0),
        _ => get("threshold", -20.0),
    };
    let ratio = if matches!(id, "maximizer" | "true_peak_limiter") { 100.0 } else { get("ratio", 4.0).max(1.0) };
    let knee = get("knee", 6.0).max(0.0);
    let makeup = get("makeup", 0.0);
    let range_db = get("range", 40.0).abs();
    let ceiling = get("ceiling", -1.0);
    let floor_db = get("floor", -48.0);
    let mut pts = Vec::with_capacity(61);
    for i in 0..=60 {
        let x_db = -60.0 + i as f32;
        let out_db = match id {
            "expander_gate" | "gate" => {
                if x_db < thresh {
                    (x_db - (thresh - x_db) * (ratio - 1.0)).max(x_db - range_db).max(-60.0)
                } else {
                    x_db
                }
            }
            "de_esser" | "deesser" => {
                if x_db > thresh {
                    x_db - (x_db - thresh).min(range_db)
                } else {
                    x_db
                }
            }
            "maximizer" => (x_db - thresh).min(ceiling).clamp(-60.0, 0.0),
            "true_peak_limiter" => (x_db + get("drive", 0.0)).min(ceiling).clamp(-60.0, 0.0),
            "vox_rider" | "wave_rider" => {
                if x_db > floor_db {
                    let g = (thresh - x_db).clamp(-range_db, range_db);
                    (x_db + g + get("output", 0.0)).clamp(-60.0, 0.0)
                } else {
                    x_db
                }
            }
            _ => {
                let over = x_db - thresh;
                let gr = if knee > 1e-3 && 2.0 * over.abs() <= knee {
                    let s = 1.0 - 1.0 / ratio;
                    let k = over + knee * 0.5;
                    s * k * k / (2.0 * knee)
                } else if over > 0.0 {
                    (1.0 - 1.0 / ratio) * over
                } else {
                    0.0
                };
                (x_db - gr + makeup).clamp(-60.0, 0.0)
            }
        };
        pts.push(to_xy(x_db, out_db));
    }
    ui.painter().add(egui::Shape::line(pts, Stroke::new(2.0, t.accent)));
    let tx = to_xy(thresh, -60.0).x;
    ui.painter().line_segment([pos2(tx, inner.min.y), pos2(tx, inner.max.y)], Stroke::new(1.0, Color32::from_rgba_unmultiplied(230, 190, 90, 120)));
}

/// Interactive waveshaper transfer curve visualizer for the 4× oversampled `Saturator`.
fn saturator_curve(ui: &mut Ui, params: &BTreeMap<String, f32>) {
    let t = Tokens::current();
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width().max(260.0), 100.0), Sense::hover());
    ui.painter().rect_filled(r, 4.0, Color32::from_rgb(14, 18, 22));
    ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
    let inner = r.shrink(6.0);
    let c = inner.center();
    ui.painter().line_segment([pos2(inner.min.x, c.y), pos2(inner.max.x, c.y)], Stroke::new(1.0, Color32::from_gray(34)));
    ui.painter().line_segment([pos2(c.x, inner.min.y), pos2(c.x, inner.max.y)], Stroke::new(1.0, Color32::from_gray(34)));
    ui.painter().line_segment([pos2(inner.min.x, inner.max.y), pos2(inner.max.x, inner.min.y)], Stroke::new(1.0, Color32::from_gray(46)));

    let drive_db = params.get("drive").copied().unwrap_or(6.0);
    let g = soundcraft_dsp::db_to_gain(drive_db);
    let b = params.get("bias").copied().unwrap_or(0.0) / 100.0 * 0.5;
    let model = params.get("model").copied().unwrap_or(0.0).round() as usize;
    let shape = |u: f32| match model {
        0 => u.tanh(),
        1 => {
            if u >= 0.0 {
                (u * 1.15).tanh()
            } else {
                u / (1.0 - 0.75 * u)
            }
        }
        2 => std::f32::consts::FRAC_2_PI * (std::f32::consts::FRAC_PI_2 * u).atan(),
        3 => u.clamp(-1.0, 1.0),
        _ => (u * std::f32::consts::FRAC_PI_2).sin(),
    };
    let tb = shape(b);
    let norm = if model == 4 { 1.0 } else { 1.0 / (shape(g + b) - tb).abs().max(0.1) };
    let pts: Vec<egui::Pos2> = (0..=80)
        .map(|i| {
            let x = -1.0 + 2.0 * (i as f32 / 80.0);
            let y = ((shape(g * x + b) - tb) * norm).clamp(-1.0, 1.0);
            pos2(inner.min.x + (x + 1.0) * 0.5 * inner.width(), inner.max.y - (y + 1.0) * 0.5 * inner.height())
        })
        .collect();
    ui.painter().add(egui::Shape::line(pts, Stroke::new(2.0, Color32::from_rgb(240, 145, 75))));
}

/// Sectioned 3-module Channel Strip layout (Input/Output + Gate | Compressor | EQ + GR).
fn channel_strip_editor(
    ui: &mut Ui,
    salt: u64,
    info: &soundcraft_dsp::PluginInfo,
    params: &mut BTreeMap<String, f32>,
    gr_db: f32,
    localize: bool,
    changes: &mut Vec<(String, f32)>,
) {
    let t = Tokens::current();
    let sections: [(&str, Color32, &[&str]); 4] = [
        ("I/O", t.accent, &["input_gain", "output_gain"]),
        ("GATE", Color32::from_rgb(235, 150, 70), &["gate_on", "gate_threshold", "gate_range", "gate_release"]),
        ("COMPRESSOR", Color32::from_rgb(90, 180, 240), &["comp_on", "comp_threshold", "comp_ratio", "comp_attack", "comp_release", "comp_makeup"]),
        ("EQ", Color32::from_rgb(100, 205, 145), &["eq_on", "hpf_freq", "lf_freq", "lf_gain", "mf_freq", "mf_gain", "mf_q", "hf_freq", "hf_gain"]),
    ];
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            for (title, col, ids) in sections {
                ui.group(|ui| {
                    ui.label(egui::RichText::new(title).font(mono(10.0)).color(col));
                    ui.horizontal_wrapped(|ui| {
                        for &pid in ids {
                            let Some(p) = find_param(info, pid) else { continue };
                            let v = param_val(params, info, pid);
                            let label = if localize { crate::localization::text(p.name) } else { p.name };
                            if p.unit == soundcraft_dsp::Unit::Toggle {
                                let mut on = v >= 0.5;
                                crate::widgets::checkbox(ui, &mut on, label);
                                let next = if on { 1.0 } else { 0.0 };
                                if (next - v).abs() > 1e-6 {
                                    push_change(params, changes, pid, next);
                                }
                            } else if let Some(next) = knob(ui, ("cs", salt, pid), label, p, v, col, 30.0) {
                                push_change(params, changes, pid, next);
                            }
                        }
                    });
                });
            }
        });
        gr_meter(ui, gr_db);
    });
}

/// Noise profile graph + "Learn Noise Profile" button for `spectral_denoise`.
pub(crate) fn denoise_learn_bar(app: &mut SoundApp, ui: &mut Ui) {
    let profile = soundcraft_dsp::noise_profile_snapshot();
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width().max(300.0), 82.0), Sense::hover());
    ui.painter().rect_filled(r, 4.0, Color32::from_rgb(12, 16, 20));
    ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, Color32::from_rgb(55, 65, 75)), egui::StrokeKind::Inside);
    if profile.is_empty() {
        ui.painter().text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            "Select noise on timeline and click Learn",
            regular(11.0),
            Color32::from_gray(160),
        );
    } else {
        let bins = profile.len().max(2);
        let nyquist = (app.engine.session().sample_rate.as_f64() as f32 * 0.5).max(1000.0);
        let pts: Vec<egui::Pos2> = (0..128)
            .map(|i| {
                let frac = i as f32 / 127.0;
                let k = ((20.0 * 1000.0f32.powf(frac) / nyquist) * (bins - 1) as f32).round() as usize;
                let mag = profile.get(k.min(bins - 1)).copied().unwrap_or(0.0);
                let db = (20.0 * (mag / 512.0).max(1e-6).log10()).clamp(-96.0, 0.0);
                let x = r.min.x + frac * r.width();
                let y = r.max.y - ((db + 96.0) / 96.0) * r.height();
                pos2(x, y)
            })
            .collect();
        ui.painter().add(egui::Shape::line(pts, Stroke::new(1.8, Color32::from_rgb(100, 210, 200))));
    }
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if ui.button("Learn Noise Profile").clicked() {
            let s = app.engine.session();
            let sel = s.edit.selection;
            if sel.len() < 1024 {
                app.ui.status = "Select a noise excerpt on the timeline first".into();
            } else {
                // Cap at 30 seconds for fast analysis.
                let max_samples = s.sample_rate.samples(30.0).max(1024);
                let end = sel.start.saturating_add(sel.len().min(max_samples));
                let rendered = soundcraft_mix::render_range(s, soundcraft_time::Range::new(sel.start, end), 512);
                let frames = rendered.first().map_or(0, Vec::len);
                let n_ch = rendered.len().max(1) as f32;
                let mut mono = vec![0.0f32; frames];
                for ch in &rendered {
                    for (dst, &v) in mono.iter_mut().zip(ch.iter()) {
                        *dst += v / n_ch;
                    }
                }
                let n = soundcraft_dsp::learn_noise_profile(&mono);
                app.ui.status =
                    if n > 0 { format!("Learned noise profile ({n} FFT frames)") } else { "Selection too short to learn noise profile".into() };
            }
        }
        let status = if profile.is_empty() { "No profile" } else { "Profile ready" };
        ui.label(egui::RichText::new(status).font(mono(10.0)).color(Color32::from_gray(175)));
    });
    ui.add_space(4.0);
}
