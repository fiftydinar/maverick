# Gaps

What this build does not do, why, and what it would take. Written down so that
"not implemented" is a known state rather than a surprise.

## Requested, not yet implemented

### Global application menu (File / New / …)

There is no X11 protocol for a window manager to read another application's menu
bar. The options that exist:

| route | who supports it | state |
|---|---|---|
| D-Bus `com.canonical.AppMenu.Registrar` | GTK3 apps built with appmenu support, some Qt | not implemented |
| `_GTK_MENUBAR_OBJECT_PATH` X property | a subset of GTK3 apps | not implemented |
| GTK4 / Qt6 native menus | nothing exported | impossible without app cooperation |

So the `appmenu` module renders an entry list that is currently always empty. A
D-Bus provider is the only real path, and even then most modern applications
will not populate it. This is a property of the ecosystem, not of this WM.

### System tray: XEmbed

StatusNotifierItem over D-Bus is implemented (see below). The old XEmbed tray
(`_NET_SYSTEM_TRAY_S0`), which GTK2-era applications still use, is not: those
applications will not show an icon. Modern toolkits all speak SNI, so this
affects a shrinking set of programs.

### System tray: StatusNotifierItem limits

The watcher re-reads each item's properties on a timer rather than subscribing to
`PropertiesChanged`, and it does not open the item's `Menu` object: a right click
sends `ContextMenu` and the item positions its own menu, which works for
libdbusmenu-based items but means the WM never renders the menu itself.

Only the `Activate`, `SecondaryActivate` and `ContextMenu` calls are made. `Scroll`
is not, so scrolling on a tray icon does nothing.

### Clock format

`[bar.module_options.clock] format` is accepted and ignored; `%H:%M` is what is
rendered. Supporting the format string needs a small formatter, and `libc`'s
`strftime` is one call away.

### Snap and window rules

Listed as `planned` in `plugins.rs`. Neither exists: there is no edge-drag
tiling and no rule engine for "float this class" or "put that one on workspace 2".

## Limitations that are structural

### Text shaping

Glyphs are rasterised by `fontdue`, which does not shape. Latin and Cyrillic
render correctly because a one-to-one character-to-glyph mapping happens to be
right for them. Arabic, Hebrew, Devanagari and other scripts that need joining
or reordering render as isolated glyphs in logical order. Fixing this means
`harfbuzz`-style shaping and a shaper dependency, not a small patch.

Ligatures are not applied. Kerning is not applied.

### 32-bit visual depends on the server

The ARGB visual is probed at startup, not assumed. Xvfb lists a 32-bit visual but
refuses to create windows with it, so the WM logs that and draws opaque there;
Xorg and the phoenix-based servers accept it. What is missing is a colormap
fallback if the *colormap* is what fails rather than the window.

### Rounded corners

`decorations.corner_radius` is rasterised into the decoration's own SVG shape,
so corners are rounded within the decoration. The frame window itself is not
masked, so the area outside the radius inside the frame rectangle is drawn as
transparent rather than clipped. With a compositor this looks correct; without
one it shows whatever was behind the window. A proper implementation needs an
XShape region or a 1-bit mask on the frame.

### Partial DPI changes mid-session

When an output's `DPI` changes, the WM re-reads the table, re-rasterises
decorations at the new scale and resizes the bar. Clients are told only as much as
their toolkit polls the property; the WM does not synthesise a configure event for
a client whose scale changed. The patched GTK and Qt builds watch it themselves;
a stock toolkit will not notice.

### A window on two monitors keeps one scale

`scale::MonitorDpi::for_window` answers only when every monitor a window visibly
touches agrees. A window straddling 1x and 1.5x keeps whichever scale it had, so
half of it is always at the wrong density. That is deliberate — the alternative
resizes the window every time the pointer crosses the boundary — but it is a
limitation, not a solution. The real fix is the one the server cannot do today:
scale the window per monitor, which needs a compositor.

### Per-monitor bars

The bar and the dock are one of each, on the primary output's scale. A
mixed-density desktop needs one bar per output so each is drawn at its own
density. That is not implemented.

### Frame timing

`_NET_WM_FRAME_DRAWN` and `_NET_WM_FRAME_TIMINGS` are not advertised, because
this WM is not a compositor and cannot know when a client's frame reached the
screen. The server underneath is the one that knows.

### Resize synchronisation

Implemented in `src/sync.rs`: the first counter of
`_NET_WM_SYNC_REQUEST_COUNTER` drives an alarm, and the resize is applied when
the client answers. What is missing is the timeout: if a client never answers,
the window stays at its old size forever. A timer that falls back to resizing
directly after a second is the fix, and it is not there yet.

## Implementation notes worth knowing

* The event loop polls with a 200 ms sleep. Correct shape is a `poll(2)` on the
  connection fd with a computed deadline.
* The launcher keycodes are numeric (`9` Escape, `36` Return, `22` Backspace,
  `111` Up, `116` Down) which is wrong on non-PC layouts. It should go through
  the keysym map like the bindings do.
* `spacer` measures zero, so the bar's right-hand group is left-aligned rather
  than right-aligned. A real spacer needs to absorb remaining width, which means
  a two-pass layout in `Bar::paint`.
* Menu clicks use a row height recomputed from the scale rather than the row
  height used to draw, so a fractional scale can be off by a row at the bottom.
