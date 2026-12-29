#!/bin/sh
# Every check a commit must pass. `./gate.sh` runs all of them, `./gate.sh <part>` only one part.
set -eu
cd "$(dirname "$0")"

lint() {
  cargo fmt --all --check
  cargo clippy --workspace --all-targets --locked -- -D warnings
}
# All tests are in one of these. A new crate is in `crates` and a new file of the server in `server` without a word here.
kills="device_kills hostile kills server_kills"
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
    case " $kills $network update " in *" $test "*) ;; *) set -- "$@" --test "$test" ;; esac
  done
  cargo test -p server --locked --no-fail-fast --lib --bins "$@"
  cargo test -p server --locked --doc
}
# The program of the first release with this server.
update() {
  name=lagune-linux-$(uname -m).tar.gz
  case $(uname -m) in
    x86_64) hash=5a50bb7f8644f7ef10063b158384a0ddbb94c9049e21fe69ae2d37e01f473a22 ;;
    aarch64) hash=d7e4b066eaa37225dbb2767020e41a11327f1734295b287784971b5b2fdab398 ;;
  esac
  mkdir -p target/0.1.0
  curl -fsSL --retry 5 --retry-all-errors -o "target/0.1.0/$name" "https://github.com/lucakammerer/lagune/releases/download/v0.1.0/$name"
  echo "$hash  target/0.1.0/$name" | sha256sum -c -
  tar xzf "target/0.1.0/$name" -C target/0.1.0 lagune
  export LAGUNE_0_1_0="$PWD/target/0.1.0/lagune"
  only update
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
mac_client() { PATH=/usr/bin:$PATH cargo test --locked --no-fail-fast -p client -p sim; }
mac_device() { PATH=/usr/bin:$PATH cargo test --locked --no-fail-fast -p server --test device --test device_kills; }
# The app and the website, in the installed Google Chrome. What browsers do with files, in the others too.
web() {
  browsers
  npm --prefix web test
}
browsers() {
  [ -e web/node_modules ] || npm --prefix web ci --ignore-scripts
  (cd web && npx playwright-core install firefox webkit)
}
# The app with the server itself. `web` has one that is only for the tests.
real() {
  browsers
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
  all) lint; crates; server; kills; network; update; sim; seeds; web; real ;;
  lint | crates | server | kills | network | update | sim | seeds | web | real | mac | mac_client | mac_device) "$1" ;;
  *) echo "usage: ./gate.sh [lint | crates | server | kills | network | update | sim | seeds | web | real | mac | mac_client | mac_device]" >&2; exit 1 ;;
esac
