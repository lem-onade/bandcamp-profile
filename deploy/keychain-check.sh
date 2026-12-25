#!/bin/sh
# The tests that use the system's real password store. On Linux they get a keyring of
# their own, in a throwaway home: the person's keyring is never touched.
set -eu
cd "$(dirname "$0")/.."
PATH="$HOME/.cargo/bin:$PATH"
export BCSYNC_REAL_STORE=1
run="cargo test --locked --test sync real_store -- --ignored"

if [ "$(uname -s)" != Linux ]; then
    exec $run
fi
# Build first: cargo wants the real home.
cargo test --locked --test sync --no-run
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
home=$(mktemp -d)
trap 'rm -rf "$home"' EXIT
mkdir -m 700 "$home/run"
env -u GNOME_KEYRING_CONTROL HOME="$home" XDG_RUNTIME_DIR="$home/run" \
    XDG_DATA_HOME="$home/share" XDG_CONFIG_HOME="$home/config" \
    dbus-run-session -- sh -c \
    "printf throwaway | gnome-keyring-daemon --unlock --components=secrets >/dev/null 2>&1 && $run"
