#!/bin/sh
# Every check a commit must pass. `./gate.sh` runs all of them, `./gate.sh <part>` only one part.
set -eu
cd "$(dirname "$0")"

lint() {
  cargo fmt --all --check
  cargo clippy --workspace --all-targets --locked -- -D warnings
}
# All tests are in one of these. A new crate is in `crates` and a new file of the server in `server` without a word here.
kills="device_kills hostile kills"
network="network review_web_app"
kills() { only $kills; }
network() { only $network; }
only() {
  for test; do set -- "$@" --test "$test"; shift; done
  cargo test -p server --locked --no-fail-fast "$@"
}
server() {
  set --
  for file in crates/server/tests/*.rs; do
    test=$(basename "$file" .rs)
    case " $kills $network " in *" $test "*) ;; *) set -- "$@" --test "$test" ;; esac
  done
  cargo test -p server --locked --no-fail-fast --lib --bins "$@"
  cargo test -p server --locked --doc
}
sim() { cargo test -p sim --locked; }
seeds() { cargo run --release --locked -p sim -- --seconds 60; }
crates() { cargo test --workspace --exclude server --exclude sim --locked; }
# What works on macOS too. All of it is also in `lint` and `crates`, except `fsevents`, which is empty on Linux,
# and what the client does only there. The Git of Apple, because Homebrew's is too new.
mac() {
  cargo clippy -p client -p fsevents --all-targets --locked -- -D warnings
  PATH=/usr/bin:$PATH cargo test --locked --no-fail-fast -p engine -p fsevents -p protocol -p storage
}
# The same for what depends on the disk with the files of the tests.
mac_client() {
  sysctl hw.ncpu
  disk=$(hdiutil attach -nomount ram://2097152 | tr -d ' \t')
  diskutil apfs create "$disk" direct || true
  mount | grep -i apfs
  PLACES="$PWD/target/tmp:/Volumes/direct:/private/tmp/measure"
  export PLACES
  cargo test --locked -p client --test measure -- --nocapture
  cargo test --locked -p client --test folder a_synced_folder_that_was_deleted || true
  sed -i '' 's/LATENCY: f64 = 0.1/LATENCY: f64 = 0.0/' crates/fsevents/src/lib.rs
  cargo test --locked -p client --test measure -- --nocapture
}
mac_device() {
  time PATH=/usr/bin:$PATH cargo test --locked -p server --test device a_running_device_notices_what_happens_during_a_sync -- --nocapture
}
# The app and the website, in the installed Google Chrome.
web() {
  [ -e web/node_modules ] || npm --prefix web ci --ignore-scripts
  npm --prefix web test
}
# The app with the server itself. `web` has one that is only for the tests.
real() {
  [ -e web/node_modules ] || npm --prefix web ci --ignore-scripts
  cargo build --release --locked -p server
  folder=$(mktemp -d)
  password=$(sed -n 's/^export const PASSWORD = "\(.*\)";$/\1/p' web/tests/server.ts)
  echo "$password" | target/release/lagune-server create "$folder" ada
  target/release/lagune-server serve "$folder" 127.0.0.1:4849 &
  server=$!
  trap 'kill $server; rm -rf "$folder"' EXIT
  for _ in $(seq 50); do ! target/release/lagune-server health 127.0.0.1:4849 2> /dev/null || break; sleep 0.1; done
  # The first one needs an empty account.
  for test in contract real; do
    (cd web && LAGUNE_SERVER=http://localhost:4849 node --test --test-timeout=120000 "tests/$test.test.ts")
  done
}

case ${1:-all} in
  all) lint; crates; server; kills; network; sim; seeds; web; real ;;
  lint | crates | server | kills | network | sim | seeds | web | real | mac | mac_client | mac_device) "$1" ;;
  *) echo "usage: ./gate.sh [lint | crates | server | kills | network | sim | seeds | web | real | mac | mac_client | mac_device]" >&2; exit 1 ;;
esac
