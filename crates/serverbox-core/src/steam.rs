// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::time::Duration;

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

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|error| Error::Steam(error.to_string()))?;
    let response = client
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

/// Resolve titles with retries. Large batches are split on failure, because
/// the Steam endpoint intermittently returns 5xx or an empty response for
/// chunks of 50 IDs. Returns whatever was resolved plus the IDs that failed.
pub async fn published_titles_with_retry(ids: &[u64]) -> (HashMap<u64, String>, Vec<u64>) {
    let mut resolved = HashMap::new();
    let mut pending: Vec<u64> = ids.to_vec();
    let sizes = [50usize, 10, 1];
    for (attempt, size) in sizes.iter().enumerate() {
        if pending.is_empty() {
            break;
        }
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(300 * (attempt as u64 + 1))).await;
        }
        let mut failed = Vec::new();
        for chunk in pending.chunks(*size) {
            match published_titles(chunk).await {
                Ok(titles) => {
                    for id in chunk {
                        if !titles.contains_key(id) {
                            failed.push(*id);
                        }
                    }
                    resolved.extend(titles);
                }
                Err(_) => failed.extend_from_slice(chunk),
            }
        }
        pending = failed;
    }
    (resolved, pending)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn published_titles_empty_input_is_ok() {
        let titles = published_titles(&[]).await.unwrap();
        assert!(titles.is_empty());
    }

    #[tokio::test]
    async fn published_titles_with_retry_empty_input_is_ok() {
        let (resolved, pending) = published_titles_with_retry(&[]).await;
        assert!(resolved.is_empty());
        assert!(pending.is_empty());
    }
}
