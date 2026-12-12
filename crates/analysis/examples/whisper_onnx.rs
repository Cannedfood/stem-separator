//! Transcribes a vocal stem the way the app's lyrics step does and prints the lines, without
//! a library: for trying the lyrics model on a file. Needs the model in the models folder
//! (`tools/export/export_whisper.py --install`). `WORD_TIMES=1` also prints every word with its times,
//! `WHISPER_DEBUG=1` what the model wrote for every window.
//!
//!     cargo run --release -p stem-analysis --example whisper_onnx -- <models folder> <vocals file> [language] [--gpu]

use std::path::Path;
use std::time::Instant;

use anyhow::{Result, bail};
use stem_analysis::activity::active_regions;
use stem_analysis::lyrics::{clean_word, load_model, mark_lines, pieces, sung_pieces};
use stem_analysis::spectral::{mono, power_envelope};
use stem_analysis::whisper_onnx::SAMPLE_RATE;
use stem_audio::{AudioBuffer, decode, resample};
use stem_core::store::Word;
use stem_separation::Device;

fn level_db(samples: &[f32]) -> f32 {
    let power = samples.iter().map(|x| x * x).sum::<f32>() / samples.len().max(1) as f32;
    10.0 * power.max(1e-12).log10()
}

/// The vocals at 16 kHz and the pieces of them in which somebody sings.
#[allow(clippy::type_complexity)]
fn sung_audio(file: &str) -> Result<(Vec<f32>, Vec<(f64, f64)>)> {
    let audio = decode::decode_file(Path::new(file))?;
    let samples = resample::resample(
        AudioBuffer::new(audio.sample_rate, 1, mono(&audio)),
        SAMPLE_RATE as u32,
    )
    .samples;
    let duration_s = samples.len() as f64 / SAMPLE_RATE as f64;
    let envelope = power_envelope(&samples, SAMPLE_RATE / 20);
    let all = pieces(&active_regions(&envelope, 0.05), duration_s);
    let range = |(a, b): (f64, f64)| {
        let a = ((a * SAMPLE_RATE as f64) as usize).min(samples.len());
        a..((b * SAMPLE_RATE as f64) as usize).clamp(a, samples.len())
    };
    let levels: Vec<f32> = all.iter().map(|p| level_db(&samples[range(*p)])).collect();
    let sung = sung_pieces(&all, &levels);
    Ok((samples, sung))
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let gpu = args.iter().any(|a| a == "--gpu");
    let args: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    let [dir, file, rest @ ..] = &args[..] else {
        bail!("usage: whisper_onnx <models folder> <vocals file> [language] [--gpu]");
    };
    let mut language = rest.first().map(|l| l.to_string());

    let t = Instant::now();
    let device = if gpu { Device::Gpu } else { Device::Cpu };
    let mut whisper = load_model(Path::new(dir), device)?;
    eprintln!(
        "model loaded in {:.1}s ({})",
        t.elapsed().as_secs_f64(),
        if gpu { "GPU" } else { "CPU" }
    );

    let (samples, sung) = sung_audio(file)?;
    let range = |(a, b): (f64, f64)| {
        let a = ((a * SAMPLE_RATE as f64) as usize).min(samples.len());
        a..((b * SAMPLE_RATE as f64) as usize).clamp(a, samples.len())
    };

    let t = Instant::now();
    if language.is_none() {
        // From the three longest passages: a short one is often no singing at all.
        let mut longest = sung.clone();
        longest.sort_by(|a, b| (b.1 - b.0).total_cmp(&(a.1 - a.0)));
        let passages: Vec<&[f32]> = longest
            .iter()
            .take(3)
            .map(|p| &samples[range(*p)])
            .collect();
        language = Some(whisper.detect_language(&passages)?);
        eprintln!(
            "language {} after {:.1}s",
            language.as_deref().unwrap_or_default(),
            t.elapsed().as_secs_f64()
        );
    }
    let mut words: Vec<Word> = Vec::new();
    for (start_s, end_s) in &sung {
        let piece = &samples[range((*start_s, *end_s))];
        let (code, found) = whisper.transcribe(piece, language.as_deref(), &mut |_| true)?;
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
        eprintln!(
            "  {start_s:.1}–{end_s:.1}s done after {:.1}s",
            t.elapsed().as_secs_f64()
        );
    }
    eprintln!(
        "{} words, language {}, {:.1}s of singing in {:.1}s",
        words.len(),
        language.unwrap_or_default(),
        sung.iter().map(|(a, b)| b - a).sum::<f64>(),
        t.elapsed().as_secs_f64()
    );
    print(words);
    Ok(())
}

fn print(mut words: Vec<Word>) {
    mark_lines(&mut words);
    let mut line = String::new();
    for w in &words {
        if w.line_start && !line.is_empty() {
            println!("{line}");
            line.clear();
        }
        if line.is_empty() {
            line = format!("  {:>6.1}s ", w.start_s);
        }
        line.push(' ');
        line.push_str(&w.text);
    }
    if !line.is_empty() {
        println!("{line}");
    }
    if std::env::var_os("WORD_TIMES").is_some() {
        for w in &words {
            println!("{:.2}\t{:.2}\t{}", w.start_s, w.end_s, w.text);
        }
    }
}
