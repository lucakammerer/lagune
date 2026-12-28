# Lagune

Lagune keeps a folder the same on all your computers, through a server of your own, and keeps earlier versions.

It is written in Rust: a server with a web app, and a program for the computers that sync. This is an early version. Keep a backup of everything you put in it.

## State

| | |
|---|---|
| Sync between Linux computers, also after working offline | there |
| Web app: browse, upload, download, preview, move, search | there |
| Earlier versions and deleted files | there |
| Both versions stay if two devices change the same file | there |
| `.gitignore` and `.laguneignore` | there |
| Share links | planned |
| Programs for macOS and Windows, apps for phones | planned |

There is no released image or program yet.

## Try it

With Rust and a C compiler, on Linux. The server makes one account with sample files:

```
LAGUNE_ACCOUNT=ada LAGUNE_PASSWORD=sixteen-letters-or-more \
  cargo run --release -p server -- demo "$(mktemp -d)" 127.0.0.1:8000 demo
```

Then open http://localhost:8000/app in Chrome or Firefox.

A folder on the same computer, in a second terminal:

```
cargo build --release -p client
mkdir ~/Lagune
echo sixteen-letters-or-more | target/release/lagune login http://127.0.0.1:8000 ada laptop
target/release/lagune sync ~/Lagune
```

`target/release/lagune` without anything behind it lists all commands. Between two computers the server needs a proxy with TLS in front of it, see `compose.yaml`.

## How it is built

- `crates/engine` compares what the server has, what the folder has and what was synced last, and decides what to do. It reads no disk, no clock and no network.
- `crates/sim` runs that engine through random histories with crashes, lost messages, full disks and users who contradict each other.
- `crates/storage` cuts files into chunks, `crates/server` keeps them with a journal of all changes, `crates/client` is the program `lagune`.
- `web` is the web app, in TypeScript without a framework. It is part of the server.

[SPEC.md](SPEC.md) says what Lagune is meant to be, [DECISIONS.md](DECISIONS.md) why it is as it is. `./gate.sh` runs every check.

## Licence

[MIT](LICENSE). The fonts and pictures have their own licences: [fonts](web/fonts/SOURCES.md), [website](web/site/SOURCES.md), [sample files](demo/SOURCES.md).
