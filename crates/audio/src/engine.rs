//! Playback engine: mixes the stems of one song in the audio callback.
//!
//! The UI thread and the audio thread share only atomics plus a small command channel, so the
//! callback never blocks on a lock.
//!
//! The metronome is mixed in here too: a short tone at each beat the caller names (it knows
//! the tempo map), and, if asked for when playback starts, a count-in before the song moves.
//!
//! At normal speed and pitch the stems are mixed straight to the output. At any other
//! setting the mix goes through `stretch::Stretcher`; the clicks do not, so they stay sharp.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use anyhow::{Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use crossbeam_channel::{Receiver, Sender};

use crate::cache::StemCache;
use crate::stretch::Stretcher;

pub const MAX_STEMS: usize = 16;
const NO_SEEK: u64 = u64::MAX;
/// Length of the fades at loop boundaries and on play/pause.
const FADE_S: f64 = 0.004;
/// Time constant of gain smoothing.
const GAIN_SMOOTH_S: f64 = 0.010;
/// How long a click of the metronome sounds, and how fast it dies away.
const CLICK_S: f64 = 0.06;
const CLICK_DECAY_S: f64 = 0.012;

/// A beat the metronome clicks on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Click {
    /// Where in the song, in frames at the engine's sample rate.
    pub frame: u64,
    /// The first beat of a bar: a higher tone.
    pub accent: bool,
}

/// A click that is sounding.
#[derive(Clone, Copy)]
struct Voice {
    /// Frames since it started.
    n: u32,
    accent: bool,
}

/// The clicks before the song starts to move.
#[derive(Clone, Copy)]
struct CountIn {
    /// Frames until the song starts.
    left: u64,
    /// Frames until the next click.
    until_click: u64,
    interval: u64,
    first: bool,
}

/// Stems of one song, all stereo, same length, at the engine's sample rate. A stem need
/// not be in memory as a whole (`cache.rs`): the mixer says here where it plays, and the
/// loader keeps the audio around that place ready.
pub struct Song {
    pub sample_rate: u32,
    pub frames: usize,
    pub stems: Vec<StemCache>,
    /// Where the mixer is, in frames.
    at: AtomicU64,
    /// The loop that is on, in frames; no loop if the end is 0.
    loop_start: AtomicU64,
    loop_end: AtomicU64,
}

impl Song {
    pub fn new(sample_rate: u32, frames: usize, stems: Vec<StemCache>) -> Self {
        Self {
            sample_rate,
            frames,
            stems,
            at: AtomicU64::new(0),
            loop_start: AtomicU64::new(0),
            loop_end: AtomicU64::new(0),
        }
    }

    /// Where the song is played, and the loop it goes round in, if any: what the loader
    /// keeps in memory follows from these.
    pub fn playing_at(&self) -> (usize, Option<(usize, usize)>) {
        let end = self.loop_end.load(Ordering::Relaxed) as usize;
        let start = self.loop_start.load(Ordering::Relaxed) as usize;
        (
            self.at.load(Ordering::Relaxed) as usize,
            (end > start).then_some((start, end)),
        )
    }

    pub(crate) fn set_playing_at(&self, at: u64, looped: Option<(u64, u64)>) {
        self.at.store(at, Ordering::Relaxed);
        let (start, end) = looped.unwrap_or((0, 0));
        self.loop_start.store(start, Ordering::Relaxed);
        self.loop_end.store(end, Ordering::Relaxed);
    }

    /// Whether all stems have the frames `first..=last` in memory.
    fn has_frames(&self, first: u64, last: u64) -> bool {
        self.stems
            .iter()
            .all(|stem| stem.has_frames(first as usize, last as usize))
    }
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
    click_on: AtomicBool,
    /// Set by `play_with_count_in`, taken by the mixer: beats to count, and their length.
    count_in_beats: AtomicU32,
    count_in_interval: AtomicU64,
    /// How fast the song moves and its frequency ratio, as `f32` bits; 1 = as recorded.
    speed: AtomicU32,
    pitch: AtomicU32,
}

enum Command {
    Load(Option<Arc<Song>>),
    Clicks(Arc<[Click]>),
}

/// What the audio thread has let go of, to be freed on another thread.
pub struct Garbage {
    songs: Receiver<Arc<Song>>,
    clicks: Receiver<Arc<[Click]>>,
}

impl Garbage {
    #[profiling::function]
    pub fn collect(&self) {
        while self.songs.try_recv().is_ok() {}
        while self.clicks.try_recv().is_ok() {}
    }
}

/// The part that runs inside the audio callback. Usable without an audio device (tests, export).
pub struct Mixer {
    shared: Arc<Shared>,
    rx: Receiver<Command>,
    /// Old songs are sent back so they are freed off the audio thread.
    trash: Sender<Arc<Song>>,
    click_trash: Sender<Arc<[Click]>>,
    song: Option<Arc<Song>>,
    sample_rate: u32,
    pos: u64,
    gains: [f32; MAX_STEMS],
    master: f32,
    /// The beats of the loaded song, by frame.
    clicks: Arc<[Click]>,
    /// The first click at or after the position the mixer expects to play next.
    next_click: usize,
    /// The position the clicks were last looked at for.
    click_last: u64,
    voice: Option<Voice>,
    count_in: Option<CountIn>,
    stretch: Stretcher,
    /// Whether the last frame went through `stretch`.
    stretching: bool,
}

impl Mixer {
    /// The next sample of the click that is sounding, if one is.
    fn click_sample(&mut self) -> f32 {
        let Some(voice) = &mut self.voice else {
            return 0.0;
        };
        let sr = self.sample_rate as f32;
        let t = voice.n as f32 / sr;
        let (freq, level) = if voice.accent {
            (1760.0, 0.5)
        } else {
            (1320.0, 0.35)
        };
        let sample =
            level * (-t / CLICK_DECAY_S as f32).exp() * (std::f32::consts::TAU * freq * t).sin();
        voice.n += 1;
        if t >= CLICK_S as f32 {
            self.voice = None;
        }
        sample
    }

    /// Starts a click if the song has reached the next beat at `pos`.
    fn click_at(&mut self, pos: u64) {
        // Playback moves on by a frame or a few (when sped up); anything else is a seek or
        // a loop going round, and the next beat is looked up again.
        if pos < self.click_last || pos > self.click_last.saturating_add(8) {
            self.next_click = self.clicks.partition_point(|c| c.frame < pos);
        }
        while let Some(click) = self.clicks.get(self.next_click)
            && click.frame <= pos
        {
            self.voice = Some(Voice {
                n: 0,
                accent: click.accent,
            });
            self.next_click += 1;
        }
        self.click_last = pos;
    }

    /// Fills `out` (interleaved, `channels` per frame).
    #[profiling::function]
    pub fn process(&mut self, out: &mut [f32], channels: usize) {
        while let Ok(cmd) = self.rx.try_recv() {
            match cmd {
                Command::Clicks(clicks) => {
                    let old = std::mem::replace(&mut self.clicks, clicks);
                    let _ = self.click_trash.try_send(old);
                    // Look the next click up again.
                    self.click_last = u64::MAX;
                }
                Command::Load(song) => {
                    if let Some(old) = std::mem::replace(&mut self.song, song) {
                        let _ = self.trash.try_send(old);
                    }
                    self.pos = 0;
                    self.master = 0.0;
                    self.count_in = None;
                    self.stretch.reset(0);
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
            self.stretch.reset(seek);
        }

        let Some(song) = self.song.clone() else {
            out.fill(0.0);
            return;
        };
        let beats = self.shared.count_in_beats.swap(0, Ordering::AcqRel);
        if beats > 0 {
            let interval = self.shared.count_in_interval.load(Ordering::Relaxed).max(1);
            self.count_in = Some(CountIn {
                left: beats as u64 * interval,
                until_click: 0,
                interval,
                first: true,
            });
        }
        let click_on = self.shared.click_on.load(Ordering::Relaxed);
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
        let speed = f32::from_bits(self.shared.speed.load(Ordering::Relaxed)) as f64;
        let pitch = f32::from_bits(self.shared.pitch.load(Ordering::Relaxed)) as f64;
        let stretching = (speed - 1.0).abs() > 1e-4 || (pitch - 1.0).abs() > 1e-4;
        if stretching != self.stretching {
            // The stretched signal runs a little behind: start it where the song is, and
            // fade in, as after a seek.
            self.stretching = stretching;
            self.stretch.reset(self.pos);
            self.master = 0.0;
        }
        if stretching {
            // The windows of the stretcher overlap, which smooths the gains already.
            self.gains = targets;
        }
        let gains = targets;
        // How far around the position the stretcher reads.
        let reach = self.sample_rate as u64 / 2;
        // The mixed song at a frame position, for the stretcher: the loop goes round in
        // it, with the same fades at its ends as below.
        let mut source = |p: i64| -> [f32; 2] {
            if p < 0 {
                return [0.0; 2];
            }
            let mut p = p as u64;
            if looping && p >= loop_end {
                p = loop_start + (p - loop_end) % (loop_end - loop_start);
            }
            if p >= frames {
                return [0.0; 2];
            }
            let mut edge = 1.0f32;
            if looping && p >= loop_start {
                let to_end = (loop_end - p) as f32;
                let from_start = (p - loop_start + 1) as f32;
                edge = (to_end / fade).min(from_start / fade).min(1.0);
            }
            let (mut l, mut r) = (0f32, 0f32);
            for (stem, gain) in song.stems.iter().zip(gains).take(n_stems) {
                let [sl, sr] = stem.frame(p as usize).unwrap_or([0.0; 2]);
                l += sl * gain;
                r += sr * gain;
            }
            [l * edge, r * edge]
        };

        for frame in out.chunks_mut(channels) {
            let playing = self.shared.playing.load(Ordering::Relaxed);
            let target = if playing { 1.0 } else { 0.0 };
            if self.master < target {
                self.master = (self.master + master_step).min(1.0);
            } else if self.master > target {
                self.master = (self.master - master_step).max(0.0);
            }
            if !playing && self.count_in.take().is_some() {
                // Paused while counting in: the song has not started, so nothing fades out.
                self.master = 0.0;
                self.voice = None;
            }
            if !playing && self.master == 0.0 {
                frame.fill(0.0);
                continue;
            }
            if let Some(count) = &mut self.count_in {
                // The song waits; only the clicks sound.
                if count.until_click == 0 {
                    self.voice = Some(Voice {
                        n: 0,
                        accent: count.first,
                    });
                    count.first = false;
                    count.until_click = count.interval;
                }
                count.until_click -= 1;
                count.left -= 1;
                if count.left == 0 {
                    self.count_in = None;
                }
                let click = self.click_sample() * self.master;
                match frame.len() {
                    0 => {}
                    1 => frame[0] = click,
                    _ => {
                        frame[0] = click;
                        frame[1] = click;
                        frame[2..].fill(0.0);
                    }
                }
                continue;
            }
            if looping && self.pos >= loop_end {
                self.pos = loop_start;
                if stretching {
                    self.stretch.reset(self.pos);
                }
            }
            // Audio that is not in memory yet (just after a jump, or a slow disk): the song
            // waits for it and then fades in, instead of playing a hole.
            let (first, last) = if stretching {
                (self.pos.saturating_sub(reach), self.pos + reach)
            } else {
                (self.pos, self.pos)
            };
            if self.pos < frames
                && !(song.has_frames(first, last)
                    && (!(stretching && looping)
                        || song.has_frames(loop_start, loop_start + reach)))
            {
                self.master = 0.0;
                frame.fill(0.0);
                continue;
            }
            let (mut l, mut r) = (0f32, 0f32);
            if stretching {
                let looped = looping.then_some((loop_start, loop_end));
                let ([sl, sr], pos) = self.stretch.next(speed, pitch, looped, &mut source);
                self.pos = pos;
                (l, r) = (sl * self.master, sr * self.master);
            }
            if self.pos >= frames {
                // End of song: stop and rewind.
                self.shared.playing.store(false, Ordering::Relaxed);
                self.pos = if looping { loop_start } else { 0 };
                self.master = 0.0;
                self.stretch.reset(self.pos);
                frame.fill(0.0);
                continue;
            }
            if !stretching {
                let mut edge = 1.0f32;
                if looping && self.pos >= loop_start {
                    let to_end = (loop_end - self.pos) as f32;
                    let from_start = (self.pos - loop_start + 1) as f32;
                    edge = (to_end / fade).min(from_start / fade).min(1.0);
                }
                for i in 0..n_stems {
                    self.gains[i] += (targets[i] - self.gains[i]) * gain_coef;
                    let g = self.gains[i];
                    let [sl, sr] = song.stems[i].frame(self.pos as usize).unwrap_or([0.0; 2]);
                    l += sl * g;
                    r += sr * g;
                }
                let m = self.master * edge;
                l *= m;
                r *= m;
            }
            if click_on {
                self.click_at(self.pos);
            }
            // Not faded at the loop boundaries: the beat on a loop's start is heard in full.
            let click = self.click_sample() * self.master;
            l += click;
            r += click;
            match frame.len() {
                0 => {}
                1 => frame[0] = (l + r) * 0.5,
                _ => {
                    frame[0] = l;
                    frame[1] = r;
                    frame[2..].fill(0.0);
                }
            }
            if !stretching {
                self.pos += 1;
            }
        }
        self.shared.position.store(self.pos, Ordering::Relaxed);
        song.set_playing_at(self.pos, looping.then_some((loop_start, loop_end)));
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
    pub fn new(sample_rate: u32) -> (Self, Mixer, Garbage) {
        let shared = Arc::new(Shared {
            playing: AtomicBool::new(false),
            position: AtomicU64::new(0),
            seek: AtomicU64::new(NO_SEEK),
            loop_on: AtomicBool::new(false),
            loop_start: AtomicU64::new(0),
            loop_end: AtomicU64::new(0),
            gains: std::array::from_fn(|_| AtomicU32::new(1f32.to_bits())),
            frames: AtomicU64::new(0),
            click_on: AtomicBool::new(false),
            count_in_beats: AtomicU32::new(0),
            count_in_interval: AtomicU64::new(0),
            speed: AtomicU32::new(1f32.to_bits()),
            pitch: AtomicU32::new(1f32.to_bits()),
        });
        let (tx, rx) = crossbeam_channel::bounded(8);
        let (trash_tx, trash_rx) = crossbeam_channel::bounded(8);
        let (click_trash_tx, click_trash_rx) = crossbeam_channel::bounded(8);
        let mixer = Mixer {
            shared: shared.clone(),
            rx,
            trash: trash_tx,
            click_trash: click_trash_tx,
            song: None,
            sample_rate,
            pos: 0,
            gains: [1.0; MAX_STEMS],
            master: 0.0,
            clicks: Arc::from(Vec::new()),
            next_click: 0,
            click_last: u64::MAX,
            voice: None,
            count_in: None,
            stretch: Stretcher::new(sample_rate),
            stretching: false,
        };
        (
            Self {
                shared,
                tx,
                sample_rate,
            },
            mixer,
            Garbage {
                songs: trash_rx,
                clicks: click_trash_rx,
            },
        )
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Replaces the loaded song (or unloads with `None`). Playback stops and rewinds.
    #[profiling::function]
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

    /// Starts playback after `beats` clicks of the metronome, `interval_s` apart, during
    /// which the song does not move. Pausing ends the count-in.
    pub fn play_with_count_in(&self, beats: u32, interval_s: f64) {
        let interval = (interval_s * self.sample_rate as f64).round().max(1.0) as u64;
        self.shared
            .count_in_interval
            .store(interval, Ordering::Relaxed);
        self.shared.count_in_beats.store(beats, Ordering::Release);
        self.play();
    }

    pub fn pause(&self) {
        self.shared.playing.store(false, Ordering::Relaxed);
        self.shared.count_in_beats.store(0, Ordering::Release);
    }

    /// How fast the song plays (1 = as recorded) and by how many semitones it is moved up
    /// or down. Each leaves the other alone.
    pub fn set_speed_and_pitch(&self, speed: f64, semitones: f64) {
        let ratio = 2f64.powf(semitones / 12.0);
        self.shared
            .speed
            .store((speed.clamp(0.25, 2.0) as f32).to_bits(), Ordering::Relaxed);
        self.shared
            .pitch
            .store((ratio.clamp(0.5, 2.0) as f32).to_bits(), Ordering::Relaxed);
    }

    /// Switches the metronome on or off.
    pub fn set_click(&self, on: bool) {
        self.shared.click_on.store(on, Ordering::Relaxed);
    }

    /// Tells the metronome where the beats of the loaded song are: `(seconds, first beat of
    /// a bar)`, in order.
    #[profiling::function]
    pub fn set_click_track(&self, beats: &[(f64, bool)]) {
        let sr = self.sample_rate as f64;
        let clicks: Vec<Click> = beats
            .iter()
            .filter(|(time, _)| *time >= 0.0)
            .map(|&(time, accent)| Click {
                frame: (time * sr).round() as u64,
                accent,
            })
            .collect();
        let _ = self.tx.send(Command::Clicks(clicks.into()));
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
    trash: Garbage,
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
    #[profiling::function]
    pub fn collect_garbage(&self) {
        self.trash.collect();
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
        Arc::new(Song::new(SR, frames, vec![ramp.into(), ones.into()]))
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
    fn the_metronome_clicks_on_the_beats_and_counts_in() {
        let silent =
            |frames: usize| Arc::new(Song::new(SR, frames, vec![vec![0f32; frames * 2].into()]));
        let loud = |out: &[f32]| out.iter().any(|s| s.abs() > 0.01);
        let (t, mut m, _trash) = Transport::new(SR);
        t.load(Some(silent(1000)));
        t.set_click_track(&[(0.1, true), (0.3, false)]);
        t.play();
        // Off: nothing is heard.
        assert!(!loud(&render(&mut m, 400)));
        t.seek(0.0);
        t.set_click(true);
        let out = render(&mut m, 400);
        assert!(!loud(&out[..100]), "nothing before the first beat");
        assert!(loud(&out[100..160]), "a click on the first beat");
        assert!(!loud(&out[170..300]), "it has died away before the next");
        assert!(loud(&out[300..360]));
        // The accent is the louder one.
        let peak = |s: &[f32]| s.iter().fold(0f32, |a, b| a.max(b.abs()));
        assert!(peak(&out[100..160]) > peak(&out[300..360]));
        // After a seek the next beat is found again.
        t.seek(0.25);
        let out = render(&mut m, 100);
        assert!(!loud(&out[..50]) && loud(&out[50..]));

        // Count-in: two clicks 50 frames apart, during which the song stays where it is.
        t.pause();
        render(&mut m, 100);
        t.seek(0.5);
        t.set_click(false);
        t.play_with_count_in(2, 0.05);
        let out = render(&mut m, 100);
        assert!(loud(&out[..40]) && loud(&out[50..90]));
        assert!((t.position_s() - 0.5).abs() < 1e-9, "the song waited");
        render(&mut m, 100);
        assert!((t.position_s() - 0.6).abs() < 1e-9, "then it plays");
        // Pausing during a count-in ends it.
        t.pause();
        render(&mut m, 100);
        let before = t.position_s();
        t.play_with_count_in(4, 0.05);
        render(&mut m, 20);
        t.pause();
        render(&mut m, 100);
        assert_eq!(t.position_s(), before);
        t.play();
        render(&mut m, 100);
        assert!(
            (t.position_s() - before - 0.1).abs() < 1e-9,
            "no count-in is left"
        );
    }

    #[test]
    fn speed_and_pitch_change_one_without_the_other() {
        let sr = 44100u32;
        let frames = sr as usize * 2;
        let tone: Vec<f32> = (0..frames)
            .flat_map(|i| {
                let s = (std::f32::consts::TAU * 440.0 * i as f32 / sr as f32).sin() * 0.5;
                [s, s]
            })
            .collect();
        let song = Arc::new(Song::new(sr, frames, vec![tone.into()]));
        let frequency = |out: &[f32]| {
            let ups = out.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
            ups as f64 * sr as f64 / out.len() as f64
        };
        let (t, mut m, _trash) = Transport::new(sr);
        t.load(Some(song));
        t.set_click_track(&[(0.25, true), (0.5, false)]);
        t.set_click(true);
        t.set_speed_and_pitch(0.5, 0.0);
        t.play();
        // One second of output is half a second of song, at the pitch it has.
        let out = render(&mut m, sr as usize);
        assert!((t.position_s() - 0.5).abs() < 0.01, "{}", t.position_s());
        // The first beat, at 0.25 s of song, is heard after half a second.
        let click = &out[sr as usize / 2..sr as usize / 2 + 2000];
        let before = &out[sr as usize / 2 - 4000..sr as usize / 2 - 2000];
        let peak = |s: &[f32]| s.iter().fold(0f32, |a, b| a.max(b.abs()));
        assert!(peak(click) > peak(before) + 0.2, "the click is on the beat");
        t.set_click(false);
        let out = render(&mut m, sr as usize);
        assert!((frequency(&out) - 440.0).abs() < 4.0, "{}", frequency(&out));
        // A fourth up at full speed.
        t.seek(0.0);
        t.set_speed_and_pitch(1.0, 5.0);
        let out = render(&mut m, sr as usize);
        assert!((t.position_s() - 1.0).abs() < 0.01, "{}", t.position_s());
        let want = 440.0 * 2f64.powf(5.0 / 12.0);
        assert!((frequency(&out) - want).abs() < 6.0, "{}", frequency(&out));
        // Back to normal: frame for frame again, and the song ends where it ends.
        t.set_speed_and_pitch(1.0, 0.0);
        render(&mut m, 10);
        let at = t.position_s();
        render(&mut m, 1000);
        assert!((t.position_s() - at - 1000.0 / sr as f64).abs() < 1e-9);
        t.set_speed_and_pitch(1.5, 0.0);
        render(&mut m, sr as usize);
        assert!(!t.is_playing(), "the end of the song stops playback");
        assert_eq!(t.position_s(), 0.0);
    }

    #[test]
    fn the_song_waits_for_audio_that_is_not_in_memory() {
        use crate::cache::CHUNK_FRAMES;
        let frames = CHUNK_FRAMES * 3;
        let chunk = |n: usize| -> Vec<f32> {
            (0..CHUNK_FRAMES)
                .flat_map(|i| [(n * CHUNK_FRAMES + i) as f32; 2])
                .collect()
        };
        let stem = StemCache::new(frames, 2);
        stem.put(0, 0, &chunk(0));
        let song = Arc::new(Song::new(SR, frames, vec![stem]));
        let (t, mut m, _trash) = Transport::new(SR);
        t.load(Some(song.clone()));
        t.play();
        let out = render(&mut m, CHUNK_FRAMES + 500);
        assert_eq!(out[CHUNK_FRAMES - 1], (CHUNK_FRAMES - 1) as f32);
        // The second chunk is not there: silence, and the song stays where it is.
        assert!(out[CHUNK_FRAMES..].iter().all(|s| *s == 0.0));
        assert_eq!(t.position_s(), CHUNK_FRAMES as f64 / SR as f64);
        assert!(t.is_playing());
        // The loader is told where the song is.
        assert_eq!(song.playing_at(), (CHUNK_FRAMES, None));
        // Once it is there, the song goes on from the frame it waited at.
        song.stems[0].put(1, 1, &chunk(1));
        let out = render(&mut m, 100);
        assert_eq!(out[50], (CHUNK_FRAMES + 50) as f32);
        // A jump to what is not loaded waits as well, and a loop is passed on.
        t.set_loop(Some((140.0, 150.0)));
        t.seek(140.0);
        let out = render(&mut m, 100);
        assert!(out.iter().all(|s| *s == 0.0));
        assert_eq!(song.playing_at(), (140_000, Some((140_000, 150_000))));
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
