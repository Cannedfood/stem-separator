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
                match read_track(&path).and_then(|t| store.upsert_track(&t)) {
                    Ok(_) => {
                        report.added_or_updated += 1;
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
    job.set_message(format!(
        "{} songs in library",
        report.found - report.skipped.len()
    ));
    Ok(report)
}
