use super::{SoundApp, Value, bounce, menus};

impl SoundApp {
    /// Run a command; errors go to the status line. Returns the result.
    pub fn run(&mut self, id: &str, params: Value) -> Result<Value, String> {
        let _language = crate::localization::enter(self.ui.language);
        if matches!(id, "session.new" | "session.open" | "session.close" | "session.revert") && bounce::refuses_session_switch(self) {
            return Err(self.ui.status.clone());
        }
        if let Some(r) = menus::run_ui_command(self, id, &params) {
            return r;
        }
        if id.starts_with("session.save")
            || id.starts_with("file.bounce")
            || matches!(id, "track.save_preset" | "track.commit" | "track.freeze" | "track.duplicate" | "mix.insert_move")
        {
            // Third-party plugins keep state the session can't see: store it first.
            self.capture_plugin_states();
        }
        let replacing = matches!(id, "session.new" | "session.open" | "session.close" | "session.revert");
        match self.engine.execute(id, &params) {
            Ok(v) => {
                if replacing {
                    // Note indices and gestures belong to the old session's clips (#443).
                    self.document_replaced();
                }
                if id == "edit.extend_selection_up" {
                    let s = self.engine.session();
                    self.edit_layout.ensure_visible = s.tracks.iter().find(|t| !t.hidden && s.edit.selected_tracks.contains(&t.id)).map(|t| t.id);
                } else if id == "edit.extend_selection_down" {
                    let s = self.engine.session();
                    self.edit_layout.ensure_visible = s.tracks.iter().rfind(|t| !t.hidden && s.edit.selected_tracks.contains(&t.id)).map(|t| t.id);
                }
                if replacing || (id.starts_with("session.save") && !self.engine.is_dirty()) {
                    self.release_autosave(false);
                }
                if id == "app.quit" {
                    self.quit_requested = true;
                }
                if id == "options.scrolling" {
                    // Re-selecting a scrolling mode resumes the playhead follow.
                    self.edit_layout.follow_hold = false;
                }
                if id == "view.zoom_toggle_cancel" && v["canceled"] == true {
                    self.edit_layout.forget_zoom_back();
                }
                if id == "track.clear_clip_indicators" {
                    self.meters.values_mut().chain([&mut self.main_meter]).for_each(|m| m.clip = false);
                }
                if id == "file.import_video" {
                    if let Some(err) = v.get("video_error").and_then(Value::as_str) {
                        self.ui.status = crate::localization::error_text(err);
                    } else if v.get("video").is_some_and(|x| !x.is_null()) {
                        self.ui.show_video = true;
                    }
                }
                if id == "session.load_offline"
                    && let Some(first) = v.get("missing").and_then(Value::as_array).and_then(|a| a.first()).and_then(Value::as_str)
                {
                    self.ui.status = crate::localization::error_text(first);
                }
                Ok(v)
            }
            Err(e) => {
                self.ui.status = crate::localization::error_text(&e.to_string());
                log::warn!("{id}: {e}");
                Err(e.to_string())
            }
        }
    }
}
