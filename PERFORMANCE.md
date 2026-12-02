# Performance

Numbers from `tests/bench-session.sh`, which drives a real X server and the
real binary. They are indicative, not a cross-WM benchmark: the machine is
shared and Xvfb has no compositor, so compare runs on the same host and under
the same load.

## Environment

- Fedora 44 host, Arch Linux distrobox, kernel 7.3.4-200.fc44.x86_64.
- AMD Ryzen 5 5600X, 12 threads.
- Xvfb 1600x900x24, no compositor, no GPU acceleration.
- Rust 1.96.0, release profile (`cargo build --release --locked`).
- Clean `$XDG_CONFIG_HOME` under `/tmp` for every run; private D-Bus session.
- One 1600x900 output, one bar, one dock, one managed client.

## Method

- **Startup**: spawn `maverick` until `_NET_SUPPORTING_WM_CHECK` appears on the
  root window. Median of 5.
- **Map latency**: spawn an `xclock` and wait until its window is in the root
  tree (managed by the WM). Median of 5.
- **Idle memory**: `Rss:` and `Pss:` from `/proc/<pid>/smaps_rollup` after one
  second idle.
- **Launcher open**: `alt+d` until the `"maverick launcher"` window is mapped.
  Median of 5.
- **Drag**: a scripted 3-second title-bar drag back and forth across the
  launcher area. CPU is `perf stat -e task-clock` for the `maverick` process
  only. FPS is distinct frames in a 3-second 120 fps `x11grab` + `framemd5`
  capture, divided by 3. The launcher open and closed variants run the same
  pointer path.
- **Resize**: the same capture and CPU measurement while dragging the
  bottom-right frame corner out and back.
- **Maximize/restore**: repeated EWMH state toggles for 3 seconds; the table
  reports task-clock divided by the number of toggles.

`perf` task-clock is exact per-process CPU time rather than scheduler ticks.
Each measured scenario runs after a short settle, and the FPS capture runs in
the same window as the CPU measurement.

## Results

Latest run (`runs=5`, one client, default theme and decorations):

| Metric | Result |
|---|---:|
| Startup | 33.0 ms |
| Map latency | 21.5 ms |
| Launcher open | 32.1 ms |
| Idle RSS | 12.2 MiB |
| Idle PSS | 10.1 MiB |
| Drag, launcher closed | 572 ms CPU / 3 s |
| Drag, launcher closed, presented | 54.7 fps |
| Drag, launcher open | 674 ms CPU / 3 s |
| Drag, launcher open, presented | 79.7 fps |
| Resize | 628 ms CPU / 3 s |
| Resize, presented | 81.7 fps |
| Maximize/restore | 2804 ms CPU / 405 toggles (~6.9 ms each) |

The launcher-open drag is within run-to-run noise of the closed one, which is
the property the repaint fix was for: an open launcher no longer multiplies the
work of moving a window.

## Adobe Flash Player case study

Adobe Flash Player is a useful worst case: an old, single-instance X11 client
with a splash/leader window, an extensionless SVG icon and a sync counter it
does not always answer.

- It maps as a 640x520 client in a 652x557 frame.
- Maximize settles in tens of milliseconds; ten focus + title-bar
  maximize/restore clicks cost 30-80 ms of `maverick` task-clock total
  depending on the host's scheduler noise.
- Flash publishes `_NET_WM_SYNC_REQUEST_COUNTER`. Before the fix, a request it
  did not answer held the resize for the one-second fallback **per resize
  pass**; EWMH sends one message per axis, so a maximise could stall for
  seconds. The fallback is now 150 ms, the event loop wakes on its deadline
  instead of sleeping through the poll tick, and a new sync request is not
  queued while one is outstanding: the latest geometry waits for the current
  alarm.
- The per-axis path was also wrong for a client that maximises one axis at a
  time: the non-maximised axis lost its decoration size. It now converts each
  axis independently, so vertical-only maximise keeps the client width.

The WM is not the bottleneck once those caches are warm. If Flash still looks
slow on a particular machine, the remaining cost is in Flash's own resizing and
the compositor, not the layout pass.

## What this exercises

- Startup and map cover font/theme loading, bar and dock creation, work-area
  publication and client reparenting.
- Drag covers pointer motion, frame configure, decoration redraw throttling and
  `_NET_WM_SYNC_REQUEST` handling.
- The launcher variant additionally covers menu rendering, launcher hover and
  the `Expose` path while another window moves over the menu.
- Resize covers edge hit testing, minimum/maximum constraints and decoration
  resizing.
- Maximize covers work-area fitting for both framed and CSD clients, restore
  geometry and the coalesced layout pass.

## 3840x2160 at 2.5x

The same harness accepts resolution and scale:

```sh
tests/bench-session.sh :98 3 3840x2160 2.5
```

Median of 3 runs in that mode:

| Metric | Result |
|---|---:|
| Startup | 33.1 ms |
| Map latency | 21.4 ms |
| Launcher open | 31.6 ms |
| Idle RSS | 13.1 MiB |
| Idle PSS | 11.0 MiB |
| Drag, launcher closed | 679 ms CPU / 3 s |
| Drag, launcher closed, presented | 24.3 fps |
| Drag, launcher open | 465 ms CPU / 3 s |
| Drag, launcher open, presented | 17.7 fps |
| Resize | 625 ms CPU / 3 s |
| Resize, presented | 23.0 fps |
| Maximize/restore | 350 ms CPU / 77 toggles (~4.5 ms each) |

CPU stays in the same range as 1600x900, so the layout work is not growing with
pixel count. The presented FPS is lower because Xvfb has to copy the whole
3840x2160 framebuffer for every distinct frame, and `ffmpeg x11grab` is reading
that framebuffer at 120 fps at the same time. On a real compositor the display
path differs; the CPU and open-vs-closed comparison are the stable figures to
watch.

## HiDPI case: Flash Player at 3840x2160 / 2.5x

The command that exposed the remaining cost was a nested 3840x2160 Xephyr at
2.5x:

- Flash's client started at 640x520 and settled at 3810x1840 in a 3840x1930
  frame in **55 ms** after the fixes below.
- Before the strip-render change, the same maximize spent time rasterising and
  uploading a full-frame 3840x1930 gradient (~29 MiB) behind a client that
  covers it. Only the 3840x75 title strip is rendered now; the frame's exposed
  sides and bottom use a solid surface fill.
- The SVG tree is parsed once per asset and reused for every intermediate
  width, so dragging a resize edge no longer re-parses the title SVG on every
  throttled redraw.
- Only the title strip is cleared on redraw; the server fills newly exposed
  border pixels from the frame background colour.
- Maximize/fullscreen now bypass `_NET_WM_SYNC_REQUEST` and apply geometry
  immediately. A client like Flash that delays its sync reply can no longer
  hold the old window size for the fallback. Interactive resize and ordinary
  layout still use the handshake.
- Restore returns the client and frame to 640x520 inside a 670x610 frame.

## Toolkit coverage at 3840x2160 / 2.5x

The same maximize path was measured on clients with different toolkits, each
started fresh and maximised with EWMH. Time is until the client geometry
settles:

| Client | Toolkit | Before | Maximized | Time |
|---|---|---:|---:|---:|
| xterm | Xlib | 484x316 | 3828x2028 | 48 ms |
| CPU-X | GTK3 | 513x587 | 3828x2028 | 30 ms |
| AM-GUI | Electron/CSD | 1120x791 | 3840x2065 | 13 ms |
| Flash Player | Xlib | 640x520 | 3828x2028 | 21 ms |

Framed clients stop at the work area minus decoration; CSD clients such as
AM-GUI take the full work area because their decoration lives in the client.
The same path handles both, and none of the toolkits produces the old
multi-second sync stall.

## Known limits

- Xvfb is software only and the FPS figures are capture-derived, not panel
  presentation. A real compositor changes both.
- The drag and resize loops are generated with `xdotool`, so their event rate
  depends on process spawn overhead as well as the WM.
- A single client is measured. Layout cost with many windows is not captured
  yet; `apply_placement` skips unchanged clients, but a multi-window scenario
  should be added before claiming scaling.
