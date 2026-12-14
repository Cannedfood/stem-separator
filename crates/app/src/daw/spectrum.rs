//! The spectrum of a track: which frequencies sound when, as a picture under the timeline.
//!
//! It is a spectrogram on a pitch axis (`stem_analysis::spectral::pitch_spectrogram`): low
//! frequencies at the bottom, high ones at the top, every semitone the same height, as the
//! rows of the notes, so that notes can be drawn over it; loud is bright. It is worked out in the background the
//! first time a track shows it, from the track's file, and kept only while the song is
//! open: it takes a second or two and is not worth a file in the song's folder.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use gpui_kit::*;
use stem_analysis::drum_guess::{self, Onsets};
use stem_analysis::spectral::{mono, pitch_spectrogram};
use stem_audio::decode;

use super::LanePaint;

/// The pitches shown, as MIDI notes: from C1 (33 Hz) to about 16.7 kHz, where the cymbals
/// still are.
const LOW: f64 = 24.0;
const HIGH: f64 = 132.0;
/// Rows of the picture per semitone.
const PER_SEMITONE: usize = 2;
/// A column of the picture per this many seconds.
const HOP_S: f64 = 0.01;
/// The window: short for the drums, whose hits it keeps apart in time; long for the rest,
/// whose low notes it tells apart in pitch.
const DRUMS_WINDOW_S: f64 = 0.023;
const WINDOW_S: f64 = 0.093;
/// How far below the loudest value of the track the picture goes black.
const RANGE_DB: f32 = 80.0;
/// Columns per picture: the spectrum of a song is cut into pictures of this width, since
/// the graphics card takes no picture as wide as a whole song.
const TILE: usize = 1024;

/// The pictures of a track's spectrum, in order of time.
pub(super) struct Spectrum {
    tiles: Vec<Arc<RenderImage>>,
    /// Seconds per column.
    hop_s: f64,
    /// The pitch of the bottom row's centre, and the number of rows.
    low: f64,
    rows: usize,
    /// Of the drums: their onsets, which the drum editor guesses hits from.
    pub(super) onsets: Option<Arc<Onsets>>,
}

/// Reads the audio file at `path` and makes its spectrum. Slow: run it in the background.
#[profiling::function]
pub(super) fn compute(path: &Path, drums: bool) -> Result<Spectrum> {
    let audio =
        decode::decode_file(path).with_context(|| format!("decoding {}", path.display()))?;
    let spec = pitch_spectrogram(
        &mono(&audio),
        audio.sample_rate,
        HOP_S,
        if drums { DRUMS_WINDOW_S } else { WINDOW_S },
        (LOW, HIGH),
        PER_SEMITONE,
    );
    let rows = spec.bands;
    drop(audio);
    let onsets = drums.then(|| Arc::new(drum_guess::onsets(&spec)));
    let top = spec.max_db();
    let tiles = (0..spec.frames)
        .step_by(TILE)
        .map(|first| {
            let columns = TILE.min(spec.frames - first);
            let mut pixels = vec![0u8; columns * rows * 4];
            for c in 0..columns {
                for (band, db) in spec.frame(first + c).iter().enumerate() {
                    let level = ((db - top + RANGE_DB) / RANGE_DB).clamp(0.0, 1.0);
                    // The highest band in the top row.
                    let at = ((rows - 1 - band) * columns + c) * 4;
                    pixels[at..at + 4].copy_from_slice(&bgra(level));
                }
            }
            let buffer = image::RgbaImage::from_raw(columns as u32, rows as u32, pixels)
                .expect("the buffer has the size of the picture");
            Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]))
        })
        .collect();
    Ok(Spectrum {
        tiles,
        hop_s: spec.hop_s,
        low: spec.low,
        rows,
        onsets,
    })
}

/// Colour of a level from 0 (silent) to 1 (loudest), as gpui takes pictures: blue, green,
/// red, alpha. From black through purple and red to pale yellow, so that loudness reads
/// as brightness also without telling the colours apart.
fn bgra(level: f32) -> [u8; 4] {
    const STOPS: [[f32; 3]; 6] = [
        [0.0, 0.0, 4.0],
        [59.0, 15.0, 112.0],
        [140.0, 41.0, 129.0],
        [222.0, 73.0, 104.0],
        [254.0, 159.0, 109.0],
        [252.0, 253.0, 191.0],
    ];
    let x = level * (STOPS.len() - 1) as f32;
    let i = (x.floor() as usize).min(STOPS.len() - 2);
    let f = x - i as f32;
    let mix = |c: usize| (STOPS[i][c] + (STOPS[i + 1][c] - STOPS[i][c]) * f) as u8;
    [mix(2), mix(1), mix(0), 255]
}

impl Spectrum {
    /// Draws the part of the spectrum the lane shows. `pitches` are those at the top and the
    /// bottom edge of the lane, to line it up with notes drawn there; without them, all of
    /// it fills the lane.
    pub(super) fn paint(
        &self,
        p: &LanePaint,
        bounds: Bounds<Pixels>,
        pitches: Option<(f32, f32)>,
        window: &mut Window,
    ) {
        let w = f32::from(bounds.size.width);
        // The edges of the picture as pitches: half a row beyond the centres of the outer
        // rows.
        let half_row = 0.5 / PER_SEMITONE as f32;
        let bottom = self.low as f32 - half_row;
        let top = self.low as f32 + (self.rows as f32 - 1.0) / PER_SEMITONE as f32 + half_row;
        let (lane_top, lane_bottom) = pitches.unwrap_or((top, bottom));
        let px_per_semitone = f32::from(bounds.size.height) / (lane_top - lane_bottom).max(0.1);
        let y = bounds.origin.y + px((lane_top - top) * px_per_semitone);
        let height = px((top - bottom) * px_per_semitone);
        for (k, tile) in self.tiles.iter().enumerate() {
            let columns = tile.size(0).width.0 as usize;
            let start_s = (k * TILE) as f64 * self.hop_s - self.hop_s / 2.0;
            let (x0, x1) = (p.x(start_s), p.x(start_s + columns as f64 * self.hop_s));
            if x1 < 0.0 || x0 > w {
                continue;
            }
            let at = Bounds::new(
                point(bounds.origin.x + px(x0), y),
                size(px(x1 - x0), height),
            );
            window
                .paint_image(bounds, at, Corners::default(), tile.clone(), 0, false)
                .ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::bgra;

    #[test]
    fn louder_is_brighter() {
        let brightness = |l: f32| {
            let [b, g, r, _] = bgra(l);
            r as u32 + g as u32 + b as u32
        };
        let mut last = 0;
        for i in 0..=20 {
            let now = brightness(i as f32 / 20.0);
            assert!(now >= last, "at {i}");
            last = now;
        }
        assert_eq!(bgra(0.0), [4, 0, 0, 255]);
        assert_eq!(bgra(1.0), [191, 253, 252, 255]);
    }
}
