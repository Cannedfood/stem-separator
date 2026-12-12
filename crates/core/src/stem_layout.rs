//! How the folder of a song in a stems dir is named, and the files exported from a song.
//!
//! The folder of a song is named after its music file ("Song.mp3.stems"), and is made in
//! the stems dir where the music file is in its library folder. So a person browsing the
//! stems dir finds a song where they find it in their music, and the folder can be next to
//! the music file itself. The name is only chosen when the folder is made: after that the
//! folder is the song's because its `song.json` says so (see [`crate::store::song_files`]),
//! so a folder that a person renamed or moved within the stems dir is still found.

use std::path::PathBuf;

use crate::store::Track;

/// Longest folder name made from a song's tags. Short enough to leave room for a
/// "(2)" suffix within the 255 bytes most file systems allow, and for the model folder and
/// the file name within the 260 characters Windows allows a whole path by default.
const MAX_NAME_CHARS: usize = 100;
const MAX_NAME_BYTES: usize = 180;

/// What the name of a song folder ends in. With it the folder is never taken for the music
/// file, which may be in the same folder.
pub const SONG_FOLDER_SUFFIX: &str = ".stems";

/// Longest name of a file or folder on most file systems, in bytes.
const MAX_FILE_NAME_BYTES: usize = 255;

/// The name of the song folder of the music file called `file`: "Song.mp3.stems", and
/// "Song.mp3 (2).stems" and so on for the `n`th folder where that name is taken. The name
/// of the file is cut where the whole would be longer than a name may be.
pub fn song_folder_name(file: &str, n: usize) -> String {
    let end = match n {
        0 | 1 => SONG_FOLDER_SUFFIX.to_string(),
        n => format!(" ({n}){SONG_FOLDER_SUFFIX}"),
    };
    let mut cut = file.len().min(MAX_FILE_NAME_BYTES - end.len());
    while !file.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{end}", &file[..cut])
}

/// Names Windows keeps for devices, with or without an extension, in any letter case.
const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Makes `text` a file or folder name that Windows, macOS and Linux all accept, or an empty
/// string if nothing usable is left.
pub fn sanitize(text: &str) -> String {
    let replaced: String = text
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    // Runs of white space become one space; none at the ends.
    let mut name = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    // A leading dot hides the folder on Unix; Windows drops trailing dots and spaces.
    let end_junk = |c: char| c == '.' || c == ' ';
    name = name.trim_start_matches(end_junk).to_string();
    let mut cut = name.len();
    for (chars, (at, _)) in name.char_indices().enumerate() {
        if chars == MAX_NAME_CHARS || at > MAX_NAME_BYTES {
            cut = at;
            break;
        }
    }
    while cut > MAX_NAME_BYTES {
        cut = name[..cut]
            .char_indices()
            .next_back()
            .map_or(0, |(at, _)| at);
    }
    name.truncate(cut);
    name = name.trim_end_matches(end_junk).to_string();
    let device = name.split('.').next().unwrap_or("").trim_end();
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(device)) {
        name.insert(0, '_');
    }
    name
}

/// What a song is called in the names of files exported from it: "Artist - Title", the title alone without an
/// artist, the name of the music file without a title, and "Track <id>" if all else fails.
pub fn folder_name(track: &Track) -> String {
    let title = track.title.trim();
    let artist = track.artist.trim();
    let from_tags = match (artist.is_empty(), title.is_empty()) {
        (false, false) => format!("{artist} - {title}"),
        (true, false) => title.to_string(),
        (_, true) => track
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    let name = sanitize(&from_tags);
    if name.is_empty() {
        format!("Track {}", track.id)
    } else {
        name
    }
}

/// The folder to show someone who asks for the stems of a separation: the one its files are
/// in. `None` if there are no stems or the folder is gone.
pub fn folder_to_open(stems: &[PathBuf]) -> Option<PathBuf> {
    let dir = stems.first()?.parent()?;
    dir.is_dir().then(|| dir.to_path_buf())
}

/// What an export of some of a song's tracks is called in its file name: "mix" for all of
/// them, the chosen ones ("vocals + bass") when they are few, and the ones left out ("no
/// vocals") when those are fewer.
pub fn mix_label(chosen: &[&str], left_out: &[&str]) -> String {
    if left_out.is_empty() {
        "mix".to_string()
    } else if chosen.len() <= left_out.len() {
        chosen.join(" + ")
    } else {
        format!("no {}", left_out.join(", "))
    }
}

/// The name of a file exported from a song: "Song (label).ext", valid on Windows, macOS
/// and Linux. `song` is the song's name as [`folder_name`] gives it; `label` says what of
/// the song is in the file (a track's name, or a [`mix_label`]).
pub fn export_file_name(song: &str, label: &str, extension: &str) -> String {
    let (song, label) = (sanitize(song), sanitize(label));
    match (song.is_empty(), label.is_empty()) {
        (false, false) => format!("{song} ({label}).{extension}"),
        (false, true) => format!("{song}.{extension}"),
        (true, false) => format!("{label}.{extension}"),
        (true, true) => format!("export.{extension}"),
    }
}

/// `path` if nothing is there yet; otherwise the same name with " (2)", " (3)" and so on
/// before the extension, the first that is free. So an export never replaces a file.
pub fn free_path(path: PathBuf) -> PathBuf {
    if !path.exists() {
        return path;
    }
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let extension = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (2..)
        .map(|n| path.with_file_name(format!("{stem} ({n}){extension}")))
        .find(|p| !p.exists())
        .expect("a free file name")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exported_files_are_named_after_the_song_and_what_is_in_them() {
        let all = ["vocals", "drums", "bass", "other"];
        assert_eq!(mix_label(&all, &[]), "mix");
        assert_eq!(mix_label(&all[..1], &all[1..]), "vocals");
        assert_eq!(mix_label(&all[1..3], &["vocals", "other"]), "drums + bass");
        assert_eq!(mix_label(&all[1..], &all[..1]), "no vocals");
        assert_eq!(
            export_file_name("Daft Punk - Da Funk", "no vocals", "flac"),
            "Daft Punk - Da Funk (no vocals).flac"
        );
        assert_eq!(
            export_file_name("AC/DC - T.N.T.", "drums", "wav"),
            "AC_DC - T.N.T (drums).wav"
        );
        assert_eq!(export_file_name("", "drums", "mp3"), "drums.mp3");
        assert_eq!(export_file_name("Song", "", "mp3"), "Song.mp3");
        assert_eq!(export_file_name("", "", "ogg"), "export.ogg");
    }

    #[test]
    fn a_file_that_exists_is_not_replaced() {
        let dir = std::env::temp_dir().join(format!("stem-free-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("Song (drums).flac");
        assert_eq!(free_path(first.clone()), first);
        std::fs::write(&first, b"").unwrap();
        let second = dir.join("Song (drums) (2).flac");
        assert_eq!(free_path(first.clone()), second);
        std::fs::write(&second, b"").unwrap();
        assert_eq!(free_path(first), dir.join("Song (drums) (3).flac"));
        std::fs::remove_dir_all(&dir).ok();
    }

    fn track(id: i64, artist: &str, title: &str) -> Track {
        Track {
            id,
            path: PathBuf::from(format!("/music/file {id}.mp3")),
            title: title.into(),
            artist: artist.into(),
            album: String::new(),
            duration_s: 1.0,
            missing: false,
            separated: false,
            album_artist: String::new(),
            track_no: 0,
            disc_no: 0,
            year: 0,
            genre: String::new(),
            cover: None,
        }
    }

    #[test]
    fn a_song_folder_is_named_after_its_music_file() {
        assert_eq!(song_folder_name("Da Funk.mp3", 1), "Da Funk.mp3.stems");
        assert_eq!(song_folder_name("Da Funk.mp3", 2), "Da Funk.mp3 (2).stems");
        // The same song as two files gets two folders.
        assert_ne!(
            song_folder_name("Da Funk.mp3", 1),
            song_folder_name("Da Funk.flac", 1)
        );
        let long = song_folder_name(&format!("{}.mp3", "丸".repeat(100)), 3);
        assert!(long.len() <= 255 && long.ends_with(" (3).stems"), "{long}");
    }

    #[test]
    fn names_from_tags() {
        assert_eq!(
            folder_name(&track(1, "Daft Punk", "Da Funk")),
            "Daft Punk - Da Funk"
        );
        assert_eq!(folder_name(&track(1, "", "Da Funk")), "Da Funk");
        assert_eq!(folder_name(&track(7, "Daft Punk", " ")), "file 7");
        assert_eq!(folder_name(&track(7, "", "???")), "___");
        assert_eq!(folder_name(&track(7, "", "...")), "Track 7");
        // Other scripts and accents stay as they are.
        assert_eq!(
            folder_name(&track(1, "Sigur Rós", "Hoppípolla")),
            "Sigur Rós - Hoppípolla"
        );
        assert_eq!(
            folder_name(&track(1, "椎名林檎", "丸の内")),
            "椎名林檎 - 丸の内"
        );
    }

    #[test]
    fn awkward_names_are_valid_everywhere() {
        assert_eq!(
            sanitize("AC/DC: Back\\in <Black>?"),
            "AC_DC_ Back_in _Black__"
        );
        assert_eq!(sanitize("  What's   up\t\n doc  "), "What's up doc");
        assert_eq!(sanitize("a\u{0}b\u{1f}c"), "a b c");
        assert_eq!(sanitize("Wait..."), "Wait");
        assert_eq!(sanitize("Wait. . ."), "Wait");
        assert_eq!(sanitize("...And Justice for All"), "And Justice for All");
        assert_eq!(sanitize(".hidden"), "hidden");
        assert_eq!(sanitize(" . "), "");
        assert_eq!(sanitize("\"*\""), "___");
        for reserved in ["CON", "nul", "Com1", "LPT9", "aux.flac", "PRN .x"] {
            assert_eq!(sanitize(reserved), format!("_{reserved}"));
        }
        assert_eq!(sanitize("Console"), "Console");
        assert_eq!(sanitize("COM10"), "COM10");
    }

    #[test]
    fn long_names_are_cut_at_a_character() {
        let long = sanitize(&"a".repeat(500));
        assert_eq!(long.chars().count(), MAX_NAME_CHARS);
        // Four bytes each: the byte limit cuts first, and never inside a character.
        let emoji = sanitize(&"🎸".repeat(500));
        assert_eq!(emoji.len(), MAX_NAME_BYTES);
        assert_eq!(emoji.chars().count(), MAX_NAME_BYTES / 4);
        let cjk = sanitize(&"丸".repeat(500));
        assert!(cjk.len() <= MAX_NAME_BYTES && cjk.len() > MAX_NAME_BYTES - 3);
        // No trailing space or dot where the cut fell.
        let cut_at_space = sanitize(&format!("{} b", "a".repeat(MAX_NAME_CHARS - 1)));
        assert_eq!(cut_at_space, "a".repeat(MAX_NAME_CHARS - 1));
    }

    #[test]
    fn the_folder_to_open_is_the_one_the_stems_are_in() {
        let dir = std::env::temp_dir().join(format!("stem-layout-open-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let stems = dir.join("stems/Song/htdemucs");
        std::fs::create_dir_all(&stems).unwrap();
        assert_eq!(folder_to_open(&[stems.join("drums.flac")]), Some(stems));
        assert_eq!(folder_to_open(&[dir.join("gone/drums.flac")]), None);
        assert_eq!(folder_to_open(&[]), None);
        std::fs::remove_dir_all(dir).ok();
    }
}
