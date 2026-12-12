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

# The model that splits the drums into the pieces of the kit (DrumSep, MDX23C, by aufr33
# and jarredou). Its authors' own address for it is gone; this is a copy whose checksum
# two independent copies share. The licence is not settled (see export_drumsep.py).
if missing drumsep; then
  echo "== exporting drumsep"
  work=$root/target/drumsep-export
  mkdir -p "$work"
  hf=https://huggingface.co/Politrees/UVR_resources/resolve/main/models/MDX23C
  [[ -e $work/drumsep.ckpt ]] || curl -fL -o "$work/drumsep.ckpt" "$hf/MDX23C-DrumSep-aufr33-jarredou.ckpt"
  echo "d2a4aa53eb584d21eead358a4e66d1882ad182911be018f052b5da73be9096d0  $work/drumsep.ckpt" | sha256sum -c -
  [[ -e $work/drumsep.yaml ]] || curl -fL -o "$work/drumsep.yaml" "$hf/config_drumsep_mdx23c.yaml"
  # The model's code (MIT), at the commit it was read at.
  [[ -e $work/mdx23c_tfc_tdf_v3.py ]] || curl -fL -o "$work/mdx23c_tfc_tdf_v3.py" \
    https://raw.githubusercontent.com/ZFTurbo/Music-Source-Separation-Training/3e6b5011d1a1cd827bd755e87604b11e1d659d5c/models/mdx23c_tfc_tdf_v3.py
  uv run export_drumsep.py --checkpoint "$work/drumsep.ckpt" --config "$work/drumsep.yaml" \
    --source "$work" --out "$out"
fi

echo "all models are in $out"
