"""Export Demucs (htdemucs family) checkpoints to ONNX.

Development-time only. The app itself never runs Python.

The STFT / iSTFT are left out of the exported graph (ONNX has no usable
complex-tensor support); the Rust side does them. The exported graph is:

    inputs : mix (1, 2, L)            raw audio segment, L = training segment length
             mag (1, 4, F, T)         complex-as-channels spectrogram of `mix`
    outputs: spec (1, S, 4, F, T)     complex-as-channels spectrogram per source
             wave (1, S, 2, L)        time-branch output per source

    final = istft(spec) + wave

Usage:
    uv run export.py htdemucs --out ../../models
"""

import argparse
import hashlib
import json
from pathlib import Path

import numpy as np
import torch
from demucs.apply import BagOfModels
from demucs.htdemucs import HTDemucs
from demucs.pretrained import get_model
from einops import rearrange


class Core(torch.nn.Module):
    """HTDemucs.forward with the STFT/iSTFT cut out (see module docstring)."""

    def __init__(self, model: HTDemucs):
        super().__init__()
        self.m = model

    def forward(self, mix, mag):
        m = self.m
        length = mix.shape[-1]
        x = mag
        B, C, Fq, T = x.shape

        mean = x.mean(dim=(1, 2, 3), keepdim=True)
        std = x.std(dim=(1, 2, 3), keepdim=True)
        x = (x - mean) / (1e-5 + std)

        xt = mix
        meant = xt.mean(dim=(1, 2), keepdim=True)
        stdt = xt.std(dim=(1, 2), keepdim=True)
        xt = (xt - meant) / (1e-5 + stdt)

        saved, saved_t, lengths, lengths_t = [], [], [], []
        for idx, encode in enumerate(m.encoder):
            lengths.append(x.shape[-1])
            inject = None
            if idx < len(m.tencoder):
                lengths_t.append(xt.shape[-1])
                tenc = m.tencoder[idx]
                xt = tenc(xt)
                if not tenc.empty:
                    saved_t.append(xt)
                else:
                    inject = xt
            x = encode(x, inject)
            if idx == 0 and m.freq_emb is not None:
                frs = torch.arange(x.shape[-2], device=x.device)
                emb = m.freq_emb(frs).t()[None, :, :, None].expand_as(x)
                x = x + m.freq_emb_scale * emb
            saved.append(x)

        if m.crosstransformer:
            if m.bottom_channels:
                b, c, f, t = x.shape
                x = rearrange(x, "b c f t-> b c (f t)")
                x = m.channel_upsampler(x)
                x = rearrange(x, "b c (f t)-> b c f t", f=f)
                xt = m.channel_upsampler_t(xt)
            x, xt = m.crosstransformer(x, xt)
            if m.bottom_channels:
                x = rearrange(x, "b c f t-> b c (f t)")
                x = m.channel_downsampler(x)
                x = rearrange(x, "b c (f t)-> b c f t", f=f)
                xt = m.channel_downsampler_t(xt)

        for idx, decode in enumerate(m.decoder):
            skip = saved.pop(-1)
            x, pre = decode(x, skip, lengths.pop(-1))
            offset = m.depth - len(m.tdecoder)
            if idx >= offset:
                tdec = m.tdecoder[idx - offset]
                length_t = lengths_t.pop(-1)
                if tdec.empty:
                    pre = pre[:, :, 0]
                    xt, _ = tdec(pre, None, length_t)
                else:
                    skip = saved_t.pop(-1)
                    xt, _ = tdec(xt, skip, length_t)

        S = len(m.sources)
        x = x.view(B, S, -1, Fq, T)
        x = x * std[:, None] + mean[:, None]
        xt = xt.view(B, S, -1, length)
        xt = xt * stdt[:, None] + meant[:, None]
        return x, xt


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("name", help="demucs model name, e.g. htdemucs, htdemucs_ft, htdemucs_6s")
    ap.add_argument("--out", type=Path, default=Path("../../models"))
    ap.add_argument("--reference", action="store_true",
                    help="also write reference tensors for the Rust parity test")
    args = ap.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)

    bag = get_model(args.name)
    models = bag.models if isinstance(bag, BagOfModels) else [bag]
    weights = bag.weights if isinstance(bag, BagOfModels) else [[1.0] * len(bag.sources)]

    files = []
    for i, model in enumerate(models):
        assert isinstance(model, HTDemucs), type(model)
        assert model.cac and model.use_train_segment
        model.eval()
        seg_len = int(model.segment * model.samplerate)
        torch.manual_seed(0)
        mix = torch.randn(1, model.audio_channels, seg_len) * 0.1
        with torch.no_grad():
            z = model._spec(mix)
            mag = model._magnitude(z)
            core = Core(model).eval()
            spec, wave = core(mix, mag)
            # sanity: our split forward must equal the original forward
            full = model._ispec(model._mask(z, spec), seg_len) + wave
            ref = model(mix)
            err = (full - ref).abs().max().item()
            print(f"[{i}] split-forward vs original: max abs err {err:.2e}")
            assert err < 1e-4

        suffix = "" if len(models) == 1 else f"_{i}"
        path = args.out / f"{args.name}{suffix}.onnx"
        torch.onnx.export(
            core, (mix, mag), str(path),
            input_names=["mix", "mag"], output_names=["spec", "wave"],
            opset_version=17, dynamo=False, do_constant_folding=True,
        )

        import onnxruntime as ort
        sess = ort.InferenceSession(str(path), providers=["CPUExecutionProvider"])
        o_spec, o_wave = sess.run(None, {"mix": mix.numpy(), "mag": mag.numpy()})
        print(f"[{i}] onnx vs torch: spec {np.abs(o_spec - spec.numpy()).max():.2e} "
              f"wave {np.abs(o_wave - wave.numpy()).max():.2e}")

        files.append({
            "file": path.name,
            "sha256": sha256(path),
            "size": path.stat().st_size,
            "weights": [float(w) for w in weights[i]],
        })

        if args.reference and i == 0:
            ref_dir = args.out / "reference"
            ref_dir.mkdir(exist_ok=True)
            mix.numpy().astype("<f4").tofile(ref_dir / f"{args.name}_mix.f32")
            ref.numpy().astype("<f4").tofile(ref_dir / f"{args.name}_out.f32")

    m0 = models[0]
    manifest = {
        "name": args.name,
        "sources": list(m0.sources),
        "sample_rate": m0.samplerate,
        "channels": m0.audio_channels,
        "segment_samples": int(m0.segment * m0.samplerate),
        "nfft": m0.nfft,
        "hop": m0.hop_length,
        "files": files,
    }
    (args.out / f"{args.name}.json").write_text(json.dumps(manifest, indent=2))
    print(json.dumps(manifest, indent=2))


if __name__ == "__main__":
    main()
