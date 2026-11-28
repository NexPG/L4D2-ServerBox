// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::time::Duration;

use rcon_tokio::{RconClient, RconClientConfig};

use crate::error::{Error, Result};

/// Send one Source RCON command and return the server response.
pub async fn command(address: &str, port: u16, password: &str, command: &str) -> Result<String> {
    if password.is_empty() {
        return Err(Error::InvalidInput(
            "RCON password is empty — set it in Settings first".into(),
        ));
    }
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
