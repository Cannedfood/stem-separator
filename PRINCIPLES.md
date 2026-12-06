# Principles

What this project is for, and what it should stay true to. When a decision is unclear, decide
it by these; when two of them pull in different directions, say so in the change.

## Main goal

Enable as many people as possible to easily separate stems for learning, DJ-ing and play-along practice.

## Freedom and privacy

The software should be free and for the public good.
It should not be used to extract money, or collect data; It should be free to share and to modify.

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

## Easy to run and fast everywhere

Anyone should be able to use the software with the best possible performance.
You should not need technical knowledge to set it up.

* **Cross-platform and cross-vendor.**
  * Support macOS, Windows and Linux.
  * Support as many GPU vendors as possible (including none)
* **Use the simplest possible app bundle** which is notably, never docker.

## The user's files

* **Non-destructive.** The user's music files are never modified.
* **Open formats.** As much data as possible should be readable without the app. Audio should be stored as plain audio files, and metadata in a standard format like JSON, TOML or a easy to work with database format like SQLite.

## Accesibility and usability

The interface should not be in your way: It should not make you wait, it should not make your hands leave the keyboard, and people with vision or physical impairments should be able to use it.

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
* **Colour and icons cannot replace a descriptive name.** People may have vision impairments, like blurry vision or colour blindness. The UI should never rely on colour or icons alone to convey information.

## Credit

This app is nothing more than a vibe-coded wrapper around other peoples amazing work. It is important to give credit where it is due, and to make sure that the user knows what they are using.

* **Prominent attribution.** Core third-party pieces receive prominent attribution, whether
  they require it or not; ideally this would happen in the UI at every place where they can be selected. This is weighed
  against the UI getting too cluttered.
