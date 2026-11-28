# Research 01 — Addon sync mechanics

Sources are linked inline. Facts marked **verify** need a live experiment before
we rely on them in code.

## Client-side layout (Windows)

- Game root: `<Steam>\steamapps\common\left 4 dead 2\left4dead2\`
  - `addons\*.vpk` — manually installed / non-Workshop addons
  - `addons\workshop\<id>.vpk` — Workshop items as seen by the game
  - `addonlist.txt` — enabled flags and load order
  - `cfg\server.cfg` — server config template
  - `downloads\` — files downloaded from servers
- Workshop downloads: `<Steam>\steamapps\workshop\content\550\<id>\`
  ([MintServers](https://mintservers.com/knowledgebase/how-to-install-workshop-mods-l4d2),
  [Steam guide](https://steamcommunity.com/sharedfiles/filedetails?id=186498584))
- Steam root can be found from `HKCU\Software\Valve\Steam\SteamPath`, and extra
  libraries from `steamapps\libraryfolders.vdf` (**verify** parser choice:
  `steam-vdf`/`vdf` crate).

## `addonlist.txt`

- One entry per line: `<vpk-path> <1|0>`, where `1` = enabled, `0` = disabled.
- Line order defines load priority; later/higher entries win on file conflicts.
- Workshop entries look like `workshop\<id>.vpk` (relative to `addons\`).
- Source parses `addoninfo.txt` for listed addons at startup and on
  `update_addon_paths` ([VDC](https://developer.valvesoftware.com/wiki/Addoninfo.txt),
  [Steam discussion](https://steamcommunity.com/app/550/discussions/0/1621726179579934865),
  [priority guide](https://steamcommunity.com/sharedfiles/filedetails?id=1365880844)).
- The client may rewrite the list on launch; the mod manager should preserve the
  original encoding and avoid injecting a UTF-8 BOM when writing it
  ([LytVpk docs](https://lytvpk-docs.laoyutang.cn/features/mod-management)).

## Server-side behaviour

- A dedicated server indexes **every `.vpk` in `left4dead2\addons\` at startup**;
  `addonlist.txt` is not strictly required for direct VPK placement
  ([Legion Hosting](https://legionhosting.net/kb/left-4-dead-2/left-4-dead-2-server-setup-guide),
  [AlliedModders](https://forums.alliedmods.net/showthread.php?t=190211)).
- Nevertheless we should write `addonlist.txt` to make order and enabled state
  deterministic and to match the client version.
- **New VPKs require a server restart to be indexed**; `changelevel` alone does
  not mount them. `update_addon_paths` exists as an RCON command but **verify**
  whether it is sufficient; default apply strategy = restart.
- Diagnostics: `show_addon_metadata`, `maps *` via RCON.
- Keep server and client VPK versions identical: with `sv_consistency 1`,
  mismatches kick players. Since 2024 Valve blocks `.bsp` server→client transfer,
  so clients must subscribe to matching Workshop items
  ([Valve issue #5661](https://github.com/ValveSoftware/Source-1-Games/issues/5661)).

## Workshop

- Collection ID = number after `?id=` in the Workshop URL.
- `host_workshop_collection <id>` (also usable as `+host_workshop_collection <id>`
  startup arg) mounts a public collection; `host_workshop_map <id>` loads one map
  ([XGaming](https://xgamingserver.com/docs/left-4-dead-2/workshop-setup),
  [Nolimit](https://nolimit.host/docs/left4dead2/workshop-mods)).
- SteamCMD: `steamcmd +login anonymous +workshop_download_item 550 <id> +quit`
  writes to `steamapps/workshop/content/550/<id>` regardless of
  `force_install_dir`; SteamCMD does **not** resolve collections; anonymous login
  fails for some items (`No subscription`, `Access Denied`) — an account owning
  the game may be needed
  ([renode](https://renode.space/blog/steamcmd-explained),
  [AlliedModders](https://forums.alliedmods.net/archive/index.php/t-288061.html)).
- No evidence that `workshop_start` / `sv_workshop_allow_other_addons` exist in
  L4D2; don't use them. `sv_consistency` is the relevant convar.

## Steam Web API (no key required for these two)

- `POST /ISteamRemoteStorage/GetPublishedFileDetails/v1/` with
  `itemcount` + `publishedfileids[0..n]` → `title`, `file_url`, `time_updated`,
  `consumer_app_id`, …
  ([Steamworks docs](https://partner.steamgames.com/doc/webapi/ISteamRemoteStorage))
- `POST /ISteamRemoteStorage/GetCollectionDetails/v1/` with
  `collectioncount` + `publishedfileids[0..n]` → `collectiondetails[].children[].publishedfileid`
  — resolve a collection into item IDs, then download each item with steamcmd
  ([example](https://stackoverflow.com/questions/56018823/cant-figure-out-how-to-pass-steam-web-api-a-int64),
  [downloader example](https://github.com/lorenbaucas/steam-mods-downloader)).

## RCON / status

- Source RCON: TCP, little-endian length/id/type + NUL-terminated body;
  `SERVERDATA_AUTH` first, multiple outstanding requests allowed
  ([VDC](https://developer.valvesoftware.com/wiki/Source_RCON_Protocol)).
- Useful: `changelevel`, `host_workshop_collection`, `exec server.cfg`,
  `sv_restartround 1`, `update_addon_paths`, `show_addon_metadata`, `maps *`.
- Rust crates: `rcon-tokio` 0.1.4 (Valve protocol, Tokio) or `rcon` 0.6.0 with
  Minecraft quirks disabled. A2S: `a2s` 0.6.1 / `ssq` 0.8.0 / `valve-server-query`
  0.4.9 (`ssq` handles the post-2020 challenge change).
  ([rcon-tokio](https://docs.rs/crate/rcon-tokio/0.1.4),
  [a2s](https://docs.rs/crate/a2s/latest), [ssq](https://crates.io/crates/ssq)).

## Conclusion for our design

Sync job = detect Steam path → enumerate `addons\*.vpk` + `addons\workshop\*.vpk`
→ read `addonlist.txt` (preserve encoding/order) → diff by size+hash → backup old
files → copy into the server bind mount → write `addonlist.txt` → restart
container. Workshop-only workflow = collection ID → Web API → steamcmd container
→ copy VPKs → same list update. Default: no deletion on the server without
explicit opt-in.
