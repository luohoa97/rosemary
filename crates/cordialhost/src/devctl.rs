//! The pure half of Rosemary's development control surface: the wire, the
//! socket's place, and the arithmetic, with no SDL, GTK or GPU in them so that
//! they test without a game. `rosemary/src/devctl.rs` is the half that acts.
//!
//! The wire is Cordial's Android `devctl` (`crates/cordial-runtime/src/
//! devctl.rs` there, ADR-019): one line in, one line out, `ok ...` or
//! `err <why>`. Kept the same, verbs and field names included where they
//! mean the same thing, so that Cordial's `tools/cordial-mcp.py` attaches to
//! a hosted Rosemary unchanged and finds its socket the way it finds an
//! Android client's. Without it every check of a hosted game ended with a
//! person being asked to look at the window and say what it showed, and a
//! right-drag camera that died after a teleport could not be reproduced by
//! anything but a hand on the mouse.
//!
//! Coordinates on the wire are screenshot pixels, top-left origin, so a
//! point read off a `screenshot` can be sent straight back. They are turned
//! into SDL's window coordinates with the window's own size over its pixel
//! size when they are used.

use std::io::Write;
use std::path::{Path, PathBuf};

/// One request.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Ping,
    Info,
    /// What the focused editor told the input method.
    Textbox,
    /// The pointer capture's state.
    Pointer,
    /// The input target's window, and its host window when hosted.
    Window,
    /// Every window the program has.
    Windows,
    /// Send input to this SDL window id, or `None` for the game's again.
    Target(Option<u32>),
    Screenshot(PathBuf),
    Move {
        x: f32,
        y: f32,
    },
    /// A press or a release at a point.
    Button {
        x: f32,
        y: f32,
        button: u8,
        down: bool,
    },
    /// Move, press and release, `clicks` times.
    Click {
        x: f32,
        y: f32,
        button: u8,
        clicks: u8,
    },
    /// Press at `from`, move to `to` in `steps`, `interval_ms` apart, release.
    Drag {
        from: (f32, f32),
        to: (f32, f32),
        button: u8,
        steps: u32,
        interval_ms: u32,
    },
    /// A Linux evdev keycode, as Cordial's verbs take: pressed, released, or
    /// both when `down` is `None`. `modifiers` are SDL's `SDL_Keymod` bits.
    Key {
        evdev: u32,
        down: Option<bool>,
        modifiers: u16,
    },
    Text(String),
    /// Wheel notches at a point; positive `dy` is away from the user.
    Scroll {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    },
    /// A touchpad gesture: `dy` (and `dx`) in notches, spread over `steps`
    /// fractional events, so the program sees scroll phases.
    PreciseScroll {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        steps: u32,
    },
    /// Tell the window it has the keyboard, or has lost it, as the host does
    /// when its own window gains or loses focus. For a host window that is not
    /// the active one, whose game may ignore keys it is not focused for.
    Focus(bool),
    /// Full screen on, off, or the other way from now.
    Fullscreen(Option<bool>),
    Quit,
    /// `ROSEMARY_TRACE_HOST` on or off, or say which it is.
    Trace(Option<bool>),
}

/// The longest a drag may be told to take, so that a typo cannot hold the
/// socket for an hour.
const MAX_STEPS: u32 = 1000;
const MAX_INTERVAL_MS: u32 = 1000;

/// Parse one line. The error is the usage line to send back after `err `.
pub fn parse(line: &str) -> Result<Command, String> {
    let line = line.trim();
    let mut it = line.split_whitespace();
    let Some(verb) = it.next() else {
        return Ok(Command::Ping);
    };
    // Whatever follows the verb, exactly: a path or a string may hold spaces.
    let rest = line
        .split_once(char::is_whitespace)
        .map_or("", |(_, rest)| rest.trim());
    let num = |s: Option<&str>| {
        s.and_then(|v| v.parse::<f32>().ok())
            .filter(|v| v.is_finite())
    };
    let button = |s: Option<&str>, default: u8| match s {
        None => Some(default),
        Some(s) => s.parse::<u8>().ok().filter(|b| (1..=5).contains(b)),
    };
    let point = |it: &mut std::str::SplitWhitespace<'_>| Some((num(it.next())?, num(it.next())?));
    match verb {
        "ping" => Ok(Command::Ping),
        "info" => Ok(Command::Info),
        "textbox" => Ok(Command::Textbox),
        "pointer" | "pointerlock" => Ok(Command::Pointer),
        "window" => Ok(Command::Window),
        "windows" => Ok(Command::Windows),
        "target" => match it.next() {
            Some("auto") => Ok(Command::Target(None)),
            Some(id) => id
                .parse()
                .map(|id| Command::Target(Some(id)))
                .map_err(|_| usage(verb)),
            None => Err(usage(verb)),
        },
        "screenshot" if !rest.is_empty() => Ok(Command::Screenshot(PathBuf::from(rest))),
        "move" => point(&mut it)
            .map(|(x, y)| Command::Move { x, y })
            .ok_or_else(|| usage(verb)),
        "down" | "up" => {
            let (x, y) = point(&mut it).ok_or_else(|| usage(verb))?;
            let button = button(it.next(), 1).ok_or_else(|| usage(verb))?;
            Ok(Command::Button {
                x,
                y,
                button,
                down: verb == "down",
            })
        }
        "click" | "rclick" => {
            let (x, y) = point(&mut it).ok_or_else(|| usage(verb))?;
            let (button, clicks) = match verb {
                "rclick" => (Some(3), it.next()),
                _ => (button(it.next(), 1), it.next()),
            };
            let clicks = match clicks {
                None => Some(1),
                Some(c) => c.parse::<u8>().ok().filter(|c| (1..=3).contains(c)),
            };
            match (button, clicks) {
                (Some(button), Some(clicks)) => Ok(Command::Click {
                    x,
                    y,
                    button,
                    clicks,
                }),
                _ => Err(usage(verb)),
            }
        }
        "drag" => {
            let from = point(&mut it).ok_or_else(|| usage(verb))?;
            let to = point(&mut it).ok_or_else(|| usage(verb))?;
            let button = button(it.next(), 3).ok_or_else(|| usage(verb))?;
            let steps = match it.next() {
                None => Some(20),
                Some(s) => s
                    .parse::<u32>()
                    .ok()
                    .filter(|s| (1..=MAX_STEPS).contains(s)),
            };
            let interval_ms = match it.next() {
                None => Some(16),
                Some(s) => s.parse::<u32>().ok().filter(|ms| *ms <= MAX_INTERVAL_MS),
            };
            match (steps, interval_ms) {
                (Some(steps), Some(interval_ms)) => Ok(Command::Drag {
                    from,
                    to,
                    button,
                    steps,
                    interval_ms,
                }),
                _ => Err(usage(verb)),
            }
        }
        "key" => {
            let down = match it.next() {
                Some("down") => true,
                Some("up") => false,
                _ => return Err(usage(verb)),
            };
            let evdev = it
                .next()
                .and_then(|v| v.parse::<u32>().ok())
                .ok_or_else(|| usage(verb))?;
            let modifiers = modifiers(it.next()).ok_or_else(|| usage(verb))?;
            Ok(Command::Key {
                evdev,
                down: Some(down),
                modifiers,
            })
        }
        "tap" => {
            let evdev = it
                .next()
                .and_then(|v| v.parse::<u32>().ok())
                .ok_or_else(|| usage(verb))?;
            let modifiers = modifiers(it.next()).ok_or_else(|| usage(verb))?;
            Ok(Command::Key {
                evdev,
                down: None,
                modifiers,
            })
        }
        "text" if !rest.is_empty() => Ok(Command::Text(rest.to_string())),
        "scroll" => {
            let (x, y) = point(&mut it).ok_or_else(|| usage(verb))?;
            let dy = num(it.next()).ok_or_else(|| usage(verb))?;
            let dx = match it.next() {
                None => 0.0,
                some => num(some).ok_or_else(|| usage(verb))?,
            };
            Ok(Command::Scroll { x, y, dx, dy })
        }
        "pscroll" => {
            let (x, y) = point(&mut it).ok_or_else(|| usage(verb))?;
            let dy = num(it.next()).ok_or_else(|| usage(verb))?;
            let dx = match it.next() {
                None => 0.0,
                some => num(some).ok_or_else(|| usage(verb))?,
            };
            let steps = match it.next() {
                None => 10,
                Some(s) => s
                    .parse::<u32>()
                    .ok()
                    .filter(|s| (1..=MAX_STEPS).contains(s))
                    .ok_or_else(|| usage(verb))?,
            };
            Ok(Command::PreciseScroll {
                x,
                y,
                dx,
                dy,
                steps,
            })
        }
        "fullscreen" => match it.next() {
            None | Some("on") => Ok(Command::Fullscreen(Some(true))),
            Some("off") => Ok(Command::Fullscreen(Some(false))),
            Some("toggle") => Ok(Command::Fullscreen(None)),
            Some(_) => Err(usage(verb)),
        },
        "focus" => match it.next() {
            None | Some("on") => Ok(Command::Focus(true)),
            Some("off") => Ok(Command::Focus(false)),
            Some(_) => Err(usage(verb)),
        },
        // Cordial's spelling of `fullscreen off`.
        "windowed" => Ok(Command::Fullscreen(Some(false))),
        "quit" => Ok(Command::Quit),
        "trace" => match it.next() {
            None => Ok(Command::Trace(None)),
            Some("on") => Ok(Command::Trace(Some(true))),
            Some("off") => Ok(Command::Trace(Some(false))),
            Some(_) => Err(usage(verb)),
        },
        "screenshot" | "text" => Err(usage(verb)),
        _ => Err(format!("unknown verb {verb:?}")),
    }
}

fn modifiers(s: Option<&str>) -> Option<u16> {
    match s {
        None => Some(0),
        Some(s) => s.parse().ok(),
    }
}

fn usage(verb: &str) -> String {
    match verb {
        "target" => "target <sdl-window-id|auto>",
        "screenshot" => "screenshot <path>",
        "move" => "move <x> <y>",
        "down" => "down <x> <y> [button 1-5]",
        "up" => "up <x> <y> [button 1-5]",
        "click" => "click <x> <y> [button 1-5] [clicks 1-3]",
        "rclick" => "rclick <x> <y> [clicks 1-3]",
        "drag" => "drag <x1> <y1> <x2> <y2> [button 1-5, default 3] [steps 1-1000] [ms 0-1000]",
        "key" => "key <down|up> <evdev-code> [sdl-keymod]",
        "tap" => "tap <evdev-code> [sdl-keymod]",
        "text" => "text <string>",
        "scroll" => "scroll <x> <y> <dy> [dx]",
        "pscroll" => "pscroll <x> <y> <dy> [dx] [steps 1-1000]",
        "fullscreen" => "fullscreen [on|off|toggle]",
        "trace" => "trace [on|off]",
        "focus" => "focus [on|off]",
        _ => "",
    }
    .to_string()
}

// ---- where the socket is ----------------------------------------------------

/// The variables that turn the surface on. Cordial's `just dev` and `just
/// client` set `CORDIAL_DEV_CONTROL` for the Android runtime already, and a
/// shell that passes its environment through turns this on with it.
pub const ENABLE_ENV: [&str; 3] = [
    "ROSEMARY_DEV_CONTROL",
    "ROSEMARY_CONTROL",
    "CORDIAL_DEV_CONTROL",
];

/// An exact path for the socket, overriding the default.
pub const SOCKET_ENV: &str = "ROSEMARY_DEV_CONTROL_SOCKET";

/// The socket's file name: the one `tools/cordial-mcp.py` searches for.
pub const SOCKET_NAME: &str = "devctl.sock";

/// What a per-process directory is called, `devctl-<pid>`.
const DIR_PREFIX: &str = "devctl-";

/// Whether the surface was asked for: any of [`ENABLE_ENV`], set and not `0`.
pub fn enabled(get: impl Fn(&str) -> Option<String>) -> bool {
    ENABLE_ENV
        .iter()
        .any(|name| get(name).is_some_and(|v| !v.is_empty() && v != "0"))
}

/// Where the socket goes: [`SOCKET_ENV`], or
/// `$XDG_DATA_HOME/cordial/rosemary/devctl-<pid>/devctl.sock`.
///
/// Under Cordial's data directory so that the MCP's search, which looks for
/// the newest `devctl.sock` anywhere below it, finds a Rosemary client as it
/// finds an Android one. In a directory per process, because nothing here
/// holds a profile lock the way Cordial's runtime does: two Rosemary
/// processes in one directory would take the socket from each other, and a
/// helper app the player starts inherits the variable.
pub fn socket_path(get: impl Fn(&str) -> Option<String>, pid: u32) -> Option<PathBuf> {
    if let Some(path) = get(SOCKET_ENV).filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let data = match get("XDG_DATA_HOME").filter(|p| p.starts_with('/')) {
        Some(data) => PathBuf::from(data),
        None => PathBuf::from(get("HOME").filter(|p| !p.is_empty())?).join(".local/share"),
    };
    Some(
        data.join("cordial/rosemary")
            .join(format!("{DIR_PREFIX}{pid}"))
            .join(SOCKET_NAME),
    )
}

/// The pid a per-process directory is named for, if `name` is one.
pub fn dir_pid(name: &str) -> Option<u32> {
    let digits = name.strip_prefix(DIR_PREFIX)?;
    match !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        true => digits.parse().ok(),
        false => None,
    }
}

/// Remove the directories beside `keep` whose process has gone, so the MCP's
/// newest-socket rule is not left choosing among the dead. Only directories
/// named as [`socket_path`] names them, and only inside `rosemary`.
pub fn sweep_stale(keep: &Path, alive: impl Fn(u32) -> bool) {
    let Some(parent) = keep.parent() else { return };
    if parent.file_name().and_then(|n| n.to_str()) != Some("rosemary") {
        return;
    }
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let pid = path.file_name().and_then(|n| n.to_str()).and_then(dir_pid);
        if let Some(pid) = pid
            && path != keep
            && !alive(pid)
        {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

// ---- the arithmetic ---------------------------------------------------------

/// A point in screenshot pixels as SDL window coordinates, for a window
/// `size` points big that is `pixels` big in its swapchain.
pub fn to_window(point: (f32, f32), size: (i32, i32), pixels: (i32, i32)) -> (f32, f32) {
    let scale = |logical: i32, physical: i32| match (logical, physical) {
        (l, p) if l > 0 && p > 0 => l as f32 / p as f32,
        _ => 1.0,
    };
    (
        point.0 * scale(size.0, pixels.0),
        point.1 * scale(size.1, pixels.1),
    )
}

/// The points a drag passes through after its first, `steps` of them, the
/// last exactly at `to`.
pub fn drag_points(from: (f32, f32), to: (f32, f32), steps: u32) -> Vec<(f32, f32)> {
    let steps = steps.max(1);
    (1..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            match i == steps {
                true => to,
                false => (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t),
            }
        })
        .collect()
}

/// A touchpad gesture's increments: `(dx, dy)` notches over `steps` events.
///
/// Each increment has a fraction in it, because appkit tells a touchpad from
/// a stepped wheel by whether a notch count is whole (`wheel_is_precise`), and
/// only the touchpad gets phases. An increment that would be whole is nudged
/// by a thousandth of a notch, and the last makes the total exact again.
pub fn precise_steps(dx: f32, dy: f32, steps: u32) -> Vec<(f32, f32)> {
    let steps = steps.max(1);
    let nudge = |v: f32| match v.fract() == 0.0 {
        true => v + 0.001,
        false => v,
    };
    let (sx, sy) = (dx / steps as f32, dy / steps as f32);
    let mut out = Vec::with_capacity(steps as usize);
    let (mut gx, mut gy) = (0.0f32, 0.0f32);
    for i in 0..steps {
        let (mut x, mut y) = match i + 1 == steps {
            true => (dx - gx, dy - gy),
            false => (sx, sy),
        };
        // A whole step on an axis that moves is nudged; an axis that does not
        // move keeps its zero unless the other one is also whole.
        if x.fract() == 0.0 && y.fract() == 0.0 {
            if y != 0.0 || x == 0.0 {
                y = nudge(y);
            } else {
                x = nudge(x);
            }
        }
        gx += x;
        gy += y;
        out.push((x, y));
    }
    out
}

/// The Linux evdev key that types `c` on a US layout, and whether Shift is
/// held for it. For `text`, which types each character as the key that types
/// it and then the text it commits, the way a keystroke arrives.
pub fn typed(c: char) -> Option<(u32, bool)> {
    const ROW1: &str = "1234567890-=";
    const ROW1_SHIFT: &str = "!@#$%^&*()_+";
    const QWERTY: [(&str, u32); 3] = [("qwertyuiop", 16), ("asdfghjkl", 30), ("zxcvbnm", 44)];
    if let Some(i) = ROW1.find(c) {
        return Some((2 + i as u32, false));
    }
    if let Some(i) = ROW1_SHIFT.find(c) {
        return Some((2 + i as u32, true));
    }
    let lower = c.to_ascii_lowercase();
    for (row, first) in QWERTY {
        if let Some(i) = row.find(lower) {
            return Some((first + i as u32, c.is_ascii_uppercase()));
        }
    }
    Some(match c {
        '[' => (26, false),
        ']' => (27, false),
        '{' => (26, true),
        '}' => (27, true),
        ';' => (39, false),
        ':' => (39, true),
        '\'' => (40, false),
        '"' => (40, true),
        '`' => (41, false),
        '~' => (41, true),
        '\\' => (43, false),
        '|' => (43, true),
        ',' => (51, false),
        '<' => (51, true),
        '.' => (52, false),
        '>' => (52, true),
        '/' => (53, false),
        '?' => (53, true),
        ' ' => (57, false),
        '\n' => (28, false),
        '\t' => (15, false),
        _ => return None,
    })
}

// ---- screenshots ------------------------------------------------------------

/// A `VkFormat`'s name, for the reply, from its raw value.
pub fn format_name(format: i32) -> String {
    match format {
        37 => "R8G8B8A8_UNORM".into(),
        43 => "R8G8B8A8_SRGB".into(),
        44 => "B8G8R8A8_UNORM".into(),
        50 => "B8G8R8A8_SRGB".into(),
        58 => "A2R10G10B10_UNORM_PACK32".into(),
        64 => "A2B10G10R10_UNORM_PACK32".into(),
        other => format!("VkFormat({other})"),
    }
}

/// Packed RGB, eight bits a channel, out of four-byte texels in `format`.
/// Alpha is dropped: what a window composites with is the compositor's
/// business, and some drivers leave it undefined under an opaque surface,
/// which would make a perfectly good frame a transparent PNG.
pub fn rgb_from(format: i32, width: u32, height: u32, texels: &[u8]) -> Result<Vec<u8>, String> {
    let count = width as usize * height as usize;
    if texels.len() < count * 4 {
        return Err(format!(
            "{} bytes is short of {width}x{height} texels",
            texels.len()
        ));
    }
    let mut out = Vec::with_capacity(count * 3);
    let texels = texels[..count * 4].chunks_exact(4);
    match format {
        37 | 43 => texels.for_each(|t| out.extend_from_slice(&t[..3])),
        44 | 50 => texels.for_each(|t| out.extend_from_slice(&[t[2], t[1], t[0]])),
        58 | 64 => texels.for_each(|t| {
            let v = u32::from_le_bytes([t[0], t[1], t[2], t[3]]);
            let channel = |shift: u32| ((v >> shift) & 0x3ff) as u16;
            let eight = |c: u16| ((u32::from(c) * 255 + 511) / 1023) as u8;
            // A2R10G10B10 has red at the top of the low thirty bits, A2B10G10R10
            // has it at the bottom.
            let (r, b) = match format {
                58 => (channel(20), channel(0)),
                _ => (channel(0), channel(20)),
            };
            out.extend_from_slice(&[eight(r), eight(channel(10)), eight(b)]);
        }),
        other => {
            return Err(format!(
                "{} is not a format a screenshot reads",
                format_name(other)
            ));
        }
    }
    Ok(out)
}

/// A PNG of packed RGB. Deflated, since Cordial's own capture went out at 2.7
/// MB for 1280x720 for want of a compressor and the MCP then had to shrink it.
pub fn encode_png(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(data);
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc.sum().to_be_bytes());
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    // Eight bits, colour type 2 (RGB), deflate, no filter method, no interlace.
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &header);
    let row = width as usize * 3;
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    for line in rgb.chunks_exact(row.max(1)).take(height as usize) {
        // Filter type 0 on every row: simplest, and fast enough at level 1.
        let _ = z.write_all(&[0]);
        let _ = z.write_all(line);
    }
    let data = z.finish().unwrap_or_default();
    chunk(&mut out, b"IDAT", &data);
    chunk(&mut out, b"IEND", &[]);
    out
}

// ---- info -------------------------------------------------------------------

/// What `info` reports. Everything that needs the video thread was gathered
/// there, at `pump_age_ms` ago.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub presents: u64,
    pub readback_presents: u64,
    /// The swapchain last presented to, in pixels.
    pub extent: (u32, u32),
    pub accepted: u64,
    pub pid: u32,
    /// How long since the program's event pump last ran this surface's turn.
    /// A pump that has stopped is a wedged main thread, whatever the GPU does.
    pub pump_age_ms: Option<u64>,
    pub hosted: bool,
    pub window_id: Option<u32>,
    pub size: Option<(i32, i32)>,
    pub pixels: Option<(i32, i32)>,
    pub fullscreen: Option<bool>,
    /// `cordialhost::pointer::Phase`, as its name.
    pub capture: Option<String>,
    /// The window `sdl3::hosted_pointer` is capturing for.
    pub captured: Option<u32>,
    pub overscan: Option<i32>,
    pub header: Option<bool>,
    pub active: Option<bool>,
    pub windows: usize,
    pub trace: bool,
}

fn opt<T: std::fmt::Display>(v: &Option<T>) -> String {
    v.as_ref().map_or_else(|| "none".into(), |v| v.to_string())
}

fn dims<T: std::fmt::Display>(v: &Option<(T, T)>) -> String {
    v.as_ref()
        .map_or_else(|| "none".into(), |(w, h)| format!("{w}x{h}"))
}

/// The `info` reply. `presents=`, `accepted=`, `extent=` and `pid=` are where
/// Cordial's own reply has them, which is what its MCP's `cordial_fps` and
/// debugger tools read.
pub fn info_line(f: &Facts) -> String {
    format!(
        "ok presents={} accepted={} extent={}x{} pid={} readback_presents={} pump_age_ms={} \
         hosted={} window_id={} size={} pixels={} fullscreen={} capture={} captured={} \
         overscan={} header={} active={} windows={} trace={}",
        f.presents,
        f.accepted,
        f.extent.0,
        f.extent.1,
        f.pid,
        f.readback_presents,
        opt(&f.pump_age_ms),
        f.hosted,
        opt(&f.window_id),
        dims(&f.size),
        dims(&f.pixels),
        opt(&f.fullscreen),
        opt(&f.capture),
        opt(&f.captured),
        opt(&f.overscan),
        opt(&f.header),
        opt(&f.active),
        f.windows,
        f.trace,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cordials_verbs_parse_as_they_do_there() {
        assert_eq!(
            parse("click 10 20"),
            Ok(Command::Click {
                x: 10.0,
                y: 20.0,
                button: 1,
                clicks: 1
            })
        );
        assert_eq!(parse("move 1.5 2"), Ok(Command::Move { x: 1.5, y: 2.0 }));
        assert_eq!(
            parse("tap 17 0"),
            Ok(Command::Key {
                evdev: 17,
                down: None,
                modifiers: 0
            })
        );
        assert_eq!(
            parse("key down 17"),
            Ok(Command::Key {
                evdev: 17,
                down: Some(true),
                modifiers: 0
            })
        );
        assert_eq!(
            parse("scroll 5 6 -1"),
            Ok(Command::Scroll {
                x: 5.0,
                y: 6.0,
                dx: 0.0,
                dy: -1.0
            })
        );
        assert_eq!(parse("windowed"), Ok(Command::Fullscreen(Some(false))));
        assert_eq!(parse("fullscreen"), Ok(Command::Fullscreen(Some(true))));
        assert_eq!(parse(""), Ok(Command::Ping));
        assert_eq!(parse("pointerlock"), Ok(Command::Pointer));
        assert_eq!(parse("focus off"), Ok(Command::Focus(false)));
    }

    // The lines `tools/rosemary-mcp.py` sends, exactly as it formats them.
    #[test]
    fn the_mcps_lines_parse() {
        for line in [
            "click 10.0 20.5 3 1",
            "rclick 1.0 2.0",
            "down 1.0 2.0 1",
            "drag 1.0 2.0 3.0 4.0 3 20 16",
            "tap 17 0",
            "key down 17 0",
            "scroll 1.0 1.0 -1.0 0.0",
            "pscroll 1.0 1.0 3.0 0.0 10",
            "target auto",
            "target 3",
            "trace on",
            "focus on",
            "fullscreen toggle",
            "screenshot /tmp/rosemary-x.png",
            "text hi there",
            "info",
            "window",
            "windows",
            "textbox",
            "pointer",
            "quit",
        ] {
            assert!(parse(line).is_ok(), "{line}: {:?}", parse(line));
        }
    }

    #[test]
    fn rest_of_line_payloads_keep_their_spaces() {
        assert_eq!(
            parse("text hello  world"),
            Ok(Command::Text("hello  world".into()))
        );
        assert_eq!(
            parse("screenshot /tmp/a b.png"),
            Ok(Command::Screenshot(PathBuf::from("/tmp/a b.png")))
        );
        assert!(parse("text").is_err());
        assert!(parse("screenshot").is_err());
    }

    #[test]
    fn drags_default_to_the_right_button_and_a_frame_apart() {
        assert_eq!(
            parse("drag 0 0 100 0"),
            Ok(Command::Drag {
                from: (0.0, 0.0),
                to: (100.0, 0.0),
                button: 3,
                steps: 20,
                interval_ms: 16
            })
        );
        assert_eq!(
            parse("drag 0 0 1 1 1 5 0"),
            Ok(Command::Drag {
                from: (0.0, 0.0),
                to: (1.0, 1.0),
                button: 1,
                steps: 5,
                interval_ms: 0
            })
        );
        assert!(parse("drag 0 0 1 1 3 0").is_err(), "zero steps");
        assert!(
            parse("drag 0 0 1 1 3 10 5000").is_err(),
            "an interval past the bound"
        );
        assert_eq!(
            parse("rclick 4 5"),
            Ok(Command::Click {
                x: 4.0,
                y: 5.0,
                button: 3,
                clicks: 1
            })
        );
    }

    #[test]
    fn bad_input_is_refused_and_never_another_command() {
        assert!(parse("click 1").is_err());
        assert!(parse("click 1 2 9").is_err(), "button out of range");
        assert!(parse("move nan 2").is_err());
        assert!(parse("key sideways 17").is_err());
        assert!(parse("fullscreen maybe").is_err());
        let typo = parse("clik 1 2").unwrap_err();
        assert!(typo.contains("unknown verb"), "{typo}");
    }

    #[test]
    fn the_socket_is_under_cordials_data_directory_per_process() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert_eq!(
            socket_path(env(&[("XDG_DATA_HOME", "/d")]), 42),
            Some(PathBuf::from("/d/cordial/rosemary/devctl-42/devctl.sock"))
        );
        assert_eq!(
            socket_path(env(&[("HOME", "/h"), ("XDG_DATA_HOME", "relative")]), 7),
            Some(PathBuf::from(
                "/h/.local/share/cordial/rosemary/devctl-7/devctl.sock"
            ))
        );
        assert_eq!(
            socket_path(env(&[("ROSEMARY_DEV_CONTROL_SOCKET", "/x.sock")]), 1),
            Some(PathBuf::from("/x.sock"))
        );
        assert!(enabled(env(&[("CORDIAL_DEV_CONTROL", "1")])));
        assert!(!enabled(env(&[("CORDIAL_DEV_CONTROL", "0")])));
        assert!(!enabled(env(&[])));
        assert_eq!(dir_pid("devctl-123"), Some(123));
        assert_eq!(dir_pid("devctl-"), None);
        assert_eq!(dir_pid("devctl-12a"), None);
    }

    #[test]
    fn stale_directories_go_and_live_ones_stay() {
        let root = std::env::temp_dir().join(format!("cordialhost-devctl-{}", std::process::id()));
        let parent = root.join("rosemary");
        for name in ["devctl-1", "devctl-2", "devctl-3", "other"] {
            std::fs::create_dir_all(parent.join(name)).unwrap();
        }
        sweep_stale(&parent.join("devctl-3"), |pid| pid == 2);
        assert!(!parent.join("devctl-1").exists());
        assert!(parent.join("devctl-2").exists());
        assert!(parent.join("devctl-3").exists());
        assert!(parent.join("other").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn screenshot_pixels_become_window_points() {
        assert_eq!(
            to_window((200.0, 100.0), (1280, 720), (2560, 1440)),
            (100.0, 50.0)
        );
        assert_eq!(to_window((3.0, 4.0), (0, 0), (0, 0)), (3.0, 4.0));
    }

    #[test]
    fn a_drag_ends_exactly_where_it_was_told() {
        let points = drag_points((0.0, 0.0), (10.0, -3.0), 3);
        assert_eq!(points.len(), 3);
        assert_eq!(*points.last().unwrap(), (10.0, -3.0));
        assert!((points[0].0 - 10.0 / 3.0).abs() < 1e-4);
    }

    #[test]
    fn every_precise_step_is_fractional_and_the_total_is_kept() {
        for (dx, dy, steps) in [(0.0, 3.0, 3), (0.0, -2.5, 10), (4.0, 0.0, 2), (0.0, 1.0, 1)] {
            let out = precise_steps(dx, dy, steps);
            assert_eq!(out.len(), steps as usize);
            for (x, y) in &out {
                assert!(
                    x.fract() != 0.0 || y.fract() != 0.0,
                    "{dx},{dy}/{steps}: {out:?}"
                );
            }
            let (tx, ty) = out.iter().fold((0.0, 0.0), |(a, b), (x, y)| (a + x, b + y));
            assert!((tx - dx).abs() < 0.01 && (ty - dy).abs() < 0.01, "{out:?}");
        }
    }

    #[test]
    fn characters_map_to_us_keys() {
        assert_eq!(typed('q'), Some((16, false)));
        assert_eq!(typed('Q'), Some((16, true)));
        assert_eq!(typed('1'), Some((2, false)));
        assert_eq!(typed('0'), Some((11, false)));
        assert_eq!(typed(')'), Some((11, true)));
        assert_eq!(typed('m'), Some((50, false)));
        assert_eq!(typed('l'), Some((38, false)));
        assert_eq!(typed(' '), Some((57, false)));
        assert_eq!(typed('é'), None);
        // And the scancodes the host's own key path gives those keys:
        // `SDL_SCANCODE_Q` and `SDL_SCANCODE_1`.
        assert_eq!(crate::scancode_from_gdk(16 + 8), 20);
        assert_eq!(crate::scancode_from_gdk(2 + 8), 30);
    }

    #[test]
    fn texels_come_out_rgb_whatever_the_order() {
        let bgra = [1, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(rgb_from(44, 2, 1, &bgra).unwrap(), vec![3, 2, 1, 7, 6, 5]);
        assert_eq!(rgb_from(37, 2, 1, &bgra).unwrap(), vec![1, 2, 3, 5, 6, 7]);
        // Red full in A2B10G10R10 is the low ten bits.
        let red = 0x3ffu32.to_le_bytes();
        assert_eq!(rgb_from(64, 1, 1, &red).unwrap(), vec![255, 0, 0]);
        assert_eq!(rgb_from(58, 1, 1, &red).unwrap(), vec![0, 0, 255]);
        assert!(rgb_from(44, 2, 2, &bgra).is_err(), "short");
        assert!(rgb_from(97, 1, 1, &red).is_err(), "half floats");
    }

    #[test]
    fn a_png_has_its_signature_header_and_a_valid_stream() {
        let rgb: Vec<u8> = (0..2 * 3 * 3).map(|i| i as u8).collect();
        let png = encode_png(3, 2, &rgb);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 3);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 2);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
        // The image data inflates back to the filtered rows.
        let idat_len = u32::from_be_bytes(png[33..37].try_into().unwrap()) as usize;
        assert_eq!(&png[37..41], b"IDAT");
        let mut inflated = Vec::new();
        std::io::Read::read_to_end(
            &mut flate2::read::ZlibDecoder::new(&png[41..41 + idat_len]),
            &mut inflated,
        )
        .unwrap();
        assert_eq!(inflated.len(), 2 * (1 + 9));
        assert_eq!(&inflated[1..10], &rgb[..9]);
    }

    #[test]
    fn info_keeps_cordials_fields_first() {
        let line = info_line(&Facts {
            presents: 9,
            extent: (640, 360),
            pid: 5,
            ..Facts::default()
        });
        assert!(
            line.starts_with("ok presents=9 accepted=0 extent=640x360 pid=5 "),
            "{line}"
        );
        assert!(line.contains(" capture=none "), "{line}");
    }
}
