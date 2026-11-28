# L4D2 ServerBox

A **portable Windows utility** for creating, configuring and maintaining a
**Left 4 Dead 2 dedicated server in Docker**.

> **Status:** planning and bootstrap phase. No usable release exists yet.
> See [docs/ROADMAP.md](docs/ROADMAP.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## What it should do

- Create an L4D2 dedicated server container from a pinned Docker image.
- Start / stop / restart / recreate / remove the server from a GUI.
- Edit server settings (hostname, port, map, mode, tickrate, RCON, etc.) and raw
  `server.cfg` files.
- Upload addons (`.vpk`) to the server.
- **Sync addons automatically from the local game installation** — one button
  copies the enabled VPKs and their `addonlist.txt` state to the server.
- Install Workshop items/collections, enable/disable addons, view live logs and
  run RCON commands.

## Planned stack

| Layer | Technology | Reason |
| --- | --- | --- |
| Core logic | Rust (`serverbox-core`) | Safe, fast, single portable binary; user-preferred backend |
| Desktop shell | Tauri v2 | Rust backend + small webview UI, portable `.exe`, system tray |
| UI | React + TypeScript + Vite | Rich forms/lists/logs with a maintainable component model |
| Docker | Docker Engine API via `bollard` | Native container lifecycle, no shelling out to `docker` CLI |
| Config/state | TOML + JSON on disk, secrets in Windows Credential Manager | Human-editable, portable data folder |
| Server image | Pinned, slim image derived from a maintained upstream L4D2 image | Reproducible, no 5–10 GB rebuild in CI |

## Repository layout

```text
apps/desktop/        Tauri app: Rust commands + React frontend
crates/              Reusable Rust libraries (core, cli)
docker/server/       Dockerfile and config for the game server image
docs/                Architecture, roadmap, research notes, guides
.github/             CI workflows and issue/PR templates
.dev-diary/          Local-only developer journal (gitignored)
```

## Requirements (target)

- Windows 10/11 x64 with Docker Desktop running.
- ~10 GB free disk space for the first server image download.
- No installer and no administrator rights for the utility itself.

## Documentation

- [Architecture](docs/ARCHITECTURE.md)
- [Roadmap](docs/ROADMAP.md)
- [Contributing and project rules](CONTRIBUTING.md)
- [Security notes](docs/SECURITY.md)
- [Research notes](docs/research/)

## License

GPL-3.0-only — Copyright (C) 2026 NexPG. Author: NexPG.
See [LICENSE](LICENSE) and [NOTICE.md](NOTICE.md).
