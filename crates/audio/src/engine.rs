//! Playback engine: mixes the stems of one song in the audio callback.
//!
//! The UI thread and the audio thread share only atomics plus a small command channel, so the
//! callback never blocks on a lock.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use anyhow::{Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use crossbeam_channel::{Receiver, Sender};

pub const MAX_STEMS: usize = 16;
const NO_SEEK: u64 = u64::MAX;
/// Length of the fades at loop boundaries and on play/pause.
const FADE_S: f64 = 0.004;
/// Time constant of gain smoothing.
const GAIN_SMOOTH_S: f64 = 0.010;

/// Samples that a loader may still be filling in while the audio thread already reads them.
/// Each sample is the bit pattern of an `f32` in an atomic, so both sides stay lock-free and
/// safe; a part that has not been loaded yet reads as silence.
pub struct SharedSamples(Box<[AtomicU32]>);

impl SharedSamples {
    pub fn silent(len: usize) -> Self {
        Self((0..len).map(|_| AtomicU32::new(0)).collect())
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline]
    pub fn get(&self, index: usize) -> f32 {
        f32::from_bits(self.0[index].load(Ordering::Relaxed))
    }

    /// Stores `samples` starting at `offset`; whatever does not fit is dropped.
    pub fn write(&self, offset: usize, samples: &[f32]) {
        for (slot, s) in self.0.iter().skip(offset).zip(samples) {
            slot.store(s.to_bits(), Ordering::Relaxed);
        }
    }

    pub fn to_vec(&self) -> Vec<f32> {
        (0..self.len()).map(|i| self.get(i)).collect()
    }
}

impl From<Vec<f32>> for SharedSamples {
    fn from(samples: Vec<f32>) -> Self {
        Self(
            samples
                .into_iter()
                .map(|s| AtomicU32::new(s.to_bits()))
                .collect(),
        )
    }
}

/// Stems of one song, all stereo interleaved, same length, at the engine's sample rate.
pub struct Song {
    pub sample_rate: u32,
    pub frames: usize,
    pub stems: Vec<SharedSamples>,
}

struct Shared {
    playing: AtomicBool,
    position: AtomicU64,
    seek: AtomicU64,
    loop_on: AtomicBool,
    loop_start: AtomicU64,
    loop_end: AtomicU64,
    gains: [AtomicU32; MAX_STEMS],
    frames: AtomicU64,
}

enum Command {
    Load(Option<Arc<Song>>),
}

/// The part that runs inside the audio callback. Usable without an audio device (tests, export).
pub struct Mixer {
    shared: Arc<Shared>,
    rx: Receiver<Command>,
    /// Old songs are sent back so they are freed off the audio thread.
    trash: Sender<Arc<Song>>,
    song: Option<Arc<Song>>,
    sample_rate: u32,
    pos: u64,
    gains: [f32; MAX_STEMS],
    master: f32,
}

impl Mixer {
    /// Fills `out` (interleaved, `channels` per frame).
    pub fn process(&mut self, out: &mut [f32], channels: usize) {
        while let Ok(cmd) = self.rx.try_recv() {
            match cmd {
                Command::Load(song) => {
                    if let Some(old) = std::mem::replace(&mut self.song, song) {
                        let _ = self.trash.try_send(old);
                    }
                    self.pos = 0;
                    self.master = 0.0;
                    for (i, g) in self.gains.iter_mut().enumerate() {
                        *g = f32::from_bits(self.shared.gains[i].load(Ordering::Relaxed));
                    }
                }
            }
        }
        let seek = self.shared.seek.swap(NO_SEEK, Ordering::AcqRel);
        if seek != NO_SEEK {
            self.pos = seek;
            self.master = 0.0; // fade in at the new position
        }

        let Some(song) = self.song.clone() else {
            out.fill(0.0);
            return;
        };
        let frames = song.frames as u64;
        let n_stems = song.stems.len().min(MAX_STEMS);
        let fade = (FADE_S * self.sample_rate as f64).max(1.0) as f32;
        let master_step = 1.0 / fade;
        let gain_coef = 1.0 - (-1.0 / (GAIN_SMOOTH_S * self.sample_rate as f64)).exp() as f32;
        let mut targets = [0f32; MAX_STEMS];
        for i in 0..n_stems {
            targets[i] = f32::from_bits(self.shared.gains[i].load(Ordering::Relaxed));
        }
        let loop_on = self.shared.loop_on.load(Ordering::Relaxed);
        let loop_start = self.shared.loop_start.load(Ordering::Relaxed).min(frames);
        let loop_end = self.shared.loop_end.load(Ordering::Relaxed).min(frames);
        let looping = loop_on && loop_end > loop_start + 2 * fade as u64;

        for frame in out.chunks_mut(channels) {
            let playing = self.shared.playing.load(Ordering::Relaxed);
            let target = if playing { 1.0 } else { 0.0 };
            if self.master < target {
                self.master = (self.master + master_step).min(1.0);
            } else if self.master > target {
                self.master = (self.master - master_step).max(0.0);
            }
            if !playing && self.master == 0.0 {
                frame.fill(0.0);
                continue;
            }
            if looping && self.pos >= loop_end {
                self.pos = loop_start;
            }
            if self.pos >= frames {
                // End of song: stop and rewind.
                self.shared.playing.store(false, Ordering::Relaxed);
                self.pos = if looping { loop_start } else { 0 };
                self.master = 0.0;
                frame.fill(0.0);
                continue;
            }
            let mut edge = 1.0f32;
            if looping && self.pos >= loop_start {
                let to_end = (loop_end - self.pos) as f32;
                let from_start = (self.pos - loop_start + 1) as f32;
                edge = (to_end / fade).min(from_start / fade).min(1.0);
            }
            let (mut l, mut r) = (0f32, 0f32);
            let idx = self.pos as usize * 2;
            for i in 0..n_stems {
                self.gains[i] += (targets[i] - self.gains[i]) * gain_coef;
                let g = self.gains[i];
                let s = &song.stems[i];
                l += s.get(idx) * g;
                r += s.get(idx + 1) * g;
            }
            let m = self.master * edge;
            l *= m;
            r *= m;
            match frame.len() {
                0 => {}
                1 => frame[0] = (l + r) * 0.5,
                _ => {
                    frame[0] = l;
                    frame[1] = r;
                    frame[2..].fill(0.0);
                }
            }
            self.pos += 1;
        }
        self.shared.position.store(self.pos, Ordering::Relaxed);
    }
}

/// Cloneable handle for controlling playback from any thread.
#[derive(Clone)]
pub struct Transport {
    shared: Arc<Shared>,
    tx: Sender<Command>,
    sample_rate: u32,
}

impl Transport {
    /// Creates a transport and the mixer it controls.
    pub fn new(sample_rate: u32) -> (Self, Mixer, Receiver<Arc<Song>>) {
        let shared = Arc::new(Shared {
            playing: AtomicBool::new(false),
            position: AtomicU64::new(0),
            seek: AtomicU64::new(NO_SEEK),
            loop_on: AtomicBool::new(false),
            loop_start: AtomicU64::new(0),
            loop_end: AtomicU64::new(0),
            gains: std::array::from_fn(|_| AtomicU32::new(1f32.to_bits())),
            frames: AtomicU64::new(0),
        });
        let (tx, rx) = crossbeam_channel::bounded(8);
        let (trash_tx, trash_rx) = crossbeam_channel::bounded(8);
        let mixer = Mixer {
            shared: shared.clone(),
            rx,
            trash: trash_tx,
            song: None,
            sample_rate,
            pos: 0,
            gains: [1.0; MAX_STEMS],
            master: 0.0,
        };
        (
            Self {
                shared,
                tx,
                sample_rate,
            },
            mixer,
            trash_rx,
        )
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Replaces the loaded song (or unloads with `None`). Playback stops and rewinds.
    pub fn load(&self, song: Option<Arc<Song>>) {
        self.shared.playing.store(false, Ordering::Relaxed);
        self.shared.loop_on.store(false, Ordering::Relaxed);
        self.shared.position.store(0, Ordering::Relaxed);
        self.shared.frames.store(
            song.as_ref().map(|s| s.frames as u64).unwrap_or(0),
            Ordering::Relaxed,
        );
        let _ = self.tx.send(Command::Load(song));
    }

    pub fn play(&self) {
        // Starting with a loop set: begin at the loop start unless already inside the loop.
        if self.shared.loop_on.load(Ordering::Relaxed) {
            let pos = self.pending_or_current_frame();
            let (s, e) = (
                self.shared.loop_start.load(Ordering::Relaxed),
                self.shared.loop_end.load(Ordering::Relaxed),
            );
            if pos < s || pos >= e {
                self.seek_frame(s);
            }
        }
        self.shared.playing.store(true, Ordering::Relaxed);
    }

    pub fn pause(&self) {
        self.shared.playing.store(false, Ordering::Relaxed);
    }

    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Relaxed)
    }

    fn pending_or_current_frame(&self) -> u64 {
        match self.shared.seek.load(Ordering::Acquire) {
            NO_SEEK => self.shared.position.load(Ordering::Relaxed),
            pending => pending,
        }
    }

    fn seek_frame(&self, frame: u64) {
        let frame = frame.min(self.shared.frames.load(Ordering::Relaxed));
        self.shared.seek.store(frame, Ordering::Release);
        // Reflect immediately so the UI does not show the old position for one callback.
        self.shared.position.store(frame, Ordering::Relaxed);
    }

    pub fn seek(&self, seconds: f64) {
        self.seek_frame((seconds.max(0.0) * self.sample_rate as f64).round() as u64);
    }

    pub fn position_s(&self) -> f64 {
        self.pending_or_current_frame() as f64 / self.sample_rate as f64
    }

    pub fn duration_s(&self) -> f64 {
        self.shared.frames.load(Ordering::Relaxed) as f64 / self.sample_rate as f64
    }

    /// Sets or clears the loop range (seconds).
    pub fn set_loop(&self, range: Option<(f64, f64)>) {
        match range {
            Some((a, b)) if b > a => {
                let sr = self.sample_rate as f64;
                self.shared
                    .loop_start
                    .store((a.max(0.0) * sr).round() as u64, Ordering::Relaxed);
                self.shared
                    .loop_end
                    .store((b * sr).round() as u64, Ordering::Relaxed);
                self.shared.loop_on.store(true, Ordering::Relaxed);
            }
            _ => self.shared.loop_on.store(false, Ordering::Relaxed),
        }
    }

    /// Sets the linear gain of a stem (0 = silent). Mute/solo are folded into this by the caller.
    pub fn set_gain(&self, stem: usize, gain: f32) {
        if stem < MAX_STEMS {
            self.shared.gains[stem].store(gain.to_bits(), Ordering::Relaxed);
        }
    }
}

/// Effective linear gains for a set of stems: `(gain_db, muted, soloed)` each.
/// If any stem is soloed only soloed stems sound; mute always wins.
pub fn effective_gains(stems: &[(f64, bool, bool)]) -> Vec<f32> {
    let any_solo = stems.iter().any(|s| s.2);
    stems
        .iter()
        .map(|&(db, muted, soloed)| {
            if muted || (any_solo && !soloed) {
                0.0
            } else {
                10f64.powf(db / 20.0) as f32
            }
        })
        .collect()
}

/// Owns the audio output stream.
pub struct Engine {
    transport: Transport,
    trash: Receiver<Arc<Song>>,
    _stream: cpal::Stream,
}

impl Engine {
    pub fn new() -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("no audio output device"))?;
        let supported = device
            .default_output_config()
            .map_err(|e| anyhow!("audio device: {e}"))?;
        let format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let sample_rate = config.sample_rate as u32;
        let channels = config.channels as usize;
        let (transport, mixer, trash) = Transport::new(sample_rate);

        fn build<T: SizedSample + FromSample<f32>>(
            device: &cpal::Device,
            config: cpal::StreamConfig,
            channels: usize,
            mut mixer: Mixer,
        ) -> Result<cpal::Stream> {
            let mut scratch: Vec<f32> = Vec::new();
            let stream = device
                .build_output_stream(
                    config,
                    move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                        scratch.resize(data.len(), 0.0);
                        mixer.process(&mut scratch, channels);
                        for (d, s) in data.iter_mut().zip(&scratch) {
                            *d = T::from_sample(*s);
                        }
                    },
                    |err| eprintln!("audio stream error: {err}"),
                    None,
                )
                .map_err(|e| anyhow!("opening audio stream: {e}"))?;
            Ok(stream)
        }

        let stream = match format {
            SampleFormat::F32 => build::<f32>(&device, config, channels, mixer)?,
            SampleFormat::I16 => build::<i16>(&device, config, channels, mixer)?,
            SampleFormat::I32 => build::<i32>(&device, config, channels, mixer)?,
            SampleFormat::U16 => build::<u16>(&device, config, channels, mixer)?,
            other => return Err(anyhow!("unsupported output sample format {other}")),
        };
        stream
            .play()
            .map_err(|e| anyhow!("starting audio stream: {e}"))?;
        Ok(Self {
            transport,
            trash,
            _stream: stream,
        })
    }

    pub fn transport(&self) -> &Transport {
        &self.transport
    }

    /// Frees songs the audio thread has let go of. Call occasionally from a non-audio thread.
    pub fn collect_garbage(&self) {
        while self.trash.try_recv().is_ok() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 1000;

    /// Stem 0 holds the frame index, stem 1 a constant, so positions can be read from output.
    fn song(frames: usize) -> Arc<Song> {
        let ramp: Vec<f32> = (0..frames).flat_map(|i| [i as f32, i as f32]).collect();
        let ones = vec![1000.0f32; frames * 2];
        Arc::new(Song {
            sample_rate: SR,
            frames,
            stems: vec![ramp.into(), ones.into()],
        })
    }

    fn render(mixer: &mut Mixer, frames: usize) -> Vec<f32> {
        let mut out = vec![0f32; frames * 2];
        mixer.process(&mut out, 2);
        out.chunks(2).map(|f| f[0]).collect()
    }

    #[test]
    fn plays_seeks_and_stops_at_end() {
        let (t, mut m, _trash) = Transport::new(SR);
        t.load(Some(song(500)));
        t.set_gain(1, 0.0);
        assert!(render(&mut m, 10).iter().all(|s| *s == 0.0)); // not playing
        t.play();
        let out = render(&mut m, 100);
        assert_eq!(out[50], 50.0);
        assert!((t.position_s() - 0.1).abs() < 1e-9);
        t.seek(0.4);
        let out = render(&mut m, 50);
        assert_eq!(out[20], 420.0);
        let out = render(&mut m, 100); // runs past the end
        assert_eq!(out[49], 499.0);
        assert_eq!(out[60], 0.0);
        assert!(!t.is_playing());
        assert_eq!(t.position_s(), 0.0);
    }

    #[test]
    fn loops_sample_accurately() {
        let (t, mut m, _trash) = Transport::new(SR);
        t.load(Some(song(1000)));
        t.set_gain(1, 0.0);
        t.set_loop(Some((0.2, 0.3)));
        t.play(); // jumps to the loop start
        let out = render(&mut m, 250);
        assert_eq!(out[50], 250.0);
        assert_eq!(out[150], 250.0); // wrapped once: 100-frame loop
        assert_eq!(out[249], 249.0);
        // the wrap happens exactly at the loop end: last frame before, first frame after
        assert!(out[99] < 300.0 && out[99] > 0.0); // faded copy of frame 299
        assert!(out[100] < 201.0); // faded copy of frame 200
        t.set_loop(None);
        let out = render(&mut m, 100);
        assert_eq!(out[99], 349.0); // continues past the old loop end
    }

    #[test]
    fn gains_mute_and_solo() {
        assert_eq!(
            effective_gains(&[(0.0, false, false), (0.0, true, false)]),
            vec![1.0, 0.0]
        );
        assert_eq!(
            effective_gains(&[(0.0, false, false), (0.0, false, true)]),
            vec![0.0, 1.0]
        );
        assert_eq!(
            effective_gains(&[(0.0, true, true), (0.0, false, false)]),
            vec![0.0, 0.0]
        );
        assert!((effective_gains(&[(-6.0, false, false)])[0] - 0.5012).abs() < 1e-3);

        let (t, mut m, _trash) = Transport::new(SR);
        t.load(Some(song(1000)));
        t.set_gain(0, 0.0);
        t.set_gain(1, 0.5);
        t.play();
        let out = render(&mut m, 200);
        assert!((out[199] - 500.0).abs() < 1.0);
        t.set_gain(1, 0.0);
        let out = render(&mut m, 200);
        assert!(out[0] > 400.0); // smoothed, not stepped
        assert!(out[199].abs() < 1.0);
    }
}
