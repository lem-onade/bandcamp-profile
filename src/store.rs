//! What bcsync keeps: the login and choices in the config folder, the record in the destination.

use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::net::Error;

pub const HIDDEN: &str = ".bcsync";
const STATE_VERSION: u32 = 1;

pub fn now() -> String {
    humantime::format_rfc3339_seconds(SystemTime::now()).to_string()
}

/// Flush to disk, except where the filesystem has no such thing.
pub fn sync_file(file: &File) -> io::Result<()> {
    match file.sync_all() {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
            ) =>
        {
            Ok(())
        }
        other => other,
    }
}

/// Make a rename survive a power cut. Best effort: Windows can't open folders.
pub fn sync_dir(dir: &Path) {
    if let Ok(f) = File::open(dir) {
        let _ = f.sync_all();
    }
}

/// Write through a temporary file and rename, so there is never half a file.
fn write_atomic(path: &Path, bytes: &[u8], private: bool) -> io::Result<()> {
    let tmp = path.with_extension("new");
    let _ = fs::remove_file(&tmp);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    sync_file(&file)?;
    drop(file);
    fs::rename(&tmp, path)?;
    if let Some(parent) = path.parent() {
        sync_dir(parent);
    }
    Ok(())
}

fn config_dir() -> Result<PathBuf, Error> {
    std::env::var_os("BCSYNC_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::config_dir().map(|d| d.join("bcsync")))
        .ok_or_else(|| Error::Fatal("No config folder found; set BCSYNC_CONFIG_DIR.".into()))
}

fn save_config_file(name: &str, bytes: &[u8]) -> Result<(), Error> {
    let dir = config_dir()?;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(&dir)
        .and_then(|()| write_atomic(&dir.join(name), bytes, true))
        .map_err(|e| Error::Fatal(format!("Can't save to {}: {e}", dir.display())))
}

/// The value as pasted, without the wrapping people copy along with it.
pub fn clean_cookie(text: &str) -> Option<String> {
    let quotes = ['"', '\''];
    let mut value = text.trim().trim_matches(quotes).trim();
    value = value.strip_prefix("identity=").unwrap_or(value);
    value = value.trim_end_matches(';').trim().trim_matches(quotes);
    // Anything else would not survive as a request header.
    (!value.is_empty() && value.chars().all(|c| c.is_ascii_graphic() && c != ';'))
        .then(|| value.to_string())
}

pub fn load_cookie() -> Result<String, Error> {
    fs::read_to_string(config_dir()?.join("cookie"))
        .ok()
        .and_then(|text| clean_cookie(&text))
        .ok_or_else(|| Error::Usage("Not logged in yet. Run `bcsync login` first.".into()))
}

pub fn save_cookie(value: &str) -> Result<(), Error> {
    save_config_file("cookie", value.as_bytes())
}

#[derive(Default, Serialize, Deserialize)]
pub struct Config {
    pub dest: Option<PathBuf>,
    pub format: Option<String>,
}

impl Config {
    pub fn load() -> Result<Config, Error> {
        let path = config_dir()?.join("config.json");
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| {
                Error::Fatal(format!(
                    "Can't read {}. Delete it and sync again.",
                    path.display()
                ))
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(Error::Fatal(format!("Can't read {}: {e}", path.display()))),
        }
    }

    pub fn save(&self) -> Result<(), Error> {
        let bytes = serde_json::to_vec_pretty(self).expect("config is plain data");
        save_config_file("config.json", &bytes)
    }
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Failed,
    NotDownloadable,
    /// Final: nothing moves a purchase out of this.
    Done,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Entry {
    pub artist: String,
    pub title: String,
    pub status: Status,
    pub format: Option<String>,
    /// Relative to the destination, with `/` between parts.
    pub path: Option<String>,
    pub time: String,
    pub attempts: u32,
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct State {
    version: u32,
    pub last_sync: Option<String>,
    pub items: BTreeMap<String, Entry>,
}

impl State {
    pub fn load(dest: &Path) -> Result<State, Error> {
        let path = dest.join(HIDDEN).join("state.json");
        let shown = path.display();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(State {
                    version: STATE_VERSION,
                    last_sync: None,
                    items: BTreeMap::new(),
                })
            }
            Err(e) => return Err(Error::Fatal(format!("Can't read {shown}: {e}"))),
        };
        let unreadable = || {
            Error::Fatal(format!(
                "Can't understand {shown}. It was left as it is; move it aside to start a new record."
            ))
        };
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| unreadable())?;
        if value["version"]
            .as_u64()
            .is_some_and(|v| v > u64::from(STATE_VERSION))
        {
            return Err(Error::Fatal(format!(
                "{shown} was written by a newer bcsync. Download the latest version."
            )));
        }
        serde_json::from_value(value).map_err(|_| unreadable())
    }

    pub fn save(&self, dest: &Path) -> Result<(), Error> {
        let bytes = serde_json::to_vec_pretty(self).expect("state is plain data");
        Ok(write_atomic(
            &dest.join(HIDDEN).join("state.json"),
            &bytes,
            false,
        )?)
    }
}

/// Held for a whole sync; dropping it lets the next one in.
pub fn lock(dest: &Path) -> Result<File, Error> {
    let hidden = dest.join(HIDDEN);
    let cant = |e: io::Error| Error::Fatal(format!("Can't write in {}: {e}", dest.display()));
    fs::create_dir_all(&hidden).map_err(cant)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(hidden.join("lock"))
        .map_err(cant)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return Err(Error::Item(
                "Another sync is already running on this folder.".into(),
            ))
        }
        Err(TryLockError::Error(e)) => eprintln!(
            "bcsync: warning: this folder can't be locked ({e}); don't run two syncs at once."
        ),
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_cookie_is_tidied() {
        for pasted in [
            "7%09a",
            "  7%09a \n",
            "\"7%09a\"",
            "identity=7%09a",
            "identity=7%09a;\r\n",
            "'identity=7%09a'",
        ] {
            assert_eq!(clean_cookie(pasted).as_deref(), Some("7%09a"), "{pasted:?}");
        }
        for bad in ["", "  ", "identity=", "a b", "a; other=1", "a\nb"] {
            assert_eq!(clean_cookie(bad), None, "{bad:?}");
        }
    }
}
