//! How the folder of a song in the stems dir is named.
//!
//! The folder of a song is named so that a person browsing the stems folder can tell which
//! song it is, and the name is valid on Windows, macOS and Linux. The name is only chosen
//! when the folder is made: after that the folder is the song's because its `song.json` says
//! so (see [`crate::store::song_files`]), so retagging a song does not move its folder, and
//! a folder that a person renamed is still found.

use std::path::PathBuf;

use crate::store::Track;

/// Longest folder name made from a song's tags. Short enough to leave room for a
/// "(2)" suffix within the 255 bytes most file systems allow, and for the model folder and
/// the file name within the 260 characters Windows allows a whole path by default.
const MAX_NAME_CHARS: usize = 100;
const MAX_NAME_BYTES: usize = 180;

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

/// The folder name a song gets from its tags: "Artist - Title", the title alone without an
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

#[cfg(test)]
mod tests {
    use super::*;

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
        let dir = std::env::temp_dir().join(format!("stemsep-layout-open-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let stems = dir.join("stems/Song/htdemucs");
        std::fs::create_dir_all(&stems).unwrap();
        assert_eq!(folder_to_open(&[stems.join("drums.flac")]), Some(stems));
        assert_eq!(folder_to_open(&[dir.join("gone/drums.flac")]), None);
        assert_eq!(folder_to_open(&[]), None);
        std::fs::remove_dir_all(dir).ok();
    }
}
