<img src="web/icons/icon.svg" width="72" height="72" alt="">

# Lagune

Lagune keeps a folder in sync across your Linux computers, through your own server, and keeps earlier versions. Everywhere else you open it in the browser.

![The app in the browser, with folders on the left and files on the right](docs/lagune.png)

You can try it at https://lagune.lucakammerer.de without an account.

## Quick start

You need Docker.

```sh
docker run -d --name lagune -p 127.0.0.1:8000:8000 \
  -v lagune:/data \
  -e LAGUNE_ACCOUNT=you \
  -e LAGUNE_PASSWORD=your-password \
  ghcr.io/lucakammerer/lagune
```

Then open http://localhost:8000 and sign in. To reach it from other computers, it needs a proxy with TLS: [docs/self-hosting.md](docs/self-hosting.md) has that, backups and updates.

## Sync a folder

On Linux, with amd64 or arm64. This gets the program `lagune`:

```sh
curl -fsSL "https://github.com/lucakammerer/lagune/releases/latest/download/lagune-linux-$(uname -m).tar.gz" | tar xz lagune
sudo mv lagune /usr/local/bin/
```

Sign this computer in. It reads the password from its input. `laptop` is a name by which you recognise the computer.

```sh
lagune login http://localhost:8000 you laptop
```

Then keep a folder the same as the server, until you stop it:

```sh
mkdir -p ~/Lagune
lagune sync ~/Lagune
```

`lagune status` says what is not synced, and why. `lagune` alone lists all commands.

What a `.gitignore` names is not synced, unless Git tracks it. A `.laguneignore` works the same way and decides before it. `.git` folders are never synced.

## State

This is an early version. Keep a backup of everything you put in it.

| | |
|---|---|
| Sync on Linux, also after working offline | there |
| Web app: upload, download, preview, move, search, undo | there |
| Earlier versions and deleted files | there |
| If two computers change the same file, both versions stay | there |
| Signing out a computer that syncs, for example a stolen one | planned |
| Share links | planned |
| Programs for macOS and Windows | planned |
| Apps for phones | planned |
| End-to-end encryption | not planned for version 1 |

## How it is built

Rust for the server and the program, TypeScript without a framework for the web app, which is part of the server.

- `crates/engine` compares the server, the folder and what was synced last, and decides what to do. It touches no disk, no clock and no network.
- `crates/sim` runs that engine through random histories with crashes, lost messages, full disks and users who contradict each other, and checks that no byte is lost.
- `crates/storage` cuts files into chunks, so that only what changed travels. `crates/server` keeps them, with a journal of all changes.
- `crates/client` is the program `lagune`.

[SPEC.md](SPEC.md) says what Lagune is meant to be, [DECISIONS.md](DECISIONS.md) why it is as it is.

## Licence

[MIT](LICENSE). Photos and fonts in the sample files of the demo have [their own](demo/SOURCES.md). The licences of the libraries are in every release and in the image under `/licenses`.
