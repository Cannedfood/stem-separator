#!/usr/bin/env bash
# Runs the app inside a headless sway session, so nothing appears on the user's screen.
# See SKILL.md next to this file.
#
#   headless.sh start [WxH]        start the compositor (default 1400x900)
#   headless.sh run [ENV=VAL…]     start target/debug/stem inside it
#   headless.sh shot <file.png>    screenshot of the whole virtual screen
#   headless.sh key <args…>        send keys (arguments are passed to wtype)
#   headless.sh click [opts] <x> <y>          click at screen coordinates
#   headless.sh double [opts] <x> <y>         the same as `click -n 2`
#   headless.sh drag [opts] <x1> <y1> <x2> <y2>   press, move, release
#   headless.sh mdrag <x1> <y1> <x2> <y2>     the same as `drag -b middle`
#   headless.sh down [opts] <x> <y>           move there and press, without letting go
#   headless.sh up [opts] [<x> <y>]           (move there and) let go, and of the modifiers
#   headless.sh move <x> <y>                  move the pointer (hover, tooltips, mid-drag)
#   headless.sh scroll [opts] <x> <y> <up|down|left|right> [steps]
#     opts: -b left|right|middle   the button (default left)
#           -m shift,ctrl,alt,super  modifiers held meanwhile
#           -n N                   clicks in a row (2 double, 3 triple)
#           -s N                   steps of a drag (default 6; more for a slow drag)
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

# Options of the pointer commands; what is left over is in ARGS.
BUTTON=left MASK=0 COUNT=1 STEPS=6 ARGS=()
opts() {
    while (($#)); do
        case "$1" in
        -b) BUTTON="${2:?left, right or middle}"; shift 2 ;;
        -m)
            local m
            for m in ${2//,/ }; do
                case "$m" in
                shift) MASK=$((MASK | 1)) ;;
                ctrl) MASK=$((MASK | 4)) ;;
                alt) MASK=$((MASK | 8)) ;;
                super) MASK=$((MASK | 64)) ;;
                *) echo "unknown modifier: $m (shift, ctrl, alt, super)" >&2; exit 64 ;;
                esac
            done
            shift 2 ;;
        -n) COUNT="${2:?count}"; shift 2 ;;
        -s) STEPS="${2:?steps}"; shift 2 ;;
        *) ARGS+=("$1"); shift ;;
        esac
    done
    case "$BUTTON" in left | right | middle) ;; *) echo "unknown button: $BUTTON" >&2; exit 64 ;; esac
}
mods() { ((MASK)) && ptr mods "$MASK"; true; }
unmods() { ((MASK)) && ptr mods 0; true; }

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
    load; [[ $1 == double ]] && COUNT=2; opts "${@:2}"
    move "${ARGS[0]:?x}" "${ARGS[1]:?y}"
    mods
    for _ in $(seq "$COUNT"); do
        ptr button down "$BUTTON"; ptr button up "$BUTTON"
    done
    unmods
    ;;
drag | mdrag)
    load; [[ $1 == mdrag ]] && BUTTON=middle; opts "${@:2}"
    x1="${ARGS[0]:?x1}" y1="${ARGS[1]:?y1}" x2="${ARGS[2]:?x2}" y2="${ARGS[3]:?y2}"
    move "$x1" "$y1"
    mods
    ptr button down "$BUTTON"
    # Steps in between: the app only starts a drag after the pointer has moved.
    for i in $(seq "$STEPS"); do
        move $((x1 + (x2 - x1) * i / STEPS)) $((y1 + (y2 - y1) * i / STEPS))
        sleep 0.03
    done
    ptr button up "$BUTTON"
    unmods
    ;;
down)
    load; opts "${@:2}"
    move "${ARGS[0]:?x}" "${ARGS[1]:?y}"
    mods
    ptr button down "$BUTTON"
    ;;
up)
    load; opts "${@:2}"
    ((${#ARGS[@]})) && move "${ARGS[0]}" "${ARGS[1]:?y}"
    ptr button up "$BUTTON"
    # Whatever `down` held is let go of too.
    ptr mods 0
    ;;
move)
    load
    move "${2:?x}" "${3:?y}"
    ;;
scroll)
    load; opts "${@:2}"
    move "${ARGS[0]:?x}" "${ARGS[1]:?y}"
    steps="${ARGS[3]:-1}" axis=""
    case "${ARGS[2]:?up, down, left or right}" in
    up) steps=$((-steps)) ;;
    down) ;;
    left) steps=$((-steps)) axis=horizontal ;;
    right) axis=horizontal ;;
    *) echo "unknown direction: ${ARGS[2]}" >&2; exit 64 ;;
    esac
    mods
    ptr scroll "$steps" $axis
    unmods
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
    sed -n '2,23p' "$0" | sed 's/^# \{0,1\}//'
    exit 64
    ;;
esac
