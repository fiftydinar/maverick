# Design

## What this is

A stacking and tiling X11 window manager written directly against `x11rb`.
There is no toolkit: the protocol connection, the event loop, the decoration
rendering, the bar and the launcher are all this program.

The design is driven by three constraints taken from the rest of the desktop it
is meant to sit in:

1. **The server composites, the WM does not.** A window manager that also
   composites (`_NET_WM_CM_S0`) forces every client through its own pass and
   takes away direct scanout, per-output variable refresh and HDR from the
   server underneath. This WM never claims the compositor selection. It draws
   only its own surfaces: the bar, the launcher, and window decorations.
2. **Scale is read per output, not guessed.** The RandR output property `DPI`
   (96 = 1x) is the convention shared by the phoenix, XLibre and yserver
   servers and by the patched GTK and Qt builds. The WM reads the same property,
   so a bar, a decoration and a client agree on what 1x means.
3. **Everything painted is vector.** SVG is rasterised by the WM at the target
   size and scale; text is rasterised the same way. No bitmap asset is ever
   stretched, which is what makes fractional scales look right.

## Layout

```
src/
  main.rs      argument parsing, logging, startup
  config.rs    the TOML schema, with defaults and unknown-key rejection
  x11.rs       connection, atoms, per-output DPI, ARGB visual, keymap
  x11/atoms.rs every interned atom, generated from one table
  client.rs    a managed window: kind, hints, state, title
  wm.rs        policy: manage/unmanage, focus, stacking, EWMH, keys, events
  layout.rs    stacking and tiling arrangement, one function each
  decor.rs     decoration metrics and frame rendering
  theme.rs     SVG loading, rasterisation cache, colours
  text.rs      glyph rasterisation and blending
  bar.rs       the bar window, its modules, and the launcher
  plugins.rs   the catalogue the config is validated against
themes/        the default SVG assets
examples/      a commented configuration
```

### Coordinate model

The WM keeps two coordinate spaces and never mixes them:

* **logical**: what the config says (`title_height = 30`, `inner_gap = 6`).
* **device**: what the server sees, `logical * scale`.

`DecorMetrics::scaled` and `scaled_height` are the only places the multiply
happens. A decoration is rasterised at device size, a layout is computed in
device pixels, and a module measures itself in device pixels.

### Frames

`manage` reparents the client into a frame window, sets `_NET_FRAME_EXTENTS` so
clients can position shadows and popups, and records `WM_STATE`. The frame is a
real window with an alpha channel when the server has a 32-bit visual. The
client is offset inside it by the decoration metrics.

`unmanage` reverses this exactly, including reparenting back to the root before
destroying the frame; doing it in the other order leaves the client inside a
destroyed window.

A `ConfigureRequest` from a framed client is answered with the decoration
offset, not with the root coordinates in the request: once reparented, the
client's position inside the frame belongs to the decoration. Size changes are
honoured and the frame follows through `ConfigureNotify`. Applying the root
coordinates verbatim put clients that reposition themselves — Adobe Flash
Player is one — at `0,0` inside their frame, hiding the title bar under the
client.

The reparent itself happens at the decoration offset for the same reason, and
`_NET_WM_SYNC_REQUEST` has a one-second fallback: a client that never answers
the handshake is resized anyway rather than keeping a stale geometry. That is
what keeps dialogs whose client is slow to acknowledge from covering their own
title bar.

A title-bar drag takes an active pointer grab and suspends
focus-follows-mouse until the button is released. Without the grab the cursor
can outrun the frame, motion and release land on the window underneath, and the
window being moved can end up below the one it was dragged across. Release
re-focuses and raises the moved window.

A client-side-decorated window has no frame to press, so the same grab is
available through `_NET_WM_MOVERESIZE`: direction 8 moves, directions 0–7
resize. A modifier + right button is also grabbed on the root, which is the only
way to reach an edge when the press lands on a client's child window; the drag
resizes from the corner nearest the pointer. Size requests are clamped to the
work area, so a HiDPI-aware client that multiplies a stale saved geometry by its
scale cannot create a window larger than the screen.

Starting or ending a grab also makes the server emit enter and leave events with
a `NotifyGrab`/`NotifyUngrab` mode. Those are not the user moving the pointer,
so focus-follows-mouse ignores them. Otherwise an ungrab with the cursor over
the window underneath hands focus back to it and raises it over the window that
was just moved.

### Layout

`layout::arrange` returns `Vec<Placement>` for a workspace. Both modes go through
it, so the code that moves windows never branches on the mode:

* **stacking** keeps the client's own geometry, clamped to the work area, and
  rounds to the client's size increments.
* **tiling** computes a master column and a stack column from the work area,
  with gaps, and gives the last window in each column the remainder so rounding
  never leaves a seam.

Switching mode is per workspace (`super+space` by default), and the bar has a
`layout` module that shows which one is active.

The bar is laid out left to right. A `spacer` module is a flexible gap rather
than a zero-width entry: one spacer right-aligns the group after it, and two or
more put the group between the first and the last at the exact centre of the
bar. The default layout uses two spacers around the clock, which is why the
clock sits in the middle and the status group stays on the right edge.

### Damage

The WM owns only its own windows and does not track client damage. It repaints a
decoration when the focus changes, when the client resizes, when the title
changes, and on `Expose`. Client content is never copied or recomposited.

Two things keep a drag across another window from turning into a repaint storm.
A `ConfigureNotify` that only moves a framed client is ignored: its size did not
change, so the decoration is not redrawn. Frames also ask the server for
backing store, so a decoration covered by another window is restored by the
server instead of coming back as an `Expose` that costs a vector render and a
full-frame upload per motion event.

### Failure behaviour

* A second WM cannot start: `SUBSTRUCTURE_REDIRECT` fails with `BadAccess` and
  the error names the reason.
* No compositor: translucent colours are flattened to opaque, because an alpha
  channel with nothing behind it shows framebuffer garbage.
* No 32-bit visual: frames and the bar fall back to the root depth.
* No `DPI` property on any output: every output is 1x, and nothing else changes.
* Unknown config key: startup error naming the key, not a silently ignored line.
* A Wayland session above a nested display: clients the WM starts are pinned to
  X11 (`GDK_BACKEND=x11`, `QT_QPA_PLATFORM=xcb`, and the Wayland connection
  variables removed). A Wayland window would open on the host desktop, outside
  the display the WM manages, so it is not an option for a spawned client.

## Deliberate non-goals for now

* **Compositing.** See constraint 1. Blur and transparency are the compositor's
  job; this WM only makes its own surfaces translucent for a compositor to blur.
* **Bitmap themes.** Vector only, on purpose.
* **Complex text shaping.** Latin-style left-to-right coverage; see `GAPS.md`.

## Event loop

`Wm::run` drains the connection, updates the bar, flushes, and then blocks in
`poll(2)` on the connection's file descriptor with a one-second timeout. X
events wake it immediately; the timeout exists only for the clock and the
modules that refresh from outside X (tray, status). The old fixed 200 ms sleep
is gone: it added up to 200 ms to every key and pointer event, which made a
nested session feel slower than the server underneath it.
