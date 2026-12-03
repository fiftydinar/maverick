# Gaps

What this build does not do, why, and what it would take. Written down so that
"not implemented" is a known state rather than a surprise.

Two things this file is **not**: it does not describe how the implemented parts
work (that is [`DESIGN.md`](DESIGN.md)), and it does not list anything as
impossible without saying why. A feature was listed here once as unimplementable
and was not; the correction is in the application-menu section below, because
the wrong reasoning is worth remembering.

## The global application menu

The focused application's own `File` / `Edit` / `View` hierarchy is read over
`org.gtk.Menus` and its entries are invoked through `org.gtk.Actions`. No
application is patched, and no toolkit is linked: both are bus protocols, spoken
by `zbus`, and the properties that point at them are read by `x11rb`.

The correction worth keeping: this used to be listed as impossible because X11
has no protocol for a global menu bar. That is true and beside the point — GTK
has published one over D-Bus since 2.32, and GTK 3 and GTK 4 both still do. A
`GtkApplication` that calls `gtk_application_set_menubar()` exports its
`GMenuModel` and stamps the bus name and object paths onto every one of its
toplevel windows. See `gtk/gtkapplication-x11.c`,
`gtk_application_impl_x11_handle_window_realize`, identical in the `gtk-3-24` and
`main` branches. What is dead is the Unity-era
`com.canonical.AppMenu.Registrar`, which needed patched toolkits.

### Applications that publish nothing

**Many GNOME applications set no menubar at all.** They put nothing in
`set_menubar()` and rely on GNOME Shell's `AppMenu` instead, which is a flat list
built from the `.desktop` file's `Actions=` key. Those applications get an empty
`appmenu` module.

A `.desktop` fallback — `New Window`, `New Private Window`, `Quit` from
`Actions=` — is not implemented. It would give those applications a working
menu, just not a `File` / `Edit` hierarchy.

### Applications with an in-window menubar only

Most Qt applications and any GTK application that does not use
`GtkApplication`. There is no protocol for those and none is possible without
the application's cooperation, because the menu exists only as widgets inside
the client's own window.

**Qt** is the specific case worth naming: `QGuiApplication` has
`set_desktop_file_name` but publishes no menu model. Qt's global menu support
went through the dead Unity registrar and was never replaced.

### Keyboard navigation of the cascade

Arrow keys, `Enter`, `Escape` and first-letter matching work while a cascade is
open. The first key highlights the first row; `Right` or `Enter` opens a folder,
`Left` closes a level, and `Enter` on a leaf invokes it. Hover-to-open and the
mnemonic underline are still pointer/visual gaps: `_File` draws as `File` but the
`F` is not underlined, and moving the pointer over another top-level entry does
not switch menus by itself.

### The app menu as a separate surface

When an application publishes both, the menubar is preferred and the flat app
menu is only used when there is no menubar. GNOME Shell shows them as one
combined menu; this does not.

## The system tray

### XEmbed

`StatusNotifierItem` over D-Bus is implemented. The old XEmbed tray
(`_NET_SYSTEM_TRAY_S0`), which GTK2-era applications still use, is not: those
applications will not show an icon at all. Modern toolkits all speak SNI, so
this affects a shrinking set of programs, but it is a hard failure rather than a
degraded one.

### Scrolling

StatusNotifierItem items receive `Scroll(delta, orientation)` from the wheel,
so a volume or brightness indicator can use it. XEmbed items do not exist yet,
so there is no fallback for that older protocol.

### The item's own menu

The WM does not read a tray item's `Menu` object. A right click sends
`ContextMenu` and the item positions and draws its own menu window, which is why
that menu is not themed or scaled like the rest of the desktop.

### The hosting mode is decided once

The tray owns `org.kde.StatusNotifierWatcher` when it can, and attaches to
whoever holds it otherwise — that is how the same tray appears in a nested
session and in the shell around it.

But the decision is made at startup and never revisited. If the other watcher
exits afterwards, the WM does not take the name over: the item list starts
failing and the tray stays frozen at its last state until the WM is restarted.
Taking the name over would mean re-owning it and rebuilding the subscriptions,
which is a lifecycle change rather than a retry.

### What is cached, and what that costs

An item is re-read when it announces a change, and every item is re-read every
30 seconds in case it does not. Decoded pixels are cached per item and keyed by
a hash of the bytes the item sent, so an unchanged icon costs nothing after the
first decode.

The cost of that key: two icons with identical bytes are treated as one, and an
icon that changes and changes back within one refresh cycle is not noticed. Both
are correct for what tray icons do.

## Window behaviour

### Snap and window rules

Listed as `planned` in `plugins.rs`. Neither exists: there is no edge-drag
tiling and no rule engine for "float this class" or "put that one on workspace
2". `super` + right-drag resizes, which is not the same thing.

### A framed client cannot move its own frame

A framed client's `ConfigureRequest` position is ignored; only its size is
honoured, and the frame keeps the client at the decoration offset. A client that
positions its own windows — a dialog that centres itself on the parent, for
example — cannot move its frame yet.

The size half is enough for what currently launches. Honouring the position
needs the request translated from root coordinates into the frame before it is
applied, and applying the root coordinates verbatim is exactly the bug that put
clients at `0,0` in their own frame.

## Input devices, touch and tablets

The target for now is a **desktop or laptop with a keyboard and a mouse or
touchpad**. Tablets and phones are not targets. A convertible tablet may work as
a laptop while its keyboard is attached; touch-only use is not a supported
workflow.

### Touchpad

Basic touchpad use comes from the X server and libinput, not from the WM: tap,
click, drag and two-finger vertical scroll arrive as core pointer and button
events. The WM gives button 4/5 a special meaning over the bar, where they
scroll the launcher while it is open and otherwise go to the tray item under the
pointer. Horizontal scroll, tap-to-click, natural scrolling and tap-and-drag are
the X server's settings; the WM does not override them.

There are no WM-level touchpad gestures. Three-finger swipes, pinch and edge
gestures are not implemented.

### Touchscreen

A touchscreen works only through X's core pointer emulation: one finger behaves
like the mouse. Tap, drag, title-bar buttons, bar items, dock items, the launcher
and its scrollbar all accept that pointer, so basic navigation works.

Touch-specific behaviour is missing:

* no multi-touch, pinch or rotate;
* no long-press context menu;
* no kinetic scrolling;
* no virtual keyboard integration;
* no touch-friendly row sizing beyond the regular spacing and hover padding.

### Stylus and drawing tablets

A stylus is seen as a pointer. The WM does not read pressure, tilt, rotation,
eraser or tablet-pad buttons. Applications that use those through their own
toolkit may still receive them from the X server; window decorations, the bar and
the launcher ignore them.

### Why gestures are absent

The WM uses the X11 core event model (`ButtonPress`, `MotionNotify`, and the
scroll buttons 4/5). It does not enable XInput2, so it never receives
`TouchBegin`/`TouchUpdate`/`TouchEnd`, raw touchpad axes, or device classes that
distinguish touch, touchpad and stylus. Adding gestures means adding XInput2 and
a gesture state machine; it is not a small mapping on top of the current events.
That work is out of scope while the target stays a keyboard-and-pointer desktop.

Nested Xephyr sessions forward ordinary pointer events, not real touch or tablet
events. Testing those would need Xorg with libinput and the actual hardware.

## Limitations that are structural

These are not unfinished work. They are properties of the design, or of X11.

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

### Frame timing

`_NET_WM_FRAME_DRAWN` and `_NET_WM_FRAME_TIMINGS` are not advertised, because
this WM is not a compositor and cannot know when a client's frame reached the
screen. The server underneath is the one that knows.

## Login and lock screen

`maverick-login` and `maverick-lockscreen` are separate X11 processes, not a
display manager or a compositor. The lock screen grabs the keyboard and pointer
and stays up until PAM accepts the current user's password. It needs
`/etc/pam.d/maverick-lockscreen`; without that file PAM falls through to the
system `other` stack and rejects every password.

A compositor is still a better security boundary. On plain X11 every client
with access to the same display can send synthetic input or read pixels, so a
lock screen can only make a casual bypass inconvenient. Wayland's per-client
isolation is the real fix, and that is outside this X11 WM.

DPMS, suspend, brightness and battery policy are deliberately separate:
`maverick-lockscreen` only authenticates and unlocks.
`maverick-power-management` owns idle and power policy, and starts the lock
screen before its own suspend and before logind's `PrepareForSleep`.

Neither screen supports per-output or per-workspace wallpaper overrides; they
draw one surface. Use `[login.wallpaper]` or `[lock.wallpaper]` for a distinct
background without changing the WM's `[wallpaper]`.

## Implementation notes worth knowing

* The launcher keycodes are numeric (`9` Escape, `36` Return, `22` Backspace,
  `111` Up, `116` Down) which is wrong on non-PC layouts. It should go through
  the keysym map like the bindings do.
* The event loop wakes once a second for the clock and module refreshes. Events
  wake it immediately, so this is not input latency; a format with `%S` still
  updates at one-second granularity.
* A module measures in device pixels and holds no reference back into the WM.
  Everything it reads arrives through one context struct, which is what keeps
  enabling or reordering modules from being a code change.
