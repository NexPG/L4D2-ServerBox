#![cfg_attr(windows, windows_subsystem = "windows")]
// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui;
use serverbox_core::addons::{self, AddonEntry};
use serverbox_core::catalog::{self, Campaign};
use serverbox_core::config::{self, AppConfig, AppPaths, ServerProfile};
use serverbox_core::docker::{self, DockerClient, ResourceStats};
use serverbox_core::status::{self, QueryStatus};
use serverbox_core::{Error, Result, rcon};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Dashboard,
    Settings,
    Addons,
    Config,
    Console,
}

#[derive(Clone)]
struct ConsoleLine {
    command: bool,
    text: String,
}

#[derive(Clone, Default)]
struct Snapshot {
    state: String,
    resources: ResourceStats,
    query: QueryStatus,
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
    ptx: Sender<(usize, usize)>,
    prx: Receiver<(usize, usize)>,
    stx: Sender<Snapshot>,
    srx: Receiver<Snapshot>,
    status: String,
    docker_ok: bool,
    zoom_applied: bool,

    image: String,
    port_text: String,
    players_text: String,
    tickrate_text: String,
    campaigns: Vec<Campaign>,
    campaign_index: usize,
    chapter_index: usize,
    mode_options: Vec<String>,
    difficulty_options: Vec<String>,

    local_game_path: String,
    local_addons: Vec<AddonEntry>,
    server_addons: Vec<AddonEntry>,
    sync_done: usize,
    sync_total: usize,
    syncing: bool,

    config_files: Vec<String>,
    config_selected: String,
    config_text: String,

    console_input: String,
    console_history: Vec<String>,
    history_index: usize,
    console_lines: Vec<ConsoleLine>,

    textures: HashMap<String, egui::TextureHandle>,
    snapshot: Snapshot,
    cpu_history: Vec<f32>,
    last_snapshot: Instant,
}

impl ServerBoxApp {
    fn new() -> Result<Self> {
        let runtime = tokio::runtime::Runtime::new()
            .map_err(|e| Error::Config(format!("failed to start async runtime: {e}")))?;
        let paths = AppPaths::discover()?;
        let mut config = paths.load_config()?;
        let profiles = paths.profiles()?;
        let profile = profiles.first().cloned().unwrap_or_default();
        let (tx, rx) = channel();
        let (ptx, prx) = channel();
        let (stx, srx) = channel();

        if config.local_game_path.is_none()
            && let Some(detected) = addons::detect_game_path()
        {
            config.local_game_path = Some(detected);
            let _ = paths.save_config(&config);
        }
        config::ensure_default_cfg(&paths, &profile)?;

        let campaigns = catalog::campaigns();
        let campaign_id = catalog::campaign_for_map(&profile.map);
        let campaign_index = campaigns
            .iter()
            .position(|campaign| campaign.id == campaign_id)
            .unwrap_or(0);
        let chapter_index = campaigns
            .get(campaign_index)
            .and_then(|campaign| campaign.chapters.iter().position(|c| c.map == profile.map))
            .unwrap_or(0);

        let mut app = Self {
            docker_ok: false,
            runtime,
            paths: paths.clone(),
            image: config.image.clone(),
            port_text: profile.port.to_string(),
            players_text: profile.max_players.to_string(),
            tickrate_text: profile.tickrate.to_string(),
            campaigns,
            campaign_index,
            chapter_index,
            mode_options: catalog::modes().iter().map(|s| (*s).to_string()).collect(),
            difficulty_options: catalog::difficulties()
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            local_game_path: config
                .local_game_path
                .as_ref()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| "C:/Program Files (x86)/Steam".to_string()),
            config,
            profiles,
            profile,
            tab: Tab::Dashboard,
            tx,
            rx,
            ptx,
            prx,
            stx,
            srx,
            status: String::new(),
            zoom_applied: false,
            local_addons: Vec::new(),
            server_addons: Vec::new(),
            sync_done: 0,
            sync_total: 0,
            syncing: false,
            config_files: Vec::new(),
            config_selected: String::new(),
            config_text: String::new(),
            console_input: String::new(),
            console_history: Vec::new(),
            history_index: 0,
            console_lines: vec![ConsoleLine {
                command: false,
                text: "L4D2 ServerBox console. Type a command and press Enter.".to_string(),
            }],
            textures: HashMap::new(),
            snapshot: Snapshot::default(),
            cpu_history: Vec::new(),
            last_snapshot: Instant::now() - Duration::from_secs(5),
        };
        app.check_docker();
        app.refresh_server_addons();
        app.refresh_local_addons();
        app.refresh_config_files();
        Ok(app)
    }

    fn check_docker(&mut self) {
        match DockerClient::connect() {
            Ok(client) => match self.runtime.block_on(client.ping()) {
                Ok(response) => {
                    self.docker_ok = true;
                    self.status = format!("Docker connected: {response}");
                }
                Err(error) => {
                    self.docker_ok = false;
                    self.status = format!("Docker unavailable: {error}");
                }
            },
            Err(error) => {
                self.docker_ok = false;
                self.status = format!("Docker unavailable: {error}");
            }
        }
    }

    fn refresh_snapshot(&mut self) {
        self.last_snapshot = Instant::now();
        let Ok(docker) = DockerClient::connect() else {
            return;
        };
        let name = self.profile.container_name.clone();
        let port = self.profile.port;
        let stx = self.stx.clone();
        self.runtime.spawn(async move {
            let state = docker
                .state(&name)
                .await
                .unwrap_or_else(|_| "unknown".to_string());
            let resources = docker.resource_stats(&name).await.unwrap_or_default();
            let address = format!("127.0.0.1:{port}").parse().unwrap();
            let query = status::query(address).await;
            let _ = stx.send(Snapshot {
                state,
                resources,
                query,
            });
        });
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
        let Ok(docker) = DockerClient::connect() else {
            let _ = self
                .tx
                .send(format!("[{label}] Error: Docker is not running"));
            return;
        };
        let name = self.profile.container_name.clone();
        self.dispatch(label, async move {
            match action {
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
        let mut refresh = false;
        while let Ok(message) = self.rx.try_recv() {
            self.status = message.clone();
            if message.starts_with("[sync]") || message.starts_with("[install]") {
                refresh = true;
            }
            if let Some(body) = message.strip_prefix("[rcon] ") {
                self.console_lines.push(ConsoleLine {
                    command: false,
                    text: body.to_string(),
                });
            }
        }
        while let Ok((done, total)) = self.prx.try_recv() {
            self.sync_done = done;
            self.sync_total = total;
            if done >= total {
                self.syncing = false;
            }
        }
        while let Ok(snapshot) = self.srx.try_recv() {
            self.snapshot = snapshot;
            if let Some(cpu) = self.snapshot.resources.cpu_percent {
                self.cpu_history.push(cpu);
                if self.cpu_history.len() > 40 {
                    self.cpu_history.remove(0);
                }
            }
        }
        if refresh {
            self.refresh_server_addons();
        }
    }

    fn refresh_local_addons(&mut self) {
        let path = PathBuf::from(self.local_game_path.trim());
        self.local_addons = addons::local_addons(&path).unwrap_or_default();
    }

    fn refresh_server_addons(&mut self) {
        self.server_addons =
            addons::server_addons(&self.paths.addons_dir(&self.profile.id)).unwrap_or_default();
    }

    fn refresh_config_files(&mut self) {
        self.config_files = self.paths.cfg_files(&self.profile.id).unwrap_or_default();
        if !self.config_files.contains(&self.config_selected) {
            self.config_selected = self.config_files.first().cloned().unwrap_or_default();
        }
        self.load_config_text();
    }

    fn config_path(&self) -> PathBuf {
        self.paths
            .cfg_dir(&self.profile.id)
            .join(&self.config_selected)
    }

    fn load_config_text(&mut self) {
        if self.config_selected.is_empty() {
            self.config_text.clear();
            return;
        }
        self.config_text =
            config::read_text(&self.config_path()).unwrap_or_else(|error| format!("// {}", error));
    }

    fn save_config_text(&mut self) {
        if self.config_selected.is_empty() {
            self.status = "Select a config file first".to_string();
            return;
        }
        let path = self.config_path();
        match config::write_text(&path, &self.config_text) {
            Ok(()) => self.status = format!("Saved {}", path.display()),
            Err(error) => self.status = format!("Error: {error}"),
        }
    }

    fn save_profile(&mut self) {
        if let Ok(port) = self.port_text.trim().parse::<u16>() {
            self.profile.port = port;
        }
        if let Ok(players) = self.players_text.trim().parse::<u8>() {
            self.profile.max_players = players;
        }
        if let Ok(tickrate) = self.tickrate_text.trim().parse::<u8>() {
            self.profile.tickrate = tickrate;
        }
        self.config.image = self.image.clone();
        self.config.local_game_path = Some(PathBuf::from(self.local_game_path.trim()));
        match self
            .paths
            .save_profile(&self.profile)
            .and_then(|_| self.paths.save_config(&self.config))
        {
            Ok(()) => self.status = "Settings saved (recreate the server to apply)".to_string(),
            Err(error) => self.status = format!("Error: {error}"),
        }
    }

    fn detect_game(&mut self) {
        match addons::detect_game_path() {
            Some(path) => {
                self.local_game_path = path.to_string_lossy().to_string();
                self.refresh_local_addons();
                self.status = format!("Game found: {}", path.display());
            }
            None => self.status = "L4D2 game folder was not found automatically".to_string(),
        }
    }

    fn install_paths(&self, paths: Vec<PathBuf>) {
        let target = self.paths.addons_dir(&self.profile.id);
        for path in paths {
            let target = target.clone();
            self.dispatch("install", async move {
                let name = addons::install_addon(&path, &target)?;
                Ok(format!("installed {name}"))
            });
        }
    }

    fn send_console_command(&mut self) {
        let command = self.console_input.trim().to_string();
        if command.is_empty() {
            return;
        }
        self.console_history.push(command.clone());
        self.history_index = self.console_history.len();
        self.console_lines.push(ConsoleLine {
            command: true,
            text: format!("> {command}"),
        });
        self.console_input.clear();
        let password = self.profile.rcon_password.clone();
        let port = self.profile.port;
        self.dispatch("rcon", async move {
            rcon::command("127.0.0.1", port, &password, &command).await
        });
    }

    fn game_root(&self) -> Option<&Path> {
        config_path_game(&self.local_game_path)
    }

    fn texture_for(
        &mut self,
        ctx: &egui::Context,
        key: &str,
        candidates: &[PathBuf],
    ) -> Option<egui::TextureHandle> {
        if let Some(texture) = self.textures.get(key) {
            return Some(texture.clone());
        }
        let loaded = candidates
            .iter()
            .find(|path| path.is_file())
            .and_then(|path| load_texture(ctx, key, path));
        if let Some(texture) = loaded {
            self.textures.insert(key.to_string(), texture.clone());
            return Some(texture);
        }
        None
    }

    fn map_preview(&mut self, ui: &mut egui::Ui, map: &str) {
        let size = egui::vec2(330.0, 145.0);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let ctx = ui.ctx().clone();
        let mut candidates = addons::map_preview_paths(self.game_root(), map);
        candidates.push(
            self.paths
                .root
                .join("assets/maps")
                .join(format!("{map}.png")),
        );
        candidates.push(
            self.paths
                .data_dir()
                .join("images/maps")
                .join(format!("{map}.png")),
        );
        let key = format!("map:{map}");
        if let Some(texture) = self.texture_for(&ctx, &key, &candidates) {
            ui.painter().image(
                texture.id(),
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
            return;
        }

        let painter = ui.painter_at(rect);
        let (r, g, b) = color_for(map);
        painter.rect_filled(rect, 6.0, egui::Color32::from_rgb(r, g, b));
        painter.rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(rect.min.x, rect.max.y - 34.0),
                egui::vec2(rect.width(), 34.0),
            ),
            0.0,
            egui::Color32::from_black_alpha(100),
        );
        let font = ui.style().text_styles[&egui::TextStyle::Body].clone();
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            map,
            font,
            egui::Color32::WHITE,
        );
    }

    fn addon_icon(&mut self, ui: &mut egui::Ui, name: &str) {
        let size = egui::vec2(32.0, 32.0);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let ctx = ui.ctx().clone();
        let mut candidates = addons::addon_preview_paths(
            self.game_root(),
            &self.paths.addons_dir(&self.profile.id),
            name,
        );
        candidates.push(
            self.paths
                .root
                .join("assets/addons")
                .join(format!("{name}.png")),
        );
        candidates.push(
            self.paths
                .data_dir()
                .join("images/addons")
                .join(format!("{name}.png")),
        );
        let key = format!("addon:{name}");
        if let Some(texture) = self.texture_for(&ctx, &key, &candidates) {
            ui.painter().image(
                texture.id(),
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
            return;
        }
        let (r, g, b) = color_for(name);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, egui::Color32::from_rgb(r, g, b));
        let font = ui.style().text_styles[&egui::TextStyle::Body].clone();
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "V",
            font,
            egui::Color32::WHITE,
        );
    }

    fn map_chapter_combos(&mut self, ui: &mut egui::Ui) {
        let campaigns: Vec<(String, String)> = self
            .campaigns
            .iter()
            .map(|campaign| (campaign.id.clone(), campaign.title.clone()))
            .collect();
        let mut changed = false;
        egui::ComboBox::from_label("Campaign")
            .selected_text(
                campaigns
                    .get(self.campaign_index)
                    .map(|c| c.1.clone())
                    .unwrap_or_default(),
            )
            .show_ui(ui, |ui| {
                for (index, (_, title)) in campaigns.iter().enumerate() {
                    if ui
                        .selectable_value(&mut self.campaign_index, index, title.clone())
                        .changed()
                    {
                        self.chapter_index = 0;
                        changed = true;
                    }
                }
            });
        let chapters: Vec<(String, String)> = self
            .campaigns
            .get(self.campaign_index)
            .map(|campaign| {
                campaign
                    .chapters
                    .iter()
                    .map(|chapter| (chapter.map.clone(), chapter.label.clone()))
                    .collect()
            })
            .unwrap_or_default();
        egui::ComboBox::from_label("Chapter")
            .selected_text(
                chapters
                    .get(self.chapter_index)
                    .map(|c| c.1.clone())
                    .unwrap_or_default(),
            )
            .show_ui(ui, |ui| {
                for (index, (_, label)) in chapters.iter().enumerate() {
                    if ui
                        .selectable_value(&mut self.chapter_index, index, label.clone())
                        .changed()
                    {
                        changed = true;
                    }
                }
            });
        if (changed || self.profile.map.is_empty())
            && let Some((map, _)) = chapters.get(self.chapter_index)
        {
            self.profile.map = map.clone();
        }
        self.map_preview(ui, &self.profile.map.clone());
    }

    fn mode_difficulty_combos(&mut self, ui: &mut egui::Ui) {
        let modes = self.mode_options.clone();
        egui::ComboBox::from_label("Mode")
            .selected_text(self.profile.game_mode.clone())
            .show_ui(ui, |ui| {
                for mode in modes {
                    ui.selectable_value(&mut self.profile.game_mode, mode.clone(), mode);
                }
            });
        let difficulties = self.difficulty_options.clone();
        egui::ComboBox::from_label("Difficulty")
            .selected_text(self.profile.difficulty.clone())
            .show_ui(ui, |ui| {
                for difficulty in difficulties {
                    ui.selectable_value(
                        &mut self.profile.difficulty,
                        difficulty.clone(),
                        difficulty,
                    );
                }
            });
    }

    fn sparkline(&self, ui: &mut egui::Ui) {
        let size = egui::vec2(150.0, 32.0);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let painter = ui.painter_at(rect);
        if self.cpu_history.len() < 2 {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "no data",
                ui.style().text_styles[&egui::TextStyle::Small].clone(),
                egui::Color32::GRAY,
            );
            return;
        }
        let max = self.cpu_history.iter().copied().fold(1.0f32, f32::max);
        let points: Vec<egui::Pos2> = self
            .cpu_history
            .iter()
            .enumerate()
            .map(|(index, value)| {
                let x =
                    rect.min.x + index as f32 / (self.cpu_history.len() - 1) as f32 * rect.width();
                let y = rect.max.y - (value / max) * rect.height();
                egui::pos2(x, y)
            })
            .collect();
        painter.add(egui::Shape::line(
            points,
            egui::Stroke::new(2.0, egui::Color32::from_rgb(90, 190, 255)),
        ));
    }

    fn dashboard(&mut self, ui: &mut egui::Ui) {
        ui.heading("Server overview");
        ui.add_space(6.0);

        ui.group(|ui| {
            ui.horizontal(|ui| {
                ui.label("Docker");
                if self.docker_ok {
                    ui.colored_label(egui::Color32::from_rgb(80, 220, 120), "OK");
                } else {
                    ui.colored_label(egui::Color32::from_rgb(255, 110, 110), "OFFLINE");
                    if ui.button("Launch Docker Desktop").clicked() {
                        match docker::launch_desktop() {
                            Ok(()) => self.status = "Docker Desktop is starting...".to_string(),
                            Err(error) => self.status = format!("Error: {error}"),
                        }
                    }
                    if ui.button("Retry").clicked() {
                        self.check_docker();
                    }
                }
                ui.separator();
                ui.label("Server");
                let running = self.snapshot.state == "running";
                if running {
                    ui.colored_label(egui::Color32::from_rgb(80, 220, 120), "RUNNING");
                } else {
                    ui.colored_label(egui::Color32::GRAY, "STOPPED");
                }
                ui.separator();
                ui.label(self.status.as_str());
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(format!(
                    "Map: {}",
                    self.snapshot
                        .query
                        .map
                        .as_deref()
                        .unwrap_or(&self.profile.map)
                ));
                ui.separator();
                ui.label(format!(
                    "Players: {}/{}",
                    self.snapshot.query.players.unwrap_or(0),
                    self.snapshot
                        .query
                        .max_players
                        .unwrap_or(self.profile.max_players)
                ));
                ui.separator();
                ui.label(format!(
                    "CPU: ~{}%",
                    self.snapshot
                        .resources
                        .cpu_percent
                        .map(|v| format!("{v:.0}"))
                        .unwrap_or_else(|| "n/a".to_string())
                ));
                ui.separator();
                ui.label(format!(
                    "RAM: {} MB",
                    self.snapshot
                        .resources
                        .memory_mb
                        .map(|v| format!("{v:.0}"))
                        .unwrap_or_else(|| "n/a".to_string())
                ));
                ui.separator();
                self.sparkline(ui);
            });
        });

        ui.add_space(10.0);
        ui.heading("Quick settings");
        ui.add_space(4.0);
        ui.group(|ui| {
            ui.horizontal(|ui| {
                ui.label("Port");
                ui.text_edit_singleline(&mut self.port_text);
                ui.add_space(10.0);
                ui.label("Hostname");
                ui.text_edit_singleline(&mut self.profile.hostname);
            });
            self.map_chapter_combos(ui);
            self.mode_difficulty_combos(ui);
            ui.horizontal(|ui| {
                ui.label("Players");
                ui.text_edit_singleline(&mut self.players_text);
                ui.add_space(10.0);
                ui.label("Tickrate");
                ui.text_edit_singleline(&mut self.tickrate_text);
            });
            ui.add_space(6.0);
            if ui.button("Save quick settings").clicked() {
                self.save_profile();
            }
        });

        ui.add_space(10.0);
        ui.heading("Actions");
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            for (label, action) in [
                ("Create", Some("create")),
                ("Start", Some("start")),
                ("Stop", Some("stop")),
                ("Restart", Some("restart")),
                ("Remove", Some("remove")),
            ] {
                if ui.button(label).clicked() {
                    if action == Some("create") {
                        let Ok(docker) = DockerClient::connect() else {
                            self.status = "Docker is not running".to_string();
                            return;
                        };
                        let profile = self.profile.clone();
                        let paths = self.paths.clone();
                        self.dispatch("create", async move {
                            let id = docker.create_server(&profile, &paths).await?;
                            docker.start(&profile.container_name).await?;
                            Ok(format!("created {id}"))
                        });
                    } else if let Some(action) = action {
                        self.docker_action(action, action);
                    }
                }
                ui.add_space(4.0);
            }
        });
        ui.horizontal(|ui| {
            if ui.button("Pull image").clicked() {
                let Ok(docker) = DockerClient::connect() else {
                    self.status = "Docker is not running".to_string();
                    return;
                };
                let image = self.image.clone();
                self.dispatch("pull", async move {
                    docker.pull_image(&image, |_| {}).await?;
                    Ok(format!("image ready: {image}"))
                });
            }
            ui.add_space(4.0);
            if ui.button("Refresh stats").clicked() {
                self.check_docker();
                self.refresh_snapshot();
            }
        });
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        ui.heading("Settings");
        ui.add_space(6.0);
        ui.group(|ui| {
            let ids: Vec<String> = self.profiles.iter().map(|p| p.id.clone()).collect();
            let mut chosen = self.profile.id.clone();
            egui::ComboBox::from_label("Profile")
                .selected_text(chosen.clone())
                .show_ui(ui, |ui| {
                    for id in ids {
                        ui.selectable_value(&mut chosen, id.clone(), id);
                    }
                });
            if chosen != self.profile.id
                && let Ok(profile) = self.paths.load_profile(&chosen)
            {
                self.port_text = profile.port.to_string();
                self.players_text = profile.max_players.to_string();
                self.tickrate_text = profile.tickrate.to_string();
                self.profile = profile;
                self.refresh_config_files();
            }

            ui.horizontal(|ui| {
                ui.label("Container name");
                ui.text_edit_singleline(&mut self.profile.container_name);
            });
            ui.horizontal(|ui| {
                ui.label("Hostname");
                ui.text_edit_singleline(&mut self.profile.hostname);
            });
            self.map_chapter_combos(ui);
            self.mode_difficulty_combos(ui);
            ui.horizontal(|ui| {
                ui.label("Port");
                ui.text_edit_singleline(&mut self.port_text);
                ui.add_space(8.0);
                ui.label("Players");
                ui.text_edit_singleline(&mut self.players_text);
                ui.add_space(8.0);
                ui.label("Tickrate");
                ui.text_edit_singleline(&mut self.tickrate_text);
            });
            ui.horizontal(|ui| {
                ui.label("Extra arguments");
                ui.text_edit_singleline(&mut self.profile.extra_args);
            });
            ui.horizontal(|ui| {
                ui.label("RCON password");
                ui.add(egui::TextEdit::singleline(&mut self.profile.rcon_password).password(true));
            });
            ui.horizontal(|ui| {
                ui.label("Image");
                ui.text_edit_singleline(&mut self.image);
            });

            ui.add_space(8.0);
            ui.label("Local game folder (auto-detected, can be changed manually)");
            ui.horizontal(|ui| {
                ui.text_edit_singleline(&mut self.local_game_path);
                if ui.button("Auto-detect").clicked() {
                    self.detect_game();
                }
                if ui.button("Browse...").clicked()
                    && let Some(path) = rfd::FileDialog::new().pick_folder()
                {
                    self.local_game_path = path.to_string_lossy().to_string();
                    self.refresh_local_addons();
                }
            });
            if ui.button("Save settings").clicked() {
                self.save_profile();
            }
        });
    }

    fn addons_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Addons");
        ui.add_space(6.0);

        let dropped: Vec<PathBuf> = ui
            .ctx()
            .input(|input| input.raw.dropped_files.clone())
            .into_iter()
            .map(|file| file.path().to_path_buf())
            .filter(|path| {
                path.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("vpk"))
            })
            .collect();
        if !dropped.is_empty() {
            self.install_paths(dropped);
        }

        ui.group(|ui| {
            ui.label("Drop .vpk files here to upload them to the server");
            if ui.button("Choose .vpk file...").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("VPK", &["vpk"])
                    .pick_file()
            {
                self.install_paths(vec![path]);
            }
        });
        ui.add_space(8.0);
        ui.group(|ui| {
            ui.horizontal(|ui| {
                ui.text_edit_singleline(&mut self.local_game_path);
                if ui.button("Auto-detect").clicked() {
                    self.detect_game();
                }
                if ui.button("Sync from game").clicked() {
                    let game = PathBuf::from(self.local_game_path.trim());
                    let target = self.paths.addons_dir(&self.profile.id);
                    let backups = self.paths.backups_dir(&self.profile.id);
                    let ptx = self.ptx.clone();
                    self.syncing = true;
                    self.sync_done = 0;
                    self.sync_total = 0;
                    self.dispatch("sync", async move {
                        let report = addons::sync_to_server_with_progress(
                            &game,
                            &target,
                            &backups,
                            move |done, total| {
                                let _ = ptx.send((done, total));
                            },
                        )?;
                        Ok(report.to_string())
                    });
                }
            });
            if self.sync_total > 0 {
                ui.add(
                    egui::ProgressBar::new(self.sync_done as f32 / self.sync_total as f32)
                        .text(format!("{}/{}", self.sync_done, self.sync_total)),
                );
            }
        });

        ui.add_space(10.0);
        ui.columns(2, |columns| {
            columns[0].heading("In the game");
            columns[0].label(format!("{} addons", self.local_addons.len()));
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(&mut columns[0], |ui| {
                    for entry in self.local_addons.clone() {
                        ui.horizontal(|ui| {
                            self.addon_icon(ui, &entry.path);
                            ui.label(format!(
                                "{} {}",
                                if entry.enabled { "+" } else { "-" },
                                entry.path
                            ));
                        });
                    }
                    if self.local_addons.is_empty() {
                        ui.label("Game folder not found or no addons.");
                    }
                });

            columns[1].heading("On the server");
            columns[1].horizontal(|ui| {
                ui.label(format!("{} addons", self.server_addons.len()));
                if ui.button("Refresh").clicked() {
                    self.refresh_server_addons();
                }
            });
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(&mut columns[1], |ui| {
                    for entry in self.server_addons.clone() {
                        ui.horizontal(|ui| {
                            self.addon_icon(ui, &entry.path);
                            let mut enabled = entry.enabled;
                            if ui.checkbox(&mut enabled, entry.path.as_str()).changed() {
                                match addons::set_addon_enabled(
                                    &self.paths.addons_dir(&self.profile.id),
                                    &entry.path,
                                    enabled,
                                ) {
                                    Ok(()) => self.refresh_server_addons(),
                                    Err(error) => self.status = format!("Error: {error}"),
                                }
                            }
                        });
                    }
                    if self.server_addons.is_empty() {
                        ui.label("No addons installed yet.");
                    }
                });
        });
    }

    fn config_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Config files");
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let names = self.config_files.clone();
            egui::ComboBox::from_label("File")
                .selected_text(self.config_selected.clone())
                .show_ui(ui, |ui| {
                    for name in names {
                        ui.selectable_value(&mut self.config_selected, name.clone(), name);
                    }
                });
            if ui.button("Open").clicked() {
                self.load_config_text();
            }
            if ui.button("Save").clicked() {
                self.save_config_text();
            }
            if ui.button("Reload").clicked() {
                self.load_config_text();
            }
        });
        ui.add_space(6.0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut self.config_text)
                    .desired_width(f32::INFINITY)
                    .desired_rows(30)
                    .code_editor(),
            );
        });
    }

    fn console_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("RCON console");
        ui.add_space(6.0);

        let enter = ui.input(|input| input.key_pressed(egui::Key::Enter));
        let up = ui.input(|input| input.key_pressed(egui::Key::ArrowUp));
        let down = ui.input(|input| input.key_pressed(egui::Key::ArrowDown));
        if up && !self.console_history.is_empty() {
            self.history_index = self.history_index.saturating_sub(1);
            self.console_input = self.console_history[self.history_index].clone();
        }
        if down && self.history_index + 1 < self.console_history.len() {
            self.history_index += 1;
            self.console_input = self.console_history[self.history_index].clone();
        }

        egui::Frame::group(ui.style())
            .fill(egui::Color32::from_rgb(18, 20, 24))
            .corner_radius(6.0)
            .inner_margin(10.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .max_height(420.0)
                    .show(ui, |ui| {
                        for line in &self.console_lines {
                            let color = if line.command {
                                egui::Color32::from_rgb(120, 220, 140)
                            } else {
                                egui::Color32::from_rgb(200, 210, 220)
                            };
                            ui.colored_label(color, line.text.as_str());
                        }
                    });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.colored_label(egui::Color32::from_rgb(120, 220, 140), ">");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.console_input)
                            .id_source("rcon_input")
                            .desired_width(f32::INFINITY),
                    );
                    if ui.button("Send").clicked() || enter {
                        self.send_console_command();
                    }
                });
            });
        ui.label("Enter — send, Up/Down — history");
    }
}

fn config_path_game(path: &str) -> Option<&Path> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(Path::new(trimmed))
    }
}

fn color_for(key: &str) -> (u8, u8, u8) {
    let hash = key.bytes().fold(7u32, |acc, byte| {
        acc.wrapping_mul(31).wrapping_add(byte as u32)
    });
    (
        55 + (hash % 90) as u8,
        70 + ((hash >> 4) % 80) as u8,
        85 + ((hash >> 8) % 90) as u8,
    )
}

fn load_texture(ctx: &egui::Context, name: &str, path: &Path) -> Option<egui::TextureHandle> {
    let image = image::open(path).ok()?.to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    Some(ctx.load_texture(
        name,
        egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw()),
        egui::TextureOptions::LINEAR,
    ))
}

impl eframe::App for ServerBoxApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if !self.zoom_applied {
            for theme in [egui::Theme::Dark, egui::Theme::Light] {
                ui.ctx().style_mut_of(theme, |style| {
                    for font_id in style.text_styles.values_mut() {
                        font_id.size = 14.0;
                    }
                });
            }
            ui.ctx().set_zoom_factor(1.25);
            self.zoom_applied = true;
        }
        self.drain_messages();
        if self.last_snapshot.elapsed() > Duration::from_secs(2) {
            self.refresh_snapshot();
        }

        egui::Panel::left("tabs").show(ui, |ui| {
            ui.selectable_value(&mut self.tab, Tab::Dashboard, "Dashboard");
            ui.selectable_value(&mut self.tab, Tab::Settings, "Settings");
            ui.selectable_value(&mut self.tab, Tab::Addons, "Addons");
            ui.selectable_value(&mut self.tab, Tab::Config, "Config");
            ui.selectable_value(&mut self.tab, Tab::Console, "Console");
        });

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| match self.tab {
                Tab::Dashboard => self.dashboard(ui),
                Tab::Settings => self.settings(ui),
                Tab::Addons => self.addons_tab(ui),
                Tab::Config => self.config_tab(ui),
                Tab::Console => self.console_tab(ui),
            });
        });
    }
}

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt().with_env_filter("warn").init();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("L4D2 ServerBox")
            .with_inner_size([1080.0, 760.0]),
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
