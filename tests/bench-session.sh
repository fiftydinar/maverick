#!/bin/sh
# Measures the interactive paths a window manager has to keep cheap.
#
# Xvfb makes wall time too noisy for frame-level claims, so the CPU figures use
# perf's task-clock (exact per-process CPU time, not scheduler ticks). Presented
# FPS comes from x11grab + framemd5: consecutive identical frames collapse. Both
# are indicative on a shared machine; compare runs on the same host.
#
# Requires: Xvfb, xdotool, xterm, xclock, perf, ffmpeg (x11grab), awk, uniq.
#
# Usage: tests/bench-session.sh [display] [runs] [resolution] [scale]
#   display    :98
#   runs (repetitions for startup/map/launcher) 5
#   resolution 1600x900
#   scale      1
#
# A real HiDPI target is e.g. `3840x2160 2.5`; it exercises the same paths with
# four times the pixels and a scaled decoration, which is where full-frame
# rasterisation and uploads stop being free.

set -eu

DISPLAY_NUM="${1:-:98}"
RUNS="${2:-5}"
RES="${3:-1600x900}"
SCALE="${4:-1}"
SCREEN="${RES}x24"
DPI=$(awk -v scale="$SCALE" 'BEGIN { printf "%d", 96 * scale + 0.5 }')
ROOT=$(cd "$(dirname "$0")/.." && pwd)
WORK=$(mktemp -d)
CONFIG="$WORK/config"
LOG="$WORK/maverick.log"

cleanup() {
    status=$?
    [ -n "${WM_PID:-}" ] && kill "$WM_PID" 2>/dev/null || true
    [ -n "${CLIENT_PID:-}" ] && kill "$CLIENT_PID" 2>/dev/null || true
    [ -n "${FFMPEG_PID:-}" ] && kill "$FFMPEG_PID" 2>/dev/null || true
    [ -n "${PERF_PID:-}" ] && kill "$PERF_PID" 2>/dev/null || true
    [ -n "${XVFB_PID:-}" ] && kill "$XVFB_PID" 2>/dev/null || true
    rm -rf "$WORK"
    exit "$status"
}
trap cleanup EXIT INT TERM

for tool in Xvfb xdotool xterm xclock perf ffmpeg xwininfo xprop xrdb; do
    command -v "$tool" >/dev/null 2>&1 || {
        echo "missing tool: $tool" >&2
        exit 1
    }
done

mkdir -p "$CONFIG/maverick"
cat >"$CONFIG/maverick/config.toml" <<'EOF'
[general]
workspaces = 1
mod_key = "alt"
EOF
export XDG_CONFIG_HOME="$CONFIG"

echo "== Xvfb $DISPLAY_NUM ($SCREEN)"
Xvfb "$DISPLAY_NUM" -screen 0 "$SCREEN" -ac +extension GLX >/dev/null 2>&1 &
XVFB_PID=$!
export DISPLAY="$DISPLAY_NUM"
for _ in $(seq 1 100); do
    xdpyinfo >/dev/null 2>&1 && break
    sleep 0.05
done
xdpyinfo >/dev/null 2>&1 || { echo "Xvfb did not start" >&2; exit 1; }

# Xft.dpi is what the WM reads for the output scale, exactly like run-nested.sh.
printf 'Xft.dpi: %s\n' "$DPI" | xrdb -nocpp -merge 2>/dev/null || true

now_ms() { date +%s%N | awk '{printf "%.1f", $1 / 1000000}'; }
elapsed_ms() { awk -v a="$1" -v b="$2" 'BEGIN { printf "%.1f", b - a }'; }
median() {
    printf '%s\n' "$@" | sort -n | awk '{a[NR]=$1} END {
        if (NR % 2) print a[(NR+1)/2];
        else printf "%.1f", (a[NR/2] + a[NR/2+1]) / 2
    }'
}

start_wm() {
    "$ROOT/target/release/maverick" --log maverick=warn >"$LOG" 2>&1 &
    WM_PID=$!
    for _ in $(seq 1 500); do
        xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q '0x' && return 0
        sleep 0.01
    done
    echo "maverick did not take the display" >&2
    cat "$LOG" >&2
    return 1
}

# --- startup ----------------------------------------------------------------
startup=""
for _ in $(seq 1 "$RUNS"); do
    t0=$(now_ms)
    start_wm
    t1=$(now_ms)
    startup="$startup $(elapsed_ms "$t0" "$t1")"
    kill "$WM_PID" 2>/dev/null || true
    wait "$WM_PID" 2>/dev/null || true
    sleep 0.2
done

start_wm
# --- idle memory ------------------------------------------------------------
sleep 1
rss=$(awk '/^Rss:/{print $2}' "/proc/$WM_PID/smaps_rollup")
pss=$(awk '/^Pss:/{print $2}' "/proc/$WM_PID/smaps_rollup")

# --- mapping a client -------------------------------------------------------
maps=""
for _ in $(seq 1 "$RUNS"); do
    xclock -update 1 >/dev/null 2>&1 &
    CLIENT_PID=$!
    t0=$(now_ms)
    while :; do
        if xwininfo -root -tree 2>/dev/null | grep -q '"xclock"'; then break; fi
        sleep 0.005
    done
    t1=$(now_ms)
    maps="$maps $(elapsed_ms "$t0" "$t1")"
    kill "$CLIENT_PID" 2>/dev/null || true
    wait "$CLIENT_PID" 2>/dev/null || true
    sleep 0.3
done

# --- a window to move and resize -------------------------------------------
xclock -title BenchClient -update 1 >/dev/null 2>&1 &
CLIENT_PID=$!
sleep 1.5
WIN=$(xdotool search --name BenchClient | tail -1)
FRAME=$(xwininfo -root -tree | awk '/^     0x[0-9a-f]+ /{line=$0} /BenchClient/{print line; exit}' | awk '{print $1}')
[ -n "$FRAME" ] || { echo "cannot find the benchmark window" >&2; exit 1; }
frame_xy() {
    xwininfo -id "$FRAME" | awk '/Absolute upper-left X/{x=$4} /Absolute upper-left Y/{y=$4} END{print x, y}'
}

drag_to() {
    read -r cx cy <<EOF
$(frame_xy)
EOF
    xdotool mousemove $((cx + 100)) $((cy + 15)) mousedown 1
    i=1
    while [ "$i" -le 40 ]; do
        nx=$((cx + ($1 - cx) * i / 40))
        ny=$((cy + ($2 - cy) * i / 40))
        xdotool mousemove "$nx" "$ny"
        i=$((i + 1))
    done
    xdotool mouseup 1
}

frame_rect() {
    xwininfo -id "$FRAME" | awk '
        /Absolute upper-left X/{x=$4}
        /Absolute upper-left Y/{y=$4}
        /Width:/{w=$2}
        /Height:/{h=$2}
        END{print x, y, w, h}'
}

drag_loop() {
    end=$(($(date +%s) + 3))
    while [ "$(date +%s)" -lt "$end" ]; do
        drag_to 900 110
        drag_to 160 120
    done
}

resize_loop() {
    end=$(($(date +%s) + 3))
    while [ "$(date +%s)" -lt "$end" ]; do
        read -r x y w h <<EOF
$(frame_rect)
EOF
        xdotool mousemove $((x + w - 5)) $((y + h - 5)) mousedown 1
        i=1
        while [ "$i" -le 20 ]; do
            xdotool mousemove $((x + w + 100 * i / 20)) $((y + h + 60 * i / 20))
            i=$((i + 1))
        done
        i=19
        while [ "$i" -ge 0 ]; do
            xdotool mousemove $((x + w + 100 * i / 20)) $((y + h + 60 * i / 20))
            i=$((i - 1))
        done
        xdotool mouseup 1
    done
}

capture_fps() {
    ffmpeg -hide_banner -loglevel error -f x11grab -framerate 120 \
        -video_size "$RES" -i "$DISPLAY_NUM" -t 3 -f framemd5 - 2>/dev/null |
        awk -F, '/^[0-9]/{print $6}' | sort -u | wc -l | awk '{printf "%.1f", $1 / 3}'
}

measure_loop() {
    loop=$1
    perf stat -p "$WM_PID" -e task-clock -o "$WORK/perf" -- sleep 4 >/dev/null 2>&1 &
    PERF_PID=$!
    capture_fps >"$WORK/fps" &
    FFMPEG_PID=$!
    "$loop"
    wait "$PERF_PID" 2>/dev/null || true
    PERF_PID=""
    wait "$FFMPEG_PID" 2>/dev/null || true
    FFMPEG_PID=""
    awk -F'[ ,]+' '/task-clock/{for (i=1;i<=NF;i++) if ($i ~ /^[0-9]+$/) {print $i; exit}}' "$WORK/perf"
}

# --- launcher open latency --------------------------------------------------
launcher_latency=""
for _ in $(seq 1 "$RUNS"); do
    t0=$(now_ms)
    xdotool key alt+d
    while :; do
        xwininfo -root -tree 2>/dev/null | grep -q '"maverick launcher"' && break
        sleep 0.005
    done
    t1=$(now_ms)
    launcher_latency="$launcher_latency $(elapsed_ms "$t0" "$t1")"
    xdotool key Escape
    sleep 0.25
done

# --- drag: launcher open vs closed -----------------------------------------
xdotool key alt+d
sleep 0.5
open_cpu=$(measure_loop drag_loop)
open_fps=$(cat "$WORK/fps")

xdotool key Escape
sleep 0.3
closed_cpu=$(measure_loop drag_loop)
closed_fps=$(cat "$WORK/fps")

# --- resize ----------------------------------------------------------------
sleep 0.3
resize_cpu=$(measure_loop resize_loop)
resize_fps=$(cat "$WORK/fps")

# --- maximize / restore -----------------------------------------------------
xdotool windowstate --remove MAXIMIZED_VERT "$WIN" 2>/dev/null || true
xdotool windowstate --remove MAXIMIZED_HORZ "$WIN" 2>/dev/null || true
sleep 0.3
perf stat -p "$WM_PID" -e task-clock -o "$WORK/perf" -- sleep 4 >/dev/null 2>&1 &
PERF_PID=$!
toggles=0
end=$(($(date +%s) + 3))
while [ "$(date +%s)" -lt "$end" ]; do
    if [ $((toggles % 2)) -eq 0 ]; then
        xdotool windowstate --add MAXIMIZED_VERT "$WIN" 2>/dev/null || true
        xdotool windowstate --add MAXIMIZED_HORZ "$WIN" 2>/dev/null || true
    else
        xdotool windowstate --remove MAXIMIZED_VERT "$WIN" 2>/dev/null || true
        xdotool windowstate --remove MAXIMIZED_HORZ "$WIN" 2>/dev/null || true
    fi
    toggles=$((toggles + 1))
done
wait "$PERF_PID" 2>/dev/null || true
PERF_PID=""
max_cpu=$(awk -F'[ ,]+' '/task-clock/{for (i=1;i<=NF;i++) if ($i ~ /^[0-9]+$/) {print $i; exit}}' "$WORK/perf")

echo
echo "metric,median (runs=$RUNS)"
echo "startup_ms,$(median $startup)"
echo "idle_rss_kib,$rss"
echo "idle_pss_kib,$pss"
echo "map_ms,$(median $maps)"
echo "launcher_open_ms,$(median $launcher_latency)"
echo "drag_closed_task_clock_ms,$closed_cpu"
echo "drag_closed_fps,$closed_fps"
echo "drag_launcher_task_clock_ms,$open_cpu"
echo "drag_launcher_fps,$open_fps"
echo "resize_task_clock_ms,$resize_cpu"
echo "resize_fps,$resize_fps"
echo "maximize_task_clock_ms_per_$toggles,$max_cpu"
