# CLI reference

`serverbox-cli` exposes the same core functionality as the GUI. It exists for
scripting, diagnostics and for a future MCP/agent skill — all logic lives in
`serverbox-core`, and both frontends call the same functions.

Build and run:

```powershell
cargo run -p serverbox-cli -- --help
```

Every command accepts the global option `--profile <id>` (default: `default`).

## Docker lifecycle

| Command | Description |
| --- | --- |
| `doctor` | Ping Docker and list containers managed by ServerBox |
| `list` | List managed containers |
| `pull` | Pull the configured server image with progress output |
| `create` | Create the container with bind mounts, ports and labels |
| `start` / `stop` / `restart` / `remove` | Control the container |
| `status` | Created/running state, current map, players, CPU and RAM (best-effort) |

Example:

```powershell
cargo run -p serverbox-cli -- --profile server2 status
```

## Server profiles (multiple servers)

| Command | Description |
| --- | --- |
| `server-list` | List all saved profiles with id, hostname and port |
| `server-create` | Create a new profile with a unique id and the next free port |
| `server-delete --id <id>` | Delete a profile definition (its data folder is kept) |
| `server-set-port --port <port>` | Change the port of the selected profile |
| `server-set-rcon --password <pwd>` | Set the RCON password |
| `server-set-args -- <args...>` | Set extra launch arguments |
| `server-set-resources --memory-mb <n> --cpu-cores <n>` | Docker limits (first apply requires container recreate) |
| `apply-resources` | Apply current limits to a running container |
| `profile` | Print the selected profile as TOML |

Default container resources: **4608 MB RAM, 2 CPU cores, 30 GB disk**.
`srcds` is a 32-bit process with a practical ceiling around 4096 MB RSS; the
extra 512 MB covers page cache/kernel accounting inside the container. Docker
daemon and host Linux run outside the container limit and are not counted.
The game is mostly single-threaded, so more than 2 cores usually does not help.

## Maps, modes, difficulty

| Command | Description |
| --- | --- |
| `maps` | Official maps plus custom `.bsp` maps from the local game |
| `campaigns` | Campaigns with their chapters |
| `modes` | coop, versus, survival, realism, scavenge |
| `difficulties` | easy, normal, hard, impossible (not used by versus/scavenge) |
| `detect-game` | Auto-detect the local L4D2 folder |

## Addons

| Command | Description |
| --- | --- |
| `addons --steam <path> [--restart]` | Sync all addons from the game; prints progress `done/total` |
| `addon-install --path <file.vpk>` | Install a single VPK on the server |
| `addon-list` | List installed addons with enabled/disabled state |
| `addon-set --name <vpk> --enabled true\|false` | Toggle an addon |
| `addon-copy --names <vpk> [<vpk> ...]` | Copy only selected addons from the game |
| `addon-delete --names <vpk> ...` | Delete selected addons from the server |
| `addon-delete --all` | Delete all addons from the server |
| `addon-titles` | Resolve Workshop IDs to titles through Steam Web API (needs internet) |

## Config files

| Command | Description |
| --- | --- |
| `cfg-list` | List files in the host `cfg/` mount |
| `cfg-read --name server.cfg` | Print a config file |
| `cfg-write --name server.cfg --from ./my.cfg` | Replace a config file |

A default `server.cfg` is created on first run.

## RCON

```powershell
cargo run -p serverbox-cli -- rcon --command status
cargo run -p serverbox-cli -- rcon --command "changelevel c1m1_hotel"
```

RCON requires a password in the selected profile.

## Notes and limits

- `status` uses A2S (UDP) and Docker one-shot stats; if the server is stopped,
  player/map fields are empty and CPU/RAM show as unavailable.
- Workshop titles require internet access and only work for public items;
  otherwise the numeric ID is shown.
- Addon artwork is read from plain PNG/JPG files next to the addon or in the
  Workshop content directory. Images embedded inside `.vpk` archives are not
  extracted.
- The server IP is determined by the host and Docker networking; only the port
  is configurable.
