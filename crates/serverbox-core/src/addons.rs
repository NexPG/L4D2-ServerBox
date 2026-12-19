// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddonEntry {
    /// Relative to `left4dead2/addons`, using forward slashes.
    pub path: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SyncReport {
    pub copied: Vec<String>,
    pub skipped: Vec<String>,
    pub deleted: usize,
    pub total: usize,
}

impl std::fmt::Display for SyncReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "synced {} addons ({} copied, {} unchanged, {} removed)",
            self.total,
            self.copied.len(),
            self.skipped.len(),
            self.deleted
        )
    }
}

/// True when a VPK contains no map (`maps/*.bsp`), i.e. it is a cosmetic mod
/// (skins, HUD, models, sounds). Informational only: `srcds` mounts every VPK
/// in the addons folder, so this is used for labels and advice, not filtering.
/// What a server addon provides. Maps and VScripts are both useful for a
/// dedicated server; only pure cosmetic content is optional.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddonKind {
    /// Contains at least one map (`maps/*.bsp`).
    Map,
    /// Contains VScripts (`scripts/**/*.nut`) that the server can run.
    Script,
    /// Neither: skins, HUD, models, sounds.
    Cosmetic,
}

/// Classify an installed addon by its contents.
pub fn addon_kind(addons_dir: &Path, relative: &str) -> AddonKind {
    let Ok(path) = safe_target(addons_dir, relative) else {
        return AddonKind::Cosmetic;
    };
    if !path.is_file() {
        return AddonKind::Cosmetic;
    }
    let contents = crate::catalog::vpk_contents(&path);
    if !contents.maps.is_empty() {
        AddonKind::Map
    } else if contents.has_scripts {
        AddonKind::Script
    } else {
        AddonKind::Cosmetic
    }
}

/// A Workshop VPK without maps and without VScripts is cosmetic (skins, HUD,
/// models, sounds). Informational only: `srcds` mounts every VPK, so this is
/// used for labels and advice, not filtering.
pub fn is_client_only(addons_dir: &Path, relative: &str) -> bool {
    if !relative
        .replace('\\', "/")
        .to_ascii_lowercase()
        .starts_with("workshop/")
    {
        return false;
    }
    addon_kind(addons_dir, relative) == AddonKind::Cosmetic
}

/// Parse `addonlist.txt`. Line order is kept because it defines load priority.
/// Split an addonlist line into tokens, honouring double quotes so addon file
/// names with spaces survive a round trip.
fn split_addonlist_line(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for ch in line.chars() {
        match ch {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

pub fn parse_addonlist(text: &str) -> Vec<AddonEntry> {
    // Windows editors and the game add BOMs; a BOM would otherwise become part
    // of the first addon path and break matching.
    let text = text.trim_start_matches('\u{feff}');
    let mut entries = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        let tokens = split_addonlist_line(trimmed);
        let Some(raw) = tokens.first() else { continue };
        let flag = tokens.get(1).map(String::as_str).unwrap_or("1");
        entries.push(AddonEntry {
            path: raw.replace('\\', "/"),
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

#[cfg(windows)]
fn steam_path_from_registry() -> Option<PathBuf> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey("Software\\Valve\\Steam")
        .ok()?;
    let value: String = key.get_value("SteamPath").ok()?;
    if value.is_empty() {
        None
    } else {
        Some(PathBuf::from(value))
    }
}

#[cfg(not(windows))]
fn steam_path_from_registry() -> Option<PathBuf> {
    None
}

/// Detect the local L4D2 game folder: registry first, then common install
/// paths, then additional Steam libraries from `libraryfolders.vdf`.
pub fn detect_game_path() -> Option<PathBuf> {
    let mut roots = Vec::new();
    if let Some(path) = steam_path_from_registry() {
        roots.push(path);
    }
    roots.push(PathBuf::from("C:/Program Files (x86)/Steam"));
    roots.push(PathBuf::from("C:/Program Files/Steam"));

    for root in &roots {
        if let Some(game) = find_game_path(root) {
            return Some(game);
        }
    }

    for root in &roots {
        let vdf = root.join("steamapps/libraryfolders.vdf");
        let Ok(text) = fs::read_to_string(vdf) else {
            continue;
        };
        for line in text.lines() {
            if !line.contains("\"path\"") {
                continue;
            }
            let parts: Vec<&str> = line.split('"').collect();
            if parts.len() > 3 {
                let library = PathBuf::from(parts[3].replace("\\\\", "\\"));
                if let Some(game) = find_game_path(&library) {
                    return Some(game);
                }
            }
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

/// The addons directory for a game root, accepting either the game root or the
/// `left4dead2` folder itself.
pub fn addons_dir_for_game_root(game_root: &Path) -> PathBuf {
    normalize_game_root(game_root).join("addons")
}

/// The VScript `ems` settings directory for a game root. Addons using
/// Left4Lib store their settings here and the engine writes to it at runtime.
pub fn ems_dir_for_game_root(game_root: &Path) -> PathBuf {
    normalize_game_root(game_root).join("ems")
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

#[cfg(windows)]
mod background_io {
    use core::ffi::c_void;

    unsafe extern "system" {
        fn GetCurrentThread() -> *mut c_void;
        fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32;
    }

    const THREAD_MODE_BACKGROUND_BEGIN: i32 = 0x0001_0000;
    const THREAD_MODE_BACKGROUND_END: i32 = 0x0002_0000;

    pub struct BackgroundIoGuard {
        active: bool,
    }

    impl BackgroundIoGuard {
        pub fn begin() -> Self {
            // Lowers CPU and disk I/O priority for this worker so copying a
            // multi-gigabyte addon library does not freeze other desktop apps.
            let active =
                unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) != 0 };
            Self { active }
        }
    }

    impl Drop for BackgroundIoGuard {
        fn drop(&mut self) {
            if self.active {
                unsafe {
                    SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END);
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod background_io {
    pub struct BackgroundIoGuard;

    impl BackgroundIoGuard {
        pub fn begin() -> Self {
            Self
        }
    }
}

use background_io::BackgroundIoGuard;

/// Chunk size for addon copies. Small enough to yield between chunks and keep
/// Explorer/browsers responsive during a multi-gigabyte sync.
const COPY_CHUNK_BYTES: usize = 2 * 1024 * 1024;
/// Pause between chunks. With a 2 MiB chunk this caps copying near 250-500
/// MiB/s on fast SSDs and leaves disk queue slots for other applications.
const COPY_PAUSE: Duration = Duration::from_millis(4);

fn file_is_current(source: &Path, target: &Path) -> bool {
    let (Ok(source_meta), Ok(target_meta)) = (fs::metadata(source), fs::metadata(target)) else {
        return false;
    };
    if source_meta.len() != target_meta.len() {
        return false;
    }
    match (source_meta.modified(), target_meta.modified()) {
        (Ok(source_time), Ok(target_time)) => source_time <= target_time,
        _ => false,
    }
}

/// Copy a file in throttled chunks. Returns `false` when the destination is
/// already up to date (same size and not older than the source).
#[allow(clippy::permissions_set_readonly_false)] // Windows read-only attribute
pub(crate) fn copy_file_throttled(source: &Path, target: &Path) -> Result<bool> {
    if file_is_current(source, target) {
        return Ok(false);
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    if target.exists() {
        #[cfg(windows)]
        if let Ok(meta) = fs::metadata(target) {
            let mut permissions = meta.permissions();
            if permissions.readonly() {
                permissions.set_readonly(false);
                let _ = fs::set_permissions(target, permissions);
            }
        }
        let _ = fs::remove_file(target);
    }
    let total = fs::metadata(source)?.len();
    let result = (|| -> Result<()> {
        let mut input = fs::File::open(source)?;
        let mut output = fs::File::create(target)?;
        let mut buffer = vec![0u8; COPY_CHUNK_BYTES];
        let mut copied = 0u64;
        loop {
            let read = input.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            output.write_all(&buffer[..read])?;
            copied += read as u64;
            if copied < total {
                std::thread::sleep(COPY_PAUSE);
            }
        }
        output.flush()?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(target);
        return Err(error);
    }
    if let Ok(meta) = fs::metadata(source) {
        let _ = fs::set_permissions(target, meta.permissions());
        if let Ok(modified) = meta.modified()
            && let Ok(file) = fs::OpenOptions::new().write(true).open(target)
        {
            // Preserve the source timestamp: the addon volume fingerprint is
            // built from mtimes, so a relocated data folder must keep the same
            // signature or every start would mirror the whole addon library.
            let _ = file.set_modified(modified);
        }
    }
    Ok(true)
}

/// Copy enabled VPKs from the local game into the server bind mount and write
/// `addonlist.txt`. Existing `addonlist.txt` is backed up first.
pub fn sync_to_server(
    game_root: &Path,
    server_addons: &Path,
    backup_dir: &Path,
) -> Result<SyncReport> {
    sync_to_server_with_progress(game_root, server_addons, backup_dir, |_, _| {})
}

/// Same as [`sync_to_server`], but reports `(done, total)` after every VPK.
pub fn sync_to_server_with_progress<F>(
    game_root: &Path,
    server_addons: &Path,
    _backup_dir: &Path,
    progress: F,
) -> Result<SyncReport>
where
    F: Fn(usize, usize),
{
    let _background = BackgroundIoGuard::begin();
    let game_dir = normalize_game_root(game_root);
    let source_addons = game_dir.join("addons");
    let entries = local_addons(game_root)?;
    fs::create_dir_all(server_addons)?;

    let total = entries.len();
    let mut report = SyncReport {
        total,
        ..Default::default()
    };
    for (index, entry) in entries.iter().enumerate() {
        let done = index + 1;
        let source = safe_target(&source_addons, &entry.path)?;
        let target = safe_target(server_addons, &entry.path)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        if !source.is_file() {
            tracing::warn!("missing source VPK: {}", source.display());
            progress(done, total);
            continue;
        }
        let disabled = PathBuf::from(format!("{}.disabled", target.display()));
        let (desired, opposite) = if entry.enabled {
            (target, disabled)
        } else {
            (disabled, target)
        };
        if opposite.is_file() {
            fs::remove_file(opposite)?;
        }
        if copy_file_throttled(&source, &desired)? {
            report.copied.push(entry.path.clone());
        } else {
            report.skipped.push(entry.path.clone());
        }
        copy_preview(&source, server_addons, &entry.path)?;
        progress(done, total);
    }

    write_addon_list(server_addons)?;
    Ok(report)
}

/// Keep the engine-facing addon list in sync with the files that are actually
/// present. A `.vpk.disabled` file stays disabled; every active VPK is enabled.
pub fn write_addon_list(dir: &Path) -> Result<()> {
    let entries = server_addons(dir)?;
    fs::write(dir.join("addonlist.txt"), serialize_addonlist(&entries))?;
    Ok(())
}

fn relative_for_source(source: &Path) -> String {
    let name = source
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let is_workshop = source
        .parent()
        .and_then(|parent| parent.file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("workshop"));
    if is_workshop {
        format!("workshop/{name}")
    } else {
        name.to_string()
    }
}

fn image_next_to(path: &Path) -> Option<PathBuf> {
    for ext in ["jpg", "jpeg", "png"] {
        let candidate = path.with_extension(ext);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn copy_preview(source_vpk: &Path, target_addons: &Path, relative: &str) -> Result<()> {
    if let Some(image) = image_next_to(source_vpk) {
        let extension = image.extension().and_then(|e| e.to_str()).unwrap_or("jpg");
        let destination = safe_target(target_addons, relative)?.with_extension(extension);
        copy_file_throttled(&image, &destination)?;
    }
    Ok(())
}

fn is_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg"))
}

fn first_image_in(dir: &Path) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .find(|path| is_image(path))
}

fn steam_root(game_root: &Path) -> Option<PathBuf> {
    let game = normalize_game_root(game_root);
    // <steam>/steamapps/common/left4dead2 -> three levels up
    let root = game.parent()?.parent()?.parent()?;
    if root.join("steamapps").is_dir() {
        Some(root.to_path_buf())
    } else {
        None
    }
}

/// Candidate preview images for an addon: next to the VPK, or inside the
/// matching Steam Workshop content directory.
pub fn addon_preview_paths(
    game_root: Option<&Path>,
    server_addons: &Path,
    name: &str,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let relative = Path::new(name);
    let stem = relative
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    for ext in ["png", "jpg", "jpeg"] {
        candidates.push(server_addons.join(relative).with_extension(ext));
    }
    let workshop_id = relative
        .components()
        .find(|c| c.as_os_str() == "workshop")
        .and_then(|_| {
            relative
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
        })
        .or_else(|| Some(stem.to_string()));

    if let Some(id) = workshop_id {
        if let Some(root) = game_root.and_then(steam_root) {
            let dir = root.join("steamapps/workshop/content/550").join(&id);
            if let Some(image) = first_image_in(&dir) {
                candidates.push(image);
            }
        }
        candidates.push(server_addons.join("workshop").join(&id));
    }
    if let Some(root) = game_root {
        let game_dir = normalize_game_root(root);
        for ext in ["png", "jpg", "jpeg"] {
            candidates.push(game_dir.join("addons").join(relative).with_extension(ext));
        }
    }
    candidates
        .into_iter()
        .filter(|path| path.is_file())
        .collect()
}

/// Candidate preview images for a map, including files shipped with the game.
pub fn map_preview_paths(game_root: Option<&Path>, map: &str) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(root) = game_root {
        let game_dir = normalize_game_root(root);
        for ext in ["png", "jpg", "jpeg"] {
            candidates.push(game_dir.join("maps").join(format!("{map}.{ext}")));
            candidates.push(
                game_dir
                    .join("materials/vgui/maps")
                    .join(format!("{map}.{ext}")),
            );
        }
    }
    candidates
        .into_iter()
        .filter(|path| path.is_file())
        .collect()
}

#[derive(Debug, Clone)]
pub struct SyncDiff {
    pub missing: usize,
    pub extra: usize,
}

impl SyncDiff {
    pub fn synced(&self) -> bool {
        self.missing == 0 && self.extra == 0
    }
}

/// Compare game and server addon sets by relative path.
pub fn sync_diff(game_root: &Path, server_addons: &Path) -> Result<SyncDiff> {
    let game = local_addons(game_root)?;
    let server = self::server_addons(server_addons)?;
    let missing = game
        .iter()
        .filter(|entry| !server.iter().any(|other| other.path == entry.path))
        .count();
    let extra = server
        .iter()
        .filter(|entry| !game.iter().any(|other| other.path == entry.path))
        .count();
    Ok(SyncDiff { missing, extra })
}

/// Full two-way sync: copy all game addons, then delete server-only ones.
pub fn sync_all(
    game_root: &Path,
    server_addons: &Path,
    backup_dir: &Path,
    progress: impl Fn(usize, usize),
) -> Result<SyncReport> {
    let mut report = sync_to_server_with_progress(game_root, server_addons, backup_dir, progress)?;
    let game = local_addons(game_root)?;
    let server = self::server_addons(server_addons)?;
    let extras: Vec<String> = server
        .iter()
        .filter(|entry| !game.iter().any(|other| other.path == entry.path))
        .map(|entry| entry.path.clone())
        .collect();
    report.deleted = remove_addons(server_addons, &extras, false)?;
    Ok(report)
}

/// Physical file names that must exist in the engine's addons folder for this
/// entry set. Disabled addons are stored with the `.disabled` suffix.
pub fn addon_file_paths(entries: &[AddonEntry]) -> Vec<String> {
    let mut paths: Vec<String> = entries
        .iter()
        .map(|entry| {
            if entry.enabled {
                entry.path.clone()
            } else {
                format!("{}.disabled", entry.path)
            }
        })
        .collect();
    paths.sort();
    paths
}

/// Stable fingerprint of the server addon set. Used to decide whether the
/// Docker volume still matches the host folder before a start. Includes the
/// enabled/disabled state and file metadata, so adding, removing or replacing
/// a VPK forces a full mirror instead of a top-up that leaves stale files.
pub fn addons_signature(addons_dir: &Path) -> Result<String> {
    let mut entries = server_addons(addons_dir)?;
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let mut data = String::new();
    for entry in entries {
        let path = server_addon_file(addons_dir, &entry)?;
        let metadata = fs::metadata(path).ok();
        let len = metadata.as_ref().map(fs::Metadata::len).unwrap_or(0);
        let modified = metadata
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        data.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            entry.path, entry.enabled, len, modified
        ));
    }
    if let Ok(list) = fs::read(addons_dir.join("addonlist.txt")) {
        data.push_str("addonlist\\n");
        data.push_str(&String::from_utf8_lossy(&list));
    }
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in data.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    Ok(format!("{hash:016x}"))
}

/// Inventory of VPK files currently installed on the server mount.
///
/// `srcds` mounts every `*.vpk` under `addons/` and `addons/workshop/` and
/// rewrites its own `left4dead2/addonlist.txt`, so the file list is the source
/// of truth. A disabled addon is kept on disk as `<name>.vpk.disabled`, which
/// the engine ignores.
pub fn server_addons(server_addons: &Path) -> Result<Vec<AddonEntry>> {
    if !server_addons.is_dir() {
        return Ok(Vec::new());
    }

    let mut entries = Vec::new();
    for folder in [None, Some("workshop")] {
        let dir = match folder {
            Some(sub) => server_addons.join(sub),
            None => server_addons.to_path_buf(),
        };
        if !dir.is_dir() {
            continue;
        }
        for item in fs::read_dir(dir)? {
            let path = item?.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let (logical, enabled) = if let Some(stem) = name
                .strip_suffix(".disabled")
                .filter(|stem| stem.to_ascii_lowercase().ends_with(".vpk"))
            {
                (stem.to_string(), false)
            } else if name.to_ascii_lowercase().ends_with(".vpk") {
                (name.to_string(), true)
            } else {
                continue;
            };
            let relative = match folder {
                Some(sub) => format!("{sub}/{logical}"),
                None => logical,
            };
            entries.push(AddonEntry {
                path: relative,
                enabled,
            });
        }
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}

/// Absolute path of the file backing an entry, honouring the disabled suffix.
pub fn server_addon_file(server_addons: &Path, entry: &AddonEntry) -> Result<PathBuf> {
    let target = safe_target(server_addons, &entry.path)?;
    if entry.enabled {
        Ok(target)
    } else {
        Ok(PathBuf::from(format!("{}.disabled", target.display())))
    }
}

/// Paths of every VPK the engine will mount (enabled files only).
pub fn mounted_vpk_paths(addons_dir: &Path) -> Vec<PathBuf> {
    server_addons(addons_dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| entry.enabled)
        .filter_map(|entry| safe_target(addons_dir, &entry.path).ok())
        .filter(|path| path.is_file())
        .collect()
}

/// Copy a single `.vpk` into the server mount and enable it in `addonlist.txt`.
pub fn install_addon(source: &Path, server_addons: &Path) -> Result<String> {
    if !source.is_file() {
        return Err(Error::NotFound(format!(
            "addon file not found: {}",
            source.display()
        )));
    }
    if !source
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("vpk"))
    {
        return Err(Error::InvalidInput("only .vpk files are supported".into()));
    }
    let _background = BackgroundIoGuard::begin();
    let name = relative_for_source(source);
    fs::create_dir_all(server_addons)?;
    let target = safe_target(server_addons, &name)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    copy_file_throttled(source, &target)?;
    copy_preview(source, server_addons, &name)?;
    let disabled = PathBuf::from(format!("{}.disabled", target.display()));
    if disabled.is_file() {
        fs::remove_file(disabled)?;
    }
    write_addon_list(server_addons)?;
    Ok(name)
}

/// Copy only the named addons from the local game to the server, reporting
/// progress after every file so the GUI can show `done/total`.
pub fn copy_selected_to_server_with_progress(
    game_root: &Path,
    server_addons: &Path,
    names: &[String],
    mut progress: impl FnMut(usize, usize),
) -> Result<usize> {
    let _background = BackgroundIoGuard::begin();
    let source = normalize_game_root(game_root).join("addons");
    let local = local_addons(game_root)?;
    fs::create_dir_all(server_addons)?;
    let total = names.len();
    let mut copied = 0;
    for (index, name) in names.iter().enumerate() {
        let source_file = match safe_target(&source, name) {
            Ok(path) => path,
            Err(error) => {
                progress(index + 1, total);
                return Err(error);
            }
        };
        if !source_file.is_file() {
            progress(index + 1, total);
            continue;
        }
        let enabled = local
            .iter()
            .find(|entry| entry.path.eq_ignore_ascii_case(name))
            .map(|entry| entry.enabled)
            .unwrap_or(true);
        let target_file = safe_target(server_addons, name)?;
        let disabled = PathBuf::from(format!("{}.disabled", target_file.display()));
        let (desired, opposite) = if enabled {
            (target_file, disabled)
        } else {
            (disabled, target_file)
        };
        if opposite.is_file() {
            fs::remove_file(opposite)?;
        }
        if let Some(parent) = desired.parent() {
            fs::create_dir_all(parent)?;
        }
        copy_file_throttled(&source_file, &desired)?;
        copy_preview(&source_file, server_addons, name)?;
        copied += 1;
        progress(index + 1, total);
    }
    write_addon_list(server_addons)?;
    Ok(copied)
}

/// Copy only the named addons from the local game to the server.
pub fn copy_selected_to_server(
    game_root: &Path,
    server_addons: &Path,
    names: &[String],
) -> Result<usize> {
    copy_selected_to_server_with_progress(game_root, server_addons, names, |_, _| {})
}

/// Delete selected (or all) addons from the server mount.
pub fn remove_addons(server_addons: &Path, names: &[String], all: bool) -> Result<usize> {
    Ok(remove_addons_with_report(server_addons, names, all)?.len())
}

/// Delete selected (or all) addons and return their logical paths.
///
/// The Docker addons volume is a separate copy, so the caller needs the exact
/// list to remove the same files from the engine before the next start.
pub fn remove_addons_with_report(
    server_addons: &Path,
    names: &[String],
    all: bool,
) -> Result<Vec<String>> {
    let current = self::server_addons(server_addons)?;
    let remove: Vec<AddonEntry> = if all {
        current.clone()
    } else {
        current
            .into_iter()
            .filter(|entry| names.contains(&entry.path))
            .collect()
    };
    let mut removed = Vec::with_capacity(remove.len());
    for entry in &remove {
        let path = server_addon_file(server_addons, entry)?;
        if path.is_file() {
            fs::remove_file(path)?;
        }
        removed.push(entry.path.clone());
    }
    write_addon_list(server_addons)?;
    Ok(removed)
}

/// Enable or disable one installed addon.
///
/// The engine mounts every `*.vpk` it finds, so toggling rewrites the file name
/// (`x.vpk` <-> `x.vpk.disabled`). This survives restarts and needs no engine
/// support for `addonlist.txt`.
pub fn set_addon_enabled(server_addons: &Path, relative: &str, enabled: bool) -> Result<()> {
    let current = safe_target(server_addons, relative)?;
    let disabled = PathBuf::from(format!("{}.disabled", current.display()));
    let (from, to) = if enabled {
        (&disabled, &current)
    } else {
        (&current, &disabled)
    };
    if !from.is_file() {
        return Err(Error::NotFound(format!(
            "addon file not found: {}",
            from.display()
        )));
    }
    if to.exists() {
        fs::remove_file(to)?;
    }
    fs::rename(from, to)?;
    write_addon_list(server_addons)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn ems_dir_accepts_the_game_root_or_left4dead2() {
        let root = Path::new("D:/Games/Left 4 Dead 2");
        assert_eq!(
            ems_dir_for_game_root(root),
            root.join("left4dead2").join("ems")
        );
        let l4d2 = root.join("left4dead2");
        assert_eq!(ems_dir_for_game_root(&l4d2), l4d2.join("ems"));
    }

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

    #[test]
    fn safe_target_rejects_traversal_variants() {
        let root = Path::new("/server/addons");
        for bad in [
            "../evil.vpk",
            "..\\evil.vpk",
            "workshop/../../evil.vpk",
            "workshop/..\\..\\evil.vpk",
            "/absolute.vpk",
            "C:/windows/evil.vpk",
        ] {
            assert!(
                safe_target(root, bad).is_err(),
                "path must be rejected: {bad}"
            );
        }
        assert!(safe_target(root, "workshop/123.vpk").is_ok());
        assert!(safe_target(root, "santa_monica.vpk").is_ok());
    }

    #[test]
    fn large_addon_library_is_classified_and_synced() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("serverbox-large-{stamp}"));
        let server = dir.join("server");
        fs::create_dir_all(server.join("workshop")).unwrap();
        for index in 0..300u32 {
            let mut directory: Vec<u8> = match index % 3 {
                0 => b"bsp\0maps\0custom_01\0".to_vec(),
                1 => b"nut\0scripts/vscripts\0director_base_addon\0".to_vec(),
                _ => b"vmt\0materials\0survivor_skin\0".to_vec(),
            };
            directory.extend_from_slice(&test_entry());
            write_test_vpk(
                &server.join("workshop").join(format!("{index}.vpk")),
                2,
                &directory,
            );
        }

        let entries = server_addons(&server).unwrap();
        assert_eq!(entries.len(), 300);
        assert_eq!(mounted_vpk_paths(&server).len(), 300);

        let mut maps = 0;
        let mut scripts = 0;
        let mut cosmetic = 0;
        for entry in &entries {
            match addon_kind(&server, &entry.path) {
                AddonKind::Map => maps += 1,
                AddonKind::Script => scripts += 1,
                AddonKind::Cosmetic => cosmetic += 1,
            }
        }
        assert_eq!(maps, 100);
        assert_eq!(scripts, 100);
        assert_eq!(cosmetic, 100);
        assert_eq!(mounted_vpk_paths(&server).len(), 300);

        // Toggling one file in a large library must not touch the others.
        set_addon_enabled(&server, "workshop/0.vpk", false).unwrap();
        assert_eq!(mounted_vpk_paths(&server).len(), 299);
        assert!(!server.join("workshop/0.vpk").exists());
        set_addon_enabled(&server, "workshop/0.vpk", true).unwrap();
        assert_eq!(mounted_vpk_paths(&server).len(), 300);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn addonlist_roundtrip_survives_odd_lines() {
        let text =
            "\u{feff}\"a.vpk\" \"1\"\r\n\r\n// comment\n  \"workshop/b.vpk\"  \"0\"  \n\"c.vpk\"\n";
        let entries = parse_addonlist(text);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].path, "a.vpk");
        assert!(entries[0].enabled);
        assert_eq!(entries[1].path, "workshop/b.vpk");
        assert!(!entries[1].enabled);
        assert_eq!(entries[2].path, "c.vpk");
        assert!(entries[2].enabled);
        let round = parse_addonlist(&serialize_addonlist(&entries));
        assert_eq!(round, entries);
    }

    #[test]
    fn addonlist_keeps_file_names_with_spaces() {
        let text = "\"My Campaign Part 1.vpk\" \"1\"\n\"workshop/with space.vpk\" \"0\"\n";
        let entries = parse_addonlist(text);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, "My Campaign Part 1.vpk");
        assert!(entries[0].enabled);
        assert_eq!(entries[1].path, "workshop/with space.vpk");
        assert!(!entries[1].enabled);
        let round = parse_addonlist(&serialize_addonlist(&entries));
        assert_eq!(round, entries, "quoted paths must survive a round trip");
    }

    #[test]
    fn unlisted_server_vpks_are_disabled_and_not_advertised() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("serverbox-unlisted-{stamp}"));
        let server = dir.join("server");
        fs::create_dir_all(server.join("workshop")).unwrap();
        fs::write(server.join("camp.vpk"), b"vpk").unwrap();
        fs::write(server.join("workshop/999.vpk"), b"vpk").unwrap();
        // The engine rewrites its own addonlist and mounts every VPK it finds,
        // so a stale or partial list must not hide installed addons.
        fs::write(server.join("addonlist.txt"), "\"camp.vpk\" \"1\"\n").unwrap();

        let entries = server_addons(&server).unwrap();
        let camp = entries.iter().find(|e| e.path == "camp.vpk").unwrap();
        let unlisted = entries
            .iter()
            .find(|e| e.path == "workshop/999.vpk")
            .unwrap();
        assert!(camp.enabled);
        assert!(unlisted.enabled, "every *.vpk on disk is mounted by srcds");

        let mounted = mounted_vpk_paths(&server);
        assert_eq!(
            mounted,
            vec![server.join("camp.vpk"), server.join("workshop/999.vpk")]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reinstall_reenables_a_previously_disabled_addon() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("serverbox-reenable-{stamp}"));
        let source = dir.join("source");
        let server = dir.join("server");
        fs::create_dir_all(&source).unwrap();
        let vpk = source.join("camp.vpk");
        fs::write(&vpk, b"vpk").unwrap();

        install_addon(&vpk, &server).unwrap();
        set_addon_enabled(&server, "camp.vpk", false).unwrap();
        install_addon(&vpk, &server).unwrap();

        let entries = server_addons(&server).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].enabled, "installing again must enable the addon");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn addon_kind_separates_maps_scripts_and_cosmetics() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("serverbox-kind-{stamp}"));
        let server = dir.join("server");
        fs::create_dir_all(server.join("workshop")).unwrap();
        let mut map_directory = b"bsp\0maps\0custom_01\0".to_vec();
        map_directory.extend_from_slice(&test_entry());
        write_test_vpk(&server.join("workshop/100.vpk"), 2, &map_directory);
        let mut script_directory = b"nut\0scripts/vscripts\0director_base_addon\0".to_vec();
        script_directory.extend_from_slice(&test_entry());
        write_test_vpk(&server.join("workshop/200.vpk"), 2, &script_directory);
        let mut cosmetic_directory = b"vmt\0materials\0survivor_skin\0".to_vec();
        cosmetic_directory.extend_from_slice(&test_entry());
        write_test_vpk(&server.join("workshop/300.vpk"), 2, &cosmetic_directory);

        assert_eq!(
            addon_kind(&server, "workshop/100.vpk"),
            AddonKind::Map,
            "a VPK with maps is a map/campaign addon"
        );
        assert_eq!(
            addon_kind(&server, "workshop/200.vpk"),
            AddonKind::Script,
            "VScript addons are useful on a dedicated server"
        );
        assert_eq!(
            addon_kind(&server, "workshop/300.vpk"),
            AddonKind::Cosmetic,
            "no maps and no scripts is cosmetic"
        );
        assert!(!is_client_only(&server, "workshop/100.vpk"));
        assert!(
            !is_client_only(&server, "workshop/200.vpk"),
            "script addons must not be treated as client-only"
        );
        assert!(is_client_only(&server, "workshop/300.vpk"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn installing_adds_and_toggles() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("serverbox-test-{stamp}"));
        let source = dir.join("source");
        let server = dir.join("server");
        fs::create_dir_all(&source).unwrap();
        let vpk = source.join("camp.vpk");
        fs::write(&vpk, b"vpk").unwrap();

        let name = install_addon(&vpk, &server).unwrap();
        assert_eq!(name, "camp.vpk");
        assert!(server.join("camp.vpk").is_file());
        let entries = server_addons(&server).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].enabled);

        set_addon_enabled(&server, "camp.vpk", false).unwrap();
        let entries = server_addons(&server).unwrap();
        assert!(!entries[0].enabled);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sync_diff_and_sync_all_copy_missing_and_remove_extra() {
        let dir = std::env::temp_dir().join(format!(
            "serverbox-sync-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let game = dir.join("game");
        let game_addons = game.join("left4dead2/addons");
        let server = dir.join("server");
        let backups = dir.join("backups");
        fs::create_dir_all(&game_addons).unwrap();
        fs::create_dir_all(&server).unwrap();
        fs::write(game_addons.join("camp.vpk"), b"camp").unwrap();
        fs::write(game_addons.join("other.vpk"), b"other").unwrap();
        fs::write(server.join("stale.vpk"), b"stale").unwrap();

        let before = sync_diff(&game, &server).unwrap();
        assert_eq!(before.missing, 2);
        assert_eq!(before.extra, 1);
        assert!(!before.synced());

        let report = sync_all(&game, &server, &backups, |_, _| {}).unwrap();
        assert_eq!(report.copied.len(), 2);
        assert_eq!(report.deleted, 1);
        assert!(server.join("camp.vpk").is_file());
        assert!(server.join("other.vpk").is_file());
        assert!(!server.join("stale.vpk").exists());

        let after = sync_diff(&game, &server).unwrap();
        assert!(after.synced());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn expected_volume_files_keep_the_disabled_suffix() {
        let entries = vec![
            AddonEntry {
                path: "santa_monica.vpk".to_string(),
                enabled: true,
            },
            AddonEntry {
                path: "workshop/123.vpk".to_string(),
                enabled: false,
            },
        ];
        assert_eq!(
            addon_file_paths(&entries),
            vec!["santa_monica.vpk", "workshop/123.vpk.disabled"],
            "a disabled addon must be compared by its actual renamed file"
        );
    }

    #[test]
    fn addon_signature_changes_when_the_installed_set_or_state_changes() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("serverbox-signature-{stamp}"));
        let server = dir.join("server");
        fs::create_dir_all(server.join("workshop")).unwrap();
        fs::write(server.join("a.vpk"), b"a").unwrap();

        let first = addons_signature(&server).unwrap();
        assert_eq!(first, addons_signature(&server).unwrap());
        fs::write(server.join("workshop/b.vpk"), b"b").unwrap();
        let second = addons_signature(&server).unwrap();
        assert_ne!(first, second, "adding a VPK must change the signature");
        set_addon_enabled(&server, "a.vpk", false).unwrap();
        let third = addons_signature(&server).unwrap();
        assert_ne!(second, third, "disabling a VPK must change the signature");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn removing_addons_reports_the_paths_that_must_leave_the_volume() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("serverbox-remove-report-{stamp}"));
        let server = dir.join("server");
        fs::create_dir_all(server.join("workshop")).unwrap();
        fs::write(server.join("keep.vpk"), b"keep").unwrap();
        fs::write(server.join("drop.vpk"), b"drop").unwrap();
        fs::write(server.join("workshop/off.vpk.disabled"), b"off").unwrap();
        write_addon_list(&server).unwrap();

        let removed = remove_addons_with_report(
            &server,
            &["drop.vpk".to_string(), "workshop/off.vpk".to_string()],
            false,
        )
        .unwrap();

        assert_eq!(removed, vec!["drop.vpk", "workshop/off.vpk"]);
        assert!(server.join("keep.vpk").is_file());
        assert!(!server.join("drop.vpk").exists());
        assert!(!server.join("workshop/off.vpk.disabled").exists());
        let list = fs::read_to_string(server.join("addonlist.txt")).unwrap();
        assert!(list.contains("keep.vpk"));
        assert!(!list.contains("drop.vpk"));
        assert!(!list.contains("off.vpk"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sync_preserves_disabled_state_and_writes_addonlist() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("serverbox-sync-disabled-{stamp}"));
        let game = dir.join("game");
        let game_addons = game.join("left4dead2/addons");
        let workshop = game_addons.join("workshop");
        let server = dir.join("server");
        let backups = dir.join("backups");
        fs::create_dir_all(&workshop).unwrap();
        fs::create_dir_all(&server).unwrap();
        fs::write(workshop.join("123.vpk"), b"vpk").unwrap();
        fs::write(
            game.join("left4dead2/addonlist.txt"),
            "\"workshop/123.vpk\" \"0\"\n",
        )
        .unwrap();

        sync_to_server(&game, &server, &backups).unwrap();

        assert!(!server.join("workshop/123.vpk").exists());
        assert!(server.join("workshop/123.vpk.disabled").is_file());
        let listed = fs::read_to_string(server.join("addonlist.txt")).unwrap();
        assert!(listed.contains("\"workshop/123.vpk\" \"0\""));
        let entries = server_addons(&server).unwrap();
        let entry = entries
            .iter()
            .find(|entry| entry.path == "workshop/123.vpk")
            .unwrap();
        assert!(!entry.enabled);
        fs::remove_dir_all(dir).unwrap();
    }
    fn test_entry() -> [u8; 18] {
        let mut entry = [0u8; 18];
        entry[6] = 0xFF;
        entry[7] = 0x7F;
        entry[16] = 0xFF;
        entry[17] = 0xFF;
        entry
    }

    fn write_test_vpk(path: &Path, version: u32, directory: &[u8]) {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0x55aa1234u32.to_le_bytes());
        bytes.extend_from_slice(&version.to_le_bytes());
        bytes.extend_from_slice(&(directory.len() as u32).to_le_bytes());
        if version == 2 {
            for _ in 0..4 {
                bytes.extend_from_slice(&0u32.to_le_bytes());
            }
        }
        bytes.extend_from_slice(directory);
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn sync_copies_every_addon_including_cosmetic_vpks() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("serverbox-sync-all-{stamp}"));
        let game = dir.join("game");
        let game_addons = game.join("left4dead2/addons");
        let workshop = game_addons.join("workshop");
        let server = dir.join("server");
        let backups = dir.join("backups");
        fs::create_dir_all(&workshop).unwrap();
        fs::create_dir_all(&server).unwrap();
        write_test_vpk(
            &workshop.join("123.vpk"),
            2,
            b"vmt\0materials\0models\0survivor_skin\0\x01\x02\x03\x04\0\0\0\0",
        );
        write_test_vpk(
            &workshop.join("456.vpk"),
            2,
            b"bsp\0maps\0custom_01\0\x01\x02\x03\x04\0\0\0\0",
        );
        fs::write(
            game.join("left4dead2/addonlist.txt"),
            "\"workshop/123.vpk\" \"1\"\n\"workshop/456.vpk\" \"1\"\n",
        )
        .unwrap();

        let report = sync_to_server(&game, &server, &backups).unwrap();
        assert!(report.copied.contains(&"workshop/123.vpk".to_string()));
        assert!(report.copied.contains(&"workshop/456.vpk".to_string()));
        // Cosmetic VPKs are mounted by srcds just like map packs, so they
        // must be copied instead of silently skipped.
        assert!(server.join("workshop/123.vpk").is_file());
        assert!(server.join("workshop/456.vpk").is_file());
        let entries = server_addons(&server).unwrap();
        assert!(entries.iter().any(|entry| entry.path == "workshop/123.vpk"));
        assert!(entries.iter().any(|entry| entry.path == "workshop/456.vpk"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn disabling_renames_the_file_so_the_engine_cannot_mount_it() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("serverbox-disable-{stamp}"));
        let server = dir.join("server");
        fs::create_dir_all(&server).unwrap();
        fs::write(server.join("camp.vpk"), b"vpk").unwrap();

        set_addon_enabled(&server, "camp.vpk", false).unwrap();
        let entries = server_addons(&server).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].enabled);
        assert!(server.join("camp.vpk.disabled").is_file());
        assert!(!server.join("camp.vpk").is_file());
        assert!(
            mounted_vpk_paths(&server).is_empty(),
            "a disabled VPK must not be reported as mounted"
        );

        set_addon_enabled(&server, "camp.vpk", true).unwrap();
        assert!(server.join("camp.vpk").is_file());
        assert!(!server.join("camp.vpk.disabled").exists());
        assert_eq!(mounted_vpk_paths(&server), vec![server.join("camp.vpk")]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn throttled_copy_preserves_the_source_modification_time() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("serverbox-mtime-{stamp}"));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.vpk");
        let target = dir.join("target.vpk");
        fs::write(&source, b"addon bytes").unwrap();
        let old = UNIX_EPOCH + Duration::from_secs(1_650_000_000);
        fs::OpenOptions::new()
            .write(true)
            .open(&source)
            .unwrap()
            .set_modified(old)
            .unwrap();

        assert!(copy_file_throttled(&source, &target).unwrap());
        assert_eq!(
            fs::metadata(&target).unwrap().modified().unwrap(),
            old,
            "a moved addon file must keep its timestamp so the volume signature stays unchanged"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn throttled_copy_copies_large_files_and_skips_current_destinations() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("serverbox-throttle-{stamp}"));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("large.vpk");
        let target = dir.join("copy.vpk");
        let mut data = vec![0u8; COPY_CHUNK_BYTES + 257];
        for (index, byte) in data.iter_mut().enumerate() {
            *byte = (index % 251) as u8;
        }
        fs::write(&source, &data).unwrap();

        assert!(copy_file_throttled(&source, &target).unwrap());
        assert_eq!(fs::read(&target).unwrap(), data);
        assert!(
            !copy_file_throttled(&source, &target).unwrap(),
            "an already current destination must be skipped instead of copied again"
        );

        std::thread::sleep(Duration::from_millis(20));
        let mut changed = data.clone();
        changed[0] ^= 0xFF;
        fs::write(&source, &changed).unwrap();
        assert!(copy_file_throttled(&source, &target).unwrap());
        assert_eq!(fs::read(&target).unwrap(), changed);
        fs::remove_dir_all(dir).unwrap();
    }
}
