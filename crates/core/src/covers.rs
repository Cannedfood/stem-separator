//! Cover art: the picture inside a music file, or one lying next to it, is stored once as
//! a small JPEG in the covers folder next to the library database. Songs of one album
//! share the file, since it is named after the picture's content. The music files and
//! their folders are only read.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// Longest side of a stored cover, in pixels: enough for the library list on a screen
/// with a scale of 2 and for a header above an album.
pub const COVER_SIZE: u32 = 192;

/// File names (without extension, lower case) a cover next to the music is known by, in
/// the order they are tried.
const FOLDER_COVERS: &[&str] = &["cover", "folder", "front", "album", "albumart"];
const EXTENSIONS: &[&str] = &["jpg", "jpeg", "png"];

/// The picture next to a music file that is the cover of its album, if there is one.
#[profiling::function]
pub fn folder_cover(song: &Path) -> Option<PathBuf> {
    let dir = song.parent()?;
    let mut found: Vec<(usize, PathBuf)> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter_map(|path| {
            let stem = path.file_stem()?.to_str()?.to_lowercase();
            let extension = path.extension()?.to_str()?.to_lowercase();
            let rank = FOLDER_COVERS.iter().position(|name| *name == stem)?;
            EXTENSIONS
                .contains(&extension.as_str())
                .then_some((rank, path))
        })
        .collect();
    found.sort();
    found.into_iter().next().map(|(_, path)| path)
}

/// Stores a picture as a cover in `dir` and returns the cover's file name there. `None`
/// if the picture cannot be read: a song without a cover, not an error.
#[profiling::function]
pub fn store_cover(dir: &Path, picture: &[u8]) -> Option<String> {
    let name = format!("{}.jpg", &hex::encode(Sha256::digest(picture))[..24]);
    let file = dir.join(&name);
    if file.is_file() {
        return Some(name);
    }
    let image = image::load_from_memory(picture).ok()?;
    let small = image.thumbnail(COVER_SIZE, COVER_SIZE).to_rgb8();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
        .encode_image(&small)
        .ok()?;
    std::fs::create_dir_all(dir).ok()?;
    // Written under another name first: a scan that is cut off leaves no half picture.
    let partial = dir.join(format!("{name}.part"));
    std::fs::write(&partial, jpeg).ok()?;
    std::fs::rename(&partial, &file).ok()?;
    Some(name)
}

/// Deletes the covers in `dir` that are not in `used`. Returns how many.
#[profiling::function]
pub fn prune(dir: &Path, used: &std::collections::HashSet<String>) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.ends_with(".jpg")
                && !used.contains(&name)
                && std::fs::remove_file(e.path()).is_ok()
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32, shade: u8) -> Vec<u8> {
        let image = image::RgbImage::from_pixel(width, height, image::Rgb([shade, 40, 90]));
        let mut out = std::io::Cursor::new(Vec::new());
        image.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("stem-covers-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_picture_is_stored_once_and_small() {
        let covers = dir("store");
        let picture = png(1000, 500, 200);
        let name = store_cover(&covers, &picture).unwrap();
        // The same picture again is the same file; another picture is another.
        assert_eq!(store_cover(&covers, &picture).unwrap(), name);
        assert_ne!(store_cover(&covers, &png(10, 10, 3)).unwrap(), name);
        let stored = image::open(covers.join(&name)).unwrap();
        assert_eq!(
            (stored.width(), stored.height()),
            (COVER_SIZE, COVER_SIZE / 2)
        );
        // What is no picture is no cover.
        assert_eq!(store_cover(&covers, b"not a picture"), None);

        let used = std::collections::HashSet::from([name.clone()]);
        assert_eq!(prune(&covers, &used), 1);
        assert!(covers.join(&name).is_file());
        std::fs::remove_dir_all(covers).ok();
    }

    #[test]
    fn the_cover_next_to_a_song_is_found_by_its_name() {
        let album = dir("folder");
        let song = album.join("01 Song.flac");
        assert_eq!(folder_cover(&song), None);
        std::fs::write(album.join("booklet.png"), b"").unwrap();
        std::fs::write(album.join("Folder.JPG"), b"").unwrap();
        assert_eq!(folder_cover(&song), Some(album.join("Folder.JPG")));
        // "cover" before "folder".
        std::fs::write(album.join("cover.png"), b"").unwrap();
        assert_eq!(folder_cover(&song), Some(album.join("cover.png")));
        std::fs::remove_dir_all(album).ok();
    }
}
