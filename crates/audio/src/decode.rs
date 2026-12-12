use std::fs::File;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Timestamp;

use crate::AudioBuffer;

/// File extensions the scanner treats as audio.
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "wav", "ogg", "oga", "m4a", "aac", "aiff", "aif", "opus",
];

/// Decodes an audio file packet by packet.
pub struct Decoder {
    format: Box<dyn symphonia::core::formats::FormatReader>,
    decoder: Box<dyn symphonia::core::codecs::audio::AudioDecoder>,
    track_id: u32,
    scratch: Vec<f32>,
    /// Known once the first packet was decoded (0 before that, unless the header says so).
    pub sample_rate: u32,
    pub channels: usize,
    /// Length in frames, when the container states it.
    pub total_frames: Option<u64>,
    /// Which frame of the file the samples of the last `next_chunk` began at.
    pub chunk_frame: u64,
    decoded_any: bool,
}

impl Decoder {
    #[profiling::function]
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let format = symphonia::default::get_probe()
            .probe(
                &hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| anyhow!("unsupported format: {e}"))?;
        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| anyhow!("no audio track"))?;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(|| anyhow!("no audio codec parameters"))?;
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(|e| anyhow!("unsupported codec: {e}"))?;
        Ok(Self {
            track_id: track.id,
            sample_rate: params.sample_rate.unwrap_or(0),
            channels: params.channels.as_ref().map(|c| c.count()).unwrap_or(0),
            total_frames: track.num_frames,
            format,
            decoder,
            scratch: Vec::new(),
            chunk_frame: 0,
            decoded_any: false,
        })
    }

    /// Moves to a packet at or before `frame`: the next chunks start there (see
    /// `chunk_frame`) and lead up to it. Fails for a file that cannot be sought in.
    #[profiling::function]
    pub fn seek(&mut self, frame: u64) -> Result<()> {
        self.format
            .seek(
                SeekMode::Accurate,
                SeekTo::Timestamp {
                    ts: Timestamp::new(frame as i64),
                    track_id: self.track_id,
                },
            )
            .map_err(|e| anyhow!("seek error: {e}"))?;
        self.decoder.reset();
        Ok(())
    }

    /// Appends the next packet's interleaved samples to `out`. `Ok(false)` at the end of the file.
    /// A packet may hold no samples (the first one after a seek in some formats).
    #[profiling::function]
    pub fn next_chunk(&mut self, out: &mut Vec<f32>) -> Result<bool> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return Ok(false),
                Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(false);
                }
                Err(e) if !self.decoded_any => return Err(anyhow!("read error: {e}")),
                Err(_) => return Ok(false),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(buf) => {
                    // Frames the encoder added in front are cut off by the decoder.
                    self.chunk_frame =
                        (packet.pts.get() + packet.trim_start.get() as i64).max(0) as u64;
                    self.sample_rate = buf.spec().rate();
                    self.channels = buf.spec().channels().count();
                    self.scratch.resize(buf.samples_interleaved(), 0.0);
                    buf.copy_to_slice_interleaved(&mut self.scratch);
                    out.extend_from_slice(&self.scratch);
                    self.decoded_any = true;
                    return Ok(true);
                }
                Err(Error::DecodeError(_)) => continue,
                Err(e) if !self.decoded_any => return Err(anyhow!("decode error: {e}")),
                Err(_) => return Ok(false),
            }
        }
    }
}

/// Decodes a whole audio file into memory.
#[profiling::function]
pub fn decode_file(path: &Path) -> Result<AudioBuffer> {
    let mut decoder = Decoder::open(path)?;
    let mut samples = Vec::new();
    while decoder.next_chunk(&mut samples)? {}
    if decoder.channels == 0 || decoder.sample_rate == 0 || samples.is_empty() {
        return Err(anyhow!("file contains no audio"));
    }
    Ok(AudioBuffer::new(
        decoder.sample_rate,
        decoder.channels,
        samples,
    ))
}
