//! Lyrics with a time for every word: Whisper (OpenAI, MIT) on the vocal stem, run through
//! ONNX Runtime by [`crate::whisper_onnx`].
//!
//! The model is a separate, large download (`whisper` in the model list) and this step only
//! runs when asked for. Only the stretches in which the vocal stem plays are transcribed:
//! that is faster, and Whisper makes up text for long passages without a voice. Word times
//! are an estimate from the model's timestamp probabilities and can be off by a few tenths
//! of a second on sung words.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use stem_audio::{AudioBuffer, decode, resample};
use stem_core::jobs::JobHandle;
use stem_core::store::Word;
use stem_core::{Settings, Store};
use stem_separation::ModelManifest;
use stem_separation::demucs::Device;
use stem_separation::pipeline::ensure_model;

use crate::activity::active_regions;
use crate::spectral::{mono, power_envelope};
use crate::whisper_onnx::Whisper;

pub const MODEL_NAME: &str = "whisper";
/// Sample rate Whisper expects (mono).
const SAMPLE_RATE: u32 = 16000;
const ENVELOPE_HOP_S: f64 = 0.05;
/// Audio kept on either side of a sung stretch.
const PAD_S: f64 = 0.3;
/// Sung stretches closer together than this are transcribed in one go.
const JOIN_GAP_S: f64 = 2.0;
/// Pieces are filled up to about this length; Whisper works on 30 s at a time.
const PIECE_S: f64 = 25.0;
/// A pause this long starts a new line.
const LINE_GAP_S: f64 = 0.8;
const MAX_LINE_WORDS: usize = 12;
/// A comma ends a line that has at least this many words.
const COMMA_LINE_WORDS: usize = 4;
/// Pieces this much quieter than the loudest one are not transcribed: there the vocal stem
/// holds what leaked in from the other instruments, and Whisper answers that with text it
/// makes up ("Music", subtitle credits).
const QUIET_PIECE_DB: f32 = 15.0;

/// What a transcription found.
#[derive(Clone, Debug)]
pub struct LyricsReport {
    /// Language code as Whisper names it ("en", "de", …).
    pub language: String,
    pub words: usize,
    pub lines: usize,
}

/// The files of the lyrics model end like this; what stands before is the model's name.
const ENCODER_FILE: &str = ".encoder.onnx";
const DECODER_FILE: &str = ".decoder.onnx";
const TOKENS_FILE: &str = ".tokens";
/// The language is told from this many of the longest sung passages.
const LANGUAGE_PASSAGES: usize = 3;

/// The name of the installed lyrics model, like `whisper-large-v3-turbo-q4`; `None` if
/// what is installed is not a model this version can run (until December 2026 the model
/// was a file for whisper.cpp).
fn model_name(manifest: &ModelManifest) -> Option<String> {
    manifest
        .files
        .iter()
        .find_map(|f| f.file.strip_suffix(ENCODER_FILE))
        .map(str::to_string)
}

/// Loads the installed lyrics model. The device setting of the separation applies here
/// too; with "auto" the CPU takes over when the graphics card cannot be used.
pub fn load_model(models_dir: &Path, device: Device) -> Result<Whisper> {
    let manifest = ModelManifest::load(models_dir, MODEL_NAME)?;
    let name = model_name(&manifest)
        .ok_or_else(|| anyhow!("the installed lyrics model is for an older version of the app"))?;
    let file = |end: &str| models_dir.join(format!("{name}{end}"));
    let load = |gpu: bool| {
        Whisper::load(
            &file(ENCODER_FILE),
            &file(DECODER_FILE),
            &file(TOKENS_FILE),
            gpu,
        )
    };
    match device {
        Device::Cpu => load(false),
        Device::Gpu => load(true).context("the GPU cannot be used for the lyrics"),
        Device::Auto => load(true).or_else(|_| load(false)),
    }
}

pub fn is_installed(settings: &Settings) -> bool {
    ModelManifest::is_installed(&settings.models_dir(), MODEL_NAME)
}

/// The pieces of the song to transcribe, from the regions in which the vocals play:
/// regions are padded, joined across short gaps and packed into pieces of about [`PIECE_S`].
pub fn pieces(active: &[(f64, f64)], duration_s: f64) -> Vec<(f64, f64)> {
    let mut joined: Vec<(f64, f64)> = Vec::new();
    for (a, b) in active {
        let (a, b) = ((a - PAD_S).max(0.0), (b + PAD_S).min(duration_s));
        match joined.last_mut() {
            Some(last) if a - last.1 < JOIN_GAP_S => last.1 = last.1.max(b),
            _ => joined.push((a, b)),
        }
    }
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (a, b) in joined {
        match out.last_mut() {
            Some(last) if b - last.0 <= PIECE_S => last.1 = b,
            _ => out.push((a, b)),
        }
    }
    out
}

/// Level of a stretch of audio in dB.
fn level_db(samples: &[f32]) -> f32 {
    let power = samples.iter().map(|x| x * x).sum::<f32>() / samples.len().max(1) as f32;
    10.0 * power.max(1e-12).log10()
}

/// The pieces in which somebody sings: those within [`QUIET_PIECE_DB`] of the loudest.
/// `levels` are the pieces' levels in dB.
pub fn sung_pieces(pieces: &[(f64, f64)], levels: &[f32]) -> Vec<(f64, f64)> {
    let loudest = levels.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    pieces
        .iter()
        .zip(levels)
        .filter(|(_, level)| **level >= loudest - QUIET_PIECE_DB)
        .map(|(p, _)| *p)
        .collect()
}

/// A word as Whisper wrote it, without the things that are not words: empty text, sound
/// descriptions like `[Music]` or `(applause)`, and note signs.
pub fn clean_word(text: &str) -> Option<String> {
    let t = text.trim().trim_matches('♪').trim();
    if t.is_empty()
        || t.starts_with('[')
        || t.starts_with('(')
        || t.ends_with(']')
        || t.ends_with(')')
        || !t.chars().any(|c| c.is_alphanumeric())
    {
        return None;
    }
    Some(t.to_string())
}

/// Marks the first word of every line: after a pause, after the end of a sentence, after a
/// comma once the line has a few words, and when a line gets long.
pub fn mark_lines(words: &mut [Word]) {
    let mut in_line = 0;
    for i in 0..words.len() {
        let new_line = match i.checked_sub(1).map(|j| &words[j]) {
            None => true,
            Some(prev) => {
                words[i].start_s - prev.end_s >= LINE_GAP_S
                    || prev.text.ends_with(['.', '!', '?'])
                    || (prev.text.ends_with([',', ';', ':']) && in_line >= COMMA_LINE_WORDS)
                    || in_line >= MAX_LINE_WORDS
            }
        };
        words[i].line_start = new_line;
        in_line = if new_line { 1 } else { in_line + 1 };
    }
}

/// Transcribes the vocal stem of a track and stores the words. `language` is a Whisper
/// language code; `None` or `auto` lets the model decide from the first sung passage.
pub fn transcribe_track(
    store: &Store,
    settings: &Settings,
    track_id: i64,
    language: Option<&str>,
    job: &JobHandle,
) -> Result<LyricsReport> {
    let separation = store
        .separation_for_track(track_id)?
        .ok_or_else(|| anyhow!("the song has no stems; lyrics are read from the vocal stem"))?;
    let vocals = separation
        .stems
        .iter()
        .find(|s| s.name == "vocals")
        .ok_or_else(|| anyhow!("the song has no vocal stem"))?;

    job.set_message("Preparing the lyrics model");
    job.set_fraction(0.0);
    ensure_model(settings, MODEL_NAME, job)?;
    let models_dir = settings.models_dir();
    // A model from before December 2026 is a file only whisper.cpp could read. It is not
    // replaced behind the user's back: that would be a large download they did not ask for.
    let model_file =
        model_name(&ModelManifest::load(&models_dir, MODEL_NAME)?).ok_or_else(|| {
            anyhow!(
                "the installed lyrics model is for an older version of the app; remove it in the \
             settings and start the lyrics again to fetch the new one"
            )
        })?;

    job.set_message("Reading the vocals");
    let audio = decode::decode_file(&vocals.path)
        .with_context(|| format!("decoding {}", vocals.path.display()))?;
    let samples = resample::resample(
        AudioBuffer::new(audio.sample_rate, 1, mono(&audio)),
        SAMPLE_RATE,
    )
    .samples;
    drop(audio);
    let duration_s = samples.len() as f64 / SAMPLE_RATE as f64;
    let envelope = power_envelope(&samples, (SAMPLE_RATE as f64 * ENVELOPE_HOP_S) as usize);
    let pieces = pieces(&active_regions(&envelope, ENVELOPE_HOP_S), duration_s);
    let range = |(a, b): (f64, f64)| {
        let a = ((a * SAMPLE_RATE as f64) as usize).min(samples.len());
        a..((b * SAMPLE_RATE as f64) as usize).clamp(a, samples.len())
    };
    let levels: Vec<f32> = pieces
        .iter()
        .map(|p| level_db(&samples[range(*p)]))
        .collect();
    let pieces = sung_pieces(&pieces, &levels);
    if job.is_cancelled() {
        bail!("cancelled");
    }

    job.set_message("Loading the lyrics model");
    let device = Device::from_setting(&settings.separation.device);
    let mut whisper = load_model(&models_dir, device)?;
    job.check_cancelled()?;

    let mut language: Option<String> = language
        .map(|l| l.trim().to_lowercase())
        .filter(|l| !l.is_empty() && l != "auto");
    if language.is_none() && !pieces.is_empty() {
        // From the longest passages: a short one may hold no singing at all, and then the
        // model guesses.
        job.set_message("Finding the language");
        let mut longest = pieces.clone();
        longest.sort_by(|a, b| (b.1 - b.0).total_cmp(&(a.1 - a.0)));
        let passages: Vec<&[f32]> = longest
            .iter()
            .take(LANGUAGE_PASSAGES)
            .map(|p| &samples[range(*p)])
            .collect();
        language = Some(whisper.detect_language(&passages)?);
        job.check_cancelled()?;
    }
    let mut words: Vec<Word> = Vec::new();
    let total: f64 = pieces.iter().map(|(a, b)| b - a).sum::<f64>().max(1e-6);
    let mut done = 0.0;
    job.set_message("Transcribing the lyrics");
    for (start_s, end_s) in &pieces {
        let (from, share) = (done / total, (end_s - start_s) / total);
        let mut go_on = |part: f64| {
            job.set_fraction((from + share * part) as f32);
            !job.is_cancelled()
        };
        let result = whisper.transcribe(
            &samples[range((*start_s, *end_s))],
            language.as_deref(),
            &mut go_on,
        );
        // A cancelled transcription is reported as cancelled, not as its error.
        job.check_cancelled()?;
        let (code, found) = result?;
        language.get_or_insert(code);
        for w in found {
            let Some(text) = clean_word(&w.text) else {
                continue;
            };
            let start = start_s + w.start_s;
            words.push(Word {
                start_s: start,
                end_s: (start_s + w.end_s).min(*end_s).max(start + 0.05),
                text,
                line_start: false,
            });
        }
        done += end_s - start_s;
        job.set_fraction((done / total) as f32);
    }
    words.sort_by(|a, b| a.start_s.total_cmp(&b.start_s));
    mark_lines(&mut words);

    job.set_message("Saving");
    let language = language.unwrap_or_default();
    store.save_lyrics(track_id, &language, &model_file, &words)?;
    job.set_fraction(1.0);
    job.set_message("Done");
    Ok(LyricsReport {
        language,
        words: words.len(),
        lines: words.iter().filter(|w| w.line_start).count(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_follow_the_vocals() {
        // Two phrases close together, a long instrumental gap, then 40 s of singing with
        // short pauses.
        let mut active = vec![(10.0, 14.0), (15.0, 19.0)];
        active.extend((0..8).map(|k| (60.0 + 5.0 * k as f64, 64.0 + 5.0 * k as f64)));
        let got = pieces(&active, 200.0);
        assert_eq!(got[0], (9.7, 19.3));
        assert_eq!(got.len(), 2, "{got:?}"); // the singing from 60 s on is one stretch
        assert_eq!(got[1], (59.7, 99.3));
        // Separate phrases are packed together up to about 25 s.
        let active: Vec<(f64, f64)> = (0..6)
            .map(|k| (10.0 * k as f64, 10.0 * k as f64 + 4.0))
            .collect();
        let got = pieces(&active, 100.0);
        assert_eq!(got, [(0.0, 24.3), (29.7, 54.3)]);
        assert!(pieces(&[], 100.0).is_empty());
        // What only leaked into the vocal stem is far quieter than the singing.
        let all = [(0.0, 20.0), (30.0, 35.0), (40.0, 60.0)];
        assert_eq!(
            sung_pieces(&all, &[-17.0, -44.0, -25.0]),
            [(0.0, 20.0), (40.0, 60.0)]
        );
        assert!(sung_pieces(&[], &[]).is_empty());
    }

    #[test]
    fn words_and_lines() {
        assert_eq!(clean_word(" Hello,"), Some("Hello,".to_string()));
        assert_eq!(clean_word("[Music]"), None);
        assert_eq!(clean_word("(laughs)"), None);
        assert_eq!(clean_word("♪"), None);
        assert_eq!(clean_word("..."), None);
        assert_eq!(clean_word("♪ oh"), Some("oh".to_string()));

        let word = |start_s: f64, text: &str| Word {
            start_s,
            end_s: start_s + 0.3,
            text: text.into(),
            line_start: false,
        };
        let mut words = vec![
            word(1.0, "Hold"),
            word(1.4, "on"),
            word(1.8, "tight."),
            word(2.2, "Now"), // after the end of a sentence
            word(2.6, "go"),
            word(5.0, "again"), // after a pause
            word(5.4, "and"),
            word(5.8, "again"),
            word(6.2, "now,"),
            word(6.6, "then"), // after a comma, the line being four words long
            word(7.0, "once,"),
            word(7.4, "more"), // no new line after two words
        ];
        mark_lines(&mut words);
        let starts: Vec<&str> = words
            .iter()
            .filter(|w| w.line_start)
            .map(|w| w.text.as_str())
            .collect();
        assert_eq!(starts, ["Hold", "Now", "again", "then"]);
    }
}
