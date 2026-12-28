# Security

Please report a security problem privately, with [Report a vulnerability](https://github.com/lucakammerer/lagune/security/advisories/new) on GitHub, not in an issue. Say which version you used and how to repeat it.

Only the newest release and `main` get corrections.

Known limits:

- The server has no TLS of its own, see [docs/self-hosting.md](docs/self-hosting.md).
- Files are not encrypted on the server. Whoever runs it can read them.
- Every signed-in device can read, change and sign out everything of its account.
