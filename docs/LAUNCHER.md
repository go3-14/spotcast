# Launcher

The launcher is a small window (`spotcast-launcher`, a Tauri app in `app/`) that shows a
search box. It is started once and then kept alive and hidden, so showing it is only a map
call. Search results come in later issues; for now the window holds the input, an empty
results area and a footer.

## How it works

- **Window.** One window, `launcher`, created hidden at start: 760 by 520, no decorations,
  not resizable, not in the taskbar, transparent. The panel (border, 12 px radius) is
  drawn in CSS. Closing the window hides it; the program goes on.
- **Page first.** The page loads while the window is hidden and tells the program when it
  is ready (`page_ready`). A show asked for before that waits for it, so the first show
  never maps an empty window.
- **Control socket.** `launcher.sock`, next to the engine's `engine.sock` (same rules:
  `SPOTCAST_LAUNCHER_SOCKET`, otherwise `$XDG_RUNTIME_DIR/spotcast/`). It speaks JSON lines
  (`spotcast-proto::launcher`): requests `toggle`, `show`, `hide`, `quit`; replies
  `done` with `visible`, or `error`. A request line is at most 1 KiB, a connection lives at
  most 5 seconds, and at most 8 are served at once, so junk, huge lines and silent
  clients cannot block the launcher.
- **One launcher.** A lock file (`launcher.lock`) in the socket folder. A second
  `spotcast-launcher` sends `show` to the first and exits 0.
- **`spotcast toggle`.** Sends `toggle`. If nothing listens it starts `spotcast-launcher
  --show` (next to `spotcast`, otherwise on the `PATH`) with no stdio and exits. The new
  launcher opens as soon as its page is ready.
- **Show and hide rules** are in `app/src-tauri/src/machine.rs`, a state machine with no
  GTK or Tauri in it. Escape hides. Losing focus hides, except a focus loss that comes
  while the window is being shown (before focus was gained, within 400 ms; or within 50 ms
  of gaining it). A toggle within 300 ms after a focus loss hid the window counts as the
  "close" of that same key press and does not open the window again.
- **On show** the page focuses the input and selects its text. There is no animation.
- **Windows** builds, but says it is unsupported for now (no sockets, issue #38).

`SPOTCAST_LAUNCHER_TIMING=1` makes the launcher print to stderr, for each show,
`show mapped_ms=...` (from reading the request to `show()` returning) and
`show painted_ms=...` (to the first frame painted after it, reported by the page after two
`requestAnimationFrame` calls).

## Build

System packages (Debian and Ubuntu names; on Arch `webkit2gtk-4.1 gtk3 librsvg`):
`libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev libayatana-appindicator3-dev libsoup-3.0-dev
libjavascriptcoregtk-4.1-dev build-essential pkg-config`. Node 22 or newer.

```sh
cd app && npm ci && npm run build && cd ..
cargo build --release -p spotcast-launcher
```

Plain `cargo build` leaves the launcher out (`default-members`), so it needs no WebKit.
Put `spotcast-launcher` next to `spotcast`, or on your `PATH`. In `app/`: `npm test`,
`npm run lint` (`tsc --noEmit`).

## Hyprland

The window's class is `spotcast-launcher`. These rules were checked against Hyprland
0.56.2 (`hyprctl keyword windowrule ...` accepts each of them and rejects unknown names):

- `float`, `center`: a floating window in the middle of the monitor. Wayland programs
  cannot place themselves.
- `no_anim`: no open or close animation, so the launcher is there on the first frame.
- `no_shadow`, `border_size 0`: the panel draws its own border; a second one doubles it.
- `stay_focused` is deliberately left out. It stops other windows taking focus while the
  launcher is open, but the launcher already closes when it loses focus, and the rule
  would fight that.

`hyprland.conf`:

```
windowrule = match:class ^spotcast-launcher$, float on
windowrule = match:class ^spotcast-launcher$, center on
windowrule = match:class ^spotcast-launcher$, no_anim on
windowrule = match:class ^spotcast-launcher$, no_shadow on
windowrule = match:class ^spotcast-launcher$, border_size 0
bind = SUPER, SPACE, exec, spotcast toggle
```

Omarchy on Hyprland 0.56 (Lua, in `~/.config/hypr/apps.lua` or `bindings.lua`; the form is
the one used in `/usr/share/omarchy/default/hypr/apps/*.lua`):

```lua
o.window("^spotcast-launcher$", {
  float = true,
  center = true,
  no_anim = true,
  no_shadow = true,
  border_size = 0,
})
o.bind("SUPER + SPACE", "Spotcast", "spotcast toggle")
```

`SUPER + SPACE` may already be taken; use `o.rebind` or another key. Start the launcher
at login with `exec-once = spotcast-launcher` (Lua: `hl.exec_cmd("spotcast-launcher")`), so
that even the first toggle is fast; otherwise the first toggle starts it.

The Lua form was not run: the nested test below used the `hyprland.conf` form.

## Measuring

Never on your own session. Start a nested Hyprland with its own runtime folder:

```sh
R=/tmp/ov; mkdir -m 700 $R
env -u DISPLAY -u HYPRLAND_INSTANCE_SIGNATURE XDG_RUNTIME_DIR=$R \
  WAYLAND_DISPLAY=/run/user/$UID/wayland-1 Hyprland -c test.conf &
# clients:  XDG_RUNTIME_DIR=$R WAYLAND_DISPLAY=wayland-1 foot ...
# control:  XDG_RUNTIME_DIR=$R HYPRLAND_INSTANCE_SIGNATURE=<folder in $R/hypr> hyprctl ...
```

Start `foot`, then use a release build, `SPOTCAST_LAUNCHER_SOCKET` in the nested folder
and `SPOTCAST_LAUNCHER_TIMING=1`. Time from starting `spotcast toggle` to the compositor's
`openwindow` event (read from `.socket2.sock`) and to the launcher's `painted_ms` line;
check `hyprctl activewindow -j` after each open and close; send Escape with `wtype -k
Escape`; take a picture with `grim`.

### Results (release build, nested Hyprland 0.56.2, 20 open and close pairs)

| Step | Result |
| --- | --- |
| `spotcast toggle` to window mapped | median 6.4 ms, p95 9.0 ms, max 9.0 ms |
| `spotcast toggle` to first painted frame | median 23.9 ms, p95 27.0 ms, max 27.0 ms |
| `spotcast toggle` to window unmapped | median 3.9 ms, p95 5.6 ms, max 5.6 ms |
| Focused window while open | the launcher, 20 of 20 |
| Focused window after closing | the other window, 20 of 20 |
| Escape; losing focus | both hide, focus returns to the other window |
| Toggle right after a focus loss | stays closed |

Not under 100 ms: the very first show when the launcher is not running yet. `spotcast
toggle` then starts it, and the window was mapped after about 500 ms (one measurement).
Start the launcher at login to avoid that.

Memory with the window hidden after those runs: launcher 197 MB RSS (108 MB PSS), WebKit
web process 229 MB (143 MB), WebKit network process 104 MB (50 MB). Total 530 MB RSS, 301
MB PSS (shared pages counted once).

Caveats: the numbers are from a nested compositor, which draws into a window of the real
one; a real session may differ. `mapped_ms` printed by the launcher itself is not a good
measure of mapping, as `show()` returns before the compositor has mapped the window.
