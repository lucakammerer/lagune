#!/bin/bash
# Writes THIRD_PARTY.txt: the libraries in our programs and their licences. Fails if about.toml does not
# accept one of them. For Linux on amd64 and arm64.
set -euo pipefail
cd "$(dirname "$0")"
version=0.9.3
case $(uname -m) in
  x86_64) hash=3ad1e94ea1e63d69d1961f4fb15ccbbe9575d906111f96d2cb4dce6df48f71b4 ;;
  aarch64) hash=eb4d9ff6ebd2518152a8308729431a04b3836e71d2bd5ead7aea69f91a71162e ;;
  *) echo "no cargo-about for this computer" >&2; exit 1 ;;
esac
name=cargo-about-$version-$(uname -m)-unknown-linux-musl
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
curl -fsSL -o "$work/archive" "https://github.com/EmbarkStudios/cargo-about/releases/download/$version/$name.tar.gz"
echo "$hash  $work/archive" | sha256sum -c --quiet
tar xzf "$work/archive" -C "$work" --strip-components 1
"$work/cargo-about" generate --locked --workspace --fail about.hbs -o THIRD_PARTY.txt
# If its code has changed, cargo-about only warns, and takes a text without a name.
grep -q "Copyright (c) Project Nayuki" THIRD_PARTY.txt || { echo "qrcodegen in about.toml is out of date" >&2; exit 1; }
echo "$(wc -l < THIRD_PARTY.txt) lines in THIRD_PARTY.txt"
