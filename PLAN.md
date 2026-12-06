# Stem Separator — Implementation Plan

A locally running desktop app that separates songs into stems (Demucs) and shows them in a
DAW-style view with playback, a beat grid, a tempo/time-signature lane and song sections.

Status of the repo when this was written: empty Cargo project (`src/main.rs` hello world).

> **Not verified yet:** crate versions, the current state of gpui on crates.io, and the
> ONNX-export path for Demucs are written from memory, not checked against live docs.
> Milestone 0 exists to verify exactly those before anything is built on top of them.

---

## Status (2026-12-06)

M0–M7 are implemented; M8 (polish, packaging) is not started.

| Milestone | State | Checked how |
|---|---|---|
| M0 spikes | done | gpui window runs here; Rust output matches PyTorch to 3e-5 on a reference segment |
| M1 foundations | done | unit tests (settings, store, jobs, tempo map), CLI `scan` |
| M2 separation | done | CLI `separate`: 3:18 song in ~22 s on CPU, stems sum back to the mix |
| M3 playback | done | offline mixer tests (seek, loop wrap, gains); CLI `play` with a loop |
| M4 app shell + library | built | screenshot only |
| M5 DAW view | built | screenshot only |
| M6 tempo map + sections | built | screenshot of stored data only |
| Song analysis (added later, see §8) | built | unit tests incl. parity with PyTorch for the beat model; CLI `analyze` on two real songs; app run checked through the database only |
| M7 setup wizard | built | unattended run tested end to end in a sandbox (scan, model install from a folder, whole-library separation, warnings report); question pages checked by screenshot, their buttons and pickers not clicked |
| Settings screen (next step 6, partly) | built | screenshot only; Save, Cancel, folder pickers and Remove not clicked |
| Model picker + "Separate again" (next step 7, partly) | built | all three models exported and separated through the CLI; the DAW view loads the newest separation; the "Stems" dialog was checked by screenshot, its Show / Separate buttons not clicked |
| Incremental stem loading + peaks cache | built | loader tested against one-shot decoding (unit test); growing waveform, cached waveform with a veil over the unloaded part and playback during loading seen in screenshots |
| Typed stem volume, double-click reset | built | screenshot only; typing and double-click not tried |
| Settings table of contents, keyboard shortcuts | built | layout by screenshot; jumping, Esc, Ctrl+S and the other keys not tried |

**Not exercised:** everything that needs mouse or keyboard in the app — search typing,
Add folder, Separate button, play/pause, mute/solo/volume, zoom/scroll, dragging selections,
creating/resizing/renaming sections, adding/editing tempo events, looping from the UI.
There is no input-automation tool on this machine, so these were only compiled and read.

Keyboard shortcuts (main window, not while typing in a text field): Space play/pause,
Home rewind, Left/Right seek 5 s, `+`/`-` zoom, F fit, Esc clear selection, 1–9 mute stem,
Alt+1–9 solo stem, Ctrl+R song data dialog, Ctrl+F search, Ctrl+, settings, Ctrl+Q quit.
Settings: Esc cancel, Ctrl+S save. On macOS, Cmd takes the place of Ctrl.

Stem loading: stems are decoded on one thread each into buffers the audio thread already
reads (`SharedSamples`), so a song is playable and its waveform visible while it loads.
Peaks are cached next to each stem as `<name>.peaks` (written by the separation, or by the
first load of older stems) and are shown before any audio is decoded.

Deviations from the plan below:

* UI crate is `gpui-kit` 0.12 (gpui-component plus a pinned gpui snapshot published as
  `gpui-pre`), not the `gpui` 0.2 crate — gpui-component no longer builds against that.
* Resampling is an own windowed-sinc resampler instead of `rubato`.
* Waveform peaks are computed when a song is opened (takes milliseconds), not cached in `peaks.bin`.
* Stem FLAC files are padded with up to 4095 frames of silence: symphonia rejects flacenc
  files ending in a short block.
* Tempo events and section names are edited in the transport bar after selecting them, not
  inline; tempo markers cannot be dragged (delete and re-add). The first downbeat is set with
  "Set bar 1 here" at the playhead.
* The wizard's "Model source" is a web address or a local folder of exported models; there is
  no download host yet (open decision 2), so for now point it at `<repo>/models`. The HTTP
  download path is written but has never run against a server. Manual install also works:
  `cd tools/export && uv run export.py htdemucs`, then
  `cargo run -p stemsep-cli -- install-model models htdemucs`.
* The device (automatic / graphics card / CPU) is chosen on the wizard's Models page and in
  Settings; automatic is the default (see item 16).
* `STEMSEP_WIZARD=1` shows the wizard even after setup was completed.
* `STEMSEP_CONFIG_DIR` points the app and CLI at a different settings directory (used for testing).

---

## 1. Architecture overview

```
┌──────────────────────────── gpui app (UI thread) ─────────────────────────────┐
│  Setup wizard │ Library panel (search + list) │ DAW view (rulers, tracks)      │
└───────┬───────────────────┬───────────────────────────┬───────────────────────┘
        │                   │                           │
   Job system          Library store               Audio engine
 (background tasks,   (SQLite, rusqlite)        (cpal output thread,
  progress + ETA)                                lock-free shared state)
        │
 ┌──────┴────────┬──────────────┬───────────────┐
 Scanner      Downloader    Separator       Waveform peaks
 (walkdir,    (reqwest,     (ONNX Runtime   (min/max pyramid,
  lofty)       resumable)    via `ort`)      cached on disk)
```

### Crate layout (Cargo workspace)

| Crate | Contents | Depends on gpui? |
|---|---|---|
| `crates/core` | Data model, SQLite store, settings, tempo map maths, scanner, job system | no |
| `crates/audio` | Decoding, resampling, stem file I/O, peaks, playback engine | no |
| `crates/separator` | Model management, download, Demucs inference | no |
| `crates/analysis` | Beat tracking, tempo-map fitting, key, chords, sections, loudness, stem activity | no |
| `crates/app` | gpui UI: wizard, library panel, DAW view | yes |

Keeping everything except `app` UI-free makes the hard parts (tempo maths, inference,
playback) unit-testable and usable from a small CLI for debugging.

### Main dependencies

| Purpose | Crate |
|---|---|
| UI | `gpui` + `gpui-component` (text input, list, buttons, sliders) |
| Inference | `ort` (ONNX Runtime bindings) |
| STFT / iSTFT | `realfft` / `rustfft` |
| Decoding | `symphonia` (mp3, flac, wav, ogg, aac/m4a) |
| Resampling | `rubato` |
| Stem encoding | `flacenc` (or `hound` for WAV — see open decisions) |
| Audio output | `cpal` |
| Tags | `lofty` |
| Database | `rusqlite` (bundled SQLite, FTS5) |
| Settings | `serde` + `toml` |
| Downloads | `reqwest` (streaming, range requests), `sha2` |
| Paths | `directories` |
| Folder scan / watch | `walkdir` (later `notify`) |

---

## 2. AI runtime

**Decision: run Demucs natively in Rust through ONNX Runtime (`ort`). No Python at runtime.**

Why this is reasonable effort:

* Demucs (`htdemucs`) is a plain feed-forward model at inference time; the only part that
  does not export cleanly to ONNX is the STFT/iSTFT (complex tensors). The known workaround
  is to cut those out of the graph and do them outside the model.
* Everything around the network is straightforward DSP we own in Rust:
  1. decode → resample to 44.1 kHz stereo → normalise
  2. split into overlapping segments (~7.8 s, 25 % overlap)
  3. per segment: STFT in Rust → model (spectrogram + waveform in, both branches out) →
     iSTFT in Rust → sum the two branches
  4. overlap-add with triangular window, de-normalise, write stems
* ONNX Runtime ships as a single shared library, with CPU by default and optional GPU
  execution providers (CUDA, DirectML, CoreML).

What needs Python — **only at development time, never shipped**:

* `tools/export/` : a small script (run with `uv`) that loads the official Demucs
  checkpoints, wraps the model so STFT/iSTFT are outside, exports ONNX, and writes a
  reference input/output pair used by a Rust parity test.
* The exported `.onnx` files are hosted by us and downloaded by the app (see open decisions).

**Fallback (only if Milestone 0 fails):** bundle a relocatable CPython
(python-build-standalone) with `demucs` + CPU PyTorch pre-installed, launched as a
subprocess speaking JSON-lines progress on stdout. The `separator` crate hides this behind
one trait so the rest of the app does not change:

```rust
trait Separator {
    fn separate(&self, input: &AudioBuffer, progress: &dyn Fn(f32)) -> Result<Vec<Stem>>;
}
```

### Models

| Model | Stems | Notes |
|---|---|---|
| `htdemucs` | drums, bass, other, vocals | default, ~80 MB |
| `htdemucs_ft` | same 4 | 4 fine-tuned models, ~4× slower, better quality |
| `htdemucs_6s` | + guitar, piano | experimental quality on piano |

A `models.toml` manifest (embedded, later updatable) lists per model: URL, size, SHA-256,
stem names, segment length. The downloader verifies the hash and supports resume.

---

## 3. Storage

### Locations

* **Settings**: `settings.toml` in the OS config dir (`~/.config/stem-separator/` on Linux).
  This is the only fixed location; it points to everything else.
* **Data dir** (user-chosen in the wizard, default the OS data dir):

```
<data_dir>/
  library.db            SQLite
  models/               *.onnx + ONNX Runtime GPU libs if downloaded
  stems/<track_id>/<model>/
      drums.flac  bass.flac  other.flac  vocals.flac
      peaks.bin         waveform pyramid for all stems
```

The stems dir can be set separately from the DB dir (stems are large; users may want them on
another disk).

### `settings.toml`

```toml
data_dir = "/home/user/.local/share/stem-separator"
stems_dir = "/mnt/big/stems"          # optional, defaults to <data_dir>/stems
library_folders = ["/home/user/Music"]
setup_completed = true

[separation]
default_model = "htdemucs"
device = "auto"                        # auto | cpu | cuda | directml | coreml
download_models = "on_demand"          # on_demand | upfront (what the wizard chose)

[audio]
output_device = "default"
```

### SQLite schema (first version)

```sql
tracks(id, path UNIQUE, file_size, mtime, content_hash,
       title, artist, album, duration_s, sample_rate, channels,
       added_at, missing BOOL)
tracks_fts(title, artist, album)                 -- FTS5, drives the search bar

separations(id, track_id, model, status,         -- queued|running|done|failed
            error, created_at, finished_at)
stems(id, separation_id, name, path, sort_order,
      gain_db, muted BOOL, soloed BOOL)          -- mixer state persists per track

tempo_events(id, track_id, bar, bpm)             -- tempo change at start of bar N
signature_events(id, track_id, bar, numerator, denominator)
grid_anchor(track_id, first_downbeat_s)          -- where bar 1 sits in the audio

sections(id, track_id, name, start_s, end_s, color)
```

Migrations via `PRAGMA user_version` and embedded SQL files.

---

## 4. Setup wizard

The wizard has two strictly separated phases.

### Phase A — questions (all up-front, nothing runs)

1. **Library folders** — add/remove folders; live count of audio files found (cheap
   background count, purely informational).
2. **Storage** — data dir and stems dir, with free-space display.
3. **Assets** — per model a checkbox with download size:
   * "Download now" for selected models, or
   * "Download when first needed" (default for everything except `htdemucs`).
   * Compute device: auto / CPU / GPU (GPU runtime is an additional download, size shown).
4. **Processing** — "Separate my whole library now" / "Separate songs when I open them"
   (default).
5. **Summary** — everything that will happen, total download size, disk space needed,
   **Start** button.

Anything that could turn into a question later is decided here as a policy, e.g. "if a file
can't be read: skip and report at the end". Validation (folder writable, enough disk space,
network reachable when downloads are selected) happens before **Start** is enabled.

### Phase B — unattended run

A single screen with a step list; no dialogs, no prompts, ever.

| Step | Progress | ETA |
|---|---|---|
| Create folders, init database | spinner | — |
| Scan folders | files found so far | — (unknown total) |
| Read metadata | n / total | yes, from rate |
| Download runtime / models | bytes / total, speed | yes |
| Verify downloads | per file | — |
| Separate library (if chosen) | songs n / total + current song % | yes, after first song |

* Overall progress bar plus per-step state (pending / running / done / done with warnings).
* Failures never stop the run or ask anything: they are collected and shown in a final
  report ("3 files skipped", expandable list, retry button for downloads).
* Cancel is always available; everything is resumable (downloads via range requests, scan
  is idempotent, `setup_completed` is only written at the end).
* The same job system and progress UI is reused later for on-demand downloads and
  separations in the main window.

### Job system

`core::jobs`: a queue of jobs running on background threads, each reporting
`Progress { done, total, unit, message }`. ETA is computed centrally from a smoothed rate so
every job gets one for free when it has a known total. Separation jobs run one at a time.

---

## 5. Main window

```
┌────────────┬────────────────────────────────────────────────────────────┐
│ [search…]  │ ▶ ⏹ ⟲   00:42.1   bar 17.3      zoom −/+                   │
│            ├───────────┬────────────────────────────────────────────────┤
│ Song A     │           │ bars/beats ruler            ┐                  │
│ Artist · … │           │ tempo + time-signature lane │ sticky           │
│ Song B     │           │ sections lane               ┘                  │
│ Song C     ├───────────┼────────────────────────────────────────────────┤
│ …          │ Drums MS ▮│ ▁▃▆█▆▃▁▃▆█ waveform + beat grid                │
│            │ Bass  MS ▮│                                                │
│            │ Other MS ▮│                                                │
│            │ Vocals MS▮│                                                │
└────────────┴───────────┴────────────────────────────────────────────────┘
```

### Library panel

* Search field on top, FTS5 prefix query, debounced.
* Virtualised list (gpui `uniform_list`): title, artist · album, duration, and a small
  status badge (not separated / queued / % / ready).
* Selecting a song opens it in the DAW view. If it has no stems: an empty state with a
  "Separate" button (and model picker); if the model is not downloaded, the download is
  queued first automatically.

### DAW view

**Time model.** One `Timeline` struct shared by rulers and tracks: `px_per_second`,
`scroll_x`, and conversions seconds ↔ pixels. Horizontal scroll/zoom (ctrl+wheel, zoom
around cursor) applies to everything; track headers and the three top lanes stay fixed
(sticky left / sticky top).

**Tempo map** (`core::tempo`). Pure, heavily unit-tested:

* Inputs: `first_downbeat_s`, tempo events and signature events, both placed on bar
  boundaries.
* Functions: `time_at(bar, beat)`, `position_at(seconds)`, iteration of grid lines within a
  time range at a given subdivision.
* BPM is interpreted per quarter note; beat length follows the signature denominator.

**Beat grid that scales automatically.** Grid levels: 16 bars → 8 → 4 → 2 → 1 bar → beat →
1/2 beat → 1/4 beat. The renderer picks the finest level whose line spacing is ≥ ~12 px at
the current zoom and draws the next coarser levels with stronger lines. Because spacing
depends on local tempo, the level is chosen per visible tempo region. Ruler labels (bar
numbers) follow the same logic with a larger minimum spacing.

**Tempo / signature lane.** Markers at bar positions showing e.g. `120` and `4/4`.
Double-click on the lane adds an event at the nearest bar; click edits inline; drag moves;
delete removes. The first event (bar 1) always exists. Dragging the bar-1 marker in the
ruler adjusts `first_downbeat_s`.

**Sections lane.** Coloured blocks with names (Intro, Verse, …). Drag on empty lane space
creates a section (snaps to bars, hold a modifier to disable snap); edges are resizable;
double-click renames. **Clicking a section selects its time range**, and while the song is
playing also moves the playhead to the section's start.

**Selection.** A time range `(start_s, end_s)` shown as a highlight across all tracks. Set
by clicking a section or dragging in the ruler; click in the ruler without drag sets the
playhead and clears the selection.

**Tracks.** One row per stem:

* Header: name, volume slider (dB, double-click resets), **M**ute, **S**olo.
* Solo logic: if any track is soloed, only soloed tracks are audible; mute wins over solo.
* Waveform: custom gpui element drawing one min/max column per pixel from the peak
  pyramid, grid lines behind, selection and playhead on top. Muted/non-soloed tracks are
  dimmed.

**Waveform peaks.** Computed once after separation: min/max per 256 samples, then halved
repeatedly (512, 1024, …) into a pyramid stored in `peaks.bin`. Rendering picks the level
closest to the current samples-per-pixel, so drawing cost is independent of song length.

### Playback engine (`audio::engine`)

* `cpal` output stream; the callback mixes all stems: `out = Σ stem[i] * gain[i]`.
* Stems are decoded fully into memory on song open (see open decisions), resampled to the
  device rate if it differs.
* UI ↔ audio thread communication is lock-free: atomics for gain/mute/solo/playing, an
  atomic playhead in frames, a small SPSC command queue for seek / set-loop / load.
* Gain changes are ramped over ~10 ms to avoid zipper noise and clicks.
* **Looping:** when a selection exists, playback wraps from `end` to `start` inside the
  callback (sample-accurate) with a ~5 ms crossfade. Starting playback with a selection
  starts at the selection start.
* UI reads the playhead atomically each frame while playing and repaints the playhead only.
* Transport: space = play/pause, home = go to start, click ruler = seek.

---

## 6. Milestones

Each milestone ends in something runnable.

**M0 — Spikes (de-risk, ~throwaway code)**
1. gpui window on this machine (Linux/Wayland) with a text input from `gpui-component` and
   a custom-painted element; confirm crate versions and that painting ~2000 quads/frame is
   smooth.
2. Demucs export: `tools/export` produces `htdemucs.onnx` with STFT outside; Rust CLI
   separates a song with `ort`; parity test against Python reference (max abs error
   threshold); measure speed on CPU.
   → Decide: Rust runtime (expected) or Python fallback.

**M1 — Foundations**: workspace layout, settings load/save, SQLite + migrations, job system
with progress/ETA, scanner + tag reading. CLI: `scan <folder>` fills the DB.

**M2 — Separation pipeline**: model manifest, resumable verified downloader, full
separation job (decode → separate → write stems → peaks → DB). CLI: `separate <file>`.

**M3 — Playback engine**: load stems, mix, gain/mute/solo, seek, loop. CLI: plays a
separated track with a loop range.

**M4 — App shell + library panel**: main window, search, list, status badges, opening a
song, on-demand separate button wired to the job system.

**M5 — DAW view, read-only**: timeline, tracks with waveforms, track headers wired to the
engine, playhead, transport, zoom/scroll, fixed-tempo grid.

**M6 — Tempo map + sections**: tempo/signature lane editing, auto-scaling grid across
tempo changes, sections lane, selection, click-section-to-select, looping.

**M7 — Setup wizard**: question pages, validation, unattended run screen, final report;
first-launch routing (`setup_completed`).

**M8 — Polish + packaging**: error states, empty states, keyboard shortcuts, persistence of
view state, Linux packaging (AppImage or Flatpak) including the ONNX Runtime library.

The wizard comes late on purpose: it is mostly UI over the jobs built in M1–M2, and until
then a hand-written `settings.toml` is enough for development.

---

## 7. Testing

* `core::tempo`: property tests (`time_at` ∘ `position_at` round-trips, monotonicity across
  tempo/signature changes).
* `separator`: parity test against the Python reference tensors from the export tool.
* `audio::engine`: offline render of the callback into a buffer; assert loop wrap positions,
  solo/mute logic, gain ramps.
* `core::store`: migrations and FTS queries against an in-memory DB.
* UI: manual checklist per milestone; gpui test context for the selection/section logic
  where cheap.

---

## 8. Song analysis

`crates/analysis` detects, per song, and stores in the database (migration 2):

| Data | How | Where it shows |
|---|---|---|
| Beats, downbeats | **Beat This!** (CPJKU, MIT) through ONNX Runtime; log-mel spectrogram and peak picking in Rust | fills the tempo map |
| Tempo map, time signature | `tempo_fit`: bars counted off in beats, one tempo for as long as it keeps every bar line within 40 ms | bars ruler, tempo lane |
| Key, tuning offset | chroma of the pitched stems, Krumhansl-Schmuckler profiles | transport bar |
| Chords | chroma per beat against 24 major/minor triads, bass stem as a hint for the root, Viterbi smoothing | chords lane |
| Sections | self-similarity of bars (harmony + stem levels), checkerboard novelty, repeats grouped as "Part A/B/…" | sections lane |
| Loudness, peak | EBU R 128 integrated loudness, sample peak | transport bar |
| Stem activity | level threshold per stem | strip along the top of each track |

Only beat tracking uses a model; the rest is signal processing. Without stems the analysis
runs on the mix (chords are then worse, there is no stem activity).

* The app analyses a song the first time it is opened with stems (setting
  `analysis.auto`, in the wizard and in Settings). "Analyse again" in the song data dialog
  runs it by hand.
* The detected tempo map is written if the song has none. A manual run replaces an existing
  one only with "Replace the tempo map" ticked (CLI: `--overwrite`).
* UI: the transport bar has one "Song data" button (Ctrl+R) that opens a dialog with the
  stems (models, separate) and the analysis (results, analyse); new detection or separation
  features get a section there. The bar itself only shows the detected key after the title
  and one status note (loading / separating / analysing). Chords are a lane under the
  sections; chords too narrow to name are drawn as a thin strip of colour.
* The beat model is listed with the separation models in the wizard and is installed by
  default.
* The wizard's "whole library now" option analyses every song after separating it (step
  "Analyse songs"), unless automatic analysis is switched off.
* Detected sections are marked `auto`. Editing one makes it the user's. A re-run replaces the
  `auto` ones and adds none while the user has sections of their own.
* The beat model is exported with `cd tools/export && uv run export_beat_this.py --reference`
  and installed like a separation model: `cargo run -p stemsep-cli -- install-model models beat_this`
  (or automatically from the configured model source). Without it everything else still runs,
  and sections fall back to the existing tempo map.
* CLI: `stemsep-cli analyze <track_id> [--overwrite]`.

Known limits: chords are triads only (a seventh is reported as its triad); sections are
letters, not "verse"/"chorus"; key detection is weak on modal songs (the confidence is stored
and a low one is shown with a question mark); the peak is a sample peak, not a true peak;
songs under 30 s are zero-padded for the beat model, which the reference implementation
does not do.

### Candidates for further analysis (researched 2026-12-06, nothing built or tried)

Licences are those of the code repositories; weight licences and ONNX exports are only
confirmed where stated. None of the models was downloaded, converted or run.

| Feature | Candidate | Licence | Notes |
|---|---|---|---|
| Bass / vocal melody as notes | **SwiftF0** (`lars76/swift-f0`) | MIT | ~96k parameters, runs on ONNX, reported ~42x faster than CREPE on the CPU. Both stems are monophonic. Without a model: `pyin` crate (MIT). Others: CREPE (MIT), RMVPE (Apache-2.0), PESTO (LGPL-3.0). |
| Lyrics with word timing | **Whisper** on the vocal stem | MIT | Separating the vocals first is the published state of the art for open lyrics transcription. Word timing is the open part: Whisper gives segment times only. Either read word times from its attention (as `whisper-timestamped` does; that code is AGPL-3.0, so reimplement) or add an alignment model (WhisperX style). Parakeet v3 has word timestamps and a Rust crate (`parakeet-rs`, MIT), but is trained on speech and its weight licence is stated inconsistently. |
| Drum transcription | **ADTOF** | CC BY-NC-SA 4.0 | The one feature without a cleanly licensed model (see below). Alternatives: YourMT3 (GPL-3.0, multi-instrument, large), Magenta OaF Drums (TensorFlow, weight licence unconfirmed), or no model: onsets on DrumSep's kick/snare/cymbal stems. |
| Polyphonic notes to MIDI | **Basic Pitch** (Spotify) | Apache-2.0 | Ships an official ONNX file; best on one instrument at a time, which the stems provide. `midly` writes the MIDI file. Piano only: Transkun (MIT), MT3 (Apache-2.0), no ONNX export confirmed. |
| Key and time-signature changes | no model | | Key analysis per window; signature from Beat This! downbeats (partly there in `tempo_fit`). |
| Section names, repeats | no model | | Refine the existing self-similarity. `all-in-one` (MIT) needs madmom (non-commercial models); SongFormer pulls in two large foundation models with unclear weight licences. Neither is worth it. |
| Finer drum separation | **DrumSep** (`inagoy/drumsep`, 4 stems) | MIT | Separation rather than analysis; an ONNX conversion exists. The better 5–6 stem MDX23C DrumSep weights are community-trained with unclear terms. |
| Quality checks | no model | | Clipping, bleed between stems, hiding near-silent stems (stem activity covers part of it). |

Suggested order: SwiftF0 (small, clean licence, no open question), then Basic Pitch, then
lyrics once the word-timing route is chosen. Not researched: lead/backing vocal separation.
Left out on purpose: tags/similarity (CLAP; helps browsing, not working on a song) and song
identification (Chromaprint with an online lookup breaks "runs locally").

**Licence rule for models** (the project is GPL-3.0-only): share-alike alone is fine (CC BY-SA
4.0 is one-way compatible with GPLv3). Non-commercial licences (CC BY-NC-SA: ADTOF, madmom's
models) are not GPL-compatible, so such a model can only ever be a separate, optional
download labelled "non-commercial use only", never bundled and never a default; a converted
file we host must itself be published under the model's licence. Everything the app does out
of the box stays on MIT/Apache/GPL-compatible models.

---

# Next steps (not requested, likely wanted)

Things outside the brief that the app will feel incomplete without, roughly by value:

1. ~~Automatic BPM / downbeat detection~~ — done, see §8 (runs on the mix, as the model
   was trained on mixes).
2. **Tap tempo and "set downbeat here"** — the quickest manual way to align the grid.
3. **Export** — selected stems or the current mix (optionally only the selected range) to
   WAV/FLAC; drag a stem out of the app into a DAW.
4. **Undo/redo** for tempo, section and mixer edits.
5. **Library maintenance** — rescan, file watcher for the library folders, handling of
   moved/deleted files (matched by content hash), removing stems to free disk space, and a
   disk-usage view.
6. **Settings screen** — *built:* library folders, data and stems folders, default model
   and model source, from the "Settings" button in the title bar. *Still open:* moving
   existing data when a folder changes (currently it is left where it was), re-running the
   wizard.
7. **Model manager** — *built:* a "Stems" dialog (one button in the transport bar; the place for all future
   per-song detection/separation actions) to pick the model per song, keep several
   separations of the same song and switch between them, "Separate again". *Still open:*
   downloading and deleting models from the UI, deleting a single separation.
8. **Job queue panel** — see, reorder, cancel queued separations; batch-separate a
   multi-selection.
9. **Original mix track** — show the unseparated song as an extra (muted) track for A/B.
10. **Metronome / click track** following the tempo map; count-in.
11. **Playback speed and pitch** (time-stretch) — the classic practice-tool feature.
12. **Per-track pan and a master meter/limiter** — summed stems can clip when boosted.
13. **Snap settings and keyboard navigation** — jump by bar/section, nudge selection,
    loop next/previous section.
14. **Section presets/colours.** Automatic section detection is done (§8), without names
    like "verse"/"chorus".
15. **Cover art and richer metadata** in the library; sorting and grouping by artist/album.
16. **GPU acceleration for separation** — done on 2026-12-06 with ONNX Runtime's WebGPU
    provider (`ort` feature `webgpu`; Dawn on Vulkan/D3D12/Metal), so no vendor toolkit and no
    extra download. `separation.device` is `auto | cpu | gpu`; `auto` falls back to the CPU when
    no session can be created on the GPU. On the dev machine (RX 9070 XT) a 3:18 song takes
    about 7 s instead of 22 s, the whole graph runs on the GPU and parity with PyTorch holds
    (`stemsep-cli parity|bench <models_dir> <model> [auto|cpu|gpu]`). Still open:
    * picking the adapter on machines with several GPUs (Dawn chooses; it took the discrete
      card here). The device itself is chosen in the wizard and in Settings;
    * falling back to the CPU when the GPU fails in the middle of a song (out of memory,
      device lost) — today that fails the job;
    * `libwebgpu_dawn.so` must ship next to the executable (the build puts it in `target/`,
      binaries look in their own directory via rpath);
    * a benchmark hint in the wizard ("~40 s per song on this machine");
    * vendor providers (CUDA/TensorRT, MIGraphX) if WebGPU turns out too slow somewhere.
17. **Windows and macOS builds**, signing/notarisation, auto-update. Prepared but never
    built or run there (2026-12-06): library search path for the GPU provider on macOS
    (`.cargo/config.toml`; Windows needs none), shortcuts use Cmd on macOS, the window is
    only see-through on Linux, no console window on Windows release builds. Known gaps:
    ONNX Runtime ships a GPU-capable prebuilt only for x64 Windows, x64 Linux and Apple
    Silicon (Intel Macs and ARM Windows would run on the CPU, if the build finds a binary
    at all); Alt+1–9 for solo may type characters on macOS keyboards.
18. **Licences/attribution screen** (Demucs MIT, model weights, ONNX Runtime, etc.).
19. **Other separation models** (e.g. MDX / Roformer families) behind the same `Separator`
    trait.
20. **More analysis**: notes for bass and vocals, MIDI export, lyrics, drum hits — see
    "Candidates for further analysis" in §8.

---

# Open decisions (please double-check)

Choices made above where there is more than one sensible answer.

| # | Decision taken | Alternatives | Why it's worth a look |
|---|---|---|---|
| 1 | **ONNX Runtime via `ort`** for inference, STFT/iSTFT in Rust | Burn or Candle (pure Rust, need model re-implementation + weight conversion); `tch` (libtorch, ~GBs to ship); bundled Python | Biggest technical bet; M0 validates it. ONNX Runtime is a C++ shared lib, so "Rust runtime" here means Rust bindings, not pure Rust. |
| 2 | **We host converted `.onnx` models** (e.g. GitHub Releases or Hugging Face) | Ship the converter and convert on the user's machine (needs Python → defeats the point); bundle models in the installer (large download, no on-demand) | Needs an account/location you control; also check the weight licence allows redistribution. |
| 3 | **CPU by default, GPU as optional download** | Always ship CUDA (hundreds of MB); CPU only | Affects installer size and wizard complexity. Your machine's GPU vendor decides which provider to do first. |
| 4 | **Default model `htdemucs`** (4 stems) | `htdemucs_ft` (better, 4× slower), `htdemucs_6s` (guitar + piano) | Taste/quality vs. speed. |
| 5 | **Stems stored as FLAC** at 44.1 kHz/16-bit | WAV (bigger, trivial, 32-bit float possible); Opus/OGG (small, lossy) | FLAC ≈ half the disk of WAV; 16-bit loses nothing audible but float WAV is "purer" for export. |
| 6 | **Stems fully decoded into RAM for playback** | Stream from disk with read-ahead ring buffers | Simple and makes looping trivial, but ~100 MB per stem per 5 min as f32 (a 10-min 6-stem song ≈ 1.3 GB). Could store i16 in RAM to halve it. |
| 7 | **SQLite for library + tempo/sections, TOML for settings** | Per-song JSON/TOML sidecar for tempo/sections (portable, hand-editable, survives DB loss) | Sidecars are nicer if you ever want to share/version song annotations. |
| 8 | **Sections stored in seconds**, snapped to the grid only while editing | Store in bars/beats so they move when the tempo map is edited | Seconds keeps sections glued to the audio while you fix the grid; musical positions are nicer once the grid is right. |
| 9 | **Tempo/signature changes only on bar boundaries**, step changes only | Changes at any beat; tempo ramps (accel./rit.) | Much simpler maths and UI; covers most music but not rubato/live recordings. |
| 10 | **Settings file in the fixed OS config dir**, pointing to a user-chosen data dir | Fully portable mode (everything next to the executable) | The wizard question "where to store the database" needs one fixed bootstrap location. |
| 11 | **Stems live in the app's stems dir**, keyed by track id | Next to the source files (`Song.stems/`) | Keeps music folders clean, but stems don't travel with the songs. |
| 12 | **Track identity = path, with content hash as backup** for detecting moves | Hash only; path only | Hashing a large library slows the first scan; could hash lazily. |
| 13 | **`gpui-component` for standard widgets** | Hand-roll inputs/sliders on raw gpui | Extra dependency tracking a fast-moving gpui; saves a lot of work (text input especially). Version pairing needs checking in M0. |
| 14 | **Cargo workspace with four crates** | Single crate with modules | Workspace costs a little ceremony, buys faster incremental builds and UI-free tests. |
| 15 | **Wizard default: separate on demand**, not the whole library | Separate everything during setup | Whole-library separation can take hours on CPU; it is offered, just not default. |
| 16 | **Wizard failure policy: skip, continue, report at the end** | Stop on first error | Follows from "never ask again"; means a setup can finish "with warnings". |
| 17 | **Mixer state (volume/mute/solo) persisted per song** | Reset on every open; solo not persisted | Taste. |
| 18 | **Layout: sticky order is ruler → tempo/signature → sections**, track headers on the left | Tempo and signature as two lanes; headers on the right | Taste; matches most DAWs. |
| 19 | **Linux first** (current dev machine), other platforms as a next step | All three from the start | gpui supports all three, but audio/GPU/packaging differ per OS. |
| 20 | **One separation job at a time** | Parallel jobs | Inference already uses all cores / the GPU; parallelism mostly adds memory pressure. |
