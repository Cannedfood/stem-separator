#!/usr/bin/env bash
# Builds ONNX Runtime for the app as one static library in onnxruntime/lib
# (libonnxruntime.a, or onnxruntime.lib on Windows), and checks that every model in ./models
# loads with it.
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
# Needs git, cmake, a C++ compiler and uv, and ninja except on Windows; downloads the
# sources of ONNX Runtime and of what it is made of (about 3 GB with the build, in
# target/onnxruntime; `cargo clean` removes that, but not the library, which is all that
# later builds need). Takes from a few minutes to over an hour, depending on the processor.
#
# Linux and Windows use the graphics card through Vulkan, macOS through Metal. Dawn's
# default on Windows is Direct3D 12, but its shader compiler (dxcompiler.dll) can only be a
# file next to the executable, while Vulkan comes with every graphics driver.
#
# On Windows: in Git Bash, with Visual Studio or its Build Tools. The C++ runtime is linked
# in too, as .cargo/config.toml has it for the Rust code, so the app does not need the
# "Visual C++ Redistributable" installed.
set -euo pipefail

# The version that the `ort-sys` crate in Cargo.lock is made for: the one in the addresses
# of its build/download/dist.tsv. Another version may not match its bindings.
version=1.31.0

case $(uname -s) in
  Linux) system=linux tools='ninja ar' ;;
  Darwin) system=macos tools='ninja libtool' ;;
  MINGW* | MSYS*) system=windows tools=cygpath ;;
  *) echo "only for Linux, macOS and Windows (Git Bash)" >&2; exit 1 ;;
esac
for tool in git cmake uv $tools; do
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
  # Windows allows only short paths unless asked, and Dawn's are long.
  git -c core.longpaths=true clone --depth 1 --branch v$version https://github.com/microsoft/onnxruntime.git "$src"
fi

if [[ $system == windows ]]; then
  vswhere=$(cygpath -F 42)/'Microsoft Visual Studio/Installer/vswhere.exe'
  [[ -e $vswhere ]] || { echo "Visual Studio or its Build Tools are needed" >&2; exit 3; }
  case $("$vswhere" -latest -products '*' -property installationVersion) in
    17.*) generator='Visual Studio 17 2022' ;;
    18.*) generator='Visual Studio 18 2026' ;;
    *) echo "Visual Studio 2022 or 2026 is needed" >&2; exit 3 ;;
  esac
  options=(--enable_msvc_static_runtime)
  defines=(onnxruntime_ENABLE_DAWN_BACKEND_VULKAN=ON onnxruntime_ENABLE_DAWN_BACKEND_D3D12=OFF)
  # ONNX Runtime has Dawn build the Direct3D shader compiler (a whole LLVM) even without
  # Direct3D, and offers no option against it.
  sed -i 's/set(DAWN_USE_BUILT_DXC ON /set(DAWN_USE_BUILT_DXC OFF /' \
    "$src/cmake/external/onnxruntime_external_deps.cmake"
else
  generator=Ninja
  options=()
  defines=()
fi

# The build script reads operators.config with the Python module flatbuffers.
# FETCHCONTENT_TRY_FIND_PACKAGE_MODE: never the system's abseil, protobuf and the like, whose
# versions differ from what this ONNX Runtime wants.
# ${a[@]+"${a[@]}"}: the bash of macOS takes an empty list for an unset variable.
uv run --no-project --python 3.12 --with flatbuffers --with numpy --with packaging --with setuptools \
  python "$src/tools/ci_build/build.py" \
  --build_dir "$build" --config Release --update --build --parallel \
  --use_webgpu --no_telemetry --include_ops_by_config "$here/operators.config" \
  --skip_tests --skip_submodule_sync --compile_no_warning_as_error --cmake_generator "$generator" \
  ${options[@]+"${options[@]}"} \
  --cmake_extra_defines onnxruntime_BUILD_UNIT_TESTS=OFF FETCHCONTENT_TRY_FIND_PACKAGE_MODE=NEVER \
  ${defines[@]+"${defines[@]}"}
# ONNX Runtime uses RE2, but a build of static libraries alone does not build it.
# With Visual Studio, CMake finds its project only in the folder that holds it.
re2=$build/Release
[[ $system != windows ]] || re2=$re2/_deps/re2-build
cmake --build "$re2" --config Release --target re2

# All static libraries in one, which is what `ort-sys` links without knowing the build's
# folders. Left out: what only the build itself runs (the protobuf compiler and the full
# protobuf library it needs; ONNX Runtime uses the lite one), and the sources of the
# dependencies, some of which hold libraries for their tests.
cd "$build/Release"
if [[ $system == windows ]]; then
  library=$lib/onnxruntime.lib
  rm -f "$library"
  find "$PWD" -name '*.lib' ! -path '*-src/*' ! -name 'libprotoc*.lib' ! -name libprotobuf.lib \
    ! -name onnxruntime_providers_shared.lib | sort | cygpath -w -f - | sed 's/.*/"&"/' > libraries.txt
  # The last of them: the newest, if there are several.
  librarian=$("$vswhere" -latest -products '*' -find 'VC\Tools\MSVC\**\bin\Hostx64\x64\lib.exe' | tr -d '\r' | tail -1)
  "$(cygpath -u "$librarian")" -nologo -out:"$(cygpath -w "$library")" @libraries.txt
else
  library=$lib/libonnxruntime.a
  rm -f "$library"
  find . -name '*.a' ! -path '*-src/*' ! -name libprotoc.a ! -name libprotobuf.a | sort > libraries.txt
  if [[ $system == macos ]]; then
    libtool -static -no_warning_for_no_symbols -o "$library" -filelist libraries.txt
  else
    { echo "create $library"; sed 's/^/addlib /' libraries.txt; echo save; echo end; } | ar -M
  fi
fi
cd "$root"
ls -l "$library"

# cargo does not notice that the library changed.
cargo clean --release -p ort-sys

# Every model has to load with it, without and with the graphics card. Where the models are
# not there (the release builds on GitHub, which have no graphics card either) this is left
# out: the same operators were checked where operators.config was made.
if [[ -d $root/models ]]; then
  cargo run --release -p stem-cli -- load-models models crates/analysis/models
else
  echo "no ./models: not checked whether the models load (tools/export/fetch-models.sh makes them)"
fi
echo "built $library"
