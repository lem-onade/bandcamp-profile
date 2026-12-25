# bcsync

Keeps a folder on your computer in sync with the music you bought on Bandcamp.
Run it once and everything downloads. Run it again and only new purchases are fetched.
It is one small program: nothing else to install.

## 1. Download

You type these commands in a terminal (Terminal on macOS and Linux, Command Prompt
or PowerShell on Windows).

**macOS** (Intel and Apple):

```sh
curl -L https://github.com/lem-onade/bandcamp-profile/releases/latest/download/bcsync-macos.tar.gz | tar xz
```

Use this command instead of your browser. bcsync is not registered with Apple (that costs
a yearly fee), so macOS blocks a copy downloaded with a browser.

**Linux**, most computers:

```sh
curl -L https://github.com/lem-onade/bandcamp-profile/releases/latest/download/bcsync-linux-x86_64.tar.gz | tar xz
```

For a Raspberry Pi or another ARM computer (64-bit), use `bcsync-linux-arm64.tar.gz` instead.

**Windows**: download
[bcsync-windows-x86_64.zip](https://github.com/lem-onade/bandcamp-profile/releases/latest/download/bcsync-windows-x86_64.zip),
right-click it and choose **Extract All**. Open the extracted folder, click in the address bar,
type `cmd` and press Enter. The program is not signed, so Windows may say "Windows protected
your PC": click **More info**, then **Run anyway**.

In the commands below, type `./bcsync` on macOS and Linux and `.\bcsync` on Windows.

## 2. Log in

```sh
./bcsync login
```

It explains how to copy the `identity` cookie from your browser, where you are already
logged in to Bandcamp. Paste it and press Enter. Nothing shows while you paste; that is
on purpose.

Anyone who has this value can use your Bandcamp account, so don't send it to people.
bcsync checks it with Bandcamp, saves it in your computer's password store (macOS Keychain,
Windows Credential Manager, or GNOME Keyring, KWallet and the like on Linux) and never prints
it. A password store protects copies of your files and backups. It does not protect you from
harmful software already running as you.

A login saved by an older bcsync, as a readable file, moves to the password store by itself
the next time you run it.

On macOS you may be asked for permission again after bcsync is updated, because the program
is not signed by a registered developer: choose **Always Allow**.

**No password store?** On a computer without one, such as a Raspberry Pi with no screen, run
`./bcsync login --plain-file`. The login is then kept in a file that only your user account
can open. Anyone who can read your files or backups can use it.

**Log out** with `./bcsync logout`. It removes bcsync's copy of your login and keeps your
folder, format and music. Your browser stays logged in.

## 3. Download your music

```sh
./bcsync sync
```

The first time it asks for a folder (press Enter for `Music/Bandcamp`) and a format
(press Enter for FLAC). Albums go into `Artist/Album/`, single tracks become
`Artist/Title.flac`.

A large library takes hours, because bcsync asks Bandcamp for one thing at a time.
You can stop it at any moment (Ctrl+C) and start it again; it continues where it was.

To choose without being asked, or to change your mind later:

```sh
./bcsync sync --dest ~/Music/Bandcamp --format mp3-320
```

Formats: `flac`, `mp3-320`, `mp3-v0`, `aac`, `alac`, `wav`, `aiff`, `ogg`.
A new format applies to new purchases only.

## 4. Keep it up to date

The easy way: leave it running. It checks every 6 hours, or every so many hours if you
add a number.

```sh
./bcsync sync --watch
./bcsync sync --watch 24
```

Or let your computer start it. In both examples, move the program to your home folder
and run `bcsync sync` by hand once first.

**Linux (cron):** cron can only read your login while the password store is unlocked, which
normally means you are logged in to the desktop (or you used `login --plain-file`). Run `crontab -e` and add this line to sync every 6 hours:

```
0 */6 * * * $HOME/bcsync sync >> $HOME/bcsync.log 2>&1
```

**macOS (launchd):** save this as `~/Library/LaunchAgents/bcsync.plist`, with your user
name instead of `YOU`, then run `launchctl load ~/Library/LaunchAgents/bcsync.plist`.

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>bcsync</string>
  <key>ProgramArguments</key>
  <array><string>/Users/YOU/bcsync</string><string>sync</string></array>
  <key>StartInterval</key><integer>21600</integer>
  <key>StandardOutPath</key><string>/Users/YOU/bcsync.log</string>
  <key>StandardErrorPath</key><string>/Users/YOU/bcsync.log</string>
</dict>
</plist>
```

## When something goes wrong

`./bcsync status` shows whether your login works, your folder and format, the last sync,
and every purchase that failed, with the reason.

- **"Your Bandcamp login has expired"**: run `./bcsync login` again and copy a fresh cookie.
- **"Your computer's password store is locked or unavailable"**: unlock it (on Linux, log in
  to the desktop) and try again.
- **"Bandcamp is blocking automated requests"**: wait a while and sync again. Your login is fine.
- **A purchase failed**: the others still download. It is tried again on later syncs, five
  times in all. After that, `./bcsync sync --retry-failed` tries again.
- **Not downloadable**: Bandcamp gives no download for it (for example merch only).
- **Not enough free disk space**: bcsync always leaves 1 GB free. Make room and sync again.

## Getting deleted music back

bcsync remembers what it downloaded, so music you move, rename or delete is not fetched
again. To get deleted music back, delete the file `.bcsync/state.json` in your music folder
(`.bcsync` is a hidden folder) and sync again. Files still in their original place are
kept as they are; everything else downloads again. Nothing is ever overwritten.

## Where things are kept

| What | Where |
| --- | --- |
| Your login | your computer's password store, under the name `bcsync`; with `--plain-file`, the file `cookie` in the folder below |
| Your choices | `~/.config/bcsync` (Linux), `~/Library/Application Support/bcsync` (macOS), `%APPDATA%\bcsync` (Windows) |
| What has been downloaded | `.bcsync/state.json` inside your music folder |

Set `BCSYNC_CONFIG_DIR` to keep the choices somewhere else. Each such folder has its own login.

## Working on bcsync

`sh deploy/checks.sh` runs formatting, lint and tests. The tests run the real program
against a fake Bandcamp (`tests/fake/`) and never touch your password store.
`sh deploy/keychain-check.sh` tests the real one; on Linux it uses a throwaway keyring.
The fake also runs on its own:

```sh
cargo run --example fake_bandcamp
BCSYNC_BASE_URL=http://127.0.0.1:8765 BCSYNC_CONFIG_DIR=/tmp/bcsync-try cargo run -- login --plain-file
```

`BCSYNC_BASE_URL` accepts only addresses on this computer.

A release is published by pushing a tag that matches the version in `Cargo.toml`,
for example `v0.1.0`. Merging publishes nothing.

MIT licensed.
