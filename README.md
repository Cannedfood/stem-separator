# Stem Separator

A free, open-source desktop app for musicians: split songs into drums, bass, vocals and more, to
sample, learn a part or play along. Everything runs on your own computer.

**Website: <https://aze.band/stems>** · **Downloads: <https://github.com/Cannedfood/stem-separator/releases/latest>**

![The main window: a song library on the left, and four stems (drums, bass, other, vocals) as coloured waveforms with a beat grid, sections and a looped chorus](website/src/assets/app.png)

- **Hear every part on its own:** each stem has its own track with volume, mute and solo, and
  is an ordinary audio file that other programs can open.
- **See how the song is built:** bars and beats, tempo, key, sections and chords are detected.
  Tempo, sections and chords can be corrected by hand.
- **Works with any graphics card, or none:** nothing is uploaded, and it runs offline once the
  models are installed.

![Close-up of the timeline: bar numbers, a chord lane with chord names, and the stem waveforms on a beat grid](website/src/assets/chords.png)

## Building from source

You need [Rust](https://rustup.rs) for the app, and Node.js for the website.

The app links its own build of ONNX Runtime, which is made once, in minutes to an hour, by a
script that needs git, cmake, ninja, a C++ compiler and [uv](https://docs.astral.sh/uv/)
(on Windows run it in Git Bash; it needs Visual Studio or its Build Tools, and no ninja):

```bash
tools/onnxruntime/build.sh
```

```bash
cargo run --release -p stem-app
```

- `node tools/publish.mjs` builds and publishes the website, uploading only what changed
  (`--models` also publishes the models, `--dry-run` only shows what would happen).
  GitHub does the same after a push that changes the website (`.github/workflows/website.yml`),
  with the screenshots that are checked in.
- `.github/workflows/release.yml` builds the app for Linux, Windows and macOS on GitHub and
  publishes it as a release, six hours after a push that changes the app.
- `tools/screenshots.sh` takes the website's screenshots anew (Linux only); `tools/publish.mjs` runs it.
- `packaging/arch/PKGBUILD` builds a package for Arch Linux; the website says how to install
  it with paru straight from this repository. The menu entry and icon are in `packaging/`.
- `cargo run --profile profiling --features profile` builds the app with performance
  instrumentation for the [Tracy profiler](https://github.com/wolfpld/tracy), which shows
  how long each frame took and what the app did in it; `crates/core/src/profiler.rs` says more.
- `tools/export/fetch-models.sh` exports or downloads the models into `models/`; the
  scripts it uses are next to it.

## Principles

[PRINCIPLES.md](PRINCIPLES.md) states the goal of the project and what every feature is decided
by, including the goals that are not yet met.

## Licence

[GPL-3.0-or-later](LICENSE).
