# Changelog

## 0.1.1

Please update the server, and change the password once if a computer was lost or somebody else may know it.

- **Sign out computers that sync**, one or all others, in the settings of the app or with `lagune devices` and `lagune sign-out`. That needs the password. A new password can sign out all of them too, also with `lagune-server password`.
- **A browser is signed out** after 30 days without use, and after 180 days in any case. Those that are signed in now count from the update on.
- **What a browser keeps works only for the app**, and what a computer keeps only for the program.
- **More limits for strangers**: networks with IPv6 share their tries to sign in, only a few can wait for that at once, and there are at most 1,000 connections.
- The log says who signed in, and who had a wrong password.
- `lagune-server create` wants at least 12 characters. The password from the first start does not have to stay in `.env`.
- The guide for backups makes a file that only its owner can read. Older ones may be readable for others on that computer: `chmod 600` changes that.

To go back to 0.1.0, restore the backup from before the update.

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
