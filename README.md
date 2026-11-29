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
