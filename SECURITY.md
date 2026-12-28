# Security

Please report a security problem privately, with [Report a vulnerability](https://github.com/lucakammerer/lagune/security/advisories/new) on GitHub, not in an issue. Say which version you used and how to repeat it.

Only the newest release and `main` get corrections.

Known limits:

- The server has no TLS of its own, see [docs/self-hosting.md](docs/self-hosting.md).
- Files are not encrypted on the server. Whoever runs it can read them.
- Every computer that syncs, and every browser that is signed in, can read and change everything of its account.
- A computer that syncs cannot be signed out yet, for example after it was stolen. A new password signs out only browsers.
- Behind a proxy that is not on the same computer, passwords and files are readable on the way between the two.
