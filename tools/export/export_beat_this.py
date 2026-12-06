"""Export the Beat This! beat/downbeat tracker (CPJKU, MIT) to ONNX.

Development-time only. The app itself never runs Python.

The log-mel spectrogram is left out of the graph; the Rust side computes it
(`crates/analysis/src/beats.rs`). The exported graph is:

    input : spectrogram (1, 1500, 128)   log-mel frames, 50 per second
    outputs: beat (1, 1500), downbeat (1, 1500)   logits per frame

The length is fixed to the 1500 frames (30 s) the model was trained on; longer
songs are split into chunks by the caller, shorter ones are zero-padded.

Usage:
    uv run export_beat_this.py --out ../../models --reference
"""

import argparse
import hashlib
import json
from pathlib import Path

import numpy as np
import torch
from beat_this.inference import load_model, split_predict_aggregate
from beat_this.preprocessing import LogMelSpect

CHUNK = 1500
SAMPLE_RATE = 22050


class Core(torch.nn.Module):
    def __init__(self, model):
        super().__init__()
        self.m = model

    def forward(self, spectrogram):
        out = self.m(spectrogram)
        return out["beat"], out["downbeat"]


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def test_signal(seconds: float = 75.0) -> np.ndarray:
    """A click track with a bass note on every bar, 112 BPM in 4/4, plus a little noise."""
    rng = np.random.default_rng(0)
    n = int(seconds * SAMPLE_RATE)
    x = rng.standard_normal(n) * 0.002
    beat = 60.0 / 112.0
    t = np.arange(int(0.12 * SAMPLE_RATE)) / SAMPLE_RATE
    k = 0
    while 0.4 + k * beat < seconds - 0.2:
        start = int((0.4 + k * beat) * SAMPLE_RATE)
        down = k % 4 == 0
        click = np.exp(-t * 60) * rng.standard_normal(len(t)) * (0.5 if down else 0.3)
        if down:
            click += np.exp(-t * 25) * np.sin(2 * np.pi * 60 * t) * 0.6
        x[start:start + len(t)] += click[: n - start]
        k += 1
    return x.astype(np.float32)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--checkpoint", default="final0", help="Beat This! checkpoint name (final0, small0, ...)")
    ap.add_argument("--out", type=Path, default=Path("../../models"))
    ap.add_argument("--reference", action="store_true",
                    help="also write reference tensors for the Rust parity test")
    args = ap.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)

    model = load_model(args.checkpoint, "cpu")
    core = Core(model).eval()
    torch.manual_seed(0)
    spect = torch.rand(1, CHUNK, 128) * 3
    with torch.no_grad():
        beat, downbeat = core(spect)

    path = args.out / "beat_this.onnx"
    torch.onnx.export(
        core, (spect,), str(path),
        input_names=["spectrogram"], output_names=["beat", "downbeat"],
        opset_version=17, dynamo=False, do_constant_folding=True,
    )

    import onnxruntime as ort
    sess = ort.InferenceSession(str(path), providers=["CPUExecutionProvider"])
    o_beat, o_down = sess.run(None, {"spectrogram": spect.numpy()})
    print(f"onnx vs torch: beat {np.abs(o_beat - beat.numpy()).max():.2e} "
          f"downbeat {np.abs(o_down - downbeat.numpy()).max():.2e}")

    if args.reference:
        ref_dir = args.out / "reference"
        ref_dir.mkdir(exist_ok=True)
        audio = test_signal()
        with torch.no_grad():
            mel = LogMelSpect()(torch.from_numpy(audio))
            pred = split_predict_aggregate(mel, CHUNK, 6, "keep_first", model)
        audio.astype("<f4").tofile(ref_dir / "beat_this_audio.f32")
        mel.numpy().astype("<f4").tofile(ref_dir / "beat_this_mel.f32")
        pred["beat"].numpy().astype("<f4").tofile(ref_dir / "beat_this_beat.f32")
        pred["downbeat"].numpy().astype("<f4").tofile(ref_dir / "beat_this_downbeat.f32")
        print(f"reference: {len(audio)} samples, {mel.shape[0]} frames, "
              f"{int((pred['beat'] > 0).sum())} beat frames above threshold")

    manifest = {
        "name": "beat_this",
        "sources": ["beat", "downbeat"],
        "sample_rate": SAMPLE_RATE,
        "channels": 1,
        "segment_samples": CHUNK,  # frames, not samples: the model input is a spectrogram
        "nfft": 1024,
        "hop": 441,
        "files": [{
            "file": path.name,
            "sha256": sha256(path),
            "size": path.stat().st_size,
            "weights": [1.0, 1.0],
        }],
    }
    (args.out / "beat_this.json").write_text(json.dumps(manifest, indent=2))
    print(json.dumps(manifest, indent=2))


if __name__ == "__main__":
    main()
