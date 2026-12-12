//! Loads the stems of a song for playback: streamed from disk, one thread per stem.
//!
//! The song is handed out right away with nothing in memory. Each thread then keeps the
//! chunks of its stem ready that the mixer will read next (from where the song is played
//! on, and the start of the loop it goes round in), reading further ahead while there is
//! room, and gives the room of chunks far from there to others. A song that fits into the
//! room it is given ends up in memory as a whole, and its threads end.
//!
//! The waveforms come from a cache file next to each stem. Where that is missing, another
//! thread reads the stem once from start to end to draw it, and writes the cache.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use anyhow::{Result, anyhow};

use crate::cache::{CHUNK_BYTES, CHUNK_FRAMES, StemCache};
use crate::decode::Decoder;
use crate::engine::Song;
use crate::peaks::{Peaks, PeaksBuilder};
use crate::resample::Resampler;

/// Memory for the audio of the open song, all stems together: close to three minutes of
/// four stems. Longer songs, or ones with more stems, are in memory only around where
/// they are played.
pub const CACHE_BYTES: usize = 256 << 20;
/// A stem keeps at least this many chunks, however many stems there are: enough for what
/// is played, the start of a loop, and some reading ahead.
const MIN_CHUNKS: usize = 8;
/// Frames read between two updates of a waveform that is being drawn.
const STEP_FRAMES: usize = 1 << 16;
/// A place this close ahead of where the file was read last is reached by reading on, not
/// by seeking.
const READ_ON_FRAMES: usize = 1 << 15;
/// Frames read before the place that is asked for after a seek, and thrown away: the
/// first ones a decoder of a lossy format gives after a seek are not exact.
const LEAD_IN_FRAMES: usize = 1 << 13;
/// How long a loader thread sleeps when it has nothing to do.
const IDLE: Duration = Duration::from_millis(4);
const NO_CHUNK: usize = usize::MAX;

pub struct LoadedSong {
    pub song: Arc<Song>,
    /// One per stem.
    pub peaks: Vec<Arc<Peaks>>,
}

/// A song whose stems are streamed in the background.
pub struct SongLoad {
    pub song: Arc<Song>,
    stems: Vec<Arc<StemLoad>>,
    shared: Arc<Shared>,
}

struct Shared {
    /// Threads that have not done their first piece of work yet: the first chunk of a
    /// stem, the whole waveform of one.
    remaining: AtomicUsize,
    cancelled: AtomicBool,
    error: Mutex<Option<String>>,
}

impl Shared {
    fn fail(&self, error: &anyhow::Error) {
        let mut first = self.error.lock().unwrap();
        if first.is_none() {
            eprintln!("loading stems: {error:#}");
            *first = Some(format!("{error:#}"));
        }
    }
}

/// Counts a thread's first piece of work as done, once, also when the thread ends early.
struct Pending(Option<Arc<Shared>>);

impl Pending {
    fn done(&mut self) {
        if let Some(shared) = self.0.take() {
            shared.remaining.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.done();
    }
}

struct StemLoad {
    /// Frames of the song (at the song's rate) whose waveform is known.
    drawn: AtomicUsize,
    peaks: Mutex<Arc<Peaks>>,
    /// Bumped whenever `peaks` is replaced.
    peaks_version: AtomicUsize,
}

impl StemLoad {
    fn set_peaks(&self, peaks: Peaks) {
        *self.peaks.lock().unwrap() = Arc::new(peaks);
        self.peaks_version.fetch_add(1, Ordering::Relaxed);
    }
}

impl SongLoad {
    pub fn stem_count(&self) -> usize {
        self.stems.len()
    }

    /// Frames of stem `i` whose waveform is known: all of them when it was cached.
    pub fn loaded_frames(&self, i: usize) -> usize {
        self.stems[i].drawn.load(Ordering::Relaxed)
    }

    /// Share of the waveforms that is known, 0 to 1.
    pub fn fraction(&self) -> f32 {
        let total = self.song.frames * self.stems.len();
        if total == 0 {
            return 1.0;
        }
        (0..self.stems.len())
            .map(|i| self.loaded_frames(i))
            .sum::<usize>() as f32
            / total as f32
    }

    /// The peaks of stem `i` so far: complete from the start when they were cached, growing
    /// as the stem is read otherwise.
    pub fn peaks(&self, i: usize) -> Arc<Peaks> {
        self.stems[i].peaks.lock().unwrap().clone()
    }

    /// Changes whenever [`SongLoad::peaks`] would return something new for stem `i`.
    pub fn peaks_version(&self, i: usize) -> usize {
        self.stems[i].peaks_version.load(Ordering::Relaxed)
    }

    /// Whether the song is ready: the start of every stem is in memory and the waveforms
    /// are complete. The audio keeps being streamed after that, for as long as the song
    /// is in use.
    pub fn is_done(&self) -> bool {
        self.shared.remaining.load(Ordering::Acquire) == 0
    }

    /// The first thing that went wrong reading the stems. What could not be read plays as
    /// silence.
    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().unwrap().clone()
    }

    /// Stops the threads. For a song that is not played any more: what is not in memory
    /// then never arrives.
    pub fn cancel(&self) {
        self.shared.cancelled.store(true, Ordering::Relaxed);
    }
}

/// Appends interleaved samples of `channels` channels to `out` as stereo.
fn push_stereo(out: &mut Vec<f32>, samples: &[f32], channels: usize) -> Result<()> {
    match channels {
        0 => return Err(anyhow!("no channels")),
        1 => out.extend(samples.iter().flat_map(|s| [*s, *s])),
        2 => out.extend_from_slice(samples),
        n => out.extend(samples.chunks_exact(n).flat_map(|f| [f[0], f[1]])),
    }
    Ok(())
}

/// Reads any part of a stem file, as stereo at the file's rate. Parts that follow each
/// other are read without seeking.
struct StemReader {
    path: PathBuf,
    decoder: Decoder,
    /// What was decoded last, from frame `start` of the file on.
    buffer: Vec<f32>,
    start: usize,
    ended: bool,
    scratch: Vec<f32>,
}

impl StemReader {
    fn new(path: PathBuf, decoder: Decoder) -> Self {
        Self {
            path,
            decoder,
            buffer: Vec::new(),
            start: 0,
            ended: false,
            scratch: Vec::new(),
        }
    }

    fn end(&self) -> usize {
        self.start + self.buffer.len() / 2
    }

    /// Forgets what lies before `frame`.
    fn drop_before(&mut self, frame: usize) {
        let n = frame.saturating_sub(self.start).min(self.buffer.len() / 2);
        self.buffer.drain(..n * 2);
        self.start += n;
    }

    /// The frames `[start, start + len)` of the file; fewer where the file ends.
    #[profiling::function]
    fn read(&mut self, start: usize, len: usize) -> Result<&[f32]> {
        let nothing = self.buffer.is_empty();
        if nothing && self.start != start
            || start < self.start
            || start > self.end().saturating_add(READ_ON_FRAMES)
        {
            // Somewhere else: seek to a little before it, or read from the top in a file
            // that cannot be sought in.
            self.buffer.clear();
            self.ended = false;
            let target = start.saturating_sub(LEAD_IN_FRAMES);
            if target == 0 || self.decoder.seek(target as u64).is_err() {
                self.decoder = Decoder::open(&self.path)?;
            }
            self.start = 0;
        }
        while !self.ended && (self.buffer.is_empty() || self.end() < start + len) {
            self.drop_before(start);
            self.scratch.clear();
            if !self.decoder.next_chunk(&mut self.scratch)? {
                self.ended = true;
                break;
            }
            if self.scratch.is_empty() {
                continue;
            }
            if self.buffer.is_empty() {
                self.start = self.decoder.chunk_frame as usize;
            }
            push_stereo(&mut self.buffer, &self.scratch, self.decoder.channels)?;
        }
        self.drop_before(start);
        if self.buffer.is_empty() || self.start > start {
            // Past the end of the file. The next read starts afresh.
            self.buffer.clear();
            self.start = usize::MAX;
            return Ok(&[]);
        }
        let frames = (self.buffer.len() / 2).min(len);
        Ok(&self.buffer[..frames * 2])
    }
}

/// Fills `out` with the song's frames from `start` on: read from the file, and brought to
/// the song's rate where the file has another.
#[profiling::function]
fn render_chunk(
    reader: &mut StemReader,
    resampler: Option<&Resampler>,
    start: usize,
    out: &mut [f32],
) -> Result<()> {
    out.fill(0.0);
    let len = out.len() / 2;
    match resampler {
        None => {
            let samples = reader.read(start, len)?;
            out[..samples.len()].copy_from_slice(samples);
        }
        Some(resampler) => {
            let (first, end) = resampler.input_range(start, len);
            let samples = reader.read(first, end - first)?;
            resampler.render_at(samples, first, 2, start, out);
        }
    }
    Ok(())
}

/// The chunks a stem should have in memory, the most urgent first: where the song is
/// played and what follows, the start of the loop, then on to the end (round the loop,
/// if the song is in one) and what lies before, as far as there is room.
fn wanted(at: usize, looped: Option<(usize, usize)>, chunks: usize, capacity: usize) -> Vec<usize> {
    let mut order = Vec::with_capacity(chunks);
    if chunks == 0 {
        return order;
    }
    let at = at.min(chunks - 1);
    let looped = looped.map(|(first, last)| (first.min(chunks - 1), last.min(chunks - 1)));
    let mut seen = vec![false; chunks];
    let mut push = |chunk: usize| {
        if chunk < chunks && !std::mem::replace(&mut seen[chunk], true) {
            order.push(chunk);
        }
    };
    push(at);
    match looped {
        Some((first, last)) if (first..=last).contains(&at) => {
            if at < last {
                push(at + 1);
            }
            push(first);
            push(at.saturating_sub(1));
            (at..=last).for_each(&mut push);
            (first..at).for_each(&mut push);
            (last..chunks).for_each(&mut push);
            (0..first).rev().for_each(&mut push);
        }
        _ => {
            push(at + 1);
            if let Some((first, _)) = looped {
                // Playing starts at the loop's start.
                push(first);
            }
            push(at.saturating_sub(1));
            (at..chunks).for_each(&mut push);
            (0..at).rev().for_each(&mut push);
        }
    }
    order.truncate(capacity);
    order
}

/// Keeps the chunks of stem `i` in memory that the mixer is about to read, until the song
/// is dropped, the load is cancelled, or the whole stem is in memory.
fn stream_stem(
    song: Weak<Song>,
    i: usize,
    mut reader: StemReader,
    resampler: Option<Resampler>,
    shared: Arc<Shared>,
) {
    let mut pending = Pending(Some(shared.clone()));
    // What each buffer of the cache holds.
    let mut holds: Vec<usize> = Vec::new();
    let mut out = vec![0f32; CHUNK_FRAMES * 2];
    loop {
        if shared.cancelled.load(Ordering::Relaxed) {
            return;
        }
        let Some(song) = song.upgrade() else { return };
        let cache = &song.stems[i];
        holds.resize(cache.capacity(), NO_CHUNK);
        let (at, looped) = song.playing_at();
        let order = wanted(
            at / CHUNK_FRAMES,
            looped.map(|(start, end)| (start / CHUNK_FRAMES, end.saturating_sub(1) / CHUNK_FRAMES)),
            cache.chunks(),
            cache.capacity(),
        );
        let Some(&chunk) = order.iter().find(|chunk| !cache.has(**chunk)) else {
            pending.done();
            if cache.capacity() >= cache.chunks() {
                return; // everything is in memory, and stays
            }
            drop(song);
            std::thread::sleep(IDLE);
            continue;
        };
        // A buffer for it: one that is free, else that of the chunk farthest from where
        // the song is among those not wanted.
        let buffer = match holds.iter().position(|held| *held == NO_CHUNK) {
            Some(free) => free,
            None => {
                let here = at / CHUNK_FRAMES;
                let Some(farthest) = (0..holds.len())
                    .filter(|b| !order.contains(&holds[*b]))
                    .max_by_key(|b| holds[*b].abs_diff(here))
                else {
                    return; // cannot happen: `order` is no longer than `holds`
                };
                cache.release(holds[farthest]);
                farthest
            }
        };
        let start = chunk * CHUNK_FRAMES;
        let len = CHUNK_FRAMES.min(song.frames - start);
        if let Err(e) = render_chunk(&mut reader, resampler.as_ref(), start, &mut out[..len * 2]) {
            // Plays as silence, so the song does not wait for it for ever.
            shared.fail(&e.context(format!("reading {}", reader.path.display())));
            out[..len * 2].fill(0.0);
        }
        cache.put(buffer, chunk, &out[..len * 2]);
        holds[buffer] = chunk;
        pending.done();
    }
}

/// Reads a stem from start to end for its waveform, and caches that next to the file.
#[profiling::function]
fn draw_stem(
    song: Weak<Song>,
    path: &Path,
    resampler: Option<&Resampler>,
    frames: usize,
    stem: &StemLoad,
    shared: &Shared,
) -> Result<()> {
    let mut decoder = Decoder::open(path)?;
    let mut builder: Option<PeaksBuilder> = None;
    let (mut samples, mut scratch) = (Vec::new(), Vec::new());
    let mut read = 0usize;
    loop {
        if shared.cancelled.load(Ordering::Relaxed) || song.strong_count() == 0 {
            return Ok(());
        }
        samples.clear();
        let mut more = true;
        while more && samples.len() / 2 < STEP_FRAMES {
            scratch.clear();
            more = decoder.next_chunk(&mut scratch)?;
            if more {
                push_stereo(&mut samples, &scratch, decoder.channels)?;
            }
        }
        if !samples.is_empty() {
            let builder = builder.get_or_insert_with(|| PeaksBuilder::new(decoder.sample_rate, 2));
            builder.push(&samples);
            read += samples.len() / 2;
            stem.set_peaks(builder.snapshot());
            let drawn = resampler.map(|r| r.out_frames(read)).unwrap_or(read);
            stem.drawn.store(drawn.min(frames), Ordering::Relaxed);
        }
        if !more {
            break;
        }
    }
    stem.drawn.store(frames, Ordering::Relaxed);
    if let Some(builder) = builder {
        // Failing to cache only costs time on the next load.
        builder.snapshot().save_cache(path).ok();
    }
    Ok(())
}

/// Opens the stems and starts streaming them, with the usual room in memory. Returns as
/// soon as the lengths are known.
pub fn start_load(paths: &[PathBuf], sample_rate: u32) -> Result<Arc<SongLoad>> {
    start_load_within(paths, sample_rate, CACHE_BYTES)
}

/// `start_load` with a chosen amount of memory for the audio of all stems together.
#[profiling::function]
pub fn start_load_within(
    paths: &[PathBuf],
    sample_rate: u32,
    cache_bytes: usize,
) -> Result<Arc<SongLoad>> {
    if paths.is_empty() {
        return Err(anyhow!("no stems"));
    }
    // Per stem: the reader, the file's rate and its length in frames at that rate.
    let mut sources = Vec::new();
    for path in paths {
        let mut decoder = Decoder::open(path)?;
        let stated = decoder
            .total_frames
            .filter(|_| decoder.sample_rate != 0 && decoder.channels != 0);
        let total = match stated {
            Some(n) => n as usize,
            None => {
                // The container does not state its length: read through it once.
                let (mut scratch, mut n) = (Vec::new(), 0usize);
                while decoder.next_chunk(&mut scratch)? {
                    n += scratch.len() / decoder.channels.max(1);
                    scratch.clear();
                }
                let (rate, channels) = (decoder.sample_rate, decoder.channels);
                decoder = Decoder::open(path)?;
                (decoder.sample_rate, decoder.channels) = (rate, channels);
                n
            }
        };
        if decoder.sample_rate == 0 || total == 0 {
            return Err(anyhow!("{} contains no audio", path.display()));
        }
        let rate = decoder.sample_rate;
        sources.push((StemReader::new(path.clone(), decoder), rate, total));
    }

    let resampler = |rate: u32| (rate != sample_rate).then(|| Resampler::new(rate, sample_rate));
    let frames = sources
        .iter()
        .map(|(_, rate, total)| match resampler(*rate) {
            Some(r) => r.out_frames(*total),
            None => *total,
        })
        .min()
        .unwrap_or(0);
    let capacity = (cache_bytes / CHUNK_BYTES / sources.len()).max(MIN_CHUNKS);
    let song = Arc::new(Song::new(
        sample_rate,
        frames,
        sources
            .iter()
            .map(|_| StemCache::new(frames, capacity))
            .collect(),
    ));

    let cached: Vec<Option<Peaks>> = paths.iter().map(|p| Peaks::load_cache(p)).collect();
    let to_draw = cached.iter().filter(|c| c.is_none()).count();
    let shared = Arc::new(Shared {
        remaining: AtomicUsize::new(sources.len() + to_draw),
        cancelled: AtomicBool::new(false),
        error: Mutex::new(None),
    });
    let stems: Vec<Arc<StemLoad>> = cached
        .into_iter()
        .map(|cached| {
            Arc::new(StemLoad {
                drawn: AtomicUsize::new(if cached.is_some() { frames } else { 0 }),
                peaks_version: AtomicUsize::new(0),
                peaks: Mutex::new(Arc::new(cached.unwrap_or_default())),
            })
        })
        .collect();

    for (i, (reader, rate, _)) in sources.into_iter().enumerate() {
        if stems[i].drawn.load(Ordering::Relaxed) == 0 {
            let (song, path) = (Arc::downgrade(&song), reader.path.clone());
            let (stem, shared) = (stems[i].clone(), shared.clone());
            let resampler = resampler(rate);
            std::thread::Builder::new()
                .name(format!("stem-waveform-{i}"))
                .spawn(move || {
                    let _pending = Pending(Some(shared.clone()));
                    if let Err(e) =
                        draw_stem(song, &path, resampler.as_ref(), frames, &stem, &shared)
                    {
                        shared.fail(&e.context(format!("reading {}", path.display())));
                    }
                })?;
        }
        let (song, shared) = (Arc::downgrade(&song), shared.clone());
        let resampler = resampler(rate);
        std::thread::Builder::new()
            .name(format!("stem-loader-{i}"))
            .spawn(move || stream_stem(song, i, reader, resampler, shared))?;
    }
    Ok(Arc::new(SongLoad {
        song,
        stems,
        shared,
    }))
}

/// Loads a song into memory as a whole before returning.
#[profiling::function]
pub fn load_song(paths: &[PathBuf], sample_rate: u32) -> Result<LoadedSong> {
    let load = start_load_within(paths, sample_rate, usize::MAX)?;
    while !(load.is_done() && load.song.stems.iter().all(|stem| stem.is_complete())) {
        if let Some(e) = load.error() {
            return Err(anyhow!(e));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    if let Some(e) = load.error() {
        return Err(anyhow!(e));
    }
    Ok(LoadedSong {
        song: load.song.clone(),
        peaks: (0..load.stem_count()).map(|i| load.peaks(i)).collect(),
    })
}

/// Computes and caches the peaks of an audio buffer that was just written to `path`.
#[profiling::function]
pub fn cache_peaks(path: &Path, audio: &crate::AudioBuffer) -> std::io::Result<()> {
    Peaks::compute(audio).save_cache(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AudioBuffer;
    use crate::{decode, encode, resample};

    /// The incremental loader must produce what decoding and resampling in one go does, and
    /// leave a peaks cache behind that the next load picks up.
    #[test]
    fn incremental_load_matches_one_shot() {
        let dir = std::env::temp_dir().join(format!("stem-loader-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stem.flac");
        let samples: Vec<f32> = (0..2 * 200_000u64)
            .map(|n| (((n * 7919) % 2001) as f32 / 2001.0 - 0.5) * 0.8)
            .collect();
        encode::write_flac(&path, &AudioBuffer::new(44100, 2, samples)).unwrap();

        for rate in [44100, 48000] {
            let expect =
                resample::resample(decode::decode_file(&path).unwrap().into_stereo(), rate);
            let loaded = load_song(std::slice::from_ref(&path), rate).unwrap();
            assert_eq!(loaded.song.frames, expect.frames());
            assert_eq!(loaded.song.stems[0].to_vec(), expect.samples);
            assert!(loaded.peaks[0].frames > 0);
        }
        let cached = Peaks::load_cache(&path).expect("peaks are cached after the first load");
        let load = start_load(std::slice::from_ref(&path), 48000).unwrap();
        // Cached peaks are there before any audio is.
        assert_eq!(load.peaks(0).levels, cached.levels);
        load.cancel();
        std::fs::remove_dir_all(&dir).ok();
    }

    fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
        let started = std::time::Instant::now();
        while !ready() {
            assert!(started.elapsed().as_secs() < 30, "waiting for {what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// With little room, any place of a stem that the song is played at comes into memory,
    /// with the samples reading the whole file gives, in every format stems are stored in;
    /// and no more than the room allows is ever there.
    #[test]
    fn streams_any_place_of_a_stem_in_every_format() {
        let dir = std::env::temp_dir().join(format!("stem-stream-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Longer than the room: 14 chunks at the file's rate.
        let frames = CHUNK_FRAMES * 14 - 1234;
        let samples: Vec<f32> = (0..frames)
            .flat_map(|n| {
                let t = n as f32 / 44100.0;
                let s = (t * 440.0 * std::f32::consts::TAU).sin() * (0.2 + 0.1 * (t * 3.0).sin());
                [s, -s * 0.5]
            })
            .collect();
        let audio = AudioBuffer::new(44100, 2, samples);
        for (name, lossy) in [
            ("flac", false),
            ("wav", false),
            ("ogg", true),
            ("mp3", true),
        ] {
            let path = dir.join(format!("stem.{name}"));
            match name {
                "flac" => encode::write_flac(&path, &audio).unwrap(),
                "wav" => encode::write_wav(&path, &audio).unwrap(),
                "ogg" => encode::write_ogg(&path, &audio).unwrap(),
                _ => encode::write_mp3(&path, &audio).unwrap(),
            }
            for rate in [44100, 48000] {
                let expect =
                    resample::resample(decode::decode_file(&path).unwrap().into_stereo(), rate);
                // The least room a stem gets.
                let load = start_load_within(std::slice::from_ref(&path), rate, 0).unwrap();
                let song = load.song.clone();
                let stem = &song.stems[0];
                assert_eq!(song.frames, expect.frames(), "{name} at {rate}");
                assert_eq!(stem.capacity(), MIN_CHUNKS);
                let check = |at: usize, len: usize| {
                    wait_for(name, || stem.has_frames(at, at + len - 1));
                    let mut worst = 0f32;
                    for i in at..at + len {
                        let got = stem.frame(i).unwrap();
                        for c in 0..2 {
                            worst = worst.max((got[c] - expect.samples[i * 2 + c]).abs());
                        }
                    }
                    let limit = if lossy { 2e-3 } else { 0.0 };
                    assert!(
                        worst <= limit,
                        "{name} at {rate}, frame {at}: off by {worst}"
                    );
                };
                check(0, 5000);
                // Jumps forward, back, across a chunk boundary, and to the very end.
                for at in [
                    CHUNK_FRAMES * 11 + 17,
                    CHUNK_FRAMES * 3 - 2500,
                    CHUNK_FRAMES * 7 + 60_000,
                    song.frames - 5000,
                    1000,
                ] {
                    song.set_playing_at(at as u64, None);
                    check(at, 5000);
                    let loaded = (0..stem.chunks()).filter(|c| stem.has(*c)).count();
                    assert!(loaded <= MIN_CHUNKS, "{loaded} chunks in memory");
                }
                // In a loop, its start is kept ready while its end is played.
                let (start, end) = (CHUNK_FRAMES * 2 + 5, CHUNK_FRAMES * 12 + 9);
                song.set_playing_at(end as u64 - 10, Some((start as u64, end as u64)));
                check(end - 10, 10);
                check(start, 5000);
                // Left alone, it reads ahead until the room is used up, and then rests.
                song.set_playing_at(0, None);
                wait_for("reading ahead", || (0..MIN_CHUNKS).all(|c| stem.has(c)));
                assert!(!stem.has(MIN_CHUNKS));
                assert!(load.is_done() && load.error().is_none());
                // The threads end with the song.
                load.cancel();
            }
            Peaks::load_cache(&path).expect("the waveform was drawn and cached");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_most_urgent_chunks_come_first() {
        // Where the song is, what follows, what lies just before; then on to the end.
        assert_eq!(wanted(5, None, 10, 6), [5, 6, 4, 7, 8, 9]);
        assert_eq!(wanted(0, None, 3, 8), [0, 1, 2]);
        assert_eq!(wanted(99, None, 4, 2), [3, 2]);
        // In a loop: its start is wanted right after what is played, and reading goes
        // round it before it goes beyond.
        assert_eq!(wanted(6, Some((4, 6)), 10, 5), [6, 4, 5, 7, 8]);
        assert_eq!(wanted(4, Some((4, 6)), 10, 4), [4, 5, 3, 6]);
        // A loop the song is not in yet: playing will start there.
        assert_eq!(wanted(0, Some((7, 8)), 10, 4), [0, 1, 7, 2]);
    }
}
