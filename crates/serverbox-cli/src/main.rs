// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use serverbox_core::config::AppPaths;
use serverbox_core::docker::DockerClient;
use serverbox_core::{Error, Result, addons, rcon};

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
    /// Send a RCON command to the server.
    Rcon {
        #[arg(long)]
        command: String,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter("info").init();
    let cli = Cli::parse();
    let paths = AppPaths::discover()?;
    let config = paths.load_config()?;
    let profile = paths.load_profile("default")?;
    let docker = DockerClient::connect().map_err(|error| {
        Error::InvalidInput(format!(
            "{error}. Start Docker Desktop, use Linux containers mode, and retry."
        ))
    })?;

    match cli.command {
        Commands::Doctor => {
            println!("Docker ping: {}", docker.ping().await?);
            for container in docker.list_managed().await? {
                println!("{container}");
            }
        }
        Commands::List => {
            for container in docker.list_managed().await? {
                println!("{container}");
            }
        }
        Commands::Pull => {
            docker
                .pull_image(&config.image, |line| println!("{line}"))
                .await?;
            println!("image ready: {}", config.image);
        }
        Commands::Create => {
            let id = docker.create_server(&profile, &paths).await?;
            println!("created container {id}");
        }
        Commands::Start => {
            docker.start(&profile.container_name).await?;
            println!("started {}", profile.container_name);
        }
        Commands::Stop => {
            docker.stop(&profile.container_name).await?;
            println!("stopped {}", profile.container_name);
        }
        Commands::Restart => {
            docker.restart(&profile.container_name).await?;
            println!("restarted {}", profile.container_name);
        }
        Commands::Remove => {
            docker.remove(&profile.container_name).await?;
            println!("removed {}", profile.container_name);
        }
        Commands::Addons { steam, restart } => {
            let report = addons::sync_to_server(
                &steam,
                &paths.addons_dir(&profile.id),
                &paths.backups_dir(&profile.id),
            )?;
            println!("{report}");
            if restart {
                docker.restart(&profile.container_name).await?;
                println!("server restarted");
            }
        }
        Commands::Rcon { command } => {
            let response =
                rcon::command("127.0.0.1", profile.port, &profile.rcon_password, &command).await?;
            println!("{response}");
        }
    }
    Ok(())
}
