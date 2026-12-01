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

### System tray

`tray` is XEmbed-shaped (`_NET_SYSTEM_TRAY_S0`) and reserves layout width, but
the selection ownership and icon reparenting are not wired up yet. Modern
applications use StatusNotifierItem over D-Bus, which is a separate
implementation and is listed as `planned` in the plugin catalogue.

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

### Rounded corners

`decorations.corner_radius` is rasterised into the decoration's own SVG shape,
so corners are rounded within the decoration. The frame window itself is not
masked, so the area outside the radius inside the frame rectangle is drawn as
transparent rather than clipped. With a compositor this looks correct; without
one it shows whatever was behind the window. A proper implementation needs an
XShape region or a 1-bit mask on the frame.

### Partial DPI changes mid-session

When an output's `DPI` changes, the WM re-reads the table, updates the bar and
re-rasterises decorations. Clients are told through
`_NET_WM_SIZE_HINT`-adjacent paths only in as much as the toolkit polls; the WM
does not synthesise a configure event for clients whose scale changed. Toolkits
that watch the property handle this themselves.

### Frame timing

`_NET_WM_FRAME_DRAWN` and `_NET_WM_FRAME_TIMINGS` are not advertised, because
this WM is not a compositor and cannot know when a client's frame reached the
screen. The server underneath is the one that knows.

### Resize synchronisation

`_NET_WM_SYNC_REQUEST` is advertised in `_NET_SUPPORTED` but the counter is not
driven: `_NET_WM_SYNC_REQUEST_COUNTER` handling is not implemented. A client that
relies on it gets an unacknowledged request. Either implement the counter or stop
advertising it; the latter is the honest short-term fix.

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
