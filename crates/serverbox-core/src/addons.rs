// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddonEntry {
    /// Relative to `left4dead2/addons`, using forward slashes.
    pub path: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SyncReport {
    pub copied: Vec<String>,
    pub skipped: Vec<String>,
    pub total: usize,
}

impl std::fmt::Display for SyncReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "synced {} addons ({} copied, {} unchanged)",
            self.total,
            self.copied.len(),
            self.skipped.len()
        )
    }
}

/// Parse `addonlist.txt`. Line order is kept because it defines load priority.
pub fn parse_addonlist(text: &str) -> Vec<AddonEntry> {
    let mut entries = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(raw) = parts.next() else { continue };
        let flag = parts.next().unwrap_or("1").trim_matches('"');
        entries.push(AddonEntry {
            path: raw.trim_matches('"').replace('\\', "/"),
            enabled: flag == "1",
        });
    }
    entries
}

/// Write an `addonlist.txt` body without a UTF-8 BOM and with LF line endings.
pub fn serialize_addonlist(entries: &[AddonEntry]) -> String {
    let mut out = String::new();
    for entry in entries {
        out.push_str(&format!(
            "\"{}\" \"{}\"\n",
            entry.path,
            i32::from(entry.enabled)
        ));
    }
    out
}

/// Resolve the game root from a Steam installation directory.
pub fn find_game_path(steam_root: &Path) -> Option<PathBuf> {
    let common = steam_root.join("steamapps").join("common");
    for name in ["left 4 dead 2", "Left 4 Dead 2", "Left 4 dead 2"] {
        let candidate = common.join(name);
        if candidate.join("left4dead2").is_dir() {
            return Some(candidate);
        }
    }
    None
}

/// If the user supplied the `left4dead2` folder itself, accept it as game root.
fn normalize_game_root(path: &Path) -> PathBuf {
    if path.file_name().and_then(|n| n.to_str()) == Some("left4dead2") {
        path.to_path_buf()
    } else {
        path.join("left4dead2")
    }
}

/// Inventory of local VPKs merged with the enabled flags from `addonlist.txt`.
pub fn local_addons(game_root: &Path) -> Result<Vec<AddonEntry>> {
    let game_dir = normalize_game_root(game_root);
    let addons_dir = game_dir.join("addons");
    if !addons_dir.is_dir() {
        return Err(Error::NotFound(format!(
            "addons folder not found: {}",
            addons_dir.display()
        )));
    }

    let list_path = game_dir.join("addonlist.txt");
    let listed: Vec<AddonEntry> = if list_path.exists() {
        parse_addonlist(&fs::read_to_string(&list_path)?)
    } else {
        Vec::new()
    };

    let mut entries = Vec::new();
    for folder in [None, Some("workshop")] {
        let dir = match folder {
            Some(sub) => addons_dir.join(sub),
            None => addons_dir.clone(),
        };
        if !dir.is_dir() {
            continue;
        }
        for item in fs::read_dir(dir)? {
            let item = item?;
            let path = item.path();
            let is_vpk = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("vpk"));
            if !is_vpk {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| Error::Addons("invalid VPK file name".into()))?;
            let relative = match folder {
                Some(sub) => format!("{sub}/{name}"),
                None => name.to_string(),
            };
            let enabled = listed
                .iter()
                .find(|entry| entry.path.eq_ignore_ascii_case(&relative))
                .map(|entry| entry.enabled)
                .unwrap_or(true);
            entries.push(AddonEntry {
                path: relative,
                enabled,
            });
        }
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}

fn safe_target(base: &Path, relative: &str) -> Result<PathBuf> {
    let relative = Path::new(relative);
    if relative.components().any(|c| {
        matches!(
            c,
            std::path::Component::ParentDir | std::path::Component::RootDir
        )
    }) {
        return Err(Error::InvalidInput(format!(
            "unsafe addon path: {relative:?}"
        )));
    }
    Ok(base.join(relative))
}

/// Copy enabled VPKs from the local game into the server bind mount and write
/// `addonlist.txt`. Existing `addonlist.txt` is backed up first.
pub fn sync_to_server(
    game_root: &Path,
    server_addons: &Path,
    backup_dir: &Path,
) -> Result<SyncReport> {
    let game_dir = normalize_game_root(game_root);
    let source_addons = game_dir.join("addons");
    let entries = local_addons(game_root)?;
    fs::create_dir_all(server_addons)?;
    fs::create_dir_all(backup_dir)?;

    let list_path = server_addons.join("addonlist.txt");
    if list_path.exists() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        fs::copy(
            &list_path,
            backup_dir.join(format!("addonlist.{stamp}.txt")),
        )?;
    }

    let mut report = SyncReport {
        total: entries.len(),
        ..Default::default()
    };
    for entry in &entries {
        let source = safe_target(&source_addons, &entry.path)?;
        let target = safe_target(server_addons, &entry.path)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        if !source.is_file() {
            tracing::warn!("missing source VPK: {}", source.display());
            continue;
        }
        let unchanged = fs::metadata(&source)
            .ok()
            .zip(fs::metadata(&target).ok())
            .is_some_and(|(a, b)| a.len() == b.len());
        if unchanged {
            report.skipped.push(entry.path.clone());
        } else {
            fs::copy(&source, &target)?;
            report.copied.push(entry.path.clone());
        }
    }

    fs::write(list_path, serialize_addonlist(&entries))?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_addonlist_and_keeps_order() {
        let text = "\"workshop/123.vpk\" \"1\"\n\"camp.vpk\" \"0\"\n// comment\n";
        let entries = parse_addonlist(text);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, "workshop/123.vpk");
        assert!(entries[0].enabled);
        assert_eq!(entries[1].path, "camp.vpk");
        assert!(!entries[1].enabled);
    }

    #[test]
    fn round_trip_has_no_bom() {
        let entries = vec![
            AddonEntry {
                path: "a.vpk".into(),
                enabled: true,
            },
            AddonEntry {
                path: "workshop/b.vpk".into(),
                enabled: false,
            },
        ];
        let text = serialize_addonlist(&entries);
        assert!(!text.starts_with('\u{feff}'));
        assert_eq!(parse_addonlist(&text), entries);
    }

    #[test]
    fn rejects_unsafe_paths() {
        let error = safe_target(Path::new("/server/addons"), "../evil.vpk").unwrap_err();
        assert!(matches!(error, Error::InvalidInput(_)));
    }
}
