// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

pub const DEFAULT_IMAGE: &str = "left4devops/l4d2:latest";
pub const LABEL_MANAGED: &str = "serverbox.managed";
pub const LABEL_PROFILE: &str = "serverbox.profile";

/// Left 4 Dead 2 clients bind UDP 27015 for their own listen socket even when
/// they only want to join a server. Publishing the dedicated server on 27015
/// on the same PC therefore lets the client steal the server's IPv4 traffic.
/// The utility never uses this port for the dedicated server; new profiles use
/// 27016 and old profiles are migrated automatically.
pub const L4D2_CLIENT_PORT: u16 = 27015;
pub const SAME_PC_SAFE_PORT: u16 = 27016;

/// Visible UI hint for the port editor. Keep it explicit: 27015 belongs to the
/// game client on the same PC.
pub const PORT_HINT: &str = "Use a port other than 27015: the L4D2 client reserves 27015 on this PC, so the server must use another port. 27016 is recommended.";

/// Ports that must never be used by the game server on a machine that can run
/// the L4D2 client.
pub fn is_reserved_game_port(port: u16) -> bool {
    port == 0 || port == L4D2_CLIENT_PORT || port == crate::rcon::NETCON_PORT
}

/// Return the first safe game port at or after `start`.
pub fn next_safe_game_port(start: u16) -> u16 {
    let mut port = start.max(SAME_PC_SAFE_PORT);
    while port < u16::MAX && is_reserved_game_port(port) {
        port += 1;
    }
    port
}

/// Validate a game port before it is published or written to the profile.
pub fn validate_game_port(port: u16) -> Result<()> {
    if port == 0 {
        return Err(Error::InvalidInput(
            "port must be between 1 and 65535".into(),
        ));
    }
    if port == L4D2_CLIENT_PORT {
        return Err(Error::InvalidInput(format!(
            "port {L4D2_CLIENT_PORT} is used by the L4D2 client on this PC; use {SAME_PC_SAFE_PORT} or another free port"
        )));
    }
    if port == crate::rcon::NETCON_PORT {
        return Err(Error::InvalidInput(format!(
            "port {} is reserved for the local netcon console",
            crate::rcon::NETCON_PORT
        )));
    }
    Ok(())
}

/// The old default was the client's port. Migrate it once so an upgrade does
/// not leave existing users with a server the L4D2 client can intercept.
fn normalize_profile_port(profile: &mut ServerProfile) -> bool {
    if is_reserved_game_port(profile.port) {
        profile.port = next_safe_game_port(profile.port.saturating_add(1));
        true
    } else {
        false
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub image: String,
    pub local_game_path: Option<PathBuf>,
    pub poll_interval_ms: u64,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            image: DEFAULT_IMAGE.to_string(),
            local_game_path: None,
            poll_interval_ms: 2000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerProfile {
    pub id: String,
    pub container_name: String,
    pub hostname: String,
    pub port: u16,
    pub map: String,
    pub game_mode: String,
    pub difficulty: String,
    pub max_players: u8,
    pub tickrate: u8,
    /// Docker memory limit in MB. srcds is a 32-bit process: 4096 MB is its practical ceiling.
    pub memory_mb: u32,
    /// Docker CPU limit in cores. srcds mainly uses one thread.
    pub cpu_cores: u32,
    /// Manual Docker cpuset (comma separated logical CPU ids). Empty = auto:
    /// the last performance cores.
    pub cpu_set: String,
    /// Docker writable-layer size in GB.
    pub disk_gb: u32,
    pub rcon_password: String,
    /// Steam group ID the server is linked to (0 = none).
    pub steam_group: String,
    /// Show the message of the day when a player connects (`motd_enabled`).
    pub motd_enabled: bool,
    /// Optional Steam Game Server Login Token (`sv_setsteamaccount`).
    pub gslt: String,
    pub extra_args: String,
    /// playit.gg agent key. Empty until the user connects this server to
    /// playit.gg; only the key is stored, never an account password.
    pub playit_secret: String,
    /// Start the internet tunnel together with the server.
    pub playit_enabled: bool,
}

impl Default for ServerProfile {
    fn default() -> Self {
        Self {
            id: "default".to_string(),
            container_name: "l4d2-serverbox".to_string(),
            hostname: "L4D2 ServerBox".to_string(),
            port: SAME_PC_SAFE_PORT,
            map: "c1m1_hotel".to_string(),
            game_mode: "coop".to_string(),
            difficulty: "normal".to_string(),
            max_players: 8,
            tickrate: 30,
            memory_mb: 4608,
            cpu_cores: 2,
            cpu_set: String::new(),
            disk_gb: 30,
            rcon_password: String::new(),
            steam_group: String::new(),
            motd_enabled: true,
            gslt: String::new(),
            extra_args: String::new(),
            playit_secret: String::new(),
            playit_enabled: false,
        }
    }
}

const DATA_LOCATION_FILE: &str = "location.toml";
const DEFAULT_DATA_DIR: &str = "data";

#[derive(Debug, Serialize, Deserialize)]
struct DataLocation {
    root: PathBuf,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DataRelocationProgress {
    pub files_done: usize,
    pub files_total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
}

impl DataRelocationProgress {
    pub fn percent(&self) -> u8 {
        if let Some(percent) = self
            .bytes_done
            .min(self.bytes_total)
            .saturating_mul(100)
            .checked_div(self.bytes_total)
        {
            percent.min(100) as u8
        } else if let Some(percent) = self
            .files_done
            .min(self.files_total)
            .saturating_mul(100)
            .checked_div(self.files_total)
        {
            percent.min(100) as u8
        } else {
            100
        }
    }
}

/// One-line status text for the GUI status bar and CLI progress output.
pub fn format_data_relocation_progress(progress: &DataRelocationProgress) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    format!(
        "Moving data folder: {}% ({}/{} files, {:.1}/{:.1} MB)",
        progress.percent(),
        progress.files_done,
        progress.files_total,
        progress.bytes_done as f64 / MIB,
        progress.bytes_total as f64 / MIB
    )
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub root: PathBuf,
}

impl AppPaths {
    /// Root used for the location pointer and for the legacy default data
    /// folder. Portable mode keeps it next to the executable; installed builds
    /// keep it in the user data directory.
    pub fn base_root(exe_dir: &Path, user_data_base: &Path) -> PathBuf {
        if exe_dir.join("portable").exists() {
            exe_dir.to_path_buf()
        } else {
            user_data_base.join("L4D2ServerBox")
        }
    }

    pub fn default_base_root() -> Result<PathBuf> {
        let exe_dir = std::env::current_exe()?
            .parent()
            .ok_or_else(|| Error::Config("cannot locate executable folder".into()))?
            .to_path_buf();
        let user_data_base = dirs::data_dir()
            .ok_or_else(|| Error::Config("cannot locate user data directory".into()))?;
        Ok(Self::base_root(&exe_dir, &user_data_base))
    }

    /// Resolve the active data folder from the small pointer file kept in the
    /// stable base folder. Without a pointer the legacy `<base>/data` folder is
    /// used, so existing installs keep their profiles and addons.
    pub fn resolve_root(base_root: &Path) -> PathBuf {
        let pointer = base_root.join(DATA_LOCATION_FILE);
        if let Ok(text) = fs::read_to_string(&pointer)
            && let Ok(location) = toml::from_str::<DataLocation>(&text)
            && location.root.is_absolute()
        {
            return location.root;
        }
        base_root.join(DEFAULT_DATA_DIR)
    }

    /// Portable mode: a file named `portable` next to the executable keeps the
    /// base folder in the executable directory. Otherwise the base folder is
    /// in the user data directory. A saved `location.toml` can point the data
    /// folder (profiles, servers, addons, logs) to another disk.
    pub fn discover() -> Result<Self> {
        let base_root = Self::default_base_root()?;
        let root = Self::resolve_root(&base_root);

        let paths = Self { root };
        paths.ensure_dirs()?;
        Ok(paths)
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [
            self.data_dir(),
            self.profiles_dir(),
            self.servers_dir(),
            self.logs_dir(),
            self.runtime_dir(),
        ] {
            fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    pub fn data_dir(&self) -> PathBuf {
        self.root.clone()
    }

    /// Move all app data to another folder and remember it in the stable base
    /// folder. Refuses non-empty destinations so unrelated files cannot be
    /// mixed with profiles/addons.
    pub fn relocate_data_root(&self, new_root: &Path) -> Result<Self> {
        self.relocate_data_root_with_progress(new_root, |_| {})
    }

    pub fn relocate_data_root_with_progress<F>(&self, new_root: &Path, progress: F) -> Result<Self>
    where
        F: FnMut(DataRelocationProgress),
    {
        let base_root = Self::default_base_root()?;
        self.relocate_data_root_with_base_and_progress(new_root, &base_root, progress)
    }

    pub fn relocate_data_root_with_base(&self, new_root: &Path, base_root: &Path) -> Result<Self> {
        self.relocate_data_root_with_base_and_progress(new_root, base_root, |_| {})
    }

    pub fn relocate_data_root_with_base_and_progress<F>(
        &self,
        new_root: &Path,
        base_root: &Path,
        mut progress: F,
    ) -> Result<Self>
    where
        F: FnMut(DataRelocationProgress),
    {
        let new_root = absolute_path(new_root)?;
        let old_root = self.root.clone();

        if let (Ok(old_canon), Ok(new_canon)) =
            (fs::canonicalize(&old_root), fs::canonicalize(&new_root))
            && old_canon == new_canon
        {
            return Ok(Self { root: new_root });
        }

        let old_abs = absolute_path(&old_root)?;
        if new_root == old_abs {
            return Ok(Self { root: new_root });
        }
        if new_root.starts_with(&old_abs) || old_abs.starts_with(&new_root) {
            return Err(Error::InvalidInput(
                "choose a folder outside the current data folder".into(),
            ));
        }

        if new_root.exists() {
            if !new_root.is_dir() {
                return Err(Error::InvalidInput(format!(
                    "not a folder: {}",
                    new_root.display()
                )));
            }
            if new_root.read_dir()?.next().is_some() {
                return Err(Error::InvalidInput(format!(
                    "the selected folder is not empty: {}",
                    new_root.display()
                )));
            }
        }

        let had_data = old_root.is_dir();
        if let Some(parent) = new_root.parent() {
            fs::create_dir_all(parent)?;
        }

        if had_data {
            // Same-volume move is instant and leaves no half-copied tree.
            let mut moved = false;
            if new_root.exists() {
                fs::remove_dir(&new_root)?;
            }
            if fs::rename(&old_root, &new_root).is_ok() {
                moved = true;
            }
            if !moved {
                let totals = measure_data_tree(&old_root)?;
                progress(DataRelocationProgress {
                    files_done: 0,
                    files_total: totals.0,
                    bytes_done: 0,
                    bytes_total: totals.1,
                });
                fs::create_dir_all(&new_root)?;
                let mut done = (0usize, 0u64);
                if let Err(error) = copy_data_tree_with_progress(
                    &old_root,
                    &new_root,
                    totals,
                    &mut done,
                    &mut progress,
                ) {
                    let _ = fs::remove_dir_all(&new_root);
                    return Err(error);
                }
                if let Err(error) = fs::remove_dir_all(&old_root) {
                    let _ = fs::remove_dir_all(&new_root);
                    return Err(error.into());
                }
            }
        } else {
            fs::create_dir_all(&new_root)?;
        }

        let new_paths = Self { root: new_root };
        new_paths.ensure_dirs()?;

        let default_root = base_root.join(DEFAULT_DATA_DIR);
        let is_default = match (
            fs::canonicalize(&new_paths.root),
            fs::canonicalize(&default_root),
        ) {
            (Ok(a), Ok(b)) => a == b,
            _ => new_paths.root == default_root,
        };
        let pointer = base_root.join(DATA_LOCATION_FILE);
        if is_default {
            match fs::remove_file(&pointer) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        } else {
            fs::create_dir_all(base_root)?;
            let text = toml::to_string_pretty(&DataLocation {
                root: new_paths.root.clone(),
            })
            .map_err(|error| Error::Config(error.to_string()))?;
            fs::write(&pointer, text)?;
        }

        Ok(new_paths)
    }
    pub fn profiles_dir(&self) -> PathBuf {
        self.data_dir().join("profiles")
    }
    pub fn servers_dir(&self) -> PathBuf {
        self.data_dir().join("servers")
    }
    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir().join("logs")
    }
    /// Crash reports saved by the container entrypoint for one profile.
    pub fn crashes_dir(&self, id: &str) -> PathBuf {
        self.logs_dir().join("crashes").join(id)
    }
    pub fn runtime_dir(&self) -> PathBuf {
        self.data_dir().join("runtime")
    }
    pub fn config_file(&self) -> PathBuf {
        self.data_dir().join("app.toml")
    }
    pub fn titles_file(&self) -> PathBuf {
        self.data_dir().join("workshop_titles.toml")
    }

    pub fn server_dir(&self, id: &str) -> PathBuf {
        self.servers_dir().join(id)
    }
    pub fn addons_dir(&self, id: &str) -> PathBuf {
        self.server_dir(id).join("addons")
    }
    pub fn cfg_dir(&self, id: &str) -> PathBuf {
        self.server_dir(id).join("cfg")
    }
    pub fn workshop_dir(&self, id: &str) -> PathBuf {
        self.server_dir(id).join("workshop")
    }
    pub fn backups_dir(&self, id: &str) -> PathBuf {
        self.server_dir(id).join("backups")
    }

    /// Files in the host `cfg/` mount. The container reads the same directory.
    /// Folder for images used by the MOTD of this server profile.
    pub fn motd_images_dir(&self, id: &str) -> PathBuf {
        self.server_dir(id).join("motd_images")
    }

    pub fn cfg_files(&self, id: &str) -> Result<Vec<String>> {
        let dir = self.cfg_dir(id);
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut names = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if !entry.path().is_file() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str() {
                names.push(name.to_string());
            }
        }
        // Keep the list short: expose the managed NPC manager config as
        // "sourcemod/l4d2_npc_manager.cfg" when it exists.
        let npc_cfg = dir.join("sourcemod").join("l4d2_npc_manager.cfg");
        if npc_cfg.is_file() {
            names.push("sourcemod/l4d2_npc_manager.cfg".to_string());
        }
        names.sort();
        Ok(names)
    }

    pub fn load_config(&self) -> Result<AppConfig> {
        let path = self.config_file();
        if !path.exists() {
            return Ok(AppConfig::default());
        }
        let text = fs::read_to_string(path)?;
        toml::from_str(&text).map_err(|e| Error::Config(e.to_string()))
    }

    pub fn save_config(&self, config: &AppConfig) -> Result<()> {
        let text = toml::to_string_pretty(config).map_err(|e| Error::Config(e.to_string()))?;
        fs::write(self.config_file(), text)?;
        Ok(())
    }

    pub fn load_titles(&self) -> HashMap<String, String> {
        let path = self.titles_file();
        if !path.exists() {
            return HashMap::new();
        }
        fs::read_to_string(path)
            .ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save_titles(&self, titles: &HashMap<String, String>) -> Result<()> {
        let text = toml::to_string_pretty(titles).map_err(|e| Error::Config(e.to_string()))?;
        fs::write(self.titles_file(), text)?;
        Ok(())
    }

    pub fn load_profile(&self, id: &str) -> Result<ServerProfile> {
        let path = self.profiles_dir().join(format!("{id}.toml"));
        if !path.exists() {
            return Ok(ServerProfile {
                id: id.to_string(),
                ..ServerProfile::default()
            });
        }
        let text = fs::read_to_string(path)?;
        let mut profile: ServerProfile =
            toml::from_str(&text).map_err(|e| Error::Config(e.to_string()))?;
        if normalize_profile_port(&mut profile) {
            self.save_profile(&profile)?;
        }
        Ok(profile)
    }

    pub fn save_profile(&self, profile: &ServerProfile) -> Result<()> {
        fs::create_dir_all(self.server_dir(&profile.id))?;
        let text = toml::to_string_pretty(profile).map_err(|e| Error::Config(e.to_string()))?;
        fs::write(
            self.profiles_dir().join(format!("{}.toml", profile.id)),
            text,
        )?;
        Ok(())
    }

    /// Remove a profile definition (its data directory is kept on disk).
    pub fn delete_profile(&self, id: &str) -> Result<()> {
        let path = self.profiles_dir().join(format!("{id}.toml"));
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// Create a new profile with a unique id and a free game port.
    pub fn create_profile(&self) -> Result<ServerProfile> {
        let existing = self.profiles()?;
        let max_saved_port = existing
            .iter()
            .filter(|profile| {
                self.profiles_dir()
                    .join(format!("{}.toml", profile.id))
                    .exists()
            })
            .map(|profile| profile.port)
            .max();
        let mut index = existing.len() + 1;
        let mut id = format!("server{index}");
        while self.profiles_dir().join(format!("{id}.toml")).exists() {
            index += 1;
            id = format!("server{index}");
        }
        let port = next_safe_game_port(
            max_saved_port
                .map(|port| port.saturating_add(1))
                .unwrap_or(L4D2_CLIENT_PORT),
        );
        let profile = ServerProfile {
            id: id.clone(),
            container_name: format!("l4d2-serverbox-{id}"),
            hostname: format!("L4D2 ServerBox {index}"),
            port,
            ..ServerProfile::default()
        };
        self.save_profile(&profile)?;
        Ok(profile)
    }

    pub fn profiles(&self) -> Result<Vec<ServerProfile>> {
        let mut result = Vec::new();
        for entry in fs::read_dir(self.profiles_dir())? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|p| p.to_str()) != Some("toml") {
                continue;
            }
            let text = fs::read_to_string(&path)?;
            match toml::from_str::<ServerProfile>(&text) {
                Ok(mut profile) => {
                    if normalize_profile_port(&mut profile)
                        && let Err(err) = self.save_profile(&profile)
                    {
                        tracing::warn!("could not migrate profile {:?}: {}", path, err);
                    }
                    result.push(profile);
                }
                Err(err) => tracing::warn!("skipping invalid profile {:?}: {}", path, err),
            }
        }
        if result.is_empty() {
            result.push(ServerProfile::default());
        }
        Ok(result)
    }
}

fn absolute_path(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        std::path::absolute(path)
            .map_err(|error| Error::Config(format!("cannot resolve {}: {error}", path.display())))
    }
}

fn measure_data_tree(root: &Path) -> Result<(usize, u64)> {
    let mut files = 0usize;
    let mut bytes = 0u64;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            let (nested_files, nested_bytes) = measure_data_tree(&entry.path())?;
            files += nested_files;
            bytes += nested_bytes;
        } else if kind.is_file() {
            files += 1;
            bytes += entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        }
    }
    Ok((files, bytes))
}

fn copy_data_tree_with_progress<F>(
    source: &Path,
    target: &Path,
    totals: (usize, u64),
    done: &mut (usize, u64),
    progress: &mut F,
) -> Result<()>
where
    F: FnMut(DataRelocationProgress),
{
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let src = entry.path();
        let dst = target.join(entry.file_name());
        if kind.is_dir() {
            copy_data_tree_with_progress(&src, &dst, totals, done, progress)?;
        } else if kind.is_file() {
            let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
            crate::addons::copy_file_throttled(&src, &dst)?;
            done.0 += 1;
            done.1 += size;
            progress(DataRelocationProgress {
                files_done: done.0,
                files_total: totals.0,
                bytes_done: done.1,
                bytes_total: totals.1,
            });
        }
    }
    Ok(())
}

fn motd_cvar(enabled: bool) -> &'static str {
    if enabled {
        "motd_enabled 1"
    } else {
        "motd_enabled 0"
    }
}

/// A sensible vanilla `server.cfg` so the Config tab is never empty.
pub fn default_server_cfg(profile: &ServerProfile) -> String {
    let hostname = profile.hostname.replace('"', "\\\"");
    let password = profile.rcon_password.replace('"', "\\\"");
    let cfg = format!(
        "// L4D2 ServerBox — default server.cfg\n\
         hostname \"{hostname}\"\n\
         rcon_password \"{password}\"\n\
         sv_region 255\n\
         sv_lan 0\n\
         sv_allow_lobby_connect_only 0\n\
         sv_consistency 0\n\
         {}\n\
         motdfile \"motd.txt\"\n\
         hostfile \"motd.txt\"\n\
         mp_gamemode \"{}\"\n\
         z_difficulty \"{}\"\n\
         sv_maxplayers {}\n\
         sm_cvar sv_maxplayers {}\n\
         sv_timeout 65\n\
         // Tickrate is a launch option (-tickrate N), not a server.cfg convar.\n",
        motd_cvar(profile.motd_enabled),
        profile.game_mode,
        profile.difficulty,
        profile.max_players,
        profile.max_players
    );
    // sv_steamgroup is applied through RCON after the server is online, not in
    // server.cfg: setting it during startup makes srcds contact Steam
    // matchmaking before loading the map, and it blocks there while Steam is
    // slow or unreachable.
    cfg
}

/// Read known cvars from `server.cfg` and override the matching profile fields.
/// The text file is the source of truth for these settings.
pub fn apply_cfg_to_profile(paths: &AppPaths, profile: &ServerProfile) -> Result<ServerProfile> {
    let path = paths.cfg_dir(&profile.id).join("server.cfg");
    if !path.exists() {
        return Ok(profile.clone());
    }
    let text = read_text(&path)?;
    let mut result = profile.clone();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        match key {
            "hostname" => result.hostname = value.to_string(),
            "rcon_password" => result.rcon_password = value.to_string(),
            "sv_maxplayers" => {
                if let Ok(players) = value.parse() {
                    result.max_players = players;
                }
            }
            "mp_gamemode" => result.game_mode = value.to_string(),
            "z_difficulty" => result.difficulty = value.to_string(),
            "motd_enabled" => result.motd_enabled = value.parse::<u8>().unwrap_or(1) != 0,
            "sv_steamgroup" => result.steam_group = value.to_string(),
            _ => {}
        }
    }
    Ok(result)
}

fn set_cfg_value(text: &str, key: &str, value: Option<&str>) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    lines.retain(|line| {
        let trimmed = line.trim();
        !(trimmed.starts_with(key) && trimmed[key.len()..].starts_with(char::is_whitespace))
    });
    if let Some(value) = value {
        lines.push(format!("{key} {value}"));
    }
    format!("{}\n", lines.join("\n"))
}

/// Write the profile's settings that belong in `server.cfg`.
pub fn sync_cfg_from_profile(paths: &AppPaths, profile: &ServerProfile) -> Result<()> {
    let path = paths.cfg_dir(&profile.id).join("server.cfg");
    let text = if path.exists() {
        read_text(&path)?
    } else {
        default_server_cfg(profile)
    };
    let mut text = text;
    let hostname = format!("\"{}\"", profile.hostname.replace('"', "\\\""));
    let password = format!("\"{}\"", profile.rcon_password.replace('"', "\\\""));
    let mode = format!("\"{}\"", profile.game_mode.replace('"', "\\\""));
    let difficulty = format!("\"{}\"", profile.difficulty.replace('"', "\\\""));
    text = set_cfg_value(&text, "hostname", Some(&hostname));
    text = set_cfg_value(&text, "rcon_password", Some(&password));
    // Files from other servers (or older versions) often enforce consistency,
    // which kicks players who use custom addons.
    text = set_cfg_value(&text, "sv_consistency", Some("0"));
    text = set_cfg_value(
        &text,
        "sv_maxplayers",
        Some(&profile.max_players.to_string()),
    );
    text = set_cfg_value(
        &text,
        "sm_cvar sv_maxplayers",
        Some(&profile.max_players.to_string()),
    );
    text = set_cfg_value(&text, "mp_gamemode", Some(&mode));
    text = set_cfg_value(&text, "z_difficulty", Some(&difficulty));
    text = set_cfg_value(
        &text,
        "motd_enabled",
        Some(if profile.motd_enabled { "1" } else { "0" }),
    );
    text = set_cfg_value(&text, "sv_lan", Some("0"));
    // Never keep sv_steamgroup in server.cfg: during startup it makes srcds
    // talk to Steam before loading the map and it hangs when Steam is slow.
    // The app sets it live through RCON once the server answers.
    text = set_cfg_value(&text, "sv_steamgroup", None);
    write_text(&path, &text)
}

/// Ensure every setting that the GUI exposes exists in `server.cfg`.
/// If the user deleted lines (or the whole file), they are restored with the
/// values from the profile; existing values are never overwritten.
pub fn ensure_managed_cfg_lines(paths: &AppPaths, profile: &ServerProfile) -> Result<()> {
    let dir = paths.cfg_dir(&profile.id);
    fs::create_dir_all(&dir)?;
    let path = dir.join("server.cfg");
    let text = if path.exists() {
        read_text(&path)?
    } else {
        String::new()
    };
    let entries: Vec<(&str, String)> = vec![
        (
            "hostname",
            format!("\"{}\"", profile.hostname.replace('"', "\\\"")),
        ),
        (
            "rcon_password",
            format!("\"{}\"", profile.rcon_password.replace('"', "\\\"")),
        ),
        ("sv_region", "255".to_string()),
        ("sv_lan", "0".to_string()),
        ("sv_allow_lobby_connect_only", "0".to_string()),
        // Clients with custom addons must be able to join: consistency
        // checking kicks them for mismatched files.
        ("sv_consistency", "0".to_string()),
        (
            "motd_enabled",
            if profile.motd_enabled { "1" } else { "0" }.to_string(),
        ),
        ("motdfile", "\"motd.txt\"".to_string()),
        ("hostfile", "\"motd.txt\"".to_string()),
        (
            "mp_gamemode",
            format!("\"{}\"", profile.game_mode.replace('"', "\\\"")),
        ),
        (
            "z_difficulty",
            format!("\"{}\"", profile.difficulty.replace('"', "\\\"")),
        ),
        ("sv_maxplayers", profile.max_players.to_string()),
        ("sv_timeout", "65".to_string()),
        ("sv_allowdownload", "1".to_string()),
        ("sv_allowupload", "1".to_string()),
        ("sv_downloadurl", "\"\"".to_string()),
    ];
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    // Drop any sv_steamgroup line written by older versions; it blocks startup
    // when Steam is slow. The app sets the group live via RCON instead.
    let before = lines.len();
    lines.retain(|line| {
        let trimmed = line.trim_start();
        !(trimmed.starts_with("sv_steamgroup")
            && trimmed["sv_steamgroup".len()..]
                .chars()
                .next()
                .is_some_and(char::is_whitespace))
    });
    let mut changed = lines.len() != before;
    // Force consistency off: with it on, clients using custom addons are
    // kicked for mismatched files. Migrate existing 1 values as well.
    let had_zero = lines.iter().any(|line| line.trim() == "sv_consistency 0");
    lines.retain(|line| {
        let trimmed = line.trim_start();
        !(trimmed.starts_with("sv_consistency")
            && trimmed["sv_consistency".len()..]
                .chars()
                .next()
                .is_some_and(char::is_whitespace))
    });
    if !had_zero {
        changed = true;
    }
    lines.push("sv_consistency 0".to_string());
    for (key, value) in entries {
        let present = lines.iter().any(|line| {
            let trimmed = line.trim_start();
            trimmed.starts_with(key)
                && trimmed[key.len()..]
                    .chars()
                    .next()
                    .is_some_and(char::is_whitespace)
        });
        if !present {
            lines.push(format!("{key} {value}"));
            changed = true;
        }
    }
    if changed || !path.exists() {
        write_text(&path, &format!("{}\n", lines.join("\n")))?;
    }
    Ok(())
}

/// Create `cfg/server.cfg` on first run if it does not exist yet.
pub fn ensure_default_cfg(paths: &AppPaths, profile: &ServerProfile) -> Result<()> {
    let dir = paths.cfg_dir(&profile.id);
    fs::create_dir_all(&dir)?;
    let path = dir.join("server.cfg");
    if !path.exists() {
        write_text(&path, &default_server_cfg(profile))?;
    }
    Ok(())
}

/// Create a default `motd.txt` on first run and make sure an existing one
/// declares UTF-8, otherwise the engine falls back to a legacy codepage and
/// Russian text turns into mojibake.
pub fn ensure_default_motd(paths: &AppPaths, profile: &ServerProfile) -> Result<()> {
    let path = paths.cfg_dir(&profile.id).join("motd.txt");
    let current = if path.exists() {
        Some(read_text(&path)?)
    } else {
        None
    };
    let source = current.clone().unwrap_or_else(|| {
        format!(
            "<h1>{}</h1>\n<p>Welcome to {}!</p>\n",
            profile.hostname, profile.hostname
        )
    });
    let fixed = ensure_motd_charset(&source);
    if current.as_deref() != Some(fixed.as_str()) {
        write_text(&path, &fixed)?;
    }
    Ok(())
}

/// Add a UTF-8 content type to a MOTD document. The L4D2 HTML panel does not
/// assume UTF-8: without this meta tag, Cyrillic is decoded with the legacy
/// system codepage and shows up as mojibake.
pub fn ensure_motd_charset(text: &str) -> String {
    if find_ascii_case_insensitive(text, "charset=").is_some() {
        return text.to_string();
    }
    let meta = "<meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">";
    if let Some(start) = find_ascii_case_insensitive(text, "<head")
        && let Some(end) = text[start..].find('>')
    {
        let insert = start + end + 1;
        return format!("{}\n{meta}\n{}", &text[..insert], &text[insert..]);
    }
    if let Some(start) = find_ascii_case_insensitive(text, "<html")
        && let Some(end) = text[start..].find('>')
    {
        let insert = start + end + 1;
        return format!(
            "{}\n<head>\n{meta}\n</head>\n{}",
            &text[..insert],
            &text[insert..]
        );
    }
    format!("{meta}\n{text}")
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (0..=haystack.len() - needle.len())
        .find(|&index| haystack[index..index + needle.len()].eq_ignore_ascii_case(needle))
}

/// Cvars used by the 100-tick preset. `sm_cvar` variants are written for
/// hidden/cheat-protected cvars; plain variants work where exposed.
const TICK_PRESET_CVARS: &[&str] = &[
    "sv_tickrate",
    "sv_minupdaterate",
    "sv_maxupdaterate",
    "sv_mincmdrate",
    "sv_maxcmdrate",
    "sv_minrate",
    "sv_maxrate",
    "net_splitpacket_maxrate",
    "net_splitrate",
    "net_maxcleartime",
    "fps_max",
    "nb_update_frequency",
    "nb_update_maxslide",
    "nb_update_framelimit",
    "sv_client_min_interp_ratio",
    "sv_client_max_interp_ratio",
    "sv_client_cmdrate_difference",
    "sv_client_predict",
    "sv_maxunlag",
    "sv_clockcorrection_msecs",
    "sv_unlag_fixstuck",
    "sv_forcepreload",
    "tick_door_speed",
    "nb_friction_forward",
    "nb_friction_sideways",
    "z_max_neighbor_range",
    "nb_yaw_rate",
    "nb_uf_onoff",
    "nb_climb_fix",
    "nb_uf_Common",
    "nb_uf_Witch",
    "nb_uf_Smoker",
    "nb_uf_Boomer",
    "nb_uf_Hunter",
    "nb_uf_Spitter",
    "nb_uf_Jockey",
    "nb_uf_Charger",
    "nb_uf_Tank",
    "nb_uf_sb",
    "z_resolve_collision",
    "z_resolve_zombie_climb_up_ledge",
    "z_resolve_zombie_collision",
    "z_resolve_zombie_collision_multiplier",
];

/// Apply a known-good tickrate preset to the profile and server.cfg.
/// 100 tick needs L4DToolZ (unlocks the engine tickrate/rates) and SourceMod
/// for hidden/cheat-protected cvars; the preset writes both plain and
/// `sm_cvar` lines so it works as soon as those are installed.
pub fn set_tickrate_arg(extra_args: &str, tick: u8) -> String {
    let mut parts: Vec<String> = extra_args.split_whitespace().map(str::to_string).collect();
    let mut i = 0;
    while i < parts.len() {
        if parts[i] == "-tickrate" {
            parts.remove(i);
            if i < parts.len() && parts[i].parse::<u16>().is_ok() {
                parts.remove(i);
            }
            continue;
        }
        i += 1;
    }
    if tick == 100 {
        parts.push("-tickrate".to_string());
        parts.push("100".to_string());
    }
    parts.join(" ")
}

pub fn apply_tick_preset(paths: &AppPaths, profile: &mut ServerProfile, tick: u8) -> Result<()> {
    profile.tickrate = tick;
    profile.extra_args = set_tickrate_arg(&profile.extra_args, tick);
    let path = paths.cfg_dir(&profile.id).join("server.cfg");
    let text = if path.exists() {
        read_text(&path)?
    } else {
        default_server_cfg(profile)
    };
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    lines.retain(|line| {
        let trimmed = line.trim_start();
        if trimmed.starts_with("// 100 tick preset")
            || trimmed.starts_with("// Needs TickrateEnabler")
            || trimmed.starts_with("// NextBot smoothing")
            || trimmed.eq_ignore_ascii_case("exec generalfixes.cfg")
        {
            return false;
        }
        let key = trimmed.strip_prefix("sm_cvar ").unwrap_or(trimmed);
        !TICK_PRESET_CVARS.iter().any(|preset| {
            key.starts_with(preset)
                && key[preset.len()..]
                    .chars()
                    .next()
                    .is_some_and(char::is_whitespace)
        })
    });
    let installed = crate::tickrate::is_100tick_installed(paths, &profile.id);
    if tick == 100 {
        let values = [
            ("sv_tickrate", "100"),
            ("sv_minupdaterate", "0"),
            ("sv_maxupdaterate", "100"),
            ("sv_mincmdrate", "0"),
            ("sv_maxcmdrate", "100"),
            ("sv_minrate", "0"),
            ("sv_maxrate", "100000"),
            ("net_splitpacket_maxrate", "100000"),
            ("net_splitrate", "2"),
            ("net_maxcleartime", "0.0001"),
            ("fps_max", "199"),
            ("nb_update_frequency", "0.01"),
            ("nb_update_maxslide", "1"),
            ("nb_update_framelimit", "5"),
            ("sv_client_min_interp_ratio", "-1"),
            ("sv_maxunlag", "1.0"),
            ("sv_clockcorrection_msecs", "60"),
            ("sv_client_cmdrate_difference", "0"),
            ("sv_client_predict", "-1"),
            ("sv_unlag_fixstuck", "1"),
            ("sv_forcepreload", "1"),
            ("nb_friction_forward", "0"),
            ("nb_friction_sideways", "10"),
            ("z_max_neighbor_range", "16"),
            ("nb_yaw_rate", "800"),
        ];
        lines.push(
            "// 100 tick preset (L4DToolZ 2.5.1 + CR master fixes; hidden/cheat cvars need SourceMod sm_cvar)"
                .to_string(),
        );
        for (key, value) in values {
            lines.push(format!("{key} {value}"));
            lines.push(format!("sm_cvar {key} {value}"));
        }
        if installed {
            crate::tickrate::ensure_npc_manager_config(paths, &profile.id)?;
            // The NPC manager's own config only holds the NextBot fixes; the
            // global frequency lives above in server.cfg. The extension cvars
            // and the remaining 100 tick fixes stay here.
            for (key, value) in [
                ("z_resolve_collision", "1"),
                ("z_resolve_zombie_climb_up_ledge", "1"),
                ("z_resolve_zombie_collision", "1"),
                ("z_resolve_zombie_collision_multiplier", "1.0"),
            ] {
                lines.push(format!("sm_cvar {key} {value}"));
            }
            // tick_door_speed is provided by TickrateFixes.smx (SourceMod plugin).
            lines.push("sm_cvar tick_door_speed 1.3".to_string());
            lines.push("exec generalfixes.cfg".to_string());
        }
    } else if installed {
        // Components stay installed, but the 100 tick smoothing must not run
        // while the profile is on the 30 tick preset.
        let _ = crate::tickrate::disable_npc_manager_config(paths, &profile.id);
    }
    write_text(&path, &format!("{}\n", lines.join("\n")))
}

/// Apply the tick preset only when the profile has no matching block yet.
///
/// Startup and Config-tab refreshes call this instead of `apply_tick_preset`:
/// once the 100 tick block exists, user edits inside it (for example a custom
/// `fps_max` or `sv_maxrate`) must survive. Missing component helper lines are
/// appended without rewriting existing cvars.
pub fn ensure_tick_preset(paths: &AppPaths, profile: &mut ServerProfile, tick: u8) -> Result<()> {
    profile.tickrate = tick;
    profile.extra_args = set_tickrate_arg(&profile.extra_args, tick);
    let path = paths.cfg_dir(&profile.id).join("server.cfg");
    let text = if path.exists() {
        read_text(&path)?
    } else {
        default_server_cfg(profile)
    };
    let has_marker = text
        .lines()
        .any(|line| line.trim_start().starts_with("// 100 tick preset"));
    if tick == 100 {
        if !has_marker {
            return apply_tick_preset(paths, profile, 100);
        }
        let installed = crate::tickrate::is_100tick_installed(paths, &profile.id);
        if !installed {
            return Ok(());
        }
        crate::tickrate::ensure_npc_manager_config(paths, &profile.id)?;
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        let mut changed = false;
        let mut push_if_missing = |line: String| {
            if !lines
                .iter()
                .any(|existing| existing.trim().eq_ignore_ascii_case(line.trim()))
            {
                lines.push(line);
                changed = true;
            }
        };
        for (key, value) in [
            ("z_resolve_collision", "1"),
            ("z_resolve_zombie_climb_up_ledge", "1"),
            ("z_resolve_zombie_collision", "1"),
            ("z_resolve_zombie_collision_multiplier", "1.0"),
            ("tick_door_speed", "1.3"),
        ] {
            push_if_missing(format!("sm_cvar {key} {value}"));
        }
        push_if_missing("exec generalfixes.cfg".to_string());
        if changed {
            write_text(&path, &format!("{}\n", lines.join("\n")))?;
        }
        Ok(())
    } else if has_marker {
        // Switching to 30 tick removes the generated 100 tick block.
        apply_tick_preset(paths, profile, tick)
    } else {
        if crate::tickrate::is_100tick_installed(paths, &profile.id) {
            let _ = crate::tickrate::disable_npc_manager_config(paths, &profile.id);
        }
        Ok(())
    }
}

/// Copy an image into the server's MOTD image folder under a safe file name.
/// Returns the stored file name.
pub fn add_motd_image(paths: &AppPaths, id: &str, source: &Path) -> Result<String> {
    if !source.is_file() {
        return Err(Error::InvalidInput("not an image file".into()));
    }
    let is_image = source
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif"
            )
        });
    if !is_image {
        return Err(Error::InvalidInput(
            "unsupported image format (use PNG, JPG or GIF)".into(),
        ));
    }
    let dir = paths.motd_images_dir(id);
    fs::create_dir_all(&dir)?;
    let original = source
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or("image")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    let extension = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("png")
        .to_ascii_lowercase();
    let mut name = format!("{original}.{extension}");
    let mut index = 1;
    while dir.join(&name).exists() {
        name = format!("{original}_{index}.{extension}");
        index += 1;
    }
    fs::copy(source, dir.join(&name))?;
    Ok(name)
}

pub fn motd_images(paths: &AppPaths, id: &str) -> Result<Vec<String>> {
    let dir = paths.motd_images_dir(id);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if !path.is_file() {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            names.push(name.to_string());
        }
    }
    names.sort();
    Ok(names)
}

pub fn delete_motd_image(paths: &AppPaths, id: &str, name: &str) -> Result<()> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(Error::InvalidInput("invalid image name".into()));
    }
    let path = paths.motd_images_dir(id).join(name);
    if path.exists() {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Keep `rcon_password` in an existing `server.cfg` in sync with the profile.
pub fn sync_cfg_rcon(paths: &AppPaths, id: &str, password: &str) -> Result<()> {
    let path = paths.cfg_dir(id).join("server.cfg");
    if !path.exists() {
        return Ok(());
    }
    let text = read_text(&path)?;
    let escaped = password.replace('"', "\\\"");
    let mut lines: Vec<String> = text.lines().map(|line| line.to_string()).collect();
    let mut found = false;
    for line in lines.iter_mut() {
        if line.trim_start().starts_with("rcon_password") {
            *line = format!("rcon_password \"{escaped}\"");
            found = true;
            break;
        }
    }
    if !found {
        lines.push(format!("rcon_password \"{escaped}\""));
    }
    write_text(&path, &format!("{}\n", lines.join("\n")))
}

/// Read a config file as UTF-8, tolerating a UTF-8 BOM from Windows editors.
pub fn read_text(path: &Path) -> Result<String> {
    let bytes = fs::read(path)?;
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    String::from_utf8(bytes.to_vec()).map_err(|e| Error::Config(format!("{path:?}: {e}")))
}

/// Write a config file with LF endings and without a BOM. A leading blank line
/// makes the Source engine's `exec` abort the file, so leading newlines are
/// stripped.
pub fn write_text(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let text = text.replace("\r\n", "\n");
    let text = text.trim_start_matches('\n');
    fs::write(path, text)?;
    Ok(())
}

/// Normalize a Windows path for Docker bind mounts (`C:/dir:/addons`).
pub fn docker_host_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("serverbox-config-{name}-{stamp}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn default_cfg_contains_expected_convars() {
        let cfg = default_server_cfg(&ServerProfile::default());
        assert!(cfg.contains("hostname \"L4D2 ServerBox\""));
        assert!(cfg.contains("rcon_password"));
        assert!(cfg.contains("sv_allow_lobby_connect_only 0"));
        assert!(cfg.contains("z_difficulty \"normal\""));
        assert!(cfg.contains("sv_maxplayers 8"));
        assert!(!cfg.contains('\r'));
    }

    #[test]
    fn read_text_strips_bom_and_write_text_uses_lf() {
        let dir = temp_dir("text");
        let path = dir.join("test.cfg");
        fs::write(&path, [0xEF, 0xBB, 0xBF, b'a', b'\r', b'\n', b'b']).unwrap();
        assert_eq!(read_text(&path).unwrap(), "a\r\nb");
        write_text(&path, "a\r\nb").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"a\nb");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn write_text_trims_leading_blank_lines() {
        let dir = temp_dir("leading_blank");
        let path = dir.join("server.cfg");
        write_text(&path, "\n\nsv_lan 0\nexec generalfixes.cfg\n").unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "sv_lan 0\nexec generalfixes.cfg\n"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn default_cfg_never_sets_steam_group_at_startup() {
        let profile = ServerProfile {
            steam_group: "103582791429521412".to_string(),
            motd_enabled: false,
            ..ServerProfile::default()
        };
        let cfg = default_server_cfg(&profile);
        assert!(
            !cfg.contains("sv_steamgroup"),
            "sv_steamgroup in server.cfg blocks startup while Steam is slow; it is set live via RCON"
        );
        assert!(cfg.contains("motd_enabled 0"));

        let plain = default_server_cfg(&ServerProfile::default());
        assert!(plain.contains("motd_enabled 1"));
        assert!(!plain.contains("sv_steamgroup"));
    }

    #[test]
    fn server_cfg_stays_online_for_internet_players() {
        let dir = temp_dir("online_sv_lan");
        let paths = AppPaths { root: dir.clone() };
        let profile = ServerProfile::default();
        ensure_default_cfg(&paths, &profile).unwrap();
        sync_cfg_from_profile(&paths, &profile).unwrap();
        let text = read_text(&paths.cfg_dir(&profile.id).join("server.cfg")).unwrap();
        assert!(
            text.contains("sv_lan 0"),
            "sv_lan 1 would block players outside the local network"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cfg_sync_round_trip() {
        let dir = temp_dir("cfg_sync");
        let paths = AppPaths { root: dir.clone() };
        let profile = ServerProfile {
            max_players: 5,
            steam_group: "103582791429521412".to_string(),
            ..ServerProfile::default()
        };
        ensure_default_cfg(&paths, &profile).unwrap();
        sync_cfg_from_profile(&paths, &profile).unwrap();
        let text = read_text(&paths.cfg_dir(&profile.id).join("server.cfg")).unwrap();
        assert!(text.contains("sv_maxplayers 5"));
        assert!(
            !text.contains("sv_steamgroup"),
            "the group must be applied live, not written to server.cfg"
        );

        let mut edited = profile.clone();
        edited.max_players = 10;
        let loaded = apply_cfg_to_profile(&paths, &edited).unwrap();
        assert_eq!(loaded.max_players, 5, "cfg file is the source of truth");
        assert_eq!(
            loaded.steam_group, profile.steam_group,
            "a missing line keeps the profile value"
        );
        assert!(loaded.motd_enabled);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn consistency_is_disabled_by_default_and_migrated() {
        let dir = temp_dir("consistency");
        let paths = AppPaths { root: dir.clone() };
        let profile = ServerProfile::default();
        let cfg = default_server_cfg(&profile);
        assert!(cfg.contains("sv_consistency 0"));
        assert!(!cfg.contains("sv_consistency 1"));

        ensure_default_cfg(&paths, &profile).unwrap();
        let path = paths.cfg_dir(&profile.id).join("server.cfg");
        let text = read_text(&path).unwrap();
        write_text(&path, &text.replace("sv_consistency 0", "sv_consistency 1")).unwrap();
        ensure_managed_cfg_lines(&paths, &profile).unwrap();
        let text = read_text(&path).unwrap();
        assert!(
            text.contains("sv_consistency 0"),
            "an existing consistency=1 line must be migrated"
        );
        assert!(!text.contains("sv_consistency 1"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sync_removes_a_steam_group_line_left_by_older_versions() {
        let dir = temp_dir("cfg_group_cleanup");
        let paths = AppPaths { root: dir.clone() };
        let profile = ServerProfile {
            steam_group: "103582791429521412".to_string(),
            ..ServerProfile::default()
        };
        ensure_default_cfg(&paths, &profile).unwrap();
        let path = paths.cfg_dir(&profile.id).join("server.cfg");
        let mut text = read_text(&path).unwrap();
        text.push_str("\nsv_steamgroup 103582791429521412\n");
        write_text(&path, &text).unwrap();

        ensure_managed_cfg_lines(&paths, &profile).unwrap();
        sync_cfg_from_profile(&paths, &profile).unwrap();
        let text = read_text(&path).unwrap();
        assert!(
            !text.contains("sv_steamgroup"),
            "stale group lines must be removed so startup cannot block on Steam"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cfg_files_include_the_sourcemod_npc_config() {
        let dir = temp_dir("cfg_nested");
        let paths = AppPaths { root: dir.clone() };
        let profile = ServerProfile::default();
        ensure_default_cfg(&paths, &profile).unwrap();
        let sm = paths.cfg_dir(&profile.id).join("sourcemod");
        fs::create_dir_all(&sm).unwrap();
        fs::write(sm.join("l4d2_npc_manager.cfg"), "").unwrap();

        let files = paths.cfg_files(&profile.id).unwrap();
        assert!(files.contains(&"server.cfg".to_string()));
        assert!(
            files.contains(&"sourcemod/l4d2_npc_manager.cfg".to_string()),
            "the NPC manager config must be editable in the Config tab"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tick_preset_writes_and_removes_cvars() {
        let dir = temp_dir("tick_preset");
        let paths = AppPaths { root: dir.clone() };
        let mut profile = ServerProfile::default();
        ensure_default_cfg(&paths, &profile).unwrap();
        apply_tick_preset(&paths, &mut profile, 100).unwrap();
        assert_eq!(profile.tickrate, 100);
        let text = read_text(&paths.cfg_dir(&profile.id).join("server.cfg")).unwrap();
        assert!(text.contains("sm_cvar fps_max 199"));
        assert!(text.contains("sv_maxcmdrate 100"));

        apply_tick_preset(&paths, &mut profile, 30).unwrap();
        assert_eq!(profile.tickrate, 30);
        let text = read_text(&paths.cfg_dir(&profile.id).join("server.cfg")).unwrap();
        assert!(!text.contains("fps_max 199"));
        assert!(!text.contains("sv_maxcmdrate 100"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tick_preset_preserves_custom_cvars_and_avoids_duplicates() {
        let dir = temp_dir("tick_custom");
        let paths = AppPaths { root: dir.clone() };
        let mut profile = ServerProfile::default();
        ensure_default_cfg(&paths, &profile).unwrap();
        let path = paths.cfg_dir(&profile.id).join("server.cfg");
        let mut text = read_text(&path).unwrap();
        text.push_str("\ntf_custom_cvar 42\n// my own comment\n");
        write_text(&path, &text).unwrap();

        apply_tick_preset(&paths, &mut profile, 100).unwrap();
        apply_tick_preset(&paths, &mut profile, 100).unwrap();

        let text = read_text(&path).unwrap();
        assert!(
            text.contains("tf_custom_cvar 42"),
            "custom cvars must survive"
        );
        assert!(text.contains("// my own comment"));
        let plain = text
            .lines()
            .filter(|line| line.trim() == "sv_maxcmdrate 100")
            .count();
        let via_sm = text
            .lines()
            .filter(|line| line.trim() == "sm_cvar sv_maxcmdrate 100")
            .count();
        assert_eq!(plain, 1, "applying the preset twice must not duplicate it");
        assert_eq!(via_sm, 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tick_preset_restores_missing_block_for_100tick_profile() {
        let dir = temp_dir("tick_restore");
        let paths = AppPaths { root: dir.clone() };
        let mut profile = ServerProfile::default();
        ensure_default_cfg(&paths, &profile).unwrap();
        // Simulate a 100-tick profile whose server.cfg lost the tick block.
        profile.tickrate = 100;
        profile.extra_args = set_tickrate_arg(&profile.extra_args, 100);
        write_text(
            &paths.cfg_dir(&profile.id).join("server.cfg"),
            &default_server_cfg(&profile),
        )
        .unwrap();
        let before = read_text(&paths.cfg_dir(&profile.id).join("server.cfg")).unwrap();
        assert!(!before.contains("sm_cvar fps_max 199"));

        apply_tick_preset(&paths, &mut profile, 100).unwrap();
        let after = read_text(&paths.cfg_dir(&profile.id).join("server.cfg")).unwrap();
        assert!(after.contains("// 100 tick preset"));
        assert!(after.contains("sm_cvar fps_max 199"));
        assert_eq!(profile.tickrate, 100);
        assert!(profile.extra_args.contains("-tickrate 100"));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn set_tickrate_arg_replaces_existing_flag() {
        assert_eq!(
            set_tickrate_arg("-foo 1 -tickrate 30 -bar", 100),
            "-foo 1 -bar -tickrate 100"
        );
        assert_eq!(set_tickrate_arg("-tickrate 100 -foo", 30), "-foo");
        assert_eq!(set_tickrate_arg("", 100), "-tickrate 100");
    }

    #[test]
    fn motd_images_upload_list_delete() {
        let dir = temp_dir("motd_images");
        let paths = AppPaths { root: dir.clone() };
        let image = dir.join("source.png");
        fs::write(&image, b"not a real png").unwrap();
        let name = add_motd_image(&paths, "default", &image).unwrap();
        assert_eq!(name, "source.png");
        assert_eq!(motd_images(&paths, "default").unwrap(), vec![name.clone()]);
        delete_motd_image(&paths, "default", &name).unwrap();
        assert!(motd_images(&paths, "default").unwrap().is_empty());
        assert!(delete_motd_image(&paths, "default", "../evil").is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn default_motd_is_created() {
        let dir = temp_dir("motd");
        let paths = AppPaths { root: dir.clone() };
        let profile = ServerProfile::default();
        ensure_default_cfg(&paths, &profile).unwrap();
        ensure_default_motd(&paths, &profile).unwrap();
        let text = read_text(&paths.cfg_dir(&profile.id).join("motd.txt")).unwrap();
        assert!(text.contains("L4D2 ServerBox"));
        assert!(
            text.contains("charset=utf-8"),
            "the MOTD must declare UTF-8 or Russian text is decoded as mojibake"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn motd_charset_is_inserted_into_fragments_and_documents() {
        let fragment = ensure_motd_charset("<h1>Привет</h1>");
        assert!(fragment.contains("charset=utf-8"));
        assert!(fragment.contains("<h1>Привет</h1>"));

        let document = ensure_motd_charset("<html><body>x</body></html>");
        assert!(document.contains("<head>"));
        assert!(document.contains("charset=utf-8"));

        let with_head = ensure_motd_charset("<html><head><title>x</title></head></html>");
        assert!(with_head.contains("charset=utf-8"));
        assert!(with_head.contains("<title>x</title>"));

        let already = "<meta charset=\"utf-8\"><h1>x</h1>";
        assert_eq!(ensure_motd_charset(already), already);

        assert_eq!(
            ensure_motd_charset(&fragment),
            fragment,
            "adding the charset twice must be a no-op"
        );
    }

    #[test]
    fn sync_cfg_rcon_updates_existing_line() {
        let dir = temp_dir("rcon");
        let paths = AppPaths { root: dir.clone() };
        let profile = ServerProfile::default();
        ensure_default_cfg(&paths, &profile).unwrap();
        sync_cfg_rcon(&paths, &profile.id, "new-password").unwrap();
        let text = read_text(&paths.cfg_dir(&profile.id).join("server.cfg")).unwrap();
        assert!(text.contains("rcon_password \"new-password\""));
        assert!(!text.contains("rcon_password \"\""));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tick_preset_uses_l4dtoolz_and_bounded_fps() {
        let dir = temp_dir("tick_l4d");
        let paths = AppPaths { root: dir.clone() };
        let mut profile = ServerProfile::default();
        ensure_default_cfg(&paths, &profile).unwrap();
        apply_tick_preset(&paths, &mut profile, 100).unwrap();
        let text = read_text(&paths.cfg_dir(&profile.id).join("server.cfg")).unwrap();
        assert!(text.contains("sv_tickrate 100"));
        assert!(text.contains("sm_cvar sv_tickrate 100"));
        assert!(text.contains("fps_max 199"));
        assert!(text.contains("sm_cvar sv_maxplayers 8"));
        assert!(!text.contains("TickrateEnabler"));

        apply_tick_preset(&paths, &mut profile, 30).unwrap();
        let text = read_text(&paths.cfg_dir(&profile.id).join("server.cfg")).unwrap();
        assert!(!text.contains("sv_tickrate"));
        assert!(!text.contains("fps_max 199"));
        assert!(!text.contains("sm_cvar sv_maxupdaterate"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ensure_tick_preset_preserves_user_tick_edits() {
        let dir = temp_dir("tick_ensure_edits");
        let paths = AppPaths { root: dir.clone() };
        let mut profile = ServerProfile::default();
        paths.ensure_dirs().unwrap();
        ensure_default_cfg(&paths, &profile).unwrap();
        apply_tick_preset(&paths, &mut profile, 100).unwrap();
        let path = paths.cfg_dir(&profile.id).join("server.cfg");
        let text = read_text(&path).unwrap();
        let edited = text
            .replace("fps_max 199", "fps_max 150")
            .replace("sv_maxrate 100000", "sv_maxrate 50000");
        write_text(&path, &edited).unwrap();

        ensure_tick_preset(&paths, &mut profile, 100).unwrap();
        let after = read_text(&path).unwrap();
        assert!(
            after.contains("fps_max 150") && after.contains("sm_cvar fps_max 150"),
            "a user-edited tick cvar must survive app startup and config refreshes"
        );
        assert!(after.contains("sv_maxrate 50000"));
        assert!(after.contains("sm_cvar sv_maxrate 50000"));
        assert!(!after.contains("fps_max 199"));
        assert!(!after.contains("sv_maxrate 100000"));

        // Choosing the preset explicitly still writes the defaults.
        apply_tick_preset(&paths, &mut profile, 100).unwrap();
        let reset = read_text(&path).unwrap();
        assert!(reset.contains("fps_max 199"));
        assert!(!reset.contains("fps_max 150"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tick_preset_writes_the_npc_block_only_when_components_are_installed() {
        let dir = temp_dir("tick_npc");
        let paths = AppPaths { root: dir.clone() };
        let mut profile = ServerProfile::default();
        ensure_default_cfg(&paths, &profile).unwrap();
        let addons = paths.addons_dir(&profile.id);
        let cfg = paths.cfg_dir(&profile.id);
        fs::create_dir_all(addons.join("sourcemod/bin")).unwrap();
        fs::create_dir_all(addons.join("sourcemod/plugins")).unwrap();
        fs::create_dir_all(addons.join("sourcemod/gamedata")).unwrap();
        fs::create_dir_all(addons.join("sourcemod/extensions")).unwrap();
        fs::write(addons.join("metamod.vdf"), "").unwrap();
        fs::write(addons.join("l4dtoolz.vdf"), "").unwrap();
        fs::write(addons.join("l4dtoolz.so"), "").unwrap();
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

        apply_tick_preset(&paths, &mut profile, 100).unwrap();
        apply_tick_preset(&paths, &mut profile, 100).unwrap();
        let text = read_text(&paths.cfg_dir(&profile.id).join("server.cfg")).unwrap();
        assert!(
            !text.contains("nb_uf_Common"),
            "per-class rates must not be written to server.cfg"
        );
        assert!(
            text.contains("sm_cvar nb_update_frequency 0.01"),
            "the global NextBot frequency lives in server.cfg"
        );
        assert!(text.contains("sm_cvar z_resolve_collision 1"));
        assert!(text.contains("exec generalfixes.cfg"));
        let npc_cfg = read_text(
            &paths
                .cfg_dir(&profile.id)
                .join("sourcemod")
                .join("l4d2_npc_manager.cfg"),
        )
        .unwrap();
        assert!(npc_cfg.contains("nb_uf_onoff \"1\""));
        assert!(npc_cfg.contains("nb_climb_fix \"1\""));
        for class in [
            "Common", "Witch", "Smoker", "Boomer", "Hunter", "Spitter", "Jockey", "Charger",
            "Tank", "sb",
        ] {
            assert!(
                npc_cfg.contains(&format!("nb_uf_{class} \"0.01\"")),
                "{class} must be smoothed at 0.01"
            );
        }
        assert!(
            !npc_cfg.contains("nb_update_frequency"),
            "the frequency belongs to server.cfg"
        );
        assert!(
            !npc_cfg.contains("nb_update_framelimit"),
            "framelimit belongs to server.cfg, not the NPC config"
        );
        let server_cfg = read_text(&paths.cfg_dir(&profile.id).join("server.cfg")).unwrap();
        assert!(
            server_cfg.contains("sm_cvar nb_update_frequency 0.01"),
            "the global NextBot frequency lives in server.cfg"
        );
        assert!(
            server_cfg.contains("sm_cvar nb_update_framelimit 5"),
            "the QoL per-frame budget is 5, not the stock 15"
        );

        apply_tick_preset(&paths, &mut profile, 30).unwrap();
        let text = read_text(&paths.cfg_dir(&profile.id).join("server.cfg")).unwrap();
        assert!(!text.contains("nb_uf_Common"));
        assert!(!text.contains("z_resolve_collision"));
        assert!(!text.contains("exec generalfixes.cfg"));
        let npc_cfg = read_text(
            &paths
                .cfg_dir(&profile.id)
                .join("sourcemod")
                .join("l4d2_npc_manager.cfg"),
        )
        .unwrap();
        assert!(
            npc_cfg.contains("nb_uf_onoff \"0\""),
            "30 tick must disable the 100 tick NPC smoothing"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sync_cfg_keeps_sm_maxplayers_in_sync() {
        let dir = temp_dir("sm_maxplayers");
        let paths = AppPaths { root: dir.clone() };
        let profile = ServerProfile {
            max_players: 4,
            ..ServerProfile::default()
        };
        ensure_default_cfg(&paths, &profile).unwrap();
        sync_cfg_from_profile(&paths, &profile).unwrap();
        let text = read_text(&paths.cfg_dir(&profile.id).join("server.cfg")).unwrap();
        assert!(text.contains("sv_maxplayers 4"));
        assert!(text.contains("sm_cvar sv_maxplayers 4"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn default_profile_avoids_client_and_netcon_ports() {
        let profile = ServerProfile::default();
        assert_eq!(profile.port, SAME_PC_SAFE_PORT);
        assert!(!is_reserved_game_port(profile.port));
        assert!(validate_game_port(L4D2_CLIENT_PORT).is_err());
        assert!(validate_game_port(crate::rcon::NETCON_PORT).is_err());
        assert!(validate_game_port(SAME_PC_SAFE_PORT).is_ok());
    }

    #[test]
    fn port_hint_mentions_client_and_safe_port() {
        assert!(PORT_HINT.contains("27015"));
        assert!(PORT_HINT.contains("27016"));
        assert!(PORT_HINT.to_ascii_lowercase().contains("client"));
    }

    #[test]
    fn next_safe_port_skips_reserved_ports() {
        assert_eq!(next_safe_game_port(27014), SAME_PC_SAFE_PORT);
        assert_eq!(next_safe_game_port(L4D2_CLIENT_PORT), SAME_PC_SAFE_PORT);
        assert_eq!(next_safe_game_port(SAME_PC_SAFE_PORT), SAME_PC_SAFE_PORT);
        assert_eq!(
            next_safe_game_port(crate::rcon::NETCON_PORT),
            crate::rcon::NETCON_PORT + 1
        );
    }

    #[test]
    fn load_profile_migrates_client_port() {
        let dir = temp_dir("port_migrate");
        let paths = AppPaths { root: dir.clone() };
        paths.ensure_dirs().unwrap();
        let profile = ServerProfile {
            port: L4D2_CLIENT_PORT,
            ..ServerProfile::default()
        };
        paths.save_profile(&profile).unwrap();
        let loaded = paths.load_profile(&profile.id).unwrap();
        assert_eq!(loaded.port, SAME_PC_SAFE_PORT);
        let text = fs::read_to_string(paths.profiles_dir().join("default.toml")).unwrap();
        assert!(text.contains(&format!("port = {SAME_PC_SAFE_PORT}")));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn create_profile_uses_safe_ports() {
        let dir = temp_dir("create_profile");
        let paths = AppPaths { root: dir.clone() };
        paths.ensure_dirs().unwrap();
        let first = paths.create_profile().unwrap();
        assert_eq!(first.port, SAME_PC_SAFE_PORT);
        let second = paths.create_profile().unwrap();
        assert_ne!(second.port, SAME_PC_SAFE_PORT);
        assert!(!is_reserved_game_port(second.port));
        let third = paths.create_profile().unwrap();
        assert!(!is_reserved_game_port(third.port));
        assert_ne!(third.port, first.port);
        assert_ne!(third.port, second.port);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn data_location_pointer_redirects_to_the_selected_folder() {
        let dir = temp_dir("data_relocate");
        let exe = dir.join("exe");
        let roaming = dir.join("roaming");
        let moved_root = dir.join("moved-data");
        fs::create_dir_all(&exe).unwrap();
        let base = AppPaths::base_root(&exe, &roaming);
        let default_root = AppPaths::resolve_root(&base);
        assert_eq!(default_root, base.join("data"));

        let paths = AppPaths {
            root: default_root.clone(),
        };
        paths.ensure_dirs().unwrap();
        let profile = ServerProfile::default();
        paths.save_profile(&profile).unwrap();
        let marker = paths.addons_dir(&profile.id).join("keep.txt");
        fs::create_dir_all(marker.parent().unwrap()).unwrap();
        fs::write(&marker, "addon data").unwrap();

        let moved = paths
            .relocate_data_root_with_base(&moved_root, &base)
            .unwrap();
        assert_eq!(moved.root, moved_root);
        assert!(!default_root.exists(), "old data folder must be removed");
        assert_eq!(moved.load_profile(&profile.id).unwrap().id, profile.id);
        assert_eq!(
            fs::read_to_string(moved.addons_dir(&profile.id).join("keep.txt")).unwrap(),
            "addon data"
        );
        assert_eq!(
            AppPaths::resolve_root(&base),
            moved_root,
            "the next start must resolve the selected folder"
        );
        assert!(base.join(DATA_LOCATION_FILE).exists());

        let back = moved
            .relocate_data_root_with_base(&default_root, &base)
            .unwrap();
        assert_eq!(back.root, default_root);
        assert!(back.addons_dir(&profile.id).join("keep.txt").exists());
        assert!(!base.join(DATA_LOCATION_FILE).exists());
        assert_eq!(AppPaths::resolve_root(&base), default_root);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn data_relocation_refuses_a_non_empty_destination_and_keeps_data() {
        let dir = temp_dir("data_relocate_non_empty");
        let exe = dir.join("exe");
        let roaming = dir.join("roaming");
        let target = dir.join("existing");
        fs::create_dir_all(&exe).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("unrelated.txt"), "keep").unwrap();
        let base = AppPaths::base_root(&exe, &roaming);
        let paths = AppPaths {
            root: base.join("data"),
        };
        paths.ensure_dirs().unwrap();
        let profile = ServerProfile::default();
        paths.save_profile(&profile).unwrap();

        let error = paths
            .relocate_data_root_with_base(&target, &base)
            .expect_err("a non-empty folder must not be merged with app data");
        assert!(
            error
                .to_string()
                .contains("the selected folder is not empty"),
            "got: {error}"
        );
        assert!(paths.profiles_dir().join("default.toml").exists());
        assert_eq!(
            fs::read_to_string(target.join("unrelated.txt")).unwrap(),
            "keep"
        );
        assert_eq!(AppPaths::resolve_root(&base), base.join("data"));

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn data_move_progress_formats_percentage_files_and_megabytes() {
        let halfway = DataRelocationProgress {
            files_done: 1,
            files_total: 2,
            bytes_done: 512 * 1024,
            bytes_total: 1024 * 1024,
        };
        assert_eq!(halfway.percent(), 50);
        assert_eq!(
            format_data_relocation_progress(&halfway),
            "Moving data folder: 50% (1/2 files, 0.5/1.0 MB)"
        );
        let empty = DataRelocationProgress::default();
        assert_eq!(empty.percent(), 100);
    }

    #[test]
    fn data_copy_preserves_mtime_and_addon_signature_and_reports_progress() {
        let dir = temp_dir("data_copy_progress");
        let source = dir.join("source");
        let target = dir.join("target");
        fs::create_dir_all(source.join("workshop")).unwrap();
        fs::write(source.join("workshop/base.vpk"), vec![7u8; 1024]).unwrap();
        fs::write(
            source.join("addonlist.txt"),
            "\"workshop/base.vpk\" \"1\"\n",
        )
        .unwrap();
        let old = UNIX_EPOCH + Duration::from_secs(1_650_000_000);
        for path in [
            source.join("workshop/base.vpk"),
            source.join("addonlist.txt"),
        ] {
            fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let signature_before = crate::addons::addons_signature(&source).unwrap();
        let totals = measure_data_tree(&source).unwrap();
        assert_eq!(totals, (2, 1024 + 24));

        let mut done = (0usize, 0u64);
        let mut events = Vec::new();
        copy_data_tree_with_progress(&source, &target, totals, &mut done, &mut |progress| {
            events.push(progress)
        })
        .unwrap();

        assert_eq!(done, totals);
        assert_eq!(events.first().copied().unwrap().files_done, 1);
        assert_eq!(events.len(), 2);
        assert_eq!(events.last().unwrap().files_done, totals.0);
        assert_eq!(events.last().unwrap().bytes_done, totals.1);
        assert_eq!(events.last().unwrap().percent(), 100);
        assert_eq!(
            fs::metadata(target.join("workshop/base.vpk"))
                .unwrap()
                .modified()
                .unwrap(),
            old,
            "copied files must keep their timestamps"
        );
        assert_eq!(
            crate::addons::addons_signature(&target).unwrap(),
            signature_before,
            "moving data must not change the addon volume fingerprint"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn portable_mode_anchors_the_pointer_next_to_the_executable() {
        let dir = temp_dir("data_portable");
        let exe = dir.join("exe");
        let roaming = dir.join("roaming");
        fs::create_dir_all(&exe).unwrap();
        fs::write(exe.join("portable"), "").unwrap();
        assert_eq!(AppPaths::base_root(&exe, &roaming), exe);
        fs::remove_dir_all(dir).unwrap();
    }
}
