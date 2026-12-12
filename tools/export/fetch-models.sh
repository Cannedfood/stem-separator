#!/usr/bin/env bash
# Makes sure every model of the app is in ./models: the ones that are missing are exported
# (needs `uv` and a few GB for PyTorch; Whisper also downloads 1.6 GB and writes 4 GB into
# target/whisper-export).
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

# The name the app knows the lyrics model by (LYRICS_MODEL in crates/separator/src/models.rs).
if missing whisper-2; then
  echo "== exporting whisper"
  uv run export_whisper.py --out "$root/target/whisper-export" --install "$out"
fi

echo "all models are in $out"
