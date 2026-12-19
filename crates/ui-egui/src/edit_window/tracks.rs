use super::automation::draw_automation;
use super::clips::{ClipLane, GridLines, clip_cuts, draw_clip, draw_live_take, draw_strip_silence};
use super::header::{header_column, track_header};
use super::input::lane_interaction;
use super::layout::{Column, HEADER_W, LANE_H, STRIP_W, lane_rect, sample_at, x_of};
use super::{
    Align2, AutoParam, Range, Rect, Sense, Session, SoundApp, Stroke, Tokens, Track, TrackHeight, TrackId, TrackKind, Ui, json, ops, pos2, regular,
    rgb, vec2,
};

pub(super) fn in_edit_window(s: &Session, t: &Track) -> bool {
    ops::shown(s, t)
}

/// Pro Tools' rule for track height: Alt reaches every shown track, Alt+Shift the selected ones too.
pub(crate) fn height_targets(s: &Session, m: egui::Modifiers, own: &[TrackId]) -> Vec<u64> {
    let extra = |t: &Track| if m.shift { s.edit.selected_tracks.contains(&t.id) } else { in_edit_window(s, t) };
    s.tracks.iter().filter(|t| own.contains(&t.id) || (m.alt && extra(t))).map(|t| t.id.0).collect()
}

/// How many folders this track sits in, for the name's indent (at most 6 shown).
pub(super) fn folder_depth(s: &Session, track: &Track) -> usize {
    let mut current = track.folder;
    let mut depth = 0;
    while let Some(folder) = current.and_then(|folder| s.track(folder))
        && depth < 6
    {
        depth += 1;
        current = folder.folder;
    }
    depth
}

/// Pro Tools' track-name click: Shift adds the tracks up to the nearest selected one, Cmd/Ctrl adds or removes one.
pub(crate) fn click_track(app: &mut SoundApp, id: TrackId, mods: egui::Modifiers, shown: impl Fn(&Session, &Track) -> bool) {
    let s = app.engine.session();
    let order: Vec<TrackId> = s.tracks.iter().filter(|t| shown(s, t)).map(|t| t.id).collect();
    let row = |t: &TrackId| order.iter().position(|o| o == t);
    let mut tracks = s.edit.selected_tracks.clone();
    if mods.command {
        if tracks.contains(&id) {
            tracks.retain(|t| *t != id);
        } else {
            tracks.push(id);
        }
    } else if mods.shift
        && let Some(a) = row(&id)
        && let Some(b) = tracks.iter().filter_map(row).min_by_key(|b| b.abs_diff(a))
    {
        let span = order.get(a.min(b)..=a.max(b)).unwrap_or_default();
        tracks.extend(span.iter().filter(|t| !tracks.contains(t)).copied().collect::<Vec<_>>());
    } else {
        tracks = vec![id];
    }
    let ids: Vec<u64> = tracks.iter().map(|t| t.0).collect();
    let _ = app.run("edit.select", json!({"tracks": ids}));
}

// ---- track rows ------------------------------------------------------------------------------

/// Draw one track with grid positions shared by all lanes in the current frame.
pub(super) fn track_row(app: &mut SoundApp, ui: &mut Ui, id: TrackId, row: Rect, tl: Rect, cols: &[Column], grid: &GridLines) {
    let t = Tokens::current();
    let s = app.engine.session_arc();
    let Some(track) = s.track(id) else { return };
    let selected = s.edit.selected_tracks.contains(&id);
    let head = Rect::from_min_max(row.min, pos2(row.min.x + HEADER_W, row.max.y));
    let (head_bg, lane_bg) = crate::theme::track_backgrounds(track.color, selected, app.ui.track_tint);
    let mut x = head.max.x;
    for &(col, _, _, w) in cols {
        header_column(app, ui, track, col, Rect::from_min_size(pos2(x, row.min.y), vec2(w, row.height())), head_bg);
        x += w;
    }
    let main_h = track.height.points();
    let lane = lane_rect(track, row, tl);
    ui.painter().rect_filled(head, 0.0, head_bg);
    ui.painter().rect_filled(Rect::from_min_size(head.min, vec2(STRIP_W, head.height())), 0.0, rgb(track.color));
    ui.painter().line_segment([pos2(head.min.x, row.max.y + 0.5), pos2(tl.max.x, row.max.y + 0.5)], Stroke::new(1.0, t.border));
    ui.painter().hline(head.min.x + STRIP_W..=head.max.x, head.min.y + 0.5, Stroke::new(1.0, t.edge_light));
    track_header(app, ui, track, head, selected, head_bg);
    // Lane.
    ui.painter().vline(tl.min.x - 0.5, row.y_range(), Stroke::new(1.0, t.border));
    let painter = ui.painter().with_clip_rect(lane.intersect(ui.clip_rect()));
    painter.rect_filled(lane, 0.0, lane_bg);
    if track.kind == TrackKind::Audio && track.channels() >= 2 && lane.height() >= 32.0 {
        let nch = track.channels();
        let sub_h = lane.height() / nch as f32;
        for c in 1..nch {
            let cy = lane.min.y + c as f32 * sub_h;
            painter.hline(lane.x_range(), cy, Stroke::new(1.0, t.border.gamma_multiply(0.45)));
        }
        if nch > 2 && sub_h >= 11.0 {
            for c in 0..nch {
                let cy = lane.min.y + (c as f32 + 0.5) * sub_h;
                painter.text(
                    pos2(lane.min.x + 4.0, cy),
                    Align2::LEFT_CENTER,
                    track.format.channel_label(c),
                    regular(8.5),
                    t.text_dim.gamma_multiply(0.75),
                );
            }
        }
    }
    let s = app.engine.session_arc();
    // Shown grid lines go over the clips; otherwise the bar lines stay behind them.
    if !s.edit.grid_lines {
        grid.draw(&painter, lane);
    }
    let view = Range::new(sample_at(&s, tl, tl.min.x), sample_at(&s, tl, tl.max.x));
    let auto_view = AutoParam::parse(&track.view);
    let sorted = track.clips().is_sorted_by_key(|c| c.start);
    let cut_of = clip_cuts(track.clips());
    for clip in track.clips() {
        if !clip.range().overlaps(&view) {
            continue;
        }
        draw_clip(&ClipLane { app, painter: &painter, s: &s, track, sorted, tl, lane }, clip, cut_of(clip), auto_view.is_some());
    }
    draw_live_take(app, &painter, &s, track, tl, lane);
    crate::video_track::draw_lane(app, &painter, &s, track, tl, lane);
    if s.edit.grid_lines {
        grid.draw(&painter, lane);
    }
    if let Some(p) = &auto_view {
        draw_automation(&painter, &s, track, p, tl, lane);
    }
    if track.kind == TrackKind::Master || track.kind == TrackKind::Aux || track.kind == TrackKind::Vca {
        let p = auto_view.clone().unwrap_or(AutoParam::Volume);
        draw_automation(&painter, &s, track, &p, tl, lane);
    }
    // Selection highlight on this track.
    let sel = s.edit.selection;
    if selected && !sel.is_empty() {
        let x0 = x_of(&s, tl, sel.start).max(lane.min.x);
        let x1 = x_of(&s, tl, sel.end).min(lane.max.x);
        if x1 > x0 {
            painter.rect_filled(Rect::from_min_max(pos2(x0, lane.min.y), pos2(x1, lane.max.y)), 0.0, t.selection);
        }
    }
    let strip = crate::dialogs::strip_silence_rectangles(app, ui.ctx());
    if let Some((_, ranges)) = strip.iter().find(|(t, _)| *t == id) {
        draw_strip_silence(&painter, &s, tl, lane, ranges);
    }
    lane_interaction(app, ui, track, lane, tl);
    if track.view == "playlists" {
        playlist_lanes(app, ui, track, row, main_h, tl);
    }
}

/// Alternate playlists as lanes under the main one; clicking a clip promotes it (comping).
fn playlist_lanes(app: &mut SoundApp, ui: &mut Ui, track: &Track, row: Rect, main_h: f32, tl: Rect) {
    let t = Tokens::current();
    let s = app.engine.session_arc();
    let mut y = row.min.y + main_h;
    for (i, pl) in track.playlists.iter().enumerate() {
        if i == track.active_playlist {
            continue;
        }
        let lane = Rect::from_min_max(pos2(tl.min.x, y), pos2(tl.max.x, y + LANE_H));
        let head = Rect::from_min_max(pos2(row.min.x + 12.0, y), pos2(tl.min.x, y + LANE_H));
        ui.painter().rect_filled(lane, 0.0, t.playlist_lane);
        ui.painter().text(pos2(head.min.x + 4.0, head.center().y), Align2::LEFT_CENTER, &pl.name, regular(10.5), t.text_dim);
        let painter = ui.painter().with_clip_rect(lane.intersect(ui.clip_rect()));
        let sorted = track.clips().is_sorted_by_key(|c| c.start);
        let view = Range::new(sample_at(&s, tl, tl.min.x), sample_at(&s, tl, tl.max.x));
        let cut_of = clip_cuts(&pl.clips);
        for c in pl.clips.iter().filter(|c| c.range().overlaps(&view)) {
            draw_clip(&ClipLane { app, painter: &painter, s: &s, track, sorted, tl, lane }, c, cut_of(c), false);
        }
        let resp = ui.interact(lane, ui.scope_id().with(("pl_lane", track.id.0, i)), Sense::click());
        if resp.clicked()
            && let Some(p) = resp.interact_pointer_pos()
        {
            let at = sample_at(&s, tl, p.x);
            let sel = s.edit.selection;
            let range = if !sel.is_empty() && sel.contains(at) {
                Some((sel.start, sel.end))
            } else {
                pl.clips.iter().find(|c| c.range().contains(at)).map(|c| (c.start, c.end()))
            };
            if let Some((a, b)) = range {
                let _ = app.run("track.playlist_promote", json!({"track": track.id.0, "playlist": i, "start": a, "end": b}));
            }
        }
        resp.on_hover_text(crate::localization::text("Click a take (or the selection) to promote it to the main playlist"));
        y += LANE_H;
    }
}

pub(super) fn view_label(v: &str) -> String {
    match AutoParam::parse(v) {
        Some(p) => p.label(),
        None => v.to_string(),
    }
}

pub(super) fn view_menu(app: &mut SoundApp, ui: &mut Ui, track: &Track) {
    let id = track.id.0;
    let mut opts: Vec<&str> = Vec::new();
    if track.kind.is_midi() {
        opts.extend(["notes", "regions", "blocks"]);
    } else if track.kind.has_playlist() {
        opts.extend(["waveform", "blocks", "clip_gain", "playlists"]);
    }
    opts.extend(["volume", "pan", "mute"]);
    for o in opts {
        if ui.selectable_label(track.view == o, crate::localization::text(&view_label(o))).clicked() {
            let _ = app.run("track.view", json!({"track": id, "view": o}));
        }
    }
    for (slot, ins) in track.mixer.inserts.iter().enumerate() {
        let Some(ins) = ins else { continue };
        let Some(info) = crate::mix_window::plugin_info(&ins.plugin) else { continue };
        ui.menu_button(info.name, |ui| {
            let max_h = (ui.ctx().content_rect().height() - 120.0).max(160.0);
            egui::ScrollArea::vertical().id_salt(("auto-params", id, slot)).max_height(max_h).show(ui, |ui| {
                for p in info.params {
                    let v = format!("plugin:{}:{}", (b'a' + slot as u8) as char, p.id);
                    if ui.button(p.name).clicked() {
                        let _ = app.run("track.view", json!({"track": id, "view": v}));
                    }
                }
            });
        });
    }
}

struct TrackMenuState {
    all_inactive: bool,
    all_hidden: bool,
    all_frozen: bool,
    any_multichannel: bool,
    any_processable: bool,
    offline_sources: Vec<u64>,
    folder_state: Option<bool>,
    same_height: Option<TrackHeight>,
    same_format: Option<&'static str>,
    same_color: Option<[u8; 3]>,
}

fn track_menu_state(s: &soundcraft_model::Session, id: TrackId, selection: &[u64]) -> TrackMenuState {
    let targets: Vec<&soundcraft_model::Track> = selection.iter().filter_map(|&t| s.track(TrackId(t))).collect();
    let all_inactive = !targets.is_empty() && targets.iter().all(|t| t.inactive);
    let all_hidden = !targets.is_empty() && targets.iter().all(|t| t.hidden);
    let all_frozen = !targets.is_empty() && targets.iter().all(|t| t.frozen);
    let any_multichannel = targets.iter().any(|t| t.format.channels() > 1);
    let any_processable = targets
        .iter()
        .any(|t| !matches!(t.kind, soundcraft_model::TrackKind::Master | soundcraft_model::TrackKind::Vca | soundcraft_model::TrackKind::Video));
    let mut offline_sources = Vec::new();
    for t in targets.iter().filter(|t| !t.inactive) {
        for src in t.playlists.iter().flat_map(|pl| pl.clips.iter()).filter_map(|c| c.source()) {
            if !s.pool.contains(src) && !offline_sources.contains(&src.0) {
                offline_sources.push(src.0);
            }
        }
    }
    let folder_state = s.track(id).filter(|t| t.is_folder()).map(|t| t.folder_open);
    let same_height = targets.first().map(|t| t.height).filter(|&h| targets.iter().all(|t| t.height == h));
    let same_format = targets.first().map(|t| t.format.label()).filter(|&f| targets.iter().all(|t| t.format.label() == f));
    let same_color = targets.first().map(|t| t.color).filter(|&c| targets.iter().all(|t| t.color == c));
    TrackMenuState {
        all_inactive,
        all_hidden,
        all_frozen,
        any_multichannel,
        any_processable,
        offline_sources,
        folder_state,
        same_height,
        same_format,
        same_color,
    }
}

pub(crate) fn track_context_menu(app: &mut SoundApp, ui: &mut Ui, id: TrackId) {
    let tid = id.0;
    if ui.button(crate::localization::text("New...")).clicked() {
        let _ = app.dialogs.open_for_command(&app.engine, "track.new");
        ui.close();
        return;
    }
    ui.separator();
    let selection: Vec<u64> = {
        let selected = &app.engine.session().edit.selected_tracks;
        if selected.contains(&id) { selected.iter().map(|track| track.0).collect() } else { vec![tid] }
    };
    let st = track_menu_state(app.engine.session(), id, &selection);
    let items: [(&str, &str, bool); 11] = [
        ("Rename...", "ui.rename_track", true),
        ("Duplicate...", "track.duplicate", true),
        (if st.all_inactive { "Make Active" } else { "Make Inactive" }, "track.make_inactive", true),
        (if st.all_hidden { "Show" } else { "Hide" }, "track.hide", true),
        (if st.all_hidden { "Show and Make Active" } else { "Hide and Make Inactive" }, "track.hide_and_make_inactive", true),
        ("Delete", "track.delete", true),
        ("Split into Mono", "track.split_into_mono", st.any_multichannel),
        ("Commit...", "track.commit", !st.all_inactive && st.any_processable),
        (if st.all_frozen { "Unfreeze" } else { "Freeze" }, "track.freeze", !st.all_inactive && st.any_processable),
        ("Move to New Folder...", "track.move_to_new_folder", true),
        ("Group...", "track.group", true),
    ];
    if !st.offline_sources.is_empty() && ui.button(crate::localization::text("Load Audio (RAM)")).clicked() {
        for src in st.offline_sources {
            let _ = app.run("session.load_offline", json!({"source": src}));
        }
        ui.close();
        return;
    }
    if let Some(open) = st.folder_state
        && ui.button(crate::localization::text(if open { "Close Folder" } else { "Open Folder" })).clicked()
    {
        let _ = app.run("track.folder_toggle", json!({"track": tid, "open": !open}));
        ui.close();
        return;
    }
    for (label, cmd, enabled) in items {
        if ui.add_enabled(enabled, egui::Button::new(crate::localization::text(label))).clicked() {
            if cmd == "ui.rename_track" {
                let name = app.engine.session().track(id).map(|t| t.name.clone()).unwrap_or_default();
                app.dialogs.open_rename_track(id, &name);
            } else {
                let _ = app.run(cmd, json!({"tracks": selection}));
            }
            ui.close();
        }
    }
    track_context_submenus(app, ui, id, &selection, &st);
}

fn track_context_submenus(app: &mut SoundApp, ui: &mut Ui, id: TrackId, selection: &[u64], st: &TrackMenuState) {
    let folders: Vec<(u64, String)> = app
        .engine
        .session()
        .tracks
        .iter()
        .filter(|track| track.is_folder() && !selection.contains(&track.id.0))
        .map(|track| (track.id.0, track.name.clone()))
        .collect();
    if !folders.is_empty() {
        ui.menu_button(crate::localization::text("Move to Folder"), |ui| {
            for (folder, name) in &folders {
                if ui.button(name).clicked() {
                    let _ = app.run("track.move_to_folder", json!({"tracks": selection, "folder": folder}));
                    ui.close();
                }
            }
        });
    }
    if app.engine.session().track(id).is_some_and(|track| track.folder.is_some())
        && ui.button(crate::localization::text("Remove from Folder")).clicked()
    {
        let _ = app.run("track.remove_from_folder", json!({"tracks": selection}));
        ui.close();
    }
    // Only the track clicked: the command has one target, and the selection stays as it is.
    if ui.button(crate::localization::text("Scroll Into View")).clicked() {
        let _ = app.run("view.scroll_into_view", json!({"track": id.0}));
        ui.close();
    }
    if ui.button(crate::localization::text("Save Track Preset...")).clicked() {
        let _ = app.dialogs.open_for_command(&app.engine, "track.save_preset");
        ui.close();
    }
    ui.separator();
    ui.menu_button(crate::localization::text("Track Height"), |ui| {
        for h in TrackHeight::ALL {
            if ui.selectable_label(st.same_height == Some(h), crate::localization::text(h.label())).clicked() {
                let own: Vec<TrackId> = selection.iter().map(|&t| TrackId(t)).collect();
                let tracks = height_targets(app.engine.session(), ui.input(|i| i.modifiers), &own);
                let _ = app.run("track.height", json!({"tracks": tracks, "height": h.label()}));
                ui.close();
            }
        }
    });
    ui.menu_button(crate::localization::text("Change Track Width"), |ui| {
        for format in ["Mono", "Stereo", "LCR", "Quad", "LCRS", "5.0", "5.1", "7.1", "7.1.2", "7.1.4"] {
            if ui.selectable_label(st.same_format == Some(format), crate::localization::text(format)).clicked() {
                let _ = app.run("track.change_width", json!({"tracks": selection, "format": format}));
                ui.close();
            }
        }
    });
    ui.menu_button(crate::localization::text("Track Color"), |ui| {
        for (i, c) in soundcraft_model::TRACK_COLORS.iter().enumerate() {
            let (r, resp) = ui.allocate_exact_size(vec2(120.0, 14.0), Sense::click());
            ui.painter().rect_filled(r, 2.0, rgb(*c));
            if st.same_color == Some(*c) {
                ui.painter().rect_stroke(r, 2.0, egui::Stroke::new(1.5, egui::Color32::WHITE), egui::StrokeKind::Inside);
            }
            if resp.clicked() {
                let _ = app.run("track.color", json!({"tracks": selection, "color": i}));
                ui.close();
            }
        }
    });
}
