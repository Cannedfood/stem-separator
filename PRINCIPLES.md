# Principles

What this project is for, and what it should stay true to. When a decision is unclear, decide
it by these; when two of them pull in different directions, say so in the change.

## Main goal

Allow musicians and artists to easily separate stems for DJ samples, learning and play-along.

## Freedom and privacy

* **Free, open source, local and private.**
  * Songs never leave the machine. No account.
  * Works offline once the models are installed.
  * Nothing about the user or their use of the app is sent anywhere, except analytics they
    agreed to (see "Transparent analytics").
* **Models free for any use by default.**
  * What the app does out of the box uses models that may be used for anything.
  * Where the use of a model is restricted, it is very obvious that it is, and how.
* **Transparent analytics.**
  * All analytics must have the goal of improving the software for all users.
  * Whenever they are collected, the user is shown the specific goal they serve and example
    data that is as close as possible to what will be sent.
  * No dark patterns that nudge users one way or the other in consenting or refusing.
  * Analytics never run in the background.

## Platforms and hardware

* **Cross-platform and cross-vendor.**
  * Support macOS, Windows and Linux.
  * Support as many GPU vendors as possible.
  * A graphics card makes it faster, but none is required.
* **Installable, but also always standalone/portable.**

## The user's files

* **Non-destructive.** The user's music files are never modified.
* **Open formats.** Stems and song data are stored in formats other programs can read;
  nothing is locked into the app.

## Interface

* **Ergonomics and performance.**
  * The UI should feel not just snappy, but *instant*.
  * Keyboard shortcuts should be available where possible.
  * Essential features should be MIDI-controllable.
* **Never block the musician.** Long work (separating, analysing, loading) runs in the
  background with progress and can be cancelled; the song stays playable meanwhile.
* **Sensible defaults, few questions.** Ask once, up front, and never interrupt afterwards.
  Every setting has a default a newcomer can leave alone.
* **Honest about uncertainty.** Detected values (key, tempo, chords, sections) show when they
  are unsure and can always be corrected by hand. A manual edit is never overwritten by a
  later automatic run.
* **Colour and icons cannot replace a descriptive name.**

## Credit

* **Prominent attribution.** Core third-party pieces receive prominent attribution, whether
  they require it or not; ideally at every place where they can be selected. This is weighed
  against the UI getting too cluttered.
