// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::path::Path;
use std::process::Command;

use crate::config::AppPaths;
use crate::error::{Error, Result};

#[derive(Debug, Clone)]
pub struct InstallReport {
    pub metamod: String,
    pub sourcemod: String,
    pub tickrate_enabler: String,
    pub tickrate_fixes: String,
}

fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent("L4D2ServerBox/0.0.5-alpha")
        .build()
        .map_err(|e| Error::Other(format!("http client: {e}")))
}

async fn download_to(url: &str, dest: &Path) -> Result<()> {
    let client = http_client()?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| Error::Other(format!("download {url}: {e}")))?
        .error_for_status()
        .map_err(|e| Error::Other(format!("download {url}: {e}")))?;
    let bytes = response
        .bytes()
        .await
        .map_err(|e| Error::Other(format!("download {url}: {e}")))?;
    tokio::fs::write(dest, &bytes)
        .await
        .map_err(|e| Error::Other(format!("write {}: {e}", dest.display())))?;
    Ok(())
}

async fn fetch_text(url: &str) -> Result<String> {
    let client = http_client()?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| Error::Other(format!("fetch {url}: {e}")))?
        .error_for_status()
        .map_err(|e| Error::Other(format!("fetch {url}: {e}")))?;
    response
        .text()
        .await
        .map_err(|e| Error::Other(format!("fetch {url}: {e}")))
}

fn extract_archive(archive: &Path, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    let output = Command::new("tar")
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(dest)
        .output()
        .map_err(|e| Error::Other(format!("tar extract {}: {e}", archive.display())))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Other(format!(
            "tar extract {} failed: {stderr}",
            archive.display()
        )));
    }
    Ok(())
}

fn copy_dir_contents(src: &Path, dst: &Path) -> Result<()> {
    if !src.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_contents(&entry.path(), &target)?;
        } else if ty.is_file() {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn install_from_extracted(extracted: &Path, addons_dir: &Path, cfg_dir: &Path) -> Result<()> {
    // Archives contain `addons/...` and optionally `cfg/...`.
    copy_dir_contents(&extracted.join("addons"), addons_dir)?;
    copy_dir_contents(&extracted.join("cfg"), cfg_dir)?;
    Ok(())
}

/// Install MetaMod:Source, SourceMod, and TickrateEnabler into the server's
/// bind-mounted addons/cfg directories. This enables true 100-tick operation
/// on the left4devops/l4d2 Linux container.
pub async fn install_100tick_components(
    paths: &AppPaths,
    profile_id: &str,
    report: impl Fn(String) + Send + 'static,
) -> Result<InstallReport> {
    let addons_dir = paths.addons_dir(profile_id);
    let cfg_dir = paths.cfg_dir(profile_id);
    tokio::fs::create_dir_all(&addons_dir).await?;
    tokio::fs::create_dir_all(&cfg_dir).await?;

    let tmp = std::env::temp_dir().join(format!("l4d2sb-tick-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&tmp).await;
    tokio::fs::create_dir_all(&tmp).await?;

    let result = async {
        report("Resolving MetaMod:Source version...".to_string());
        let mms_file = fetch_text("https://mms.alliedmods.net/mmsdrop/1.12/mmsource-latest-linux")
            .await?
            .trim()
            .to_string();
        let mms_url = format!("https://mms.alliedmods.net/mmsdrop/1.12/{mms_file}");
        report(format!("Downloading {mms_file}..."));
        let mms_archive = tmp.join(&mms_file);
        download_to(&mms_url, &mms_archive).await?;
        let mms_out = tmp.join("mms");
        extract_archive(&mms_archive, &mms_out)?;
        install_from_extracted(&mms_out, &addons_dir, &cfg_dir)?;
        report("MetaMod:Source installed.".to_string());

        report("Resolving SourceMod version...".to_string());
        let sm_file = fetch_text("https://sm.alliedmods.net/smdrop/1.12/sourcemod-latest-linux")
            .await?
            .trim()
            .to_string();
        let sm_url = format!("https://sm.alliedmods.net/smdrop/1.12/{sm_file}");
        report(format!("Downloading {sm_file}..."));
        let sm_archive = tmp.join(&sm_file);
        download_to(&sm_url, &sm_archive).await?;
        let sm_out = tmp.join("sm");
        extract_archive(&sm_archive, &sm_out)?;
        install_from_extracted(&sm_out, &addons_dir, &cfg_dir)?;
        report("SourceMod installed.".to_string());

        report("Downloading TickrateEnabler...".to_string());
        let tick_file = "Tickrate-Enabler-l4d2-linux-42db945.zip".to_string();
        let tick_url = format!(
            "https://github.com/accelerator74/Tickrate-Enabler/releases/download/build/{tick_file}"
        );
        let tick_archive = tmp.join(&tick_file);
        download_to(&tick_url, &tick_archive).await?;
        let tick_out = tmp.join("tick");
        extract_archive(&tick_archive, &tick_out)?;
        install_from_extracted(&tick_out, &addons_dir, &cfg_dir)?;
        report("TickrateEnabler installed.".to_string());

        report("Downloading TickrateFixes.smx...".to_string());
        let fixes_url = "https://raw.githubusercontent.com/SirPlease/L4D2-Competitive-Rework/master/addons/sourcemod/plugins/fixes/TickrateFixes.smx";
        let fixes_dest = addons_dir.join("sourcemod").join("plugins").join("TickrateFixes.smx");
        if let Some(parent) = fixes_dest.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        download_to(fixes_url, &fixes_dest).await?;
        report("TickrateFixes.smx installed.".to_string());

        Ok(InstallReport {
            metamod: mms_file,
            sourcemod: sm_file,
            tickrate_enabler: tick_file,
            tickrate_fixes: "TickrateFixes.smx".to_string(),
        })
    }
    .await;

    let _ = tokio::fs::remove_dir_all(&tmp).await;
    result
}
