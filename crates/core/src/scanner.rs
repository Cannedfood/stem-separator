//! Library scan: walks folders, reads tags, fills the store. Idempotent.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::Result;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::tag::Accessor;
use walkdir::WalkDir;

use crate::jobs::JobHandle;
use crate::store::{NewTrack, Store};

pub const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "wav", "ogg", "oga", "m4a", "aac", "aiff", "aif", "opus",
];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScanReport {
    pub found: usize,
    pub added_or_updated: usize,
    pub unchanged: usize,
    pub missing: usize,
    /// Songs whose music file was moved or renamed and that kept their folder.
    pub moved: usize,
    /// Files that could not be read, with the reason. They are skipped, never fatal.
    pub skipped: Vec<(PathBuf, String)>,
}

pub fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| AUDIO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Lists audio files below `folder` (follows no symlinks, ignores unreadable directories).
pub fn find_audio_files(folder: &Path, mut on_found: impl FnMut(usize)) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in WalkDir::new(folder).into_iter().filter_map(|e| e.ok()) {
        if entry.file_type().is_file() && is_audio_file(entry.path()) {
            files.push(entry.into_path());
            on_found(files.len());
        }
    }
    files.sort();
    files
}

fn read_track(path: &Path) -> Result<NewTrack> {
    let md = std::fs::metadata(path)?;
    let mtime = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let tagged = lofty::read_from_path(path)?;
    let props = tagged.properties();
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag());
    let text =
        |v: Option<std::borrow::Cow<'_, str>>| v.map(|s| s.trim().to_string()).unwrap_or_default();
    let mut title = text(tag.and_then(|t| t.title()));
    if title.is_empty() {
        title = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
    }
    Ok(NewTrack {
        path: path.to_path_buf(),
        file_size: md.len(),
        mtime,
        title,
        artist: text(tag.and_then(|t| t.artist())),
        album: text(tag.and_then(|t| t.album())),
        duration_s: props.duration().as_secs_f64(),
        sample_rate: props.sample_rate().unwrap_or(0),
        channels: props.channels().unwrap_or(0) as u32,
    })
}

/// Scans `folders` into the store. Unchanged files (same size and mtime) are not re-read;
/// tracks whose files disappeared are marked missing.
pub fn scan(store: &Store, folders: &[PathBuf], job: &JobHandle) -> Result<ScanReport> {
    let mut report = ScanReport::default();
    let mut per_folder = Vec::new();
    for folder in folders {
        job.set_message(format!("Looking for audio files in {}", folder.display()));
        let base = report.found;
        let files = find_audio_files(folder, |n| {
            if n % 64 == 0 {
                job.set_message(format!("Found {} audio files", base + n));
            }
        });
        report.found += files.len();
        per_folder.push((folder.clone(), files));
        if job.is_cancelled() {
            return Ok(report);
        }
    }

    job.set_total(report.found as u64);
    job.set_done(0);
    // Files the library sees for the first time: one of them may be a song that was moved.
    let mut fresh = Vec::new();
    for (folder, files) in per_folder {
        let mut seen = HashSet::new();
        for path in files {
            if job.is_cancelled() {
                return Ok(report);
            }
            job.set_message(format!(
                "Reading {}",
                path.file_name().unwrap_or_default().to_string_lossy()
            ));
            let unchanged = match (std::fs::metadata(&path), store.track_fingerprint(&path)?) {
                (Ok(md), Some((size, _))) if md.len() == size => {
                    let mtime = md
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
                    store
                        .track_fingerprint(&path)?
                        .map(|(_, m)| Some(m) == mtime.map(|d| d.as_secs() as i64))
                        .unwrap_or(false)
                }
                _ => false,
            };
            if unchanged {
                report.unchanged += 1;
                seen.insert(path);
            } else {
                let known = store.track_fingerprint(&path)?.is_some();
                match read_track(&path).and_then(|t| store.upsert_track(&t)) {
                    Ok(_) => {
                        report.added_or_updated += 1;
                        if !known {
                            fresh.push(path.clone());
                        }
                        seen.insert(path);
                    }
                    Err(e) => report.skipped.push((path, format!("{e:#}"))),
                }
            }
            job.inc(1);
        }
        report.missing += store.mark_missing_except(&folder, &seen)?;
    }
    report.missing += store.mark_missing_outside(folders)?;
    job.set_message("Checking the song folders");
    report.moved = store.reattach_moved(&fresh)?;
    store.fingerprint_songs()?;
    job.set_message(format!(
        "{} songs in library",
        report.found - report.skipped.len()
    ));
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-second WAV file whose samples depend on `seed`, so two files differ in content.
    fn write_wav(path: &Path, seed: u8) {
        let samples: Vec<u8> = (0..8000u32)
            .flat_map(|i| ((i as i16).wrapping_mul(seed as i16 + 1)).to_le_bytes())
            .collect();
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + samples.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes()); // PCM
        wav.extend(1u16.to_le_bytes()); // mono
        wav.extend(8000u32.to_le_bytes());
        wav.extend(16000u32.to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend((samples.len() as u32).to_le_bytes());
        wav.extend(samples);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, wav).unwrap();
    }

    fn library(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("stemsep-scan-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn id_of(store: &Store, title: &str) -> i64 {
        let found = store.search_tracks(title).unwrap();
        assert_eq!(found.len(), 1, "{title}");
        found[0].id
    }

    #[test]
    fn a_moved_file_keeps_its_song_folder() {
        let dir = library("moved");
        let store = Store::open_in_memory().unwrap();
        let job = JobHandle::detached();
        write_wav(&dir.join("one.wav"), 1);
        write_wav(&dir.join("two.wav"), 2);
        let folders = [dir.clone()];
        let report = scan(&store, &folders, &job).unwrap();
        assert_eq!(
            (report.found, report.added_or_updated, report.moved),
            (2, 2, 0)
        );

        // Something is known about "one": it has a folder.
        let one = id_of(&store, "one");
        let folder = store.create_song_folder(one).unwrap();
        store.insert_section(one, "Intro", 0.0, 1.0, 0).unwrap();

        // Moved and renamed while the app was not looking.
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::rename(dir.join("one.wav"), dir.join("sub/uno.wav")).unwrap();
        let report = scan(&store, &folders, &job).unwrap();
        assert_eq!((report.missing, report.moved), (1, 1));
        assert!(store.search_tracks("one").unwrap().is_empty());
        let uno = id_of(&store, "uno");
        assert_eq!(store.song_folder(uno).unwrap(), Some(folder));
        assert_eq!(store.sections(uno).unwrap()[0].name, "Intro");

        // A file with other content at the old place is a new song without a folder.
        write_wav(&dir.join("one.wav"), 3);
        let report = scan(&store, &folders, &job).unwrap();
        assert_eq!(report.moved, 0);
        assert_eq!(store.song_folder(id_of(&store, "one")).unwrap(), None);
        assert_eq!(store.sections(uno).unwrap().len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_folder_from_before_fingerprints_gets_one_and_is_then_found() {
        let dir = library("backfill");
        let store = Store::open_in_memory().unwrap();
        let job = JobHandle::detached();
        write_wav(&dir.join("old.wav"), 4);
        let folders = [dir.clone()];
        scan(&store, &folders, &job).unwrap();
        let old = id_of(&store, "old");
        let folder = store.create_song_folder(old).unwrap();
        // As a version before the fingerprint wrote it.
        let file = folder.join("song.json");
        let mut song: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let source = song["source"].as_object_mut().unwrap();
        source.remove("size");
        source.remove("sha256");
        std::fs::write(&file, song.to_string()).unwrap();
        store.rescan_songs();

        scan(&store, &folders, &job).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"sha256\""), "{text}");

        std::fs::rename(dir.join("old.wav"), dir.join("new.wav")).unwrap();
        let report = scan(&store, &folders, &job).unwrap();
        assert_eq!(report.moved, 1);
        assert_eq!(
            store.song_folder(id_of(&store, "new")).unwrap(),
            Some(folder)
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
