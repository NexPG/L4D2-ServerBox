#![cfg_attr(windows, windows_subsystem = "windows")]
// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui;
use serverbox_core::addons::{self, AddonEntry};
use serverbox_core::catalog::{self, Campaign};
use serverbox_core::config::{self, AppConfig, AppPaths, ServerProfile};
use serverbox_core::docker::{self, DockerClient, ResourceStats};
use serverbox_core::status::{self, QueryStatus};
use serverbox_core::{Error, Result, rcon, steam};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Dashboard,
    Containers,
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
    created: bool,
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
    ttx: Sender<HashMap<u64, String>>,
    trx: Receiver<HashMap<u64, String>>,
    atex: Sender<(String, Vec<u8>, u32, u32)>,
    arx: Receiver<(String, Vec<u8>, u32, u32)>,
    status: String,
    docker_ok: bool,
    zoom_applied: bool,
    repaint: Option<egui::Context>,
    texture_budget: usize,
    last_docker_check: Instant,
    confirm_delete: bool,
    copy_toast: Option<Instant>,
    pull_active: bool,
    pull_current: u64,
    pull_total: u64,
    pull_speed: String,
    pull_last_bytes: Option<(u64, Instant)>,

    ip: String,
    port_popup: bool,
    port_edit: String,

    campaigns: Vec<Campaign>,
    campaign_index: usize,
    chapter_index: usize,
    mode_options: Vec<String>,
    difficulty_options: Vec<String>,

    image: String,
    local_game_path: String,
    local_addons: Vec<AddonEntry>,
    server_addons: Vec<AddonEntry>,
    addon_titles: HashMap<String, String>,
    selected_addons: HashSet<String>,
    last_addons_refresh: Instant,
    sync_done: usize,
    sync_total: usize,
    syncing: bool,

    new_hostname: String,

    config_files: Vec<String>,
    config_selected: String,
    config_text: String,

    console_input: String,
    console_history: Vec<String>,
    history_index: usize,
    console_lines: Vec<ConsoleLine>,

    textures: HashMap<String, egui::TextureHandle>,
    no_texture: HashSet<String>,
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
        let (ttx, trx) = channel();
        let (atex, arx) = channel();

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
            ip: local_ip(),
            port_popup: false,
            port_edit: profile.port.to_string(),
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
            ttx,
            trx,
            atex,
            arx,
            status: String::new(),
            zoom_applied: false,
            repaint: None,
            texture_budget: 6,
            last_docker_check: Instant::now() - Duration::from_secs(10),
            confirm_delete: false,
            copy_toast: None,
            pull_active: false,
            pull_current: 0,
            pull_total: 0,
            pull_speed: String::new(),
            pull_last_bytes: None,
            local_addons: Vec::new(),
            server_addons: Vec::new(),
            addon_titles: HashMap::new(),
            selected_addons: HashSet::new(),
            last_addons_refresh: Instant::now() - Duration::from_secs(10),
            sync_done: 0,
            sync_total: 0,
            syncing: false,
            new_hostname: String::new(),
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
            no_texture: HashSet::new(),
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
        self.last_docker_check = Instant::now();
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
        let stx = self.stx.clone();
        let repaint = self.repaint.clone();
        if !self.docker_ok {
            let _ = stx.send(Snapshot::default());
            return;
        }
        let Ok(docker) = DockerClient::connect() else {
            let _ = stx.send(Snapshot::default());
            return;
        };
        let name = self.profile.container_name.clone();
        let port = self.profile.port;
        self.runtime.spawn(async move {
            let snapshot = tokio::time::timeout(Duration::from_secs(4), async {
                let created = docker.exists(&name).await;
                let state = if created {
                    docker
                        .state(&name)
                        .await
                        .unwrap_or_else(|_| "unknown".to_string())
                } else {
                    "not created".to_string()
                };
                let resources = if created {
                    docker.resource_stats(&name).await.unwrap_or_default()
                } else {
                    ResourceStats::default()
                };
                let query = match format!("127.0.0.1:{port}").parse() {
                    Ok(address) => status::query(address).await,
                    Err(_) => QueryStatus::default(),
                };
                Snapshot {
                    state,
                    created,
                    resources,
                    query,
                }
            })
            .await
            .unwrap_or_default();
            let _ = stx.send(snapshot);
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
        });
    }

    fn dispatch<F>(&self, label: &'static str, task: F)
    where
        F: Future<Output = Result<String>> + Send + 'static,
    {
        let tx = self.tx.clone();
        let repaint = self.repaint.clone();
        self.runtime.spawn(async move {
            let message = match task.await {
                Ok(text) => text,
                Err(error) => format!("Error: {error}"),
            };
            let _ = tx.send(format!("[{label}] {message}"));
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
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

    fn create_docker_container(&self) {
        let Ok(docker) = DockerClient::connect() else {
            let _ = self
                .tx
                .send("[create] Error: Docker is not running".to_string());
            return;
        };
        let profile = self.profile.clone();
        let paths = self.paths.clone();
        self.dispatch("create", async move {
            let id = docker.create_server(&profile, &paths).await?;
            docker.start(&profile.container_name).await?;
            Ok(format!("created container {id}"))
        });
    }

    fn switch_server(&mut self, id: &str) {
        let Ok(profile) = self.paths.load_profile(id) else {
            return;
        };
        self.profile = profile;
        self.port_edit = self.profile.port.to_string();
        let campaign_id = catalog::campaign_for_map(&self.profile.map);
        self.campaign_index = self
            .campaigns
            .iter()
            .position(|c| c.id == campaign_id)
            .unwrap_or(0);
        self.chapter_index = self
            .campaigns
            .get(self.campaign_index)
            .and_then(|c| c.chapters.iter().position(|ch| ch.map == self.profile.map))
            .unwrap_or(0);
        self.snapshot = Snapshot::default();
        self.cpu_history.clear();
        self.refresh_config_files();
        self.refresh_server_addons();
        self.last_snapshot = Instant::now() - Duration::from_secs(5);
        self.status = format!("Switched to {}", self.profile.hostname);
    }

    fn create_container(&mut self) {
        let base = if self.new_hostname.trim().is_empty() {
            format!("Server {}", self.profiles.len() + 1)
        } else {
            self.new_hostname.trim().to_string()
        };
        let id = base
            .to_lowercase()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect::<String>();
        if self.profiles.iter().any(|p| p.id == id) {
            self.status = "A server with that name already exists".to_string();
            return;
        }
        let port = self.profiles.iter().map(|p| p.port).max().unwrap_or(27014) + 1;
        let profile = ServerProfile {
            id: id.clone(),
            container_name: format!("l4d2-serverbox-{id}"),
            hostname: base.clone(),
            port,
            ..ServerProfile::default()
        };
        match self.paths.save_profile(&profile) {
            Ok(()) => {
                self.profiles = self.paths.profiles().unwrap_or_default();
                self.switch_server(&id);
                self.new_hostname.clear();
            }
            Err(error) => self.status = format!("Error: {error}"),
        }
    }

    fn delete_container(&mut self) {
        let id = self.profile.id.clone();
        if self.profiles.len() <= 1 {
            self.status = "The last server cannot be deleted".to_string();
            return;
        }
        if let Err(error) = self.paths.delete_profile(&id) {
            self.status = format!("Error: {error}");
            return;
        }
        self.profiles = self.paths.profiles().unwrap_or_default();
        let next = self
            .profiles
            .first()
            .map(|p| p.id.clone())
            .unwrap_or_default();
        self.switch_server(&next);
    }

    fn save_profile(&mut self) {
        if let Ok(players) = self.players_text().parse::<u8>() {
            self.profile.max_players = players;
        }
        self.config.image = self.image.clone();
        self.config.local_game_path = Some(PathBuf::from(self.local_game_path.trim()));
        match self
            .paths
            .save_profile(&self.profile)
            .and_then(|_| self.paths.save_config(&self.config))
            .and_then(|_| {
                config::sync_cfg_rcon(&self.paths, &self.profile.id, &self.profile.rcon_password)
            }) {
            Ok(()) => self.status = "Settings saved (recreate the server to apply)".to_string(),
            Err(error) => self.status = format!("Error: {error}"),
        }
    }

    fn players_text(&self) -> String {
        self.profile.max_players.to_string()
    }

    fn drain_messages(&mut self) {
        let mut refresh = false;
        while let Ok(message) = self.rx.try_recv() {
            self.status = message.clone();
            if message.starts_with("[sync]") || message.starts_with("[install]") {
                refresh = true;
            }
            if let Some(body) = message.strip_prefix("[docker] OK ") {
                self.docker_ok = true;
                self.status = format!("Docker connected: {body}");
            } else if let Some(body) = message.strip_prefix("[docker] OFF ") {
                self.docker_ok = false;
                self.status = format!("Docker unavailable: {body}");
            }
            if let Some(body) = message.strip_prefix("[pull] Downloading: ")
                && let Some((current, total)) = body.split_once('/')
                && let (Ok(current), Ok(total)) = (current.parse::<u64>(), total.parse::<u64>())
            {
                let now = Instant::now();
                if let Some((last, when)) = self.pull_last_bytes {
                    let elapsed = when.elapsed().as_secs_f64();
                    if elapsed > 0.0 && current > last {
                        let mb_per_sec = (current - last) as f64 / elapsed / 1_000_000.0;
                        self.pull_speed = format!("{mb_per_sec:.1} MB/s");
                    }
                }
                self.pull_last_bytes = Some((current, now));
                self.pull_current = current;
                self.pull_total = total;
                self.pull_active = true;
            } else if message.starts_with("[pull] ") {
                self.pull_active = false;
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
        while let Ok((key, rgba, width, height)) = self.arx.try_recv() {
            if rgba.is_empty() {
                self.no_texture.insert(key);
                continue;
            }
            if let Some(ctx) = &self.repaint {
                let texture = ctx.load_texture(
                    &key,
                    egui::ColorImage::from_rgba_unmultiplied(
                        [width as usize, height as usize],
                        &rgba,
                    ),
                    egui::TextureOptions::LINEAR,
                );
                self.textures.insert(key, texture);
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
        while let Ok(titles) = self.trx.try_recv() {
            for (id, title) in titles {
                self.addon_titles.insert(id.to_string(), title);
            }
        }
        if refresh {
            self.refresh_server_addons();
        }
    }

    fn preload_addon_art(&mut self) {
        let server_dir = self.paths.addons_dir(&self.profile.id);
        let game_root = self.game_root().map(Path::to_path_buf);
        let mut jobs: Vec<(String, PathBuf)> = Vec::new();
        for entry in self.local_addons.iter().chain(self.server_addons.iter()) {
            let key = format!("addon:{}", entry.path);
            if self.textures.contains_key(&key) || self.no_texture.contains(&key) {
                continue;
            }
            let paths = addons::addon_preview_paths(game_root.as_deref(), &server_dir, &entry.path);
            if let Some(path) = paths.into_iter().next() {
                jobs.push((key, path));
            } else {
                self.no_texture.insert(key);
            }
        }
        if jobs.is_empty() {
            return;
        }
        let tx = self.atex.clone();
        let repaint = self.repaint.clone();
        self.runtime.spawn_blocking(move || {
            for (key, path) in jobs {
                let data = image::open(&path)
                    .ok()
                    .map(|image| image.to_rgba8())
                    .map(|image| {
                        image::imageops::resize(
                            &image,
                            44,
                            44,
                            image::imageops::FilterType::Triangle,
                        )
                    })
                    .map(|image| image.as_raw().clone())
                    .unwrap_or_default();
                let _ = tx.send((key, data, 44, 44));
            }
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
        });
    }

    fn refresh_local_addons(&mut self) {
        let path = PathBuf::from(self.local_game_path.trim());
        self.local_addons = addons::local_addons(&path).unwrap_or_default();
        self.textures.clear();
        self.no_texture.clear();
        self.load_addon_titles();
        self.preload_addon_art();
    }

    fn refresh_server_addons(&mut self) {
        self.server_addons =
            addons::server_addons(&self.paths.addons_dir(&self.profile.id)).unwrap_or_default();
        self.last_addons_refresh = Instant::now();
        self.load_addon_titles();
        self.preload_addon_art();
    }

    fn load_addon_titles(&mut self) {
        let ids: Vec<u64> = self
            .server_addons
            .iter()
            .chain(self.local_addons.iter())
            .filter_map(|entry| {
                entry
                    .path
                    .strip_prefix("workshop/")?
                    .trim_end_matches(".vpk")
                    .parse::<u64>()
                    .ok()
            })
            .filter(|id| !self.addon_titles.contains_key(&id.to_string()))
            .take(50)
            .collect();
        if ids.is_empty() {
            return;
        }
        let ttx = self.ttx.clone();
        let repaint = self.repaint.clone();
        self.runtime.spawn(async move {
            if let Ok(titles) = steam::published_titles(&ids).await {
                let _ = ttx.send(titles);
                if let Some(ctx) = repaint {
                    ctx.request_repaint();
                }
            }
        });
    }

    fn refresh_config_files(&mut self) {
        self.config_files = self.paths.cfg_files(&self.profile.id).unwrap_or_default();
        if !self.config_files.contains(&self.config_selected) {
            self.config_selected = self.config_files.first().cloned().unwrap_or_default();
        }
        if self.config_selected.is_empty() {
            self.config_text.clear();
        } else {
            self.config_text = config::read_text(
                &self
                    .paths
                    .cfg_dir(&self.profile.id)
                    .join(&self.config_selected),
            )
            .unwrap_or_else(|error| format!("// {error}"));
        }
    }

    fn save_config_text(&mut self) {
        if self.config_selected.is_empty() {
            self.status = "Select a config file first".to_string();
            return;
        }
        let path = self
            .paths
            .cfg_dir(&self.profile.id)
            .join(&self.config_selected);
        match config::write_text(&path, &self.config_text) {
            Ok(()) => self.status = format!("Saved {}", path.display()),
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

    fn selected_addons_toggle(&mut self, path: &str, selected: bool) {
        if selected {
            self.selected_addons.insert(path.to_string());
        } else {
            self.selected_addons.remove(path);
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
        let trimmed = self.local_game_path.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(Path::new(trimmed))
        }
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
        if self.no_texture.contains(key) || self.texture_budget == 0 {
            return None;
        }
        self.texture_budget -= 1;
        let loaded = candidates
            .iter()
            .find(|path| path.is_file())
            .and_then(|path| load_texture(ctx, key, path));
        if let Some(texture) = loaded {
            self.textures.insert(key.to_string(), texture.clone());
            return Some(texture);
        }
        self.no_texture.insert(key.to_string());
        None
    }

    fn map_preview(&mut self, ui: &mut egui::Ui, map: &str) {
        let width = ui.available_width().clamp(260.0, 420.0);
        let size = egui::vec2(width, width * 0.23);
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
        let size = egui::vec2(44.0, 44.0);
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

    fn map_chapter_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let campaigns: Vec<(usize, String)> = self
                .campaigns
                .iter()
                .enumerate()
                .map(|(i, c)| (i, c.title.clone()))
                .collect();
            let selected = campaigns
                .get(self.campaign_index)
                .map(|c| c.1.clone())
                .unwrap_or_default();
            egui::ComboBox::from_label("Campaign")
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(260.0)
                        .show(ui, |ui| {
                            for (index, title) in campaigns {
                                if ui
                                    .selectable_value(&mut self.campaign_index, index, title)
                                    .changed()
                                {
                                    self.chapter_index = 0;
                                }
                            }
                        });
                });
            ui.add_space(8.0);
            let chapters: Vec<(usize, String, String)> = self
                .campaigns
                .get(self.campaign_index)
                .map(|campaign| {
                    campaign
                        .chapters
                        .iter()
                        .enumerate()
                        .map(|(i, ch)| (i, ch.map.clone(), ch.label.clone()))
                        .collect()
                })
                .unwrap_or_default();
            let selected = chapters
                .get(self.chapter_index)
                .map(|c| c.2.clone())
                .unwrap_or_default();
            egui::ComboBox::from_label("Chapter")
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(260.0)
                        .show(ui, |ui| {
                            for (index, _, label) in chapters {
                                ui.selectable_value(&mut self.chapter_index, index, label);
                            }
                        });
                });
        });
        if let Some(chapter) = self
            .campaigns
            .get(self.campaign_index)
            .and_then(|c| c.chapters.get(self.chapter_index))
        {
            self.profile.map = chapter.map.clone();
        }
        self.map_preview(ui, &self.profile.map.clone());
    }

    fn mode_difficulty_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let modes = self.mode_options.clone();
            egui::ComboBox::from_label("Mode")
                .selected_text(self.profile.game_mode.clone())
                .show_ui(ui, |ui| {
                    for mode in modes {
                        ui.selectable_value(&mut self.profile.game_mode, mode.clone(), mode);
                    }
                });
            ui.add_space(8.0);
            let allowed = catalog::difficulty_allowed(&self.profile.game_mode);
            ui.add_enabled_ui(allowed, |ui| {
                let difficulties = self.difficulty_options.clone();
                egui::ComboBox::from_label("Difficulty")
                    .selected_text(if allowed {
                        self.profile.difficulty.clone()
                    } else {
                        "n/a".to_string()
                    })
                    .show_ui(ui, |ui| {
                        for difficulty in difficulties {
                            ui.selectable_value(
                                &mut self.profile.difficulty,
                                difficulty.clone(),
                                difficulty,
                            );
                        }
                    });
            });
        });
    }

    fn sparkline(&self, ui: &mut egui::Ui) {
        let size = egui::vec2(120.0, 28.0);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let painter = ui.painter_at(rect);
        if self.cpu_history.len() < 2 {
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
        ui.set_width(ui.available_width());
        ui.heading(format!("Server: {}", self.profile.hostname));
        ui.add_space(8.0);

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
                ui.add_space(16.0);
                ui.label("Server");
                if !self.docker_ok {
                    ui.colored_label(egui::Color32::GRAY, "UNKNOWN — start Docker to check");
                } else if self.snapshot.created {
                    if self.snapshot.state == "running" {
                        ui.colored_label(
                            egui::Color32::from_rgb(80, 220, 120),
                            "CREATED · RUNNING",
                        );
                    } else {
                        ui.colored_label(
                            egui::Color32::from_rgb(255, 190, 90),
                            "CREATED · STOPPED",
                        );
                    }
                } else {
                    ui.colored_label(egui::Color32::from_rgb(255, 110, 110), "NOT CREATED");
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(format!(
                    "Map: {}",
                    self.snapshot
                        .query
                        .map
                        .as_deref()
                        .unwrap_or(&self.profile.map)
                ));
                ui.add_space(12.0);
                ui.label(format!(
                    "Players: {}/{}",
                    self.snapshot.query.players.unwrap_or(0),
                    self.snapshot
                        .query
                        .max_players
                        .unwrap_or(self.profile.max_players)
                ));
                ui.add_space(12.0);
                ui.label(format!(
                    "CPU: ~{}%",
                    self.snapshot
                        .resources
                        .cpu_percent
                        .map(|v| format!("{v:.0}"))
                        .unwrap_or_else(|| "n/a".to_string())
                ));
                ui.add_space(12.0);
                ui.label(format!(
                    "RAM: {} MB",
                    self.snapshot
                        .resources
                        .memory_mb
                        .map(|v| format!("{v:.0}"))
                        .unwrap_or_else(|| "n/a".to_string())
                ));
                ui.add_space(12.0);
                self.sparkline(ui);
            });
        });

        ui.add_space(12.0);
        ui.group(|ui| {
            ui.horizontal(|ui| {
                ui.label(format!("IP: {}", self.ip));
                ui.add_space(8.0);
                ui.label(format!("Port: {}", self.profile.port));
                if ui.button("Change port").clicked() {
                    self.port_popup = true;
                    self.port_edit = self.profile.port.to_string();
                }
                ui.add_space(6.0);
                if ui
                    .button("⧉")
                    .on_hover_text("Copy IP:port to clipboard")
                    .clicked()
                {
                    ui.ctx()
                        .copy_text(format!("{}:{}", self.ip, self.profile.port));
                    self.copy_toast = Some(Instant::now());
                }
                if self
                    .copy_toast
                    .is_some_and(|when| when.elapsed() < Duration::from_secs(2))
                {
                    ui.colored_label(egui::Color32::from_rgb(80, 220, 120), "Copied");
                }
            });
        });

        ui.add_space(16.0);
        ui.heading("Quick settings");
        ui.add_space(8.0);
        egui::Frame::group(ui.style())
            .inner_margin(14.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Hostname");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.profile.hostname).desired_width(420.0),
                    );
                });
                ui.add_space(12.0);
                self.map_chapter_row(ui);
                ui.add_space(12.0);
                self.mode_difficulty_row(ui);
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.label("Players");
                    let mut players = self.players_text().parse::<u8>().unwrap_or(8).to_string();
                    if ui
                        .add(egui::TextEdit::singleline(&mut players).desired_width(80.0))
                        .changed()
                        && let Ok(value) = players.parse::<u8>()
                    {
                        self.profile.max_players = value;
                    }
                });
                ui.add_space(12.0);
                if ui.button("Save quick settings").clicked() {
                    self.save_profile();
                }
            });

        ui.add_space(16.0);
        ui.heading("Actions");
        ui.add_space(8.0);
        egui::Frame::group(ui.style())
            .inner_margin(14.0)
            .show(ui, |ui| {
                ui.label("Server lifecycle");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if !self.docker_ok {
                        ui.colored_label(egui::Color32::GRAY, "Start Docker to control the server");
                    } else {
                        for action in ["start", "stop", "restart"] {
                            if ui.button(action).clicked() {
                                self.docker_action(action, action);
                            }
                            ui.add_space(12.0);
                        }
                    }
                });
                ui.add_space(14.0);
                ui.label("Image and monitoring");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .button("Pull image")
                        .on_hover_text("Download or update the server image")
                        .clicked()
                    {
                        let Ok(docker) = DockerClient::connect() else {
                            self.status = "Docker is not running".to_string();
                            return;
                        };
                        let image = self.image.clone();
                        let tx = self.tx.clone();
                        self.pull_active = true;
                        self.pull_current = 0;
                        self.pull_total = 0;
                        self.pull_last_bytes = None;
                        self.dispatch("pull", async move {
                            docker
                                .pull_image(&image, |line| {
                                    let _ = tx.send(format!("[pull] {line}"));
                                })
                                .await?;
                            Ok(format!("image ready: {image}"))
                        });
                    }
                    ui.add_space(12.0);
                    if ui
                        .button("Refresh stats")
                        .on_hover_text("Recheck Docker, players and resources")
                        .clicked()
                    {
                        self.check_docker();
                        self.refresh_snapshot();
                    }
                });
                if self.pull_active || self.pull_total > 0 {
                    ui.add_space(8.0);
                    let fraction = if self.pull_total == 0 {
                        0.0
                    } else {
                        self.pull_current as f32 / self.pull_total as f32
                    };
                    let text = format!(
                        "{} MB / {} MB {}",
                        self.pull_current / 1_000_000,
                        self.pull_total / 1_000_000,
                        self.pull_speed
                    );
                    ui.add(egui::ProgressBar::new(fraction).text(text));
                }
            });
    }

    fn containers_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Servers");
        ui.label("Choose a server, then edit its settings below. Adding a profile does not start Docker.");
        ui.add_space(10.0);

        egui::Frame::group(ui.style())
            .inner_margin(14.0)
            .show(ui, |ui| {
                ui.heading("Saved servers");
                ui.add_space(6.0);
                for profile in self.profiles.clone() {
                    let selected = profile.id == self.profile.id;
                    ui.horizontal(|ui| {
                        if ui.radio(selected, "").clicked() && !selected {
                            self.switch_server(&profile.id);
                        }
                        ui.label(format!("{}   port {}", profile.hostname, profile.port));
                        if selected {
                            ui.colored_label(egui::Color32::from_rgb(80, 220, 120), "selected");
                        }
                    });
                }
                ui.add_space(10.0);
                ui.label(
                    "Add a server profile (name only — container name and port are generated)",
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("Name");
                    ui.add(egui::TextEdit::singleline(&mut self.new_hostname).desired_width(260.0));
                    ui.add_space(10.0);
                    if ui.button("Add server").clicked() {
                        self.create_container();
                    }
                });
                ui.add_space(8.0);
                let delete_button = ui.add(
                    egui::Button::new("Delete selected server profile")
                        .fill(egui::Color32::from_rgb(150, 45, 45)),
                );
                if delete_button
                    .on_hover_text(
                        "Removes only the saved settings; Docker container and files stay",
                    )
                    .clicked()
                {
                    self.confirm_delete = true;
                }
            });

        ui.add_space(16.0);
        egui::Frame::group(ui.style())
            .inner_margin(14.0)
            .show(ui, |ui| {
                ui.heading(format!("Settings of: {}", self.profile.hostname));
                ui.add_space(6.0);
                ui.label("Docker container name");
                ui.text_edit_singleline(&mut self.profile.container_name);
                ui.add_space(8.0);
                ui.label("Server image");
                ui.text_edit_singleline(&mut self.image);
                ui.add_space(10.0);
                ui.label("Container resources (srcds is 32-bit and mostly single-threaded)");
                ui.add(
                    egui::Slider::new(&mut self.profile.memory_mb, 1024..=8192)
                        .step_by(512.0)
                        .text("RAM (MB)"),
                );
                ui.add(egui::Slider::new(&mut self.profile.cpu_cores, 1..=4).text("CPU cores"));
                ui.add_space(8.0);
                ui.label("RCON password");
                ui.add(egui::TextEdit::singleline(&mut self.profile.rcon_password).password(true));
                ui.add_space(10.0);
                if ui.button("Save server settings").clicked() {
                    self.save_profile();
                }
            });

        ui.add_space(16.0);
        egui::Frame::group(ui.style())
            .inner_margin(14.0)
            .show(ui, |ui| {
                ui.heading("Docker container of this server");
                ui.add_space(6.0);
                if !self.docker_ok {
                    ui.colored_label(
                        egui::Color32::GRAY,
                        "Docker is not running — start it to manage the container",
                    );
                } else {
                    ui.horizontal(|ui| {
                        ui.label("Status");
                        if self.snapshot.created {
                            ui.colored_label(egui::Color32::from_rgb(80, 220, 120), "CREATED");
                        } else {
                            ui.colored_label(egui::Color32::from_rgb(255, 110, 110), "NOT CREATED");
                        }
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button("Create container")
                            .on_hover_text("Create and start this server in Docker")
                            .clicked()
                        {
                            self.create_docker_container();
                        }
                        ui.add_space(10.0);
                        if ui
                            .button("Remove container")
                            .on_hover_text("Delete the Docker container (files stay on disk)")
                            .clicked()
                        {
                            self.docker_action("remove", "remove");
                        }
                    });
                }
            });
    }

    fn addons_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Addons");
        ui.add_space(6.0);

        let total_art = self.local_addons.len() + self.server_addons.len();
        let loaded_art = self.textures.len() + self.no_texture.len();
        if total_art > 0 && loaded_art < total_art {
            ui.add(
                egui::ProgressBar::new(loaded_art as f32 / total_art as f32)
                    .text(format!("Loading addon art {loaded_art}/{total_art}")),
            );
            ui.ctx().request_repaint();
        }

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
            ui.label("Drop .vpk here to install on this server");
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
                if ui.button("Sync all from game").clicked() {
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
        ui.add_space(6.0);
        ui.columns(2, |columns| {
            columns[0].heading("In the game");
            columns[0].horizontal(|ui| {
                ui.label(format!("{} addons", self.local_addons.len()));
                ui.add_space(8.0);
                if ui.button("Refresh game list").clicked() {
                    self.refresh_local_addons();
                }
            });
            let game_entries = self.local_addons.clone();
            let game_titles = self.addon_titles.clone();
            let game_selected = self.selected_addons.clone();
            let row_height = 36.0;
            egui::ScrollArea::vertical()
                .id_salt("game_addons_scroll")
                .auto_shrink([false, false])
                .show_rows(
                    &mut columns[0],
                    row_height,
                    game_entries.len(),
                    |ui, rows| {
                        for index in rows {
                            let entry = &game_entries[index];
                            ui.horizontal(|ui| {
                                ui.set_height(row_height);
                                ui.label(format!("{}.", index + 1));
                                let mut selected = game_selected.contains(&entry.path);
                                if ui.checkbox(&mut selected, "").changed() {
                                    self.selected_addons_toggle(&entry.path, selected);
                                }
                                self.addon_icon(ui, &entry.path);
                                let title = title_for(&entry.path, &game_titles);
                                ui.add(egui::Label::new(title).truncate())
                                    .on_hover_text(entry.path.as_str());
                            });
                        }
                    },
                );

            columns[1].heading("On the server");
            columns[1].horizontal(|ui| {
                ui.label(format!("{} addons", self.server_addons.len()));
                ui.add_space(8.0);
                if ui.button("Refresh").clicked() {
                    self.refresh_server_addons();
                }
            });
            let server_entries = self.server_addons.clone();
            let server_titles = self.addon_titles.clone();
            let server_selected = self.selected_addons.clone();
            egui::ScrollArea::vertical()
                .id_salt("server_addons_scroll")
                .auto_shrink([false, false])
                .show_rows(
                    &mut columns[1],
                    row_height,
                    server_entries.len(),
                    |ui, rows| {
                        for index in rows {
                            let entry = &server_entries[index];
                            ui.horizontal(|ui| {
                                ui.set_height(row_height);
                                ui.label(format!("{}.", index + 1));
                                let mut selected = server_selected.contains(&entry.path);
                                if ui.checkbox(&mut selected, "").changed() {
                                    self.selected_addons_toggle(&entry.path, selected);
                                }
                                self.addon_icon(ui, &entry.path);
                                let title = title_for(&entry.path, &server_titles);
                                ui.add(egui::Label::new(title).truncate())
                                    .on_hover_text(entry.path.as_str());
                            });
                        }
                    },
                );
        });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let selected: Vec<String> = self.selected_addons.iter().cloned().collect();
            let game = PathBuf::from(self.local_game_path.trim());
            let server = self.paths.addons_dir(&self.profile.id);
            if ui.button("Copy selected from game").clicked() {
                match addons::copy_selected_to_server(&game, &server, &selected) {
                    Ok(count) => self.status = format!("Copied {count} addons"),
                    Err(error) => self.status = format!("Error: {error}"),
                }
                self.refresh_server_addons();
            }
            ui.add_space(8.0);
            let all: Vec<String> = self.server_addons.iter().map(|e| e.path.clone()).collect();
            if ui.button("Copy all from game").clicked() {
                match addons::copy_selected_to_server(&game, &server, &all) {
                    Ok(count) => self.status = format!("Copied {count} addons"),
                    Err(error) => self.status = format!("Error: {error}"),
                }
                self.refresh_server_addons();
            }
            ui.add_space(8.0);
            if ui.button("Delete selected").clicked() {
                match addons::remove_addons(&server, &selected, false) {
                    Ok(count) => self.status = format!("Deleted {count} addons"),
                    Err(error) => self.status = format!("Error: {error}"),
                }
                self.selected_addons.clear();
                self.refresh_server_addons();
            }
            ui.add_space(8.0);
            if ui.button("Delete all").clicked() {
                match addons::remove_addons(&server, &[], true) {
                    Ok(count) => self.status = format!("Deleted {count} addons"),
                    Err(error) => self.status = format!("Error: {error}"),
                }
                self.selected_addons.clear();
                self.refresh_server_addons();
            }
        });
    }

    fn config_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Launch arguments");
        ui.add_space(6.0);
        ui.label("Applied after container recreate");
        ui.add(
            egui::TextEdit::singleline(&mut self.profile.extra_args).desired_width(f32::INFINITY),
        );
        if ui.button("Save launch arguments").clicked() {
            self.save_profile();
        }
        ui.add_space(12.0);
        ui.separator();
        ui.heading("Config files");
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let names = self.config_files.clone();
            egui::ComboBox::from_label("File")
                .selected_text(self.config_selected.clone())
                .show_ui(ui, |ui| {
                    for name in names {
                        if ui
                            .selectable_value(&mut self.config_selected, name.clone(), name)
                            .changed()
                        {
                            self.config_text = config::read_text(
                                &self
                                    .paths
                                    .cfg_dir(&self.profile.id)
                                    .join(&self.config_selected),
                            )
                            .unwrap_or_default();
                        }
                    }
                });
            ui.add_space(8.0);
            if ui.button("Open").clicked() {
                let path = self
                    .paths
                    .cfg_dir(&self.profile.id)
                    .join(&self.config_selected);
                self.config_text =
                    config::read_text(&path).unwrap_or_else(|error| format!("// {error}"));
            }
            ui.add_space(8.0);
            if ui.button("Save").clicked() {
                self.save_config_text();
            }
        });
        ui.add_space(6.0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut self.config_text)
                    .desired_width(f32::INFINITY)
                    .desired_rows(34)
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

        let terminal_size = egui::vec2(
            ui.available_width(),
            (ui.available_height() - 8.0).max(260.0),
        );
        let (rect, _) = ui.allocate_exact_size(terminal_size, egui::Sense::hover());
        ui.painter()
            .rect_filled(rect, 8.0, egui::Color32::from_rgb(18, 20, 24));
        ui.painter().rect_stroke(
            rect,
            8.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(70, 80, 95)),
            egui::StrokeKind::Inside,
        );
        let inner = rect.shrink(14.0);
        let mut terminal = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(inner)
                .layout(egui::Layout::top_down(egui::Align::LEFT)),
        );
        let output_height = (inner.height() - 34.0).max(100.0);
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .max_height(output_height)
            .auto_shrink([false, false])
            .show(&mut terminal, |ui| {
                for line in &self.console_lines {
                    let color = if line.command {
                        egui::Color32::from_rgb(120, 220, 140)
                    } else {
                        egui::Color32::from_rgb(200, 210, 220)
                    };
                    ui.colored_label(color, line.text.as_str());
                }
            });
        terminal.add_space(6.0);
        terminal.horizontal(|ui| {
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
    }
}

fn local_ip() -> String {
    if let Ok(socket) = UdpSocket::bind("0.0.0.0:0")
        && socket.connect("8.8.8.8:80").is_ok()
        && let Ok(address) = socket.local_addr()
    {
        return address.ip().to_string();
    }
    "127.0.0.1".to_string()
}

fn title_for(path: &str, titles: &HashMap<String, String>) -> String {
    if let Some(id) = path.strip_prefix("workshop/")
        && let Some(title) = titles.get(id.trim_end_matches(".vpk"))
    {
        return format!("{title} [{path}]");
    }
    path.to_string()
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

fn window_icon() -> Option<egui::IconData> {
    let image = image::load_from_memory(include_bytes!("../../../assets/icon.png")).ok()?;
    let image = image.to_rgba8();
    let image = image::imageops::resize(&image, 64, 64, image::imageops::FilterType::Lanczos3);
    Some(egui::IconData {
        rgba: image.as_raw().clone(),
        width: 64,
        height: 64,
    })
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
        self.repaint = Some(ui.ctx().clone());
        self.texture_budget = 6;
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
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::Title(format!(
                "L4D2 ServerBox — {}",
                self.profile.hostname
            )));
        self.drain_messages();
        if self.last_docker_check.elapsed() > Duration::from_secs(5) {
            self.last_docker_check = Instant::now();
            let tx = self.tx.clone();
            let repaint = ui.ctx().clone();
            self.runtime.spawn(async move {
                let result = tokio::time::timeout(Duration::from_secs(4), async {
                    let docker = DockerClient::connect()?;
                    docker.ping().await
                })
                .await;
                let message = match result {
                    Ok(Ok(response)) => format!("[docker] OK {response}"),
                    Ok(Err(error)) => format!("[docker] OFF {error}"),
                    Err(_) => "[docker] OFF timeout".to_string(),
                };
                let _ = tx.send(message);
                repaint.request_repaint();
            });
        }
        if self.last_snapshot.elapsed() > Duration::from_secs(2) {
            self.refresh_snapshot();
        }

        egui::Panel::left("tabs")
            .resizable(false)
            .default_size(180.0)
            .show(ui, |ui| {
                ui.selectable_value(&mut self.tab, Tab::Dashboard, "Overview");
                ui.selectable_value(&mut self.tab, Tab::Containers, "Servers");
                ui.selectable_value(&mut self.tab, Tab::Addons, "Addons");
                ui.selectable_value(&mut self.tab, Tab::Config, "Config");
                ui.selectable_value(&mut self.tab, Tab::Console, "Console");
            });

        egui::CentralPanel::default().show(ui, |ui| match self.tab {
            Tab::Addons => self.addons_tab(ui),
            Tab::Console => self.console_tab(ui),
            _ => {
                egui::ScrollArea::vertical().show(ui, |ui| match self.tab {
                    Tab::Dashboard => self.dashboard(ui),
                    Tab::Containers => self.containers_tab(ui),
                    Tab::Config => self.config_tab(ui),
                    _ => unreachable!(),
                });
            }
        });

        let mut confirm_open = self.confirm_delete;
        egui::Window::new("Delete server profile?")
            .open(&mut confirm_open)
            .show(ui.ctx(), |ui| {
                ui.label(format!("Delete \"{}\"?", self.profile.hostname));
                ui.label("The Docker container and files on disk are not removed.");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        self.confirm_delete = false;
                    }
                    ui.add_space(8.0);
                    if ui.button("Delete").clicked() {
                        self.delete_container();
                        self.confirm_delete = false;
                    }
                });
            });
        self.confirm_delete = confirm_open;

        let mut popup_open = self.port_popup;
        egui::Window::new("Change port")
            .open(&mut popup_open)
            .show(ui.ctx(), |ui| {
                ui.label(format!("Server IP: {}", self.ip));
                ui.horizontal(|ui| {
                    ui.label("Port");
                    ui.text_edit_singleline(&mut self.port_edit);
                });
                if ui.button("Save").clicked() {
                    if let Ok(port) = self.port_edit.trim().parse::<u16>() {
                        self.profile.port = port;
                        let _ = self.paths.save_profile(&self.profile);
                        self.status = format!("Port set to {port}");
                    }
                    self.port_popup = false;
                }
            });
        self.port_popup = popup_open;
    }
}

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt().with_env_filter("warn").init();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("L4D2 ServerBox")
            .with_inner_size([1000.0, 760.0])
            .with_min_inner_size(egui::vec2(820.0, 600.0))
            .with_position(egui::pos2(180.0, 80.0))
            .with_resizable(true)
            .with_icon(window_icon().expect("bundled app icon")),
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
