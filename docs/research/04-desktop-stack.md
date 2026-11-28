# Research 04 — Desktop stack, Docker API, secrets, CI

> **Decision update (2026-11-28):** after the requirement "lightweight utility,
> normal `.exe` launched from a folder" was clarified, we chose a **pure Rust
> GUI (`eframe`/`egui`)** instead of Tauri. The Tauri findings below are kept as
> research history and as a fallback if a richer web UI is ever needed.

## Tauri v2 portability

- A single fully self-contained `.exe` is **not** officially supported when
  resources/sidecars or WebView2 are involved
  ([tauri-action#59](https://github.com/tauri-apps/tauri-action/issues/59)).
- Practical portable build: `npm run tauri build -- --no-bundle` (or
  `bundle.active = false`) → `src-tauri/target/release/*.exe`; ship a small
  **portable folder** (exe + `portable` marker + optional WebView2 bootstrapper).
  ([CLI reference](https://v2.tauri.app/reference/cli/))
- WebView2 install modes ([docs](https://v2.tauri.app/distribute/windows-installer)):
  `downloadBootstrapper` (0 MB, needs internet), `embedBootstrapper` (~1.8 MB,
  needs internet), `offlineInstaller` (~127 MB), `fixedRuntime` (>250 MB).
  Prefer **embedBootstrapper** + Evergreen runtime; avoid bundling fixed runtime
  into a GPL app (proprietary redistribution terms, extra notices).
- Tauri app size ~3–5 MB and idle RAM ~25–40 MB vs Electron ~120–150 MB / 90–180 MB
  ([comparison](https://kanopylabs.com/blog/tauri-vs-electron-vs-flutter-desktop-apps)).
- Alternative if WebView2 is unacceptable: pure Rust GUI (`egui`/`eframe`,
  `iced`, `slint`) — truly standalone ~5–18 MB, but weaker form/text tooling and
  more work for a polished dashboard
  ([benchmark](http://lukaskalbertodt.github.io/2023/02/03/tauri-iced-egui-performance-comparison.html)).

## Docker API from Rust

- `bollard` **0.21.1** (Apache-2.0, 2026): `Docker::connect_with_named_pipe_defaults()`
  → `npipe:////./pipe/docker_engine` on Windows; `connect_with_defaults()` honors
  `DOCKER_HOST`/`DOCKER_CONTEXT`; `ping()` for health.
  ([crates.io](https://crates.io/crates/bollard),
  [docs](https://docs.rs/bollard/latest/bollard/struct.Docker.html))
- `create_image()` returns a **stream** of `CreateImageInfo` with `status` /
  `progress` / `error` — ideal for pull progress bars. Container lifecycle:
  `create_container`, `start_container`, `stop_container(t: 30)`,
  `restart_container`. `HostConfig.binds` uses `C:/host/path:/container/path`.
- Pipe access requires `docker-users` group membership; detect Desktop via
  `com.docker.service` / install path; distinguish "not installed" from "not
  running" for good error messages.
- Host networking is Linux-only and conflicts with Enhanced Container Isolation;
  default to bridge with equal TCP/UDP publish on Windows
  ([Docker docs](https://docs.docker.com/engine/network/drivers/host)).

## Config, secrets, async, IPC

- `serde` + `toml` for config, `serde_json` for IPC; `figment 0.10.x` for layered
  config (file + env overrides).
- Secrets: `keyring 4.2.0` with Windows Credential Manager (DPAPI, user-scoped,
  ~2560-byte credential limit); `figment-keyring 0.1.0` can layer secrets.
  Plain config files must never hold RCON/Steam secrets.
- Tokio ≥1.47 (bollard requirement); `tracing` + `tracing-appender` for rotating
  logs; `anyhow` at app boundary, `thiserror` for library errors.
- Long jobs: `tokio::spawn` + bounded `mpsc` + semaphore; Tauri `#[tauri::command]`
  for requests, events for notifications, `tauri::ipc::Channel` for streaming
  progress ([IPC docs](https://v2.tauri.app/develop/calling-rust)).

## CI/CD and commit tooling

- `tauri-apps/tauri-action@v1` for installers; for portable artifact use
  `actions/upload-artifact@v4` on `src-tauri/target/release/*.exe`, plus
  `softprops/action-gh-release` for releases
  ([pipeline docs](https://v2.tauri.app/distribute/pipelines/github)).
- Conventional Commits enforcement: `commitlint` + husky `commit-msg`, or
  Rust-native `cocogitto`; `gitlint` is a lighter Python option.

## Licensing

- Apache-2.0 / MIT dependencies are one-way compatible with GPL-3.0: keep their
  notices and license texts in `NOTICE.md` and offer source for our GPL work
  ([ASF](https://www.apache.org/licenses/GPL-compatibility.html)).
- WebView2 Runtime is proprietary Microsoft software; use Evergreen/bootstrapper
  and do **not** redistribute a fixed runtime inside a GPL-only application
  ([license note](https://scancode-licensedb.aboutcode.org/ms-edge-webview2-fixed.html)).

## Environment check (2026-11-28, dev machine)

- Git 2.55, git identity `NexPG <nexpg.my@gmail.com>`, Node v24.21, Docker 29.9.2.
- **Rust is not installed** — install `rustup` + `x86_64-pc-windows-msvc` before
  Phase 0 coding.
