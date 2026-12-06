"""Fetch the Whisper model for the lyrics and write its manifest.

Whisper (OpenAI, MIT) runs through whisper.cpp, which reads its own file format; the
converted files are published by the whisper.cpp project. Nothing is converted here, the
file is downloaded as it is and gets a manifest like the exported models.

    uv run fetch_whisper.py --out ../../models
    cargo run -p stemsep-cli -- install-model models whisper

The default is large-v3-turbo with 5-bit quantisation (about 575 MB): the small models make
too many mistakes on sung text. Another file of that repository can be named with --file.
"""

import argparse
import hashlib
import json
import urllib.request
from pathlib import Path

REPOSITORY = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main"
DEFAULT_FILE = "ggml-large-v3-turbo-q5_0.bin"


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while chunk := f.read(1 << 20):
            h.update(chunk)
    return h.hexdigest()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--file", default=DEFAULT_FILE, help="model file of ggerganov/whisper.cpp")
    ap.add_argument("--out", type=Path, default=Path("../../models"))
    args = ap.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)

    path = args.out / args.file
    if not path.exists():
        part = path.with_suffix(path.suffix + ".part")
        with urllib.request.urlopen(f"{REPOSITORY}/{args.file}") as response, open(part, "wb") as f:
            total = int(response.headers.get("Content-Length", 0))
            done = 0
            while chunk := response.read(1 << 20):
                f.write(chunk)
                done += len(chunk)
                print(f"\r{done >> 20} / {total >> 20} MB", end="", flush=True)
        print()
        part.rename(path)

    manifest = {
        "name": "whisper",
        "sources": ["words"],
        "sample_rate": 16000,
        "channels": 1,
        "segment_samples": 480000,  # Whisper works on 30 s at a time
        "nfft": 400,
        "hop": 160,
        "files": [{
            "file": path.name,
            "sha256": sha256(path),
            "size": path.stat().st_size,
            "weights": [1.0],
        }],
    }
    (args.out / "whisper.json").write_text(json.dumps(manifest, indent=2))
    print(json.dumps(manifest, indent=2))


if __name__ == "__main__":
    main()
