# Research 05 — Server footprint, game files and server "language"

## How big is the L4D2 server in Docker?

| What | Size | Source |
| --- | --- | --- |
| SteamCMD app `222860` download | ~10–13 GB transferred | [DustBowl](https://dustbowl.games/knowledgebase/l4d2-dedicated-server-setup), [VDS.Guru](https://vds.guru/blog/post/left-4-dead-2-dedicated-server-on-linux) |
| Installed bare server files | ~8–10 GB (more with mods) | [VGKami requirements](https://vgkami.com/left-4-dead-2-dedicated-server-requirements-ram-cpu-and-storage/) |
| `left4devops/l4d2:latest` image, compressed as shown on Docker Hub | **4.9 GB** | [Docker Hub](https://hub.docker.com/r/left4devops/l4d2) |
| Same image reported uncompressed / by a mirror | ~10 GB | [mirror listing](https://docker.aityp.com/image/docker.io/left4devops/l4d2:latest) |

Practical planning numbers for one small server on a Windows PC:

- Disk: **30–40 GB free** (image + writable layer + updates + workshop/maps).
- RAM for the server process: ~1–2 GB for a lightly modded instance; more with
  SourceMod plugins, many maps or several instances.
- CPU: 2 cores; L4D2 default tickrate is 30, raising it costs CPU and bandwidth.
- Docker Desktop itself adds overhead on Windows; size the host with that in mind.
- Custom campaigns cost roughly 100–400 MB each
  ([renode](https://renode.space/blog/left-4-dead-2-server)).

## Does it need game files?

Yes — but they come with the **dedicated server app 222860**, which the Docker
image downloads at build time. The user does **not** need to install the full
retail game (app 550) on the host for the server to run. We do not redistribute
Valve game files; the image is built from SteamCMD at runtime. Clients still
need matching Workshop content: since 2024 Valve blocks `.bsp` server→client
transfers ([Valve issue #5661](https://github.com/ValveSoftware/Source-1-Games/issues/5661)).

## What language is the server written in?

The server is **Valve's precompiled `srcds` binary** (Source engine, C++),
shipped inside the image; we do not compile or write server code. Our utility
only supplies:

- environment variables + launch arguments (`PORT`, `DEFAULT_MAP`, etc.),
- `server.cfg` and other config files via bind mounts,
- VPK addons via the `addons/` mount,
- live commands over RCON.

Optional plugins: **SourceMod plugins are SourcePawn** (Pawn-derived), and
**MetaMod:Source modules are C++** — those are third-party addons, not part of
our codebase. Our Rust utility is a *controller*, not the game server.

## Lightweight utility decision

Pure Rust GUI (`eframe`/`egui`) rather than Tauri/Electron:

- single native `.exe` in a folder, no WebView2, no Node.js, no sidecars;
- typical egui utility binary ~6–15 MB, idle RAM in the tens of MB;
- MIT OR Apache-2.0 licensed, compatible with GPL-3.0;
- trade-off: fewer ready-made widgets than a web UI — acceptable for a tool
  with forms, lists and a log pane.
