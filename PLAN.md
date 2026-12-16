# Stem Separator — Plan

What the app is and how to build it is in `README.md`; what it is for and how to decide is
in `PRINCIPLES.md`. How it works is in the code, and this file does not repeat it: every
crate and most modules start with a description of what they do and why.

This file holds only what the code cannot say: what has not been checked, what is known to
be wrong, what is not built, and which decisions could have gone another way.

## Where things are described

| Topic | Where |
|---|---|
| Crates and what each is for | `Cargo.toml`, and the first lines of each crate's `lib.rs` / `main.rs` |
| Song folders and the format of the song files | `crates/core/src/store/song_files.rs`, `songs.rs` next to it, `crates/core/src/stem_layout.rs` (folder names) |
| Library database and its versions | `crates/core/src/store.rs` |
| Tags, cover art, order of the library | `read_track` in `crates/core/src/scanner.rs`, `crates/core/src/covers.rs`, `TrackOrder` in `store.rs`; the list: `crates/app/src/library.rs` |
| Settings and their defaults | `crates/core/src/settings.rs` |
| Processing queue | `crates/core/src/jobs.rs`; what is queued for a song: `crates/app/src/backend.rs` |
| Song analysis: what is detected and how | `crates/analysis/src/lib.rs`, `steps.rs` and the module of each step |
| Separation and models | `crates/separator`; exporting models: `tools/export` |
| Playback, metronome | `crates/audio/src/engine.rs`; speed and pitch: `stretch.rs` next to it; streaming the stems from disk: `cache.rs` and `loader.rs`; the original recording as a track: `Original` in `loader.rs`, its mute rule: `OriginalMix` in `crates/core/src/store/song_files.rs` |
| Disk usage, removing stems, models | `crates/app/src/storage_view.rs`; moved files: `reattach_moved` in `crates/core/src/store/songs.rs` |
| Tempo map and grid | `crates/core/src/tempo.rs` |
| Chords and keys at another pitch | `crates/core/src/harmony.rs` |
| Reading the chords against the key: Roman numerals, progressions known by name, cadences, chords from outside the key, key changes described, the scale of the sung melody | `crates/core/src/theory.rs`; shown by `render_chords_lane` and the Harmony part of `stems_dialog_body` in `crates/app/src/daw.rs` |
| Actions and their shortcuts (keys and MIDI), how a keystroke finds its action | `crates/app/src/actions.rs`; MIDI input: `midi.rs`; the search: `search_bar.rs`; the page: `shortcuts_view.rs` |
| Drum hits drawn by hand: the kit, the note maps (General MIDI, Roland V-Drums) | `crates/core/src/drum_kit.rs`; the editor: `crates/app/src/daw/drum_editor.rs` |
| The spectrum of a track (on a pitch axis, under the notes) | `pitch_spectrogram` in `crates/analysis/src/spectral.rs`; drawn by `crates/app/src/daw/spectrum.rs` |
| Drum hits guessed from the drawn ones | `crates/analysis/src/drum_guess.rs`; made and drawn by the editor |
| Performance instrumentation, profiling with Tracy | `crates/core/src/profiler.rs` |
| Running the app for a check, development variables | `.claude/skills/run-headless/SKILL.md` |

## Not yet checked

Built, but never tried. The rest was checked by unit tests, through the CLI on real songs,
or by operating the app in the headless session.

* **Windows and macOS**: never built or run.
* **Library**: "Add folder…" and "Rescan"; a music file moved while the app runs (finding
  the song again by its content is covered by unit tests only); watching folders on a
  network drive.
* **Tags and covers**: tried with FLAC, MP3 and Ogg files made by ffmpeg and a `cover.jpg`
  in a folder. Not tried: M4A, Opus, AIFF and WAV tags from real taggers, covers in other
  formats than JPEG and PNG (they are left out), a library of thousands of songs with
  covers.
* **Streaming the stems from disk**: never heard. Unit tests compare what is streamed
  with the whole file in FLAC, WAV, Ogg and MP3, at the file's rate and resampled, after
  jumps and in a loop; in the app a 6:40 song with four stems was played muted, far into
  the song and after a jump back, with the memory staying at about 300 MB. Not tried: a
  slow or network disk (the song then waits, silently, until the audio is there), speed
  and pitch on a streamed song, stems removed on Windows while their song is open (the
  files stay open as long as a song is streamed).
* **Original recording as a track**: never heard. Unit tests cover the mute rule, a mono
  original at another rate next to stems and alone, one longer and one shorter than the
  stems, a music file that is gone or is not audio, and a mixdown of tracks at two rates.
  In the app, on the demo library: a song without stems played (silence), a mono 22 kHz
  FLAC drawn, a separation that finished while its song played (it played on, with the
  stems, the original muted), the mute taken away by hand and kept over a restart, the
  export dialog with the original unticked, and a separated song whose music file was
  moved away. Not tried: MP3, M4A or Ogg originals in the app, loop, speed, pitch,
  metronome and count-in on a song without stems (they are the engine's, which does not
  know the difference), solo of the original, exporting it, a song without stems whose
  music file is gone, and how well the original lines up with its stems by ear (a lossy
  file may be decoded with a few frames of padding the separation did not see).
* **Metronome, count-in, speed and pitch**: never heard. The engine was rendered without a
  sound device in unit tests (clicks on the beats, the song waiting during the count-in,
  the accent on each bar of a count-in of several, the click's overtones, level and
  volume, length and frequency of a tone at other speeds and pitches); how it sounds on
  music, drums above all, is not judged, nor whether the click (a square wave since
  2026-12-12) is heard over a dense mix at its default volume of −6 dB (0 dB is the
  loudest it goes, a peak of 0.8). The buttons and K, Shift+K, comma, Shift+Up and Alt+Up
  were tried without playing; a count-in of three bars was run with the click at its
  quietest and the stems muted (the song waited, then played). A settings file with the
  metronome's volume in percent, as it was written on 2026-12-12 only, is read and comes
  back in dB.
* **Chords and key at another pitch**: tried on the demo song only (D minor, triads, no
  key change): the names at +2 and −1, renaming a chord while the pitch is changed, speed
  and pitch after opening another song and after a restart. Not tried: a song with key
  changes, a song without a detected key, chords with a bass note or typed by hand in
  another spelling.
* **Reading of the chords** (Roman numerals, named progressions, cadences, borrowed chords,
  scale of the melody): the recognition is covered by unit tests on chord lists whose
  answer is known. In the app it was seen on the demo song only (D minor, a loop of four
  triads): the numerals and the row of named progressions on the chords lane, the tooltip
  of a chord, the Harmony part of the analysis dialog, the names two semitones up, and a
  chord renamed by hand (it became a borrowed chord and ended the loop). Never run on a
  real song, so how often detected chords and keys give a wrong or an empty reading is not
  known. Not seen in the app: a twelve-bar blues, a circle of fifths, a secondary dominant,
  a song with key changes, with a guessed key or without one, without sections or without
  sung notes, and
  the row of progressions while a chord is dragged.
* **Storage dialog**: a download that fails, a library of thousands of song folders.
* **Markers**: creating a section by dragging on the lane, editing the BPM, Shift to switch
  the snap off while dragging (Shift with a click that sets the playhead was tried).
* **Key changes**: neither test song changes key, so key markers were never seen.
* **Notes**: not compared with a transcription by hand; the MIDI file was not opened in
  another program; "Export MIDI…" in the dialog was not clicked.
* **Lyrics**: word times were not checked by ear; other languages, the language field and a
  song without vocals.
* **Setup wizard**: the buttons and pickers of the question pages.
* **Settings screen**: Cancel, the folder pickers, "Remove", the table of contents, Ctrl+S.
  Downloading a model from its row was tried with `beat_this` (to the end), `whisper-2`
  (started, cancelled, resumed, carried over "Save") and a model source that refuses the
  connection. Not seen: a download that waits behind two others, the button greyed out
  while the models folder or the model source is changed and not saved, a checksum that
  does not match, and a separation or transcription started while the model it needs is
  being fetched from here (that both end up on the one task is covered by a unit test).
* **Analysis dialog**: its Show / Separate / Analyse buttons.
* **"Stems folder"**: a real file manager opening (a stand-in for `xdg-open` was used).
* **Song folders**: a stems dir on a disk that is disconnected, the app and the CLI writing
  to one song at the same time, libraries of thousands of songs.
* **Queue**: cancelling a real download from the web or a transcription, playing a song
  while its tasks run, a queue with more than two songs.
* **Keyboard shortcuts**: most of them; tried are Space, Esc, Ctrl+R, Ctrl+Shift+R, Ctrl+J,
  Ctrl+B, Ctrl+F with Up, Down and Enter, Shift+S, Shift+T, Shift+C, Alt+Left and Alt+Right
  on markers, Up, Down and Delete in the queue, K, comma, full stop, Shift+Up and F1.
* **Shortcuts page and search**: keyboard layouts other than the test session's (a shortcut is stored as
  the key gpui names, so one recorded on one layout may sit elsewhere on another); `+` by
  Shift with `=`; "Reset" and "Reset all"; a shortcut for the queue or the settings
  screen changed; the settings file edited by hand.
* **MIDI**: tried with a virtual device on Linux only (found after it appeared, a
  controller recorded as a shortcut and then used). No real pedal or keyboard, no note or
  program change through the app, nothing on Windows or macOS, a device unplugged while
  the app runs.
* **Website** (`website/`): not deployed; the download and source links are placeholders
  (`website/src/data/site.ts`).

## Known limits

**Analysis**

- Chords are triads only (a seventh is reported as its triad).
- Section names are guesses and can be plainly wrong (a closing part named "Verse 3").
- Key detection is weak on modal songs (the confidence is stored and a low one is shown
  with a question mark).
- A song whose levels were measured before the app measured true peaks keeps its sample
  peak, shown in dBFS instead of dBTP, until it is analysed again.
- Songs under 30 s are zero-padded for the beat model, which the reference implementation
  does not do.

**Original recording in the song view**

- Its waveform is cached in the song's folder. A song that has none (never separated,
  nothing edited) gets no folder for that: its waveform is drawn anew each time the song
  is opened, by reading the file once in the background.
- Soloing the original is not remembered; its volume and a mute set by hand are.
- Notes, lyrics and the checks are made from the stems: a song without stems has none.

**Reading of the chords** (`theory.rs`)

- Everything is counted from the detected key. A key that is wrong, or the relative key of
  the right one, gives numerals that are consistent but not what a musician would write;
  only the key says that it is a guess (in the dialog, a guessed key is said to make the
  whole reading one), the single numerals, progressions and cadences do not.
- Detected chords are triads, so a dominant seventh, the `V7/IV` of a blues or a `ii7–V7–Imaj7`
  are only read as such where the chords were typed by hand.
- A named progression is found only if its chords come exactly in its order: a passing
  chord, a chord detected wrongly or one swapped for another (`I–V–vi–iii`) hides it. Known
  are I–V–vi–IV, I–vi–IV–V, Pachelbel's Canon, the Andalusian cadence, ii–V–I, the circle
  of fifths and the twelve-bar blues, no others.
- The twelve-bar blues needs one chord per bar of the tempo map in one of the usual
  orders; a wrong bar grid, a blues of 8 or 16 bars or one with other substitutions is
  not found.
- A loop of four chords is named for the major key it is known in, also in a minor song
  ("I–V–vi–IV in F major" over a song in D minor), which reads as if the key were another.
- Cadences are looked for at the ends of sections only, since phrases are not known, and
  detected sections are guesses themselves. bVII–I is called a "subtonic cadence", which
  not every textbook has.
- A chord from outside the key is called borrowed whenever the parallel key has it; a
  major chord is called a secondary dominant only when the chord a fifth below follows
  it. Diminished chords that lead to a chord, tritone substitutes and augmented sixths are
  just "outside the key".
- The scale of the melody is counted from the tonic of the key, not from where the melody
  rests, and from the detected vocal notes, which are cut up and sometimes an octave or a
  semitone off. Only the vocals are looked at.
- The names of the row under the chords are cut off when the stretch is narrow, and the
  full text is only in a tooltip, which the keyboard cannot reach.
- Numerals are written with `b` and `#` instead of ♭ and ♯, as the chord names are.

**Notes**

- A voice that slides and wobbles is cut into more notes than were sung.
- Basic Pitch on the "other" stem reports many notes that are overtones.
- Drum hits are not detected. Onsets sorted by rules, and later onsets in the pieces
  DrumSep (MDX23C) split the drum stem into, were tried and removed on 2026-12-14: on
  real songs they were too unreliable to be of use, and DrumSep's licence was never
  settled. The hits are drawn by hand.

**Lyrics**

- Word times are an estimate from Whisper's timestamp probabilities and can be off by a
  few tenths of a second on sung words.

**Editing**

- Key markers, detected notes and lyrics cannot be edited by hand yet, which the principle
  "honest about uncertainty" asks for. Only the drum hits are, since they are not detected.

**Drum editor**

- Drawn hits are not heard: nothing plays them back, and they all have the same velocity.
  A hit can be added and taken away, not moved or made louder.
- Hits are drawn with the mouse only: there is no way to add one, or to move a row of the
  kit, from the keyboard.
- The rows share the height of the editor: with many pieces in the kit they get thin, and
  past about thirty the row names no longer line up with the rows.
- Only two note maps are known. Drum software such as Toontrack's, Addictive Drums or
  Logic's Drummer have maps of their own, mostly General MIDI for the main pieces but with
  articulations elsewhere; they were not added because their notes could not be checked
  against their makers' documents.
- Guessed hits (`drum_guess`): every onset of the drum stem is described by how much
  louder each two semitones of the spectrum got and how loud they are right after. A piece
  of the kit with at least four drawn hits gets a weight per value (a least-squares fit
  with the weights held small) that tells the onsets of its drawn hits from the other
  onsets between its first and its last drawn hit; an onset elsewhere that scores above
  0.2 (1 is a typical drawn hit, -1 a typical other onset) is drawn as an outline on the
  piece's row, fainter the lower its score. An accepted guess is a hit at the onset, not
  on the grid, so it sits some milliseconds from the hits drawn by hand around it.
  Each piece is guessed on its own: a hit of another piece drawn at an onset does not
  make a guess there less likely, though much of the sound is that piece's. Two ways of
  using the other pieces were tried and left out. Subtracting the sound of the known
  pieces from an onset before scoring it (templates per piece, fitted without negative
  parts) took away as many right guesses as wrong ones. Two rules (no guess where a piece
  is drawn that this one never sounded together with; no guess for an onset scoring far
  above any drawn hit) halved the wrong guesses on one song, but fit that song and not
  drums in general.
  Measured on two songs with `cargo run -p stem-cli --example drum_guesses` (hits drawn
  before a time given, those after it to be guessed; with `known` the other pieces' hits
  are given there too, which changes nothing while the pieces do not interact):

  | Song, hits given | To find | Found | Wrong |
  |---|---|---|---|
  | Black Magic Woman (two bongos), before 0:15 | 66 | 62 | 8 |
  | Black Magic Woman, before 0:30 | 19 | 19 | 3 |
  | Jesus of Suburbia (full kit), before 0:14 | 73 | 64 | 23 |
  | Jesus of Suburbia, before 0:20 | 55 | 48 | 13 |

  Kick and snare are found almost without a wrong guess; open hi-hat, crash and toms
  carry the wrong ones, and which cymbal is which was not certain in what was drawn.
  Known to be weak: a stretch counts as drawn completely between a piece's first and last
  hit, so a piece left out in the middle teaches the wrong thing; the guesses are only as
  good as the separation of the drums; with hits given for less than about ten seconds
  of a full kit, there are more wrong guesses than right ones for the cymbals.
- The spectrum is made anew each time a song is opened (a second or two per track, in the
  background) and kept in memory, about 20 MB per track for a four-minute song.
- The spectrum's window is 23 ms for the drums (hits stay sharp in time) and 93 ms for the
  rest (notes apart in pitch). Even so, below about 100 Hz two neighbouring semitones fall
  into the same frequency bin, so the lowest bass notes show as a broad band; a constant-Q
  transform would separate them.

**Speed and pitch**

- The method (overlapping windows) softens drum attacks when slowed down, and is not made
  for more than the 50 to 150 % and one octave offered.
- The stretched signal is some tens of milliseconds behind, so a change of a volume slider
  is heard that much later.
- With a pitch change, chords are named for the key that sounds (sharps or flats as that
  key has them); the notes lane and the exported MIDI file stay at the recorded pitch. A
  chord label that only looks like a chord ("Am I wrong") is moved too.
- The transport bar does not give way when the window is narrow: with the library shown,
  the metronome and the count-in on and a speed or pitch change, its last button is cut
  off at a width of 1400 pixels.

**Library**

- A music file is recognised after a move only if its song has a folder (was separated or
  edited), since only those are fingerprinted.
- Files changed by a tagger in between are not recognised.

## Not built

Roughly by value; the first group is what the app feels incomplete without.

1. **Tap tempo** — with B (bar 1 at the playhead) the quickest manual way to fix a grid the
   detection got wrong.
2. **Export** — selected stems or the current mix (optionally only the selected range) to
   WAV/FLAC; drag a stem out of the app into a DAW.
3. **Undo/redo** for tempo, section and mixer edits.
4. **Queue, remaining** — reordering waiting tasks, running a failed or cancelled task
   again from the queue, batch-separating a multi-selection, the wizard's run through the
   same queue, keeping the queue across a settings save.
5. **Settings, remaining** — moving existing data when a folder changes, re-running the
   wizard.
6. **Original mix track** — show the unseparated song as an extra (muted) track for A/B.
7. **Per-track pan and a master meter/limiter** — summed stems can clip when boosted.
8. **Shortcuts and search, remaining** — MIDI controllers as values (a knob or expression
   pedal for volume or speed) and telling devices or channels apart; shortcuts of two
   keys in a row; actions with a choice in the search ("separate with htdemucs_ft",
   "show the stems of …", "export"); the search finding sections, chords and lyrics of
   the open song.
9. **Snap settings and keyboard navigation** — a snap that stays off, or a step chosen
   by hand instead of by the zoom; nudge selection, loop next/previous section. Jumping
   by bar, grid position, section and chord is built (the arrow keys do one of them, as
   set under Keyboard in the settings); not checked: jumps while the song plays, and
   chords (the test song has none).
10. **Section names and colours** — presets for naming sections by hand; the detected names
    are guesses.
11. **More analysis and ways to read it**:
    * **Tabs and notation.** The notes are shown as a piano roll, which is not what a
      bassist or a singer reads. Add tablature for bass (and guitar: string and fret chosen
      for playability, tuning as a setting) and regular notation (staff with clef, key
      signature from the detected key, note values quantised to the tempo map) as further
      entries of the track's view group next to Notes and Wave. Export as MusicXML, so
      notation programs can open it (open formats).
    * **Chord progressions and musical concepts, remaining.** Built on 2026-12-12: see
      `crates/core/src/theory.rs`. Left: chords with sevenths and other types from the
      detection (triads alone hide most of what makes a jazz or blues progression
      recognisable; it needs a chord model or more templates, and a way to say how sure a
      chord is); more named progressions and ones that match with a chord missing or
      swapped; phrases, so that cadences inside a section are found; the mode of a song
      whose chords say more than its key (a minor song with a major IV throughout is
      Dorian); marking a single numeral or progression as unsure; the numerals in exported
      files.
    * Editing notes, lyrics and key markers by hand; a manual edit survives a new run.
    * **Guessed drum hits, the rest.** The guesses are made and shown (see Known limits,
      Drum editor); what is missing:
      * Dismissing them. A dismissed guess has to be kept with the song so that it stays
        away, and counts as an example of "not this piece" for the next guesses, also
        outside the stretch that is drawn. Accepting is there: a click on a guess, a drag
        that begins on one, and A for all in the selection.
      * Undo, which accepting many at once makes more needed.
      * Moving drawn hits onto their onsets. A hit drawn by hand snaps to the grid, and the
        playing is rarely on it: the guesses already know which onset each drawn hit is
        about (the strongest within 60 ms), so the hit could be moved there, on request for
        a row or a selection, and shown before it is done.
      * Hits that sound together (a kick under a crash): a piece's weights are fitted on
        whatever sounded with it in the drawn examples, so a combination that was never
        drawn may be missed or taken for the wrong piece, and a known hit of one piece
        does not make a guess for another less likely where it explains the sound. What
        was tried is under Known limits; what is wanted is a model of the onset as a sum
        of the pieces playing, not rules on top of the scores.
      * Velocity: a guess has none. The loudness of its onset in the piece's bands,
        against that of the drawn hits, would give one.
      * Whether examples from other songs with the same kit (a band's album) help or
        mislead.
    * Better word times and the rest of "Candidates for further analysis" below.
12. **GPU, remaining**:
    * picking the adapter on machines with several GPUs (Dawn chooses; it took the discrete
      card here);
    * falling back to the CPU when the GPU fails in the middle of a song (out of memory,
      device lost) — today that fails the job;
    * a benchmark hint in the wizard ("~40 s per song on this machine");
    * vendor providers (CUDA/TensorRT, MIGraphX) if WebGPU turns out too slow somewhere.
13. **Packaging** — a Linux package that installs (AppImage or Flatpak). What there is: the
    archives of the GitHub releases (`.github/workflows/release.yml`), and the Arch package
    (`packaging/arch/PKGBUILD`). ONNX Runtime and Dawn are linked into the executable
    (decision 31), so a package of the published build has no libraries to ship beside it.
    Only a build with the ONNX Runtime the `ort` crate downloads, as the Arch package is,
    has `libwebgpu_dawn.so` next to the executable (found via rpath).
14. **Windows and macOS** — build and run there, signing/notarisation, auto-update.
    Prepared but untested: library search path for the GPU provider on macOS
    (`.cargo/config.toml`; Windows needs none), shortcuts use Cmd on macOS, the window is
    only see-through on Linux, no console window on Windows release builds. Known gaps:
    ONNX Runtime ships a GPU-capable prebuilt only for x64 Windows, x64 Linux and Apple
    Silicon (Intel Macs and ARM Windows would run on the CPU, if the build finds a binary
    at all); Alt+1–9 for solo may type characters on macOS keyboards.
15. **Licences/attribution screen** — the app is GPL-3.0-or-later; credit Demucs (MIT), Beat
    This! (MIT), the model weights, ONNX Runtime and the other dependencies.
16. **Other separation models** (e.g. MDX / Roformer families).

## Candidates for further analysis

Looked at on 2026-12-06 and not built:

| Feature | Candidate | Licence | Notes |
|---|---|---|---|
| Better drum transcription | **ADTOF** | CC BY-NC-SA 4.0 | No cleanly licensed model (see the licence rule below). Alternatives: YourMT3 (GPL-3.0, multi-instrument, large), Magenta OaF Drums (TensorFlow, weight licence unconfirmed). Onsets on the pieces of the 6-stem MDX23C DrumSep were tried and removed (see Known limits, Notes). |
| Better word times | an alignment model (WhisperX style), or word times from Whisper's attention | | Needs an export of the decoder that also returns its attention; the published ONNX files do not. |
| Piano notes | Transkun (MIT), MT3 (Apache-2.0) | | No ONNX export confirmed; Basic Pitch covers the piano stem for now. |
| Section names from a model | none worth it | | `all-in-one` (MIT) needs madmom (non-commercial models); SongFormer pulls in two large foundation models with unclear weight licences. Repeated lyrics would be a cheap, strong hint for the chorus. |
| Chords with sevenths | not researched | | What the reading of the chords (`theory.rs`, built without a model) lacks most; see "Not built". |

Not researched: lead/backing vocal separation. Left out on purpose: tags/similarity (CLAP;
helps browsing, not working on a song) and song identification (Chromaprint with an online
lookup breaks "runs locally").

**Licence rule for models** (the project is GPL-3.0-or-later): share-alike alone is fine (CC BY-SA
4.0 is one-way compatible with GPLv3). Non-commercial licences (CC BY-NC-SA: ADTOF, madmom's
models) are not GPL-compatible, so such a model can only ever be a separate, optional
download labelled "non-commercial use only", never bundled and never a default; a converted
file we host must itself be published under the model's licence. Everything the app does out
of the box stays on MIT/Apache/GPL-compatible models.

## Decisions worth a second look

Choices where there is more than one sensible answer. All are implemented as stated.

| # | Decision taken | Alternatives | Why it's worth a look |
|---|---|---|---|
| 1 | **ONNX Runtime via `ort`** for inference, STFT/iSTFT in Rust | Burn or Candle (pure Rust, need model re-implementation + weight conversion); `tch` (libtorch, ~GBs to ship); bundled Python | Was the biggest technical bet; it held: the Rust output matches PyTorch to 3e-5 on a reference segment, on the CPU and the GPU, so the Python fallback (a bundled CPython running Demucs) was not needed. Python is used only at development time, to export the models (`tools/export`). ONNX Runtime is a C++ shared lib, so "Rust runtime" here means Rust bindings, not pure Rust. |
| 2 | **We host converted `.onnx` models** (e.g. GitHub Releases or Hugging Face) | Ship the converter and convert on the user's machine (needs Python → defeats the point); bundle models in the installer (large download, no on-demand) | Hosted at `https://aze.band/stems/models`, the default model source. **Still open:** whether the weight licences allow redistribution (see the licence rule above and "Goals not yet met" in `PRINCIPLES.md`). |
| 3 | **GPU through ONNX Runtime's WebGPU provider, built in; device `auto`** (changed from "CPU by default, GPU as optional download") | Vendor providers (CUDA, DirectML, CoreML, MIGraphX) as optional downloads; CPU only | One code path for all vendors and nothing to download, at the price of shipping Dawn (~tens of MB) and possibly less speed than a vendor provider. On the dev machine (RX 9070 XT) a 3:18 song takes about 7 s instead of 22 s on the CPU. |
| 4 | **Default model `htdemucs`** (4 stems) | `htdemucs_ft` (better, 4× slower), `htdemucs_6s` (guitar + piano) | Taste/quality vs. speed. |
| 5 | **Stems stored as FLAC by default** (16-bit, at the model's 44.1 kHz); WAV, Ogg Vorbis and MP3 can be chosen in the wizard and in Settings | Another default; float WAV; Opus; a quality setting for the lossy formats (fixed at about 190 kbit/s) | FLAC loses nothing and takes about half of WAV (90 MB against 172 MB for a 4:14 song with four stems; Ogg and MP3: 22 MB). Lossy stems are a sensible choice for large libraries, but separating adds artefacts of its own and a lossy codec adds more, so it is not the default. |
| 6 | **Stems streamed from disk** (since December 2026; before, fully decoded into RAM): chunks of about 1.4 s around the playhead and the loop start, at most 256 MB for all stems of the open song; a song that fits is in memory as a whole | Everything in RAM; i16 in RAM; a setting for the amount | 256 MB holds close to three minutes of four stems, so longer songs seek into audio that must be read first (a few milliseconds from a local disk, during which the song waits). A larger amount would make that rarer and use more memory; whether it should be a setting is open. |
| 7 | **SQLite for the library listing, JSON files in each song's folder for everything about the song, TOML for settings** (since December 2026; before, the song data was in SQLite too) | One SQLite file per song folder | JSON was chosen over a per-song database because it can be read and edited with any tool and no file is held open, so a folder can be deleted while the app runs; the price is that two programs writing to one song at once are not protected from each other. |
| 8 | **Sections stored in seconds**, snapped to the grid only while editing | Store in bars/beats so they move when the tempo map is edited | Seconds keeps sections glued to the audio while you fix the grid; musical positions are nicer once the grid is right. |
| 9 | **Tempo/signature changes only on bar boundaries**, step changes only | Changes at any beat; tempo ramps (accel./rit.) | Much simpler maths and UI; covers most music but not rubato/live recordings. |
| 10 | **Settings file in the fixed OS config dir**, pointing to a user-chosen data dir | Fully portable mode (everything next to the executable) | The wizard question "where to store the database" needs one fixed bootstrap location. |
| 11 | **Stems live in the app's stems dir**, one folder per song named after it | Next to the source files (`Song.stems/`) | Keeps music folders clean, but stems don't travel with the songs. |
| 12 | **Track identity = path, with content hash as backup** for detecting moves | Hash only; path only | Only songs that have a folder are fingerprinted (size and SHA-256, when the folder is made), so a scan of a large library stays fast; the price is that a moved file without a folder is simply a new song, which loses nothing. |
| 13 | **`gpui-component` for standard widgets**, through `gpui-kit` | Hand-roll inputs/sliders on raw gpui | Extra dependency tracking a fast-moving gpui (pinned snapshot); saves a lot of work (text input especially). |
| 14 | **Cargo workspace with six crates** | Single crate with modules | Workspace costs a little ceremony, buys faster incremental builds and UI-free tests. |
| 15 | **Wizard default: separate on demand**, not the whole library | Separate everything during setup | Whole-library separation can take hours on CPU; it is offered, just not default. |
| 16 | **Wizard failure policy: skip, continue, report at the end** | Stop on first error | Follows from "never ask again"; means a setup can finish "with warnings". |
| 17 | **Mixer state (volume/mute/solo) persisted per song** | Reset on every open; solo not persisted | Taste. |
| 18 | **Layout: sticky order is ruler → tempo/signature → sections**, track headers on the left | Tempo and signature as two lanes; headers on the right | Taste; matches most DAWs. |
| 19 | **Linux first** (current dev machine); macOS and Windows prepared in the code but never built | All three from the start | gpui supports all three, but audio/GPU/packaging differ per OS. |
| 20 | **One separation (or transcription) at a time; analysis steps next to it**, up to four at once | Everything strictly one after the other; a lane per device | Inference already uses all cores / the GPU; parallel separations mostly add memory pressure. The analysis steps running next to a separation on the CPU slow it down (seen: about 30 s instead of 22 s for a 3:18 song), in exchange for the tempo map showing before the stems are there. |
| 21 | **Tempo map, sections, chords and analysis results belong to the song, not to one separation**; only the audio and the mix of its stems are per model | Everything per separation | They describe the song and are what the user edits, so they are the same whichever model's stems are shown. The analysis is detected once per song, from the stems of its latest separation, and kept by stem name. |
| 22 | **No migration for what was on disk before December 2026** (database versions 1 to 3, stem folders named by track id): such a database is set aside and a new one started | Convert old libraries | The app had no users besides its developer then. Migrations will be needed once others use it. |
| 23 | **Lyrics run on the graphics card through Vulkan** (Metal on macOS), following `separation.device`; replaced by 27 | CPU only | About 4 s instead of a minute for a 4:14 song on the dev machine. The price: the program links the system's Vulkan loader (`libvulkan.so.1`, `vulkan-1.dll`) and does not start where that is missing, and building needs the Vulkan headers and `glslc` (on Windows the Vulkan SDK). |
| 24 | **Vocal passages more than 15 dB quieter than the loudest one are not transcribed** | Transcribe everything | Whisper makes up text for what leaked in there ("Musik", subtitle credits); a whispered passage is lost with them. |
| 25 | **Own time-stretcher for speed and pitch** (WSOLA, then resampling; `crates/audio/src/stretch.rs`), run in the audio callback | Rubber Band (GPL, C++), SoundTouch (LGPL, C++), signalsmith-stretch (MIT, C++), a phase vocoder in Rust | No further C++ library to build on three systems, about 1 % of a core, 300 lines. A library made for it sounds better on drums and at extreme settings; worth hearing the difference before deciding it is good enough. |
| 26 | **The app's shortcuts are looked up by the app, not by gpui's key bindings**: the window root sees every keystroke gpui resolved without an action (`observe_keystrokes`) and asks `Shortcuts` | gpui key bindings, rebuilt on every change | gpui's bindings cannot be removed one by one (only all at once, which would take the text fields' and dialogs' bindings with them), and MIDI events needed a lookup of their own anyway. One table for both, changeable while the app runs. The price: gpui features built on its bindings (key sequences, showing a binding in a menu) are not available to the app's actions, and precedence rests on text fields, lists and dialogs binding the keys they use. |
| 27 | **Whisper runs through ONNX Runtime, with the decoding written in the app** (`whisper_onnx.rs`), instead of through whisper.cpp; this replaces 23 | whisper.cpp (`whisper-rs`) | One model runtime instead of two: the executable is 40 MB smaller (164 → 124 MB), no longer links the Vulkan loader, and building needs neither the Vulkan headers nor `glslc`. Without a graphics card the lyrics are faster (35 s instead of 46 s for a 3:15 song on the dev machine). The price: on the graphics card they are slower (7 to 8 s instead of 3 s, with the app's own export of the model, see 28), the model is larger (760 instead of 575 MB, 4-bit instead of 5-bit weights), and the beam search, the retries and the word times are the app's own code to maintain. Checked on two German songs only; passages with a choir come out worse than with whisper.cpp. |
| 28 | **The lyrics model is the app's own export** (`tools/export/export_whisper.py`): the encoder returns what the decoder's cross-attention needs, the decoder reorders its own cache by beam | The Hugging Face ONNX export (`onnx-community/whisper-large-v3-turbo`), which 27 started with | With that export the decoder's cache went to main memory and back for every token, because the beams are reordered there, and the graphics card was slower than the processor on hard songs. Now everything but the logits stays where the model runs: 6.5 and 8 s instead of 9 and 12 s on the graphics card for the two test songs, 22 and 24 s without one; the texts are the same token for token. The files have a new name (`…-beam-q4`), an installed model of the old shape is refused with a message. |
| 29 | **The release executable is stripped; panics still unwind** | `panic = "abort"`, which would drop another 11 MB of unwind tables | The names of all functions were 29 MB and are only read to name the functions in the backtrace of a crash. Unwinding stays because of `stem_core::jobs`: a job that panics (a model, a decoder on a broken file) fails alone with a message, and the app and the song being played go on. With `abort` the whole app would be gone. |
| 30 | **Models are downloaded with `ureq` and `ring`** | `reqwest` (blocking) with `aws-lc` | The download is one blocking GET per file with a range header. `reqwest` brought an async runtime, an HTTP/2 stack and a TLS library that needs `cmake` to build: 2 MB more in the executable, a build tool more in the package. |
| 31 | **The app is built with the project's own ONNX Runtime** (`tools/onnxruntime/build.sh`): Dawn linked in, and only the operators the models use | The ONNX Runtime the `ort` crate downloads; using it for development and the own one only for publishing | One file of 96 MB instead of an executable of 92 MB with a 12 MB library beside it (Linux). Linking Dawn in saves nothing by itself; leaving out operators saves 10 MB. The price: a model with an operator that is not in `operators.config` does not load, so `operators.py` has to be run for every new model and the build script checks that all models load, without and with the graphics card. ONNX Runtime replaces operators by fused ones depending on the processor; the list holds those seen on the dev machine and those known for others, but another processor could still ask for one that is missing. Every build of a checkout links it, so that what is developed and tested is what is published; the price is a script to run before the first build. **Linux only so far**: on macOS and Windows the `[env]` section of `.cargo/config.toml` has to go, and the Arch package removes it, so those build with the downloaded runtime until the library is built for them and hosted. |
| 32 | **The original recording is one more track of the song view, muted wherever stems are shown unless the user set its mute by hand**; only a choice against that rule is stored (`original` in `song.json`, per song, not per separation) | A switch "Original / Stems"; storing the mute as it was last set; a lane only for songs without stems | A track can be compared with the stems by solo and mixed in quietly, and a song plays before it is separated with nothing new to learn. Storing only the exception means the rule still holds after stems are deleted or made: an original muted next to its stems is heard again once they are gone. The price: one more lane on a full screen (it is kept low next to stems), and in the export it is one more track that is left out unless ticked. |
