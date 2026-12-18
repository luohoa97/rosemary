#!/usr/bin/env python3
"""Rosemary Development MCP -- drive and inspect a running Rosemary game from an agent.

Cordial's `tools/cordial-mcp.py` (GPL-3.0, same authors), pointed at
Rosemary's control socket (`crates/rosemary/src/devctl.rs`, wire in
`crates/cordialhost/src/devctl.rs`). Why either exists, in one sentence: a
hosted game could otherwise only be checked by a person looking at the window
and describing it, and nothing on the host can photograph a Wayland window.

Screenshots come out of Rosemary's own Vulkan swapchain, so they are what the
game presented whatever covers the window. Input goes into SDL's event queue
for the game's window, never the compositor's: anything injected there lands
on whatever has focus, which is the developer's own session.

Run the game with ROSEMARY_DEV_CONTROL=1 (or CORDIAL_DEV_CONTROL=1, which
Cordial's `just dev` sets) and register this once:

    claude mcp add rosemary -- python3 tools/rosemary-mcp.py

It finds the newest socket under $XDG_DATA_HOME/cordial/rosemary itself.
Coordinates are screenshot pixels, top-left origin.

No third-party dependencies, as a debugging aid that needs its own virtualenv
is one more thing to be broken when you are already stuck.
"""

import base64
import glob
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time

PROTOCOL_VERSION = "2024-11-05"


def log(msg):
    """Diagnostics go to stderr; stdout is the protocol and must stay clean."""
    print(f"[rosemary-mcp] {msg}", file=sys.stderr, flush=True)


def default_root():
    data = os.environ.get("XDG_DATA_HOME") or os.path.expanduser("~/.local/share")
    return os.path.join(data, "cordial", "rosemary")


# --------------------------------------------------------------- the socket

class Rosemary:
    """One line in, one line out, against Rosemary's `devctl` socket."""

    def __init__(self, path=None, root=None):
        self.explicit = path
        self.root = root or default_root()

    def find_socket(self):
        if self.explicit:
            return self.explicit if os.path.exists(self.explicit) else None
        # Newest wins: a process that was killed leaves its directory until
        # the next Rosemary sweeps it, and the one worth talking to is the
        # one most recently bound.
        found = glob.glob(os.path.join(self.root, "devctl-*", "devctl.sock"))
        found = [p for p in found if os.path.exists(p)]
        if not found:
            return None
        return max(found, key=lambda p: os.stat(p).st_mtime)

    def send(self, line, timeout=10.0):
        path = self.find_socket()
        if not path:
            raise RuntimeError(
                "no Rosemary devctl socket found. Start the game with ROSEMARY_DEV_CONTROL=1 "
                f"(or CORDIAL_DEV_CONTROL=1), or pass --socket. Searched under {self.root}"
            )
        s = socket.socket(socket.AF_UNIX)
        s.settimeout(timeout)
        try:
            s.connect(path)
            s.sendall((line + "\n").encode())
            buf = b""
            while not buf.endswith(b"\n"):
                chunk = s.recv(65536)
                if not chunk:
                    break
                buf += chunk
        finally:
            s.close()
        reply = buf.decode(errors="replace").strip()
        if reply.startswith("err "):
            raise RuntimeError(reply[4:])
        return reply[3:].strip() if reply.startswith("ok") else reply

    def pid(self):
        """The pid, from `info`, so the debugger tools need no separate search."""
        for field in self.send("info").split():
            if field.startswith("pid="):
                return int(field.split("=", 1)[1])
        raise RuntimeError("info did not report a pid")


# ------------------------------------------------------------------- debugger

# Preference order, and the paths each may live at. Homebrew first because this
# host is immutable ostree and that is the route that works without a reboot.
DEBUGGERS = (
    ("lldb", ("/home/linuxbrew/.linuxbrew/bin/lldb", "lldb")),
    ("gdb", ("/home/linuxbrew/.linuxbrew/bin/gdb", "gdb")),
)


def resolve_debugger(candidates):
    """First of `candidates` that exists, as an absolute path, or None."""
    for c in candidates:
        found = shutil.which(c) or (c if os.path.exists(c) else None)
        if found:
            return found
    return None


def debugger():
    """Which debugger to drive, and where it is.

    lldb first, as Cordial's MCP chooses: it is the toolchain Cordial already
    needs, and matching it avoids a second debug-info reader to keep happy.
    It is **not** chosen for speed: attach-and-backtrace was measured at 1.63
    and 1.56 seconds against gdb's 1.64 and 1.65 on this host, which is noise,
    and both resolved Cordial frames to file and line equally well. Anyone
    repeating that measurement should expect a tie rather than a win.

    Homebrew paths first because that is the only route that works here. The
    host is immutable ostree, so `dnf install` needs rpm-ostree and a reboot,
    and a containerised debugger cannot attach at all: rootless podman puts the
    tracer in a user namespace that is not an ancestor of the tracee's, which
    no combination of --privileged, --pid=host and SYS_PTRACE repairs.
    """
    for kind, cands in DEBUGGERS:
        found = resolve_debugger(cands)
        if found:
            return kind, found
    return None, None


def run_debugger(pid, commands, timeout=60, kind_hint=None):
    """Run a batch of debugger commands against a live pid and return the text.

    `commands` are that debugger's own commands. The canned tools below phrase
    theirs for whichever one is present; anything passed straight through by
    `rosemary_debugger` is the caller's to get right.
    """
    kind, path = debugger()
    # `kind_hint` was accepted and ignored until 2026-08-22, when `tool_backtrace`
    # needed to ask for gdb specifically after lldb returned a stack it could not
    # unwind. Honoured now: name a debugger and you get that one, or a plain
    # refusal saying it is absent -- never a silent substitution, because a
    # caller asking for a particular debugger is doing so precisely because the
    # other one just failed it.
    if kind_hint and kind_hint != kind:
        wanted = dict(DEBUGGERS).get(kind_hint)
        found = resolve_debugger(wanted) if wanted else None
        if not found:
            return f"{kind_hint} was asked for specifically and is not available here"
        kind, path = kind_hint, found
    if not path:
        return (
            "No debugger found. On this host the working route is Homebrew, which needs "
            "neither root nor a reboot:\n    brew install llvm    # lldb\n"
            "Do not try rpm-ostree (needs a reboot) or a container (cannot ptrace across "
            "a rootless user namespace)."
        )
    if kind == "lldb":
        argv = [path, "-p", str(pid), "-b"]
        for c in commands:
            argv += ["-o", c]
    else:
        argv = [path, "-p", str(pid), "-batch", "-ex", "set pagination off"]
        for c in commands:
            argv += ["-ex", c]
    try:
        r = subprocess.run(argv, capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        return f"{kind} timed out after {timeout}s"
    out = (r.stdout or "") + (r.stderr or "")
    # Both narrate every thread they attach to; that is never the answer and it
    # buries the part that is.
    noise = ("[New LWP", "[Thread ", "warning: ", "Using host libthread_db")
    keep = [l for l in out.split("\n") if not l.startswith(noise)]
    return f"({kind})\n" + ("\n".join(keep).strip() or "(no output)")


def backtrace_command(frames):
    """The all-threads backtrace, phrased for whichever debugger is present."""
    kind, _ = debugger()
    return (
        [f"thread backtrace all -c {frames}"] if kind == "lldb" else [f"thread apply all bt {frames}"]
    )




# ------------------------------------------------------------------ tools

def shrink_png(path, max_width=900):
    """Return (base64, mime) for the image, downscaled if ImageMagick is here,
    or the file as it is when it is small enough to send whole."""
    magick = shutil.which("magick") or shutil.which("convert")
    if magick:
        fd, tmp = tempfile.mkstemp(suffix=".png")
        os.close(fd)
        try:
            subprocess.run(
                [magick, path, "-resize", f"{max_width}x>", "-strip", tmp],
                capture_output=True, timeout=30,
            )
            if os.path.getsize(tmp) > 0:
                with open(tmp, "rb") as f:
                    return base64.b64encode(f.read()).decode(), "image/png"
        except Exception:
            pass
        finally:
            os.unlink(tmp)
    # Rosemary deflates its PNGs, so a 1280x720 frame is usually well under
    # this without a scaler.
    if os.path.getsize(path) <= 1_500_000:
        with open(path, "rb") as f:
            return base64.b64encode(f.read()).decode(), "image/png"
    return None, None


def point_props(extra=None):
    props = {"x": {"type": "number"}, "y": {"type": "number"}}
    props.update(extra or {})
    return props


TOOLS = [
    {
        "name": "rosemary_screenshot",
        "description": (
            "Capture the frame the game last presented, read out of Rosemary's own Vulkan "
            "swapchain: what the game drew, unaffected by other windows covering it or the "
            "window being off-screen. Returns the image inline plus the path. Coordinates "
            "for the input tools are this image's pixels. If no frame arrives, the reply says "
            "so with the present counts, and a count that does not move is a wedged game."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Where to write the PNG. Default: a temporary file."},
                "inline": {"type": "boolean", "description": "Return the image in the result too. Default true."},
            },
        },
    },
    {
        "name": "rosemary_info",
        "description": (
            "Live counters and window facts: presents (Vulkan WSI) and readback_presents, commands "
            "accepted, swapchain extent, pid, pump_age_ms (how long since the program's event pump "
            "last ran), hosted, the target window's id/size/pixels/fullscreen, the pointer capture "
            "phase (Free/Requested/Locked/Paused) and which window is captured, overscan, header, "
            "active, window count, trace. Call twice a few seconds apart: presents fixed is a "
            "wedged renderer, pump_age_ms growing is a wedged main thread."
        ),
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "rosemary_window",
        "description": "The input target's window: SDL id, size, pixels, density, fullscreen, relative mode, and when hosted the host window's fullscreen, overscan, header, active, canvas and title.",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "rosemary_windows",
        "description": "Every window the program has, with SDL id, size, title and which one input goes to.",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "rosemary_target",
        "description": "Send input (and screenshots) to this SDL window id from now on, or window_id=0 for the game's window again.",
        "inputSchema": {
            "type": "object",
            "properties": {"window_id": {"type": "integer"}},
            "required": ["window_id"],
        },
    },
    {
        "name": "rosemary_click",
        "description": (
            "Click at a point: a move, then press and release. Buttons are SDL's: 1 left, "
            "2 middle, 3 right. Take a screenshot first and read the point off it."
        ),
        "inputSchema": {
            "type": "object",
            "properties": point_props({
                "button": {"type": "integer", "description": "1 left, 2 middle, 3 right. Default 1."},
                "clicks": {"type": "integer", "description": "1-3; 2 is a double click. Default 1."},
            }),
            "required": ["x", "y"],
        },
    },
    {
        "name": "rosemary_rclick",
        "description": "Right-click at a point (button 3).",
        "inputSchema": {"type": "object", "properties": point_props(), "required": ["x", "y"]},
    },
    {
        "name": "rosemary_move",
        "description": "Move the pointer to a point without pressing anything.",
        "inputSchema": {"type": "object", "properties": point_props(), "required": ["x", "y"]},
    },
    {
        "name": "rosemary_button",
        "description": "Press or release one button at a point, for a drag the canned tool does not cover.",
        "inputSchema": {
            "type": "object",
            "properties": point_props({
                "down": {"type": "boolean"},
                "button": {"type": "integer", "description": "Default 1."},
            }),
            "required": ["x", "y", "down"],
        },
    },
    {
        "name": "rosemary_drag",
        "description": (
            "Press at (x1,y1), move to (x2,y2) in steps a frame apart, release. Default button 3, "
            "the camera drag. While the host holds the pointer capture the motion goes through "
            "the host's own relative-motion path, as a real camera drag does; otherwise as "
            "absolute motion. The reply counts which (captured=/absolute=) and the capture phase "
            "at the end: all absolute while the game wanted the camera means the capture never engaged."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "x1": {"type": "number"}, "y1": {"type": "number"},
                "x2": {"type": "number"}, "y2": {"type": "number"},
                "button": {"type": "integer", "description": "Default 3."},
                "steps": {"type": "integer", "description": "1-1000. Default 20."},
                "interval_ms": {"type": "integer", "description": "0-1000. Default 16."},
            },
            "required": ["x1", "y1", "x2", "y2"],
        },
    },
    {
        "name": "rosemary_key",
        "description": (
            "Press and release one key by Linux evdev keycode (KEY_W 17, KEY_ENTER 28, KEY_ESC 1, "
            "KEY_SPACE 57), turned into SDL's scancode the way the host's own key path does. "
            "modifiers are SDL_Keymod bits (LSHIFT 0x1, LCTRL 0x40, LALT 0x100, LGUI 0x400)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "code": {"type": "integer"},
                "modifiers": {"type": "integer"},
                "hold": {"type": "boolean", "description": "Press without releasing."},
                "release": {"type": "boolean", "description": "Release a key held earlier."},
            },
            "required": ["code"],
        },
    },
    {
        "name": "rosemary_text",
        "description": (
            "Type a string: each character as the US key that types it, with the text it commits "
            "when the window has asked for text, as a keystroke arrives. Characters no US key "
            "types are committed as text alone."
        ),
        "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]},
    },
    {
        "name": "rosemary_scroll",
        "description": "Wheel notches at a point. Positive dy is away from the user. Whole notches are a stepped wheel.",
        "inputSchema": {
            "type": "object",
            "properties": point_props({"dy": {"type": "number"}, "dx": {"type": "number"}}),
            "required": ["x", "y", "dy"],
        },
    },
    {
        "name": "rosemary_pscroll",
        "description": "A touchpad scroll: dy (and dx) notches spread over steps fractional events 16 ms apart, so the program sees scroll phases.",
        "inputSchema": {
            "type": "object",
            "properties": point_props({
                "dy": {"type": "number"}, "dx": {"type": "number"},
                "steps": {"type": "integer", "description": "Default 10."},
            }),
            "required": ["x", "y", "dy"],
        },
    },
    {
        "name": "rosemary_textbox",
        "description": (
            "Whether the target window has asked for text input, and the editor area and caret "
            "the program last gave the input method. The text itself is the program's and is not read."
        ),
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "rosemary_pointer",
        "description": "The pointer capture: phase, captured window and cursor point, SDL relative mode, SDL's and the pushed pointer, and whether the lock goes on the toplevel.",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "rosemary_focus",
        "description": "Tell the window it has (or has lost) keyboard focus, as the host does when its window is activated. For a host window that is not the active one.",
        "inputSchema": {"type": "object", "properties": {"on": {"type": "boolean"}}},
    },
    {
        "name": "rosemary_fullscreen",
        "description": "Full screen on, off, or toggle, through the host window when hosted (as its own button does), otherwise SDL.",
        "inputSchema": {"type": "object", "properties": {"mode": {"type": "string", "enum": ["on", "off", "toggle"]}}},
    },
    {
        "name": "rosemary_quit",
        "description": "End the program the way the host's Ctrl+Q does: it is told it is terminating, not asked.",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "rosemary_trace",
        "description": "Turn ROSEMARY_TRACE_HOST on or off in the running game, or say which it is. The trace goes to the game's stderr.",
        "inputSchema": {"type": "object", "properties": {"on": {"type": "boolean"}}},
    },
    {
        "name": "rosemary_fps",
        "description": (
            "Drive pointer motion for the whole window and count presents across it, reporting the "
            "present rate beside the input rate. A rate taken without input is not a frame rate."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "seconds": {"type": "number", "description": "Default 10."},
                "input_hz": {"type": "number", "description": "Default 60."},
            },
        },
    },
    {
        "name": "rosemary_backtrace",
        "description": (
            "Attach a debugger and dump every thread's stack, with the process CPU beside it: a "
            "spinning thread and a blocked one give identical stacks, and only the CPU tells them apart."
        ),
        "inputSchema": {"type": "object", "properties": {"frames": {"type": "integer", "description": "Default 12."}}},
    },
    {
        "name": "rosemary_debugger",
        "description": "Run debugger commands against the running process in batch (lldb when present, gdb otherwise; the reply says which).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "commands": {"type": "array", "items": {"type": "string"}},
                "timeout": {"type": "integer", "description": "Seconds. Default 60."},
            },
            "required": ["commands"],
        },
    },
]


def text(s):
    return [{"type": "text", "text": s}]


def tool_screenshot(c, args):
    path = args.get("path")
    if not path:
        fd, path = tempfile.mkstemp(prefix="rosemary-", suffix=".png")
        os.close(fd)
    desc = c.send(f"screenshot {path}", timeout=15)
    content = text(f"captured {desc}")
    if args.get("inline", True):
        data, mime = shrink_png(path)
        if data:
            content.append({"type": "image", "data": data, "mimeType": mime})
        else:
            content[0]["text"] += "\n(too large to send without a scaler; the image is on disk only)"
    return content


def fmt(v):
    return repr(float(v))


def tool_click(c, args):
    b = int(args.get("button", 1))
    n = int(args.get("clicks", 1))
    return text(c.send(f"click {fmt(args['x'])} {fmt(args['y'])} {b} {n}") or "ok")


def tool_button(c, args):
    verb = "down" if args["down"] else "up"
    return text(c.send(f"{verb} {fmt(args['x'])} {fmt(args['y'])} {int(args.get('button', 1))}") or "ok")


def tool_drag(c, args):
    line = (f"drag {fmt(args['x1'])} {fmt(args['y1'])} {fmt(args['x2'])} {fmt(args['y2'])} "
            f"{int(args.get('button', 3))} {int(args.get('steps', 20))} {int(args.get('interval_ms', 16))}")
    steps, interval = int(args.get("steps", 20)), int(args.get("interval_ms", 16))
    return text(c.send(line, timeout=10 + steps * interval / 1000.0))


def tool_key(c, args):
    code, mods = int(args["code"]), int(args.get("modifiers", 0))
    if args.get("hold"):
        c.send(f"key down {code} {mods}")
        return text(f"holding evdev {code}")
    if args.get("release"):
        c.send(f"key up {code} {mods}")
        return text(f"released evdev {code}")
    c.send(f"tap {code} {mods}")
    return text(f"tapped evdev {code}")


def tool_text(c, args):
    # One command per line: a newline in the payload would end it.
    payload = args["text"].replace("\n", " ")
    return text(c.send(f"text {payload}"))


def tool_scroll(c, args):
    return text(c.send(f"scroll {fmt(args['x'])} {fmt(args['y'])} {fmt(args['dy'])} {fmt(args.get('dx', 0))}") or "ok")


def tool_pscroll(c, args):
    return text(c.send(
        f"pscroll {fmt(args['x'])} {fmt(args['y'])} {fmt(args['dy'])} {fmt(args.get('dx', 0))} "
        f"{int(args.get('steps', 10))}") or "ok")


def tool_target(c, args):
    wid = int(args["window_id"])
    return text(c.send(f"target {wid if wid else 'auto'}"))


def on_off(args, key="on", default=True):
    return "on" if args.get(key, default) else "off"


def tool_trace(c, args):
    return text(c.send("trace" if "on" not in args else f"trace {on_off(args)}"))


def simple(verb):
    return lambda c, args: text(c.send(verb))


def tool_windows(c, args):
    return text(c.send("windows").replace(" | ", "\n"))


def process_cpu(pid, window=1.0):
    """Percent CPU over a short window.

    Returned beside every backtrace because a stack alone cannot tell a
    spinning pump from a blocked one -- they are byte-identical -- and reading
    that distinction backwards has already cost this project an afternoon.
    """
    def ticks():
        with open(f"/proc/{pid}/stat") as f:
            parts = f.read().rsplit(")", 1)[1].split()
        return int(parts[11]) + int(parts[12])
    hz = os.sysconf("SC_CLK_TCK")
    a = ticks(); t0 = time.monotonic()
    time.sleep(window)
    return 100.0 * ((ticks() - a) / hz) / (time.monotonic() - t0)


def unwound(out):
    """Whether a backtrace actually walked past the innermost frame.

    lldb terminates a stack silently rather than reporting that it could not
    unwind, and a one-frame answer looks like a real one to anybody skimming.
    On 2026-08-22 that nearly cost the diagnosis of a live freeze: every thread
    came back as

        frame #0: libc.so.6`__syscall_cancel_arch_end

    and nothing else. The engine was deadlocked between `AudioDevice::close`
    and PipeWire's thread loop, which is only visible three frames up.

    The cause is specific, and worth writing down because "lldb is broken" is
    the wrong lesson. lldb unwinds libc perfectly well from an ordinary
    address: a `sleep(300)` stopped at `__internal_syscall_cancel+126` gives
    five correct frames, one more than gdb managed on the same process. What
    it cannot do is unwind from `__syscall_cancel_arch_end+0` -- a bare,
    zero-size label marking the end of the cancellable-syscall region. At
    offset zero of a symbol with no size there are no function bounds and so no
    unwind plan, and the walk stops. gdb gets past it on its own heuristics.

    Neither debuginfod nor glibc debuginfo is the difference: gdb reports
    debuginfod off, this host has no glibc debuginfo installed, and gdb still
    unwound from `.eh_frame` alone.
    """
    return sum(1 for l in out.split("\n") if "frame #" in l or l.lstrip().startswith("#")) > 2


def tool_backtrace(c, args):
    pid = c.pid()
    frames = int(args.get("frames", 12))
    cpu = process_cpu(pid)
    kind, _ = debugger()
    out = run_debugger(pid, backtrace_command(frames))

    # lldb stays the default, as in Cordial's MCP. But a stack that did not unwind is not
    # an answer, and handing one back as though it were is exactly the broken
    # instrument this whole tool exists to stop. Retry rather than report it.
    fallback = ""
    if kind == "lldb" and not unwound(out):
        second = run_debugger(pid, [f"thread apply all bt {frames}"], kind_hint="gdb")
        if unwound(second):
            fallback = (
                "\nlldb returned a stack it could not unwind (see `unwound`'s note: a return "
                "address landing on a zero-size label has no unwind plan). Retried with gdb, "
                "which walked it. The lldb attempt follows the gdb one below.\n"
            )
            return [{"type": "text", "text": (
                f"pid {pid}, {cpu:.1f}% CPU over one second.\n"
                "Compare it with the stacks: a thread spinning and a thread blocked give "
                "the same frames, and only the CPU tells them apart.\n"
                + fallback + "\n" + second + "\n\n--- lldb's truncated attempt ---\n" + out
            )}]
        fallback = ("\nlldb could not unwind this stack and gdb did no better, so the frames "
                    "below are all there are -- treat them as incomplete, not as the answer.\n")

    header = (
        f"pid {pid}, {cpu:.1f}% CPU over one second.\n"
        "Compare it with the stacks: a thread spinning and a thread blocked give "
        "the same frames, and only the CPU tells them apart.\n"
        + fallback
    )
    return [{"type": "text", "text": header + "\n" + out}]


def tool_gdb(c, args):
    pid = c.pid()
    return [{"type": "text", "text": run_debugger(pid, list(args["commands"]), int(args.get("timeout", 60)))}]




def tool_fps(c, args):
    """Drive input across the whole window, then divide presents by wall time.

    Motion is a small square rather than one point repeated, because a move
    to where the pointer already is reports that it did not move.
    """
    seconds = float(args.get("seconds", 10))
    hz = float(args.get("input_hz", 60))
    w, h = 640, 360

    def field(name):
        for f in c.send("info").split():
            if f.startswith(name + "="):
                return f.split("=", 1)[1]
        return None

    extent = field("extent")
    try:
        ew, eh = (int(v) for v in extent.split("x"))
        if ew and eh:
            w, h = ew // 2, eh // 2
    except Exception:
        pass

    start = int(field("presents") or 0)
    t0 = time.monotonic()
    sent = 0
    step = 1.0 / hz if hz > 0 else 0
    box = [(w - 40, h - 40), (w + 40, h - 40), (w + 40, h + 40), (w - 40, h + 40)]
    while time.monotonic() - t0 < seconds:
        x, y = box[sent % 4]
        try:
            c.send(f"move {x} {y}", timeout=5)
            sent += 1
        except Exception:
            break
        if step:
            time.sleep(step)
    elapsed = time.monotonic() - t0
    end = int(field("presents") or 0)
    fps = (end - start) / elapsed if elapsed > 0 else 0.0
    input_hz = sent / elapsed if elapsed > 0 else 0.0
    verdict = ""
    if fps < 2.0:
        verdict = "\nAlmost no presents with input flowing: take rosemary_info twice and a backtrace."
    elif input_hz < 5:
        verdict = "\nInput barely moved, so this number is not a frame rate."
    return text(
        f"{fps:.1f} presents/s over {elapsed:.1f}s, with input driven at {input_hz:.1f}/s "
        f"throughout ({end - start} presents, {sent} motions).{verdict}"
    )


HANDLERS = {
    "rosemary_screenshot": tool_screenshot,
    "rosemary_info": simple("info"),
    "rosemary_window": simple("window"),
    "rosemary_windows": tool_windows,
    "rosemary_target": tool_target,
    "rosemary_click": tool_click,
    "rosemary_rclick": lambda c, a: text(c.send(f"rclick {fmt(a['x'])} {fmt(a['y'])}") or "ok"),
    "rosemary_move": lambda c, a: text(c.send(f"move {fmt(a['x'])} {fmt(a['y'])}") or "ok"),
    "rosemary_button": tool_button,
    "rosemary_drag": tool_drag,
    "rosemary_key": tool_key,
    "rosemary_text": tool_text,
    "rosemary_scroll": tool_scroll,
    "rosemary_pscroll": tool_pscroll,
    "rosemary_textbox": simple("textbox"),
    "rosemary_pointer": simple("pointer"),
    "rosemary_focus": lambda c, a: text(c.send(f"focus {on_off(a)}")),
    "rosemary_fullscreen": lambda c, a: text(c.send(f"fullscreen {a.get('mode', 'toggle')}")),
    "rosemary_quit": simple("quit"),
    "rosemary_trace": tool_trace,
    "rosemary_fps": tool_fps,
    "rosemary_backtrace": tool_backtrace,
    "rosemary_debugger": tool_gdb,
}


# ----------------------------------------------------------------- protocol

def main():
    sock = None
    root = None
    argv = sys.argv[1:]
    for i, a in enumerate(argv):
        if a == "--socket" and i + 1 < len(argv):
            sock = argv[i + 1]
        elif a == "--root" and i + 1 < len(argv):
            root = argv[i + 1]
    rosemary = Rosemary(sock, root)
    log(f"ready; searching {rosemary.root}")

    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except json.JSONDecodeError:
            continue
        method, rid = req.get("method"), req.get("id")

        if method == "initialize":
            result = {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "rosemary-dev", "version": "0.1.0"},
            }
        elif method == "tools/list":
            result = {"tools": TOOLS}
        elif method == "tools/call":
            name = req["params"]["name"]
            args = req["params"].get("arguments") or {}
            handler = HANDLERS.get(name)
            if not handler:
                result = {"content": text(f"unknown tool {name}"), "isError": True}
            else:
                try:
                    result = {"content": handler(rosemary, args)}
                except Exception as e:
                    # A tool error rather than a protocol error, so the agent
                    # sees the reason: "no socket" and "the pump is wedged" are
                    # both findings.
                    result = {"content": text(str(e)), "isError": True}
        elif rid is None:
            continue  # a notification, such as notifications/initialized
        else:
            result = {}

        if rid is not None:
            sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": rid, "result": result}) + "\n")
            sys.stdout.flush()


if __name__ == "__main__":
    main()
