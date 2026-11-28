// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::future::Future;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui;
use serverbox_core::config::{AppConfig, AppPaths, ServerProfile};
use serverbox_core::docker::DockerClient;
use serverbox_core::{Result, addons, rcon};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Dashboard,
    Settings,
    Addons,
    Console,
}

struct ServerBoxApp {
    runtime: tokio::runtime::Runtime,
    paths: AppPaths,
    config: AppConfig,
    profile: ServerProfile,
    profiles: Vec<ServerProfile>,
    tab: Tab,
    tx: Sender<String>,
    rx: Receiver<String>,
    status: String,
    logs: String,
    image: String,
    port_text: String,
    players_text: String,
    local_game_path: String,
    addon_list: String,
    rcon_command: String,
}

impl ServerBoxApp {
    fn new() -> Result<Self> {
        let runtime = tokio::runtime::Runtime::new().map_err(|e| {
            serverbox_core::Error::Config(format!("failed to start async runtime: {e}"))
        })?;
        let paths = AppPaths::discover()?;
        let config = paths.load_config()?;
        let profiles = paths.profiles()?;
        let profile = profiles.first().cloned().unwrap_or_default();
        let (tx, rx) = channel();

        let docker = DockerClient::connect()?;
        let docker_status = match runtime.block_on(docker.ping()) {
            Ok(response) => format!("Docker connected: {response}"),
            Err(error) => format!(
                "Docker unavailable: {error}. Start Docker Desktop (Linux containers) and retry."
            ),
        };

        let image = config.image.clone();
        let local_game_path = config
            .local_game_path
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "C:/Program Files (x86)/Steam".to_string());
        let port_text = profile.port.to_string();
        let players_text = profile.max_players.to_string();

        Ok(Self {
            runtime,
            paths,
            config,
            profiles,
            profile,
            tab: Tab::Dashboard,
            tx,
            rx,
            status: docker_status,
            logs: String::new(),
            image,
            port_text,
            players_text,
            local_game_path,
            addon_list: String::from("Press \"Scan local addons\" to inspect the game folder."),
            rcon_command: String::from("status"),
        })
    }

    fn dispatch<F>(&self, label: &'static str, task: F)
    where
        F: Future<Output = Result<String>> + Send + 'static,
    {
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let message = match task.await {
                Ok(text) => text,
                Err(error) => format!("Error: {error}"),
            };
            let _ = tx.send(format!("[{label}] {message}"));
        });
    }

    fn docker_action(&self, label: &'static str, action: &'static str) {
        let docker = match DockerClient::connect() {
            Ok(client) => client,
            Err(error) => {
                let _ = self.tx.send(format!("[{label}] Error: {error}"));
                return;
            }
        };
        let name = self.profile.container_name.clone();
        self.dispatch(label, async move {
            match action {
                "create" => {
                    return Err(serverbox_core::Error::InvalidInput(
                        "use the Create button, which also prepares host folders".into(),
                    ));
                }
                "start" => docker.start(&name).await?,
                "stop" => docker.stop(&name).await?,
                "restart" => docker.restart(&name).await?,
                "remove" => docker.remove(&name).await?,
                _ => unreachable!(),
            }
            Ok(format!("{action} completed for {name}"))
        });
    }

    fn drain_messages(&mut self) {
        while let Ok(message) = self.rx.try_recv() {
            self.status = message.clone();
            self.logs.push_str(&message);
            self.logs.push('\n');
        }
    }

    fn dashboard(&mut self, ui: &mut egui::Ui) {
        ui.heading("Server");
        ui.label(self.status.as_str());
        ui.separator();
        ui.label(format!("Name: {}", self.profile.hostname));
        ui.label(format!("Container: {}", self.profile.container_name));
        ui.label(format!("Port: {} (TCP + UDP)", self.profile.port));
        ui.label(format!("Map: {}", self.profile.map));
        ui.label(format!("Mode: {}", self.profile.game_mode));

        ui.horizontal(|ui| {
            if ui.button("Create server").clicked() {
                let docker = match DockerClient::connect() {
                    Ok(client) => client,
                    Err(error) => {
                        self.status = format!("Error: {error}");
                        return;
                    }
                };
                let profile = self.profile.clone();
                let paths = self.paths.clone();
                self.dispatch("create", async move {
                    let id = docker.create_server(&profile, &paths).await?;
                    docker.start(&profile.container_name).await?;
                    Ok(format!(
                        "created {id} and started {}",
                        profile.container_name
                    ))
                });
            }
            if ui.button("Start").clicked() {
                self.docker_action("start", "start");
            }
            if ui.button("Stop").clicked() {
                self.docker_action("stop", "stop");
            }
            if ui.button("Restart").clicked() {
                self.docker_action("restart", "restart");
            }
            if ui.button("Remove").clicked() {
                self.docker_action("remove", "remove");
            }
        });

        ui.horizontal(|ui| {
            if ui.button("Pull image").clicked() {
                let docker = match DockerClient::connect() {
                    Ok(client) => client,
                    Err(error) => {
                        self.status = format!("Error: {error}");
                        return;
                    }
                };
                let image = self.image.clone();
                self.dispatch("pull", async move {
                    docker.pull_image(&image, |_| {}).await?;
                    Ok(format!("image ready: {image}"))
                });
            }
            if ui.button("Refresh status").clicked() {
                let docker = match DockerClient::connect() {
                    Ok(client) => client,
                    Err(error) => {
                        self.status = format!("Error: {error}");
                        return;
                    }
                };
                self.dispatch("status", async move {
                    let containers = docker.list_managed().await?;
                    if containers.is_empty() {
                        Ok("no managed containers".to_string())
                    } else {
                        Ok(containers
                            .iter()
                            .map(|c| c.to_string())
                            .collect::<Vec<_>>()
                            .join("\n"))
                    }
                });
            }
            if ui.button("Load logs").clicked() {
                let docker = match DockerClient::connect() {
                    Ok(client) => client,
                    Err(error) => {
                        self.status = format!("Error: {error}");
                        return;
                    }
                };
                let name = self.profile.container_name.clone();
                self.dispatch("logs", async move {
                    let logs = docker.logs(&name, 200).await?;
                    Ok(if logs.is_empty() {
                        "no log output".to_string()
                    } else {
                        logs
                    })
                });
            }
        });
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        ui.heading("Server settings");
        let ids: Vec<String> = self.profiles.iter().map(|p| p.id.clone()).collect();
        let mut chosen = self.profile.id.clone();
        egui::ComboBox::from_label("Profile")
            .selected_text(chosen.clone())
            .show_ui(ui, |ui| {
                for id in ids {
                    ui.selectable_value(&mut chosen, id.clone(), id);
                }
            });
        if chosen != self.profile.id {
            match self.paths.load_profile(&chosen) {
                Ok(profile) => {
                    self.port_text = profile.port.to_string();
                    self.players_text = profile.max_players.to_string();
                    self.profile = profile;
                }
                Err(error) => self.status = format!("Error: {error}"),
            }
        }
        ui.label("Container name");
        ui.text_edit_singleline(&mut self.profile.container_name);
        ui.label("Hostname");
        ui.text_edit_singleline(&mut self.profile.hostname);
        ui.label("Map");
        ui.text_edit_singleline(&mut self.profile.map);
        ui.label("Mode");
        ui.text_edit_singleline(&mut self.profile.game_mode);
        ui.label("Port");
        ui.text_edit_singleline(&mut self.port_text);
        ui.label("Max players");
        ui.text_edit_singleline(&mut self.players_text);
        ui.label("Extra launch arguments");
        ui.text_edit_singleline(&mut self.profile.extra_args);
        ui.label("RCON password");
        ui.add(egui::TextEdit::singleline(&mut self.profile.rcon_password).password(true));
        ui.label("Server image");
        ui.text_edit_singleline(&mut self.image);

        if ui.button("Save settings").clicked() {
            if let Ok(port) = self.port_text.trim().parse::<u16>() {
                self.profile.port = port;
            }
            if let Ok(players) = self.players_text.trim().parse::<u8>() {
                self.profile.max_players = players;
            }
            self.config.image = self.image.clone();
            match self
                .paths
                .save_profile(&self.profile)
                .and_then(|_| self.paths.save_config(&self.config))
            {
                Ok(()) => self.status = "Settings saved".to_string(),
                Err(error) => self.status = format!("Error: {error}"),
            }
        }
        ui.label("Changing environment settings requires Create server again.");
    }

    fn addons_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Addons");
        ui.label("Steam folder or local L4D2 game folder:");
        ui.text_edit_singleline(&mut self.local_game_path);

        ui.horizontal(|ui| {
            if ui.button("Scan local addons").clicked() {
                let path = std::path::PathBuf::from(self.local_game_path.trim());
                self.dispatch("scan", async move {
                    let entries = addons::local_addons(&path)?;
                    let body = entries
                        .iter()
                        .map(|entry| {
                            format!(
                                "{} — {}",
                                entry.path,
                                if entry.enabled { "enabled" } else { "disabled" }
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    Ok(if body.is_empty() {
                        "no VPK files found".to_string()
                    } else {
                        body
                    })
                });
            }
            if ui.button("Sync from game").clicked() {
                let path = std::path::PathBuf::from(self.local_game_path.trim());
                let server_addons = self.paths.addons_dir(&self.profile.id);
                let backups = self.paths.backups_dir(&self.profile.id);
                let docker = DockerClient::connect().ok();
                let container = self.profile.container_name.clone();
                self.dispatch("sync", async move {
                    let report = addons::sync_to_server(&path, &server_addons, &backups)?;
                    let mut message = report.to_string();
                    if let Some(docker) = docker {
                        docker.restart(&container).await?;
                        message.push_str("; server restarted");
                    }
                    Ok(message)
                });
            }
        });

        ui.separator();
        egui::ScrollArea::vertical()
            .max_height(320.0)
            .show(ui, |ui| {
                ui.monospace(self.addon_list.as_str());
            });
    }

    fn console_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("RCON console");
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.rcon_command);
            if ui.button("Send").clicked() {
                let command = self.rcon_command.clone();
                let password = self.profile.rcon_password.clone();
                let port = self.profile.port;
                self.dispatch("rcon", async move {
                    rcon::command("127.0.0.1", port, &password, &command).await
                });
            }
        });
        ui.separator();
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.monospace(self.logs.as_str());
        });
    }
}

impl eframe::App for ServerBoxApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.drain_messages();

        egui::Panel::left("tabs").show(ui, |ui| {
            ui.selectable_value(&mut self.tab, Tab::Dashboard, "Dashboard");
            ui.selectable_value(&mut self.tab, Tab::Settings, "Settings");
            ui.selectable_value(&mut self.tab, Tab::Addons, "Addons");
            ui.selectable_value(&mut self.tab, Tab::Console, "Console");
        });

        egui::CentralPanel::default().show(ui, |ui| match self.tab {
            Tab::Dashboard => self.dashboard(ui),
            Tab::Settings => self.settings(ui),
            Tab::Addons => self.addons_tab(ui),
            Tab::Console => self.console_tab(ui),
        });
    }
}

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt().with_env_filter("info").init();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("L4D2 ServerBox")
            .with_inner_size([900.0, 620.0]),
        ..Default::default()
    };
    eframe::run_native(
        "L4D2 ServerBox",
        options,
        Box::new(|_cc| {
            let app = ServerBoxApp::new().map_err(|error| {
                Box::<dyn std::error::Error + Send + Sync>::from(error.to_string())
            })?;
            Ok(Box::new(app) as Box<dyn eframe::App>)
        }),
    )
}
