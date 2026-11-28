// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;

use crate::error::{Error, Result};

/// Resolve Workshop item IDs to titles with Steam Web API (no key required).
/// Requires internet access; the caller should keep a cached value.
pub async fn published_titles(ids: &[u64]) -> Result<HashMap<u64, String>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut form: Vec<(String, String)> = Vec::new();
    form.push(("itemcount".to_string(), ids.len().to_string()));
    for (index, id) in ids.iter().enumerate() {
        form.push((format!("publishedfileids[{index}]"), id.to_string()));
    }

    let response = reqwest::Client::new()
        .post("https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/")
        .header("User-Agent", "L4D2ServerBox/0.1")
        .form(&form)
        .send()
        .await
        .map_err(|error| Error::Steam(error.to_string()))?;
    let body = response
        .text()
        .await
        .map_err(|error| Error::Steam(error.to_string()))?;
    let json: serde_json::Value =
        serde_json::from_str(&body).map_err(|error| Error::Steam(format!("{error}: {body}")))?;

    let mut titles = HashMap::new();
    if let Some(details) = json["response"]["publishedfiledetails"].as_array() {
        for detail in details {
            let Some(id) = detail["publishedfileid"]
                .as_str()
                .and_then(|value| value.parse::<u64>().ok())
            else {
                continue;
            };
            if let Some(title) = detail["title"].as_str() {
                titles.insert(id, title.to_string());
            }
        }
    }
    Ok(titles)
}
