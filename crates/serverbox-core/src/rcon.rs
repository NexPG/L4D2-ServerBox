// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};

use crate::error::{Error, Result};

/// The left4devops image exposes Source netcon on this port when enabled.
pub const NETCON_PORT: u16 = 27017;

/// Fixed netcon password. Netcon is bound to host loopback only, so it is
/// never reachable from the internet. Keeping it independent from the RCON
/// password means changing RCON does not break the bootstrap channel.
pub const NETCON_PASSWORD: &str = "serverbox-netcon";

fn netcon_address() -> Result<SocketAddr> {
    Ok(SocketAddr::from((Ipv4Addr::LOCALHOST, NETCON_PORT)))
}

/// Console command that starts a level in the requested mode.
pub fn map_command(map: &str, mode: &str) -> String {
    format!("map {map} {mode}")
}

/// Run one console command through netcon and return its raw output.
pub async fn netcon_command(command: &str) -> Result<String> {
    let address = netcon_address()?;
    let mut stream = TcpStream::connect(address)
        .await
        .map_err(|e| Error::Rcon(format!("netcon connect: {e}")))?;
    stream
        .write_all(format!("PASS {NETCON_PASSWORD}\n").as_bytes())
        .await
        .map_err(|e| Error::Rcon(format!("netcon pass: {e}")))?;
    sleep(Duration::from_millis(80)).await;
    // The TCP port is proxied before the console is ready, so probe it first.
    stream
        .write_all(b"echo SB_READY\n")
        .await
        .map_err(|e| Error::Rcon(format!("netcon probe: {e}")))?;
    let mut probe = [0u8; 512];
    let ready = timeout(Duration::from_millis(400), stream.read(&mut probe))
        .await
        .ok()
        .and_then(|result| result.ok())
        .is_some_and(|read| String::from_utf8_lossy(&probe[..read]).contains("SB_READY"));
    if !ready {
        return Err(Error::Rcon("netcon console is not ready".into()));
    }
    stream
        .write_all(format!("{command}\n").as_bytes())
        .await
        .map_err(|e| Error::Rcon(format!("netcon command: {e}")))?;
    stream
        .flush()
        .await
        .map_err(|e| Error::Rcon(e.to_string()))?;
    let mut output = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match timeout(Duration::from_millis(400), stream.read(&mut buf)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(read)) => output.extend_from_slice(&buf[..read]),
            Ok(Err(_)) | Err(_) => break,
        }
    }
    Ok(String::from_utf8_lossy(&output).to_string())
}

/// Parse `map     : c1m1_hotel` from a Source `status` reply.
pub fn parse_status_map(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("map")?.trim_start();
        let value = rest.strip_prefix(':')?.trim();
        (!value.is_empty()).then(|| value.to_string())
    })
}

/// Map name reported by the engine console. A2S can stay silent on some
/// custom campaigns while the console is already serving `status`.
pub async fn netcon_map() -> Result<String> {
    let output = netcon_command("status").await?;
    parse_status_map(&output).ok_or_else(|| Error::Rcon("netcon status has no map".into()))
}

/// Load the configured map through netcon.
///
/// Some engines ignore `+map` when Steam initialization is slow and stay
/// hibernating until a map command arrives. Netcon is available early and
/// loads the map immediately, which is what makes the first start fast.
pub async fn load_map_netcon(map: &str, mode: &str) -> Result<()> {
    let address = netcon_address()?;
    let mut stream = TcpStream::connect(address)
        .await
        .map_err(|e| Error::Rcon(format!("netcon connect: {e}")))?;
    stream
        .write_all(format!("PASS {NETCON_PASSWORD}\n").as_bytes())
        .await
        .map_err(|e| Error::Rcon(format!("netcon pass: {e}")))?;
    sleep(Duration::from_millis(150)).await;
    // The TCP port is proxied before the console is ready. Probe it, otherwise
    // the map command is silently discarded.
    stream
        .write_all(b"echo SB_READY\n")
        .await
        .map_err(|e| Error::Rcon(format!("netcon probe: {e}")))?;
    stream
        .flush()
        .await
        .map_err(|e| Error::Rcon(e.to_string()))?;
    let mut probe = [0u8; 512];
    let ready = timeout(Duration::from_millis(800), stream.read(&mut probe))
        .await
        .ok()
        .and_then(|result| result.ok())
        .is_some_and(|read| String::from_utf8_lossy(&probe[..read]).contains("SB_READY"));
    if !ready {
        return Err(Error::Rcon("netcon console is not ready".into()));
    }
    stream
        .write_all(format!("{}\n", map_command(map, mode)).as_bytes())
        .await
        .map_err(|e| Error::Rcon(format!("netcon map: {e}")))?;
    stream
        .flush()
        .await
        .map_err(|e| Error::Rcon(e.to_string()))?;
    // Give the engine a moment to enter the level before the caller polls.
    sleep(Duration::from_millis(250)).await;
    Ok(())
}

/// Set `rcon_password` through the Source netcon console and verify it.
///
/// The left4devops image adds literal quotes to `RCON_PASSWORD`, and srcds
/// ignores `+exec server.cfg` before the game module is loaded, so netcon is
/// the only reliable way to set the password at runtime.
pub async fn bootstrap_netcon(rcon_password: &str) -> Result<()> {
    if rcon_password.is_empty() {
        return Err(Error::InvalidInput("RCON password is empty".into()));
    }
    let address = netcon_address()?;
    let mut stream = TcpStream::connect(address)
        .await
        .map_err(|e| Error::Rcon(format!("netcon connect: {e}")))?;
    stream
        .write_all(format!("PASS {NETCON_PASSWORD}\n").as_bytes())
        .await
        .map_err(|e| Error::Rcon(format!("netcon pass: {e}")))?;
    sleep(Duration::from_millis(150)).await;
    stream
        .write_all(format!("rcon_password {rcon_password}\n").as_bytes())
        .await
        .map_err(|e| Error::Rcon(format!("netcon rcon_password: {e}")))?;
    sleep(Duration::from_millis(150)).await;
    // Query it back so we know the value actually stuck.
    stream
        .write_all(b"rcon_password\n")
        .await
        .map_err(|e| Error::Rcon(format!("netcon query: {e}")))?;
    stream
        .flush()
        .await
        .map_err(|e| Error::Rcon(e.to_string()))?;

    let mut reader = BufReader::new(stream);
    let mut buffer = Vec::new();
    let _ = timeout(Duration::from_millis(500), reader.read_to_end(&mut buffer)).await;
    let response = String::from_utf8_lossy(&buffer);
    if response.contains(&format!("= \"{rcon_password}\"")) {
        Ok(())
    } else {
        Err(Error::Rcon(format!(
            "netcon did not apply rcon_password (got: {})",
            response.trim()
        )))
    }
}

/// Retry netcon bootstrap while the container is still starting.
pub async fn bootstrap_with_retry(rcon_password: &str) -> Result<()> {
    if rcon_password.is_empty() {
        return Ok(());
    }
    for _ in 0..60 {
        if bootstrap_netcon(rcon_password).await.is_ok() {
            return Ok(());
        }
        sleep(Duration::from_secs(5)).await;
    }
    Err(Error::Rcon(
        "could not set rcon_password via netcon after 60 seconds".into(),
    ))
}

const RCON_AUTH: i32 = 3;
const RCON_EXEC: i32 = 2;
const RCON_RESPONSE: i32 = 0;

async fn write_packet(stream: &mut TcpStream, id: i32, kind: i32, body: &[u8]) -> Result<()> {
    let size = 4 + 4 + body.len() + 2;
    let mut packet = Vec::with_capacity(4 + size);
    packet.extend_from_slice(&(size as i32).to_le_bytes());
    packet.extend_from_slice(&id.to_le_bytes());
    packet.extend_from_slice(&kind.to_le_bytes());
    packet.extend_from_slice(body);
    packet.extend_from_slice(&[0, 0]);
    stream
        .write_all(&packet)
        .await
        .map_err(|e| Error::Rcon(format!("rcon write: {e}")))?;
    stream
        .flush()
        .await
        .map_err(|e| Error::Rcon(format!("rcon flush: {e}")))?;
    Ok(())
}

async fn read_packet(stream: &mut TcpStream) -> Result<(i32, i32, Vec<u8>)> {
    let mut size_buf = [0u8; 4];
    stream
        .read_exact(&mut size_buf)
        .await
        .map_err(|e| Error::Rcon(format!("rcon read size: {e}")))?;
    let size = i32::from_le_bytes(size_buf);
    if !(10..=4 * 1024 * 1024).contains(&size) {
        return Err(Error::Rcon(format!("invalid rcon packet size {size}")));
    }
    let mut buf = vec![0u8; size as usize];
    stream
        .read_exact(&mut buf)
        .await
        .map_err(|e| Error::Rcon(format!("rcon read body: {e}")))?;
    let id = i32::from_le_bytes(buf[0..4].try_into().unwrap_or_default());
    let kind = i32::from_le_bytes(buf[4..8].try_into().unwrap_or_default());
    let body = &buf[8..buf.len().saturating_sub(2)];
    Ok((id, kind, body.to_vec()))
}

async fn execute_once(address: &str, port: u16, password: &str, command: &str) -> Result<String> {
    let mut stream = timeout(Duration::from_secs(5), TcpStream::connect((address, port)))
        .await
        .map_err(|_| Error::Rcon("rcon connect timeout".into()))?
        .map_err(|e| Error::Rcon(format!("rcon connect: {e}")))?;

    write_packet(&mut stream, 1, RCON_AUTH, password.as_bytes()).await?;
    let (auth_id, _, _) = timeout(Duration::from_secs(5), read_packet(&mut stream))
        .await
        .map_err(|_| Error::Rcon("rcon auth timeout".into()))??;
    if auth_id == -1 {
        return Err(Error::Rcon("authentication failed".into()));
    }
    // Some Source servers send an extra empty RESPONSE_VALUE after auth.
    while timeout(Duration::from_millis(100), read_packet(&mut stream))
        .await
        .is_ok_and(|packet| packet.is_ok())
    {}

    write_packet(&mut stream, 2, RCON_EXEC, command.as_bytes()).await?;
    let mut output = Vec::new();
    loop {
        match timeout(Duration::from_millis(700), read_packet(&mut stream)).await {
            Ok(Ok((id, kind, body))) => {
                // Ignore a leftover auth packet; only the exec response matters.
                if id != 2 {
                    continue;
                }
                if kind == RCON_RESPONSE {
                    if body.is_empty() {
                        break;
                    }
                    output.extend_from_slice(&body);
                } else if kind == RCON_EXEC {
                    output.extend_from_slice(&body);
                }
            }
            Ok(Err(error)) => {
                // A server may close the TCP stream after writing the response.
                if output.is_empty() {
                    return Err(error);
                }
                break;
            }
            Err(_) => break,
        }
    }
    // Player names, MOTDs and console banners are not guaranteed to be UTF-8.
    // A lossy conversion is correct here: the command still succeeded.
    Ok(String::from_utf8_lossy(&output).to_string())
}

fn response_is_error(response: &str) -> bool {
    let lower = response.to_ascii_lowercase();
    lower.contains("not running")
        || lower.contains("can't")
        || lower.contains("cannot")
        || lower.contains("unknown command")
        || lower.contains("couldn't")
}

async fn wait_for_map(address: &str, port: u16, password: &str, map: &str) -> Result<()> {
    let map = map.to_ascii_lowercase();
    for _ in 0..10 {
        let status = command(address, port, password, "status")
            .await?
            .to_ascii_lowercase();
        if status.contains(&map) && status.contains("players") {
            return Ok(());
        }
        sleep(Duration::from_secs(2)).await;
    }
    Err(Error::Rcon(format!("map {map} did not finish loading")))
}

/// Bring a freshly started server fully online:
/// 1. set `rcon_password` through netcon (the image ignores its own env var),
/// 2. load the configured map and wait for it (L4D2 otherwise stays hibernating),
/// 3. apply hostname/connection settings after the map has finished loading.
#[allow(clippy::too_many_arguments)]
pub async fn initialize_after_start(
    address: &str,
    port: u16,
    password: &str,
    map: &str,
    hostname: &str,
    steam_group: &str,
    motd_enabled: bool,
    max_players: u8,
    tickrate: u8,
) -> Result<()> {
    if password.is_empty() {
        return Ok(());
    }
    let mut last_error = String::new();
    // Initialization must never hold the Start button hostage. After the map
    // is online these settings are cheap; if the console is not ready, report
    // it instead of retrying for minutes.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
    for _ in 0..120 {
        if tokio::time::Instant::now() >= deadline {
            last_error = "initialization timed out".to_string();
            break;
        }
        if bootstrap_netcon(password).await.is_ok() {
            let mut map_error: Option<String> = None;
            let sm_active = if tickrate == 100 {
                command(address, port, password, "sm version")
                    .await
                    .map(|response| response.contains("SourceMod"))
                    .unwrap_or(false)
            } else {
                true
            };
            let map_ready = sm_active
                && command(address, port, password, "status")
                    .await
                    .map(|status| {
                        status
                            .to_ascii_lowercase()
                            .contains(&map.to_ascii_lowercase())
                    })
                    .unwrap_or(false);
            if !map_ready {
                let map_result = command(address, port, password, &format!("map {map}")).await;
                match map_result {
                    Ok(response) if response_is_error(&response) => {
                        let lower = response.to_ascii_lowercase();
                        let permanent = lower.contains("couldn't find map")
                            || lower.contains("can't find map")
                            || lower.contains("invalid map");
                        last_error = format!("map {map}: {response}");
                        if permanent {
                            map_error = Some(last_error.clone());
                        } else {
                            sleep(Duration::from_secs(2)).await;
                            continue;
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        last_error = error.to_string();
                        sleep(Duration::from_secs(2)).await;
                        continue;
                    }
                }
            }
            if map_error.is_none()
                && let Err(error) = wait_for_map(address, port, password, map).await
            {
                last_error = error.to_string();
                continue;
            }
            let commands = vec![
                format!("hostname \"{hostname}\""),
                // Direct connects from the in-game console are blocked by default.
                "sv_allow_lobby_connect_only 0".to_string(),
                format!("motd_enabled {}", u8::from(motd_enabled)),
                // Empty or 0 disables the group; sent live so startup never
                // depends on Steam matchmaking.
                steam_group_command(steam_group),
            ];
            let mut ok = true;
            for cmd in commands {
                match command(address, port, password, &cmd).await {
                    Ok(response) => {
                        if response_is_error(&response) {
                            last_error = format!("{cmd}: {response}");
                            ok = false;
                            break;
                        }
                    }
                    Err(error) => {
                        last_error = error.to_string();
                        ok = false;
                        break;
                    }
                }
            }
            // L4DToolZ unlocks maxplayers and can restore its own default after
            // the map/config exec; apply the profile limit once SourceMod is up.
            let _ = command(
                address,
                port,
                password,
                &format!("sm_cvar sv_maxplayers {max_players}"),
            )
            .await;
            if ok {
                let lobby = command(address, port, password, "sv_allow_lobby_connect_only")
                    .await
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let status = command(address, port, password, "status")
                    .await
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let map_loaded = status.contains(&map.to_ascii_lowercase());
                if lobby.contains("= \"0\"") && (map_loaded || map_error.is_some()) {
                    if let Some(err) = map_error {
                        return Err(Error::Rcon(format!("settings applied, but {err}")));
                    }
                    return Ok(());
                }
                last_error =
                    format!("verification failed (lobby={lobby:?}, map_loaded={map_loaded})");
            }
        } else {
            last_error = "netcon not ready".to_string();
        }
        sleep(Duration::from_secs(2)).await;
    }
    Err(Error::Rcon(format!(
        "could not initialize server after 600 seconds: {last_error}"
    )))
}

/// Send one Source RCON command. If the password was not applied at startup,
/// set it through netcon and retry once (self-healing).
pub async fn command(address: &str, port: u16, password: &str, command: &str) -> Result<String> {
    if password.is_empty() {
        return Err(Error::InvalidInput(
            "RCON password is empty — set it in Settings first".into(),
        ));
    }
    match execute_once(address, port, password, command).await {
        Ok(response) => Ok(response),
        Err(Error::Rcon(message)) if message.contains("authentication failed") => {
            bootstrap_netcon(password).await?;
            execute_once(address, port, password, command).await
        }
        Err(error) => Err(error),
    }
}

/// Send one command and turn engine error text into a failed result. The CLI
/// uses this so `rcon --command "unknown"` exits non-zero instead of printing
/// the error and reporting success.
pub async fn command_strict(
    address: &str,
    port: u16,
    password: &str,
    text: &str,
) -> Result<String> {
    strict_response(command(address, port, password, text).await?)
}

fn strict_response(response: String) -> Result<String> {
    if response_is_error(&response) {
        Err(Error::Rcon(response.trim().to_string()))
    } else {
        Ok(response)
    }
}

/// Commands that are safe to apply without a full container restart.
pub fn live_commands() -> &'static [&'static str] {
    &[
        "changelevel <map>",
        "host_workshop_collection <id>",
        "exec server.cfg",
        "sv_restartround 1",
        "show_addon_metadata",
        "maps *",
    ]
}

/// Read a quoted string cvar from an RCON reply.
pub fn parse_cvar(response: &str, name: &str) -> Option<String> {
    let prefix = format!("\"{name}\"");
    response.lines().find_map(|line| {
        let line = line.trim();
        if !line.starts_with(&prefix) {
            return None;
        }
        let start = line.find("= \"")? + 3;
        let rest = &line[start..];
        let end = rest.find('"')?;
        Some(rest[..end].to_string())
    })
}

/// Parse a SourceMod string cvar reply: `[SM] Value of cvar "x": "versus"`.
pub fn parse_sm_cvar_string(response: &str) -> Option<String> {
    let start = response.find(": \"")? + 3;
    let rest = &response[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Parse the reply to `sv_tickrate`: `"sv_tickrate" = "100"`.
pub fn parse_tickrate(response: &str) -> Option<u8> {
    parse_cvar(response, "sv_tickrate")?.parse().ok()
}

/// Live RCON command for the Steam group. An empty value or `0` disables it,
/// which is the default: a group makes the server depend on Steam matchmaking.
pub fn steam_group_command(group: &str) -> String {
    match group.trim().parse::<u64>() {
        Ok(id) if id > 0 => format!("sv_steamgroup {id}"),
        _ => "sv_steamgroup 0".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_command_starts_the_requested_level_and_mode() {
        assert_eq!(
            map_command("c8m1_apartment", "survival"),
            "map c8m1_apartment survival"
        );
    }

    #[test]
    fn parses_the_map_from_a_console_status_reply() {
        let status = "hostname: L4D2 ServerBox\n\
                      version : 2.2.4.3 10097 secure  (unknown)\n\
                      udp/ip  : 172.17.0.2:27016 [ public 185.24.41.18:27016 ]\n\
                      os      : Linux Dedicated\n\
                      map     : tumtara_legacy\n\
                      players : 0 humans, 0 bots (30 max) (not hibernating)";
        assert_eq!(parse_status_map(status).as_deref(), Some("tumtara_legacy"));
        assert_eq!(
            parse_status_map("map     : c1m1_hotel\nplayers : 0"),
            Some("c1m1_hotel".to_string())
        );
        // `mapgroup` must not be mistaken for the map.
        assert_eq!(parse_status_map("mapgroup: mg_active"), None);
        assert_eq!(parse_status_map("map     : "), None);
        assert_eq!(parse_status_map(""), None);
    }

    #[test]
    fn parses_sourcemod_string_cvars() {
        assert_eq!(
            parse_sm_cvar_string("[SM] Value of cvar \"mp_gamemode\": \"survival\"\n"),
            Some("survival".to_string())
        );
        assert_eq!(parse_sm_cvar_string("Unknown command"), None);
    }

    #[test]
    fn parses_cvar_strings_from_rcon_replies() {
        let reply = "\"sv_tickrate\" = \"100\"\n\"mp_gamemode\" = \"versus\"\n";
        assert_eq!(parse_cvar(reply, "mp_gamemode"), Some("versus".into()));
        assert_eq!(parse_cvar(reply, "sv_tickrate"), Some("100".into()));
        assert_eq!(parse_cvar(reply, "missing"), None);
    }

    #[test]
    fn parses_tickrate_from_rcon_reply() {
        let reply = "\"sv_maxupdaterate\" = \"30\"\n\"sv_tickrate\" = \"100\"\n";
        assert_eq!(parse_tickrate(reply), Some(100));
        assert_eq!(parse_tickrate("\"sv_tickrate\" = \"30\""), Some(30));
        assert_eq!(parse_tickrate("Unknown command \"sv_tickrate\""), None);
        assert_eq!(parse_tickrate(""), None);
    }

    #[test]
    fn steam_group_command_disables_on_empty_or_zero() {
        assert_eq!(steam_group_command(""), "sv_steamgroup 0");
        assert_eq!(steam_group_command("   "), "sv_steamgroup 0");
        assert_eq!(steam_group_command("0"), "sv_steamgroup 0");
        assert_eq!(steam_group_command("44934457"), "sv_steamgroup 44934457");
        assert_eq!(steam_group_command(" 44934457 "), "sv_steamgroup 44934457");
    }

    #[test]
    fn netcon_password_is_fixed() {
        assert_eq!(NETCON_PASSWORD, "serverbox-netcon");
    }

    #[test]
    fn recognizes_rcon_error_text() {
        assert!(response_is_error("Can't changelevel, not running server"));
        assert!(response_is_error("Unknown command \"foo\""));
        assert!(!response_is_error(""));
    }

    #[test]
    fn strict_rcon_fails_on_engine_error_text() {
        assert!(strict_response("Unknown command \"foo\"".to_string()).is_err());
        assert!(strict_response("Can't changelevel, not running server".to_string()).is_err());
        assert_eq!(
            strict_response("hostname: test\nplayers: 0".to_string()).unwrap(),
            "hostname: test\nplayers: 0"
        );
        assert!(strict_response(String::new()).is_ok());
    }

    #[test]
    fn netcon_address_is_localhost() {
        assert_eq!(
            netcon_address().unwrap(),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 27017))
        );
    }

    async fn mock_read_packet(stream: &mut TcpStream) {
        let mut size = [0u8; 4];
        stream.read_exact(&mut size).await.unwrap();
        let size = i32::from_le_bytes(size) as usize;
        let mut body = vec![0u8; size];
        stream.read_exact(&mut body).await.unwrap();
    }

    async fn mock_write_packet(stream: &mut TcpStream, id: i32, kind: i32, body: &[u8]) {
        let size = 4 + 4 + body.len() + 2;
        let mut packet = Vec::new();
        packet.extend_from_slice(&(size as i32).to_le_bytes());
        packet.extend_from_slice(&id.to_le_bytes());
        packet.extend_from_slice(&kind.to_le_bytes());
        packet.extend_from_slice(body);
        packet.extend_from_slice(&[0, 0]);
        stream.write_all(&packet).await.unwrap();
    }

    #[tokio::test]
    async fn rcon_decodes_non_utf8_console_output_lossily() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            mock_read_packet(&mut stream).await;
            mock_write_packet(&mut stream, 1, 2, &[]).await;
            mock_read_packet(&mut stream).await;
            mock_write_packet(&mut stream, 2, 0, b"// L4D2 ServerBox \xff default\n").await;
            mock_write_packet(&mut stream, 2, 0, &[]).await;
        });

        let response = command("127.0.0.1", address.port(), "pw", "status")
            .await
            .unwrap();
        assert!(response.contains("L4D2 ServerBox"));
        assert!(response.contains('\u{FFFD}'));
        server.await.unwrap();
    }
}
