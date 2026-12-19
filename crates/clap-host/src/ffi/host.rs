use super::gui::on_main_thread;
use super::{
    AtomicBool, AtomicU32, AtomicU64, CLAP_EXT_AUDIO_PORTS, CLAP_EXT_GUI, CLAP_EXT_LATENCY, CLAP_EXT_LOG, CLAP_EXT_NOTE_PORTS, CLAP_EXT_PARAMS,
    CLAP_EXT_POSIX_FD_SUPPORT, CLAP_EXT_STATE, CLAP_EXT_TAIL, CLAP_EXT_THREAD_CHECK, CLAP_EXT_TIMER_SUPPORT, CLAP_LOG_ERROR, CLAP_LOG_FATAL,
    CLAP_LOG_WARNING, CLAP_NOTE_DIALECT_CLAP, CLAP_NOTE_DIALECT_MIDI, CStr, Duration, EDIT_CAP, Instant, Mutex, Ordering, PoisonError, c_char,
    c_void, clap_host, clap_host_audio_ports, clap_host_gui, clap_host_latency, clap_host_log, clap_host_note_ports, clap_host_params,
    clap_host_posix_fd_support, clap_host_state, clap_host_tail, clap_host_thread_check, clap_host_timer_support, clap_id, clap_log_severity,
    clap_note_dialect, clap_param_clear_flags, clap_param_rescan_flags, clap_posix_fd_flags, is_audio_thread, read_cstr,
};

const MAX_TIMERS: usize = 64;
const MAX_FDS: usize = 64;

/// A periodic timer registered via `clap.timer-support`.
pub(super) struct TimerEntry {
    pub id: clap_id,
    pub period: Duration,
    pub next: Instant,
}

/// A POSIX file descriptor watched via `clap.posix-fd-support`.
pub(super) struct FdEntry {
    pub fd: i32,
    pub flags: clap_posix_fd_flags,
}

// ---- host side -----------------------------------------------------------------------------

/// Flags the plugin raises through the host callbacks (any thread).
pub(crate) struct HostState {
    pub restart: AtomicBool,
    pub process: AtomicBool,
    pub callback: AtomicBool,
    pub latency_changed: AtomicBool,
    pub tail_changed: AtomicBool,
    pub params_rescan: AtomicBool,
    pub params_flush: AtomicBool,
    /// `clap_host_state.mark_dirty`.
    pub dirty: AtomicBool,
    /// `clap_host_gui` requests, serviced by the editor's `idle` on the main thread.
    pub gui_closed: AtomicBool,
    pub gui_destroyed: AtomicBool,
    pub gui_show: AtomicBool,
    pub gui_hide: AtomicBool,
    /// A size an embedded editor asked for (`width << 32 | height`; 0 = none pending).
    pub gui_resize: AtomicU64,
    /// Parameter changes the plugin reported (output events: typically edits in its GUI),
    /// waiting for the UI. Bounded by `EDIT_CAP`; the audio thread only `try_lock`s it.
    pub edits: Mutex<Vec<(u32, f64)>>,
    /// Registered `clap.timer-support` timers, driven from `GuiLink::idle`.
    pub(super) timers: Mutex<Vec<TimerEntry>>,
    pub(super) next_timer_id: AtomicU32,
    /// Registered `clap.posix-fd-support` file descriptors, polled from `GuiLink::idle`.
    pub(super) fds: Mutex<Vec<FdEntry>>,
}

impl Default for HostState {
    fn default() -> Self {
        HostState {
            restart: AtomicBool::new(false),
            process: AtomicBool::new(false),
            callback: AtomicBool::new(false),
            latency_changed: AtomicBool::new(false),
            tail_changed: AtomicBool::new(false),
            params_rescan: AtomicBool::new(false),
            params_flush: AtomicBool::new(false),
            dirty: AtomicBool::new(false),
            gui_closed: AtomicBool::new(false),
            gui_destroyed: AtomicBool::new(false),
            gui_show: AtomicBool::new(false),
            gui_hide: AtomicBool::new(false),
            gui_resize: AtomicU64::new(0),
            edits: Mutex::new(Vec::with_capacity(EDIT_CAP)),
            timers: Mutex::new(Vec::new()),
            next_timer_id: AtomicU32::new(1),
            fds: Mutex::new(Vec::new()),
        }
    }
}

/// SAFETY contract: `host` is null or one of our `clap_host` structs, whose `host_data` points
/// to the `HostState` owned by the same `Instance`.
unsafe fn state<'a>(host: *const clap_host) -> Option<&'a HostState> {
    if host.is_null() {
        return None;
    }
    // SAFETY: non-null host created by `Bundle::instantiate` (contract above).
    let data = unsafe { (*host).host_data } as *const HostState;
    // SAFETY: `host_data` points to the boxed `HostState`, alive as long as the instance.
    unsafe { data.as_ref() }
}

pub(super) unsafe extern "C" fn host_request_restart(host: *const clap_host) {
    // SAFETY: the plugin passes back the host pointer we gave it.
    if let Some(s) = unsafe { state(host) } {
        s.restart.store(true, Ordering::Relaxed);
    }
}

pub(super) unsafe extern "C" fn host_request_process(host: *const clap_host) {
    // SAFETY: the plugin passes back the host pointer we gave it.
    if let Some(s) = unsafe { state(host) } {
        s.process.store(true, Ordering::Relaxed);
    }
}

pub(super) unsafe extern "C" fn host_request_callback(host: *const clap_host) {
    // SAFETY: the plugin passes back the host pointer we gave it.
    if let Some(s) = unsafe { state(host) } {
        s.callback.store(true, Ordering::Relaxed);
    }
}

unsafe extern "C" fn host_log(_host: *const clap_host, severity: clap_log_severity, msg: *const c_char) {
    // SAFETY: CLAP passes a NUL-terminated message (or null, handled).
    let m = unsafe { read_cstr(msg) }.unwrap_or_default();
    match severity {
        CLAP_LOG_ERROR | CLAP_LOG_FATAL => log::error!("clap plugin: {m}"),
        CLAP_LOG_WARNING => log::warn!("clap plugin: {m}"),
        _ => log::debug!("clap plugin: {m}"),
    }
}

unsafe extern "C" fn host_params_rescan(host: *const clap_host, _flags: clap_param_rescan_flags) {
    // SAFETY: the plugin passes back the host pointer we gave it.
    if let Some(s) = unsafe { state(host) } {
        s.params_rescan.store(true, Ordering::Relaxed);
    }
}

unsafe extern "C" fn host_params_clear(_host: *const clap_host, _id: clap_id, _flags: clap_param_clear_flags) {}

unsafe extern "C" fn host_params_request_flush(host: *const clap_host) {
    // SAFETY: the plugin passes back the host pointer we gave it.
    if let Some(s) = unsafe { state(host) } {
        s.params_flush.store(true, Ordering::Relaxed);
        s.process.store(true, Ordering::Relaxed);
    }
}

unsafe extern "C" fn host_latency_changed(host: *const clap_host) {
    // SAFETY: the plugin passes back the host pointer we gave it.
    if let Some(s) = unsafe { state(host) } {
        s.latency_changed.store(true, Ordering::Relaxed);
    }
}

unsafe extern "C" fn host_tail_changed(host: *const clap_host) {
    // SAFETY: the plugin passes back the host pointer we gave it.
    if let Some(s) = unsafe { state(host) } {
        s.tail_changed.store(true, Ordering::Relaxed);
    }
}

unsafe extern "C" fn host_state_mark_dirty(host: *const clap_host) {
    // SAFETY: the plugin passes back the host pointer we gave it.
    if let Some(s) = unsafe { state(host) } {
        s.dirty.store(true, Ordering::Relaxed);
    }
}

unsafe extern "C" fn host_gui_resize_hints_changed(_host: *const clap_host) {}

unsafe extern "C" fn host_gui_request_resize(host: *const clap_host, width: u32, height: u32) -> bool {
    // Floating windows belong to the plugin, which resizes them itself; an embedded editor's host
    // window is resized by the editor's `idle` on the main thread.
    // SAFETY: the plugin passes back the host pointer we gave it.
    if let Some(s) = unsafe { state(host) }
        && width > 0
        && height > 0
    {
        s.gui_resize.store((u64::from(width) << 32) | u64::from(height), Ordering::Relaxed);
    }
    true
}

unsafe extern "C" fn host_gui_request_show(host: *const clap_host) -> bool {
    // SAFETY: the plugin passes back the host pointer we gave it.
    match unsafe { state(host) } {
        Some(s) => {
            s.gui_show.store(true, Ordering::Relaxed);
            true
        }
        None => false,
    }
}

unsafe extern "C" fn host_gui_request_hide(host: *const clap_host) -> bool {
    // SAFETY: the plugin passes back the host pointer we gave it.
    match unsafe { state(host) } {
        Some(s) => {
            s.gui_hide.store(true, Ordering::Relaxed);
            true
        }
        None => false,
    }
}

unsafe extern "C" fn host_gui_closed(host: *const clap_host, was_destroyed: bool) {
    // SAFETY: the plugin passes back the host pointer we gave it.
    if let Some(s) = unsafe { state(host) } {
        if was_destroyed {
            s.gui_destroyed.store(true, Ordering::Relaxed);
        }
        s.gui_closed.store(true, Ordering::Relaxed);
    }
}

unsafe extern "C" fn host_is_main_thread(_host: *const clap_host) -> bool {
    !is_audio_thread() && on_main_thread()
}

unsafe extern "C" fn host_is_audio_thread(_host: *const clap_host) -> bool {
    is_audio_thread()
}

unsafe extern "C" fn host_register_timer(host: *const clap_host, period_ms: u32, timer_id: *mut clap_id) -> bool {
    if timer_id.is_null() {
        return false;
    }
    // SAFETY: the plugin passes back the host pointer we gave it.
    let Some(s) = (unsafe { state(host) }) else { return false };
    let mut timers = s.timers.lock().unwrap_or_else(PoisonError::into_inner);
    if timers.len() >= MAX_TIMERS {
        return false;
    }
    let id = s.next_timer_id.fetch_add(1, Ordering::Relaxed);
    let period = Duration::from_millis(u64::from(period_ms.max(1)));
    timers.push(TimerEntry { id, period, next: Instant::now() + period });
    // SAFETY: `timer_id` is non-null (checked above) and writable per CLAP contract.
    unsafe { *timer_id = id };
    true
}

unsafe extern "C" fn host_unregister_timer(host: *const clap_host, timer_id: clap_id) -> bool {
    // SAFETY: the plugin passes back the host pointer we gave it.
    let Some(s) = (unsafe { state(host) }) else { return false };
    let mut timers = s.timers.lock().unwrap_or_else(PoisonError::into_inner);
    let before = timers.len();
    timers.retain(|t| t.id != timer_id);
    timers.len() < before
}

unsafe extern "C" fn host_register_fd(host: *const clap_host, fd: i32, flags: clap_posix_fd_flags) -> bool {
    if fd < 0 {
        return false;
    }
    // SAFETY: the plugin passes back the host pointer we gave it.
    let Some(s) = (unsafe { state(host) }) else { return false };
    let mut fds = s.fds.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(existing) = fds.iter_mut().find(|e| e.fd == fd) {
        existing.flags = flags;
        return true;
    }
    if fds.len() >= MAX_FDS {
        return false;
    }
    fds.push(FdEntry { fd, flags });
    true
}

unsafe extern "C" fn host_modify_fd(host: *const clap_host, fd: i32, flags: clap_posix_fd_flags) -> bool {
    // SAFETY: the plugin passes back the host pointer we gave it.
    let Some(s) = (unsafe { state(host) }) else { return false };
    let mut fds = s.fds.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(existing) = fds.iter_mut().find(|e| e.fd == fd) {
        existing.flags = flags;
        true
    } else {
        false
    }
}

unsafe extern "C" fn host_unregister_fd(host: *const clap_host, fd: i32) -> bool {
    // SAFETY: the plugin passes back the host pointer we gave it.
    let Some(s) = (unsafe { state(host) }) else { return false };
    let mut fds = s.fds.lock().unwrap_or_else(PoisonError::into_inner);
    let before = fds.len();
    fds.retain(|e| e.fd != fd);
    fds.len() < before
}

unsafe extern "C" fn host_audio_ports_is_rescan_supported(_host: *const clap_host, _flag: u32) -> bool {
    false
}

unsafe extern "C" fn host_audio_ports_rescan(host: *const clap_host, _flags: u32) {
    // SAFETY: the plugin passes back the host pointer we gave it.
    if let Some(s) = unsafe { state(host) } {
        s.restart.store(true, Ordering::Relaxed);
    }
}

unsafe extern "C" fn host_note_ports_supported_dialects(_host: *const clap_host) -> clap_note_dialect {
    CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI
}

unsafe extern "C" fn host_note_ports_rescan(_host: *const clap_host, _flags: u32) {}

static HOST_STATE: clap_host_state = clap_host_state { mark_dirty: Some(host_state_mark_dirty) };

static HOST_GUI: clap_host_gui = clap_host_gui {
    resize_hints_changed: Some(host_gui_resize_hints_changed),
    request_resize: Some(host_gui_request_resize),
    request_show: Some(host_gui_request_show),
    request_hide: Some(host_gui_request_hide),
    closed: Some(host_gui_closed),
};

static HOST_LOG: clap_host_log = clap_host_log { log: Some(host_log) };

static HOST_PARAMS: clap_host_params =
    clap_host_params { rescan: Some(host_params_rescan), clear: Some(host_params_clear), request_flush: Some(host_params_request_flush) };

static HOST_LATENCY: clap_host_latency = clap_host_latency { changed: Some(host_latency_changed) };

static HOST_TAIL: clap_host_tail = clap_host_tail { changed: Some(host_tail_changed) };

static HOST_THREAD_CHECK: clap_host_thread_check =
    clap_host_thread_check { is_main_thread: Some(host_is_main_thread), is_audio_thread: Some(host_is_audio_thread) };

static HOST_TIMER_SUPPORT: clap_host_timer_support =
    clap_host_timer_support { register_timer: Some(host_register_timer), unregister_timer: Some(host_unregister_timer) };

static HOST_POSIX_FD_SUPPORT: clap_host_posix_fd_support =
    clap_host_posix_fd_support { register_fd: Some(host_register_fd), modify_fd: Some(host_modify_fd), unregister_fd: Some(host_unregister_fd) };

static HOST_AUDIO_PORTS: clap_host_audio_ports =
    clap_host_audio_ports { is_rescan_flag_supported: Some(host_audio_ports_is_rescan_supported), rescan: Some(host_audio_ports_rescan) };

static HOST_NOTE_PORTS: clap_host_note_ports =
    clap_host_note_ports { supported_dialects: Some(host_note_ports_supported_dialects), rescan: Some(host_note_ports_rescan) };

pub(super) unsafe extern "C" fn host_get_extension(_host: *const clap_host, id: *const c_char) -> *const c_void {
    if id.is_null() {
        return std::ptr::null();
    }
    // SAFETY: extension ids are NUL-terminated strings (CLAP contract); non-null checked above.
    let id = unsafe { CStr::from_ptr(id) };
    if id == CLAP_EXT_LOG {
        (&HOST_LOG as *const clap_host_log).cast()
    } else if id == CLAP_EXT_PARAMS {
        (&HOST_PARAMS as *const clap_host_params).cast()
    } else if id == CLAP_EXT_LATENCY {
        (&HOST_LATENCY as *const clap_host_latency).cast()
    } else if id == CLAP_EXT_TAIL {
        (&HOST_TAIL as *const clap_host_tail).cast()
    } else if id == CLAP_EXT_STATE {
        (&HOST_STATE as *const clap_host_state).cast()
    } else if id == CLAP_EXT_GUI {
        (&HOST_GUI as *const clap_host_gui).cast()
    } else if id == CLAP_EXT_THREAD_CHECK {
        (&HOST_THREAD_CHECK as *const clap_host_thread_check).cast()
    } else if id == CLAP_EXT_TIMER_SUPPORT {
        (&HOST_TIMER_SUPPORT as *const clap_host_timer_support).cast()
    } else if cfg!(unix) && id == CLAP_EXT_POSIX_FD_SUPPORT {
        (&HOST_POSIX_FD_SUPPORT as *const clap_host_posix_fd_support).cast()
    } else if id == CLAP_EXT_AUDIO_PORTS {
        (&HOST_AUDIO_PORTS as *const clap_host_audio_ports).cast()
    } else if id == CLAP_EXT_NOTE_PORTS {
        (&HOST_NOTE_PORTS as *const clap_host_note_ports).cast()
    } else {
        std::ptr::null()
    }
}
