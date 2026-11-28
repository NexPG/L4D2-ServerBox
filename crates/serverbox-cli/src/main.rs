// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use serverbox_core::config::{self, AppPaths};
use serverbox_core::docker::DockerClient;
use serverbox_core::{Error, Result, addons, catalog, rcon};

#[derive(Parser)]
#[command(name = "serverbox-cli", about = "L4D2 ServerBox core utility")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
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
    /// Sync addons from a local L4D2 installation.
    Addons {
        #[arg(long)]
        steam: PathBuf,
        #[arg(long)]
        restart: bool,
    },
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
    /// Show the current server profile.
    Profile,
    /// Send a RCON command to the server.
    Rcon {
        #[arg(long)]
        command: String,
    },
}

fn docker_client() -> Result<DockerClient> {
    DockerClient::connect().map_err(|error| {
        Error::InvalidInput(format!(
            "{error}. Start Docker Desktop, use Linux containers mode, and retry."
        ))
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter("info").init();
    let cli = Cli::parse();
    let paths = AppPaths::discover()?;
    let config = paths.load_config()?;
    let profile = paths.load_profile("default")?;
    let game_root = config.local_game_path.as_deref();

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
        }
        Commands::Start => {
            docker_client()?.start(&profile.container_name).await?;
            println!("started {}", profile.container_name);
        }
        Commands::Stop => {
            docker_client()?.stop(&profile.container_name).await?;
            println!("stopped {}", profile.container_name);
        }
        Commands::Restart => {
            docker_client()?.restart(&profile.container_name).await?;
            println!("restarted {}", profile.container_name);
        }
        Commands::Remove => {
            docker_client()?.remove(&profile.container_name).await?;
            println!("removed {}", profile.container_name);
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
                docker.restart(&profile.container_name).await?;
                println!("server restarted");
            }
        }
        Commands::DetectGame => match addons::detect_game_path() {
            Some(path) => println!("{}", path.display()),
            None => println!("L4D2 game folder not found"),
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
            for campaign in catalog::campaigns() {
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
            for entry in addons::server_addons(&paths.addons_dir(&profile.id))? {
                println!(
                    "{} {}",
                    if entry.enabled {
                        "enabled "
                    } else {
                        "disabled"
                    },
                    entry.path
                );
            }
        }
        Commands::AddonSet { name, enabled } => {
            addons::set_addon_enabled(&paths.addons_dir(&profile.id), &name, enabled)?;
            println!("{name} -> {enabled}");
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
        Commands::Profile => {
            println!(
                "{}",
                toml::to_string_pretty(&profile).map_err(|e| Error::Config(e.to_string()))?
            );
        }
        Commands::Rcon { command } => {
            let response =
                rcon::command("127.0.0.1", profile.port, &profile.rcon_password, &command).await?;
            println!("{response}");
        }
    }
    Ok(())
}
