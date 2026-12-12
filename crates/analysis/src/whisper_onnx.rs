//! PROTOTYPE: Whisper (OpenAI, MIT) through ONNX Runtime instead of whisper.cpp, so that the
//! app ships one model runtime. Not used by the app yet; `examples/whisper_onnx.rs` runs it.
//!
//! It reads the files of a Hugging Face ONNX export (`onnx-community/whisper-*`): an
//! `encoder_model*.onnx`, a `decoder_model_merged*.onnx`, `vocab.json`, `added_tokens.json`
//! and `generation_config.json`, all in one folder.
//!
//! What whisper.cpp did and this file now does itself: the log-mel spectrogram, the 30 s
//! windows, language detection, the rules for timestamp tokens, turning tokens into text
//! and estimating a time for every word. Decoding is greedy; whisper.cpp ran a beam search
//! of five and fell back to a higher temperature when a window went wrong. Word times come
//! from the timestamp probabilities at each token, as in whisper.cpp's token timestamps.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use ort::session::{Session, SessionInputValue};
use ort::value::{DynValue, Tensor, TensorRef};
use realfft::RealFftPlanner;
use stem_separation::demucs::load_session_on;

/// Sample rate Whisper expects (mono).
pub const SAMPLE_RATE: usize = 16000;
const NFFT: usize = 400;
const HOP: usize = 160;
/// Samples and spectrogram frames of the 30 s the model works on.
const WINDOW_SAMPLES: usize = 30 * SAMPLE_RATE;
const WINDOW_FRAMES: usize = WINDOW_SAMPLES / HOP;
/// Seconds per timestamp token step.
const TIME_STEP_S: f64 = 0.02;
/// Most tokens written for one window (half the decoder's context, as in Whisper).
const MAX_TOKENS: usize = 224;
/// A timestamp guess of a token is trusted from this probability on (whisper.cpp's values).
const GUESS_MIN_P: f32 = 0.01;

/// A word with its time in seconds from the start of the audio handed in.
#[derive(Clone, Debug, PartialEq)]
pub struct TimedWord {
    pub start_s: f64,
    pub end_s: f64,
    pub text: String,
}

/// Ids of the tokens that are not text.
struct Special {
    eot: i64,
    sot: i64,
    transcribe: i64,
    no_timestamps: i64,
    /// First timestamp token (`<|0.00|>`); every id from here on is a timestamp.
    ts_begin: i64,
    /// Language code → token.
    languages: HashMap<String, i64>,
}

pub struct Whisper {
    encoder: Session,
    decoder: Session,
    /// Bytes of every text token.
    vocab: Vec<Vec<u8>>,
    special: Special,
    /// Tokens never written (sound descriptions, note signs, control tokens).
    suppress: Vec<i64>,
    /// Tokens not allowed as the first one.
    begin_suppress: Vec<i64>,
    mels: usize,
    mel_filters: Vec<f32>,
    /// Names of the decoder's cache inputs, `past_key_values.*`.
    past_names: Vec<String>,
    /// Attention heads and their width, for the empty cache of the first step.
    heads: usize,
    head_dim: usize,
    pub on_gpu: bool,
}

/// One sampled token and where the model thought it was in the audio.
struct Sampled {
    id: i64,
    /// Seconds from the start of the window, if the model was sure enough.
    guess_s: Option<f64>,
}

fn find(dir: &Path, prefix: &str) -> Result<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension().is_some_and(|e| e == "onnx")
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(prefix))
        })
        .collect();
    found.sort();
    found
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("no {prefix}*.onnx in {}", dir.display()))
}

fn read_json(path: &Path) -> Result<serde_json::Value> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(serde_json::from_str(&text)?)
}

/// The byte a character of a vocabulary entry stands for. The vocabulary is GPT-2's: bytes
/// that print are themselves, the others are moved up behind U+0100 in order.
fn vocab_byte(c: char) -> Option<u8> {
    let c = c as u32;
    let prints = |b: u32| (0x21..=0x7e).contains(&b) || (0xa1..=0xac).contains(&b) || b >= 0xae;
    if c < 256 {
        return prints(c).then_some(c as u8);
    }
    (0u32..256).filter(|b| !prints(*b)).nth((c - 256) as usize).map(|b| b as u8)
}

fn hz_to_mel(f: f64) -> f64 {
    let f_sp = 200.0 / 3.0;
    if f >= 1000.0 {
        1000.0 / f_sp + (f / 1000.0).ln() / (6.4f64.ln() / 27.0)
    } else {
        f / f_sp
    }
}

fn mel_to_hz(m: f64) -> f64 {
    let f_sp = 200.0 / 3.0;
    let min_log_mel = 1000.0 / f_sp;
    if m >= min_log_mel {
        1000.0 * ((6.4f64.ln() / 27.0) * (m - min_log_mel)).exp()
    } else {
        m * f_sp
    }
}

/// `librosa.filters.mel(sr=16000, n_fft=400, n_mels=mels)`, laid out `[mel][bin]`.
fn mel_filters(mels: usize) -> Vec<f32> {
    let bins = NFFT / 2 + 1;
    let (lo, hi) = (hz_to_mel(0.0), hz_to_mel(SAMPLE_RATE as f64 / 2.0));
    let points: Vec<f64> = (0..mels + 2)
        .map(|i| mel_to_hz(lo + (hi - lo) * i as f64 / (mels + 1) as f64))
        .collect();
    let mut out = vec![0f32; mels * bins];
    for m in 0..mels {
        let (a, b, c) = (points[m], points[m + 1], points[m + 2]);
        let norm = 2.0 / (c - a);
        for k in 0..bins {
            let f = k as f64 * SAMPLE_RATE as f64 / NFFT as f64;
            let w = ((f - a) / (b - a)).min((c - f) / (c - b)).max(0.0);
            out[m * bins + k] = (w * norm) as f32;
        }
    }
    out
}

fn log_softmax(logits: &mut [f32]) {
    let max = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let sum: f32 = logits.iter().map(|x| (x - max).exp()).sum();
    let shift = max + sum.ln();
    for x in logits {
        *x -= shift;
    }
}

fn argmax(values: &[f32]) -> usize {
    let mut best = 0;
    for (i, v) in values.iter().enumerate() {
        if *v > values[best] {
            best = i;
        }
    }
    best
}

fn err(e: ort::Error) -> anyhow::Error {
    anyhow!("{e}")
}

impl Whisper {
    /// Loads the model from a folder; on the graphics card with `gpu`.
    pub fn load(dir: &Path, gpu: bool) -> Result<Self> {
        let encoder = load_session_on(&find(dir, "encoder_model")?, gpu)?;
        let decoder = load_session_on(&find(dir, "decoder_model_merged")?, gpu)?;

        let vocab_json = read_json(&dir.join("vocab.json"))?;
        let entries = vocab_json
            .as_object()
            .ok_or_else(|| anyhow!("vocab.json is not a table"))?;
        let mut vocab = vec![Vec::new(); entries.len()];
        for (text, id) in entries {
            let id = id.as_u64().unwrap_or(u64::MAX) as usize;
            if let Some(slot) = vocab.get_mut(id) {
                *slot = text.chars().filter_map(vocab_byte).collect();
            }
        }

        let added = read_json(&dir.join("added_tokens.json"))?;
        let token = |name: &str| {
            added[name]
                .as_i64()
                .ok_or_else(|| anyhow!("added_tokens.json has no {name}"))
        };
        let (sot, transcribe) = (token("<|startoftranscript|>")?, token("<|transcribe|>")?);
        let languages: HashMap<String, i64> = added
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(name, id)| {
                let id = id.as_i64()?;
                let code = name.strip_prefix("<|")?.strip_suffix("|>")?;
                // The languages sit between the start token and the two tasks.
                (id > sot && id < transcribe.min(token("<|translate|>").ok()?))
                    .then(|| (code.to_string(), id))
            })
            .collect();
        let special = Special {
            eot: token("<|endoftext|>")?,
            sot,
            transcribe,
            no_timestamps: token("<|notimestamps|>")?,
            ts_begin: token("<|0.00|>")?,
            languages,
        };

        let config = read_json(&dir.join("generation_config.json"))?;
        let ids = |key: &str| -> Vec<i64> {
            config[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_i64())
                .collect()
        };
        let mut suppress = ids("suppress_tokens");
        // Every control token between the text and the timestamps.
        suppress.extend(special.eot + 1..special.ts_begin);
        let begin_suppress = ids("begin_suppress_tokens");

        let past_names: Vec<String> = decoder
            .inputs()
            .iter()
            .map(|i| i.name().to_string())
            .filter(|n| n.starts_with("past_key_values."))
            .collect();
        if past_names.is_empty() {
            bail!("the decoder has no cache inputs; a decoder_model_merged file is needed");
        }
        // The first Whisper with 128 mel bands was large-v3; its vocabulary is one longer.
        let mels = if special.ts_begin >= 50365 { 128 } else { 80 };
        // Every Whisper has heads 64 wide; their number follows from the size.
        let layers = past_names.len() / 4;
        let heads = match layers {
            l if l <= 4 && mels == 128 => 20, // large-v3-turbo: four layers of a large decoder
            4 => 6,
            6 => 8,
            12 => 12,
            24 => 16,
            _ => 20,
        };
        Ok(Self {
            encoder,
            decoder,
            vocab,
            special,
            suppress,
            begin_suppress,
            mels,
            mel_filters: mel_filters(mels),
            past_names,
            heads,
            head_dim: 64,
            on_gpu: gpu,
        })
    }

    /// The model's input for one window: `[mel][frame]`, the audio filled up to 30 s with
    /// silence. Equals `whisper.log_mel_spectrogram`.
    fn log_mel(&self, samples: &[f32]) -> Vec<f32> {
        let bins = NFFT / 2 + 1;
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(NFFT);
        let window: Vec<f32> = (0..NFFT)
            .map(|n| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * n as f32 / NFFT as f32).cos())
            .collect();
        let sample = |i: isize| -> f32 {
            // Reflected at both ends of the 30 s, silence after the audio.
            let n = WINDOW_SAMPLES as isize;
            let i = if i < 0 {
                -i
            } else if i >= n {
                2 * (n - 1) - i
            } else {
                i
            };
            samples.get(i as usize).copied().unwrap_or(0.0)
        };
        let mut out = vec![0f32; self.mels * WINDOW_FRAMES];
        let mut buf = fft.make_input_vec();
        let mut spec = fft.make_output_vec();
        let mut scratch = fft.make_scratch_vec();
        let mut power = vec![0f32; bins];
        for t in 0..WINDOW_FRAMES {
            let start = (t * HOP) as isize - (NFFT / 2) as isize;
            for n in 0..NFFT {
                buf[n] = sample(start + n as isize) * window[n];
            }
            fft.process_with_scratch(&mut buf, &mut spec, &mut scratch)
                .expect("buffers have the planned length");
            for (p, c) in power.iter_mut().zip(&spec) {
                *p = c.norm_sqr();
            }
            for m in 0..self.mels {
                let filter = &self.mel_filters[m * bins..(m + 1) * bins];
                let energy: f32 = filter.iter().zip(&power).map(|(w, p)| w * p).sum();
                out[m * WINDOW_FRAMES + t] = energy.max(1e-10).log10();
            }
        }
        let max = out.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        for x in &mut out {
            *x = (x.max(max - 8.0) + 4.0) / 4.0;
        }
        out
    }

    fn encode(&mut self, samples: &[f32]) -> Result<DynValue> {
        let mel = self.log_mel(samples);
        let input = TensorRef::from_array_view(([1usize, self.mels, WINDOW_FRAMES], &mel[..]))
            .map_err(err)?;
        let mut outputs = self
            .encoder
            .run(ort::inputs!["input_features" => input])
            .map_err(|e| anyhow!("the encoder failed: {e}"))?;
        outputs
            .remove("last_hidden_state")
            .ok_or_else(|| anyhow!("the encoder returned nothing"))
    }

    /// Runs the decoder on `ids` and returns what it expects next, as logits. An empty
    /// `cache` starts a text: then `ids` are all tokens so far. With a filled cache `ids` is
    /// the one new token.
    fn decode(
        &mut self,
        audio: &DynValue,
        ids: &[i64],
        cache: &mut HashMap<String, DynValue>,
    ) -> Result<Vec<f32>> {
        let cached = !cache.is_empty();
        let mut empty = Vec::new();
        if !cached {
            for _ in &self.past_names {
                let shape = [1usize, self.heads, 0, self.head_dim];
                empty.push(Tensor::<f32>::from_array((shape, Vec::<f32>::new())).map_err(err)?);
            }
        }
        let use_cache = [cached];
        let mut inputs: Vec<(Cow<str>, SessionInputValue)> = ort::inputs![
            "input_ids" => TensorRef::from_array_view(([1usize, ids.len()], ids)).map_err(err)?,
            "encoder_hidden_states" => audio,
            "use_cache_branch" => TensorRef::from_array_view(([1usize], &use_cache[..])).map_err(err)?,
        ];
        for (i, name) in self.past_names.iter().enumerate() {
            let value: SessionInputValue = match cache.get(name) {
                Some(value) => value.into(),
                None => (&empty[i]).into(),
            };
            inputs.push((name.as_str().into(), value));
        }
        let mut outputs = self
            .decoder
            .run(inputs)
            .map_err(|e| anyhow!("the decoder failed: {e}"))?;
        let logits = {
            let (shape, data) = outputs["logits"]
                .try_extract_tensor::<f32>()
                .map_err(err)?;
            let vocab = *shape.last().unwrap_or(&0) as usize;
            if vocab == 0 || data.len() < vocab {
                bail!("the decoder returned no logits");
            }
            data[data.len() - vocab..].to_vec()
        };
        let mut fresh = Vec::new();
        for name in &self.past_names {
            // What the decoder derived from the audio stays the same for the whole window;
            // with a cache it returns a placeholder for it.
            if cached && name.contains(".encoder.") {
                continue;
            }
            let out_name = name.replacen("past_key_values", "present", 1);
            let value = outputs
                .remove(&out_name)
                .ok_or_else(|| anyhow!("the decoder returned no {out_name}"))?;
            fresh.push((name.clone(), value));
        }
        drop(outputs);
        cache.extend(fresh);
        Ok(logits)
    }

    /// The language spoken in a window, as Whisper's code for it.
    fn detect_language(&mut self, audio: &DynValue) -> Result<String> {
        let logits = self.decode(audio, &[self.special.sot], &mut HashMap::new())?;
        self.special
            .languages
            .iter()
            .max_by(|a, b| logits[*a.1 as usize].total_cmp(&logits[*b.1 as usize]))
            .map(|(code, _)| code.clone())
            .ok_or_else(|| anyhow!("the model knows no languages"))
    }

    /// Writes the tokens of one window, greedily, by Whisper's rules for timestamps.
    fn decode_window(&mut self, audio: &DynValue, language: i64) -> Result<Vec<Sampled>> {
        let ts_begin = self.special.ts_begin as usize;
        let prompt = [self.special.sot, language, self.special.transcribe];
        let mut cache = HashMap::new();
        let mut logits = self.decode(audio, &prompt, &mut cache)?;
        let mut tokens: Vec<Sampled> = Vec::new();
        loop {
            for id in &self.suppress {
                logits[*id as usize] = f32::NEG_INFINITY;
            }
            logits[self.special.no_timestamps as usize] = f32::NEG_INFINITY;
            if tokens.is_empty() {
                for id in &self.begin_suppress {
                    logits[*id as usize] = f32::NEG_INFINITY;
                }
                // A window starts with a timestamp, at most a second in.
                logits[..ts_begin].fill(f32::NEG_INFINITY);
                let latest = ts_begin + (1.0 / TIME_STEP_S) as usize;
                logits[latest + 1..].fill(f32::NEG_INFINITY);
            }
            // Timestamps come in pairs, the end of one passage and the start of the next,
            // and never go back.
            let is_ts = |t: &Sampled| t.id >= ts_begin as i64;
            let last_ts = tokens.last().is_some_and(is_ts);
            let before_ts = tokens.len() < 2 || is_ts(&tokens[tokens.len() - 2]);
            if last_ts {
                if before_ts {
                    logits[ts_begin..].fill(f32::NEG_INFINITY);
                } else {
                    logits[..self.special.eot as usize].fill(f32::NEG_INFINITY);
                }
            }
            if let Some(t) = tokens.iter().rev().find(|t| is_ts(t)) {
                let from = if last_ts && !before_ts {
                    t.id as usize
                } else {
                    t.id as usize + 1
                };
                logits[ts_begin..from.min(logits.len())].fill(f32::NEG_INFINITY);
            }
            log_softmax(&mut logits);
            // Where the model thinks it is in the audio, whether it writes a time or not.
            let ts_best = ts_begin + argmax(&logits[ts_begin..]);
            let ts_sum: f32 = logits[ts_begin..].iter().map(|x| x.exp()).sum();
            let guess_s = (logits[ts_best].exp() > GUESS_MIN_P && ts_sum > GUESS_MIN_P)
                .then(|| (ts_best - ts_begin) as f64 * TIME_STEP_S);
            // If a timestamp is more likely than any single word, it is written.
            let text_best = argmax(&logits[..ts_begin]);
            let id = if ts_sum.ln() > logits[text_best] {
                ts_best
            } else {
                text_best
            } as i64;
            if id == self.special.eot || tokens.len() >= MAX_TOKENS {
                break;
            }
            tokens.push(Sampled { id, guess_s });
            logits = self.decode(audio, &[id], &mut cache)?;
        }
        Ok(tokens)
    }

    /// The words of the tokens of one window, with times in seconds from its start.
    /// `end_s` is where the audio of the window ends.
    fn words(&self, tokens: &[Sampled], end_s: f64) -> Vec<TimedWord> {
        let ts_begin = self.special.ts_begin;
        let time = |id: i64| ((id - ts_begin) as f64 * TIME_STEP_S).min(end_s);
        let mut out = Vec::new();
        // A run is the text between two written timestamps.
        let mut run: Vec<&Sampled> = Vec::new();
        let mut run_start = 0.0;
        let mut flush = |run: &mut Vec<&Sampled>, start: f64, end: f64| {
            if run.is_empty() {
                return;
            }
            let end = end.max(start);
            // Start of every token and the end of the last one. Guesses count where they
            // move forward inside the run; the rest is spread by the length of the text.
            let mut bounds: Vec<Option<f64>> = vec![None; run.len() + 1];
            bounds[0] = Some(start);
            bounds[run.len()] = Some(end);
            let mut last = start;
            for (i, t) in run.iter().enumerate().skip(1) {
                if let Some(g) = t.guess_s.filter(|g| *g > last && *g < end) {
                    bounds[i] = Some(g);
                    last = g;
                }
            }
            let weight = |t: &Sampled| self.vocab[t.id as usize].len().max(1) as f64;
            let mut known = 0;
            for i in 1..=run.len() {
                let Some(b) = bounds[i] else { continue };
                let a = bounds[known].unwrap_or(start);
                let total: f64 = run[known..i].iter().map(|t| weight(t)).sum();
                let mut done = 0.0;
                for j in known + 1..i {
                    done += weight(run[j - 1]);
                    bounds[j] = Some(a + (b - a) * done / total);
                }
                known = i;
            }
            let mut word: Option<(f64, Vec<u8>)> = None;
            for (i, t) in run.iter().enumerate() {
                let bytes = &self.vocab[t.id as usize];
                let at = bounds[i].unwrap_or(start);
                let next = bounds[i + 1].unwrap_or(end);
                if bytes.first() == Some(&b' ') || word.is_none() {
                    word = Some((at, Vec::new()));
                    out.push(TimedWord {
                        start_s: at,
                        end_s: next,
                        text: String::new(),
                    });
                }
                let (_, text) = word.as_mut().expect("set above");
                text.extend_from_slice(bytes);
                let last = out.last_mut().expect("pushed above");
                last.end_s = next;
                last.text = String::from_utf8_lossy(text).trim().to_string();
            }
            run.clear();
        };
        for t in tokens {
            if t.id >= ts_begin {
                flush(&mut run, run_start, time(t.id));
                run_start = time(t.id);
            } else if (t.id as usize) < self.vocab.len() {
                run.push(t);
            }
        }
        flush(&mut run, run_start, end_s);
        out.retain(|w| !w.text.is_empty());
        out
    }

    /// Transcribes mono audio at [`SAMPLE_RATE`] of any length. `language` is a Whisper code
    /// or `None` to let the model decide from the first 30 s. Returns the language and the
    /// words; `cancelled` is asked between windows.
    pub fn transcribe(
        &mut self,
        samples: &[f32],
        language: Option<&str>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(String, Vec<TimedWord>)> {
        let ts_begin = self.special.ts_begin;
        let mut language: Option<String> = language.map(|l| l.to_string());
        let mut words = Vec::new();
        let mut seek = 0;
        // Less than a tenth of a second is not worth a window.
        while seek + SAMPLE_RATE / 10 < samples.len() {
            if cancelled() {
                bail!("cancelled");
            }
            let window = &samples[seek..(seek + WINDOW_SAMPLES).min(samples.len())];
            let window_s = window.len() as f64 / SAMPLE_RATE as f64;
            let last_window = seek + WINDOW_SAMPLES >= samples.len();
            let audio = self.encode(window)?;
            let code = match &language {
                Some(code) => code.clone(),
                None => self.detect_language(&audio)?,
            };
            let token = *self
                .special
                .languages
                .get(&code)
                .ok_or_else(|| anyhow!("Whisper does not know the language {code}"))?;
            language = Some(code);
            let mut tokens = self.decode_window(&audio, token)?;

            // The next window starts where the last finished passage ended: a passage cut
            // off by the end of the window is read again in full.
            let is_ts = |t: &Sampled| t.id >= ts_begin;
            let closed = (1..tokens.len())
                .rev()
                .find(|i| is_ts(&tokens[*i]) && is_ts(&tokens[*i - 1]));
            let ends_closed =
                tokens.len() >= 2 && is_ts(&tokens[tokens.len() - 1]) && !is_ts(&tokens[tokens.len() - 2]);
            let mut advance = WINDOW_SAMPLES;
            if let Some(i) = closed
                && !ends_closed
                && !last_window
            {
                let at = (tokens[i].id - ts_begin) as f64 * TIME_STEP_S;
                if at >= 1.0 {
                    advance = (at * SAMPLE_RATE as f64) as usize;
                    tokens.truncate(i);
                }
            }
            let offset = seek as f64 / SAMPLE_RATE as f64;
            let limit = (advance as f64 / SAMPLE_RATE as f64).min(window_s);
            words.extend(self.words(&tokens, limit).into_iter().map(|w| TimedWord {
                start_s: w.start_s + offset,
                end_s: w.end_s + offset,
                text: w.text,
            }));
            seek += advance;
        }
        Ok((language.unwrap_or_default(), words))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vocabulary_bytes() {
        assert_eq!(vocab_byte('a'), Some(b'a'));
        assert_eq!(vocab_byte('Ġ'), Some(b' ')); // U+0120: the 33rd byte that does not print
        assert_eq!(vocab_byte('Ċ'), Some(b'\n'));
        assert_eq!(vocab_byte('Ã'), Some(0xc3));
        let bytes: Vec<u8> = "ĠfÃ¼r".chars().filter_map(vocab_byte).collect();
        assert_eq!(String::from_utf8_lossy(&bytes), " für");
    }

    #[test]
    fn mel_filters_cover_the_spectrum() {
        let bins = NFFT / 2 + 1;
        let filters = mel_filters(128);
        // Every band lets something through, and the first peaks at the lowest bins.
        for m in 0..128 {
            assert!(filters[m * bins..(m + 1) * bins].iter().any(|w| *w > 0.0));
        }
        assert!(argmax(&filters[..bins]) <= 1);
        assert!((filters[1] - 0.0124).abs() < 0.0005, "{}", filters[1]);
    }
}
