//! Safe names, unpacking, and finding a place that overwrites nothing.

use std::fs::{self, File};
use std::io;
use std::path::Path;

use crate::net::Error;

/// Bytes per name; leaves room for ` [id].aiff` under the usual 255.
const NAME_MAX: usize = 180;

/// One path component that every system accepts.
pub fn safe_name(value: &str) -> String {
    let replaced: String = value
        .chars()
        .map(|c| {
            if c.is_control() || "/\\<>:\"|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = replaced.trim();
    let dots = trimmed.len() - trimmed.trim_start_matches('.').len();
    let name = "_".repeat(dots) + &trimmed[dots..];
    let name = shorten(&name, NAME_MAX).trim_end_matches([' ', '.']);
    let stem = name.split('.').next().unwrap_or("").to_ascii_lowercase();
    let reserved = matches!(stem.trim_end(), "con" | "prn" | "aux" | "nul")
        || ["com", "lpt"].iter().any(|p| {
            stem.strip_prefix(p)
                .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
        });
    match name {
        "" => "_".into(),
        _ if reserved => format!("_{name}"),
        _ => name.into(),
    }
}

fn shorten(name: &str, max: usize) -> &str {
    let mut end = name.len().min(max);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

/// A file name from a zip: shortened before the extension, not through it.
fn safe_file_name(value: &str) -> String {
    match value.rsplit_once('.') {
        Some((stem, ext)) if value.len() > NAME_MAX && ext.len() < 10 && !stem.is_empty() => {
            safe_name(&format!(
                "{}.{ext}",
                shorten(stem, NAME_MAX - ext.len() - 1)
            ))
        }
        _ => safe_name(value),
    }
}

fn holds_audio(path: &Path, ext: &str) -> bool {
    if path.is_dir() {
        fs::read_dir(path)
            .is_ok_and(|entries| entries.flatten().any(|e| holds_audio(&e.path(), ext)))
    } else {
        path.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(ext))
    }
}

pub struct Slot {
    /// Relative to the destination, `/` between parts.
    pub path: String,
    /// The music is already there and belongs to no other purchase.
    pub adopt: bool,
}

/// The folder an album of this name gets first, in lower case.
pub fn album_folder(artist: &str, title: &str) -> String {
    format!("{}/{}", safe_name(artist), safe_name(title)).to_lowercase()
}

/// `Artist/Title` (a folder) or `Artist/Title.ext`, with `[id]` added when the name is taken.
/// `taken` says whether a path, in lower case, is another purchase's.
pub fn slot(
    dest: &Path,
    artist: &str,
    title: &str,
    id: &str,
    ext: &str,
    folder: bool,
    taken: &dyn Fn(&str) -> bool,
) -> Slot {
    let artist = safe_name(artist);
    let title = safe_name(title);
    let suffix = if folder {
        String::new()
    } else {
        format!(".{ext}")
    };
    let mut attempt = 0;
    loop {
        let tag = match attempt {
            0 => String::new(),
            1 => format!(" [{id}]"),
            n => format!(" [{id}] {n}"),
        };
        attempt += 1;
        let path = format!("{artist}/{title}{tag}{suffix}");
        if taken(&path.to_lowercase()) {
            continue;
        }
        let full = dest.join(&path);
        if fs::symlink_metadata(&full).is_err() {
            return Slot { path, adopt: false };
        }
        if full.is_dir() == folder && holds_audio(&full, ext) {
            return Slot { path, adopt: true };
        }
    }
}

/// Unpack into the empty folder `into`. No entry can leave it or replace another.
pub fn unzip(archive: &Path, into: &Path) -> Result<(), Error> {
    let bad = |e: zip::result::ZipError| Error::Item(format!("the zip file is broken ({e})"));
    let mut zip = zip::ZipArchive::new(File::open(archive)?).map_err(bad)?;
    fs::create_dir_all(into)?;
    let mut written = 0;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(bad)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().map_err(bad)?.into_owned();
        let parts: Vec<&str> = name
            .split(['/', '\\'])
            .filter(|p| !p.is_empty() && *p != ".")
            .collect();
        let Some((file, folders)) = parts.split_last() else {
            continue;
        };
        let mut folder = into.to_path_buf();
        folder.extend(folders.iter().map(|p| safe_name(p)));
        fs::create_dir_all(&folder)?;
        let file = safe_file_name(file);
        let mut target = folder.join(&file);
        let mut copy = 1;
        let mut out = loop {
            match File::create_new(&target) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    copy += 1;
                    target = folder.join(format!("{copy} {file}"));
                }
                other => break other?,
            }
        };
        io::copy(&mut entry, &mut out).map_err(|e| match e.kind() {
            io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput => {
                Error::Item(format!("the zip file is broken ({e})"))
            }
            _ => e.into(),
        })?;
        crate::store::sync_file(&out)?;
        written += 1;
    }
    if written == 0 {
        return Err(Error::Item("the zip file is empty".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_made_safe() {
        assert_eq!(safe_name("AC/DC"), "AC_DC");
        assert_eq!(safe_name("a<b>c:\"d|e?*"), "a_b_c__d_e__");
        assert_eq!(safe_name(".."), "__");
        assert_eq!(safe_name(".hidden"), "_hidden");
        assert_eq!(safe_name("trail . . "), "trail");
        assert_eq!(safe_name("CON"), "_CON");
        assert_eq!(safe_name("lpt1.flac"), "_lpt1.flac");
        assert_eq!(safe_name("Console"), "Console");
        assert_eq!(safe_name("   "), "_");
    }

    #[test]
    fn long_names_are_cut_between_characters() {
        let long = safe_name(&"é".repeat(300));
        assert_eq!(long, "é".repeat(90));
        let file = safe_file_name(&format!("{}.flac", "猫".repeat(100)));
        assert!(
            file.len() <= NAME_MAX && file.ends_with("猫.flac"),
            "{file}"
        );
    }
}
