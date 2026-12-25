//! Where the Bandcamp login is kept: the system's password store, or a file the person asked for.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use crate::net::Error;
use crate::say;
use crate::store::{self, Config};

/// How long a store may take, an unlock window included.
const ANSWER_LIMIT: Duration = Duration::from_secs(120);
const SERVICE: &str = "bcsync";

/// The store is locked or unavailable. Never the same thing as having no login.
#[derive(Debug, PartialEq)]
pub struct Unavailable;

/// A password store holding at most one value for this config folder.
pub trait Vault {
    fn name(&self) -> &'static str;
    /// `None` means there is no entry.
    fn get(&self) -> Result<Option<String>, Unavailable>;
    fn set(&self, value: &str) -> Result<(), Unavailable>;
    /// Removing what isn't there is fine.
    fn delete(&self) -> Result<(), Unavailable>;
}

/// macOS Keychain, Windows Credential Manager or the Linux Secret Service.
struct System {
    account: String,
}

impl System {
    /// Each call connects afresh on its own thread, so nothing can hang the program.
    fn call<T: Send + 'static>(
        &self,
        run: impl FnOnce(keyring_core::Entry) -> keyring_core::Result<T> + Send + 'static,
    ) -> Result<T, Unavailable> {
        let account = self.account.clone();
        within(ANSWER_LIMIT, move || {
            use keyring_core::api::CredentialStoreApi;
            #[cfg(target_os = "macos")]
            let store = apple_native_keyring_store::keychain::Store::new();
            #[cfg(windows)]
            let store = windows_native_keyring_store::Store::new();
            #[cfg(all(unix, not(target_os = "macos")))]
            let store = zbus_secret_service_keyring_store::Store::new();
            // What went wrong is not passed on: it can quote the stored value.
            store
                .and_then(|store| store.build(SERVICE, &account, None))
                .and_then(run)
                .map_err(|_| Unavailable)
        })
    }
}

impl Vault for System {
    fn name(&self) -> &'static str {
        if cfg!(target_os = "macos") {
            "macOS Keychain"
        } else if cfg!(windows) {
            "Windows Credential Manager"
        } else {
            "your desktop's password store (Secret Service)"
        }
    }

    fn get(&self) -> Result<Option<String>, Unavailable> {
        self.call(|entry| match entry.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(e) => Err(e),
        })
    }

    fn set(&self, value: &str) -> Result<(), Unavailable> {
        let value = value.to_string();
        self.call(move |entry| entry.set_password(&value))
    }

    fn delete(&self) -> Result<(), Unavailable> {
        self.call(|entry| match entry.delete_credential() {
            Err(keyring_core::Error::NoEntry) => Ok(()),
            other => other,
        })
    }
}

fn within<T: Send + 'static>(
    limit: Duration,
    call: impl FnOnce() -> Result<T, Unavailable> + Send + 'static,
) -> Result<T, Unavailable> {
    let (answer, wait) = mpsc::channel();
    std::thread::spawn(move || answer.send(call()));
    wait.recv_timeout(limit).unwrap_or(Err(Unavailable))
}

/// Debug builds only, so tests need no real password store: a file standing in for it.
#[cfg(debug_assertions)]
struct Pretend(PathBuf);

#[cfg(debug_assertions)]
impl Vault for Pretend {
    fn name(&self) -> &'static str {
        "the test password store"
    }

    fn get(&self) -> Result<Option<String>, Unavailable> {
        match fs::read_to_string(&self.0) {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(Unavailable),
        }
    }

    fn set(&self, value: &str) -> Result<(), Unavailable> {
        fs::write(&self.0, value).map_err(|_| Unavailable)
    }

    fn delete(&self) -> Result<(), Unavailable> {
        remove(&self.0).map_err(|_| Unavailable)
    }
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn not_logged_in() -> Error {
    Error::Usage("Not logged in yet. Run `bcsync login` first.".into())
}

pub struct Login {
    /// The config folder.
    dir: PathBuf,
    vault: Box<dyn Vault>,
}

impl Login {
    pub fn open() -> Result<Login, Error> {
        // The entry is named after the folder, so write the folder one way only.
        let dir = std::path::absolute(store::config_dir()?)
            .map_err(|_| Error::Fatal("That config folder name can't be used.".into()))?
            .components()
            .collect::<PathBuf>();
        #[cfg(debug_assertions)]
        if let Some(path) = std::env::var_os("BCSYNC_TEST_STORE") {
            let vault = Box::new(Pretend(path.into()));
            return Ok(Login { dir, vault });
        }
        let account = dir.to_string_lossy().into_owned();
        let vault = Box::new(System { account });
        Ok(Login { dir, vault })
    }

    fn file(&self) -> PathBuf {
        self.dir.join("cookie")
    }

    fn file_value(&self) -> Option<String> {
        fs::read_to_string(self.file())
            .ok()
            .and_then(|text| store::clean_cookie(&text))
    }

    /// The file, and what a write cut short may have left beside it.
    fn remove_files(&self) -> Result<(), Error> {
        for path in [self.file(), self.file().with_extension("new")] {
            remove(&path)
                .map_err(|e| Error::Fatal(format!("Can't delete {}: {e}", path.display())))?;
        }
        Ok(())
    }

    fn set_in_file(&self, in_file: bool) -> Result<(), Error> {
        let mut config = Config::load_from(&self.dir)?;
        if config.login_in_file != in_file {
            config.login_in_file = in_file;
            config.save_to(&self.dir)?;
        }
        Ok(())
    }

    fn stored(&self) -> Result<Option<String>, Unavailable> {
        Ok(self.vault.get()?.and_then(|v| store::clean_cookie(&v)))
    }

    /// Save, and believe it only once the same value comes back.
    fn keep(&self, cookie: &str) -> Result<(), Unavailable> {
        let before = self.vault.get()?;
        self.vault.set(cookie)?;
        if self.vault.get() == Ok(Some(cookie.to_string())) {
            return Ok(());
        }
        // A wrong entry must not win over the file later: put back what was there.
        let _ = match before {
            Some(value) => self.vault.set(&value),
            None => self.vault.delete(),
        };
        Err(Unavailable)
    }

    /// The saved login. A file left by an older version moves to the store on the way.
    pub fn load(&self) -> Result<String, Error> {
        let in_file = Config::load_from(&self.dir)?.login_in_file;
        let file = self.file_value();
        if in_file {
            return file.ok_or_else(not_logged_in);
        }
        let Some(file) = file else {
            return self
                .stored()
                .map_err(|_| Error::Store)?
                .ok_or_else(not_logged_in);
        };
        let (cookie, moved) = match self.stored() {
            Ok(Some(newer)) => (newer, false),
            Ok(None) if self.keep(&file).is_ok() => (file, true),
            _ => {
                eprintln!(
                    "bcsync: warning: your login is still in a readable file ({}), because the password store is locked or unavailable. To keep it there on purpose, run `bcsync login --plain-file`.",
                    self.file().display()
                );
                return Ok(file);
            }
        };
        match self.remove_files() {
            Ok(()) if moved => say(&format!(
                "Your login moved from a readable file to {}.",
                self.vault.name()
            )),
            Ok(()) => {}
            Err(e) => eprintln!("bcsync: warning: {e}"),
        }
        Ok(cookie)
    }

    /// Where `load` reads from.
    pub fn location(&self) -> String {
        let in_file = Config::load_from(&self.dir).is_ok_and(|c| c.login_in_file);
        if in_file || self.file_value().is_some() {
            format!("the file {}", self.file().display())
        } else {
            self.vault.name().into()
        }
    }

    pub fn reachable(&self) -> Result<(), Error> {
        self.vault.get().map(|_| ()).map_err(|_| cant_save())
    }

    /// Returns where it was saved.
    pub fn save(&self, cookie: &str) -> Result<&'static str, Error> {
        self.keep(cookie).map_err(|_| cant_save())?;
        // The setting first: a file left without it is cleared up by the next read.
        self.set_in_file(false)?;
        self.remove_files()?;
        Ok(self.vault.name())
    }

    /// The person asked for a file. Returns its path.
    pub fn save_plain(&self, cookie: &str) -> Result<PathBuf, Error> {
        store::save_private(&self.dir, "cookie", cookie.as_bytes())?;
        self.set_in_file(true)?;
        if self.vault.delete().is_err() {
            say("The password store couldn't be reached, so an older login may still be in it.");
        }
        Ok(self.file())
    }

    pub fn logout(&self) -> Result<(), Error> {
        let entry = self.vault.delete();
        self.remove_files()?;
        self.set_in_file(false)?;
        entry.map_err(|_| {
            Error::Fatal(
                "Deleted any login file, but the password store is locked or unavailable: its entry may remain. If this computer has one, unlock it and run `bcsync logout` again."
                    .into(),
            )
        })
    }
}

fn cant_save() -> Error {
    Error::Fatal(
        "Can't save to the password store: it is locked or unavailable. Nothing was saved. On a computer without one, `bcsync login --plain-file` keeps the login in a readable file instead."
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Default)]
    struct State {
        entry: Option<String>,
        locked: bool,
        fail_set: bool,
        /// Stores something other than what it was given.
        garble: bool,
    }

    #[derive(Clone, Default)]
    struct Memory(Rc<RefCell<State>>);

    impl Vault for Memory {
        fn name(&self) -> &'static str {
            "memory"
        }
        fn get(&self) -> Result<Option<String>, Unavailable> {
            let state = self.0.borrow();
            (!state.locked)
                .then(|| state.entry.clone())
                .ok_or(Unavailable)
        }
        fn set(&self, value: &str) -> Result<(), Unavailable> {
            let mut state = self.0.borrow_mut();
            if state.locked || state.fail_set {
                return Err(Unavailable);
            }
            let cut = if state.garble { 1 } else { 0 };
            state.entry = Some(value[cut..].to_string());
            Ok(())
        }
        fn delete(&self) -> Result<(), Unavailable> {
            let mut state = self.0.borrow_mut();
            if state.locked {
                return Err(Unavailable);
            }
            state.entry = None;
            Ok(())
        }
    }

    fn setup(file: Option<&str>) -> (tempfile::TempDir, Login, Memory) {
        let dir = tempfile::tempdir().unwrap();
        if let Some(value) = file {
            fs::write(dir.path().join("cookie"), value).unwrap();
        }
        let memory = Memory::default();
        let login = Login {
            dir: dir.path().to_path_buf(),
            vault: Box::new(memory.clone()),
        };
        (dir, login, memory)
    }

    fn in_file(login: &Login) -> bool {
        Config::load_from(&login.dir).unwrap().login_in_file
    }

    #[test]
    fn an_old_file_moves_to_the_store() {
        let (_dir, login, memory) = setup(Some("old"));
        assert_eq!(login.load().unwrap(), "old");
        assert_eq!(memory.0.borrow().entry.as_deref(), Some("old"));
        assert!(!login.file().exists());
        assert_eq!(login.location(), "memory");
    }

    #[test]
    fn a_failed_move_keeps_the_file_and_leaves_no_entry() {
        for garble in [false, true] {
            let (_dir, login, memory) = setup(Some("old"));
            memory.0.borrow_mut().fail_set = !garble;
            memory.0.borrow_mut().garble = garble;
            assert_eq!(login.load().unwrap(), "old");
            assert!(login.file().exists(), "garble: {garble}");
            assert_eq!(memory.0.borrow().entry, None, "garble: {garble}");
        }
        let (_dir, login, memory) = setup(Some("old"));
        memory.0.borrow_mut().locked = true;
        assert_eq!(login.load().unwrap(), "old");
        assert!(login.file().exists());
    }

    #[test]
    fn an_entry_already_there_wins_over_the_file() {
        let (_dir, login, memory) = setup(Some("old"));
        memory.0.borrow_mut().entry = Some("newer".into());
        assert_eq!(login.load().unwrap(), "newer");
        assert!(!login.file().exists());
    }

    #[test]
    fn no_entry_is_not_a_locked_store() {
        let (_dir, login, memory) = setup(None);
        assert_eq!(login.load(), Err(not_logged_in()));
        memory.0.borrow_mut().locked = true;
        assert_eq!(login.load(), Err(Error::Store));
        assert!(login.reachable().is_err());
    }

    #[test]
    fn a_store_that_never_answers_is_given_up_on() {
        let slow = within(Duration::from_millis(20), || {
            std::thread::sleep(Duration::from_secs(5));
            Ok(())
        });
        assert_eq!(slow, Err(Unavailable));
        assert_eq!(within(Duration::from_secs(5), || Ok(1)), Ok(1));
    }

    #[test]
    fn a_failed_save_leaves_the_earlier_login() {
        let (_dir, login, memory) = setup(None);
        memory.0.borrow_mut().entry = Some("first".into());
        memory.0.borrow_mut().fail_set = true;
        assert!(login.save("second").is_err());
        assert_eq!(login.load().unwrap(), "first");

        let (_dir, login, memory) = setup(None);
        login.save_plain("first").unwrap();
        memory.0.borrow_mut().garble = true;
        assert!(login.save("second").is_err());
        assert!(in_file(&login));
        assert_eq!(login.load().unwrap(), "first");
    }

    #[test]
    fn switching_between_store_and_file() {
        let (_dir, login, memory) = setup(None);
        login.save("first").unwrap();
        login.save_plain("second").unwrap();
        assert!(in_file(&login));
        assert_eq!(memory.0.borrow().entry, None);
        // A file kept on purpose is read without the store.
        memory.0.borrow_mut().locked = true;
        assert_eq!(login.load().unwrap(), "second");
        memory.0.borrow_mut().locked = false;
        login.save("third").unwrap();
        assert!(!in_file(&login) && !login.file().exists());
        assert_eq!(login.load().unwrap(), "third");
    }

    #[test]
    fn logout_removes_every_copy_and_says_when_it_cannot() {
        let (_dir, login, memory) = setup(None);
        login.save_plain("first").unwrap();
        fs::write(login.file().with_extension("new"), "first").unwrap();
        memory.0.borrow_mut().entry = Some("first".into());
        login.logout().unwrap();
        login.logout().unwrap();
        assert_eq!(memory.0.borrow().entry, None);
        assert!(!login.file().exists() && !login.file().with_extension("new").exists());
        assert_eq!(login.load(), Err(not_logged_in()));

        login.save_plain("again").unwrap();
        memory.0.borrow_mut().locked = true;
        assert!(login.logout().is_err());
        assert!(!login.file().exists() && !in_file(&login));
    }
}
