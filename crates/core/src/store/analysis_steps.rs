//! Storing the results of the analysis one step at a time. Every function replaces what an
//! earlier run of the same step stored and leaves the results of the other steps alone, so
//! the steps can run, fail and be cancelled separately.
//!
//! All of them need the song's folder to be there and fail without it: a step that was
//! still running when the folder was deleted does not bring it back.

use anyhow::Result;

use super::song_files::{self, BEATS_FILE, BeatsFile, FORMAT, NOTES_FILE, NotesFile};
use crate::drum_kit::KitPiece;

use super::{Beat, Check, Chord, KeyChange, Note, StemActivity, Store};

impl Store {
    /// The detected beats and the main tempo (`None` if no tempo could be fitted).
    #[profiling::function]
    pub fn save_beats(&self, track_id: i64, beats: &[Beat], bpm: Option<f64>) -> Result<()> {
        self.store_results(track_id, |song, dir| {
            let file = BeatsFile {
                format: FORMAT,
                beats: beats.to_vec(),
            };
            song_files::write(&dir.join(BEATS_FILE), &file)?;
            song.analysis.get_or_insert_default().bpm = bpm;
            Ok(())
        })
    }

    /// The detected key of the song (empty if none was found) and its tuning.
    #[profiling::function]
    pub fn save_key(
        &self,
        track_id: i64,
        key: &str,
        key_confidence: f64,
        tuning_cents: f64,
    ) -> Result<()> {
        self.store_results(track_id, |song, _| {
            let a = song.analysis.get_or_insert_default();
            a.key = key.to_string();
            a.key_confidence = key_confidence;
            a.tuning_cents = tuning_cents;
            Ok(())
        })
    }

    /// Loudness and true peak (dBTP) of the song, where each stem plays, and what the quality checks
    /// found.
    #[profiling::function]
    pub fn save_levels(
        &self,
        track_id: i64,
        loudness_lufs: Option<f64>,
        true_peak_db: f64,
        activity: &[StemActivity],
        checks: &[Check],
    ) -> Result<()> {
        self.store_results(track_id, |song, _| {
            let a = song.analysis.get_or_insert_default();
            a.loudness_lufs = loudness_lufs;
            a.peak_db = true_peak_db;
            a.peak_is_true = true;
            song.stem_activity = activity.to_vec();
            song.checks = checks.to_vec();
            Ok(())
        })
    }

    /// Replaces all chords of a track with the given ones. Nothing records where a chord
    /// came from: whoever calls this decides that the song's chords may go (the analysis does
    /// so for a song without chords, or when asked to overwrite them).
    #[profiling::function]
    pub fn save_chords(&self, track_id: i64, chords: &[Chord]) -> Result<()> {
        self.store_results(track_id, |song, _| {
            song.chords.clear();
            for c in chords {
                song.chords.push(Chord {
                    id: song.next_id(),
                    ..c.clone()
                });
            }
            Ok(())
        })
    }

    /// The stretches of the song in different keys.
    #[profiling::function]
    pub fn save_key_changes(&self, track_id: i64, key_changes: &[KeyChange]) -> Result<()> {
        self.store_results(track_id, |song, _| {
            song.key_changes = key_changes.to_vec();
            Ok(())
        })
    }

    /// The notes of one stem: detected, or for the drums drawn by hand.
    #[profiling::function]
    pub fn save_stem_notes(&self, track_id: i64, stem: &str, notes: &[Note]) -> Result<()> {
        self.edit_notes(track_id, |file| {
            file.stems.insert(stem.to_string(), notes.to_vec());
        })
    }

    /// Removes the notes of stems the song no longer has (it was separated again with a
    /// model that has other stems).
    #[profiling::function]
    pub fn delete_notes_except(&self, track_id: i64, stems: &[String]) -> Result<()> {
        self.edit_notes(track_id, |file| {
            file.stems.retain(|stem, _| stems.contains(stem));
            file.kits.retain(|stem, _| stems.contains(stem));
        })
    }

    /// The drum kit of a stem, as [`Self::save_drum_edit`] stored it; `None` until then.
    #[profiling::function]
    pub fn drum_kit(&self, track_id: i64, stem: &str) -> Result<Option<Vec<KitPiece>>> {
        let file: Option<NotesFile> = self.file(track_id, NOTES_FILE)?;
        Ok(file.and_then(|mut f| f.kits.remove(stem)))
    }

    /// The hits of a stem drawn by hand, and its kit, in place of the stem's earlier ones.
    #[profiling::function]
    pub fn save_drum_edit(
        &self,
        track_id: i64,
        stem: &str,
        kit: &[KitPiece],
        hits: &[Note],
    ) -> Result<()> {
        self.edit_notes(track_id, |file| {
            file.stems.insert(stem.to_string(), hits.to_vec());
            file.kits.insert(stem.to_string(), kit.to_vec());
        })
    }

    fn edit_notes(&self, track_id: i64, f: impl FnOnce(&mut NotesFile)) -> Result<()> {
        self.store_results(track_id, |_, dir| {
            let path = dir.join(NOTES_FILE);
            let mut file: NotesFile = song_files::read(&path)?.unwrap_or_default();
            let before = file.clone();
            f(&mut file);
            if file != before || !path.exists() {
                file.format = FORMAT;
                song_files::write(&path, &file)?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;

    fn store_with_track() -> (Store, i64) {
        let s = Store::open_in_memory().unwrap();
        let id = s
            .upsert_track(&NewTrack {
                path: "/music/a.mp3".into(),
                title: "A".into(),
                ..Default::default()
            })
            .unwrap();
        s.create_song_folder(id).unwrap();
        (s, id)
    }

    #[test]
    fn steps_leave_each_other_alone() {
        let (s, id) = store_with_track();
        assert!(s.analysis(id).unwrap().is_none());
        s.save_key(id, "A minor", 0.3, -12.0).unwrap();
        let beats = [
            Beat {
                time_s: 0.5,
                downbeat: true,
            },
            Beat {
                time_s: 1.0,
                downbeat: false,
            },
        ];
        s.save_beats(id, &beats, Some(120.0)).unwrap();
        let activity = [StemActivity {
            stem: "bass".into(),
            start_s: 1.0,
            end_s: 2.0,
        }];
        let checks = [Check {
            stem: "vocals".into(),
            kind: "clipping".into(),
            message: "clipped".into(),
        }];
        s.save_levels(id, Some(-9.5), -0.1, &activity, &checks)
            .unwrap();
        let a = s.analysis(id).unwrap().unwrap();
        assert_eq!(a.key, "A minor");
        assert_eq!(a.tuning_cents, -12.0);
        assert_eq!(a.bpm, Some(120.0));
        assert_eq!(a.loudness_lufs, Some(-9.5));
        assert_eq!((a.peak_db, a.peak_is_true), (-0.1, true));
        assert_eq!(s.beats(id).unwrap(), beats);
        assert_eq!(s.stem_activity(id).unwrap(), activity);
        assert_eq!(s.checks(id).unwrap(), checks);

        // A second run of one step replaces its own results only.
        s.save_beats(id, &beats[..1], None).unwrap();
        s.save_levels(id, None, -3.0, &[], &[]).unwrap();
        let a = s.analysis(id).unwrap().unwrap();
        assert_eq!((a.bpm, a.loudness_lufs, a.peak_db), (None, None, -3.0));
        assert_eq!(a.key, "A minor");
        assert_eq!(s.beats(id).unwrap().len(), 1);
        assert!(s.checks(id).unwrap().is_empty());
    }

    #[test]
    fn notes_are_stored_per_stem() {
        let (s, id) = store_with_track();
        let note = |pitch| Note {
            stem: String::new(),
            start_s: 1.0,
            end_s: 2.0,
            pitch,
            velocity: 0.8,
        };
        s.save_stem_notes(id, "bass", &[note(40), note(43)])
            .unwrap();
        s.save_stem_notes(id, "vocals", &[note(64)]).unwrap();
        s.save_stem_notes(id, "guitar", &[note(52)]).unwrap();
        s.save_stem_notes(id, "bass", &[note(41)]).unwrap();
        let notes = s.notes(id).unwrap();
        let of = |stem: &str| -> Vec<u8> {
            notes
                .iter()
                .filter(|n| n.stem == stem)
                .map(|n| n.pitch)
                .collect()
        };
        assert_eq!(of("bass"), [41]);
        assert_eq!(of("vocals"), [64]);
        s.delete_notes_except(id, &["bass".to_string(), "vocals".to_string()])
            .unwrap();
        let notes = s.notes(id).unwrap();
        assert_eq!(notes.len(), 2);
        assert!(notes.iter().all(|n| n.stem != "guitar"));

        let keys = [KeyChange {
            start_s: 0.0,
            key: "C major".into(),
        }];
        s.save_key_changes(id, &keys).unwrap();
        s.save_key_changes(id, &keys).unwrap();
        assert_eq!(s.key_changes(id).unwrap(), keys);
    }
}
