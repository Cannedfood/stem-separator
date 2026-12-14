//! Virtual pointer and keyboard for a headless compositor.
//!
//! A headless sway has no input devices, so its seat offers neither pointer nor keyboard and
//! applications never ask for them. This program attaches one of each for as long as it runs,
//! and moves the pointer on request:
//!
//! * Commands are read as lines from the FIFO given as the first argument:
//!   `move X Y W H` (position on a screen of W×H), `button down|up [left|right|middle]`,
//!   `scroll STEPS [horizontal]` (positive is down, or right), `mods MASK` (the modifiers held
//!   from now on, as an xkb mask: 1 Shift, 4 Ctrl, 8 Alt, 64 Super; 0 lets go of them).
//! * The keyboard is there so the seat always has one, and to hold modifiers during clicks,
//!   drags and scrolls. Keys are typed with `wtype`, whose own keyboard exists just while it
//!   types: too briefly for an application to pick it up unless the seat already had a
//!   keyboard, and too briefly to hold a modifier while the pointer does something.
//!
//! (`swaymsg seat … cursor` is not used for the pointer: sway does not report motion made
//! that way while a button is held, so drags would not work.)

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsFd;

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_pointer::{Axis, AxisSource, ButtonState};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;

/// A plain US layout; only there so the keyboard is a complete device.
const KEYMAP: &str = "xkb_keymap {\n\
    xkb_keycodes { include \"evdev+aliases(qwerty)\" };\n\
    xkb_types { include \"complete\" };\n\
    xkb_compat { include \"complete\" };\n\
    xkb_symbols { include \"pc+us+inet(evdev)\" };\n\
};\n\0";
/// `wl_keyboard.keymap_format.xkb_v1`
const XKB_V1: u32 = 1;
/// Linux input event code of the left mouse button.
const BTN_LEFT: u32 = 0x110;
/// Linux input event code of the right mouse button.
const BTN_RIGHT: u32 = 0x111;
/// Linux input event code of the middle mouse button.
const BTN_MIDDLE: u32 = 0x112;

struct State;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ZwlrVirtualPointerManagerV1);
delegate_noop!(State: ZwlrVirtualPointerV1);
delegate_noop!(State: ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ZwpVirtualKeyboardV1);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
    let handle = queue.handle();

    let seat: wl_seat::WlSeat = globals.bind(&handle, 1..=1, ())?;
    let pointers: ZwlrVirtualPointerManagerV1 = globals.bind(&handle, 1..=1, ())?;
    let keyboards: ZwpVirtualKeyboardManagerV1 = globals.bind(&handle, 1..=1, ())?;

    let pointer = pointers.create_virtual_pointer(Some(&seat), &handle, ());
    let keyboard = keyboards.create_virtual_keyboard(&seat, &handle, ());
    // The keymap travels as a file descriptor; an unlinked temporary file does the job.
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let path = format!("{dir}/headless-keymap-{}", std::process::id());
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)?;
    std::fs::remove_file(&path)?;
    file.write_all(KEYMAP.as_bytes())?;
    file.flush()?;
    keyboard.keymap(XKB_V1, file.as_fd(), KEYMAP.len() as u32);
    queue.roundtrip(&mut State)?;

    let fifo = std::env::args()
        .nth(1)
        .ok_or("usage: headless-input-devices <fifo>")?;
    let started = std::time::Instant::now();
    println!("ready");
    loop {
        // Opening blocks until a writer appears; each writer's lines end with its close.
        let reader = BufReader::new(std::fs::File::open(&fifo)?);
        for line in reader.lines() {
            let line = line?;
            let time = started.elapsed().as_millis() as u32;
            let words: Vec<&str> = line.split_whitespace().collect();
            match words.as_slice() {
                ["move", x, y, w, h] => {
                    pointer.motion_absolute(time, x.parse()?, y.parse()?, w.parse()?, h.parse()?);
                }
                ["button", state, rest @ ..] => {
                    let button = match rest {
                        ["right"] => BTN_RIGHT,
                        ["middle"] => BTN_MIDDLE,
                        _ => BTN_LEFT,
                    };
                    let state = if *state == "down" {
                        ButtonState::Pressed
                    } else {
                        ButtonState::Released
                    };
                    pointer.button(time, button, state);
                }
                ["scroll", steps, rest @ ..] => {
                    let steps: i32 = steps.parse()?;
                    let axis = if rest == ["horizontal"] {
                        Axis::HorizontalScroll
                    } else {
                        Axis::VerticalScroll
                    };
                    pointer.axis_source(AxisSource::Wheel);
                    pointer.axis_discrete(time, axis, f64::from(steps) * 15.0, steps);
                }
                ["mods", mask] => {
                    keyboard.modifiers(mask.parse()?, 0, 0, 0);
                    queue.roundtrip(&mut State)?;
                    continue;
                }
                _ => {
                    eprintln!("ignored: {line}");
                    continue;
                }
            }
            pointer.frame();
            // Wait until the compositor has seen it, so commands take effect in order.
            queue.roundtrip(&mut State)?;
        }
    }
}
