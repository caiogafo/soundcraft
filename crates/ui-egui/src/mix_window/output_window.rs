use super::{
    Align2, PannerEdit, Readout, Rect, SelectorLabels, Sense, SoundApp, SurroundPan, Tokens, Track, TrackId, TrackKind, Ui, channel_levels, db_text,
    editable_readout, fader, fader_slot, inset, json, meter, meter_scale, multi_meter, output_format, pan_knob, pan_text, panner_speakers, parse_db,
    parse_pan, pos2, regular, route_name, route_popup, selector_box_named, surround_panned, surround_panner, text_toggle, vec2,
};

/// Toggles the floating Track Output window for `id` (multiple tracks may stay open at once).
pub(crate) fn toggle_output_window(app: &mut SoundApp, id: TrackId) {
    if let Some(pos) = app.ui.output_windows.iter().position(|t| *t == id) {
        app.ui.output_windows.remove(pos);
    } else {
        app.ui.output_windows.push(id);
    }
}

/// Interactive 2D/3D surround panner + LFE send, shared by the floating Track Output window and
/// the Edit window I/O column pan popup.
pub(crate) fn surround_pan_controls(app: &mut SoundApp, ui: &mut Ui, track: &Track, size: f32) {
    let id = track.id;
    let out_fmt = output_format(app, track);
    let sp = track
        .mixer
        .surround
        .unwrap_or_else(|| SurroundPan::from_stereo(if track.mixer.pan.len() == 1 { track.mixer.pan.first().copied().unwrap_or(0.0) } else { 0.0 }));
    let speakers = panner_speakers(out_fmt);
    let z = out_fmt.has_height().then_some(sp.z);
    if let Some(edit) = surround_panner(ui, size, &speakers, (sp.x, sp.y), sp.divergence, z) {
        let params = match edit {
            PannerEdit::Position(x, y) => json!({"track": id.0, "x": x, "y": y}),
            PannerEdit::Divergence(d) => json!({"track": id.0, "divergence": d}),
            PannerEdit::Height(h) => json!({"track": id.0, "z": h}),
        };
        let _ = app.engine.execute_merged("mix.surround_pan", &params, &format!("span:{}", id.0));
    }
    if out_fmt.speakers().iter().any(|s| s.is_lfe()) {
        let mut lfe = sp.lfe_db;
        let slider = egui::Slider::new(&mut lfe, -144.0..=6.0).text("LFE").custom_formatter(|v, _| db_text(v as f32));
        if ui.add(slider).changed() {
            let _ = app.engine.execute_merged("mix.surround_pan", &json!({"track": id.0, "lfe_db": lfe}), &format!("span-lfe:{}", id.0));
        }
    }
}

/// Draws every open floating Track Output window so an editor can compare multiple tracks' VU
/// peaks or adjust surround/stereo pan without leaving the Edit window.
pub(crate) fn output_windows(app: &mut SoundApp, ctx: &egui::Context) {
    if app.ui.output_windows.is_empty() {
        return;
    }
    let ids = app.ui.output_windows.clone();
    let mut keep = Vec::with_capacity(ids.len());
    for (idx, id) in ids.into_iter().enumerate() {
        if show_one_output_window(app, ctx, id, idx) {
            keep.push(id);
        }
    }
    app.ui.output_windows = keep;
}

fn show_one_output_window(app: &mut SoundApp, ctx: &egui::Context, id: TrackId, index: usize) -> bool {
    let Some(track) = app.engine.session().track(id).cloned() else { return false };
    let mut open = true;
    let screen = ctx.content_rect();
    let offset = (index % 6) as f32 * 26.0;
    let default_pos = pos2((screen.max.x - 210.0 - offset).max(40.0), (68.0 + offset).min((screen.max.y - 360.0).max(40.0)));
    egui::Window::new(format!("{} · {}", track.name, crate::localization::text("Track Output")))
        .id(egui::Id::unique(("track_output_window", id.0)))
        .open(&mut open)
        .auto_sized()
        .collapsible(false)
        .default_pos(default_pos)
        .show(ctx, |ui| {
            ui.set_width(172.0);
            output_header_row(app, ui, &track);
            ui.add_space(4.0);
            output_pan_block(app, ui, &track);
            ui.add_space(4.0);
            output_fader_and_meters(app, ui, &track);
        });
    open
}

fn output_header_row(app: &mut SoundApp, ui: &mut Ui, track: &Track) {
    let t = Tokens::current();
    let id = track.id;
    let output = route_name(app, &track.mixer.output);
    ui.horizontal(|ui| {
        let resp = selector_box_named(
            ui,
            126.0,
            18.0,
            &output,
            t.text,
            SelectorLabels {
                name: &crate::localized_format!("Output for {}", track.name),
                value: &output,
                tooltip: crate::localization::text("Output"),
            },
        );
        route_popup(app, &resp, id, false);
        if ui.small_button(crate::localization::text("Mix")).on_hover_text(crate::localization::text("Show in the Mix window")).clicked() {
            let _ = app.run("edit.select", json!({"tracks": [id.0]}));
            let _ = app.run("window.mix", json!({}));
        }
    });
    if track.kind != TrackKind::Master {
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let bw = (ui.available_width() - 6.0) * 0.5;
            let solo_label = crate::localized_format!("Solo for {}", track.name);
            if text_toggle(ui, vec2(bw, 18.0), "S", track.mixer.solo, t.solo, &solo_label).clicked() {
                let _ = app.run("mix.solo", json!({"track": id.0}));
            }
            let mute_label = crate::localized_format!("Mute for {}", track.name);
            if text_toggle(ui, vec2(bw, 18.0), "M", track.mixer.mute, t.mute, &mute_label).clicked() {
                let _ = app.run("mix.mute", json!({"track": id.0}));
            }
        });
    }
}

fn output_pan_block(app: &mut SoundApp, ui: &mut Ui, track: &Track) {
    let t = Tokens::current();
    let id = track.id;
    if surround_panned(app, track) {
        ui.vertical_centered(|ui| {
            surround_pan_controls(app, ui, track, 136.0);
        });
    } else if !track.mixer.pan.is_empty() && track.kind != TrackKind::Vca {
        let n = track.mixer.pan.len().min(2);
        ui.horizontal(|ui| {
            let col_w = ui.available_width() / n as f32;
            for i in 0..n {
                ui.allocate_ui(vec2(col_w, 52.0), |ui| {
                    ui.vertical_centered(|ui| {
                        let mut v = track.mixer.pan.get(i).copied().unwrap_or(0.0);
                        let before = v;
                        pan_knob(ui, 30.0, &mut v, "Pan (drag; double-click centres)");
                        if (v - before).abs() > f32::EPSILON {
                            let _ = app.engine.execute_merged("mix.pan", &json!({"track": id.0, "pan": v, "index": i}), &format!("pan:{}:{i}", id.0));
                        }
                        let (pr, _) = ui.allocate_exact_size(vec2(44.0, 14.0), Sense::hover());
                        inset(ui.painter(), pr, t.counter_bg);
                        let (_, entered) = editable_readout(
                            ui,
                            pr,
                            ui.scope_id().with(("outwin-pan", id.0, i)),
                            Readout {
                                name: &crate::localized_format!("{} pan {}", track.name, i + 1),
                                display: &pan_text(v),
                                edit_initial: &format!("{:.0}", v * 100.0),
                                parse: parse_pan,
                                reset: 0.0,
                            },
                        );
                        if let Some(val) = entered {
                            let _ =
                                app.engine.execute_merged("mix.pan", &json!({"track": id.0, "pan": val, "index": i}), &format!("pan:{}:{i}", id.0));
                        }
                    });
                });
            }
        });
    }
}

fn output_fader_and_meters(app: &mut SoundApp, ui: &mut Ui, track: &Track) {
    let t = Tokens::current();
    let id = track.id;
    let md = app.meters.get(&id).copied().unwrap_or_default();
    let peak_lin = md.hold[0].max(md.hold[1]);
    let peak_str = if md.clip {
        "CLIP".to_string()
    } else if peak_lin > 1e-5 {
        format!("{:+.1} dB", 20.0 * peak_lin.log10())
    } else {
        "−∞".to_string()
    };
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(crate::localization::text("Peak")).small().color(t.text_dim));
        let peak_col = if md.clip { t.meter_red } else { t.counter_text };
        if ui
            .add(egui::Button::new(egui::RichText::new(peak_str).small().color(peak_col)).fill(t.counter_bg))
            .on_hover_text(crate::localization::text("Peak Hold"))
            .clicked()
            && let Some(entry) = app.meters.get_mut(&id)
        {
            entry.hold = [0.0; 2];
            entry.clip = false;
        }
    });
    let (area, _) = ui.allocate_exact_size(vec2(164.0, 196.0), Sense::hover());
    let fr = Rect::from_min_size(area.min, vec2(62.0, area.height()));
    if let Some(db) = fader(ui, fr, track.mixer.volume_db, ui.scope_id().with(("outwin-fader", id.0)), &format!("{} output fader", track.name)) {
        app.gesture = Some(crate::Gesture::Fader { track: id, start_db: track.mixer.volume_db });
        let _ = app.engine.execute_merged("mix.volume", &json!({"track": id.0, "db": db}), &format!("fader:{}", id.0));
    }
    let slot = fader_slot(fr);
    let strip_fmt = if track.kind == TrackKind::Master { app.engine.session().main_format() } else { track.format };
    let all_chans = strip_fmt.channels().min(soundcraft_mix::MAX_CHANNELS);
    let mr = Rect::from_min_max(pos2(fr.max.x + 12.0, slot.min.y - 5.0), pos2(area.max.x - 2.0, slot.max.y + if all_chans > 2 { 17.0 } else { 1.0 }));
    if all_chans <= 2 {
        meter_scale(ui.painter(), mr, mr.min.x - 2.0);
    }
    draw_output_meters(app, ui, id, strip_fmt, all_chans, mr, md);
    ui.vertical_centered(|ui| {
        let (vr, _) = ui.allocate_exact_size(vec2(76.0, 16.0), Sense::hover());
        inset(ui.painter(), vr, t.counter_bg);
        let (_, entered) = editable_readout(
            ui,
            vr,
            ui.scope_id().with(("outwin-vol", id.0)),
            Readout {
                name: &crate::localized_format!("{} volume", track.name),
                display: &db_text(track.mixer.volume_db),
                edit_initial: &format!("{:.1}", track.mixer.volume_db),
                parse: parse_db,
                reset: 0.0,
            },
        );
        if let Some(db) = entered {
            let _ = app.engine.execute_merged("mix.volume", &json!({"track": id.0, "db": db}), &format!("fader:{}", id.0));
        }
    });
}

fn draw_output_meters(
    app: &SoundApp,
    ui: &mut Ui,
    id: TrackId,
    strip_fmt: soundcraft_model::ChannelFormat,
    all_chans: usize,
    mr: Rect,
    md: crate::MeterDisplay,
) {
    let t = Tokens::current();
    if all_chans > 2 {
        let snap = (app.player.is_some() && app.meters_live()).then_some(&app.meter_snapshot);
        let peaks = snap.and_then(|s| s.tracks.get(&id)).map(|m| m.peaks.as_slice()).unwrap_or(&[]);
        let lv = channel_levels(ui, ("outwin_mc", id.0), peaks, all_chans);
        let labels: Vec<String> = (0..all_chans).map(|c| strip_fmt.channel_label(c)).collect();
        multi_meter(ui, mr, &lv, &labels, md.clip);
    } else if all_chans == 2 {
        let mw = (mr.width() * 0.5 - 1.5).max(6.0);
        meter(ui, Rect::from_min_size(mr.min, vec2(mw, mr.height())), md.level[0], md.hold[0], md.clip);
        meter(ui, Rect::from_min_size(pos2(mr.min.x + mw + 3.0, mr.min.y), vec2(mw, mr.height())), md.level[1], md.hold[1], md.clip);
    } else {
        meter(ui, Rect::from_min_size(mr.min, vec2(mr.width().min(18.0), mr.height())), md.level[0], md.hold[0], md.clip);
    }
    if md.gr > 0.1 {
        ui.painter().text(pos2(mr.center().x, mr.min.y - 3.0), Align2::CENTER_BOTTOM, format!("-{:.0}", md.gr), regular(8.0), t.meter_yellow);
    }
}
