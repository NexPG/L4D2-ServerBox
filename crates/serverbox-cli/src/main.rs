// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use clap::{Parser, Subcommand};
use serverbox_core::config::{self, AppPaths, ServerProfile};
use serverbox_core::docker::{DockerClient, ONLINE_TIMEOUT};
use serverbox_core::{Error, Result, addons, catalog, playit, rcon, status, steam, tickrate};

#[derive(Parser)]
#[command(name = "serverbox-cli", about = "L4D2 ServerBox core utility")]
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
    /// Create the server container.
    Create,
    /// Start the server.
    Start,
    /// Stop the server.
    Stop,
    /// Restart the server.
    Restart,
    /// Remove the server container.
    Remove,
    /// Show created/running state, players and resource usage.
    Status,
    /// Sync all addons from a local L4D2 installation.
    Addons {
        #[arg(long)]
        steam: PathBuf,
        #[arg(long)]
        restart: bool,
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
    /// Install one .vpk into the server addons folder.
    AddonInstall {
        #[arg(long)]
        path: PathBuf,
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
    AddonTitles,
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
    Install100TickComponents,
    /// Remove the 100 tick components and reset the preset to 30 tick.
    Remove100TickComponents,
    /// Show the selected server profile.
    Profile,
    /// List all server profiles.
    ServerList,
    /// Create a new server profile.
    ServerCreate,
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

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter("warn").init();
    let cli = Cli::parse();
    let paths = AppPaths::discover()?;
    let config = paths.load_config()?;
    let mut profile = paths.load_profile(&cli.profile)?;
    let game_root_owned = cli
        .game_path
        .clone()
        .or_else(|| config.local_game_path.clone());
    if let Some(root) = &game_root_owned
        && !root.is_dir()
    {
        return Err(Error::InvalidInput(format!(
            "Game folder not found: {}. Specify --game-path or set it in the GUI Addons tab.",
            root.display()
        )));
    }
    let game_root = game_root_owned.as_deref();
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
        Commands::Start => {
            let docker = docker_client()?;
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
            docker.sync_addons_for_profile(&profile, &paths).await?;
            docker.restart(&profile.container_name).await?;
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
        Commands::Status => {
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
        }
        Commands::Addons { steam, restart } => {
            let docker = docker_client()?;
            let report = addons::sync_to_server_with_progress(
                &steam,
                &paths.addons_dir(&profile.id),
                &paths.backups_dir(&profile.id),
                |done, total| println!("progress: {done}/{total}"),
            )?;
            println!("{report}");
            if restart {
                docker
                    .sync_full_addons_for_profile(&profile, &paths)
                    .await?;
                docker.restart(&profile.container_name).await?;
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
                    eprintln!("Warning: addon restart initialization failed: {error}");
                }
                println!("server restarted");
            }
        }
        Commands::SyncEms => {
            let docker = docker_client()?;
            let Some(root) = game_root else {
                return Err(Error::InvalidInput(
                    "game folder not found; pass --game-path or set it in the app".into(),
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
            let name = addons::install_addon(&path, &paths.addons_dir(&profile.id))?;
            println!("installed {name}");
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
            let Some(root) = game_root else {
                return Err(Error::InvalidInput(
                    "local game path is not configured".into(),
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
            let count = addons::remove_addons(&paths.addons_dir(&profile.id), &names, all)?;
            println!("deleted {count} addons");
        }
        Commands::AddonTitles => {
            let ids: Vec<u64> = addons::server_addons(&paths.addons_dir(&profile.id))?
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
        Commands::CfgWrite { name, from } => {
            let text = config::read_text(&from)?;
            let target = paths.cfg_dir(&profile.id).join(name);
            config::write_text(&target, &text)?;
            println!("wrote {}", target.display());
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
        Commands::ServerCreate => {
            let created = paths.create_profile()?;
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
                match playit::fetch_tunnels(&profile.playit_secret).await {
                    Ok(tunnels) => match playit::preferred_tunnel(&tunnels) {
                        Some(tunnel) => {
                            let public = playit::ipv4_address(&tunnel.address)
                                .unwrap_or_else(|| tunnel.address.clone());
                            println!("tunnel: {} — connect {}", tunnel.name, public);
                            if let (Some(ip), Some(port)) = (&tunnel.local_ip, tunnel.local_port) {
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
                    },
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
    use super::{Cli, Commands};
    use clap::Parser;

    #[test]
    fn parses_status_command_with_profile() {
        let cli = Cli::try_parse_from(["serverbox-cli", "--profile", "p1", "status"]).unwrap();
        assert_eq!(cli.profile, "p1");
        assert!(matches!(cli.command, Commands::Status));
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
    }
}
