#!/usr/bin/env bash
# Runs the app inside a headless sway session, so nothing appears on the user's screen.
# See SKILL.md next to this file.
#
#   headless.sh start [WxH]        start the compositor (default 1400x900)
#   headless.sh run [ENV=VAL…]     start target/debug/stem inside it
#   headless.sh shot <file.png>    screenshot of the whole virtual screen
#   headless.sh key <args…>        send keys (arguments are passed to wtype)
#   headless.sh click <x> <y>      left click at screen coordinates (use `double` for two)
#   headless.sh double <x> <y>
#   headless.sh drag <x1> <y1> <x2> <y2>
#   headless.sh mdrag <x1> <y1> <x2> <y2>   the same with the middle button
#   headless.sh move <x> <y>       move the pointer without clicking (hover, tooltips)
#   headless.sh scroll <x> <y> <up|down> [steps]
#   headless.sh env                print the variables a client needs
#   headless.sh log                print the app's output
#   headless.sh stop               stop the app and the compositor
set -euo pipefail

STATE="${STEMSEP_HEADLESS_DIR:-${XDG_RUNTIME_DIR:-/tmp}/stemsep-headless}"
REPO="$(cd "$(dirname "$0")/../../.." && pwd)"

need() {
    local missing=()
    for tool in "$@"; do
        command -v "$tool" >/dev/null || missing+=("$tool")
    done
    if ((${#missing[@]})); then
        echo "missing: ${missing[*]}" >&2
        echo "Ask the user to install them (do not try to install them yourself):" >&2
        echo "  sudo pacman -S sway grim wtype" >&2
        exit 3
    fi
}

load() {
    [[ -f "$STATE/env" ]] || { echo "not running; use: headless.sh start" >&2; exit 2; }
    # shellcheck disable=SC1091
    source "$STATE/env"
    export WAYLAND_DISPLAY SWAYSOCK
    WIDTH="${SIZE%x*}" HEIGHT="${SIZE#*x}"
}

# Pointer commands go to the input helper (see input-devices/src/main.rs).
ptr() { echo "$*" >"$STATE/pointer"; }
move() { ptr move "$1" "$2" "$WIDTH" "$HEIGHT"; }

case "${1:-}" in
start)
    need sway grim wtype cargo
    if [[ -f "$STATE/env" ]] && kill -0 "$(cat "$STATE/sway.pid" 2>/dev/null)" 2>/dev/null; then
        echo "already running"; exit 0
    fi
    rm -rf "$STATE"; mkdir -p "$STATE"
    size="${2:-1400x900}"
    # With a scale, the screen keeps its size for the app and for clicks, and screenshots
    # have that many times the pixels (2 for pictures that should be sharp on any display).
    scale="${3:-1}"
    pixels="$((${size%x*} * scale))x$((${size#*x} * scale))"
    cat >"$STATE/config" <<EOF
output HEADLESS-1 resolution $pixels position 0 0 scale $scale
default_border none
default_floating_border none
focus_follows_mouse no
exec sh -c 'printf "WAYLAND_DISPLAY=%s\nSWAYSOCK=%s\nSIZE=%s\n" "\$WAYLAND_DISPLAY" "\$SWAYSOCK" "$size" > "$STATE/env.tmp" && mv "$STATE/env.tmp" "$STATE/env"'
EOF
    # The helper that gives the session a pointer and a keyboard; built on first use.
    helper="$(dirname "$0")/input-devices"
    cargo build --release --quiet --manifest-path "$helper/Cargo.toml"
    # The headless backend never touches the user's session; DISPLAY and WAYLAND_DISPLAY are
    # dropped so that neither sway nor anything it starts can reach the real screen.
    env -u DISPLAY -u WAYLAND_DISPLAY -u SWAYSOCK \
        WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 \
        sway -c "$STATE/config" >"$STATE/sway.log" 2>&1 &
    echo $! >"$STATE/sway.pid"
    for _ in $(seq 50); do
        [[ -f "$STATE/env" ]] && break
        sleep 0.1
    done
    [[ -f "$STATE/env" ]] || { echo "sway did not come up; see $STATE/sway.log" >&2; exit 1; }
    load
    mkfifo "$STATE/pointer"
    env -u DISPLAY "$helper/target/release/headless-input-devices" "$STATE/pointer" >"$STATE/input.log" 2>&1 &
    echo $! >"$STATE/input.pid"
    for _ in $(seq 50); do
        grep -q ready "$STATE/input.log" 2>/dev/null && { cat "$STATE/env"; exit 0; }
        sleep 0.1
    done
    echo "the input helper did not come up; see $STATE/input.log" >&2
    exit 1
    ;;
run)
    load; shift
    if [[ -f "$STATE/app.pid" ]] && kill -0 "$(cat "$STATE/app.pid")" 2>/dev/null; then
        kill "$(cat "$STATE/app.pid")"; sleep 0.3
    fi
    # No DISPLAY: the app must not fall back to X11 on the user's screen.
    env -u DISPLAY "$@" "$REPO/target/debug/stem" >"$STATE/app.log" 2>&1 &
    echo $! >"$STATE/app.pid"
    echo "started (pid $!); output in $STATE/app.log"
    ;;
shot)
    load; need grim
    grim "${2:?file name}"
    ;;
key)
    load; need wtype; shift
    wtype "$@"
    ;;
click | double)
    load
    move "${2:?x}" "${3:?y}"
    ptr button down; ptr button up
    if [[ $1 == double ]]; then
        ptr button down; ptr button up
    fi
    ;;
drag | mdrag)
    load
    button=""; [[ $1 == mdrag ]] && button=middle
    move "${2:?x1}" "${3:?y1}"
    ptr button down $button
    # A few steps in between: the app only starts a drag after the pointer has moved.
    for i in 1 2 3 4 5 6; do
        move $(($2 + (${4:?x2} - $2) * i / 6)) $(($3 + (${5:?y2} - $3) * i / 6))
        sleep 0.03
    done
    ptr button up $button
    ;;
move)
    load
    move "${2:?x}" "${3:?y}"
    ;;
scroll)
    load
    move "${2:?x}" "${3:?y}"
    steps="${5:-1}"; [[ ${4:?up|down} == up ]] && steps=$((-steps))
    ptr scroll "$steps"
    ;;
env)
    load; cat "$STATE/env"
    ;;
log)
    cat "$STATE/app.log"
    ;;
stop)
    for pid in app input sway; do
        [[ -f "$STATE/$pid.pid" ]] && kill "$(cat "$STATE/$pid.pid")" 2>/dev/null || true
    done
    rm -rf "$STATE"
    ;;
*)
    sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//'
    exit 64
    ;;
esac
