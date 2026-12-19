use super::automation::{auto_value, automation_id, breakpoint_at, lane_range, on_automation_line, plugin_range, shown_automation};
use super::clips::fade_control_position;
use super::drag::{drag_snap, fade_curve_drag_value, fade_drag_range, spot_or_run};
use super::layout::{sample_at, x_of};
use super::{
    Align2, AutoParam, Clip, ClipContent, ClipId, Color32, Dialog, EditMode, Gesture, GridValue, NoteValue, Pos2, Range, Rect, Samples, Sense,
    Session, SoundApp, Spot, Stroke, StrokeKind, Tokens, Tool, Track, TrackId, Ui, json, ops, pos2, regular, vec2,
};
use crate::theme::rgb;

// ---- interaction -----------------------------------------------------------------------------

/// Apply snapping when the current edit mode or Snap to Grid option enables it.
pub(super) fn snap(s: &Session, at: Samples) -> Samples {
    let on = s.edit.edit_mode.is_grid() || s.edit.flag(ops::SNAP_TO_GRID);
    if on { s.snap_to_grid(at) } else { at }
}

pub(super) fn clip_at(track: &Track, at: Samples) -> Option<&Clip> {
    track.clips().iter().rev().find(|c| c.range().contains(at))
}

/// The unity-gain end of each existing fade, at the top of the clip body.
fn fade_handle_at(s: &Session, tl: Rect, lane: Rect, clip: &Clip, p: Pos2) -> Option<bool> {
    if clip.length <= 0 || clip.end() <= clip.start {
        return None;
    }
    let y = lane.min.y + 1.0;
    [(true, clip.fade_in), (false, clip.fade_out)]
        .into_iter()
        .filter(|(_, fade)| fade.len > 0)
        .filter_map(|(fade_in, fade)| {
            let len = fade.len.min(clip.length);
            let at = if fade_in { clip.start.saturating_add(len).min(clip.end()) } else { clip.end().saturating_sub(len).max(clip.start) };
            let head = pos2(x_of(s, tl, at), y);
            let delta = p - head;
            (lane.contains(head) && delta.x.abs() <= 8.0 && delta.y.abs() <= 8.0).then_some((fade_in, delta.length_sq()))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(fade_in, _)| fade_in)
}

pub(super) fn near_fade_midpoint(p: Pos2, midpoint: Pos2) -> bool {
    let delta = p - midpoint;
    delta.x.abs() <= 8.0 && delta.y.abs() <= 8.0
}

pub(super) fn fade_midpoint(s: &Session, tl: Rect, lane: Rect, clip: &Clip, fade_in: bool) -> Option<Pos2> {
    let fade = if fade_in { clip.fade_in } else { clip.fade_out };
    if fade.len <= 0 || clip.length <= 0 {
        return None;
    }
    let len = fade.len.min(clip.length);
    let (a, b) = if fade_in { (clip.start, clip.start.saturating_add(len)) } else { (clip.end().saturating_sub(len), clip.end()) };
    let (a, b) = (x_of(s, tl, a), x_of(s, tl, b));
    if b - a < 32.0 {
        return None;
    }
    let body = Rect::from_min_max(pos2(a, lane.min.y + 1.0), pos2(b, lane.max.y - 1.0));
    let p = fade_control_position(fade, a, b, body);
    lane.contains(p).then_some(p)
}

fn fade_curve_handle_at(s: &Session, tl: Rect, lane: Rect, clip: &Clip, p: Pos2) -> Option<bool> {
    [true, false].into_iter().find(|side| fade_midpoint(s, tl, lane, clip, *side).is_some_and(|midpoint| near_fade_midpoint(p, midpoint)))
}

/// Whether `p` is inside an existing fade box: returns `(fade_in, is_slide)` where:
/// - on the fade curve line itself (`|p.y - curve_y| <= 7`) or the lower vertical boundary line: `(fade_in, false)` (resize fade length),
/// - in the lower half of the clip (`p.y >= lane.center().y`) below the curve: `(fade_in, true)` (slide/move fade recovering audio),
/// - in the upper half of the clip away from the curve line & top handle: `None` (Pro Tools Smart Tool I-beam Selector inside the fade so `A`/`S` work on the fade!).
fn fade_region_at(s: &Session, tl: Rect, lane: Rect, clip: &Clip, p: Pos2) -> Option<(bool, bool)> {
    if clip.length <= 0 || p.y < lane.min.y || p.y > lane.max.y {
        return None;
    }
    let body_top = lane.min.y + 1.0;
    let body_bot = lane.max.y - 1.0;
    let body_h = (body_bot - body_top).max(1.0);
    for (fade_in, fade) in [(true, clip.fade_in), (false, clip.fade_out)] {
        if fade.len <= 0 {
            continue;
        }
        let len = fade.len.min(clip.length);
        let (a_s, b_s) = if fade_in { (clip.start, clip.start.saturating_add(len)) } else { (clip.end().saturating_sub(len), clip.end()) };
        let (a, b) = (x_of(s, tl, a_s), x_of(s, tl, b_s));
        if b <= a + 2.0 {
            continue;
        }
        let head_x = if fade_in { b } else { a };
        // Vertical fade boundary line (lower half so Smart Tool Selector stays intact near the top).
        if (p.x - head_x).abs() <= 5.0 && p.y >= lane.center().y {
            return Some((fade_in, false));
        }
        if p.x < a + 2.0 || p.x > b - 2.0 {
            continue;
        }
        let k = ((p.x - a) / (b - a)).clamp(0.0, 1.0);
        let gain = fade.gain(if fade_in { k } else { 1.0 - k });
        let curve_y = body_bot - body_h * gain;
        if (p.y - curve_y).abs() <= 7.0 {
            return Some((fade_in, false));
        }
        if p.y >= lane.center().y && p.y > curve_y {
            return Some((fade_in, true));
        }
    }
    None
}

pub const CLIP_FADER_TRAVEL: f32 = 200.0;

/// Bottom-left of an audio clip's visible part, when Clip Gain Info is on or the clip has gain and it fits.
pub fn clip_gain_icon(s: &Session, tl: Rect, lane: Rect, clip: &Clip) -> Option<Rect> {
    let x0 = x_of(s, tl, clip.start).max(lane.min.x);
    let x1 = x_of(s, tl, clip.end()).min(lane.max.x);
    let shown = matches!(clip.content, ClipContent::Audio { .. }) && (s.edit.flag("view.clip.gain_info") || clip.gain_db.abs() > 0.01);
    (shown && x1 - x0 >= 48.0 && lane.height() >= 30.0).then(|| Rect::from_min_size(pos2(x0 + 4.0, lane.max.y - 16.0), vec2(9.0, 13.0)))
}

/// Draw the read-only clip-gain fader tooltip at `pos`.
fn clip_gain_popup(ctx: &egui::Context, fader_bottom: Pos2, pos: f32) {
    let t = Tokens::current();
    let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("clip_gain_fader")));
    let track = Rect::from_min_max(pos2(fader_bottom.x - 2.0, fader_bottom.y - CLIP_FADER_TRAVEL), pos2(fader_bottom.x + 2.0, fader_bottom.y));
    let panel = Rect::from_min_max(pos2(track.min.x - 22.0, track.min.y - 26.0), pos2(track.max.x + 22.0, track.max.y + 8.0));
    p.rect(panel, 3.0, Color32::from_rgb(38, 38, 40), Stroke::new(1.0, Color32::from_rgb(10, 10, 10)), StrokeKind::Inside);
    p.rect_filled(track, 2.0, t.fader_track);
    let zero = track.max.y - CLIP_FADER_TRAVEL * crate::widgets::clip_gain_to_pos(0.0);
    p.line_segment([pos2(track.min.x - 8.0, zero), pos2(track.min.x - 2.0, zero)], Stroke::new(1.0, Color32::from_rgb(150, 150, 150)));
    let cap = Rect::from_center_size(pos2(track.center().x, track.max.y - CLIP_FADER_TRAVEL * pos), vec2(22.0, 9.0));
    p.rect(cap, 2.0, Color32::from_rgb(210, 210, 210), Stroke::new(1.0, Color32::from_rgb(20, 20, 20)), StrokeKind::Inside);
    let db = crate::widgets::clip_gain_from_pos(pos);
    p.text(pos2(panel.center().x, panel.min.y + 12.0), Align2::CENTER_CENTER, format!("{db:+.1}"), regular(10.5), t.counter_text);
}

/// What a lane interaction knows before it hit-tests: the lane, the session and the press point.
struct LaneInput<'a> {
    track: &'a Track,
    lane: Rect,
    tl: Rect,
    s: &'a Session,
    tool: Tool,
    origin: Pos2,
    at_origin: Samples,
    auto_view: Option<AutoParam>,
}

/// What is under the pointer: a breakpoint, automation line, fade handles and the clip body.
struct LaneHits<'a> {
    point_hit: Option<(AutoParam, Samples)>,
    line_hit: Option<AutoParam>,
    fade_handle: Option<(&'a Clip, bool)>,
    curve_handle: Option<(&'a Clip, bool)>,
    fade_region: Option<(&'a Clip, bool)>,
    fade_slide: Option<(&'a Clip, bool)>,
    hit: Option<Clip>,
}

/// Everything the lane's gesture, click and cursor handling reads.
struct LaneCtx<'a> {
    inp: LaneInput<'a>,
    hits: LaneHits<'a>,
    mods: egui::Modifiers,
    p: Pos2,
    at: Samples,
    eff: Tool,
    fade_corner: Option<bool>,
    selector_press: bool,
}

/// The lane's response, with its clip context menu and the drops it accepts.
fn lane_menu_and_drops(app: &mut SoundApp, ui: &mut Ui, track: &Track, lane: Rect, tl: Rect) -> egui::Response {
    let id = ui.scope_id().with(("lane", track.id.0));
    let resp = ui.interact(lane, id, Sense::click_and_drag());
    // The clip menu is attached before the early return below: once the menu is open the pointer
    // is over the popup, the lane has no hover position, and the rest of this function bails out.
    // The clip is remembered at the right-click so the menu keeps its target while it is used.
    let menu_clip_id = id.with("menu_clip");
    if resp.secondary_clicked() {
        let clip = resp.interact_pointer_pos().and_then(|p| {
            let s = app.engine.session();
            clip_at(track, sample_at(s, tl, p.x).max(0)).map(|c| c.id)
        });
        ui.ctx().data_mut(|d| d.insert_temp(menu_clip_id, clip));
    }
    // The clip may have been removed or moved since the right-click; only use it if it still exists.
    let menu_clip = ui.ctx().data(|d| d.get_temp::<Option<ClipId>>(menu_clip_id)).flatten().filter(|c| track.clips().iter().any(|x| x.id == *c));
    resp.context_menu(|ui| clip_context_menu(app, ui, menu_clip));
    // Audio files dropped from the Clip List.
    if let Some(src) = resp.dnd_release_payload::<crate::DragSource>()
        && let Some(p) = ui.ctx().pointer_latest_pos()
    {
        let s = app.engine.session();
        let at = drag_snap(s, sample_at(s, tl, p.x).max(0), ui.input(|i| i.modifiers.command));
        let spot = Spot::source(s, soundcraft_model::SourceId(src.0), track.id, at);
        spot_or_run(app, spot);
    }
    if resp.dnd_hover_payload::<crate::DragSource>().is_some() {
        ui.painter().rect_stroke(lane, 0.0, Stroke::new(2.0, Tokens::current().accent), StrokeKind::Inside);
    }
    // Audio files dropped from outside onto an instrument track load its sampler.
    if track.kind == soundcraft_model::TrackKind::Instrument {
        crate::sampler_window::drop_target(app, ui.ctx(), lane, track.id);
    }
    resp
}

/// Hit-test the press point against breakpoints, fade handles and clip bodies.
fn hit_test<'a>(inp: &LaneInput<'a>) -> LaneHits<'a> {
    let (track, lane, tl, s, tool, origin, at_origin) = (inp.track, inp.lane, inp.tl, inp.s, inp.tool, inp.origin, inp.at_origin);
    let auto_view = &inp.auto_view;
    let point_hit = if matches!(tool, Tool::Smart | Tool::Grabber | Tool::Pencil) {
        shown_automation(track).and_then(|param| breakpoint_at(s, tl, lane, track, &param, origin).map(|at| (param, at)))
    } else {
        None
    };
    let line_hit = if point_hit.is_none() && matches!(tool, Tool::Smart | Tool::Grabber | Tool::Trim) {
        shown_automation(track).filter(|param| on_automation_line(s, tl, lane, track, param, origin))
    } else {
        None
    };
    let body_hit = clip_at(track, at_origin);
    let edge_hit = if body_hit.is_none() && matches!(tool, Tool::Smart | Tool::Trim) {
        track.clips().iter().rev().find(|c| {
            let xs = x_of(s, tl, c.start);
            let xe = x_of(s, tl, c.end());
            (origin.x - xs).abs() < 6.0 || (origin.x - xe).abs() < 6.0
        })
    } else {
        None
    };
    // Check fade endpoints before clip bodies: a full-length fade can end exactly
    // at the next clip's start, where `clip_at` would otherwise choose that neighbour.
    let fade_handle = if matches!(tool, Tool::Smart | Tool::Grabber) && auto_view.is_none() {
        track
            .clips()
            .iter()
            .rev()
            .filter(|c| body_hit.is_none_or(|front| front.id == c.id || front.start == c.end()))
            .find_map(|c| fade_handle_at(s, tl, lane, c, origin).map(|side| (c, side)))
    } else {
        None
    };
    let curve_handle = if matches!(tool, Tool::Smart | Tool::Grabber) && auto_view.is_none() && fade_handle.is_none() {
        body_hit.and_then(|c| fade_curve_handle_at(s, tl, lane, c, origin).map(|side| (c, side)))
    } else {
        None
    };
    let (fade_region, fade_slide) =
        if matches!(tool, Tool::Smart | Tool::Grabber) && auto_view.is_none() && fade_handle.is_none() && curve_handle.is_none() {
            match body_hit.and_then(|c| fade_region_at(s, tl, lane, c, origin).map(|(side, slide)| (c, side, slide))) {
                Some((c, side, false)) => (Some((c, side)), None),
                Some((c, side, true)) => (None, Some((c, side))),
                None => (None, None),
            }
        } else {
            (None, None)
        };
    let hit = fade_handle.or(curve_handle).or(fade_region).or(fade_slide).map(|(c, _)| c).or(body_hit).or(edge_hit).cloned();
    LaneHits { point_hit, line_hit, fade_handle, curve_handle, fade_region, fade_slide, hit }
}

/// Which edge of `c` the press point is within a few points of: `Some(true)` the start, `Some(false)` the end.
fn near_edge(inp: &LaneInput<'_>, c: &Clip) -> Option<bool> {
    let xs = x_of(inp.s, inp.tl, c.start);
    let xe = x_of(inp.s, inp.tl, c.end());
    if (inp.origin.x - xs).abs() < 6.0 {
        Some(true)
    } else if (inp.origin.x - xe).abs() < 6.0 {
        Some(false)
    } else {
        None
    }
}

/// Effective tool under the Smart tool; on a breakpoint or automation line every tool that edits one grabs it.
fn effective_tool(inp: &LaneInput<'_>, hits: &LaneHits<'_>) -> Tool {
    let upper = inp.origin.y < inp.lane.center().y;
    match inp.tool {
        _ if hits.point_hit.is_some() || hits.line_hit.is_some() => Tool::Grabber,
        Tool::Smart => {
            if let Some(c) = &hits.hit {
                if near_edge(inp, c).is_some() {
                    Tool::Trim
                } else if upper {
                    Tool::Selector
                } else {
                    Tool::Grabber
                }
            } else {
                Tool::Selector
            }
        }
        other => other,
    }
}

/// The fade corner (`true` for the fade-in) the Smart tool (or Grabber on an existing fade handle) is pressing, if any.
fn fade_corner_at(inp: &LaneInput<'_>, hits: &LaneHits<'_>) -> Option<bool> {
    let (s, tl, lane, origin) = (inp.s, inp.tl, inp.lane, inp.origin);
    let (tool, point_hit, fade_handle, hit) = (inp.tool, &hits.point_hit, hits.fade_handle, &hits.hit);
    if point_hit.is_none()
        && let Some((_, side)) = fade_handle.or(hits.fade_region)
    {
        return Some(side);
    }
    if tool == Tool::Smart && point_hit.is_none() {
        hit.as_ref().and_then(|c| {
            let xs = x_of(s, tl, c.start);
            let xe = x_of(s, tl, c.end());
            let top = origin.y < lane.min.y + lane.height() * 0.28;
            if !top {
                None
            } else if (origin.x - xs) > 0.0 && (origin.x - xs) < 14.0 {
                Some(true)
            } else if (xe - origin.x) > 0.0 && (xe - origin.x) < 14.0 {
                Some(false)
            } else {
                None
            }
        })
    } else {
        None
    }
}

/// Start the gesture a press begins: a breakpoint, clip gain, a fade or the tool's own.
fn start_gesture(app: &mut SoundApp, ui: &mut Ui, c: &LaneCtx<'_>, resp: &egui::Response, gain_drag: Option<Clip>) {
    let LaneCtx { inp, hits, mods, p, at, eff, fade_corner, .. } = c;
    let (track, lane, s, origin, at_origin, auto_view) = (inp.track, inp.lane, inp.s, inp.origin, inp.at_origin, &inp.auto_view);
    let (point_hit, curve_handle, hit) = (&hits.point_hit, hits.curve_handle, &hits.hit);
    let (mods, p, at, eff, fade_corner) = (*mods, *p, *at, *eff, *fade_corner);
    if resp.drag_started()
        && let Some((param, at)) = &point_hit
    {
        let target_value = s.track(track.id).and_then(|t| t.lane(param)).and_then(|lane| {
            let i = lane.points.iter().position(|point| point.at == *at)?;
            let previous = i.checked_sub(1).and_then(|j| lane.points.get(j)).map(|point| point.value);
            let next = lane.points.get(i + 1).map(|point| point.value);
            if mods.alt && mods.shift {
                next
            } else if mods.alt && (mods.command || mods.ctrl) && !mods.shift {
                previous
            } else {
                None
            }
        });
        app.gesture = Some(Gesture::Breakpoint { track: track.id, param: param.clone(), at: *at, lock_time: mods.shift, target_value });
    } else if resp.drag_started()
        && let Some(param) = &hits.line_hit
    {
        let has_points = s.track(track.id).and_then(|t| t.lane(param)).is_some_and(|l| !l.points.is_empty());
        let in_selection = !s.edit.selection.is_empty()
            && s.edit.selected_tracks.contains(&track.id)
            && at_origin >= s.edit.selection.start
            && at_origin <= s.edit.selection.end;
        if in_selection {
            app.gesture = Some(Gesture::AutoLine { track: track.id, param: param.clone(), range: Some(s.edit.selection) });
        } else if !has_points {
            app.gesture = Some(Gesture::AutoLine { track: track.id, param: param.clone(), range: None });
        } else {
            let point_at = snap(s, at_origin);
            let value = automation_breakpoint_value(track, param, point_at, lane, p, mods);
            let _ = app.run("automation.set_point", json!({"track": track.id.0, "param": automation_id(param), "at": point_at, "value": value}));
            app.gesture =
                Some(Gesture::Breakpoint { track: track.id, param: param.clone(), at: point_at, lock_time: mods.shift, target_value: None });
        }
    } else if let Some(c) = gain_drag {
        // `clip.gain` refuses to run with nothing selected.
        if s.edit.selected_tracks.is_empty() && s.edit.selected_clips.is_empty() {
            let _ = app.engine.execute("edit.select", &json!({"clips": [c.id.0]}));
        }
        let pos = crate::widgets::clip_gain_to_pos(c.gain_db);
        let screen = ui.ctx().content_rect();
        let y = (origin.y + CLIP_FADER_TRAVEL * pos).max(screen.min.y + CLIP_FADER_TRAVEL + 30.0).min(screen.max.y - 10.0);
        let fader_bottom = pos2(origin.x.max(screen.min.x + 26.0), y);
        let fine = mods.command || mods.ctrl;
        app.gesture = Some(Gesture::ClipGain { clip: c.id, track: track.id, pos, anchor: (origin.y, pos), fine, fader_bottom });
    } else if resp.drag_started()
        && let Some((c, fade_in)) = curve_handle
    {
        let fade = if fade_in { c.fade_in } else { c.fade_out };
        let anchor = (origin.y, fade.gain(0.5));
        let height = (lane.height() - 2.0).max(1.0);
        app.ui.selected_fade = Some((c.id, fade_in));
        app.gesture = Some(Gesture::FadeCurve { clip: c.id, fade_in, curvature: fade_curve_drag_value(fade, anchor, height, p.y), anchor, height });
        ui.ctx().request_repaint();
    } else if resp.drag_started()
        && let Some((c, fade_in)) = hits.fade_slide
    {
        let orig_edge = if fade_in { c.start } else { c.end() };
        app.ui.selected_fade = Some((c.id, fade_in));
        app.gesture = Some(Gesture::MoveFade { clip: c.id, track: track.id, fade_in, grab_at: at_origin, orig_edge, to_edge: orig_edge });
        ui.ctx().request_repaint();
    } else if resp.drag_started()
        && let (Some(fade_in), Some(c)) = (fade_corner, hit.as_ref())
    {
        app.ui.selected_fade = Some((c.id, fade_in));
        app.gesture = fade_drag_range(c, fade_in, at).map(|range| Gesture::Fade {
            clip: c.id,
            track: track.id,
            fade_in,
            to: if fade_in { range.end } else { range.start },
        });
        ui.ctx().request_repaint();
    } else if resp.drag_started() {
        app.gesture = match eff {
            Tool::Selector | Tool::Smart => Some(Gesture::Select { track: track.id, anchor: snap(s, at_origin), tracks: vec![track.id] }),
            Tool::Grabber => hit.as_ref().map(|c| {
                let clips = if s.edit.selected_clips.contains(&c.id) { s.edit.selected_clips.clone() } else { vec![c.id] };
                Gesture::MoveClips { clips, grab_at: at_origin, delta: 0, from_track: track.id, to_track: track.id }
            }),
            Tool::Trim => hit.as_ref().map(|c| match near_edge(inp, c) {
                Some(false) => Gesture::TrimEnd { clip: c.id, track: track.id, to: c.end() },
                _ if at_origin - c.start < c.end() - at_origin => Gesture::TrimStart { clip: c.id, track: track.id, to: c.start },
                _ => Gesture::TrimEnd { clip: c.id, track: track.id, to: c.end() },
            }),
            Tool::Scrubber => Some(Gesture::Scrub { last: at }),
            Tool::Pencil if auto_view.is_none() && track.kind.is_midi() => {
                hit.is_none().then_some(Gesture::MidiClip { track: track.id, from: at_origin, to: at_origin })
            }
            Tool::Pencil => Some(Gesture::Pencil { track: track.id, points: Vec::new() }),
            Tool::Zoom => Some(Gesture::ZoomBox { start: origin.x }),
        };
    }
}

/// While a clip-gain gesture is dragged, the fader follows the pointer.
fn drag_clip_gain(app: &mut SoundApp, ui: &mut Ui, c: &LaneCtx<'_>, resp: &egui::Response) {
    let (track, s, mods, p) = (c.inp.track, c.inp.s, c.mods, c.p);
    if let Some(Gesture::ClipGain { clip, track: t, pos, anchor, fine, fader_bottom }) = &mut app.gesture
        && *t == track.id
        && resp.dragged()
    {
        // The fader follows the pointer from where it was pressed; ⌘ re-anchors for fine moves.
        if *fine != (mods.command || mods.ctrl) {
            *fine = !*fine;
            *anchor = (p.y, *pos);
        }
        let scale = if *fine { 0.1 } else { 1.0 };
        *pos = (anchor.1 + (anchor.0 - p.y) / CLIP_FADER_TRAVEL * scale).clamp(0.0, 1.0);
        let db = crate::widgets::clip_gain_from_pos(*pos);
        if s.find_clip(*clip).is_some_and(|(_, c)| (c.gain_db - db).abs() > 0.001) {
            let _ = app.engine.execute_merged("clip.gain", &json!({"clips": [clip.0], "db": db}), &format!("clip_gain:{}", clip.0));
        }
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
        clip_gain_popup(ui.ctx(), *fader_bottom, *pos);
    }
}

/// Click handling for the lane: breakpoints, clip selection, spot dialogs, zoom and pencil points.
fn lane_click(app: &mut SoundApp, ui: &mut Ui, c: &LaneCtx<'_>, resp: &egui::Response) {
    let (track, lane, s, auto_view) = (c.inp.track, c.inp.lane, c.inp.s, &c.inp.auto_view);
    let (point_hit, fade_handle, curve_handle, fade_region, fade_slide, hit) =
        (&c.hits.point_hit, c.hits.fade_handle, c.hits.curve_handle, c.hits.fade_region, c.hits.fade_slide, &c.hits.hit);
    let (mods, p, at, eff, selector_press) = (c.mods, c.p, c.at, c.eff, c.selector_press);
    if resp.clicked() && s.edit.keyboard_focus == "clips" {
        let _ = app.run("options.keyboard_focus", json!({"focus": "none"}));
    }
    if resp.double_clicked()
        && let Some((fc, side)) = curve_handle.or(fade_handle).or(fade_region).or(fade_slide)
    {
        app.ui.selected_fade = Some((fc.id, side));
        let _ = app.dialogs.open_for_command(&app.engine, "edit.fades_create");
        return;
    }
    if resp.clicked()
        && let Some((fc, side)) = curve_handle.or(fade_handle).or(fade_region).or(fade_slide)
    {
        app.ui.selected_fade = Some((fc.id, side));
        return;
    }
    if resp.clicked() {
        app.ui.selected_fade = None;
    }
    if resp.clicked()
        && let Some((param, at)) = &point_hit
    {
        // Alt-click deletes a breakpoint, as in Pro Tools.
        if mods.alt {
            let _ =
                app.run("automation.clear", json!({"track": track.id.0, "param": automation_id(param), "start": at, "end": at.saturating_add(1)}));
        }
    } else if resp.clicked() && curve_handle.is_none() {
        match eff {
            Tool::Grabber => {
                if let Some(param) = c.hits.line_hit.as_ref().or(auto_view.as_ref()) {
                    let value = automation_breakpoint_value(track, param, at, lane, p, mods);
                    let _ = app.run("automation.set_point", json!({"track": track.id.0, "param": automation_id(param), "at": at, "value": value}));
                } else if let Some(c) = &hit {
                    if (mods.ctrl || mods.command) && !mods.shift && !mods.alt {
                        let _ = app.run("edit.move_clips", json!({"clips": [c.id.0], "to": app.position()}));
                    } else {
                        let mut ids: Vec<u64> = if mods.shift { s.edit.selected_clips.iter().map(|x| x.0).collect() } else { Vec::new() };
                        if !ids.contains(&c.id.0) {
                            ids.push(c.id.0);
                        }
                        let _ = app.run("edit.select", json!({"clips": ids}));
                        if s.edit.edit_mode == EditMode::Spot {
                            match Spot::clips(s, vec![c.id], None, 0) {
                                Some(spot) => app.dialogs.set(Dialog::Spot(spot)),
                                None => app.dialogs.open = None,
                            }
                        }
                    }
                }
            }
            Tool::Trim if s.edit.edit_mode == EditMode::Spot && hit.is_some() => {
                if let Some(c) = &hit {
                    let start = at - c.start < c.end() - at;
                    match Spot::trim(s, c.id, start, if start { c.start } else { c.end() }) {
                        Some(spot) => app.dialogs.set(Dialog::Spot(spot)),
                        None => app.dialogs.open = None,
                    }
                }
            }
            Tool::Zoom => {
                let _ = app.run(if mods.alt { "view.zoom_out" } else { "view.zoom_in" }, json!({}));
            }
            Tool::Pencil => {
                if let Some(param) = &auto_view {
                    let (lo, hi, _) = param.range();
                    let (lo, hi) = if matches!(param, AutoParam::Volume | AutoParam::SendLevel(_)) {
                        (-60.0, 12.0)
                    } else if matches!(param, AutoParam::Plugin { .. }) {
                        plugin_range(track, param)
                    } else {
                        (lo, hi)
                    };
                    let k = ((lane.max.y - 4.0 - p.y) / (lane.height() - 8.0)).clamp(0.0, 1.0);
                    let _ = app.run(
                        "automation.set_point",
                        json!({"track": track.id.0, "param": automation_id(param), "at": at, "value": lo + (hi - lo) * k}),
                    );
                } else if track.kind.is_midi() {
                    match &hit {
                        Some(c) => {
                            let _ = app.run("edit.select", json!({"clips": [c.id.0]}));
                        }
                        None => new_midi_clip(app, s, track.id, at, at),
                    }
                }
            }
            _ if (mods.command || mods.ctrl) && auto_view.is_some() => {
                if let Some(param) = auto_view.as_ref() {
                    let value = automation_breakpoint_value(track, param, at, lane, p, mods);
                    let _ = app.run("automation.set_point", json!({"track": track.id.0, "param": automation_id(param), "at": at, "value": value}));
                }
            }
            _ if !selector_press => place_insertion(app, ui, s, track.id, at, mods.shift),
            _ => {}
        }
    }
    if resp.double_clicked()
        && curve_handle.is_none()
        && point_hit.is_none()
        && eff != Tool::Pencil
        && let Some(c) = &hit
    {
        let _ = app.run("edit.select", json!({"clips": [c.id.0]}));
        if let ClipContent::Audio { source, .. } = c.content
            && !app.engine.session().pool.contains(source)
        {
            let _ = app.run("session.load_offline", json!({"source": source.0}));
        }
        if eff == Tool::Grabber && matches!(c.content, ClipContent::Midi { .. }) {
            app.ui.show_midi_editor = true;
        }
        if eff == Tool::Grabber && matches!(c.content, ClipContent::Video { .. }) {
            app.ui.show_video = true;
        }
    }
}

/// Resolve the Pro Tools breakpoint-writing modifiers against the existing lane.
fn automation_breakpoint_value(track: &Track, param: &AutoParam, at: Samples, lane: Rect, p: Pos2, mods: egui::Modifiers) -> f32 {
    let neighbor = if mods.alt && mods.shift {
        track.lane(param).and_then(|l| l.points.iter().find(|point| point.at > at)).map(|point| point.value)
    } else if mods.alt && (mods.command || mods.ctrl) && !mods.shift {
        track.lane(param).and_then(|l| l.points.iter().rev().find(|point| point.at < at)).map(|point| point.value)
    } else {
        None
    };
    neighbor.unwrap_or_else(|| auto_value(lane, lane_range(track, param), p.y))
}

/// Handle one track lane: clip context menus, drag-and-drop sources, sampler drops, and the active tool's selection,
/// trim, fade, automation and clip editing.
pub(super) fn lane_interaction(app: &mut SoundApp, ui: &mut Ui, track: &Track, lane: Rect, tl: Rect) {
    let resp = lane_menu_and_drops(app, ui, track, lane, tl);
    let s = app.engine.session_arc();
    let tool = s.edit.tool;
    let mods = ui.input(|i| i.modifiers);
    let Some(p) = resp.interact_pointer_pos().or_else(|| resp.hover_pos()) else { return };
    let at = sample_at(&s, tl, p.x).max(0);
    let origin = if resp.drag_started() { ui.input(|i| i.pointer.press_origin()).unwrap_or(p) } else { p };
    let at_origin = sample_at(&s, tl, origin.x).max(0);
    let auto_view = AutoParam::parse(&track.view);
    let inp = LaneInput { track, lane, tl, s: &s, tool, origin, at_origin, auto_view };
    let hits = hit_test(&inp);
    let eff = effective_tool(&inp, &hits);
    if resp.hovered() {
        let icon = if hits.line_hit.is_some() {
            egui::CursorIcon::ResizeVertical
        } else {
            match eff {
                Tool::Trim => egui::CursorIcon::ResizeHorizontal,
                Tool::Grabber => egui::CursorIcon::Grab,
                Tool::Selector => egui::CursorIcon::Text,
                Tool::Zoom => egui::CursorIcon::ZoomIn,
                Tool::Pencil => egui::CursorIcon::Crosshair,
                _ => egui::CursorIcon::Default,
            }
        };
        ui.ctx().set_cursor_icon(icon);
        if eff == Tool::Trim && app.ui.trim_tce {
            let tp = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("tce_cursor_badge")));
            let br = Rect::from_min_size(p + vec2(10.0, -18.0), vec2(26.0, 13.0));
            tp.rect_filled(br, 3.0, Tokens::current().accent);
            tp.text(br.center(), egui::Align2::CENTER_CENTER, "TCE", crate::theme::bold(8.5), Color32::BLACK);
        }
    }
    let fade_corner = fade_corner_at(&inp, &hits);
    let curve_handle = hits.curve_handle;
    let fade_slide = hits.fade_slide;
    if fade_slide.is_some() && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    if fade_corner.is_some() && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeNwSe);
    }
    if curve_handle.is_some() && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    let gain_icon_at = |q: Pos2| {
        let c = clip_at(track, sample_at(&s, tl, q.x).max(0)).filter(|_| inp.auto_view.is_none())?;
        clip_gain_icon(&s, tl, lane, c).filter(|r| r.contains(q)).map(|_| c.clone())
    };
    let gain_line_shown = (s.edit.flag("view.clip.gain_line") || track.view == "clip_gain") && inp.auto_view.is_none() && lane.height() > 14.0;
    let cg_hit = if gain_line_shown && fade_corner.is_none() && curve_handle.is_none() && fade_slide.is_none() {
        clip_gain_line_hit(&s, track, tl, lane, p)
    } else {
        None
    };
    if resp.hovered() && (gain_icon_at(p).is_some() || cg_hit.is_some()) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    let cg_origin = if gain_line_shown && fade_corner.is_none() && curve_handle.is_none() && fade_slide.is_none() {
        clip_gain_line_hit(&s, track, tl, lane, origin)
    } else {
        None
    };
    let selector_press = eff == Tool::Selector
        && fade_corner.is_none()
        && curve_handle.is_none()
        && fade_slide.is_none()
        && gain_icon_at(origin).is_none()
        && cg_origin.is_none();
    if selector_press && resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) {
        place_insertion(app, ui, &s, track.id, at, mods.shift);
    }
    if let Some((cid, rel, db, existing)) = cg_origin
        && !resp.double_clicked()
        && s.find_clip(cid).is_some_and(|(_, c)| c.source().is_none_or(|src| s.pool.contains(src)))
    {
        if resp.drag_started() {
            if !existing {
                let _ = app.run("clip.gain_point", json!({"clip": cid.0, "rel": rel, "db": db}));
            }
            app.gesture = Some(Gesture::ClipGainPoint { clip: cid, track: track.id, rel, lock_time: mods.shift });
            return;
        }
        if resp.clicked() {
            if mods.alt && existing {
                let _ = app.run("clip.gain_point", json!({"clip": cid.0, "rel": rel, "remove": true}));
            } else if !existing {
                let _ = app.run("clip.gain_point", json!({"clip": cid.0, "rel": rel, "db": db}));
            }
            return;
        }
    }
    let gain_drag = if resp.drag_started() { gain_icon_at(origin) } else { None };
    let cx = LaneCtx { inp, hits, mods, p, at, eff, fade_corner, selector_press };
    start_gesture(app, ui, &cx, &resp, gain_drag);
    drag_clip_gain(app, ui, &cx, &resp);
    lane_click(app, ui, &cx, &resp);
}

fn place_insertion(app: &mut SoundApp, ui: &Ui, s: &Session, track: TrackId, at: Samples, extend: bool) {
    let at = snap(s, at);
    let sel = s.edit.selection;
    let params = if extend && s.edit.selected_tracks.contains(&track) {
        let r = if at < sel.start { Range::new(at, sel.end) } else { Range::new(sel.start, at) };
        json!({"start": r.start, "end": r.end})
    } else if extend && !s.edit.selected_tracks.is_empty() {
        let tracks: Vec<u64> = s.edit.selected_tracks.iter().chain([&track]).map(|t| t.0).collect();
        json!({"tracks": tracks, "start": sel.start.min(at), "end": sel.end.max(at)})
    } else {
        json!({"tracks": [track.0], "start": at})
    };
    let rev = app.engine.revision;
    let _ = app.run("edit.select", params);
    if app.engine.revision != rev {
        ui.ctx().request_discard("insertion point moved");
    }
}

/// Whole bars from `from` to `to` (at least one), inside the gap between clips where `from` is.
pub(super) fn midi_clip_span(s: &Session, track: TrackId, from: Samples, to: Samples) -> Option<Range> {
    let clips = s.track(track)?.clips();
    let bar = GridValue::Note { value: NoteValue::Bar, dotted: false, triplet: false };
    let start = bar.line_at_or_before(from.min(to), s.sample_rate, &s.tempo, s.frame_rate);
    let last = from.max(to);
    let mut end = bar.line_at_or_before(last, s.sample_rate, &s.tempo, s.frame_rate);
    if end < last || end <= start {
        end = bar.next_line(end, s.sample_rate, &s.tempo, s.frame_rate);
    }
    let prev = clips.iter().map(Clip::end).filter(|&e| e <= from).max().unwrap_or(start);
    let next = clips.iter().map(|c| c.start).filter(|&b| b > from).min().unwrap_or(end);
    let r = Range::new(start.max(prev), end.min(next));
    (!r.is_empty()).then_some(r)
}

pub(super) fn new_midi_clip(app: &mut SoundApp, s: &Session, track: TrackId, from: Samples, to: Samples) {
    if let Some(r) = midi_clip_span(s, track, from, to)
        && let Ok(v) = app.run("midi.new_clip", json!({"track": track.0, "start": r.start, "end": r.end}))
    {
        let _ = app.run("edit.select", json!({"clips": [v["clip"]]}));
    }
}

fn clip_gain_line_hit(s: &Session, track: &Track, tl: Rect, lane: Rect, q: Pos2) -> Option<(ClipId, Samples, f32, bool)> {
    let at_q = sample_at(s, tl, q.x).max(0);
    let c = clip_at(track, at_q).filter(|c| c.is_audio() && !c.edit_locked && c.length > 0)?;
    let (xs, xe) = (x_of(s, tl, c.start), x_of(s, tl, c.end()));
    if (q.x - xs).abs() < 6.0 || (q.x - xe).abs() < 6.0 {
        return None;
    }
    let body_min_y = lane.min.y + 1.0;
    let body_max_y = lane.max.y - 1.0;
    let h = (body_max_y - body_min_y - 6.0).max(1.0);
    let gy = |db: f32| body_max_y - 3.0 - ((db.clamp(-36.0, 36.0) + 36.0) / 72.0) * h;
    for &(o, db) in &c.gain_env {
        let px = x_of(s, tl, c.start + o);
        let py = gy(c.gain_db + db);
        if (q.x - px).hypot(q.y - py) <= 6.5 {
            return Some((c.id, o, c.gain_db + db, true));
        }
    }
    let rel = (at_q - c.start).clamp(0, c.length);
    let line_db = c.gain_db + clip_env_at(&c.gain_env, rel);
    let py = gy(line_db);
    let tol = if track.view == "clip_gain" { 10.0 } else { 4.5 };
    if (q.y - py).abs() <= tol {
        let frac = ((body_max_y - 3.0 - q.y) / h).clamp(0.0, 1.0);
        let target_db = if track.view == "clip_gain" { (-36.0 + frac * 72.0).clamp(-36.0, 36.0) } else { line_db };
        return Some((c.id, snap(s, at_q).saturating_sub(c.start).clamp(0, c.length), target_db, false));
    }
    None
}

fn clip_env_at(env: &[(Samples, f32)], rel: Samples) -> f32 {
    let Some(&(first_o, first_v)) = env.first() else { return 0.0 };
    if rel <= first_o {
        return first_v;
    }
    for w in env.windows(2) {
        let [(a_o, a_v), (b_o, b_v)] = [w[0], w[1]];
        if rel <= b_o {
            let span = (b_o - a_o).max(1) as f32;
            return a_v + (b_v - a_v) * ((rel - a_o) as f32 / span);
        }
    }
    env.last().map_or(0.0, |&(_, v)| v)
}

struct ClipMenuState {
    offline_sources: Vec<u64>,
    all_muted: bool,
    all_edit_locked: bool,
    all_time_locked: bool,
    has_clip_gain: bool,
    has_clip_fx: bool,
    all_fx_bypassed: bool,
    can_group: bool,
    any_grouped: bool,
    same_rating: Option<u8>,
    all_default_color: bool,
}

fn clip_menu_state(s: &Session, c: ClipId, in_selection: bool) -> ClipMenuState {
    let ed = &s.edit;
    let targets: Vec<&soundcraft_model::Clip> = if !in_selection {
        s.find_clip(c).map(|(_, cl)| cl).into_iter().collect()
    } else if !ed.selected_clips.is_empty() {
        ed.selected_clips.iter().filter_map(|id| s.find_clip(*id).map(|(_, cl)| cl)).collect()
    } else {
        s.tracks
            .iter()
            .filter(|t| ed.selected_tracks.contains(&t.id))
            .flat_map(|t| t.clips())
            .filter(|cl| cl.range().overlaps(&ed.selection))
            .collect()
    };
    let mut offline_sources = Vec::new();
    for src in targets.iter().filter_map(|cl| cl.source()) {
        if !s.pool.contains(src) && !offline_sources.contains(&src.0) {
            offline_sources.push(src.0);
        }
    }
    let non_empty = !targets.is_empty();
    let all_muted = non_empty && targets.iter().all(|cl| cl.muted);
    let all_edit_locked = non_empty && targets.iter().all(|cl| cl.edit_locked);
    let all_time_locked = non_empty && targets.iter().all(|cl| cl.time_locked);
    let has_clip_gain = targets.iter().any(|cl| cl.gain_db.abs() > 1e-6 || !cl.gain_env.is_empty());
    let has_clip_fx = targets.iter().any(|cl| {
        let prefix = format!("clip_fx.{}.", cl.id.0);
        s.edit.values.range(prefix.clone()..).next().is_some_and(|(k, _)| k.starts_with(&prefix))
    });
    let all_fx_bypassed = non_empty && targets.iter().all(|cl| s.edit.flag(&format!("clip_fx.bypass.{}", cl.id.0)));
    let same_rating = targets.first().map(|cl| cl.rating).filter(|&r| targets.iter().all(|cl| cl.rating == r));
    let all_default_color = non_empty && targets.iter().all(|cl| cl.color.is_none());
    ClipMenuState {
        offline_sources,
        all_muted,
        all_edit_locked,
        all_time_locked,
        has_clip_gain,
        has_clip_fx,
        all_fx_bypassed,
        can_group: targets.len() >= 2,
        any_grouped: targets.iter().any(|cl| cl.group.is_some()),
        same_rating,
        all_default_color,
    }
}

fn clip_context_menu(app: &mut SoundApp, ui: &mut Ui, clip: Option<ClipId>) {
    let Some(c) = clip else {
        if ui.button(crate::localization::text("Paste")).clicked() {
            let _ = app.run("edit.paste", json!({}));
        }
        return;
    };
    // A clip of the edit selection acts on the whole selection (the commands default to it); any other clip acts alone.
    let in_selection = clip_in_selection(app.engine.session(), c);
    let target = if in_selection { json!({}) } else { json!({"clips": [c.0]}) };
    let st = clip_menu_state(app.engine.session(), c, in_selection);
    if !st.offline_sources.is_empty() && ui.button(crate::localization::text("Load Audio (RAM)")).clicked() {
        for src in st.offline_sources {
            let _ = app.run("session.load_offline", json!({"source": src}));
        }
        ui.close();
        return;
    }
    let show_cg_line = app.engine.session().edit.flag("view.clip.gain_line");
    if ui.selectable_label(show_cg_line, crate::localization::text("Clip Gain Line")).clicked() {
        let _ = app.run("view.clip_gain_line", json!({}));
        ui.close();
    }
    let items: [(&str, &str, bool); 14] = [
        (if st.all_muted { "Unmute" } else { "Mute" }, "edit.mute_clips", true),
        (if st.all_edit_locked { "Edit Unlock" } else { "Edit Lock" }, "clip.edit_lock", true),
        (if st.all_time_locked { "Time Unlock" } else { "Time Lock" }, "clip.time_lock", true),
        ("Quantize to Grid", "clip.quantize_to_grid", true),
        ("Snap to Next", "edit.snap_next", true),
        ("Snap to Previous", "edit.snap_previous", true),
        ("Bypass Clip Gain", "clip.gain_bypass", st.has_clip_gain),
        ("Clear Clip Gain", "edit.clear_clip_gain", st.has_clip_gain),
        ("Render Clip Gain", "clip.gain_render", st.has_clip_gain),
        ("Clip Effects", "window.clip_effects", true),
        (
            if st.all_fx_bypassed { "Unbypass Clip Effects" } else { "Bypass Clip Effects" },
            "clip.effects_bypass",
            st.has_clip_fx || st.all_fx_bypassed,
        ),
        ("Render Clip Effects", "clip.effects_render", st.has_clip_fx),
        ("Bring to Front", "clip.bring_to_front", true),
        ("Send to Back", "clip.send_to_back", true),
    ];
    for (label, cmd, enabled) in items {
        let clicked = if cmd == "window.clip_effects" {
            ui.selectable_label(app.ui.show_clip_effects, crate::localization::text(label)).clicked()
        } else {
            ui.add_enabled(enabled, egui::Button::new(crate::localization::text(label))).clicked()
        };
        if clicked {
            let _ = app.run(cmd, target.clone());
            ui.close();
        }
    }
    ui.separator();
    clip_context_footer(app, ui, c, in_selection, &target, &st);
}

fn clip_context_footer(app: &mut SoundApp, ui: &mut Ui, c: ClipId, in_selection: bool, target: &serde_json::Value, st: &ClipMenuState) {
    if ui.button(crate::localization::text("Rename...")).clicked() {
        let name = app.engine.session().find_clip(c).map(|(_, x)| x.name.clone()).unwrap_or_default();
        app.dialogs.open_rename_clip(c, &name);
    }
    if ui.button(crate::localization::text("Spot to Edit Insertion")).clicked() {
        let placement = app.engine.session().find_clip(c).and_then(|(track, clip)| clip.source().map(|source| (track, source)));
        if let Some((track, source)) = placement {
            let at = app.engine.session().edit.selection.start.max(0);
            let _ = app.run("clip.place_source", json!({"source": source.0, "track": track.0, "at": at}));
        }
    }
    if ui.add_enabled(st.can_group, egui::Button::new(crate::localization::text("Group Clips"))).clicked() {
        let _ = app.run("clip.group", target.clone());
        ui.close();
    }
    if ui.add_enabled(st.any_grouped, egui::Button::new(crate::localization::text("Ungroup Clips"))).clicked() {
        let _ = app.run("clip.ungroup", target.clone());
        ui.close();
    }
    ui.menu_button(crate::localization::text("Rating"), |ui| {
        for rating in 0..=5u8 {
            let label = if rating == 0 { crate::localization::text("None").to_string() } else { rating.to_string() };
            if ui.selectable_label(st.same_rating == Some(rating), label).clicked() {
                let _ = app.run("clip.rating", json!({"rating": rating, "clips": [c.0]}));
                ui.close();
            }
        }
    });
    ui.menu_button(crate::localization::text("Clip Color"), |ui| {
        for color in soundcraft_model::TRACK_COLORS {
            let (rect, response) = ui.allocate_exact_size(vec2(120.0, 14.0), Sense::click());
            ui.painter().rect_filled(rect, 2.0, rgb(color));
            if response.clicked() {
                let _ = app.run("clip.color", json!({"clips": [c.0], "color": color}));
                ui.close();
            }
        }
        if ui.selectable_label(st.all_default_color, crate::localization::text("Use Track Color")).clicked() {
            let _ = app.run("clip.color", json!({"clips": [c.0], "color": null}));
            ui.close();
        }
    });
    if ui.button(crate::localization::text("Loop...")).clicked() {
        if !in_selection {
            let _ = app.run("edit.select", json!({"clips": [c.0]}));
        }
        let _ = app.dialogs.open_for_command(&app.engine, "clip.loop");
    }
    if ui.button(crate::localization::text("Fades...")).clicked() {
        if !in_selection {
            let _ = app.run("edit.select", json!({"clips": [c.0]}));
        }
        let _ = app.dialogs.open_for_command(&app.engine, "edit.fades_create");
    }
    if ui.button(crate::localization::text("Delete")).clicked() {
        let s = app.engine.session();
        let selected: Vec<u64> = s.edit.selected_clips.iter().map(|id| id.0).collect();
        let track: Vec<u64> = s.find_clip(c).map(|(t, _)| t.0).into_iter().collect();
        if !in_selection {
            let _ = app.run("edit.select", json!({"clips": [c.0]}));
            let _ = app.run("edit.clear", json!({}));
        } else if selected.is_empty() {
            let _ = app.run("edit.clear", json!({}));
        } else {
            // Selected clips go by id (an empty range), so clips between them that the span covers stay. The clicked
            // clip's track satisfies Clear's track check even when the track selection was emptied meanwhile.
            let _ = app.run("edit.clear", json!({"clips": selected, "tracks": track, "start": 0}));
        }
    }
}

/// Whether `c` is part of the edit selection: one of the selected clips or, when no clip is selected, a clip on a
/// selected track that the selected range overlaps. An insertion point selects nothing.
fn clip_in_selection(s: &Session, c: ClipId) -> bool {
    let ed = &s.edit;
    if !ed.selected_clips.is_empty() {
        return ed.selected_clips.contains(&c);
    }
    !ed.selection.is_empty() && s.find_clip(c).is_some_and(|(t, clip)| ed.selected_tracks.contains(&t) && clip.range().overlaps(&ed.selection))
}
