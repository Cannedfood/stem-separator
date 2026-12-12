//! Whisper (OpenAI, MIT) through ONNX Runtime, the runtime of the app's other models.
//!
//! The model is three files: the encoder and the decoder of a Hugging Face ONNX export
//! (`encoder_model*.onnx` and `decoder_model_merged*.onnx` of `onnx-community/whisper-*`) and
//! a token file that `tools/export/fetch_whisper.py` puts together from the export's
//! `vocab.json`, `added_tokens.json` and `generation_config.json`.
//!
//! Everything around the two networks happens here: the log-mel spectrogram, the 30 s
//! windows, language detection, the rules for timestamp tokens, the beam search with a
//! second try at a higher temperature when a window goes wrong, turning tokens into text
//! and estimating a time for every word from the timestamp probabilities at each token.
//!
//! Credits: the decoding rules follow OpenAI's Whisper (MIT, https://github.com/openai/whisper).
//! The entropy test for texts stuck in a loop, the thresholds, what counts as a failed
//! window and the word times from timestamp probabilities follow whisper.cpp
//! by Georgi Gerganov and contributors (MIT, https://github.com/ggml-org/whisper.cpp).
//! No code was copied from either; both must stay credited where the app credits its models.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use ort::memory::{AllocationDevice, AllocatorType, MemoryInfo, MemoryType};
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
/// Texts written side by side for one window (whisper.cpp's default too).
const BEAMS: usize = 5;
/// A text whose tokens have a lower mean log-probability than this is written again.
const MIN_MEAN_LOGPROB: f32 = -1.0;
/// A text is stuck in a loop if the entropy of its last tokens is below this.
const REPEAT_TOKENS: usize = 32;
const REPEAT_ENTROPY: f32 = 2.4;
/// A text is too thin for its window if it has fewer tokens than this per second of
/// singing (sung lines have three and more; slow ones about two), given at least
/// [`SPARSE_MIN_S`] of singing.
const SPARSE_TOKENS_PER_S: f64 = 1.5;
const SPARSE_MIN_S: f64 = 5.0;
/// Singing is what is at most this much quieter than the loud parts of the audio.
const SUNG_BELOW_LOUD_DB: f32 = 25.0;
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
    /// Width of the encoder's output, known after the first window.
    state_width: usize,
    pub on_gpu: bool,
}

/// One sampled token and where the model thought it was in the audio.
#[derive(Clone)]
struct Sampled {
    id: i64,
    /// Seconds from the start of the window, if the model was sure enough.
    guess_s: Option<f64>,
}

/// One way a window was written.
#[derive(Clone, Default)]
struct Attempt {
    tokens: Vec<Sampled>,
    /// Sum of the log-probabilities of the tokens and of the end of the text.
    sum: f32,
}

impl Attempt {
    /// Mean log-probability per token.
    fn mean(&self) -> f32 {
        self.sum / (self.tokens.len() + 1) as f32
    }

    /// True for a text stuck in a loop: its last [`REPEAT_TOKENS`] tokens are few different
    /// ones. Measured as whisper.cpp does, by the entropy of how often each occurs.
    fn repeats(&self) -> bool {
        if self.tokens.len() <= REPEAT_TOKENS {
            return false;
        }
        let last = &self.tokens[self.tokens.len() - REPEAT_TOKENS..];
        let mut counts: HashMap<i64, f32> = HashMap::new();
        for t in last {
            *counts.entry(t.id).or_default() += 1.0;
        }
        let entropy: f32 = counts
            .values()
            .map(|c| {
                let p = c / REPEAT_TOKENS as f32;
                -p * p.ln()
            })
            .sum();
        entropy < REPEAT_ENTROPY
    }
}

/// Random numbers for drawing tokens (xorshift64*); no need for more than this.
struct Random(u64);

impl Random {
    /// A number in `[0, 1)`.
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 40) as f32 / (1u64 << 24) as f32
    }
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
    (0u32..256)
        .filter(|b| !prints(*b))
        .nth((c - 256) as usize)
        .map(|b| b as u8)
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
    /// Loads the model from its three files (see the top of this file); on the graphics
    /// card with `gpu`.
    pub fn load(encoder: &Path, decoder: &Path, tokens: &Path, gpu: bool) -> Result<Self> {
        let encoder = load_session_on(encoder, gpu)?;
        let decoder = load_session_on(decoder, gpu)?;

        let tokens = read_json(tokens)?;
        let entries = tokens["vocab"]
            .as_object()
            .ok_or_else(|| anyhow!("the token file has no vocabulary"))?;
        let mut vocab = vec![Vec::new(); entries.len()];
        for (text, id) in entries {
            let id = id.as_u64().unwrap_or(u64::MAX) as usize;
            if let Some(slot) = vocab.get_mut(id) {
                *slot = text.chars().filter_map(vocab_byte).collect();
            }
        }

        let added = &tokens["added_tokens"];
        let token = |name: &str| {
            added[name]
                .as_i64()
                .ok_or_else(|| anyhow!("the token file has no {name}"))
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

        let ids = |key: &str| -> Vec<i64> {
            tokens[key]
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
            state_width: 0,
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
        let state = outputs
            .remove("last_hidden_state")
            .ok_or_else(|| anyhow!("the encoder returned nothing"))?;
        drop(outputs);
        self.state_width = state.shape().last().copied().unwrap_or(0) as usize;
        Ok(state)
    }

    /// Runs the decoder on a batch of texts and returns, for each, what it expects next as
    /// logits. `ids` holds the same number of tokens for every text, one text after the
    /// other. An empty `cache` starts the texts: then `ids` are all tokens so far. With a
    /// filled cache `ids` is the one new token of each. `audio` is the encoder's output,
    /// once per text.
    fn decode(
        &mut self,
        audio: &DynValue,
        ids: &[i64],
        batch: usize,
        cache: &mut HashMap<String, DynValue>,
    ) -> Result<Vec<Vec<f32>>> {
        let cached = !cache.is_empty();
        let mut empty = Vec::new();
        if !cached {
            for _ in &self.past_names {
                let shape = [batch, self.heads, 0, self.head_dim];
                empty.push(Tensor::<f32>::from_array((shape, Vec::<f32>::new())).map_err(err)?);
            }
        }
        let use_cache = [cached];
        let len = ids.len() / batch;
        // With a cache the decoder does not look at the encoder's output again, only at
        // what it derived from it at the start. A stand-in of one frame saves handing
        // over tens of megabytes for every token.
        let stand_in = Tensor::<f32>::from_array((
            [batch, 1, self.state_width],
            vec![0f32; batch * self.state_width],
        ))
        .map_err(err)?
        .into_dyn();
        let audio = if cached { &stand_in } else { audio };
        let mut binding = None;
        let mut outputs = if self.on_gpu && !cached {
            // On the graphics card, what the decoder derives from the audio stays there:
            // it is by far the largest part of the cache and never changes. The rest comes
            // back to main memory, where the beams are reordered.
            let gpu = MemoryInfo::new(
                AllocationDevice::WEBGPU_BUFFER,
                0,
                AllocatorType::Device,
                MemoryType::Default,
            )
            .map_err(err)?;
            let cpu = MemoryInfo::default();
            let ids = Tensor::<i64>::from_array(([batch, len], ids.to_vec())).map_err(err)?;
            let flag = Tensor::<bool>::from_array(([1usize], vec![cached])).map_err(err)?;
            let binding = binding.insert(self.decoder.create_binding().map_err(err)?);
            binding.bind_input("input_ids", &ids).map_err(err)?;
            binding
                .bind_input("encoder_hidden_states", audio)
                .map_err(err)?;
            binding.bind_input("use_cache_branch", &flag).map_err(err)?;
            for (name, value) in self.past_names.iter().zip(&empty) {
                binding.bind_input(name.as_str(), value).map_err(err)?;
            }
            let names: Vec<String> = self
                .decoder
                .outputs()
                .iter()
                .map(|o| o.name().to_string())
                .collect();
            for name in names {
                let to = if name.contains(".encoder.") {
                    &gpu
                } else {
                    &cpu
                };
                binding.bind_output_to_device(name, to).map_err(err)?;
            }
            self.decoder
                .run_binding(binding)
                .map_err(|e| anyhow!("the decoder failed: {e}"))?
        } else {
            let mut inputs: Vec<(Cow<str>, SessionInputValue)> = ort::inputs![
                "input_ids" => TensorRef::from_array_view(([batch, len], ids)).map_err(err)?,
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
            self.decoder
                .run(inputs)
                .map_err(|e| anyhow!("the decoder failed: {e}"))?
        };
        let logits = {
            let (shape, data) = outputs["logits"].try_extract_tensor::<f32>().map_err(err)?;
            let vocab = *shape.last().unwrap_or(&0) as usize;
            if vocab == 0 || data.len() != batch * len * vocab {
                bail!("the decoder returned no logits");
            }
            // The last position of every text.
            (0..batch)
                .map(|b| data[(b * len + len - 1) * vocab..][..vocab].to_vec())
                .collect()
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

    /// How likely each language is for a window, as Whisper's codes.
    fn language_odds(&mut self, audio: &DynValue) -> Result<Vec<(String, f32)>> {
        let logits = self
            .decode(audio, &[self.special.sot], 1, &mut HashMap::new())?
            .remove(0);
        let mut odds: Vec<(String, f32)> = self
            .special
            .languages
            .iter()
            .map(|(code, id)| (code.clone(), logits[*id as usize]))
            .collect();
        let max = odds.iter().map(|o| o.1).fold(f32::NEG_INFINITY, f32::max);
        let sum: f32 = odds.iter().map(|o| (o.1 - max).exp()).sum();
        for o in &mut odds {
            o.1 = (o.1 - max).exp() / sum;
        }
        Ok(odds)
    }

    /// The language of a song, as Whisper's code for it, from several passages of it (the
    /// first 30 s of each count). One passage alone misleads: where little is sung, the
    /// model guesses, and mostly English.
    pub fn detect_language(&mut self, passages: &[&[f32]]) -> Result<String> {
        let mut total: HashMap<String, f32> = HashMap::new();
        for samples in passages {
            let audio = self.encode(&samples[..samples.len().min(WINDOW_SAMPLES)])?;
            for (code, p) in self.language_odds(&audio)? {
                *total.entry(code).or_default() += p;
            }
        }
        total
            .into_iter()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(code, _)| code)
            .ok_or_else(|| anyhow!("no audio to tell the language from"))
    }

    /// Whisper's rules for what may come next after `tokens`: turns the logits into
    /// log-probabilities of the tokens that are allowed. Also returns where the model
    /// thinks it is in the audio, in seconds, if it is sure enough.
    fn allowed(&self, logits: &mut [f32], tokens: &[Sampled]) -> Option<f64> {
        let ts_begin = self.special.ts_begin as usize;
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
            let to = from.min(logits.len());
            logits[ts_begin..to].fill(f32::NEG_INFINITY);
        }
        log_softmax(logits);
        let ts_best = ts_begin + argmax(&logits[ts_begin..]);
        let ts_sum: f32 = logits[ts_begin..].iter().map(|x| x.exp()).sum();
        let guess_s = (logits[ts_best].exp() > GUESS_MIN_P && ts_sum > GUESS_MIN_P)
            .then(|| (ts_best - ts_begin) as f64 * TIME_STEP_S);
        // If a timestamp is more likely than any single word, one is written.
        if ts_sum.ln() > logits[argmax(&logits[..ts_begin])] {
            logits[..ts_begin].fill(f32::NEG_INFINITY);
            log_softmax(logits);
        }
        guess_s
    }

    /// The encoder's output once for every text of a batch.
    fn repeat(audio: &DynValue, batch: usize) -> Result<DynValue> {
        let (shape, data) = audio.try_extract_tensor::<f32>().map_err(err)?;
        let mut shape: Vec<i64> = shape.iter().copied().collect();
        shape[0] = batch as i64;
        Ok(Tensor::from_array((shape, data.repeat(batch)))
            .map_err(err)?
            .into_dyn())
    }

    /// Lets the texts of a batch go on from other texts of the batch: text `i` continues
    /// what text `sources[i]` was.
    fn reorder(cache: &mut HashMap<String, DynValue>, sources: &[usize]) -> Result<()> {
        if sources.iter().enumerate().all(|(i, s)| i == *s) {
            return Ok(());
        }
        for (name, value) in cache.iter_mut() {
            // What came from the audio is the same for every text.
            if name.contains(".encoder.") {
                continue;
            }
            let (shape, data) = value.try_extract_tensor::<f32>().map_err(err)?;
            let row = data.len() / sources.len();
            let mut moved = Vec::with_capacity(data.len());
            for s in sources {
                moved.extend_from_slice(&data[s * row..(s + 1) * row]);
            }
            let shape: Vec<i64> = shape.iter().copied().collect();
            *value = Tensor::from_array((shape, moved)).map_err(err)?.into_dyn();
        }
        Ok(())
    }

    /// The most likely text of one window by a beam search: [`BEAMS`] texts are written
    /// side by side, and after every token the most likely [`BEAMS`] continuations of all
    /// of them go on. `audio` holds the encoder's output [`BEAMS`] times.
    fn beam_search(&mut self, audio: &DynValue, language: i64) -> Result<Attempt> {
        let eot = self.special.eot;
        let prompt = [self.special.sot, language, self.special.transcribe].repeat(BEAMS);
        let mut cache = HashMap::new();
        let mut logits = self.decode(audio, &prompt, BEAMS, &mut cache)?;
        let mut beams: Vec<Attempt> = (0..BEAMS).map(|_| Attempt::default()).collect();
        let mut finished: Vec<Attempt> = Vec::new();
        loop {
            // (beam, token, log-probability of the text with it, time guess)
            let mut next: Vec<(usize, i64, f32, Option<f64>)> = Vec::new();
            // At the start all beams are the same text.
            let live = if beams[0].tokens.is_empty() { 1 } else { BEAMS };
            for (b, row) in logits.iter_mut().enumerate().take(live) {
                let guess = self.allowed(row, &beams[b].tokens);
                // The likeliest few tokens; sorting the whole vocabulary would cost more
                // than the model itself.
                let mut order: Vec<usize> = Vec::with_capacity(BEAMS + 2);
                for (id, lp) in row.iter().enumerate() {
                    if lp.is_finite() && (order.len() <= BEAMS || *lp > row[order[BEAMS]]) {
                        let at = order.partition_point(|o| row[*o] >= *lp);
                        order.insert(at, id);
                        order.truncate(BEAMS + 1);
                    }
                }
                for id in order.into_iter().take(BEAMS + 1) {
                    next.push((b, id as i64, beams[b].sum + row[id], guess));
                }
            }
            next.sort_by(|x, y| y.2.total_cmp(&x.2));
            let full = beams[0].tokens.len() >= MAX_TOKENS;
            let mut grown: Vec<Attempt> = Vec::new();
            let mut sources = Vec::new();
            for (b, id, sum, guess_s) in next {
                let mut tokens = beams[b].tokens.clone();
                if id == eot || full {
                    if finished.len() < BEAMS {
                        finished.push(Attempt { tokens, sum });
                    }
                } else if grown.len() < BEAMS {
                    tokens.push(Sampled { id, guess_s });
                    grown.push(Attempt { tokens, sum });
                    sources.push(b);
                }
            }
            if finished.len() >= BEAMS || grown.is_empty() {
                break;
            }
            // Fewer continuations than beams: the last one fills the batch.
            while grown.len() < BEAMS {
                grown.push(grown[grown.len() - 1].clone());
                sources.push(sources[sources.len() - 1]);
            }
            beams = grown;
            Self::reorder(&mut cache, &sources)?;
            let ids: Vec<i64> = beams
                .iter()
                .map(|b| b.tokens[b.tokens.len() - 1].id)
                .collect();
            logits = self.decode(audio, &ids, BEAMS, &mut cache)?;
        }
        finished
            .into_iter()
            .max_by(|a, b| a.mean().total_cmp(&b.mean()))
            .ok_or_else(|| anyhow!("the beam search found no text"))
    }

    /// [`BEAMS`] texts of one window, each written by drawing every token by its
    /// probability; a higher `temperature` makes unlikely tokens likelier.
    fn sample(
        &mut self,
        audio: &DynValue,
        language: i64,
        temperature: f32,
        random: &mut Random,
    ) -> Result<Vec<Attempt>> {
        let eot = self.special.eot;
        let prompt = [self.special.sot, language, self.special.transcribe].repeat(BEAMS);
        let mut cache = HashMap::new();
        let mut logits = self.decode(audio, &prompt, BEAMS, &mut cache)?;
        let mut texts: Vec<Attempt> = (0..BEAMS).map(|_| Attempt::default()).collect();
        let mut done = [false; BEAMS];
        for _ in 0..MAX_TOKENS {
            let mut ids = vec![eot; BEAMS];
            for (b, row) in logits.iter_mut().enumerate() {
                if done[b] {
                    continue;
                }
                let guess_s = self.allowed(row, &texts[b].tokens);
                let weights: Vec<f32> = row.iter().map(|lp| (lp / temperature).exp()).collect();
                let mut at = random.next() * weights.iter().sum::<f32>();
                let id = weights
                    .iter()
                    .position(|w| {
                        at -= w;
                        at <= 0.0 && *w > 0.0
                    })
                    .unwrap_or(eot as usize);
                texts[b].sum += row[id];
                if id as i64 == eot {
                    done[b] = true;
                } else {
                    texts[b].tokens.push(Sampled {
                        id: id as i64,
                        guess_s,
                    });
                    ids[b] = id as i64;
                }
            }
            if done.iter().all(|d| *d) {
                break;
            }
            logits = self.decode(audio, &ids, BEAMS, &mut cache)?;
        }
        Ok(texts)
    }

    /// Writes the tokens of one window. First by beam search; when that goes wrong, which
    /// shows in a text that repeats itself or that the model itself finds unlikely, again
    /// by drawing tokens at rising temperatures, as Whisper and whisper.cpp do.
    ///
    /// `sung` tells how many seconds of the window's first seconds hold singing. A text
    /// with far fewer tokens than that singing needs is written again as well: on music
    /// the model likes to answer half a minute with one short sentence, often one it made
    /// up, and neither of the other two signs shows that.
    fn decode_window(
        &mut self,
        audio: &DynValue,
        language: i64,
        sung: &dyn Fn(f64) -> f64,
    ) -> Result<Vec<Sampled>> {
        let ts_begin = self.special.ts_begin;
        // How a text went wrong, worst first; all false for a sound one.
        let faults = |a: &Attempt| {
            let end_s = a
                .tokens
                .iter()
                .rev()
                .find(|t| t.id >= ts_begin)
                .map_or(0.0, |t| (t.id - ts_begin) as f64 * TIME_STEP_S);
            let text = a.tokens.iter().filter(|t| t.id < ts_begin).count();
            let singing = sung(end_s);
            (
                // Stuck in a loop, or at the limit before half of the window was read
                // (whisper.cpp's second sign of a loop).
                a.repeats() || (a.tokens.len() >= MAX_TOKENS && end_s < 15.0),
                singing >= SPARSE_MIN_S && (text as f64) < SPARSE_TOKENS_PER_S * singing,
                a.mean() < MIN_MEAN_LOGPROB,
            )
        };
        let audio = Self::repeat(audio, BEAMS)?;
        // The same numbers every time: a song is transcribed the same way twice.
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        let mut fallback: Option<Attempt> = None;
        for step in 0..=5 {
            let attempts = match step {
                0 => vec![self.beam_search(&audio, language)?],
                _ => self.sample(&audio, language, 0.2 * step as f32, &mut random)?,
            };
            let better = |a: &Attempt, b: &Attempt| a.mean().total_cmp(&b.mean());
            let sound = |a: &&Attempt| faults(a) == (false, false, false);
            if std::env::var_os("WHISPER_DEBUG").is_some() {
                for a in &attempts {
                    eprintln!(
                        "  try {step}: {} tokens, mean {:.2}, loop/sparse/unlikely {:?}",
                        a.tokens.len(),
                        a.mean(),
                        faults(a)
                    );
                }
            }
            if let Some(good) = attempts.iter().filter(sound).max_by(|a, b| better(a, b)) {
                return Ok(good.tokens.clone());
            }
            // Nothing sound yet: remember the text with the least serious fault, then the
            // likeliest.
            for a in attempts {
                let key = |a: &Attempt| {
                    let (looped, sparse, _) = faults(a);
                    (!looped, !sparse, a.mean())
                };
                if fallback.as_ref().is_none_or(|f| key(&a) > key(f)) {
                    fallback = Some(a);
                }
            }
        }
        Ok(fallback.map(|a| a.tokens).unwrap_or_default())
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
            // A token that begins with a space begins a word.
            let mut text: Vec<u8> = Vec::new();
            for (i, t) in run.iter().enumerate() {
                let bytes = &self.vocab[t.id as usize];
                let at = bounds[i].unwrap_or(start);
                let next = bounds[i + 1].unwrap_or(end);
                if bytes.first() == Some(&b' ') || i == 0 {
                    text.clear();
                    out.push(TimedWord {
                        start_s: at,
                        end_s: next,
                        text: String::new(),
                    });
                }
                text.extend_from_slice(bytes);
                let last = out.last_mut().expect("pushed above");
                last.end_s = next;
                last.text = String::from_utf8_lossy(&text).trim().to_string();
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
    /// words. `go_on` is told before every window how much of the audio is done, from 0 to
    /// 1, and stops the transcription by returning false.
    pub fn transcribe(
        &mut self,
        samples: &[f32],
        language: Option<&str>,
        go_on: &mut dyn FnMut(f64) -> bool,
    ) -> Result<(String, Vec<TimedWord>)> {
        let ts_begin = self.special.ts_begin;
        let mut language: Option<String> = language.map(|l| l.to_string());
        let mut words = Vec::new();
        // Where somebody sings, in steps of 50 ms: what is not far below the loud parts.
        let step = SAMPLE_RATE / 20;
        let power: Vec<f32> = samples
            .chunks(step)
            .map(|c| c.iter().map(|x| x * x).sum::<f32>() / c.len() as f32)
            .collect();
        let mut sorted = power.clone();
        sorted.sort_unstable_by(f32::total_cmp);
        let loud = sorted.get(sorted.len() * 95 / 100).copied().unwrap_or(0.0);
        let floor = loud * 10f32.powf(-SUNG_BELOW_LOUD_DB / 10.0);
        let mut seek = 0;
        // As whisper.cpp: less than a second is not worth a window, and the model makes
        // up text for it.
        while seek == 0 || seek + SAMPLE_RATE < samples.len() {
            if !go_on(seek as f64 / samples.len().max(1) as f64) {
                bail!("cancelled");
            }
            let window = &samples[seek..(seek + WINDOW_SAMPLES).min(samples.len())];
            let window_s = window.len() as f64 / SAMPLE_RATE as f64;
            let audio = self.encode(window)?;
            let code = match &language {
                Some(code) => code.clone(),
                None => self.detect_language(&[window])?,
            };
            let token = *self
                .special
                .languages
                .get(&code)
                .ok_or_else(|| anyhow!("Whisper does not know the language {code}"))?;
            language = Some(code);
            let sung = |until_s: f64| {
                let from = seek / step;
                let to = (from + (until_s / 0.05) as usize).min(power.len());
                power[from.min(to)..to]
                    .iter()
                    .filter(|p| **p > floor)
                    .count() as f64
                    * 0.05
            };
            let mut tokens = self.decode_window(&audio, token, &sung)?;

            // The next window starts at the last time the model wrote: what follows it was
            // cut off by the end of the window, or the model stopped early, which it does
            // on sung text; either way that audio is read again. (When a text ends on a
            // time, OpenAI's code and whisper.cpp skip to the next 30 s instead.)
            let mut advance = WINDOW_SAMPLES;
            if let Some(i) = tokens.iter().rposition(|t| t.id >= ts_begin) {
                let at = (tokens[i].id - ts_begin) as f64 * TIME_STEP_S;
                if at >= 1.0 && at < window_s {
                    advance = (at * SAMPLE_RATE as f64) as usize;
                    tokens.truncate(i + 1);
                }
            }
            let offset = seek as f64 / SAMPLE_RATE as f64;
            if std::env::var_os("WHISPER_DEBUG").is_some() {
                let text: String = tokens
                    .iter()
                    .map(|t| match self.vocab.get(t.id as usize) {
                        Some(bytes) => String::from_utf8_lossy(bytes).into_owned(),
                        None => format!("<{:.2}>", (t.id - ts_begin) as f64 * TIME_STEP_S),
                    })
                    .collect();
                eprintln!(
                    "window at {offset:.1}s, {window_s:.1}s long, goes on {:.1}s later: {text}",
                    advance as f64 / SAMPLE_RATE as f64
                );
            }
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
    }
}
