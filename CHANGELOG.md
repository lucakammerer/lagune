# Changelog

## 0.1.0

The first version.

- **Server** as one container for amd64 and arm64. It keeps earlier versions and deleted files, for ever or for a number of days, and an upload never fills the disk.
- **Web app** in German and English: upload, download, preview, move, search, list and tiles. Undo and the trash bring back single files and whole folders, and never replace what is newer. Settings change the password and sign out other browsers.
- **Program `lagune`** for Linux: keeps a folder the same as the server, says what is not synced and why, shows what a sync would do, pauses, and restores earlier versions.
- If two computers change the same file, both versions stay.
- `.gitignore` and `.laguneignore` decide what is not synced. `.git` folders never are.
- After the server was restored from a backup, computers send again what it lacks.
- Guide for a proxy with TLS (Caddy, nginx, Traefik), backups and updates.

Not there yet: signing out a computer that syncs, share links, and programs for macOS, Windows and phones.
