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

**The system tray and the global menu bar speak D-Bus, and that dependency is
optional.** Tray icons come from `org.kde.StatusNotifierItem`, which is what GTK3,
Qt and Electron all publish. The menu bar comes from `org.gtk.Menus`, which is
what any `GtkApplication` publishes when it sets a menubar. Both are pure protocol:
no GTK, Qt or other toolkit is linked, and `zbus` is pulled in only by the two
features that need it:

```toml
[features]
default = ["tray", "appmenu"]
tray = ["dep:zbus"]
appmenu = ["dep:zbus"]
```

Build with `--no-default-features` and the binary has no D-Bus dependency at
all; the tray reports no items, the menu bar stays empty, and nothing else
changes.

**The global menu bar is real, not a mock.** The focused application's own
File / Edit / View hierarchy is read over `org.gtk.Menus` — the same path GNOME
Shell and Unity use — and its entries are invoked through `org.gtk.Actions`.
Nothing is guessed and no application is patched. `docs/GAPS.md` says exactly
which applications publish a menubar and which do not.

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
modules = ["start", "appmenu", "workspaces", "spacer", "clock", "spacer", "status", "tray"]

[bar.module_options.clock]
format = "%a %d %b %H:%M"     # any strftime format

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
A `spacer` is a flexible gap: one right-aligns what follows it, and two put the
group between them (the clock here) in the exact centre of the bar.

The clock's `format` is passed to `strftime`; `%a %d %b %H:%M` gives the local
weekday, date and time.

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
| `super+ctrl+h/l/j/k` | resize the focused window |
| `super` + right-drag | resize the window under the pointer from its nearest corner |
| `super+f` | fullscreen |
| `super+r` | reload config |

## Theme

Vector only. Each theme directory contains SVG assets and an optional
`theme.toml` palette. The selected theme's palette supplies the colors by
default; explicit `[theme]` color values override it. Point `[theme] name` at a
directory with the same asset names to replace it. Colors are `#rrggbb` or
`#rrggbbaa`.

The palette keys are `bar_background`, `bar_foreground`, `menu_background`,
`menu_foreground`, `accent`, `border`, and `background_opacity` under
`[colors]`; see [`themes/maverick/theme.toml`](themes/maverick/theme.toml) for
the shipped palette.

Shapes and geometry belong to the SVGs; colours a user may want to change belong
to the palette. An asset refers to a palette colour with a token such as
`fill="{{accent}}"` or `stroke="{{bar_foreground}}"`; `{{bar_alpha}}` and
`{{menu_alpha}}` expand to the alpha of those backgrounds. A theme that wants
its own artwork can use any SVG, and a palette override still recolours every
token without editing the artwork.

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
| per-output scale | RandR `DPI` (96 = 1x), falling back to XSettings, X resources, `GDK_SCALE`, the screen DPI, then 1x |
| status icons | Wi-Fi and Bluetooth; clicking Bluetooth toggles the rfkill switch |
| system tray | StatusNotifierItem over D-Bus, optional |
| global menu bar | the focused application's own menus, over `org.gtk.Menus`, optional |
| resize sync | `_NET_WM_SYNC_REQUEST`, so resizing does not tear |
| EWMH | client lists, active window, desktops, workarea, struts, fullscreen |

The session test in CI starts Xvfb, runs the WM against it, and asserts that it
owns the display, maps its surfaces, reserves stride in `_NET_WORKAREA`, and
reparents a client into a frame with `WM_STATE` and `_NET_FRAME_EXTENTS` set.

## Licence

MIT.
