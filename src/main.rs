//! bcsync: keep a folder in sync with your Bandcamp purchases.

mod bandcamp;
mod login;
mod net;
mod place;
mod store;
mod sync;

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use login::Login;
use net::{Clock, Error, Http, SystemClock};
use store::Status;

pub struct Format {
    /// What the user types.
    pub name: &'static str,
    /// What Bandcamp calls it.
    pub bandcamp: &'static str,
    pub ext: &'static str,
}

const fn format(name: &'static str, bandcamp: &'static str, ext: &'static str) -> Format {
    Format {
        name,
        bandcamp,
        ext,
    }
}

const FORMATS: [Format; 8] = [
    format("flac", "flac", "flac"),
    format("mp3-320", "mp3-320", "mp3"),
    format("mp3-v0", "mp3-v0", "mp3"),
    format("aac", "aac-hi", "m4a"),
    format("alac", "alac", "m4a"),
    format("wav", "wav", "wav"),
    format("aiff", "aiff-lossless", "aiff"),
    format("ogg", "vorbis", "ogg"),
];

/// Our name for one of Bandcamp's formats.
pub fn short_name(bandcamp: &str) -> &str {
    FORMATS
        .iter()
        .find(|f| f.bandcamp == bandcamp)
        .map_or(bandcamp, |f| f.name)
}

fn find_format(name: &str) -> Option<&'static Format> {
    FORMATS.iter().find(|f| f.name.eq_ignore_ascii_case(name))
}

fn format_names() -> String {
    FORMATS.map(|f| f.name).join(", ")
}

/// Print a line. Names come from Bandcamp, so control characters are dropped;
/// a closed pipe is not worth crashing over.
pub fn say(line: &str) {
    let clean: String = line.chars().filter(|c| !c.is_control()).collect();
    let _ = writeln!(std::io::stdout(), "{clean}");
}

const HELP: &str = "bcsync keeps a folder in sync with your Bandcamp purchases.

  bcsync login              save your Bandcamp login (asks for your browser cookie)
  bcsync login --plain-file keep it in a readable file, without a password store
  bcsync logout             remove bcsync's saved copy of your login
  bcsync sync [options]     download what you don't have yet
  bcsync status             login, folder, format, last sync and failures

Options for sync:
  --dest DIR                folder for your music (remembered)
  --format FORMAT           flac, mp3-320, mp3-v0, aac, alac, wav, aiff or ogg (remembered)
  --retry-failed            try again the purchases that failed 5 times
  --watch [HOURS]           keep running, checking every 6 hours or every HOURS

  bcsync --version";

const COOKIE_STEPS: &str = "bcsync logs in with the `identity` cookie from your browser.

1. Log in at https://bandcamp.com in your browser.
2. Open that cookie list:
     Chrome or Edge: press F12, then Application > Cookies > https://bandcamp.com
     Firefox:        press F12, then Storage > Cookies > https://bandcamp.com
     Safari:         Settings > Advanced > turn on the developer features, then
                     Develop > Show Web Inspector > Storage > Cookies
3. Find the row named `identity` and copy its Value.

Keep it to yourself: whoever has this value can use your Bandcamp account.
";

enum Command {
    Help,
    Version,
    Login { plain_file: bool },
    Logout,
    Status,
    Sync(SyncArgs),
}

#[derive(Default)]
struct SyncArgs {
    dest: Option<String>,
    format: Option<&'static Format>,
    retry_failed: bool,
    watch: Option<u64>,
}

/// Errors never repeat what was typed: it could be the cookie.
fn parse(args: &[String]) -> Result<Command, Error> {
    let usage = |m: &str| Error::Usage(format!("{m} Run `bcsync --help`."));
    let unknown = || usage("Didn't understand that.");
    let (first, rest) = match args.split_first() {
        Some((first, rest)) => (first.as_str(), rest),
        None => return Ok(Command::Help),
    };
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return Ok(Command::Help);
    }
    match first {
        "help" => Ok(Command::Help),
        "--version" | "-V" => Ok(Command::Version),
        "login" if rest.is_empty() => Ok(Command::Login { plain_file: false }),
        "login" if rest == ["--plain-file"] => Ok(Command::Login { plain_file: true }),
        "login" => Err(usage(
            "`login` takes only --plain-file: it asks for the cookie, so it stays out of your shell history.",
        )),
        "logout" if rest.is_empty() => Ok(Command::Logout),
        "status" if rest.is_empty() => Ok(Command::Status),
        "sync" => {
            let mut sync = SyncArgs::default();
            let mut rest = rest.iter().peekable();
            while let Some(arg) = rest.next() {
                let (flag, inline) = match arg.split_once('=') {
                    Some((flag, value)) => (flag, Some(value.to_string())),
                    None => (arg.as_str(), None),
                };
                match flag {
                    "--dest" => {
                        let value = inline.or_else(|| rest.next().cloned());
                        sync.dest = Some(
                            value
                                .filter(|v| !v.is_empty())
                                .ok_or_else(|| usage("--dest needs a folder."))?,
                        );
                    }
                    "--format" => {
                        let value = inline.or_else(|| rest.next().cloned());
                        sync.format = Some(
                            value
                                .and_then(|v| find_format(&v))
                                .ok_or_else(|| {
                                    usage(&format!("--format is one of {}.", format_names()))
                                })?,
                        );
                    }
                    "--retry-failed" if inline.is_none() => sync.retry_failed = true,
                    "--watch" => {
                        let value = inline
                            .or_else(|| rest.next_if(|v| !v.starts_with("--")).cloned());
                        let hours = match value {
                            None => Some(6),
                            Some(v) => v.parse().ok().filter(|h| (1..=8760).contains(h)),
                        };
                        sync.watch = Some(hours.ok_or_else(|| {
                            usage("--watch takes a whole number of hours, 1 or more.")
                        })?);
                    }
                    _ => return Err(unknown()),
                }
            }
            Ok(Command::Sync(sync))
        }
        _ => Err(unknown()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let result = parse(&args).and_then(|command| match command {
        Command::Help => {
            say_block(HELP);
            Ok(0)
        }
        Command::Version => {
            say(concat!("bcsync ", env!("CARGO_PKG_VERSION")));
            Ok(0)
        }
        Command::Login { plain_file } => login(plain_file),
        Command::Logout => logout(),
        Command::Status => status(),
        Command::Sync(args) => run_sync(args),
    });
    match result {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("bcsync: {e}");
            ExitCode::from(e.exit_code())
        }
    }
}

fn say_block(text: &str) {
    text.lines().for_each(say);
}

fn login(plain_file: bool) -> Result<u8, Error> {
    let login = Login::open()?;
    if plain_file {
        say("Warning: the login will be kept in a readable file. Anyone who can read your files or backups can use it.");
        say("");
    } else {
        // Before asking for the cookie: no point pasting it with nowhere to put it.
        login.reachable()?;
    }
    say_block(COOKIE_STEPS);
    say("");
    let typed = if std::io::stdin().is_terminal() {
        rpassword::prompt_password("Paste the value here (it stays hidden) and press Enter: ")
    } else {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).map(|_| line)
    };
    let cookie = typed
        .ok()
        .and_then(|t| store::clean_cookie(&t))
        .ok_or_else(|| {
            Error::Usage("That doesn't look like the cookie value. Nothing was saved.".into())
        })?;
    match bandcamp::fan_id(&mut Http::new(cookie.clone())?) {
        Ok(_) => {}
        Err(Error::Expired) => return Err(Error::Usage(
            "Bandcamp didn't accept that cookie. Copy it again while logged in. Nothing was saved."
                .into(),
        )),
        Err(e) => return Err(e),
    }
    let kept = if plain_file {
        format!("the file {}", login.save_plain(&cookie)?.display())
    } else {
        login.save(&cookie)?.to_string()
    };
    say(&format!("Logged in. Your login is saved in {kept}."));
    say("Now run `bcsync sync`.");
    Ok(0)
}

fn logout() -> Result<u8, Error> {
    Login::open()?.logout()?;
    say("Removed bcsync's copy of your login. This did not log your browser out.");
    Ok(0)
}

fn status() -> Result<u8, Error> {
    let saved = Login::open()?;
    let login = saved
        .load()
        .and_then(|cookie| bandcamp::fan_id(&mut Http::new(cookie)?));
    let config = store::Config::load()?;
    say(&match &login {
        Ok(_) => "Login:       works".into(),
        Err(e) => format!("Login:       {e}"),
    });
    // "Not logged in" is the only usage error here: then nothing is kept anywhere.
    if !matches!(login, Err(Error::Usage(_))) {
        say(&format!("Kept in:     {}", saved.location()));
    }
    let unset = "not chosen yet";
    say(&format!(
        "Folder:      {}",
        config
            .dest
            .as_ref()
            .map_or(unset.into(), |d| d.display().to_string())
    ));
    say(&format!(
        "Format:      {}",
        config.format.as_deref().unwrap_or(unset)
    ));
    let mut failed = Vec::new();
    if let Some(dest) = &config.dest {
        let state = store::State::load(dest)?;
        let done = state.items.values().filter(|e| e.status == Status::Done);
        say(&format!(
            "Last sync:   {}",
            state.last_sync.as_deref().unwrap_or("never")
        ));
        say(&format!("Downloaded:  {}", done.count()));
        failed = state
            .items
            .into_values()
            .filter(|e| e.status == Status::Failed)
            .collect();
        say(&format!("Failed:      {}", failed.len()));
        for e in &failed {
            say(&format!(
                "  {} - {}: {} (tried {}x)",
                e.artist,
                e.title,
                e.error.as_deref().unwrap_or("unknown"),
                e.attempts
            ));
        }
    }
    Ok(match login {
        Err(e) => e.exit_code(),
        Ok(_) => u8::from(!failed.is_empty()),
    })
}

fn ask(question: &str) -> Result<String, Error> {
    print!("{question}");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(n) if n > 0 => Ok(line.trim().to_string()),
        _ => Err(Error::Usage("No answer given.".into())),
    }
}

/// The folder typed by a person, as an absolute path.
fn folder(text: &str) -> Result<PathBuf, Error> {
    let expanded = match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            dirs::home_dir().map(|home| home.join(rest.trim_start_matches(['/', '\\'])))
        }
        _ => None,
    };
    std::path::absolute(expanded.unwrap_or_else(|| PathBuf::from(text)))
        .map_err(|_| Error::Usage("That folder name can't be used.".into()))
}

/// Flags win and are remembered; a first run in a terminal asks.
fn choices(args: &SyncArgs) -> Result<(PathBuf, &'static Format), Error> {
    let mut config = store::Config::load()?;
    let terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let missing = |flag: &str| {
        Error::Usage(format!(
            "No choice saved yet. Pass {flag}, or run `bcsync sync` in a terminal."
        ))
    };
    let dest = match (&args.dest, config.dest.take()) {
        (Some(text), _) => folder(text)?,
        (None, Some(saved)) => saved,
        (None, None) if terminal => {
            let text = ask("Folder for your music [~/Music/Bandcamp]: ")?;
            folder(if text.is_empty() {
                "~/Music/Bandcamp"
            } else {
                &text
            })?
        }
        (None, None) => return Err(missing("--dest DIR")),
    };
    let format = match args
        .format
        .or_else(|| config.format.as_deref().and_then(find_format))
    {
        Some(format) => format,
        None if terminal => {
            say("Which format?");
            for (n, f) in FORMATS.iter().enumerate() {
                say(&format!("  {}) {}", n + 1, f.name));
            }
            loop {
                let text = ask("Number [1, flac]: ")?;
                let by_number = text
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| FORMATS.get(n.checked_sub(1)?));
                if text.is_empty() {
                    break &FORMATS[0];
                }
                if let Some(format) = by_number.or_else(|| find_format(&text)) {
                    break format;
                }
            }
        }
        None => return Err(missing("--format FORMAT")),
    };
    config.dest = Some(dest.clone());
    config.format = Some(format.name.into());
    config.save()?;
    Ok((dest, format))
}

fn run_sync(args: SyncArgs) -> Result<u8, Error> {
    let login = Login::open()?;
    // Say "log in first" before asking any questions. The first round uses this read.
    let mut read = Some(match login.load() {
        Err(Error::Store) if args.watch.is_some() => Err(Error::Store),
        other => Ok(other?),
    });
    let (dest, format) = choices(&args)?;
    let mut retry_failed = args.retry_failed;
    let mut round = || {
        let cookie = read.take().unwrap_or_else(|| login.load())?;
        sync::run(cookie, &dest, format, std::mem::take(&mut retry_failed))
            .map(|failed| u8::from(failed > 0))
    };
    match args.watch {
        None => round(),
        Some(hours) => Err(watch(hours, &SystemClock(Instant::now()), round)),
    }
}

/// Sync again and again; only trouble that waiting won't fix ends it.
fn watch(hours: u64, clock: &dyn Clock, mut round: impl FnMut() -> Result<u8, Error>) -> Error {
    loop {
        say(&format!("Sync at {}", store::now()));
        match round() {
            Ok(_) => {}
            Err(e @ (Error::Expired | Error::Usage(_) | Error::Fatal(_))) => return e,
            Err(e) => eprintln!("bcsync: {e}"),
        }
        say(&format!("Next check in {hours} h."));
        clock.sleep(Duration::from_secs(hours * 3600));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct FakeClock(RefCell<Vec<Duration>>);

    impl Clock for FakeClock {
        fn now(&self) -> Duration {
            self.0.borrow().iter().sum()
        }
        fn sleep(&self, d: Duration) {
            self.0.borrow_mut().push(d);
        }
    }

    #[test]
    fn watch_waits_out_passing_trouble_and_ends_on_expired_login() {
        let clock = FakeClock(RefCell::new(Vec::new()));
        let mut results = vec![
            Ok(0),
            Ok(1),
            Err(Error::Blocked),
            Err(Error::Offline),
            Err(Error::DiskFull),
            Err(Error::Store),
            Err(Error::Item("busy".into())),
            Err(Error::Expired),
        ]
        .into_iter();
        let end = watch(3, &clock, || results.next().unwrap());
        assert_eq!(end, Error::Expired);
        assert_eq!(*clock.0.borrow(), vec![Duration::from_secs(3 * 3600); 7]);
    }

    fn sync_args(args: &[&str]) -> Result<SyncArgs, Error> {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        match parse(&args)? {
            Command::Sync(sync) => Ok(sync),
            _ => panic!("not a sync"),
        }
    }

    #[test]
    fn watch_hours() {
        assert_eq!(sync_args(&["sync", "--watch"]).unwrap().watch, Some(6));
        assert_eq!(sync_args(&["sync", "--watch", "2"]).unwrap().watch, Some(2));
        let both = sync_args(&["sync", "--watch", "--format", "ogg"]).unwrap();
        assert_eq!((both.watch, both.format.unwrap().name), (Some(6), "ogg"));
        assert!(sync_args(&["sync", "--watch", "0"]).is_err());
        assert!(sync_args(&["sync", "--watch", "1.5"]).is_err());
    }
}
