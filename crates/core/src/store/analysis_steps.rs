//! Storing the results of the analysis one step at a time. Every function replaces what an
//! earlier run of the same step stored and leaves the results of the other steps alone, so
//! the steps can run, fail and be cancelled separately.

use anyhow::Result;
use rusqlite::params;

use super::{Beat, Check, Chord, KeyChange, Note, StemActivity, Store};

impl Store {
    /// The detected beats and the main tempo (`None` if no tempo could be fitted).
    pub fn save_beats(&self, track_id: i64, beats: &[Beat], bpm: Option<f64>) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO analysis (track_id, bpm) VALUES (?1, ?2)
             ON CONFLICT (track_id) DO UPDATE SET bpm = excluded.bpm, analyzed_at = unixepoch()",
            params![track_id, bpm],
        )?;
        tx.execute("DELETE FROM beats WHERE track_id = ?1", [track_id])?;
        {
            let mut stmt =
                tx.prepare("INSERT INTO beats (track_id, time_s, downbeat) VALUES (?1, ?2, ?3)")?;
            for b in beats {
                stmt.execute(params![track_id, b.time_s, b.downbeat])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The detected key of the song (empty if none was found) and its tuning.
    pub fn save_key(
        &self,
        track_id: i64,
        key: &str,
        key_confidence: f64,
        tuning_cents: f64,
    ) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO analysis (track_id, key, key_confidence, tuning_cents) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (track_id) DO UPDATE SET key = excluded.key,
                 key_confidence = excluded.key_confidence, tuning_cents = excluded.tuning_cents,
                 analyzed_at = unixepoch()",
            params![track_id, key, key_confidence, tuning_cents],
        )?;
        Ok(())
    }

    /// Loudness and peak of the song, where each stem plays, and what the quality checks
    /// found.
    pub fn save_levels(
        &self,
        track_id: i64,
        loudness_lufs: Option<f64>,
        peak_db: f64,
        activity: &[StemActivity],
        checks: &[Check],
    ) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO analysis (track_id, loudness_lufs, peak_db) VALUES (?1, ?2, ?3)
             ON CONFLICT (track_id) DO UPDATE SET loudness_lufs = excluded.loudness_lufs,
                 peak_db = excluded.peak_db, analyzed_at = unixepoch()",
            params![track_id, loudness_lufs, peak_db],
        )?;
        tx.execute("DELETE FROM stem_activity WHERE track_id = ?1", [track_id])?;
        tx.execute("DELETE FROM checks WHERE track_id = ?1", [track_id])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO stem_activity (track_id, stem, start_s, end_s) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for a in activity {
                stmt.execute(params![track_id, a.stem, a.start_s, a.end_s])?;
            }
            let mut stmt = tx.prepare(
                "INSERT INTO checks (track_id, stem, kind, message) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for c in checks {
                stmt.execute(params![track_id, c.stem, c.kind, c.message])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Replaces all chords of a track with the given ones. Nothing records where a chord
    /// came from: whoever calls this decides that the song's chords may go (the analysis does
    /// so for a song without chords, or when asked to overwrite them).
    pub fn save_chords(&self, track_id: i64, chords: &[Chord]) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM chords WHERE track_id = ?1", [track_id])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO chords (track_id, start_s, end_s, label) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for c in chords {
                stmt.execute(params![track_id, c.start_s, c.end_s, c.label])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The stretches of the song in different keys.
    pub fn save_key_changes(&self, track_id: i64, key_changes: &[KeyChange]) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM key_changes WHERE track_id = ?1", [track_id])?;
        {
            let mut stmt =
                tx.prepare("INSERT INTO key_changes (track_id, start_s, key) VALUES (?1, ?2, ?3)")?;
            for k in key_changes {
                stmt.execute(params![track_id, k.start_s, k.key])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The detected notes (or drum hits) of one stem.
    pub fn save_stem_notes(&self, track_id: i64, stem: &str, notes: &[Note]) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM notes WHERE track_id = ?1 AND stem = ?2",
            params![track_id, stem],
        )?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO notes (track_id, stem, start_s, end_s, pitch, velocity) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for n in notes {
                stmt.execute(params![
                    track_id, stem, n.start_s, n.end_s, n.pitch, n.velocity
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Removes the notes of stems the song no longer has (it was separated again with a
    /// model that has other stems).
    pub fn delete_notes_except(&self, track_id: i64, stems: &[String]) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let stored: Vec<String> = tx
            .prepare("SELECT DISTINCT stem FROM notes WHERE track_id = ?1")?
            .query_map([track_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for stem in stored.iter().filter(|s| !stems.contains(s)) {
            tx.execute(
                "DELETE FROM notes WHERE track_id = ?1 AND stem = ?2",
                params![track_id, stem],
            )?;
        }
        tx.commit()?;
        Ok(())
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
        assert_eq!(a.peak_db, -0.1);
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
