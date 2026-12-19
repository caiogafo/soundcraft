//! Linux/Unix X11 host window for embedded CLAP editors (`clap.gui` X11 API).
//!
//! Dynamically loads `libX11.so.6` via `libloading` at runtime so SoundCraft keeps zero new
//! build-time C dependencies and degrades gracefully on headless/pure-Wayland systems without
//! XWayland.

use std::ffi::{CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

pub const SUPPORTED: bool = true;

type Display = c_void;
type Window = c_ulong;
type Atom = c_ulong;

const CLIENT_MESSAGE: c_int = 33;
const DESTROY_NOTIFY: c_int = 17;
const STRUCTURE_NOTIFY_MASK: c_long = 1 << 17;

#[repr(C)]
#[derive(Clone, Copy)]
struct XClientMessageData {
    l: [c_long; 5],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XClientMessageEvent {
    type_: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: Window,
    message_type: Atom,
    format: c_int,
    data: XClientMessageData,
}

#[repr(C)]
union XEvent {
    type_: c_int,
    client: XClientMessageEvent,
    pad: [c_long; 24],
}

struct X11Api {
    _lib: libloading::Library,
    open_display: unsafe extern "C" fn(*const c_char) -> *mut Display,
    close_display: unsafe extern "C" fn(*mut Display) -> c_int,
    default_screen: unsafe extern "C" fn(*mut Display) -> c_int,
    root_window: unsafe extern "C" fn(*mut Display, c_int) -> Window,
    black_pixel: unsafe extern "C" fn(*mut Display, c_int) -> c_ulong,
    create_simple_window: unsafe extern "C" fn(*mut Display, Window, c_int, c_int, c_uint, c_uint, c_uint, c_ulong, c_ulong) -> Window,
    destroy_window: unsafe extern "C" fn(*mut Display, Window) -> c_int,
    map_raised: unsafe extern "C" fn(*mut Display, Window) -> c_int,
    resize_window: unsafe extern "C" fn(*mut Display, Window, c_uint, c_uint) -> c_int,
    store_name: unsafe extern "C" fn(*mut Display, Window, *const c_char) -> c_int,
    intern_atom: unsafe extern "C" fn(*mut Display, *const c_char, c_int) -> Atom,
    set_wm_protocols: unsafe extern "C" fn(*mut Display, Window, *mut Atom, c_int) -> c_int,
    select_input: unsafe extern "C" fn(*mut Display, Window, c_long) -> c_int,
    pending: unsafe extern "C" fn(*mut Display) -> c_int,
    next_event: unsafe extern "C" fn(*mut Display, *mut XEvent) -> c_int,
    flush: unsafe extern "C" fn(*mut Display) -> c_int,
}

// SAFETY: X11Api holds immutable function pointers into libX11.so.6 which stays mapped for the
// process lifetime via OnceLock.
unsafe impl Send for X11Api {}
// SAFETY: as above.
unsafe impl Sync for X11Api {}

fn x11() -> Option<&'static X11Api> {
    static API: OnceLock<Option<X11Api>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: loading standard system libX11.so.6 (or libX11.so).
        let lib = unsafe { libloading::Library::new("libX11.so.6").or_else(|_| libloading::Library::new("libX11.so")) }.ok()?;
        macro_rules! sym {
            ($name:literal, $ty:ty) => {{
                // SAFETY: standard Xlib symbol with C ABI.
                *unsafe { lib.get::<$ty>($name) }.ok()?
            }};
        }
        let api = X11Api {
            open_display: sym!(b"XOpenDisplay\0", unsafe extern "C" fn(*const c_char) -> *mut Display),
            close_display: sym!(b"XCloseDisplay\0", unsafe extern "C" fn(*mut Display) -> c_int),
            default_screen: sym!(b"XDefaultScreen\0", unsafe extern "C" fn(*mut Display) -> c_int),
            root_window: sym!(b"XRootWindow\0", unsafe extern "C" fn(*mut Display, c_int) -> Window),
            black_pixel: sym!(b"XBlackPixel\0", unsafe extern "C" fn(*mut Display, c_int) -> c_ulong),
            create_simple_window: sym!(
                b"XCreateSimpleWindow\0",
                unsafe extern "C" fn(*mut Display, Window, c_int, c_int, c_uint, c_uint, c_uint, c_ulong, c_ulong) -> Window
            ),
            destroy_window: sym!(b"XDestroyWindow\0", unsafe extern "C" fn(*mut Display, Window) -> c_int),
            map_raised: sym!(b"XMapRaised\0", unsafe extern "C" fn(*mut Display, Window) -> c_int),
            resize_window: sym!(b"XResizeWindow\0", unsafe extern "C" fn(*mut Display, Window, c_uint, c_uint) -> c_int),
            store_name: sym!(b"XStoreName\0", unsafe extern "C" fn(*mut Display, Window, *const c_char) -> c_int),
            intern_atom: sym!(b"XInternAtom\0", unsafe extern "C" fn(*mut Display, *const c_char, c_int) -> Atom),
            set_wm_protocols: sym!(b"XSetWMProtocols\0", unsafe extern "C" fn(*mut Display, Window, *mut Atom, c_int) -> c_int),
            select_input: sym!(b"XSelectInput\0", unsafe extern "C" fn(*mut Display, Window, c_long) -> c_int),
            pending: sym!(b"XPending\0", unsafe extern "C" fn(*mut Display) -> c_int),
            next_event: sym!(b"XNextEvent\0", unsafe extern "C" fn(*mut Display, *mut XEvent) -> c_int),
            flush: sym!(b"XFlush\0", unsafe extern "C" fn(*mut Display) -> c_int),
            _lib: lib,
        };
        Some(api)
    })
    .as_ref()
}

struct X11Handle {
    display: *mut Display,
    window: Window,
}

/// An X11 top-level host window for embedded CLAP plugin editors.
pub struct HostWindow {
    handle: Box<X11Handle>,
    wm_delete: Atom,
    visible: AtomicBool,
}

// SAFETY: X11 Display connection is dedicated to this window and accessed only under GuiLink's
// mutex on the main thread.
unsafe impl Send for HostWindow {}

impl HostWindow {
    pub fn new(title: &str, w: f64, h: f64) -> Result<HostWindow, String> {
        if std::thread::current().name() != Some("main") {
            return Err("plugin editors must be opened on the main thread".into());
        }
        let api = x11().ok_or_else(|| "libX11.so.6 is not available".to_string())?;
        // SAFETY: null requests the default DISPLAY from the environment.
        let display = unsafe { (api.open_display)(std::ptr::null()) };
        if display.is_null() {
            return Err("cannot open X11 display (check DISPLAY or XWayland)".into());
        }
        // SAFETY: `display` is a freshly opened valid X11 Display.
        let screen = unsafe { (api.default_screen)(display) };
        // SAFETY: valid display and default screen.
        let root = unsafe { (api.root_window)(display, screen) };
        // SAFETY: valid display and default screen.
        let black = unsafe { (api.black_pixel)(display, screen) };
        let width = (w.round() as u32).clamp(64, 16_384);
        let height = (h.round() as u32).clamp(64, 16_384);
        // SAFETY: valid display and root window.
        let window = unsafe { (api.create_simple_window)(display, root, 200, 200, width, height, 0, black, black) };
        if window == 0 {
            // SAFETY: balances `XOpenDisplay`.
            unsafe { (api.close_display)(display) };
            return Err("cannot create X11 editor window".into());
        }
        if let Ok(ctitle) = CString::new(title) {
            // SAFETY: valid display, window, and NUL-terminated string.
            unsafe { (api.store_name)(display, window, ctitle.as_ptr()) };
        }
        // SAFETY: valid display; static NUL-terminated atom name.
        let mut wm_delete = unsafe { (api.intern_atom)(display, c"WM_DELETE_WINDOW".as_ptr(), 0) };
        if wm_delete != 0 {
            // SAFETY: valid display, window, and single-element atom pointer.
            unsafe { (api.set_wm_protocols)(display, window, &mut wm_delete, 1) };
        }
        // SAFETY: valid display and window.
        unsafe {
            (api.select_input)(display, window, STRUCTURE_NOTIFY_MASK);
            (api.flush)(display);
        }
        Ok(HostWindow { handle: Box::new(X11Handle { display, window }), wm_delete, visible: AtomicBool::new(true) })
    }

    pub fn raw(&self) -> *mut c_void {
        (&*self.handle as *const X11Handle).cast_mut().cast()
    }

    pub fn x11_window(&self) -> c_ulong {
        self.handle.window
    }

    pub fn raise(&self) {
        if let Some(api) = x11() {
            // SAFETY: live display and window owned by `self`.
            unsafe {
                (api.map_raised)(self.handle.display, self.handle.window);
                (api.flush)(self.handle.display);
            }
            self.visible.store(true, Ordering::Relaxed);
        }
    }

    pub fn pump(&self) {
        let Some(api) = x11() else { return };
        // SAFETY: live display owned by `self`; non-blocking XPending + XNextEvent drain.
        unsafe {
            while (api.pending)(self.handle.display) > 0 {
                let mut ev: XEvent = std::mem::zeroed();
                (api.next_event)(self.handle.display, &mut ev);
                let ty = ev.type_;
                if ty == DESTROY_NOTIFY || (ty == CLIENT_MESSAGE && ev.client.data.l[0] as Atom == self.wm_delete) {
                    self.visible.store(false, Ordering::Relaxed);
                }
            }
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible.load(Ordering::Relaxed)
    }

    pub fn close(self) {
        if let Some(api) = x11() {
            // SAFETY: live display and window owned by `self`; plugin GUI was destroyed first.
            unsafe {
                (api.destroy_window)(self.handle.display, self.handle.window);
                (api.flush)(self.handle.display);
                (api.close_display)(self.handle.display);
            }
        }
    }
}

pub fn resize(window: *mut c_void, w: f64, h: f64) {
    let Some(api) = x11() else { return };
    if window.is_null() {
        return;
    }
    // SAFETY: `window` came from `HostWindow::raw()`, pointing to a live `X11Handle`.
    let hdl = unsafe { &*window.cast::<X11Handle>() };
    let width = (w.round() as u32).clamp(64, 16_384);
    let height = (h.round() as u32).clamp(64, 16_384);
    // SAFETY: valid display and window.
    unsafe {
        (api.resize_window)(hdl.display, hdl.window, width, height);
        (api.flush)(hdl.display);
    }
}
