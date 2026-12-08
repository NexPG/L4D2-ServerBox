// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use clap::{Parser, Subcommand};
use serverbox_core::config::{self, AppPaths, ServerProfile};
use serverbox_core::docker::{DockerClient, ONLINE_TIMEOUT};
use serverbox_core::{
    Error, Result, addons, catalog, cpu, net, playit, rcon, status, steam, tickrate,
};

#[derive(Parser)]
#[command(name = "serverbox-cli", about = "L4D2 ServerBox core utility", version)]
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

fn addons_ids(vpks: &[PathBuf]) -> Vec<u64> {
    vpks.iter()
        .filter_map(|path| {
            path.file_stem()
                .and_then(|name| name.to_str())
                .and_then(|name| name.parse::<u64>().ok())
        })
        .collect()
}

#[derive(Subcommand)]
enum Commands {
    /// Check Docker connectivity and managed containers.
    Doctor,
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
    Maps,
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
    AddonList,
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
    Profile,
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
    /// Send a RCON command to the server.
    Rcon {
        #[arg(long)]
        command: String,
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
        Commands::Doctor
            | Commands::List
            | Commands::Pull
            | Commands::ImageCheck
            | Commands::DockerStart
            | Commands::Info
            | Commands::ServerList
            | Commands::ServerCreate { .. }
            | Commands::ServerDelete { .. }
            | Commands::DetectGame
            | Commands::Maps
            | Commands::Modes
            | Commands::Difficulties
            | Commands::ConfigShow
            | Commands::ConfigSetImage { .. }
            | Commands::ConfigSetGamePath { .. }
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
    if docker.container_command_matches(name, profile).await? {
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
    let cli = Cli::parse();
    // The command dispatcher is a large async state machine. Run it on a
    // worker with a generous stack so debug builds do not overflow the default
    // main-thread stack, and keep help/version on the fast path.
    let worker = std::thread::Builder::new()
        .name("serverbox-cli".to_string())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || -> Result<()> {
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
        Commands::Doctor => {
            let docker = docker_client()?;
            println!("Docker ping: {}", docker.ping().await?);
            for container in docker.list_managed().await? {
                println!("{container}");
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
            if report.online {
                println!("server ready");
                start_playit_if_enabled(&docker, &profile).await;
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
            if report.online {
                println!("server ready");
                start_playit_if_enabled(&docker, &profile).await;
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
            if report.online {
                println!("started {}", profile.container_name);
                start_playit_if_enabled(&docker, &profile).await;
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
            if report.online {
                println!("restarted {}", profile.container_name);
                start_playit_if_enabled(&docker, &profile).await;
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
        Commands::Status { pings } => {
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
            if pings {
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
                if report.online {
                    start_playit_if_enabled(&docker, &profile).await;
                }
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
        Commands::Maps => {
            if let Some(root) = game_root
                && !root.is_dir()
            {
                eprintln!(
                    "Warning: game folder not found: {}; showing official maps only",
                    root.display()
                );
            }
            for map in catalog::available_maps(game_root) {
                println!("{map}");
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
        Commands::AddonList => {
            let dir = paths.addons_dir(&profile.id);
            for entry in addons::server_addons(&dir)? {
                let tag = match addons::addon_kind(&dir, &entry.path) {
                    addons::AddonKind::Map => " [map]",
                    addons::AddonKind::Script => " [scripts]",
                    addons::AddonKind::Cosmetic => " [cosmetic]",
                };
                println!(
                    "{} {}{}",
                    if entry.enabled {
                        "enabled "
                    } else {
                        "disabled"
                    },
                    entry.path,
                    tag
                );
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
                "installed: {}, {}, {}, {}, {}, {}",
                report.metamod,
                report.sourcemod,
                report.l4dtoolz,
                report.vomit_fix,
                report.tickrate_fixes,
                report.npc_manager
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
        Commands::Profile => {
            println!(
                "{}",
                toml::to_string_pretty(&profile).map_err(|e| Error::Config(e.to_string()))?
            );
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
        Commands::Rcon { command } => {
            let response =
                rcon::command("127.0.0.1", profile.port, &profile.rcon_password, &command).await?;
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
        Cli, Commands, command_needs_profile, image_update_label, normalize_cpuset_for_profile,
        validate_container_name, validate_difficulty, validate_max_players, validate_mode,
    };
    use clap::Parser;
    use serverbox_core::config::ServerProfile;

    #[test]
    fn parses_status_command_with_profile() {
        let cli = Cli::try_parse_from(["serverbox-cli", "--profile", "p1", "status"]).unwrap();
        assert_eq!(cli.profile, "p1");
        assert!(matches!(cli.command, Commands::Status { pings: false }));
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
        assert!(!command_needs_profile(&Commands::Doctor));
        assert!(!command_needs_profile(&Commands::ServerCreate {
            hostname: None
        }));
        assert!(!command_needs_profile(&Commands::ConfigShow));
        assert!(!command_needs_profile(&Commands::ServerDelete {
            id: "old".into()
        }));
        assert!(command_needs_profile(&Commands::Status { pings: false }));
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
