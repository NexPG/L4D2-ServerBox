# Architecture (planned)

## Overview

```text
┌───────────────────────────────────────────────────────────────┐
│ apps/desktop   eframe/egui GUI binary (single .exe)          │
│   dashboard · settings forms · addon list · logs · RCON      │
└───────────────────────────┬───────────────────────────────────┘
                            │ direct Rust API calls
┌───────────────────────────▼───────────────────────────────────┐
│ crates/serverbox-core                                        │
│  profile/config · docker · addons · workshop · rcon · steam  │
│  jobs/progress · state · backup · diagnostics                 │
└───────────────┬──────────────────────────────┬────────────────┘
                │ Docker Engine API            │ filesystem / network
┌───────────────▼──────────────┐   ┌───────────▼────────────────┐
│ Docker Desktop / Engine      │   │ local L4D2 install, Steam  │
│ pinned L4D2 server image     │   │ Web API, credentials       │
└──────────────────────────────┘   └────────────────────────────┘
```

No webview, no Node.js, no sidecar processes: the GUI and the core are one
native binary, so the utility stays at a few tens of MB of RAM.

## Design principles

1. **Core has no UI dependency.** All logic lives in `serverbox-core` so it can
   be reused by the Tauri app, a CLI (tests/automation) and future headless modes.
2. **Long operations are jobs.** Image pull, addon sync and Workshop download
   run in background Tokio tasks; the GUI polls a shared job state on each egui
   frame and never blocking-waits on a command.
3. **Declarative profiles.** A server profile is a TOML/JSON document describing
   the desired container: image tag/digest, env vars, ports, mounts, restart
   policy, labels. `reconcile(profile)` makes reality match the profile.
4. **Bind mounts are the source of truth.** `addons/`, `cfg/` and `workshop/`
   live in the app data folder on the host, so the utility — not the container —
   owns addon files and configs.
5. **Safe by default.** Desync/stale-file cleanup is opt-in; settings changes
   that require a container recreate are reported explicitly; secrets are
   stored in Windows Credential Manager.

## Data layout (portable mode)

```text
L4D2ServerBox.exe
portable              # marker file: store data next to the exe
data/
  app.toml            # UI prefs, paths, image ref
  profiles/<id>.toml  # per-server settings (no secrets)
  servers/<id>/
    addons/           # VPK files + addonlist.txt, bind-mounted into container
    cfg/              # server.cfg and related configs
    workshop/         # downloaded workshop content / cache
    backups/          # before destructive syncs
  jobs/               # job history
  logs/               # mirrored console/runtime logs
    crashes/<id>/     # crash reports written by the container entrypoint
```

Without the `portable` marker, data goes to `%APPDATA%\L4D2ServerBox\data`.
Moving the data folder to another disk writes a `location.toml` pointer next to
the stable base folder (`%APPDATA%\L4D2ServerBox` or the exe folder in portable
mode), so the next start resolves the selected folder.

## Key flows

- **Create server:** validate Docker → resolve/pin image → create host folders →
  write profile → create container with labels/mounts/ports → start → health check.
- **Sync addons:** detect Steam path → read local `addonlist.txt` + VPKs → diff by
  size/hash → backup host mount → copy enabled VPKs → write `addonlist.txt` →
  platform-specific apply (restart or RCON) → report job result.
- **Edit config:** structured settings → regenerate env/args → recreate container
  when required; raw `server.cfg` edits are written to the bind mount and can be
  applied with RCON `exec server.cfg`.

See [docs/research/](research/) for the facts behind these decisions.
