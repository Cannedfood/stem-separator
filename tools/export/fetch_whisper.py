"""Fetch the Whisper model for the lyrics and write its manifest.

Whisper (OpenAI, MIT) runs through ONNX Runtime like the other models. Nothing is exported
here: the ONNX files are published by the ONNX community on Hugging Face and are downloaded
as they are. The three small files that describe the tokens are put together into one.

    python3 fetch_whisper.py --out ../../models
    cargo run -p stem-cli -- install-model models whisper

The default is large-v3-turbo with 4-bit weights (about 760 MB): the small models make too
many mistakes on sung text. Another size or another kind of weights of the same family can
be named with --repository and --weights. Files that are already in --cache (as downloaded,
under their names in the repository) are not downloaded again.
"""

import argparse
import hashlib
import json
import shutil
import urllib.request
from pathlib import Path

REPOSITORY = "onnx-community/whisper-large-v3-turbo"
WEIGHTS = "q4"
# What the app looks for (crates/analysis/src/lyrics.rs).
ENCODER, DECODER, TOKENS = ".encoder.onnx", ".decoder.onnx", ".tokens"


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while chunk := f.read(1 << 20):
            h.update(chunk)
    return h.hexdigest()


def fetch(repository: str, name: str, cache: Path | None, to: Path) -> Path:
    """Puts one file of the repository at `to`, from the cache if it is there."""
    if to.exists():
        return to
    cached = cache / Path(name).name if cache else None
    if cached and cached.exists():
        shutil.copyfile(cached, to)
        return to
    part = to.with_suffix(to.suffix + ".part")
    url = f"https://huggingface.co/{repository}/resolve/main/{name}"
    with urllib.request.urlopen(url) as response, open(part, "wb") as f:
        total = int(response.headers.get("Content-Length", 0))
        done = 0
        while chunk := response.read(1 << 20):
            f.write(chunk)
            done += len(chunk)
            print(f"\r{name}: {done >> 20} / {total >> 20} MB", end="", flush=True)
    print()
    part.rename(to)
    return to


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repository", default=REPOSITORY, help="an onnx-community/whisper-* repository")
    ap.add_argument("--weights", default=WEIGHTS, help="which files of it: q4, fp16, …; empty for 32-bit")
    ap.add_argument("--cache", type=Path, help="folder with files of the repository that were downloaded before")
    ap.add_argument("--out", type=Path, default=Path("../../models"))
    args = ap.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)

    suffix = f"_{args.weights}" if args.weights else ""
    name = args.repository.split("/")[-1] + (f"-{args.weights}" if args.weights else "")
    files = [
        fetch(args.repository, f"onnx/encoder_model{suffix}.onnx", args.cache, args.out / (name + ENCODER)),
        fetch(args.repository, f"onnx/decoder_model_merged{suffix}.onnx", args.cache, args.out / (name + DECODER)),
    ]

    # The tokens: the vocabulary, the control tokens, and which tokens are never written.
    tokens = args.out / (name + TOKENS)
    parts = {}
    for part in ("vocab.json", "added_tokens.json", "generation_config.json"):
        path = fetch(args.repository, part, args.cache, args.out / f"{name}.{part}.tmp")
        parts[part] = json.loads(path.read_text())
        path.unlink()
    tokens.write_text(json.dumps({
        "vocab": parts["vocab.json"],
        "added_tokens": parts["added_tokens.json"],
        "suppress_tokens": parts["generation_config.json"]["suppress_tokens"],
        "begin_suppress_tokens": parts["generation_config.json"]["begin_suppress_tokens"],
    }, ensure_ascii=False))
    files.append(tokens)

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
        } for path in files],
    }
    (args.out / "whisper.json").write_text(json.dumps(manifest, indent=2))
    print(json.dumps(manifest, indent=2))


if __name__ == "__main__":
    main()
