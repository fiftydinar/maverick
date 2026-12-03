#!/usr/bin/env bash
# Usage: run-nested.sh [display] [size] [scale] [fullscreen]
#   display     :3
#   size        1600x900
#   scale       1
#   fullscreen  "fullscreen" to hide the host window decorations
#
# XEPHYR_FULLSCREEN=1 does the same, and XEPHYR_OUTPUT=DP-1 asks Xephyr to go
# fullscreen on that host output instead of the whole screen.
set -euo pipefail

DISP="${1:-:3}"
SIZE="${2:-1600x900}"
SCALE="${3:-${MAVERICK_SCALE:-1}}"
FULLSCREEN="${4:-${XEPHYR_FULLSCREEN:-}}"
OUTPUT="${XEPHYR_OUTPUT:-}"
DPI=$(awk -v scale="$SCALE" 'BEGIN { printf "%d", 96 * scale + 0.5 }')
CURSOR_PX=$(awk -v scale="$SCALE" 'BEGIN { printf "%d", 24 * scale + 0.5 }')
BIN="${HOME}/maverick/target/release/maverick"

if [ -z "${DISPLAY:-}" ]; then
    echo "DISPLAY is not set; run this inside the arch distrobox" >&2
    exit 1
fi

XEPHYR_ARGS=(-screen "$SIZE" -dpi "$DPI" -ac -noreset -sw-cursor)
if [ -n "$OUTPUT" ]; then
    XEPHYR_ARGS+=(-output "$OUTPUT")
elif [ "$FULLSCREEN" = "1" ] || [ "$FULLSCREEN" = "true" ] ||
    [ "$FULLSCREEN" = "yes" ] || [ "$FULLSCREEN" = "fullscreen" ]; then
    XEPHYR_ARGS+=(-fullscreen)
fi

Xephyr "$DISP" "${XEPHYR_ARGS[@]}" >/tmp/xephyr.log 2>&1 &
XPID=$!
trap 'kill "$XPID" 2>/dev/null || true' EXIT INT TERM

for _ in $(seq 1 50); do
    DISPLAY="$DISP" xsetroot -cursor_name left_ptr 2>/dev/null && break
    sleep 0.1
done

# Xft.dpi is what stock GTK/Pango and Xft read for text, and what Maverick
# reads for the bar and decorations. Xephyr -dpi only changes the server's own
# screen DPI, which Xephyr does not expose as the RandR DPI property.
if command -v xrdb >/dev/null 2>&1; then
    printf 'Xft.dpi: %s\n' "$DPI" |
        DISPLAY="$DISP" xrdb -nocpp -merge 2>/dev/null || true
fi

# Xephyr draws the nested server's cursor in software at whatever size that
# cursor image has; the core left_ptr is 16x16 pixels regardless of DPI. Build
# a monochrome arrow at 24*scale so the pointer is readable on a HiDPI session.
if command -v python3 >/dev/null 2>&1; then
    python3 - "$CURSOR_PX" <<'PY'
import sys

size = int(sys.argv[1])
points = [(0, 0), (0, 14), (3, 11), (5, 16), (7, 15), (5, 10), (10, 10)]
scale = size / 16.0
poly = [(x * scale, y * scale) for x, y in points]

def inside(px, py):
    hit = False
    last = len(poly) - 1
    for i in range(len(poly)):
        x1, y1 = poly[i]
        x2, y2 = poly[last]
        if ((y1 > py) != (y2 > py)) and (px < (x2 - x1) * (py - y1) / (y2 - y1) + x1):
            hit = not hit
        last = i
    return hit

ss = 4
source = [[0] * size for _ in range(size)]
for y in range(size):
    for x in range(size):
        hits = 0
        for sy in range(ss):
            for sx in range(ss):
                if inside(x + (sx + 0.5) / ss, y + (sy + 0.5) / ss):
                    hits += 1
        if hits * 2 > ss * ss:
            source[y][x] = 1

edge = 1 if size < 40 else 2
mask = [[0] * size for _ in range(size)]
for y in range(size):
    for x in range(size):
        if source[y][x]:
            for yy in range(max(0, y - edge), min(size, y + edge + 1)):
                for xx in range(max(0, x - edge), min(size, x + edge + 1)):
                    mask[yy][xx] = 1

def write(path, name, bits):
    with open(path, "w") as out:
        out.write(f"#define {name}_width {size}\n#define {name}_height {size}\n")
        out.write(f"static unsigned char {name}_bits[] = {{\n")
        for y in range(size):
            row = []
            for start in range(0, size, 8):
                byte = 0
                for bit in range(8):
                    x = start + bit
                    if x < size and bits[y][x]:
                        byte |= 1 << bit
                row.append(byte)
            out.write("  " + ", ".join(f"0x{value:02x}" for value in row) + ",\n")
        out.write("};\n")

write("/tmp/maverick-cursor-source.xbm", "source", source)
write("/tmp/maverick-cursor-mask.xbm", "mask", mask)
PY

    DISPLAY="$DISP" xsetroot \
        -cursor /tmp/maverick-cursor-source.xbm /tmp/maverick-cursor-mask.xbm \
        -fg white -bg black 2>/dev/null || true
fi

run_wm() {
    env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET -u GDK_SCALE -u GDK_DPI_SCALE \
        DISPLAY="$DISP" XDG_SESSION_TYPE=x11 \
        GDK_BACKEND=x11 QT_QPA_PLATFORM=xcb \
        QT_SCALE_FACTOR="$SCALE" QT_FONT_DPI=96 QT_AUTO_SCREEN_SCALE_FACTOR=0 \
        XCURSOR_SIZE="$CURSOR_PX" \
        MOZ_ENABLE_WAYLAND=0 SDL_VIDEODRIVER=x11 \
        CLUTTER_BACKEND=x11 "$BIN" --log "${MAVERICK_LOG:-maverick=info}"
}

# A nested WM is a separate desktop session. A private bus prevents a
# single-instance app started here from forwarding activation to an already
# running copy on the host Wayland desktop.
if command -v dbus-run-session >/dev/null 2>&1; then
    export MAVERICK_HOST_DBUS_SESSION_BUS_ADDRESS="${DBUS_SESSION_BUS_ADDRESS:-}"
    export DISP SIZE SCALE DPI CURSOR_PX BIN
    export -f run_wm
    dbus-run-session -- bash -c 'run_wm'
else
    run_wm
fi
