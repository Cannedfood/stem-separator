//! What the chords of a song say when they are read against its key: the Roman numeral of
//! each chord, progressions that are known by name, cadences at the ends of sections, chords
//! from outside the key, how one key leads to the next, and the scale a melody keeps to.
//!
//! Nothing here listens to the song. Everything is worked out from what is stored about it
//! (chords, key and key changes, sections, bars, notes), so it is only as good as those,
//! and it follows every edit of them. All of it is a reading, not a fact: a wrong key gives
//! wrong numerals, and chords that were detected as triads hide sevenths that would make a
//! dominant or a borrowed chord plain.
//!
//! Numerals are counted from the tonic of the key and written the way lead sheets do, with
//! plain letters: `bVII` is the major chord a whole tone under the tonic, in a major and in
//! a minor key alike (so the chords of a minor key are `i`, `ii°`, `bIII`, `iv`, `v`, `bVI`
//! and `bVII`). Small letters are minor and diminished chords.
//!
//! Named progressions are found by their shape alone, in any key, and say which key they
//! are in when it is not the song's: `Dm Bb F C` in D minor is "I–V–vi–IV in F major".
//! Progressions that are played in a loop are also found when the loop starts on another of
//! its chords.
//!
//! Names of notes are written as they sound at the pitch the song is played at
//! ([`Input::semitones`]); numerals do not change with the pitch.

use crate::harmony::{Key, is_quality, parse_note, transpose_chord, transpose_key};
use crate::store::{Chord, KeyChange, Section};

/// The three lowest notes of a chord, as far as its name tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Triad {
    Major,
    Minor,
    Diminished,
    Augmented,
    Suspended,
    /// Root and fifth only (`E5`).
    Power,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seventh {
    /// A whole tone under the root, as in `G7` and `Am7`.
    Minor,
    /// A semitone under the root, as in `Cmaj7`.
    Major,
    Diminished,
}

/// A chord label that was understood.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChordKind {
    /// Pitch class of the root, C = 0.
    pub root: i32,
    pub triad: Triad,
    pub seventh: Option<Seventh>,
    /// What is written after the numeral: `7`, `maj7`, `°`, `sus4`.
    suffix: String,
}

impl ChordKind {
    /// Reads a chord label. `None` for what is not a chord (`N.C.`, `?`, `Bridge`). A bass
    /// note after a slash is left out.
    pub fn parse(label: &str) -> Option<ChordKind> {
        let (root, rest) = parse_note(label.trim())?;
        if !is_quality(rest) {
            return None;
        }
        let quality = match rest.rsplit_once('/') {
            Some((quality, bass)) if matches!(parse_note(bass), Some((_, ""))) => quality,
            _ => rest,
        };
        let (triad, seventh, suffix) = read_quality(quality);
        Some(ChordKind {
            root,
            triad,
            seventh,
            suffix,
        })
    }

    /// A major chord with a minor seventh.
    fn is_dominant_seventh(&self) -> bool {
        self.triad == Triad::Major && self.seventh == Some(Seventh::Minor)
    }
}

fn read_quality(q: &str) -> (Triad, Option<Seventh>, String) {
    // `7`, `9`, `11` and `13` all say that the chord has a seventh.
    let extended = |s: &str| ["7", "9", "11", "13"].iter().any(|n| s.starts_with(n));
    if q == "Δ" {
        return (Triad::Major, Some(Seventh::Major), "maj7".into());
    }
    if let Some(rest) = q
        .strip_prefix("maj")
        .or_else(|| q.strip_prefix('M'))
        .or_else(|| q.strip_prefix('Δ'))
    {
        let seventh = extended(rest).then_some(Seventh::Major);
        let suffix = if rest.is_empty() {
            String::new()
        } else {
            format!("maj{rest}")
        };
        return (Triad::Major, seventh, suffix);
    }
    if q.starts_with("m7b5") || q.starts_with('ø') {
        return (Triad::Diminished, Some(Seventh::Minor), "ø7".into());
    }
    if let Some(rest) = q.strip_prefix("dim").or_else(|| q.strip_prefix('°')) {
        let seventh = rest.starts_with('7').then_some(Seventh::Diminished);
        return (Triad::Diminished, seventh, format!("°{rest}"));
    }
    if let Some(rest) = q
        .strip_prefix("min")
        .or_else(|| q.strip_prefix('m'))
        .or_else(|| q.strip_prefix('-'))
    {
        let seventh =
            if rest.starts_with("maj") || rest.starts_with('M') || rest.starts_with("(maj") {
                Some(Seventh::Major)
            } else {
                extended(rest).then_some(Seventh::Minor)
            };
        return (Triad::Minor, seventh, rest.to_string());
    }
    if let Some(rest) = q.strip_prefix("aug").or_else(|| q.strip_prefix('+')) {
        let seventh = extended(rest).then_some(Seventh::Minor);
        return (Triad::Augmented, seventh, format!("+{rest}"));
    }
    if q == "5" {
        return (Triad::Power, None, q.to_string());
    }
    let triad = if q.contains("sus") {
        Triad::Suspended
    } else {
        Triad::Major
    };
    (triad, extended(q).then_some(Seventh::Minor), q.to_string())
}

const DEGREES: [&str; 12] = [
    "I", "bII", "II", "bIII", "III", "IV", "#IV", "V", "bVI", "VI", "bVII", "VII",
];

/// The Roman numeral of a chord whose root is `interval` semitones above the tonic.
fn numeral(interval: i32, kind: &ChordKind) -> String {
    let degree = DEGREES[interval.rem_euclid(12) as usize];
    if matches!(kind.triad, Triad::Minor | Triad::Diminished) {
        format!("{}{}", degree.to_lowercase(), kind.suffix)
    } else {
        format!("{degree}{}", kind.suffix)
    }
}

fn interval(root: i32, tonic: i32) -> i32 {
    (root - tonic).rem_euclid(12)
}

const MAJOR_SCALE: [i32; 7] = [0, 2, 4, 5, 7, 9, 11];
const MINOR_SCALE: [i32; 7] = [0, 2, 3, 5, 7, 8, 10];

/// Whether a triad on `interval` belongs to the key. In a minor key the major chord on the
/// fifth and the diminished one under the tonic belong too (the harmonic minor scale).
fn diatonic(interval: i32, triad: Triad, minor: bool) -> bool {
    use Triad::*;
    match triad {
        Suspended | Power => {
            if minor {
                MINOR_SCALE.contains(&interval)
            } else {
                MAJOR_SCALE.contains(&interval)
            }
        }
        // An augmented chord on the fifth is a dominant with a raised fifth.
        Augmented => interval == 7,
        _ if minor => matches!(
            (interval, triad),
            (0, Minor)
                | (2, Diminished)
                | (3, Major)
                | (5, Minor)
                | (7, Minor | Major)
                | (8, Major)
                | (10, Major)
                | (11, Diminished)
        ),
        _ => matches!(
            (interval, triad),
            (0, Major)
                | (2, Minor)
                | (4, Minor)
                | (5, Major)
                | (7, Major)
                | (9, Minor)
                | (11, Diminished)
        ),
    }
}

/// The key of a song over time.
#[derive(Clone, Debug, Default)]
pub struct Keys {
    /// The key of the whole song and its name as stored.
    song: Option<(Key, String)>,
    /// From each time on, another key. Sorted by time.
    changes: Vec<(f64, Key, String)>,
}

impl Keys {
    /// `song` is the key of the whole song as the analysis writes it (`A minor`); keys that
    /// cannot be read are left out.
    pub fn new(song: Option<&str>, changes: &[KeyChange]) -> Keys {
        let mut changes: Vec<(f64, Key, String)> = changes
            .iter()
            .filter_map(|c| Some((c.start_s, Key::parse(&c.key)?, c.key.clone())))
            .collect();
        changes.sort_by(|a, b| a.0.total_cmp(&b.0));
        Keys {
            song: song.and_then(|s| Some((Key::parse(s)?, s.to_string()))),
            changes,
        }
    }

    fn entry_at(&self, time_s: f64) -> Option<(Key, &str)> {
        self.changes
            .iter()
            .rev()
            .find(|c| c.0 <= time_s)
            .map(|c| (c.1, c.2.as_str()))
            .or(self.song.as_ref().map(|(k, n)| (*k, n.as_str())))
    }

    pub fn at(&self, time_s: f64) -> Option<Key> {
        self.entry_at(time_s).map(|(key, _)| key)
    }

    /// The keys in the order the song goes through them, each with the time it starts at.
    fn sequence(&self) -> Vec<(f64, Key, &str)> {
        let mut out: Vec<(f64, Key, &str)> = Vec::new();
        if let Some((key, name)) = &self.song {
            out.push((0.0, *key, name));
        }
        for (t, key, name) in &self.changes {
            match out.last_mut() {
                Some(last) if last.1 == *key => {}
                // A change at the very start is the key the song begins in.
                Some(last) if *t <= last.0 => *last = (*t, *key, name),
                _ => out.push((*t, *key, name)),
            }
        }
        out
    }
}

/// A note of the melody.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MelodyNote {
    pub start_s: f64,
    pub end_s: f64,
    /// MIDI note number.
    pub pitch: u8,
}

/// What [`read`] reads.
pub struct Input<'a> {
    /// The chords of the recording, in the order of their start.
    pub chords: &'a [Chord],
    pub keys: &'a Keys,
    pub sections: &'a [Section],
    /// Where each bar starts, in seconds; one more than there are bars.
    pub bars: &'a [f64],
    /// The notes of the stem that carries the melody (the vocals).
    pub melody: &'a [MelodyNote],
    /// The pitch the song is played at, for the names of notes.
    pub semitones: i32,
}

/// What a chord is to the key it stands in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// One of the chords of the key.
    Diatonic,
    /// A major chord from outside the key that leads to the chord a fifth below it.
    SecondaryDominant,
    /// A chord of the key with the same tonic and the other mode.
    Borrowed,
    /// The major chord a semitone above the tonic.
    Neapolitan,
    /// Outside the key, and none of the above.
    Chromatic,
}

/// One chord read against the key.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChordReading {
    /// `vi`, `bVII`, `V/V`; empty for what is not a chord and where no key is known.
    pub numeral: String,
    pub role: Option<Role>,
    /// What the chord is, for one that is not of the key: "borrowed from D major".
    pub note: String,
}

/// A stretch of chords that is known by a name.
#[derive(Clone, Debug, PartialEq)]
pub struct Progression {
    /// The name alone: `I–V–vi–IV`, `12-bar blues`.
    pub name: &'static str,
    /// The key the name is counted in (of the recording); none for the circle of fifths.
    pub key: Option<Key>,
    /// For a loop: which chord of the named order it starts on (0: as named).
    pub rotation: usize,
    /// How often it is played in a row.
    pub times: usize,
    /// The first and the last chord of it, as indices into the chords.
    pub first: usize,
    pub last: usize,
    pub start_s: f64,
    pub end_s: f64,
    /// The name, with the key if it is not the key of the song there.
    pub label: String,
    /// The chords it is made of and how they are read, in a sentence.
    pub detail: String,
}

/// The chords of one or several sections with the same chords, as Roman numerals.
#[derive(Clone, Debug, PartialEq)]
pub struct SectionReading {
    pub names: Vec<String>,
    /// `i – bVI – bIII – bVII, 4 times`.
    pub numerals: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CadenceKind {
    /// V–I.
    Authentic,
    /// IV–I.
    Plagal,
    /// Ends on V.
    Half,
    /// V–vi, where V–I is expected.
    Deceptive,
    /// bVII–I, the usual close in rock and pop songs.
    Subtonic,
}

impl CadenceKind {
    pub fn name(self) -> &'static str {
        match self {
            CadenceKind::Authentic => "Authentic cadence",
            CadenceKind::Plagal => "Plagal cadence",
            CadenceKind::Half => "Half cadence",
            CadenceKind::Deceptive => "Deceptive cadence",
            CadenceKind::Subtonic => "Subtonic cadence",
        }
    }
}

/// How a section ends.
#[derive(Clone, Debug, PartialEq)]
pub struct Cadence {
    /// Name of the section; empty for the end of a song without sections.
    pub section: String,
    pub kind: CadenceKind,
    /// `V–I`.
    pub numerals: String,
    /// Whether the second chord is the first of the next section.
    pub into_next: bool,
    pub time_s: f64,
}

/// A change of key, with how the new key lies to the old one.
#[derive(Clone, Debug, PartialEq)]
pub struct Modulation {
    pub time_s: f64,
    /// Names of the keys as they sound.
    pub from: String,
    pub to: String,
    /// "up a whole tone", "to the relative major".
    pub how: String,
}

/// The scale the melody keeps to.
#[derive(Clone, Debug, PartialEq)]
pub struct MelodyScale {
    /// `D minor pentatonic`, as it sounds.
    pub name: String,
    /// How much of the time of the notes is spent on notes of the scale, 0 to 1.
    pub share: f64,
}

/// Everything [`read`] found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    /// One per chord of the input, in its order.
    pub chords: Vec<ChordReading>,
    /// In the order of their start.
    pub progressions: Vec<Progression>,
    pub sections: Vec<SectionReading>,
    pub cadences: Vec<Cadence>,
    pub modulations: Vec<Modulation>,
    pub melody: Option<MelodyScale>,
    /// Chords from outside the key, each kind once: `Bb (bVII), borrowed from C minor`, and
    /// how often it comes.
    pub outside: Vec<(String, usize)>,
}

impl Reading {
    /// The named progressions a chord is part of.
    pub fn progressions_at(&self, chord: usize) -> impl Iterator<Item = &Progression> {
        self.progressions
            .iter()
            .filter(move |p| (p.first..=p.last).contains(&chord))
    }

    /// The findings as headed lists of lines, for showing them as text. Empty lists are
    /// left out.
    pub fn summary(&self) -> Vec<(&'static str, Vec<String>)> {
        let mut out: Vec<(&'static str, Vec<String>)> = Vec::new();
        let sections = self
            .sections
            .iter()
            .map(|s| {
                if s.names.iter().all(String::is_empty) {
                    s.numerals.clone()
                } else {
                    format!("{}: {}", counted(&s.names), s.numerals)
                }
            })
            .collect();
        out.push(("Chords as Roman numerals", sections));

        // The same progression at several places is one line with all its times.
        let mut progressions: Vec<(String, Vec<String>)> = Vec::new();
        for p in &self.progressions {
            let line = format!("{}: {}", p.label, p.detail);
            let at = if p.times > 1 {
                format!("{} ({} times in a row)", clock(p.start_s), p.times)
            } else {
                clock(p.start_s)
            };
            match progressions.iter_mut().find(|(l, _)| *l == line) {
                Some((_, times)) => times.push(at),
                None => progressions.push((line, vec![at])),
            }
        }
        out.push((
            "Progressions known by name",
            progressions
                .into_iter()
                .map(|(line, times)| format!("{line}. At {}", times.join(", ")))
                .collect(),
        ));

        let mut cadences: Vec<(String, Vec<String>)> = Vec::new();
        for c in &self.cadences {
            let what = format!(
                "{} ({}{})",
                c.kind.name(),
                c.numerals,
                if c.into_next {
                    ", into the next section"
                } else {
                    ""
                }
            );
            match cadences.iter_mut().find(|(w, _)| *w == what) {
                Some((_, sections)) => sections.push(c.section.clone()),
                None => cadences.push((what, vec![c.section.clone()])),
            }
        }
        out.push((
            "Cadences",
            cadences
                .into_iter()
                .map(|(what, sections)| {
                    if sections.iter().all(|s| s.is_empty()) {
                        format!("{what} at the end")
                    } else {
                        format!("{what} at the end of {}", counted(&sections))
                    }
                })
                .collect(),
        ));
        out.push((
            "Chords from outside the key",
            self.outside
                .iter()
                .map(|(what, count)| match count {
                    1 => format!("{what}; once"),
                    n => format!("{what}; {n} times"),
                })
                .collect(),
        ));
        out.push((
            "Key changes",
            self.modulations
                .iter()
                .map(|m| {
                    format!(
                        "{}: from {} to {}, {}",
                        clock(m.time_s),
                        m.from,
                        m.to,
                        m.how
                    )
                })
                .collect(),
        ));
        out.push((
            "Scale of the melody",
            self.melody
                .iter()
                .map(|m| {
                    format!(
                        "{} ({:.0} % of the time of the sung notes)",
                        m.name,
                        m.share * 100.0
                    )
                })
                .collect(),
        ));
        out.retain(|(_, lines)| !lines.is_empty());
        out
    }
}

/// Names in a row, each once: `Verse (2 times), Chorus`.
fn counted(names: &[String]) -> String {
    let mut out: Vec<(&str, usize)> = Vec::new();
    for name in names {
        match out.iter_mut().find(|(n, _)| *n == name) {
            Some((_, count)) => *count += 1,
            None => out.push((name, 1)),
        }
    }
    out.into_iter()
        .map(|(name, count)| match count {
            1 => name.to_string(),
            n => format!("{name} ({n} times)"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `1:05`.
fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0).round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// A chord, or several of the same root and triad in a row.
#[derive(Clone, Debug)]
struct Entry {
    kind: ChordKind,
    start_s: f64,
    end_s: f64,
    first: usize,
    last: usize,
    /// Entries of one run follow each other without anything else in between.
    run: usize,
}

/// The chords as entries: neighbours of the same root and triad are one, and whatever is
/// not a chord ends a run.
fn entries(chords: &[Chord]) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    let mut run = 0;
    for (i, chord) in chords.iter().enumerate() {
        let Some(kind) = ChordKind::parse(&chord.label) else {
            run += 1;
            continue;
        };
        match out.last_mut() {
            Some(last)
                if last.run == run
                    && last.kind.root == kind.root
                    && last.kind.triad == kind.triad =>
            {
                last.end_s = chord.end_s;
                last.last = i;
                // `G G7` is a G7 for what follows.
                if kind.seventh.is_some() {
                    last.kind = kind;
                }
            }
            _ => out.push(Entry {
                kind,
                start_s: chord.start_s,
                end_s: chord.end_s,
                first: i,
                last: i,
                run,
            }),
        }
    }
    out
}

/// Reads the chords of a song against its key. See the top of this file.
#[profiling::function]
pub fn read(input: &Input) -> Reading {
    let entries = entries(input.chords);
    let names = Names {
        keys: input.keys,
        semitones: input.semitones,
    };
    let (chords, outside) = read_chords(input, &entries, &names);
    let mut progressions = loops(input, &entries, &names);
    let circles = circles_of_fifths(input, &entries, &names);
    // A ii–V–I inside a longer chain of fifths is that chain.
    progressions.retain(|p| {
        !(p.name.starts_with("ii–V")
            && circles
                .iter()
                .any(|c| c.first <= p.first && p.last <= c.last))
    });
    progressions.extend(circles);
    progressions.extend(twelve_bar_blues(input, &names));
    progressions.sort_by(|a, b| a.start_s.total_cmp(&b.start_s));
    Reading {
        sections: read_sections(input, &chords),
        cadences: cadences(input),
        modulations: modulations(input),
        melody: melody_scale(input),
        chords,
        progressions,
        outside,
    }
}

/// Names of chords and keys as they sound.
struct Names<'a> {
    keys: &'a Keys,
    semitones: i32,
}

impl Names<'_> {
    fn chord(&self, chord: &Chord) -> String {
        let key = self
            .keys
            .at(chord.start_s)
            .map(|k| k.transposed(self.semitones));
        transpose_chord(&chord.label, self.semitones, key)
    }

    fn key(&self, key: Key) -> String {
        key.transposed(self.semitones).name()
    }

    /// The chords of some entries, as they sound: `Dm – Bb – F – C`.
    fn chords(&self, chords: &[Chord], entries: &[Entry]) -> String {
        entries
            .iter()
            .map(|e| self.chord(&chords[e.first]))
            .collect::<Vec<_>>()
            .join(" – ")
    }
}

// ---- Roman numerals, chords from outside the key ---------------------------------------------

fn read_chords(
    input: &Input,
    entries: &[Entry],
    names: &Names,
) -> (Vec<ChordReading>, Vec<(String, usize)>) {
    let mut out = vec![ChordReading::default(); input.chords.len()];
    let mut outside: Vec<(String, usize)> = Vec::new();
    for (n, entry) in entries.iter().enumerate() {
        let Some(key) = input.keys.at(entry.start_s) else {
            continue;
        };
        let next = entries.get(n + 1).filter(|next| next.run == entry.run);
        for i in entry.first..=entry.last {
            // Each chord by its own name: `G` and `G7` are one entry, but two numerals.
            let Some(kind) = ChordKind::parse(&input.chords[i].label) else {
                continue;
            };
            let (role, numeral, note) = role_of(&kind, key, next, names);
            if role != Role::Diatonic {
                let what = format!("{} ({numeral}), {note}", names.chord(&input.chords[i]));
                // Counted once per stretch, not once per beat the chord was cut into.
                let counts = i == entry.first
                    || ChordKind::parse(&input.chords[i - 1].label).as_ref() != Some(&kind);
                match outside.iter_mut().find(|(w, _)| *w == what) {
                    Some((_, count)) => *count += counts as usize,
                    None => outside.push((what, 1)),
                }
            }
            out[i] = ChordReading {
                numeral,
                role: Some(role),
                note,
            };
        }
    }
    (out, outside)
}

/// What a chord is to `key`, its numeral, and a note for a chord that is not of the key.
/// `next` is the chord that follows it.
fn role_of(
    kind: &ChordKind,
    key: Key,
    next: Option<&Entry>,
    names: &Names,
) -> (Role, String, String) {
    let at = interval(kind.root, key.tonic);
    let plain = numeral(at, kind);
    let of_key = diatonic(at, kind.triad, key.minor);
    // A major chord a fifth above the chord that follows: its dominant, if that chord is of
    // the key and not the tonic. `C7` before `F` in C major is one too.
    let leads_to = next.filter(|next| {
        let target = interval(next.kind.root, key.tonic);
        matches!(kind.triad, Triad::Major | Triad::Augmented)
            && interval(next.kind.root, kind.root) == 5
            && target != 0
            && diatonic(target, next.kind.triad, key.minor)
            && (!of_key || (at == 0 && kind.is_dominant_seventh()))
    });
    if let Some(next) = leads_to {
        let target = numeral(interval(next.kind.root, key.tonic), &next.kind);
        // The target without its own seventh: `V7/ii`, not `V7/ii7`.
        let target = target
            .strip_suffix(next.kind.suffix.as_str())
            .unwrap_or(&target)
            .to_string();
        let target = if next.kind.triad == Triad::Diminished {
            format!("{target}°")
        } else {
            target
        };
        return (
            Role::SecondaryDominant,
            format!("V{}/{target}", kind.suffix),
            format!("the dominant of the chord that follows ({plain} in the key)"),
        );
    }
    if of_key {
        return (Role::Diatonic, plain, String::new());
    }
    let parallel = Key {
        tonic: key.tonic,
        minor: !key.minor,
    };
    if at == 1 && kind.triad == Triad::Major {
        return (
            Role::Neapolitan,
            plain,
            "the Neapolitan chord, a major chord a semitone above the tonic".into(),
        );
    }
    // In a minor key the parallel major has the major IV and the minor ii; its V is of the
    // minor key already.
    if diatonic(at, kind.triad, parallel.minor) && !(key.minor && at == 7) {
        return (
            Role::Borrowed,
            plain,
            format!("borrowed from {}", names.key(parallel)),
        );
    }
    (
        Role::Chromatic,
        plain,
        format!("outside {}", names.key(key)),
    )
}

// ---- named progressions ----------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Fits {
    Major,
    Minor,
    MinorOrDiminished,
}

impl Fits {
    fn fits(self, triad: Triad) -> bool {
        match self {
            Fits::Major => triad == Triad::Major,
            Fits::Minor => triad == Triad::Minor,
            Fits::MinorOrDiminished => matches!(triad, Triad::Minor | Triad::Diminished),
        }
    }
}

struct Pattern {
    name: &'static str,
    /// Another name it goes by, if any.
    known_as: &'static str,
    /// Whether its tonic chord is minor.
    minor: bool,
    /// Each chord: semitones above the tonic, triad, numeral.
    steps: &'static [(i32, Fits, &'static str)],
    /// Whether it is played in a loop, and so may start on any of its chords.
    rotates: bool,
}

const PATTERNS: &[Pattern] = &[
    Pattern {
        name: "I–V–vi–IV",
        known_as: "",
        minor: false,
        steps: &[
            (0, Fits::Major, "I"),
            (7, Fits::Major, "V"),
            (9, Fits::Minor, "vi"),
            (5, Fits::Major, "IV"),
        ],
        rotates: true,
    },
    Pattern {
        name: "I–vi–IV–V",
        known_as: "the 50s progression",
        minor: false,
        steps: &[
            (0, Fits::Major, "I"),
            (9, Fits::Minor, "vi"),
            (5, Fits::Major, "IV"),
            (7, Fits::Major, "V"),
        ],
        rotates: true,
    },
    Pattern {
        name: "Pachelbel's Canon",
        known_as: "",
        minor: false,
        steps: &[
            (0, Fits::Major, "I"),
            (7, Fits::Major, "V"),
            (9, Fits::Minor, "vi"),
            (4, Fits::Minor, "iii"),
            (5, Fits::Major, "IV"),
            (0, Fits::Major, "I"),
            (5, Fits::Major, "IV"),
            (7, Fits::Major, "V"),
        ],
        rotates: false,
    },
    Pattern {
        name: "Andalusian cadence",
        known_as: "",
        minor: true,
        steps: &[
            (0, Fits::Minor, "i"),
            (10, Fits::Major, "bVII"),
            (8, Fits::Major, "bVI"),
            (7, Fits::Major, "V"),
        ],
        rotates: false,
    },
    Pattern {
        name: "ii–V–I",
        known_as: "",
        minor: false,
        steps: &[
            (2, Fits::Minor, "ii"),
            (7, Fits::Major, "V"),
            (0, Fits::Major, "I"),
        ],
        rotates: false,
    },
    Pattern {
        name: "ii–V–i",
        known_as: "",
        minor: true,
        steps: &[
            (2, Fits::MinorOrDiminished, "ii"),
            (7, Fits::Major, "V"),
            (0, Fits::Minor, "i"),
        ],
        rotates: false,
    },
];

/// ` in F major`, unless that is the key of the song at `time_s`.
fn in_key(key: Key, time_s: f64, input: &Input, names: &Names) -> String {
    if input.keys.at(time_s) == Some(key) {
        String::new()
    } else {
        format!(" in {}", names.key(key))
    }
}

/// The patterns of [`PATTERNS`], wherever the chords go through one of them.
fn loops(input: &Input, entries: &[Entry], names: &Names) -> Vec<Progression> {
    let mut out = Vec::new();
    for pattern in PATTERNS {
        let len = pattern.steps.len();
        let fits = |entry: &Entry, tonic: i32, step: usize| {
            let (at, triad, _) = pattern.steps[step % len];
            interval(entry.kind.root, tonic) == at && triad.fits(entry.kind.triad)
        };
        // Where the last one found ends, and its tonic: the same loop is not found again
        // from each of its chords.
        let mut covered: Option<(usize, i32)> = None;
        for i in 0..entries.len() {
            let rotations = if pattern.rotates { len } else { 1 };
            for rotation in 0..rotations {
                let tonic = (entries[i].kind.root - pattern.steps[rotation].0).rem_euclid(12);
                if covered.is_some_and(|(end, t)| i < end && t == tonic) {
                    continue;
                }
                let run = entries[i].run;
                let mut n = 0;
                while entries
                    .get(i + n)
                    .is_some_and(|e| e.run == run && fits(e, tonic, rotation + n))
                {
                    n += 1;
                }
                if n < len {
                    continue;
                }
                // A pattern that is not a loop ends with its last chord.
                let n = if pattern.rotates { n } else { n - n % len };
                covered = Some((i + n, tonic));
                let key = Key {
                    tonic,
                    minor: pattern.minor,
                };
                let (first, last) = (&entries[i], &entries[i + n - 1]);
                let in_key = in_key(key, first.start_s, input, names);
                let as_played: Vec<&str> = (0..len)
                    .map(|k| pattern.steps[(rotation + k) % len].2)
                    .collect();
                let mut detail = names.chords(input.chords, &entries[i..i + len]);
                // The numerals as they are played, where the name does not say them.
                let as_played_text = as_played.join("–");
                if as_played_text != pattern.name {
                    detail += &format!(" ({as_played_text})");
                }
                if rotation != 0 {
                    detail += &format!(", the loop started on its {}", as_played[0]);
                }
                if !pattern.known_as.is_empty() {
                    detail += &format!(" ({})", pattern.known_as);
                }
                out.push(Progression {
                    name: pattern.name,
                    key: Some(key),
                    rotation,
                    times: n / len,
                    first: first.first,
                    last: last.last,
                    start_s: first.start_s,
                    end_s: last.end_s,
                    label: format!("{}{in_key}", pattern.name),
                    detail,
                });
                break;
            }
        }
    }
    out
}

/// Four or more chords in a row, each a fifth below the one before. One step may be the
/// diminished fifth that the circle needs to stay inside a key (F to B in C major).
fn circles_of_fifths(input: &Input, entries: &[Entry], names: &Names) -> Vec<Progression> {
    let in_scale = |entry: &Entry| {
        input.keys.at(entry.start_s).is_some_and(|key| {
            let scale = if key.minor { MINOR_SCALE } else { MAJOR_SCALE };
            scale.contains(&interval(entry.kind.root, key.tonic))
        })
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < entries.len() {
        let mut n = 1;
        let mut tritones = 0;
        while let Some(next) = entries.get(i + n) {
            let last = &entries[i + n - 1];
            let step = interval(next.kind.root, last.kind.root);
            let tritone = step == 6 && tritones == 0 && in_scale(last) && in_scale(next);
            if next.run != last.run || !(step == 5 || tritone) {
                break;
            }
            tritones += tritone as usize;
            n += 1;
        }
        // Three steps of a fifth at the least.
        if n - tritones >= 4 {
            let (first, last) = (&entries[i], &entries[i + n - 1]);
            out.push(Progression {
                name: "Circle of fifths",
                key: None,
                rotation: 0,
                times: 1,
                first: first.first,
                last: last.last,
                start_s: first.start_s,
                end_s: last.end_s,
                label: "Circle of fifths".into(),
                detail: format!(
                    "{}, each chord a fifth below the one before",
                    names.chords(input.chords, &entries[i..i + n])
                ),
            });
        }
        // The last chord of a chain may start the next one.
        i += n.max(2) - 1;
    }
    out
}

/// Twelve bars of one chord each (the chord that fills most of the bar) in the order of the
/// blues: I I I I, IV IV I I, V IV I I. The second bar may be IV, the tenth V and the last
/// one V. In a minor blues i and iv are minor, and the ninth bar may be bVI.
fn twelve_bar_blues(input: &Input, names: &Names) -> Vec<Progression> {
    // The chord of each bar: its root and triad, and which chord it is.
    let bars: Vec<Option<(i32, Triad, usize)>> = input
        .bars
        .windows(2)
        .map(|bar| {
            let (index, overlap) = input
                .chords
                .iter()
                .enumerate()
                .map(|(i, c)| (i, c.end_s.min(bar[1]) - c.start_s.max(bar[0])))
                .max_by(|a, b| a.1.total_cmp(&b.1))?;
            if overlap < (bar[1] - bar[0]) / 2.0 {
                return None;
            }
            let kind = ChordKind::parse(&input.chords[index].label)?;
            Some((kind.root, kind.triad, index))
        })
        .collect();
    let chorus = |bars: &[Option<(i32, Triad, usize)>]| -> Option<Key> {
        let (tonic, triad, _) = bars[0]?;
        let minor = triad == Triad::Minor;
        let is = |bar: usize, at: i32, minor: bool| {
            bars[bar].is_some_and(|(root, triad, _)| {
                interval(root, tonic) == at
                    && if minor {
                        triad == Triad::Minor
                    } else {
                        matches!(triad, Triad::Major | Triad::Power)
                    }
            })
        };
        let i = |bar| is(bar, 0, minor);
        let iv = |bar| is(bar, 5, minor);
        let v = |bar| is(bar, 7, false) || (minor && is(bar, 7, true));
        let fits = i(0)
            && (i(1) || iv(1))
            && i(2)
            && i(3)
            && iv(4)
            && iv(5)
            && i(6)
            && i(7)
            && (v(8) || (minor && is(8, 8, false)))
            && (iv(9) || v(9))
            && i(10)
            && (i(11) || v(11));
        fits.then_some(Key { tonic, minor })
    };
    let mut out: Vec<Progression> = Vec::new();
    let mut bar = 0;
    while bar + 12 <= bars.len() {
        let Some(key) = chorus(&bars[bar..bar + 12]) else {
            bar += 1;
            continue;
        };
        let end_s = input.bars[bar + 12];
        let last = bars[bar + 11].map_or(0, |b| b.2);
        match out.last_mut() {
            // The next chorus of the same blues.
            Some(p) if p.key == Some(key) && (p.end_s - input.bars[bar]).abs() < 1e-6 => {
                p.times += 1;
                p.end_s = end_s;
                p.last = last;
            }
            _ => {
                let chord = |at: usize| {
                    bars[bar + at].map_or(String::new(), |b| names.chord(&input.chords[b.2]))
                };
                let (one, four, five) = if key.minor {
                    ("i", "iv", "V")
                } else {
                    ("I", "IV", "V")
                };
                out.push(Progression {
                    name: "12-bar blues",
                    key: Some(key),
                    rotation: 0,
                    times: 1,
                    first: bars[bar].map_or(0, |b| b.2),
                    last,
                    start_s: input.bars[bar],
                    end_s,
                    label: format!("12-bar blues in {}", names.key(key)),
                    detail: format!(
                        "twelve bars on {} ({one}) and {} ({four}): four of {one}, two of \
                         {four}, two of {one}, then the turn through {five} back to {one}",
                        chord(0),
                        chord(4),
                    ),
                });
            }
        }
        bar += 12;
    }
    out
}

// ---- sections --------------------------------------------------------------------------------

/// The chords whose middle lies in a section, without repeating a chord that goes on.
fn chords_in<'a>(input: &'a Input, start_s: f64, end_s: f64) -> Vec<(usize, &'a Chord)> {
    let mut out: Vec<(usize, &Chord)> = Vec::new();
    for (i, chord) in input.chords.iter().enumerate() {
        let middle = (chord.start_s + chord.end_s) / 2.0;
        if middle < start_s || middle >= end_s {
            continue;
        }
        if out.last().is_none_or(|(_, last)| last.label != chord.label) {
            out.push((i, chord));
        }
    }
    out
}

/// The sections in the order of their start; a song without sections is one without a name.
fn sections_of(input: &Input) -> Vec<(String, f64, f64)> {
    let mut sections: Vec<(String, f64, f64)> = input
        .sections
        .iter()
        .map(|s| (s.name.clone(), s.start_s, s.end_s))
        .collect();
    sections.sort_by(|a, b| a.1.total_cmp(&b.1));
    if sections.is_empty() {
        sections.push((String::new(), f64::NEG_INFINITY, f64::INFINITY));
    }
    sections
}

/// At most this many numerals are written out for a section that does not repeat.
const MAX_NUMERALS: usize = 16;

fn read_sections(input: &Input, chords: &[ChordReading]) -> Vec<SectionReading> {
    let mut out: Vec<SectionReading> = Vec::new();
    for (name, start_s, end_s) in sections_of(input) {
        let numerals: Vec<&str> = chords_in(input, start_s, end_s)
            .into_iter()
            .map(|(i, _)| chords[i].numeral.as_str())
            .filter(|n| !n.is_empty())
            .collect();
        if numerals.is_empty() {
            continue;
        }
        let text = repeated(&numerals);
        match out.iter_mut().find(|s| s.numerals == text) {
            Some(same) => same.names.push(name),
            None => out.push(SectionReading {
                names: vec![name],
                numerals: text,
            }),
        }
    }
    out
}

/// `a – b – c, 3 times` for a list that goes round, the list itself otherwise.
fn repeated(items: &[&str]) -> String {
    let n = items.len();
    let period = (1..=n / 2).find(|p| (0..n).all(|i| items[i] == items[i % p]));
    match period {
        Some(p) => {
            let unit = items[..p].join(" – ");
            let rest = match n % p {
                0 => String::new(),
                r => format!(", then {}", items[..r].join(" – ")),
            };
            format!("{unit}, {} times{rest}", n / p)
        }
        None if n > MAX_NUMERALS => format!("{} …", items[..MAX_NUMERALS].join(" – ")),
        None => items.join(" – "),
    }
}

// ---- cadences --------------------------------------------------------------------------------

/// The cadence that the step from one chord to the next makes, if any.
fn closing(from: &ChordKind, to: &ChordKind, key: Key) -> Option<CadenceKind> {
    let (a, b) = (interval(from.root, key.tonic), interval(to.root, key.tonic));
    let dominant = a == 7 && matches!(from.triad, Triad::Major | Triad::Augmented);
    let tonic = b == 0 && matches!(to.triad, Triad::Major | Triad::Minor);
    if tonic {
        return match (a, from.triad) {
            _ if dominant => Some(CadenceKind::Authentic),
            (11, Triad::Diminished) => Some(CadenceKind::Authentic),
            (5, Triad::Major | Triad::Minor) => Some(CadenceKind::Plagal),
            (10, Triad::Major) => Some(CadenceKind::Subtonic),
            _ => None,
        };
    }
    let deceptive = if key.minor {
        b == 8 && to.triad == Triad::Major
    } else {
        b == 9 && to.triad == Triad::Minor
    };
    (dominant && deceptive).then_some(CadenceKind::Deceptive)
}

/// How each section ends: by its last two chords, or else by its last chord and the first
/// of the section that follows, or else on the dominant.
fn cadences(input: &Input) -> Vec<Cadence> {
    let sections = sections_of(input);
    let parsed = |start_s: f64, end_s: f64| -> Vec<(f64, ChordKind)> {
        chords_in(input, start_s, end_s)
            .into_iter()
            .filter_map(|(_, c)| Some((c.end_s, ChordKind::parse(&c.label)?)))
            .collect()
    };
    let mut out = Vec::new();
    for (n, (name, start_s, end_s)) in sections.iter().enumerate() {
        let chords = parsed(*start_s, *end_s);
        let Some((time_s, last)) = chords.last() else {
            continue;
        };
        let Some(key) = input.keys.at(*time_s - 1e-3) else {
            continue;
        };
        let roman = |kind: &ChordKind| numeral(interval(kind.root, key.tonic), kind);
        let before = chords.len().checked_sub(2).map(|i| &chords[i].1);
        // The first chord of the section that follows without a gap.
        let after = sections
            .get(n + 1)
            .filter(|next| next.1 - end_s < 1.0)
            .and_then(|next| parsed(next.1, next.2).into_iter().next())
            .map(|(_, kind)| kind)
            .filter(|kind| kind != last);
        let pair = |a: &ChordKind, b: &ChordKind| format!("{}–{}", roman(a), roman(b));
        let within = before.and_then(|b| Some((closing(b, last, key)?, pair(b, last), false)));
        let across = || {
            let a = after.as_ref()?;
            Some((closing(last, a, key)?, pair(last, a), true))
        };
        let half = || {
            (interval(last.root, key.tonic) == 7 && last.triad == Triad::Major).then(|| {
                let numerals = before.map_or_else(|| roman(last), |b| pair(b, last));
                (CadenceKind::Half, numerals, false)
            })
        };
        let found = within.or_else(across).or_else(half);
        if let Some((kind, numerals, into_next)) = found {
            out.push(Cadence {
                section: name.clone(),
                kind,
                numerals,
                into_next,
                time_s: *time_s,
            });
        }
    }
    out
}

// ---- key changes -----------------------------------------------------------------------------

fn modulations(input: &Input) -> Vec<Modulation> {
    let keys = input.keys.sequence();
    keys.windows(2)
        .map(|pair| {
            let ((_, from, from_name), (time_s, to, to_name)) = (pair[0], pair[1]);
            Modulation {
                time_s,
                from: transpose_key(from_name, input.semitones),
                to: transpose_key(to_name, input.semitones),
                how: relation(from, to),
            }
        })
        .collect()
}

/// How the key `to` lies to the key `from`.
fn relation(from: Key, to: Key) -> String {
    let up = interval(to.tonic, from.tonic);
    let mode = if to.minor { "minor" } else { "major" };
    if from.minor != to.minor {
        if up == 0 {
            return format!("to the parallel {mode}");
        }
        if up == if to.minor { 9 } else { 3 } {
            return format!("to the relative {mode}");
        }
    }
    let step = match up {
        1 => "up a semitone".to_string(),
        2 => "up a whole tone".to_string(),
        5 => "up a fourth, to the key of the subdominant".to_string(),
        7 => "up a fifth, to the key of the dominant".to_string(),
        10 => "down a whole tone".to_string(),
        11 => "down a semitone".to_string(),
        n if n <= 6 => format!("up {n} semitones"),
        n => format!("down {} semitones", 12 - n),
    };
    if from.minor != to.minor {
        format!("{step} and to {mode}")
    } else {
        step
    }
}

// ---- the scale of the melody -----------------------------------------------------------------

/// The scales a melody is tried against: name, notes as semitones above the tonic.
const SCALES: &[(&str, &[i32])] = &[
    ("major pentatonic", &[0, 2, 4, 7, 9]),
    ("minor pentatonic", &[0, 3, 5, 7, 10]),
    ("blues scale", &[0, 3, 5, 6, 7, 10]),
    ("major scale", &MAJOR_SCALE),
    ("natural minor scale", &MINOR_SCALE),
    ("Dorian mode", &[0, 2, 3, 5, 7, 9, 10]),
    ("Mixolydian mode", &[0, 2, 4, 5, 7, 9, 10]),
    ("Lydian mode", &[0, 2, 4, 6, 7, 9, 11]),
    ("Phrygian mode", &[0, 1, 3, 5, 7, 8, 10]),
    ("harmonic minor scale", &[0, 2, 3, 5, 7, 8, 11]),
];

/// Fewer notes than this say nothing about a scale.
const MIN_MELODY_NOTES: usize = 16;
/// A note counts as used if the melody spends this share of its time on it.
const USED_SHARE: f64 = 0.03;
/// A scale fits if this share of the time is spent on its notes.
const SCALE_SHARE: f64 = 0.95;
/// A scale of seven notes is still named, as the nearest, from this share on.
const NEAREST_SHARE: f64 = 0.85;

/// The scale with the fewest notes that holds nearly all of the melody, counted from the
/// tonic of the key at each note. `None` without a key, for a melody of few notes, and for
/// one that keeps to no scale.
fn melody_scale(input: &Input) -> Option<MelodyScale> {
    let mut time = [0f64; 12];
    let mut notes = 0;
    for note in input.melody {
        let Some(key) = input.keys.at(note.start_s) else {
            continue;
        };
        // A held note should not count for more than a phrase of short ones.
        let length = (note.end_s - note.start_s).clamp(0.0, 2.0);
        time[interval(note.pitch as i32, key.tonic) as usize] += length;
        notes += 1;
    }
    let total: f64 = time.iter().sum();
    let used = time.iter().filter(|t| **t >= total * USED_SHARE).count();
    if notes < MIN_MELODY_NOTES || total <= 0.0 || used < 4 {
        return None;
    }
    let (key, _) = input
        .keys
        .entry_at(input.melody.first()?.start_s)
        .or(input.keys.entry_at(0.0))?;
    let share = |scale: &[i32]| scale.iter().map(|n| time[*n as usize]).sum::<f64>() / total;
    // The scale of the key itself wins a tie.
    let own = if key.minor {
        "natural minor scale"
    } else {
        "major scale"
    };
    let best = SCALES
        .iter()
        .map(|(name, scale)| (*name, scale.len(), share(scale)))
        .filter(|(_, len, share)| *share >= SCALE_SHARE || (*len == 7 && *share >= NEAREST_SHARE))
        .min_by(|a, b| {
            let fits = |s: f64| s < SCALE_SHARE;
            fits(a.2)
                .cmp(&fits(b.2))
                .then(a.1.cmp(&b.1))
                .then(((b.2 * 100.0).round() as i64).cmp(&((a.2 * 100.0).round() as i64)))
                .then((a.0 != own).cmp(&(b.0 != own)))
        })?;
    let sounding = key.transposed(input.semitones).name();
    let tonic = sounding.split(' ').next().unwrap_or_default();
    Some(MelodyScale {
        name: format!("{tonic} {}", best.0),
        share: best.2,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A song of one chord per bar of two seconds, in sections of `(name, bars)`.
    struct Song {
        chords: Vec<Chord>,
        keys: Keys,
        sections: Vec<Section>,
        bars: Vec<f64>,
        melody: Vec<MelodyNote>,
        semitones: i32,
    }

    fn song(key: Option<&str>, chords: &[&str]) -> Song {
        Song {
            chords: chords
                .iter()
                .enumerate()
                .map(|(i, label)| Chord {
                    id: i as i64,
                    start_s: i as f64 * 2.0,
                    end_s: (i + 1) as f64 * 2.0,
                    label: label.to_string(),
                })
                .collect(),
            keys: Keys::new(key, &[]),
            sections: Vec::new(),
            bars: (0..=chords.len()).map(|i| i as f64 * 2.0).collect(),
            melody: Vec::new(),
            semitones: 0,
        }
    }

    impl Song {
        fn sections(mut self, sections: &[(&str, usize)]) -> Song {
            let mut bar = 0;
            for (i, (name, bars)) in sections.iter().enumerate() {
                self.sections.push(Section {
                    id: 1000 + i as i64,
                    track_id: 0,
                    name: name.to_string(),
                    start_s: bar as f64 * 2.0,
                    end_s: (bar + bars) as f64 * 2.0,
                    color: 0,
                });
                bar += bars;
            }
            self
        }

        fn key_change(mut self, bar: usize, key: &str) -> Song {
            let song = self.keys.song.as_ref().map(|(_, name)| name.clone());
            let mut changes: Vec<KeyChange> = self
                .keys
                .changes
                .iter()
                .map(|(t, _, name)| KeyChange {
                    start_s: *t,
                    key: name.clone(),
                })
                .collect();
            changes.push(KeyChange {
                start_s: bar as f64 * 2.0,
                key: key.to_string(),
            });
            self.keys = Keys::new(song.as_deref(), &changes);
            self
        }

        /// A melody of quarter-second notes on these pitches, over and over.
        fn melody(mut self, pitches: &[u8], notes: usize) -> Song {
            self.melody = (0..notes)
                .map(|i| MelodyNote {
                    start_s: i as f64 * 0.25,
                    end_s: (i + 1) as f64 * 0.25,
                    pitch: pitches[i % pitches.len()],
                })
                .collect();
            self
        }

        fn at_pitch(mut self, semitones: i32) -> Song {
            self.semitones = semitones;
            self
        }

        fn read(&self) -> Reading {
            read(&Input {
                chords: &self.chords,
                keys: &self.keys,
                sections: &self.sections,
                bars: &self.bars,
                melody: &self.melody,
                semitones: self.semitones,
            })
        }
    }

    fn numerals(reading: &Reading) -> Vec<&str> {
        reading.chords.iter().map(|c| c.numeral.as_str()).collect()
    }

    /// The progressions found, as `(label, first chord, last chord, times)`.
    fn found(reading: &Reading) -> Vec<(&str, usize, usize, usize)> {
        reading
            .progressions
            .iter()
            .map(|p| (p.label.as_str(), p.first, p.last, p.times))
            .collect()
    }

    /// Chord names moved up by `semitones`, as in C major.
    fn moved(chords: &[&str], semitones: i32) -> Vec<String> {
        chords
            .iter()
            .map(|c| transpose_chord(c, semitones, None))
            .collect()
    }

    #[test]
    fn chord_labels_are_read() {
        let kind = |label: &str| {
            let k = ChordKind::parse(label).unwrap();
            (k.root, k.triad, k.seventh)
        };
        assert_eq!(kind("C"), (0, Triad::Major, None));
        assert_eq!(kind("F#m"), (6, Triad::Minor, None));
        assert_eq!(kind("Bbmin"), (10, Triad::Minor, None));
        assert_eq!(kind("G7"), (7, Triad::Major, Some(Seventh::Minor)));
        assert_eq!(kind("G9"), (7, Triad::Major, Some(Seventh::Minor)));
        assert_eq!(kind("Cmaj7"), (0, Triad::Major, Some(Seventh::Major)));
        assert_eq!(kind("CM7"), (0, Triad::Major, Some(Seventh::Major)));
        assert_eq!(kind("Am7"), (9, Triad::Minor, Some(Seventh::Minor)));
        assert_eq!(kind("Am7/G"), (9, Triad::Minor, Some(Seventh::Minor)));
        assert_eq!(kind("Bdim"), (11, Triad::Diminished, None));
        assert_eq!(
            kind("Bdim7"),
            (11, Triad::Diminished, Some(Seventh::Diminished))
        );
        assert_eq!(kind("Bm7b5"), (11, Triad::Diminished, Some(Seventh::Minor)));
        assert_eq!(kind("Caug"), (0, Triad::Augmented, None));
        assert_eq!(kind("Dsus4"), (2, Triad::Suspended, None));
        assert_eq!(kind("G7sus4"), (7, Triad::Suspended, Some(Seventh::Minor)));
        assert_eq!(kind("E5"), (4, Triad::Power, None));
        assert_eq!(kind("C6/9"), (0, Triad::Major, None));
        assert_eq!(kind("C/E"), (0, Triad::Major, None));
        for label in ["N.C.", "?", "", "Bridge", "Coda"] {
            assert_eq!(ChordKind::parse(label), None, "{label}");
        }
    }

    #[test]
    fn chords_get_the_numerals_of_a_major_key() {
        let reading = song(
            Some("C major"),
            &[
                "C", "Dm", "Em", "F", "G", "Am", "Bdim", "G7", "Cmaj7", "Am7", "Bm7b5", "Gsus4",
                "N.C.",
            ],
        )
        .read();
        assert_eq!(
            numerals(&reading),
            [
                "I", "ii", "iii", "IV", "V", "vi", "vii°", "V7", "Imaj7", "vi7", "viiø7", "Vsus4",
                ""
            ]
        );
        assert!(reading.outside.is_empty(), "{:?}", reading.outside);
        // The same chords in every key have the same numerals.
        for up in 1..12 {
            let chords = moved(&["C", "Dm", "Em", "F", "G", "Am"], up);
            let chords: Vec<&str> = chords.iter().map(String::as_str).collect();
            let key = Key {
                tonic: up,
                minor: false,
            }
            .name();
            let reading = song(Some(&key), &chords).read();
            assert_eq!(
                numerals(&reading),
                ["I", "ii", "iii", "IV", "V", "vi"],
                "{key}"
            );
        }
    }

    #[test]
    fn chords_get_the_numerals_of_a_minor_key() {
        let reading = song(
            Some("A minor"),
            &["Am", "Bdim", "C", "Dm", "Em", "F", "G", "E", "G#dim"],
        )
        .read();
        assert_eq!(
            numerals(&reading),
            ["i", "ii°", "bIII", "iv", "v", "bVI", "bVII", "V", "vii°"]
        );
        assert!(reading.outside.is_empty(), "{:?}", reading.outside);
    }

    #[test]
    fn without_a_key_there_are_no_numerals_but_progressions() {
        let reading = song(None, &["C", "G", "Am", "F"]).read();
        assert_eq!(numerals(&reading), ["", "", "", ""]);
        assert!(reading.sections.is_empty());
        assert!(reading.cadences.is_empty());
        assert_eq!(found(&reading), [("I–V–vi–IV in C major", 0, 3, 1)]);
    }

    #[test]
    fn one_five_six_four_is_found_in_every_key() {
        for up in 0..12 {
            let chords = moved(&["C", "G", "Am", "F", "C", "G", "Am", "F"], up);
            let chords: Vec<&str> = chords.iter().map(String::as_str).collect();
            let key = Key {
                tonic: up,
                minor: false,
            };
            let reading = song(Some(&key.name()), &chords).read();
            assert_eq!(found(&reading), [("I–V–vi–IV", 0, 7, 2)], "{}", key.name());
            assert_eq!(reading.progressions[0].key, Some(key));
        }
    }

    #[test]
    fn a_loop_is_found_from_any_of_its_chords() {
        let order = ["C", "G", "Am", "F"];
        for rotation in 0..4 {
            let chords: Vec<&str> = (0..9).map(|i| order[(rotation + i) % 4]).collect();
            let reading = song(Some("C major"), &chords).read();
            assert_eq!(found(&reading), [("I–V–vi–IV", 0, 8, 2)], "from {rotation}");
            assert_eq!(reading.progressions[0].rotation, rotation);
        }
        // From the minor chord, in the minor key: named for the major key it is known in.
        let reading = song(Some("A minor"), &["Am", "F", "C", "G", "Am", "F", "C", "G"]).read();
        assert_eq!(numerals(&reading)[..4], ["i", "bVI", "bIII", "bVII"]);
        assert_eq!(found(&reading), [("I–V–vi–IV in C major", 0, 7, 2)]);
        assert_eq!(
            reading.progressions[0].detail,
            "Am – F – C – G (vi–IV–I–V), the loop started on its vi"
        );
    }

    #[test]
    fn chords_cut_into_beats_are_one_chord() {
        let reading = song(
            Some("G major"),
            &["G", "G", "D", "Em", "Em", "Em", "C", "C"],
        )
        .read();
        assert_eq!(found(&reading), [("I–V–vi–IV", 0, 7, 1)]);
        assert_eq!(
            (
                reading.progressions[0].start_s,
                reading.progressions[0].end_s
            ),
            (0.0, 16.0)
        );
    }

    #[test]
    fn the_fifties_progression_and_the_canon() {
        let reading = song(Some("G major"), &["G", "Em", "C", "D", "G", "Em", "C", "D"]).read();
        assert_eq!(found(&reading), [("I–vi–IV–V", 0, 7, 2)]);
        assert!(
            reading.progressions[0]
                .detail
                .ends_with("(the 50s progression)")
        );

        let reading = song(
            Some("D major"),
            &["D", "A", "Bm", "F#m", "G", "D", "G", "A", "D"],
        )
        .read();
        assert_eq!(found(&reading), [("Pachelbel's Canon", 0, 7, 1)]);
    }

    #[test]
    fn two_five_one_in_major_and_minor() {
        let reading = song(Some("C major"), &["C", "Dm7", "G7", "Cmaj7", "Am"]).read();
        assert_eq!(found(&reading), [("ii–V–I", 1, 3, 1)]);
        assert_eq!(numerals(&reading), ["I", "ii7", "V7", "Imaj7", "vi"]);

        let reading = song(Some("A minor"), &["Am", "Bm7b5", "E7", "Am"]).read();
        assert_eq!(found(&reading), [("ii–V–i", 1, 3, 1)]);
        let reading = song(Some("A minor"), &["F", "Bm", "E", "Am"]).read();
        assert_eq!(found(&reading), [("ii–V–i", 1, 3, 1)]);

        // To another chord than the tonic: named with its key.
        let reading = song(Some("C major"), &["C", "Gm", "C7", "F", "G"]).read();
        assert_eq!(found(&reading), [("ii–V–I in F major", 1, 3, 1)]);
        for up in [2, 5, 10] {
            let chords = moved(&["F", "Dm", "G", "C"], up);
            let chords: Vec<&str> = chords.iter().map(String::as_str).collect();
            let key = Key {
                tonic: up,
                minor: false,
            };
            let reading = song(Some(&key.name()), &chords).read();
            assert_eq!(found(&reading), [("ii–V–I", 1, 3, 1)], "{}", key.name());
        }
    }

    #[test]
    fn the_andalusian_cadence() {
        let reading = song(
            Some("A minor"),
            &["Am", "G", "F", "E", "Am", "G", "F", "E", "Am"],
        )
        .read();
        assert_eq!(found(&reading), [("Andalusian cadence", 0, 7, 2)]);
        assert_eq!(
            reading.progressions[0].detail,
            "Am – G – F – E (i–bVII–bVI–V)"
        );
        let reading = song(Some("E minor"), &["Em", "D", "C", "B7"]).read();
        assert_eq!(found(&reading), [("Andalusian cadence", 0, 3, 1)]);
        // With a minor chord at the end it is not one.
        let reading = song(Some("A minor"), &["Am", "G", "F", "Em"]).read();
        assert_eq!(found(&reading), []);
    }

    #[test]
    fn the_circle_of_fifths() {
        // Through the key of C major, with the diminished fifth from F to B.
        let reading = song(
            Some("A minor"),
            &["Am", "Dm", "G", "C", "F", "Bdim", "E", "Am"],
        )
        .read();
        assert_eq!(found(&reading), [("Circle of fifths", 0, 7, 1)]);
        assert_eq!(
            reading.progressions[0].detail,
            "Am – Dm – G – C – F – Bdim – E – Am, each chord a fifth below the one before"
        );
        // Dominants in a row; the ii–V–I at its end is part of it.
        let reading = song(Some("C major"), &["C", "E7", "A7", "Dm", "G7", "C"]).read();
        assert_eq!(found(&reading), [("Circle of fifths", 1, 5, 1)]);
        // Three chords are a ii–V–I, not a circle.
        let reading = song(Some("C major"), &["F", "Dm", "G", "C", "Am"]).read();
        assert_eq!(found(&reading), [("ii–V–I", 1, 3, 1)]);
    }

    #[test]
    fn the_twelve_bar_blues() {
        let blues = ["A", "A", "A", "A", "D", "D", "A", "A", "E", "D", "A", "A"];
        let twice: Vec<&str> = blues.iter().chain(&blues).copied().collect();
        let reading = song(Some("A major"), &twice).read();
        assert_eq!(found(&reading), [("12-bar blues in A major", 0, 23, 2)]);

        // With sevenths, the quick change, a turnaround, and after an intro.
        let reading = song(
            Some("E major"),
            &[
                "B7", "E7", "A7", "E7", "E7", "A7", "A7", "E7", "E7", "B7", "A7", "E7", "B7", "E",
            ],
        )
        .read();
        assert_eq!(found(&reading), [("12-bar blues in E major", 1, 12, 1)]);

        // A minor blues.
        let reading = song(
            Some("A minor"),
            &[
                "Am", "Am", "Am", "Am", "Dm", "Dm", "Am", "Am", "F", "E", "Am", "Am",
            ],
        )
        .read();
        assert_eq!(found(&reading), [("12-bar blues in A minor", 0, 11, 1)]);

        // Chords of half a bar: the same chords twice as fast are no blues.
        let mut fast = song(Some("A major"), &blues);
        fast.bars = (0..=6).map(|i| i as f64 * 4.0).collect();
        assert_eq!(found(&fast.read()), []);
        // Eleven bars are none either.
        assert_eq!(found(&song(Some("A major"), &blues[..11]).read()), []);
    }

    #[test]
    fn chords_that_follow_no_pattern_are_left_alone() {
        let reading = song(
            Some("C major"),
            &["C", "Em", "F", "Dm", "Am", "Em", "F", "C"],
        )
        .read();
        assert_eq!(found(&reading), []);
        assert!(reading.outside.is_empty());
        // A pattern does not go on across something that is no chord.
        let reading = song(Some("C major"), &["C", "G", "N.C.", "Am", "F"]).read();
        assert_eq!(found(&reading), []);
        // Nothing at all.
        let reading = song(Some("C major"), &[]).read();
        assert_eq!(reading, Reading::default());
        assert!(reading.summary().is_empty());
    }

    #[test]
    fn chords_from_outside_the_key() {
        let reading = song(
            Some("C major"),
            &[
                "C", "Bb", "F", "Fm", "C", "D", "G", "E7", "Am", "Db", "C", "F#", "C", "Bb", "C",
            ],
        )
        .read();
        let roles: Vec<Role> = reading.chords.iter().map(|c| c.role.unwrap()).collect();
        use Role::*;
        assert_eq!(
            roles,
            [
                Diatonic,
                Borrowed,
                Diatonic,
                Borrowed,
                Diatonic,
                SecondaryDominant,
                Diatonic,
                SecondaryDominant,
                Diatonic,
                Neapolitan,
                Diatonic,
                Chromatic,
                Diatonic,
                Borrowed,
                Diatonic
            ]
        );
        assert_eq!(
            numerals(&reading),
            [
                "I", "bVII", "IV", "iv", "I", "V/V", "V", "V7/vi", "vi", "bII", "I", "#IV", "I",
                "bVII", "I"
            ]
        );
        assert_eq!(
            reading.outside,
            [
                ("Bb (bVII), borrowed from C minor".to_string(), 2),
                ("Fm (iv), borrowed from C minor".to_string(), 1),
                (
                    "D (V/V), the dominant of the chord that follows (II in the key)".to_string(),
                    1
                ),
                (
                    "E7 (V7/vi), the dominant of the chord that follows (III7 in the key)"
                        .to_string(),
                    1
                ),
                (
                    "Db (bII), the Neapolitan chord, a major chord a semitone above the tonic"
                        .to_string(),
                    1
                ),
                ("F# (#IV), outside C major".to_string(), 1),
            ]
        );
        // A major chord on the second step that does not go to V is not its dominant.
        let reading = song(Some("C major"), &["C", "D", "F", "C"]).read();
        assert_eq!(numerals(&reading), ["I", "II", "IV", "I"]);
        assert_eq!(reading.chords[1].role, Some(Chromatic));
        // The tonic with a seventh before IV is the dominant of IV.
        let reading = song(Some("C major"), &["C", "C7", "F", "G"]).read();
        assert_eq!(numerals(&reading), ["I", "V7/IV", "IV", "V"]);
    }

    #[test]
    fn borrowed_chords_in_a_minor_key() {
        // The major IV (the Dorian colour) and the major tonic at the end.
        let reading = song(Some("A minor"), &["Am", "D", "Am", "E", "A"]).read();
        assert_eq!(numerals(&reading), ["i", "IV", "i", "V", "I"]);
        assert_eq!(
            reading.outside,
            [
                ("D (IV), borrowed from A major".to_string(), 1),
                ("A (I), borrowed from A major".to_string(), 1),
            ]
        );
    }

    #[test]
    fn sections_are_read_as_numerals() {
        let reading = song(
            Some("D minor"),
            &[
                "Dm", "Bb", "F", "C", "Dm", "Bb", "F", "C", // Verse 1
                "F", "C", "Dm", "Bb", "F", "C", // Chorus
                "Dm", "Bb", "F", "C", "Dm", "Bb", "F", "C", // Verse 2
                "Gm", "A", // Bridge
            ],
        )
        .sections(&[("Verse 1", 8), ("Chorus", 6), ("Verse 2", 8), ("Bridge", 2)])
        .read();
        assert_eq!(
            reading.sections,
            [
                SectionReading {
                    names: vec!["Verse 1".into(), "Verse 2".into()],
                    numerals: "i – bVI – bIII – bVII, 2 times".into(),
                },
                SectionReading {
                    names: vec!["Chorus".into()],
                    numerals: "bIII – bVII – i – bVI – bIII – bVII".into(),
                },
                SectionReading {
                    names: vec!["Bridge".into()],
                    numerals: "iv – V".into(),
                },
            ]
        );
        assert_eq!(
            repeated(&["I", "IV", "I", "IV", "I"]),
            "I – IV, 2 times, then I"
        );
        assert_eq!(repeated(&["I", "I", "I"]), "I, 3 times");
        assert_eq!(repeated(&["I", "IV", "V"]), "I – IV – V");
    }

    #[test]
    fn cadences_at_the_ends_of_sections() {
        let reading = song(
            Some("C major"),
            &[
                "C", "F", "G", "C", // A: V–I
                "Am", "F", "C", "G", // B: ends on V, the next starts on vi
                "Am", "Dm", "F", "C", // C: IV–I
                "C", "F", "Dm", "G", // D: ends on V, the next starts on I
                "C", "Am", "F", "Bb", // E: bVII, then I
                "C", "Em", "Am", "Em", // F: nothing
            ],
        )
        .sections(&[("A", 4), ("B", 4), ("C", 4), ("D", 4), ("E", 4), ("F", 4)])
        .read();
        let cadences: Vec<(&str, CadenceKind, &str, bool)> = reading
            .cadences
            .iter()
            .map(|c| (c.section.as_str(), c.kind, c.numerals.as_str(), c.into_next))
            .collect();
        use CadenceKind::*;
        assert_eq!(
            cadences,
            [
                ("A", Authentic, "V–I", false),
                ("B", Deceptive, "V–vi", true),
                ("C", Plagal, "IV–I", false),
                ("D", Authentic, "V–I", true),
                ("E", Subtonic, "bVII–I", true),
            ]
        );
        assert_eq!(reading.cadences[0].time_s, 8.0);

        // A minor key; a song without sections ends as a whole.
        let reading = song(Some("A minor"), &["Am", "Dm", "E", "Am"]).read();
        assert_eq!(reading.cadences.len(), 1);
        assert_eq!(
            (
                reading.cadences[0].kind,
                reading.cadences[0].numerals.as_str()
            ),
            (Authentic, "V–i")
        );
        let reading = song(Some("A minor"), &["Am", "F", "Dm", "E"]).read();
        assert_eq!(
            (
                reading.cadences[0].kind,
                reading.cadences[0].numerals.as_str()
            ),
            (Half, "iv–V")
        );
        let reading = song(Some("A minor"), &["Am", "E", "F"]).read();
        assert_eq!(
            (
                reading.cadences[0].kind,
                reading.cadences[0].numerals.as_str()
            ),
            (Deceptive, "V–bVI")
        );
        // The minor chord on the fifth is no dominant.
        let reading = song(Some("A minor"), &["Am", "Em", "Am"]).read();
        assert!(reading.cadences.is_empty());
    }

    #[test]
    fn key_changes_are_described_and_numerals_follow_them() {
        let reading = song(Some("C major"), &["C", "F", "G", "C", "D", "G", "A", "D"])
            .key_change(4, "D major")
            .read();
        assert_eq!(
            numerals(&reading),
            ["I", "IV", "V", "I", "I", "IV", "V", "I"]
        );
        assert_eq!(
            reading.modulations,
            [Modulation {
                time_s: 8.0,
                from: "C major".into(),
                to: "D major".into(),
                how: "up a whole tone".into(),
            }]
        );
        let key = |name: &str| Key::parse(name).unwrap();
        let how = |from: &str, to: &str| relation(key(from), key(to));
        assert_eq!(how("C major", "A minor"), "to the relative minor");
        assert_eq!(how("A minor", "C major"), "to the relative major");
        assert_eq!(how("C major", "C minor"), "to the parallel minor");
        assert_eq!(how("A minor", "A major"), "to the parallel major");
        assert_eq!(
            how("C major", "G major"),
            "up a fifth, to the key of the dominant"
        );
        assert_eq!(
            how("C major", "F major"),
            "up a fourth, to the key of the subdominant"
        );
        assert_eq!(how("C major", "Db major"), "up a semitone");
        assert_eq!(how("E major", "Eb major"), "down a semitone");
        assert_eq!(how("A minor", "F# minor"), "down 3 semitones");
        assert_eq!(how("C major", "E minor"), "up 4 semitones and to minor");
        // A key change at the start, or to the key the song is in, is none.
        let reading = song(Some("C major"), &["C", "F"])
            .key_change(0, "C major")
            .read();
        assert!(reading.modulations.is_empty());
    }

    #[test]
    fn the_scale_of_a_melody() {
        let scale = |key: &str, pitches: &[u8]| {
            song(Some(key), &["C"])
                .melody(pitches, 64)
                .read()
                .melody
                .map(|m| m.name)
        };
        // A C D E G in A minor.
        assert_eq!(
            scale("A minor", &[57, 60, 62, 64, 67]).as_deref(),
            Some("A minor pentatonic")
        );
        // The same notes in C major.
        assert_eq!(
            scale("C major", &[57, 60, 62, 64, 67]).as_deref(),
            Some("C major pentatonic")
        );
        assert_eq!(
            scale("C major", &[60, 62, 64, 65, 67, 69, 71]).as_deref(),
            Some("C major scale")
        );
        assert_eq!(
            scale("D minor", &[62, 64, 65, 67, 69, 70, 72]).as_deref(),
            Some("D natural minor scale")
        );
        // D minor with a B natural.
        assert_eq!(
            scale("D minor", &[62, 64, 65, 67, 69, 71, 72]).as_deref(),
            Some("D Dorian mode")
        );
        // G major with an F natural.
        assert_eq!(
            scale("G major", &[67, 69, 71, 72, 74, 76, 77]).as_deref(),
            Some("G Mixolydian mode")
        );
        assert_eq!(
            scale("A minor", &[57, 59, 60, 62, 64, 65, 68]).as_deref(),
            Some("A harmonic minor scale")
        );
        assert_eq!(
            scale("A minor", &[57, 60, 62, 63, 64, 67]).as_deref(),
            Some("A blues scale")
        );
        // All twelve notes, three notes, a few notes, no key.
        assert_eq!(
            scale("C major", &[60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71]),
            None
        );
        assert_eq!(scale("C major", &[60, 64, 67]), None);
        assert_eq!(
            song(Some("C major"), &["C"])
                .melody(&[60, 62, 64, 65, 67], 10)
                .read()
                .melody,
            None
        );
        assert_eq!(
            song(None, &["C"])
                .melody(&[60, 62, 64, 65, 67], 64)
                .read()
                .melody,
            None
        );

        // A rare wrong note does not change the scale, and the share says so.
        let mut pitches = vec![57, 60, 62, 64, 67].repeat(8);
        pitches.push(58);
        let found = song(Some("A minor"), &["C"])
            .melody(&pitches, 41)
            .read()
            .melody
            .unwrap();
        assert_eq!(found.name, "A minor pentatonic");
        assert!(found.share > 0.97 && found.share < 0.98, "{}", found.share);
    }

    #[test]
    fn names_follow_the_pitch_the_song_is_played_at() {
        let dm = song(
            Some("D minor"),
            &["Dm", "Bb", "F", "C", "Dm", "Bb", "F", "C", "G", "Dm"],
        )
        .key_change(8, "A minor")
        .melody(&[62, 65, 67, 69, 72], 32);
        let at_two = dm.at_pitch(2).read();
        // Numerals stay, names move: E minor, G major.
        assert_eq!(numerals(&at_two)[..4], ["i", "bVI", "bIII", "bVII"]);
        assert_eq!(found(&at_two), [("I–V–vi–IV in G major", 0, 7, 2)]);
        assert_eq!(
            at_two.progressions[0].detail,
            "Em – C – G – D (vi–IV–I–V), the loop started on its vi"
        );
        assert_eq!(at_two.melody.as_ref().unwrap().name, "E minor pentatonic");
        assert_eq!(
            (
                at_two.modulations[0].from.as_str(),
                at_two.modulations[0].to.as_str()
            ),
            ("E minor", "B minor")
        );
        // The G in A minor is bVII there.
        assert_eq!(numerals(&at_two)[8..], ["bVII", "iv"]);

        let reading = song(Some("C major"), &["C", "Bb", "C"]).at_pitch(-1).read();
        assert_eq!(
            reading.outside,
            [("A (bVII), borrowed from B minor".to_string(), 1)]
        );
    }

    #[test]
    fn the_summary_lists_what_was_found() {
        let reading = song(
            Some("D minor"),
            &[
                "Dm", "Bb", "F", "C", "Dm", "Bb", "F", "C", "Gm", "A", "Dm", "G",
            ],
        )
        .sections(&[("Verse", 8), ("Outro", 4)])
        .melody(&[62, 65, 67, 69, 72], 32)
        .read();
        assert_eq!(
            reading.summary(),
            [
                (
                    "Chords as Roman numerals",
                    vec![
                        "Verse: i – bVI – bIII – bVII, 2 times".to_string(),
                        "Outro: iv – V – i – IV".to_string(),
                    ]
                ),
                (
                    "Progressions known by name",
                    vec![
                        "I–V–vi–IV in F major: Dm – Bb – F – C (vi–IV–I–V), the loop started on \
                         its vi. At 0:00 (2 times in a row)"
                            .to_string()
                    ]
                ),
                (
                    "Chords from outside the key",
                    vec!["G (IV), borrowed from D major; once".to_string()]
                ),
                (
                    "Scale of the melody",
                    vec!["D minor pentatonic (100 % of the time of the sung notes)".to_string()]
                ),
            ]
        );
        // Cadences, grouped by what they are.
        let reading = song(
            Some("C major"),
            &["F", "G", "C", "C", "F", "G", "C", "C", "F", "G", "C", "C"],
        )
        .sections(&[("Verse", 4), ("Chorus", 4), ("Verse", 4)])
        .read();
        let summary = reading.summary();
        let cadences = summary.iter().find(|(h, _)| *h == "Cadences").unwrap();
        assert_eq!(
            cadences.1,
            ["Authentic cadence (V–I) at the end of Verse (2 times), Chorus"]
        );
    }
}
