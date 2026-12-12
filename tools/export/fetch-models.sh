#!/usr/bin/env bash
# Makes sure every model of the app is in ./models: the ones that are missing are exported
# (Demucs, Beat This!, needs `uv` and a few GB for PyTorch) or downloaded (Whisper, ~575 MB).
# Models that are already there (name.json present) are left alone.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
out=$root/models
cd "$root/tools/export"
mkdir -p "$out"

missing() { [[ ! -e $out/$1.json ]]; }

for m in htdemucs htdemucs_ft htdemucs_6s; do
  if missing $m; then
    echo "== exporting $m"
    uv run export.py $m --out "$out"
  fi
done

if missing beat_this; then
  echo "== exporting beat_this"
  uv run export_beat_this.py --out "$out"
fi

if missing whisper; then
  echo "== downloading whisper"
  python3 fetch_whisper.py --out "$out"   # standard library only, no uv environment needed
fi

echo "all models are in $out"
