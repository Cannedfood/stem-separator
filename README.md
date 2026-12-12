# Stem Separator

A free, open-source desktop app for musicians: split songs into drums, bass, vocals and more, to
sample, learn a part or play along. Everything runs on your own computer.

**Website and downloads: <https://aze.band/stems>**

## Building from source

You need [Rust](https://rustup.rs) for the app, and Node.js for the website.

```bash
cargo run --release -p stem-app
```

- `node tools/publish.mjs` builds and publishes the website, uploading only what changed
  (`--bundle` also builds the app and publishes it and the models, `--dry-run` only shows
  what would happen).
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
