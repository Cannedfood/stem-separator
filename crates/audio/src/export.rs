//! Writes some of a song's stems to new audio files: mixed into one, or one file each.
//!
//! What comes out is what those stems sound like in the song view: each at its volume, only
//! the chosen time range, at the chosen speed and pitch. The stems are read from their files
//! at the files' own sample rate, one after the other, so only one stem (and the mix) is in
//! memory at a time. The files written are stereo, 16 bit where the format has a bit depth.
//!
//! A mixdown is the sum of what the same export writes as separate files, as long as speed
//! and pitch are left alone. With a changed speed or pitch the mix is stretched as a whole,
//! as the playback does it, and separate files are stretched each on its own: the method
//! (`stretch.rs`) moves its windows to fit the signal, so the two differ slightly.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

use crate::AudioBuffer;
use crate::decode::Decoder;
use crate::encode::{StemFormat, write_stem};
use crate::resample::resample;
use crate::stretch::Stretcher;

/// One stem to export.
#[derive(Clone, Debug)]
pub struct ExportStem {
    /// For error messages.
    pub name: String,
    /// The stem's audio file.
    pub path: PathBuf,
    /// Linear volume: 1 leaves the stem as it is.
    pub gain: f32,
}

/// Where the audio goes.
#[derive(Clone, Debug)]
pub enum Target {
    /// All stems mixed into this file.
    Mixdown(PathBuf),
    /// A file for each stem, in the order of the stems.
    Separate(Vec<PathBuf>),
}

#[derive(Clone, Debug)]
pub struct Export {
    pub stems: Vec<ExportStem>,
    /// The part of the song to export, in seconds; the whole song without one.
    pub range_s: Option<(f64, f64)>,
    /// How fast the song moves (1 = as recorded) and its frequency ratio (1 = as recorded).
    pub speed: f64,
    pub pitch: f64,
    pub format: StemFormat,
    /// The bit rate of a lossy format, in kbit/s.
    pub kbps: u32,
    pub target: Target,
}

/// What an export wrote.
#[derive(Clone, Debug, Default)]
pub struct Exported {
    pub files: Vec<PathBuf>,
    /// Some of the audio was louder than a file can hold and was cut off at full scale.
    pub clipped: bool,
}

/// Runs an export. `progress` is told how far it is (0 to 1) and stops it by returning an
/// error, which is passed on; files written until then stay.
#[profiling::function]
pub fn export(export: &Export, progress: &mut dyn FnMut(f32) -> Result<()>) -> Result<Exported> {
    if export.stems.is_empty() {
        bail!("no tracks chosen");
    }
    if let Target::Separate(files) = &export.target
        && files.len() != export.stems.len()
    {
        bail!("a file name is needed for each track");
    }
    let stretching = (export.speed - 1.0).abs() > 1e-4 || (export.pitch - 1.0).abs() > 1e-4;
    let n = export.stems.len() as f32;
    let mut done = Exported::default();
    let mut rate = 0u32;
    // The mix so far, stereo; as long as the longest stem read.
    let mut mix: Vec<f32> = Vec::new();

    for (i, stem) in export.stems.iter().enumerate() {
        let separate = matches!(export.target, Target::Separate(_));
        // Reading is most of the work of a mixdown and about half of that of a separate file.
        let (from, share) = match separate {
            true => (i as f32 / n, 0.5 / n),
            false => (0.7 * i as f32 / n, 0.7 / n),
        };
        let (stem_rate, mut samples) =
            read_stem(stem, export.range_s, &mut |f| progress(from + share * f))
                .with_context(|| format!("reading the {} track", stem.name))?;
        // A file of its own keeps the rate of what it was made from. In a mix, a track at
        // another rate than the first (the original recording next to stems made at the
        // model's rate) is brought to that one.
        if separate || rate == 0 {
            rate = stem_rate;
        } else if stem_rate != rate {
            samples = resample(AudioBuffer::new(stem_rate, 2, samples), rate).samples;
        }
        for s in &mut samples {
            *s *= stem.gain;
        }
        match &export.target {
            Target::Mixdown(_) => {
                if mix.len() < samples.len() {
                    mix.resize(samples.len(), 0.0);
                }
                for (m, s) in mix.iter_mut().zip(&samples) {
                    *m += s;
                }
            }
            Target::Separate(files) => {
                let from = from + share;
                if stretching {
                    samples = stretch(&samples, rate, export.speed, export.pitch, &mut |f| {
                        progress(from + 0.6 * share * f)
                    })?;
                }
                progress(from + 0.6 * share)?;
                write(
                    &files[i],
                    rate,
                    samples,
                    (export.format, export.kbps),
                    &mut done,
                )?;
            }
        }
    }
    if let Target::Mixdown(file) = &export.target {
        if stretching {
            mix = stretch(&mix, rate, export.speed, export.pitch, &mut |f| {
                progress(0.7 + 0.2 * f)
            })?;
        }
        progress(0.9)?;
        write(file, rate, mix, (export.format, export.kbps), &mut done)?;
    }
    progress(1.0)?;
    Ok(done)
}

#[profiling::function]
fn write(
    path: &Path,
    rate: u32,
    samples: Vec<f32>,
    (format, kbps): (StemFormat, u32),
    done: &mut Exported,
) -> Result<()> {
    if samples.is_empty() {
        bail!("there is no audio in that part of the song");
    }
    done.clipped |= samples.iter().any(|s| s.abs() > 1.0);
    write_stem(path, &AudioBuffer::new(rate, 2, samples), format, kbps)
        .with_context(|| format!("writing {}", path.display()))?;
    done.files.push(path.to_path_buf());
    Ok(())
}

/// A stem's file as stereo samples at the file's sample rate, which is returned too. With a
/// range, exactly that part: silence where the file has ended before it.
#[profiling::function]
fn read_stem(
    stem: &ExportStem,
    range_s: Option<(f64, f64)>,
    progress: &mut dyn FnMut(f32) -> Result<()>,
) -> Result<(u32, Vec<f32>)> {
    let mut decoder = Decoder::open(&stem.path)?;
    let mut chunk = Vec::new();
    let mut out = Vec::new();
    // The range in frames, known once the sample rate is.
    let mut frames: Option<(usize, usize)> = None;
    // Frames of the file read so far.
    let mut at = 0usize;
    loop {
        chunk.clear();
        if !decoder.next_chunk(&mut chunk)? {
            break;
        }
        let channels = decoder.channels;
        if channels == 0 || decoder.sample_rate == 0 {
            bail!("file contains no audio");
        }
        let rate = decoder.sample_rate as f64;
        let (first, end) = *frames.get_or_insert_with(|| match range_s {
            Some((a, b)) => {
                let first = (a.max(0.0) * rate).round() as usize;
                (first, first + ((b - a).max(0.0) * rate).round() as usize)
            }
            None => (0, usize::MAX),
        });
        let got = chunk.len() / channels;
        // The part of this chunk that is inside the range.
        let (a, b) = (first.clamp(at, at + got) - at, end.clamp(at, at + got) - at);
        for frame in chunk[a * channels..b * channels].chunks_exact(channels) {
            out.push(frame[0]);
            out.push(frame[if channels > 1 { 1 } else { 0 }]);
        }
        at += got;
        if at >= end {
            break;
        }
        let total = match decoder.total_frames {
            Some(total) => (total as usize).min(end),
            None => end,
        };
        progress((at as f32 / total.max(1) as f32).min(1.0))?;
    }
    if decoder.sample_rate == 0 {
        return Err(anyhow!("file contains no audio"));
    }
    if let Some((first, end)) = frames.filter(|_| range_s.is_some()) {
        out.resize((end - first) * 2, 0.0);
    }
    Ok((decoder.sample_rate, out))
}

/// Stereo samples at another speed and pitch: `1 / speed` times as long.
#[profiling::function]
fn stretch(
    samples: &[f32],
    rate: u32,
    speed: f64,
    pitch: f64,
    progress: &mut dyn FnMut(f32) -> Result<()>,
) -> Result<Vec<f32>> {
    // What the playback allows (`Transport::set_speed_and_pitch`).
    let (speed, pitch) = (speed.clamp(0.25, 2.0), pitch.clamp(0.5, 2.0));
    let frames = samples.len() / 2;
    let out_frames = (frames as f64 / speed).round() as usize;
    let mut source = |p: i64| match usize::try_from(p) {
        Ok(p) if p < frames => [samples[p * 2], samples[p * 2 + 1]],
        _ => [0.0; 2],
    };
    let mut stretcher = Stretcher::new(rate);
    stretcher.reset(0);
    let mut out = Vec::with_capacity(out_frames * 2);
    for i in 0..out_frames {
        let (frame, _) = stretcher.next(speed, pitch, None, &mut source);
        out.extend_from_slice(&frame);
        if i % 32768 == 0 {
            progress(i as f32 / out_frames as f32)?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::decode_file;
    use crate::encode::write_wav;

    const SR: u32 = 44100;
    /// One step of a 16-bit sample.
    const STEP: f32 = 1.0 / 32767.0;

    /// A folder of its own for one test, removed when the test ends.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("stem-export-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    /// A stem file with a tone of its own, different in the two channels.
    fn stem(dir: &Dir, name: &str, freq: f32, frames: usize) -> ExportStem {
        let samples = (0..frames)
            .flat_map(|i| {
                let t = i as f32 / SR as f32;
                [
                    (std::f32::consts::TAU * freq * t).sin() * 0.2,
                    (std::f32::consts::TAU * freq * 1.5 * t).sin() * 0.1,
                ]
            })
            .collect();
        let path = dir.file(&format!("{name}.wav"));
        write_wav(&path, &AudioBuffer::new(SR, 2, samples)).unwrap();
        ExportStem {
            name: name.to_string(),
            path,
            gain: 1.0,
        }
    }

    fn three_stems(dir: &Dir, frames: usize) -> Vec<ExportStem> {
        let mut stems = vec![
            stem(dir, "vocals", 440.0, frames),
            stem(dir, "drums", 97.0, frames),
            stem(dir, "bass", 55.0, frames),
        ];
        stems[1].gain = 0.5;
        stems[2].gain = 1.5;
        stems
    }

    fn run(export: &Export) -> Exported {
        super::export(export, &mut |_| Ok(())).unwrap()
    }

    fn separate_files(dir: &Dir, stems: &[ExportStem], format: StemFormat) -> Vec<PathBuf> {
        stems
            .iter()
            .map(|s| dir.file(&format!("out {}.{}", s.name, format.id())))
            .collect()
    }

    fn largest_difference(a: &[f32], b: &[f32]) -> f32 {
        assert_eq!(a.len(), b.len());
        a.iter()
            .zip(b)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max)
    }

    fn read(path: &Path) -> AudioBuffer {
        decode_file(path).unwrap()
    }

    /// The original recording may have another rate and channel count than the stems.
    #[test]
    fn a_track_at_another_rate_is_mixed_at_the_rate_of_the_first() {
        let dir = Dir::new("rates");
        let stems = stem(&dir, "vocals", 440.0, SR as usize);
        // Mono at half the rate, as long in seconds.
        let tone = (0..SR as usize / 2)
            .map(|i| (std::f32::consts::TAU * 110.0 * i as f32 / (SR / 2) as f32).sin() * 0.2)
            .collect();
        let path = dir.file("original.wav");
        write_wav(&path, &AudioBuffer::new(SR / 2, 1, tone)).unwrap();
        let original = ExportStem {
            name: "original".to_string(),
            path,
            gain: 1.0,
        };
        let mut export = Export {
            stems: vec![stems.clone(), original.clone()],
            range_s: None,
            speed: 1.0,
            pitch: 1.0,
            format: StemFormat::Wav,
            kbps: 192,
            target: Target::Mixdown(dir.file("mix.wav")),
        };
        run(&export);
        let mix = read(&dir.file("mix.wav"));
        assert_eq!(
            (mix.sample_rate, mix.channels, mix.frames()),
            (SR, 2, SR as usize)
        );
        // Both tones are in it, at the pitch they have.
        let strength = |freq: f32| {
            let (mut re, mut im) = (0f32, 0f32);
            for (i, f) in mix.samples.chunks(2).enumerate() {
                let phase = std::f32::consts::TAU * freq * i as f32 / SR as f32;
                re += f[0] * phase.cos();
                im += f[0] * phase.sin();
            }
            re.hypot(im) / mix.frames() as f32
        };
        assert!(strength(440.0) > 0.08 && strength(110.0) > 0.08);
        assert!(strength(220.0) < 0.01);
        // A file each: every one at the rate of what it was made from.
        let files = vec![dir.file("a.wav"), dir.file("b.wav")];
        export.target = Target::Separate(files.clone());
        run(&export);
        assert_eq!(read(&files[0]).sample_rate, SR);
        assert_eq!(read(&files[1]).sample_rate, SR / 2);
    }

    #[test]
    fn a_mixdown_is_the_sum_of_the_separate_files() {
        let dir = Dir::new("sum");
        let frames = SR as usize;
        let stems = three_stems(&dir, frames);
        let mut export = Export {
            stems: stems.clone(),
            range_s: None,
            speed: 1.0,
            pitch: 1.0,
            format: StemFormat::Wav,
            kbps: 192,
            target: Target::Separate(separate_files(&dir, &stems, StemFormat::Wav)),
        };
        let separate = run(&export);
        assert_eq!(separate.files.len(), 3);
        assert!(!separate.clipped);

        export.target = Target::Mixdown(dir.file("mix.wav"));
        let mixdown = run(&export);
        assert_eq!(mixdown.files, vec![dir.file("mix.wav")]);
        let mix = read(&mixdown.files[0]);
        assert_eq!(
            (mix.sample_rate, mix.channels, mix.frames()),
            (SR, 2, frames)
        );

        let mut sum = vec![0.0f32; frames * 2];
        for (file, stem) in separate.files.iter().zip(&stems) {
            let one = read(file);
            assert_eq!(
                (one.sample_rate, one.channels, one.frames()),
                (SR, 2, frames)
            );
            // Each file is its stem at the stem's volume.
            let source = read(&stem.path);
            let scaled: Vec<f32> = source.samples.iter().map(|s| s * stem.gain).collect();
            assert!(largest_difference(&one.samples, &scaled) <= STEP);
            for (s, o) in sum.iter_mut().zip(&one.samples) {
                *s += o;
            }
        }
        // Every file is rounded to 16 bit on its own: half a step each.
        let diff = largest_difference(&mix.samples, &sum);
        assert!(diff <= 2.0 * STEP, "differs by {} steps", diff / STEP);
        // And the mix is not silence.
        assert!(mix.samples.iter().any(|s| s.abs() > 0.2));
    }

    #[test]
    fn only_the_chosen_range_is_exported() {
        let dir = Dir::new("range");
        let stems = three_stems(&dir, SR as usize * 2);
        let export = Export {
            stems: stems[..2].to_vec(),
            range_s: Some((0.5, 1.25)),
            speed: 1.0,
            pitch: 1.0,
            format: StemFormat::Wav,
            kbps: 192,
            target: Target::Mixdown(dir.file("part.wav")),
        };
        let mix = read(&run(&export).files[0]);
        let (first, frames) = (SR as usize / 2, SR as usize * 3 / 4);
        assert_eq!((mix.channels, mix.frames()), (2, frames));
        let (a, b) = (read(&stems[0].path), read(&stems[1].path));
        let want: Vec<f32> = (first * 2..(first + frames) * 2)
            .map(|i| a.samples[i] + 0.5 * b.samples[i])
            .collect();
        assert!(largest_difference(&mix.samples, &want) <= 1.5 * STEP);
    }

    #[test]
    fn a_range_past_the_end_of_a_stem_is_filled_with_silence() {
        let dir = Dir::new("past");
        let stems = vec![stem(&dir, "vocals", 440.0, SR as usize)];
        let export = Export {
            stems,
            range_s: Some((0.5, 2.0)),
            speed: 1.0,
            pitch: 1.0,
            format: StemFormat::Wav,
            kbps: 192,
            target: Target::Mixdown(dir.file("past.wav")),
        };
        let mix = read(&run(&export).files[0]);
        assert_eq!(mix.frames(), SR as usize * 3 / 2);
        assert!(mix.samples[SR as usize..].iter().all(|s| *s == 0.0));
        assert!(mix.samples[..SR as usize].iter().any(|s| s.abs() > 0.1));
    }

    #[test]
    fn a_mono_stem_and_a_shorter_stem_are_mixed_in() {
        let dir = Dir::new("mono");
        let long = stem(&dir, "drums", 97.0, SR as usize);
        let mono: Vec<f32> = (0..SR as usize / 2)
            .map(|i| (i % 100) as f32 / 500.0)
            .collect();
        let path = dir.file("mono.wav");
        write_wav(&path, &AudioBuffer::new(SR, 1, mono.clone())).unwrap();
        let export = Export {
            stems: vec![
                ExportStem {
                    name: "vocals".into(),
                    path,
                    gain: 1.0,
                },
                long.clone(),
            ],
            range_s: None,
            speed: 1.0,
            pitch: 1.0,
            format: StemFormat::Wav,
            kbps: 192,
            target: Target::Mixdown(dir.file("mix.wav")),
        };
        let mix = read(&run(&export).files[0]);
        let drums = read(&long.path);
        assert_eq!((mix.channels, mix.frames()), (2, SR as usize));
        let want: Vec<f32> = drums
            .samples
            .iter()
            .enumerate()
            .map(|(i, d)| d + mono.get(i / 2).copied().unwrap_or(0.0))
            .collect();
        assert!(largest_difference(&mix.samples, &want) <= 1.5 * STEP);
    }

    #[test]
    fn half_speed_makes_the_files_twice_as_long() {
        let dir = Dir::new("speed");
        let frames = SR as usize;
        let stems = three_stems(&dir, frames);
        let mut export = Export {
            stems: stems.clone(),
            range_s: None,
            speed: 0.5,
            pitch: 2f64.powf(2.0 / 12.0),
            format: StemFormat::Wav,
            kbps: 192,
            target: Target::Mixdown(dir.file("slow.wav")),
        };
        let mix = read(&run(&export).files[0]);
        assert_eq!((mix.channels, mix.frames()), (2, frames * 2));
        assert!(
            mix.samples[frames..frames * 3]
                .iter()
                .any(|s| s.abs() > 0.1)
        );

        export.target = Target::Separate(separate_files(&dir, &stems, StemFormat::Wav));
        for file in run(&export).files {
            assert_eq!(read(&file).frames(), frames * 2);
        }
    }

    #[test]
    fn every_format_is_written_in_stereo_at_the_stems_rate() {
        let dir = Dir::new("formats");
        let frames = SR as usize;
        let stems = three_stems(&dir, frames);
        for format in StemFormat::ALL {
            let file = dir.file(&format!("mix.{}", format.id()));
            let export = Export {
                stems: stems.clone(),
                range_s: None,
                speed: 1.0,
                pitch: 1.0,
                format,
                kbps: 192,
                target: Target::Mixdown(file.clone()),
            };
            run(&export);
            let mix = read(&file);
            assert_eq!((mix.sample_rate, mix.channels), (SR, 2), "{format:?}");
            // FLAC is decoded in whole blocks: a little silence may follow.
            assert!(
                mix.frames() >= frames && mix.frames() < frames + 4096,
                "{format:?}: {} frames",
                mix.frames()
            );
        }
    }

    #[test]
    fn a_mix_louder_than_full_scale_is_reported() {
        let dir = Dir::new("clip");
        let mut stems = three_stems(&dir, 4096);
        stems[0].gain = 6.0;
        let export = Export {
            stems,
            range_s: None,
            speed: 1.0,
            pitch: 1.0,
            format: StemFormat::Wav,
            kbps: 192,
            target: Target::Mixdown(dir.file("loud.wav")),
        };
        assert!(run(&export).clipped);
    }

    #[test]
    fn it_stops_when_told_to_and_says_which_track_cannot_be_read() {
        let dir = Dir::new("stop");
        let stems = three_stems(&dir, SR as usize);
        let mut export = Export {
            stems: stems.clone(),
            range_s: None,
            speed: 1.0,
            pitch: 1.0,
            format: StemFormat::Wav,
            kbps: 192,
            target: Target::Mixdown(dir.file("never.wav")),
        };
        let stopped = super::export(&export, &mut |_| Err(anyhow!("cancelled")));
        // The reason given is passed on, under what was being done.
        assert_eq!(stopped.unwrap_err().root_cause().to_string(), "cancelled");
        assert!(!dir.file("never.wav").exists());

        export.stems[1].path = dir.file("missing.wav");
        let failed = super::export(&export, &mut |_| Ok(())).unwrap_err();
        assert!(format!("{failed:#}").contains("drums"), "{failed:#}");

        export.stems.clear();
        assert!(super::export(&export, &mut |_| Ok(())).is_err());
    }
}
