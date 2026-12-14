//! Makes the library that the website's screenshots show (`tools/screenshots.sh`): a few
//! albums of a made-up band, and one song with stems, tempo, sections, chords, notes and
//! lyrics. Nothing in it is anyone's music: the songs of the library are silence with tags
//! and a drawn cover, and the stems of the one song are synthesized here.
//!
//! Everything is computed from fixed numbers, so two runs make the same library and the
//! screenshots of it do not change unless the app does.
//!
//!   cargo run -p stem-cli --example demo_library -- <folder>
//!
//! writes `<folder>/config/settings.toml` and the library database in `<folder>/config/cache`
//! (for `STEMSEP_CONFIG_DIR`), and `<folder>/music` with the stems in `<folder>/music/stems`, and prints the id of the song that has stems (for `STEMSEP_OPEN_TRACK`).

use std::f32::consts::TAU;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use lofty::config::WriteOptions;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::tag::{Accessor, ItemKey, Tag, TagExt, TagType};
use stem_audio::AudioBuffer;
use stem_audio::encode::write_flac;
use stem_core::jobs::JobHandle;
use stem_core::store::{Chord, Note, StemActivity, Word};

/// General MIDI notes of the pieces the demo drums play.
const KICK: u8 = 36;
const SNARE: u8 = 38;
const HAT: u8 = 42;
use stem_core::tempo::TempoMap;
use stem_core::{Settings, Store, scanner};

/// `(album, artist, year, genre, songs as (title, seconds))`.
type Album = (
    &'static str,
    &'static str,
    u32,
    &'static str,
    &'static [(&'static str, u32)],
);

const ALBUMS: &[Album] = &[
    (
        "Harbour Songs",
        "Low Tide Club",
        2019,
        "Indie Rock",
        &[
            ("Northern Lights", 198),
            ("Paper Boats", 254),
            ("Salt and Static", 231),
        ],
    ),
    (
        "Field Notes",
        "Ida Brandt",
        2021,
        "Folk",
        &[("Seven Bridges", 298), ("Tangerine Sky", 205)],
    ),
    (
        "Second Floor",
        "Marlow & the Wires",
        2016,
        "Soul",
        &[("Glass Elevator", 188), ("Slow Train to Nowhere", 265)],
    ),
    (
        "Late Shift",
        "The Odd Hours",
        2023,
        "Jazz",
        &[("Kitchen Radio", 172), ("Midnight Ferry", 244)],
    ),
];

/// The song that gets stems: the first of the first album.
const SONG: &str = "Northern Lights";
const RATE: u32 = 44_100;
const BPM: f64 = 138.0;
const FIRST_DOWNBEAT_S: f64 = 0.5;
const BEATS_PER_BAR: usize = 4;

/// The song's form: `(name, bars, colour, chords of four bars, how full it sounds)`.
const FORM: &[(&str, usize, u32, [&str; 4], f32)] = &[
    ("Intro", 8, 0, ["Dm", "Bb", "F", "C"], 0.45),
    ("Verse", 16, 1, ["Dm", "Bb", "F", "C"], 0.7),
    ("Chorus", 16, 2, ["F", "C", "Gm", "Dm"], 1.0),
    ("Verse", 16, 1, ["Dm", "Bb", "F", "C"], 0.75),
    ("Chorus", 16, 2, ["F", "C", "Gm", "Dm"], 1.0),
    ("Bridge", 12, 3, ["Gm", "Am", "Bb", "C"], 0.55),
    ("Chorus", 20, 2, ["F", "C", "Gm", "Dm"], 1.0),
    ("Outro", 8, 4, ["Dm", "Bb", "F", "Dm"], 0.4),
];

/// What is sung, a line to every two bars of a verse or chorus.
const VERSE: &[&str] = &[
    "the ferry leaves at half past nine",
    "we count the lamps along the line",
    "your coat is far too thin for this",
    "the wind has other plans for us",
];
const CHORUS: &[&str] = &[
    "northern lights above the bay",
    "show us how to find the way",
    "all the maps are out of date",
    "we are early we are late",
];

/// Numbers that look random and are the same on every run.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> f32 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let bits = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40;
        bits as f32 / (1u64 << 24) as f32
    }

    /// Between -1 and 1.
    fn noise(&mut self) -> f32 {
        self.next() * 2.0 - 1.0
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [root] = args.as_slice() else {
        bail!("usage: demo_library <folder>");
    };
    let root = PathBuf::from(root);
    if root.exists() && std::fs::read_dir(&root)?.next().is_some() {
        bail!("{} is not empty", root.display());
    }
    std::fs::create_dir_all(&root)?;
    let root = std::fs::canonicalize(&root)?;
    let music = root.join("music");

    let settings = Settings {
        // Where the app looks when it is started with `STEMSEP_CONFIG_DIR=<folder>/config`.
        cache_dir: Some(root.join("config/cache")),
        library_folders: vec![music.clone().into()],
        setup_completed: true,
        ..Default::default()
    };
    let mut settings = settings;
    settings.analysis.auto = false;
    settings.audio.metronome = false;
    settings.audio.count_in = false;
    // The task that draws the waveforms leaves the queue view quickly.
    settings.queue.clear_done_after_s = 1;
    settings.save(&root.join("config/settings.toml"))?;

    for (n, album) in ALBUMS.iter().enumerate() {
        write_album(&music, n, album)?;
    }

    let store = Store::open(&settings.db_path(), &settings.library_folders)?;
    scanner::scan(&store, &[music], &JobHandle::detached())?;
    let track = store
        .search_tracks(SONG)?
        .into_iter()
        .find(|t| t.title == SONG)
        .context("the song with stems is not in the library")?;
    write_song(&store, track.id)?;
    println!("{}", track.id);
    Ok(())
}

/// The files of one album: silence of the right length, with tags and a cover.
fn write_album(music: &Path, n: usize, (album, artist, year, genre, songs): &Album) -> Result<()> {
    let folder = music.join(format!("{artist} - {album}"));
    std::fs::create_dir_all(&folder)?;
    let cover = cover(n);
    for (i, (title, seconds)) in songs.iter().enumerate() {
        let path = folder.join(format!("{:02} {title}.flac", i + 1));
        // Mono at a low rate: the library only reads the tags and the length.
        let rate = 8000;
        let silence = AudioBuffer::new(rate, 1, vec![0.0; (rate * seconds) as usize]);
        write_flac(&path, &silence)?;
        let mut tag = Tag::new(TagType::VorbisComments);
        tag.set_title(title.to_string());
        tag.set_artist(artist.to_string());
        tag.set_album(album.to_string());
        tag.set_genre(genre.to_string());
        tag.set_track(i as u32 + 1);
        tag.insert_text(ItemKey::RecordingDate, year.to_string());
        tag.push_picture(
            Picture::unchecked(cover.clone())
                .pic_type(PictureType::CoverFront)
                .mime_type(MimeType::Png)
                .build(),
        );
        tag.save_to_path(&path, WriteOptions::default())
            .with_context(|| format!("tagging {}", path.display()))?;
    }
    Ok(())
}

/// A cover: two colours running into each other, with a disc in the middle.
fn cover(n: usize) -> Vec<u8> {
    const COLOURS: [([u8; 3], [u8; 3]); 4] = [
        ([24, 60, 110], [70, 190, 170]),
        ([190, 110, 40], [250, 215, 120]),
        ([90, 40, 110], [230, 110, 130]),
        ([20, 30, 40], [120, 140, 170]),
    ];
    let (from, to) = COLOURS[n % COLOURS.len()];
    let size = 240u32;
    let image = image::RgbImage::from_fn(size, size, |x, y| {
        let along = (x + y) as f32 / (2 * size) as f32;
        let (dx, dy) = (x as f32 - size as f32 / 2.0, y as f32 - size as f32 / 2.0);
        let disc = (dx * dx + dy * dy).sqrt() < size as f32 * (0.18 + 0.05 * n as f32);
        let mix = if disc { 1.0 - along } else { along };
        image::Rgb(std::array::from_fn(|c| {
            (from[c] as f32 + (to[c] as f32 - from[c] as f32) * mix) as u8
        }))
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("a picture in memory can be written");
    out.into_inner()
}

/// Seconds at which bar `bar` (0-based) starts, counted in beats from there.
fn time_of(bar: usize, beat: f64) -> f64 {
    FIRST_DOWNBEAT_S + (bar * BEATS_PER_BAR) as f64 * 60.0 / BPM + beat * 60.0 / BPM
}

/// The lowest note of a chord, as a MIDI number in the octave of a bass.
fn root_of(chord: &str) -> u8 {
    let pitch = match chord.as_bytes()[0] {
        b'C' => 0,
        b'D' => 2,
        b'E' => 4,
        b'F' => 5,
        b'G' => 7,
        b'A' => 9,
        _ => 11,
    };
    let flat = chord.as_bytes().get(1) == Some(&b'b');
    36 + pitch - u8::from(flat)
}

fn hz(midi: f32) -> f32 {
    440.0 * 2f32.powf((midi - 69.0) / 12.0)
}

/// One stem while it is put together: mono, turned into two channels when written.
struct Stem(Vec<f32>);

impl Stem {
    /// Adds a sound that starts at `start_s`: `voice` gives its value `t` seconds in.
    fn add(&mut self, start_s: f64, length_s: f64, mut voice: impl FnMut(f32) -> f32) {
        let first = (start_s * RATE as f64) as usize;
        let frames = (length_s * RATE as f64) as usize;
        for i in 0..frames {
            if let Some(sample) = self.0.get_mut(first + i) {
                *sample += voice(i as f32 / RATE as f32);
            }
        }
    }

    fn buffer(&self) -> AudioBuffer {
        let samples = self
            .0
            .iter()
            .flat_map(|s| [s.clamp(-1.0, 1.0); 2])
            .collect();
        AudioBuffer::new(RATE, 2, samples)
    }
}

/// Writes the stems of the song and everything the analysis would have found in it.
fn write_song(store: &Store, track: i64) -> Result<()> {
    let bars: usize = FORM.iter().map(|part| part.1).sum();
    let length_s = time_of(bars, 0.0) + 2.0;
    let frames = (length_s * RATE as f64) as usize;
    let beat_s = 60.0 / BPM;
    let mut dice = Dice(0x5EED_CAFE_F00D_0001);

    let mut drums = Stem(vec![0.0; frames]);
    let mut bass = Stem(vec![0.0; frames]);
    let mut other = Stem(vec![0.0; frames]);
    let mut vocals = Stem(vec![0.0; frames]);
    let mut sections = Vec::new();
    let mut chords = Vec::new();
    let (mut drum_notes, mut bass_notes, mut sung, mut words) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut activity = Vec::new();
    let note = |stem: &str, start_s: f64, length_s: f64, pitch: u8, velocity: f64| Note {
        stem: stem.to_string(),
        start_s,
        end_s: start_s + length_s,
        pitch,
        velocity,
    };

    let mut bar = 0;
    for (index, (name, length, colour, progression, full)) in FORM.iter().enumerate() {
        let (start_s, end_s) = (time_of(bar, 0.0), time_of(bar + length, 0.0));
        sections.push((name.to_string(), start_s, end_s, *colour));
        let sings = matches!(*name, "Verse" | "Chorus");
        // The band comes in halfway through the intro and thins out in the bridge.
        let with_drums = !(index == 0 || *name == "Outro");
        for (stem, plays) in [
            ("drums", with_drums),
            ("bass", index > 0),
            ("other", true),
            ("vocals", sings),
        ] {
            if plays {
                activity.push(StemActivity {
                    stem: stem.to_string(),
                    start_s,
                    end_s,
                });
            }
        }
        for b in 0..*length {
            let at = bar + b;
            let chord = progression[b % 4];
            let root = root_of(chord);
            let minor = chord.ends_with('m');
            chords.push(Chord {
                id: 0,
                start_s: time_of(at, 0.0),
                end_s: time_of(at + 1, 0.0),
                label: chord.to_string(),
            });
            // A fill in the last bar of a part.
            let fill = b + 1 == *length && with_drums;

            // Drums: kick on one and three, snare on two and four, hats in eighths.
            if with_drums || (index == 0 && b >= 4) {
                for eighth in 0..8 {
                    let t = time_of(at, eighth as f64 / 2.0);
                    let loud = full * (0.55 + 0.45 * dice.next());
                    if eighth % 4 == 0 && with_drums {
                        drums.add(t, 0.28, |t| {
                            let sweep = 110.0 * (-t * 22.0).exp() + 48.0;
                            0.95 * loud * (TAU * sweep * t).sin() * (-t * 13.0).exp()
                        });
                        drum_notes.push(note("drums", t, 0.1, KICK, loud as f64));
                    }
                    if (eighth % 4 == 2 && with_drums) || (fill && eighth >= 4) {
                        let mut d = Dice(dice.0 ^ 0xABCD);
                        drums.add(t, 0.2, |t| {
                            let body = (TAU * 190.0 * t).sin() * (-t * 30.0).exp();
                            0.7 * loud * (0.75 * d.noise() + 0.5 * body) * (-t * 19.0).exp()
                        });
                        drum_notes.push(note("drums", t, 0.1, SNARE, loud as f64));
                    }
                    let mut d = Dice(dice.0 ^ 0x1234);
                    let tick = if eighth % 2 == 0 { 0.16 } else { 0.09 };
                    drums.add(t, 0.06, |t| tick * loud * d.noise() * (-t * 70.0).exp());
                    drum_notes.push(note("drums", t, 0.05, HAT, tick as f64));
                    dice.next();
                }
            }

            // Bass: the root in eighths, with the fifth thrown in.
            if index > 0 {
                for eighth in 0..8 {
                    if *name == "Bridge" && eighth % 2 == 1 {
                        continue;
                    }
                    // Now and then a note is left out, and none is as loud as the next.
                    let (rest, touch) = (dice.next() < 0.12, dice.next());
                    if rest && eighth != 0 {
                        continue;
                    }
                    let pitch = if eighth == 6 { root + 7 } else { root };
                    let t = time_of(at, eighth as f64 / 2.0);
                    let f = hz(pitch as f32);
                    let accent = if eighth % 4 == 0 { 1.0 } else { 0.72 };
                    let loud = 0.62 * (0.45 + 0.55 * full) * accent * (0.55 + 0.45 * touch);
                    let decay = 6.0 + 8.0 * touch;
                    bass.add(t, beat_s * 0.48, |t| {
                        let wave = (TAU * f * t).sin() + 0.35 * (TAU * 2.0 * f * t).sin();
                        loud * wave * (-t * decay).exp() * (t * 400.0).min(1.0)
                    });
                    bass_notes.push(note("bass", t, beat_s * 0.45, pitch, loud as f64 + 0.3));
                }
            }

            // Other: the chord, held, swelling with the part.
            let third = if minor { 3 } else { 4 };
            let bar_s = beat_s * BEATS_PER_BAR as f64;
            for (i, interval) in [0, third, 7, 12].into_iter().enumerate() {
                let f = hz((root + 24 + interval) as f32);
                let build = 0.7 + 0.3 * (b as f32 / *length as f32);
                let loud = 0.2 * full * build * (1.0 - 0.12 * i as f32);
                let wobble = 3.0 + i as f32;
                other.add(time_of(at, 0.0), bar_s, |t| {
                    let edge = (t * 30.0).min(1.0) * ((bar_s as f32 - t) * 30.0).min(1.0);
                    let swell = 0.75 + 0.25 * (TAU * wobble * t / bar_s as f32).sin();
                    loud * edge * swell * ((TAU * f * t).sin() + 0.3 * (TAU * 2.0 * f * t).sin())
                });
            }
            // And a strum on every beat of a chorus.
            if *name == "Chorus" {
                for beat in 0..BEATS_PER_BAR {
                    let mut d = Dice(dice.0 ^ beat as u64);
                    let f = hz((root + 36) as f32);
                    other.add(time_of(at, beat as f64), 0.2, |t| {
                        0.2 * (0.6 * d.noise() + (TAU * f * t).sin()) * (-t * 16.0).exp()
                    });
                }
            }

            // Vocals: a line to every two bars, a syllable to every word.
            if sings && b % 2 == 0 {
                let lines = if *name == "Verse" { VERSE } else { CHORUS };
                let line: Vec<&str> = lines[(b / 2) % lines.len()].split(' ').collect();
                // The line takes six of the eight beats; the rest is a breath.
                let step = 6.0 / line.len() as f64;
                // Some lines are sung out, some held back.
                let line_loud = 0.55 + 0.45 * dice.next();
                for (w, word) in line.iter().enumerate() {
                    let t = time_of(at, w as f64 * step);
                    let length = beat_s * step * (0.7 + 0.25 * dice.next() as f64);
                    let scale = [0, 3, 5, 7, 10, 12];
                    let pitch = 62 + scale[(dice.next() * scale.len() as f32) as usize % 6];
                    let f = hz(pitch as f32);
                    let loud = 0.5 * (0.6 + 0.4 * full) * line_loud * (0.6 + 0.4 * dice.next());
                    let length_f = length as f32;
                    vocals.add(t, length, |t| {
                        let shape = (t * 40.0).min(1.0) * ((length_f - t) * 18.0).clamp(0.0, 1.0);
                        let vibrato = 1.0 + 0.006 * (TAU * 5.5 * t).sin();
                        let phase = TAU * f * vibrato * t;
                        let voice =
                            phase.sin() + 0.5 * (2.0 * phase).sin() + 0.25 * (3.0 * phase).sin();
                        loud * shape * voice / 1.4
                    });
                    sung.push(note("vocals", t, length, pitch as u8, loud as f64 + 0.4));
                    words.push(Word {
                        start_s: t,
                        end_s: t + length,
                        text: word.to_string(),
                        line_start: w == 0,
                    });
                }
            }
        }
        bar += length;
    }

    store.create_song_folder(track)?;
    let folder = store.separation_dir(track, "htdemucs")?;
    std::fs::create_dir_all(&folder)?;
    let mut files = Vec::new();
    for (name, stem) in [
        ("drums", &drums),
        ("bass", &bass),
        ("other", &other),
        ("vocals", &vocals),
    ] {
        let path = folder.join(format!("{name}.flac"));
        write_flac(&path, &stem.buffer())?;
        files.push((name.to_string(), path));
    }
    store.save_separation(track, "htdemucs", &files)?;
    store.save_tempo_map(
        track,
        &TempoMap::new(FIRST_DOWNBEAT_S, BPM, BEATS_PER_BAR as u32, 4),
    )?;
    store.replace_sections(track, &sections)?;
    store.save_chords(track, &chords)?;
    store.save_key(track, "D minor", 0.31, -4.0)?;
    store.save_levels(track, Some(-9.6), -0.4, &activity, &[])?;
    store.save_stem_notes(track, "drums", &drum_notes)?;
    store.save_stem_notes(track, "bass", &bass_notes)?;
    store.save_stem_notes(track, "vocals", &sung)?;
    store.save_lyrics(track, "en", "demo", &words)?;
    Ok(())
}
