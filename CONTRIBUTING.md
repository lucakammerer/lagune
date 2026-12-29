# Contributing

Bugs and ideas belong in the [issues](https://github.com/lucakammerer/lagune/issues), security problems do not: see [SECURITY.md](SECURITY.md). For something large, please open an issue before you write it.

You need Linux, Rust through `rustup`, a C compiler, `strace`, Python, Git older than 2.52, Node 24 and Google Chrome. `./gate.sh web` also downloads Firefox and WebKit for Playwright. If they do not start, `npx playwright-core install-deps firefox webkit` in `web` installs what they need.

- `./gate.sh` runs every check that a commit must pass, `./gate.sh web` or another part only that one. GitHub runs the same for every pull request.
- `cargo run --release -p sim -- --seed N` repeats a history of the simulator. If you find a seed that fails, that alone is a good issue.
- `web/dist` is made from `web/src` by `npm run build` in `web`, and is part of the commit.
- `./image.sh` builds the image and runs the commands of the documents. It needs Docker, and a computer without a container or volume called `lagune`.

A change comes with a test that fails without it. If it decides something that is not obvious, it also has a line in [DECISIONS.md](DECISIONS.md). Commit messages follow [Conventional Commits](https://www.conventionalcommits.org). With a pull request you agree that your change is under the [MIT License](LICENSE).
