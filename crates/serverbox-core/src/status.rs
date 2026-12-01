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
}

/// Query the game server over A2S. This is best-effort: a firewall or a
/// stopping server simply yields empty data.
pub async fn query(address: SocketAddr) -> QueryStatus {
    tokio::task::spawn_blocking(move || {
        let Ok(mut client) = A2SClient::new() else {
            return QueryStatus::default();
        };
        if client.set_timeout(Duration::from_secs(2)).is_err() {
            return QueryStatus::default();
        }
        let Ok(info) = client.info(address) else {
            return QueryStatus::default();
        };
        QueryStatus {
            map: Some(info.map),
            players: Some(info.players),
            max_players: Some(info.max_players),
            hostname: Some(info.name),
        }
    })
    .await
    .unwrap_or_default()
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
    }
}
