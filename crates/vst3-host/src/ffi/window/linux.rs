//! Linux / BSD X11 host window for VST3 `IPlugView` (`kPlatformTypeX11EmbedWindowID`).
//!
//! Dynamically loads `libX11.so.6` via `libloading`, so SoundCraft has no compile-time X11 link
//! dependency and still opens native VST3 plugin GUIs on both X11 and Wayland (via XWayland).

use std::ffi::{CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::sync::OnceLock;

pub const PLATFORM_TYPE: Option<*const c_char> = Some(vst3::Steinberg::kPlatformTypeX11EmbedWindowID);

pub fn on_main_thread() -> bool {
    std::thread::current().name() == Some("main")
}

type Display = c_void;
type Window = c_ulong;
type Atom = c_ulong;
type Bool = c_int;

const CLIENT_MESSAGE: c_int = 33;
const STRUCTURE_NOTIFY_MASK: c_long = 1 << 17;

#[repr(C)]
#[derive(Clone, Copy)]
struct XClientMessageEvent {
    r#type: c_int,
    serial: c_ulong,
    send_event: Bool,
    display: *mut Display,
    window: Window,
    message_type: Atom,
    format: c_int,
    data: [c_long; 5],
}

#[repr(C)]
union XEvent {
    r#type: c_int,
    xclient: XClientMessageEvent,
    pad: [c_long; 24],
}

struct X11Api {
    _lib: libloading::Library,
    open_display: unsafe extern "C" fn(*const c_char) -> *mut Display,
    close_display: unsafe extern "C" fn(*mut Display) -> c_int,
    default_screen: unsafe extern "C" fn(*mut Display) -> c_int,
    root_window: unsafe extern "C" fn(*mut Display, c_int) -> Window,
    create_simple_window: unsafe extern "C" fn(*mut Display, Window, c_int, c_int, c_uint, c_uint, c_uint, c_ulong, c_ulong) -> Window,
    destroy_window: unsafe extern "C" fn(*mut Display, Window) -> c_int,
    store_name: unsafe extern "C" fn(*mut Display, Window, *const c_char) -> c_int,
    intern_atom: unsafe extern "C" fn(*mut Display, *const c_char, Bool) -> Atom,
    set_wm_protocols: unsafe extern "C" fn(*mut Display, Window, *mut Atom, c_int) -> c_int,
    select_input: unsafe extern "C" fn(*mut Display, Window, c_long) -> c_int,
    map_raised: unsafe extern "C" fn(*mut Display, Window) -> c_int,
    resize_window: unsafe extern "C" fn(*mut Display, Window, c_uint, c_uint) -> c_int,
    pending: unsafe extern "C" fn(*mut Display) -> c_int,
    next_event: unsafe extern "C" fn(*mut Display, *mut XEvent) -> c_int,
    flush: unsafe extern "C" fn(*mut Display) -> c_int,
}

// SAFETY: loaded function pointers live for the process lifetime inside the OnceLock.
unsafe impl Send for X11Api {}
unsafe impl Sync for X11Api {}

fn x11() -> Option<&'static X11Api> {
    static API: OnceLock<Option<X11Api>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: loading the system X11 client library by standard SONAME.
        let lib = unsafe { libloading::Library::new("libX11.so.6") }.or_else(|_| unsafe { libloading::Library::new("libX11.so") }).ok()?;
        // SAFETY: each symbol matches the standard Xlib C ABI signature.
        unsafe {
            Some(X11Api {
                open_display: *lib.get(b"XOpenDisplay\0").ok()?,
                close_display: *lib.get(b"XCloseDisplay\0").ok()?,
                default_screen: *lib.get(b"XDefaultScreen\0").ok()?,
                root_window: *lib.get(b"XRootWindow\0").ok()?,
                create_simple_window: *lib.get(b"XCreateSimpleWindow\0").ok()?,
                destroy_window: *lib.get(b"XDestroyWindow\0").ok()?,
                store_name: *lib.get(b"XStoreName\0").ok()?,
                intern_atom: *lib.get(b"XInternAtom\0").ok()?,
                set_wm_protocols: *lib.get(b"XSetWMProtocols\0").ok()?,
                select_input: *lib.get(b"XSelectInput\0").ok()?,
                map_raised: *lib.get(b"XMapRaised\0").ok()?,
                resize_window: *lib.get(b"XResizeWindow\0").ok()?,
                pending: *lib.get(b"XPending\0").ok()?,
                next_event: *lib.get(b"XNextEvent\0").ok()?,
                flush: *lib.get(b"XFlush\0").ok()?,
                _lib: lib,
            })
        }
    })
    .as_ref()
}

/// Owned X11 display + top-level window hosting an embedded VST3 plugin view.
pub struct HostWindow {
    inner: Box<WindowData>,
}

struct WindowData {
    display: *mut Display,
    window: Window,
    wm_delete: Atom,
    visible: bool,
}

// SAFETY: every Xlib call runs on the main thread under the editor link mutex.
unsafe impl Send for HostWindow {}

impl HostWindow {
    pub fn new(title: &str, w: f64, h: f64) -> Result<HostWindow, String> {
        let api = x11().ok_or_else(|| "libX11.so.6 not available for plugin editors".to_string())?;
        // SAFETY: null display name opens `$DISPLAY`.
        let display = unsafe { (api.open_display)(std::ptr::null()) };
        if display.is_null() {
            return Err("cannot open X11 display ($DISPLAY) for plugin editor".into());
        }
        let width = (w.round() as u32).clamp(64, 16_384);
        let height = (h.round() as u32).clamp(64, 16_384);
        // SAFETY: valid X11 Display opened above.
        let screen = unsafe { (api.default_screen)(display) };
        let root = unsafe { (api.root_window)(display, screen) };
        let window = unsafe { (api.create_simple_window)(display, root, 100, 100, width, height, 0, 0, 0x181A1E) };
        if window == 0 {
            unsafe { (api.close_display)(display) };
            return Err("XCreateSimpleWindow failed".into());
        }
        if let Ok(c_title) = CString::new(title) {
            // SAFETY: valid Display, Window, and NUL-terminated C string.
            unsafe { (api.store_name)(display, window, c_title.as_ptr()) };
        }
        // SAFETY: valid Display and static NUL-terminated atom name.
        let mut wm_delete = unsafe { (api.intern_atom)(display, c"WM_DELETE_WINDOW".as_ptr(), 0) };
        if wm_delete != 0 {
            // SAFETY: valid Display, Window, and single-element Atom pointer.
            unsafe { (api.set_wm_protocols)(display, window, &mut wm_delete, 1) };
        }
        // SAFETY: valid Display and Window.
        unsafe {
            (api.select_input)(display, window, STRUCTURE_NOTIFY_MASK);
            (api.flush)(display);
        }
        Ok(HostWindow { inner: Box::new(WindowData { display, window, wm_delete, visible: true }) })
    }

    pub fn raw(&self) -> *mut c_void {
        (&*self.inner as *const WindowData).cast_mut().cast()
    }

    /// The X11 Window XID cast to `*mut c_void`, as VST3 `kPlatformTypeX11EmbedWindowID` expects.
    pub fn parent(&self) -> *mut c_void {
        self.inner.window as usize as *mut c_void
    }

    pub fn raise(&self) {
        if let Some(api) = x11() {
            // SAFETY: valid Display and Window.
            unsafe {
                (api.map_raised)(self.inner.display, self.inner.window);
                (api.flush)(self.inner.display);
            }
        }
    }

    pub fn is_visible(&self) -> bool {
        self.inner.visible
    }

    /// Pumps pending X11 events on this window's display connection (handles WM close).
    pub fn pump(&mut self) {
        let Some(api) = x11() else { return };
        // SAFETY: valid Display; bounded loop drains pending events without blocking.
        for _ in 0..128 {
            if unsafe { (api.pending)(self.inner.display) } <= 0 {
                break;
            }
            let mut ev = XEvent { pad: [0; 24] };
            unsafe { (api.next_event)(self.inner.display, &mut ev) };
            // SAFETY: `r#type` is the common leading field of every XEvent variant.
            let ty = unsafe { ev.r#type };
            if ty == CLIENT_MESSAGE {
                // SAFETY: `r#type == ClientMessage` selects the `xclient` union field.
                let atom = unsafe { ev.xclient.data[0] as Atom };
                if atom == self.inner.wm_delete {
                    self.inner.visible = false;
                }
            }
        }
    }

    pub fn close(self) {
        if let Some(api) = x11() {
            // SAFETY: valid Display and Window owned exclusively by `self`.
            unsafe {
                (api.destroy_window)(self.inner.display, self.inner.window);
                (api.flush)(self.inner.display);
                (api.close_display)(self.inner.display);
            }
        }
    }
}

pub fn resize(window: *mut c_void, w: f64, h: f64) {
    let Some(api) = x11() else { return };
    // SAFETY: null or a live `WindowData` owned by the editor link while the frame is attached.
    if let Some(data) = unsafe { window.cast::<WindowData>().as_ref() } {
        let width = (w.round() as u32).clamp(64, 16_384);
        let height = (h.round() as u32).clamp(64, 16_384);
        // SAFETY: valid Display and Window.
        unsafe {
            (api.resize_window)(data.display, data.window, width, height);
            (api.flush)(data.display);
        }
    }
}
