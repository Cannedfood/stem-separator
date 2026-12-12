#!/usr/bin/env bash
# Builds everything and assembles dist/site/, the folder that tools/publish.mjs --bundle uploads
# to https://aze.band/stems:
#
#   index.html, _astro/    the website
#   download/<archive>     the app only: the executable and the shared libraries it needs
#                          (.tar.gz, .zip on Windows), where the download buttons point
#   models/                the models; the app's model source is <base-url>/models
#
# The pieces come from tools/fetch-models.sh (missing models) and tools/build.sh (app and
# website). Usage: tools/bundle.sh [--skip-build]   (reuses target/release and website/dist)
set -euo pipefail
cd "$(dirname "$0")/.."

case "$(uname -s)" in
  Linux) os=linux; exe= ;;
  Darwin) os=macos; exe= ;;
  MINGW* | MSYS* | CYGWIN*) os=windows; exe=.exe ;;
  *) echo "unsupported OS: $(uname -s)" >&2; exit 1 ;;
esac
arch=$(uname -m)
[[ $arch == amd64 ]] && arch=x86_64
[[ $arch == aarch64 ]] && arch=arm64
name=stem-separator-$os-$arch
site=dist/site

tools/fetch-models.sh
[[ ${1:-} == --skip-build ]] || tools/build.sh

rm -rf "$site"
mkdir -p "$site/download" "$site/models"
cp -r website/dist/. "$site/"

# Only the app: the executable and the shared libraries next to it (the GPU runtime).
app=$(mktemp -d)
trap 'rm -rf "$app"' EXIT
mkdir "$app/stem-separator"
cp target/release/stem-separator$exe "$app/stem-separator/"
shopt -s nullglob
cp target/release/*.so target/release/*.so.* target/release/*.dylib target/release/*.dll \
  "$app/stem-separator/" 2>/dev/null || true
shopt -u nullglob
if [[ $os == windows ]]; then
  archive=$name.zip
  (cd "$app" && { command -v zip >/dev/null && zip -qr "$OLDPWD/$site/download/$archive" stem-separator \
    || powershell -Command "Compress-Archive -Path stem-separator -DestinationPath '$OLDPWD/$site/download/$archive'"; })
else
  archive=$name.tar.gz
  tar -C "$app" -chzf "$site/download/$archive" stem-separator   # -h: follow the .so symlink
fi

# Models, but not models/reference (parity-test data). Hard links: they are over a gigabyte.
for f in models/*; do
  [[ $f == models/reference ]] || cp -l "$f" "$site/models/" 2>/dev/null || cp "$f" "$site/models/"
done

echo
echo "site: $site ($(du -sh "$site" | cut -f1)); app archive $(du -sh "$site/download/$archive" | cut -f1)"
echo "publish it with: node tools/publish.mjs --bundle   (the page expects to be served from /stems, see website/astro.config.mjs)"
