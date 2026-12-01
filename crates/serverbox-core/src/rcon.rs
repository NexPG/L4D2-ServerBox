// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use rcon_tokio::{RconClient, RconClientConfig};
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

async fn execute_once(address: &str, port: u16, password: &str, command: &str) -> Result<String> {
    let config = RconClientConfig::new(address.to_string(), port, password.to_string())
        .io_timeout(Duration::from_secs(5))
        .idle_timeout(Duration::from_millis(400))
        .auto_reconnect(false);

    let mut client = RconClient::connect(config)
        .await
        .map_err(|e| Error::Rcon(e.to_string()))?;
    client
        .authenticate()
        .await
        .map_err(|e| Error::Rcon(e.to_string()))?;
    let response = client
        .execute(command)
        .await
        .map_err(|e| Error::Rcon(e.to_string()))?;
    Ok(response)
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
    for _ in 0..30 {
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
pub async fn initialize_after_start(
    address: &str,
    port: u16,
    password: &str,
    map: &str,
    hostname: &str,
    steam_group: &str,
    motd_enabled: bool,
) -> Result<()> {
    if password.is_empty() {
        return Ok(());
    }
    let mut last_error = String::new();
    for _ in 0..120 {
        if bootstrap_netcon(password).await.is_ok() {
            let mut map_error: Option<String> = None;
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
            if map_error.is_none()
                && let Err(error) = wait_for_map(address, port, password, map).await
            {
                last_error = error.to_string();
                continue;
            }
            let mut commands = vec![
                format!("hostname \"{hostname}\""),
                // Direct connects from the in-game console are blocked by default.
                "sv_allow_lobby_connect_only 0".to_string(),
                "sv_lan 0".to_string(),
                format!("motd_enabled {}", u8::from(motd_enabled)),
            ];
            if let Ok(group) = steam_group.trim().parse::<u64>()
                && group > 0
            {
                commands.push(format!("sv_steamgroup {group}"));
            }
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn netcon_address_is_localhost() {
        assert_eq!(
            netcon_address().unwrap(),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 27017))
        );
    }
}
