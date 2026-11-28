# Research 03 — Related projects and ideas to borrow

## [LaoYutang/l4d2-server](https://github.com/LaoYutang/l4d2-server) (Go + web)

Features worth borrowing: web upload of VPK/ZIP/RAR/7Z, enable/disable VPKs,
map list and live map switching, status display, restart button, admin config,
`addons` + `cfg` as separate Docker volumes. Notably they moved from direct
Docker socket restarts to RCON-based restarts because newer Docker changed the
sock API — a reminder to keep our Docker layer isolated and test against Docker
29.x. A Windows `l4d2-manager.exe` + `static` folder exists, proving the "portable
Windows manager" idea is viable, but it is not a single self-contained exe.

## [Wizard23333/L4D2-Server-Manager-Skill](https://github.com/Wizard23333/L4D2-Server-Manager-Skill) (playbook + React panel)

Operational ideas: separate "Map Packages" from normal Mods, browser-side proxy
download + smart verified upload, background jobs with cancel/rerun, JSON
manifest import/export (Workshop IDs + metadata) for migration, `addonlist.txt`
and VPK cleanup guidance, secret redaction in docs/logs, RCON map switching,
multi-room health checks. React 18 + Vite frontend with a legacy fallback.
Their "jobs" model and manifest export are good candidates for our phases 3–4.

## [yxnan/versatile-l4d2-docker](https://github.com/yxnan/versatile-l4d2-docker)

Multi-instance/multi-org cluster management — useful as a reference for our
future multi-profile support, but out of scope for v1.

## [heyvaldemar/l4d2-server-docker-compose](https://github.com/heyvaldemar/l4d2-server-docker-compose)

Digest-pinned image + campaign rotation + SourceMod plugins compiled in CI.
Reinforces pinning by digest and keeping a reproducible compose definition.

## Takeaways for L4D2 ServerBox

1. All successful managers treat `addons/` and `cfg/` as host-owned state.
2. Jobs/progress + backup/rollback are essential; addon ops are slow and risky.
3. RCON is used for live actions; container restart for file-level changes.
4. Keep secrets out of docs, logs and commit messages from day one.
5. A single portable exe with a rich UI is still uncommon — that is our niche.
