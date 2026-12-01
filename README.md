# maverick

An X11 stacking and tiling window manager, written in Rust directly against
[`x11rb`](https://github.com/psychon/x11rb). No toolkit, no Xlib, no xcb.

Status: **early**. It starts, manages windows, tiles and stacks, draws its own
decorations and a top bar, and reads per-output scale. `docs/GAPS.md` is the
honest list of what is missing; read it before expecting a daily driver.

## What it is for

Three things it does differently from most window managers:

**It does not composite.** The compositor selection stays free, so the server
underneath keeps direct scanout, per-output variable refresh and HDR. A WM that
composites takes all three away. This one draws only its own windows.

**Scale is per output.** `DPI` from RandR is read per output (96 = 1x) and the
bar and decorations are rasterised at that scale. Same property the patched GTK
and Qt builds read, so the desktop chrome and the applications agree.

**Everything painted is vector.** SVG is rasterised by the WM at the target
size; text is rasterised the same way. Nothing is a stretched bitmap, which is
what makes fractional scales look right instead of fuzzy.

**The system tray speaks D-Bus, and that dependency is optional.** Tray icons
come from `org.kde.StatusNotifierItem`, which is what GTK3, Qt and Electron all
publish. `zbus` is pulled in only by the `tray` feature:

```toml
[features]
default = ["tray"]
tray = ["dep:zbus"]
```

Build with `--no-default-features` and the binary has no D-Bus dependency at
all; the tray module reports no items and nothing else changes.

## Build

```sh
cargo build --release                      # with the D-Bus tray
cargo build --release --no-default-features  # without any D-Bus dependency
cargo test
```

## Run

```sh
maverick              # reads $XDG_CONFIG_HOME/maverick/config.toml
maverick --list-plugins
maverick --log maverick=debug
```

It refuses to start if another window manager owns the display, and says so.

## Configure

`examples/config.toml` is fully commented and every key is optional. The parts
worth knowing:

```toml
[general]
workspaces = 4
default_layout = "stacking"   # or "tiling"
inner_gap = 6
outer_gap = 6

[bar]
height = 28                   # logical pixels
modules = ["start", "appmenu", "workspaces", "spacer", "status", "tray", "clock"]

# The bottom dock: pinned applications and open windows, with icons.
[dock]
height = 56
icon_size = 40
pinned = ["foot", "thunar", "firefox"]

[decorations]
title_height = 30
corner_radius = 8
buttons = ["minimize", "maximize", "close"]
```

Modules are listed by name and drawn in that order. Removing a name removes the
module; `[plugins] disabled = [...]` turns one off without editing the order.

Unknown keys are a startup error, so a typo names itself instead of quietly
doing nothing.

### Default keys

| keys | action |
|---|---|
| `super+Return` | spawn `foot` |
| `super+d` | launcher |
| `super+q` | close focused window |
| `super+space` | toggle stacking / tiling |
| `super+1` … `super+4` | workspace |
| `super+f` | fullscreen |
| `super+r` | reload config |

## Theme

Vector only. `themes/maverick` holds the default SVGs; point `[theme] name` at a
directory with the same file names to replace it. Colours are `#rrggbb` or
`#rrggbbaa`.

Translucency is drawn by the WM only when a compositor owns `_NET_WM_CM_S0`.
Without one, translucent colours are flattened to opaque: an alpha channel with
nothing behind it shows framebuffer garbage.

**Blur is the compositor's job.** This WM makes its surfaces translucent; what
blurs them is whatever compositor is running underneath.

## Documentation

* [`docs/DESIGN.md`](docs/DESIGN.md) — architecture and the reasoning behind it
* [`docs/GAPS.md`](docs/GAPS.md) — what is not implemented, and why

## What is in the box

| | |
|---|---|
| stacking and tiling | per workspace, `super+space` toggles |
| top bar | one per output, at that output's own scale |
| bottom dock | one per output; pinned and running applications, click to focus or minimize |
| decorations | SVG titlebar, rounded corners, configurable height and buttons |
| per-output scale | RandR `DPI` (96 = 1x), falling back to XSettings, X resources, `GDK_SCALE`, then 1x |
| system tray | StatusNotifierItem over D-Bus, optional |
| resize sync | `_NET_WM_SYNC_REQUEST`, so resizing does not tear |
| EWMH | client lists, active window, desktops, workarea, struts, fullscreen |

The session test in CI starts Xvfb, runs the WM against it, and asserts that it
owns the display, maps its surfaces, reserves stride in `_NET_WORKAREA`, and
reparents a client into a frame with `WM_STATE` and `_NET_FRAME_EXTENTS` set.

## Licence

MIT.
