# Cloud (working title)

A self-hosted file cloud with the sync quality of Dropbox. Files only: no calendar, chat, office or app store.

## Promise
1. Never lose or silently change a byte. When unsure, keep both versions.
2. The folder behaves like a normal local folder, offline included.
3. The user always sees what is synced, what is not, and why.

## Architecture
- **Engine (`crates/engine`)**: pure Rust, no IO, no clock, no threads. Keeps three trees (remote, local, last synced) and derives operations from their difference. Same input and seed, same result.
- **Simulator (`crates/sim`)**: runs several engines against an in-memory server and file system with random edits, moves, crashes, reordered and lost messages, full disks and clock jumps. Afterwards all devices must converge and every byte ever written must exist in a tree, a conflict copy or the version history.
- **Storage**: content-defined chunks (FastCDC), BLAKE3 addresses, dedupe, only changed chunks travel. Uploads commit atomically after all chunks are verified.
- **Server (`crates/server`)**: one binary. Metadata in SQLite, chunks on disk or S3. An append-only journal with a cursor per device, so clients ask "what changed since N" and never crawl folders.
- **Client (`crates/client`)**: daemon and CLI, native file events, periodic full verification.
- **Identity**: files have stable ids, so a move or rename is one operation, not delete plus upload.
- **Ignore rules**: `.gitignore` is respected by default inside Git repositories, plus `.cloudignore`. A `.git` folder is synced as one consistent snapshot or not at all, never file by file.

## Platforms
Rust does everything except the thin layer each system demands.

| Platform | Integration | Shell |
|---|---|---|
| macOS, iOS | File Provider, files on demand | Swift |
| Windows | Cloud Files API, files on demand | Rust |
| Linux | normal folder, FUSE later | Rust |
| Android | DocumentsProvider | Kotlin |
| Web | browse, upload, preview, share links | TypeScript |

## Not in version 1
End-to-end encryption, LAN sync, online editing, teams with roles, comments.

## Release gates ("perfect" means all of these)
- 100,000 simulated histories in a row without a violation, and 24 hours of simulation on the release build.
- `kill -9` at any point during sync, followed by a restart, loses nothing.
- 700,000 small files: a scan with no changes stays under 10 s and 300 MB of memory; one changed file is on its way within 2 s.
- Names that differ only in case or Unicode form, very long paths, symlinks and read-only files behave as documented on every platform.
- A restore from backup is rehearsed and documented.
- No known bug that can lose data. Two weeks of shadow mode on a copy of real data.
