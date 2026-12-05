# CLI reference

`serverbox-cli` exposes the same core functionality as the GUI. It exists for
scripting, diagnostics and for a future MCP/agent skill — all logic lives in
`serverbox-core`, and both frontends call the same functions.

Build and run:

```powershell
cargo run -p serverbox-cli -- --help
```

Every command accepts the global options `--profile <id>` (default: `default`)
and `--game-path <folder>` (path to the installed Left 4 Dead 2 folder, for
addon/map commands). If the game path is wrong or missing, the CLI reports it
instead of silently returning empty data. Steam and Docker paths never need to
be configured: Docker is reached through the local engine endpoint and Steam
is only used inside the container with an anonymous SteamCMD login.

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
| `preset --tickrate 30\|100` | Apply the casual 30 tick or competitive 100 tick preset |
| `install-100-tick-components` | Install MetaMod 1.12, SourceMod 1.12, L4DToolZ 2.5.1 and CR v1.0.0 general fixes |
| `profile` | Print the selected profile as TOML |

Default container resources: **4608 MB RAM, 2 CPU cores, 30 GB disk**
(disk slider 10–80 GB).
`srcds` is a 32-bit process with a practical ceiling around 4096 MB RSS; the
extra 512 MB covers page cache/kernel accounting inside the container. Docker
daemon and host Linux run outside the container limit and are not counted.
The game is mostly single-threaded, so more than 2 cores usually does not help.
Full rationale and sources: [RESOURCES.md](RESOURCES.md).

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
| `motd-images` | List images uploaded for the MOTD |
| `motd-image-add --from <file>` | Upload an image into the server's MOTD folder |
| `motd-image-delete --name <file>` | Delete an uploaded MOTD image |

## Config files

| Command | Description |
| --- | --- |
| `cfg-list` | List files in the host `cfg/` mount |
| `cfg-read --name server.cfg` | Print a config file |
| `cfg-write --name server.cfg --from ./my.cfg` | Replace a config file |

A default `server.cfg` and `motd.txt` are created on first run. The MOTD file
can be edited in the GUI's MOTD tab with a live HTML preview. Images can be
uploaded there (stored in `data/servers/<id>/motd_images/`) and inserted with
`<img src="motd_images/name.png">`. For the image to appear **in the game**,
that folder must be served over http; set the public URL prefix in the MOTD tab
so inserted links use it. `motd_enabled 0/1` in `server.cfg` controls whether
players see the message at all; the GUI checkbox edits the same setting.

## RCON and A2S

```powershell
cargo run -p serverbox-cli -- rcon --command status
cargo run -p serverbox-cli -- rcon --command "changelevel c1m1_hotel"
```

RCON requires a password in the selected profile. The `left4devops/l4d2` image
does not reliably apply its `RCON_PASSWORD` env var and `exec server.cfg` is
ignored, so ServerBox sets the password through Source netcon (bound to host
loopback only) and self-heals on an authentication failure.

After `start`/`create` the utility also loads the configured map and applies the
hostname over RCON. Without an explicit map load L4D2 stays hibernating and A2S
queries return no data. A2S is best-effort; an empty server may still show
0 players.

## Internet access (playit.gg)

The optional relay lets friends join without a router port forward. The app
never stores a playit password: the browser approval returns only an agent key.

| Command | Description |
| --- | --- |
| `playit-connect` | Open the playit.gg approval page and save the returned agent key |
| `playit-key --key <hex>` | Save an existing agent key and enable the tunnel |
| `playit-status` | Relay state, tunnel name and public address |
| `playit-start` / `playit-stop` | Start or stop the relay for a running server |
| `playit-disconnect` | Forget the key and remove the relay container |

`start`/`restart` bring the relay online automatically when the profile has
`playit_enabled = true`; `stop`/`remove` take it down first. The relay runs as a
Docker container in the game container's network namespace, so the tunnel's
default local origin (`localhost:<port>`) resolves to the server without extra
configuration. Only UDP gameplay is published; RCON and netcon stay local.

## Manual port forwarding

For friends to join from outside your LAN without the relay:

1. Forward **UDP and TCP <port>** on your router to this PC, and allow it in
   Windows Firewall. The port is shown by `status`/the Server tab; new profiles
   use **27016** because the L4D2 client reserves 27015 on the same PC.
2. Set your **Steam group ID** in the Server tab to link the server to your
   group. Direct IP joins and `sv_steamgroup` work without extra Steam login setup.
3. Recreate the container after changing group/port. Netcon stays bound to
   `127.0.0.1` and is never exposed.

Connect from the same PC with the LAN address shown by the app, not
`127.0.0.1`. L4D2 always binds UDP 27015 for its listen socket; ServerBox keeps
the dedicated server off that port and migrates old profiles automatically.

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
