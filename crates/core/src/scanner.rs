//! Library scan: walks folders, reads tags, fills the store. Idempotent.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::Result;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::PictureType;
use lofty::tag::{Accessor, ItemKey};
use walkdir::WalkDir;

use crate::covers;
use crate::jobs::JobHandle;
use crate::store::{NewTrack, Store, song_files};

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
/// Song folders are passed over: the stems in them are not music of the library, wherever
/// the stems dir is (by default it is in the library folder, and it may be the library
/// folder itself).
#[profiling::function]
pub fn find_audio_files(folder: &Path, mut on_found: impl FnMut(usize)) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let walk = WalkDir::new(folder)
        .into_iter()
        .filter_entry(|e| !(e.file_type().is_dir() && song_files::is_song_folder(e.path())));
    for entry in walk.filter_map(|e| e.ok()) {
        if entry.file_type().is_file() && is_audio_file(entry.path()) {
            files.push(entry.into_path());
            on_found(files.len());
        }
    }
    files.sort();
    files
}

#[profiling::function]
fn read_track(path: &Path, covers_dir: &Path) -> Result<NewTrack> {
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
    // The cover: the front cover inside the file, else any picture in it, else the
    // album's picture lying next to the file.
    let embedded = tag.and_then(|t| {
        let pictures = t.pictures();
        pictures
            .iter()
            .find(|p| p.pic_type() == PictureType::CoverFront)
            .or(pictures.first())
    });
    let cover = match embedded {
        Some(picture) => covers::store_cover(covers_dir, picture.data()),
        None => covers::folder_cover(path)
            .and_then(|file| std::fs::read(file).ok())
            .and_then(|picture| covers::store_cover(covers_dir, &picture)),
    };
    Ok(NewTrack {
        album_artist: tag
            .and_then(|t| t.get_string(ItemKey::AlbumArtist))
            .map(|s| s.trim().to_string())
            .unwrap_or_default(),
        track_no: tag.and_then(|t| t.track()).unwrap_or(0),
        disc_no: tag.and_then(|t| t.disk()).unwrap_or(0),
        year: tag
            .and_then(|t| t.date())
            .map(|d| d.year as u32)
            .unwrap_or(0),
        genre: text(tag.and_then(|t| t.genre())),
        cover: cover.unwrap_or_default(),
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
#[profiling::function]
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
                match read_track(&path, store.covers_dir()).and_then(|t| store.upsert_track(&t)) {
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
    store.prune_covers()?;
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
        let dir = std::env::temp_dir().join(format!("stem-scan-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn png(shade: u8) -> Vec<u8> {
        let image = image::RgbImage::from_pixel(300, 300, image::Rgb([shade, 20, 20]));
        let mut out = std::io::Cursor::new(Vec::new());
        image.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn tags_and_covers_are_read() {
        use lofty::config::WriteOptions;
        use lofty::picture::{MimeType, Picture};
        use lofty::tag::{Tag, TagExt, TagType};

        let music = library("tags");
        // A file with everything in its tags, the cover included.
        let tagged = music.join("album/02 tagged.wav");
        write_wav(&tagged, 1);
        let mut tag = Tag::new(TagType::Id3v2);
        tag.set_title("Second Song".into());
        tag.set_artist("The Band".into());
        tag.set_album("The Album".into());
        tag.set_genre("Folk".into());
        tag.set_track(2);
        tag.set_disk(1);
        tag.insert_text(ItemKey::AlbumArtist, "Various".into());
        tag.insert_text(ItemKey::RecordingDate, "1994-05-01".into());
        tag.push_picture(
            Picture::unchecked(png(200))
                .pic_type(PictureType::CoverFront)
                .mime_type(MimeType::Png)
                .build(),
        );
        tag.save_to_path(&tagged, WriteOptions::default()).unwrap();
        // A file without tags in a folder with a cover picture, and one with neither.
        write_wav(&music.join("other/plain.wav"), 2);
        std::fs::write(music.join("other/cover.png"), png(90)).unwrap();
        write_wav(&music.join("bare.wav"), 3);

        let store = Store::open_in_memory().unwrap();
        scan(&store, std::slice::from_ref(&music), &JobHandle::detached()).unwrap();
        let t = &store.search_tracks("second").unwrap()[0];
        assert_eq!(
            (t.artist.as_str(), t.album.as_str(), t.album_artist.as_str()),
            ("The Band", "The Album", "Various")
        );
        assert_eq!((t.track_no, t.disc_no, t.year), (2, 1, 1994));
        assert_eq!(t.genre, "Folk");
        let embedded = t.cover.clone().expect("the cover inside the file");
        assert!(embedded.is_file());
        let plain = &store.search_tracks("plain").unwrap()[0];
        let beside = plain.cover.clone().expect("the cover next to the file");
        assert!(beside.is_file() && beside != embedded);
        assert_eq!(store.search_tracks("bare").unwrap()[0].cover, None);

        // A cover nothing uses any more goes with the next scan.
        std::fs::remove_dir_all(music.join("other")).unwrap();
        scan(&store, std::slice::from_ref(&music), &JobHandle::detached()).unwrap();
        assert!(embedded.is_file() && !beside.is_file());
        std::fs::remove_dir_all(store.covers_dir()).ok();
        std::fs::remove_dir_all(music).ok();
    }

    fn id_of(store: &Store, title: &str) -> i64 {
        let found = store.search_tracks(title).unwrap();
        assert_eq!(found.len(), 1, "{title}");
        found[0].id
    }

    #[test]
    fn stems_in_a_library_folder_are_not_music_of_the_library() {
        use crate::settings::LibraryFolder;
        let dir = library("stems-inside");
        // The stems dir in the library folder, as it is by default, and a library folder
        // that is its own stems dir.
        let (inside, same) = (dir.join("inside"), dir.join("same"));
        let folders = [
            LibraryFolder::new(&inside),
            LibraryFolder {
                path: same.clone(),
                stems_dir: Some(same.clone()),
            },
        ];
        let store = Store::open(&dir.join("cache/library.db"), &folders).unwrap();
        let job = JobHandle::detached();
        for (library, seed) in [(&inside, 1), (&same, 2)] {
            std::fs::create_dir_all(library.join("album")).unwrap();
            write_wav(&library.join("album/song.wav"), seed);
        }
        let paths = [inside.clone(), same.clone()];
        assert_eq!(scan(&store, &paths, &job).unwrap().found, 2);
        let tracks = store.search_tracks("").unwrap();
        let mut stems = Vec::new();
        for (i, track) in tracks.iter().enumerate() {
            let folder = store.separation_dir(track.id, "htdemucs").unwrap();
            std::fs::create_dir_all(&folder).unwrap();
            let stem = folder.join("drums.wav");
            write_wav(&stem, 10 + i as u8);
            store
                .save_separation(track.id, "htdemucs", &[("drums".to_string(), stem.clone())])
                .unwrap();
            stems.push(stem);
        }
        assert!(
            stems
                .iter()
                .any(|s| s.starts_with(inside.join("stems/album")))
        );
        assert!(
            stems
                .iter()
                .any(|s| s.starts_with(same.join("album/song.wav.stems")))
        );
        let report = scan(&store, &paths, &job).unwrap();
        assert_eq!((report.found, report.unchanged), (2, 2));
        assert_eq!(store.search_tracks("").unwrap().len(), 2);

        // A music file that moves takes its folder along, in either kind of stems dir.
        for library in [&inside, &same] {
            std::fs::create_dir_all(library.join("live")).unwrap();
            std::fs::rename(
                library.join("album/song.wav"),
                library.join("live/song.wav"),
            )
            .unwrap();
        }
        assert_eq!(scan(&store, &paths, &job).unwrap().moved, 2);
        assert!(
            inside
                .join("stems/live/song.wav.stems/htdemucs/drums.wav")
                .is_file()
        );
        assert!(
            same.join("live/song.wav.stems/htdemucs/drums.wav")
                .is_file()
        );
        // What the move left empty is tidied up in a stems dir, and left alone in the
        // library folder.
        assert!(!inside.join("stems/album").exists());
        assert!(same.join("album").is_dir());
        assert!(store.search_tracks("").unwrap().iter().all(|t| t.separated));
        drop(store);
        std::fs::remove_dir_all(&dir).ok();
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
        // The folder went with it, to where the file is now.
        let moved = folder.parent().unwrap().join("sub/uno.wav.stems");
        assert_eq!(store.song_folder(uno).unwrap(), Some(moved));
        assert!(!folder.exists());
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
            Some(folder.with_file_name("new.wav.stems"))
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
