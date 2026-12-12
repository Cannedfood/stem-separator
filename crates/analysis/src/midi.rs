//! Writing detected notes as a Standard MIDI File: one track per stem, the drums on the
//! General MIDI drum channel, and the song's tempo map and time signatures in front.

use std::path::Path;

use anyhow::{Result, anyhow};
use midly::num::{u4, u7, u15, u24, u28};
use midly::{Format, Header, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind};
use stem_core::store::{
    DRUM_CRASH, DRUM_HAT, DRUM_KICK, DRUM_OPEN_HAT, DRUM_RIDE, DRUM_SNARE, DRUM_TOM, Note,
};
use stem_core::tempo::TempoMap;

use crate::key::NOTE_NAMES;

const TICKS_PER_QUARTER: u16 = 480;
const DRUM_CHANNEL: u8 = 9;

/// "E2", "F#4"; MIDI note 60 is C4.
pub fn note_name(pitch: u8) -> String {
    format!(
        "{}{}",
        NOTE_NAMES[pitch as usize % 12],
        pitch as i32 / 12 - 1
    )
}

/// Name of a drum hit by its General MIDI number.
pub fn drum_name(pitch: u8) -> &'static str {
    match pitch {
        DRUM_KICK => "Kick",
        DRUM_SNARE => "Snare",
        DRUM_HAT => "Hi-hat",
        DRUM_OPEN_HAT => "Open hi-hat",
        DRUM_CRASH => "Crash",
        DRUM_TOM => "Tom",
        DRUM_RIDE => "Ride",
        _ => "Drum",
    }
}

/// General MIDI instrument for a stem (0-based program number).
fn program(stem: &str) -> u8 {
    match stem {
        "bass" => 33,   // electric bass (finger)
        "vocals" => 52, // choir aahs
        "guitar" => 25, // steel guitar
        _ => 0,         // piano
    }
}

/// Converts song time to MIDI ticks along a tempo map. Tick 0 is the start of the audio, so
/// the file lines up with the song when both are placed at the same position.
struct Ticks<'a> {
    map: &'a TempoMap,
    /// Quarter notes from bar 1 to the start of bar `i + 1`.
    bar_starts: Vec<f64>,
    origin: f64,
}

impl<'a> Ticks<'a> {
    fn new(map: &'a TempoMap, duration_s: f64) -> Self {
        let bars = map.bar_at(duration_s).ceil().max(1.0) as usize + 1;
        let mut bar_starts = Vec::with_capacity(bars + 1);
        let mut q = 0.0;
        for bar in 0..=bars {
            bar_starts.push(q);
            q += Self::bar_quarters(map, bar as i64);
        }
        let mut t = Self {
            map,
            bar_starts,
            origin: 0.0,
        };
        t.origin = t.quarters(0.0);
        t
    }

    fn bar_quarters(map: &TempoMap, bar: i64) -> f64 {
        let sig = map.signature_at_bar(bar);
        sig.numerator as f64 * 4.0 / sig.denominator as f64
    }

    /// Quarter notes from the first downbeat to `time_s` (negative before it).
    fn quarters(&self, time_s: f64) -> f64 {
        let bar = self.map.bar_at(time_s);
        let whole = bar.floor();
        let frac = bar - whole;
        if whole < 0.0 {
            // Before bar 1 the first signature applies.
            return bar * Self::bar_quarters(self.map, 0);
        }
        let i = (whole as usize).min(self.bar_starts.len() - 1);
        self.bar_starts[i] + frac * Self::bar_quarters(self.map, i as i64)
    }

    fn at(&self, time_s: f64) -> u32 {
        ((self.quarters(time_s) - self.origin) * TICKS_PER_QUARTER as f64)
            .round()
            .max(0.0) as u32
    }

    fn at_bar(&self, bar: u32) -> u32 {
        self.at(self.map.time_of_bar(bar as f64))
    }
}

/// Turns `(tick, order, event)` into a track with delta times.
fn track_from<'a>(mut events: Vec<(u32, u8, TrackEventKind<'a>)>) -> Vec<TrackEvent<'a>> {
    events.sort_by_key(|e| (e.0, e.1));
    let mut last = 0;
    let mut track: Vec<TrackEvent> = events
        .into_iter()
        .map(|(tick, _, kind)| {
            let delta = u28::new(tick - last);
            last = tick;
            TrackEvent { delta, kind }
        })
        .collect();
    track.push(TrackEvent {
        delta: u28::new(0),
        kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
    });
    track
}

/// The MIDI file for `notes` (any order, several stems) as bytes.
pub fn midi_bytes(map: &TempoMap, duration_s: f64, notes: &[Note]) -> Result<Vec<u8>> {
    let ticks = Ticks::new(map, duration_s);
    let mut smf = Smf::new(Header::new(
        Format::Parallel,
        Timing::Metrical(u15::new(TICKS_PER_QUARTER)),
    ));

    // Conductor track: tempo and time signature. Before bar 1 the first ones apply.
    let mut conductor: Vec<(u32, u8, TrackEventKind)> = Vec::new();
    for e in map.tempos() {
        let micros = (60_000_000.0 / e.bpm).round().clamp(1.0, 16_777_215.0) as u32;
        conductor.push((
            if e.bar == 0 { 0 } else { ticks.at_bar(e.bar) },
            1,
            TrackEventKind::Meta(MetaMessage::Tempo(u24::new(micros))),
        ));
    }
    for e in map.signatures() {
        let power = (e.denominator.max(1) as f64).log2().round() as u8;
        conductor.push((
            if e.bar == 0 { 0 } else { ticks.at_bar(e.bar) },
            0,
            TrackEventKind::Meta(MetaMessage::TimeSignature(
                e.numerator.min(255) as u8,
                power,
                24,
                8,
            )),
        ));
    }
    smf.tracks.push(track_from(conductor));

    let mut stems: Vec<&str> = Vec::new();
    for n in notes {
        if !stems.contains(&n.stem.as_str()) {
            stems.push(&n.stem);
        }
    }
    let mut next_channel = 0u8;
    for stem in stems {
        let drums = stem == "drums";
        let channel = if drums {
            DRUM_CHANNEL
        } else {
            if next_channel == DRUM_CHANNEL {
                next_channel += 1;
            }
            let c = next_channel.min(15);
            next_channel += 1;
            c
        };
        let channel = u4::new(channel);
        let mut events: Vec<(u32, u8, TrackEventKind)> = vec![(
            0,
            0,
            TrackEventKind::Meta(MetaMessage::TrackName(stem.as_bytes())),
        )];
        if !drums {
            events.push((
                0,
                1,
                TrackEventKind::Midi {
                    channel,
                    message: MidiMessage::ProgramChange {
                        program: u7::new(program(stem)),
                    },
                },
            ));
        }
        for n in notes.iter().filter(|n| n.stem == stem) {
            let on = ticks.at(n.start_s);
            let off = ticks.at(n.end_s).max(on + 1);
            let key = u7::new(n.pitch.min(127));
            let vel = u7::new((n.velocity * 127.0).round().clamp(1.0, 127.0) as u8);
            // Note-offs sort before note-ons at the same tick, so a repeated note is not cut.
            events.push((
                on,
                3,
                TrackEventKind::Midi {
                    channel,
                    message: MidiMessage::NoteOn { key, vel },
                },
            ));
            events.push((
                off,
                2,
                TrackEventKind::Midi {
                    channel,
                    message: MidiMessage::NoteOff {
                        key,
                        vel: u7::new(0),
                    },
                },
            ));
        }
        smf.tracks.push(track_from(events));
    }

    let mut bytes = Vec::new();
    smf.write(&mut bytes)
        .map_err(|e| anyhow!("writing MIDI: {e}"))?;
    Ok(bytes)
}

pub fn write_midi(path: &Path, map: &TempoMap, duration_s: f64, notes: &[Note]) -> Result<()> {
    std::fs::write(path, midi_bytes(map, duration_s, notes)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(stem: &str, start_s: f64, end_s: f64, pitch: u8) -> Note {
        Note {
            stem: stem.into(),
            start_s,
            end_s,
            pitch,
            velocity: 0.5,
        }
    }

    #[test]
    fn names() {
        assert_eq!(note_name(60), "C4");
        assert_eq!(note_name(28), "E1");
        assert_eq!(note_name(70), "Bb4");
        assert_eq!(drum_name(DRUM_SNARE), "Snare");
    }

    #[test]
    fn notes_land_on_the_right_ticks() {
        // Bar 1 starts half a second in; 120 BPM until bar 3 (index 2), then 60 BPM in 3/4.
        let mut map = TempoMap::new(0.5, 120.0, 4, 4);
        map.set_tempo(2, 60.0);
        map.set_signature(2, 3, 4);
        let notes = [
            note("bass", 0.5, 1.0, 40),   // bar 1 beat 1, one quarter long
            note("bass", 4.5, 5.5, 43),   // start of bar 3, one quarter at 60 BPM
            note("drums", 2.5, 2.55, 36), // bar 2 beat 1
        ];
        let bytes = midi_bytes(&map, 10.0, &notes).unwrap();
        let smf = Smf::parse(&bytes).unwrap();
        assert_eq!(smf.tracks.len(), 3);

        let absolute = |track: &[TrackEvent]| -> Vec<(u32, String)> {
            let mut tick = 0;
            track
                .iter()
                .map(|e| {
                    tick += e.delta.as_int();
                    (tick, format!("{:?}", e.kind))
                })
                .collect()
        };
        // The half second before bar 1 is one quarter at 120 BPM: 480 ticks.
        let conductor = absolute(&smf.tracks[0]);
        assert!(
            conductor
                .iter()
                .any(|(t, k)| *t == 0 && k.contains("Tempo(u24(500000))"))
        );
        let bar3 = 480 + 8 * 480;
        assert!(
            conductor
                .iter()
                .any(|(t, k)| *t == bar3 && k.contains("Tempo(u24(1000000))")),
            "{conductor:?}"
        );
        assert!(
            conductor
                .iter()
                .any(|(t, k)| *t == bar3 && k.contains("TimeSignature(3, 2"))
        );

        let bass = absolute(&smf.tracks[1]);
        let ons: Vec<u32> = bass
            .iter()
            .filter(|e| e.1.contains("NoteOn"))
            .map(|e| e.0)
            .collect();
        let offs: Vec<u32> = bass
            .iter()
            .filter(|e| e.1.contains("NoteOff"))
            .map(|e| e.0)
            .collect();
        assert_eq!(ons, [480, bar3]);
        assert_eq!(offs, [960, bar3 + 480]);
        assert!(bass[0].1.contains("TrackName"));

        let drums = absolute(&smf.tracks[2]);
        assert!(
            drums
                .iter()
                .any(|(t, k)| *t == 480 + 4 * 480 && k.contains("NoteOn") && k.contains("u4(9)")),
            "{drums:?}"
        );
    }
}
