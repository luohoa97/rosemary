# Development control surface

A Unix socket in the running game that an agent or a script can use to take
screenshots of what the game presented and to drive its input, without a
person at the keyboard. It is the same surface Cordial's Android runtime has
(Cordial's ADR-019), on the same wire, so Cordial's `tools/cordial-mcp.py`
attaches to it as well as `tools/rosemary-mcp.py` does.

It is off unless asked for, and is meant for development only.

## Turning it on

Set any of `ROSEMARY_DEV_CONTROL`, `ROSEMARY_CONTROL` or `CORDIAL_DEV_CONTROL`
to something other than `0`. Cordial's `just dev` and `just client` set
`CORDIAL_DEV_CONTROL=1` already, so a Rosemary game started from them has it
when the launcher passes its environment on. A helper app inside the player's
bundle (`RobloxMenuBar.app`) never opens one.

The socket is
`$XDG_DATA_HOME/cordial/rosemary/devctl-<pid>/devctl.sock`
(`~/.local/share/...` without `XDG_DATA_HOME`), or exactly
`ROSEMARY_DEV_CONTROL_SOCKET`. The game says where on stderr:

```
rosemary: devctl: listening on /home/you/.local/share/cordial/rosemary/devctl-4242/devctl.sock
```

Directories of processes that have gone are removed when the next one starts.

## Attaching an agent

```sh
claude mcp add rosemary -- python3 tools/rosemary-mcp.py
```

It picks the newest socket by itself. `--socket <path>` names one, and
`--root <dir>` searches somewhere other than `$XDG_DATA_HOME/cordial/rosemary`.
The tools are `rosemary_screenshot`, `rosemary_info`, `rosemary_click`,
`rosemary_rclick`, `rosemary_move`, `rosemary_button`, `rosemary_drag`,
`rosemary_key`, `rosemary_text`, `rosemary_scroll`, `rosemary_pscroll`,
`rosemary_window`, `rosemary_windows`, `rosemary_target`, `rosemary_textbox`,
`rosemary_pointer`, `rosemary_focus`, `rosemary_fullscreen`, `rosemary_quit`,
`rosemary_trace`, `rosemary_fps`, `rosemary_backtrace` and
`rosemary_debugger`.

## The wire

One line in, one line out: `ok ...` or `err <why>`. By hand:

```sh
sock=$(ls -t ~/.local/share/cordial/rosemary/devctl-*/devctl.sock | head -1)
echo info | socat - UNIX-CONNECT:$sock
echo 'screenshot /tmp/frame.png' | socat - UNIX-CONNECT:$sock
echo 'drag 640 360 840 360' | socat - UNIX-CONNECT:$sock
```

Coordinates are screenshot pixels, top-left origin. Buttons are SDL's: 1 left,
2 middle, 3 right (Cordial's Android verbs number the right button 2). Keys are
Linux evdev codes; modifiers are `SDL_Keymod` bits.

| Verb | Does |
|---|---|
| `info` | `presents`, `accepted`, `extent`, `pid`, then `readback_presents`, `pump_age_ms`, `hosted`, `window_id`, `size`, `pixels`, `fullscreen`, `capture` (the pointer lock's phase), `captured`, `overscan`, `header`, `active`, `windows`, `trace` |
| `screenshot <path>` | the next frame presented to the game's window, read out of its swapchain, as a PNG |
| `move <x> <y>` | pointer motion |
| `click <x> <y> [button] [clicks]`, `rclick <x> <y>` | move, press, release |
| `down`/`up <x> <y> [button]` | one press or release |
| `drag <x1> <y1> <x2> <y2> [button=3] [steps=20] [ms=16]` | press, move in steps, release; says how many steps went through the host's pointer capture (`captured=`) and how many as plain motion (`absolute=`) |
| `key down\|up <evdev> [mods]`, `tap <evdev> [mods]` | a key, as the host's own key path reports it |
| `text <string>` | each character as the US key that types it, with its text |
| `scroll <x> <y> <dy> [dx]` | wheel notches; positive is away from the user |
| `pscroll <x> <y> <dy> [dx] [steps=10]` | a touchpad scroll, with phases |
| `window`, `windows` | the target window and the host window, or all of them |
| `target <id\|auto>` | send input to another SDL window |
| `textbox` | whether the window wants text, and the editor area it gave the input method; never the text |
| `pointer` | the capture's phase, SDL's relative mode, both pointers |
| `focus [on\|off]` | tell the window it has the keyboard |
| `fullscreen [on\|off\|toggle]`, `windowed` | through the host window when hosted |
| `quit` | as the host's Ctrl+Q: the program is told it terminates |
| `trace [on\|off]` | `ROSEMARY_TRACE_HOST`, in the running game |

## What will bite

- A window that presents by CPU readback rather than through Vulkan is never
  captured: `screenshot` times out after five seconds and says so.
- Input goes to appkit's own event delivery (the path `ROSEMARY_DEBUG_INPUT`
  scripts take), never the compositor's, so it does not move the real cursor.
  Once devctl has moved the pointer, `+[NSEvent mouseLocation]` answers where
  devctl put it until the real mouse moves again. A pointer capture the compositor never confirms still takes
  `drag` motion, because the host has asked for the lock (`capture=Requested`
  in `info`); a real drag in that state would not.
- Replies that need the game's main thread (`window`, `fullscreen`, `drag`,
  ...) wait three seconds for the event pump. An error that the pump did not
  run is itself the reading of a wedged main thread.
