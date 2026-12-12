"""Export the DrumSep model (MDX23C; kick, snare, toms, hi-hat, ride, crash) to ONNX.

Development-time only. The app itself never runs Python.

The model is by aufr33 and jarredou. Its authors' own address for it is gone, and the
copies that exist name different licences or none: that has to be settled before the
exported model is given to anyone (see `drumsep` in crates/separator/src/models.rs).
tools/export/fetch-models.sh fetches the three files this needs and says where from.

The STFT and its inverse are part of the exported graph, as convolutions with fixed
kernels (ONNX Runtime's own STFT is not in the app's build of it, and a convolution runs
on every device). The exported graph is:

    input : mix (1, 2, L)        a stretch of the drums, L = the model's chunk size
    output: pieces (1, S, 2, L)  that stretch of each piece of the kit

Usage:
    uv run export_drumsep.py --checkpoint x.ckpt --config x.yaml --source <folder with
        mdx23c_tfc_tdf_v3.py> --out ../../models
"""

import argparse
import hashlib
import json
import math
import sys
import types
from pathlib import Path

import numpy as np
import torch
import yaml

NAME = "drumsep"


def namespace(d):
    return types.SimpleNamespace(**{k: namespace(v) if isinstance(v, dict) else v for k, v in d.items()})


def load_model(args):
    # The model's source asks for one helper of the repository it is from.
    helper = types.ModuleType("utils.model_utils")
    helper.prefer_target_instrument = lambda c: (
        [c.training.target_instrument] if c.training.target_instrument else c.training.instruments)
    sys.modules["utils"] = types.ModuleType("utils")
    sys.modules["utils.model_utils"] = helper
    sys.path.insert(0, str(args.source))
    from mdx23c_tfc_tdf_v3 import TFC_TDF_net

    # The config names a Python tuple in a part that is only for training.
    config = namespace(yaml.safe_load(args.config.read_text().replace("!!python/tuple", "")))
    model = TFC_TDF_net(config)
    state = torch.load(args.checkpoint, map_location="cpu", weights_only=True)
    model.load_state_dict(state.get("state_dict", state.get("state", state)))
    return model.eval(), config


class Core(torch.nn.Module):
    """TFC_TDF_net.forward with the STFT and its inverse as convolutions."""

    def __init__(self, model, config):
        super().__init__()
        self.m = model
        n, hop, bins = config.audio.n_fft, config.audio.hop_length, config.audio.dim_f
        length = config.audio.chunk_size
        self.n, self.hop, self.bins, self.length = n, hop, bins, length
        window = torch.hann_window(n, periodic=True, dtype=torch.float64)
        angle = 2 * math.pi * torch.arange(bins, dtype=torch.float64)[:, None] * torch.arange(n, dtype=torch.float64)[None, :] / n
        forward = torch.cat([torch.cos(angle) * window, -torch.sin(angle) * window])
        self.register_buffer("forward_kernel", forward[:, None, :].float())
        # One-sided spectrum: every bin but the first stands for two.
        twice = torch.full((bins, 1), 2.0, dtype=torch.float64)
        twice[0] = 1.0
        inverse = torch.cat([torch.cos(angle) * window * twice, -torch.sin(angle) * window * twice]) / n
        self.register_buffer("inverse_kernel", inverse[:, None, :].float())
        frames = 1 + length // hop
        envelope = torch.zeros((frames - 1) * hop + n, dtype=torch.float64)
        for t in range(frames):
            envelope[t * hop:t * hop + n] += window ** 2
        self.register_buffer("envelope", (1.0 / envelope[n // 2:n // 2 + length]).float())

    def stft(self, x):
        # (1, 2, L) -> (1, 4, bins, frames): real and imaginary part of each channel
        x = x.reshape(2, 1, self.length)
        x = torch.nn.functional.pad(x, (self.n // 2, self.n // 2), mode="reflect")
        x = torch.nn.functional.conv1d(x, self.forward_kernel, stride=self.hop)
        frames = x.shape[-1]
        return x.reshape(1, 4, self.bins, frames)

    def inverse(self, x):
        # (1, S, 4, bins, frames) -> (1, S, 2, L)
        sources, frames = x.shape[1], x.shape[-1]
        x = x.reshape(sources * 2, 2 * self.bins, frames)
        x = torch.nn.functional.conv_transpose1d(x, self.inverse_kernel, stride=self.hop)
        x = x[:, 0, self.n // 2:self.n // 2 + self.length] * self.envelope
        return x.reshape(1, sources, 2, self.length)

    def forward(self, mix):
        m = self.m
        x = self.stft(mix)
        mix_bands = x = m.cac2cws(x)
        first = x = m.first_conv(x)
        x = x.transpose(-1, -2)
        saved = []
        for block in m.encoder_blocks:
            x = block.tfc_tdf(x)
            saved.append(x)
            x = block.downscale(x)
        x = m.bottleneck_block(x)
        for block in m.decoder_blocks:
            x = block.upscale(x)
            x = torch.cat([x, saved.pop()], 1)
            x = block.tfc_tdf(x)
        x = x.transpose(-1, -2)
        x = x * first
        x = m.final_conv(torch.cat([mix_bands, x], 1))
        x = m.cws2cac(x)
        b, c, f, t = x.shape
        x = x.reshape(b, m.num_target_instruments, -1, f, t)
        return self.inverse(x)


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--checkpoint", type=Path, required=True)
    p.add_argument("--config", type=Path, required=True)
    p.add_argument("--source", type=Path, required=True)
    p.add_argument("--out", type=Path, required=True)
    args = p.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)

    model, config = load_model(args)
    core = Core(model, config).eval()
    torch.manual_seed(0)
    mix = torch.randn(1, 2, config.audio.chunk_size) * 0.1
    with torch.no_grad():
        ref = model(mix)
        got = core(mix)
    err = (got - ref).abs().max().item()
    print(f"convolutions vs torch.stft: max abs err {err:.2e}")
    assert err < 1e-3

    path = args.out / f"{NAME}.onnx"
    torch.onnx.export(
        core, (mix,), str(path),
        input_names=["mix"], output_names=["pieces"],
        opset_version=17, dynamo=False, do_constant_folding=True,
    )
    import onnxruntime as ort
    sess = ort.InferenceSession(str(path), providers=["CPUExecutionProvider"])
    (out,) = sess.run(None, {"mix": mix.numpy()})
    print(f"onnx vs torch: {np.abs(out - ref.numpy()).max():.2e}")

    manifest = {
        "name": NAME,
        "sources": list(config.training.instruments),
        "sample_rate": config.audio.sample_rate,
        "channels": 2,
        "segment_samples": config.audio.chunk_size,
        "nfft": config.audio.n_fft,
        "hop": config.audio.hop_length,
        "files": [{
            "file": path.name,
            "sha256": sha256(path),
            "size": path.stat().st_size,
            "weights": [1.0] * len(config.training.instruments),
        }],
    }
    (args.out / f"{NAME}.json").write_text(json.dumps(manifest, indent=2))
    print(json.dumps(manifest, indent=2))


if __name__ == "__main__":
    main()
