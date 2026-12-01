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
- **Addon sync** from your installed game: one click copies only map and campaign packs, everything visual stays in your game, with real Workshop titles, artwork, progress and an advanced per-file view.
- **MOTD editor** with HTML preview, uploaded images and an enable/disable switch stored in `server.cfg`.
- **Two-way config sync** — values you change in the GUI are written to `server.cfg`, and edits made in the text file appear in the GUI.
- **RCON console** with history and self-healing authentication; A2S status (map, players, CPU, RAM).
- **Resource-efficient** — roughly 0% CPU at idle, ~100 MB RAM. Safe to leave running on a weak PC.
- **CLI parity** — every feature is available in `serverbox-cli` for scripts and future MCP/agent use.

## Screenshots

### Overview

Server health at a glance: a status card at the top says whether the server is running, shows the connect address with one-click copy, and offers the single next action (start, stop, set up, or start Docker). Below it: map, players, CPU/RAM with a compact graph, and quick settings for the most-used values.

![Overview](docs/screenshots/overview.png)

### Server

Container settings, RAM/CPU/disk limits, RCON password (with hold-to-reveal), Steam group, and container create/remove. Resource hints explain that 30 tick without addons needs about 1 core, 30 tick with many addons about 2, and 100 tick is mostly one simulation thread — a high single-thread clock matters more than core count.

![Server](docs/screenshots/server.png)

### Addons

The server never receives your whole Workshop library. Only **map and campaign packs** are copied — the VPKs that actually contain a `maps/*.bsp`. Everything else (skins, HUD, models, sounds, weapon scripts) stays in your game and is listed under "N addons stay in your game". This is the recommended split for L4D2: a dedicated server does not need cosmetic content, and a large client library mounted on `srcds` makes it unstable.

One big **Copy maps from my game** button does the right thing, the page shows which map packs are on the server, and all raw file management (per-file copy, delete, enable/disable) lives under **Advanced**. If a second `.vpk` is dropped onto the page or picked with **Choose .vpk file**, it is installed and enabled immediately.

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

The L4D2 client always binds UDP 27015 for its own listen socket, even when it is only joining a game. A dedicated server on the same PC therefore must not use 27015: it would receive the client's traffic and the game would fail with **Connection failed after 20 retries**. ServerBox reserves 27015 for the client and uses 27016 by default. Old profiles that still use 27015 are migrated automatically on startup, and the container is recreated on the new port. Connect with the LAN address shown in the app, never with `127.0.0.1`.

If a client is rejected with **No Steam logon**, the most common cause is testing from the same Steam account that is already signed in to the game on the same machine (Steam session limit). Test with a different account or ask a friend to join. Also confirm `sv_lan 0` and `sv_allow_lobby_connect_only 0` are set (ServerBox manages them).

The Config tab includes **30 tick (casual)** and **Setup 100 tick (ideal)**. Setup applies a CR master-aligned 100 tick config, adds `-tickrate 100`, and installs required Linux components if missing: MetaMod:Source 1.12, SourceMod 1.12, L4DToolZ 2.5.1, and Competitive Rework v1.0.0 general fixes (plugins/gamedata/cfg; `cfgogl`/`stripper`/`server.cfg` are not overwritten; `generalfixes.cfg` is exec'd by the preset). The install shows progress and reports when everything is already installed. ServerBox builds a small derived runtime image for current 32-bit libraries and real `cfg`/`addons` directories, then recreates and starts the server automatically. Expect roughly 3× the CPU of 30 tick.

## License

 GPL-3.0-only — Copyright (C) 2026 NexPG, author NexPG.

Not affiliated with Valve Corporation. Left 4 Dead 2 and its content belong to Valve.
