# Specification

A self-hosted file cloud with the sync quality of Dropbox. Files only: no calendar, chat, office or app store. This says what Lagune is meant to be. What is there today and what is not stands at each point and in the table below.

## Promise
1. Never lose or silently change a byte. When unsure, keep both versions.
2. The folder behaves like a normal local folder, offline included.
3. The user always sees what is synced, what is not, and why.

## Architecture
- **Engine (`crates/engine`)**: pure Rust, no IO, no clock, no threads. Keeps three trees (remote, local, last synced) and derives operations from their difference. Same input and seed, same result.
- **Simulator (`crates/sim`)**: runs several engines against an in-memory server and file system with random edits, moves, crashes, reordered and lost messages and full disks. Afterwards all devices must converge and every byte ever written must exist in a tree, a conflict copy or the version history.
- **Storage (`crates/storage`)**: content-defined chunks (FastCDC), BLAKE3 addresses, dedupe, only changed chunks travel. Uploads commit atomically after all chunks are verified.
- **Server (`crates/server`)**: one binary. Metadata in SQLite, chunks on the disk. An append-only journal with a cursor per device, so clients ask "what changed since N" and never crawl folders. The web app is in the same binary.
- **Client (`crates/client`)**: the program `lagune`, with native file events and a periodic full verification.
- **Identity**: files have stable ids, so a move or rename is one operation, not delete plus upload.
- **Ignore rules**: `.gitignore` is respected by default inside Git repositories, plus `.laguneignore`. A `.git` folder is never synced file by file. Today it is not synced at all.

## Platforms
Rust does everything except the thin layer each system demands.

| Platform | Integration | State |
|---|---|---|
| Linux | normal folder, `lagune sync` | there |
| Web | browse, upload, preview, earlier versions | there |
| Web | share links | planned |
| macOS | normal folder, `lagune sync` | in work |
| macOS, iOS | File Provider, files on demand | planned |
| Windows | Cloud Files API, files on demand | planned |
| Android | DocumentsProvider | planned |
| Server | chunks on S3 instead of the disk | planned |

## Not in version 1
End-to-end encryption, LAN sync, online editing, teams with roles, comments.

## Release gates
What has to hold before version 1. Lagune is not there yet.
- 100,000 simulated histories in a row without a violation, and 24 hours of simulation on the release build.
- `kill -9` at any point during sync, followed by a restart, loses nothing.
- 700,000 small files: a scan with no changes stays under 10 s and 300 MB of memory; one changed file is on its way within 2 s.
- Names that differ only in case or Unicode form, very long paths, symlinks and read-only files behave as documented on every platform.
- A restore from backup is rehearsed and documented.
- No known bug that can lose data. Two weeks beside another cloud on a copy of real data.
