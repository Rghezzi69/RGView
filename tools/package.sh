#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Makes the archives cargo-packager does not (spec 6.3):
#   tools/package.sh zip [profile]   Windows portable ZIP from target/<profile>/rgview.exe
#   tools/package.sh tar [profile]   Linux tar.gz from target/<profile>/rgview
# The profile is `release` unless given (the release workflow uses `dist`). Build first with
# `cargo build --release -p rgview-app`. Archives go to target/packages.
# Each holds the program, LICENSE and README.md. "Portable" only means nothing is installed:
# settings are still kept in the user's settings folder (portable mode is out of scope).
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)"
out="target/packages"
mkdir -p "$out"
bin="target/${2:-release}"

case "${1:-}" in
    zip)
        name="rgview_${version}_windows_x64"
        stage="target/stage/$name"
        rm -rf "$stage" && mkdir -p "$stage"
        cp "$bin/rgview.exe" LICENSE README.md "$stage/"
        rm -f "$out/$name.zip"
        # PowerShell's Compress-Archive is on every Windows PC and CI runner.
        powershell -NoProfile -Command \
            "Compress-Archive -Path '$stage' -DestinationPath '$out/$name.zip'"
        echo "$out/$name.zip"
        ;;
    tar)
        name="rgview_${version}_linux_x64"
        stage="target/stage/$name"
        rm -rf "$stage" && mkdir -p "$stage"
        cp "$bin/rgview" LICENSE README.md "$stage/"
        chmod 755 "$stage/rgview"
        tar -C target/stage -czf "$out/$name.tar.gz" "$name"
        echo "$out/$name.tar.gz"
        ;;
    *)
        echo "usage: tools/package.sh zip|tar" >&2
        exit 2
        ;;
esac
