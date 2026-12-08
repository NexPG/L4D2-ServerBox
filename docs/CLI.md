# CLI reference

`serverbox-cli` exposes the same core functionality as the GUI. All server
logic lives in `serverbox-core`, and both frontends call the same functions.
Use the CLI for scripting, diagnostics and for a future MCP/agent skill.

Build and run:

```powershell
cargo run -p serverbox-cli -- --help
cargo run -p serverbox-cli -- --version
```

Every command accepts:

| Option | Description |
| --- | --- |
| `--profile <id>` | Server profile to use (default: `default`) |
| `--game-path <folder>` | Installed Left 4 Dead 2 folder, for addon and map commands |

`--game-path` overrides the folder saved by `config-set-game-path`. Docker is
reached through the local engine endpoint; Steam is used only inside the
container with an anonymous SteamCMD login.

Commands that only touch app configuration (`info`, `doctor`, `list`, `pull`,
`image-check`, `config-*`, `maps`, `modes`, `difficulties`, `detect-game`,
`server-list`, `server-create`, `server-delete`) do not require an existing
profile. Other commands fail on an unknown `--profile`; use `server-list` to
see the saved ids.

## Docker lifecycle

| Command | Description |
| --- | --- |
| `doctor` | Ping Docker and list containers managed by ServerBox |
| `list` | List managed containers |
| `pull` | Pull the configured server image with progress output |
| `image-check` | Pull the image and report whether it changed and needs a recreate |
| `docker-start` | Launch Docker Desktop |
| `create` | Create the container with mounts, ports and labels |
| `recreate` | Delete and recreate the container from the saved profile |
| `start` / `stop` / `restart` / `remove` | Control the container |
| `status [--pings]` | State, live map/players, CPU/RAM; `--pings` adds LAN and playit A2S pings |
| `info` | App version, repository, data folder, image, game folder and Docker state |

`start` and `restart` compare the container launch command with the saved
profile. If the map, tickrate, port, mode, difficulty, player limit, RCON
password, Steam group, GSLT, disk or image changed, the container is recreated
before it starts instead of launching stale settings. Use `recreate` after an
image, disk or CPU-affinity change; those are not part of the launch command.

Examples:

```powershell
cargo run -p serverbox-cli -- --profile server2 status
cargo run -p serverbox-cli -- status --pings
cargo run -p serverbox-cli -- image-check
```

## Server profiles

| Command | Description |
| --- | --- |
| `server-list` | List saved profiles with id, hostname and port |
| `server-create [--hostname <name>]` | Create a profile with a unique id and the next free port |
| `server-delete --id <id>` | Delete a profile definition (its data folder is kept) |
| `profile` | Print the selected profile as TOML |
| `server-use-live` | Copy the running map, mode and difficulty into the profile |
| `server-set-hostname --hostname <name>` | Server display name |
| `server-set-map --map <map>` | Map launched by the server |
| `server-set-mode --mode <mode>` | `coop`, `versus`, `survival`, `realism` or `scavenge` |
| `server-set-difficulty --difficulty <value>` | `easy`, `normal`, `hard` or `impossible` (not used by versus/scavenge) |
| `server-set-max-players --max-players <1-31>` | Player limit |
| `server-set-port --port <port>` | Published game port |
| `server-set-args -- <args...>` | Extra srcds launch arguments |
| `server-set-rcon --password <pwd>` | RCON password |
| `server-set-steam-group --id <id>` | Optional Steam group ID |
| `server-set-steam-group --clear` | Remove the Steam group |
| `server-set-gslt --token <token>` | Optional Game Server Login Token |
| `server-set-gslt --clear` | Remove the GSLT |
| `server-set-motd --enabled true\|false` | Message of the day |
| `server-set-container-name --name <name> [--remove-old]` | Docker container name |
| `server-set-disk --gb <10-80>` | Docker writable-layer size |
| `server-set-cpuset --cpus <auto\|6,7,14-15>` | Manual CPU affinity; `auto` clears it |
| `server-set-resources --memory-mb <n> --cpu-cores <1\|2>` | Saved Docker limits |
| `apply-resources` | Apply saved memory/CPU limits to a running container |

Quick settings and server settings are saved to the profile. A running
container picks them up on the next `restart`; `start` recreates it when the
launch command changed. `server-set-container-name --remove-old` also removes
the previous container name; without the flag the old container is left for
you to remove.

Default container resources: **4608 MB RAM, 2 CPU cores, 30 GB disk**
(disk 10-80 GB). `srcds` is a 32-bit process with a practical ceiling around
4096 MB RSS; the extra 512 MB covers page cache and kernel accounting inside
the container. Full rationale: [RESOURCES.md](RESOURCES.md).

Config commands:

| Command | Description |
| --- | --- |
| `config-show` | Print the app config (image and saved game folder) |
| `config-set-image --image <ref>` | Server image used by `pull`, `create` and `image-check` |
| `config-set-game-path --path <folder>` | Save the local L4D2 folder |
| `config-set-game-path --clear` | Forget the saved local L4D2 folder |

## Tick preset and components

| Command | Description |
| --- | --- |
| `preset --tickrate 30\|100` | Apply the casual 30 tick or competitive 100 tick preset |
| `install-100-tick-components` | Install MetaMod 1.12, SourceMod 1.12, L4DToolZ 2.5.1 and CR v1.0.0 fixes |
| `remove-100-tick-components` | Remove the components and reset the preset to 30 tick |

The 100 tick preset writes `fps_max 199` and the NextBot fixes. Recreate or
restart the container after changing the preset.

## Maps, modes and difficulty

| Command | Description |
| --- | --- |
| `maps` | Official maps plus custom `.bsp` maps from the local game |
| `campaigns` | Campaigns with their chapters |
| `modes` | Supported game modes |
| `difficulties` | Supported difficulty values |
| `detect-game` | Auto-detect the local L4D2 folder |

Custom campaigns are read from the configured game folder. `server-set-map`
accepts a map id; `start` verifies that the map is installed before launching.

## Addons

| Command | Description |
| --- | --- |
| `addons --steam <path> [--restart]` | Full sync: copy every game addon and delete server-only leftovers |
| `addons --steam <path> --keep-extra` | Copy game addons without deleting server-only files |
| `addon-install --path <file.vpk> [--path <file2.vpk> ...]` | Install one or more VPKs |
| `addon-list` | List installed addons with enabled/disabled state |
| `addon-set --name <vpk> --enabled true\|false` | Toggle an addon |
| `addon-copy --names <vpk> [<vpk> ...]` | Copy only selected addons from the game |
| `addon-delete --names <vpk> ...` | Delete selected addons and remove them from the running server volume |
| `addon-delete --all` | Delete all addons and empty the server addon volume |
| `addon-titles [--local]` | Resolve Workshop titles; `--local` includes the game folder |
| `sync-ems` | Replace the server `ems` folder with the local game copy (server stopped) |

`addons --restart` also restarts (or recreates) the server and reinitializes
RCON after the sync. Addon art and the local/server lists in the GUI are a
visual view of the same files; CLI commands use and report the file names.

`addon-delete` removes the VPKs from both the host addons folder and the Docker
addons volume, so the server no longer shows deleted files even before a
restart. A restart is still required to unload an addon that the running engine
already mounted. `addon-install`, `addon-copy` and `addons` stage the host
folder; the next start or restart mirrors it into the volume.

## Config files and MOTD

| Command | Description |
| --- | --- |
| `cfg-list` | List files in the host `cfg/` mount |
| `cfg-read --name server.cfg` | Print a config file |
| `cfg-write --name server.cfg --from ./my.cfg [--apply]` | Replace a config file; `--apply` pushes it and execs `.cfg` files |
| `motd-images` | List uploaded MOTD images |
| `motd-image-add --from <file>` | Upload an image into the server's MOTD folder |
| `motd-image-delete --name <file>` | Delete an uploaded MOTD image |
| `server-set-motd --enabled true\|false` | Show or hide the MOTD panel |

`motd.txt` is a normal config file: edit it with `cfg-write --name motd.txt`.
`--apply` syncs the cfg volume and, for a running server, executes the file
with `exec <name>`; `server.cfg` also updates the saved profile fields.
Uploaded images are served by the game container over HTTP. The GUI's MOTD
preview and image URL prefix are presentation helpers; the server state is the
`motd.txt` file and the images in the profile folder.

## RCON and A2S

```powershell
cargo run -p serverbox-cli -- rcon --command status
cargo run -p serverbox-cli -- rcon --command "changelevel c1m1_hotel"
```

`rcon` sends one command per invocation; scripts can loop or call it as needed.
The GUI console adds history and colored output on top of the same RCON call.
RCON requires a password in the selected profile.

The `left4devops/l4d2` image does not reliably apply its `RCON_PASSWORD` env
var and `exec server.cfg` is ignored, so ServerBox sets the password through
Source netcon (bound to host loopback only) and self-heals on an authentication
failure.

After `start`/`create` the utility loads the configured map and applies the
hostname over RCON. A2S is best-effort; an empty server may still show
0 players. `status --pings` measures the same LAN and playit round trips the
Overview displays.

## Internet access (playit.gg)

The optional relay lets friends join without a router port forward. The app
never stores a playit password: the browser approval returns only an agent key.

| Command | Description |
| --- | --- |
| `playit-connect` | Open the approval page and save the returned agent key |
| `playit-key --key <hex>` | Save an existing agent key and enable the tunnel |
| `playit-status` | Relay state, plan, tunnel name and public address |
| `playit-start` / `playit-stop` | Start or stop the relay for a running server |
| `playit-enable` / `playit-disable` | Enable or disable publishing but keep the key |
| `playit-disconnect` | Forget the key and remove the relay container |

`start`/`restart` bring the relay online automatically when the profile has
`playit_enabled = true`; `stop`/`remove` take it down first. The relay runs as a
Docker container in the game container's network namespace, so the tunnel's
local origin (`localhost:<port>`) resolves to the server without extra
configuration. Only UDP gameplay is published; RCON and netcon stay local.

## Manual port forwarding

For friends to join from outside your LAN without the relay:

1. Forward **UDP and TCP <port>** on your router to this PC, and allow it in
   Windows Firewall. The port is shown by `status` and the Server tab; new
   profiles use **27016** because the L4D2 client reserves 27015 on the same PC.
2. Set your **Steam group ID** with `server-set-steam-group`.
3. Recreate the container after changing group/port. Netcon stays bound to
   `127.0.0.1` and is never exposed.

Connect from the same PC with the LAN address shown by the app, not
`127.0.0.1`. L4D2 always binds UDP 27015 for its listen socket; ServerBox keeps
the dedicated server off that port and migrates old profiles automatically.

## Notes and limits

- `status` uses A2S (UDP) and Docker one-shot stats; if the server is stopped,
  player/map fields are empty and CPU/RAM show as unavailable.
- `status --pings` adds network round trips and can take a few seconds when the
  playit relay is enabled.
- Workshop titles require internet access and only work for public items;
  otherwise the numeric ID is shown.
- Addon artwork is read from plain PNG/JPG files next to the addon or in the
  Workshop content directory. Images embedded inside `.vpk` archives are not
  extracted.
- The server IP is determined by the host and Docker networking; only the port
  is configurable.
