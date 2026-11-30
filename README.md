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
- **Addon sync** from your installed game: copy selected, delete selected, sync all, real Workshop titles and artwork, progress bar for 400+ addons.
- **MOTD editor** with HTML preview, uploaded images and an enable/disable switch stored in `server.cfg`.
- **Two-way config sync** — values you change in the GUI are written to `server.cfg`, and edits made in the text file appear in the GUI.
- **RCON console** with history and self-healing authentication; A2S status (map, players, CPU, RAM).
- **Resource-efficient** — roughly 0% CPU at idle, ~100 MB RAM. Safe to leave running on a weak PC.
- **CLI parity** — every feature is available in `serverbox-cli` for scripts and future MCP/agent use.

## Screenshots

### Overview

Server health at a glance: Docker status, container state, map, players, CPU/RAM with a compact graph, IP/port and lifecycle buttons. Quick settings edit the most-used values; changes are saved explicitly.

![Overview](docs/screenshots/overview.png)

### Server

Container settings, RAM/CPU/disk limits, RCON password (with hold-to-reveal), Steam group, and container create/remove. Resource hints explain that 30 tick without addons needs about 1 core, 30 tick with many addons about 2, and 100 tick is mostly one simulation thread — a high single-thread clock matters more than core count.

![Server](docs/screenshots/server.png)

### Addons

Two synchronized lists: addons in your local game and addons on the server. Select and copy/delete, or sync everything. Workshop titles, preview images, a progress bar and a restart reminder are shown. Server addon files live on this PC, so they remain after the container is removed.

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

The download happens **inside the container, once per container**. Removing the container also removes the installed game files; the next **Create** downloads them again. Profiles, configs and addons live on the host and are not deleted with the container. For a complete removal: **Remove container**, then **Delete profile** in Config, and optionally delete addons in the Addons tab.

After the container starts, the utility sets the RCON password through a loopback-only netcon channel, loads the map, applies the hostname, Steam group and MOTD setting, so A2S and RCON work without manual steps.

## What you need to configure

- **Docker Desktop** installed and running — the app connects to the local Docker Engine automatically. No Docker path to enter.
- **Only the local game folder** is needed if you want to copy addons. Auto-detect uses Steam registry/library folders; if it fails, the app clearly asks you to pick the path manually. No Steam path to enter.
- **Internet access** for the first server download and Workshop titles.

Any failure (Docker offline, game folder missing, unreadable config, upload error, addon title lookup failure) is reported in the status bar and written into the RCON console history.

## Internet access

Friends connect to `your-public-IP:27015`. Forward **UDP and TCP 27015** on your router and allow it in Windows Firewall. Set your **Steam group ID** in the Server tab to link the server to your group.

A Steam Game Server Login Token (GSLT) is **not required** for L4D2, but you can set one in the Server tab. A GSLT logs the dedicated server into Steam and can help if clients are rejected with **No Steam logon**. If you test from the same Steam account that is already signed in to the game, Steam may also reject the second session with **No Steam logon** — that is a Steam client session limit, not a server fault. Test with a different account or ask a friend to join.

The Config tab includes **30 tick (casual)** and **100 tick (competitive)** presets. The 100 tick preset is based on L4D2 Competitive Rework rates (`sv_min/max*rate`, `nb_update_frequency 0.01`, `net_splitpacket_maxrate`, `net_maxcleartime`, interp 0, etc.) and writes both plain and `sm_cvar` lines. True 100 tick on vanilla L4D2 also needs MetaMod:Source, SourceMod, and a tickrate enabler extension (vanilla `-tickrate 100` is ignored). Use **Install 100 tick components** in the Config tab to download and install the Linux MM:S, SourceMod, and TickrateEnabler files into the server's addons/cfg bind mounts, then restart the server. Expect roughly 3× the CPU of 30 tick.

## License

 GPL-3.0-only — Copyright (C) 2026 NexPG, author NexPG.

Not affiliated with Valve Corporation. Left 4 Dead 2 and its content belong to Valve.
