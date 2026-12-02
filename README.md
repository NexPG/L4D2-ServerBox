<p align="center">
  <img src="assets/icon.png" alt="L4D2 ServerBox" width="140">
</p>

<h1 align="center">L4D2 ServerBox</h1>

<p align="center">
  <strong>Portable Windows utility for one Left 4 Dead 2 dedicated server in Docker</strong><br>
  GUI and CLI share the same Rust core.
</p>

<p align="center">
  <a href="#features">Features</a> ·
  <a href="#screenshots">Screenshots</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#internet-access">Internet access</a>
</p>

---

## Features

- **One server in one container.** Profiles are named sets of config and launch arguments, not multiple containers.
- **Full Docker lifecycle** — pull, create, start, stop, restart, remove, live RAM/CPU limits and progress indicators.
- **Addon sync** from your installed game: one click copies the whole library (maps and cosmetics), real Workshop titles, artwork, progress, per-addon disable and an advanced file view.
- **MOTD editor** with HTML preview, uploaded images and an enable/disable switch stored in `server.cfg`.
- **Two-way config sync** — values you change in the GUI are written to `server.cfg`, and edits made in the text file appear in the GUI.
- **RCON console** with history and self-healing authentication; live map and players over A2S, CPU and RAM from Docker.
- **Resource-efficient** — roughly 0% CPU at idle, ~100 MB RAM. Safe to leave running on a weak PC.
- **CLI parity** — every feature is available in `serverbox-cli` for scripts and future MCP/agent use.

## Screenshots

### Overview

Server health at a glance: a status card at the top says whether the server is running, shows the connect address with one-click copy and the single next action (start, stop, set up, or start Docker). Below it: players, the authoritative tickrate, CPU/RAM, and quick settings. While the server runs, the same card shows the real mode and difficulty (Campaign, Versus, Survival, Scavenge; Easy/Normal/Advanced/Expert) and a **Use these** button that copies the running map, mode and difficulty into the saved profile.

![Overview](docs/screenshots/overview.png)

### Server

Container settings, RAM/CPU/disk limits, RCON password (with hold-to-reveal), Steam group and an optional Game Server Login Token, plus **Stop**, **Restart** and **Remove**. The CPU affinity picker chooses the last performance cores by default (last two P-cores on hybrid Intel) and lets you pick individual threads within the chosen physical cores. The page also explains what to do after a **No Steam logon** kick. Resource hints explain that 30 tick without addons needs about 1 core, 30 tick with many addons about 2, and 100 tick is mostly one simulation thread — a high single-thread clock matters more than core count.

![Server](docs/screenshots/server.png)

### Addons

One button — **Sync all from my game** — makes the server match your game: every VPK is copied, including skins, HUD, models and sounds. The dedicated server mounts them the same way the client does, so cosmetic addons work; they are simply optional and cost some extra memory. The page tells you how many addons the server has, which of them contain maps, which ship VScripts, and how many are cosmetic.

Unchecking **Advanced → an addon** actually disables it: the file is renamed to `*.vpk.disabled`, which the engine does not mount. Dropping a `.vpk` onto the page or using the file picker under **Addon tools and local folder** installs and enables it immediately.

![Addons](docs/screenshots/addons.png)

### Config

Profile management, launch arguments and a text editor for `server.cfg`. Missing managed lines are restored automatically, so deleting lines by accident never removes a setting the GUI controls.

![Config](docs/screenshots/config.png)

### MOTD

HTML editor and a fixed-width preview. Upload images from your PC, insert uploaded or external images, and toggle the message of the day on/off. The `motd_enabled` value is read from and written to `server.cfg`.

![MOTD](docs/screenshots/motd.png)

### Console

Live RCON console with command history (↑/↓), Enter to send and colored command/output lines.

![Console](docs/screenshots/console.png)

## Quick start

Download the latest executable from the [Releases page](https://github.com/NexPG/L4D2-ServerBox/releases) and run it — no installer or manual build needed. Put a file named `portable` next to the exe to store all data in the exe folder; otherwise data goes to `%APPDATA%\L4D2ServerBox`.

CLI reference: [docs/CLI.md](docs/CLI.md). Resource sizing and sources: [docs/RESOURCES.md](docs/RESOURCES.md).

## How it works

The `left4devops/l4d2` Docker image runs SteamCMD on first start with `login anonymous` and `app_update 222860` — the free Left 4 Dead 2 dedicated-server package from Valve. **No Steam account or login is required** and no game files are bundled with this utility.

The `left4devops/l4d2` image is ~15.6 GB and already contains the ~9.2 GB server; SteamCMD runs `app_update 222860` inside the container to verify and apply updates. Recreating the container reuses the image layers and only replaces the small writable layer. Profiles, configs and addons are staged on the host and mirrored into Docker volumes (`serverbox-addons-*`, `serverbox-cfg-*`) because the Windows bind-mount paths are not reliably read by the engine. For a complete removal: **Remove container**, then **Delete profile** in Config, and optionally delete addons in the Addons tab.

After the container starts, the utility sets the RCON password through a loopback-only netcon channel, loads the map, applies the hostname, Steam group and MOTD setting, so A2S and RCON work without manual steps.

## What you need to configure

- **Docker Desktop** installed and running — the app connects to the local Docker Engine automatically. No Docker path to enter.
- **Only the local game folder** is needed if you want to copy addons. Auto-detect uses Steam registry/library folders; if it fails, the app clearly asks you to pick the path manually. No Steam path to enter.
- **Internet access** for the first server download and Workshop titles.

Any failure (Docker offline, game folder missing, unreadable config, upload error, addon title lookup failure) is reported in the status bar and written into the RCON console history.

## Internet access

Friends connect to `your-public-IP:<port>` where `<port>` is the port shown in the Server tab (new profiles use **27016**). Forward **UDP and TCP <port>** on your router and allow it in Windows Firewall. Set your **Steam group ID** in the Server tab to link the server to your group.

The L4D2 client always binds UDP 27015 for its own listen socket, even when it is only joining a game. A dedicated server on the same PC therefore must not use 27015: it would receive the client's traffic and the game would fail with **Connection failed after 20 retries**. ServerBox reserves 27015 for the client and uses 27016 by default. Old profiles that still use 27015 are migrated automatically on startup, and the container is recreated on the new port. Connect with the LAN address shown in the app.

### If a client is kicked with "No Steam logon"

This is a Steam/Valve bug, not a server setting. The server log shows `STEAMAUTH: ... failure code 8` and drops the player; Valve tracks it as [Source-1-Games#7758](https://github.com/ValveSoftware/Source-1-Games/issues/7758) (dangling Steam ticket). It is triggered when a connect attempt is lost or retried: every retry creates a new Steam ticket, the server later validates an older one, and the player is kicked.

What actually helps:

1. **Fully restart L4D2 before connecting.** Closing only the server browser or pressing Disconnect is not enough.
2. **Connect directly by IP** from the console instead of going through a lobby.
3. **Do not retry while a heavy custom map is loading.** Wait for the loading screen; if it fails, restart the game before trying again.
4. If retries happen automatically during slow loads, raise the client resend delay in the console: `cl_resend 20`. This makes the client wait longer between connect attempts, so it does not create several tickets for one slow load. The trade-off is that an actually unreachable server takes longer to report failure.

ServerBox keeps `sv_lan 0`, VAC on and the standard online server settings; LAN mode and `-insecure` toggles are intentionally not offered.

### Why the ping is ~13 ms on the same PC

Three different numbers are easy to confuse:

| Where | What it measures | Local value |
|---|---|---|
| **Listen server** (host in game) | nothing — client and server are the same process | **0 ms** |
| **Server browser / Steam** | raw network reachability of the server | ~0–1 ms |
| **In-game `net_graph` / scoreboard** | round trip of game packets to a separate server process | ~10–13 ms at 100 tick |

A dedicated server is always a separate process, even on your own PC, so the game measures a real round trip. Valve's networking documentation is explicit: the server simulates in ticks and **"the snapshot update rate is limited by the server tickrate, a server can't send more than one update per tick"**, and latency is "the time between the client sending a user command, the server responding to it, and the client receiving the server's response". That round trip therefore cannot be shorter than roughly one tick:

- 30 tick (L4D2 default): ~33 ms floor
- 100 tick (this preset): ~10 ms floor
- 128 tick: ~7.8 ms floor

So ~13 ms is about 1.3 ticks, which is the expected floor for a 100 tick server — a nearby rented 100 tick server shows the same order of magnitude in `net_graph`, while its **browser** ping can still read 2–5 ms. A listen server shows 0 only because there is no network hop at all; no dedicated server, local or remote, can display 0.

Measured on the reference PC through the same Docker-published port:

| path | average | minimum |
|---|---|---|
| local UDP echo host ↔ container | 0.7 ms | 0.5 ms |
| A2S query to the game server | 19.8 ms | 14.1 ms |

The network path is sub-millisecond; the rest is the server's tick/frame handling. Raising `fps_max` or the tickrate only shaves the displayed number slightly at a CPU cost. Gameplay is tick-bound either way, and real local latency is under 1 ms.

The Config tab includes **30 tick · casual** and **100 tick · recommended**. Setup applies a CR master-aligned 100 tick config, adds `-tickrate 100`, and installs required Linux components if missing: MetaMod:Source 1.12, SourceMod 1.12, L4DToolZ 2.5.1, and Competitive Rework v1.0.0 general fixes (plugins/gamedata/cfg; `cfgogl`/`stripper`/`server.cfg` are not overwritten; `generalfixes.cfg` is exec'd by the preset). The install shows progress and reports when everything is already installed. ServerBox builds a small derived runtime image for current 32-bit libraries and real `cfg`/`addons` directories, then recreates and starts the server automatically. Expect roughly 3× the CPU of 30 tick.

The 100 tick preset follows the settings published by the L4D2 competitive community and the Tickrate Enabler documentation: `sv_minrate`/`sv_maxrate` **100000**, `sv_minupdaterate`/`sv_maxupdaterate`/`sv_mincmdrate`/`sv_maxcmdrate` **100**, `net_splitpacket_maxrate` **100000** (= tickrate × 1000), `fps_max` **150**, `nb_update_frequency` **0.01**, `sv_client_min_interp_ratio`/`sv_client_max_interp_ratio` **0**, `sv_maxunlag` **0.35**, and `tick_door_speed 1.3` from the CR tickrate fixes. Doors and boomer vomit are the two known tickrate-sensitive behaviours; the door speed fix ships in the CR plugin set and `l4d2_vomit_fix` is installed with the components, so movement, horde logic and physics keep their intended timing at 100 tick.

## License

 GPL-3.0-only — Copyright (C) 2026 NexPG, author NexPG.

Not affiliated with Valve Corporation. Left 4 Dead 2 and its content belong to Valve.
