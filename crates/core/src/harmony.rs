//! Chord names and keys moved by semitones, for showing what sounds when a song is played
//! at another pitch.
//!
//! A note has two names (C♯ and D♭); which one is written depends on the key. Notes are
//! placed on the line of fifths (… A♭ E♭ B♭ F C G D A E B F♯ C♯ …, C = 0): a key reaches
//! four fifths down and seven up from the tonic of its major (for a minor key, its relative
//! major), which gives the seven notes of the scale and the usual names of the five
//! others (in C: C♯, E♭, F♯, A♭, B♭). Names with double accidentals and C♭, F♭, E♯, B♯
//! are not written: the plain name of the same note is easier to read on a chord.
//!
//! Chord labels are free text. Only what looks like a chord (a root, then nothing or the
//! start of a quality, such as `m`, `7`, `sus4`, `/E`) is moved; anything else stays as it
//! is.

/// A key: where the tonic of its major (or relative major) is on the line of fifths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    /// Pitch class of the tonic, C = 0.
    pub tonic: i32,
    pub minor: bool,
}

const LETTERS: [char; 7] = ['F', 'C', 'G', 'D', 'A', 'E', 'B'];

/// Name of the note at a place on the line of fifths (C = 0, G = 1, F = -1).
fn name_at(fifths: i32) -> String {
    let letter = LETTERS[(fifths + 1).rem_euclid(7) as usize];
    let accidentals = (fifths + 1).div_euclid(7);
    let sign = if accidentals < 0 { "b" } else { "#" };
    format!(
        "{letter}{}",
        sign.repeat(accidentals.unsigned_abs() as usize)
    )
}

/// The place on the line of fifths of a pitch class, within `low..low + 12`.
fn fifths_of(pitch_class: i32, low: i32) -> i32 {
    (pitch_class * 7 - low).rem_euclid(12) + low
}

impl Key {
    /// Reads a key as the analysis writes it: `A minor`, `Eb major`, `F# minor`.
    pub fn parse(text: &str) -> Option<Key> {
        let (note, mode) = text.trim().split_once(' ')?;
        let (tonic, rest) = parse_note(note)?;
        let minor = match mode.trim().to_lowercase().as_str() {
            "minor" => true,
            "major" => false,
            _ => return None,
        };
        rest.is_empty().then_some(Key { tonic, minor })
    }

    pub fn transposed(self, semitones: i32) -> Key {
        Key {
            tonic: (self.tonic + semitones).rem_euclid(12),
            minor: self.minor,
        }
    }

    /// The tonic of the major key with the same notes, on the line of fifths: the number
    /// of sharps (or, negative, flats) of the key. The key is the one with fewer of them
    /// (D♭ major, not C♯ major); with six either way, F♯ major and E♭ minor.
    fn fifths(self) -> i32 {
        if self.minor {
            fifths_of(self.tonic + 3, -6)
        } else {
            fifths_of(self.tonic, -5)
        }
    }

    /// `Bb minor`, `F# major`.
    pub fn name(self) -> String {
        let tonic = self.fifths() + if self.minor { 3 } else { 0 };
        format!(
            "{} {}",
            name_at(tonic),
            if self.minor { "minor" } else { "major" }
        )
    }

    /// How a note is written in this key.
    pub fn spell(self, pitch_class: i32) -> String {
        spell(pitch_class, self.fifths())
    }
}

/// How a note is written in the key with `key_fifths` sharps (negative: flats).
fn spell(pitch_class: i32, key_fifths: i32) -> String {
    let mut at = fifths_of(pitch_class, key_fifths - 4);
    // No double accidentals, and no C♭, F♭, E♯ or B♯.
    if at < -6 {
        at += 12;
    } else if at > 10 {
        at -= 12;
    }
    name_at(at)
}

/// A note name at the start of `text` (`C`, `F#`, `Bb`, `E♭`): its pitch class and the rest.
pub(crate) fn parse_note(text: &str) -> Option<(i32, &str)> {
    let mut chars = text.chars();
    let mut pitch: i32 = match chars.next()? {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };
    let mut rest = chars.as_str();
    loop {
        let mut after = rest.chars();
        match after.next() {
            Some('#' | '♯') => pitch += 1,
            Some('b' | '♭') => pitch -= 1,
            _ => break,
        }
        rest = after.as_str();
    }
    Some((pitch.rem_euclid(12), rest))
}

/// Whether what follows a root can be the quality of a chord, so that `Coda` and `Bridge`
/// are not taken for chords.
pub(crate) fn is_quality(text: &str) -> bool {
    const WORDS: [&str; 8] = ["maj", "min", "dim", "aug", "sus", "add", "m", "M"];
    match text.chars().next() {
        None => true,
        Some(c) if c.is_ascii_digit() => true,
        Some('+' | '-' | '°' | 'ø' | 'Δ' | '(' | '/') => true,
        Some(_) => WORDS.iter().any(|word| {
            text.strip_prefix(word).is_some_and(|after| {
                // `m7`, `maj7`, `m/C`, `sus4`, but not `major` or `more`.
                !after.chars().next().is_some_and(|c| c.is_alphabetic())
                    || WORDS.iter().any(|w| after.starts_with(w))
            })
        }),
    }
}

/// A chord label moved by `semitones` and written for `key` (the key that sounds, so
/// already moved; `None` writes it as in C major). A bass note after a slash moves along.
/// Labels that are not chords, and any label when `semitones` is 0, come back unchanged.
pub fn transpose_chord(label: &str, semitones: i32, key: Option<Key>) -> String {
    if semitones == 0 {
        return label.to_string();
    }
    let Some((root, rest)) = parse_note(label) else {
        return label.to_string();
    };
    if !is_quality(rest) {
        return label.to_string();
    }
    let fifths = key.map_or(0, Key::fifths);
    let note = |pitch: i32| spell((pitch + semitones).rem_euclid(12), fifths);
    let (quality, bass) = match rest.rsplit_once('/') {
        // `C/E`, but not `C6/9`.
        Some((quality, bass)) => match parse_note(bass) {
            Some((pitch, "")) => (quality, Some(pitch)),
            _ => (rest, None),
        },
        None => (rest, None),
    };
    let mut out = note(root);
    out.push_str(quality);
    if let Some(bass) = bass {
        out.push('/');
        out.push_str(&note(bass));
    }
    out
}

/// A key name (`A minor`) moved by `semitones`. Text that is not a key, and any text when
/// `semitones` is 0, comes back unchanged.
pub fn transpose_key(key: &str, semitones: i32) -> String {
    match Key::parse(key) {
        Some(parsed) if semitones != 0 => parsed.transposed(semitones).name(),
        _ => key.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> Option<Key> {
        Some(Key::parse(name).unwrap())
    }

    #[test]
    fn keys_move_and_take_the_name_with_fewer_accidentals() {
        assert_eq!(transpose_key("A minor", 2), "B minor");
        assert_eq!(transpose_key("A minor", 1), "Bb minor");
        assert_eq!(transpose_key("A minor", -1), "G# minor");
        assert_eq!(transpose_key("C major", 1), "Db major");
        assert_eq!(transpose_key("C major", 6), "F# major");
        assert_eq!(transpose_key("C major", -2), "Bb major");
        assert_eq!(transpose_key("C major", 3), "Eb major");
        assert_eq!(transpose_key("C major", -4), "Ab major");
        assert_eq!(transpose_key("D minor", 1), "Eb minor");
        assert_eq!(transpose_key("D minor", -1), "C# minor");
        assert_eq!(transpose_key("Eb major", 12), "Eb major");
        assert_eq!(transpose_key("B major", -12), "B major");
        // All twelve, as they come out of a move.
        let names = |minor: bool| -> Vec<String> {
            (0..12)
                .map(|tonic| Key { tonic, minor }.name())
                .map(|name| name.split(' ').next().unwrap().to_string())
                .collect()
        };
        assert_eq!(
            names(false),
            [
                "C", "Db", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B"
            ]
        );
        assert_eq!(
            names(true),
            [
                "C", "C#", "D", "Eb", "E", "F", "F#", "G", "G#", "A", "Bb", "B"
            ]
        );
    }

    #[test]
    fn nothing_changes_without_a_pitch_change_or_a_key() {
        // The detected key keeps its name, also one a move would write differently.
        assert_eq!(transpose_key("C# major", 0), "C# major");
        assert_eq!(transpose_key("", 3), "");
        assert_eq!(transpose_key("unknown", 3), "unknown");
        assert_eq!(transpose_chord("A#m", 0, key("F major")), "A#m");
    }

    #[test]
    fn chords_are_spelled_for_the_key_that_sounds() {
        // Dm Bb F C in D minor, two semitones up: E minor, with sharps.
        let e_minor = key("E minor");
        let moved: Vec<String> = ["Dm", "Bb", "F", "C", "A7"]
            .iter()
            .map(|c| transpose_chord(c, 2, e_minor))
            .collect();
        assert_eq!(moved, ["Em", "C", "G", "D", "B7"]);
        // One semitone up: E flat minor, with flats.
        let moved: Vec<String> = ["Dm", "Bb", "F", "C", "A7"]
            .iter()
            .map(|c| transpose_chord(c, 1, key("Eb minor")))
            .collect();
        assert_eq!(moved, ["Ebm", "B", "Gb", "Db", "Bb7"]);
        // The same note under two names.
        assert_eq!(transpose_chord("F", 1, key("D major")), "F#");
        assert_eq!(transpose_chord("F", 1, key("Db major")), "Gb");
        assert_eq!(transpose_chord("G", 1, key("E major")), "G#");
        assert_eq!(transpose_chord("G", 1, key("Eb major")), "Ab");
        assert_eq!(transpose_chord("A", 1, key("F major")), "Bb");
        assert_eq!(transpose_chord("A", 1, key("B major")), "A#");
        // Outside the scale: the usual name in that key.
        assert_eq!(transpose_chord("Bb", 2, key("G major")), "C");
        assert_eq!(transpose_chord("E", 1, key("G major")), "F");
        assert_eq!(transpose_chord("D", 1, key("G major")), "Eb");
        assert_eq!(transpose_chord("C", 1, key("A major")), "C#");
        // Without a key: as in C major.
        let moved: Vec<String> = ["C", "D", "F", "G", "A"]
            .iter()
            .map(|c| transpose_chord(c, 1, None))
            .collect();
        assert_eq!(moved, ["C#", "Eb", "F#", "Ab", "Bb"]);
        // No E sharp or C flat, even where the scale has one.
        assert_eq!(transpose_chord("Edim", 1, key("F# major")), "Fdim");
        assert_eq!(transpose_chord("Bb", 1, key("Gb major")), "B");
    }

    #[test]
    fn the_quality_and_the_bass_note_stay_with_the_chord() {
        let g = key("G major");
        assert_eq!(transpose_chord("Cmaj7", 7, g), "Gmaj7");
        assert_eq!(transpose_chord("Fsus4", 2, g), "Gsus4");
        assert_eq!(transpose_chord("C/E", 7, g), "G/B");
        assert_eq!(transpose_chord("Am7/G", -2, g), "Gm7/F");
        assert_eq!(transpose_chord("C6/9", 2, g), "D6/9");
        assert_eq!(transpose_chord("F#m7b5", 1, g), "Gm7b5");
        assert_eq!(transpose_chord("E♭", 2, key("F major")), "F");
        assert_eq!(transpose_chord("B", 1, g), "C");
        assert_eq!(transpose_chord("C", -1, g), "B");
        assert_eq!(transpose_chord("C", 12, g), "C");
        assert_eq!(transpose_chord("Gb", -12, g), "F#");
    }

    #[test]
    fn what_is_not_a_chord_is_left_alone() {
        for label in ["N.C.", "?", "", "Coda", "Bridge", "Drums", "solo"] {
            assert_eq!(transpose_chord(label, 3, None), label, "{label}");
        }
    }
}
