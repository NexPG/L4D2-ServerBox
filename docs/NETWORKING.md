# Networking: why L4D2 said "Connection failed after 20 retries"

This document records the real failure found on Windows + Docker Desktop and
the safeguards that prevent it for every user.

## Symptom

The dedicated server was running, RCON and `status` worked, and A2S sometimes
worked. The game client still looped:

```
Connecting to public(192.168.1.90:27015)
Sending UDP connect to public IP 192.168.1.90:27015
Retrying public(192.168.1.90:27015)
...
Connection failed after 20 retries.
```

## Root cause 1: the L4D2 client reserves UDP 27015

Left 4 Dead 2 opens its own local listen socket on UDP 27015 on every launch,
even when the player only wants to join a dedicated server:

```
Opened Steam Socket NS_SERVER ( virtual port 27015 ) : listen socket handle( 21 )
Opened Steam Socket NS_CLIENT ( virtual port 27005 ) : listen socket handle( 65558 )
Network: IP 172.27.176.1, mode MP, dedicated No, ports 27015 SV / 27005 CL
```

When the dedicated server was also published on 27015, the two sockets
collided. On Windows both can appear to bind because Docker held the IPv6
socket and the game took the IPv4 socket:

```
UDP  0.0.0.0:27015  left4dead2
UDP  [::]:27015     com.docker.backend
```

Incoming IPv4 game traffic went to the client's socket, so the server never
received the connect request. This is not a firewall or port-forwarding bug.

## Root cause 2: Docker can leave an IPv6-only mapping

If the container is created while another process already owns the IPv4 port,
Docker Desktop can silently create only the IPv6 listener. Restarting the
container does not repair the host mapping; the host must recreate the
container or restart Docker Desktop. We reproduced this exactly: A2S failed
until Docker Desktop was restarted with 27015 free.

## Root cause 3: the shown address was not reachable

The utility used a route probe to `8.8.8.8`. With a WireGuard/VPN adapter
installed, that probe returned the VPN address (`10.73.236.170`), not the
physical LAN address (`192.168.1.90`). The UI also offered `127.0.0.1`.
The L4D2 client could not connect through either address, even though the LAN
address worked.

## Production safeguards

1. **27015 is reserved for the client.** `ServerProfile::default()` uses
   `27016`. `validate_game_port` rejects 27015 (client) and 27017 (netcon).
   Every port allocation skips both.
2. **Old profiles are migrated automatically.** A profile saved with 27015 is
   rewritten to 27016 when loaded. The GUI detects that the running container
   is still published on the old port and recreates it automatically.
3. **The published port is the profile port.** Container ports, host bindings,
   `-port`, `PORT`, exposed ports and the UI address all use the same value.
   The old code hardcoded 27015 and would have broken any port change.
4. **The port is checked before creation.** Both UDP and TCP must be bindable;
   otherwise the user gets a clear error instead of a silent IPv6-only mapping.
5. **The connect address is a physical LAN address.** Interface selection
   prefers Ethernet/Wi-Fi and rejects VPN, WireGuard, Hyper-V, WSL, Docker and
   loopback adapters. `127.0.0.1` is no longer offered as a connect address.
6. **The game files live in the image,** so the automatic container recreate
   does not re-download the 9.2 GB server; only the small writable layer is
   replaced.

## Verification

- Unit tests: `net::tests::*`, `config::tests::default_profile_avoids_client_and_netcon_ports`,
  `config::tests::load_profile_migrates_client_port`,
  `docker::tests::game_ports_follow_profile_port_not_client_default`.
- Manual proof: the client logged `Opened Steam Socket NS_SERVER ( virtual port 27015 )`
  while the server was published on `27016`, and the game logged
  `Connected to 192.168.1.90:27016`.

## Why the ping is not 0 ms

A dedicated server's ping is measured in server ticks. At 30 tick one frame is
33 ms, which is why the old build showed ~36 ms even on the same PC. At 100 tick
the frame is 10 ms; Docker Desktop's UDP proxy adds about 2-3 ms to a LAN round
trip, and the game/Steam layer adds a few more. A `net_graph` reading around
16 ms is the practical floor for a containerized dedicated server. The important
measurement is the **updaterate and cmdrate**: they must show ~100, not ~30.

## 100 tick runtime

The current Linux stack is MetaMod:Source 1.12, SourceMod 1.12, L4DToolZ 2.5.1
and the Competitive Rework fixes. L4DToolZ replaces the old TickrateEnabler and
unlocks `-tickrate`/`sv_tickrate`; the latest TickrateEnabler build requires
glibc 2.38 and cannot run on the Rocky Linux 9 image (glibc 2.34). SourceMod
needs a 32-bit `libstdc++` newer than the one shipped in the game's `bin`
(GLIBXX 3.4.16 is too old). ServerBox builds a small derived runtime image that
replaces those two libraries and turns the image's symlinked `cfg`/`addons`
paths into real directories, because the engine's `exec` and VDF loader do not
work correctly through the upstream symlinks.

