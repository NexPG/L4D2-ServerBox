# Third-Party Notices

L4D2 ServerBox is licensed under GPL-3.0-only, Copyright (C) 2026 NexPG.

This project is an original implementation. The projects listed below were
studied as references only — no source code was copied from them. If any code
is adapted in the future, its license and attribution must be recorded here.

## Reference projects (ideas only, no code copied)

| Project | License | What was learned |
| --- | --- | --- |
| [Left4DevOps/l4d2-docker](https://github.com/Left4DevOps/l4d2-docker) | MIT | Env-based server configuration, `/addons` and `/cfg` bind mounts, host vs bridge networking caveats |
| [Jackzmc/docker-l4d2-server](https://github.com/Jackzmc/docker-l4d2-server) | MIT | Two-image (content + runtime) idea, unprivileged `steam` user, external addon mounts |
| [LaoYutang/l4d2-server](https://github.com/LaoYutang/l4d2-server) | MIT | Web panel feature set: map/VPK upload, enable/disable, RCON restart |
| [Wizard23333/L4D2-Server-Manager-Skill](https://github.com/Wizard23333/L4D2-Server-Manager-Skill) | see repository | Operational playbook: Workshop install flows, RCON map switching, log triage, secret redaction |
| [potatoenergy/l4d2-docker](https://github.com/potatoenergy/l4d2-docker) | MIT | Health checks, env schema, directory layout |

## Runtime / build dependencies (planned)

- Tauri — Apache-2.0 OR MIT
- Rust standard libraries and crates — see `Cargo.lock` and crate metadata
- React / Vite / TypeScript — MIT
- Microsoft Edge WebView2 Runtime — proprietary, installed separately by the user or bootstrapped on first run
- Docker Engine / Docker Desktop — Apache-2.0 (engine) plus proprietary Desktop components; not redistributed

No game files are distributed. Left 4 Dead 2 is © Valve Corporation. Users must
install the server game files themselves through the Docker image at runtime.
