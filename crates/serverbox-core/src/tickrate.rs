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
    pub l4dtoolz: String,
    pub vomit_fix: String,
    pub tickrate_fixes: String,
    pub npc_manager: String,
    pub crash_fix: String,
}

/// SourceMod extension that fixes the engine's CUtlRBTree overflow and resets
/// the current map before the game string pool reaches its 65536 entry limit.
/// The map reset keeps players connected instead of letting srcds segfault.
pub const CRASH_FIX_URL: &str = "https://github.com/fdxx/cutlrbtreefix/releases/download/v0.3.2/cutlrbtreefix-sm1.12-linux-2dfd340.zip";
pub const CRASH_FIX_VERSION: &str = "CUtlRBTree fix 0.3.2";
const CRASH_FIX_AUTOLOAD: &str = "cutlrbtreefix.autoload";
const CRASH_FIX_EXTENSION: &str = "cutlrbtreefix.ext.2.l4d2.so";
const CRASH_FIX_GAMEDATA: &str = "cutlrbtreefix.txt";

fn quiet_std(command: Command) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut command = command;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        command
    }
    #[cfg(not(windows))]
    {
        command
    }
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
    let output = quiet_std(Command::new("tar"))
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

fn install_crash_fix_from_extracted(extracted: &Path, addons_dir: &Path) -> Result<()> {
    let source = extracted.join("addons").join("sourcemod");
    let extensions = addons_dir.join("sourcemod").join("extensions");
    let gamedata = addons_dir.join("sourcemod").join("gamedata");
    std::fs::create_dir_all(&extensions)?;
    std::fs::create_dir_all(&gamedata)?;
    for file in [CRASH_FIX_AUTOLOAD, CRASH_FIX_EXTENSION] {
        let from = source.join("extensions").join(file);
        if !from.is_file() {
            return Err(Error::Other(format!(
                "crash fix archive is missing {}",
                from.display()
            )));
        }
        std::fs::copy(&from, extensions.join(file))?;
    }
    let data = source.join("gamedata").join(CRASH_FIX_GAMEDATA);
    if !data.is_file() {
        return Err(Error::Other(format!(
            "crash fix archive is missing {}",
            data.display()
        )));
    }
    std::fs::copy(&data, gamedata.join(CRASH_FIX_GAMEDATA))?;
    Ok(())
}

async fn fetch_crash_fix(work: &Path, addons_dir: &Path) -> Result<()> {
    tokio::fs::create_dir_all(work).await?;
    let archive = work.join("cutlrbtreefix.zip");
    download_to(CRASH_FIX_URL, &archive).await?;
    let extracted = work.join("cutlrbtreefix");
    let _ = std::fs::remove_dir_all(&extracted);
    extract_archive(&archive, &extracted)?;
    tokio::task::spawn_blocking({
        let extracted = extracted.clone();
        let addons_dir = addons_dir.to_path_buf();
        move || install_crash_fix_from_extracted(&extracted, &addons_dir)
    })
    .await
    .map_err(|error| Error::Other(format!("crash fix install task failed: {error}")))??;
    Ok(())
}

/// True when the SourceMod crash-fix extension and its gamedata are present.
pub fn crash_fix_installed(paths: &AppPaths, profile_id: &str) -> bool {
    let sm = paths.addons_dir(profile_id).join("sourcemod");
    [
        sm.join("extensions").join(CRASH_FIX_AUTOLOAD),
        sm.join("extensions").join(CRASH_FIX_EXTENSION),
        sm.join("gamedata").join(CRASH_FIX_GAMEDATA),
    ]
    .iter()
    .all(|path| path.is_file())
}

/// Install the CUtlRBTree crash fix whenever SourceMod is already present.
/// Returns `true` when files were downloaded and installed. A server without
/// SourceMod (30 tick setup) is left untouched.
pub async fn ensure_crash_fix_installed(paths: &AppPaths, profile_id: &str) -> Result<bool> {
    let addons_dir = paths.addons_dir(profile_id);
    if crash_fix_installed(paths, profile_id) {
        return Ok(false);
    }
    if !addons_dir.join("sourcemod").is_dir() {
        return Ok(false);
    }
    let work = std::env::temp_dir().join(format!("l4d2sb-crashfix-{}", std::process::id()));
    let result = fetch_crash_fix(&work, &addons_dir).await;
    let _ = tokio::fs::remove_dir_all(&work).await;
    result?;
    Ok(true)
}

fn install_cr_general_fixes(extracted: &Path, addons_dir: &Path, cfg_dir: &Path) -> Result<()> {
    // CR tarball may extract as ./addons or addons; normalize.
    let root = if extracted.join("addons").exists() {
        extracted.to_path_buf()
    } else if extracted.join(".").join("addons").exists() {
        extracted.join(".")
    } else {
        extracted.to_path_buf()
    };
    let cr_addons = root.join("addons");
    let cr_cfg = root.join("cfg");
    std::fs::create_dir_all(addons_dir)?;
    std::fs::create_dir_all(cfg_dir)?;

    if cr_addons.exists() {
        for entry in std::fs::read_dir(&cr_addons)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            // Skip stripper configs (competitive); keep metamod/sourcemod/l4dtoolz/tickrate.
            if name == "stripper" {
                continue;
            }
            let target = addons_dir.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                copy_dir_contents(&entry.path(), &target)?;
            } else {
                std::fs::copy(entry.path(), &target)?;
            }
        }
    }

    if cr_cfg.exists() {
        for entry in std::fs::read_dir(&cr_cfg)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            // Keep our server.cfg/profile-managed config; skip competitive-only cfg trees.
            if name == "server.cfg" || name == "cfgogl" || name == "stripper" {
                continue;
            }
            let target = cfg_dir.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                copy_dir_contents(&entry.path(), &target)?;
            } else {
                std::fs::copy(entry.path(), &target)?;
            }
        }
    }
    Ok(())
}

/// Install the full 100-tick component set into the server's bind-mounted
/// addons/cfg directories: MetaMod:Source, SourceMod, TickrateEnabler/l4dtoolz,
/// and L4D2 Competitive Rework general fixes (plugins, gamedata, extensions, cfg).
pub async fn install_100tick_components(
    paths: &AppPaths,
    profile_id: &str,
    report: impl Fn(usize, usize, String) + Send + 'static,
) -> Result<InstallReport> {
    let addons_dir = paths.addons_dir(profile_id);
    let cfg_dir = paths.cfg_dir(profile_id);
    tokio::fs::create_dir_all(&addons_dir).await?;
    tokio::fs::create_dir_all(&cfg_dir).await?;

    let tmp = std::env::temp_dir().join(format!("l4d2sb-tick-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&tmp).await;
    tokio::fs::create_dir_all(&tmp).await?;

    let result = async {
        let total = 10usize;
        let mut step = 0usize;
        let mut progress = |msg: String| {
            step += 1;
            report(step, total, msg);
        };

        progress("Downloading Competitive Rework general fixes...".to_string());
        let cr_url = "https://github.com/SirPlease/L4D2-Competitive-Rework/releases/download/v1.0.0/L4D2-Competitive-Rework-v1.0.0-linux.tar.gz";
        let cr_archive = tmp.join("cr.tar.gz");
        download_to(cr_url, &cr_archive).await?;
        let cr_out = tmp.join("cr");
        extract_archive(&cr_archive, &cr_out)?;
        install_cr_general_fixes(&cr_out, &addons_dir, &cfg_dir)?;

        progress("Resolving MetaMod:Source version...".to_string());
        let mms_file = fetch_text("https://mms.alliedmods.net/mmsdrop/1.12/mmsource-latest-linux")
            .await?
            .trim()
            .to_string();
        let mms_url = format!("https://mms.alliedmods.net/mmsdrop/1.12/{mms_file}");
        progress(format!("Downloading {mms_file}..."));
        let mms_archive = tmp.join(&mms_file);
        download_to(&mms_url, &mms_archive).await?;
        let mms_out = tmp.join("mms");
        extract_archive(&mms_archive, &mms_out)?;
        install_from_extracted(&mms_out, &addons_dir, &cfg_dir)?;

        progress("Resolving SourceMod version...".to_string());
        let sm_file = fetch_text("https://sm.alliedmods.net/smdrop/1.12/sourcemod-latest-linux")
            .await?
            .trim()
            .to_string();
        let sm_url = format!("https://sm.alliedmods.net/smdrop/1.12/{sm_file}");
        progress(format!("Downloading {sm_file}..."));
        let sm_archive = tmp.join(&sm_file);
        download_to(&sm_url, &sm_archive).await?;
        let sm_out = tmp.join("sm");
        extract_archive(&sm_archive, &sm_out)?;
        install_from_extracted(&sm_out, &addons_dir, &cfg_dir)?;

        progress("Installing CUtlRBTree crash fix (auto map reset before overflow)...".to_string());
        fetch_crash_fix(&tmp, &addons_dir).await?;

        progress("Updating L4DToolZ and removing obsolete TickrateEnabler...".to_string());
        let _ = std::fs::remove_dir_all(addons_dir.join("l4dtoolz"));
        let _ = std::fs::remove_file(addons_dir.join("metamod").join("l4dtoolz.vdf"));
        let _ = std::fs::remove_dir_all(addons_dir.join("tickrate_enabler"));
        let _ = std::fs::remove_file(addons_dir.join("tickrate_enabler.vdf"));
        let _ = std::fs::remove_file(addons_dir.join("tickrate_enabler.so"));

        let l4d_url = "https://github.com/lakwsh/l4dtoolz/releases/download/2.5.1/l4dtoolz-2.5.1-main.zip";
        let l4d_archive = tmp.join("l4dtoolz.zip");
        download_to(l4d_url, &l4d_archive).await?;
        let l4d_out = tmp.join("l4dtoolz");
        extract_archive(&l4d_archive, &l4d_out)?;
        std::fs::copy(l4d_out.join("l4dtoolz.so"), addons_dir.join("l4dtoolz.so"))?;
        std::fs::copy(
            l4d_out.join("l4dtoolz.vdf"),
            addons_dir.join("l4dtoolz.vdf"),
        )?;

        // L4D2 srcds is 32-bit; the x64 MM:S VDF only produces a "wrong ELF
        // class" error. The CR package also ships a stripper VDF while the
        // installer intentionally does not copy the stripper binary.
        let _ = std::fs::remove_file(addons_dir.join("metamod_x64.vdf"));
        let _ = std::fs::remove_file(addons_dir.join("metamod").join("stripper.vdf"));
        let metaplugins = addons_dir.join("metamod").join("metaplugins.ini");
        if let Ok(text) = std::fs::read_to_string(&metaplugins) {
            let filtered: String = text
                .lines()
                .filter(|line| !line.to_ascii_lowercase().contains("stripper"))
                .map(|line| format!("{line}\n"))
                .collect();
            let _ = std::fs::write(&metaplugins, filtered);
        }

        progress("Installing Boomer vomit fix...".to_string());
        let plugins = addons_dir.join("sourcemod").join("plugins");
        let gamedata = addons_dir.join("sourcemod").join("gamedata");
        std::fs::create_dir_all(&plugins)?;
        std::fs::create_dir_all(&gamedata)?;
        download_to(
            "https://raw.githubusercontent.com/lakwsh/l4d2_vomit_fix/master/l4d2_vomit_fix.smx",
            &plugins.join("l4d2_vomit_fix.smx"),
        )
        .await?;
        download_to(
            "https://raw.githubusercontent.com/lakwsh/l4d2_vomit_fix/master/l4d2_vomit_fix.txt",
            &gamedata.join("l4d2_vomit_fix.txt"),
        )
        .await?;

        progress("Installing NextBot manager (per-class smoothing + climb fix)...".to_string());
        download_to(
            "https://raw.githubusercontent.com/Mineralcr/L4D2_Public_Plugins/main/l4d2_npc_manager/sourcemod/plugins/l4d2_npc_manager.smx",
            &plugins.join("l4d2_npc_manager.smx"),
        )
        .await?;
        ensure_npc_manager_config(paths, profile_id)?;

        progress("100 tick components installed.".to_string());

        Ok(InstallReport {
            metamod: mms_file,
            sourcemod: sm_file,
            l4dtoolz: "L4DToolZ 2.5.1".to_string(),
            vomit_fix: "l4d2_vomit_fix".to_string(),
            tickrate_fixes: "CR generalfixes.cfg".to_string(),
            npc_manager: "l4d2_npc_manager".to_string(),
            crash_fix: CRASH_FIX_VERSION.to_string(),
        })
    }
    .await;

    let _ = tokio::fs::remove_dir_all(&tmp).await;
    result
}

/// Check whether the core 100-tick components are present in the server's addons.
pub fn is_100tick_installed(paths: &AppPaths, profile_id: &str) -> bool {
    let addons = paths.addons_dir(profile_id);
    let cfg = paths.cfg_dir(profile_id);
    let has_mm = addons.join("metamod.vdf").exists() || addons.join("metamod_x64.vdf").exists();
    let has_sm = addons.join("sourcemod").join("bin").exists();
    let has_tick = addons.join("l4dtoolz.vdf").exists() && addons.join("l4dtoolz.so").exists();
    let has_fixes = cfg.join("generalfixes.cfg").exists()
        || addons
            .join("sourcemod")
            .join("plugins")
            .join("TickrateFixes.smx")
            .exists();
    let has_vomit = addons
        .join("sourcemod")
        .join("plugins")
        .join("l4d2_vomit_fix.smx")
        .exists()
        && addons
            .join("sourcemod")
            .join("gamedata")
            .join("l4d2_vomit_fix.txt")
            .exists();
    let has_npc = addons
        .join("sourcemod")
        .join("plugins")
        .join("l4d2_npc_manager.smx")
        .exists();
    let has_collision = addons
        .join("sourcemod")
        .join("extensions")
        .join("l4d2_resolve_collision_fix.ext.2.l4d2.so")
        .exists()
        && addons
            .join("sourcemod")
            .join("gamedata")
            .join("l4d2_resolve_collision.txt")
            .exists();
    has_mm && has_sm && has_tick && has_fixes && has_vomit && has_npc && has_collision
}

/// Write the NPC manager's own config. `AutoExecConfig` executes this after
/// server.cfg, so the per-class update rates live here; the global frequency
/// stays in server.cfg.
pub fn ensure_npc_manager_config(paths: &AppPaths, profile_id: &str) -> Result<()> {
    let path = paths
        .cfg_dir(profile_id)
        .join("sourcemod")
        .join("l4d2_npc_manager.cfg");
    if let Ok(text) = std::fs::read_to_string(&path) {
        let disabled = text.to_ascii_lowercase().contains("nb_uf_onoff \"0\"");
        // ServerBox-generated files are managed by the preset, so an older
        // fixes-only or legacy file must be upgraded to the current rates.
        let serverbox = text.trim_start().starts_with("// L4D2 ServerBox:");
        // Any per-class or global frequency line from an older preset is
        // rewritten to the current per-class values.
        let legacy = text.contains("nb_uf_Common")
            || text.contains("nb_uf_sb")
            || text.contains("nb_update_frequency");
        if !disabled && !legacy && !serverbox {
            // Preserve hand-written configs that do not use our header.
            return Ok(());
        }
    }
    write_npc_manager_config(paths, profile_id, true)
}

/// Disable the NPC manager when the profile is not on the 100 tick preset.
pub fn disable_npc_manager_config(paths: &AppPaths, profile_id: &str) -> Result<()> {
    write_npc_manager_config(paths, profile_id, false)
}

fn write_npc_manager_config(paths: &AppPaths, profile_id: &str, enabled: bool) -> Result<()> {
    let dir = paths.cfg_dir(profile_id).join("sourcemod");
    std::fs::create_dir_all(&dir)?;
    let text = if enabled {
        "// L4D2 ServerBox: per-class NextBot smoothing (0.01 s = 1 tick at 100 tick)\n\
         nb_uf_onoff \"1\"\n\
         nb_climb_fix \"1\"\n\
         nb_uf_Common \"0.01\"\n\
         nb_uf_Witch \"0.01\"\n\
         nb_uf_Smoker \"0.01\"\n\
         nb_uf_Boomer \"0.01\"\n\
         nb_uf_Hunter \"0.01\"\n\
         nb_uf_Spitter \"0.01\"\n\
         nb_uf_Jockey \"0.01\"\n\
         nb_uf_Charger \"0.01\"\n\
         nb_uf_Tank \"0.01\"\n\
         nb_uf_sb \"0.01\"\n"
            .to_string()
    } else {
        "// L4D2 ServerBox: the 100 tick preset is not active\nnb_uf_onoff \"0\"\n".to_string()
    };
    std::fs::write(dir.join("l4d2_npc_manager.cfg"), text)?;
    Ok(())
}

/// Remove the components installed for 100 tick. Only the managed trees are
/// deleted; user addons outside these paths are left alone.
pub fn remove_100tick_components(paths: &AppPaths, profile_id: &str) -> Result<()> {
    let addons = paths.addons_dir(profile_id);
    let cfg = paths.cfg_dir(profile_id);
    let _ = std::fs::remove_file(addons.join("metamod.vdf"));
    let _ = std::fs::remove_file(addons.join("metamod_x64.vdf"));
    let _ = std::fs::remove_dir_all(addons.join("metamod"));
    let _ = std::fs::remove_dir_all(addons.join("sourcemod"));
    let _ = std::fs::remove_file(addons.join("l4dtoolz.so"));
    let _ = std::fs::remove_file(addons.join("l4dtoolz.vdf"));
    let _ = std::fs::remove_file(addons.join("tickrate_enabler.so"));
    let _ = std::fs::remove_file(addons.join("tickrate_enabler.vdf"));
    let _ = std::fs::remove_dir_all(addons.join("tickrate_enabler"));
    let _ = std::fs::remove_file(cfg.join("generalfixes.cfg"));
    let _ = std::fs::remove_file(cfg.join("sourcemod").join("l4d2_npc_manager.cfg"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_paths(name: &str) -> AppPaths {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("l4d2sb-{name}-{nanos}"));
        fs::create_dir_all(&root).unwrap();
        AppPaths { root }
    }

    #[test]
    fn migrates_old_npc_defaults_and_keeps_user_edits() {
        let paths = temp_paths("npc-migrate");
        let id = "default";
        let path = paths
            .cfg_dir(id)
            .join("sourcemod")
            .join("l4d2_npc_manager.cfg");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let expect = |key: &str, value: &str| format!("{key} \"{value}\"");
        let classes = [
            "Common", "Witch", "Smoker", "Boomer", "Hunter", "Spitter", "Jockey", "Charger",
            "Tank", "sb",
        ];
        fs::write(
            &path,
            "// L4D2 ServerBox: per-class NextBot smoothing\n\
             nb_update_frequency \"0.01\"\n\
             nb_uf_Common \"0.01\"\n",
        )
        .unwrap();

        // Old files carried a global frequency and per-class overrides.
        ensure_npc_manager_config(&paths, id).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(&expect("nb_uf_onoff", "1")));
        assert!(text.contains(&expect("nb_climb_fix", "1")));
        assert!(!text.contains("nb_update_frequency"));
        for class in classes {
            assert!(
                text.contains(&expect(&format!("nb_uf_{class}"), "0.01")),
                "{class} must be smoothed at 0.01"
            );
        }

        // A generated fixes-only file from the previous preset is upgraded.
        fs::write(
            &path,
            "// L4D2 ServerBox: NextBot fixes; the update frequency is in server.cfg\n\
             nb_uf_onoff \"1\"\n\
             nb_climb_fix \"1\"\n",
        )
        .unwrap();
        ensure_npc_manager_config(&paths, id).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        for class in classes {
            assert!(
                text.contains(&expect(&format!("nb_uf_{class}"), "0.01")),
                "a generated fixes-only file must be upgraded for {class}"
            );
        }

        // A hand-written fixes-only file is left alone.
        fs::write(&path, "nb_uf_onoff \"1\"\nnb_climb_fix \"0\"\n").unwrap();
        ensure_npc_manager_config(&paths, id).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("nb_climb_fix \"0\""));
        assert!(!text.contains("nb_uf_Common"));

        fs::remove_dir_all(paths.root).unwrap();
    }

    #[test]
    fn detects_100tick_installation_from_required_components() {
        let paths = temp_paths("tick-detect");
        let id = "default";
        let addons = paths.addons_dir(id);
        let cfg = paths.cfg_dir(id);
        fs::create_dir_all(addons.join("sourcemod/bin")).unwrap();
        fs::create_dir_all(addons.join("sourcemod/plugins")).unwrap();
        fs::create_dir_all(addons.join("sourcemod/gamedata")).unwrap();
        fs::create_dir_all(addons.join("sourcemod/extensions")).unwrap();
        fs::write(addons.join("metamod.vdf"), "").unwrap();
        fs::write(addons.join("l4dtoolz.vdf"), "").unwrap();
        fs::write(addons.join("l4dtoolz.so"), "").unwrap();
        fs::create_dir_all(&cfg).unwrap();
        fs::write(cfg.join("generalfixes.cfg"), "").unwrap();
        fs::write(addons.join("sourcemod/plugins/l4d2_vomit_fix.smx"), "").unwrap();
        fs::write(addons.join("sourcemod/gamedata/l4d2_vomit_fix.txt"), "").unwrap();
        fs::write(addons.join("sourcemod/plugins/l4d2_npc_manager.smx"), "").unwrap();
        fs::write(
            addons.join("sourcemod/extensions/l4d2_resolve_collision_fix.ext.2.l4d2.so"),
            "",
        )
        .unwrap();
        fs::write(
            addons.join("sourcemod/gamedata/l4d2_resolve_collision.txt"),
            "",
        )
        .unwrap();
        assert!(is_100tick_installed(&paths, id));

        fs::remove_file(cfg.join("generalfixes.cfg")).unwrap();
        assert!(!is_100tick_installed(&paths, id));

        fs::write(cfg.join("generalfixes.cfg"), "").unwrap();
        fs::remove_file(addons.join("sourcemod/plugins/l4d2_vomit_fix.smx")).unwrap();
        assert!(!is_100tick_installed(&paths, id));

        fs::write(addons.join("sourcemod/plugins/l4d2_vomit_fix.smx"), "").unwrap();
        fs::remove_file(addons.join("sourcemod/plugins/l4d2_npc_manager.smx")).unwrap();
        assert!(
            !is_100tick_installed(&paths, id),
            "the per-class NPC manager is part of the 100 tick set"
        );
        let _ = fs::remove_dir_all(paths.root);
    }

    #[test]
    fn remove_100tick_components_keeps_user_addons() {
        let paths = temp_paths("tick-remove");
        let id = "default";
        let addons = paths.addons_dir(id);
        fs::create_dir_all(addons.join("sourcemod/plugins")).unwrap();
        fs::create_dir_all(addons.join("metamod")).unwrap();
        fs::write(addons.join("metamod.vdf"), "").unwrap();
        fs::write(addons.join("l4dtoolz.vdf"), "").unwrap();
        fs::write(addons.join("sourcemod/plugins/user_plugin.smx"), "").unwrap();
        fs::write(addons.join("user_addon.vpk"), "").unwrap();

        remove_100tick_components(&paths, id).unwrap();

        assert!(!addons.join("metamod.vdf").exists());
        assert!(!addons.join("l4dtoolz.vdf").exists());
        assert!(!addons.join("sourcemod").exists());
        assert!(
            addons.join("user_addon.vpk").exists(),
            "user addons outside the managed trees must survive"
        );
        let _ = fs::remove_dir_all(paths.root);
    }

    #[test]
    fn install_from_extracted_copies_addons_and_cfg() {
        let tmp = std::env::temp_dir().join(format!(
            "l4d2sb-tick-copy-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let extracted = tmp.join("extracted");
        let addons = tmp.join("addons");
        let cfg = tmp.join("cfg");
        fs::create_dir_all(extracted.join("addons/sourcemod/plugins")).unwrap();
        fs::create_dir_all(extracted.join("cfg/sourcemod")).unwrap();
        fs::write(extracted.join("addons/sourcemod/plugins/a.smx"), "x").unwrap();
        fs::write(extracted.join("cfg/sourcemod/core.cfg"), "y").unwrap();

        install_from_extracted(&extracted, &addons, &cfg).unwrap();
        assert_eq!(
            fs::read_to_string(addons.join("sourcemod/plugins/a.smx")).unwrap(),
            "x"
        );
        assert_eq!(
            fs::read_to_string(cfg.join("sourcemod/core.cfg")).unwrap(),
            "y"
        );
        let _ = fs::remove_dir_all(tmp);
    }

    #[test]
    fn install_cr_general_fixes_skips_competitive_cfg_trees() {
        let tmp = std::env::temp_dir().join(format!(
            "l4d2sb-tick-cr-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let extracted = tmp.join("cr");
        let addons = tmp.join("addons");
        let cfg = tmp.join("cfg");
        fs::create_dir_all(extracted.join("addons/sourcemod/plugins")).unwrap();
        fs::create_dir_all(extracted.join("addons/stripper/maps")).unwrap();
        fs::create_dir_all(extracted.join("cfg/cfgogl")).unwrap();
        fs::write(extracted.join("addons/sourcemod/plugins/fix.smx"), "ok").unwrap();
        fs::write(extracted.join("addons/stripper/maps/a.cfg"), "no").unwrap();
        fs::write(extracted.join("cfg/cfgogl/mode.cfg"), "no").unwrap();
        fs::write(extracted.join("cfg/generalfixes.cfg"), "exec").unwrap();
        fs::write(extracted.join("cfg/server.cfg"), "bad").unwrap();

        install_cr_general_fixes(&extracted, &addons, &cfg).unwrap();
        assert!(addons.join("sourcemod/plugins/fix.smx").exists());
        assert!(!addons.join("stripper/maps/a.cfg").exists());
        assert!(cfg.join("generalfixes.cfg").exists());
        assert!(!cfg.join("cfgogl/mode.cfg").exists());
        assert!(!cfg.join("server.cfg").exists());
        let _ = fs::remove_dir_all(tmp);
    }

    #[test]
    fn crash_fix_install_copies_extension_and_gamedata() {
        let tmp = std::env::temp_dir().join(format!(
            "l4d2sb-tick-crashfix-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let extracted = tmp.join("extracted");
        let paths = AppPaths {
            root: tmp.join("data"),
        };
        let id = "default";
        assert!(!crash_fix_installed(&paths, id));

        fs::create_dir_all(extracted.join("addons/sourcemod/extensions")).unwrap();
        fs::create_dir_all(extracted.join("addons/sourcemod/gamedata")).unwrap();
        fs::write(
            extracted.join("addons/sourcemod/extensions/cutlrbtreefix.autoload"),
            "",
        )
        .unwrap();
        fs::write(
            extracted.join(format!("addons/sourcemod/extensions/{CRASH_FIX_EXTENSION}")),
            "extension",
        )
        .unwrap();
        fs::write(
            extracted.join(format!("addons/sourcemod/gamedata/{CRASH_FIX_GAMEDATA}")),
            "gamedata",
        )
        .unwrap();

        install_crash_fix_from_extracted(&extracted, &paths.addons_dir(id)).unwrap();
        assert!(
            crash_fix_installed(&paths, id),
            "the crash fix needs the autoload marker, Linux extension and gamedata"
        );
        assert_eq!(
            fs::read_to_string(
                paths
                    .addons_dir(id)
                    .join("sourcemod/extensions")
                    .join(CRASH_FIX_EXTENSION)
            )
            .unwrap(),
            "extension"
        );
        assert_eq!(
            fs::read_to_string(
                paths
                    .addons_dir(id)
                    .join("sourcemod/gamedata")
                    .join(CRASH_FIX_GAMEDATA)
            )
            .unwrap(),
            "gamedata"
        );
        let _ = fs::remove_dir_all(tmp);
    }
}
