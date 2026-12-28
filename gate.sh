#!/bin/sh
# Every check a commit must pass. `./gate.sh` runs all of them, `./gate.sh <part>` only one part.
set -eu
cd "$(dirname "$0")"

lint() {
  cargo fmt --all --check
  cargo clippy --workspace --all-targets --locked -- -D warnings
}
# All tests are in one of these three. A new crate is in the last one without a word here.
server() { cargo test -p server --locked; }
sim() {
  cargo test -p sim --locked
  cargo run --release --locked -p sim -- --seconds 60
}
crates() { cargo test --workspace --exclude server --exclude sim --locked; }
# The app and the website, in the installed Google Chrome.
web() {
  [ -e web/node_modules ] || npm --prefix web ci --ignore-scripts
  npm --prefix web test
}

case ${1:-all} in
  all) lint; crates; server; sim; web ;;
  lint | crates | server | sim | web) "$1" ;;
  *) echo "usage: ./gate.sh [lint | crates | server | sim | web]" >&2; exit 1 ;;
esac
