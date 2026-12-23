//! One sync run: list everything, fetch what has no record, write down what happened.

use std::collections::HashSet;
use std::fs;
use std::io::{IsTerminal, Write};
use std::path::Path;

use crate::bandcamp::{self, Purchase, GB};
use crate::net::{Error, Http};
use crate::place;
use crate::store::{self, Entry, State, Status};
use crate::{say, Format};

const MAX_ATTEMPTS: u32 = 5;

#[derive(Default)]
struct Counts {
    downloaded: u32,
    here: u32,
    failed: u32,
    not_downloadable: u32,
}

/// Returns how many purchases are failing.
pub fn run(dest: &Path, format: &Format, retry_failed: bool) -> Result<u32, Error> {
    let mut http = Http::new(store::load_cookie()?)?;
    fs::create_dir_all(dest)
        .map_err(|e| Error::Fatal(format!("Can't create {}: {e}", dest.display())))?;
    let _lock = store::lock(dest)?;
    let tmp = dest.join(store::HIDDEN).join("tmp");
    if tmp.exists() {
        fs::remove_dir_all(&tmp)?;
    }
    fs::create_dir_all(&tmp)?;
    let mut state = State::load(dest)?;
    if retry_failed {
        for entry in state.items.values_mut() {
            if entry.status == Status::Failed {
                entry.status = Status::Pending;
                entry.attempts = 0;
                entry.error = None;
            }
        }
        state.save(dest)?;
    }

    let fan = bandcamp::fan_id(&mut http)?;
    let purchases = bandcamp::purchases(&mut http, fan)?;
    let mut claimed: HashSet<String> = state
        .items
        .values()
        .filter(|e| e.status == Status::Done)
        .filter_map(|e| Some(e.path.as_ref()?.to_lowercase()))
        .collect();
    // A single often shares its album's name: that folder is never the single's.
    let albums: HashSet<String> = purchases
        .iter()
        .filter(|p| !p.track)
        .map(|p| place::album_folder(&p.artist, &p.title))
        .collect();

    let mut counts = Counts::default();
    let total = purchases.len();
    let outcome = purchases.iter().enumerate().try_for_each(|(index, p)| {
        let number = format!("[{}/{total}]", index + 1);
        let label = format!("{number} {} - {}", p.artist, p.title);
        let old = state.items.get(&p.key);
        if old.is_some_and(|e| e.status == Status::Done) {
            counts.here += 1;
            return Ok(());
        }
        let mut entry = Entry {
            artist: p.artist.clone(),
            title: p.title.clone(),
            status: Status::Pending,
            format: None,
            path: None,
            time: store::now(),
            attempts: old.map_or(0, |e| e.attempts),
            error: None,
        };
        let Some(url) = &p.url else {
            counts.not_downloadable += 1;
            if old.is_none_or(|e| e.status != Status::NotDownloadable) {
                say(&format!("{label}: not downloadable (no download link)"));
                entry.status = Status::NotDownloadable;
                // A link that comes back gets a fresh set of tries.
                entry.attempts = 0;
                state.items.insert(p.key.clone(), entry);
                state.save(dest)?;
            }
            return Ok(());
        };
        if entry.attempts >= MAX_ATTEMPTS {
            counts.failed += 1;
            let why = old.and_then(|e| e.error.as_deref()).unwrap_or("unknown");
            say(&format!(
                "{label}: skipped after {MAX_ATTEMPTS} failed tries ({why}); --retry-failed tries again"
            ));
            return Ok(());
        }

        let taken = |path: &str| claimed.contains(path) || (p.track && albums.contains(path));
        let found = |folder| {
            let slot = place::slot(dest, &p.artist, &p.title, &p.id, format.ext, folder, &taken);
            slot.adopt.then_some(slot.path)
        };
        // A single track may have arrived as a zip last time, so it can be a folder too.
        let existing = found(!p.track).or_else(|| if p.track { found(true) } else { None });
        let result = match existing {
            Some(path) => Ok((path, false)),
            None => bandcamp::need_space(dest, GB)
                .and_then(|()| one(&mut http, dest, &tmp, format, p, url, &number, &taken)),
        };
        match result {
            Ok((path, fetched)) => {
                if fetched {
                    counts.downloaded += 1;
                    say(&format!("{label}: downloaded to {path}"));
                } else {
                    counts.here += 1;
                    say(&format!("{label}: already here ({path})"));
                }
                claimed.insert(path.to_lowercase());
                entry.status = Status::Done;
                entry.format = Some(format.name.into());
                entry.path = Some(path);
            }
            Err(Error::Item(why)) => {
                counts.failed += 1;
                say(&format!("{label}: failed: {why}"));
                entry.status = Status::Failed;
                entry.attempts += 1;
                entry.error = Some(why);
            }
            Err(stop) => return Err(stop),
        }
        state.items.insert(p.key.clone(), entry);
        state.save(dest)
    });
    let _ = fs::remove_dir_all(&tmp);

    say(&format!(
        "{} downloaded, {} already here, {} failed, {} not downloadable",
        counts.downloaded, counts.here, counts.failed, counts.not_downloadable
    ));
    outcome?;
    state.last_sync = Some(store::now());
    state.save(dest)?;
    Ok(counts.failed)
}

/// Download one purchase and move it into place. True if it was fetched.
#[allow(clippy::too_many_arguments)]
fn one(
    http: &mut Http,
    dest: &Path,
    tmp: &Path,
    format: &Format,
    p: &Purchase,
    page: &str,
    number: &str,
    taken: &dyn Fn(&str) -> bool,
) -> Result<(String, bool), Error> {
    let offered = bandcamp::formats(http, page)?;
    if offered.is_empty() {
        return Err(Error::Item(
            "Bandcamp offers no downloads for this one".into(),
        ));
    }
    let Some(link) = offered.get(format.bandcamp) else {
        let names: Vec<&str> = offered.keys().map(|k| crate::short_name(k)).collect();
        return Err(Error::Item(format!(
            "not offered as {} (available: {})",
            format.name.to_uppercase(),
            names.join(", ")
        )));
    };
    let mut progress = Progress::new(number);
    progress.show("waiting for Bandcamp to prepare the file");
    let url = bandcamp::prepare(http, link)?;
    let part = tmp.join("download");
    let unpacked = tmp.join("unpacked");
    let result = (|| {
        bandcamp::fetch(http, &url, &part, !p.track, &mut |done, total| {
            let size = total.map_or(String::new(), |t| format!(" of {} MB", t >> 20));
            progress.show(&format!("downloading {} MB{size}", done >> 20));
        })?;
        let mut magic = [0; 4];
        let zipped = std::io::Read::read_exact(&mut fs::File::open(&part)?, &mut magic).is_ok()
            && &magic == b"PK\x03\x04";
        if !zipped && !p.track {
            return Err(Error::Item("the download wasn't a zip file".into()));
        }
        let slot = place::slot(dest, &p.artist, &p.title, &p.id, format.ext, zipped, taken);
        if slot.adopt {
            return Ok((slot.path, false));
        }
        let from = if zipped {
            place::unzip(&part, &unpacked)?;
            store::sync_dir(&unpacked);
            &unpacked
        } else {
            &part
        };
        let target = dest.join(&slot.path);
        let parent = target.parent().expect("a slot is Artist/Name");
        fs::create_dir_all(parent)?;
        fs::rename(from, &target)?;
        store::sync_dir(parent);
        store::sync_dir(dest);
        Ok((slot.path, true))
    })();
    let _ = fs::remove_file(&part);
    let _ = fs::remove_dir_all(&unpacked);
    result
}

/// One line that rewrites itself, only in a terminal. Kept short so it never wraps,
/// and cleared when dropped.
struct Progress<'a> {
    number: &'a str,
    terminal: bool,
    shown: String,
}

impl<'a> Progress<'a> {
    fn new(number: &'a str) -> Self {
        Progress {
            number,
            terminal: std::io::stdout().is_terminal(),
            shown: String::new(),
        }
    }

    fn show(&mut self, text: &str) {
        let line = format!("{} {text}", self.number);
        if self.terminal && line != self.shown {
            print!("\r{line:<width$}", width = self.shown.len());
            let _ = std::io::stdout().flush();
            self.shown = line;
        }
    }
}

impl Drop for Progress<'_> {
    fn drop(&mut self) {
        if !self.shown.is_empty() {
            print!("\r{:width$}\r", "", width = self.shown.len());
            let _ = std::io::stdout().flush();
        }
    }
}
