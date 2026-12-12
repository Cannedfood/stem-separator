//! MIDI input for shortcuts: listens on every MIDI input of the machine, also on those
//! plugged in later, and reports the events that can stand for an action
//! (`actions::MidiTrigger`). The window root looks them up like keystrokes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use gpui_kit::Global;
use midir::{Ignore, MidiInput, MidiInputConnection};

use crate::actions::MidiTrigger;

/// How often the list of devices is looked at again.
const RESCAN: Duration = Duration::from_secs(2);
const CLIENT_NAME: &str = "Stem Separator";

/// The MIDI inputs being listened to, by name, for the shortcuts page.
#[derive(Clone, Default)]
pub struct MidiDevices(Arc<Mutex<Vec<String>>>);

impl Global for MidiDevices {}

impl MidiDevices {
    pub fn names(&self) -> Vec<String> {
        self.0.lock().map(|names| names.clone()).unwrap_or_default()
    }
}

/// Turns MIDI messages into triggers. A controller triggers when it moves into its upper
/// half (a pedal going down), not on every value it sends.
#[derive(Clone)]
pub struct Parser {
    controllers: [[u8; 128]; 16],
}

impl Default for Parser {
    fn default() -> Self {
        Self {
            controllers: [[0; 128]; 16],
        }
    }
}

impl Parser {
    pub fn read(&mut self, message: &[u8]) -> Option<MidiTrigger> {
        let (&status, data) = message.split_first()?;
        let channel = (status & 0x0F) as usize;
        match (status & 0xF0, data) {
            // A note-on with velocity 0 is a note-off.
            (0x90, [note, velocity, ..]) if *velocity > 0 => Some(MidiTrigger::Note(note & 0x7F)),
            (0xB0, [controller, value, ..]) => {
                let controller = controller & 0x7F;
                let last =
                    std::mem::replace(&mut self.controllers[channel][controller as usize], *value);
                (last < 64 && *value >= 64).then_some(MidiTrigger::Control(controller))
            }
            (0xC0, [program, ..]) => Some(MidiTrigger::Program(program & 0x7F)),
            _ => None,
        }
    }
}

/// Starts listening. The events arrive on the returned channel for as long as it is kept.
pub fn listen() -> (UnboundedReceiver<MidiTrigger>, MidiDevices) {
    let (tx, rx) = unbounded();
    let devices = MidiDevices::default();
    let shared = devices.clone();
    let spawned = std::thread::Builder::new()
        .name("midi".into())
        .spawn(move || watch_devices(tx, shared));
    if let Err(e) = spawned {
        eprintln!("MIDI: could not start listening: {e}");
    }
    (rx, devices)
}

/// A port's name for reading. ALSA names a port "client:port 16:0"; the port's own name
/// without the numbers says enough.
fn device_name(port: &str) -> String {
    let name = port.split_once(':').map(|(_, port)| port).unwrap_or(port);
    let name = match name.rsplit_once(' ') {
        Some((before, numbers))
            if numbers.contains(':') && numbers.chars().all(|c| c.is_ascii_digit() || c == ':') =>
        {
            before
        }
        _ => name,
    };
    name.trim().to_string()
}

fn watch_devices(tx: UnboundedSender<MidiTrigger>, devices: MidiDevices) {
    // Port id -> its name and the open connection.
    let mut open: HashMap<String, (String, MidiInputConnection<()>)> = HashMap::new();
    let mut complained = false;
    while !tx.is_closed() {
        match MidiInput::new(CLIENT_NAME) {
            Ok(probe) => {
                let ports = probe.ports();
                open.retain(|id, _| ports.iter().any(|p| &p.id() == id));
                for port in &ports {
                    if open.contains_key(&port.id()) {
                        continue;
                    }
                    let name = probe.port_name(port).unwrap_or_else(|_| port.id());
                    // Not the app's own ports, where the system lists them as inputs, and
                    // not ALSA's loop-back port, which is no device.
                    if name.contains(CLIENT_NAME) || name.starts_with("Midi Through") {
                        continue;
                    }
                    let name = device_name(&name);
                    let Ok(mut input) = MidiInput::new(CLIENT_NAME) else {
                        continue;
                    };
                    input.ignore(Ignore::All);
                    let tx = tx.clone();
                    let mut parser = Parser::default();
                    let connected = input.connect(
                        port,
                        "shortcuts",
                        move |_, message, _| {
                            if let Some(trigger) = parser.read(message) {
                                let _ = tx.unbounded_send(trigger);
                            }
                        },
                        (),
                    );
                    match connected {
                        Ok(connection) => {
                            open.insert(port.id(), (name, connection));
                        }
                        Err(e) => eprintln!("MIDI: could not listen to {name}: {e}"),
                    }
                }
            }
            // A machine without MIDI support: said once, then tried again quietly.
            Err(e) if !complained => {
                eprintln!("MIDI is not available: {e}");
                complained = true;
            }
            Err(_) => {}
        }
        if let Ok(mut names) = devices.0.lock() {
            *names = open.values().map(|(name, _)| name.clone()).collect();
            names.sort();
        }
        std::thread::sleep(RESCAN);
    }
}

#[cfg(test)]
mod tests {
    use super::Parser;
    use crate::actions::MidiTrigger;

    #[test]
    fn device_names_lose_what_only_the_system_needs() {
        use super::device_name;
        assert_eq!(
            device_name("UMC404HD 192k:UMC404HD 192k MIDI 1 16:0"),
            "UMC404HD 192k MIDI 1"
        );
        assert_eq!(device_name("TestPedal:pedal 128:0"), "pedal");
        // As macOS and Windows name them.
        assert_eq!(device_name("Launchkey Mini"), "Launchkey Mini");
        assert_eq!(device_name("Port 1"), "Port 1");
    }

    #[test]
    fn notes_pedals_and_program_changes_are_triggers() {
        let mut p = Parser::default();
        assert_eq!(p.read(&[0x90, 60, 100]), Some(MidiTrigger::Note(60)));
        // Any channel; releasing a key is nothing, however it is sent.
        assert_eq!(p.read(&[0x93, 61, 1]), Some(MidiTrigger::Note(61)));
        assert_eq!(p.read(&[0x90, 60, 0]), None);
        assert_eq!(p.read(&[0x80, 60, 64]), None);
        // A pedal: once when it goes down, not while it is held or when it comes up.
        assert_eq!(p.read(&[0xB0, 64, 127]), Some(MidiTrigger::Control(64)));
        assert_eq!(p.read(&[0xB0, 64, 127]), None);
        assert_eq!(p.read(&[0xB0, 64, 0]), None);
        assert_eq!(p.read(&[0xB0, 64, 90]), Some(MidiTrigger::Control(64)));
        // A knob turned up slowly crosses the middle once.
        let mut crossings = 0;
        for value in 0..=127 {
            crossings += p.read(&[0xB1, 7, value]).is_some() as u32;
        }
        assert_eq!(crossings, 1);
        assert_eq!(p.read(&[0xC0, 4]), Some(MidiTrigger::Program(4)));
        // Clock, pitch bend, truncated messages.
        assert_eq!(p.read(&[0xF8]), None);
        assert_eq!(p.read(&[0xE0, 0, 64]), None);
        assert_eq!(p.read(&[0x90, 60]), None);
        assert_eq!(p.read(&[]), None);
    }
}
