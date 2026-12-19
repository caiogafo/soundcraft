//! Keyboard shortcuts. Most come from the command registry's `shortcut` strings; a few
//! context-sensitive keys (Space, Enter, F-keys, nudge, Tab) are handled here.

use crate::{MainWindow, SoundApp};
use egui::{Key, Modifiers};
use serde_json::json;

/// Parse "Cmd+Shift+X" style strings. Returns None for descriptive ones ("F1-F4", "Plus/Minus").
pub fn parse(s: &str) -> Option<(Modifiers, Key)> {
    let mut m = Modifiers::NONE;
    let mut key = None;
    for part in s.split('+') {
        match part.trim() {
            "Cmd" => m.command = true,
            "Shift" => m.shift = true,
            "Alt" => m.alt = true,
            "Ctrl" => m.ctrl = true,
            "" => {}
            k => {
                if key.is_some() {
                    return None;
                }
                key = Some(match k {
                    "Space" => Key::Space,
                    "Enter" => Key::Enter,
                    "Home" => Key::Home,
                    "End" => Key::End,
                    "Tab" => Key::Tab,
                    "[" => Key::OpenBracket,
                    "]" => Key::CloseBracket,
                    "," => Key::Comma,
                    "." => Key::Period,
                    ";" => Key::Semicolon,
                    "/" => Key::Slash,
                    "'" => Key::Quote,
                    "=" => Key::Equals,
                    other => Key::from_name(other)?,
                });
            }
        }
    }
    key.map(|k| (m, k))
}

/// Whether the held modifiers `got` fire a shortcut that asks for `want`.
fn mods_match(want: Modifiers, got: Modifiers, mac: bool) -> bool {
    // Off macOS egui reports Ctrl as both `ctrl` and `command`: Ctrl is the shortcut's Cmd, and a shortcut's
    // Ctrl (the Mac Control key) has no key of its own there, so Ctrl+X is Cut, not Cmd+Ctrl+X.
    let ctrl = if mac { want.ctrl == got.ctrl } else { !want.ctrl };
    want.command == got.command && want.shift == got.shift && want.alt == got.alt && ctrl
}

/// Control+Shift+S opens Search on macOS. On Windows/Linux, Ctrl+Shift+S is
/// already Save As in SoundCraft, so it must not be stolen by Search.
fn search_chord(m: Modifiers, mac: bool) -> bool {
    mac && m.ctrl && m.shift && !m.command
}

/// Commands a host auto-repeat runs again, so holding a zoom key keeps zooming (#1377). Every other
/// shortcut ignores auto-repeats (#1063): holding Cmd+Z undoes once. Decided by the command a chord
/// resolves to, not by its keys.
const REPEATING: [&str; 3] = ["view.zoom_in", "view.zoom_out", "view.waveform_zoom"];

/// Dispatch global keyboard shortcuts once no text field or dialog wants input, ignoring non-scripted auto-repeats
/// (except the [`REPEATING`] zoom commands) while still running a host press alongside a scripted one.
pub fn handle(app: &mut SoundApp, ctx: &egui::Context) {
    // Cmd+= and Cmd+0 are Mix/Edit and Quantize to Grid, not egui's built-in interface zoom.
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
    if app.dialogs.open.is_some() || app.ui.show_preferences {
        return;
    }
    let wants_keyboard = ctx.egui_wants_keyboard_input();
    // The numpad multiply key is delivered as a text event by winit/egui. The same also covers
    // Shift+8 on the main keyboard, while the focus guard keeps it out of text fields.
    let typed_asterisk = ctx.input(|i| i.events.iter().any(|event| matches!(event, egui::Event::Text(text) if text == "*")));
    if typed_asterisk && !wants_keyboard && app.counter_edit.is_none() {
        begin_counter_edit(app);
    }
    // A scripted press is identified by its exact position in this pass's events, not by matching
    // key/modifier values. A fresh host press with the same chord must still run its own action in
    // addition to the scripted one, while a host auto-repeat runs only a zoom command: egui rewrites
    // an event's `repeat` flag from the physical key state, which says nothing about whether that
    // particular event was injected.
    let scripted = app.scripted_key_press_indices();
    let events: Vec<(Key, Option<Key>, Modifiers, bool)> = ctx.input(|i| {
        i.events
            .iter()
            .enumerate()
            .filter_map(|(index, e)| match e {
                egui::Event::Key { key, physical_key, pressed: true, repeat, modifiers } => {
                    Some((*key, *physical_key, *modifiers, *repeat && !scripted.contains(&index)))
                }
                _ => None,
            })
            .collect()
    });
    // Cmd and Ctrl are separate keys only on macOS (asked at runtime so the web build in a Mac browser agrees).
    let mac = ctx.os() == egui::os::OperatingSystem::Mac;
    for (key, physical_key, mods, repeat) in events {
        let edit_arrow_navigation = app.counter_edit.is_none()
            && app.ui.window == MainWindow::Edit
            && matches!(key, Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown)
            && !mods.command
            && !mods.alt
            && !mods.ctrl
            && !mods.shift
            && !piano_roll_has_pointer(app);
        // Saving remains available while a text field has focus. Other global shortcuts must
        // stay out of text editing, otherwise typing can trigger commands in the background.
        let clip_list_key = (matches!(key, Key::A | Key::F | Key::D | Key::U | Key::Num1 | Key::Num2 | Key::Num3 | Key::Num4)
            && mods_match(Modifiers::COMMAND | Modifiers::SHIFT, mods, mac))
            || (key == Key::K && mods_match(Modifiers::COMMAND | Modifiers::ALT, mods, mac));
        let save_as_key = key == Key::S && !mods.alt && ((mac && mods.command && mods.ctrl && !mods.shift) || (!mac && mods.command && mods.shift));
        if wants_keyboard && command_for(key, mods, mac) != Some("session.save") && !save_as_key && !edit_arrow_navigation && !clip_list_key {
            continue;
        }
        if let Some(numpad_key) = physical_key.filter(|k| is_numpad_key(*k)) {
            if repeat {
                if matches!(numpad_key, Key::Numpad1 | Key::Numpad2 | Key::NumpadAdd | Key::NumpadSubtract) {
                    let _ = numpad_shortcut(app, numpad_key, mods, mac);
                }
                continue;
            }
            if numpad_shortcut(app, numpad_key, mods, mac) {
                continue;
            }
        }
        if repeat {
            if let Some((id, params)) = repeating_command(key, mods, mac) {
                let _ = app.run(id, params);
            } else {
                let _ = repeating_fixed(app, key, mods, mac);
            }
            continue;
        }
        if fixed(app, key, mods, mac) {
            continue;
        }
        if let Some(id) = command_for(key, mods, mac) {
            if crate::menus::invoke_shortcut_dialog(app, id) {
                continue;
            }
            let _ = app.run(id, json!({}));
        } else if let Some(c) =
            crate::menus::UI_COMMANDS.iter().find(|c| c.3.and_then(parse).is_some_and(|(m, k)| k == key && mods_match(m, mods, mac)))
        {
            let _ = app.run(c.0, json!({}));
        }
    }
    // Tab moves the insertion point here, so egui must not also hand focus to the first widget: that would block every shortcut.
    ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
}

/// The command a host auto-repeat of this chord runs, if it is one of [`REPEATING`]. A repeat
/// resolves its chord the way a press falls through to these zooms ([`zoom_key`], then the
/// registry) without the earlier [`fixed`] / [`fixed_more`] arms, so an arm added there for one of
/// these chords must keep the two paths in agreement.
fn repeating_command(key: Key, mods: Modifiers, mac: bool) -> Option<(&'static str, serde_json::Value)> {
    zoom_key(key, mods, mac).or_else(|| command_for(key, mods, mac).map(|id| (id, json!({})))).filter(|(id, _)| REPEATING.contains(id))
}

/// Context-dependent shortcuts that should repeat continuously while the key is held.
fn repeating_fixed(app: &mut SoundApp, key: Key, m: Modifiers, mac: bool) -> bool {
    if matches!(key, Key::ArrowUp | Key::ArrowDown) && memory_locations_key(app, key, m, mac) {
        return true;
    }
    if arrow_vertical_key(app, key, m, mac, true) {
        return true;
    }
    if matches!(key, Key::Plus | Key::Equals | Key::Minus) && !m.command && !m.alt && app.ui.window == MainWindow::Edit {
        let dir = if key == Key::Minus { -1 } else { 1 };
        let _ = app.run("edit.nudge", json!({"direction": dir}));
        return true;
    }
    false
}

/// Vertical arrow shortcuts shared between initial key press and OS key repeat.
fn arrow_vertical_key(app: &mut SoundApp, key: Key, m: Modifiers, mac: bool, repeat: bool) -> bool {
    if !matches!(key, Key::ArrowUp | Key::ArrowDown) {
        return false;
    }
    let plain = !m.command && !m.alt && !m.ctrl && !m.shift;
    // The MIDI editor owns the complete Pro Tools MIDI Note Editing arrow family while the
    // pointer is over its piano roll. Without this guard, Ctrl/Alt/Cmd arrows are consumed by
    // track height, MIDI Record Enable, auditioning, or Clip Gain before note_keys sees them.
    if piano_roll_has_pointer(app) {
        return true;
    }
    // Pro Tools' MIDI Record Enable navigation takes priority when a MIDI/Instrument
    // track is armed; otherwise the same chord changes track height.
    if (m.ctrl || mods_match(Modifiers::COMMAND, m, mac)) && !m.alt && !m.shift && midi_record_enabled(app) {
        move_midi_record_enable(app, key == Key::ArrowDown);
        return true;
    }
    // Pro Tools' Control+Up/Down track height, on Ctrl off macOS too (its Start key isn't available there).
    if m.ctrl && (m.alt || !m.shift) {
        let s = app.engine.session();
        let tracks = crate::edit_window::height_targets(s, m, &s.edit.selected_tracks);
        let id = if key == Key::ArrowUp { "track.height_up" } else { "track.height_down" };
        let _ = app.run(id, if tracks.is_empty() { json!({}) } else { json!({"tracks": tracks}) });
        return true;
    }
    // Playlist compositing: move the selected track's edit cursor through the
    // previous/next playlist. SoundCraft's playlist selector is the equivalent
    // state transition even when the lane itself is not currently expanded.
    if m.shift && !m.command && !m.ctrl && !m.alt {
        select_adjacent_playlist(app, key == Key::ArrowDown);
        return true;
    }
    // Ctrl+Shift+Up/Down nudge clip gain off macOS too (the registry's Ctrl is the Mac Control key).
    if !mac && m.ctrl && m.shift && !m.alt {
        let id = if key == Key::ArrowUp { "clip.gain_nudge_up" } else { "clip.gain_nudge_down" };
        let _ = app.run(id, json!({}));
        return true;
    }
    // Pro Tools moves the insertion to the end with Up and to the start with Down.
    if plain && app.ui.window == MainWindow::Edit {
        let s = app.engine.session();
        let sel = s.edit.selection;
        if app.is_playing() {
            let at = app.position();
            let params =
                if key == Key::ArrowDown { json!({"start": at, "end": sel.end.max(at)}) } else { json!({"start": sel.start.min(at), "end": at}) };
            let _ = app.run("edit.select", params);
        } else if !repeat {
            let at = if key == Key::ArrowUp { sel.end } else { sel.start };
            let _ = app.run("edit.select", json!({"start": at}));
        }
        return true;
    }
    false
}

fn command_for(key: Key, mods: Modifiers, mac: bool) -> Option<&'static str> {
    soundcraft_engine::command_specs()
        .iter()
        .find(|c| c.shortcut.and_then(parse).is_some_and(|(m, k)| k == key && mods_match(m, mods, mac)))
        .map(|c| c.id)
}

/// Keys with context-dependent meaning. Returns true when handled.
fn fixed(app: &mut SoundApp, key: Key, m: Modifiers, mac: bool) -> bool {
    app.counter_display = None;
    if memory_locations_key(app, key, m, mac) {
        return true;
    }
    let plain = !m.command && !m.alt && !m.ctrl && !m.shift;
    match key {
        // Pro Tools Clip List: select all clips currently visible in the list.
        Key::A if mods_match(Modifiers::COMMAND | Modifiers::SHIFT, m, mac) => {
            crate::panels::select_all_visible(app);
            app.ui.show_clip_list = true;
            true
        }
        // Pro Tools Clip List category filters. These categories are backed
        // by SoundCraft's clip/source model, so these are real filters rather
        // than aliases to an unrelated action.
        Key::Num1 | Key::Num2 | Key::Num3 | Key::Num4 if mods_match(Modifiers::COMMAND | Modifiers::SHIFT, m, mac) => {
            app.ui.clip_filter_kind = match key {
                Key::Num1 => "audio",
                Key::Num2 => "midi",
                Key::Num3 => "video",
                _ => "groups",
            }
            .into();
            app.ui.show_clip_list = true;
            true
        }
        Key::K if mods_match(Modifiers::COMMAND | Modifiers::ALT, m, mac) => {
            app.ui.clip_filter_kind = "auto".into();
            app.ui.show_clip_list = true;
            true
        }
        // Setup > Keyboard Shortcuts uses physical Control+Shift+K on macOS. On Windows/Linux
        // the host collapses Pro Tools' physical Start chord into the same event as File >
        // Export Clips, so leave that primary chord with the export action.
        Key::K if mac && m.ctrl && !m.command && m.shift && !m.alt => {
            let _ = crate::menus::run_ui_command(app, "window.shortcuts", &json!({}));
            true
        }
        Key::U if mods_match(Modifiers::COMMAND | Modifiers::SHIFT, m, mac) => {
            app.ui.clip_filter_kind = "unused".into();
            app.ui.show_clip_list = true;
            true
        }
        // Pro Tools Clip List: Find Clip / Clear Find. SoundCraft already has
        // the equivalent name filter; make the official chords focus it.
        Key::F if mods_match(Modifiers::COMMAND | Modifiers::SHIFT, m, mac) => {
            app.ui.show_clip_list = true;
            app.ui.focus_clip_filter = true;
            true
        }
        // Pro Tools' Batch Rename uses physical Control+Shift+R on macOS, while the primary
        // Command+Shift+R assignment remains SoundCraft's equivalent Auto Rename action.
        Key::R if mac && m.ctrl && m.shift && !m.command && !m.alt => {
            let clips = app.engine.session().edit.selected_clips.clone();
            let _ = app.dialogs.open_auto_rename(&app.engine, clips);
            true
        }
        Key::D if mods_match(Modifiers::COMMAND | Modifiers::SHIFT, m, mac) => {
            app.ui.show_clip_list = true;
            app.ui.clip_filter.clear();
            app.ui.focus_clip_filter = true;
            true
        }
        // Clip List focus: Delete removes the selected rows from the session;
        // Alt/Option+Delete skips the confirmation dialog. Audio files remain
        // on disk, matching SoundCraft's existing Clear command semantics.
        Key::Delete
            if app.ui.show_clip_list
                && app.engine.session().edit.keyboard_focus == "clips"
                && app.ui.selected_fade.is_none()
                && !m.command
                && !m.ctrl
                && !m.shift =>
        {
            let (clips, sources) = {
                let edit = &app.engine.session().edit;
                (edit.selected_clips.clone(), edit.selected_sources.clone())
            };
            if m.alt {
                let _ = app.run("clip.clear", json!({"clips": clips, "sources": sources, "with_clips": true}));
            } else {
                app.dialogs.open_clear(&app.engine, clips, sources);
            }
            true
        }
        // Edit Window: Delete/Backspace deletes the selected fade (if one is selected) or clears the selected audio/clips.
        Key::Delete | Key::Backspace if !m.command && !m.ctrl && !m.alt && !m.shift && app.ui.window == MainWindow::Edit => {
            if let Some((clip_id, fade_in)) = app.ui.selected_fade.take() {
                let _ = app.run("edit.fades_delete", json!({"clip": clip_id.0, "side": if fade_in { "in" } else { "out" }}));
                true
            } else {
                let ed = &app.engine.session().edit;
                if !ed.selection.is_empty() || !ed.selected_clips.is_empty() {
                    let _ = app.run("edit.clear", json!({}));
                    true
                } else {
                    false
                }
            }
        }
        // File > Open Most Recent. SoundCraft keeps the same recent-session list used by its
        // File menu; use the newest entry and preserve the normal unsaved-session prompt.
        Key::O if mods_match(Modifiers::COMMAND | Modifiers::SHIFT, m, mac) => {
            if let Some(path) = app.ui.recent_sessions.first().cloned() {
                let _ = crate::dialogs::run_or_ask(app, "session.open", json!({"path": path}));
            }
            true
        }
        // Pro Tools: Control+Space pauses; on Linux egui reports the physical
        // Control chord as both `ctrl` and `command`, so check it before Record.
        Key::Space if m.ctrl && m.command && !m.alt && !m.shift => {
            let _ = app.run("transport.pause", json!({}));
            true
        }
        // Pro Tools: Alt+Space toggles Transport Online.
        Key::Space if m.alt && !m.command && !m.ctrl && !m.shift => {
            let _ = app.run("options.transport_online", json!({}));
            true
        }
        Key::Space if !m.command && !m.alt => {
            let id = if m.shift { "transport.half_speed" } else { "transport.toggle" };
            let _ = app.run(id, json!({}));
            true
        }
        Key::Space if m.command => {
            let _ = app.run("transport.record", json!({}));
            true
        }
        // Pro Tools: Cmd/Ctrl+Enter adds a marker without opening the New
        // Memory Location dialog. Bare Enter keeps SoundCraft's requested
        // add-and-rename behavior below.
        Key::Enter if mods_match(Modifiers::COMMAND, m, mac) && !m.alt && !m.shift => {
            let _ = app.run("markers.add", json!({}));
            true
        }
        // The Pro Tools guide assigns the same primary-P chord to Print Score and Auto-Spot.
        // Resolve it by the active content: MIDI/Instrument selection means Print Score; other
        // edit contexts mean Auto-Spot Clips. Print Score still goes through its save-path dialog.
        Key::P if mods_match(Modifiers::COMMAND, m, mac) && !m.alt && !m.shift => {
            let has_midi = {
                let s = app.engine.session();
                s.edit.selected_tracks.iter().any(|id| s.track(*id).is_some_and(|t| t.kind.is_midi()))
                    || s.edit
                        .selected_clips
                        .iter()
                        .any(|id| s.find_clip(*id).is_some_and(|(_, c)| matches!(c.content, soundcraft_model::ClipContent::Midi { .. })))
            };
            let id = if has_midi { "file.print_score" } else { "options.auto_spot_clips" };
            if !crate::menus::invoke_shortcut_dialog(app, id) {
                let _ = app.run(id, json!({}));
            }
            true
        }
        Key::S if search_chord(m, mac) => {
            let _ = app.run("window.search", json!({}));
            true
        }
        // Pro Tools: Cmd/Ctrl+J toggles Transport Online.
        Key::J if mods_match(Modifiers::COMMAND, m, mac) => {
            let _ = app.run("options.transport_online", json!({}));
            true
        }
        // Pro Tools' Shift+J cycles Video Track Online. SoundCraft has one
        // session-wide picture-online state, so the closest equivalent is its
        // direct toggle; the per-visible-track cycle remains unavailable.
        Key::J if m.shift && !m.command && !m.ctrl && !m.alt => {
            let _ = app.run("video.online", json!({}));
            true
        }
        // Selection › Move Edit Up/Down uses the physical Control key on
        // macOS and the primary Start/Ctrl chord on Windows/Linux.
        Key::P | Key::Semicolon if m.ctrl && !m.alt && !m.shift && (!mac || !m.command) => {
            move_selection_track(app, if key == Key::Semicolon { 1 } else { -1 });
            true
        }
        // Selection › Remove Edit from Top/Bottom.
        Key::P | Key::Semicolon if m.ctrl && m.alt && !m.shift && (!mac || !m.command) => {
            let id = if key == Key::P { "edit.remove_selection_top" } else { "edit.remove_selection_bottom" };
            let _ = app.run(id, json!({}));
            true
        }
        // These two Pro Tools chords use a distinct physical Control key on
        // macOS. On Linux/Windows the host collapses Start/Control into the
        // primary modifier, where the corresponding chords already have other
        // Pro Tools actions.
        Key::P if mac && m.command && m.ctrl && !m.alt && !m.shift => {
            let _ = app.run("options.dynamic_transport", json!({}));
            true
        }
        Key::T if mac && m.ctrl && m.shift && !m.command && !m.alt => {
            let _ = app.run("options.keyboard_lock", json!({}));
            true
        }
        // Marker-zone selection uses Command+Option on macOS. The Windows spelling adds the
        // physical Start key, which this host cannot distinguish from the primary modifier.
        Key::P | Key::Semicolon if mac && m.command && m.alt && !m.ctrl => {
            let id = match (key, m.shift) {
                (Key::P, false) => "edit.marker_lane_move_up",
                (Key::Semicolon, false) => "edit.marker_lane_move_down",
                (Key::P, true) => "edit.marker_lane_extend_up",
                _ => "edit.marker_lane_extend_down",
            };
            let _ = app.run(id, json!({}));
            true
        }
        // Pro Tools: Option/Alt+Q opens or closes MIDI Operations on Quantize.
        // SoundCraft has the equivalent operation window, so keep its selector aligned.
        Key::Q if m.alt && !m.command && !m.ctrl && !m.shift => {
            app.ops.midi_op = "quantize".into();
            app.ui.show_midi_ops = !app.ui.show_midi_ops;
            true
        }
        // Pro Tools: Option/Alt+T opens or closes MIDI Operations on Transpose.
        Key::T if m.alt && !m.command && !m.ctrl && !m.shift => {
            app.ops.midi_op = "transpose".into();
            app.ui.show_midi_ops = !app.ui.show_midi_ops;
            true
        }
        // Pro Tools: Option/Alt+P opens or closes MIDI Operations on Duration.
        Key::P if m.alt && !m.command && !m.ctrl && !m.shift => {
            app.ops.midi_op = "change duration".into();
            app.ui.show_midi_ops = !app.ui.show_midi_ops;
            true
        }
        // Pro Tools: Option/Alt+Y opens or closes MIDI Operations on Split Notes.
        Key::Y if m.alt && !m.command && !m.ctrl && !m.shift => {
            app.ops.midi_op = "split notes".into();
            app.ui.show_midi_ops = !app.ui.show_midi_ops;
            true
        }
        // Pro Tools: move Keyboard Focus between Commands, Clip List and Groups List.
        // On Linux/Windows egui exposes the physical Control chord as both Ctrl and
        // Command; `mods_match` keeps this portable while F1-F4 remain the edit-mode keys.
        Key::Num1 | Key::Num2 | Key::Num3 if mods_match(Modifiers::COMMAND | Modifiers::ALT, m, mac) => {
            let focus = match key {
                Key::Num1 => "commands",
                Key::Num2 => "clips",
                _ => "groups",
            };
            let _ = app.run("options.keyboard_focus", json!({"focus": focus}));
            true
        }
        // Pro Tools: Shift+T links the Track and Edit selections.
        Key::T if m.shift && !m.command && !m.ctrl && !m.alt => {
            let _ = app.run("options.link_track_edit", json!({}));
            true
        }
        // Edit Window navigation: open/close folders containing the edit selection.
        Key::F if m.shift && !m.command && !m.ctrl && !m.alt => {
            toggle_selection_folders(app);
            true
        }
        // Pro Tools' Command+Control+F applies the last crossfade shape
        // without opening the Fades dialog. SoundCraft's existing fade
        // command applies the default/last-compatible shape to the selection.
        Key::F if mac && m.command && m.ctrl && !m.alt && !m.shift => {
            let _ = app.run("edit.fades_create", json!({}));
            true
        }
        // Show/hide the marker track lane.
        Key::U if m.shift && !m.command && !m.ctrl && !m.alt => {
            let _ = app.run("view.marker_track_lane", json!({}));
            true
        }
        // Toggle Marker Follows Edit.
        Key::Y if m.shift && !m.command && !m.ctrl && !m.alt => {
            let _ = app.run("options.markers_follow_edit", json!({}));
            true
        }
        // Pro Tools: Shift+N toggles marker names/comments. SoundCraft has a
        // single marker-ruler display, so the equivalent is a session view flag.
        Key::N if m.shift && !m.command && !m.ctrl && !m.alt => {
            let _ = app.run("view.marker_comments", json!({}));
            true
        }
        // Pro Tools: Shift+X targets the first track in the edit selection
        // (or toggles between track and ruler). SoundCraft's equivalent target
        // state follows the first selected track.
        Key::X if m.shift && !m.command && !m.ctrl && !m.alt => {
            let _ = app.run("options.marker_target_follows_selection", json!({}));
            true
        }
        // Pro Tools: show/hide marker ruler and folder lines. These are the
        // three-modifier chords, so they do not conflict with Alt+R zoom or
        // Shift+F's folder-selection command.
        Key::R if m.command && m.ctrl && m.alt && !m.shift => {
            let _ = app.run("view.marker_ruler_lines", json!({}));
            true
        }
        Key::F if m.command && m.ctrl && m.alt && !m.shift => {
            let _ = app.run("view.marker_folder_lines", json!({}));
            true
        }
        // Playlist target display and recent-playlist toggle.
        Key::ArrowRight if m.command && m.alt && m.shift && (!mac || m.ctrl) => {
            let _ = app.run("track.designate_target_playlist_all", json!({}));
            true
        }
        Key::ArrowRight if m.shift && !m.command && !m.ctrl && !m.alt => {
            let _ = app.run("track.show_target_playlist", json!({}));
            true
        }
        Key::ArrowLeft if m.shift && !m.command && !m.ctrl && !m.alt => {
            let _ = app.run("track.toggle_recent_playlist", json!({}));
            true
        }
        // Playlist creation/duplication. The engine applies these to the selected
        // tracks, which is the available SoundCraft equivalent of the Pro Tools scope.
        Key::Backslash if m.ctrl && m.command && !m.alt && !m.shift => {
            let _ = app.run("track.playlist_new", json!({}));
            true
        }
        Key::Backslash if m.command && !m.ctrl && !m.alt && !m.shift => {
            let _ = app.run("track.playlist_duplicate", json!({}));
            true
        }
        // Clip Gain display and edit shortcuts already backed by SoundCraft commands.
        Key::Minus if m.ctrl && m.shift && !m.alt && (!mac || !m.command) => {
            let _ = app.run("view.clip_gain_line", json!({}));
            true
        }
        Key::Equals if m.ctrl && m.shift && !m.alt && (!mac || !m.command) => {
            let _ = app.run("view.clip_gain_info", json!({}));
            true
        }
        Key::B | Key::X | Key::C if m.ctrl && m.shift && !m.alt && (!mac || !m.command) => {
            let id = match key {
                Key::B => "edit.clear_clip_gain",
                Key::X => "edit.cut_clip_gain",
                _ => "edit.copy_clip_gain",
            };
            let _ = app.run(id, json!({}));
            true
        }
        // Pro Tools pastes Clip Effects with the ordinary Cmd/Ctrl+V chord
        // when the Clip Effects clipboard is active.
        Key::V if m.command && !m.alt && !m.shift && !app.engine.clipboard.clip_effects.is_empty() => {
            let _ = app.run("edit.paste_clip_effects", json!({}));
            true
        }
        // Pro Tools pastes Clip Gain with the ordinary Cmd/Ctrl+V chord when
        // the Clip Gain clipboard is active. Keep normal clip paste otherwise.
        Key::V
            if m.command
                && !m.alt
                && !m.shift
                && (!m.ctrl || (!mac && !app.engine.clipboard.clip_gain.is_empty()))
                && !app.engine.clipboard.clip_gain.is_empty() =>
        {
            let _ = app.run("edit.paste_clip_gain", json!({}));
            true
        }
        Key::Equals if m.command && !(mac && m.ctrl) => {
            let _ = app.run("window.toggle_mix_edit", json!({}));
            true
        }
        // Pro Tools' Control+= opens/closes the MIDI Editor; the docked form
        // adds Option+Shift. Both map to SoundCraft's existing MIDI Editor
        // panel, which is docked by the current layout.
        Key::Equals if mac && m.ctrl && !m.command && !m.alt && !m.shift => {
            let _ = app.run("window.midi_editor", json!({}));
            true
        }
        Key::Equals if mac && m.ctrl && m.alt && m.shift && !m.command => {
            let _ = app.run("window.midi_editor", json!({}));
            true
        }
        // Pro Tools: Control/Start+E toggles Zoom Toggle.
        Key::E if mods_match(Modifiers::COMMAND, m, mac) => {
            let _ = app.run("view.zoom_toggle", json!({}));
            true
        }
        Key::Enter if plain => {
            if let Ok(result) = app.run("markers.add", json!({}))
                && let Some(id) = result["id"].as_u64()
                && let Some(marker) = app.engine.session().markers.iter().find(|m| m.id.0 == id)
            {
                app.dialogs.open_rename_marker(marker.id, &marker.name, &marker.comments);
            }
            true
        }
        // Shift+=/- step the Grid value and Alt+Shift+=/- the Nudge value; macOS sends Alt+Shift+= as =, not +.
        Key::Plus | Key::Equals | Key::Minus if m.shift && !m.command && !m.ctrl && app.ui.window == MainWindow::Edit => {
            let step = if key == Key::Minus { -1 } else { 1 };
            let _ = app.run(if m.alt { "view.nudge" } else { "view.grid" }, json!({"step": step}));
            true
        }
        Key::F12 if plain => {
            let _ = app.run("transport.record", json!({}));
            true
        }
        Key::F1 | Key::F2 | Key::F3 | Key::F4 if plain => {
            edit_mode_key(app, key);
            true
        }
        Key::Backtick if plain => {
            cycle_edit_mode(app);
            true
        }
        Key::F5 | Key::F6 | Key::F7 | Key::F8 | Key::F9 | Key::F10 if plain => {
            let tool = tool_key(app, key);
            if key == Key::F6 && tool == "trim" && app.engine.session().edit.tool == soundcraft_model::Tool::Trim {
                app.ui.trim_tce = !app.ui.trim_tce;
            }
            let _ = app.run("edit.tool", json!({"tool": tool}));
            true
        }
        // Pro Tools' computer-keyboard tool family (the keypad cannot be separated
        // from the main number row by egui, so these use the application's primary chord).
        Key::Num1 | Key::Num2 | Key::Num3 | Key::Num5 | Key::Num6 | Key::Num7 | Key::Plus | Key::Equals if mods_match(Modifiers::COMMAND, m, mac) => {
            let tool = match key {
                Key::Num1 => "zoom",
                Key::Num2 => "trim",
                Key::Num3 => "selector",
                Key::Num5 => "scrubber",
                Key::Num6 => "pencil",
                Key::Num7 => "smart",
                _ => "grabber",
            };
            let _ = app.run("edit.tool", json!({"tool": tool}));
            true
        }
        _ => fixed_more(app, key, m, mac),
    }
}

fn is_numpad_key(key: Key) -> bool {
    matches!(
        key,
        Key::Numpad0
            | Key::Numpad1
            | Key::Numpad2
            | Key::Numpad3
            | Key::Numpad4
            | Key::Numpad5
            | Key::Numpad6
            | Key::Numpad7
            | Key::Numpad8
            | Key::Numpad9
            | Key::NumpadEnter
            | Key::NumpadAdd
            | Key::NumpadSubtract
            | Key::NumpadMultiply
            | Key::NumpadDivide
            | Key::NumpadDecimal
            | Key::NumpadComma
            | Key::NumpadEquals
    )
}

/// Pro Tools Numeric Keypad shortcuts, kept separate from the main number row.
fn numpad_shortcut(app: &mut SoundApp, key: Key, m: Modifiers, mac: bool) -> bool {
    let plain = !m.command && !m.alt && !m.ctrl && !m.shift;
    if plain {
        match key {
            Key::Numpad0 => {
                let _ = app.run("transport.toggle", json!({}));
                return true;
            }
            Key::Numpad1 => {
                let _ = app.run("transport.rewind", json!({"seconds": 1.0}));
                return true;
            }
            Key::Numpad2 => {
                let _ = app.run("transport.fast_forward", json!({"seconds": 1.0}));
                return true;
            }
            Key::Numpad3 => {
                let _ = app.run("transport.record", json!({}));
                return true;
            }
            Key::Numpad4 => {
                let _ = app.run("options.loop_playback", json!({}));
                return true;
            }
            Key::Numpad5 => {
                let _ = app.run("options.loop_record", json!({}));
                return true;
            }
            Key::Numpad6 => {
                let _ = app.run("options.quickpunch", json!({}));
                return true;
            }
            Key::Numpad7 => {
                let _ = app.run("options.click", json!({}));
                return true;
            }
            Key::Numpad8 => {
                let _ = app.run("options.countoff", json!({}));
                return true;
            }
            Key::Numpad9 => {
                let _ = app.run("options.midi_merge", json!({}));
                return true;
            }
            Key::NumpadEnter => {
                if let Ok(result) = app.run("markers.add", json!({}))
                    && let Some(id) = result["id"].as_u64()
                    && let Some(marker) = app.engine.session().markers.iter().find(|mk| mk.id.0 == id)
                {
                    app.dialogs.open_rename_marker(marker.id, &marker.name, &marker.comments);
                }
                return true;
            }
            Key::NumpadMultiply => {
                if app.counter_edit.is_none() {
                    begin_counter_edit(app);
                }
                return true;
            }
            Key::NumpadAdd => {
                let _ = app.run("edit.nudge", json!({"direction": 1}));
                return true;
            }
            Key::NumpadSubtract => {
                let _ = app.run("edit.nudge", json!({"direction": -1}));
                return true;
            }
            _ => return false,
        }
    }
    if mods_match(Modifiers::COMMAND, m, mac) && !m.alt && !m.shift {
        let id = match key {
            Key::Numpad1 => "window.toggle_mix_edit",
            Key::Numpad2 => "window.session_info",
            Key::Numpad3 => "window.transport",
            Key::Numpad5 => "window.memory_locations",
            _ => return false,
        };
        let _ = app.run(id, json!({}));
        return true;
    }
    false
}

/// Keyboard navigation for the Memory Locations window. The panel already owns
/// the recall/delete commands; this keeps the Pro Tools list-navigation model
/// in UI state without changing the session document.
fn memory_locations_key(app: &mut SoundApp, key: Key, m: Modifiers, mac: bool) -> bool {
    if !app.ui.show_memory_locations || !app.ui.memory_focus {
        return false;
    }
    let numbers: Vec<u32> = app.engine.session().markers.iter().map(|marker| marker.number).collect();
    if numbers.is_empty() {
        return matches!(key, Key::ArrowUp | Key::ArrowDown);
    }
    if key == Key::A && mods_match(Modifiers::COMMAND, m, mac) {
        app.ui.memory_selected = numbers;
        app.ui.memory_cursor = Some(0);
        app.ui.memory_anchor = Some(0);
        return true;
    }
    if key == Key::Delete && !m.command && !m.ctrl && !m.alt && !m.shift {
        let selected = app.ui.memory_selected.clone();
        for number in selected {
            let _ = app.run("markers.delete", json!({"number": number}));
        }
        app.ui.memory_selected.clear();
        app.ui.memory_cursor = None;
        app.ui.memory_anchor = None;
        return true;
    }
    if matches!(key, Key::Home | Key::End | Key::PageUp | Key::PageDown) && !m.command && !m.ctrl && !m.alt && !m.shift {
        let current = app.ui.memory_cursor.unwrap_or(0);
        let target = if key == Key::Home {
            0
        } else if key == Key::End {
            numbers.len() - 1
        } else if key == Key::PageUp {
            current.saturating_sub(10)
        } else {
            (current + 10).min(numbers.len() - 1)
        };
        app.ui.memory_scroll_to = Some(target);
        return true;
    }
    let target = match key {
        Key::ArrowUp if m.alt => 0,
        Key::ArrowDown if m.alt => numbers.len() - 1,
        Key::ArrowUp => app.ui.memory_cursor.unwrap_or(0).saturating_sub(1),
        Key::ArrowDown => (app.ui.memory_cursor.unwrap_or(0) + 1).min(numbers.len() - 1),
        _ => return false,
    };
    let anchor = app.ui.memory_anchor.unwrap_or_else(|| app.ui.memory_cursor.unwrap_or(target));
    let extend = m.shift;
    let (start, end) = if extend || (m.alt && m.shift) { (anchor.min(target), anchor.max(target)) } else { (target, target) };
    app.ui.memory_selected = numbers[start..=end].to_vec();
    app.ui.memory_cursor = Some(target);
    if !extend && !(m.alt && m.shift) {
        app.ui.memory_anchor = Some(target);
    }
    let _ = app.run("markers.recall", json!({"number": numbers[target]}));
    true
}

fn begin_counter_edit(app: &mut SoundApp) {
    let s = app.engine.session();
    app.counter_edit = Some(s.format_position(app.position(), s.edit.main_counter));
}

/// The rest of [`fixed`]'s keys.
fn fixed_more(app: &mut SoundApp, key: Key, m: Modifiers, mac: bool) -> bool {
    let plain = !m.command && !m.alt && !m.ctrl && !m.shift;
    match key {
        // On Windows/Linux egui reports Pro Tools' physical Start+Control pair as both
        // `command` and `ctrl`. Resolve the multi-modifier Edit Selection family here because
        // the command registry intentionally keeps Mac Control distinct.
        Key::L | Key::Quote if !mac && m.command && m.ctrl && m.alt && !m.shift => {
            // Windows' collapsed event is also Clip > Time Lock for L. A selected clip gives
            // that command priority; an edit-only selection keeps the Selection > Move action.
            let id = if key == Key::L && !app.engine.session().edit.selected_clips.is_empty() {
                "clip.time_lock"
            } else if key == Key::L {
                "edit.move_selection_left"
            } else {
                "edit.move_selection_right"
            };
            let _ = app.run(id, json!({}));
            true
        }
        Key::L | Key::Quote if !mac && m.command && m.ctrl && m.alt && m.shift => {
            let id = if key == Key::L { "edit.halve_selection" } else { "edit.double_selection" };
            let _ = app.run(id, json!({}));
            true
        }
        Key::D if !mac && m.command && m.ctrl && m.alt && m.shift => {
            let _ = app.run("edit.duplicate_extend", json!({}));
            true
        }
        // File-boundary trims use the same collapsed Start+Control pair off macOS.
        Key::R | Key::Y | Key::T if !mac && m.command && m.ctrl && !m.alt && !m.shift => {
            let id = match key {
                Key::R => "edit.trim_to_file_start",
                Key::Y => "edit.trim_to_file_end",
                _ => "edit.trim_to_file_boundaries",
            };
            let _ = app.run(id, json!({}));
            true
        }
        // Pro Tools uses Cmd+Ctrl+S for Save As on macOS. On Linux/Windows the
        // host folds Start/Command into Ctrl, so Ctrl+Shift+S is retained as
        // the usable fallback without stealing the normal Save command.
        Key::S if !mac && m.command && m.shift && !m.alt => {
            let _ = app.run("session.save_as", json!({}));
            true
        }
        // Pro Tools reuses Cmd+Ctrl (Control+Start on Windows) for Clip Gain
        // and All Automation. Resolve that context-dependent chord by the
        // selected track's displayed lane instead of letting the registry's
        // first matching command steal it.
        Key::B | Key::X | Key::C | Key::V if m.command && m.ctrl && !m.shift && !m.alt => {
            let automation = app
                .engine
                .session()
                .edit
                .selected_tracks
                .iter()
                .filter_map(|id| app.engine.session().track(*id))
                .any(|track| !matches!(track.view.as_str(), "waveform" | "blocks" | "notes" | "regions"));
            let id = if automation {
                match key {
                    Key::B => "edit.clear_all_automation",
                    Key::X => "edit.cut_all_automation",
                    Key::C => "edit.copy_all_automation",
                    _ => "edit.paste_to_current_automation",
                }
            } else {
                match key {
                    Key::B => "edit.clear_clip_gain",
                    Key::X => "edit.cut_clip_gain",
                    Key::C => "edit.copy_clip_gain",
                    _ => "edit.paste_clip_gain",
                }
            };
            let _ = app.run(id, json!({}));
            true
        }
        // Pro Tools: Start/Ctrl+Shift+E adds a Clip Gain breakpoint. On
        // Windows/Linux the host exposes the Start key as the primary command
        // modifier, while macOS keeps the physical Control chord in the
        // command registry (where it remains distinct from Insert Silence).
        Key::E if m.command && !m.ctrl && m.shift && !m.alt => {
            let _ = app.run("edit.clip_gain_breakpoint", json!({}));
            true
        }
        // Pro Tools Track View navigation: Control+Command+Left/Right cycles the views on the
        // selected tracks; adding Option/Alt applies the same transition to every track.
        Key::ArrowLeft | Key::ArrowRight if m.command && m.ctrl && !m.shift => {
            cycle_track_views(app, key == Key::ArrowRight, m.alt);
            true
        }
        // Commands Keyboard Focus: toggle the selected track display (Pro Tools' `-`).
        Key::Minus if plain && app.ui.window == MainWindow::Edit => {
            toggle_playlist_view(app);
            true
        }
        // `=` is what a bare press of the unlabeled +/- key reports (it has no shift held, so it
        // can never be `Key::Plus`); `Key::Plus` is kept for a keyboard that does send it (e.g. a
        // numpad +). `!m.alt` leaves Alt+= to `window.event_list`'s registered shortcut.
        Key::Plus | Key::Equals | Key::Minus if !m.command && !m.alt && app.ui.window == MainWindow::Edit => {
            let dir = if key == Key::Minus { -1 } else { 1 };
            let _ = app.run("edit.nudge", json!({"direction": dir}));
            true
        }
        // Alt+Tab goes back (off macOS the desktop takes Alt+Tab, so Ctrl+Tab does) and Shift extends the selection.
        // Cmd+Alt+Tab is Tab to Transient, and the Mac's Control+Tab is Pro Tools' Go to Next Clip.
        Key::Tab if !(m.command && (mac || m.alt)) && !(mac && m.ctrl) => {
            let _ = app.run("edit.tab", json!({"back": m.alt || (!mac && m.ctrl), "extend": m.shift}));
            true
        }
        // The registry's key families "Cmd+Alt+0-5" and "Cmd+Ctrl+1-5", which `parse` can't read ("Cmd+Alt+[ / ]" is in `zoom_key`).
        Key::Num0 | Key::Num1 | Key::Num2 | Key::Num3 | Key::Num4 | Key::Num5 if mods_match(Modifiers::COMMAND | Modifiers::ALT, m, mac) => {
            let _ = app.run("clip.rating", json!({"rating": digit(key)}));
            true
        }
        Key::Num1 | Key::Num2 | Key::Num3 | Key::Num4 | Key::Num5 if mods_match(Modifiers::COMMAND | Modifiers::CTRL, m, mac) => {
            let _ = app.run("view.zoom_preset", json!({"preset": digit(key)}));
            true
        }
        // Standard Pro Tools zoom presets use the physical Control key on
        // macOS. The Cmd+Ctrl family above is retained for the optional
        // Clip-Effects preset mode exposed by the command catalogue.
        Key::Num1 | Key::Num2 | Key::Num3 | Key::Num4 | Key::Num5 if mac && m.ctrl && !m.command && !m.alt && !m.shift => {
            let _ = app.run("view.zoom_preset", json!({"preset": digit(key)}));
            true
        }
        Key::ArrowUp | Key::ArrowDown if arrow_vertical_key(app, key, m, mac, false) => true,
        Key::ArrowLeft | Key::ArrowRight if piano_roll_has_pointer(app) => true,
        // Pro Tools auditioning: Alt plays by pre-roll, Cmd/Ctrl by post-roll,
        // and both together through the selected edge.
        Key::ArrowLeft | Key::ArrowRight if m.alt && !m.command && !m.ctrl && !m.shift => {
            app.audition_selection_edge(key == Key::ArrowRight, true, false);
            true
        }
        Key::ArrowLeft | Key::ArrowRight if mods_match(Modifiers::COMMAND, m, mac) && !m.alt && !m.shift => {
            app.audition_selection_edge(key == Key::ArrowRight, false, true);
            true
        }
        Key::ArrowLeft | Key::ArrowRight if mods_match(Modifiers::COMMAND | Modifiers::ALT, m, mac) && !m.shift => {
            app.audition_selection_edge(key == Key::ArrowRight, true, true);
            true
        }
        // Extend Edit Down is Control+Shift+;, which macOS sends as Control+:.
        Key::Semicolon | Key::Colon if mac && m.ctrl && m.shift && !m.alt && !m.command => {
            let _ = app.run("edit.extend_selection_down", json!({}));
            true
        }
        // With an edit selection (a selected clip makes one), Left/Right centre the Edit window on its start/end.
        // Over the piano roll the arrows move its notes instead.
        Key::ArrowLeft | Key::ArrowRight if plain && app.ui.window == MainWindow::Edit && !piano_roll_has_pointer(app) => {
            centre_on_selection(app, key == Key::ArrowRight)
        }
        // Keep Pro Tools' B=Separate action available in the Edit window even when the optional
        // Commands Keyboard Focus (a-z) toggle is off.
        Key::B if plain && app.ui.window == MainWindow::Edit => {
            let _ = app.run("edit.separate", json!({}));
            true
        }
        // Commands Keyboard Focus: single-key editing (Edit window only).
        k if !m.command && !m.alt && !m.ctrl && app.ui.window == MainWindow::Edit && commands_focus(app, k, m.shift) => true,
        _ => match zoom_key(key, m, mac) {
            Some((id, params)) => {
                let _ = app.run(id, params);
                true
            }
            None => false,
        },
    }
}

/// Select the previous/next alternate playlist on the selected playlist tracks.
fn select_adjacent_playlist(app: &mut SoundApp, next: bool) {
    let targets: Vec<(u64, usize)> = {
        let s = app.engine.session();
        s.tracks
            .iter()
            .filter(|t| s.edit.selected_tracks.contains(&t.id) && t.kind.has_playlist() && t.playlists.len() > 1)
            .filter_map(|t| {
                let last = t.playlists.len().saturating_sub(1);
                let index = if next { t.active_playlist.saturating_add(1).min(last) } else { t.active_playlist.saturating_sub(1) };
                (index != t.active_playlist).then_some((t.id.0, index))
            })
            .collect()
    };
    for (track, index) in targets {
        let _ = app.run("track.playlist_select", json!({"track": track, "index": index}));
    }
}

/// Cycle through the ordinary Track View choices exposed by SoundCraft. Plugin automation
/// remains a valid current view but is not invented as a new choice when the shortcut cycles.
fn cycle_track_views(app: &mut SoundApp, next: bool, all_tracks: bool) {
    let targets: Vec<(u64, String)> = {
        let s = app.engine.session();
        s.tracks.iter().filter(|t| all_tracks || s.edit.selected_tracks.contains(&t.id)).map(|t| (t.id.0, t.view.clone())).collect()
    };
    for (id, current) in targets {
        let Some(track) = app.engine.session().track(soundcraft_model::TrackId(id)) else { continue };
        let mut views: Vec<&str> = if track.kind.is_midi() {
            vec!["notes", "regions", "blocks", "volume", "pan", "mute"]
        } else if track.kind.has_playlist() {
            vec!["waveform", "blocks", "clip_gain", "playlists", "volume", "pan", "mute"]
        } else {
            vec!["volume", "pan", "mute"]
        };
        if !views.contains(&current.as_str()) {
            views.insert(0, current.as_str());
        }
        let index = views.iter().position(|view| *view == current).unwrap_or(0);
        let target = if next { views[(index + 1) % views.len()] } else { views[(index + views.len() - 1) % views.len()] };
        let _ = app.run("track.view", json!({"track": id, "view": target}));
    }
}

/// Toggle every folder that contains at least one selected track, including nested parents.
fn toggle_selection_folders(app: &mut SoundApp) {
    let targets: Vec<u64> = {
        let s = app.engine.session();
        let selected = &s.edit.selected_tracks;
        s.tracks
            .iter()
            .filter(|candidate| candidate.is_folder() && selected.iter().any(|track| track_is_in_folder(s, *track, candidate.id)))
            .map(|track| track.id.0)
            .collect()
    };
    for track in targets {
        let _ = app.run("track.folder_toggle", json!({"track": track}));
    }
}

fn track_is_in_folder(s: &soundcraft_model::Session, track: soundcraft_model::TrackId, folder: soundcraft_model::TrackId) -> bool {
    let mut current = s.track(track).and_then(|t| t.folder);
    for _ in 0..64 {
        match current {
            Some(parent) if parent == folder => return true,
            Some(parent) => current = s.track(parent).and_then(|t| t.folder),
            None => return false,
        }
    }
    false
}

fn midi_record_enabled(app: &SoundApp) -> bool {
    app.engine.session().tracks.iter().any(|t| t.kind.is_midi() && t.mixer.record_arm)
}

/// Move the armed MIDI/Instrument record-enable state to the adjacent MIDI-capable track.
fn move_midi_record_enable(app: &mut SoundApp, next: bool) {
    let (current, midi_tracks) = {
        let s = app.engine.session();
        (
            s.tracks.iter().position(|t| t.kind.is_midi() && t.mixer.record_arm),
            s.tracks.iter().enumerate().filter(|(_, t)| t.kind.is_midi()).map(|(i, _)| i).collect::<Vec<_>>(),
        )
    };
    let Some(current) = current else { return };
    let Some(slot) = midi_tracks.iter().position(|index| *index == current) else { return };
    let target_slot = if next { slot.saturating_add(1).min(midi_tracks.len().saturating_sub(1)) } else { slot.saturating_sub(1) };
    let Some(&target) = midi_tracks.get(target_slot) else { return };
    if target == current {
        return;
    }
    let s = app.engine.session_mut();
    s.tracks[current].mixer.record_arm = false;
    s.tracks[target].mixer.record_arm = true;
    s.edit.selected_tracks = vec![s.tracks[target].id];
}

/// The zoom keys [`fixed`] handles, shared with [`repeating_command`]: T / R zoom the timeline in / out
/// (Commands Focus style) and the registry's "Cmd+Alt+[ / ]", which `parse` can't read, steps the waveform zoom.
fn zoom_key(key: Key, m: Modifiers, mac: bool) -> Option<(&'static str, serde_json::Value)> {
    let plain = !m.command && !m.alt && !m.ctrl && !m.shift;
    match key {
        Key::R | Key::T if plain => Some((if key == Key::T { "view.zoom_in" } else { "view.zoom_out" }, json!({}))),
        Key::OpenBracket | Key::CloseBracket if mods_match(Modifiers::COMMAND | Modifiers::ALT, m, mac) => {
            Some(("view.waveform_zoom", json!({"factor": if key == Key::CloseBracket { 2.0 } else { 0.5 }})))
        }
        _ => None,
    }
}

/// F1–F4 choose Shuffle, Slip, Spot and Grid; F4 in Grid switches between Absolute and
/// Relative unless Edit/Tool Mode Keyboard Lock is on. Holding F4 with F1–F3, in either order, adds Snap to Grid.
fn edit_mode_key(app: &mut SoundApp, pressed: Key) {
    let ctx = app.docking_context.clone();
    let held = |k: Key| ctx.as_ref().is_some_and(|c| c.input(|i| i.key_down(k)));
    let (key, snap) = match [Key::F1, Key::F2, Key::F3].into_iter().find(|k| *k != pressed && held(*k)) {
        Some(k) if pressed == Key::F4 => (k, true),
        _ => (pressed, pressed != Key::F4 && held(Key::F4)),
    };
    let ed = &app.engine.session().edit;
    let keep_grid = ed.edit_mode.is_grid() && ed.flag("options.edit_tool_mode_keyboard_lock");
    // F4 pressed first in an F4+F1–F3 chord switched the Grid mode on its own; put that back.
    let flipped = egui::Id::unique("edit_mode_key_grid_before_f4");
    let before =
        (ed.edit_mode.is_grid() && !keep_grid).then(|| if ed.flag(soundcraft_engine::edit::RELATIVE_GRID) { "relative_grid" } else { "grid" });
    let restore = match &ctx {
        Some(c) if pressed == Key::F4 => {
            c.data_mut(|d| d.insert_temp(flipped, before));
            None
        }
        Some(c) if snap => c.data_mut(|d| d.remove_temp::<Option<&'static str>>(flipped)).flatten(),
        _ => None,
    };
    let mode = match key {
        Key::F1 => "shuffle",
        Key::F2 => "slip",
        Key::F3 => "spot",
        _ if keep_grid => return,
        _ => grid_mode(app),
    };
    if let Some(grid) = restore {
        let _ = app.run("edit.mode", json!({"mode": grid}));
    }
    let _ = app.run("edit.mode", json!({"mode": mode, "snap_to_grid": snap}));
}

/// F5–F10 choose the Edit tools; F7 with F6 or F8 held, in either order, chooses the Smart Tool.
fn tool_key(app: &SoundApp, pressed: Key) -> &'static str {
    let ctx = app.docking_context.as_ref();
    let held = |k: Key| ctx.is_some_and(|c| c.input(|i| i.key_down(k)));
    match pressed {
        Key::F6 | Key::F8 if held(Key::F7) => "smart",
        Key::F7 if held(Key::F6) || held(Key::F8) => "smart",
        Key::F5 => "zoom",
        Key::F6 => "trim",
        Key::F7 => "selector",
        Key::F8 => "grabber",
        Key::F9 => "scrubber",
        _ => "pencil",
    }
}

/// What choosing Grid picks: in Grid the other Grid mode, from another mode the one used last.
pub(crate) fn grid_mode(app: &SoundApp) -> &'static str {
    use soundcraft_model::EditMode;
    let ed = &app.engine.session().edit;
    match ed.edit_mode {
        EditMode::Grid => "relative_grid",
        EditMode::GridRelative => "grid",
        _ if ed.flag(soundcraft_engine::edit::RELATIVE_GRID) => "relative_grid",
        _ => "grid",
    }
}

/// ` steps through the Edit modes in F-key order, past a locked Shuffle.
fn cycle_edit_mode(app: &mut SoundApp) {
    use soundcraft_model::EditMode;
    let ed = &app.engine.session().edit;
    let mode = match ed.edit_mode {
        EditMode::Shuffle => "slip",
        EditMode::Slip => "spot",
        EditMode::Spot => grid_mode(app),
        _ if ed.flag(soundcraft_engine::edit::SHUFFLE_LOCK) => "slip",
        _ => "shuffle",
    };
    let _ = app.run("edit.mode", json!({"mode": mode}));
}

/// Single-key commands. Returns true when `key` was handled.
fn commands_focus(app: &mut SoundApp, key: Key, shift: bool) -> bool {
    let id = match key {
        Key::Z if shift => "edit.redo",
        Key::P if shift => "edit.extend_selection_up",
        Key::Semicolon | Key::Colon if shift => "edit.extend_selection_down",
        _ if shift => return false,
        Key::A => "edit.trim_start_to_insertion",
        Key::S => "edit.trim_end_to_insertion",
        Key::D => "edit.fade_to_start",
        Key::G => "edit.fade_to_end",
        Key::F => {
            let last = &app.ui.last_fades;
            let mut params = json!({
                "shape": last.shape,
                "out_shape": last.out_shape,
                "curvature": last.curvature,
                "out_curvature": last.out_curvature,
                "placement": last.placement,
            });
            let s = app.engine.session();
            let r = s.edit.selection;
            let whole_or_empty = r.is_empty()
                || s.edit
                    .selected_tracks
                    .iter()
                    .any(|tid| s.track(*tid).is_some_and(|tr| tr.clips().iter().any(|c| r.start <= c.start && r.end >= c.end())));
            if whole_or_empty {
                params["length"] = json!(last.length_samples.max(1));
            }
            let _ = app.run("edit.fades_create", params);
            return true;
        }
        Key::Num6 | Key::Num7 | Key::Num8 | Key::Num9 => {
            play_edit_boundary(app, key);
            return true;
        }
        Key::Q => {
            locate_selection_edge(app, false);
            return true;
        }
        Key::W => {
            locate_selection_edge(app, true);
            return true;
        }
        Key::Y | Key::U | Key::I | Key::H | Key::J | Key::K => {
            move_selected_clip_anchor(app, key);
            return true;
        }
        Key::Backslash => {
            let _ = app.run("edit.nudge", json!({"direction": -1}));
            return true;
        }
        Key::Comma | Key::Period | Key::M | Key::Slash => {
            let direction = if matches!(key, Key::Period | Key::Slash) { 1 } else { -1 };
            let _ = app.run("edit.nudge", json!({"direction": direction, "next": matches!(key, Key::M | Key::Slash)}));
            return true;
        }
        Key::Num0 => "edit.timeline_to_selection",
        Key::O => "edit.selection_to_timeline",
        Key::OpenBracket => "transport.play_selection",
        Key::CloseBracket => "edit.play_timeline",
        Key::B => "edit.separate",
        Key::X => "edit.cut",
        Key::C => "edit.copy",
        Key::V => "edit.paste",
        Key::Z => "edit.undo",
        Key::N => "options.insertion_follows_playback",
        Key::Num1 | Key::Num2 | Key::Num3 | Key::Num4 | Key::Num5 => {
            let _ = app.run("view.zoom_preset", json!({"preset": digit(key)}));
            return true;
        }
        Key::P => {
            move_selection_track(app, -1);
            return true;
        }
        Key::Semicolon => {
            move_selection_track(app, 1);
            return true;
        }
        Key::L | Key::Quote => {
            tab_clip(app, key == Key::L);
            return true;
        }
        Key::E => {
            crate::edit_window::zoom_toggle(app);
            return true;
        }
        _ => return false,
    };
    let _ = app.run(id, json!({}));
    true
}

/// The `-` Commands Keyboard Focus shortcut toggles the selected track display:
/// audio waveform/volume and MIDI notes/regions (the SoundCraft equivalent of clips).
fn toggle_playlist_view(app: &mut SoundApp) {
    let s = app.engine.session();
    let targets: Vec<(u64, &'static str)> = s
        .tracks
        .iter()
        .filter(|t| s.edit.selected_tracks.contains(&t.id) && t.kind.has_playlist())
        .map(|t| {
            let view = if t.kind.is_midi() {
                if t.view == "notes" { "regions" } else { "notes" }
            } else if t.view == "waveform" {
                "volume"
            } else {
                "waveform"
            };
            (t.id.0, view)
        })
        .collect();
    for (track, view) in targets {
        let _ = app.run("track.view", json!({"track": track, "view": view}));
    }
}

/// Display the timeline selection edge in the main counter without moving the edit
/// insertion or destroying a range selection.
fn locate_selection_edge(app: &mut SoundApp, end: bool) {
    let at = {
        let s = app.engine.session();
        if end { s.edit.selection.end } else { s.edit.selection.start }
    };
    app.counter_display = Some(at);
}

/// Commands Focus clip placement shortcuts. `edit.move_clips` interprets `to` as the
/// target start of the first selected clip; compensate for sync point/length as needed.
fn move_selected_clip_anchor(app: &mut SoundApp, key: Key) {
    let at = app.position();
    let target = {
        let s = app.engine.session();
        let Some(id) = s.edit.selected_clips.first() else { return };
        let Some((_, clip)) = s.find_clip(*id) else { return };
        match key {
            Key::Y => 0,
            Key::H => at,
            Key::U | Key::J => at.saturating_sub(clip.sync_point),
            Key::I | Key::K => at.saturating_sub(clip.length),
            _ => return,
        }
    };
    let _ = app.run("edit.move_clips", json!({"to": target}));
}

/// Commands Focus playback audition family: 6/8 play to an edit boundary;
/// 7/9 play from one. A bounded audition uses the current position as its other edge.
fn play_edit_boundary(app: &mut SoundApp, key: Key) {
    let (sel, current) = {
        let s = app.engine.session();
        (s.edit.selection, app.position())
    };
    match key {
        Key::Num6 => {
            let from = current.min(sel.start);
            app.play_from_to(from, Some(sel.start.max(from + 1)));
        }
        Key::Num7 => app.play_from_to(sel.start, None),
        Key::Num8 => {
            let from = current.min(sel.end);
            app.play_from_to(from, Some(sel.end.max(from + 1)));
        }
        Key::Num9 => app.play_from_to(sel.end, None),
        _ => {}
    }
}

/// Move the edit selection to the track above/below (P / ;).
fn move_selection_track(app: &mut SoundApp, dir: i64) {
    let s = app.engine.session();
    let visible: Vec<u64> = s.tracks.iter().filter(|t| !t.hidden).map(|t| t.id.0).collect();
    let Some(cur) = s.edit.selected_tracks.first().map(|t| t.0) else { return };
    let Some(i) = visible.iter().position(|t| *t == cur) else { return };
    let j = (i as i64 + dir).clamp(0, visible.len() as i64 - 1) as usize;
    if let Some(t) = visible.get(j) {
        let sel = s.edit.selection;
        let _ = app.run("edit.select", json!({"tracks": [t], "start": sel.start, "end": sel.end, "exact": true}));
        app.edit_layout.ensure_visible = Some(soundcraft_model::TrackId(*t));
    }
}

/// Tab to the previous/next clip boundary on the selected tracks (L / ').
fn tab_clip(app: &mut SoundApp, back: bool) {
    let s = app.engine.session();
    let at = s.edit.selection.start;
    let mut edges: Vec<i64> =
        s.tracks.iter().filter(|t| s.edit.selected_tracks.contains(&t.id)).flat_map(|t| t.clips().iter().flat_map(|c| [c.start, c.end()])).collect();
    edges.sort_unstable();
    let next = if back { edges.iter().rev().find(|e| **e < at).copied() } else { edges.iter().find(|e| **e > at).copied() };
    if let Some(n) = next {
        let _ = app.run("transport.locate", json!({"at": n}));
    }
}

/// Scroll the Edit window so the edit selection's start (or `end`) is in its middle.
fn centre_on_selection(app: &mut SoundApp, end: bool) -> bool {
    let s = app.engine.session();
    let sel = s.edit.selection;
    let [x0, _, x1, _] = app.edit_layout.timeline;
    let half = f64::from((x1 - x0).max(0.0)) / 2.0 * s.edit.zoom.samples_per_px.max(0.01);
    let at = if end { sel.end } else { sel.start };
    let _ = app.run("view.scroll", json!({"to": at.saturating_sub(soundcraft_time::to_samples(half)).max(0)}));
    true
}

/// Whether the pointer is over the MIDI editor, whose piano roll moves the selected notes with the arrow keys.
fn piano_roll_has_pointer(app: &SoundApp) -> bool {
    app.ui.show_midi_editor
        && app.docking_context.as_ref().is_some_and(|c| {
            let body = c.data(|d| d.get_temp::<egui::Rect>(egui::Id::unique("soundcraft-midi-body")));
            c.pointer_hover_pos().zip(body).is_some_and(|(p, r)| r.contains(p))
        })
}

fn digit(key: Key) -> u8 {
    key.name().parse().unwrap_or(0)
}

/// Shortcut text for display. The registry stores macOS-style strings ("Cmd+N"); off macOS the Cmd
/// modifier is the Ctrl key. Mac-only Control chords remain distinct from primary Cmd chords.
pub fn shortcut_label(s: &str, mac: bool) -> String {
    let has = |m: &str| s.split('+').any(|p| p == m);
    if mac || (!has("Cmd") && !has("Ctrl")) || PC_CTRL_CHORDS.contains(&s) {
        return s.to_string();
    }
    if has("Ctrl") {
        return String::new();
    }
    s.split('+').map(|p| if p == "Cmd" { "Ctrl" } else { p }).collect::<Vec<_>>().join("+")
}

/// The label shown for a shortcut: the key names are translated, so "Space" can read as the
/// local name of that key.
pub fn display_shortcut(s: &str, mac: bool) -> String {
    shortcut_label(s, mac)
        .split('+')
        .map(|part| {
            let key = format!("key:{part}");
            let translated = crate::localization::text(&key);
            if translated == key { part.to_owned() } else { translated.to_owned() }
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// Mac Control chords that `fixed` also maps to Ctrl off macOS.
const PC_CTRL_CHORDS: [&str; 4] = ["Ctrl+Up", "Ctrl+Down", "Ctrl+Shift+Up", "Ctrl+Shift+Down"];

#[cfg(test)]
mod label_tests {
    use super::shortcut_label;

    #[test]
    fn cmd_becomes_ctrl_off_mac() {
        assert_eq!(shortcut_label("Cmd+N", false), "Ctrl+N");
        assert_eq!(shortcut_label("Cmd+Shift+W", false), "Ctrl+Shift+W");
        assert_eq!(shortcut_label("Cmd+Alt+B", false), "Ctrl+Alt+B");
        assert_eq!(shortcut_label("Cmd+,", false), "Ctrl+,");
        assert_eq!(shortcut_label("Shift+R", false), "Shift+R");
        assert_eq!(shortcut_label("Cmd+Ctrl+S", false), "");
        assert_eq!(shortcut_label("", false), "");
        assert_eq!(shortcut_label("Ctrl+Up", false), "Ctrl+Up");
        assert_eq!(shortcut_label("Ctrl+Shift+Down", false), "Ctrl+Shift+Down");
        assert_eq!(shortcut_label("Ctrl+Shift+P", false), "");
        assert_eq!(shortcut_label("Ctrl+Alt+L", false), "");
    }

    #[test]
    fn unchanged_on_mac() {
        for s in ["Cmd+N", "Cmd+Shift+W", "Cmd+Alt+B", "Shift+R", "Ctrl+Shift+S"] {
            assert_eq!(shortcut_label(s, true), s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{command_for, mods_match, parse, search_chord};
    use egui::{Key, Modifiers};

    /// Ctrl held on Windows or Linux, as egui reports it.
    const PC_CTRL: Modifiers = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
    /// Cmd held on macOS.
    const MAC_CMD: Modifiers = Modifiers { mac_cmd: true, command: true, ..Modifiers::NONE };

    fn want(s: &str) -> Modifiers {
        parse(s).map(|(m, _)| m).unwrap()
    }

    #[test]
    fn ctrl_is_cmd_off_macos() {
        assert!(mods_match(want("Cmd+S"), PC_CTRL, false));
        assert!(mods_match(want("Cmd+Shift+N"), Modifiers { shift: true, ..PC_CTRL }, false));
        assert!(mods_match(want("Cmd+X"), PC_CTRL, false));
        assert!(!mods_match(want("Cmd+Ctrl+X"), PC_CTRL, false));
        assert!(!mods_match(want("Cmd+S"), Modifiers::NONE, false));
        assert!(!search_chord(PC_CTRL, false));
    }

    #[test]
    fn cmd_and_ctrl_stay_apart_on_macos() {
        assert!(mods_match(want("Cmd+S"), MAC_CMD, true));
        assert!(!mods_match(want("Cmd+S"), Modifiers::CTRL, true));
        assert!(mods_match(want("Cmd+Ctrl+X"), Modifiers { ctrl: true, ..MAC_CMD }, true));
        assert!(!mods_match(want("Cmd+X"), Modifiers { ctrl: true, ..MAC_CMD }, true), "Cmd+Ctrl+X is not Cut");
        assert!(!search_chord(MAC_CMD, true));
        assert!(search_chord(Modifiers { ctrl: true, shift: true, ..Modifiers::NONE }, true));
    }

    #[test]
    fn shift_cmd_k_prompts_for_a_folder_to_export_clips() {
        assert_eq!(command_for(Key::K, Modifiers { shift: true, ..MAC_CMD }, true), Some("file.export_clips"));
        assert_eq!(command_for(Key::K, Modifiers { shift: true, ..PC_CTRL }, false), Some("file.export_clips"));
        assert!(crate::dialogs::takes_path("file.export_clips"));
    }

    fn app_with_selection() -> crate::SoundApp {
        let mut app = crate::SoundApp::new(soundcraft_engine::demo::demo_engine(), None, crate::Services::default());
        app.ui.window = crate::MainWindow::Edit;
        app.edit_layout.timeline = [0.0, 0.0, 100.0, 100.0];
        app.run("view.zoom_set", serde_json::json!({"samples_per_px": 10.0})).unwrap();
        app.run("edit.select", serde_json::json!({"start": 2000, "end": 4000})).unwrap();
        app
    }

    #[test]
    fn plain_arrows_centre_selection_but_modified_arrows_do_not() {
        for mac in [false, true] {
            for (key, expected) in [(Key::ArrowLeft, 1500), (Key::ArrowRight, 3500)] {
                let mut app = app_with_selection();
                assert!(super::fixed_more(&mut app, key, Modifiers::NONE, mac));
                assert_eq!(app.engine.session().edit.zoom.scroll, expected);
                for modifiers in [Modifiers::SHIFT, Modifiers::ALT, Modifiers::CTRL, Modifiers::COMMAND, PC_CTRL, MAC_CMD] {
                    app.run("view.scroll", serde_json::json!({"to": 123})).unwrap();
                    assert!(!super::fixed_more(&mut app, key, modifiers, mac));
                    assert_eq!(app.engine.session().edit.zoom.scroll, 123, "{key:?} {modifiers:?}");
                }
            }
        }
    }

    #[test]
    fn plain_vertical_arrows_move_insertion_to_selection_edges() {
        for (key, expected) in [(Key::ArrowDown, 2000), (Key::ArrowUp, 4000)] {
            let mut app = app_with_selection();
            assert!(super::fixed_more(&mut app, key, Modifiers::NONE, false));
            assert_eq!(app.engine.session().edit.selection, soundcraft_time::Range::point(expected));
        }
    }

    #[test]
    fn vertical_arrows_set_selection_edges_at_the_playback_position() {
        let mut app = app_with_selection();
        app.engine.transport.playing = true;
        app.engine.transport.position = 3000;
        assert!(super::fixed_more(&mut app, Key::ArrowDown, Modifiers::NONE, false));
        assert_eq!(app.engine.session().edit.selection, soundcraft_time::Range::new(3000, 4000));

        app.run("edit.select", serde_json::json!({"start": 2000, "end": 4000})).unwrap();
        app.engine.transport.position = 3000;
        assert!(super::fixed_more(&mut app, Key::ArrowUp, Modifiers::NONE, false));
        assert_eq!(app.engine.session().edit.selection, soundcraft_time::Range::new(2000, 3000));
    }

    #[test]
    fn b_separates_in_the_edit_window_without_commands_focus() {
        let mut app = app_with_selection();
        assert!(super::fixed_more(&mut app, Key::B, Modifiers::NONE, false));
        assert!(app.engine.session().edit.selected_clips.is_empty());
    }

    #[test]
    fn selection_arrows_do_not_scroll_the_mix_window() {
        for key in [Key::ArrowLeft, Key::ArrowRight] {
            let mut app = app_with_selection();
            app.ui.window = crate::MainWindow::Mix;
            assert!(!super::fixed_more(&mut app, key, Modifiers::NONE, false));
            assert_eq!(app.engine.session().edit.zoom.scroll, 0);
            app.ui.window = crate::MainWindow::Edit;
            app.run("edit.select", serde_json::json!({"start": 2000, "end": 2000})).unwrap();
            assert!(super::fixed_more(&mut app, key, Modifiers::NONE, false));
            assert_eq!(app.engine.session().edit.zoom.scroll, 1500);
        }
    }

    #[test]
    fn selection_arrows_leave_the_piano_roll_in_control_under_its_pointer() {
        let ctx = egui::Context::default();
        let mut app = app_with_selection();
        app.ui.show_midi_editor = true;
        app.docking_context = Some(ctx.clone());
        let body = egui::Rect::from_min_max(egui::pos2(10.0, 10.0), egui::pos2(100.0, 100.0));
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("soundcraft-midi-body"), body));
        for (pointer, handled) in [(body.center(), false), (egui::pos2(200.0, 200.0), true)] {
            let mut output = ctx.run_ui(egui::RawInput { events: vec![egui::Event::PointerMoved(pointer)], ..Default::default() }, |_| {
                for key in [Key::ArrowLeft, Key::ArrowRight] {
                    app.run("view.scroll", serde_json::json!({"to": 0})).unwrap();
                    assert_eq!(super::fixed_more(&mut app, key, Modifiers::NONE, false), handled);
                    assert_eq!(app.engine.session().edit.zoom.scroll > 0, handled);
                }
            });
            output.textures_delta.clear();
        }
    }

    #[test]
    fn holding_arrow_down_repeats_continuously() {
        let mut app = app_with_selection();
        let ctrl = Modifiers { ctrl: true, ..Default::default() };
        let t = app.engine.session().tracks[0].id;
        let h0 = app.engine.session().track(t).unwrap().height;
        assert!(super::repeating_fixed(&mut app, Key::ArrowDown, ctrl, false));
        let h1 = app.engine.session().track(t).unwrap().height;
        assert!(super::repeating_fixed(&mut app, Key::ArrowDown, ctrl, false));
        let h2 = app.engine.session().track(t).unwrap().height;
        assert!(h1 != h0 && h2 != h1 && h2 != h0, "expected repeated height decrease: {h0:?} -> {h1:?} -> {h2:?}");
    }
}
