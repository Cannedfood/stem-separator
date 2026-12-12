#!/usr/bin/env bash
# Takes the screenshots of the website (website/src/assets/*.png) anew, from the app as it
# is built from this checkout.
#
#   tools/screenshots.sh           replace the pictures that changed
#   tools/screenshots.sh --check   only say which would change (exit status 1 if any)
#
# Linux only. The app runs in a headless Wayland session (.claude/skills/run-headless), so
# no window appears and nothing is played. Needs sway, grim, wtype and ImageMagick (magick).
#
# What the pictures show is a library made for the purpose, by
# crates/cli/examples/demo_library.rs: a made-up band, and one song with synthesized stems.
# It is computed from fixed numbers, so the pictures only change when the app's look does.
#
# A picture whose pixels are the same as those of the file that is already there is left
# alone, byte for byte: an unchanged picture keeps its hash, whatever the PNG encoder does.
# The pictures are written without dates or other metadata.
#
# The clicks and the cut-outs below are positions in the 1280x800 window. When the layout
# of the app changes, look at the new pictures and adjust them.
set -euo pipefail
cd "$(dirname "$0")/.."

check=
case "${1:-}" in
  "") ;;
  --check) check=1 ;;
  *) echo "usage: tools/screenshots.sh [--check]" >&2; exit 2 ;;
esac
[[ $(uname -s) == Linux ]] || { echo "tools/screenshots.sh runs on Linux only" >&2; exit 1; }
command -v magick >/dev/null || { echo "ImageMagick (magick) is missing" >&2; exit 3; }

assets=website/src/assets
H=.claude/skills/run-headless/headless.sh
SCALE=2   # the pictures have twice the pixels of the window

work=$(mktemp -d)
export STEMSEP_HEADLESS_DIR=$work/headless
trap '$H stop >/dev/null 2>&1 || true; rm -rf "$work"' EXIT

echo "building the app and the demo library"
cargo build --quiet -p stem-app -p stem-cli --bin stem --example demo_library
$H start 1280x800 $SCALE >/dev/null
song=$(target/debug/examples/demo_library "$work/library")

# Nothing below waits a fixed time. The app says when it has nothing left to load
# (STEMSEP_LOG_IDLE), and a picture is taken once the screen has stopped changing.
idle() {
  for _ in $(seq 600); do
    grep -qx idle "$STEMSEP_HEADLESS_DIR/app.log" 2>/dev/null && return
    sleep 0.05
  done
  echo "the app did not finish loading; its output: $($H log | tail -n 3)" >&2
  exit 1
}
# Leaves in $work/shot.png a screenshot that three in a row agreed on.
settle() {
  local same=0
  $H shot "$work/shot.png"
  for _ in $(seq 200); do
    sleep 0.15
    $H shot "$work/next.png"
    if cmp -s "$work/shot.png" "$work/next.png"; then
      ((++same < 2)) || return 0
    else
      same=0
      mv "$work/next.png" "$work/shot.png"
    fi
  done
  echo "the screen keeps changing" >&2
  exit 1
}

# Cuts X Y W H (in window positions) out of a screenshot of the settled screen and puts it
# in place of the picture NAME, unless that already shows the same.
changed=0
picture() {
  local name=$1 x=$2 y=$3 w=$4 h=$5 shot=$work/shot.png new=$work/$1
  settle
  # Barely compressed: this file is only compared, and packed well if it is kept.
  magick "$shot" -crop "$((w * SCALE))x$((h * SCALE))+$((x * SCALE))+$((y * SCALE))" +repage \
    -define png:compression-level=1 "$new"
  # A window that did not come up is one colour, or two.
  if (($(magick identify -format %k "$new") < 16)); then
    echo "  $name: the picture is blank; the app's output: $($H log | tail -n 3)" >&2
    exit 1
  fi
  if [[ -f $assets/$name ]] && magick compare -metric AE "$assets/$name" "$new" null: >/dev/null 2>&1; then
    echo "  $name: unchanged"
    return
  fi
  changed=1
  if [[ $check ]]; then
    echo "  $name: would change"
  else
    magick "$new" -strip -define png:exclude-chunks=date,time -define png:compression-level=9 \
      "$assets/$name"
    echo "  $name: replaced"
  fi
}

echo "taking the pictures"

# The app is started once: with the analysis dialog open, which is closed for the other
# pictures.
$H move 1200 790        # off anything that reacts to the pointer
$H run STEMSEP_CONFIG_DIR="$work/library/config" STEMSEP_OPEN_TRACK="$song" \
  STEMSEP_OPEN_STEMS_DIALOG=1 STEMSEP_LOG_IDLE=1 >/dev/null
idle                    # the window, the stems, their waveforms; the queue view has gone
picture song-data.png 280 16 720 768

# The main window: the whole song, the first chorus looped, the playhead a few bars in.
$H key -k Escape        # closes the dialog
settle                  # a click or key meant for the window would still go to the dialog
$H key f                # show the whole song
$H key l                # no lyrics lane: four tracks fill the window
$H click 730 143        # the first chorus: selects and loops it
$H key -k Home          # to the start of the loop
$H key -k Right -k Right -k Right -k Right -k Right
$H move 900 740
picture app.png 0 0 1280 800

# A close-up of the timeline with the chord lane: the same, zoomed in.
$H key =====
picture chords.png 300 80 980 410

if [[ $check && $changed == 1 ]]; then
  exit 1
fi
