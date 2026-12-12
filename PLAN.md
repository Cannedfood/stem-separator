# Stem Separator — Implementation Plan

A locally running desktop app that separates songs into stems (Demucs) and shows them in a
DAW-style view with playback, a beat grid, a tempo/time-signature lane and song sections.

This file is both the design and its state: "Status" says what exists and how it was
checked, §1–§8 describe the app as built (and say so where something is still only planned),
"Next steps" lists what is not built.

---

## Status (2026-12-06)

M0–M7 are implemented; M8 (polish, packaging) is not started.

| Milestone | State | Checked how |
|---|---|---|
| M0 spikes | done | gpui window runs here; Rust output matches PyTorch to 3e-5 on a reference segment |
| M1 foundations | done | unit tests (settings, store, jobs, tempo map), CLI `scan` |
| M2 separation | done | CLI `separate`: 3:18 song in ~22 s on CPU, stems sum back to the mix |
| M3 playback | done | offline mixer tests (seek, loop wrap, gains); CLI `play` with a loop |
| M4 app shell + library | built | screenshot; search typing, Add folder not tried |
| M5 DAW view | built | in the headless session: play/pause, mute, solo, volume slider, wheel zoom, section click |
| M6 tempo map + sections | built | in the headless session: dragging a selection sets the loop, clicking a section selects it (and seeks while playing); sections created (Shift+S), renamed, moved and resized by dragging and with Alt+Left; time signature markers added (double-click, Shift+T), edited, dragged to another bar, moved with Alt+Right and deleted; chords renamed, moved, resized, added (double-click, Shift+C), set to "No chord" and deleted, each checked in the database; edits seen again after a restart and unchanged by `analyze` without `--overwrite`. Creating a section by dragging on the lane, editing the BPM and Shift to switch the snap off not tried |
| Song analysis (§8) | built | unit tests incl. parity with PyTorch for the beat model; CLI `analyze` on two real songs; results seen in the app |
| Notes, drum hits, MIDI export (§8) | built | unit tests; CLI `analyze` and `midi` on two real songs; in the headless session: notes and hits view with note names, the Notes/Wave and M/S button groups clicked. The notes were not compared with a transcription by hand, the MIDI file was not opened in another program, and "Export MIDI…" in the dialog was not clicked |
| Key changes, section names, quality checks (§8) | built | unit tests; CLI `analyze` on two real songs (section names seen in the app; neither song changes key, so key markers were never seen; the only finding was clipped vocals) |
| Lyrics (§8) | built | unit tests for the pieces around the model; CLI `lyrics` on one real song (German, 4:14: 419 words in about a minute on the CPU, text largely right, some wrong words); in the headless session: "Transcribe" in the dialog run to the end, the words seen under the vocal track. Word times were not checked by ear; other languages, the language field and a song without vocals were not tried |
| M7 setup wizard | built | unattended run tested end to end in a sandbox (scan, model install from a folder, whole-library separation and analysis, warnings report); question pages by screenshot, their buttons and pickers not clicked |
| Settings screen | built | screenshot only; Save, Cancel, folder pickers, Remove, the table of contents, Esc and Ctrl+S not tried |
| Analysis dialog (models, "Separate again", analysis) | built | all three models exported and separated through the CLI; the dialog opens with Ctrl+R and closes with Esc; its Show / Separate / Analyse buttons not clicked |
| GPU separation (WebGPU) | done | parity with PyTorch and a benchmark through the CLI |
| Incremental stem loading + peaks cache | built | loader tested against one-shot decoding (unit test); growing waveform, cached waveform with a veil over the unloaded part and playback during loading seen in screenshots |
| Typed stem volume, double-click reset | built | typed a value and reset by double-click in the headless session |
| Stem formats (FLAC, WAV, Ogg Vorbis, MP3) | built | unit tests: WAV exact, MP3 and Ogg come back with the same length and clicks within 2 samples of where they were; one song separated in each format through the CLI; MP3 stems opened in the app; format picked and saved in Settings |
| Readable stem folders, "Stems folder" button | built | unit tests for the names (reserved characters and names, dots and spaces at the ends, length, other scripts), same-named songs, several models and retagging. Two new same-named songs separated through the CLI into "AC_DC - What_ _Live_" and "… (2)". In the headless session the button and Ctrl+Shift+R called `xdg-open` (a stand-in that logs its arguments) with the right folder, and the button was disabled with its reason on a song without stems. Not tried: a real file manager opening, Windows and macOS |
| Song data in the song folders (§3) | built | unit tests: reading and writing every kind of data, a song without a folder, a folder deleted with the app closed, while it runs and between two operations, one model's folder deleted, folders renamed or copied by hand, a database from before December 2026 being set aside and one of a newer version being refused, dropping a song's tasks from the queue. In the headless session with two real songs: a folder deleted while the app was closed, while the song was open and while its analysis ran (the view, the library list and the queue showed a song never opened, nothing was written afterwards); separated and analysed afresh; one model's folder deleted; mute saved to `separation.json`; a section renamed in `song.json` from outside showed in the app. Not tried: Windows and macOS, a stems dir on a disk that is disconnected, the app and the CLI writing to one song at the same time, libraries of thousands of songs |
| Keyboard shortcuts | built | Space, Ctrl+R and Esc tried; the others not |
| Processing queue (§4, §5) | built | unit tests: a task starts only after what it depends on, cancelling takes direct and indirect dependents along and leaves the rest, a running task stops, a failure does the same as a cancel to its dependents, lanes limit what runs at once, which analysis step waits for which. In the headless session on two real songs: "Separate" queued 2 model installs (from a folder) and 11 tasks; beats ran next to the separation and the tempo map showed before the stems; a waiting task cancelled with its button; the running separation cancelled with Delete (stopped within 2 s, no stems folder left, dependents "Not run", the finished beats untouched); Ctrl+J, Up/Down and Delete; cancelling "Key and tuning" kept the notes of bass and vocals from running while everything else finished and was stored; a model source that does not exist showed the download as failed with its error and the steps behind it as not run; "Cancel all" stopped two running analysis steps within 1.5 s. Not tried: cancelling a real download from the web or a transcription, "Clear finished" beyond one click, playing a song while its tasks run, a queue with more than two songs |
| macOS and Windows | prepared | never built or run there |
| Website (`website/`) | built | built and viewed in a browser at desktop and phone width; not deployed, download and source links are placeholders (`website/src/data/site.ts`) |

The app is operated for checks in a headless Wayland session
(`.claude/skills/run-headless`), never on the user's screen.

Development aids: `STEMSEP_CONFIG_DIR` points the app and CLI at another settings
directory (sandbox for testing); `STEMSEP_WIZARD=1` shows the wizard even after setup;
`STEMSEP_OPEN_TRACK`, `STEMSEP_OPEN_STEMS_DIALOG` and `STEMSEP_OPEN_SETTINGS` open the app in
a given state (table in the run-headless skill).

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
| `crates/core` | Data model, library store (SQLite listing, song folders), settings, tempo map maths, scanner, job system | no |
| `crates/audio` | Decoding, resampling, stem file I/O, peaks, playback engine | no |
| `crates/separator` | Model management, download, Demucs inference | no |
| `crates/analysis` | Beat tracking, tempo-map fitting, key and key changes, chords, sections, loudness, stem activity, notes, drum hits, quality checks, lyrics, MIDI export | no |
| `crates/cli` | `stemsep-cli`: scan, separate, play, analyze, install-model, parity, bench | no |
| `crates/app` | gpui UI: wizard, library panel, DAW view, settings | yes |

Keeping everything except `app` UI-free makes the hard parts (tempo maths, inference,
playback) unit-testable and usable from a small CLI for debugging.

### Main dependencies

| Purpose | Crate |
|---|---|
| UI | `gpui-kit` 0.12: gpui-component plus a pinned gpui snapshot (`gpui-pre`); gpui-component no longer builds against the `gpui` 0.2 crate |
| Inference | `ort` (ONNX Runtime bindings), feature `webgpu` for the GPU |
| STFT / iSTFT | `realfft` / `rustfft` |
| Decoding | `symphonia` (mp3, flac, wav, ogg, aac/m4a) |
| Resampling | own windowed-sinc resampler (`audio::resample`) |
| Stem encoding | FLAC: `flacenc`; WAV: own writer; MP3: `mp3lame-encoder` (LAME, LGPL); Ogg Vorbis: `vorbis_rs`. The last two compile bundled C code. FLAC files are padded with up to 4095 frames of silence, because symphonia rejects flacenc files that end in a short block |
| Audio output | `cpal` |
| Tags | `lofty` |
| Lyrics | `whisper-rs` (whisper.cpp; a C++ build with cmake), feature `vulkan`, on macOS `metal` |
| MIDI files | `midly` |
| Database | `rusqlite` (bundled SQLite, FTS5) |
| Settings | `serde` + `toml` |
| Downloads | `reqwest` (streaming, range requests), `sha2` |
| Paths | `directories` |
| Folder scan | `walkdir` (no file watcher yet) |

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
* ONNX Runtime runs on the CPU or, through its WebGPU provider (Dawn on Vulkan / D3D12 /
  Metal), on any graphics card without a vendor toolkit or an extra download.
  `separation.device` is `auto | cpu | gpu`; `auto` falls back to the CPU when no session can
  be created on the GPU. On the dev machine (RX 9070 XT) a 3:18 song takes about 7 s instead
  of 22 s, the whole graph runs on the GPU and parity with PyTorch holds
  (`stemsep-cli parity|bench <models_dir> <model> [auto|cpu|gpu]`).

What needs Python — **only at development time, never shipped**:

* `tools/export/` : a small script (run with `uv`) that loads the official Demucs
  checkpoints, wraps the model so STFT/iSTFT are outside, exports ONNX, and writes a
  reference input/output pair used by a Rust parity test.
* The exported models are published at `https://aze.band/stems/models`, which is the default
  of the "model source" setting; it can also be another web address or a local folder of
  exported models such as `<repo>/models`. By hand: `cd tools/export && uv run export.py
  htdemucs`, then `cargo run -p stemsep-cli -- install-model models htdemucs`.

The Python fallback considered at the start (a bundled CPython running Demucs) was not
needed: M0 showed that the Rust output matches PyTorch.

### Models

| Model | Stems | Notes |
|---|---|---|
| `htdemucs` | drums, bass, other, vocals | default, ~80 MB |
| `htdemucs_ft` | same 4 | 4 fine-tuned models, ~4× slower, better quality |
| `htdemucs_6s` | + guitar, piano | experimental quality on piano |

A manifest per model lists its files with size and SHA-256, the stem names and the segment
length. The downloader verifies the hash and supports resume. The beat model for the analysis
(`beat_this`, §8) is installed the same way.

---

## 3. Storage

### Locations

* **Settings**: `settings.toml` in the OS config dir (`~/.config/stem-separator/` on Linux).
  This is the only fixed location; it points to everything else.
* **Data dir** (user-chosen in the wizard, default the OS data dir):

```
<data_dir>/
  library.db            SQLite: the music files of the library, nothing about what was made of them
  models/               *.onnx and their manifests
  stems/<Artist - Title>/                 one folder per song: everything the app knows about it
      song.json         which music file this is; tempo map, sections, chords, key, loudness,
                        key changes, where each stem plays, check findings
      beats.json        the detected beats
      notes.json        the detected notes and drum hits of each stem
      lyrics.json       the transcribed words
      <model>/          one folder per model the song was separated with
          separation.json   the stems in display order, and their mix (gain, mute, solo, view)
          drums.flac  bass.flac  other.flac  vocals.flac   (or .wav / .ogg / .mp3)
          drums.peaks …     waveform peaks per stem (cache, rebuilt when missing or stale)
```

The stems dir can be set separately from the DB dir (stems are large; users may want them on
another disk). It holds the song data too, so pointing the app at another stems dir shows the
songs as that folder has them.

**The song folder is the song.** Everything the app derives for a song or the user edits is
in the song's folder; the database lists the scanned music files and has no reference to the
folders. Deleting a song's folder, with the app closed or running, leaves the song as if it
had never been opened: no stems, no analysis, no error, and opening it separates and analyses
it afresh. Deleting only a model's folder removes that separation and its mix; what is known
about the song stays.

*What is per song and what per model.* The tempo map, sections and chords describe the song,
and they are what the user edits; they do not belong to one separation, so they sit in the
song folder and are the same whichever model's stems are shown. The analysis results sit
there too, as before: they are detected once per song (from the song itself, or from the
stems of its latest separation) and kept by stem name. Only what exists per separation is in
the model folder: the audio and the mix of its stems.

*Format* (`crates/core/src/store/song_files.rs`, where every field is described). JSON, one
record per line in the long lists, so the files can be read, compared and edited without the
app; each has a `format` number (1). No file is kept open, so a folder can be deleted or moved
while the app runs, on Windows too. Every file is written whole next to itself and renamed
into place. Fields the app does not know are kept when it rewrites `song.json`. Times are
seconds from the start of the audio; sections and chords carry an `id` that only tells them
apart within the song.

```json
{
  "format": 1,
  "source": {"path":"/music/a.flac","title":"…","artist":"…","album":"…","duration_s":198.4},
  "tempo": {
    "first_downbeat_s": 0.61,
    "tempos": [ {"bar":0,"bpm":145.0} ],
    "signatures": [ {"bar":0,"numerator":4,"denominator":4} ]
  },
  "sections": [ {"id":1,"name":"Intro","start_s":0.0,"end_s":7.2,"color":0} ],
  "chords": [ {"id":10,"start_s":0.6,"end_s":2.3,"label":"Gm"} ],
  "analysis": {"key":"D minor","key_confidence":0.07,"tuning_cents":0.3,"loudness_lufs":-7.4,"peak_db":0.0,"bpm":145.0},
  "key_changes": [ {"start_s":0.0,"key":"D minor"} ],
  "stem_activity": [ {"stem":"bass","start_s":4.1,"end_s":60.2} ],
  "checks": [ {"stem":"vocals","kind":"clipping","message":"…"} ]
}
```

`beats.json`: `{"beats": [{"time_s", "downbeat"}]}`. `notes.json`: `{"stems": {"<stem>":
[{"start_s", "end_s", "pitch", "velocity"}]}}`, pitch as a MIDI note number (drums: General
MIDI drum numbers). `lyrics.json`: `{"language", "model", "words": [{"start_s", "end_s",
"text", "line_start"}]}`. `separation.json`: `{"model", "separated_at_unix_ms", "stems":
[{"name", "file", "gain_db", "muted", "soloed", "view", "show_lyrics"}]}`; the separation
made last is the one a song opens with, and a separation counts while all its files are there.

*Whose folder* (`crates/core/src/store/songs.rs`). A folder is a song's because its
`song.json` names the song's music file (`source.path`), not because of its name. The app
looks through the stems dir on start and every two seconds while it runs, and checks that
the folder is there on every access. So a folder renamed by hand is still found; two songs
never share a folder; of two folders that name the same music file the first by name counts;
a folder without a readable `song.json` is nobody's and is neither used nor overwritten. A
music file that is moved or renamed is a new song to the library, as before, and its old
folder stays behind.

*While the app runs.* A deleted folder is noticed by the next look or the next access,
whichever comes first. The song's tasks are then dropped from the queue (running ones are
stopped), the library list and the open song show it as never opened. What a task still
finds for a song whose folder is gone is refused, not written: only the start of work on a
song (a separation, the beat step of an analysis) or an edit by the user makes a folder. A
`song.json` changed by another program shows in the app within two seconds. Writes of
several analysis steps to one song are serialised in the app; two programs (the app and the
CLI) writing to the same song at the same moment are not protected from each other.

**Folder names** (`crates/core/src/stem_layout.rs`). A new folder is named from the song's
tags so that a person browsing the stems dir finds it: "Artist - Title", the title alone
without an artist, the name of the music file without a title. The name is made valid for
Windows, macOS and Linux: `< > : " / \ | ? *` become `_`, control characters and runs of
white space one space, no dots or spaces at the ends, at most 100 characters and 180 bytes,
`_` in front of a Windows device name (`CON`, `NUL`, `COM1` …). If the name is taken by
another song, also one that differs only in letter case, or by a folder that is not a song's
(unless it is empty), the folder gets "Name (2)". The name is only chosen when the folder is
made: retagging a song does not rename its folder, it only updates the tags in `song.json`.

**Versions and migrations.** Two places say which layout something on disk has:

* every song file has a `format` number (`song_files::FORMAT`, 1 now);
* the database has `PRAGMA user_version` (`store::VERSION`, 4 now). `Store::init` brings an
  older database up to date with the SQL steps in `store::MIGRATIONS`, one per version, in
  one transaction with the new number. The list is empty: nothing has changed since
  `FIRST_VERSION` (4). A change to the schema adds a step and thereby raises `VERSION`. A
  database with a higher number than the app knows is refused with a message instead of
  being opened.

There are no steps for what was on disk before December 2026, when the app had no users
besides its developer: the database versions 1 to 3 (song data in tables) and stem folders
named by track id. Such a database is set aside as `library.v<n>.db` and a new one is
started, which the next scan of the library folders fills again; old stem folders have no
`song.json`, so they are nobody's and are left where they are. A step that changes files in
the song folders has no place yet: it would run right after the store is opened, in the app
and the CLI, and do nothing for a library that is up to date.

"Stems folder" in the analysis dialog (and Ctrl+Shift+R anywhere) opens the folder of the separation that is
shown in the system's file manager (`xdg-open`, `open`, Explorer, through gpui). Without
stems the button is disabled and its tooltip says why.

### `settings.toml`

```toml
data_dir = "/home/user/.local/share/stem-separator"
stems_dir = "/mnt/big/stems"          # optional, defaults to <data_dir>/stems
library_folders = ["/home/user/Music"]
setup_completed = true

[separation]
default_model = "htdemucs"
device = "auto"                        # auto | cpu | gpu
download_models = "on_demand"          # on_demand | upfront (what the wizard chose)
models_base_url = "/path/or/https://…" # where models are fetched from
stem_format = "flac"                   # flac | wav | ogg | mp3, for stems made from now on

[analysis]
auto = true                            # analyse a song when it is first opened with stems

[audio]
output_device = "default"

[queue]
clear_done_after_s = 10                # seconds until a task under "Done" leaves the queue; 0: never
```

### SQLite schema

```sql
tracks(id, path UNIQUE, file_size, mtime, content_hash,
       title, artist, album, duration_s, sample_rate, channels,
       added_at, missing BOOL)                   -- the scanned music files
tracks_fts(title, artist, album)                 -- FTS5, drives the search bar
```

That is all a database has (`PRAGMA user_version` 4). Whether a song has stems, and
everything else about it, is read from its folder.


---

## 4. Setup wizard

The wizard has two strictly separated phases.

### Phase A — questions (all up-front, nothing runs)

1. **Library folders** — add/remove folders; live count of audio files found (cheap
   background count, purely informational).
2. **Storage** — data dir and stems dir, with free-space display, and the stem format.
3. **Models** — per model a checkbox with download size ("now", or when first needed;
   `htdemucs` and the beat model are on by default), the model source, and the compute
   device: automatic / graphics card / CPU.
4. **Processing** — "Separate my whole library now" / "Separate songs when I open them"
   (default), and "Analyse songs automatically".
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
| Download / install models | bytes / total, speed | yes |
| Separate library (if chosen) | songs n / total + current song % | yes, after first song |
| Analyse songs (if chosen, and automatic analysis is on) | songs n / total | yes |

* Overall progress bar plus per-step state (pending / running / done / done with warnings).
* Failures never stop the run or ask anything: they are collected and shown in a final
  report ("3 files skipped", expandable list, retry button for downloads).
* Cancel is always available; everything is resumable (downloads via range requests, scan
  is idempotent, `setup_completed` is only written at the end).
* The same job system and progress UI is reused later for on-demand downloads and
  separations in the main window.

### Processing queue

`core::jobs`: a queue of tasks. Each runs on its own thread and reports progress
(`done`, `total`, a message); the ETA is computed centrally from a smoothed rate, so every
task with a known total gets one.

* **Dependencies.** A task names the tasks that must be done before it starts. It starts as
  soon as they are and its lane has a free place; of the tasks that could start, the one
  queued first does.
* **Lanes** say what a task competes for; tasks in different lanes never wait for each other.
  *Heavy* (separation, lyrics: the graphics card, or every core) runs one task at a time.
  *Cpu* (the analysis steps: signal processing and small models on a few threads) runs one
  task per four cores, at least one and at most four. *Io* (library scan, model downloads)
  runs two.
* **Cancelling** a task cancels every task that depends on it, directly or through others, at
  once; everything else goes on. A waiting task is gone immediately. A running one is asked
  to stop, polls for that (every model step and every file of a download does) and counts as
  cancelled when it has returned. Results are stored in one go at the end of a task, stems
  are written to a temporary folder that is moved into place last, so a cancelled task
  leaves the song as it was.
* **Failure** does to the dependents what a cancel does: they are not run, and say which task
  kept them from it. The failed task shows its error.
* When the queue goes away (the workspace is rebuilt after saving the settings), what runs is
  asked to stop and what waits is dropped.

What is queued for a song (`crates/app/src/backend.rs`):

| Task | Lane | Waits for |
|---|---|---|
| Download *model* (only if it is not installed; one per model, shared by songs) | Io | nothing |
| Separate | Heavy | the download of its model |
| Beats and tempo | Cpu | the download of the beat model |
| Levels and checks (loudness, peak, stem activity, quality checks) | Cpu | Separate |
| Key and tuning | Cpu | Separate |
| Chords, Key changes, Sections (one task each) | Cpu | Separate, Beats and tempo |
| Drum hits, Notes: *stem* (one task per stem) | Cpu | Separate; bass and vocals also Key and tuning (their notes are placed by the tuning) |
| Lyrics | Heavy | the download of the lyrics model, Separate |

"Separate" queues the analysis tasks with it for a song that was never analysed or never
had stems (unless automatic analysis is off); "Analyse (again)" queues the analysis tasks
alone. Where a model is not installed yet its stems are not known, and the note tasks are
queued by the separation when it is done. The steps are functions in
`crates/analysis/src/steps.rs`; each reads the song and stems itself and stores only its own
results (`core::store::analysis_steps`). Not split further: loudness, stem activity and the
three checks are one pass over the same decoded audio and take a second or two together;
the tempo map is fitted to the beats in the same task that finds them; section names come
with the sections. Key, chords, key changes and sections each compute the harmony (chroma)
again, which is cheap next to the models.

The setup wizard's unattended run does not use this queue; it has its own step list with
its own cancel, and analyses a song in one piece (`analyze_track`, also the CLI's).

In the main window the queue is shown below the library while it has any task (otherwise it
takes no room), as tall as its tasks up to a limit and scrolling beyond it; Ctrl+J moves the
keyboard into it and back. It is split into the sections "Failed", "Running", "Pending" and
"Done", in that order, and only those that have tasks are shown. A click on a heading folds
or unfolds its section; "Done" (finished, cancelled, or not run because of another task)
starts folded, the others open. Each task shows the song it is for, its state in words, what
a waiting task waits for, progress and time left, or its error, with "Cancel" per task,
"Cancel all" on "Running" and "Pending", and "Clear" on "Failed" and "Done". A task under
"Done" leaves the list by itself 10 seconds after it ended (settings, "Queue": never, or
after 10 seconds, 1 minute, 10 minutes or 1 hour); a failed one stays until it is cleared. The
screen of a song without stems shows everything the "Analysis" dialog offers, in place:
every separation model, the analysis with its options, notes and lyrics.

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
  "Separate" button; if the model is not installed, it is fetched first.
* "Add folder…" at the bottom adds a library folder and scans it.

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

**Tempo / signature lane.** Markers at bar positions showing e.g. `120` and `4/4`. In a
song that changes key, the keys are named here too (read-only; on a tempo marker's bar in
that marker, otherwise in one of their own).
Double-click on the lane adds an event at the nearest bar; clicking a marker selects it and
its values are edited in the transport bar, where it can also be deleted. Dragging a marker
moves it to another bar line (bars are the only grid for it: tempo and signature change on
bar lines only); it cannot be dropped on a bar that already has a marker. The first event
(bar 1) always exists.

**Where bar 1 starts** is set with the marker at bar 1: dragging it moves the start of bar 1
in the audio and the whole grid with it. It snaps to the grid lines as they were when the
drag began, so the grid shifts by whole beats (zoomed out: bars), which fixes a grid that
counts from the wrong beat; with Shift it goes anywhere. Alt+Left/Right with the marker
selected shift it by one beat, and B puts bar 1 at the playhead. (There was a "Set bar 1
here" button for the last of these; the marker replaced it.) Stored as before in
`grid_anchor.first_downbeat_s`.

**Sections lane.** Coloured blocks with names (Intro, Verse, …). Drag on empty lane space
creates a section; edges are resizable; dragging the block itself moves it, keeping its
length; the selected section is renamed and deleted in the transport bar. **Clicking a
section selects its time range**, and while the song is playing also moves the playhead to
the section's start.

**Chords lane.** Under the sections, always shown. A click on a chord selects it (and puts
the playhead there); its name is edited in the transport bar as free text ("Am", "F#7"),
where "No chord" names it `N.C.` and "Delete" removes it. Edges are resizable, dragging the
block moves it. Double-click adds a chord starting on the beat at the pointer: inside a
chord it takes the rest of that chord (a chord change), on empty lane it lasts to the end of
the bar or to the next chord. A new chord shows as `?` until it is named. Chords never
overlap: a chord that is put, moved or stretched over others cuts them back, splits them or
removes them. Chords too narrow to name (a strip of colour) are not clickable; zoom in.

**What markers snap to.** Sections and chords snap to the grid lines visible at the current
zoom (bars zoomed out, beats and their halves and quarters zoomed in), the same as the
selection; Shift disables the snap. Tempo / signature markers snap to bar lines, always.
From the keyboard, sections and chords move by one beat and tempo markers by one bar.

**Selection.** A time range `(start_s, end_s)` shown as a highlight across all tracks. Set
by clicking a section or dragging in the ruler; click in the ruler without drag sets the
playhead and clears the selection.

**Tracks.** One row per stem:

* Header: name, volume slider with a typed dB field (double-click on the slider resets to 0 dB),
  and two button groups: **M**ute | **S**olo (each on or off by itself) and the view,
  **Notes | Wave** (one at a time; "Hits" on the drums). More kinds of view join the second
  group. The vocal track also has a **Lyrics** button. A finding of the quality checks is
  named in a word ("Clipped", "Bleed?") with the full text as tooltip.
* Notes view: a piano roll over the dimmed waveform, each note with its name where there is
  room; the range follows the stem's own notes. Drums: three rows (hi-hat, snare, kick).
  A piano roll is not what a bassist or singer reads; it is what there is for now (see
  "Tabs and notation" under Next steps).
* Lyrics: a lane right under the vocal track, each word at its time, the word at the
  playhead highlighted. Zoomed out, the first word of each line is kept.
* A stem the checks found nearly silent is folded to a thin row with a "Show" button.
* Solo logic: if any track is soloed, only soloed tracks are audible; mute wins over solo.
* Waveform: custom gpui element drawing one min/max column per pixel from the peak
  pyramid, grid lines behind, selection and playhead on top. Muted/non-soloed tracks are
  dimmed.

**Waveform peaks.** Min/max per block of samples, halved repeatedly into a pyramid;
rendering picks the level closest to the current samples-per-pixel, so drawing cost is
independent of song length. The peaks are cached next to each stem as `<name>.peaks`
(written by the separation, or by the first load of older stems) and shown before any audio
is decoded.

**Analysis dialog** (one button in the transport bar, Ctrl+R). Stems: a table of the
models, by number of tracks (4 or 6) and, among the 4-track models, by what each is the
choice for (speed or quality), with this song's separation per model, "Show" to switch
between them, "Separate (again)" and "Stems folder". Analysis: the
detected values, "Analyse (again)", and whether a new run may replace the tempo map. Notes:
how many per stem, "Export MIDI…". Lyrics: state, language, "Transcribe (again)". Checks:
what the quality checks found. New detection or separation features get a section here
instead of more buttons in the bar.

**Settings screen** ("Settings" in the title bar, Ctrl+,). Library folders, data and stems
folders, models (default model, model source, device), analysis, with a table of contents on
the side. Saving rebuilds the workspace. Changing a folder does not move existing data.

**Keyboard shortcuts** (main window, not while typing in a text field): Space play/pause,
Home rewind, Left/Right seek 5 s, `+`/`-` zoom, F fit, Esc clear selection, 1–9 mute stem,
Alt+1–9 solo stem, N notes or waveform on all tracks, L lyrics, Ctrl+R analysis dialog, Ctrl+Shift+R stems folder in the file manager, Ctrl+J queue, Ctrl+B hide or show the library and queue, Ctrl+F search (then Up and Down pick a result and Enter opens it), Ctrl+, settings, Ctrl+Q quit.
In the queue: Up/Down select a task, Delete or Backspace cancels it and what waits for it, Esc closes the queue.
Markers: C puts the cursor in the name field of the selected chord, or else of the chord at
the playhead (adds one where there is none), Shift+C new chord starting at the playhead; S
and Shift+S the same for sections (a new section is made from the selected time range if
there is one, otherwise it starts on the nearest bar line and takes the rest of the section
it starts in); T the selected tempo / time signature marker, or else the one in effect at the
playhead, Shift+T a new one on the nearest bar line; B bar 1 starts at the playhead.
Enter in a field saves and gives the keyboard back to these shortcuts. With a marker
selected: Alt+Left/Right move it (one beat; tempo markers one bar; the marker at bar 1 one
beat, with the grid), Alt+Shift+Left/Right
move the end of a section or chord, Delete or Backspace remove it.
Settings: Esc cancel, Ctrl+S save. On macOS, Cmd takes the place of Ctrl.

### Playback engine (`audio::engine`)

* `cpal` output stream; the callback mixes all stems: `out = Σ stem[i] * gain[i]`.
* Stems are held fully in memory (open decision 6), resampled to the device rate if it
  differs. They are decoded on one thread each into buffers the audio thread already reads
  (`SharedSamples`), so a song is playable and its waveform visible while it loads.
* UI ↔ audio thread communication is lock-free: atomics for gain/mute/solo/playing, an
  atomic playhead in frames, a small SPSC command queue for seek / set-loop / load.
* Gain changes are ramped over ~10 ms to avoid zipper noise and clicks.
* **Looping:** when a selection exists, playback wraps from `end` to `start` inside the
  callback (sample-accurate) with a ~5 ms crossfade. Starting playback with a selection
  starts at the selection start.
* UI reads the playhead atomically each frame while playing and repaints the playhead only.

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

**M8 — Polish + packaging** (not started, except the keyboard shortcuts): error states,
empty states, persistence of view state, Linux packaging (AppImage or Flatpak) including the
ONNX Runtime and Dawn libraries.

M0–M7 are done; see "Status" for how each was checked.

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

`crates/analysis` detects, per song, and stores in the song's folder (§3):

| Data | How | Where it shows |
|---|---|---|
| Beats, downbeats | **Beat This!** (CPJKU, MIT) through ONNX Runtime; log-mel spectrogram and peak picking in Rust | fills the tempo map |
| Tempo map, time signature | `tempo_fit`: bars counted off in beats, one tempo for as long as it keeps every bar line within 40 ms | bars ruler, tempo lane |
| Key, tuning offset | chroma of the pitched stems, Krumhansl-Schmuckler profiles | transport bar |
| Chords | chroma per beat against 24 major/minor triads, bass stem as a hint for the root, Viterbi smoothing | chords lane |
| Sections | self-similarity of bars (harmony + stem levels), checkerboard novelty, repeats grouped as "Part A/B/…" | sections lane |
| Loudness, peak | EBU R 128 integrated loudness, sample peak | transport bar |
| Stem activity | level threshold per stem | strip along the top of each track |
| Key changes | key per bar from a window of bars, best path with a price for every change; relative major/minor is not a change, stretches under 8 bars are absorbed | tempo lane; the key in the transport bar is the one at the playhead |
| Section names | guessed from where the vocals are, which parts repeat and how loud they are (intro, verse, chorus, bridge, instrumental, break, outro); "Part A/B" where that says nothing | sections lane |
| Notes of bass and vocals | **SwiftF0** (Lars Nieradzik, MIT) through ONNX Runtime, then pitch curve to notes; the bass an octave up, because its lowest notes are under the model's range | Notes view of the track |
| Notes of the other pitched stems | **Basic Pitch** (Spotify, Apache-2.0) through ONNX Runtime; note building as in the reference, without pitch bends | Notes view of the track |
| Drum hits | no model: onsets in the drum stem, sorted into kick, snare and hi-hat by where in the spectrum they rise | Hits view of the drum track |
| Quality checks | clipping (runs of full-scale samples) in the song and each stem, nearly silent stems, bleed (a stem's quiet passages follow another stem's level) | analysis dialog, track header, silent stems folded |
| Lyrics with word times | **Whisper** (OpenAI, MIT) on the vocal stem through whisper.cpp (`whisper-rs`); only the passages in which the vocals play | lane under the vocal track |

Beat tracking, the notes and the lyrics use models; the rest is signal processing. SwiftF0
and Basic Pitch are small enough (135 kB and 230 kB) to be compiled into the program
(`crates/analysis/models/`), so notes need no download. Whisper is a separate model
("whisper", about 575 MB: large-v3-turbo, 5-bit) that is offered in the wizard and in
Settings but not ticked, and the lyrics are their own step ("Transcribe" in the song data
dialog, with a language field), not part of "Analyse". Without stems the analysis
runs on the mix (chords are then worse, there is no stem activity).

* The app analyses a song when it is first separated, or the first time it is opened with
  stems (setting `analysis.auto`, in the wizard and in Settings). "Analyse again" in the song
  data dialog runs it by hand. In the app the analysis is one task per step in the
  processing queue (§4), and what a step found shows in the song as soon as that step is
  done. If the beat model cannot be fetched, the steps that need beats (chords, key changes,
  sections) are not run; from the CLI and in the wizard they still run on the tempo map the
  song has.
* Three kinds of data can be edited by hand: the tempo map (bar 1, tempo and time signature
  markers), the sections and the chords. An analysis writes each of them if the song has none
  of that kind. Analysing again leaves a kind the song has exactly as it is, unless its box
  is ticked in the analysis dialog ("Replace tempo and bars", "Replace sections", "Replace
  chords"; all off, and off again after each run and for each song); then the whole kind is
  replaced by what was detected. Nothing records whether a section or chord was detected or
  made by the user. CLI: `--overwrite=tempo,sections,chords` (any of them); `--overwrite`
  alone means all three.
* Everything else an analysis finds cannot be edited and is replaced by every run: beats,
  key and key changes, tuning, loudness, where stems play, notes, drum hits, checks. Lyrics
  are a separate run with its own button.
* UI: the transport bar has one "Analysis" button (Ctrl+R) that opens a dialog with the
  stems (models, separate) and the analysis (results, analyse); new detection or separation
  features get a section there. The bar itself only shows the detected key after the title
  and one status note (loading / separating / analysing). Chords are a lane under the
  sections; chords too narrow to name are drawn as a thin strip of colour.
* The beat model is listed with the separation models in the wizard and is installed by
  default.
* The wizard's "whole library now" option analyses every song after separating it (step
  "Analyse songs"), unless automatic analysis is switched off.
* The beat model is exported with `cd tools/export && uv run export_beat_this.py --reference`
  and installed like a separation model: `cargo run -p stemsep-cli -- install-model models beat_this`
  (or automatically from the configured model source). Without it everything else still runs,
  and sections fall back to the existing tempo map.
* The Whisper file is fetched with `cd tools/export && uv run fetch_whisper.py` (it is
  whisper.cpp's own format, published by that project; nothing is converted) and installed
  with `install-model models whisper`.
* MIDI export ("Export MIDI…" in the analysis dialog): one file with a track per stem, the
  drums on the General MIDI drum channel, tempo map and time signatures in front. Tick 0 is
  the start of the audio.
* CLI: `stemsep-cli analyze <track_id> [--overwrite[=tempo,sections,chords]]`, `midi <track_id> <file.mid>`,
  `lyrics <track_id> [language]`.

Known limits: chords are triads only (a seventh is reported as its triad); section names are
guesses and can be plainly wrong (a closing part named "Verse 3"); key detection is weak on
modal songs (the confidence is stored and a low one is shown with a question mark); the peak
is a sample peak, not a true peak; songs under 30 s are zero-padded for the beat model, which
the reference implementation does not do. Notes: a voice that slides and wobbles is cut into
more notes than were sung; Basic Pitch on the "other" stem reports many notes that are
overtones; toms land with the kick or the snare, and a hi-hat on a snare hit is not
reported. Key markers, notes and lyrics cannot be edited by hand yet, which the principle
"honest about uncertainty" asks for. Lyrics: word times are whisper.cpp's estimate and can
be off by a few tenths of a second on sung words. Passages of the vocal stem more than 15 dB
quieter than its loudest one are not transcribed, because Whisper makes up text for what
leaked in there ("Musik", subtitle credits); a whispered passage would be lost with them.
whisper.cpp runs on the graphics card through Vulkan (Metal on macOS) and follows the
`separation.device` setting; without a usable card it runs on the CPU. On the dev machine
(RX 9070 XT) the 4:14 test song takes about 4 s instead of about a minute. The price: the
program now links the system's Vulkan loader (`libvulkan.so.1`, `vulkan-1.dll`) and does not
start where that is missing, and building needs the Vulkan headers and `glslc` (on Windows
the Vulkan SDK). The Metal build has never been compiled.

### Candidates for further analysis

What was shortlisted on 2026-12-06 and is now built is in the table above. Still open:

| Feature | Candidate | Licence | Notes |
|---|---|---|---|
| Better drum transcription | **ADTOF** | CC BY-NC-SA 4.0 | No cleanly licensed model (see the licence rule below). Alternatives: YourMT3 (GPL-3.0, multi-instrument, large), Magenta OaF Drums (TensorFlow, weight licence unconfirmed), or onsets on DrumSep's kick/snare/cymbal stems instead of on the one drum stem. |
| Finer drum separation | **DrumSep** (`inagoy/drumsep`, 4 stems) | MIT | Separation rather than analysis; an ONNX conversion exists. The better 5–6 stem MDX23C DrumSep weights are community-trained with unclear terms. Needs a design for sub-stems of the drum track. |
| Better word times | an alignment model (WhisperX style), or word times from Whisper's attention | | whisper.cpp can compute attention-based times for some models; not tried. |
| Piano notes | Transkun (MIT), MT3 (Apache-2.0) | | No ONNX export confirmed; Basic Pitch covers the piano stem for now. |
| Section names from a model | none worth it | | `all-in-one` (MIT) needs madmom (non-commercial models); SongFormer pulls in two large foundation models with unclear weight licences. Repeated lyrics would be a cheap, strong hint for the chorus. |
| Chord progressions and musical concepts | no model | | See "Next steps". |

Not researched: lead/backing vocal separation. Left out on purpose: tags/similarity (CLAP;
helps browsing, not working on a song) and song identification (Chromaprint with an online
lookup breaks "runs locally").

**Licence rule for models** (the project is GPL-3.0-or-later): share-alike alone is fine (CC BY-SA
4.0 is one-way compatible with GPLv3). Non-commercial licences (CC BY-NC-SA: ADTOF, madmom's
models) are not GPL-compatible, so such a model can only ever be a separate, optional
download labelled "non-commercial use only", never bundled and never a default; a converted
file we host must itself be published under the model's licence. Everything the app does out
of the box stays on MIT/Apache/GPL-compatible models.

---

# Next steps

Not built. Roughly by value; the first group is what the app feels incomplete without.

1. **Tap tempo** — with B (bar 1 at the playhead) the quickest manual way to fix a grid the
   detection got wrong.
2. **Export** — selected stems or the current mix (optionally only the selected range) to
   WAV/FLAC; drag a stem out of the app into a DAW.
3. **Undo/redo** for tempo, section and mixer edits.
4. **Library maintenance** — rescan, file watcher for the library folders, handling of
   moved/deleted files (matched by content hash), removing stems to free disk space, and a
   disk-usage view.
5. **Model and separation management** — downloading and deleting models from the UI,
   deleting a single separation.
6. **Queue, remaining** — reordering waiting tasks, running a failed or cancelled task
   again from the queue, batch-separating a multi-selection, the wizard's run through the
   same queue, keeping the queue across a settings save.
7. **Settings, remaining** — moving existing data when a folder changes, re-running the
   wizard.
8. **Original mix track** — show the unseparated song as an extra (muted) track for A/B.
9. **Metronome / click track** following the tempo map; count-in.
10. **Playback speed and pitch** (time-stretch) — the classic practice-tool feature.
11. **Per-track pan and a master meter/limiter** — summed stems can clip when boosted.
12. **Snap settings and keyboard navigation** — jump by bar/section, nudge selection,
    loop next/previous section.
13. **Section names and colours** — presets for naming sections by hand; the detected names
    are guesses (§8).
14. **More analysis and ways to read it**:
    * **Tabs and notation.** The notes are shown as a piano roll, which is not what a
      bassist or a singer reads. Add tablature for bass (and guitar: string and fret chosen
      for playability, tuning as a setting) and regular notation (staff with clef, key
      signature from the detected key, note values quantised to the tempo map) as further
      entries of the track's view group next to Notes and Wave. Export as MusicXML, so
      notation programs can open it (open formats).
    * **Common chord progressions and musical concepts.** From the chords and the key:
      Roman-numeral analysis per section, naming progressions that are known by name
      (I–V–vi–IV, ii–V–I, 12-bar blues, Andalusian cadence, circle of fifths), cadences,
      borrowed chords and modulations, the scale or mode a melody uses. Shown on the chords
      lane and as a summary in the analysis dialog. Needs sevenths and other chord types
      first; triads alone hide most of what makes a progression recognisable.
    * Editing notes, lyrics and key markers by hand; a manual edit survives a new run.
    * Better drum hits, word times and the rest of "Candidates for further analysis" in §8.
15. **Cover art and richer metadata** in the library; sorting and grouping by artist/album.
16. **GPU, remaining**:
    * picking the adapter on machines with several GPUs (Dawn chooses; it took the discrete
      card here);
    * falling back to the CPU when the GPU fails in the middle of a song (out of memory,
      device lost) — today that fails the job;
    * a benchmark hint in the wizard ("~40 s per song on this machine");
    * vendor providers (CUDA/TensorRT, MIGraphX) if WebGPU turns out too slow somewhere.
17. **Packaging** (M8) — Linux package; the Vulkan loader must be a dependency of the
    package (ship `vulkan-1.dll` on Windows), or the app does not start without it (§8, lyrics); `libwebgpu_dawn.so` must ship next to the executable
    (the build puts it in `target/`, binaries look in their own directory via rpath).
18. **Windows and macOS** — build and run there, signing/notarisation, auto-update.
    Prepared but untested: library search path for the GPU provider on macOS
    (`.cargo/config.toml`; Windows needs none), shortcuts use Cmd on macOS, the window is
    only see-through on Linux, no console window on Windows release builds. Known gaps:
    ONNX Runtime ships a GPU-capable prebuilt only for x64 Windows, x64 Linux and Apple
    Silicon (Intel Macs and ARM Windows would run on the CPU, if the build finds a binary
    at all); Alt+1–9 for solo may type characters on macOS keyboards.
19. **Licences/attribution screen** — the app is GPL-3.0-or-later; credit Demucs (MIT), Beat
    This! (MIT), the model weights, ONNX Runtime and the other dependencies.
20. **Other separation models** (e.g. MDX / Roformer families, DrumSep).

---

# Decisions worth a second look

Choices made above where there is more than one sensible answer. All are implemented as
stated; none has been revisited except where noted.

| # | Decision taken | Alternatives | Why it's worth a look |
|---|---|---|---|
| 1 | **ONNX Runtime via `ort`** for inference, STFT/iSTFT in Rust | Burn or Candle (pure Rust, need model re-implementation + weight conversion); `tch` (libtorch, ~GBs to ship); bundled Python | Was the biggest technical bet; it held (parity with PyTorch, CPU and GPU). ONNX Runtime is a C++ shared lib, so "Rust runtime" here means Rust bindings, not pure Rust. |
| 2 | **We host converted `.onnx` models** (e.g. GitHub Releases or Hugging Face) | Ship the converter and convert on the user's machine (needs Python → defeats the point); bundle models in the installer (large download, no on-demand) | **Still open:** there is no host yet; it needs an account/location you control, and the weight licences must allow redistribution (see the licence rule in §8). |
| 3 | **GPU through ONNX Runtime's WebGPU provider, built in; device `auto`** (changed from "CPU by default, GPU as optional download") | Vendor providers (CUDA, DirectML, CoreML, MIGraphX) as optional downloads; CPU only | One code path for all vendors and nothing to download, at the price of shipping Dawn (~tens of MB) and possibly less speed than a vendor provider. |
| 4 | **Default model `htdemucs`** (4 stems) | `htdemucs_ft` (better, 4× slower), `htdemucs_6s` (guitar + piano) | Taste/quality vs. speed. |
| 5 | **Stems stored as FLAC by default** (16-bit, at the model's 44.1 kHz); WAV, Ogg Vorbis and MP3 can be chosen in the wizard and in Settings | Another default; float WAV; Opus; a quality setting for the lossy formats (fixed at about 190 kbit/s) | FLAC loses nothing and takes about half of WAV (90 MB against 172 MB for a 4:14 song with four stems; Ogg and MP3: 22 MB). Lossy stems are a sensible choice for large libraries, but separating adds artefacts of its own and a lossy codec adds more, so it is not the default. |
| 6 | **Stems fully decoded into RAM for playback** | Stream from disk with read-ahead ring buffers | Simple and makes looping trivial, but ~100 MB per stem per 5 min as f32 (a 10-min 6-stem song ≈ 1.3 GB). Could store i16 in RAM to halve it. |
| 7 | **SQLite for the library listing, JSON files in each song's folder for everything about the song, TOML for settings** (since December 2026; before, the song data was in SQLite too) | One SQLite file per song folder | JSON was chosen over a per-song database because it can be read and edited with any tool and no file is held open, so a folder can be deleted while the app runs; the price is that two programs writing to one song at once are not protected from each other. |
| 8 | **Sections stored in seconds**, snapped to the grid only while editing | Store in bars/beats so they move when the tempo map is edited | Seconds keeps sections glued to the audio while you fix the grid; musical positions are nicer once the grid is right. |
| 9 | **Tempo/signature changes only on bar boundaries**, step changes only | Changes at any beat; tempo ramps (accel./rit.) | Much simpler maths and UI; covers most music but not rubato/live recordings. |
| 10 | **Settings file in the fixed OS config dir**, pointing to a user-chosen data dir | Fully portable mode (everything next to the executable) | The wizard question "where to store the database" needs one fixed bootstrap location. |
| 11 | **Stems live in the app's stems dir**, keyed by track id | Next to the source files (`Song.stems/`) | Keeps music folders clean, but stems don't travel with the songs. |
| 12 | **Track identity = path, with content hash as backup** for detecting moves | Hash only; path only | Hashing a large library slows the first scan; could hash lazily. |
| 13 | **`gpui-component` for standard widgets**, through `gpui-kit` | Hand-roll inputs/sliders on raw gpui | Extra dependency tracking a fast-moving gpui (pinned snapshot); saves a lot of work (text input especially). |
| 14 | **Cargo workspace with six crates** | Single crate with modules | Workspace costs a little ceremony, buys faster incremental builds and UI-free tests. |
| 15 | **Wizard default: separate on demand**, not the whole library | Separate everything during setup | Whole-library separation can take hours on CPU; it is offered, just not default. |
| 16 | **Wizard failure policy: skip, continue, report at the end** | Stop on first error | Follows from "never ask again"; means a setup can finish "with warnings". |
| 17 | **Mixer state (volume/mute/solo) persisted per song** | Reset on every open; solo not persisted | Taste. |
| 18 | **Layout: sticky order is ruler → tempo/signature → sections**, track headers on the left | Tempo and signature as two lanes; headers on the right | Taste; matches most DAWs. |
| 19 | **Linux first** (current dev machine); macOS and Windows prepared in the code but never built | All three from the start | gpui supports all three, but audio/GPU/packaging differ per OS. |
| 20 | **One separation (or transcription) at a time; analysis steps next to it**, up to four at once | Everything strictly one after the other; a lane per device | Inference already uses all cores / the GPU; parallel separations mostly add memory pressure. The analysis steps running next to a separation on the CPU slow it down (seen: about 30 s instead of 22 s for a 3:18 song), in exchange for the tempo map showing before the stems are there. |
