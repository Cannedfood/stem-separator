"""Write operators.config: the operators that the app's models need from ONNX Runtime.

tools/onnxruntime/build.sh builds an ONNX Runtime that holds only these. Run this again
when a model is added or exported anew, then build.sh:

    uv run --no-project --with onnxruntime==1.31.0 --with onnx operators.py

The operators of the model files are not all: when ONNX Runtime loads a model it replaces
some operators by its own, faster ones (Gelu, FusedConv, the `nchwc` convolutions).
Which ones depends on the processor, so EXTRA below adds those that other processors
may get for the same models; what this machine gets is found by letting ONNX Runtime
write out each model as it runs it.
"""

import argparse
import collections
import tempfile
from pathlib import Path

import onnx
import onnxruntime as ort

HERE = Path(__file__).parent
MODELS = [HERE / "../../models", HERE / "../../crates/analysis/models"]
EXTRA = {
    ("com.microsoft", 1): {"BiasGelu", "FastGelu", "FusedConv", "FusedGemm", "FusedMatMul", "Gelu",
                           "QuickGelu", "SkipLayerNormalization"},
    ("com.microsoft.nchwc", 1): {"AveragePool", "Conv", "GlobalAveragePool", "GlobalMaxPool", "MaxPool",
                                 "ReorderInput", "ReorderOutput", "Upsample"},
}


def operators(path: Path, into):
    model = onnx.load(str(path), load_external_data=False)
    opsets = {o.domain or "ai.onnx": o.version for o in model.opset_import}

    def walk(graph):
        for node in graph.node:
            domain = node.domain or "ai.onnx"
            into[(domain, opsets.get(domain, 1))].add(node.op_type)
            for attribute in node.attribute:
                if attribute.type == onnx.AttributeProto.GRAPH:
                    walk(attribute.g)

    walk(model.graph)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", type=Path, default=HERE / "operators.config")
    args = ap.parse_args()

    found = collections.defaultdict(set)
    for key, names in EXTRA.items():
        found[key] |= names
    files = sorted(f for folder in MODELS for f in folder.glob("*.onnx"))
    if not files:
        raise SystemExit("no models: tools/export/fetch-models.sh makes them")
    with tempfile.TemporaryDirectory() as tmp:
        for file in files:
            operators(file, found)
            options = ort.SessionOptions()
            options.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
            options.optimized_model_filepath = str(Path(tmp) / file.name)
            options.add_session_config_entry(
                "session.optimized_model_external_initializers_file_name", file.name + ".data")
            options.log_severity_level = 3
            ort.InferenceSession(str(file), options, providers=["CPUExecutionProvider"])
            operators(Path(tmp) / file.name, found)
            for left in Path(tmp).iterdir():
                left.unlink()

    lines = ["# The operators the app's models need from ONNX Runtime: domain;opset;operators.",
             "# Written by operators.py, read by build.sh. From:"]
    lines += [f"#   {file.name}" for file in files]
    lines += [f"{domain};{opset};{','.join(sorted(names))}" for (domain, opset), names in sorted(found.items())]
    args.out.write_text("\n".join(lines) + "\n")
    print(args.out.read_text())


if __name__ == "__main__":
    main()
