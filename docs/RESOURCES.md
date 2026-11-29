# Resource sizing (RAM / CPU / disk)

This page records why ServerBox defaults to **4608 MB RAM, 2 CPU cores and
30 GB disk** for one L4D2 server, and why more cores do not help a single
instance.

## RAM

- `srcds` for Left 4 Dead 2 is a **32-bit** executable. A practical ceiling for
  its resident set is about **4096 MB**; giving it more address space does not
  make the process use more.
- The container limit is **4608 MB = 4096 MB + 512 MB**. The extra 512 MB is for
  page cache and other kernel-accounted memory *inside the container cgroup*
  (game files, maps, addon VPKs).
- The **Docker daemon and the host Linux kernel are outside the container
  cgroup**. They must not be added to the container's memory limit.
- Observed idle usage in the `left4devops/l4d2` image is roughly 200–1000 MB;
  a heavily modded server with many addons can approach the 4 GB ceiling.

## CPU

- Source simulation (`srcds`) is **mostly single-threaded**. Additional cores
  help Steam/network threads and multiple server instances, not one server's
  tick loop.
- Rough guidance for one instance:
  - **30 tick, vanilla:** about **1 core** is enough.
  - **30 tick with many addons:** about **2 cores** to keep headroom for I/O and
    workshop mounts.
  - **100 tick:** costs roughly **3× the CPU of 30 tick** (>3× the stock 30 tick
    work per Valve's 100-vs-66 tick note). With 200–400 addons the simulation is
    still mainly one thread, so **2 cores with a strong single-thread clock
    (~3 GHz or more)** matter more than core count. third core only helps
    SourceTV/logging/plugin threads; 3–4 cores are for several servers.
    **Caveat:** 400 addons is dominated by load-time/memory pressure, not a
    fixed CPU cost — measure a full horde/Tank load on your hardware.
  - **3–4 cores** only help when running several servers on the same host.
- Default and maximum in the GUI are therefore **2 cores**.
- A2S/RCON and container resource accounting are best-effort; the UI labels
  CPU as approximate.

## Addons

- Addons are mostly a **load-time disk/mount cost**, not a per-tick CPU cost.
  Conflicts (for example several addons shipping the same
  `director_base_addon.nut`) are far more likely than CPU saturation.
- Keep `addons.txt`/VPK selection curated; copying all 400 Workshop files is
  rarely beneficial.

## Sources

- Docker resource constraints: <https://docs.docker.com/engine/containers/resource_constraints/>
- L4D2 server CPU/tickrate discussion: <https://joingg.co/blog/left-4-dead-2-server-tickrate>
- L4D2 dedicated server setup and sizing: <https://vds.guru/blog/post/left-4-dead-2-dedicated-server-on-linux/>
- SourceMod / addon and cvar notes: <https://renode.space/blog/left-4-dead-2-addons-and-sourcemod>
- L4D2 competitive rework addon discussion: <https://github.com/SirPlease/L4D2-Competitive-Rework/issues/665>
- Left4DevOps image issues: <https://github.com/Left4DevOps/l4d2-docker/issues/18>
- Hidden `sv_hibernate_when_empty` cvar requires `sm_cvar`: <https://forums.alliedmods.net/archive/index.php/t-239158.html>
- GSLT is game-specific: L4D2 is **not** in LinuxGSM's "games using GSLT" list,
  and the l4d2-docker image links Steam groups with `sv_steamgroup` alone:
  <https://docs.linuxgsm.com/steamcmd/gslt>, <https://github.com/Left4DevOps/l4d2-docker>
- L4D2 MOTD has no single fixed width (it scales with client resolution, ~2:1
  ratio) and needs **http(s) image URLs**, not local files:
  <https://wiki.myarena.ru/index.php/MOTD_%D0%BE%D0%BA%D0%BD%D0%BE_(%D0%9F%D1%80%D0%B8%D0%B2%D0%B5%D1%82%D1%81%D1%82%D0%B2%D0%B8%D0%B5_%D1%81%D0%B5%D1%80%D0%B2%D0%B5%D1%80%D0%B0)>,
  <https://steamcommunity.com/app/550/discussions/3/2262439950680646949/>
