// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use clap::{Parser, Subcommand};
use serverbox_core::config::{self, AppPaths, ServerProfile};
use serverbox_core::docker::{
    CONSOLE_LOG_PATH, DockerClient, GAME_ROOT, ONLINE_TIMEOUT, VSCRIPT_DIR, VSCRIPT_RUNTIME_LOG,
};
use serverbox_core::status::QueryStatus;
use serverbox_core::{
    Error, Result, addons, catalog, cpu, crash, net, playit, rcon, status, steam, tickrate,
};
use tokio::io::{AsyncBufReadExt, BufReader};

#[derive(Parser)]
#[command(
    name = "L4D2ServerBox-cli",
    about = "L4D2 ServerBox core utility",
    version
)]
struct Cli {
    /// Server profile id (default: default)
    #[arg(long, global = true, default_value = "default")]
    profile: String,
    /// Path to the installed Left 4 Dead 2 folder (for addon sync).
    #[arg(long, global = true)]
    game_path: Option<PathBuf>,
    #[command(subcommand)]
    command: Commands,
}

fn addon_kind_label(kind: addons::AddonKind) -> &'static str {
    match kind {
        addons::AddonKind::Map => "map",
        addons::AddonKind::Script => "scripts",
        addons::AddonKind::Cosmetic => "cosmetic",
    }
}

fn addons_ids(vpks: &[PathBuf]) -> Vec<u64> {
    vpks.iter()
        .filter_map(|path| {
            path.file_stem()
                .and_then(|name| name.to_str())
                .and_then(|name| name.parse::<u64>().ok())
        })
        .collect()
}

/// Resolve a user path inside the game container. Relative paths are rooted at
/// the game directory; absolute paths must stay under a known mount.
fn container_path(input: &str) -> Result<String> {
    let normalized = input.trim().replace('\\', "/");
    if normalized.is_empty() {
        return Err(Error::InvalidInput("path must not be empty".into()));
    }
    if normalized.split('/').any(|part| part == "..") {
        return Err(Error::InvalidInput(format!(
            "path must not leave the game folder: {input}"
        )));
    }
    let full = if normalized.starts_with('/') {
        normalized
    } else {
        format!("{GAME_ROOT}/{normalized}")
    };
    let allowed = full == GAME_ROOT
        || full.starts_with(&format!("{GAME_ROOT}/"))
        || full == "/addons"
        || full.starts_with("/addons/")
        || full == "/cfg"
        || full.starts_with("/cfg/");
    if !allowed {
        return Err(Error::InvalidInput(format!(
            "path is outside the game/addons/cfg mounts: {input}"
        )));
    }
    Ok(full)
}

fn container_delete_path(input: &str) -> Result<String> {
    let path = container_path(input)?;
    if path == GAME_ROOT || path == "/addons" || path == "/cfg" {
        return Err(Error::InvalidInput(
            "refusing to delete a mount root; delete a child path instead".into(),
        ));
    }
    Ok(path)
}

fn fs_delete_flags(recursive: bool) -> [&'static str; 2] {
    if recursive {
        ["rm", "-rf"]
    } else {
        ["rm", "-f"]
    }
}

fn normalize_inline_code(code: &str) -> String {
    let trimmed = code.trim();
    if trimmed.len() >= 2
        && trimmed.starts_with('\'')
        && trimmed.ends_with('\'')
        && trimmed.contains('"')
    {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        code.to_string()
    }
}

fn console_log_file(paths: &AppPaths, profile: &ServerProfile) -> PathBuf {
    paths.logs_dir().join(format!("console-{}.log", profile.id))
}

fn runtime_log_file(paths: &AppPaths, profile: &ServerProfile) -> PathBuf {
    paths.logs_dir().join(format!("runtime-{}.log", profile.id))
}

async fn mirror_runtime_log(
    docker: &DockerClient,
    profile: &ServerProfile,
    paths: &AppPaths,
) -> Option<PathBuf> {
    let host = runtime_log_file(paths, profile);
    match docker
        .copy_from_container(&profile.container_name, VSCRIPT_RUNTIME_LOG, &host)
        .await
    {
        Ok(()) => Some(host),
        Err(_) => None,
    }
}

fn runtime_capture_code() -> String {
    r#"if (!("SBCapture" in getroottable())) {
    getroottable().SBCapture <- true;
    local old_printl = getroottable().printl;
    getroottable().SBLog <- function(msg) {
        local old = "";
        try { old = FileToString("serverbox.log"); } catch (e) { old = ""; }
        StringToFile("serverbox.log", old + msg + "\n");
    };
    getroottable().printl <- function(msg) {
        old_printl(msg);
        getroottable().SBLog(msg);
    };
}
"#
    .to_string()
}

/// Keep the host mirror bounded: one old generation is enough for debugging.
fn rotate_log_if_needed(path: &Path, limit: u64) -> std::io::Result<()> {
    if let Ok(metadata) = std::fs::metadata(path)
        && metadata.len() > limit
    {
        let backup = path.with_extension("log.1");
        let _ = std::fs::remove_file(&backup);
        std::fs::rename(path, backup)?;
    }
    Ok(())
}

async fn mirror_console(
    docker: &DockerClient,
    profile: &ServerProfile,
    paths: &AppPaths,
) -> Result<PathBuf> {
    let host = console_log_file(paths, profile);
    rotate_log_if_needed(&host, 16 * 1024 * 1024)?;
    docker
        .copy_from_container(&profile.container_name, CONSOLE_LOG_PATH, &host)
        .await?;
    Ok(host)
}

fn tail_lines(text: &str, count: usize) -> Vec<&str> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(count);
    lines[start..].to_vec()
}

fn decode_script_base64(encoded: &str) -> Result<String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .map_err(|error| Error::InvalidInput(format!("invalid base64 script: {error}")))?;
    String::from_utf8(bytes)
        .map_err(|error| Error::InvalidInput(format!("script is not valid UTF-8: {error}")))
}

fn script_source(code: &str, return_expr: Option<&str>) -> String {
    let mut source = code.to_string();
    if !source.ends_with('\n') {
        source.push('\n');
    }
    if let Some(expr) = return_expr {
        source.push_str(&format!(
            "printl(\"SERVERBOX_RESULT:\" + ({}));\n",
            expr.trim()
        ));
    }
    source
}

fn script_result(reply: &str) -> Option<String> {
    reply.lines().find_map(|line| {
        line.trim()
            .strip_prefix("SERVERBOX_RESULT:")
            .map(str::to_string)
    })
}

fn parse_timeline(steps: &[String]) -> Result<Vec<(u64, String)>> {
    let mut parsed = Vec::with_capacity(steps.len());
    for step in steps {
        let Some((at, command)) = step.split_once('=') else {
            return Err(Error::InvalidInput(format!(
                "timeline step must look like 30=status: {step}"
            )));
        };
        let at: u64 = at.trim().parse().map_err(|_| {
            Error::InvalidInput(format!("timeline seconds must be a number: {step}"))
        })?;
        let command = command.trim();
        if command.is_empty() {
            return Err(Error::InvalidInput(format!(
                "timeline command must not be empty: {step}"
            )));
        }
        parsed.push((at, command.to_string()));
    }
    parsed.sort_by_key(|(at, _)| *at);
    Ok(parsed)
}

fn wait_condition_matches(
    condition: &str,
    query: &QueryStatus,
    state: &str,
    created: bool,
) -> Result<bool> {
    let (field, op, value) = split_condition(condition)?;
    match field {
        "players" => compare_number(query.players.map(u64::from), op, value),
        "max_players" => compare_number(query.max_players.map(u64::from), op, value),
        "map" => compare_text(query.map.as_deref(), op, value),
        "state" => compare_text(Some(state), op, value),
        "created" => compare_text(Some(if created { "true" } else { "false" }), op, value),
        other => Err(Error::InvalidInput(format!(
            "unknown wait field '{other}'; use players, max_players, map, state or created"
        ))),
    }
}

fn split_condition(condition: &str) -> Result<(&str, &str, &str)> {
    for op in [">=", "<=", "==", "!=", ">", "<"] {
        if let Some((field, value)) = condition.split_once(op) {
            return Ok((field.trim(), op, value.trim()));
        }
    }
    Err(Error::InvalidInput(format!(
        "condition must use >=, <=, ==, !=, > or <: {condition}"
    )))
}

fn compare_number(actual: Option<u64>, op: &str, value: &str) -> Result<bool> {
    let value: u64 = value
        .parse()
        .map_err(|_| Error::InvalidInput(format!("expected a number, got '{value}'")))?;
    let Some(actual) = actual else {
        return Ok(false);
    };
    Ok(match op {
        ">=" => actual >= value,
        "<=" => actual <= value,
        "==" => actual == value,
        "!=" => actual != value,
        ">" => actual > value,
        "<" => actual < value,
        _ => false,
    })
}

fn compare_text(actual: Option<&str>, op: &str, value: &str) -> Result<bool> {
    let Some(actual) = actual else {
        return Ok(false);
    };
    Ok(match op {
        "==" => actual.eq_ignore_ascii_case(value),
        "!=" => !actual.eq_ignore_ascii_case(value),
        _ => {
            return Err(Error::InvalidInput(
                "text conditions support only == and !=".into(),
            ));
        }
    })
}

#[derive(Subcommand)]
enum Commands {
    /// Check Docker connectivity and managed containers.
    Doctor {
        /// Compare the current profile/addons/cfg with a saved snapshot.
        #[arg(long)]
        verify_clean: bool,
        /// Snapshot used by --verify-clean.
        #[arg(long, default_value = "clean")]
        snapshot: String,
    },
    /// List containers managed by ServerBox.
    List,
    /// Pull the configured server image.
    Pull,
    /// Pull the configured image and report whether it changed.
    ImageCheck,
    /// Launch Docker Desktop.
    DockerStart,
    /// Create the server container.
    Create,
    /// Delete and recreate the container from the saved profile.
    Recreate,
    /// Start the server.
    Start,
    /// Stop the server.
    Stop,
    /// Restart the server.
    Restart,
    /// Remove the server container.
    Remove,
    /// Show created/running state, players and resource usage.
    Status {
        /// Also query the LAN and live playit A2S pings.
        #[arg(long)]
        pings: bool,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Show version, paths and Docker connectivity.
    Info,
    /// Sync all addons from a local L4D2 installation.
    Addons {
        #[arg(long)]
        steam: PathBuf,
        #[arg(long)]
        restart: bool,
        /// Copy only; keep addons that exist on the server but not in the game.
        #[arg(long)]
        keep_extra: bool,
    },
    /// Replace the server ems folder with the local game's ems (server must be stopped).
    SyncEms,
    /// Detect the local L4D2 game folder automatically.
    DetectGame,
    /// List selectable maps (official plus custom from the local game).
    Maps {
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// List selectable game modes.
    Modes,
    /// List campaigns with their chapters.
    Campaigns,
    /// List selectable difficulties.
    Difficulties,
    /// Install one or more .vpk files into the server addons folder.
    AddonInstall {
        #[arg(long, num_args = 1..)]
        path: Vec<PathBuf>,
    },
    /// List addons installed on the server.
    AddonList {
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Enable or disable an installed addon.
    AddonSet {
        #[arg(long)]
        name: String,
        #[arg(long)]
        enabled: bool,
    },
    /// Copy only the named addons from the game to the server.
    AddonCopy {
        #[arg(long, num_args = 1..)]
        names: Vec<String>,
    },
    /// Delete named addons (or all) from the server.
    AddonDelete {
        #[arg(long, num_args = 0..)]
        names: Vec<String>,
        #[arg(long)]
        all: bool,
    },
    /// Resolve Workshop item titles via Steam Web API (needs internet).
    AddonTitles {
        /// Include addons from the local game folder.
        #[arg(long)]
        local: bool,
    },
    /// List config files in the host cfg mount.
    CfgList,
    /// Print a config file.
    CfgRead {
        #[arg(long)]
        name: String,
    },
    /// Replace a config file with the contents of a local file.
    CfgWrite {
        #[arg(long)]
        name: String,
        #[arg(long)]
        from: PathBuf,
        /// Push the file into the container and exec .cfg files on a running server.
        #[arg(long)]
        apply: bool,
    },
    /// List images uploaded for the MOTD.
    MotdImages,
    /// Copy an image into the server's MOTD image folder.
    MotdImageAdd {
        #[arg(long)]
        from: PathBuf,
    },
    /// Delete an uploaded MOTD image.
    MotdImageDelete {
        #[arg(long)]
        name: String,
    },
    /// Enable or disable the message of the day.
    ServerSetMotd {
        #[arg(long)]
        enabled: bool,
    },
    /// Apply a 30 or 100 tick preset (writes server.cfg and the profile).
    Preset {
        #[arg(long)]
        tickrate: u8,
    },
    /// Install MetaMod:Source, SourceMod, L4DToolZ, CR fixes and the NPC manager for 100 tick.
    #[command(
        name = "install-100-tick-components",
        alias = "install100-tick-components"
    )]
    Install100TickComponents,
    /// Remove the 100 tick components and reset the preset to 30 tick.
    #[command(
        name = "remove-100-tick-components",
        alias = "remove100-tick-components"
    )]
    Remove100TickComponents,
    /// Show the selected server profile.
    Profile {
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// List all server profiles.
    ServerList,
    /// Create a new server profile.
    ServerCreate {
        /// Optional server display name for the new profile.
        #[arg(long)]
        hostname: Option<String>,
    },
    /// Delete a server profile.
    ServerDelete {
        #[arg(long)]
        id: String,
    },
    /// Change the game port of the selected server.
    ServerSetPort {
        #[arg(long)]
        port: u16,
    },
    /// Set the server display name.
    ServerSetHostname {
        #[arg(long)]
        hostname: String,
    },
    /// Set the map the server launches.
    ServerSetMap {
        #[arg(long)]
        map: String,
    },
    /// Set the game mode (coop, versus, survival, realism, scavenge).
    ServerSetMode {
        #[arg(long)]
        mode: String,
    },
    /// Set the difficulty (easy, normal, hard, impossible).
    ServerSetDifficulty {
        #[arg(long)]
        difficulty: String,
    },
    /// Set the maximum player count.
    ServerSetMaxPlayers {
        #[arg(long)]
        max_players: u8,
    },
    /// Set the Docker container name (requires a recreate).
    ServerSetContainerName {
        #[arg(long)]
        name: String,
        /// Remove the old-named container after saving the new name.
        #[arg(long)]
        remove_old: bool,
    },
    /// Set the Docker writable-layer size (requires a recreate).
    ServerSetDisk {
        #[arg(long)]
        gb: u32,
    },
    /// Set the manual CPU affinity, or "auto" to clear it.
    ServerSetCpuset {
        #[arg(long)]
        cpus: String,
    },
    /// Set the optional Steam group ID.
    ServerSetSteamGroup {
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    /// Set the optional Steam Game Server Login Token.
    ServerSetGslt {
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    /// Copy the running map, mode and difficulty into the saved profile.
    ServerUseLive,
    /// Set extra launch arguments (requires container recreate).
    ServerSetArgs {
        #[arg(long, trailing_var_arg = true)]
        args: Vec<String>,
    },
    /// Set the RCON password of the selected server.
    ServerSetRcon {
        #[arg(long)]
        password: String,
    },
    /// Apply current memory/CPU limits to a running container.
    ApplyResources,
    /// Set Docker memory/CPU limits (requires container recreate for first apply).
    ServerSetResources {
        #[arg(long)]
        memory_mb: u32,
        #[arg(long)]
        cpu_cores: u32,
    },
    /// Show the app config (image and local game folder).
    ConfigShow,
    /// Set the server image used by pull/create.
    ConfigSetImage {
        #[arg(long)]
        image: String,
    },
    /// Set the saved local L4D2 folder.
    ConfigSetGamePath {
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long)]
        clear: bool,
    },
    /// Move all app data (profiles, servers, addons, logs) to another folder.
    #[command(name = "config-set-data-dir", alias = "config-set-data-folder")]
    ConfigSetDataDir {
        /// Empty destination folder on any disk.
        #[arg(long)]
        path: Option<PathBuf>,
        /// Move the data folder back to the default location.
        #[arg(long)]
        reset: bool,
    },
    /// Read the engine console, including VScript printl output.
    Logs {
        #[command(subcommand)]
        command: LogsCommand,
    },
    /// Read, list or write files inside the running server container.
    Fs {
        #[command(subcommand)]
        command: FsCommand,
    },
    /// Execute a VScript file or code block and optionally return a value.
    ScriptRun {
        /// Local .nut file to execute.
        #[arg(long)]
        file: Option<PathBuf>,
        /// Inline VScript code. Quotes are preserved.
        #[arg(long)]
        code: Option<String>,
        /// Base64-encoded VScript code. Use this when the shell strips quotes.
        #[arg(long)]
        code_base64: Option<String>,
        /// Enable sv_cheats for the run and restore the previous value.
        #[arg(long)]
        cheats: bool,
        /// Expression to evaluate after the script, printed as the result.
        #[arg(long = "return")]
        return_expr: Option<String>,
    },
    /// Wait until a live server condition or a console log pattern is true.
    Wait {
        /// Condition such as players>=1 or map==c8m1_apartment.
        #[arg(long)]
        until: Option<String>,
        /// Wait until the engine console contains this text.
        #[arg(long)]
        until_log: Option<String>,
        /// Total timeout in seconds.
        #[arg(long, default_value_t = 120)]
        timeout: u64,
        /// Poll interval in seconds.
        #[arg(long, default_value_t = 2)]
        interval: u64,
    },
    /// Send every command from a file with a fixed interval.
    RconScript {
        #[arg(long)]
        file: PathBuf,
        /// Delay between commands, in milliseconds.
        #[arg(long, default_value_t = 300)]
        interval: u64,
        /// Enable sv_cheats for the whole script and restore it afterwards.
        #[arg(long)]
        cheats: bool,
    },
    /// Send RCON commands on a timeline: `0=director_start 30=status`.
    RconAt {
        #[arg(long, num_args = 1..)]
        step: Vec<String>,
        /// Enable sv_cheats for the timeline and restore it afterwards.
        #[arg(long)]
        cheats: bool,
    },
    /// Re-mirror addons and reload the current map without a full restart.
    AddonReload,
    /// Save, compare or restore the profile, addonlist and cfg state.
    Snapshot {
        #[command(subcommand)]
        command: SnapshotCommand,
    },
    /// Start a temporary test session and optionally restore it afterwards.
    Session {
        #[command(subcommand)]
        command: SessionCommand,
    },
    /// Control the local Left 4 Dead 2 client.
    Client {
        #[command(subcommand)]
        command: ClientCommand,
    },
    /// Send a RCON command to the server.
    Rcon {
        #[arg(long)]
        command: String,
        /// Enable sv_cheats for the command and restore it afterwards.
        #[arg(long)]
        cheats: bool,
    },
    /// Connect this server to playit.gg (opens the browser, saves the agent key).
    PlayitConnect,
    /// Save an existing playit.gg agent key and enable the tunnel.
    PlayitKey {
        #[arg(long)]
        key: String,
    },
    /// Show the playit tunnel state and public address.
    PlayitStatus,
    /// Start the playit tunnel for a running server.
    PlayitStart,
    /// Stop the playit tunnel.
    PlayitStop,
    /// Enable the playit tunnel without forgetting the key.
    PlayitEnable,
    /// Disable the playit tunnel but keep the agent key.
    PlayitDisable,
    /// Stop publishing the server and forget the playit agent key.
    PlayitDisconnect,
}

#[derive(Subcommand)]
enum LogsCommand {
    /// Print the last lines of the engine console.
    Tail {
        #[arg(long, default_value_t = 200)]
        lines: usize,
        /// Kept for interface parity; console.log has no timestamps.
        #[arg(long)]
        since: Option<String>,
    },
    /// Follow the engine console until Ctrl+C.
    Follow,
    /// Install the VScript printl mirror for the current map.
    Capture,
    /// Print console lines that contain a pattern.
    Grep {
        #[arg(long)]
        pattern: String,
        #[arg(long, default_value_t = 2000)]
        tail: usize,
        #[arg(long)]
        ignore_case: bool,
    },
    /// List saved crash reports or print the latest/requested crash report.
    Crashes {
        /// List saved report file names instead of printing a report.
        #[arg(long)]
        list: bool,
        /// Print this saved report (file name from `logs crashes --list`).
        #[arg(long)]
        name: Option<String>,
    },
}

#[derive(Subcommand)]
enum FsCommand {
    /// Print a file from the container.
    Read {
        #[arg(long)]
        path: String,
        #[arg(long)]
        tail: Option<usize>,
    },
    /// List a directory inside the container.
    Ls {
        #[arg(long)]
        path: String,
        #[arg(long)]
        json: bool,
    },
    /// Write a host file into the container.
    Write {
        #[arg(long)]
        path: String,
        #[arg(long)]
        from: PathBuf,
    },
    /// Copy a file out of the container.
    Pull {
        #[arg(long)]
        path: String,
        #[arg(long)]
        to: PathBuf,
    },
    /// Copy a host file into the container.
    Push {
        #[arg(long)]
        from: PathBuf,
        #[arg(long)]
        to: String,
    },
    /// Delete a file, or a directory with --recursive.
    Delete {
        #[arg(long)]
        path: String,
        #[arg(long)]
        recursive: bool,
    },
}

#[derive(Subcommand)]
enum ClientCommand {
    /// Launch Steam and connect the local game to this server.
    Connect {
        /// Wait until this many players are connected.
        #[arg(long, default_value_t = 1)]
        wait_players: u8,
        /// Timeout for --wait-players, in seconds.
        #[arg(long, default_value_t = 120)]
        timeout: u64,
    },
    /// Show the local Steam/game process and the live server address.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Close the local Left 4 Dead 2 client.
    Disconnect {
        /// Ask the game to close instead of force-killing it.
        #[arg(long)]
        graceful: bool,
    },
}

#[derive(Subcommand)]
enum SnapshotCommand {
    /// Save the current profile, addonlist, cfg and sv_cheats.
    Save {
        #[arg(long)]
        name: String,
    },
    /// Print what changed since a snapshot.
    Diff {
        #[arg(long)]
        name: String,
    },
    /// Restore a snapshot.
    Restore {
        #[arg(long)]
        name: String,
        /// Restore even when the current state differs.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum SessionCommand {
    /// Save a `session` snapshot, apply test settings and start the server.
    Start {
        #[arg(long)]
        map: Option<String>,
        #[arg(long)]
        mode: Option<String>,
        /// on/off (also accepts 1/0 and true/false).
        #[arg(long)]
        cheats: Option<String>,
        /// Comma-separated local addon names to copy before starting.
        #[arg(long)]
        addons: Option<String>,
    },
    /// Stop the server and optionally restore the `session` snapshot.
    Stop {
        #[arg(long)]
        restore: bool,
    },
}

fn docker_client() -> Result<DockerClient> {
    DockerClient::connect().map_err(|error| {
        Error::InvalidInput(format!(
            "{error}. Start Docker Desktop, use Linux containers mode, and retry."
        ))
    })
}

/// Commands that do not operate on the selected server profile and may be used
/// before any profile exists or with an unrelated `--profile`.
fn command_needs_profile(command: &Commands) -> bool {
    !matches!(
        command,
        Commands::Doctor { .. }
            | Commands::List
            | Commands::Pull
            | Commands::ImageCheck
            | Commands::DockerStart
            | Commands::Info
            | Commands::ServerList
            | Commands::ServerCreate { .. }
            | Commands::ServerDelete { .. }
            | Commands::DetectGame
            | Commands::Maps { .. }
            | Commands::Modes
            | Commands::Difficulties
            | Commands::ConfigShow
            | Commands::ConfigSetImage { .. }
            | Commands::ConfigSetGamePath { .. }
            | Commands::ConfigSetDataDir { .. }
    )
}

/// Normalize a mode name and reject values the server does not understand.
fn validate_mode(value: &str) -> Result<String> {
    let value = value.trim().to_ascii_lowercase();
    if catalog::modes().contains(&value.as_str()) {
        Ok(value)
    } else {
        Err(Error::InvalidInput(format!(
            "unknown mode '{value}'; use one of: {}",
            catalog::modes().join(", ")
        )))
    }
}

/// Normalize a difficulty name and reject values the server does not understand.
fn validate_difficulty(value: &str) -> Result<String> {
    let value = value.trim().to_ascii_lowercase();
    if catalog::difficulties().contains(&value.as_str()) {
        Ok(value)
    } else {
        Err(Error::InvalidInput(format!(
            "unknown difficulty '{value}'; use one of: {}",
            catalog::difficulties().join(", ")
        )))
    }
}

fn validate_container_name(value: &str) -> Result<String> {
    let value = value.trim();
    let valid = !value.is_empty()
        && value
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if !valid {
        return Err(Error::InvalidInput(
            "container name must start with a letter or digit and contain only letters, digits, '_', '.' or '-'".into(),
        ));
    }
    Ok(value.to_string())
}

fn validate_max_players(value: u8) -> Result<u8> {
    if (1..=31).contains(&value) {
        Ok(value)
    } else {
        Err(Error::InvalidInput(
            "max players must be between 1 and 31".into(),
        ))
    }
}

/// A manual cpuset is validated against the real topology; `auto` clears it.
fn normalize_cpuset_for_profile(profile: &ServerProfile, value: &str) -> Result<String> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("auto") {
        return Ok(String::new());
    }
    cpu::manual_cpuset(value, profile.cpu_cores, &cpu::available_cores()).ok_or_else(|| {
        Error::InvalidInput(
            "invalid CPU list; use comma separated ids like 6,7,14-15, fewer than the core limit, or 'auto'"
                .into(),
        )
    })
}

fn save_profile_and_cfg(paths: &AppPaths, profile: &ServerProfile) -> Result<()> {
    paths.save_profile(profile)?;
    config::sync_cfg_from_profile(paths, profile)
}

/// Recreate the game container when its baked launch command no longer matches
/// the saved profile. Without this, `start`/`restart` would launch the old map,
/// tickrate or port.
async fn recreate_if_stale(
    docker: &DockerClient,
    profile: &ServerProfile,
    paths: &AppPaths,
) -> Result<bool> {
    let name = &profile.container_name;
    if !docker.exists(name).await {
        return Ok(false);
    }
    if docker
        .container_matches_profile(name, profile, paths)
        .await?
    {
        return Ok(false);
    }
    println!("saved settings changed: recreating the container");
    docker.remove_playit(profile).await?;
    docker.remove(name).await?;
    docker.create_server(profile, paths).await?;
    Ok(true)
}

/// What a pull did to the local image. Used by `image-check` and its tests.
fn image_update_label(before: Option<&str>, after: Option<&str>) -> &'static str {
    match (before, after) {
        (Some(before), Some(after)) if before != after => {
            "image updated; recreate the container to use it"
        }
        (Some(_), Some(_)) => "image unchanged",
        (None, Some(_)) => "image pulled; recreate the container if it was not local",
        (_, None) => "image id unavailable; pull or create the container first",
    }
}

/// Print the same LAN/playit A2S pings the Overview shows.
async fn print_status_pings(profile: &ServerProfile) -> Result<()> {
    let port = profile.port;
    if let Some(ip) = net::best_lan_ipv4() {
        let address = std::net::SocketAddr::from((ip, port));
        let query = status::query(address).await;
        match query.ping_ms {
            Some(ms) => println!("LAN {ip}:{port}: {ms} ms"),
            None => println!("LAN {ip}:{port}: no reply"),
        }
    } else {
        println!("LAN: no suitable private IPv4 address");
    }

    if profile.playit_enabled && playit::secret_looks_valid(&profile.playit_secret) {
        let docker = docker_client()?;
        let state = docker.playit_state(profile).await?;
        if state != "running" {
            println!("playit: relay {state}");
            return Ok(());
        }
        match playit::fetch_status(&profile.playit_secret).await {
            Ok(agent) => match playit::preferred_tunnel(&agent.tunnels) {
                Some(tunnel) => {
                    let public = playit::ipv4_address(&tunnel.address)
                        .unwrap_or_else(|| tunnel.address.clone());
                    match public.parse::<std::net::SocketAddr>() {
                        Ok(address) => {
                            let query =
                                status::query_with_timeout(address, Duration::from_millis(1500))
                                    .await;
                            match query.ping_ms {
                                Some(ms) => println!("playit {public}: {ms} ms"),
                                None => println!("playit {public}: no reply"),
                            }
                        }
                        Err(_) => println!("playit address: {public}"),
                    }
                }
                None => println!("playit: no enabled UDP tunnel"),
            },
            Err(error) => println!("playit: cannot read tunnels: {error}"),
        }
    }
    Ok(())
}

fn open_browser(url: &str) {
    #[cfg(windows)]
    let opened = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
    #[cfg(not(windows))]
    let opened = std::process::Command::new("xdg-open").arg(url).spawn();
    if let Err(error) = opened {
        eprintln!("Open this link manually: {url} ({error})");
    }
}

/// Bring the optional internet tunnel online after a successful server start.
/// A tunnel failure must never fail the server start: the game itself is ready.
async fn start_playit_if_enabled(docker: &DockerClient, profile: &ServerProfile) {
    if !playit::should_start(profile) {
        return;
    }
    let running = docker
        .state(&profile.container_name)
        .await
        .map(|state| state == "running")
        .unwrap_or(false);
    if !playit::should_start_for_container(profile, running) {
        return;
    }
    if let Err(error) = docker.ensure_playit(profile).await {
        eprintln!("Warning: the playit tunnel did not start: {error}");
        return;
    }
    println!("internet relay started");
    match playit::fetch_tunnels(&profile.playit_secret).await {
        Ok(tunnels) => match playit::preferred_tunnel(&tunnels) {
            Some(tunnel) => {
                let public =
                    playit::ipv4_address(&tunnel.address).unwrap_or_else(|| tunnel.address.clone());
                println!("tunnel online: connect {public}");
                if let Some(problem) = playit::tunnel_target_problem(tunnel, profile.port) {
                    eprintln!("Warning: {problem}");
                }
            }
            None => println!(
                "no UDP tunnel yet; create one for this server at {}",
                playit::DASHBOARD_URL
            ),
        },
        Err(error) => eprintln!(
            "Warning: the relay is running but playit did not accept the key yet: {error}"
        ),
    }
}

fn main() {
    // Clap's command tree and the dispatcher state machine are both large.
    // Parse and dispatch on a worker with a generous stack; the default
    // Windows main-thread stack is only 1 MB and overflows in debug builds.
    let worker = std::thread::Builder::new()
        .name("L4D2ServerBox-cli".to_string())
        .stack_size(32 * 1024 * 1024)
        .spawn(move || -> Result<()> {
            let cli = Cli::parse();
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|error| {
                    Error::Other(format!("cannot start the async runtime: {error}"))
                })?;
            runtime.block_on(run(cli))
        });
    let result = match worker {
        Ok(worker) => match worker.join() {
            Ok(result) => result,
            Err(_) => Err(Error::Other("the CLI worker panicked".into())),
        },
        Err(error) => Err(Error::Other(format!(
            "cannot start the CLI worker: {error}"
        ))),
    };
    if let Err(error) = result {
        eprintln!("Error: {error}");
        std::process::exit(1);
    }
}

fn client_address(profile: &ServerProfile) -> Result<String> {
    let ip = net::best_lan_ipv4().ok_or_else(|| {
        Error::InvalidInput("no usable LAN IPv4 address was found for the game client".into())
    })?;
    Ok(format!("{ip}:{}", profile.port))
}

#[cfg(windows)]
fn parse_steam_path_output(output: &str) -> Option<PathBuf> {
    output.lines().find_map(|line| {
        let line = line.trim();
        let rest = line.strip_prefix("SteamPath")?;
        let path = rest.split("REG_SZ").nth(1)?.trim();
        (!path.is_empty()).then(|| PathBuf::from(path).join("steam.exe"))
    })
}

#[cfg(windows)]
fn steam_exe_path() -> Result<PathBuf> {
    if let Ok(output) = std::process::Command::new("reg")
        .args(["query", "HKCU\\Software\\Valve\\Steam", "/v", "SteamPath"])
        .output()
        && let Some(path) = parse_steam_path_output(&String::from_utf8_lossy(&output.stdout))
        && path.is_file()
    {
        return Ok(path);
    }
    let mut candidates = Vec::new();
    for variable in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Ok(root) = std::env::var(variable) {
            candidates.push(PathBuf::from(root).join("Steam").join("steam.exe"));
        }
    }
    candidates.push(PathBuf::from(r"C:\Steam\steam.exe"));
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .ok_or_else(|| {
            Error::NotFound(
                "steam.exe was not found; install Steam or set the SteamPath registry value".into(),
            )
        })
}

#[cfg(not(windows))]
fn steam_exe_path() -> Result<PathBuf> {
    Ok(PathBuf::from("steam"))
}

fn parse_tasklist_pid(output: &str, image: &str) -> Option<u32> {
    for line in output.lines() {
        let mut fields = line.split(',');
        let name = fields.next()?.trim().trim_matches('"');
        if name.eq_ignore_ascii_case(image) {
            return fields.next()?.trim().trim_matches('"').parse().ok();
        }
    }
    None
}

#[cfg(windows)]
fn tasklist_pid(image: &str) -> Option<u32> {
    let output = std::process::Command::new("tasklist")
        .args(["/FO", "CSV", "/NH", "/FI", &format!("IMAGENAME eq {image}")])
        .output()
        .ok()?;
    parse_tasklist_pid(&String::from_utf8_lossy(&output.stdout), image)
}

#[cfg(not(windows))]
fn tasklist_pid(_image: &str) -> Option<u32> {
    None
}

async fn client_connect(profile: &ServerProfile, wait_players: u8, timeout: u64) -> Result<()> {
    let address = client_address(profile)?;
    let steam = steam_exe_path()?;
    let status = std::process::Command::new(&steam)
        .args(["-applaunch", "550", "+connect", &address])
        .status()
        .map_err(|error| Error::Other(format!("cannot launch {}: {error}", steam.display())))?;
    if !status.success() {
        return Err(Error::Other(format!(
            "Steam returned {status} while launching Left 4 Dead 2"
        )));
    }
    println!("launched Left 4 Dead 2, connecting to {address}");
    if wait_players == 0 {
        return Ok(());
    }
    let socket: std::net::SocketAddr = format!("127.0.0.1:{}", profile.port)
        .parse()
        .map_err(|error| Error::Other(format!("bad local address: {error}")))?;
    let started = Instant::now();
    let deadline = started + Duration::from_secs(timeout);
    loop {
        let query = status::query(socket).await;
        if query.players.unwrap_or(0) >= wait_players {
            println!(
                "connected to {address} after {}s ({} player(s))",
                started.elapsed().as_secs(),
                query.players.unwrap_or(0)
            );
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(Error::Other(format!(
                "client did not connect to {address} within {timeout}s"
            )));
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn client_status(profile: &ServerProfile, json: bool) -> Result<()> {
    let address = client_address(profile)?;
    let socket: std::net::SocketAddr = format!("127.0.0.1:{}", profile.port)
        .parse()
        .map_err(|error| Error::Other(format!("bad local address: {error}")))?;
    let query = status::query(socket).await;
    let steam_pid = tasklist_pid("steam.exe");
    let game_pid = tasklist_pid("left4dead2.exe");
    let connected = query.players.unwrap_or(0) > 0;
    if json {
        let value = serde_json::json!({
            "address": address,
            "connected": connected,
            "steam_pid": steam_pid,
            "game_pid": game_pid,
            "map": query.map,
            "players": query.players,
            "max_players": query.max_players,
        });
        println!("{}", serde_json::to_string_pretty(&value).unwrap());
    } else {
        println!("address: {address}");
        println!(
            "steam: {}, game pid: {:?}, connected: {connected}",
            steam_pid
                .map(|pid| format!("pid {pid}"))
                .unwrap_or_else(|| "not running".to_string()),
            game_pid
        );
        println!(
            "map: {}, players: {:?}/{:?}",
            query.map.as_deref().unwrap_or("n/a"),
            query.players,
            query.max_players
        );
    }
    Ok(())
}

#[cfg(windows)]
fn client_disconnect(graceful: bool) -> Result<()> {
    let mut command = std::process::Command::new("taskkill");
    command.args(["/IM", "left4dead2.exe"]);
    if !graceful {
        command.arg("/F");
    }
    let output = command
        .output()
        .map_err(|error| Error::Other(format!("cannot run taskkill: {error}")))?;
    if output.status.success() {
        println!("closed the local Left 4 Dead 2 client");
        Ok(())
    } else {
        Err(Error::Other(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ))
    }
}

#[cfg(not(windows))]
fn client_disconnect(graceful: bool) -> Result<()> {
    let mut command = std::process::Command::new("pkill");
    if !graceful {
        command.arg("-9");
    }
    command.arg("left4dead2");
    let status = command
        .status()
        .map_err(|error| Error::Other(format!("cannot run pkill: {error}")))?;
    if status.success() {
        println!("closed the local Left 4 Dead 2 client");
        Ok(())
    } else {
        Err(Error::Other(
            "no local Left 4 Dead 2 process was found".into(),
        ))
    }
}

fn hash_bytes(bytes: &[u8]) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn snapshots_dir(paths: &AppPaths) -> PathBuf {
    paths.data_dir().join("snapshots")
}

fn copy_dir_all(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_all(&path, &target)?;
        } else if path.is_file() {
            std::fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

fn collect_hashes(root: &Path, prefix: &str, out: &mut BTreeMap<String, String>) -> Result<()> {
    if !root.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if path.is_dir() {
            collect_hashes(&path, &relative, out)?;
        } else if path.is_file() {
            out.insert(relative, hash_bytes(&std::fs::read(&path)?));
        }
    }
    Ok(())
}

async fn snapshot_state(profile: &ServerProfile, paths: &AppPaths) -> Result<serde_json::Value> {
    let profile_file = paths.profiles_dir().join(format!("{}.toml", profile.id));
    let profile_hash = std::fs::read(&profile_file)
        .map(|bytes| hash_bytes(&bytes))
        .unwrap_or_else(|_| hash_bytes(b""));
    let addonlist = paths.addons_dir(&profile.id).join("addonlist.txt");
    let addonlist_hash = std::fs::read(&addonlist)
        .map(|bytes| hash_bytes(&bytes))
        .unwrap_or_else(|_| hash_bytes(b""));
    let mut cfg = BTreeMap::new();
    collect_hashes(&paths.cfg_dir(&profile.id), "", &mut cfg)?;
    let sv_cheats = match docker_client() {
        Ok(docker) if docker.exists(&profile.container_name).await => rcon::command(
            "127.0.0.1",
            profile.port,
            &profile.rcon_password,
            "sv_cheats",
        )
        .await
        .ok()
        .and_then(|reply| rcon::parse_cvar(&reply, "sv_cheats")),
        _ => None,
    };
    Ok(serde_json::json!({
        "profile": profile_hash,
        "addonlist": addonlist_hash,
        "cfg": cfg,
        "sv_cheats": sv_cheats,
    }))
}

fn load_snapshot_manifest(paths: &AppPaths, name: &str) -> Result<serde_json::Value> {
    let path = snapshots_dir(paths).join(name).join("manifest.json");
    let text = std::fs::read_to_string(&path).map_err(|error| {
        Error::NotFound(format!(
            "snapshot {name} is missing {}: {error}",
            path.display()
        ))
    })?;
    serde_json::from_str(&text)
        .map_err(|error| Error::Config(format!("snapshot {name} is invalid: {error}")))
}

fn diff_manifests(old: &serde_json::Value, new: &serde_json::Value) -> Vec<String> {
    let mut changes = Vec::new();
    for key in ["profile", "addonlist"] {
        if old.get(key) != new.get(key) {
            changes.push(format!("{key} changed"));
        }
    }
    let empty = serde_json::Map::new();
    let old_cfg = old
        .get("cfg")
        .and_then(|value| value.as_object())
        .unwrap_or(&empty);
    let new_cfg = new
        .get("cfg")
        .and_then(|value| value.as_object())
        .unwrap_or(&empty);
    for (name, hash) in old_cfg {
        match new_cfg.get(name) {
            None => changes.push(format!("cfg/{name} deleted")),
            Some(current) if current != hash => changes.push(format!("cfg/{name} changed")),
            _ => {}
        }
    }
    for name in new_cfg.keys() {
        if !old_cfg.contains_key(name) {
            changes.push(format!("cfg/{name} added"));
        }
    }
    if old.get("sv_cheats") != new.get("sv_cheats") {
        changes.push(format!(
            "sv_cheats {} -> {}",
            old.get("sv_cheats").unwrap_or(&serde_json::Value::Null),
            new.get("sv_cheats").unwrap_or(&serde_json::Value::Null)
        ));
    }
    changes
}

async fn save_snapshot(profile: &ServerProfile, paths: &AppPaths, name: &str) -> Result<()> {
    if name.trim().is_empty() || name.contains('/') || name.contains('\\') {
        return Err(Error::InvalidInput(
            "snapshot name must be a simple file name".into(),
        ));
    }
    let dir = snapshots_dir(paths).join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;
    let profile_file = paths.profiles_dir().join(format!("{}.toml", profile.id));
    std::fs::copy(&profile_file, dir.join("profile.toml")).map_err(|error| {
        Error::NotFound(format!(
            "cannot copy {} into snapshot: {error}",
            profile_file.display()
        ))
    })?;
    let addonlist = paths.addons_dir(&profile.id).join("addonlist.txt");
    if addonlist.is_file() {
        std::fs::copy(&addonlist, dir.join("addonlist.txt"))?;
    }
    let cfg = paths.cfg_dir(&profile.id);
    if cfg.is_dir() {
        copy_dir_all(&cfg, &dir.join("cfg"))?;
    }
    let state = snapshot_state(profile, paths).await?;
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec_pretty(&state).unwrap(),
    )?;
    println!("saved snapshot {name} to {}", dir.display());
    Ok(())
}

async fn snapshot_diff(profile: &ServerProfile, paths: &AppPaths, name: &str) -> Result<()> {
    let old = load_snapshot_manifest(paths, name)?;
    let new = snapshot_state(profile, paths).await?;
    let changes = diff_manifests(&old, &new);
    if changes.is_empty() {
        println!("clean: {name} matches the current profile, addons and cfg");
    } else {
        for change in changes {
            println!("{change}");
        }
    }
    Ok(())
}

async fn restore_snapshot(
    profile: &ServerProfile,
    paths: &AppPaths,
    name: &str,
    force: bool,
) -> Result<()> {
    let old = load_snapshot_manifest(paths, name)?;
    let new = snapshot_state(profile, paths).await?;
    let changes = diff_manifests(&old, &new);
    if !force && !changes.is_empty() {
        for change in &changes {
            eprintln!("{change}");
        }
        return Err(Error::InvalidInput(format!(
            "snapshot {name} differs from the current state; pass --force to restore"
        )));
    }
    let dir = snapshots_dir(paths).join(name);
    std::fs::copy(
        dir.join("profile.toml"),
        paths.profiles_dir().join(format!("{}.toml", profile.id)),
    )?;
    let addonlist = dir.join("addonlist.txt");
    if addonlist.is_file() {
        std::fs::copy(
            &addonlist,
            paths.addons_dir(&profile.id).join("addonlist.txt"),
        )?;
    }
    let cfg = paths.cfg_dir(&profile.id);
    let backup = paths.server_dir(&profile.id).join("cfg.before-restore");
    if backup.exists() {
        std::fs::remove_dir_all(&backup)?;
    }
    if cfg.exists() {
        std::fs::rename(&cfg, &backup)?;
    }
    if dir.join("cfg").is_dir() {
        copy_dir_all(&dir.join("cfg"), &cfg)?;
    } else {
        std::fs::create_dir_all(&cfg)?;
    }
    let docker = docker_client()?;
    if docker.exists(&profile.container_name).await {
        docker.sync_full_addons_for_profile(profile, paths).await?;
        if let Some(cheats) = old.get("sv_cheats").and_then(|value| value.as_str())
            && docker.state(&profile.container_name).await? == "running"
        {
            let _ = rcon::command(
                "127.0.0.1",
                profile.port,
                &profile.rcon_password,
                &format!("sv_cheats {cheats}"),
            )
            .await;
        }
    }
    println!(
        "restored snapshot {name}; previous cfg is in {}",
        backup.display()
    );
    Ok(())
}

async fn verify_snapshot_clean(
    profile: &ServerProfile,
    paths: &AppPaths,
    name: &str,
) -> Result<()> {
    let old = load_snapshot_manifest(paths, name)?;
    let new = snapshot_state(profile, paths).await?;
    let changes = diff_manifests(&old, &new);
    if changes.is_empty() {
        println!("clean: {name}");
        Ok(())
    } else {
        for change in &changes {
            println!("{change}");
        }
        Err(Error::Other(format!(
            "server is not clean: {} difference(s) from {name}",
            changes.len()
        )))
    }
}

fn parse_cheats(value: &str) -> Result<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "1" | "true" | "yes" => Ok("1"),
        "off" | "0" | "false" | "no" => Ok("0"),
        other => Err(Error::InvalidInput(format!(
            "cheats must be on or off, got '{other}'"
        ))),
    }
}

async fn start_server(profile: &ServerProfile, paths: &AppPaths) -> Result<bool> {
    let docker = docker_client()?;
    docker.sync_addons_for_profile(profile, paths).await?;
    recreate_if_stale(&docker, profile, paths).await?;
    let report = docker
        .ensure_online(profile, paths, ONLINE_TIMEOUT, |message| {
            println!("{message}")
        })
        .await?;
    println!("{report}");
    if !report.online {
        eprintln!("Server did not start. Check that Steam is reachable, then start it again.");
        return Ok(false);
    }
    if let Err(error) = rcon::initialize_after_start(
        "127.0.0.1",
        profile.port,
        &profile.rcon_password,
        &profile.map,
        &profile.hostname,
        &profile.steam_group,
        profile.motd_enabled,
        profile.max_players,
        profile.tickrate,
    )
    .await
    {
        eprintln!("Warning: server started but initialization failed: {error}");
    }
    println!("started {}", profile.container_name);
    start_playit_if_enabled(&docker, profile).await;
    Ok(true)
}

async fn session_start(
    profile: &ServerProfile,
    paths: &AppPaths,
    game_root: Option<&Path>,
    map: Option<String>,
    mode: Option<String>,
    cheats: Option<String>,
    addon_names: Option<String>,
) -> Result<()> {
    save_snapshot(profile, paths, "session").await?;
    let mut profile = profile.clone();
    if let Some(map) = map {
        profile.map = catalog::normalize_map(map.trim()).to_string();
    }
    if let Some(mode) = mode {
        profile.game_mode = validate_mode(&mode)?;
    }
    save_profile_and_cfg(paths, &profile)?;
    if let Some(names) = addon_names {
        let Some(root) = game_root.filter(|root| root.is_dir()) else {
            return Err(Error::InvalidInput(
                "local game path is not configured; pass --game-path for --addons".into(),
            ));
        };
        let names: Vec<String> = names
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect();
        let count = addons::copy_selected_to_server_with_progress(
            root,
            &paths.addons_dir(&profile.id),
            &names,
            |done, total| println!("{done}/{total}"),
        )?;
        println!("copied {count} addons");
    }
    if !start_server(&profile, paths).await? {
        return Err(Error::Other(
            "session server did not come online; run session stop --restore to roll back".into(),
        ));
    }
    if let Some(cheats) = cheats {
        let value = parse_cheats(&cheats)?;
        rcon::command_strict(
            "127.0.0.1",
            profile.port,
            &profile.rcon_password,
            &format!("sv_cheats {value}"),
        )
        .await?;
        println!("sv_cheats = {value}");
    }
    println!("session started; run session stop --restore to roll back");
    Ok(())
}

async fn session_stop(profile: &ServerProfile, paths: &AppPaths, restore: bool) -> Result<()> {
    let docker = docker_client()?;
    let _ = docker.remove_playit(profile).await;
    if docker.exists(&profile.container_name).await {
        docker.stop(&profile.container_name).await?;
        println!("stopped {}", profile.container_name);
    }
    if restore {
        restore_snapshot(profile, paths, "session", true).await?;
    }
    Ok(())
}

async fn logs_tail(
    profile: &ServerProfile,
    paths: &AppPaths,
    lines: usize,
    since: Option<&str>,
) -> Result<()> {
    let docker = docker_client()?;
    if !docker.exists(&profile.container_name).await {
        return Err(Error::NotFound(
            "the server container does not exist".into(),
        ));
    }
    if let Some(since) = since {
        eprintln!("Note: console.log has no timestamps; --since {since} is ignored there.");
    }
    match mirror_console(&docker, profile, paths).await {
        Ok(host) => {
            let text = std::fs::read_to_string(host)?;
            for line in tail_lines(&text, lines) {
                println!("{line}");
            }
        }
        Err(error) => {
            eprintln!(
                "Warning: {error}. Falling back to Docker stdout; recreate the container to enable -condebug."
            );
            println!("{}", docker.logs(&profile.container_name, lines).await?);
        }
    }
    if let Some(host) = mirror_runtime_log(&docker, profile, paths).await {
        let text = std::fs::read_to_string(host)?;
        for line in tail_lines(&text, lines) {
            println!("{line}");
        }
    }
    Ok(())
}

fn logs_crashes(
    profile: &ServerProfile,
    paths: &AppPaths,
    list: bool,
    name: Option<&str>,
) -> Result<()> {
    let dir = paths.crashes_dir(&profile.id);
    let reports = crash::list_crash_reports(&dir);
    if list {
        if name.is_some() {
            return Err(Error::InvalidInput(
                "use either --list or --name, not both".into(),
            ));
        }
        if reports.is_empty() {
            eprintln!("No crash reports saved in {}", dir.display());
            return Ok(());
        }
        for path in reports {
            if let Some(name) = path.file_name().and_then(|value| value.to_str()) {
                println!("{name}");
            }
        }
        return Ok(());
    }
    let report = if let Some(name) = name {
        crash::find_crash_report(&dir, name)
            .ok_or_else(|| Error::NotFound(format!("crash report not found: {name}")))?
    } else {
        match reports.into_iter().next() {
            Some(path) => path,
            None => {
                eprintln!("No crash reports saved in {}", dir.display());
                return Ok(());
            }
        }
    };
    let text = std::fs::read_to_string(report)?;
    print!("{text}");
    if !text.ends_with('\n') {
        println!();
    }
    Ok(())
}

async fn logs_grep(
    profile: &ServerProfile,
    paths: &AppPaths,
    pattern: &str,
    tail: usize,
    ignore_case: bool,
) -> Result<()> {
    let docker = docker_client()?;
    if !docker.exists(&profile.container_name).await {
        return Err(Error::NotFound(
            "the server container does not exist".into(),
        ));
    }
    let mut text = match mirror_console(&docker, profile, paths).await {
        Ok(host) => std::fs::read_to_string(host)?,
        Err(_) => docker.logs(&profile.container_name, tail).await?,
    };
    if let Some(host) = mirror_runtime_log(&docker, profile, paths).await {
        text.push('\n');
        text.push_str(&std::fs::read_to_string(host)?);
    }
    let needle = if ignore_case {
        pattern.to_ascii_lowercase()
    } else {
        pattern.to_string()
    };
    let mut found = 0;
    for line in tail_lines(&text, tail) {
        let haystack = if ignore_case {
            line.to_ascii_lowercase()
        } else {
            line.to_string()
        };
        if haystack.contains(&needle) {
            println!("{line}");
            found += 1;
        }
    }
    if found == 0 {
        eprintln!("No console lines matched {pattern:?}");
    }
    Ok(())
}

async fn logs_follow(profile: &ServerProfile, paths: &AppPaths) -> Result<()> {
    let docker = docker_client()?;
    if !docker.exists(&profile.container_name).await {
        return Err(Error::NotFound(
            "the server container does not exist".into(),
        ));
    }
    let host = console_log_file(paths, profile);
    rotate_log_if_needed(&host, 16 * 1024 * 1024)?;
    let mut mirror = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(host)?;
    let _ = docker
        .exec(&profile.container_name, &["touch", VSCRIPT_RUNTIME_LOG])
        .await;
    let mut child = tokio::process::Command::new("docker")
        .args([
            "exec",
            &profile.container_name,
            "tail",
            "-F",
            CONSOLE_LOG_PATH,
            VSCRIPT_RUNTIME_LOG,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| Error::Other(format!("docker exec tail: {error}")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::Other("could not read the console stream".into()))?;
    let mut lines = BufReader::new(stdout).lines();
    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|error| Error::Other(error.to_string()))?
    {
        println!("{line}");
        writeln!(mirror, "{line}")?;
    }
    let status = child
        .wait()
        .await
        .map_err(|error| Error::Other(error.to_string()))?;
    if !status.success() {
        return Err(Error::Other(
            "the console log is not available; recreate the container to enable -condebug".into(),
        ));
    }
    Ok(())
}

async fn fs_read(profile: &ServerProfile, path: &str, tail: Option<usize>) -> Result<()> {
    let docker = docker_client()?;
    let path = container_path(path)?;
    let output = if let Some(tail) = tail {
        let tail = tail.max(1).to_string();
        docker
            .exec(&profile.container_name, &["tail", "-n", &tail, &path])
            .await?
    } else {
        docker
            .exec(&profile.container_name, &["cat", &path])
            .await?
    };
    print!("{output}");
    Ok(())
}

async fn fs_ls(profile: &ServerProfile, path: &str, json: bool) -> Result<()> {
    let docker = docker_client()?;
    let path = container_path(path)?;
    let output = docker
        .exec(
            &profile.container_name,
            &[
                "find",
                &path,
                "-maxdepth",
                "1",
                "-mindepth",
                "1",
                "-printf",
                "%y\\t%s\\t%p\\n",
            ],
        )
        .await?;
    let mut entries = Vec::new();
    for line in output.lines() {
        let mut parts = line.splitn(3, '\t');
        let kind = parts.next().unwrap_or("");
        let size = parts.next().and_then(|value| value.parse::<u64>().ok());
        let full = parts.next().unwrap_or("");
        let name = full.strip_prefix(&format!("{path}/")).unwrap_or(full);
        entries.push(serde_json::json!({
            "name": name,
            "path": full,
            "type": kind,
            "size": size,
        }));
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&entries).unwrap());
    } else {
        for entry in entries {
            println!(
                "{} {:>10} {}",
                entry["type"].as_str().unwrap_or("?"),
                entry["size"].as_u64().unwrap_or(0),
                entry["path"].as_str().unwrap_or("?")
            );
        }
    }
    Ok(())
}

async fn fs_write(profile: &ServerProfile, path: &str, from: &Path) -> Result<()> {
    let docker = docker_client()?;
    let path = container_path(path)?;
    docker
        .copy_to_container(from, &profile.container_name, &path)
        .await?;
    println!("wrote {} to {}", from.display(), path);
    Ok(())
}

async fn fs_delete(profile: &ServerProfile, path: &str, recursive: bool) -> Result<()> {
    let docker = docker_client()?;
    let path = container_delete_path(path)?;
    let flags = fs_delete_flags(recursive);
    docker
        .exec(&profile.container_name, &[flags[0], flags[1], &path])
        .await?;
    println!("deleted {path}");
    Ok(())
}

async fn fs_pull(profile: &ServerProfile, path: &str, to: &Path) -> Result<()> {
    let docker = docker_client()?;
    let path = container_path(path)?;
    docker
        .copy_from_container(&profile.container_name, &path, to)
        .await?;
    println!("pulled {} to {}", path, to.display());
    Ok(())
}

async fn with_sv_cheats<F, Fut, T>(profile: &ServerProfile, enabled: bool, run: F) -> Result<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    if !enabled {
        return run().await;
    }
    let previous = rcon::command(
        "127.0.0.1",
        profile.port,
        &profile.rcon_password,
        "sv_cheats",
    )
    .await
    .ok()
    .and_then(|reply| rcon::parse_cvar(&reply, "sv_cheats"))
    .unwrap_or_else(|| "0".to_string());
    rcon::command(
        "127.0.0.1",
        profile.port,
        &profile.rcon_password,
        "sv_cheats 1",
    )
    .await?;
    let result = run().await;
    let _ = rcon::command(
        "127.0.0.1",
        profile.port,
        &profile.rcon_password,
        &format!("sv_cheats {previous}"),
    )
    .await;
    result
}

async fn run_script(
    profile: &ServerProfile,
    file: Option<PathBuf>,
    code: Option<String>,
    code_base64: Option<String>,
    cheats: bool,
    return_expr: Option<String>,
) -> Result<()> {
    let code = match (code, code_base64) {
        (Some(_), Some(_)) => {
            return Err(Error::InvalidInput(
                "use only one of --code and --code-base64".into(),
            ));
        }
        (None, Some(encoded)) => Some(decode_script_base64(&encoded)?),
        (Some(code), None) => Some(normalize_inline_code(&code)),
        (None, None) => None,
    };
    let source = match (file, code) {
        (Some(path), None) => std::fs::read_to_string(&path).map_err(|error| {
            Error::InvalidInput(format!("cannot read {}: {error}", path.display()))
        })?,
        (None, Some(code)) => code,
        (Some(_), Some(_)) => {
            return Err(Error::InvalidInput(
                "use either --file or --code, not both".into(),
            ));
        }
        (None, None) => {
            return Err(Error::InvalidInput(
                "script run needs --file or --code".into(),
            ));
        }
    };
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = format!("serverbox_{stamp}.nut");
    let host = std::env::temp_dir().join(&name);
    std::fs::write(&host, script_source(&source, return_expr.as_deref()))?;
    let docker = docker_client()?;
    if !docker.exists(&profile.container_name).await {
        return Err(Error::NotFound(
            "the server container does not exist".into(),
        ));
    }
    let container_file = format!("{VSCRIPT_DIR}/{name}");
    docker
        .copy_to_container(&host, &profile.container_name, &container_file)
        .await?;

    let previous_cheats = if cheats {
        Some(
            rcon::command(
                "127.0.0.1",
                profile.port,
                &profile.rcon_password,
                "sv_cheats",
            )
            .await
            .ok()
            .and_then(|reply| rcon::parse_cvar(&reply, "sv_cheats"))
            .unwrap_or_else(|| "0".to_string()),
        )
    } else {
        None
    };
    if cheats {
        let _ = rcon::command(
            "127.0.0.1",
            profile.port,
            &profile.rcon_password,
            "sv_cheats 1",
        )
        .await;
    }
    let stem = name.trim_end_matches(".nut");
    let reply = rcon::command_strict(
        "127.0.0.1",
        profile.port,
        &profile.rcon_password,
        &format!("script_execute {stem}"),
    )
    .await;
    if let Some(previous) = previous_cheats {
        let _ = rcon::command(
            "127.0.0.1",
            profile.port,
            &profile.rcon_password,
            &format!("sv_cheats {previous}"),
        )
        .await;
    }
    let _ = docker
        .exec(&profile.container_name, &["rm", "-f", &container_file])
        .await;
    let _ = std::fs::remove_file(&host);

    let reply = reply?;
    if return_expr.is_some() {
        match script_result(&reply) {
            Some(value) => println!("{value}"),
            None => {
                return Err(Error::Rcon(format!(
                    "script ran but returned no value: {}",
                    reply.trim()
                )));
            }
        }
    } else if !reply.trim().is_empty() {
        println!("{}", reply.trim());
    } else {
        println!("script executed");
    }
    Ok(())
}

async fn wait_until(
    profile: &ServerProfile,
    until: Option<String>,
    until_log: Option<String>,
    timeout: u64,
    interval: u64,
) -> Result<()> {
    if until.is_some() == until_log.is_some() {
        return Err(Error::InvalidInput(
            "use exactly one of --until or --until-log".into(),
        ));
    }
    let docker = docker_client()?;
    if !docker.exists(&profile.container_name).await {
        return Err(Error::NotFound(
            "the server container does not exist".into(),
        ));
    }
    let address = format!("127.0.0.1:{}", profile.port).parse().unwrap();
    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        if let Some(pattern) = &until_log {
            let text = match docker.console_log(&profile.container_name, 1000).await {
                Ok(text) if !text.trim().is_empty() => text,
                _ => docker.logs(&profile.container_name, 1000).await?,
            };
            if text.contains(pattern) {
                println!("matched console text {pattern:?}");
                return Ok(());
            }
        } else if let Some(condition) = &until {
            let created = docker.exists(&profile.container_name).await;
            let state = if created {
                docker.state(&profile.container_name).await?
            } else {
                "not created".to_string()
            };
            let query = status::query(address).await;
            if wait_condition_matches(condition, &query, &state, created)? {
                println!("condition met: {condition}");
                return Ok(());
            }
        }
        if Instant::now() >= deadline {
            return Err(Error::Other(format!("wait timed out after {timeout}s")));
        }
        tokio::time::sleep(Duration::from_secs(interval.max(1))).await;
    }
}

async fn rcon_script(profile: &ServerProfile, file: &Path, interval: u64) -> Result<()> {
    let content = std::fs::read_to_string(file)
        .map_err(|error| Error::InvalidInput(format!("cannot read {}: {error}", file.display())))?;
    for line in content.lines() {
        let command = line.trim();
        if command.is_empty() || command.starts_with('#') {
            continue;
        }
        let reply =
            rcon::command_strict("127.0.0.1", profile.port, &profile.rcon_password, command)
                .await?;
        if !reply.trim().is_empty() {
            println!("{}", reply.trim());
        }
        tokio::time::sleep(Duration::from_millis(interval)).await;
    }
    Ok(())
}

async fn rcon_timeline(profile: &ServerProfile, steps: &[String]) -> Result<()> {
    let timeline = parse_timeline(steps)?;
    let start = Instant::now();
    for (at, command) in timeline {
        let target = start + Duration::from_secs(at);
        if let Some(delay) = target.checked_duration_since(Instant::now()) {
            tokio::time::sleep(delay).await;
        }
        let reply =
            rcon::command_strict("127.0.0.1", profile.port, &profile.rcon_password, &command)
                .await?;
        if !reply.trim().is_empty() {
            println!("{}", reply.trim());
        }
    }
    Ok(())
}

async fn addon_reload(profile: &ServerProfile, paths: &AppPaths) -> Result<()> {
    let docker = docker_client()?;
    docker.sync_full_addons_for_profile(profile, paths).await?;
    if !docker.exists(&profile.container_name).await {
        println!("addons synced; the server is not created");
        return Ok(());
    }
    if docker.state(&profile.container_name).await? != "running" {
        println!("addons synced; start the server to load them");
        return Ok(());
    }
    let map = rcon::netcon_map().await?;
    rcon::command_strict(
        "127.0.0.1",
        profile.port,
        &profile.rcon_password,
        &format!("changelevel {map}"),
    )
    .await?;
    println!("reloaded {map} with the new addon volume");
    Ok(())
}

async fn run(cli: Cli) -> Result<()> {
    tracing_subscriber::fmt().with_env_filter("warn").init();
    let paths = AppPaths::discover()?;
    let mut config = paths.load_config()?;
    if command_needs_profile(&cli.command) {
        let profiles = paths.profiles()?;
        if !profiles.is_empty() && !profiles.iter().any(|profile| profile.id == cli.profile) {
            return Err(Error::NotFound(format!(
                "profile '{}' not found; run server-list",
                cli.profile
            )));
        }
    }
    let mut profile = paths.load_profile(&cli.profile)?;
    let game_root_owned = cli
        .game_path
        .clone()
        .or_else(|| config.local_game_path.clone());
    let game_root = game_root_owned.as_deref();
    if command_needs_profile(&cli.command) {
        config::ensure_default_cfg(&paths, &profile)?;
        config::ensure_managed_cfg_lines(&paths, &profile)?;
        let tick = profile.tickrate;
        config::ensure_tick_preset(&paths, &mut profile, tick)?;
        config::ensure_default_motd(&paths, &profile)?;
        if let Ok(from_cfg) = config::apply_cfg_to_profile(&paths, &profile) {
            profile = from_cfg;
        } else {
            eprintln!(
                "Warning: could not read server.cfg; using saved profile values instead. Edit the file in the Config tab to see the error."
            );
        }
    }
    profile.map = catalog::normalize_map(&profile.map).to_string();

    match cli.command {
        Commands::Doctor {
            verify_clean,
            snapshot,
        } => {
            if verify_clean {
                verify_snapshot_clean(&profile, &paths, &snapshot).await?;
            } else {
                let docker = docker_client()?;
                println!("Docker ping: {}", docker.ping().await?);
                for container in docker.list_managed().await? {
                    println!("{container}");
                }
            }
        }
        Commands::List => {
            let docker = docker_client()?;
            for container in docker.list_managed().await? {
                println!("{container}");
            }
        }
        Commands::Pull => {
            let docker = docker_client()?;
            docker
                .pull_image(&config.image, |line| println!("{line}"))
                .await?;
            println!("image ready: {}", config.image);
        }
        Commands::Create => {
            let docker = docker_client()?;
            let id = docker.create_server(&profile, &paths).await?;
            println!("created container {id}");
            let report = docker
                .ensure_online(&profile, &paths, ONLINE_TIMEOUT, |msg| println!("{msg}"))
                .await?;
            println!("{report}");
            if report.online
                && let Err(error) = rcon::initialize_after_start(
                    "127.0.0.1",
                    profile.port,
                    &profile.rcon_password,
                    &profile.map,
                    &profile.hostname,
                    &profile.steam_group,
                    profile.motd_enabled,
                    profile.max_players,
                    profile.tickrate,
                )
                .await
            {
                eprintln!("Warning: server initialization failed: {error}");
            }
            start_playit_if_enabled(&docker, &profile).await;
            if report.online {
                println!("server ready");
            } else {
                eprintln!(
                    "Server did not start. Check that Steam is reachable, then start it again."
                );
                std::process::exit(1);
            }
        }
        Commands::Recreate => {
            let docker = docker_client()?;
            docker.remove_playit(&profile).await?;
            if docker.exists(&profile.container_name).await {
                docker.remove(&profile.container_name).await?;
            }
            docker.sync_addons_for_profile(&profile, &paths).await?;
            let id = docker.create_server(&profile, &paths).await?;
            println!("recreated container {id}");
            let report = docker
                .ensure_online(&profile, &paths, ONLINE_TIMEOUT, |msg| println!("{msg}"))
                .await?;
            println!("{report}");
            if report.online
                && let Err(error) = rcon::initialize_after_start(
                    "127.0.0.1",
                    profile.port,
                    &profile.rcon_password,
                    &profile.map,
                    &profile.hostname,
                    &profile.steam_group,
                    profile.motd_enabled,
                    profile.max_players,
                    profile.tickrate,
                )
                .await
            {
                eprintln!("Warning: server initialization failed: {error}");
            }
            start_playit_if_enabled(&docker, &profile).await;
            if report.online {
                println!("server ready");
            } else {
                eprintln!(
                    "Server did not start. Check that Steam is reachable, then start it again."
                );
                std::process::exit(1);
            }
        }
        Commands::Start => {
            let docker = docker_client()?;
            docker.sync_addons_for_profile(&profile, &paths).await?;
            recreate_if_stale(&docker, &profile, &paths).await?;
            let report = docker
                .ensure_online(&profile, &paths, ONLINE_TIMEOUT, |msg| println!("{msg}"))
                .await?;
            println!("{report}");
            if report.online
                && let Err(error) = rcon::initialize_after_start(
                    "127.0.0.1",
                    profile.port,
                    &profile.rcon_password,
                    &profile.map,
                    &profile.hostname,
                    &profile.steam_group,
                    profile.motd_enabled,
                    profile.max_players,
                    profile.tickrate,
                )
                .await
            {
                eprintln!("Warning: server started but initialization failed: {error}");
            }
            start_playit_if_enabled(&docker, &profile).await;
            if report.online {
                println!("started {}", profile.container_name);
            } else {
                eprintln!(
                    "Server did not start. Check that Steam is reachable, then start it again."
                );
                std::process::exit(1);
            }
        }
        Commands::Stop => {
            let docker = docker_client()?;
            docker.remove_playit(&profile).await?;
            docker.stop(&profile.container_name).await?;
            println!("stopped {}", profile.container_name);
        }
        Commands::Restart => {
            let docker = docker_client()?;
            docker.remove_playit(&profile).await?;
            let recreated = recreate_if_stale(&docker, &profile, &paths).await?;
            if !recreated && docker.exists(&profile.container_name).await {
                docker.stop(&profile.container_name).await?;
            }
            docker.sync_addons_for_profile(&profile, &paths).await?;
            let report = docker
                .ensure_online(&profile, &paths, ONLINE_TIMEOUT, |msg| println!("{msg}"))
                .await?;
            println!("{report}");
            if report.online
                && let Err(error) = rcon::initialize_after_start(
                    "127.0.0.1",
                    profile.port,
                    &profile.rcon_password,
                    &profile.map,
                    &profile.hostname,
                    &profile.steam_group,
                    profile.motd_enabled,
                    profile.max_players,
                    profile.tickrate,
                )
                .await
            {
                eprintln!("Warning: server restart initialization failed: {error}");
            }
            start_playit_if_enabled(&docker, &profile).await;
            if report.online {
                println!("restarted {}", profile.container_name);
            } else {
                eprintln!(
                    "Server did not start. Check that Steam is reachable, then start it again."
                );
                std::process::exit(1);
            }
        }
        Commands::Remove => {
            let docker = docker_client()?;
            docker.remove_playit(&profile).await?;
            docker.remove(&profile.container_name).await?;
            println!("removed {}", profile.container_name);
        }
        Commands::Status { pings, json } => {
            let docker = docker_client()?;
            let created = docker.exists(&profile.container_name).await;
            let state = if created {
                docker.state(&profile.container_name).await?
            } else {
                "not created".to_string()
            };
            let resources = if created {
                let limit_threads = docker
                    .cpu_limit_threads(&profile.container_name)
                    .await?
                    .unwrap_or_else(|| serverbox_core::cpu::allowed_threads_for(&profile));
                docker
                    .resource_stats(&profile.container_name, limit_threads)
                    .await?
            } else {
                Default::default()
            };
            let address = format!("127.0.0.1:{}", profile.port).parse().unwrap();
            let query = status::query(address).await;
            if json {
                let value = serde_json::json!({
                    "profile": profile.id,
                    "container": profile.container_name,
                    "created": created,
                    "state": state,
                    "map": query.map,
                    "players": query.players,
                    "max_players": query.max_players,
                    "cpu_percent": resources.cpu_percent,
                    "memory_mb": resources.memory_mb,
                    "memory_limit_mb": resources.memory_limit_mb,
                    "ping_ms": query.ping_ms,
                });
                println!("{}", serde_json::to_string_pretty(&value).unwrap());
            } else {
                println!("created: {created}, state: {state}");
                println!(
                    "map: {}, players: {:?}/{:?}",
                    query.map.as_deref().unwrap_or("n/a"),
                    query.players,
                    query.max_players
                );
                println!(
                    "cpu: {:?}%, ram: {:?} / {:?} MB",
                    resources.cpu_percent, resources.memory_mb, resources.memory_limit_mb
                );
            }
            if pings && !json {
                print_status_pings(&profile).await?;
            }
        }
        Commands::Addons {
            steam,
            restart,
            keep_extra,
        } => {
            let docker = docker_client()?;
            let server_addons = paths.addons_dir(&profile.id);
            let backups = paths.backups_dir(&profile.id);
            let report = if keep_extra {
                addons::sync_to_server_with_progress(
                    &steam,
                    &server_addons,
                    &backups,
                    |done, total| println!("progress: {done}/{total}"),
                )?
            } else {
                addons::sync_all(&steam, &server_addons, &backups, |done, total| {
                    println!("progress: {done}/{total}");
                })?
            };
            println!("{report}");
            if restart {
                let recreated = recreate_if_stale(&docker, &profile, &paths).await?;
                if !recreated && docker.exists(&profile.container_name).await {
                    docker.stop(&profile.container_name).await?;
                }
                if !recreated {
                    docker
                        .sync_full_addons_for_profile(&profile, &paths)
                        .await?;
                }
                let report = docker
                    .ensure_online(&profile, &paths, ONLINE_TIMEOUT, |msg| println!("{msg}"))
                    .await?;
                println!("{report}");
                if report.online
                    && let Err(error) = rcon::initialize_after_start(
                        "127.0.0.1",
                        profile.port,
                        &profile.rcon_password,
                        &profile.map,
                        &profile.hostname,
                        &profile.steam_group,
                        profile.motd_enabled,
                        profile.max_players,
                        profile.tickrate,
                    )
                    .await
                {
                    eprintln!("Warning: addon restart initialization failed: {error}");
                }
                start_playit_if_enabled(&docker, &profile).await;
                println!("server restarted");
            }
        }
        Commands::SyncEms => {
            let docker = docker_client()?;
            let Some(root) = game_root.filter(|root| root.is_dir()) else {
                return Err(Error::InvalidInput(
                    "game folder not found; pass --game-path or run config-set-game-path".into(),
                ));
            };
            let ems = addons::ems_dir_for_game_root(root);
            let backup = docker.sync_ems_volume(&profile, &paths, &ems).await?;
            println!("ems replaced from {}", ems.display());
            println!("backup: {}", backup.display());
        }
        Commands::DetectGame => match addons::detect_game_path() {
            Some(path) => println!("{}", path.display()),
            None => println!(
                "Game folder not found — please specify the path to Left 4 Dead 2 (--game-path or the Addons tab in the GUI)"
            ),
        },
        Commands::Maps { json } => {
            if let Some(root) = game_root
                && !root.is_dir()
            {
                eprintln!(
                    "Warning: game folder not found: {}; showing official maps only",
                    root.display()
                );
            }
            let maps = catalog::available_maps(game_root);
            if json {
                println!("{}", serde_json::to_string_pretty(&maps).unwrap());
            } else {
                for map in maps {
                    println!("{map}");
                }
            }
        }
        Commands::Modes => {
            for mode in catalog::modes() {
                println!("{mode}");
            }
        }
        Commands::Campaigns => {
            let server_addons = paths.addons_dir(&profile.id);
            let vpks = addons::mounted_vpk_paths(&server_addons);
            let mut titles = paths.load_titles();
            let cached: Vec<u64> = titles
                .keys()
                .filter_map(|id| id.parse::<u64>().ok())
                .collect();
            let ids: Vec<u64> = addons_ids(&vpks)
                .into_iter()
                .filter(|id| !cached.contains(id))
                .collect();
            let (fresh, _) = steam::published_titles_with_retry(&ids).await;
            for (id, title) in &fresh {
                titles.insert(id.to_string(), title.clone());
            }
            if !fresh.is_empty() {
                paths.save_titles(&titles)?;
            }
            for campaign in catalog::campaigns_from_vpks(&vpks, None, &titles) {
                println!("{} [{}]", campaign.title, campaign.id);
                for chapter in campaign.chapters {
                    println!("  {} — {}", chapter.map, chapter.label);
                }
            }
        }
        Commands::Difficulties => {
            for difficulty in catalog::difficulties() {
                println!("{difficulty}");
            }
        }
        Commands::AddonInstall { path } => {
            for path in path {
                let name = addons::install_addon(&path, &paths.addons_dir(&profile.id))?;
                println!("installed {name}");
            }
        }
        Commands::AddonList { json } => {
            let dir = paths.addons_dir(&profile.id);
            let entries = addons::server_addons(&dir)?;
            if json {
                let list: Vec<serde_json::Value> = entries
                    .iter()
                    .map(|entry| {
                        serde_json::json!({
                            "path": entry.path,
                            "enabled": entry.enabled,
                            "kind": addon_kind_label(addons::addon_kind(&dir, &entry.path)),
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&list).unwrap());
            } else {
                for entry in entries {
                    let tag = addon_kind_label(addons::addon_kind(&dir, &entry.path));
                    println!(
                        "{} {}{}",
                        if entry.enabled {
                            "enabled "
                        } else {
                            "disabled"
                        },
                        entry.path,
                        if tag.is_empty() {
                            String::new()
                        } else {
                            format!(" [{tag}]")
                        }
                    );
                }
            }
        }
        Commands::AddonSet { name, enabled } => {
            addons::set_addon_enabled(&paths.addons_dir(&profile.id), &name, enabled)?;
            println!("{name} -> {enabled}");
        }
        Commands::AddonCopy { names } => {
            let Some(root) = game_root.filter(|root| root.is_dir()) else {
                return Err(Error::InvalidInput(
                    "local game path is not configured; pass --game-path or run config-set-game-path"
                        .into(),
                ));
            };
            let count = addons::copy_selected_to_server_with_progress(
                root,
                &paths.addons_dir(&profile.id),
                &names,
                |done, total| println!("{done}/{total}"),
            )?;
            println!("copied {count} addons");
        }
        Commands::AddonDelete { names, all } => {
            let removed =
                addons::remove_addons_with_report(&paths.addons_dir(&profile.id), &names, all)?;
            println!("deleted {} addons", removed.len());
            if !removed.is_empty() {
                match docker_client() {
                    Ok(docker) => {
                        if docker.exists(&profile.container_name).await {
                            docker
                                .remove_addons_from_volume_for_profile(
                                    &profile, &paths, &removed, all,
                                )
                                .await?;
                            println!("removed them from the server volume");
                        }
                    }
                    Err(error) => {
                        eprintln!("Warning: could not clean the server volume: {error}");
                    }
                }
            }
        }
        Commands::AddonTitles { local } => {
            let mut ids: Vec<u64> = addons::server_addons(&paths.addons_dir(&profile.id))?
                .iter()
                .filter_map(|entry| {
                    entry
                        .path
                        .strip_prefix("workshop/")?
                        .trim_end_matches(".vpk")
                        .parse::<u64>()
                        .ok()
                })
                .collect();
            if local {
                let Some(root) = game_root.filter(|root| root.is_dir()) else {
                    return Err(Error::InvalidInput(
                        "local game path is not configured; pass --game-path or run config-set-game-path".into(),
                    ));
                };
                for entry in addons::local_addons(root)? {
                    if let Some(id) = entry
                        .path
                        .strip_prefix("workshop/")
                        .and_then(|name| name.trim_end_matches(".vpk").parse::<u64>().ok())
                    {
                        ids.push(id);
                    }
                }
            }
            ids.sort_unstable();
            ids.dedup();
            let (titles, failed) = steam::published_titles_with_retry(&ids).await;
            let mut all = paths.load_titles();
            for (id, title) in &titles {
                println!("{id}: {title}");
                all.insert(id.to_string(), title.clone());
            }
            if !all.is_empty() {
                paths.save_titles(&all)?;
            }
            if !failed.is_empty() {
                eprintln!("Could not resolve {} Workshop titles", failed.len());
            }
        }
        Commands::CfgList => {
            for name in paths.cfg_files(&profile.id)? {
                println!("{name}");
            }
        }
        Commands::CfgRead { name } => {
            println!(
                "{}",
                config::read_text(&paths.cfg_dir(&profile.id).join(name))?
            );
        }
        Commands::CfgWrite { name, from, apply } => {
            let text = config::read_text(&from)?;
            let target = paths.cfg_dir(&profile.id).join(&name);
            config::write_text(&target, &text)?;
            if name.eq_ignore_ascii_case("server.cfg")
                && let Ok(updated) = config::apply_cfg_to_profile(&paths, &profile)
            {
                profile = updated;
                paths.save_profile(&profile)?;
            }
            println!("wrote {}", target.display());
            if apply {
                let docker = docker_client()?;
                docker.sync_addons_for_profile(&profile, &paths).await?;
                let state = if docker.exists(&profile.container_name).await {
                    docker.state(&profile.container_name).await?
                } else {
                    "not created".to_string()
                };
                if state == "running"
                    && name.to_ascii_lowercase().ends_with(".cfg")
                    && !profile.rcon_password.is_empty()
                {
                    let reply = rcon::command(
                        "127.0.0.1",
                        profile.port,
                        &profile.rcon_password,
                        &format!("exec {name}"),
                    )
                    .await?;
                    println!("applied live: {reply}");
                } else {
                    println!("file saved; it will be loaded on the next start");
                }
            }
        }
        Commands::MotdImages => {
            for name in config::motd_images(&paths, &profile.id)? {
                println!("{name}");
            }
        }
        Commands::MotdImageAdd { from } => {
            let name = config::add_motd_image(&paths, &profile.id, &from)?;
            println!("uploaded {name}");
        }
        Commands::MotdImageDelete { name } => {
            config::delete_motd_image(&paths, &profile.id, &name)?;
            println!("deleted {name}");
        }
        Commands::ServerSetMotd { enabled } => {
            profile.motd_enabled = enabled;
            paths.save_profile(&profile)?;
            config::sync_cfg_from_profile(&paths, &profile)?;
            println!("MOTD {} for {}", enabled, profile.id);
        }
        Commands::Preset { tickrate } => {
            if tickrate != 30 && tickrate != 100 {
                return Err(Error::InvalidInput(
                    "only 30 and 100 tick presets are supported".into(),
                ));
            }
            config::apply_tick_preset(&paths, &mut profile, tickrate)?;
            paths.save_profile(&profile)?;
            if tickrate == 100 && !tickrate::is_100tick_installed(&paths, &profile.id) {
                println!(
                    "note: 100 tick components are not installed; run install100-tick-components (the server runs at 30 tick until then)"
                );
            }
            println!("{tickrate} tick preset applied — recreate the container to apply");
        }
        Commands::Install100TickComponents => {
            let report = serverbox_core::tickrate::install_100tick_components(
                &paths,
                &profile.id,
                |done, total, msg| println!("[{done}/{total}] {msg}"),
            )
            .await?;
            println!(
                "installed: {}, {}, {}, {}, {}, {}, {}",
                report.metamod,
                report.sourcemod,
                report.l4dtoolz,
                report.vomit_fix,
                report.tickrate_fixes,
                report.npc_manager,
                report.crash_fix
            );
            if profile.tickrate == 100 {
                config::apply_tick_preset(&paths, &mut profile, 100)?;
                paths.save_profile(&profile)?;
            }
            println!("Restart the server to load the new components.");
        }
        Commands::Remove100TickComponents => {
            tickrate::remove_100tick_components(&paths, &profile.id)?;
            profile.tickrate = 30;
            profile.extra_args = config::set_tickrate_arg(&profile.extra_args, 30);
            config::apply_tick_preset(&paths, &mut profile, 30)?;
            paths.save_profile(&profile)?;
            println!("removed 100 tick components; preset reset to 30 tick");
        }
        Commands::Profile { json } => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&profile)
                        .map_err(|e| Error::Config(e.to_string()))?
                );
            } else {
                println!(
                    "{}",
                    toml::to_string_pretty(&profile).map_err(|e| Error::Config(e.to_string()))?
                );
            }
        }
        Commands::ServerList => {
            for profile in paths.profiles()? {
                println!("{} — {} :{}", profile.id, profile.hostname, profile.port);
            }
        }
        Commands::ServerCreate { hostname } => {
            let mut created = paths.create_profile()?;
            if let Some(hostname) = hostname {
                let hostname = hostname.trim();
                if hostname.is_empty() {
                    return Err(Error::InvalidInput("hostname must not be empty".into()));
                }
                created.hostname = hostname.to_string();
                paths.save_profile(&created)?;
            }
            println!("created {} (port {})", created.id, created.port);
        }
        Commands::ServerDelete { id } => {
            paths.delete_profile(&id)?;
            println!("deleted profile {id}");
        }
        Commands::ServerSetPort { port } => {
            config::validate_game_port(port)?;
            profile.port = port;
            paths.save_profile(&profile)?;
            println!("{} port = {port}", profile.id);
        }
        Commands::ServerSetHostname { hostname } => {
            let hostname = hostname.trim();
            if hostname.is_empty() {
                return Err(Error::InvalidInput("hostname must not be empty".into()));
            }
            profile.hostname = hostname.to_string();
            save_profile_and_cfg(&paths, &profile)?;
            println!("{} hostname = {hostname}", profile.id);
        }
        Commands::ServerSetMap { map } => {
            profile.map = catalog::normalize_map(map.trim()).to_string();
            paths.save_profile(&profile)?;
            println!(
                "{} map = {}; recreate or restart the container to apply it",
                profile.id, profile.map
            );
        }
        Commands::ServerSetMode { mode } => {
            profile.game_mode = validate_mode(&mode)?;
            save_profile_and_cfg(&paths, &profile)?;
            println!("{} mode = {}", profile.id, profile.game_mode);
        }
        Commands::ServerSetDifficulty { difficulty } => {
            let difficulty = validate_difficulty(&difficulty)?;
            if !catalog::difficulty_allowed(&profile.game_mode) {
                return Err(Error::InvalidInput(
                    "difficulty is not used by versus or scavenge".into(),
                ));
            }
            profile.difficulty = difficulty;
            save_profile_and_cfg(&paths, &profile)?;
            println!("{} difficulty = {}", profile.id, profile.difficulty);
        }
        Commands::ServerSetMaxPlayers { max_players } => {
            let max_players = validate_max_players(max_players)?;
            profile.max_players = max_players;
            save_profile_and_cfg(&paths, &profile)?;
            println!("{} max players = {max_players}", profile.id);
        }
        Commands::ServerSetContainerName { name, remove_old } => {
            let name = validate_container_name(&name)?;
            let old = profile.container_name.clone();
            profile.container_name = name.clone();
            paths.save_profile(&profile)?;
            println!(
                "{} container name = {name}; recreate the container",
                profile.id
            );
            if old != name {
                if remove_old {
                    let docker = docker_client()?;
                    if docker.exists(&old).await {
                        let mut old_profile = profile.clone();
                        old_profile.container_name = old.clone();
                        docker.remove_playit(&old_profile).await?;
                        docker.remove(&old).await?;
                        println!("removed old container {old}");
                    } else {
                        println!("old container {old} does not exist");
                    }
                } else {
                    let docker = docker_client()?;
                    if docker.exists(&old).await {
                        println!(
                            "old container {old} still exists; remove it explicitly when ready"
                        );
                    } else {
                        println!("no existing container named {old}");
                    }
                }
            }
        }
        Commands::ServerSetDisk { gb } => {
            if !(10..=80).contains(&gb) {
                return Err(Error::InvalidInput(
                    "disk size must be between 10 and 80 GB".into(),
                ));
            }
            profile.disk_gb = gb;
            paths.save_profile(&profile)?;
            println!(
                "{} disk = {gb} GB; recreate the container to apply it",
                profile.id
            );
        }
        Commands::ServerSetCpuset { cpus } => {
            profile.cpu_set = normalize_cpuset_for_profile(&profile, &cpus)?;
            if profile.cpu_set.is_empty() {
                println!("{} CPU affinity = auto", profile.id);
            } else {
                println!(
                    "{} CPU affinity = {}; recreate the container to apply it",
                    profile.id, profile.cpu_set
                );
            }
            paths.save_profile(&profile)?;
        }
        Commands::ServerSetSteamGroup { id, clear } => {
            if clear && id.is_some() {
                return Err(Error::InvalidInput(
                    "use either --id or --clear, not both".into(),
                ));
            }
            if clear {
                profile.steam_group.clear();
                paths.save_profile(&profile)?;
                println!("{} Steam group cleared", profile.id);
            } else {
                let Some(id) = id else {
                    return Err(Error::InvalidInput("pass --id <group> or --clear".into()));
                };
                let id = id.trim();
                if id.is_empty() {
                    return Err(Error::InvalidInput(
                        "group id must not be empty; use --clear to remove it".into(),
                    ));
                }
                profile.steam_group = id.to_string();
                paths.save_profile(&profile)?;
                println!("{} Steam group = {id}", profile.id);
            }
        }
        Commands::ServerSetGslt { token, clear } => {
            if clear && token.is_some() {
                return Err(Error::InvalidInput(
                    "use either --token or --clear, not both".into(),
                ));
            }
            if clear {
                profile.gslt.clear();
                paths.save_profile(&profile)?;
                println!("{} GSLT cleared", profile.id);
            } else {
                let Some(token) = token else {
                    return Err(Error::InvalidInput(
                        "pass --token <token> or --clear".into(),
                    ));
                };
                let token = token.trim();
                if token.is_empty() {
                    return Err(Error::InvalidInput(
                        "GSLT must not be empty; use --clear to remove it".into(),
                    ));
                }
                profile.gslt = token.to_string();
                paths.save_profile(&profile)?;
                println!(
                    "{} GSLT saved; recreate the container to apply it",
                    profile.id
                );
            }
        }
        Commands::ServerUseLive => {
            let address = format!("127.0.0.1:{}", profile.port).parse().unwrap();
            let query = status::query(address).await;
            let Some(map) = query.map else {
                return Err(Error::InvalidInput(
                    "the server is not answering A2S; start it first".into(),
                ));
            };
            profile.map = catalog::normalize_map(&map).to_string();
            if let Ok(reply) = rcon::command(
                "127.0.0.1",
                profile.port,
                &profile.rcon_password,
                "sm_cvar mp_gamemode",
            )
            .await
                && let Some(mode) = rcon::parse_sm_cvar_string(&reply)
            {
                profile.game_mode = validate_mode(&mode)?;
            }
            if let Ok(reply) = rcon::command(
                "127.0.0.1",
                profile.port,
                &profile.rcon_password,
                "sm_cvar z_difficulty",
            )
            .await
                && let Some(difficulty) = rcon::parse_sm_cvar_string(&reply)
            {
                profile.difficulty = validate_difficulty(&difficulty)?;
            }
            save_profile_and_cfg(&paths, &profile)?;
            println!(
                "{} live values saved: map={}, mode={}, difficulty={}",
                profile.id, profile.map, profile.game_mode, profile.difficulty
            );
        }

        Commands::ServerSetArgs { args } => {
            profile.extra_args = args.join(" ");
            paths.save_profile(&profile)?;
            println!("launch args saved for {}", profile.id);
        }
        Commands::ServerSetRcon { password } => {
            profile.rcon_password = password;
            paths.save_profile(&profile)?;
            config::sync_cfg_from_profile(&paths, &profile)?;
            println!("RCON password saved for {}", profile.id);
        }
        Commands::ApplyResources => {
            let docker = docker_client()?;
            docker
                .update_resources(
                    &profile.container_name,
                    profile.memory_mb,
                    profile.cpu_cores,
                )
                .await?;
            println!(
                "applied {} MB / {} cores",
                profile.memory_mb, profile.cpu_cores
            );
        }
        Commands::ServerSetResources {
            memory_mb,
            cpu_cores,
        } => {
            if !(1024..=4608).contains(&memory_mb) {
                return Err(Error::InvalidInput(
                    "memory_mb must be between 1024 and 4608".into(),
                ));
            }
            if !(1..=2).contains(&cpu_cores) {
                return Err(Error::InvalidInput("cpu_cores must be 1 or 2".into()));
            }
            profile.memory_mb = memory_mb;
            profile.cpu_cores = cpu_cores;
            paths.save_profile(&profile)?;
            println!("{}: {memory_mb} MB RAM, {cpu_cores} CPU cores", profile.id);
        }
        Commands::ConfigShow => {
            println!(
                "{}",
                toml::to_string_pretty(&config).map_err(|e| Error::Config(e.to_string()))?
            );
        }
        Commands::ConfigSetImage { image } => {
            let image = image.trim();
            if image.is_empty() {
                return Err(Error::InvalidInput("image must not be empty".into()));
            }
            config.image = image.to_string();
            paths.save_config(&config)?;
            println!("image = {image}; recreate the container to apply it");
        }
        Commands::ConfigSetGamePath { path, clear } => {
            if clear && path.is_some() {
                return Err(Error::InvalidInput(
                    "use either --path or --clear, not both".into(),
                ));
            }
            if clear {
                config.local_game_path = None;
                paths.save_config(&config)?;
                println!("local game folder cleared");
            } else {
                let Some(path) = path else {
                    return Err(Error::InvalidInput(
                        "pass --path <folder> or --clear".into(),
                    ));
                };
                if !path.is_dir() {
                    return Err(Error::InvalidInput(format!(
                        "game folder not found: {}",
                        path.display()
                    )));
                }
                config.local_game_path = Some(path.clone());
                paths.save_config(&config)?;
                println!("local game folder = {}", path.display());
            }
        }
        Commands::ConfigSetDataDir { path, reset } => {
            if reset && path.is_some() {
                return Err(Error::InvalidInput(
                    "use either --path or --reset, not both".into(),
                ));
            }
            let target = if reset {
                AppPaths::default_base_root()?.join("data")
            } else {
                let Some(path) = path else {
                    return Err(Error::InvalidInput(
                        "pass --path <empty folder> or --reset".into(),
                    ));
                };
                path
            };
            if let Ok(docker) = docker_client()
                && let Ok(containers) = docker.list_managed().await
                && containers
                    .iter()
                    .any(|container| container.state == "running")
            {
                return Err(Error::InvalidInput(
                    "stop the server before moving the data folder".into(),
                ));
            }
            let mut last_emit = Instant::now() - Duration::from_millis(200);
            let mut last_percent = None;
            println!("Moving data folder...");
            let new_paths = paths.relocate_data_root_with_progress(&target, |progress| {
                let now = Instant::now();
                let percent = progress.percent();
                let final_step = progress.files_done == progress.files_total;
                if final_step
                    || (last_percent != Some(percent)
                        && now.duration_since(last_emit) >= Duration::from_millis(100))
                {
                    last_emit = now;
                    last_percent = Some(percent);
                    println!("{}", config::format_data_relocation_progress(&progress));
                }
            })?;
            println!("data folder = {}", new_paths.root.display());
            println!(
                "profiles, servers, addons, cfg and logs now live in {}",
                new_paths.root.display()
            );
        }
        Commands::DockerStart => {
            serverbox_core::docker::launch_desktop()?;
            println!("Docker Desktop launched");
        }
        Commands::ImageCheck => {
            let docker = docker_client()?;
            let before = docker.image_id(&config.image).await?;
            docker
                .pull_image(&config.image, |line| println!("{line}"))
                .await?;
            let after = docker.image_id(&config.image).await?;
            println!(
                "{}",
                image_update_label(before.as_deref(), after.as_deref())
            );
        }
        Commands::Info => {
            println!("version: {}", serverbox_core::VERSION);
            println!("repository: {}", serverbox_core::REPOSITORY);
            println!("data: {}", paths.root.display());
            println!("image: {}", config.image);
            println!(
                "game path: {}",
                config
                    .local_game_path
                    .as_deref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "not set".to_string())
            );
            match docker_client() {
                Ok(docker) => println!("docker: {}", docker.ping().await?),
                Err(error) => println!("docker: offline ({error})"),
            }
            for source in serverbox_core::DOWNLOAD_SOURCES {
                println!(
                    "source: {} — {}{}",
                    source.name,
                    source.url,
                    if source.license.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", source.license)
                    }
                );
            }
        }
        Commands::Logs { command } => match command {
            LogsCommand::Tail { lines, since } => {
                logs_tail(&profile, &paths, lines, since.as_deref()).await?
            }
            LogsCommand::Follow => logs_follow(&profile, &paths).await?,
            LogsCommand::Capture => {
                run_script(
                    &profile,
                    None,
                    Some(runtime_capture_code()),
                    None,
                    true,
                    None,
                )
                .await?;
                println!(
                    "installed VScript printl capture; logs tail/grep now include ems/serverbox.log"
                );
            }
            LogsCommand::Grep {
                pattern,
                tail,
                ignore_case,
            } => logs_grep(&profile, &paths, &pattern, tail, ignore_case).await?,
            LogsCommand::Crashes { list, name } => {
                logs_crashes(&profile, &paths, list, name.as_deref())?
            }
        },
        Commands::Fs { command } => match command {
            FsCommand::Read { path, tail } => fs_read(&profile, &path, tail).await?,
            FsCommand::Ls { path, json } => fs_ls(&profile, &path, json).await?,
            FsCommand::Write { path, from } => fs_write(&profile, &path, &from).await?,
            FsCommand::Pull { path, to } => fs_pull(&profile, &path, &to).await?,
            FsCommand::Push { from, to } => fs_write(&profile, &to, &from).await?,
            FsCommand::Delete { path, recursive } => fs_delete(&profile, &path, recursive).await?,
        },
        Commands::ScriptRun {
            file,
            code,
            code_base64,
            cheats,
            return_expr,
        } => run_script(&profile, file, code, code_base64, cheats, return_expr).await?,
        Commands::Wait {
            until,
            until_log,
            timeout,
            interval,
        } => wait_until(&profile, until, until_log, timeout, interval).await?,
        Commands::RconScript {
            file,
            interval,
            cheats,
        } => with_sv_cheats(&profile, cheats, || rcon_script(&profile, &file, interval)).await?,
        Commands::RconAt { step, cheats } => {
            with_sv_cheats(&profile, cheats, || rcon_timeline(&profile, &step)).await?
        }
        Commands::AddonReload => addon_reload(&profile, &paths).await?,
        Commands::Snapshot { command } => match command {
            SnapshotCommand::Save { name } => save_snapshot(&profile, &paths, &name).await?,
            SnapshotCommand::Diff { name } => snapshot_diff(&profile, &paths, &name).await?,
            SnapshotCommand::Restore { name, force } => {
                restore_snapshot(&profile, &paths, &name, force).await?
            }
        },
        Commands::Session { command } => match command {
            SessionCommand::Start {
                map,
                mode,
                cheats,
                addons,
            } => session_start(&profile, &paths, game_root, map, mode, cheats, addons).await?,
            SessionCommand::Stop { restore } => session_stop(&profile, &paths, restore).await?,
        },
        Commands::Client { command } => match command {
            ClientCommand::Connect {
                wait_players,
                timeout,
            } => client_connect(&profile, wait_players, timeout).await?,
            ClientCommand::Status { json } => client_status(&profile, json).await?,
            ClientCommand::Disconnect { graceful } => client_disconnect(graceful)?,
        },
        Commands::Rcon { command, cheats } => {
            let response = with_sv_cheats(&profile, cheats, || async {
                rcon::command_strict("127.0.0.1", profile.port, &profile.rcon_password, &command)
                    .await
            })
            .await?;
            println!("{response}");
        }
        Commands::PlayitConnect => {
            let code = playit::generate_claim_code()?;
            let url = playit::claim_url(&code)?;
            println!("Approve this agent in your browser:\n{url}");
            open_browser(&url);
            let cancel = AtomicBool::new(false);
            let secret =
                playit::wait_for_claim(&code, &cancel, |message| println!("{message}")).await?;
            profile.playit_secret = secret;
            profile.playit_enabled = true;
            paths.save_profile(&profile)?;
            println!("playit connected; the tunnel starts with the server");
            match docker_client() {
                Ok(docker) => start_playit_if_enabled(&docker, &profile).await,
                Err(error) => eprintln!("Warning: {error}"),
            }
        }
        Commands::PlayitKey { key } => {
            if !playit::secret_looks_valid(&key) {
                return Err(Error::InvalidInput(
                    "the playit agent key must be the hex key generated on playit.gg".into(),
                ));
            }
            profile.playit_secret = key.trim().to_string();
            profile.playit_enabled = true;
            paths.save_profile(&profile)?;
            println!(
                "playit key saved for {}; the tunnel starts with the server",
                profile.id
            );
            match docker_client() {
                Ok(docker) => start_playit_if_enabled(&docker, &profile).await,
                Err(error) => eprintln!("Warning: {error}"),
            }
        }
        Commands::PlayitStatus => {
            let docker = docker_client()?;
            let state = docker.playit_state(&profile).await?;
            println!(
                "playit: {}, key: {}, relay: {state}",
                if profile.playit_enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                if playit::secret_looks_valid(&profile.playit_secret) {
                    "saved"
                } else {
                    "missing"
                }
            );
            if playit::secret_looks_valid(&profile.playit_secret) {
                match playit::fetch_status(&profile.playit_secret).await {
                    Ok(agent) => {
                        println!(
                            "plan: {}",
                            if agent.has_premium { "Premium" } else { "Free" }
                        );
                        match playit::preferred_tunnel(&agent.tunnels) {
                            Some(tunnel) => {
                                let public = playit::ipv4_address(&tunnel.address)
                                    .unwrap_or_else(|| tunnel.address.clone());
                                println!("tunnel: {} — connect {}", tunnel.name, public);
                                if let (Some(ip), Some(port)) =
                                    (&tunnel.local_ip, tunnel.local_port)
                                {
                                    println!("tunnel local target: {ip}:{port}");
                                }
                                if let Some(problem) =
                                    playit::tunnel_target_problem(tunnel, profile.port)
                                {
                                    eprintln!("Warning: {problem}");
                                }
                            }
                            None => println!(
                                "no enabled UDP tunnel; create one at {}",
                                playit::DASHBOARD_URL
                            ),
                        }
                    }
                    Err(error) => println!("cannot read tunnels: {error}"),
                }
            }
        }
        Commands::PlayitStart => {
            let docker = docker_client()?;
            docker.ensure_playit(&profile).await?;
            println!("internet relay started");
            match playit::fetch_tunnels(&profile.playit_secret).await {
                Ok(tunnels) => match playit::preferred_tunnel(&tunnels) {
                    Some(tunnel) => {
                        let public = playit::ipv4_address(&tunnel.address)
                            .unwrap_or_else(|| tunnel.address.clone());
                        println!("tunnel online: connect {public}");
                        if let Some(problem) = playit::tunnel_target_problem(tunnel, profile.port) {
                            eprintln!("Warning: {problem}");
                        }
                    }
                    None => println!(
                        "no UDP tunnel yet; create one for this server at {}",
                        playit::DASHBOARD_URL
                    ),
                },
                Err(error) => {
                    eprintln!("Warning: playit did not accept the key yet: {error}");
                }
            }
        }
        Commands::PlayitStop => {
            let docker = docker_client()?;
            docker.remove_playit(&profile).await?;
            println!("internet tunnel stopped");
        }
        Commands::PlayitEnable => {
            if !playit::secret_looks_valid(&profile.playit_secret) {
                return Err(Error::InvalidInput(
                    "save a playit agent key first with playit-key or playit-connect".into(),
                ));
            }
            profile.playit_enabled = true;
            paths.save_profile(&profile)?;
            println!(
                "playit enabled for {}; the tunnel starts with the server",
                profile.id
            );
            match docker_client() {
                Ok(docker) => {
                    if docker.exists(&profile.container_name).await
                        && docker.state(&profile.container_name).await? == "running"
                    {
                        docker.ensure_playit(&profile).await?;
                        println!("internet relay started");
                    }
                }
                Err(error) => eprintln!("Warning: {error}"),
            }
        }
        Commands::PlayitDisable => {
            profile.playit_enabled = false;
            paths.save_profile(&profile)?;
            match docker_client() {
                Ok(docker) => docker.remove_playit(&profile).await?,
                Err(error) => eprintln!("Warning: {error}"),
            }
            println!("playit disabled for {}; the key is kept", profile.id);
        }
        Commands::PlayitDisconnect => {
            let docker = docker_client()?;
            docker.remove_playit(&profile).await?;
            profile.playit_secret.clear();
            profile.playit_enabled = false;
            paths.save_profile(&profile)?;
            println!("playit disconnected for {}", profile.id);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        Cli, Commands, LogsCommand, command_needs_profile, container_delete_path, container_path,
        decode_script_base64, diff_manifests, fs_delete_flags, hash_bytes, image_update_label,
        normalize_cpuset_for_profile, normalize_inline_code, parse_cheats, parse_tasklist_pid,
        parse_timeline, runtime_capture_code, script_result, script_source, tail_lines,
        validate_container_name, validate_difficulty, validate_max_players, validate_mode,
        wait_condition_matches,
    };
    use clap::Parser;
    use serverbox_core::config::ServerProfile;

    #[test]
    fn parses_status_command_with_profile() {
        let cli = Cli::try_parse_from(["serverbox-cli", "--profile", "p1", "status"]).unwrap();
        assert_eq!(cli.profile, "p1");
        assert!(matches!(cli.command, Commands::Status { pings: false, .. }));
    }

    #[test]
    fn parses_logs_crashes_command() {
        let cli = Cli::try_parse_from(["serverbox-cli", "logs", "crashes"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Logs {
                command: LogsCommand::Crashes {
                    list: false,
                    name: None
                }
            }
        ));
        let cli = Cli::try_parse_from(["serverbox-cli", "logs", "crashes", "--list"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Logs {
                command: LogsCommand::Crashes { list: true, .. }
            }
        ));
        let cli = Cli::try_parse_from([
            "serverbox-cli",
            "logs",
            "crashes",
            "--name",
            "crash-20261219-173707.log",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Commands::Logs {
                command: LogsCommand::Crashes { name: Some(name), .. }
            } if name == "crash-20261219-173707.log"
        ));
    }

    #[test]
    fn parses_server_set_port() {
        let cli =
            Cli::try_parse_from(["serverbox-cli", "server-set-port", "--port", "27016"]).unwrap();
        match cli.command {
            Commands::ServerSetPort { port } => assert_eq!(port, 27016),
            _ => panic!("wrong command"),
        }
    }

    #[test]
    fn parses_playit_commands() {
        let cli = Cli::try_parse_from(["serverbox-cli", "playit-key", "--key", "0123456789abcdef"])
            .unwrap();
        match cli.command {
            Commands::PlayitKey { key } => assert_eq!(key, "0123456789abcdef"),
            _ => panic!("wrong command"),
        }
        assert!(matches!(
            Cli::try_parse_from(["serverbox-cli", "playit-connect"])
                .unwrap()
                .command,
            Commands::PlayitConnect
        ));
        assert!(matches!(
            Cli::try_parse_from(["serverbox-cli", "playit-status"])
                .unwrap()
                .command,
            Commands::PlayitStatus
        ));
        assert!(matches!(
            Cli::try_parse_from(["serverbox-cli", "playit-enable"])
                .unwrap()
                .command,
            Commands::PlayitEnable
        ));
        assert!(matches!(
            Cli::try_parse_from(["serverbox-cli", "playit-disable"])
                .unwrap()
                .command,
            Commands::PlayitDisable
        ));
    }

    #[test]
    fn parses_quick_settings_and_server_identity() {
        let cli = Cli::try_parse_from([
            "serverbox-cli",
            "server-set-hostname",
            "--hostname",
            "My server",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Commands::ServerSetHostname { hostname } if hostname == "My server"
        ));

        let cli = Cli::try_parse_from(["serverbox-cli", "server-set-map", "--map", "c1m1_hotel"])
            .unwrap();
        assert!(matches!(
            cli.command,
            Commands::ServerSetMap { map } if map == "c1m1_hotel"
        ));

        let cli =
            Cli::try_parse_from(["serverbox-cli", "server-set-mode", "--mode", "versus"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::ServerSetMode { mode } if mode == "versus"
        ));

        let cli = Cli::try_parse_from([
            "serverbox-cli",
            "server-set-difficulty",
            "--difficulty",
            "hard",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Commands::ServerSetDifficulty { difficulty } if difficulty == "hard"
        ));

        let cli = Cli::try_parse_from([
            "serverbox-cli",
            "server-set-max-players",
            "--max-players",
            "8",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Commands::ServerSetMaxPlayers { max_players: 8 }
        ));

        let cli = Cli::try_parse_from([
            "serverbox-cli",
            "server-set-container-name",
            "--name",
            "l4d2-main",
            "--remove-old",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Commands::ServerSetContainerName { name, remove_old: true } if name == "l4d2-main"
        ));
    }

    #[test]
    fn parses_resource_config_and_diagnostics() {
        for args in [
            vec!["serverbox-cli", "server-set-disk", "--gb", "40"],
            vec!["serverbox-cli", "server-set-cpuset", "--cpus", "auto"],
            vec!["serverbox-cli", "server-set-steam-group", "--id", "123"],
            vec!["serverbox-cli", "server-set-steam-group", "--clear"],
            vec!["serverbox-cli", "server-set-gslt", "--token", "abc"],
            vec!["serverbox-cli", "server-set-gslt", "--clear"],
            vec!["serverbox-cli", "server-create", "--hostname", "CLI Test"],
            vec!["serverbox-cli", "server-use-live"],
            vec![
                "serverbox-cli",
                "cfg-write",
                "--name",
                "server.cfg",
                "--from",
                "my.cfg",
                "--apply",
            ],
            vec!["serverbox-cli", "config-show"],
            vec![
                "serverbox-cli",
                "config-set-image",
                "--image",
                "left4devops/l4d2",
            ],
            vec![
                "serverbox-cli",
                "config-set-game-path",
                "--path",
                "C:\\L4D2",
            ],
            vec![
                "serverbox-cli",
                "config-set-data-dir",
                "--path",
                "D:\\L4D2ServerBox",
            ],
            vec!["serverbox-cli", "config-set-data-dir", "--reset"],
            vec!["serverbox-cli", "docker-start"],
            vec!["serverbox-cli", "image-check"],
            vec!["serverbox-cli", "recreate"],
            vec!["serverbox-cli", "info"],
            vec!["serverbox-cli", "status", "--pings"],
        ] {
            assert!(
                Cli::try_parse_from(args).is_ok(),
                "failed to parse a new CLI command"
            );
        }
    }

    #[test]
    fn parses_addon_batch_flags() {
        let cli = Cli::try_parse_from([
            "serverbox-cli",
            "addons",
            "--steam",
            "C:\\L4D2",
            "--keep-extra",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Commands::Addons {
                keep_extra: true,
                ..
            }
        ));

        let cli = Cli::try_parse_from([
            "serverbox-cli",
            "addon-install",
            "--path",
            "a.vpk",
            "--path",
            "b.vpk",
        ])
        .unwrap();
        match cli.command {
            Commands::AddonInstall { path } => assert_eq!(path.len(), 2),
            _ => panic!("wrong command"),
        }

        let cli = Cli::try_parse_from(["serverbox-cli", "addon-titles", "--local"]).unwrap();
        assert!(matches!(cli.command, Commands::AddonTitles { local: true }));
    }

    #[test]
    fn profile_less_commands_do_not_require_a_profile() {
        assert!(!command_needs_profile(&Commands::Doctor {
            verify_clean: false,
            snapshot: "clean".into()
        }));
        assert!(!command_needs_profile(&Commands::ServerCreate {
            hostname: None
        }));
        assert!(!command_needs_profile(&Commands::ConfigShow));
        assert!(!command_needs_profile(&Commands::ConfigSetDataDir {
            path: None,
            reset: true,
        }));
        assert!(!command_needs_profile(&Commands::ServerDelete {
            id: "old".into()
        }));
        assert!(command_needs_profile(&Commands::Status {
            pings: false,
            json: false
        }));
        assert!(command_needs_profile(&Commands::ServerSetPort {
            port: 27016
        }));
    }

    #[test]
    fn mode_and_difficulty_validation_is_case_insensitive() {
        assert_eq!(validate_mode("CoOp").unwrap(), "coop");
        assert_eq!(validate_mode("VERSUS").unwrap(), "versus");
        assert!(validate_mode("deathmatch").is_err());
        assert_eq!(validate_difficulty("Hard").unwrap(), "hard");
        assert!(validate_difficulty("nightmare").is_err());
    }

    #[test]
    fn container_names_follow_docker_rules() {
        assert_eq!(validate_container_name(" l4d2-main ").unwrap(), "l4d2-main");
        assert!(validate_container_name("-leading").is_err());
        assert!(validate_container_name("has space").is_err());
        assert!(validate_container_name("").is_err());
    }

    #[test]
    fn max_players_stays_in_the_server_range() {
        assert_eq!(validate_max_players(1).unwrap(), 1);
        assert_eq!(validate_max_players(31).unwrap(), 31);
        assert!(validate_max_players(0).is_err());
        assert!(validate_max_players(32).is_err());
    }

    #[test]
    fn cpuset_auto_clears_and_garbage_is_rejected() {
        let profile = ServerProfile::default();
        assert_eq!(normalize_cpuset_for_profile(&profile, "auto").unwrap(), "");
        assert!(normalize_cpuset_for_profile(&profile, "not-a-cpu").is_err());
    }

    #[test]
    fn container_paths_stay_inside_the_game_mounts() {
        assert_eq!(
            container_path("left4dead2/ems/test.log").unwrap(),
            "/home/louis/l4d2/left4dead2/ems/test.log"
        );
        assert_eq!(
            container_path("/addons/workshop/1.vpk").unwrap(),
            "/addons/workshop/1.vpk"
        );
        assert!(container_path("../secret").is_err());
        assert!(container_path("/etc/passwd").is_err());
        assert!(container_path("").is_err());
    }

    #[test]
    fn timeline_steps_are_sorted_and_validated() {
        let parsed = parse_timeline(&[
            "30=warp_all_survivors_forward".to_string(),
            "0=director_start".to_string(),
        ])
        .unwrap();
        assert_eq!(parsed[0].0, 0);
        assert_eq!(parsed[0].1, "director_start");
        assert_eq!(parsed[1].0, 30);
        assert!(parse_timeline(&["bad".to_string()]).is_err());
        assert!(parse_timeline(&["x=status".to_string()]).is_err());
        assert!(parse_timeline(&["10=".to_string()]).is_err());
    }

    #[test]
    fn wait_conditions_compare_numbers_and_text() {
        let query = serverbox_core::status::QueryStatus {
            map: Some("c8m1_apartment".into()),
            players: Some(1),
            max_players: Some(4),
            ..Default::default()
        };
        assert!(wait_condition_matches("players>=1", &query, "running", true).unwrap());
        assert!(wait_condition_matches("players==0", &query, "running", true).is_ok());
        assert!(!wait_condition_matches("players==0", &query, "running", true).unwrap());
        assert!(wait_condition_matches("map==C8M1_APARTMENT", &query, "running", true).unwrap());
        assert!(wait_condition_matches("state==running", &query, "running", true).unwrap());
        assert!(wait_condition_matches("created==true", &query, "running", true).unwrap());
        assert!(wait_condition_matches("bogus==1", &query, "running", true).is_err());
        assert!(wait_condition_matches("players", &query, "running", true).is_err());
    }

    #[test]
    fn script_source_preserves_quotes_and_adds_the_result_marker() {
        let source = script_source("printl(\"ok\");", Some("1 + 2"));
        assert!(source.contains("printl(\"ok\");"));
        assert!(source.contains("SERVERBOX_RESULT:"));
        assert!(source.contains("(1 + 2)"));
        assert_eq!(
            script_result("noise\nSERVERBOX_RESULT:3\n"),
            Some("3".to_string())
        );
        assert_eq!(script_result("noise"), None);
    }

    #[test]
    fn session_cheats_accept_only_on_or_off() {
        assert_eq!(parse_cheats("on").unwrap(), "1");
        assert_eq!(parse_cheats("OFF").unwrap(), "0");
        assert_eq!(parse_cheats("true").unwrap(), "1");
        assert!(parse_cheats("maybe").is_err());
    }

    #[test]
    fn fs_delete_refuses_mount_roots_and_uses_recursive_flags() {
        assert!(container_delete_path("/home/louis/l4d2").is_err());
        assert!(container_delete_path("/addons").is_err());
        assert!(container_delete_path("left4dead2/maps/tmp.nav").is_ok());
        assert_eq!(fs_delete_flags(false), ["rm", "-f"]);
        let recursive = fs_delete_flags(true);
        assert_eq!(recursive[0], "rm");
        assert!(
            recursive[1].contains('r'),
            "recursive delete must pass rm -rf"
        );
    }

    #[test]
    fn single_quoted_inline_code_is_unwrapped() {
        assert_eq!(normalize_inline_code("'printl(\"ok\")'"), "printl(\"ok\")");
        assert_eq!(normalize_inline_code("printl(\"ok\")"), "printl(\"ok\")");
        assert_eq!(normalize_inline_code("'plain'"), "'plain'");
    }

    #[test]
    fn rcon_and_fs_delete_parse_cheat_flags() {
        let cli = Cli::try_parse_from([
            "serverbox-cli",
            "rcon",
            "--command",
            "director_start",
            "--cheats",
        ])
        .unwrap();
        assert!(matches!(cli.command, Commands::Rcon { cheats: true, .. }));
        let cli = Cli::try_parse_from([
            "serverbox-cli",
            "fs",
            "delete",
            "--path",
            "left4dead2/maps/tmp.nav",
            "--recursive",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Commands::Fs {
                command: super::FsCommand::Delete {
                    recursive: true,
                    ..
                }
            }
        ));
    }

    #[test]
    fn snapshot_manifest_diff_lists_every_change() {
        let old = serde_json::json!({
            "profile": "a",
            "addonlist": "b",
            "cfg": {"server.cfg": "1"},
            "sv_cheats": "0"
        });
        let new = serde_json::json!({
            "profile": "a",
            "addonlist": "c",
            "cfg": {"server.cfg": "2", "autoexec.cfg": "3"},
            "sv_cheats": "1"
        });
        let changes = diff_manifests(&old, &new);
        assert!(changes.contains(&"addonlist changed".to_string()));
        assert!(changes.contains(&"cfg/server.cfg changed".to_string()));
        assert!(changes.contains(&"cfg/autoexec.cfg added".to_string()));
        assert!(changes.iter().any(|line| line.contains("sv_cheats")));
        assert!(diff_manifests(&old, &old).is_empty());
    }

    #[test]
    fn snapshot_hash_is_stable_and_content_sensitive() {
        assert_eq!(hash_bytes(b"abc"), hash_bytes(b"abc"));
        assert_ne!(hash_bytes(b"abc"), hash_bytes(b"abd"));
        assert_eq!(hash_bytes(b"abc").len(), 16);
    }

    #[test]
    fn tasklist_csv_parses_the_game_pid() {
        let output = "\"left4dead2.exe\",\"4242\",\"Console\",\"1\",\"100,000 K\"\r\n";
        assert_eq!(parse_tasklist_pid(output, "left4dead2.exe"), Some(4242));
        assert_eq!(parse_tasklist_pid(output, "steam.exe"), None);
        assert_eq!(
            parse_tasklist_pid("INFO: No tasks are running", "steam.exe"),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn steam_registry_path_is_parsed() {
        let output = "\r\nHKEY_CURRENT_USER\\Software\\Valve\\Steam\r\n    SteamPath    REG_SZ    C:\\Program Files (x86)\\Steam\r\n";
        assert_eq!(
            super::parse_steam_path_output(output),
            Some(std::path::PathBuf::from(
                r"C:\Program Files (x86)\Steam\steam.exe"
            ))
        );
    }

    #[test]
    fn runtime_capture_wraps_printl_once_and_writes_to_ems() {
        let code = runtime_capture_code();
        let override_marker = format!("getroottable().printl {}", "<-");
        assert!(code.contains("SBCapture"));
        assert!(code.contains("StringToFile(\"serverbox.log\""));
        assert!(code.contains(&override_marker));
        assert!(code.contains("FileToString(\"serverbox.log\")"));
    }

    #[test]
    fn base64_script_code_survives_shell_quote_stripping() {
        let encoded = "cHJpbnRsKCJvayIpOw=="; // printl("ok");
        assert_eq!(decode_script_base64(encoded).unwrap(), "printl(\"ok\");");
        assert!(decode_script_base64("not base64!").is_err());
    }

    #[test]
    fn tail_lines_keeps_only_the_requested_tail() {
        let text = "a\nb\nc\n";
        assert_eq!(tail_lines(text, 2), vec!["b", "c"]);
        assert_eq!(tail_lines(text, 0), Vec::<&str>::new());
        assert_eq!(tail_lines(text, 99), vec!["a", "b", "c"]);
    }

    #[test]
    fn image_check_explains_whether_a_recreate_is_needed() {
        assert_eq!(
            image_update_label(Some("old"), Some("new")),
            "image updated; recreate the container to use it"
        );
        assert_eq!(
            image_update_label(Some("same"), Some("same")),
            "image unchanged"
        );
        assert_eq!(
            image_update_label(None, Some("new")),
            "image pulled; recreate the container if it was not local"
        );
        assert_eq!(
            image_update_label(Some("old"), None),
            "image id unavailable; pull or create the container first"
        );
    }
}
