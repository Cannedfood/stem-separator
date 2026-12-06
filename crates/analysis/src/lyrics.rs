//! Lyrics with a time for every word: Whisper (OpenAI, MIT) on the vocal stem, run by
//! whisper.cpp (MIT) through the `whisper-rs` crate.
//!
//! The model is a separate, large download (`whisper` in the model list) and this step only
//! runs when asked for. Only the stretches in which the vocal stem plays are transcribed:
//! that is faster, and Whisper makes up text for long passages without a voice. Word times
//! come from whisper.cpp's token timestamps, which are an estimate and can be off by a few
//! tenths of a second on sung words.

use anyhow::{Context, Result, anyhow, bail};
use stemsep_audio::{AudioBuffer, decode, resample};
use stemsep_core::jobs::JobHandle;
use stemsep_core::store::Word;
use stemsep_core::{Settings, Store};
use stemsep_separator::ModelManifest;
use stemsep_separator::demucs::Device;
use stemsep_separator::pipeline::ensure_model;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

use crate::activity::active_regions;
use crate::spectral::{mono, power_envelope};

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
/// Whisper needs at least a second of audio.
const MIN_PIECE_S: f64 = 1.5;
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
    let manifest = ModelManifest::load(&models_dir, MODEL_NAME)?;
    let model_path = manifest
        .file_paths(&models_dir)
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("the lyrics model has no file"))?;
    let model_file = manifest.files[0].file.clone();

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
    // whisper.cpp writes its log to the terminal unless it is routed away.
    whisper_rs::install_logging_hooks();
    // The device setting of the separation applies here too. whisper.cpp itself goes on
    // with the CPU when it finds no graphics card; with "auto", so do we when loading on
    // the card fails.
    let device = Device::from_setting(&settings.separation.device);
    let load = |gpu: bool| {
        let mut params = WhisperContextParameters::default();
        params.use_gpu(gpu);
        WhisperContext::new_with_params(&model_path, params)
    };
    let ctx = match device {
        Device::Cpu => load(false),
        Device::Gpu => load(true),
        Device::Auto => load(true).or_else(|_| load(false)),
    }
    .map_err(|e| anyhow!("loading {}: {e}", model_path.display()))?;
    let mut state = ctx
        .create_state()
        .map_err(|e| anyhow!("lyrics model: {e}"))?;
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(8) as i32;

    let mut language: Option<String> = language
        .map(|l| l.trim().to_lowercase())
        .filter(|l| !l.is_empty() && l != "auto");
    let mut words: Vec<Word> = Vec::new();
    let total: f64 = pieces.iter().map(|(a, b)| b - a).sum::<f64>().max(1e-6);
    let mut done = 0.0;
    job.set_message("Transcribing the lyrics");
    for (start_s, end_s) in &pieces {
        let mut piece = samples[range((*start_s, *end_s))].to_vec();
        piece.resize(
            piece.len().max((MIN_PIECE_S * SAMPLE_RATE as f64) as usize),
            0.0,
        );

        let mut params = FullParams::new(SamplingStrategy::BeamSearch {
            beam_size: 5,
            patience: -1.0,
        });
        params.set_n_threads(threads);
        params.set_language(Some(language.as_deref().unwrap_or("auto")));
        params.set_translate(false);
        // Every piece stands alone: text carried over from the piece before makes Whisper
        // repeat itself.
        params.set_no_context(true);
        params.set_suppress_nst(true);
        // One word per segment, with its own times.
        params.set_token_timestamps(true);
        params.set_split_on_word(true);
        params.set_max_len(1);
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        let (from, share) = (done / total, (end_s - start_s) / total);
        let progress = job.clone();
        params.set_progress_callback_safe(move |percent: i32| {
            progress.set_fraction((from + share * percent as f64 / 100.0) as f32);
        });
        // Lets a cancelled transcription stop inside a piece instead of at its end.
        // Boxed on purpose: whisper-rs 0.16 calls the closure through a pointer to a
        // `Box<dyn FnMut() -> bool>` whatever its type, which is only right for that type.
        let cancelled = job.clone();
        let abort: Box<dyn FnMut() -> bool> = Box::new(move || cancelled.is_cancelled());
        params.set_abort_callback_safe(abort);
        let result = state.full(params, &piece);
        job.check_cancelled()?;
        result.map_err(|e| anyhow!("transcription failed: {e}"))?;
        if language.is_none() {
            language =
                whisper_rs::get_lang_str(state.full_lang_id_from_state()).map(|l| l.to_string());
        }
        for segment in state.as_iter() {
            let text = segment
                .to_str_lossy()
                .map(|t| t.into_owned())
                .unwrap_or_default();
            // Whisper counts in hundredths of a second from the start of the piece.
            let seg_start = start_s + segment.start_timestamp() as f64 / 100.0;
            let seg_end = (start_s + segment.end_timestamp() as f64 / 100.0).min(*end_s);
            let parts: Vec<String> = text.split_whitespace().filter_map(clean_word).collect();
            let each = (seg_end - seg_start).max(0.0) / parts.len().max(1) as f64;
            for (k, part) in parts.into_iter().enumerate() {
                let start = seg_start + each * k as f64;
                words.push(Word {
                    start_s: start,
                    end_s: (start + each).max(start + 0.05),
                    text: part,
                    line_start: false,
                });
            }
        }
        done += end_s - start_s;
        job.set_fraction((done / total) as f32);
        if job.is_cancelled() {
            bail!("cancelled");
        }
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
