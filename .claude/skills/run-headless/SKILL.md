---
name: run-headless
description: Run, screenshot and operate the Stem Separator app inside a headless Wayland compositor, so no window appears on the user's screen and their keyboard and mouse are left alone. Use whenever you need to start the app to check a change, take a screenshot of it, or click and type in it.
---

# Running the app headless

The user works on this machine while you do. Starting `target/debug/stem`
directly opens a window on their screen that takes the keyboard focus: their typing lands in
your test window (it has started playback and toggled mutes before), and windows keep
popping up in front of them. **Never start the app on the user's display.** Run it in a
private, invisible Wayland session instead and look at it through screenshots.

`headless.sh` in this folder does all of it. It needs three packages, plus `cargo` (which
building the app needs anyway):

| Tool | For |
|---|---|
| `sway` | the compositor, run with its headless backend |
| `grim` | screenshots |
| `wtype` | keyboard input |
| `cargo` | builds the small pointer and keyboard helper in `input-devices/` on the first `start` |

## If a tool is missing

`headless.sh start` checks and exits with status 3 and the list of what is missing. You
cannot install packages yourself (it needs root). **Ask the user to install them**, give them
the command, and wait for their answer:

```bash
sudo pacman -S sway grim wtype
```

(That is for Arch, which this project is developed on; the package names are the same on
other distributions.)

Do not fall back to opening the app on the user's screen while you wait. If they decline,
say what you could not check instead of checking it in their face.

## Use

```bash
H=.claude/skills/run-headless/headless.sh
cargo build -p stem-app            # build first; `run` starts target/debug/stem

$H start                           # once; 1400x900 by default, `start 1920x1080` for another size,
                                   # `start 1280x800 2` for screenshots with twice the pixels
$H run STEMSEP_CONFIG_DIR=/path/to/sandbox/config STEMSEP_OPEN_TRACK=1
sleep 3                            # window, first frame, stems loading
$H shot /path/to/scratchpad/shot.png
$H stop                            # when you are done: stops the app and the compositor
```

Then read the PNG. The app fills the virtual screen, so screenshot pixels are screen
coordinates: what you see at (640, 77) is where `click 640 77` goes.

| Command | Does |
|---|---|
| `$H run [ENV=VAL…]` | (Re)starts the app with extra environment variables; its output goes to `$H log` |
| `$H shot file.png` | Screenshot of the whole virtual screen |
| `$H click [opts] X Y` | Click; `double X Y` is `click -n 2` |
| `$H drag [opts] X1 Y1 X2 Y2` | Press, move, release (selections, sections, sliders, rows) |
| `$H mdrag X1 Y1 X2 Y2` | `drag -b middle` (moving along the timeline) |
| `$H down [opts] X Y`, `$H move X Y`, `$H up [X Y]` | A drag in pieces: press and hold, move (as often as needed), let go. Screenshot in between to see what a drag shows while it is held (insertion lines, ghosts). `up` also lets go of the modifiers `down` held |
| `$H move X Y` | Move the pointer without clicking (hover states, tooltips) |
| `$H scroll [opts] X Y up\|down\|left\|right [steps]` | Mouse wheel at a position; `left`/`right` is the sideways wheel or swipe of a touchpad |
| `$H key …` | Keyboard; the arguments go to `wtype` |
| `$H log` | What the app printed (panics end up here) |
| `$H env` | `WAYLAND_DISPLAY` and `SWAYSOCK` of the session, for running other tools in it |

Options of the pointer commands, before or after the coordinates:

| Option | Does |
|---|---|
| `-b left\|right\|middle` | The button (default left): `click -b right X Y` is a right click |
| `-m shift,ctrl,alt,super` | Holds these modifiers during the click, drag or scroll: `click -m shift X Y`, `scroll -m ctrl X Y down`, `drag -m alt …` |
| `-n N` | N clicks in a row: 2 is a double click, 3 a triple click (selects all of a text field) |
| `-s N` | Steps of a drag (default 6); more makes it slower and smoother |

The modifiers come from the input helper's own keyboard, not from `wtype`: `$H key -M shift`
does not stay held for a following click, because `wtype`'s keyboard is gone as soon as it
has typed. Use `-m` instead.

Keys with `wtype`: plain text is typed as is (`$H key "htdemucs"`), named keys use `-k`
(`$H key -k space`, `-k Escape`, `-k Return`, `-k Left`, `-k Home`), and modifiers are held with
`-M` and released with `-m` (`$H key -M ctrl s -m ctrl` is Ctrl+S). Text that starts with a
dash needs `--` in front (`$H key -- "-6.5"`), or `wtype` takes it for an option. Keys go to
whatever has the focus, so click a text field before typing into it.

After an action, wait a moment (`sleep 0.3`) and take a new screenshot before deciding what
happened. Never assume a click landed: look.

## Rules

- **Always use a sandbox library**, never the user's real one: point `STEMSEP_CONFIG_DIR` at a
  config folder of your own (in your scratchpad). With it the library database is in
  `<config folder>/cache` and the models in `<config folder>/models` (a symlink to the
  repository's `models` works); the stems are in `stems` in each library folder of its
  `settings.toml`, so those folders have to be yours too. Without the variable the app opens the user's real library and settings, and what you
  click changes their data.
- Save screenshots and other scratch files in your scratchpad, not in the repository.
- Stop the session when you are finished (`$H stop`). It does not show up anywhere, so a
  forgotten one just keeps running.
- Report what you actually saw. A screenshot shows that something rendered; only a click or a
  key press you sent, followed by a screenshot, shows that it works.

## Development hooks in the app

These environment variables put the app into a state without any input, which is quicker
than clicking there:

| Variable | Effect |
|---|---|
| `STEMSEP_CONFIG_DIR=<dir>` | Use `<dir>/settings.toml`, `<dir>/cache` and `<dir>/models` instead of the user's settings, cache and models |
| `STEMSEP_OPEN_TRACK=<id>` | Open that song on start |
| `STEMSEP_OPEN_STEMS_DIALOG=1` | With `STEMSEP_OPEN_TRACK`: open the analysis dialog |
| `STEMSEP_EXPORT_TO=<dir>` | "Export…" in the export dialog writes into `<dir>` without asking where: the session has no file dialogs |
| `STEMSEP_LOG_IDLE=1` | Prints `idle` (see `$H log`) each time nothing is left to wait for: the song is loaded, no task runs and the queue view has gone. Wait for it instead of sleeping |
| `STEMSEP_OPEN_SETTINGS=1` | Start on the settings screen |
| `STEMSEP_WIZARD=1` | Show the setup wizard even after setup was completed |
| `STEMSEP_WIZARD=page=N` | Wizard on page N (0-based) |
| `STEMSEP_WIZARD=all,start` | Wizard: choose "whole library now" and press Start (the library opens and queues the rest) |

## How it works, and when it does not

`sway` runs with `WLR_BACKENDS=headless`: it creates a virtual output and its own Wayland
socket and never connects to the user's session. The script starts it and the app with
`DISPLAY` and `WAYLAND_DISPLAY` removed, so nothing can fall through to the real screen. The
session's state (socket names, PIDs, logs) is in `$XDG_RUNTIME_DIR/stemsep-headless/`.

A headless sway has no input devices, and without any its seat offers clients neither a
pointer nor a keyboard: clicks and keys are silently dropped. `input-devices/` is a small
Rust program that stays connected for the whole session and holds a virtual pointer and a
virtual keyboard. It carries out the pointer commands, which the script writes to a FIFO;
`wtype` does the typing (its own keyboard only exists for a moment, which is why the
permanent one is needed, and why modifiers for the pointer go through the helper's keyboard). Do not replace this with `swaymsg seat … cursor`: that sends no
motion while a button is held, so drags do nothing.

- `start` says "sway did not come up" or "the input helper did not come up": read `sway.log`
  or `input.log` in that folder and tell the user what it says.
- A click does nothing: check the coordinates against a fresh screenshot first. A dialog or
  the settings screen may be covering what you aimed at.
- The app panics in `wayland/client.rs` at `keymap_state … unwrap()` right after `run`: gpui
  got a modifier event before a keymap, which happens when the app is restarted in a session
  in which `key` was used before. `stop`, `start` and `run` again.
- The screenshot is black or empty: the app is not up yet (wait longer) or it crashed
  (`$H log`).
- Audio still plays through the user's speakers when you press Play. Keep playback short, or
  do not play at all when they might be disturbed.
