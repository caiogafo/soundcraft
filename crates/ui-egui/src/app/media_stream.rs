use crate::SoundApp;
use soundcraft_model::{SourceAudio, SourceId};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct StreamState {
    pending: Option<(SourceId, Receiver<Result<Arc<SourceAudio>, String>>)>,
    failed: HashSet<SourceId>,
    last_revision: u64,
}

fn slot(ctx: &egui::Context) -> Arc<Mutex<StreamState>> {
    let id = egui::Id::unique("media_disk_stream_state");
    ctx.data_mut(|d| {
        d.get_temp::<Arc<Mutex<StreamState>>>(id).unwrap_or_else(|| {
            let s = Arc::new(Mutex::new(StreamState::default()));
            d.insert_temp(id, s.clone());
            s
        })
    })
}

pub(super) fn step(app: &mut SoundApp, ctx: &egui::Context) {
    if cfg!(test) || cfg!(target_arch = "wasm32") {
        return;
    }
    let state_arc = slot(ctx);
    let Ok(mut state) = state_arc.lock() else { return };

    if app.engine.revision < state.last_revision {
        state.failed.clear();
    }
    state.last_revision = app.engine.revision;

    if let Some((id, rx)) = state.pending.take() {
        match rx.try_recv() {
            Ok(Ok(audio)) => {
                app.engine.session_mut().pool.insert(id, audio);
                app.engine.revision = app.engine.revision.saturating_add(1);
                ctx.request_repaint();
            }
            Ok(Err(_)) | Err(TryRecvError::Disconnected) => {
                state.failed.insert(id);
            }
            Err(TryRecvError::Empty) => {
                state.pending = Some((id, rx));
            }
        }
    }

    if state.pending.is_none() {
        let pos = app.position();
        let links = app
            .engine
            .path
            .as_deref()
            .map(PathBuf::from)
            .or_else(|| app.engine.session().folder.as_ref().map(|d| d.join("session.scraft")))
            .unwrap_or_else(|| PathBuf::from("session.scraft"));
        if let Some((id, path, rate)) = soundcraft_engine::io::next_streaming_candidate(app.engine.session(), &links, pos, &state.failed) {
            drop(state);
            soundcraft_engine::io::trim_distant_sources(&mut app.engine, pos);
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx_clone = ctx.clone();
            std::thread::spawn(move || {
                let res = soundcraft_engine::io::decode_streaming_file(&path, rate);
                let _ = tx.send(res);
                ctx_clone.request_repaint();
            });
            if let Ok(mut st) = state_arc.lock() {
                st.pending = Some((id, rx));
            }
        }
    }
}
