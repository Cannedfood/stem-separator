use std::path::Path;

use anyhow::{Result, anyhow};
use flacenc::component::BitRepr;
use flacenc::error::Verify;

use crate::AudioBuffer;

/// The file format stems are stored in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StemFormat {
    Flac,
    Wav,
    Mp3,
    Ogg,
}

/// The bit rates the lossy formats are offered in, in kbit/s for a stereo file.
const BIT_RATES: [u32; 9] = [48, 64, 80, 96, 128, 160, 192, 256, 320];
pub const DEFAULT_BIT_RATE: u32 = 192;

impl StemFormat {
    /// In the order they are offered.
    pub const ALL: [Self; 4] = [Self::Flac, Self::Wav, Self::Ogg, Self::Mp3];

    /// The format a stored setting stands for; unknown values mean the default, FLAC.
    pub fn from_setting(value: &str) -> Self {
        let value = value.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|f| f.id() == value)
            .unwrap_or(Self::Flac)
    }

    /// The setting value, which is also the file extension.
    pub fn id(self) -> &'static str {
        match self {
            Self::Flac => "flac",
            Self::Wav => "wav",
            Self::Mp3 => "mp3",
            Self::Ogg => "ogg",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Flac => "FLAC",
            Self::Wav => "WAV",
            Self::Mp3 => "MP3",
            Self::Ogg => "Ogg Vorbis",
        }
    }

    /// The bit rates the format is offered in; none for a lossless one. An MP3 file
    /// below 64 kbit/s has no room for the tag that says how long the audio is, and the
    /// stems would not line up.
    pub fn bit_rates(self) -> &'static [u32] {
        match self {
            Self::Flac | Self::Wav => &[],
            Self::Ogg => &BIT_RATES,
            Self::Mp3 => &BIT_RATES[1..],
        }
    }

    /// The offered bit rate nearest to `kbps`, for a setting that names another.
    pub fn bit_rate(self, kbps: u32) -> u32 {
        self.bit_rates()
            .iter()
            .copied()
            .min_by_key(|rate| rate.abs_diff(kbps))
            .unwrap_or(DEFAULT_BIT_RATE)
    }

    /// Whether the format has a bit rate to choose.
    pub fn is_lossy(self) -> bool {
        matches!(self, Self::Mp3 | Self::Ogg)
    }

    /// What the format is like, with `kbps` as the bit rate of the lossy ones.
    pub fn note(self, kbps: u32) -> String {
        let kbps = self.bit_rate(kbps);
        match self {
            Self::Flac => {
                "Lossless, about half the size of WAV. Opens in every audio program.".into()
            }
            Self::Wav => {
                "Lossless and uncompressed: the largest files, readable by anything.".into()
            }
            Self::Mp3 => format!("Lossy, {kbps} kbit/s: small files that play everywhere."),
            Self::Ogg => format!(
                "Lossy, about {kbps} kbit/s: small files, better quality than MP3 at that size."
            ),
        }
    }

    /// Size on disk compared to FLAC, as a rough factor for estimates.
    pub fn relative_size(self, kbps: u32) -> f64 {
        match self {
            Self::Flac => 1.0,
            Self::Wav => 2.0,
            // A FLAC stem is somewhere around 770 kbit/s.
            Self::Mp3 | Self::Ogg => f64::from(self.bit_rate(kbps)) / 768.0,
        }
    }
}

/// Writes `audio` to `path` in the given format; `kbps` is the bit rate of a lossy one.
#[profiling::function]
pub fn write_stem(path: &Path, audio: &AudioBuffer, format: StemFormat, kbps: u32) -> Result<()> {
    match format {
        StemFormat::Flac => write_flac(path, audio),
        StemFormat::Wav => write_wav(path, audio),
        StemFormat::Mp3 => write_mp3(path, audio, kbps),
        StemFormat::Ogg => write_ogg(path, audio, kbps),
    }
}

fn save(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)?;
    Ok(())
}

fn to_i16(samples: &[f32]) -> impl Iterator<Item = i16> + '_ {
    samples
        .iter()
        .map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16)
}

/// Writes a 16-bit PCM WAV file. Samples are clipped to [-1, 1].
#[profiling::function]
pub fn write_wav(path: &Path, audio: &AudioBuffer) -> Result<()> {
    let data_len = audio.samples.len() * 2;
    let riff_len = u32::try_from(36 + data_len).map_err(|_| anyhow!("too long for a WAV file"))?;
    let channels = audio.channels as u16;
    let mut out = Vec::with_capacity(44 + data_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&audio.sample_rate.to_le_bytes());
    out.extend_from_slice(&(audio.sample_rate * channels as u32 * 2).to_le_bytes());
    out.extend_from_slice(&(channels * 2).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    for s in to_i16(&audio.samples) {
        out.extend_from_slice(&s.to_le_bytes());
    }
    save(path, &out)
}

/// Writes an MP3 file with LAME at a constant bit rate: the offered one nearest to `kbps`.
///
/// The file starts with a LAME tag that states the encoder delay and padding, so a decoder
/// that honours it (symphonia does) returns exactly the frames that went in, and the stems
/// stay aligned with each other and with the tempo map.
#[profiling::function]
pub fn write_mp3(path: &Path, audio: &AudioBuffer, kbps: u32) -> Result<()> {
    use mp3lame_encoder::{Bitrate, Builder, FlushGap, InterleavedPcm, MonoPcm, Quality, VbrMode};

    let rate = match StemFormat::Mp3.bit_rate(kbps) {
        64 => Bitrate::Kbps64,
        80 => Bitrate::Kbps80,
        96 => Bitrate::Kbps96,
        128 => Bitrate::Kbps128,
        160 => Bitrate::Kbps160,
        192 => Bitrate::Kbps192,
        256 => Bitrate::Kbps256,
        _ => Bitrate::Kbps320,
    };

    if audio.channels > 2 {
        return Err(anyhow!("MP3 holds at most two channels"));
    }
    fn err<E: std::fmt::Debug>(what: &'static str) -> impl Fn(E) -> anyhow::Error {
        move |e| anyhow!("mp3 {what}: {e:?}")
    }
    let mut builder = Builder::new().ok_or_else(|| anyhow!("mp3: no encoder"))?;
    builder
        .set_num_channels(audio.channels as u8)
        .map_err(err("channels"))?;
    builder
        .set_sample_rate(audio.sample_rate)
        .map_err(err("sample rate"))?;
    // LAME would lower the sample rate at a low bit rate: the stems keep the one they have.
    builder
        .set_output_sample_rate(std::num::NonZeroU32::new(audio.sample_rate))
        .map_err(err("output sample rate"))?;
    builder
        .set_vbr_mode(VbrMode::Off)
        .map_err(err("vbr mode"))?;
    builder.set_brate(rate).map_err(err("bit rate"))?;
    builder
        .set_quality(Quality::NearBest)
        .map_err(err("quality"))?;
    builder.set_to_write_vbr_tag(true).map_err(err("vbr tag"))?;
    let mut encoder = builder.build().map_err(err("setup"))?;

    let pcm: Vec<i16> = to_i16(&audio.samples).collect();
    let mut data = Vec::new();
    // A few seconds at a time, so that the output buffer stays small.
    for chunk in pcm.chunks(audio.channels * 65536) {
        data.reserve(mp3lame_encoder::max_required_buffer_size(
            chunk.len() / audio.channels,
        ));
        if audio.channels == 2 {
            encoder.encode_to_vec(InterleavedPcm(chunk), &mut data)
        } else {
            encoder.encode_to_vec(MonoPcm(chunk), &mut data)
        }
        .map_err(err("encode"))?;
    }
    data.reserve(mp3lame_encoder::max_required_buffer_size(0));
    encoder
        .flush_to_vec::<FlushGap>(&mut data)
        .map_err(err("flush"))?;

    // LAME left an empty frame at the start of the audio for its tag, which is only complete
    // now: it holds the encoder delay and padding. Fill it in.
    let start = encoder.id3v2_tag_size();
    let mut tag = Vec::with_capacity(encoder.lame_tag_size());
    if encoder.lame_tag_size() > 0 {
        encoder
            .lame_tag_encode_to_vec(&mut tag)
            .ok_or_else(|| anyhow!("mp3: could not write the LAME tag"))?;
    }
    data.get_mut(start..start + tag.len())
        .ok_or_else(|| anyhow!("mp3: no room for the LAME tag"))?
        .copy_from_slice(&tag);
    save(path, &data)
}

/// Writes an Ogg Vorbis file with a variable bit rate that aims at the offered one nearest
/// to `kbps`.
#[profiling::function]
pub fn write_ogg(path: &Path, audio: &AudioBuffer, kbps: u32) -> Result<()> {
    use std::num::{NonZeroU8, NonZeroU32};
    use vorbis_rs::{VorbisBitrateManagementStrategy, VorbisEncoderBuilder};

    let err = |e| anyhow!("ogg: {e}");
    let rate = NonZeroU32::new(audio.sample_rate).ok_or_else(|| anyhow!("ogg: no sample rate"))?;
    let channels = u8::try_from(audio.channels)
        .ok()
        .and_then(NonZeroU8::new)
        .ok_or_else(|| anyhow!("ogg: unsupported channel count"))?;
    // A fixed serial number: the same audio always gives the same file.
    let mut builder = VorbisEncoderBuilder::new_with_serial(rate, channels, Vec::new(), 1);
    let target = NonZeroU32::new(StemFormat::Ogg.bit_rate(kbps) * 1000)
        .ok_or_else(|| anyhow!("ogg: no bit rate"))?;
    builder.bitrate_management_strategy(VorbisBitrateManagementStrategy::Vbr {
        target_bitrate: target,
    });
    let mut encoder = builder.build().map_err(err)?;
    let mut planar = vec![Vec::with_capacity(4096); audio.channels];
    for chunk in audio.samples.chunks(audio.channels * 4096) {
        for (c, plane) in planar.iter_mut().enumerate() {
            plane.clear();
            plane.extend(chunk.iter().skip(c).step_by(audio.channels));
        }
        encoder.encode_audio_block(&planar).map_err(err)?;
    }
    let out = encoder.finish().map_err(err)?;
    save(path, &out)
}

/// Writes a 16-bit FLAC file. Samples are clipped to [-1, 1].
///
/// The audio is padded with silence to a whole number of FLAC blocks (at most 4095 extra
/// frames): symphonia, which reads the files back, rejects flacenc streams that end in a
/// short block.
#[profiling::function]
pub fn write_flac(path: &Path, audio: &AudioBuffer) -> Result<()> {
    let mut pcm: Vec<i32> = audio
        .samples
        .iter()
        .map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i32)
        .collect();
    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|e| anyhow!("flac config: {e:?}"))?;
    let block = config.block_size * audio.channels;
    pcm.resize(pcm.len().div_ceil(block) * block, 0);
    let source = flacenc::source::MemSource::from_samples(
        &pcm,
        audio.channels,
        16,
        audio.sample_rate as usize,
    );
    let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|e| anyhow!("flac encode: {e:?}"))?;
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|e| anyhow!("flac write: {e:?}"))?;
    save(path, sink.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flac_roundtrip_through_decoder() {
        let frames = 10_000;
        let samples: Vec<f32> = (0..frames)
            .flat_map(|i| {
                [
                    (i as f32 * 0.01).sin() * 0.5,
                    (i as f32 * 0.02).cos() * 0.25,
                ]
            })
            .collect();
        let audio = AudioBuffer::new(44100, 2, samples);
        let path = std::env::temp_dir().join(format!("stem-flac-{}.flac", std::process::id()));
        write_flac(&path, &audio).unwrap();
        let back = crate::decode::decode_file(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!((back.sample_rate, back.channels), (44100, 2));
        assert!(back.frames() >= frames && back.frames() < frames + 4096);
        let err = audio
            .samples
            .iter()
            .zip(&back.samples)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(err < 1.0 / 16000.0, "max err {err}");
        assert!(back.samples[frames * 2..].iter().all(|s| *s == 0.0));
    }

    /// Two clicks in silence: easy to find again, whatever the codec does to the level.
    fn clicks() -> (AudioBuffer, [usize; 2]) {
        let frames = 44100 * 2;
        let at = [10_000, 70_001];
        let mut samples = vec![0.0f32; frames * 2];
        for &f in &at {
            for i in 0..40 {
                // About 5.5 kHz: a low bit rate keeps nothing of the highest frequencies.
                let v = if i % 8 < 4 { 0.8 } else { -0.8 };
                samples[(f + i) * 2] = v;
                samples[(f + i) * 2 + 1] = v;
            }
        }
        (AudioBuffer::new(44100, 2, samples), at)
    }

    /// The first frame louder than 0.2 at or after `from`.
    fn onset(audio: &AudioBuffer, from: usize) -> usize {
        (from..audio.frames())
            .find(|&f| audio.samples[f * 2].abs() > 0.2)
            .expect("no click found")
    }

    fn roundtrip(format: StemFormat) -> (AudioBuffer, AudioBuffer, [usize; 2]) {
        roundtrip_at(format, DEFAULT_BIT_RATE)
    }

    fn roundtrip_at(format: StemFormat, kbps: u32) -> (AudioBuffer, AudioBuffer, [usize; 2]) {
        let (audio, at) = clicks();
        let path =
            std::env::temp_dir().join(format!("stem-enc-{}.{}", std::process::id(), format.id()));
        write_stem(&path, &audio, format, kbps).unwrap();
        let back = crate::decode::decode_file(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!((back.sample_rate, back.channels), (44100, 2));
        (audio, back, at)
    }

    #[test]
    fn wav_roundtrip_is_exact() {
        let (audio, back, _) = roundtrip(StemFormat::Wav);
        assert_eq!(back.frames(), audio.frames());
        let err = audio
            .samples
            .iter()
            .zip(&back.samples)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(err < 1.0 / 16000.0, "max err {err}");
    }

    /// Lossy stems must not shift in time: they are mixed with each other and laid over the
    /// tempo map, so a codec delay would be audible and visible.
    #[test]
    fn lossy_formats_keep_length_and_timing() {
        for format in [StemFormat::Mp3, StemFormat::Ogg] {
            for &kbps in format.bit_rates() {
                let (audio, back, at) = roundtrip_at(format, kbps);
                assert_eq!(back.frames(), audio.frames(), "{format:?} {kbps} length");
                for click in at {
                    let found = onset(&back, click.saturating_sub(2000));
                    assert!(
                        // A lossy codec smears a click over a few samples (pre-echo); a
                        // delay of the codec would be hundreds.
                        found.abs_diff(click) <= 8,
                        "{format:?} {kbps}: click at {click} came back at {found}"
                    );
                }
            }
        }
    }

    /// A higher bit rate makes a larger file, in both lossy formats.
    #[test]
    fn bit_rate_sets_the_size() {
        // Noise: something that cannot be stored in less than it is given.
        let mut seed = 1u32;
        let samples: Vec<f32> = (0..44100 * 2 * 4)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 8) as f32 / (1 << 24) as f32 - 0.5
            })
            .collect();
        let audio = AudioBuffer::new(44100, 2, samples);
        for format in [StemFormat::Mp3, StemFormat::Ogg] {
            let size = |kbps| {
                let path = std::env::temp_dir().join(format!(
                    "stem-rate-{}-{kbps}.{}",
                    std::process::id(),
                    format.id()
                ));
                write_stem(&path, &audio, format, kbps).unwrap();
                let size = std::fs::metadata(&path).unwrap().len();
                std::fs::remove_file(&path).ok();
                size
            };
            let (low, high) = (size(96), size(320));
            assert!(
                high > low * 2,
                "{format:?}: {low} bytes at 96, {high} at 320"
            );
            // Four seconds at 96 kbit/s are 48 kB.
            assert!(
                (30_000..80_000).contains(&low),
                "{format:?}: {low} bytes at 96"
            );
        }
        assert_eq!(StemFormat::Ogg.bit_rate(190), 192);
        assert_eq!(StemFormat::Ogg.bit_rate(1000), 320);
        assert_eq!(StemFormat::Ogg.bit_rate(40), 48);
        assert_eq!(StemFormat::Mp3.bit_rate(48), 64);
    }

    #[test]
    fn settings_values() {
        for format in StemFormat::ALL {
            assert_eq!(StemFormat::from_setting(format.id()), format);
        }
        assert_eq!(StemFormat::from_setting(" OGG "), StemFormat::Ogg);
        assert_eq!(StemFormat::from_setting("aiff"), StemFormat::Flac);
    }
}
