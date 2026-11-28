// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::path::Path;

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
