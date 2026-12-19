use super::instance::Instance;
use super::{
    Class, ComPtr, ComWrapper, IComponentTrait, IEditControllerTrait, IPlugFrameTrait, IPlugViewTrait, Mutex, Ordering, PoisonError, STATE_MAGIC,
    c_void, ok, read_c16, sb, sv, window,
};

// ---- editor (IPlugView) --------------------------------------------------------------------

#[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
mod linux_loop {
    use std::sync::{Mutex, PoisonError};
    use std::time::{Duration, Instant};
    use vst3::ComPtr;
    use vst3::Steinberg::Linux::{self as sl, IEventHandlerTrait, ITimerHandlerTrait};

    const MAX_FDS: usize = 64;
    const MAX_TIMERS: usize = 64;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }

    const POLLIN: i16 = 0x0001;
    const POLLERR: i16 = 0x0008;
    const POLLHUP: i16 = 0x0010;

    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: usize, timeout: i32) -> i32;
    }

    struct FdEntry {
        fd: sl::FileDescriptor,
        handler: ComPtr<sl::IEventHandler>,
    }

    struct TimerEntry {
        handler: ComPtr<sl::ITimerHandler>,
        interval: Duration,
        next_fire: Instant,
    }

    // SAFETY: only accessed under the mutex on the main thread while the editor is alive.
    unsafe impl Send for FdEntry {}
    unsafe impl Send for TimerEntry {}

    #[derive(Default)]
    pub(super) struct RunLoopState {
        fds: Mutex<Vec<FdEntry>>,
        timers: Mutex<Vec<TimerEntry>>,
    }

    impl RunLoopState {
        pub(super) fn register_fd(&self, handler: *mut sl::IEventHandler, fd: sl::FileDescriptor) -> bool {
            // SAFETY: plugin passes a borrowed `IEventHandler*`; retain our own COM ref while registered.
            let Some(h) = (unsafe { vst3::ComRef::from_raw(handler) }).map(|r| r.to_com_ptr()) else {
                return false;
            };
            let mut list = self.fds.lock().unwrap_or_else(PoisonError::into_inner);
            if list.len() >= MAX_FDS {
                return false;
            }
            list.retain(|e| e.fd != fd || e.handler.as_ptr() != handler);
            list.push(FdEntry { fd, handler: h });
            true
        }

        pub(super) fn unregister_fd(&self, handler: *mut sl::IEventHandler) -> bool {
            let mut list = self.fds.lock().unwrap_or_else(PoisonError::into_inner);
            let before = list.len();
            list.retain(|e| e.handler.as_ptr() != handler);
            list.len() < before
        }

        pub(super) fn register_timer(&self, handler: *mut sl::ITimerHandler, ms: sl::TimerInterval) -> bool {
            // SAFETY: plugin passes a borrowed `ITimerHandler*`; retain our own COM ref while registered.
            let Some(h) = (unsafe { vst3::ComRef::from_raw(handler) }).map(|r| r.to_com_ptr()) else {
                return false;
            };
            let mut list = self.timers.lock().unwrap_or_else(PoisonError::into_inner);
            if list.len() >= MAX_TIMERS {
                return false;
            }
            let interval = Duration::from_millis(ms.max(1));
            list.retain(|e| e.handler.as_ptr() != handler);
            list.push(TimerEntry { handler: h, interval, next_fire: Instant::now() + interval });
            true
        }

        pub(super) fn unregister_timer(&self, handler: *mut sl::ITimerHandler) -> bool {
            let mut list = self.timers.lock().unwrap_or_else(PoisonError::into_inner);
            let before = list.len();
            list.retain(|e| e.handler.as_ptr() != handler);
            list.len() < before
        }

        pub(super) fn pump(&self) {
            // Poll FDs non-blocking (timeout = 0) and collect ready handlers before invoking,
            // so callbacks may re-entrantly register/unregister without deadlocking.
            let ready_fds: Vec<(sl::FileDescriptor, ComPtr<sl::IEventHandler>)> = {
                let list = self.fds.lock().unwrap_or_else(PoisonError::into_inner);
                if list.is_empty() {
                    Vec::new()
                } else {
                    let mut pfds: Vec<PollFd> = list.iter().map(|e| PollFd { fd: e.fd, events: POLLIN, revents: 0 }).collect();
                    // SAFETY: `pfds` is a valid contiguous slice of `pfds.len()` PollFd entries.
                    let r = unsafe { poll(pfds.as_mut_ptr(), pfds.len(), 0) };
                    if r > 0 {
                        list.iter()
                            .zip(pfds.iter())
                            .filter(|(_, p)| p.revents & (POLLIN | POLLERR | POLLHUP) != 0)
                            .map(|(e, _)| (e.fd, e.handler.clone()))
                            .collect()
                    } else {
                        Vec::new()
                    }
                }
            };
            for (fd, h) in ready_fds {
                // SAFETY: retained `IEventHandler` invoked on main thread.
                unsafe { h.onFDIsSet(fd) };
            }

            let now = Instant::now();
            let ready_timers: Vec<ComPtr<sl::ITimerHandler>> = {
                let mut list = self.timers.lock().unwrap_or_else(PoisonError::into_inner);
                let mut due = Vec::new();
                for t in list.iter_mut() {
                    if now >= t.next_fire {
                        t.next_fire = now + t.interval;
                        due.push(t.handler.clone());
                    }
                }
                due
            };
            for h in ready_timers {
                // SAFETY: retained `ITimerHandler` invoked on main thread.
                unsafe { h.onTimer() };
            }
        }

        pub(super) fn clear(&self) {
            self.fds.lock().unwrap_or_else(PoisonError::into_inner).clear();
            self.timers.lock().unwrap_or_else(PoisonError::into_inner).clear();
        }
    }
}

/// The `IPlugFrame` handed to a plugin view: `resizeView` resizes our host window, and on Linux
/// also implements `Steinberg::Linux::IRunLoop` for plugin FD & timer event pumping.
pub(crate) struct PlugFrame {
    /// The host window, not owned; null when there is none.
    window: std::sync::atomic::AtomicPtr<c_void>,
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
    run_loop: linux_loop::RunLoopState,
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
impl Class for PlugFrame {
    type Interfaces = (sb::IPlugFrame, sb::Linux::IRunLoop);
}

#[cfg(not(all(unix, not(any(target_os = "macos", target_os = "android")))))]
impl Class for PlugFrame {
    type Interfaces = (sb::IPlugFrame,);
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
impl sb::Linux::IRunLoopTrait for PlugFrame {
    unsafe fn registerEventHandler(&self, handler: *mut sb::Linux::IEventHandler, fd: sb::Linux::FileDescriptor) -> sb::tresult {
        if self.run_loop.register_fd(handler, fd) { sb::kResultOk } else { sb::kResultFalse }
    }
    unsafe fn unregisterEventHandler(&self, handler: *mut sb::Linux::IEventHandler) -> sb::tresult {
        if self.run_loop.unregister_fd(handler) { sb::kResultOk } else { sb::kResultFalse }
    }
    unsafe fn registerTimer(&self, handler: *mut sb::Linux::ITimerHandler, milliseconds: sb::Linux::TimerInterval) -> sb::tresult {
        if self.run_loop.register_timer(handler, milliseconds) { sb::kResultOk } else { sb::kResultFalse }
    }
    unsafe fn unregisterTimer(&self, handler: *mut sb::Linux::ITimerHandler) -> sb::tresult {
        if self.run_loop.unregister_timer(handler) { sb::kResultOk } else { sb::kResultFalse }
    }
}

impl PlugFrame {
    fn new(window: *mut c_void) -> Self {
        PlugFrame {
            window: std::sync::atomic::AtomicPtr::new(window),
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
            run_loop: linux_loop::RunLoopState::default(),
        }
    }

    fn pump(&self) {
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
        self.run_loop.pump();
    }

    fn clear(&self) {
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
        self.run_loop.clear();
    }
}

impl IPlugFrameTrait for PlugFrame {
    unsafe fn resizeView(&self, view: *mut sb::IPlugView, new_size: *mut sb::ViewRect) -> sb::tresult {
        // SAFETY: in-pointer from the plugin (or null, handled).
        let Some(r) = (unsafe { new_size.as_mut() }) else { return sb::kInvalidArgument };
        let (w, h) = rect_size(r);
        window::resize(self.window.load(Ordering::Relaxed), w, h);
        // SAFETY: the plugin passes its own live view (or null, handled).
        if let Some(v) = unsafe { vst3::ComRef::from_raw(view) } {
            // SAFETY: valid view; `r` is the plugin's own writable rect.
            unsafe { v.onSize(r) };
        }
        sb::kResultOk
    }
}

/// Width and height of a view rect, clamped to a sane window size.
fn rect_size(r: &sb::ViewRect) -> (f64, f64) {
    let w = r.right.saturating_sub(r.left).clamp(1, 16_384);
    let h = r.bottom.saturating_sub(r.top).clamp(1, 16_384);
    (f64::from(w), f64::from(h))
}

#[derive(Default)]
pub(super) struct EditorInner {
    /// `None` once the instance is gone.
    pub(super) component: Option<ComPtr<sv::IComponent>>,
    /// `None` once the instance is gone, or without an edit controller.
    pub(super) controller: Option<ComPtr<sv::IEditController>>,
    pub(super) view: Option<ComPtr<sb::IPlugView>>,
    pub(super) frame: Option<ComWrapper<PlugFrame>>,
    pub(super) window: Option<window::HostWindow>,
}

/// The link between an instance and its editor and state handles. The instance may process on
/// the audio thread while the editor (the edit controller's `IPlugView`) is driven and the state
/// read from the main thread, which is VST3's own threading model (controller, views and
/// `getState` on the UI thread). All such calls happen under this lock, and the instance closes
/// the view and drops the component and controller references under the same lock before it
/// terminates, so a handle never calls into a dead plugin.
#[derive(Default)]
pub(crate) struct EditorLink {
    pub(super) inner: Mutex<EditorInner>,
}

impl EditorLink {
    fn lock(&self) -> std::sync::MutexGuard<'_, EditorInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn has_controller(&self) -> bool {
        self.lock().controller.is_some()
    }

    fn create_view(g: &EditorInner) -> Result<ComPtr<sb::IPlugView>, String> {
        let c = g.controller.as_ref().ok_or_else(|| "the plugin is gone".to_string())?;
        // SAFETY: valid controller; the name is a static NUL-terminated string.
        let raw = unsafe { c.createView(c"editor".as_ptr()) };
        // SAFETY: a non-null view comes with one reference owned by the caller.
        unsafe { ComPtr::from_raw(raw) }.ok_or_else(|| "this plugin has no editor".to_string())
    }

    /// Creates the view, checks it supports this platform's window type and reads its size,
    /// without attaching it anywhere. For diagnostics and tests.
    pub fn probe(&self) -> Result<(u32, u32), String> {
        let g = self.lock();
        let view = EditorLink::create_view(&g)?;
        let platform = window::PLATFORM_TYPE.ok_or_else(|| "plugin editors are not supported on this platform".to_string())?;
        // SAFETY: valid view; `platform` is a static NUL-terminated string.
        if unsafe { view.isPlatformTypeSupported(platform) } != sb::kResultTrue {
            return Err("the editor does not support this platform's windows".into());
        }
        let mut r = sb::ViewRect { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: valid view; `r` is writable.
        if !ok(unsafe { view.getSize(&mut r) }) {
            return Err("the editor reports no size".into());
        }
        let (w, h) = rect_size(&r);
        Ok((w as u32, h as u32))
    }

    /// Opens (or raises) the editor in a host window. Main thread only.
    pub fn open(&self, title: &str) -> Result<(), String> {
        if !window::on_main_thread() {
            return Err("plugin editors must be opened on the main thread".into());
        }
        let platform = window::PLATFORM_TYPE.ok_or_else(|| "VST3 editors are not hosted on this platform yet".to_string())?;
        let mut g = self.lock();
        if let Some(w) = &g.window {
            if w.is_visible() {
                w.raise();
                return Ok(());
            }
            // The user closed the window: start over.
            EditorLink::teardown(&mut g);
        }
        let view = EditorLink::create_view(&g)?;
        // SAFETY: valid view; `platform` is a static NUL-terminated string.
        if unsafe { view.isPlatformTypeSupported(platform) } != sb::kResultTrue {
            return Err("the editor does not support this platform's windows".into());
        }
        let mut r = sb::ViewRect { left: 0, top: 0, right: 400, bottom: 300 };
        // SAFETY: valid view; `r` is writable. On failure the default size stays.
        unsafe { view.getSize(&mut r) };
        let (w, h) = rect_size(&r);
        let win = window::HostWindow::new(title, w, h)?;
        let frame = ComWrapper::new(PlugFrame::new(win.raw()));
        if let Some(f) = frame.as_com_ref::<sb::IPlugFrame>() {
            // SAFETY: valid view; the frame outlives the view's attachment (kept in `g.frame`
            // and detached in `teardown`).
            unsafe { view.setFrame(f.as_ptr()) };
        }
        // SAFETY: valid view; the parent is the live content view of `win`, of the type named.
        if !ok(unsafe { view.attached(win.parent(), platform) }) {
            // SAFETY: valid view; detach our frame again.
            unsafe { view.setFrame(std::ptr::null_mut()) };
            win.close();
            return Err("the editor could not attach to its window".into());
        }
        win.raise();
        g.view = Some(view);
        g.frame = Some(frame);
        g.window = Some(win);
        Ok(())
    }

    fn teardown(g: &mut EditorInner) {
        if let Some(view) = g.view.take() {
            // SAFETY: valid, attached view; main thread (callers check). `removed` before the
            // window goes, and the frame is detached before it is released.
            unsafe {
                view.removed();
                view.setFrame(std::ptr::null_mut());
            }
        }
        if let Some(f) = g.frame.take() {
            f.clear();
        }
        if let Some(w) = g.window.take() {
            w.close();
        }
    }

    /// Hands a host-set value to the controller before a state save (`setParamNormalized`,
    /// under the lock like [`EditorLink::save_state`]). No-op once the instance is gone.
    pub fn sync_param(&self, id: u32, n: f64) {
        if !n.is_finite() {
            return;
        }
        let g = self.lock();
        if let Some(c) = &g.controller {
            // SAFETY: valid controller (the instance clears it under this lock before it terminates).
            unsafe { c.setParamNormalized(id, n.clamp(0.0, 1.0)) };
        }
    }

    /// The component state plus the controller state, in SoundCraft's container (see
    /// `STATE_MAGIC`). `None` when the component refuses `getState` or the instance is gone.
    pub fn save_state(&self) -> Option<Vec<u8>> {
        let g = self.lock();
        let component = g.component.as_ref()?;
        // SAFETY: valid component (the instance clears it under this lock before it terminates);
        // the stream lives in `read_state` for the whole call.
        let comp = Instance::read_state(|s| unsafe { component.getState(s) })?;
        let ctrl = match &g.controller {
            // SAFETY: valid controller; as above.
            Some(c) => Instance::read_state(|s| unsafe { c.getState(s) }).unwrap_or_default(),
            None => Vec::new(),
        };
        let mut out = Vec::with_capacity(12 + comp.len() + ctrl.len());
        out.extend_from_slice(STATE_MAGIC);
        out.extend_from_slice(&u32::try_from(comp.len()).ok()?.to_le_bytes());
        out.extend_from_slice(&comp);
        out.extend_from_slice(&u32::try_from(ctrl.len()).ok()?.to_le_bytes());
        out.extend_from_slice(&ctrl);
        Some(out)
    }

    /// Closes the editor. Main thread only (no-op elsewhere).
    pub fn close(&self) {
        if window::on_main_thread() {
            EditorLink::teardown(&mut self.lock());
        }
    }

    pub fn is_open(&self) -> bool {
        let g = self.lock();
        match &g.window {
            Some(w) if window::on_main_thread() => w.is_visible(),
            Some(_) => true,
            None => false,
        }
    }

    /// Main-thread housekeeping: pumps native window & Linux run-loop events and tears the view
    /// down when the user closed its window.
    pub fn idle(&self) {
        if !window::on_main_thread() {
            return;
        }
        let frame_to_pump = {
            let mut g = self.lock();
            if let Some(w) = g.window.as_mut() {
                w.pump();
            }
            if g.window.as_ref().is_some_and(|w| !w.is_visible()) {
                EditorLink::teardown(&mut g);
                None
            } else {
                g.frame.clone()
            }
        };
        if let Some(f) = frame_to_pump {
            f.pump();
        }
    }

    /// Normalized → plain through the controller (main thread).
    pub fn to_plain(&self, id: u32, n: f64) -> Option<f64> {
        let g = self.lock();
        let c = g.controller.as_ref()?;
        // SAFETY: valid controller.
        let v = unsafe { c.normalizedParamToPlain(id, n.clamp(0.0, 1.0)) };
        v.is_finite().then_some(v)
    }

    /// Plain → normalized through the controller (main thread).
    pub fn to_normalized(&self, id: u32, plain: f64) -> Option<f64> {
        let g = self.lock();
        let c = g.controller.as_ref()?;
        if !plain.is_finite() {
            return None;
        }
        // SAFETY: valid controller.
        let v = unsafe { c.plainParamToNormalized(id, plain) };
        v.is_finite().then(|| v.clamp(0.0, 1.0))
    }

    /// The plugin's own text for a normalized value (`getParamStringByValue`). Main thread only
    /// (`None` elsewhere, and once the instance is gone).
    pub fn value_text(&self, id: u32, n: f64) -> Option<String> {
        if !window::on_main_thread() || !n.is_finite() {
            return None;
        }
        let g = self.lock();
        let c = g.controller.as_ref()?;
        let mut s: sv::String128 = [0; 128];
        // SAFETY: valid controller (the instance clears it under this lock before it terminates),
        // main thread; `s` is a writable String128.
        ok(unsafe { c.getParamStringByValue(id, n.clamp(0.0, 1.0), &mut s) }).then(|| read_c16(&s)).filter(|t| !t.is_empty())
    }

    /// Shows a value change in the editor (`setParamNormalized`, main thread).
    pub fn set_normalized(&self, id: u32, n: f64) {
        if !window::on_main_thread() || !n.is_finite() {
            return;
        }
        let g = self.lock();
        if let Some(c) = &g.controller {
            // SAFETY: valid controller, main thread.
            unsafe { c.setParamNormalized(id, n.clamp(0.0, 1.0)) };
        }
    }

    /// Called by the instance before it terminates: closes the editor and cuts the handles off.
    /// Returns whether plugin objects had to be leaked.
    pub(super) fn kill(&self) -> bool {
        let mut g = self.lock();
        let mut leaked = false;
        if g.view.is_some() || g.window.is_some() {
            if window::on_main_thread() {
                EditorLink::teardown(&mut g);
            } else {
                // Window calls are main-thread only; leak the view and window rather than crash.
                log::warn!("vst3: editor still open while its plugin is destroyed off the main thread");
                if let Some(v) = g.view.take() {
                    std::mem::forget(v);
                    leaked = true;
                }
                // `HostWindow` has no destructor: dropping it leaks its retain on purpose.
                g.window = None;
                if let Some(f) = g.frame.take() {
                    std::mem::forget(f);
                }
            }
        }
        g.component = None;
        g.controller = None;
        leaked
    }
}
