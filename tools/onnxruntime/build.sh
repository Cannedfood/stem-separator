#!/usr/bin/env bash
# Builds ONNX Runtime for the app as one static library, onnxruntime/lib/libonnxruntime.a,
# and checks that every model in ./models loads with it.
#
# Why: the ONNX Runtime that the `ort` crate downloads holds every operator there is and
# needs the GPU code (Dawn) as a shared library next to the executable. This build links
# Dawn in and leaves out the operators that none of the app's models use
# (operators.config). On Linux that is one file of 96 MB instead of two of 105 MB.
#
# Every cargo build of this checkout links the library: .cargo/config.toml points the
# `ort-sys` crate at it (ORT_LIB_LOCATION). So run this once before the first build, and
# again when `version` below or operators.config changes.
#
# When a model is added or exported anew, run operators.py first: an operator that is not
# in operators.config makes the model fail to load ("Kernel not found").
#
# Needs git, cmake, ninja, a C++ compiler and uv; downloads the sources of ONNX Runtime and
# of what it is made of (about 3 GB with the build, in target/onnxruntime; `cargo clean`
# removes that, but not the library, which is all that later builds need). Takes a few
# minutes. Linux only so far: macOS needs `libtool -static` instead of `ar -M` below, and
# Windows `lib.exe` and the DirectX libraries; neither was tried.
set -euo pipefail

# The version that the `ort-sys` crate in Cargo.lock is made for: the one in the addresses
# of its build/download/dist.tsv. Another version may not match its bindings.
version=1.31.0

[[ $(uname -s) == Linux ]] || { echo "only Linux so far, see the top of $0" >&2; exit 1; }
for tool in git cmake ninja uv ar; do
  command -v $tool >/dev/null || { echo "$tool is needed" >&2; exit 3; }
done

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
out=$root/target/onnxruntime
src=$out/src-$version
build=$out/build-$version
lib=$root/onnxruntime/lib
mkdir -p "$out" "$lib"

if [[ ! -e $src/build.sh ]]; then
  git clone --depth 1 --branch v$version https://github.com/microsoft/onnxruntime.git "$src"
fi

# The build script reads operators.config with the Python module flatbuffers.
# FETCHCONTENT_TRY_FIND_PACKAGE_MODE: never the system's abseil, protobuf and the like, whose
# versions differ from what this ONNX Runtime wants.
uv run --no-project --python 3.12 --with flatbuffers --with numpy --with packaging --with setuptools \
  python "$src/tools/ci_build/build.py" \
  --build_dir "$build" --config Release --update --build --parallel \
  --use_webgpu --no_telemetry --include_ops_by_config "$here/operators.config" \
  --skip_tests --skip_submodule_sync --compile_no_warning_as_error --cmake_generator Ninja \
  --cmake_extra_defines onnxruntime_BUILD_UNIT_TESTS=OFF FETCHCONTENT_TRY_FIND_PACKAGE_MODE=NEVER
# ONNX Runtime uses RE2, but a build of static libraries alone does not build it.
ninja -C "$build/Release" re2

# All static libraries in one, which is what `ort-sys` links without knowing the build's
# folders. Left out: what only the build itself runs (the protobuf compiler and the full
# protobuf library it needs; ONNX Runtime uses the lite one).
rm -f "$lib/libonnxruntime.a"
(
  cd "$build/Release"
  {
    echo "create $lib/libonnxruntime.a"
    # Not the sources of the dependencies: some hold `.a` files for their tests.
    find . -name '*.a' ! -path '*-src/*' ! -name libprotoc.a ! -name libprotobuf.a | sort | sed 's/^/addlib /'
    echo save
    echo end
  } | ar -M
)
ls -l "$lib/libonnxruntime.a"

# cargo does not notice that the library changed.
(cd "$root" && cargo clean --release -p ort-sys)

# Every model has to load with it, without and with the graphics card. Where the models are
# not there (the release builds on GitHub, which have no graphics card either) this is left
# out: the same operators were checked where operators.config was made.
if [[ -d $root/models ]]; then
  (cd "$root" && cargo run --release -p stem-cli -- load-models models crates/analysis/models)
else
  echo "no ./models: not checked whether the models load (tools/export/fetch-models.sh makes them)"
fi
echo "built $lib/libonnxruntime.a"
