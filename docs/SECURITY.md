# Security Notes

- The utility must never ship or commit real secrets: RCON passwords, Steam
  tokens, GSLT, web panel passwords or personal Steam paths.
- Secrets belong in Windows Credential Manager via the `keyring` crate, with a
  clearly documented fallback for portable/offline use.
- Never expose RCON or the app UI to the public internet; bind any local HTTP
  listener to `127.0.0.1` only.
- Docker socket access is equivalent to local admin. Document this and prefer
  the Docker Desktop named pipe over a TCP socket without TLS.
- Addon sync must not delete host files unless the user explicitly enables
  cleanup; always keep a backup of `addonlist.txt` and replaced VPKs.
- Validate all user-provided paths and Workshop IDs; no shell interpolation.

Report security issues privately to the maintainer rather than in public issues.
