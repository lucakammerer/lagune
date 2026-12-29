# Security

Please report a security problem privately, with [Report a vulnerability](https://github.com/lucakammerer/lagune/security/advisories/new) on GitHub, not in an issue. Say which version you used and how to repeat it.

Only the newest release and `main` get corrections.

Known limits:

- The server has no TLS of its own, see [docs/self-hosting.md](docs/self-hosting.md).
- Files are not encrypted on the server. Whoever runs it can read them.
- Every computer that syncs, and every browser that is signed in, can read and change everything of its account.
- A computer that syncs stays signed in until somebody signs it out, in the settings of the app or with `lagune sign-out`. Do that at once if it is lost. The files on it stay there, so its disk should be encrypted. A browser is signed out after 30 days without use, and after 180 days in any case. The app on the home screen of a phone stays signed in that long too, so sign a lost phone out in the settings at once.
- A second factor protects the sign-in, and nothing after it: computers and browsers that are signed in stay so. Its key is in the database of the server as it is, because codes cannot be checked without it, and so it is in every backup. Whoever has one still needs the password. If one is lost, turn the second factor off and on again.
- Backups are not encrypted, see [docs/self-hosting.md](docs/self-hosting.md#back-up).
- Behind a proxy that is not on the same computer, passwords and files are readable on the way between the two.
- Whoever has a link to a file or folder can see and download it until the link ends, and pass it on. For a folder that is everything in it, also what is added later. A link can have a password. The settings of the app list all links and end them at once, but what somebody has downloaded stays with them. A new password does not end them.
