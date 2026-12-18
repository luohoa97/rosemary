//! Measures how far the engine's surface trails the host's canvas while the
//! window is resized, with the same placement steps `host_embed::place` takes.
//! One CSV row per host turn: elapsed ms, canvas size, SDL window size, the
//! size in pixels of the buffer a swap presents.
use std::ffi::{CStr, c_void};
use std::time::{Duration, Instant};

use cordialhost::{HostWindow, Sizing, Subsurface, layout};

static mut DISPLAY: *mut c_void = std::ptr::null_mut();
fn open_host() -> *mut c_void {
    unsafe { DISPLAY }
}

fn main() {
    let secs: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(8);
    let host = HostWindow::new(1280, 720).expect("host window");
    let display = host.wl_display().expect("display");
    unsafe { DISPLAY = display };
    sdl3::video::set_external_wayland_display(open_host);
    let opts = sdl3::video::WindowOptions {
        title: c"probe",
        width: 1280,
        height: 720,
        flags: sdl3::video::flags::OPENGL | sdl3::video::flags::BORDERLESS,
        wayland_surface_role_custom: true,
    };
    let sdl = sdl3::video::create_window_with_options(&opts).expect("sdl window");
    let (d, child) = sdl3::video::wayland_surface(sdl).expect("surface");
    assert_eq!(d, display);
    let parent = host.wl_surface().expect("parent");
    let at = host.canvas_rect().map_or((0, 0), |r| (r.x, r.y));
    let mut sub = {
        let _g = sdl3::compositor::guard();
        unsafe { Subsurface::new(display, parent, child, at) }.expect("subsurface")
    };
    let ctx = sdl3::video::gl_create_context(sdl).expect("gl");
    sdl3::video::gl_make_current(sdl, ctx);
    sdl3::video::gl_set_swap_interval(1);
    type ClearColor = unsafe extern "C" fn(f32, f32, f32, f32);
    type Clear = unsafe extern "C" fn(u32);
    let clear_color: ClearColor =
        unsafe { std::mem::transmute(sdl3::video::gl_proc_address(c"glClearColor").unwrap()) };
    let clear: Clear = unsafe { std::mem::transmute(sdl3::video::gl_proc_address(c"glClear").unwrap()) };
    let mut sizing = Sizing::default();
    let mut placed = None;
    let start = Instant::now();
    let mut n = 0u32;
    println!("ms,canvas_w,canvas_h,sdl_w,sdl_h,px_w,px_h");
    while start.elapsed() < Duration::from_secs(secs) {
        host.pump();
        sdl3::pump();
        while sdl3::video::poll().is_some() {}
        if let Some(canvas) = host.canvas_rect() {
            let rect = layout(canvas, 0, false, false).surface;
            let change = rect.change_from(placed);
            let _g = sdl3::compositor::guard();
            if change.moved || placed.is_none() {
                sub.set_position(rect.x, rect.y);
                host.queue_commit();
            }
            placed = Some(rect);
            let size = (rect.width, rect.height);
            if sizing.wants_request(size, sdl3::video::window_size(sdl)) {
                sdl3::video::set_window_size(sdl, size.0, size.1);
            }
        }
        n += 1;
        unsafe {
            clear_color((n % 2) as f32, 0.2, 0.4, 1.0);
            clear(0x4000);
        }
        sdl3::video::swap_window(sdl);
        let c = host.canvas_rect();
        let w = sdl3::video::window_size(sdl).unwrap_or((0, 0));
        let p = sdl3::video::window_size_in_pixels(sdl).unwrap_or((0, 0));
        println!(
            "{},{},{},{},{},{},{}",
            start.elapsed().as_millis(),
            c.map_or(0, |r| r.width),
            c.map_or(0, |r| r.height),
            w.0, w.1, p.0, p.1
        );
    }
    let _ = CStr::from_bytes_with_nul(b"\0");
}
