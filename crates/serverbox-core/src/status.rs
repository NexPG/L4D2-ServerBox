// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::net::SocketAddr;
use std::time::Duration;

use a2s::A2SClient;

#[derive(Debug, Clone, Default)]
pub struct QueryStatus {
    pub map: Option<String>,
    pub players: Option<u8>,
    pub max_players: Option<u8>,
    pub hostname: Option<String>,
    /// Real A2S round trip. `None` when the answer came from the netcon
    /// fallback, where the timing would only reflect the console handshake.
    pub ping_ms: Option<u32>,
}

/// Query the game server over A2S, falling back to the netcon console.
///
/// Some custom campaigns never answer A2S while the engine is already serving
/// `status` on the console, which made the app report a running server as
/// "did not start". Netcon is the authoritative fallback. The A2S probe is
/// short so the fallback still fits inside the UI's status timeout.
pub async fn query(address: SocketAddr) -> QueryStatus {
    query_with_timeout(address, Duration::from_millis(500)).await
}

/// A2S query with an explicit timeout. The playit relay can add 150-400 ms,
/// so its ping probe needs more than the local half-second budget.
pub async fn query_with_timeout(address: SocketAddr, timeout: Duration) -> QueryStatus {
    let a2s = tokio::task::spawn_blocking(move || {
        let Ok(mut client) = A2SClient::new() else {
            return QueryStatus::default();
        };
        if client.set_timeout(timeout).is_err() {
            return QueryStatus::default();
        }
        let started = std::time::Instant::now();
        let Ok(info) = client.info(address) else {
            return QueryStatus::default();
        };
        QueryStatus {
            map: Some(info.map),
            players: Some(info.players),
            max_players: Some(info.max_players),
            hostname: Some(info.name),
            ping_ms: Some(started.elapsed().as_millis() as u32),
        }
    })
    .await
    .unwrap_or_default();
    if a2s.map.is_some() {
        return a2s;
    }
    match crate::rcon::netcon_map().await {
        Ok(map) => QueryStatus {
            map: Some(map),
            ..QueryStatus::default()
        },
        Err(_) => QueryStatus::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::QueryStatus;

    #[test]
    fn default_query_status_is_empty() {
        let status = QueryStatus::default();
        assert!(status.map.is_none());
        assert!(status.players.is_none());
        assert!(status.max_players.is_none());
        assert!(status.hostname.is_none());
        assert!(
            status.ping_ms.is_none(),
            "no A2S answer means no real ping to display"
        );
    }
}
