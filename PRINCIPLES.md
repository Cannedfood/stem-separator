# Principles

## Main goal

Enable as many people as possible to easily separate stems for learning, DJ-ing and play-along practice.

## Goals not yet met

Some of the goals described later are not yet met:

* macOS and Windows are built on GitHub, but nobody is known to have run the app there.
* GPU separation has only been run on an AMD card. The app is built for
  64-bit Linux, 64-bit Windows and Apple Silicon only.
* There is no installer and no macOS app bundle: the download is an archive to unpack, and
  the Windows and macOS builds are not signed, so the system warns about them.
* Nothing is MIDI-controllable.
* "Instant" has never been measured, and neither has how long the app takes to start.
* What the setup wizard starts can only be cancelled as a whole, not song by song. A model
  download that has stalled stops only when the connection gives up or delivers again.
* Only the detected key shows when it is unsure; tempo, chords and sections do not. The key
  cannot be corrected by hand.
* Chords too narrow to name are shown as a strip of colour only.
* Nothing has been done or checked for screen readers or other assistive technology.
* The separation models are not known to be free for any use. Only the Demucs code is MIT; its
  author says the licence of the model weights is not clear (trained on MusDB, part of which
  is research-only, and on Meta's own data), and that the 6-stem model is likely
  non-commercial (CC BY-NC). The app does not yet say this where a model is picked.
* The models are credited on the website, but nowhere in the app.
* The song files (JSON in each song's folder) are described in
  `crates/core/src/store/song_files.rs`, but there is no
  schema file for other programs to check against, and no promise yet about how the format
  changes between versions.

## Freedom and privacy

The software should be free and for the public good.
It should not be used to extract money or data; it should be free to share and to modify.

The app is mostly a wrapper around other people's work. Making money with it, from work they
gave away for free, would be inappropriate. Donations may be taken in the future to fund
further development.

* **Free, open source, local and private.**
  * Songs never leave the machine. No account.
  * Works offline once the models are installed.
  * Nothing about the user or their use of the app is sent anywhere, except analytics they
    agreed to (see "Transparent analytics").
* **Models free for any use by default.**
  * What the app does out of the box uses models that may be used for anything.
  * Where the use of a model is restricted, it is very obvious that it is, and how.
* **Transparent analytics.** Data is given, not taken.
  * All analytics must have the goal of improving the software for all users.
  * Whenever they are collected, the user is shown the specific goal they serve and example
    data that is as close as possible to what will be sent.
  * No dark patterns that nudge users one way or the other in consenting or refusing.
  * Nothing is sent silently, or later on its own: data only goes out at a moment the user
    can see, right after they approved it.
* **Honest about uncertainty.** Detected values (key, tempo, chords, sections) show when they
  are unsure and can always be corrected by hand. A manual edit is never overwritten by a
  later automatic run.

## Easy to run and fast everywhere

Anyone should be able to use the software with the best possible performance.
You should not need technical knowledge to set it up.

* **Cross-platform and cross-vendor.**
  * Support macOS, Windows and Linux.
  * Support all GPU vendors (including none).
* **Use the simplest possible app bundle**: ideally a single executable that needs nothing
  else installed, and never Docker.

## The user's files

* **Non-destructive.** The user's music files are never modified.
* **Open formats.** As much data as possible should be readable without the app. Audio should be stored as plain audio files, and metadata in a standard format like JSON, TOML or an easy to work with database format like SQLite.
* **Longevity.** Stems and song data stay usable if the app is no longer developed, or no
  longer runs: nothing needs the app, a server or a licence to be read.

## Accessibility and usability

The interface should not be in your way: It should not make you wait, it should not make your hands leave the keyboard, and people with vision or physical impairments should be able to use it.

* **Ergonomics and performance.**
  * The UI should feel not just snappy, but *instant*: it responds in the next possible
    frame (assuming 60 Hz).
  * The app starts fast: the window is there and usable right away, and anything slow loads
    in the background.
  * Keyboard shortcuts should be available where possible.
  * Essential features should be MIDI-controllable.
* **Never block the musician.** Long work (separating, analysing, loading) runs in the
  background with progress and can be cancelled; the song stays playable meanwhile.
* **Sensible defaults, few questions.** Ask once, up front, and never interrupt afterwards.
  Every setting has a default a newcomer can leave alone.
* **Colour and icons cannot replace a descriptive name.** People may have vision impairments, like blurry vision or colour blindness. The UI should never rely on colour or icons alone to convey information.

## Credit

This app is nothing more than a vibe-coded wrapper around other people's amazing work. It is important to give credit where it is due, and to make sure that the user knows what they are using.

* **Prominent attribution.** Core third-party pieces receive prominent attribution, whether
  they require it or not; ideally this would happen in the UI at every place where they can be selected. This is weighed
  against the UI getting too cluttered.

## Prior work

Other people's statements of the same ideas, which these principles lean on.

Whole documents of this kind:

* [Local-first software](https://www.inkandswitch.com/essay/local-first/) (Ink & Switch, 2019):
  seven ideals for software that keeps data on the user's machine, among them speed, working
  offline, privacy, longevity and user ownership.
* [File over app](https://stephango.com/file-over-app) (Steph Ango): data should live in plain
  files that outlast the program that made them.
* [Syncthing's goals](https://github.com/syncthing/syncthing/blob/main/GOALS.md): a project's
  goals in order of priority, so that a conflict between two has a defined winner.

For single sections:

* Freedom: [the Free Software Definition](https://www.gnu.org/philosophy/free-sw.html) (the
  four freedoms), the [Debian Social Contract](https://www.debian.org/social_contract), the
  [Mozilla Manifesto](https://www.mozilla.org/en-US/about/manifesto/) and the
  [Small Technology Foundation's principles](https://small-tech.org/about/).
* Analytics: [Transparent telemetry for open-source projects](https://research.swtch.com/telemetry-intro)
  (Russ Cox, 2023), the [KDE Telemetry Policy](https://community.kde.org/Policies/Telemetry_Policy)
  and Mozilla's [Lean Data Practices](https://www.mozilla.org/en-US/about/policy/lean-data/).
* Accessibility and usability: [WCAG 1.4.1, Use of Color](https://www.w3.org/WAI/WCAG22/Understanding/use-of-color.html),
  and the human interface guidelines of [GNOME](https://developer.gnome.org/hig/),
  [elementary OS](https://docs.elementary.io/hig) and [KDE](https://develop.kde.org/hig/).
