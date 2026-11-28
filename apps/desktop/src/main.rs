// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui;
use serverbox_core::addons::{self, AddonEntry};
use serverbox_core::catalog;
use serverbox_core::config::{AppConfig, AppPaths, ServerProfile};
use serverbox_core::docker::{self, DockerClient};
use serverbox_core::{Error, Result, rcon};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Dashboard,
    Settings,
    Addons,
    Config,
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
    ptx: Sender<(usize, usize)>,
    prx: Receiver<(usize, usize)>,
    status: String,
    logs: String,
    docker_ok: bool,
    zoom_applied: bool,

    image: String,
    port_text: String,
    players_text: String,
    tickrate_text: String,
    map_options: Vec<String>,
    mode_options: Vec<String>,

    local_game_path: String,
    server_addons: Vec<AddonEntry>,
    addon_list: String,
    sync_done: usize,
    sync_total: usize,
    syncing: bool,

    config_files: Vec<String>,
    config_selected: String,
    config_text: String,

    console_input: String,
    console_history: Vec<String>,
    history_index: usize,
    console_output: String,

    textures: HashMap<String, egui::TextureHandle>,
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

        if config.local_game_path.is_none()
            && let Some(detected) = addons::detect_game_path()
        {
            config.local_game_path = Some(detected);
            let _ = paths.save_config(&config);
        }

        let map_options = catalog::available_maps(config.local_game_path.as_deref());
        let mode_options = catalog::modes().iter().map(|s| (*s).to_string()).collect();

        let mut app = Self {
            docker_ok: false,
            runtime,
            paths: paths.clone(),
            image: config.image.clone(),
            port_text: profile.port.to_string(),
            players_text: profile.max_players.to_string(),
            tickrate_text: profile.tickrate.to_string(),
            map_options,
            mode_options,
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
            status: String::new(),
            logs: String::new(),
            zoom_applied: false,
            server_addons: Vec::new(),
            addon_list: String::from("Drop .vpk files into the Addons tab to install them."),
            sync_done: 0,
            sync_total: 0,
            syncing: false,
            config_files: Vec::new(),
            config_selected: String::new(),
            config_text: String::new(),
            console_input: String::new(),
            console_history: Vec::new(),
            history_index: 0,
            console_output: String::from(
                "L4D2 ServerBox RCON console. Type a command and press Enter.\n",
            ),
            textures: HashMap::new(),
        };
        app.check_docker();
        app.refresh_server_addons();
        app.refresh_config_files();
        app.refresh_maps();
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
            self.logs.push_str(&message);
            self.logs.push('\n');
            if message.starts_with("[sync]") || message.starts_with("[install]") {
                refresh = true;
            }
            if let Some(body) = message.strip_prefix("[rcon] ") {
                self.console_output.push_str(body);
                self.console_output.push('\n');
            }
        }
        while let Ok((done, total)) = self.prx.try_recv() {
            self.sync_done = done;
            self.sync_total = total;
            if done >= total {
                self.syncing = false;
            }
        }
        if refresh {
            self.refresh_server_addons();
        }
    }

    fn refresh_maps(&mut self) {
        self.map_options = catalog::available_maps(config_path_game(&self.local_game_path));
        if !self.map_options.contains(&self.profile.map) {
            self.map_options.push(self.profile.map.clone());
        }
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
        self.config_text = serverbox_core::config::read_text(&self.config_path())
            .unwrap_or_else(|error| format!("// {}", error));
    }

    fn save_config_text(&mut self) {
        if self.config_selected.is_empty() {
            self.status = "Select a config file first".to_string();
            return;
        }
        let path = self.config_path();
        match serverbox_core::config::write_text(&path, &self.config_text) {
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
        self.refresh_maps();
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
                self.refresh_maps();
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
        self.console_output.push_str(&format!("> {command}\n"));
        self.console_input.clear();
        let password = self.profile.rcon_password.clone();
        let port = self.profile.port;
        self.dispatch("rcon", async move {
            rcon::command("127.0.0.1", port, &password, &command).await
        });
    }

    fn texture_for(
        &mut self,
        ctx: &egui::Context,
        key: &str,
        name: &str,
        folder: &str,
    ) -> Option<egui::TextureHandle> {
        let cache_key = format!("{folder}:{name}");
        if let Some(texture) = self.textures.get(&cache_key) {
            return Some(texture.clone());
        }
        let candidates = [
            self.paths
                .root
                .join("assets")
                .join(folder)
                .join(format!("{name}.png")),
            self.paths
                .data_dir()
                .join("images")
                .join(folder)
                .join(format!("{name}.png")),
        ];
        let loaded = candidates
            .into_iter()
            .find(|path| path.is_file())
            .and_then(|path| load_texture(ctx, key, &path));
        if let Some(texture) = loaded {
            self.textures.insert(cache_key, texture.clone());
            return Some(texture);
        }
        None
    }

    fn map_preview(&mut self, ui: &mut egui::Ui, map: &str) {
        let size = egui::vec2(360.0, 170.0);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let ctx = ui.ctx().clone();
        if let Some(texture) = self.texture_for(&ctx, &format!("map:{map}"), map, "maps") {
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
                egui::pos2(rect.min.x, rect.max.y - 42.0),
                egui::vec2(rect.width(), 42.0),
            ),
            0.0,
            egui::Color32::from_black_alpha(90),
        );
        let campaign = map.split('_').next().unwrap_or(map).to_uppercase();
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            format!("{campaign}\n{map}"),
            egui::FontId::proportional(19.0),
            egui::Color32::WHITE,
        );
    }

    fn addon_icon(&mut self, ui: &mut egui::Ui, name: &str) {
        let size = egui::vec2(36.0, 36.0);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let ctx = ui.ctx().clone();
        if let Some(texture) = self.texture_for(&ctx, &format!("addon:{name}"), name, "addons") {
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
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "V",
            egui::FontId::proportional(16.0),
            egui::Color32::WHITE,
        );
    }

    fn map_combo(&mut self, ui: &mut egui::Ui) {
        let maps = self.map_options.clone();
        egui::ComboBox::from_label("Map")
            .selected_text(self.profile.map.clone())
            .show_ui(ui, |ui| {
                for map in maps {
                    ui.selectable_value(&mut self.profile.map, map.clone(), map);
                }
            });
        self.map_preview(ui, &self.profile.map.clone());
    }

    fn mode_combo(&mut self, ui: &mut egui::Ui) {
        let modes = self.mode_options.clone();
        egui::ComboBox::from_label("Mode")
            .selected_text(self.profile.game_mode.clone())
            .show_ui(ui, |ui| {
                for mode in modes {
                    ui.selectable_value(&mut self.profile.game_mode, mode.clone(), mode);
                }
            });
    }

    fn dashboard(&mut self, ui: &mut egui::Ui) {
        ui.heading("Server");
        ui.label(self.status.as_str());

        if !self.docker_ok {
            ui.colored_label(
                egui::Color32::YELLOW,
                "Docker is not running. Please start Docker Desktop (Linux containers mode), then press Retry.",
            );
            ui.horizontal(|ui| {
                if ui.button("Launch Docker Desktop").clicked() {
                    match docker::launch_desktop() {
                        Ok(()) => self.status = "Docker Desktop is starting...".to_string(),
                        Err(error) => self.status = format!("Error: {error}"),
                    }
                }
                if ui.button("Retry").clicked() {
                    self.check_docker();
                }
            });
        }

        ui.separator();
        ui.heading("Quick settings");
        ui.horizontal(|ui| {
            ui.label("Hostname");
            ui.text_edit_singleline(&mut self.profile.hostname);
        });
        self.map_combo(ui);
        self.mode_combo(ui);
        ui.horizontal(|ui| {
            ui.label("Port");
            ui.text_edit_singleline(&mut self.port_text);
            ui.label("Players");
            ui.text_edit_singleline(&mut self.players_text);
            ui.label("Tickrate");
            ui.text_edit_singleline(&mut self.tickrate_text);
        });
        if ui.button("Save quick settings").clicked() {
            self.save_profile();
        }

        ui.separator();
        ui.label(format!("Container: {}", self.profile.container_name));
        ui.horizontal(|ui| {
            if ui.button("Create server").clicked() {
                let Ok(docker) = DockerClient::connect() else {
                    self.status = "Docker is not running".to_string();
                    return;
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
            if ui.button("Refresh status").clicked() {
                self.check_docker();
            }
            if ui.button("Load logs").clicked() {
                let Ok(docker) = DockerClient::connect() else {
                    self.status = "Docker is not running".to_string();
                    return;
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
        ui.heading("Settings");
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
                    self.tickrate_text = profile.tickrate.to_string();
                    self.profile = profile;
                    self.refresh_config_files();
                }
                Err(error) => self.status = format!("Error: {error}"),
            }
        }

        ui.label("Container name");
        ui.text_edit_singleline(&mut self.profile.container_name);
        ui.label("Hostname");
        ui.text_edit_singleline(&mut self.profile.hostname);
        self.map_combo(ui);
        self.mode_combo(ui);
        ui.label("Port / players / tickrate");
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.port_text);
            ui.text_edit_singleline(&mut self.players_text);
            ui.text_edit_singleline(&mut self.tickrate_text);
        });
        ui.label("Extra launch arguments");
        ui.text_edit_singleline(&mut self.profile.extra_args);
        ui.label("RCON password");
        ui.add(egui::TextEdit::singleline(&mut self.profile.rcon_password).password(true));
        ui.label("Server image");
        ui.text_edit_singleline(&mut self.image);

        ui.separator();
        ui.label("Local game folder (auto-detected, can be changed manually):");
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.local_game_path);
            if ui.button("Auto-detect").clicked() {
                self.detect_game();
            }
            if ui.button("Browse...").clicked()
                && let Some(path) = rfd::FileDialog::new().pick_folder()
            {
                self.local_game_path = path.to_string_lossy().to_string();
                self.refresh_maps();
            }
        });

        if ui.button("Save settings").clicked() {
            self.save_profile();
        }
        ui.label("Changing launch settings requires Create server again.");
    }

    fn addons_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Addons on the server");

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

        ui.separator();
        ui.label("Sync addons from the local game:");
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.local_game_path);
            if ui.button("Auto-detect").clicked() {
                self.detect_game();
            }
        });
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
        if self.sync_total > 0 {
            let fraction = self.sync_done as f32 / self.sync_total as f32;
            ui.add(
                egui::ProgressBar::new(fraction)
                    .text(format!("{}/{}", self.sync_done, self.sync_total)),
            );
        }

        ui.separator();
        ui.horizontal(|ui| {
            ui.label(format!("Installed addons: {}", self.server_addons.len()));
            if ui.button("Refresh list").clicked() {
                self.refresh_server_addons();
            }
        });
        egui::ScrollArea::vertical()
            .max_height(300.0)
            .show(ui, |ui| {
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
        ui.monospace(self.addon_list.as_str());
    }

    fn config_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Config files");
        let names = self.config_files.clone();
        egui::ComboBox::from_label("File")
            .selected_text(self.config_selected.clone())
            .show_ui(ui, |ui| {
                for name in names {
                    ui.selectable_value(&mut self.config_selected, name.clone(), name);
                }
            });
        ui.horizontal(|ui| {
            if ui.button("Open").clicked() {
                self.load_config_text();
            }
            if ui.button("Save").clicked() {
                self.save_config_text();
            }
            if ui.button("Reload from disk").clicked() {
                self.load_config_text();
            }
        });
        ui.separator();
        ui.add(
            egui::TextEdit::multiline(&mut self.config_text)
                .desired_width(f32::INFINITY)
                .desired_rows(28)
                .code_editor(),
        );
    }

    fn console_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("RCON console");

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

        ui.horizontal(|ui| {
            ui.label(">");
            ui.add(
                egui::TextEdit::singleline(&mut self.console_input)
                    .id_source("rcon_input")
                    .desired_width(f32::INFINITY),
            );
            if ui.button("Send").clicked() || enter {
                self.send_console_command();
            }
        });
        ui.label("Enter to send, Up/Down for history");
        ui.separator();
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .show(ui, |ui| {
                ui.monospace(self.console_output.as_str());
            });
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
            ui.ctx().set_zoom_factor(1.25);
            self.zoom_applied = true;
        }
        self.drain_messages();

        egui::Panel::left("tabs").show(ui, |ui| {
            ui.selectable_value(&mut self.tab, Tab::Dashboard, "Dashboard");
            ui.selectable_value(&mut self.tab, Tab::Settings, "Settings");
            ui.selectable_value(&mut self.tab, Tab::Addons, "Addons");
            ui.selectable_value(&mut self.tab, Tab::Config, "Config");
            ui.selectable_value(&mut self.tab, Tab::Console, "Console");
        });

        egui::CentralPanel::default().show(ui, |ui| match self.tab {
            Tab::Dashboard => self.dashboard(ui),
            Tab::Settings => self.settings(ui),
            Tab::Addons => self.addons_tab(ui),
            Tab::Config => self.config_tab(ui),
            Tab::Console => self.console_tab(ui),
        });
    }
}

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt().with_env_filter("info").init();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("L4D2 ServerBox")
            .with_inner_size([1000.0, 700.0]),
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
