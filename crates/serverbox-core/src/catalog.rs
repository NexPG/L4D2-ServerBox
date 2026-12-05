// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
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

/// Fix legacy/incorrect internal map names from older profiles.
pub fn normalize_map(map: &str) -> &str {
    match map {
        "c8m5_rooftops" => "c8m5_rooftop",
        _ => map,
    }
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
        "c8m5_rooftop",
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

fn campaign_id(map: &str) -> String {
    let first = map.split('_').next().unwrap_or(map);
    // Official maps: c1m1_hotel -> c1.
    if first.starts_with('c')
        && first[1..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .count()
            > 0
    {
        return first.split('m').next().unwrap_or(first).to_string();
    }
    // Custom chapters: sm01_beach and sm02_pier belong to one campaign "sm".
    let letters: String = first
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    if letters.is_empty() {
        first.to_string()
    } else {
        letters.to_ascii_lowercase()
    }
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
    let number = {
        let prefix = map.split('_').next().unwrap_or(map);
        match prefix.rsplit('m').next() {
            Some(digits) if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) => {
                digits.to_string()
            }
            _ => {
                let digits: String = prefix.chars().filter(|c| c.is_ascii_digit()).collect();
                if digits.is_empty() {
                    "1".to_string()
                } else {
                    digits
                }
            }
        }
    };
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
        let id = campaign_id(map);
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
    campaign_id(map)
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

/// Make sure `campaigns` contains `map`, so the UI can show the map the user
/// actually saved. Custom campaign VPKs are often incomplete (they may expose
/// only one chapter), and dropping the saved map silently is worse than
/// showing a synthetic chapter for it.
pub fn ensure_campaign_for_map(campaigns: &mut Vec<Campaign>, map: &str) -> String {
    let id = campaign_id(map);
    if let Some(campaign) = campaigns.iter_mut().find(|campaign| campaign.id == id) {
        if !campaign.chapters.iter().any(|chapter| chapter.map == map) {
            campaign.chapters.push(Chapter {
                map: map.to_string(),
                label: map.to_string(),
            });
        }
    } else {
        campaigns.push(Campaign {
            id: id.clone(),
            title: map.to_string(),
            chapters: vec![Chapter {
                map: map.to_string(),
                label: map.to_string(),
            }],
        });
    }
    id
}

/// Filter campaigns for the selected game mode. L4D2 runs survival and
/// scavenge on the same campaign maps (the mode changes the rules, there are
/// no separate map files), so every mode keeps the full map pool.
pub fn campaigns_for_mode(campaigns: Vec<Campaign>, mode: &str) -> Vec<Campaign> {
    let _ = mode;
    campaigns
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

/// Every map shipped by a VPK directly under `addons` or `addons/workshop`.
/// This is what the dedicated server can actually load at runtime.
pub fn addon_maps(addons_dir: &Path) -> Vec<String> {
    let mut maps = Vec::new();
    for folder in [addons_dir.to_path_buf(), addons_dir.join("workshop")] {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_vpk = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("vpk"));
            if !is_vpk {
                continue;
            }
            for map in maps_in_vpk(&path) {
                if !maps.contains(&map) {
                    maps.push(map);
                }
            }
        }
    }
    maps
}

/// True when the dedicated server can load `map`: an official map, or a map
/// shipped by a VPK in the server's addons folder. srcds hangs (and never
/// reaches Steam) when `+map` names a missing custom map, so this must be
/// checked before the container is started.
pub fn map_available_in_addons(map: &str, addons_dir: &Path) -> bool {
    official_maps().contains(&map) || addon_maps(addons_dir).iter().any(|m| m == map)
}

/// What a VPK contains that matters for a dedicated server.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct VpkContents {
    /// Map names found under `maps/` (`bsp` entries).
    pub maps: Vec<String>,
    /// True when the VPK ships VScript files (`scripts/**/*.nut`).
    pub has_scripts: bool,
}

/// Upper bound for a VPK directory section. Real L4D2 addons are far below
/// this; the cap protects against corrupt or hostile headers.
const MAX_VPK_DIRECTORY: usize = 64 * 1024 * 1024;

/// True when a declared VPK directory size is plausible and safe to allocate.
fn vpk_directory_size_ok(size: usize) -> bool {
    (12..=MAX_VPK_DIRECTORY).contains(&size)
}

/// Parse a VPK directory once and report maps and VScripts.
pub fn vpk_contents(path: &Path) -> VpkContents {
    let Ok(mut file) = fs::File::open(path) else {
        return VpkContents::default();
    };
    let mut header = [0u8; 28];
    let Ok(read) = file.read(&mut header) else {
        return VpkContents::default();
    };
    if read < 12 {
        return VpkContents::default();
    }
    let signature = u32::from_le_bytes(header[0..4].try_into().unwrap());
    let version = u32::from_le_bytes(header[4..8].try_into().unwrap());
    let directory_size = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
    // VPK v1 has a 12-byte header; v2 has a 28-byte header. L4D2 workshop
    // VPKs are commonly v2, so both must be parsed. A corrupt or hostile
    // header must not make us allocate gigabytes, so the directory size is
    // capped far above any real addon.
    if signature != 0x55aa1234
        || !(version == 1 || version == 2)
        || !vpk_directory_size_ok(directory_size)
    {
        return VpkContents::default();
    }
    let directory_offset = if version == 1 { 12 } else { 28 };
    // The directory is a sequence of groups: extension, path, then one or more
    // file names, each followed by an 18-byte entry and its preload data.
    // Only the first file of a group repeats the extension and path, so a
    // parser must skip the binary entry structurally instead of splitting the
    // whole tree on null bytes (binary metadata contains printable fragments
    // that used to desync the old string scan and hide every map after the
    // first one).
    let mut data = vec![0u8; directory_size];
    if file.seek(SeekFrom::Start(directory_offset)).is_err() || file.read_exact(&mut data).is_err()
    {
        return VpkContents::default();
    }

    let mut contents = VpkContents::default();
    // Campaign VPKs write `bsp\0maps\0` once and then every map name with its
    // 18-byte entry. Scan for that group instead of parsing the whole tree:
    // other groups contain binary metadata whose printable fragments used to
    // desync a string scan and hide all maps after the first one.
    let mut search = 0;
    while let Some(found) = find_subslice(&data[search..], b"bsp\0maps\0") {
        let mut pos = search + found + b"bsp\0maps\0".len();
        while pos < data.len() {
            let Some(name) = read_cstring(&data, &mut pos) else {
                break;
            };
            if name.is_empty() || !is_map_name(&name) {
                break;
            }
            let Some(end) = entry_end(&data, pos) else {
                break;
            };
            pos = end;
            if !contents.maps.contains(&name) {
                contents.maps.push(name);
            }
        }
        search = search + found + 1;
    }
    if find_subslice(&data, b"nut\0scripts").is_some() {
        contents.has_scripts = true;
    }
    contents
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Read a null-terminated string from a VPK directory tree.
fn read_cstring(data: &[u8], pos: &mut usize) -> Option<String> {
    let start = *pos;
    while *pos < data.len() && data[*pos] != 0 {
        *pos += 1;
    }
    if *pos >= data.len() {
        return None;
    }
    let text = std::str::from_utf8(&data[start..*pos]).ok()?.to_string();
    *pos += 1;
    Some(text)
}

fn is_map_name(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// End of one 18-byte directory entry plus its inline preload bytes.
fn entry_end(data: &[u8], pos: usize) -> Option<usize> {
    if pos + 18 > data.len() {
        return None;
    }
    if data[pos + 16] != 0xFF || data[pos + 17] != 0xFF {
        return None;
    }
    let preload = u16::from_le_bytes([data[pos + 4], data[pos + 5]]) as usize;
    let end = pos + 18 + preload;
    (end <= data.len()).then_some(end)
}

fn maps_in_vpk(path: &Path) -> Vec<String> {
    vpk_contents(path).maps
}

/// True when the VPK ships VScripts, which a dedicated server can run.
pub fn vpk_has_scripts(path: &Path) -> bool {
    vpk_contents(path).has_scripts
}

/// True when a VPK provides at least one map. Client-only mods (skins, HUD,
/// survivor models) have no maps and can crash a headless server.
pub fn vpk_server_compatible(path: &Path) -> bool {
    !maps_in_vpk(path).is_empty()
}

/// Map name -> preview image copied next to the addon VPK on the server.
pub fn map_preview_images(addon_dirs: &[PathBuf]) -> HashMap<String, PathBuf> {
    let vpks: Vec<PathBuf> = addon_dirs.iter().flat_map(|dir| vpk_files(dir)).collect();
    map_preview_images_for_vpks(&vpks)
}

/// Same as [`map_preview_images`] but for an explicit VPK list (enabled
/// server addons only), avoiding a scan of every unlisted client VPK.
pub fn map_preview_images_for_vpks(vpks: &[PathBuf]) -> HashMap<String, PathBuf> {
    let mut result = HashMap::new();
    for vpk in vpks {
        let image = ["jpg", "jpeg", "png"]
            .iter()
            .map(|ext| vpk.with_extension(ext))
            .find(|path| path.is_file());
        if let Some(image) = image {
            for map in maps_in_vpk(vpk) {
                result.insert(map, image.clone());
            }
        }
    }
    result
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
        if path.is_dir() {
            files.extend(vpk_files(&path));
        } else if path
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
pub fn campaigns_from_addons(
    addon_dirs: &[PathBuf],
    game_root: Option<&Path>,
    titles: &HashMap<String, String>,
) -> Vec<Campaign> {
    let vpks: Vec<PathBuf> = addon_dirs.iter().flat_map(|dir| vpk_files(dir)).collect();
    campaigns_from_vpks(&vpks, game_root, titles)
}

/// Official campaigns plus custom campaigns from an explicit VPK list. The
/// GUI passes only enabled server addons, so unlisted client VPKs are not read.
pub fn campaigns_from_vpks(
    vpks: &[PathBuf],
    game_root: Option<&Path>,
    titles: &HashMap<String, String>,
) -> Vec<Campaign> {
    let mut result = campaigns();
    let mut custom: Vec<(String, String)> = Vec::new();
    for vpk in vpks {
        let label = vpk
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("Custom Maps")
            .replace('_', " ");
        for map in maps_in_vpk(vpk) {
            custom.push((map, label.clone()));
        }
    }
    if let Some(root) = game_root
        && let Ok(maps) = local_maps(root)
    {
        custom.extend(maps.into_iter().map(|map| (map, "Custom Maps".to_string())));
    }
    custom.sort_by(|a, b| a.0.cmp(&b.0));
    custom.dedup_by(|a, b| a.0 == b.0);
    for (map, source) in custom {
        if official_maps().contains(&map.as_str()) {
            continue;
        }
        let id = campaign_id(&map).to_string();
        if !result.iter().any(|campaign| campaign.id == id) {
            let title = titles.get(&source).cloned().unwrap_or_else(|| {
                source
                    .split_whitespace()
                    .map(|word| {
                        let mut chars = word.chars();
                        chars
                            .next()
                            .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
                            .unwrap_or_default()
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            });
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

    /// One real 18-byte VPK directory entry (empty preload, inline data).
    fn entry() -> [u8; 18] {
        let mut entry = [0u8; 18];
        entry[6] = 0xFF;
        entry[7] = 0x7F;
        entry[16] = 0xFF;
        entry[17] = 0xFF;
        entry
    }

    fn vpk_file(version: u32, directory: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0x55aa1234u32.to_le_bytes());
        bytes.extend_from_slice(&version.to_le_bytes());
        bytes.extend_from_slice(&(directory.len() as u32).to_le_bytes());
        if version == 2 {
            bytes.extend_from_slice(&0u32.to_le_bytes());
            bytes.extend_from_slice(&0u32.to_le_bytes());
            bytes.extend_from_slice(&0u32.to_le_bytes());
            bytes.extend_from_slice(&0u32.to_le_bytes());
        }
        bytes.extend_from_slice(directory);
        bytes
    }

    #[test]
    fn custom_campaign_chapters_keep_their_numbers() {
        assert_eq!(chapter_label("bte1_housing"), "1. Housing");
        assert_eq!(chapter_label("bte2_aviation"), "2. Aviation");
        assert_eq!(chapter_label("c1m2_streets"), "2. Streets");
        assert_eq!(chapter_label("sm02_pier"), "02. Pier");
    }

    #[test]
    fn ensure_campaign_keeps_an_unknown_map_visible() {
        let mut list = campaigns();
        let id = ensure_campaign_for_map(&mut list, "wow_map1");
        assert_eq!(id, "wow");
        let campaign = list
            .iter()
            .find(|campaign| campaign.id == "wow")
            .expect("an unknown map must get its own campaign entry");
        assert!(
            campaign
                .chapters
                .iter()
                .any(|chapter| chapter.map == "wow_map1"),
            "the saved map must stay selectable"
        );
    }

    #[test]
    fn ensure_campaign_adds_a_missing_chapter_to_a_known_campaign() {
        let mut list = campaigns();
        ensure_campaign_for_map(&mut list, "c1m9_custom");
        let campaign = list
            .iter()
            .find(|campaign| campaign.id == "c1")
            .expect("official campaign c1");
        assert!(
            campaign
                .chapters
                .iter()
                .any(|chapter| chapter.map == "c1m9_custom"),
            "a map from a known campaign must be appended instead of replaced"
        );
    }

    #[test]
    fn survival_keeps_all_chapters() {
        let filtered = campaigns_for_mode(campaigns(), "survival");
        assert_eq!(filtered.len(), campaigns().len());
        assert!(
            filtered
                .iter()
                .flat_map(|c| c.chapters.iter())
                .any(|chapter| chapter.map == "c1m4_atrium")
        );
    }

    #[test]
    fn addon_vpk_maps_are_reported_and_validate_the_server_map() {
        let dir = std::env::temp_dir().join(format!("serverbox_addon_maps_{}", std::process::id()));
        let workshop = dir.join("workshop");
        std::fs::create_dir_all(&workshop).unwrap();
        let mut directory = Vec::new();
        directory.extend_from_slice(b"bsp\0maps\0custom_01\0");
        directory.extend_from_slice(&entry());
        let bytes = vpk_file(1, &directory);
        std::fs::write(workshop.join("123.vpk"), &bytes).unwrap();

        assert_eq!(addon_maps(&dir), vec!["custom_01".to_string()]);
        assert!(map_available_in_addons("custom_01", &dir));
        assert!(map_available_in_addons("c1m1_hotel", &dir));
        assert!(
            !map_available_in_addons("tumtara_legacy", &dir),
            "a map that no server VPK ships must be rejected before srcds hangs"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn vpk_directory_finds_custom_maps() {
        let dir = std::env::temp_dir().join(format!("serverbox_vpk_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let vpk = dir.join("my_campaign.vpk");
        let mut directory = Vec::new();
        directory.extend_from_slice(b"bsp\0maps\0custom_01\0");
        directory.extend_from_slice(&entry());
        std::fs::write(&vpk, vpk_file(1, &directory)).unwrap();
        let found = maps_in_vpk(&vpk);
        assert_eq!(found, vec!["custom_01".to_string()]);
        assert!(vpk_server_compatible(&vpk));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn vpk_v2_maps_are_parsed_and_client_only_is_rejected() {
        let dir = std::env::temp_dir().join(format!("serverbox_vpk_v2_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let map_vpk = dir.join("campaign.vpk");
        let mut directory = Vec::new();
        directory.extend_from_slice(b"bsp\0maps\0v2_campaign\0");
        directory.extend_from_slice(&entry());
        std::fs::write(&map_vpk, vpk_file(2, &directory)).unwrap();
        assert_eq!(maps_in_vpk(&map_vpk), vec!["v2_campaign".to_string()]);
        assert!(vpk_server_compatible(&map_vpk));

        let client_vpk = dir.join("client_mod.vpk");
        let mut directory = Vec::new();
        directory.extend_from_slice(b"vmt\0materials\0survivor_skin\0");
        directory.extend_from_slice(&entry());
        std::fs::write(&client_vpk, vpk_file(2, &directory)).unwrap();
        assert!(maps_in_vpk(&client_vpk).is_empty());
        assert!(!vpk_server_compatible(&client_vpk));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn vpk_v2_scripts_are_detected() {
        let dir = std::env::temp_dir().join(format!("serverbox_vpk_nut_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script_vpk = dir.join("gameplay.vpk");
        let mut directory = Vec::new();
        directory.extend_from_slice(b"nut\0scripts/vscripts\0director_base_addon\0");
        directory.extend_from_slice(&entry());
        std::fs::write(&script_vpk, vpk_file(2, &directory)).unwrap();

        let contents = vpk_contents(&script_vpk);
        assert!(contents.maps.is_empty());
        assert!(
            contents.has_scripts,
            "scripts/**/*.nut means the server can run this addon"
        );
        assert!(vpk_has_scripts(&script_vpk));
        assert!(!vpk_server_compatible(&script_vpk));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn vpk_directory_size_cap_is_enforced() {
        assert!(vpk_directory_size_ok(12));
        assert!(vpk_directory_size_ok(1024 * 1024));
        assert!(!vpk_directory_size_ok(11));
        assert!(
            !vpk_directory_size_ok(512 * 1024 * 1024),
            "a corrupt header must not make the app allocate half a gigabyte"
        );
        assert!(!vpk_directory_size_ok(usize::MAX));
    }

    #[test]
    fn huge_vpk_directory_header_is_rejected_without_allocating() {
        let dir = std::env::temp_dir().join(format!("serverbox_vpk_huge_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let vpk = dir.join("huge.vpk");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0x55aa1234u32.to_le_bytes());
        bytes.extend_from_slice(&2u32.to_le_bytes());
        // 512 MB directory with no data behind it: must not be allocated.
        bytes.extend_from_slice(&(512u32 * 1024 * 1024).to_le_bytes());
        bytes.extend_from_slice(&[0u8; 16]);
        std::fs::write(&vpk, &bytes).unwrap();
        assert_eq!(vpk_contents(&vpk), VpkContents::default());
        assert!(!vpk_has_scripts(&vpk));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn vpk_with_thousands_of_entries_is_parsed_completely() {
        let dir = std::env::temp_dir().join(format!("serverbox_vpk_many_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let vpk = dir.join("many.vpk");
        let mut directory = Vec::new();
        directory.extend_from_slice(b"bsp\0maps\0");
        for index in 0..5000 {
            directory.extend_from_slice(format!("map_{index:04}\0").as_bytes());
            directory.extend_from_slice(&entry());
        }
        std::fs::write(&vpk, vpk_file(1, &directory)).unwrap();
        let contents = vpk_contents(&vpk);
        assert_eq!(contents.maps.len(), 5000);
        assert!(contents.maps.contains(&"map_4999".to_string()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn vpk_maps_after_the_first_share_the_group() {
        // Real campaign VPKs write `bsp\0maps\0` once, then all map names with
        // their 18-byte entries. The old string scan found only the first map,
        // so a campaign offered a single chapter and could not start.
        let dir = std::env::temp_dir().join(format!("serverbox_vpk_group_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let vpk = dir.join("beyond_the_exosphere.vpk");
        let mut directory = Vec::new();
        directory.extend_from_slice(b"bsp\0maps\0");
        for name in [
            "bte5_escape",
            "bte4_outskirts",
            "bte3_under",
            "bte2_aviation",
            "bte1_housing",
        ] {
            directory.extend_from_slice(name.as_bytes());
            directory.push(0);
            directory.extend_from_slice(&entry());
        }
        std::fs::write(&vpk, vpk_file(1, &directory)).unwrap();
        let maps = maps_in_vpk(&vpk);
        assert_eq!(maps.len(), 5, "every map in the shared group must be found");
        assert!(maps.contains(&"bte1_housing".to_string()));
        assert!(maps.contains(&"bte5_escape".to_string()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn coop_keeps_all_campaigns() {
        assert_eq!(
            campaigns_for_mode(campaigns(), "coop").len(),
            campaigns().len()
        );
    }
}
