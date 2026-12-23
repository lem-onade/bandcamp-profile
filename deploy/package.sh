#!/bin/sh
# package.sh ASSET TARGET...: build the release program and pack it as dist/ASSET.
# Several targets (macOS) are joined into one program.
set -eu
cd "$(dirname "$0")/.."
asset=$1
shift
exe=bcsync
for target in "$@"; do
    rustup target add "$target"
    case $target in
        *windows*)
            exe=bcsync.exe
            # Carry the C runtime inside, so nothing has to be installed.
            RUSTFLAGS="-C target-feature=+crt-static" cargo build --release --locked --target "$target"
            ;;
        *) cargo build --release --locked --target "$target" ;;
    esac
done

mkdir -p dist/bin
case $1 in
    *apple*)
        # shellcheck disable=SC2046
        lipo -create -output dist/bin/$exe $(for t in "$@"; do echo "target/$t/release/$exe"; done)
        codesign --force --sign - dist/bin/$exe
        codesign --verify dist/bin/$exe
        ;;
    *) cp "target/$1/release/$exe" dist/bin/$exe ;;
esac
case $1 in
    *musl*)
        if ! ldd dist/bin/$exe 2>&1 | grep -Eq 'statically linked|not a dynamic executable'; then
            echo "the Linux program is not static" >&2
            exit 1
        fi
        ;;
esac
dist/bin/$exe --version
case $asset in
    *.zip) (cd dist/bin && 7z a "../$asset" $exe) ;;
    *) tar -C dist/bin -czf "dist/$asset" $exe ;;
esac
