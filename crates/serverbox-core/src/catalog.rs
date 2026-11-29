// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::error::Result;

#[derive(Debug, Clone)]
pub struct Chapter {
    pub map: String,
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct Campaign {
    pub id: String,
    pub title: String,
    pub chapters: Vec<Chapter>,
}

/// Official L4D2 campaign map names (`+map <name>` values), grouped by campaign.
pub fn official_maps() -> &'static [&'static str] {
    &[
        "c1m1_hotel",
        "c1m2_streets",
        "c1m3_mall",
        "c1m4_atrium",
        "c2m1_highway",
        "c2m2_fairgrounds",
        "c2m3_coaster",
        "c2m4_barns",
        "c2m5_concert",
        "c3m1_plankcountry",
        "c3m2_swamp",
        "c3m3_shantytown",
        "c3m4_plantation",
        "c4m1_milltown_a",
        "c4m2_sugarmill_a",
        "c4m3_sugarmill_b",
        "c4m4_milltown_b",
        "c4m5_milltown_escape",
        "c5m1_waterfront",
        "c5m2_park",
        "c5m3_cemetery",
        "c5m4_quarter",
        "c5m5_bridge",
        "c6m1_riverbank",
        "c6m2_abandoned",
        "c6m3_port",
        "c7m1_docks",
        "c7m2_siamese_facility",
        "c7m3_generator",
        "c8m1_apartment",
        "c8m2_subway",
        "c8m3_sewers",
        "c8m4_interior",
        "c8m5_rooftops",
        "c9m1_alleys",
        "c9m2_lots",
        "c10m1_caves",
        "c10m2_drainage",
        "c10m3_ranchhouse",
        "c10m4_mainstreet",
        "c10m5_houseboat",
        "c11m1_greenhouse",
        "c11m2_offices",
        "c11m3_garage",
        "c11m4_terminal",
        "c11m5_runway",
        "c12m1_hilltop",
        "c12m2_traintunnel",
        "c12m3_bridge",
        "c12m4_barn",
        "c12m5_cornfield",
        "c13m1_alpinecreek",
        "c13m2_southpinestream",
        "c13m3_memorialbridge",
        "c13m4_cutthroatcreek",
    ]
}

fn campaign_title(id: &str) -> String {
    // L4D2 campaigns first (c1-c7), then the L4D1 campaigns shipped with it.
    match id {
        "c1" => "Dead Center".to_string(),
        "c2" => "Dark Carnival".to_string(),
        "c3" => "Swamp Fever".to_string(),
        "c4" => "Hard Rain".to_string(),
        "c5" => "The Parish".to_string(),
        "c6" => "The Passing".to_string(),
        "c7" => "The Sacrifice".to_string(),
        "c8" => "No Mercy".to_string(),
        "c9" => "Crash Course".to_string(),
        "c10" => "Death Toll".to_string(),
        "c11" => "Dead Air".to_string(),
        "c12" => "Blood Harvest".to_string(),
        "c13" => "Cold Stream".to_string(),
        _ => format!("Campaign {}", id.trim_start_matches('c')),
    }
}

fn campaign_id(map: &str) -> &str {
    map.split('_')
        .next()
        .unwrap_or(map)
        .split('m')
        .next()
        .unwrap_or(map)
}

fn chapter_label(map: &str) -> String {
    let suffix = map.split('_').nth(1).unwrap_or(map);
    let mut words = String::new();
    for ch in suffix.chars() {
        if ch.is_ascii_digit() {
            continue;
        }
        if ch == '_' {
            words.push(' ');
        } else {
            words.push(ch);
        }
    }
    let name = words.trim().to_string();
    let name = {
        let mut chars = name.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            None => String::new(),
        }
    };
    let number = map
        .split('_')
        .next()
        .unwrap_or(map)
        .split('m')
        .nth(1)
        .unwrap_or("1")
        .to_string();
    if name.is_empty() {
        format!("Chapter {number}")
    } else {
        format!("{number}. {name}")
    }
}

/// Campaigns with their chapters, in game order.
pub fn campaigns() -> Vec<Campaign> {
    let mut result: Vec<Campaign> = Vec::new();
    for map in official_maps() {
        let id = campaign_id(map).to_string();
        if !result.iter().any(|campaign| campaign.id == id) {
            result.push(Campaign {
                title: campaign_title(&id),
                id: id.clone(),
                chapters: Vec::new(),
            });
        }
        if let Some(campaign) = result.iter_mut().find(|campaign| campaign.id == id) {
            campaign.chapters.push(Chapter {
                map: (*map).to_string(),
                label: chapter_label(map),
            });
        }
    }
    result
}

pub fn chapters_for(campaign_id: &str) -> Vec<Chapter> {
    campaigns()
        .into_iter()
        .find(|campaign| campaign.id == campaign_id)
        .map(|campaign| campaign.chapters)
        .unwrap_or_default()
}

/// Which campaign a map belongs to (`c1` for `c1m1_hotel`).
pub fn campaign_for_map(map: &str) -> String {
    campaign_id(map).to_string()
}

/// Game modes accepted by `DEFAULT_MODE` / `sv_gametypes`.
pub fn modes() -> &'static [&'static str] {
    &["coop", "versus", "survival", "realism", "scavenge"]
}

/// L4D2 difficulty values for `z_difficulty`.
pub fn difficulties() -> &'static [&'static str] {
    &["easy", "normal", "hard", "impossible"]
}

/// Versus and Scavenge have no difficulty setting.
pub fn difficulty_allowed(mode: &str) -> bool {
    !matches!(mode.to_ascii_lowercase().as_str(), "versus" | "scavenge")
}

/// Custom maps installed in the local game (`left4dead2/maps/*.bsp`).
pub fn local_maps(game_root: &Path) -> Result<Vec<String>> {
    let game_dir = if game_root.file_name().and_then(|n| n.to_str()) == Some("left4dead2") {
        game_root.to_path_buf()
    } else {
        game_root.join("left4dead2")
    };
    let maps_dir = game_dir.join("maps");
    let mut names = Vec::new();
    if !maps_dir.is_dir() {
        return Ok(names);
    }
    for item in fs::read_dir(maps_dir)? {
        let path = item?.path();
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("bsp"))
            && let Some(name) = path.file_stem().and_then(|n| n.to_str())
        {
            names.push(name.to_string());
        }
    }
    names.sort();
    Ok(names)
}

/// Official campaigns plus custom campaigns from loose maps in the local game.
pub fn campaigns_from_game(game_root: Option<&Path>) -> Vec<Campaign> {
    let mut result = campaigns();
    if let Some(root) = game_root
        && let Ok(custom) = local_maps(root)
    {
        for map in custom {
            if official_maps().contains(&map.as_str()) {
                continue;
            }
            let id = campaign_id(&map).to_string();
            if !result.iter().any(|campaign| campaign.id == id) {
                let title = id
                    .trim_start_matches('c')
                    .split('_')
                    .map(|word| {
                        let mut chars = word.chars();
                        chars
                            .next()
                            .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
                            .unwrap_or_default()
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                result.push(Campaign {
                    id: id.clone(),
                    title: if title.is_empty() { map.clone() } else { title },
                    chapters: Vec::new(),
                });
            }
            if let Some(campaign) = result.iter_mut().find(|campaign| campaign.id == id)
                && !campaign.chapters.iter().any(|chapter| chapter.map == map)
            {
                campaign.chapters.push(Chapter {
                    map: map.clone(),
                    label: chapter_label(&map),
                });
            }
        }
    }
    result
}

fn mode_map_ids(mode: &str) -> Option<&'static [&'static str]> {
    match mode.to_ascii_lowercase().as_str() {
        "survival" => Some(&[
            "c1m4_atrium",
            "c2m5_concert",
            "c3m4_plantation",
            "c4m5_milltown_escape",
            "c5m5_bridge",
            "c6m3_port",
            "c7m3_port",
            "c8m5_rooftops",
            "c9m2_lots",
            "c10m5_houseboat",
            "c11m5_runway",
            "c12m5_cornfield",
            "c13m4_cutthroatcreek",
        ]),
        "scavenge" => Some(&[
            "c1m1_alleys",
            "c1m2_lots",
            "c2m1_highway",
            "c2m2_fairgrounds",
            "c3m1_plankcountry",
            "c3m2_swamp",
            "c4m1_milltown_a",
            "c4m2_sugarmill_a",
            "c5m1_waterfront",
            "c5m2_park",
            "c6m1_riverbank",
            "c6m2_abandoned",
            "c7m1_docks",
            "c7m2_siamese_facility",
            "c8m1_apartment",
            "c8m2_subway",
        ]),
        _ => None,
    }
}

/// Filter campaigns to maps that support the selected game mode. Coop,
/// versus and realism use all campaign maps; survival and scavenge use their
/// dedicated map pools (plus any custom map whose name mentions the mode).
pub fn campaigns_for_mode(campaigns: Vec<Campaign>, mode: &str) -> Vec<Campaign> {
    let Some(allowed) = mode_map_ids(mode) else {
        return campaigns;
    };
    let original = campaigns.clone();
    let mut result: Vec<Campaign> = campaigns
        .into_iter()
        .filter_map(|mut campaign| {
            campaign.chapters.retain(|chapter| {
                allowed.contains(&chapter.map.as_str()) || chapter.map.contains(mode)
            });
            if campaign.chapters.is_empty() {
                None
            } else {
                Some(campaign)
            }
        })
        .collect();
    if result.is_empty() {
        return original;
    }
    result.sort_by_key(|campaign| campaign.id.clone());
    result
}

/// Official maps plus custom maps from the local game, de-duplicated.
pub fn available_maps(game_root: Option<&Path>) -> Vec<String> {
    let mut maps: Vec<String> = official_maps()
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    if let Some(root) = game_root
        && let Ok(custom) = local_maps(root)
    {
        for name in custom {
            if !maps.contains(&name) {
                maps.push(name);
            }
        }
    }
    maps
}

fn read_cstring(data: &[u8], offset: &mut usize) -> Option<String> {
    let end = data[*offset..].iter().position(|byte| *byte == 0)? + *offset;
    let value = String::from_utf8_lossy(&data[*offset..end]).to_string();
    *offset = end + 1;
    Some(value)
}

fn maps_in_vpk(path: &Path) -> Vec<String> {
    let Ok(mut file) = fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(size) = file.metadata().map(|meta| meta.len()) else {
        return Vec::new();
    };
    if size < 16 {
        return Vec::new();
    }
    let mut header = [0u8; 12];
    if file.read_exact(&mut header).is_err() {
        return Vec::new();
    }
    let signature = u32::from_le_bytes(header[0..4].try_into().unwrap());
    let version = u32::from_le_bytes(header[4..8].try_into().unwrap());
    let directory_size = u32::from_le_bytes(header[8..12].try_into().unwrap()) as u64;
    // Only v1 (single-file VPK) has a self-contained directory at the end.
    if signature != 0x55aa1234 || version != 1 || directory_size == 0 || directory_size >= size {
        return Vec::new();
    }
    let start = size - directory_size;
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut data = Vec::with_capacity(directory_size as usize);
    if file.take(directory_size).read_to_end(&mut data).is_err() {
        return Vec::new();
    }
    let mut offset = 0;
    let mut maps = Vec::new();
    while offset + 14 <= data.len() {
        let Some(extension) = read_cstring(&data, &mut offset) else {
            break;
        };
        let Some(folder) = read_cstring(&data, &mut offset) else {
            break;
        };
        let Some(name) = read_cstring(&data, &mut offset) else {
            break;
        };
        if offset + 14 > data.len() {
            break;
        }
        offset += 14; // crc, file size, file offset, package index
        if extension.eq_ignore_ascii_case("bsp")
            && folder.eq_ignore_ascii_case("maps")
            && !name.is_empty()
        {
            maps.push(name);
        }
        if offset + 2 > data.len() {
            break;
        }
        let terminator = u16::from_le_bytes([data[offset], data[offset + 1]]);
        offset += 2;
        if terminator == 0xffff {
            break;
        }
    }
    maps
}

fn vpk_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if !dir.is_dir() {
        return files;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return files;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("vpk"))
            && !path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with("_dir.vpk"))
        {
            files.push(path);
        }
    }
    files.sort();
    files
}

/// Official campaigns plus custom campaigns found in installed addon VPKs
/// and loose maps in the local game.
pub fn campaigns_from_addons(addon_dirs: &[PathBuf], game_root: Option<&Path>) -> Vec<Campaign> {
    let mut result = campaigns();
    let mut custom: Vec<String> = Vec::new();
    for dir in addon_dirs {
        for vpk in vpk_files(dir) {
            custom.extend(maps_in_vpk(&vpk));
        }
    }
    if let Some(root) = game_root
        && let Ok(maps) = local_maps(root)
    {
        custom.extend(maps);
    }
    custom.sort();
    custom.dedup();
    for map in custom {
        if official_maps().contains(&map.as_str()) {
            continue;
        }
        let id = campaign_id(&map).to_string();
        if !result.iter().any(|campaign| campaign.id == id) {
            let title = id
                .trim_start_matches('c')
                .split('_')
                .map(|word| {
                    let mut chars = word.chars();
                    chars
                        .next()
                        .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
                        .unwrap_or_default()
                })
                .collect::<Vec<_>>()
                .join(" ");
            result.push(Campaign {
                id: id.clone(),
                title: if title.is_empty() { map.clone() } else { title },
                chapters: Vec::new(),
            });
        }
        if let Some(campaign) = result.iter_mut().find(|campaign| campaign.id == id)
            && !campaign.chapters.iter().any(|chapter| chapter.map == map)
        {
            campaign.chapters.push(Chapter {
                map: map.clone(),
                label: chapter_label(&map),
            });
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survival_filters_to_survival_maps() {
        let filtered = campaigns_for_mode(campaigns(), "survival");
        assert!(!filtered.is_empty());
        let count: usize = filtered.iter().map(|c| c.chapters.len()).sum();
        assert!(count < 70, "survival pool should be smaller than all maps");
        assert!(
            filtered
                .iter()
                .flat_map(|c| c.chapters.iter())
                .any(|chapter| chapter.map == "c1m4_atrium")
        );
    }

    #[test]
    fn coop_keeps_all_campaigns() {
        assert_eq!(
            campaigns_for_mode(campaigns(), "coop").len(),
            campaigns().len()
        );
    }
}
