//! Musical key from the overall pitch-class distribution (Krumhansl-Schmuckler).

pub const NOTE_NAMES: [&str; 12] = [
    "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
];

const MAJOR: [f32; 12] = [
    6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88,
];
const MINOR: [f32; 12] = [
    6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17,
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Key {
    /// Pitch class of the tonic, C = 0.
    pub tonic: usize,
    pub minor: bool,
    /// Correlation with the key profile minus that of the runner-up; roughly 0 (toss-up) to 0.5 (clear).
    pub confidence: f32,
}

impl Key {
    pub fn name(&self) -> String {
        format!(
            "{} {}",
            NOTE_NAMES[self.tonic],
            if self.minor { "minor" } else { "major" }
        )
    }
}

fn correlation(a: &[f32; 12], b: &[f32; 12], shift: usize) -> f32 {
    let mean_a = a.iter().sum::<f32>() / 12.0;
    let mean_b = b.iter().sum::<f32>() / 12.0;
    let (mut num, mut da, mut db) = (0f32, 0f32, 0f32);
    for i in 0..12 {
        let x = a[(i + shift) % 12] - mean_a;
        let y = b[i] - mean_b;
        num += x * y;
        da += x * x;
        db += y * y;
    }
    if da <= 0.0 || db <= 0.0 {
        0.0
    } else {
        num / (da * db).sqrt()
    }
}

/// `chroma` is the pitch-class energy summed over the whole song. `None` for silence.
pub fn detect_key(chroma: &[f32; 12]) -> Option<Key> {
    if chroma.iter().sum::<f32>() <= 1e-9 {
        return None;
    }
    let mut scores: Vec<(f32, usize, bool)> = Vec::with_capacity(24);
    for tonic in 0..12 {
        scores.push((correlation(chroma, &MAJOR, tonic), tonic, false));
        scores.push((correlation(chroma, &MINOR, tonic), tonic, true));
    }
    scores.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (best, tonic, minor) = scores[0];
    Some(Key {
        tonic,
        minor,
        confidence: best - scores[1].0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scale_chroma(tonic: usize, steps: &[usize], weights: &[f32]) -> [f32; 12] {
        let mut c = [0f32; 12];
        for (s, w) in steps.iter().zip(weights) {
            c[(tonic + s) % 12] = *w;
        }
        c
    }

    #[test]
    fn major_and_minor_keys() {
        let major = [0, 2, 4, 5, 7, 9, 11];
        let minor = [0, 2, 3, 5, 7, 8, 10];
        let w = [3.0, 1.0, 2.0, 1.2, 2.5, 1.0, 0.8];
        let k = detect_key(&scale_chroma(7, &major, &w)).unwrap();
        assert_eq!(k.name(), "G major");
        let k = detect_key(&scale_chroma(9, &minor, &w)).unwrap();
        assert_eq!(k.name(), "A minor");
        assert!(detect_key(&[0.0; 12]).is_none());
    }
}
