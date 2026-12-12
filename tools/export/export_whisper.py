"""Export Whisper large-v3-turbo (OpenAI, MIT) to ONNX with a GPU-friendly decoder.

Development-time only. The app itself never runs Python.

The Hugging Face export (onnx-community/whisper-large-v3-turbo) has a merged decoder with an
`If` node and hands the cross-attention cache back with every step; the beams have to be
reordered on the caller's side. Here the decoder is one flat graph that reorders its own
self-attention cache, so the whole cache can stay on the graphics card between steps.

Encoder:

    input  : input_features  float32 [1, 128, 3000]      log-mel spectrogram of 30 s
    outputs: cross.{i}.key   float32 [1, 20, 1500, 64]   i = 0..3, one per decoder layer:
             cross.{i}.value float32 [1, 20, 1500, 64]   cross-attention keys and values,
                                                          projected and split into heads

Decoder (no `If`, no subgraphs):

    inputs : input_ids       int64   [B, T]              T = 3 for the prompt, then 1
             beam_idx        int64   [B]                 text b continues what text
                                                          beam_idx[b] was: every past.*
                                                          is gathered on axis 0 by it first
             past.{i}.key    float32 [B, 20, P, 64]      self-attention cache, P = 0 on the
             past.{i}.value  float32 [B, 20, P, 64]      first step (zero-length tensors)
             cross.{i}.key   float32 [1, 20, 1500, 64]   from the encoder; broadcast over B
             cross.{i}.value float32 [1, 20, 1500, 64]   inside the graph
    outputs: logits          float32 [B, 51866]          for the last position only
             present.{i}.key   float32 [B, 20, P+T, 64]
             present.{i}.value float32 [B, 20, P+T, 64]

Positions are offset by P, taken from the shape of past.0.key. The 4-bit variants replace
the weight matrices of the linear layers with ONNX Runtime's MatMulNBits (4 bits, blocks of
32, symmetric: the settings of the Hugging Face `_q4` files). As there, the token embedding
and the output projection, which share one matrix, stay 32-bit.

With --install the 4-bit pair is put into a models folder as the app's lyrics model,
with the token file (the vocabulary, the control tokens, and which tokens are never
written) and the manifest `whisper.json`.

Usage:
    uv run export_whisper.py --install ../../models
    uv run export_whisper.py --out ../../target/whisper-export
    uv run export_whisper.py --out ../../target/whisper-export --skip-export \\
        --verify path/to/vocals.ogg --start 60 --compare-hf ../../target/whisper-onnx
"""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import time
from pathlib import Path

import numpy as np
import onnx
import torch
import torch.nn.functional as F

REPOSITORY = "openai/whisper-large-v3-turbo"
# The name the app knows the model by (LYRICS_MODEL in crates/separator/src/models.rs). Its
# number goes up when the app can no longer run the files of the last export.
MANIFEST = "whisper-2"
OPSET = 17
LAYERS, HEADS, HEAD_DIM, FRAMES = 4, 20, 64, 1500
SOT, GERMAN, TRANSCRIBE, EOT, NO_TIMESTAMPS = 50258, 50261, 50360, 50257, 50364
PROMPT = [SOT, GERMAN, TRANSCRIBE]
# Not the name of the Hugging Face export the app used before: its files are of another shape.
Q4 = "whisper-large-v3-turbo-beam-q4"


def split_heads(x):
    """[B, S, 1280] -> [B, 20, S, 64]"""
    return x.reshape(x.shape[0], x.shape[1], HEADS, HEAD_DIM).transpose(1, 2)


def merge_heads(x):
    """[B, 20, S, 64] -> [B, S, 1280]"""
    return x.transpose(1, 2).reshape(x.shape[0], x.shape[2], HEADS * HEAD_DIM)


class Encoder(torch.nn.Module):
    def __init__(self, model):
        super().__init__()
        self.encoder = model.model.encoder
        self.cross = torch.nn.ModuleList(layer.encoder_attn for layer in model.model.decoder.layers)

    def forward(self, input_features):
        state = self.encoder(input_features).last_hidden_state
        out = []
        for attn in self.cross:
            out += [split_heads(attn.k_proj(state)), split_heads(attn.v_proj(state))]
        return tuple(out)


class Decoder(torch.nn.Module):
    """Whisper's decoder written out by hand on the weights of the Hugging Face model, so
    that the graph has exactly the cache handling described at the top."""

    def __init__(self, model):
        super().__init__()
        d = model.model.decoder
        self.layers = d.layers
        self.layer_norm = d.layer_norm
        self.positions = d.embed_positions.weight
        # Stored transposed, [1280, V]: the output projection is a plain MatMul with it and
        # the embedding a Gather on axis 1, one matrix for both as in the original.
        self.tokens_t = torch.nn.Parameter(d.embed_tokens.weight.detach().t().contiguous())

    @staticmethod
    def attend(q, k, v, mask=None):
        scores = torch.matmul(q, k.transpose(-1, -2))
        if mask is not None:
            scores = scores.masked_fill(mask, torch.finfo(torch.float32).min)
        return torch.matmul(torch.softmax(scores, dim=-1), v)

    def forward(self, input_ids, beam_idx, *cache):
        past = [p.index_select(0, beam_idx) for p in cache[: 2 * LAYERS]]
        cross = cache[2 * LAYERS:]
        t = input_ids.shape[1]
        p = past[0].shape[2]
        query_pos = torch.arange(t) + p
        h = self.tokens_t.index_select(1, input_ids.reshape(-1)).t()
        h = h.reshape(input_ids.shape[0], t, -1) + self.positions.index_select(0, query_pos)
        # Text position j may not look at later positions.
        mask = torch.arange(p + t)[None, :] > query_pos[:, None]
        present = []
        for i, layer in enumerate(self.layers):
            a = layer.self_attn
            x = layer.self_attn_layer_norm(h)
            q = split_heads(a.q_proj(x) * a.scaling)
            k = torch.cat([past[2 * i], split_heads(a.k_proj(x))], dim=2)
            v = torch.cat([past[2 * i + 1], split_heads(a.v_proj(x))], dim=2)
            present += [k, v]
            h = h + a.out_proj(merge_heads(self.attend(q, k, v, mask)))

            c = layer.encoder_attn
            x = layer.encoder_attn_layer_norm(h)
            q = split_heads(c.q_proj(x) * c.scaling)
            h = h + c.out_proj(merge_heads(self.attend(q, cross[2 * i], cross[2 * i + 1])))

            x = layer.final_layer_norm(h)
            h = h + layer.fc2(F.gelu(layer.fc1(x)))
        last = self.layer_norm(h[:, -1, :])
        return (torch.matmul(last, self.tokens_t), *present)


def cache_names(prefix):
    return [f"{prefix}.{i}.{kv}" for i in range(LAYERS) for kv in ("key", "value")]


def export(model, out: Path):
    tmp = out / "tmp"
    tmp.mkdir(parents=True, exist_ok=True)

    # The encoder is over 2 GB in 32 bits: the exporter writes one file per tensor; they
    # are gathered into encoder.onnx.data.
    enc = Encoder(model).eval()
    features = torch.randn(1, 128, 3000)
    with torch.no_grad():
        torch.onnx.export(
            enc, (features,), str(tmp / "encoder.onnx"),
            input_names=["input_features"], output_names=cache_names("cross"),
            opset_version=OPSET, dynamo=False, do_constant_folding=True,
        )
    m = onnx.load(str(tmp / "encoder.onnx"))
    for f in [out / "encoder.onnx", out / "encoder.onnx.data"]:
        f.unlink(missing_ok=True)
    onnx.save_model(m, str(out / "encoder.onnx"), save_as_external_data=True,
                    all_tensors_to_one_file=True, location="encoder.onnx.data")
    del m
    for f in tmp.iterdir():
        f.unlink()

    dec = Decoder(model).eval()
    b, p, t = 2, 2, 2  # not 0 or 1, so that nothing is specialised
    ids = torch.tensor([PROMPT[:t]] * b)
    beam = torch.arange(b)
    past = [torch.randn(b, HEADS, p, HEAD_DIM) for _ in range(2 * LAYERS)]
    cross = [torch.randn(1, HEADS, FRAMES, HEAD_DIM) for _ in range(2 * LAYERS)]
    inputs = ["input_ids", "beam_idx"] + cache_names("past") + cache_names("cross")
    outputs = ["logits"] + cache_names("present")
    axes = {"input_ids": {0: "batch", 1: "tokens"}, "beam_idx": {0: "batch"}, "logits": {0: "batch"}}
    axes |= {n: {0: "batch", 2: "past"} for n in cache_names("past")}
    axes |= {n: {0: "batch", 2: "past + tokens"} for n in cache_names("present")}
    with torch.no_grad():
        torch.onnx.export(
            dec, (ids, beam, *past, *cross), str(out / "decoder.onnx"),
            input_names=inputs, output_names=outputs, dynamic_axes=axes,
            opset_version=OPSET, dynamo=False, do_constant_folding=True,
        )
    tmp.rmdir()


def quantize(src: Path, dst: Path):
    import logging
    from onnxruntime.quantization.matmul_nbits_quantizer import MatMulNBitsQuantizer
    logging.getLogger("onnxruntime.quantization.matmul_nbits_quantizer").setLevel(logging.WARNING)

    m = onnx.load(str(src))
    # The output projection shares its matrix with the embedding: kept 32-bit, as in the
    # Hugging Face files.
    shared = {i.name for i in m.graph.initializer if list(i.dims) == [1280, 51866]}
    exclude = [n.name for n in m.graph.node if n.op_type == "MatMul" and shared & set(n.input)]
    q = MatMulNBitsQuantizer(m, bits=4, block_size=32, is_symmetric=True, nodes_to_exclude=exclude)
    q.process()
    dst.unlink(missing_ok=True)
    q.model.save_model_to_file(str(dst), use_external_data_format=False)
    print(f"{dst.name}: {dst.stat().st_size / 1e6:.0f} MB, kept 32-bit: {exclude}")


# ---------------------------------------------------------------------------- verification

def load_audio(path: Path, start: float) -> np.ndarray:
    raw = subprocess.run(
        ["ffmpeg", "-v", "error", "-ss", str(start), "-t", "30", "-i", str(path),
         "-ac", "1", "-ar", "16000", "-f", "f32le", "-"],
        check=True, capture_output=True).stdout
    return np.frombuffer(raw, dtype=np.float32)


def suppressor(generation_config):
    suppress = np.array(generation_config["suppress_tokens"])
    begin = np.array(generation_config["begin_suppress_tokens"])

    def pick(logits, step):
        logits = logits.copy()
        logits[suppress] = -np.inf
        logits[NO_TIMESTAMPS] = -np.inf  # the app always writes timestamps
        if step == 0:
            logits[begin] = -np.inf
        return int(np.argmax(logits))
    return pick


def session(path: Path):
    import onnxruntime as ort
    opts = ort.SessionOptions()
    return ort.InferenceSession(str(path), opts, providers=["CPUExecutionProvider"])


def describe(name, s, path: Path):
    m = onnx.load(str(path), load_external_data=False)
    ops = sorted({(n.domain or "ai.onnx") + "." + n.op_type for n in m.graph.node})
    sub = any(a.type in (onnx.AttributeProto.GRAPH, onnx.AttributeProto.GRAPHS) for n in m.graph.node for a in n.attribute)
    opset = {o.domain or "ai.onnx": o.version for o in m.opset_import}
    print(f"{name}: opsets {opset}, subgraphs: {sub}, ops: {' '.join(ops)}")
    for kind, values in (("in ", s.get_inputs()), ("out", s.get_outputs())):
        for v in values:
            print(f"  {kind} {v.name:18} {v.type:16} {v.shape}")


class Ours:
    """Runs one of our encoder/decoder pairs."""

    def __init__(self, enc: Path, dec: Path):
        self.enc, self.dec = session(enc), session(dec)

    def encode(self, features):
        return self.enc.run(None, {"input_features": features})

    def start(self, batch):
        return [np.zeros((batch, HEADS, 0, HEAD_DIM), np.float32)] * (2 * LAYERS)

    def step(self, ids, beam, past, cross):
        feed = {"input_ids": np.asarray(ids, np.int64), "beam_idx": np.asarray(beam, np.int64)}
        feed |= dict(zip(cache_names("past"), past)) | dict(zip(cache_names("cross"), cross))
        logits, *present = self.dec.run(None, feed)
        return logits, present

    def greedy(self, features, pick, limit=224):
        cross = self.encode(features)
        logits, past = self.step([PROMPT], [0], self.start(1), cross)
        tokens = []
        while len(tokens) < limit:
            t = pick(logits[0], len(tokens))
            if t == EOT:
                break
            tokens.append(t)
            logits, past = self.step([[t]], [0], past, cross)
        return tokens


def hf_greedy(folder: Path, features, pick, limit=224):
    """Greedy decoding with the Hugging Face q4 files (merged decoder)."""
    enc = session(folder / "encoder_model_q4.onnx")
    dec = session(folder / "decoder_model_merged_q4.onnx")
    state = enc.run(None, {"input_features": features})[0]
    names = [i.name for i in dec.get_inputs() if i.name.startswith("past_key_values.")]
    cache = {n: np.zeros((1, HEADS, 0, HEAD_DIM), np.float32) for n in names}
    ids, cached, tokens = [PROMPT], False, []
    while True:
        out = dec.run(None, {"input_ids": np.array(ids, np.int64), "encoder_hidden_states": state,
                             "use_cache_branch": np.array([cached]), **cache})
        result = dict(zip([o.name for o in dec.get_outputs()], out))
        for n in names:
            if not (cached and ".encoder." in n):
                cache[n] = result[n.replace("past_key_values", "present")]
        cached = True
        t = pick(result["logits"][0, -1], len(tokens))
        if t == EOT or len(tokens) >= limit:
            return tokens
        tokens.append(t)
        ids = [[t]]


def verify(model, processor, out: Path, audio_path: Path, start: float, steps: int, hf: Path | None):
    pick = suppressor(model.generation_config.to_dict())
    audio = load_audio(audio_path, start)
    features = processor.feature_extractor(audio, sampling_rate=16000, return_tensors="np").input_features
    features = features.astype(np.float32)
    print(f"audio: {len(audio) / 16000:.1f} s from {start} s, features {features.shape}")

    # PyTorch reference: the Hugging Face model itself, without cache, greedy.
    with torch.no_grad():
        state = model.model.encoder(torch.from_numpy(features)).last_hidden_state
        seq, ref_logits = list(PROMPT), []
        for step in range(steps + 1):
            out_t = model(encoder_outputs=(state,), decoder_input_ids=torch.tensor([seq]), use_cache=False)
            row = out_t.logits[0, -1].numpy()
            ref_logits.append(row)
            seq.append(pick(row, step))
    ref_tokens = seq[3:]

    ours = Ours(out / "encoder.onnx", out / "decoder.onnx")
    describe("encoder.onnx", ours.enc, out / "encoder.onnx")
    describe("decoder.onnx", ours.dec, out / "decoder.onnx")
    cross = ours.encode(features)
    with torch.no_grad():
        ref_cross = Encoder(model).eval()(torch.from_numpy(features))
    print("encoder vs torch, max abs diff per output:",
          " ".join(f"{np.abs(a - b.numpy()).max():.1e}" for a, b in zip(cross, ref_cross)))
    logits, past = ours.step([PROMPT], [0], ours.start(1), cross)
    diffs = [np.abs(logits[0] - ref_logits[0]).max()]
    for step in range(steps):
        logits, past = ours.step([[ref_tokens[step]]], [0], past, cross)
        diffs.append(np.abs(logits[0] - ref_logits[step + 1]).max())
    print(f"32-bit ONNX vs PyTorch (teacher forcing on the PyTorch greedy tokens): prompt step "
          f"{diffs[0]:.2e}, {steps} cached steps max {max(diffs[1:]):.2e}, "
          f"mean {np.mean(diffs[1:]):.2e}, past length at the end {past[0].shape[2]}")

    # Batch: five different texts with a cache, reordered by beam_idx, against the
    # reordered texts run from scratch without cache (P = 0, all tokens at once).
    b = 5
    base = ref_tokens[:6]
    texts = [PROMPT + base[:4] + [base[4 + (j % 2)], ref_tokens[6 + j]] for j in range(b)]
    logits, past = ours.step([PROMPT] * b, list(range(b)), ours.start(b), cross)
    for k in range(3, len(texts[0])):
        logits, past = ours.step([[t[k]] for t in texts], list(range(b)), past, cross)
    beam = [2, 2, 0, 4, 1]
    new = [ref_tokens[12 + j] for j in range(b)]
    cached_logits, present = ours.step([[t] for t in new], beam, past, cross)
    full = [texts[s] + [new[j]] for j, s in enumerate(beam)]
    fresh, fresh_present = ours.step(full, list(range(b)), ours.start(b), cross)
    with torch.no_grad():
        torch_logits = model(encoder_outputs=(state.expand(b, -1, -1),),
                             decoder_input_ids=torch.tensor(full), use_cache=False).logits[:, -1].numpy()
    print(f"B=5, beam_idx {beam}, past length {past[0].shape[2]}: cached vs from scratch "
          f"{np.abs(cached_logits - fresh).max():.2e}, present caches "
          f"{max(np.abs(a - c).max() for a, c in zip(present, fresh_present)):.2e}, "
          f"cached vs PyTorch {np.abs(cached_logits - torch_logits).max():.2e}, "
          f"argmax equal: {(cached_logits.argmax(1) == torch_logits.argmax(1)).all()}")

    # 4 bits: greedy text, and against the Hugging Face q4 files.
    q4 = Ours(out / f"{Q4}.encoder.onnx", out / f"{Q4}.decoder.onnx")
    describe(f"{Q4}.encoder.onnx", q4.enc, out / f"{Q4}.encoder.onnx")
    describe(f"{Q4}.decoder.onnx", q4.dec, out / f"{Q4}.decoder.onnx")
    tok = processor.tokenizer
    full32 = ours.greedy(features, pick)
    t0 = time.time()
    ours4 = q4.greedy(features, pick)
    t_ours = time.time() - t0
    print(f"32-bit ONNX greedy ({len(full32)} tokens): {tok.decode(full32, decode_with_timestamps=True)}")
    print(f"q4 greedy ({len(ours4)} tokens, {t_ours:.1f} s): {tok.decode(ours4, decode_with_timestamps=True)}")

    def agreement(a, c):
        same = next((i for i, (x, y) in enumerate(zip(a, c)) if x != y), min(len(a), len(c)))
        import difflib
        ratio = difflib.SequenceMatcher(a=a, b=c, autojunk=False).ratio()
        return f"identical prefix {same} tokens, lengths {len(a)}/{len(c)}, sequence match {ratio:.3f}"

    print(f"q4 vs 32-bit ONNX: {agreement(ours4, full32)}")
    if hf:
        t0 = time.time()
        theirs = hf_greedy(hf, features, pick)
        print(f"HF q4 greedy ({len(theirs)} tokens, {time.time() - t0:.1f} s): "
              f"{tok.decode(theirs, decode_with_timestamps=True)}")
        print(f"our q4 vs HF q4: {agreement(ours4, theirs)}")
        print(f"HF q4 vs 32-bit ONNX: {agreement(theirs, full32)}")


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while chunk := f.read(1 << 20):
            h.update(chunk)
    return h.hexdigest()


def install(repository: str, cache: Path, out: Path, models: Path):
    """Puts the 4-bit pair, the token file and the manifest into the models folder."""
    from huggingface_hub import hf_hub_download
    models.mkdir(parents=True, exist_ok=True)
    files = []
    for end in (".encoder.onnx", ".decoder.onnx"):
        shutil.copyfile(out / (Q4 + end), models / (Q4 + end))
        files.append(models / (Q4 + end))
    parts = {name: json.loads(Path(hf_hub_download(repository, name, cache_dir=cache)).read_text())
             for name in ("vocab.json", "added_tokens.json", "generation_config.json")}
    tokens = models / (Q4 + ".tokens")
    tokens.write_text(json.dumps({
        "vocab": parts["vocab.json"],
        "added_tokens": parts["added_tokens.json"],
        "suppress_tokens": parts["generation_config.json"]["suppress_tokens"],
        "begin_suppress_tokens": parts["generation_config.json"]["begin_suppress_tokens"],
    }, ensure_ascii=False))
    files.append(tokens)
    manifest = {
        "name": MANIFEST,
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
    # A new file rather than new contents: the old one may be linked from elsewhere.
    new = models / f"{MANIFEST}.json.new"
    new.write_text(json.dumps(manifest, indent=2))
    os.replace(new, models / f"{MANIFEST}.json")
    print(json.dumps(manifest, indent=2))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repository", default=REPOSITORY)
    ap.add_argument("--out", type=Path, default=Path("../../target/whisper-export"))
    ap.add_argument("--cache", type=Path, help="Hugging Face download folder (default: OUT/hf-cache)")
    ap.add_argument("--skip-export", action="store_true", help="use the files that are already in OUT")
    ap.add_argument("--install", type=Path, metavar="MODELS", help="put the 4-bit model into this models folder")
    ap.add_argument("--verify", type=Path, metavar="AUDIO", help="check the exported files on this audio")
    ap.add_argument("--start", type=float, default=60.0, help="where the 30 s window starts, seconds")
    ap.add_argument("--steps", type=int, default=24, help="cached decoder steps to compare with PyTorch")
    ap.add_argument("--compare-hf", type=Path, metavar="DIR",
                    help="folder with encoder_model_q4.onnx and decoder_model_merged_q4.onnx")
    args = ap.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)

    from transformers import WhisperForConditionalGeneration, WhisperProcessor
    cache = args.cache or args.out / "hf-cache"
    model = WhisperForConditionalGeneration.from_pretrained(
        args.repository, cache_dir=cache, torch_dtype=torch.float32, attn_implementation="eager").eval()
    processor = WhisperProcessor.from_pretrained(args.repository, cache_dir=cache)

    if not args.skip_export:
        export(model, args.out)
        quantize(args.out / "encoder.onnx", args.out / f"{Q4}.encoder.onnx")
        quantize(args.out / "decoder.onnx", args.out / f"{Q4}.decoder.onnx")
    for f in sorted(args.out.glob("*.onnx*")):
        print(f"{f.name}: {f.stat().st_size:,} bytes")
    if args.install:
        install(args.repository, cache, args.out, args.install)
    if args.verify:
        verify(model, processor, args.out, args.verify, args.start, args.steps, args.compare_hf)


if __name__ == "__main__":
    main()
