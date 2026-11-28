# Roadmap

Status legend: `[ ]` planned · `[~]` in progress · `[x]` done

## Phase 0 — Bootstrap (current)

- [x] Choose language/rules/license, create repository structure
- [x] Add GPL-3.0 license and NOTICE
- [x] Add `.gitignore` with local developer diary excluded
- [x] Finish research notes in `docs/research/`
- [x] Switch desktop stack to pure Rust (`eframe`/`egui`) for a lightweight exe
- [ ] Install Rust toolchain, create Cargo workspace skeleton
- [ ] Set up CI (fmt, clippy, tests, Windows `.exe` artifact)

## Phase 1 — Docker backbone (CLI-first)

- [ ] `serverbox-core`: Docker discovery via named pipe, health diagnostic
- [ ] Pull pinned server image with progress events
- [ ] Create/start/stop/restart/remove container with labels and bind mounts
- [ ] Status polling and log streaming
- [ ] Minimal CLI to exercise core without UI

## Phase 2 — Desktop shell & settings

- [ ] `eframe`/`egui` window, single `.exe`, system tray (`tray-icon`)
- [ ] Dashboard: server state, ports, quick actions
- [ ] Settings forms and `server.cfg` editor with validation
- [ ] Apply changes: recreate container / RCON exec
- [ ] RCON console and A2S status

## Phase 3 — Addons (the core value)

- [ ] Addon inventory from host `addons/` mount, enable/disable, delete
- [ ] Manual `.vpk` upload (drag & drop)
- [ ] Local game detection (Steam path + library folders)
- [ ] **One-click sync** of enabled VPKs and `addonlist.txt`
- [ ] Diff preview, backups, conflict handling, post-sync apply strategy

## Phase 4 — Workshop & polish

- [ ] Workshop collection/item input, resolve via Steam Web API
- [ ] Download items via steamcmd inside a helper container
- [ ] Multi-profile support, import/export profiles
- [ ] Self-update checks, release pipeline, docs and user guide

## Out of scope (for now)

- Multiple simultaneous server instances (architecture allows it later)
- Linux/macOS host support
- Game file redistribution
- Web hosting / remote control over the internet
