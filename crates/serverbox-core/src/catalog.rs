// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::path::Path;

use crate::error::Result;

/// Official L4D2 campaign map names (`+map <name>` values).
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
        "c8m3_sewer",
        "c9m1_alleys",
        "c9m2_dump",
        "c10m1_caves",
        "c10m2_drainage",
        "c10m3_ranchhouse",
        "c10m4_mainstreet",
        "c10m5_houseboat",
        "c11m1_greenhouse",
        "c11m2_office",
        "c11m3_garage",
        "c11m4_hotel",
        "c11m5_devastation",
        "c12m1_hilltop",
        "c12m2_checkpoint",
        "c12m3_bridge",
        "c13m1_alpinecreek",
        "c13m2_southpinestream",
        "c13m3_memorialbridge",
        "c13m4_cutthroatcreek",
    ]
}

/// Game modes accepted by `DEFAULT_MODE` / `sv_gametypes`.
pub fn modes() -> &'static [&'static str] {
    &["coop", "versus", "survival", "realism", "scavenge"]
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
