# Research 02 — Docker server image options

## Candidates

| Image / repo | Notes | License |
| --- | --- | --- |
| [left4devops/l4d2](https://github.com/Left4DevOps/l4d2-docker) | Best fit: env-driven config (`HOSTNAME`, `PORT`, `DEFAULT_MAP`, `DEFAULT_MODE`, `GAME_TYPES`, `RCON_PASSWORD`, `STEAM_GROUP`, `REGION`, `MOTD`, `EXTRA_ARGS`, `LAN`, `FORK`), mounts `/cfg/server.cfg` and `/addons/`, host networking recommended, bridge needs TCP+UDP publish | MIT |
| [laoyutang/l4d2](https://github.com/LaoYutang/l4d2-server) | Full game files, volumes for `addons` and `cfg`, separate web manager container, RCON restart workaround for Docker API changes | MIT |
| [Jackzmc/docker-l4d2-server](https://github.com/Jackzmc/docker-l4d2-server) | Two-image design (content image + slim runtime), unprivileged `steam` user (uid/gid 1003), `-nowatchdog`, external VPK mounts, dynamic deploy for admin panel | MIT |
| [potatoenergy/l4d2-docker](https://github.com/potatoenergy/l4d2-docker) | ARM64/box86, healthcheck, `L4D2_*` env schema, ~5 GB download | MIT |
| [HoshinoRei/l4d2server-docker](https://github.com/HoshinoRei/l4d2server-docker) | Simple compose example, TCP+UDP 27015 | see repo |
| [Rexezuge-GameServers/Left4Dead2](https://github.com/Rexezuge-GameServers/Left4Dead2) | `--cap-drop=ALL`, `/L4D2Content` + `/SteamCMD` volumes | see repo |

## Networking

- Host networking is preferred by Left4DevOps: correct client IP for bans and
  RCON protection. On Windows Docker Desktop it requires enabling host
  networking in experimental features (Docker 4.29+).
- Bridge mode works but the server sees the Docker NAT IP, so bans are unreliable;
  publish the **same** port on TCP and UDP or matchmaking advertises the wrong
  port ([Left4DevOps README](https://github.com/Left4DevOps/l4d2-docker/blob/master/README.md)).
- Our utility should default to bridge + explicit TCP/UDP publish for a portable
  Windows app, and offer host mode as an advanced option.

## Decision (draft)

Do **not** build the 5–10 GB game image in our CI. Ship a small derived image:

```dockerfile
FROM left4devops/l4d2:<pinned-digest>
# add healthcheck, default cfg, labels, non-root tweaks if needed
```

Push as `ghcr.io/nexpg/l4d2-serverbox-server:<version>`; allow users to override
the image reference in settings. Pin by digest in releases; keep an update check.
This keeps CI fast and reproducible while preserving full control of runtime
config through env vars and bind mounts.
