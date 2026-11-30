# L4D2 ServerBox

A portable Windows utility for managing **one Left 4 Dead 2 dedicated server in
Docker**, with a Rust GUI and a CLI that share the same `serverbox-core` logic.

## Features

- Docker lifecycle: pull, create, start, stop, restart, remove, live resource
  limits, pull progress and status/A2S monitoring.
- Addon sync: copy selected addons from the local game, delete selected from the
  server, full two-way sync, Workshop titles and artwork.
- Config profiles: named sets of launch arguments and server configs.
- MOTD editor with a live HTML preview.
- Internet access: Steam group ID with guided tooltips for router port forwarding.
- MOTD editor with uploaded images and an enable/disable setting in server.cfg.
- Context help: translucent blue `?` markers with detailed explanations on
  hover, and logically enabled/disabled action buttons.

## Where the server files come from

The `left4devops/l4d2` Docker image runs SteamCMD on first start with
`login anonymous` and `app_update 222860` — the free Left 4 Dead 2 dedicated
server package from Valve's Steam servers. **No Steam account or login is
required.** No game files are bundled with this utility. The download happens
inside the container, once per container: removing the container also removes
the installed game files, so the next `Create` downloads them again. Profiles,
configs and addons live on the host and are not deleted with the container.

## What you need to configure

- **Docker Desktop** must be installed and running; the utility connects to the
  local Docker Engine automatically. You do not enter a Docker path.
- **Only the local game folder** is needed if you want to copy addons from your
  game to the server. Auto-detect uses the Steam registry/library folders; if
  it fails, the utility says so clearly and you can pick the path manually in
  Addons. You do not enter a Steam path.
- Any failure (Docker unavailable, game folder missing, unreadable configs,
  image upload/delete errors, addon title lookup errors) is reported in the
  status bar and written into the RCON console history.

## Quick start

```powershell
cargo build --release -p l4d2-serverbox
cargo build --release -p serverbox-cli
```

Run `target\release\L4D2ServerBox.exe` for the GUI, or see
[docs/CLI.md](docs/CLI.md) for the command-line interface. Resource sizing and
research notes are in [docs/RESOURCES.md](docs/RESOURCES.md).

## License

GPL-3.0-only — Copyright (C) 2026 NexPG.

Not affiliated with Valve Corporation. Left 4 Dead 2 and its content belong to Valve.
