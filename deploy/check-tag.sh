#!/bin/sh
# Fail unless the tag is "v" plus the version in Cargo.toml.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
if [ "$1" != "v$version" ]; then
    echo "tag $1 does not match version $version in Cargo.toml" >&2
    exit 1
fi
