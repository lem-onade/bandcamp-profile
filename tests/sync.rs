//! The real program against the fake Bandcamp.

mod fake;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use fake::{item, serve, track, Item, Login, Server, COOKIE};
use serde_json::Value;

struct Env {
    server: Server,
    dir: tempfile::TempDir,
    store: Store,
}

#[derive(Clone, Copy, PartialEq)]
enum Store {
    /// A file standing in for the password store, so nothing real is touched.
    Pretend,
    /// The real code with no store to reach (Linux).
    #[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
    Missing,
    /// The real store: only `deploy/keychain-check.sh` may ask for it.
    Real,
}

struct Run {
    code: i32,
    out: String,
}

impl Env {
    /// Logged in, against a fake with these purchases.
    fn new(items: Vec<Item>) -> Env {
        let env = Env::logged_out(items, Store::Pretend);
        let login = env.login(COOKIE);
        assert_eq!(login.code, 0, "{}", login.out);
        env
    }

    fn logged_out(items: Vec<Item>, store: Store) -> Env {
        Env {
            server: serve(items, 0),
            dir: tempfile::tempdir().unwrap(),
            store,
        }
    }

    fn vault(&self) -> PathBuf {
        self.dir.path().join("vault")
    }

    /// The login file an older version left.
    fn old_login(&self) -> PathBuf {
        std::fs::create_dir_all(self.config()).unwrap();
        let cookie = self.config().join("cookie");
        std::fs::write(&cookie, COOKIE).unwrap();
        cookie
    }

    fn config(&self) -> PathBuf {
        self.dir.path().join("config")
    }

    fn dest(&self) -> PathBuf {
        self.dir.path().join("music")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bcsync"));
        command
            .args(args)
            .env("BCSYNC_BASE_URL", &self.server.url)
            .env("BCSYNC_CONFIG_DIR", self.config())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if self.store != Store::Real {
            command.env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent/bus");
        }
        if self.store == Store::Pretend {
            command.env("BCSYNC_TEST_STORE", self.vault());
        }
        command
    }

    fn run(&self, args: &[&str]) -> Run {
        finish(self.command(args).spawn().unwrap(), "")
    }

    fn login(&self, cookie: &str) -> Run {
        let command = self.command(&["login", "--plain-file"]).spawn();
        finish(command.unwrap(), cookie)
    }

    fn sync_args(&self) -> Vec<String> {
        let dest = self.dest().display().to_string();
        ["sync", "--dest", &dest, "--format", "flac"]
            .map(String::from)
            .to_vec()
    }

    fn start(&self) -> Child {
        let args = self.sync_args();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.command(&args).spawn().unwrap()
    }

    fn sync(&self) -> Run {
        finish(self.start(), "")
    }

    fn state(&self) -> BTreeMap<String, Value> {
        let text = std::fs::read(self.dest().join(".bcsync/state.json")).unwrap();
        let value: Value = serde_json::from_slice(&text).unwrap();
        assert_eq!(value["version"], 1);
        serde_json::from_value(value["items"].clone()).unwrap()
    }

    /// Files under the destination, without the hidden folder.
    fn tree(&self) -> Vec<String> {
        let mut files = files(&self.dest());
        files.retain(|f| !f.starts_with(".bcsync"));
        files
    }

    fn nothing_unfinished(&self) {
        assert!(!self.dest().join(".bcsync/tmp").exists());
    }
}

fn finish(mut child: Child, input: &str) -> Run {
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    let Output {
        status,
        stdout,
        stderr,
    } = child.wait_with_output().unwrap();
    let out = String::from_utf8(stdout).unwrap() + &String::from_utf8(stderr).unwrap();
    assert!(
        !out.contains("madeUPcookie"),
        "the cookie was printed: {out}"
    );
    Run {
        code: status.code().unwrap_or(-1),
        out,
    }
}

fn files(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            if entry.path().is_dir() {
                folders.push(entry.path());
            } else {
                let relative = entry.path().strip_prefix(root).unwrap().to_path_buf();
                found.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    found.sort();
    found
}

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(60), "never: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

const SUMMARY_NOTHING_NEW: &str = "0 downloaded, 2 already here, 0 failed, 0 not downloadable";

fn two() -> Vec<Item> {
    vec![
        item(1, "Ana Roxanne", "Because of a Flower"),
        track(2, "Khruangbin", "Pelota"),
    ]
}

#[test]
fn full_sync_then_a_run_that_does_nothing() {
    let env = Env::new(two());
    let first = env.sync();
    assert_eq!(first.code, 0, "{}", first.out);
    assert!(first.out.contains("[1/2] Ana Roxanne - Because of a Flower: downloaded to Ana Roxanne/Because of a Flower"), "{}", first.out);
    assert!(first
        .out
        .contains("2 downloaded, 0 already here, 0 failed, 0 not downloadable"));
    assert_eq!(
        env.tree(),
        [
            "Ana Roxanne/Because of a Flower/Ana Roxanne - Because of a Flower - 01 One.flac",
            "Ana Roxanne/Because of a Flower/Ana Roxanne - Because of a Flower - 02 Two.flac",
            "Ana Roxanne/Because of a Flower/cover.jpg",
            "Khruangbin/Pelota.flac",
        ]
    );
    let state = env.state();
    assert_eq!(state.keys().collect::<Vec<_>>(), ["a1", "t2"]);
    assert_eq!(state["t2"]["status"], "done");
    assert_eq!(state["t2"]["path"], "Khruangbin/Pelota.flac");
    let raw = std::fs::read_to_string(env.dest().join(".bcsync/state.json")).unwrap();
    assert!(!raw.contains("http"), "no links in the record: {raw}");
    for file in files(&env.dest()) {
        let bytes = std::fs::read(env.dest().join(&file)).unwrap();
        assert!(
            !String::from_utf8_lossy(&bytes).contains("madeUPcookie"),
            "{file}"
        );
    }
    env.nothing_unfinished();

    env.server.with(|f| f.requests.clear());
    let before = env.tree();
    // The saved folder and format are enough.
    let second = env.run(&["sync"]);
    assert_eq!(second.code, 0);
    assert_eq!(second.out.trim(), SUMMARY_NOTHING_NEW);
    assert_eq!(env.tree(), before);
    for prefix in ["GET /download", "GET /statdownload", "GET /files"] {
        assert_eq!(env.server.count(prefix), 0, "{prefix}");
    }
}

#[test]
fn pages_hidden_twice_bought_and_no_link() {
    let mut hidden = item(4, "D", "Hidden");
    hidden.hidden = true;
    let mut gone = item(5, "E", "No link");
    gone.no_link = true;
    let env = Env::new(vec![
        item(1, "A", "One"),
        track(2, "B", "Two"),
        item(3, "C", "Three"),
        item(3, "C", "Three"),
        hidden,
        gone,
    ]);
    env.server.with(|f| f.page_size = 2);
    let run = env.sync();
    assert_eq!(run.code, 0, "{}", run.out);
    assert!(run.out.contains("E - No link: not downloadable"));
    assert!(
        run.out
            .contains("4 downloaded, 0 already here, 0 failed, 1 not downloadable"),
        "{}",
        run.out
    );
    assert_eq!(
        env.server
            .count("POST /api/fancollection/1/collection_items"),
        3
    );
    assert_eq!(
        env.server.count("POST /api/fancollection/1/hidden_items"),
        1
    );
    assert_eq!(env.state()["a5"]["status"], "not_downloadable");

    // Said once, checked every time.
    let again = env.sync();
    assert!(!again.out.contains("No link"), "{}", again.out);
    assert!(again.out.contains("1 not downloadable"));
    env.server.with(|f| f.items[5].no_link = false);
    assert!(env.sync().out.contains("No link: downloaded"));
}

#[test]
fn moved_and_deleted_music_stays_gone_and_new_purchases_arrive() {
    let env = Env::new(two());
    env.sync();
    std::fs::rename(env.dest().join("Ana Roxanne"), env.dest().join("elsewhere")).unwrap();
    std::fs::remove_file(env.dest().join("Khruangbin/Pelota.flac")).unwrap();
    env.server
        .with(|f| f.items.insert(0, item(9, "New", "Release")));
    let run = env.sync();
    assert!(
        run.out.contains("1 downloaded, 2 already here"),
        "{}",
        run.out
    );
    assert!(!env.dest().join("Ana Roxanne").exists());
    assert!(!env.dest().join("Khruangbin/Pelota.flac").exists());

    // The way the README gets deleted music back.
    std::fs::remove_file(env.dest().join(".bcsync/state.json")).unwrap();
    let back = env.sync();
    assert!(
        back.out.contains("New - Release: already here"),
        "{}",
        back.out
    );
    assert!(
        back.out.contains("2 downloaded, 1 already here"),
        "{}",
        back.out
    );
}

#[test]
fn changing_the_format_only_affects_new_purchases() {
    let env = Env::new(two());
    env.sync();
    env.server.with(|f| f.items.push(track(3, "C", "Later")));
    let run = env.run(&["sync", "--format", "mp3-320"]);
    assert!(
        run.out.contains("1 downloaded, 2 already here"),
        "{}",
        run.out
    );
    assert!(env.dest().join("C/Later.mp3").exists());
    let status = env.run(&["status"]);
    assert!(
        status.out.contains("Format:      mp3-320"),
        "{}",
        status.out
    );
}

#[test]
fn killed_while_downloading() {
    let env = Env::new(two());
    env.server.with(|f| f.items[0].stall = 1);
    let mut child = env.start();
    let part = env.dest().join(".bcsync/tmp/download");
    wait_until("half a download", || {
        part.metadata().is_ok_and(|m| m.len() > 0)
    });
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(env.tree().is_empty());

    let run = env.sync();
    assert_eq!(run.code, 0, "{}", run.out);
    assert!(run.out.contains("2 downloaded"));
    env.nothing_unfinished();
}

#[test]
fn killed_while_unpacking() {
    let mut big = item(1, "A", "Big");
    big.entries = (0..5000).map(|n| format!("{n:05}.flac")).collect();
    let env = Env::new(vec![big]);
    let mut child = env.start();
    let unpacked = env.dest().join(".bcsync/tmp/unpacked");
    wait_until("unpacking", || {
        std::fs::read_dir(&unpacked).is_ok_and(|mut d| d.next().is_some())
    });
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(
        !env.dest().join("A/Big").exists(),
        "killed too late to test anything"
    );
    assert!(unpacked.exists());

    let run = env.sync();
    assert!(run.out.contains("1 downloaded"), "{}", run.out);
    assert_eq!(env.tree().len(), 5000);
    env.nothing_unfinished();
}

#[test]
fn two_thousand_purchases_stopped_partway_and_continued() {
    let items = (1..=2000)
        .map(|n| {
            if n % 20 == 0 {
                item(n, &format!("Band {}", n % 100), &format!("Album {n}"))
            } else {
                track(n, &format!("Band {}", n % 100), &format!("Song {n}"))
            }
        })
        .collect();
    let env = Env::new(items);
    let started = Instant::now();
    let mut child = env.start();
    let lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let seen = lines.take(700).count();
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(seen, 700);
    let done = env.state().len();
    println!("stopped after {done} purchases, {:.1?}", started.elapsed());
    // The 700th line can be out before its record is.
    assert!((699..2000).contains(&done));
    assert_eq!(
        env.server
            .count("POST /api/fancollection/1/collection_items"),
        20
    );

    let started = Instant::now();
    let run = env.sync();
    println!("continued in {:.1?}", started.elapsed());
    assert_eq!(run.code, 0);
    let fetched = 2000 - done;
    // The purchase in flight at the kill may already be in place: then it is recognised.
    assert!(
        run.out
            .contains(&format!("{fetched} downloaded, {done} already here"))
            || run.out.contains(&format!(
                "{} downloaded, {} already here",
                fetched - 1,
                done + 1
            )),
        "{}",
        run.out.lines().last().unwrap()
    );
    assert_eq!(env.state().len(), 2000);
    assert_eq!(env.tree().len(), 1900 + 100 * 3);
    env.nothing_unfinished();

    let started = Instant::now();
    let again = env.sync();
    println!("nothing new in {:.1?}", started.elapsed());
    assert!(again.out.starts_with("0 downloaded, 2000 already here"));
}

const EXPIRED: &str =
    "Your Bandcamp login has expired. Run `bcsync login` and copy the cookie again.";
const BLOCKED: &str = "Bandcamp is blocking automated requests";

#[test]
fn expired_and_blocked_say_different_things() {
    let env = Env::new(two());
    for (login, code, message) in [
        (Login::Unauthorized, 2, EXPIRED),
        (Login::ErrorBody, 2, EXPIRED),
        (Login::Challenge, 1, BLOCKED),
    ] {
        env.server.with(|f| f.login = login);
        for run in [env.sync(), env.run(&["status"])] {
            assert_eq!(run.code, code, "{}", run.out);
            assert!(run.out.contains(message), "{}", run.out);
        }
    }
    // Local facts still print.
    assert!(env.run(&["status"]).out.contains("Format:      flac"));
}

/// With JSON of its own, as the real ones have.
const CHALLENGE: &str =
    r#"<html><title>Just a moment...</title><script>var c = {"rayId":"1"}</script></html>"#;

#[test]
fn a_challenge_while_preparing_stops_the_run_and_counts_no_try() {
    let mut first = track(1, "Ann", "Song");
    first.stat_page = Some(CHALLENGE);
    let env = Env::new(vec![first, track(2, "B", "Next")]);
    let run = env.sync();
    assert_eq!(run.code, 1, "{}", run.out);
    assert!(run.out.contains(BLOCKED), "{}", run.out);
    assert!(!env.dest().join(".bcsync/state.json").exists());
    assert_eq!(env.server.count("GET /statdownload"), 1);
    assert_eq!(env.server.count("GET /download"), 1);
}

#[test]
fn a_challenge_from_the_file_server_stops_the_run_and_counts_no_try() {
    for status in [200, 403] {
        let mut first = track(1, "Ann", "Song");
        first.file_page = Some((status, "text/html", CHALLENGE));
        let env = Env::new(vec![first, track(2, "B", "Next")]);
        let run = env.sync();
        assert_eq!(run.code, 1, "{}", run.out);
        assert!(run.out.contains(BLOCKED), "{}", run.out);
        assert!(!env.dest().join(".bcsync/state.json").exists());
        assert!(env.tree().is_empty());
        assert_eq!(env.server.count("GET /download"), 1);
    }
}

#[test]
fn an_answer_that_is_not_music_is_never_saved() {
    for (kind, body, why) in [
        (
            "text/html; charset=utf-8",
            "<html>Sorry</html>",
            "sent a message instead",
        ),
        (
            "application/json",
            r#"{"error":"expired"}"#,
            "sent a message instead",
        ),
        ("Text/Plain", "expired", "sent a message instead"),
        ("application/octet-stream", "", "sent an empty file"),
        ("audio/flac", "", "sent an empty file"),
    ] {
        let mut single = track(1, "Ann", "Song");
        single.file_page = Some((200, kind, body));
        let env = Env::new(vec![single]);
        let run = env.sync();
        assert_eq!(run.code, 1, "{kind}: {}", run.out);
        assert!(run.out.contains(why), "{kind}: {}", run.out);
        assert_eq!(env.state()["t1"]["status"], "failed");
        assert!(env.tree().is_empty());

        env.server.with(|f| f.items[0].file_page = None);
        assert!(env.sync().out.contains("1 downloaded"));
    }
}

#[test]
fn a_single_is_not_an_album_folder_from_elsewhere() {
    let env = Env::new(vec![track(2, "Ann", "Home")]);
    let ripped = env.dest().join("Ann/Home/01 x.flac");
    std::fs::create_dir_all(ripped.parent().unwrap()).unwrap();
    std::fs::write(&ripped, "from a CD").unwrap();
    let run = env.sync();
    assert!(
        run.out.contains("downloaded to Ann/Home.flac"),
        "{}",
        run.out
    );
    assert_eq!(env.tree(), ["Ann/Home.flac", "Ann/Home/01 x.flac"]);
    assert_eq!(std::fs::read_to_string(&ripped).unwrap(), "from a CD");
}

#[test]
fn a_single_never_takes_the_album_of_the_same_name() {
    let env = Env::new(vec![track(2, "Ann", "Home"), item(1, "Ann", "Home")]);
    env.sync();
    std::fs::remove_file(env.dest().join("Ann/Home.flac")).unwrap();
    std::fs::remove_file(env.dest().join(".bcsync/state.json")).unwrap();
    let run = env.sync();
    assert!(
        run.out.contains("1 downloaded, 1 already here"),
        "{}",
        run.out
    );
    assert_eq!(env.state()["t2"]["path"], "Ann/Home.flac");
    assert_eq!(env.state()["a1"]["path"], "Ann/Home");
    assert!(!env.dest().join("Ann/Home [1]").exists());
}

#[test]
fn a_link_that_comes_back_gets_new_tries() {
    let mut bad = item(1, "A", "Bad");
    bad.corrupt = true;
    let env = Env::new(vec![bad]);
    for _ in 0..5 {
        env.sync();
    }
    env.server.with(|f| f.items[0].no_link = true);
    env.sync();
    env.server.with(|f| {
        f.items[0].no_link = false;
        f.items[0].corrupt = false;
    });
    let run = env.sync();
    assert!(run.out.contains("1 downloaded"), "{}", run.out);
}

#[test]
fn watch_ends_when_the_login_expires() {
    let env = Env::new(two());
    env.sync();
    env.server.with(|f| f.login = Login::Unauthorized);
    let run = env.run(&["sync", "--watch"]);
    assert_eq!(run.code, 2);
    assert!(
        run.out.contains(EXPIRED) && !run.out.contains("Next check"),
        "{}",
        run.out
    );
}

#[test]
fn offline_status_still_prints() {
    let mut env = Env::new(two());
    env.sync();
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    env.server.url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let status = env.run(&["status"]);
    assert_eq!(status.code, 1);
    assert!(
        status.out.contains("Can't reach Bandcamp"),
        "{}",
        status.out
    );
    assert!(status.out.contains("Downloaded:  2"), "{}", status.out);
    assert_eq!(env.sync().code, 1);
}

#[test]
fn login_saves_only_what_bandcamp_accepts() {
    let env = Env::new(two());
    let cookie = env.config().join("cookie");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&cookie), 0o600);
        assert_eq!(mode(&env.config()), 0o700);
    }
    let rejected = env.login("some-other-madeup-value");
    assert_eq!(rejected.code, 2, "{}", rejected.out);
    assert!(!rejected.out.contains("some-other-madeup-value"));
    assert_eq!(env.login("").code, 2);
    assert_eq!(std::fs::read_to_string(&cookie).unwrap(), COOKIE);
    assert_eq!(env.login(&format!("  \"identity={COOKIE}\" \n")).code, 0);
    assert_eq!(std::fs::read_to_string(&cookie).unwrap(), COOKIE);

    // Typed as an argument by mistake: refused and not repeated.
    let dest = format!("--dest={COOKIE}");
    for args in [
        vec!["login", COOKIE],
        vec!["login", "--cookie", COOKIE],
        vec![COOKIE],
        vec!["sync", COOKIE],
        vec!["sync", "--format", COOKIE],
        vec!["status", &dest],
    ] {
        let run = env.run(&args);
        assert_eq!(run.code, 2, "{}", run.out);
    }
}

#[test]
fn not_logged_in_or_no_choice_without_a_terminal() {
    let env = Env::logged_out(two(), Store::Pretend);
    let run = env.sync();
    assert_eq!(run.code, 2);
    assert!(run.out.contains("bcsync login"));
    env.login(COOKIE);
    let run = env.run(&["sync", "--format", "flac"]);
    assert_eq!(run.code, 2);
    assert!(run.out.contains("--dest"), "{}", run.out);
    let run = env.run(&["sync", "--dest", "x"]);
    assert!(run.out.contains("--format"), "{}", run.out);
}

#[test]
fn only_loopback_may_stand_in_for_bandcamp() {
    let mut env = Env::new(two());
    env.server.url = "http://example.com".into();
    let run = env.sync();
    assert_eq!(run.code, 2, "{}", run.out);
    assert!(run.out.contains("BCSYNC_BASE_URL"));
}

#[test]
fn redirect_to_another_host_gets_no_cookie() {
    let env = Env::new(two());
    let other = serve(two(), 0);
    env.server.with(|f| f.files_at = Some(other.url.clone()));
    let run = env.sync();
    assert!(run.out.contains("2 downloaded"), "{}", run.out);
    other.with(|f| {
        assert_eq!(f.requests.len(), 2);
        assert!(
            f.requests.iter().all(|(_, cookie)| !cookie),
            "{:?}",
            f.requests
        );
    });
}

#[test]
fn slow_preparation_and_pushback_are_waited_out() {
    let mut slow = item(1, "A", "Slow");
    slow.not_ready = 3;
    slow.busy = 2;
    slow.limited = 4;
    slow.short = 1;
    let env = Env::new(vec![slow]);
    // Short counts after the 429s, so it needs a fifth retry: the next run.
    let first = env.sync();
    assert!(
        first.out.contains("failed: the connection broke off"),
        "{}",
        first.out
    );
    let run = env.sync();
    assert!(run.out.contains("1 downloaded"), "{}", run.out);
    assert_eq!(env.server.count("GET /statdownload"), 5);
}

#[test]
fn a_broken_purchase_does_not_stop_the_others() {
    let mut short = item(1, "A", "Short");
    short.short = 99;
    let mut corrupt = item(2, "B", "Corrupt");
    corrupt.corrupt = true;
    let mut other = item(3, "C", "Only mp3");
    other.formats = vec!["mp3-320".into(), "aac-hi".into()];
    let mut nothing = item(4, "D", "Nothing");
    nothing.formats.clear();
    let mut empty = item(6, "F", "Empty");
    empty.entries = vec!["folder/".into()];
    let env = Env::new(vec![
        short,
        corrupt,
        other,
        nothing,
        track(5, "E", "Fine"),
        empty,
    ]);
    let run = env.sync();
    assert_eq!(run.code, 1);
    for line in [
        "A - Short: failed: the connection broke off",
        "B - Corrupt: failed: the zip file is broken",
        "C - Only mp3: failed: not offered as FLAC (available: aac, mp3-320)",
        "D - Nothing: failed: Bandcamp offers no downloads for this one",
        "F - Empty: failed: the zip file is empty",
        "1 downloaded, 0 already here, 5 failed",
    ] {
        assert!(run.out.contains(line), "{line}\n{}", run.out);
    }
    assert_eq!(env.tree(), ["E/Fine.flac"]);
    env.nothing_unfinished();
    let status = env.run(&["status"]);
    assert!(
        status.out.contains("B - Corrupt: the zip file is broken"),
        "{}",
        status.out
    );
    assert_eq!(status.code, 1);
}

#[test]
fn five_tries_then_skipped_until_asked() {
    let mut bad = item(1, "A", "Bad");
    bad.corrupt = true;
    let env = Env::new(vec![bad]);
    for _ in 0..5 {
        assert!(env.sync().out.contains("failed: the zip"));
    }
    assert_eq!(env.state()["a1"]["attempts"], 5);
    env.server.with(|f| f.requests.clear());
    let run = env.sync();
    assert_eq!(run.code, 1);
    assert!(
        run.out.contains("skipped after 5 failed tries (the zip"),
        "{}",
        run.out
    );
    assert_eq!(env.server.count("GET /download"), 0);

    env.server.with(|f| f.items[0].corrupt = false);
    let mut args = env.sync_args();
    args.push("--retry-failed".into());
    let run = env.run(&args.iter().map(String::as_str).collect::<Vec<_>>());
    assert!(run.out.contains("1 downloaded"), "{}", run.out);
}

#[test]
fn a_full_disk_stops_the_run_without_counting_a_try() {
    let mut huge = item(1, "A", "Huge");
    huge.huge = true;
    let env = Env::new(vec![huge, track(2, "B", "Next")]);
    let run = env.sync();
    assert_eq!(run.code, 1);
    assert!(
        run.out.contains("Not enough free disk space"),
        "{}",
        run.out
    );
    assert!(!env.dest().join(".bcsync/state.json").exists());
    assert!(env.tree().is_empty());
    assert_eq!(env.server.count("GET /download"), 1);
}

#[test]
fn a_login_lost_midway_is_not_the_purchase_failing() {
    let mut first = item(1, "A", "One");
    first.not_ready = 100_000;
    let env = Env::new(vec![first, track(2, "B", "Two")]);
    let child = env.start();
    wait_until("preparing", || env.server.count("GET /statdownload") > 0);
    env.server.with(|f| f.login = Login::Unauthorized);
    env.server.with(|f| f.items[0].not_ready = 0);
    let run = finish(child, "");
    // The second purchase's download page is refused, and nothing counts against it.
    assert_eq!(run.code, 2, "{}", run.out);
    assert!(run.out.contains(EXPIRED), "{}", run.out);
    assert!(!env.state().contains_key("t2"));
}

#[test]
fn a_second_sync_is_locked_out() {
    let env = Env::new(two());
    env.server.with(|f| f.items[0].stall = 1);
    let mut first = env.start();
    wait_until("the first download", || env.server.count("GET /files") == 1);
    let second = env.sync();
    assert_eq!(second.code, 1);
    assert!(second.out.contains("already running"), "{}", second.out);
    first.kill().unwrap();
    first.wait().unwrap();
}

#[test]
#[ignore = "takes a minute: the real 60 s without data"]
fn a_silent_connection_is_dropped_and_retried() {
    let env = Env::new(two());
    env.server.with(|f| f.items[0].stall = 1);
    let started = Instant::now();
    let run = env.sync();
    println!("{:.0?}: {}", started.elapsed(), run.out);
    assert!(run.out.contains("2 downloaded"));
    assert!((60..90).contains(&started.elapsed().as_secs()));
}

#[test]
fn existing_files_are_adopted_or_left_alone() {
    let env = Env::new(vec![
        item(1, "Ana", "Album"),
        track(2, "Khru", "Pelota"),
        item(3, "Busy", "Folder"),
    ]);
    let dest = env.dest();
    for (file, text) in [
        ("Ana/Album/song.FLAC", "mine"),
        ("Khru/Pelota.flac", "mine too"),
        ("Busy/Folder/notes.txt", "not music"),
    ] {
        std::fs::create_dir_all(dest.join(file).parent().unwrap()).unwrap();
        std::fs::write(dest.join(file), text).unwrap();
    }
    let run = env.sync();
    assert!(
        run.out.contains("1 downloaded, 2 already here"),
        "{}",
        run.out
    );
    assert!(
        run.out.contains("downloaded to Busy/Folder [3]"),
        "{}",
        run.out
    );
    assert_eq!(env.server.count("GET /files"), 1);
    assert_eq!(
        std::fs::read_to_string(dest.join("Khru/Pelota.flac")).unwrap(),
        "mine too"
    );
    assert_eq!(
        std::fs::read_to_string(dest.join("Busy/Folder/notes.txt")).unwrap(),
        "not music"
    );
    assert_eq!(files(&dest.join("Busy/Folder")), ["notes.txt"]);
}

#[test]
fn same_artist_and_title_both_kept() {
    let env = Env::new(vec![
        item(1, "Twin", "Same"),
        item(2, "TWIN", "same"),
        track(3, "Twin", "Song"),
        track(4, "Twin", "Song"),
    ]);
    let run = env.sync();
    assert!(run.out.contains("4 downloaded"), "{}", run.out);
    let state = env.state();
    assert_eq!(state["a1"]["path"], "Twin/Same");
    assert_eq!(state["a2"]["path"], "TWIN/same [2]");
    assert_eq!(state["t4"]["path"], "Twin/Song [4].flac");
}

#[test]
fn a_track_that_arrives_as_a_zip_is_an_album() {
    let mut bundle = track(1, "A", "Bundle");
    bundle.entries = vec!["song.flac".into(), "cover.jpg".into()];
    let env = Env::new(vec![bundle]);
    env.sync();
    assert_eq!(env.tree(), ["A/Bundle/cover.jpg", "A/Bundle/song.flac"]);
    std::fs::remove_file(env.dest().join(".bcsync/state.json")).unwrap();
    assert!(env.sync().out.contains("already here (A/Bundle)"));
}

#[test]
fn hostile_names_stay_inside_and_stay_legal() {
    let long = "x".repeat(400);
    let mut bad = item(1, "../..", "CON");
    bad.entries = vec![
        "../../escape.flac".into(),
        "/etc/passwd".into(),
        "..\\..\\windows.flac".into(),
        "nul.flac".into(),
        format!("{long}.flac"),
        "a?.flac".into(),
        "a*.flac".into(),
    ];
    let env = Env::new(vec![bad, track(2, &long, &long)]);
    let run = env.sync();
    assert_eq!(run.code, 0, "{}", run.out);
    let tree = env.tree();
    assert_eq!(tree.len(), 8, "{tree:?}");
    let folder = "___/_CON/";
    for name in [
        "__/__/escape.flac",
        "etc/passwd",
        "__/__/windows.flac",
        "_nul.flac",
        "a_.flac",
        "2 a_.flac",
    ] {
        assert!(
            tree.contains(&format!("{folder}{name}")),
            "{name}: {tree:?}"
        );
    }
    assert!(tree
        .iter()
        .all(|f| f.split('/').all(|part| part.len() <= 200)));
    // Nothing beside the destination and the config folder.
    let mut beside: Vec<_> = std::fs::read_dir(env.dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    beside.sort();
    assert_eq!(beside, ["config", "music"]);
}

#[test]
fn a_record_it_cannot_read_is_never_replaced() {
    let env = Env::new(two());
    env.sync();
    let path = env.dest().join(".bcsync/state.json");
    for (text, message) in [
        (r#"{"version": 2, "items": []}"#, "newer bcsync"),
        ("{half", "Can't understand"),
    ] {
        std::fs::write(&path, text).unwrap();
        let run = env.sync();
        assert_eq!(run.code, 1);
        assert!(run.out.contains(message), "{}", run.out);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }
}

fn assert_no_cookie_in(folder: &Path) {
    for file in files(folder) {
        let bytes = std::fs::read(folder.join(&file)).unwrap();
        assert!(
            !String::from_utf8_lossy(&bytes).contains("madeUPcookie"),
            "{file}"
        );
    }
}

#[test]
fn login_goes_to_the_password_store_and_logout_removes_it() {
    let env = Env::logged_out(two(), Store::Pretend);
    let login = finish(env.command(&["login"]).spawn().unwrap(), COOKIE);
    assert_eq!(login.code, 0, "{}", login.out);
    assert!(
        login.out.contains("saved in the test password store"),
        "{}",
        login.out
    );
    assert_no_cookie_in(&env.config());
    assert_eq!(env.sync().code, 0);
    let status = env.run(&["status"]);
    assert!(
        status.out.contains("Kept in:     the test password store"),
        "{}",
        status.out
    );

    for _ in 0..2 {
        let out = env.run(&["logout"]);
        assert_eq!(out.code, 0, "{}", out.out);
        assert!(out.out.contains("did not log your browser out"));
    }
    assert!(!env.vault().exists());
    let after = env.sync();
    assert_eq!(after.code, 2);
    assert!(after.out.contains("Not logged in yet"), "{}", after.out);
    // The folder, format and record stay.
    let status = env.run(&["status"]);
    assert!(status.out.contains("Format:      flac"), "{}", status.out);
    assert!(status.out.contains("Downloaded:  2"), "{}", status.out);
    assert!(!status.out.contains("Kept in:"), "{}", status.out);
}

#[test]
fn an_old_login_file_moves_on_the_next_run() {
    let env = Env::logged_out(two(), Store::Pretend);
    let cookie = env.old_login();
    let first = env.sync();
    assert_eq!(first.code, 0, "{}", first.out);
    assert!(
        first.out.contains("Your login moved from a readable file"),
        "{}",
        first.out
    );
    assert!(!cookie.exists());
    assert_no_cookie_in(&env.config());
    assert!(!env.sync().out.contains("moved"));
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn without_a_password_store() {
    let env = Env::logged_out(two(), Store::Missing);
    let login = finish(env.command(&["login"]).spawn().unwrap(), COOKIE);
    assert_eq!(login.code, 1, "{}", login.out);
    assert!(login.out.contains("--plain-file"), "{}", login.out);
    assert!(!login.out.contains("Paste"), "asked anyway: {}", login.out);
    assert!(files(&env.config()).is_empty());
    // Locked or missing is never "logged out".
    let sync = env.sync();
    assert_eq!(sync.code, 1, "{}", sync.out);
    assert!(sync.out.contains("locked or unavailable"), "{}", sync.out);

    let cookie = env.old_login();
    for _ in 0..2 {
        let run = env.sync();
        assert_eq!(run.code, 0, "{}", run.out);
        assert!(
            run.out.contains("warning: your login is still"),
            "{}",
            run.out
        );
        assert!(run.out.contains("--plain-file"));
        assert!(cookie.exists());
    }

    let logout = env.run(&["logout"]);
    assert_eq!(logout.code, 1, "{}", logout.out);
    assert!(logout.out.contains("may remain"), "{}", logout.out);
    assert!(!cookie.exists());
    let status = env.run(&["status"]);
    assert_eq!(status.code, 1, "{}", status.out);
    assert!(status.out.contains("Format:      flac"), "{}", status.out);

    assert_eq!(env.login(COOKIE).code, 0);
    let sync = env.sync();
    assert_eq!(sync.code, 0, "{}", sync.out);
    assert!(!sync.out.contains("warning"), "{}", sync.out);
}

/// Logs out however the test ends, so no entry is left behind.
struct LogOut<'a>(&'a Env);

impl Drop for LogOut<'_> {
    fn drop(&mut self) {
        let _ = self.0.command(&["logout"]).output();
    }
}

#[test]
#[ignore = "uses the real password store: sh deploy/keychain-check.sh"]
fn real_store_keeps_moves_and_forgets_the_login() {
    assert_eq!(
        std::env::var("BCSYNC_REAL_STORE").as_deref(),
        Ok("1"),
        "run `sh deploy/keychain-check.sh`, which keeps your own keyring out of it"
    );
    let env = Env::logged_out(two(), Store::Real);
    let _cleanup = LogOut(&env);
    let login = finish(env.command(&["login"]).spawn().unwrap(), COOKIE);
    assert_eq!(login.code, 0, "{}", login.out);
    assert_no_cookie_in(&env.config());
    let sync = env.sync();
    assert_eq!(sync.code, 0, "{}", sync.out);
    let status = env.run(&["status"]);
    assert_eq!(status.code, 0, "{}", status.out);
    assert!(status.out.contains("Kept in:     "), "{}", status.out);
    assert!(!status.out.contains("the file"), "{}", status.out);

    assert_eq!(env.run(&["logout"]).code, 0);
    let cookie = env.old_login();
    let moved = env.sync();
    assert_eq!(moved.code, 0, "{}", moved.out);
    assert!(moved.out.contains("Your login moved"), "{}", moved.out);
    assert!(!cookie.exists());
    assert_eq!(env.sync().code, 0);

    let out = env.run(&["logout"]);
    assert_eq!(out.code, 0, "{}", out.out);
    let gone = env.sync();
    assert_eq!(gone.code, 2, "{}", gone.out);
    assert!(gone.out.contains("Not logged in yet"), "{}", gone.out);
}
