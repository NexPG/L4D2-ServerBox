#![cfg_attr(windows, windows_subsystem = "windows")]
// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{HashMap, HashSet, VecDeque};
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
use serverbox_core::net;
use serverbox_core::status::{self, QueryStatus};
use serverbox_core::{Error, Result, rcon, steam};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Dashboard,
    Containers,
    Addons,
    Config,
    Motd,
    Console,
    Info,
}

enum TitleMessage {
    Titles(HashMap<u64, String>),
    Done { retry_after: Option<Instant> },
}

/// Result of the background VPK scan: campaign list, map previews, and the
/// names of the addons that actually provide maps.
struct CampaignScan {
    campaigns: Vec<catalog::Campaign>,
    images: HashMap<String, PathBuf>,
    map_packs: Vec<String>,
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
    install: Option<(u64, u64)>,
    published_port: Option<u16>,
    crash: bool,
    /// A2S round trip to the local server, in milliseconds.
    ping_ms: Option<u32>,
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
    ttx: Sender<TitleMessage>,
    trx: Receiver<TitleMessage>,
    atex: Sender<(String, Vec<u8>, u32, u32)>,
    arx: Receiver<(String, Vec<u8>, u32, u32)>,
    ctx_tx: Sender<CampaignScan>,
    crx: Receiver<CampaignScan>,
    status: String,
    docker_ok: bool,
    zoom_applied: bool,
    last_title: String,
    repaint: Option<egui::Context>,
    texture_budget: usize,
    last_docker_check: Instant,
    confirm_delete: bool,
    confirm_remove_container: bool,
    confirm_delete_selected_addons: bool,
    confirm_delete_all_addons: bool,
    confirm_delete_motd_image: Option<String>,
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
    map_images: HashMap<String, PathBuf>,
    campaign_index: usize,
    chapter_index: usize,
    mode_options: Vec<String>,
    difficulty_options: Vec<String>,

    image: String,
    local_game_path: String,
    local_addons: Vec<AddonEntry>,
    server_addons: Vec<AddonEntry>,
    local_client_only: HashSet<String>,
    server_client_only: HashSet<String>,
    local_scripts: HashSet<String>,
    server_scripts: HashSet<String>,
    local_client_only_scanned: bool,
    server_client_only_scanned: bool,
    map_pack_titles: Vec<String>,
    campaign_scan_done: bool,
    vpn_adapters: Vec<String>,
    addon_titles: HashMap<String, String>,
    selected_game: HashSet<String>,
    selected_server: HashSet<String>,
    art_total: usize,
    art_loaded: usize,
    players_edit: String,
    dirty: HashSet<String>,
    saved_toast: Option<(String, Instant)>,
    pending_tab: Option<Tab>,
    pending_close: bool,
    sync_diff: Option<addons::SyncDiff>,
    titles_loading: bool,
    title_retry_after: Instant,
    new_profile_name: String,
    create_profile_open: bool,
    rename_profile_open: bool,
    delete_profile_open: bool,
    rename_profile_text: String,
    pending_profile_switch: Option<String>,
    last_addons_refresh: Instant,
    sync_done: usize,
    sync_total: usize,
    syncing: bool,
    addons_restart_notice: bool,
    install_100tick_active: bool,
    install_100tick_done: usize,
    install_100tick_total: usize,
    install_100tick_status: String,
    install_100tick_then_apply: bool,

    new_hostname: String,

    saved_profile: ServerProfile,
    config_files: Vec<String>,
    config_selected: String,
    config_text: String,
    saved_config_text: String,
    motd_text: String,
    saved_motd_text: String,
    image_url_popup: bool,
    image_url_edit: String,
    motd_images: Vec<String>,
    motd_image_url_prefix: String,
    game_path_warning: bool,
    pending_action: Option<String>,
    port_recreate_attempted: bool,

    console_input: String,
    console_history: Vec<String>,
    history_index: usize,
    console_lines: Vec<ConsoleLine>,

    textures: HashMap<String, egui::TextureHandle>,
    no_texture: HashSet<String>,
    snapshot: Snapshot,
    snapshot_ready: bool,
    cpu_history: VecDeque<(Instant, f32)>,
    last_snapshot: Instant,
}

impl ServerBoxApp {
    fn new() -> Result<Self> {
        let runtime = tokio::runtime::Runtime::new()
            .map_err(|e| Error::Config(format!("failed to start async runtime: {e}")))?;
        let paths = AppPaths::discover()?;
        let mut config = paths.load_config()?;
        let profiles = paths.profiles()?;
        let mut profile = profiles.first().cloned().unwrap_or_default();
        let (tx, rx) = channel();
        let (ptx, prx) = channel();
        let (stx, srx) = channel();
        let (ttx, trx) = channel();
        let (atex, arx) = channel();
        let (ctx_tx, crx) = channel();

        let mut startup_warning = String::new();
        if config.local_game_path.is_none()
            && let Some(detected) = addons::detect_game_path()
        {
            config.local_game_path = Some(detected);
            if let Err(error) = paths.save_config(&config) {
                startup_warning = format!("Error: cannot save app settings: {error}");
            }
        }
        config::ensure_default_cfg(&paths, &profile)?;
        config::ensure_managed_cfg_lines(&paths, &profile)?;
        let tick = profile.tickrate;
        config::apply_tick_preset(&paths, &mut profile, tick)?;
        config::ensure_default_motd(&paths, &profile)?;
        let profile = match config::apply_cfg_to_profile(&paths, &profile) {
            Ok(profile) => profile,
            Err(error) => {
                startup_warning = format!("Error: cannot read server.cfg: {error}");
                profile
            }
        };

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
            map_images: HashMap::new(),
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
            profile: profile.clone(),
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
            ctx_tx,
            crx,
            status: String::new(),
            zoom_applied: false,
            last_title: String::new(),
            repaint: None,
            texture_budget: 6,
            last_docker_check: Instant::now() - Duration::from_secs(10),
            confirm_delete: false,
            confirm_remove_container: false,
            confirm_delete_selected_addons: false,
            confirm_delete_all_addons: false,
            confirm_delete_motd_image: None,
            copy_toast: None,
            pull_active: false,
            pull_current: 0,
            pull_total: 0,
            pull_speed: String::new(),
            pull_last_bytes: None,
            local_addons: Vec::new(),
            server_addons: Vec::new(),
            local_client_only: HashSet::new(),
            server_client_only: HashSet::new(),
            local_scripts: HashSet::new(),
            server_scripts: HashSet::new(),
            local_client_only_scanned: false,
            server_client_only_scanned: false,
            map_pack_titles: Vec::new(),
            campaign_scan_done: false,
            vpn_adapters: net::active_vpn_adapters(),
            addon_titles: HashMap::new(),
            selected_game: HashSet::new(),
            selected_server: HashSet::new(),
            art_total: 0,
            art_loaded: 0,
            players_edit: String::new(),
            dirty: HashSet::new(),
            saved_toast: None,
            pending_tab: None,
            pending_close: false,
            sync_diff: None,
            titles_loading: false,
            title_retry_after: Instant::now(),
            new_profile_name: String::new(),
            create_profile_open: false,
            rename_profile_open: false,
            delete_profile_open: false,
            rename_profile_text: String::new(),
            pending_profile_switch: None,
            last_addons_refresh: Instant::now() - Duration::from_secs(10),
            sync_done: 0,
            sync_total: 0,
            syncing: false,
            addons_restart_notice: false,
            install_100tick_active: false,
            install_100tick_done: 0,
            install_100tick_total: 0,
            install_100tick_status: String::new(),
            install_100tick_then_apply: false,
            new_hostname: String::new(),
            saved_profile: profile.clone(),
            config_files: Vec::new(),
            config_selected: String::new(),
            config_text: String::new(),
            saved_config_text: String::new(),
            motd_text: String::new(),
            saved_motd_text: String::new(),
            image_url_popup: false,
            image_url_edit: String::new(),
            motd_images: Vec::new(),
            motd_image_url_prefix: String::new(),
            game_path_warning: false,
            pending_action: None,
            port_recreate_attempted: false,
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
            snapshot_ready: false,
            cpu_history: VecDeque::new(),
            last_snapshot: Instant::now() - Duration::from_secs(5),
        };
        app.players_edit = app.profile.max_players.to_string();
        app.addon_titles = paths.load_titles();
        if let Ok(tab) = std::env::var("SERVERBOX_TAB") {
            app.tab = match tab.as_str() {
                "server" => Tab::Containers,
                "addons" => Tab::Addons,
                "config" => Tab::Config,
                "motd" => Tab::Motd,
                "console" => Tab::Console,
                "info" => Tab::Info,
                _ => Tab::Dashboard,
            };
        }
        app.check_docker();
        app.refresh_server_addons();
        app.refresh_local_addons();
        app.refresh_campaigns();
        app.refresh_config_files();
        app.sync_profile_from_cfg();
        app.check_game_path();
        if !startup_warning.is_empty() {
            app.status = startup_warning;
        }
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
                let mut ping_ms: Option<u32> = None;
                let query = match format!("127.0.0.1:{port}").parse() {
                    Ok(address) => {
                        let started = Instant::now();
                        let query = status::query(address).await;
                        ping_ms = query
                            .map
                            .is_some()
                            .then(|| started.elapsed().as_millis() as u32);
                        query
                    }
                    Err(_) => QueryStatus::default(),
                };
                let logs = if created {
                    docker.logs(&name, 80).await.ok()
                } else {
                    None
                };
                let install = logs.as_deref().and_then(docker::steamcmd_progress);
                let crash = logs.as_deref().is_some_and(|logs| {
                    logs.contains("pure virtual method called")
                        || logs.contains("core dumped")
                        || logs.contains("Aborted")
                });
                let published_port = if created {
                    docker.published_game_port(&name).await.ok().flatten()
                } else {
                    None
                };
                Snapshot {
                    state,
                    created,
                    resources,
                    query,
                    install,
                    published_port,
                    crash,
                    ping_ms,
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

    fn docker_action(&mut self, label: &'static str, action: &'static str) {
        if self.pending_action.is_some() {
            self.status = "Another action is already running".to_string();
            return;
        }
        self.pending_action = Some(action.to_string());
        if let Some(ctx) = &self.repaint {
            ctx.request_repaint();
        }
        let Ok(docker) = DockerClient::connect() else {
            let _ = self
                .tx
                .send(format!("[{label}] Error: Docker is not running"));
            return;
        };
        let name = self.profile.container_name.clone();
        let password = self.profile.rcon_password.clone();
        let port = self.profile.port;
        let map = self.profile.map.clone();
        let hostname = self.profile.hostname.clone();
        let steam_group = self.profile.steam_group.clone();
        let motd_enabled = self.profile.motd_enabled;
        let max_players = self.profile.max_players;
        let profile = self.profile.clone();
        let paths = self.paths.clone();
        let full_addons = self.addons_restart_notice;
        let tx = self.tx.clone();
        self.dispatch(label, async move {
            if matches!(action, "start" | "restart") {
                // One button: if the 100 tick components are missing, install
                // them before starting instead of asking the user to do it.
                if profile.tickrate == 100
                    && !serverbox_core::tickrate::is_100tick_installed(&paths, &profile.id)
                {
                    let ptx = tx.clone();
                    let _ = ptx.send(format!(
                        "[{label}] 100 tick components are missing, installing automatically..."
                    ));
                    serverbox_core::tickrate::install_100tick_components(
                        &paths,
                        &profile.id,
                        move |done, total, msg| {
                            let _ = ptx.send(format!("[{label}] {done}/{total} {msg}"));
                        },
                    )
                    .await?;
                    let _ = tx.send(format!("[{label}] 100 tick components installed"));
                }
                if full_addons {
                    docker
                        .sync_full_addons_for_profile(&profile, &paths)
                        .await?;
                } else {
                    docker.sync_addons_for_profile(&profile, &paths).await?;
                }
            }
            let mut note = String::new();
            match action {
                "start" | "restart" => {
                    if action == "restart" {
                        docker.restart(&name).await?;
                    }
                    let ptx = tx.clone();
                    let report = docker
                        .ensure_online(&profile, &paths, docker::ONLINE_TIMEOUT, move |msg| {
                            let _ = ptx.send(format!("[{label}] {msg}"));
                        })
                        .await?;
                    note = format!(" ({report})");
                    if report.online
                        && let Err(error) = rcon::initialize_after_start(
                            "127.0.0.1",
                            port,
                            &password,
                            &map,
                            &hostname,
                            &steam_group,
                            motd_enabled,
                            max_players,
                            profile.tickrate,
                        )
                        .await
                    {
                        note = format!(" ({report}, initialization failed: {error})");
                    }
                }
                "stop" => docker.stop(&name).await?,
                "remove" => docker.remove(&name).await?,
                _ => unreachable!(),
            }
            Ok(format!("{action} completed for {name}{note}"))
        });
    }

    fn create_docker_container(&mut self) {
        if self.pending_action.is_some() {
            self.status = "Another action is already running".to_string();
            return;
        }
        self.pending_action = Some("create".to_string());
        if let Some(ctx) = &self.repaint {
            ctx.request_repaint();
        }
        let Ok(docker) = DockerClient::connect() else {
            let _ = self
                .tx
                .send("[create] Error: Docker is not running".to_string());
            return;
        };
        let profile = self.profile.clone();
        let paths = self.paths.clone();
        let tx = self.tx.clone();
        let image = self.image.clone();
        self.dispatch("create", async move {
            if profile.tickrate == 100
                && !serverbox_core::tickrate::is_100tick_installed(&paths, &profile.id)
            {
                let ptx = tx.clone();
                let _ = ptx.send(
                    "[create] 100 tick components are missing, installing automatically..."
                        .to_string(),
                );
                serverbox_core::tickrate::install_100tick_components(
                    &paths,
                    &profile.id,
                    move |done, total, msg| {
                        let _ = ptx.send(format!("[create] {done}/{total} {msg}"));
                    },
                )
                .await?;
            }
            let mut create_result = docker.create_server(&profile, &paths).await;
            if let Err(ref e) = create_result {
                let msg = e.to_string().to_lowercase();
                if msg.contains("no such image") || msg.contains("not found") {
                    let _ = tx.send(format!("[pull] Pulling image {image}..."));
                    let ptx = tx.clone();
                    docker
                        .pull_image(&image, move |line| {
                            let _ = ptx.send(format!("[pull] {line}"));
                        })
                        .await?;
                    create_result = docker.create_server(&profile, &paths).await;
                }
            }
            let id = create_result?;
            let ptx = tx.clone();
            let report = docker
                .ensure_online(&profile, &paths, docker::ONLINE_TIMEOUT, move |msg| {
                    let _ = ptx.send(format!("[create] {msg}"));
                })
                .await?;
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
                return Ok(format!(
                    "created container {id} ({report}, initialization failed: {error})"
                ));
            }
            Ok(format!("created container {id} ({report})"))
        });
    }

    fn apply_resources_live(&mut self) {
        let Ok(docker) = DockerClient::connect() else {
            let _ = self
                .tx
                .send("[resources] Error: Docker is not running".to_string());
            return;
        };
        let name = self.profile.container_name.clone();
        let memory = self.profile.memory_mb;
        let cpu = self.profile.cpu_cores;
        self.status = "Applying RAM/CPU limits live...".to_string();
        self.dispatch("resources", async move {
            docker.update_resources(&name, memory, cpu).await?;
            Ok(format!(
                "RAM/CPU limits applied live: {memory} MB / {cpu} cores"
            ))
        });
    }

    fn apply_live_rcon(&mut self) {
        let port = self.profile.port;
        let password = self.profile.rcon_password.clone();
        let hostname = self.profile.hostname.clone();
        let motd_enabled = self.profile.motd_enabled;
        let steam_group = self.profile.steam_group.clone();
        self.status = "Applying settings live via RCON...".to_string();
        self.dispatch("live", async move {
            rcon::command(
                "127.0.0.1",
                port,
                &password,
                &format!("hostname \"{hostname}\""),
            )
            .await?;
            rcon::command(
                "127.0.0.1",
                port,
                &password,
                &format!("motd_enabled {}", if motd_enabled { 1 } else { 0 }),
            )
            .await?;
            let group = steam_group.trim();
            if !group.is_empty() {
                let _ = rcon::command(
                    "127.0.0.1",
                    port,
                    &password,
                    &format!("sv_steamgroup {group}"),
                )
                .await;
            }
            Ok("Settings applied live via RCON".to_string())
        });
    }

    fn recreate_docker_container(&mut self) {
        if self.pending_action.is_some() {
            self.status = "Another action is already running".to_string();
            return;
        }
        self.pending_action = Some("recreate".to_string());
        if let Some(ctx) = &self.repaint {
            ctx.request_repaint();
        }
        let Ok(docker) = DockerClient::connect() else {
            let _ = self
                .tx
                .send("[recreate] Error: Docker is not running".to_string());
            return;
        };
        let profile = self.profile.clone();
        let paths = self.paths.clone();
        let tx = self.tx.clone();
        let image = self.image.clone();
        self.status = "Applying profile: recreating container...".to_string();
        self.dispatch("recreate", async move {
            if docker.exists(&profile.container_name).await {
                docker.remove(&profile.container_name).await?;
            }
            let mut create_result = docker.create_server(&profile, &paths).await;
            if let Err(ref e) = create_result {
                let msg = e.to_string().to_lowercase();
                if msg.contains("no such image") || msg.contains("not found") {
                    let _ = tx.send(format!("[pull] Pulling image {image}..."));
                    let ptx = tx.clone();
                    docker
                        .pull_image(&image, move |line| {
                            let _ = ptx.send(format!("[pull] {line}"));
                        })
                        .await?;
                    create_result = docker.create_server(&profile, &paths).await;
                }
            }
            let id = create_result?;
            docker.start(&profile.container_name).await?;
            let init = rcon::initialize_after_start(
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
            .await;
            match init {
                Ok(()) => Ok(format!("recreated and started container {id}")),
                Err(error) => Ok(format!(
                    "recreated and started container {id} (initialization failed: {error})"
                )),
            }
        });
    }

    fn create_profile_ui(&mut self) {
        let name = self.new_profile_name.trim().to_string();
        if name.is_empty() {
            self.status = "Enter a profile name first".to_string();
            return;
        }
        self.new_hostname = name;
        self.create_container();
        self.new_profile_name.clear();
        self.create_profile_open = false;
    }

    fn rename_profile_ui(&mut self) {
        let name = self.rename_profile_text.trim().to_string();
        if name.is_empty() {
            self.status = "Profile name cannot be empty".to_string();
            return;
        }
        self.profile.hostname = name;
        match self.paths.save_profile(&self.profile) {
            Ok(()) => {
                self.profiles = self.paths.profiles().unwrap_or_default();
                self.rename_profile_open = false;
                self.mark_saved("profile");
                self.status = "Profile renamed".to_string();
            }
            Err(error) => self.status = format!("Error: {error}"),
        }
    }

    fn delete_profile_ui(&mut self) {
        if self.profiles.len() <= 1 {
            self.status = "At least one profile must remain".to_string();
            return;
        }
        self.delete_container();
        self.delete_profile_open = false;
    }

    fn switch_server(&mut self, id: &str) {
        let mut profile = match self.paths.load_profile(id) {
            Ok(profile) => profile,
            Err(error) => {
                self.report_error("cannot load profile", error);
                return;
            }
        };
        if let Err(error) = config::ensure_default_cfg(&self.paths, &profile) {
            self.report_error("cannot create default server.cfg", error);
        }
        if let Err(error) = config::ensure_managed_cfg_lines(&self.paths, &profile) {
            self.report_error("cannot restore server.cfg settings", error);
        }
        let tick = profile.tickrate;
        if let Err(error) = config::apply_tick_preset(&self.paths, &mut profile, tick) {
            self.report_error("cannot apply tick preset", error);
        }
        let profile = match config::apply_cfg_to_profile(&self.paths, &profile) {
            Ok(profile) => profile,
            Err(error) => {
                self.report_error("cannot read server.cfg", error);
                profile
            }
        };
        self.profile = profile.clone();
        self.saved_profile = profile;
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
        self.sync_profile_from_cfg();
        self.refresh_server_addons();
        self.refresh_campaigns();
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
        let port = config::next_safe_game_port(
            self.profiles
                .iter()
                .map(|p| p.port)
                .max()
                .unwrap_or(config::L4D2_CLIENT_PORT)
                .saturating_add(1),
        );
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
        match self.players_edit.trim().parse::<u8>() {
            Ok(players) if players > 0 => self.profile.max_players = players,
            _ => {
                self.status = "Players must be a number greater than 0".to_string();
                return;
            }
        }
        let old = self.saved_profile.clone();
        let old_image = self.config.image.clone();
        self.config.image = self.image.clone();
        self.config.local_game_path = Some(PathBuf::from(self.local_game_path.trim()));
        let config_was_dirty = self.dirty.contains("config") && !self.config_selected.is_empty();
        let stashed_saved_config = self.saved_config_text.clone();
        if config_was_dirty {
            let path = self
                .paths
                .cfg_dir(&self.profile.id)
                .join(&self.config_selected);
            if let Err(error) = config::write_text(&path, &self.config_text) {
                self.status = format!("Error: {error}");
                return;
            }
        }
        match self
            .paths
            .save_profile(&self.profile)
            .and_then(|_| self.paths.save_config(&self.config))
            .and_then(|_| config::sync_cfg_from_profile(&self.paths, &self.profile))
        {
            Ok(()) => {
                if old.tickrate != self.profile.tickrate {
                    let tick = self.profile.tickrate;
                    if let Err(error) =
                        config::apply_tick_preset(&self.paths, &mut self.profile, tick)
                    {
                        self.report_error("cannot apply tick preset", error);
                        return;
                    }
                    if let Err(error) = self.paths.save_profile(&self.profile) {
                        self.report_error("cannot save profile after tick preset", error);
                        return;
                    }
                }
                self.sync_profile_from_cfg();
                self.refresh_config_files();
                let recreate_needed = !self.snapshot.created
                    || old.container_name != self.profile.container_name
                    || old.port != self.profile.port
                    || old.tickrate != self.profile.tickrate
                    || old.map != self.profile.map
                    || old.game_mode != self.profile.game_mode
                    || old.difficulty != self.profile.difficulty
                    || old.max_players != self.profile.max_players
                    || old.extra_args != self.profile.extra_args
                    || old.rcon_password != self.profile.rcon_password
                    || old.steam_group != self.profile.steam_group
                    || old.disk_gb != self.profile.disk_gb
                    || old_image != self.config.image;
                let docker_update_needed = old.memory_mb != self.profile.memory_mb
                    || old.cpu_cores != self.profile.cpu_cores;
                let live_rcon_needed = old.hostname != self.profile.hostname
                    || old.motd_enabled != self.profile.motd_enabled;
                self.saved_profile = self.profile.clone();
                let needs_100tick_install = self.profile.tickrate == 100
                    && !serverbox_core::tickrate::is_100tick_installed(
                        &self.paths,
                        &self.profile.id,
                    );
                if needs_100tick_install {
                    self.install_100tick_then_apply = self.snapshot.created;
                    self.install_100tick_components();
                    if !self.snapshot.created {
                        self.status = "Settings saved. 100 tick components installed.".to_string();
                    }
                } else if self.snapshot.created && recreate_needed {
                    self.recreate_docker_container();
                } else if self.snapshot.created && docker_update_needed {
                    self.apply_resources_live();
                    if live_rcon_needed {
                        self.apply_live_rcon();
                    }
                } else if self.snapshot.created && live_rcon_needed {
                    self.apply_live_rcon();
                } else {
                    self.status = "Settings saved".to_string();
                }
                if config_was_dirty {
                    self.saved_config_text = stashed_saved_config;
                    self.apply_config_live();
                }
            }
            Err(error) => self.status = format!("Error: {error}"),
        }
    }

    fn drain_messages(&mut self) {
        let mut refresh = false;
        while let Ok(message) = self.rx.try_recv() {
            if let Some(body) = message.strip_prefix("[client-only-local] ") {
                self.local_client_only = body
                    .lines()
                    .filter(|line| !line.is_empty())
                    .map(str::to_string)
                    .collect();
                self.local_client_only_scanned = true;
                continue;
            }
            if let Some(body) = message.strip_prefix("[client-only-server] ") {
                self.server_client_only = body
                    .lines()
                    .filter(|line| !line.is_empty())
                    .map(str::to_string)
                    .collect();
                self.server_client_only_scanned = true;
                continue;
            }
            if let Some(body) = message.strip_prefix("[script-local] ") {
                self.local_scripts = body
                    .lines()
                    .filter(|line| !line.is_empty())
                    .map(str::to_string)
                    .collect();
                continue;
            }
            if let Some(body) = message.strip_prefix("[script-server] ") {
                self.server_scripts = body
                    .lines()
                    .filter(|line| !line.is_empty())
                    .map(str::to_string)
                    .collect();
                continue;
            }
            if let Some((label, _)) = message.strip_prefix('[').and_then(|m| m.split_once(']'))
                && self.pending_action.as_deref() == Some(label)
            {
                self.pending_action = None;
                if matches!(label, "start" | "restart" | "create" | "recreate") {
                    self.refresh_campaigns();
                }
                if matches!(label, "start" | "restart") {
                    self.addons_restart_notice = false;
                }
            }
            if let Some(body) = message.strip_prefix("[tickrate-progress] ") {
                if let Some((counts, text)) = body.split_once(' ')
                    && let Some((done, total)) = counts.split_once('/')
                    && let (Ok(done), Ok(total)) = (done.parse::<usize>(), total.parse::<usize>())
                {
                    self.install_100tick_done = done;
                    self.install_100tick_total = total;
                    self.install_100tick_status = text.to_string();
                    self.install_100tick_active = true;
                }
                self.status = format!("[tickrate] {body}");
            } else {
                self.status = message.clone();
            }
            if message.starts_with("[sync]")
                || message.starts_with("[install]")
                || message.starts_with("[copy]")
                || message.starts_with("[tickrate]")
            {
                refresh = true;
            }
            if message.starts_with("[tickrate] ")
                && (message.contains("installed") || message.contains("Error:"))
            {
                self.install_100tick_active = false;
                let ok = message.contains("installed") && !message.contains("Error:");
                if ok {
                    self.install_100tick_done = self.install_100tick_total;
                }
                if ok && self.install_100tick_then_apply {
                    self.install_100tick_then_apply = false;
                    self.recreate_docker_container();
                } else if message.contains("Error:") {
                    self.install_100tick_then_apply = false;
                }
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
            if message.starts_with("[titles] Error:") {
                self.console_lines.push(ConsoleLine {
                    command: false,
                    text: message.clone(),
                });
            }
        }
        let mut progress_changed = false;
        while let Ok((done, total)) = self.prx.try_recv() {
            self.sync_done = done;
            self.sync_total = total;
            progress_changed = true;
            if done >= total {
                self.syncing = false;
                self.sync_total = 0;
                self.sync_done = 0;
            }
        }
        if progress_changed && let Some(ctx) = &self.repaint {
            ctx.request_repaint();
        }
        let art_batch: Vec<_> = self.arx.try_iter().take(self.texture_budget).collect();
        let art_batch_len = art_batch.len();
        for (key, rgba, width, height) in art_batch {
            self.art_loaded += 1;
            if self.art_loaded >= self.art_total {
                self.art_total = 0;
                self.art_loaded = 0;
            }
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
        if art_batch_len > 0
            && let Some(ctx) = &self.repaint
        {
            ctx.request_repaint();
        }
        while let Ok(scan) = self.crx.try_recv() {
            self.campaigns = scan.campaigns;
            self.map_images = scan.images;
            self.map_pack_titles = scan.map_packs;
            self.campaign_scan_done = true;
            self.textures.retain(|key, _| !key.starts_with("map:"));
            self.no_texture.retain(|key| !key.starts_with("map:"));
            let selected_map = self.profile.map.clone();
            let available = self
                .campaigns
                .iter()
                .flat_map(|campaign| campaign.chapters.iter())
                .any(|chapter| chapter.map == selected_map);
            if !available
                && let Some(first) = self
                    .campaigns
                    .first()
                    .and_then(|campaign| campaign.chapters.first())
            {
                self.profile.map = first.map.clone();
            }
            self.sync_campaign_indices();
        }
        while let Ok(snapshot) = self.srx.try_recv() {
            self.snapshot = snapshot;
            self.snapshot_ready = true;
            if self.snapshot.created
                && self.pending_action.is_none()
                && !self.port_recreate_attempted
                && matches!(
                    self.snapshot.published_port,
                    Some(published) if published != self.profile.port
                )
            {
                self.port_recreate_attempted = true;
                self.status = format!(
                    "Server is still published on the old port; recreating on port {}...",
                    self.profile.port
                );
                self.recreate_docker_container();
            }
            if let Some(cpu) = self.snapshot.resources.cpu_percent {
                let now = Instant::now();
                self.cpu_history.push_back((now, cpu));
                while self
                    .cpu_history
                    .front()
                    .is_some_and(|(when, _)| now.duration_since(*when) > Duration::from_secs(600))
                {
                    self.cpu_history.pop_front();
                }
            }
        }
        while let Ok(message) = self.trx.try_recv() {
            match message {
                TitleMessage::Titles(titles) => {
                    for (id, title) in titles {
                        if !title.trim().is_empty() {
                            self.addon_titles.insert(id.to_string(), title);
                        }
                    }
                    if let Some(ctx) = &self.repaint {
                        ctx.request_repaint();
                    }
                }
                TitleMessage::Done { retry_after } => {
                    self.titles_loading = false;
                    self.title_retry_after = retry_after.unwrap_or(Instant::now());
                }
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
        // The same addon usually appears in both columns; load its art once.
        let mut queued: HashSet<String> = HashSet::new();
        for entry in self.local_addons.iter().chain(self.server_addons.iter()) {
            let key = format!("addon:{}", entry.path);
            if self.textures.contains_key(&key)
                || self.no_texture.contains(&key)
                || !queued.insert(key.clone())
            {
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
            self.art_total = 0;
            self.art_loaded = 0;
            return;
        }
        self.art_total = jobs.len();
        self.art_loaded = 0;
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

    /// Log an error both in the status bar and the RCON console history.
    fn report_error(&mut self, context: &str, error: impl std::fmt::Display) {
        let message = format!("{context}: {error}");
        self.status = format!("Error: {message}");
        self.console_lines.push(ConsoleLine {
            command: false,
            text: format!("[error] {message}"),
        });
    }

    fn game_path_is_valid(&self) -> bool {
        let path = PathBuf::from(self.local_game_path.trim());
        if path.as_os_str().is_empty() {
            return false;
        }
        let game_dir = if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("left4dead2"))
        {
            path
        } else {
            path.join("left4dead2")
        };
        game_dir.is_dir()
    }

    fn check_game_path(&mut self) {
        self.game_path_warning = !self.game_path_is_valid();
        if self.game_path_warning {
            self.status = "Game folder not found — please specify the path to Left 4 Dead 2 in the Addons tab".to_string();
        }
    }

    fn refresh_campaigns(&mut self) {
        let normalized = catalog::normalize_map(&self.profile.map).to_string();
        if normalized != self.profile.map {
            self.profile.map = normalized.clone();
            self.saved_profile.map = normalized;
        }
        // `srcds` mounts every VPK in the addons folder, including cosmetic
        // ones, so map discovery scans all of them. With hundreds of addons
        // that takes seconds, so it runs off the UI thread.
        let server_dir = self.paths.addons_dir(&self.profile.id);
        self.campaigns = catalog::campaigns();
        self.campaign_scan_done = false;
        self.sync_campaign_indices();
        self.spawn_campaign_scan(
            server_dir,
            self.profile.game_mode.clone(),
            self.addon_titles.clone(),
        );
    }

    /// Parse every mounted VPK off the UI thread and replace the campaign list
    /// when the scan finishes.
    fn spawn_campaign_scan(
        &self,
        server_dir: PathBuf,
        game_mode: String,
        titles: HashMap<String, String>,
    ) {
        let repaint = self.repaint.clone();
        let ctx_tx = self.ctx_tx.clone();
        self.runtime.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                let vpks = addons::mounted_vpk_paths(&server_dir);
                let scanned = catalog::campaigns_from_vpks(&vpks, None, &titles);
                let official: HashSet<String> =
                    catalog::campaigns().iter().map(|c| c.id.clone()).collect();
                let map_packs: Vec<String> = scanned
                    .iter()
                    .filter(|campaign| !official.contains(&campaign.id))
                    .map(|campaign| campaign.title.clone())
                    .collect();
                CampaignScan {
                    campaigns: catalog::campaigns_for_mode(scanned, &game_mode),
                    images: catalog::map_preview_images_for_vpks(&vpks),
                    map_packs,
                }
            })
            .await;
            if let Ok(scan) = result {
                let _ = ctx_tx.send(scan);
                if let Some(ctx) = repaint {
                    ctx.request_repaint();
                }
            }
        });
    }

    /// Keep the campaign/chapter selectors in sync with the profile's map.
    fn sync_campaign_indices(&mut self) {
        let map = self.profile.map.clone();
        let campaign_id = catalog::campaign_for_map(&map);
        self.campaign_index = self
            .campaigns
            .iter()
            .position(|campaign| campaign.id == campaign_id)
            .unwrap_or(0);
        self.chapter_index = self
            .campaigns
            .get(self.campaign_index)
            .and_then(|campaign| campaign.chapters.iter().position(|c| c.map == map))
            .unwrap_or(0);
    }

    fn refresh_local_addons(&mut self) {
        let path = PathBuf::from(self.local_game_path.trim());
        match addons::local_addons(&path) {
            Ok(addons) => {
                self.local_addons = addons;
                self.local_client_only.clear();
                self.local_scripts.clear();
                self.local_client_only_scanned = false;
                self.spawn_client_only_scan(path, true);
            }
            Err(error) if !self.local_game_path.trim().is_empty() => {
                self.report_error("cannot read local addons", error);
                self.local_client_only.clear();
                self.local_client_only_scanned = true;
            }
            Err(_) => {
                self.local_addons.clear();
                self.local_client_only.clear();
                self.local_client_only_scanned = true;
            }
        }
        self.textures.clear();
        self.no_texture.clear();
        self.load_addon_titles();
    }

    fn refresh_server_addons(&mut self) {
        let server_dir = self.paths.addons_dir(&self.profile.id);
        match addons::server_addons(&server_dir) {
            Ok(addons) => {
                self.server_addons = addons;
                self.server_client_only.clear();
                self.server_scripts.clear();
                self.server_client_only_scanned = false;
                self.spawn_client_only_scan(server_dir.clone(), false);
            }
            Err(error) => {
                self.report_error("cannot read server addons", error);
                self.server_client_only.clear();
                self.server_client_only_scanned = true;
            }
        }
        match addons::sync_diff(Path::new(self.local_game_path.trim()), &server_dir) {
            Ok(diff) => self.sync_diff = Some(diff),
            Err(error) => self.report_error("cannot compare addon lists", error),
        }
        self.last_addons_refresh = Instant::now();
        self.load_addon_titles();
    }

    /// Parse the Workshop VPK headers off the UI thread. A large addon set
    /// (hundreds of VPKs) otherwise blocks the Addons tab for many seconds.
    fn spawn_client_only_scan(&self, base: PathBuf, local: bool) {
        let tx = self.tx.clone();
        let repaint = self.repaint.clone();
        self.runtime.spawn(async move {
            let (cosmetic, scripts) = tokio::task::spawn_blocking(move || {
                let dir = if local {
                    addons::addons_dir_for_game_root(&base)
                } else {
                    base.clone()
                };
                let entries = if local {
                    addons::local_addons(&base)
                } else {
                    addons::server_addons(&base)
                }
                .unwrap_or_default();
                let mut cosmetic = Vec::new();
                let mut scripts = Vec::new();
                for entry in &entries {
                    match addons::addon_kind(&dir, &entry.path) {
                        addons::AddonKind::Cosmetic => cosmetic.push(entry.path.clone()),
                        addons::AddonKind::Script => scripts.push(entry.path.clone()),
                        addons::AddonKind::Map => {}
                    }
                }
                (cosmetic, scripts)
            })
            .await
            .unwrap_or_default();
            let (cosmetic_prefix, script_prefix) = if local {
                ("[client-only-local] ", "[script-local] ")
            } else {
                ("[client-only-server] ", "[script-server] ")
            };
            let _ = tx.send(format!("{cosmetic_prefix}{}", cosmetic.join("\n")));
            let _ = tx.send(format!("{script_prefix}{}", scripts.join("\n")));
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
        });
    }

    fn load_addon_titles(&mut self) {
        if self.titles_loading || Instant::now() < self.title_retry_after {
            return;
        }
        let mut ids: Vec<u64> = self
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
            .collect();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return;
        }
        self.titles_loading = true;
        let ttx = self.ttx.clone();
        let repaint = self.repaint.clone();
        let etx = self.tx.clone();
        let paths = self.paths.clone();
        self.runtime.spawn(async move {
            let (titles, failed) = steam::published_titles_with_retry(&ids).await;
            let strings: HashMap<String, String> = titles
                .into_iter()
                .map(|(id, title)| (id.to_string(), title))
                .collect();
            let _ = ttx.send(TitleMessage::Titles(titles_to_u64(&strings)));
            if !strings.is_empty() {
                let mut all = paths.load_titles();
                all.extend(strings);
                if let Err(error) = paths.save_titles(&all) {
                    let _ = etx.send(format!("[titles] Error: cannot cache titles: {error}"));
                }
            }
            let retry_after = if failed.is_empty() {
                None
            } else {
                let _ = etx.send(format!(
                    "[titles] Could not resolve {} Workshop titles (will retry in 5 minutes)",
                    failed.len()
                ));
                Some(Instant::now() + Duration::from_secs(300))
            };
            let _ = ttx.send(TitleMessage::Done { retry_after });
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
        });
    }

    /// The text config is the source of truth: reflect its managed cvars in
    /// the GUI fields. Unsaved GUI edits are never overwritten.
    fn sync_profile_from_cfg(&mut self) {
        if !self.dirty.is_empty() {
            return;
        }
        match config::apply_cfg_to_profile(&self.paths, &self.profile) {
            Ok(updated) => {
                self.profile = updated.clone();
                self.saved_profile = updated;
                self.players_edit = self.profile.max_players.to_string();
                self.sync_campaign_indices();
            }
            Err(error) => self.report_error("cannot read server.cfg", error),
        }
    }

    fn install_100tick_components(&mut self) {
        if self.install_100tick_active {
            return;
        }
        let tx = self.tx.clone();
        let repaint = self.repaint.clone();
        let paths = self.paths.clone();
        let profile_id = self.profile.id.clone();
        self.install_100tick_active = true;
        self.install_100tick_done = 0;
        self.install_100tick_total = 8;
        self.install_100tick_status = "Starting...".to_string();
        self.status = "Installing 100 tick components...".to_string();
        self.runtime.spawn(async move {
            let ptx = tx.clone();
            let report = move |done: usize, total: usize, msg: String| {
                let _ = ptx.send(format!("[tickrate-progress] {done}/{total} {msg}"));
            };
            let message = match serverbox_core::tickrate::install_100tick_components(
                &paths,
                &profile_id,
                report,
            )
            .await
            {
                Ok(r) => format!(
                    "100 tick components installed: {}, {}, {}, {}, {}. Restart the server to load them.",
                    r.metamod, r.sourcemod, r.l4dtoolz, r.vomit_fix, r.tickrate_fixes
                ),
                Err(error) => format!("Error: {error}"),
            };
            let _ = tx.send(format!("[tickrate] {message}"));
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
        });
    }

    fn stage_tickrate_preset(&mut self, tick: u8) {
        self.profile.tickrate = tick;
        self.profile.extra_args = config::set_tickrate_arg(&self.profile.extra_args, tick);
        let tick = self.profile.tickrate;
        let old_config_text = self.saved_config_text.clone();
        if let Err(error) = config::apply_tick_preset(&self.paths, &mut self.profile, tick) {
            self.report_error("cannot apply tick preset", error);
            return;
        }
        self.refresh_config_files();
        self.saved_config_text = old_config_text;
        self.status = format!("{tick} tick preset staged - click Save to apply");
    }

    fn refresh_config_files(&mut self) {
        if let Err(error) = config::ensure_managed_cfg_lines(&self.paths, &self.profile) {
            self.report_error("cannot restore server.cfg settings", error);
        }
        let tick = self.profile.tickrate;
        if let Err(error) = config::apply_tick_preset(&self.paths, &mut self.profile, tick) {
            self.report_error("cannot apply tick preset", error);
        }
        match self.paths.cfg_files(&self.profile.id) {
            Ok(files) => self.config_files = files,
            Err(error) => self.report_error("cannot list config files", error),
        }
        if !self.config_files.contains(&self.config_selected) {
            // server.cfg is the document people actually edit; motd.txt sorts
            // first alphabetically but has its own dedicated tab.
            self.config_selected = if self.config_files.iter().any(|name| name == "server.cfg") {
                "server.cfg".to_string()
            } else {
                self.config_files.first().cloned().unwrap_or_default()
            };
        }
        if self.config_selected.is_empty() {
            self.config_text.clear();
        } else {
            let path = self
                .paths
                .cfg_dir(&self.profile.id)
                .join(&self.config_selected);
            match config::read_text(&path) {
                Ok(text) => self.config_text = text,
                Err(error) => {
                    self.report_error("cannot read config file", error);
                    self.config_text.clear();
                }
            }
        }
        match config::read_text(&self.paths.cfg_dir(&self.profile.id).join("motd.txt")) {
            Ok(text) => self.motd_text = text,
            Err(error) => self.report_error("cannot read MOTD", error),
        }
        self.saved_config_text = self.config_text.clone();
        self.saved_motd_text = self.motd_text.clone();
        match config::motd_images(&self.paths, &self.profile.id) {
            Ok(images) => self.motd_images = images,
            Err(error) => self.report_error("cannot list MOTD images", error),
        }
    }

    fn refresh_motd_images(&mut self) {
        match config::motd_images(&self.paths, &self.profile.id) {
            Ok(images) => self.motd_images = images,
            Err(error) => self.report_error("cannot list MOTD images", error),
        }
        self.textures.retain(|key, _| !key.starts_with("motdimg:"));
        self.no_texture.retain(|key| !key.starts_with("motdimg:"));
    }

    fn upload_motd_image(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Image", &["png", "jpg", "jpeg", "gif"])
            .pick_file()
        else {
            return;
        };
        match config::add_motd_image(&self.paths, &self.profile.id, &path) {
            Ok(name) => {
                self.refresh_motd_images();
                self.status = format!("Uploaded MOTD image {name}");
            }
            Err(error) => self.report_error("cannot upload MOTD image", error),
        }
    }

    fn insert_motd_image(&mut self, name: &str) {
        let prefix = self.motd_image_url_prefix.trim().trim_end_matches('/');
        let src = if prefix.is_empty() {
            format!("motd_images/{name}")
        } else {
            format!("{prefix}/{name}")
        };
        self.motd_text.push_str(&format!(
            "\n<img src=\"{src}\" style=\"width:100%;height:100%;\">\n"
        ));
        self.dirty.insert("motd".to_string());
    }

    fn delete_motd_image(&mut self, name: &str) {
        match config::delete_motd_image(&self.paths, &self.profile.id, name) {
            Ok(()) => {
                self.refresh_motd_images();
                self.status = format!("Deleted MOTD image {name}");
            }
            Err(error) => self.report_error("cannot delete MOTD image", error),
        }
    }

    fn save_motd(&mut self) {
        let path = self.paths.cfg_dir(&self.profile.id).join("motd.txt");
        match config::write_text(&path, &self.motd_text) {
            Ok(()) => {
                self.saved_motd_text = self.motd_text.clone();
                self.mark_saved("motd");
                self.status = "MOTD saved".to_string();
            }
            Err(error) => self.status = format!("Error: {error}"),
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
            Ok(()) => {
                self.saved_config_text = self.config_text.clone();
                self.dirty.remove("config");
                self.sync_profile_from_cfg();
                self.apply_config_live();
                self.status = format!("Saved {}", path.display());
            }
            Err(error) => self.status = format!("Error: {error}"),
        }
    }

    /// Push the edited cfg into the Docker cfg volume and re-exec it on the
    /// live server so a Config Save takes effect without a manual restart.
    fn apply_config_live(&mut self) {
        if self.snapshot.state != "running"
            || self.pending_action.is_some()
            || self.profile.rcon_password.is_empty()
        {
            return;
        }
        let Ok(docker) = DockerClient::connect() else {
            return;
        };
        let profile = self.profile.clone();
        let paths = self.paths.clone();
        self.dispatch("config", async move {
            docker.sync_addons_for_profile(&profile, &paths).await?;
            rcon::command(
                "127.0.0.1",
                profile.port,
                &profile.rcon_password,
                "exec server.cfg",
            )
            .await?;
            Ok("Config saved and applied live".to_string())
        });
    }

    fn detect_game(&mut self) {
        match addons::detect_game_path() {
            Some(path) => {
                self.local_game_path = path.to_string_lossy().to_string();
                self.refresh_local_addons();
                self.refresh_campaigns();
                self.status = format!("Game found: {}", path.display());
            }
            None => {
                self.game_path_warning = true;
                self.status = "Game folder not found — please specify the path to Left 4 Dead 2 in the Addons tab (Auto-detect did not find it)".to_string();
            }
        }
    }

    /// Recompute dirty flags from the current values against the last saved
    /// state, so reverting an edit disables Save again.
    fn refresh_dirty(&mut self) {
        let (p, s) = (&self.profile, &self.saved_profile);
        let players = self.players_edit.trim().parse::<u8>().unwrap_or(0);
        set_dirty(
            &mut self.dirty,
            "quick",
            p.hostname != s.hostname
                || p.map != s.map
                || p.game_mode != s.game_mode
                || p.difficulty != s.difficulty
                || p.tickrate != s.tickrate
                || players != s.max_players,
        );
        set_dirty(
            &mut self.dirty,
            "servers",
            p.container_name != s.container_name
                || p.rcon_password != s.rcon_password
                || p.steam_group != s.steam_group
                || p.motd_enabled != s.motd_enabled
                || p.port != s.port,
        );
        set_dirty(
            &mut self.dirty,
            "resources",
            p.memory_mb != s.memory_mb || p.cpu_cores != s.cpu_cores || p.disk_gb != s.disk_gb,
        );
        set_dirty(&mut self.dirty, "args", p.extra_args != s.extra_args);
        set_dirty(
            &mut self.dirty,
            "config",
            self.config_text != self.saved_config_text,
        );
        set_dirty(
            &mut self.dirty,
            "motd",
            self.motd_text != self.saved_motd_text,
        );
    }

    fn mark_saved(&mut self, key: &str) {
        self.dirty.remove(key);
        self.saved_toast = Some((key.to_string(), Instant::now()));
    }

    fn save_all(&mut self) {
        if self.config_selected == "motd.txt" && self.dirty.contains("motd") {
            self.config_text = self.motd_text.clone();
        }
        self.save_profile();
        self.save_config_text();
        if self.dirty.contains("motd") {
            self.save_motd();
        }
        self.dirty.clear();
    }

    /// Revert every editable value to the last saved snapshot. Without this,
    /// the dirty flags are recomputed on the next frame and the unsaved-changes
    /// dialog keeps coming back after the user chose Discard.
    fn discard_changes(&mut self) {
        self.profile = self.saved_profile.clone();
        self.players_edit = self.profile.max_players.to_string();
        self.sync_campaign_indices();
        self.config_text = self.saved_config_text.clone();
        self.motd_text = self.saved_motd_text.clone();
        self.dirty.clear();
    }

    fn saved_check(&self, ui: &mut egui::Ui, key: &str) {
        if let Some((saved_key, when)) = &self.saved_toast
            && saved_key == key
            && when.elapsed() < Duration::from_secs(2)
        {
            ui.colored_label(egui::Color32::from_rgb(80, 220, 120), "Saved!");
        }
    }

    fn toggle_game(&mut self, path: &str, selected: bool) {
        if selected {
            self.selected_game.insert(path.to_string());
        } else {
            self.selected_game.remove(path);
        }
    }

    fn toggle_server(&mut self, path: &str, selected: bool) {
        if selected {
            self.selected_server.insert(path.to_string());
        } else {
            self.selected_server.remove(path);
        }
    }

    fn install_paths(&mut self, paths: Vec<PathBuf>) {
        if !paths.is_empty() {
            self.addons_restart_notice = true;
        }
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
        let side = 96.0;
        let size = egui::vec2(side, side);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let ctx = ui.ctx().clone();
        let mut candidates = addons::map_preview_paths(self.game_root(), map);
        candidates.push(
            self.paths
                .root
                .join("assets/maps")
                .join(format!("{map}.png")),
        );
        let server_addons = self.paths.addons_dir(&self.profile.id);
        for extension in ["png", "jpg", "jpeg"] {
            candidates.push(server_addons.join(format!("{map}.{extension}")));
            candidates.push(
                server_addons
                    .join("maps")
                    .join(format!("{map}.{extension}")),
            );
        }
        if let Some(image) = self.map_images.get(map) {
            candidates.push(image.clone());
        }
        candidates.push(
            self.paths
                .data_dir()
                .join("images/maps")
                .join(format!("{map}.png")),
        );
        let key = format!("map:{map}");
        if let Some(texture) = self.texture_for(&ctx, &key, &candidates) {
            let [w, h] = texture.size();
            let (u0, u1, v0, v1) = if w >= h {
                let crop = (1.0 - h as f32 / w as f32) / 2.0;
                (crop, 1.0 - crop, 0.0, 1.0)
            } else {
                let crop = (1.0 - w as f32 / h as f32) / 2.0;
                (0.0, 1.0, crop, 1.0 - crop)
            };
            ui.painter().image(
                texture.id(),
                rect,
                egui::Rect::from_min_max(egui::pos2(u0, v0), egui::pos2(u1, v1)),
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
                                    self.dirty.insert("quick".to_string());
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
                        if ui
                            .selectable_value(&mut self.profile.game_mode, mode.clone(), mode)
                            .changed()
                        {
                            self.refresh_campaigns();
                            self.dirty.insert("quick".to_string());
                        }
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
                            if ui
                                .selectable_value(
                                    &mut self.profile.difficulty,
                                    difficulty.clone(),
                                    difficulty,
                                )
                                .changed()
                            {
                                self.dirty.insert("quick".to_string());
                            }
                        }
                    });
            });
        });
    }

    fn cpu_graph(&self, ui: &mut egui::Ui, outer: egui::Rect) {
        let painter = ui.painter_at(outer);
        let left = outer.min.x + 38.0;
        let right = outer.max.x - 6.0;
        let top = outer.min.y + 10.0;
        let bottom = outer.max.y - 14.0;
        let plot = egui::Rect::from_min_max(egui::pos2(left, top), egui::pos2(right, bottom));
        painter.rect_stroke(
            plot,
            3.0,
            egui::Stroke::new(1.0, egui::Color32::from_rgb(60, 72, 84)),
            egui::StrokeKind::Inside,
        );

        let font = ui.style().text_styles[&egui::TextStyle::Small].clone();
        let max = self
            .cpu_history
            .iter()
            .map(|(_, value)| *value)
            .fold(100.0f32, f32::max)
            .max(100.0);
        for (label, y) in [
            ("100%", plot.min.y),
            ("50%", plot.center().y),
            ("0%", plot.max.y),
        ] {
            painter.line_segment(
                [egui::pos2(plot.min.x, y), egui::pos2(plot.max.x, y)],
                egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgba_unmultiplied(120, 140, 160, 70),
                ),
            );
            painter.text(
                egui::pos2(plot.min.x - 3.0, y),
                egui::Align2::RIGHT_CENTER,
                label,
                font.clone(),
                egui::Color32::GRAY,
            );
        }
        painter.text(
            egui::pos2(plot.min.x, plot.max.y + 7.0),
            egui::Align2::LEFT_CENTER,
            "-10m",
            font.clone(),
            egui::Color32::GRAY,
        );
        painter.text(
            egui::pos2(plot.max.x, plot.max.y + 7.0),
            egui::Align2::RIGHT_CENTER,
            "now",
            font.clone(),
            egui::Color32::GRAY,
        );

        if self.cpu_history.len() < 2 {
            return;
        }
        let now = Instant::now();
        let points: Vec<egui::Pos2> = self
            .cpu_history
            .iter()
            .map(|(when, value)| {
                let elapsed = now.duration_since(*when).as_secs_f32().min(600.0);
                let x = plot.max.x - (elapsed / 600.0) * plot.width();
                let y = plot.max.y - (value / max).clamp(0.0, 1.0) * plot.height();
                egui::pos2(x, y)
            })
            .collect();
        painter.add(egui::Shape::line(
            points,
            egui::Stroke::new(2.0, egui::Color32::from_rgb(90, 190, 255)),
        ));
    }

    /// One plain-language card at the top of the Overview: what is happening,
    /// the address players use, and the single action a user needs next.
    fn connection_card(&mut self, ui: &mut egui::Ui) {
        let running = self.snapshot.state == "running";
        let created = self.snapshot.created;
        let (title, subtitle, color) = if !self.docker_ok {
            (
                "Docker is not running".to_string(),
                "Start Docker Desktop once. ServerBox keeps everything else ready.".to_string(),
                egui::Color32::from_rgb(255, 110, 110),
            )
        } else if !self.snapshot_ready {
            (
                "Checking the server...".to_string(),
                "This takes a second on the first paint.".to_string(),
                egui::Color32::GRAY,
            )
        } else if !created {
            (
                "Server is not set up yet".to_string(),
                "One click creates the container with the 100 tick setup already applied."
                    .to_string(),
                egui::Color32::from_rgb(255, 190, 90),
            )
        } else if running && self.snapshot.query.map.is_none() {
            (
                "Server is starting…".to_string(),
                "Waiting for the game to answer. The first start can take a minute.".to_string(),
                egui::Color32::from_rgb(255, 190, 90),
            )
        } else if running {
            (
                "Server is running — ready to play".to_string(),
                format!(
                    "Map {} • {}/{} players • {} tick",
                    self.snapshot
                        .query
                        .map
                        .as_deref()
                        .unwrap_or(&self.profile.map),
                    self.snapshot.query.players.unwrap_or(0),
                    self.snapshot
                        .query
                        .max_players
                        .unwrap_or(self.profile.max_players),
                    self.profile.tickrate
                ),
                egui::Color32::from_rgb(80, 220, 120),
            )
        } else {
            (
                "Server is stopped".to_string(),
                "Start it to play. The map, 100 tick and player count are already saved."
                    .to_string(),
                egui::Color32::from_rgb(255, 190, 90),
            )
        };

        egui::Frame::group(ui.style())
            .inner_margin(16.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(egui::RichText::new(title).size(20.0).strong().color(color));
                        ui.label(egui::RichText::new(subtitle).small());
                        if running {
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(copy_endpoint(&self.ip, self.profile.port))
                                        .monospace()
                                        .size(16.0),
                                );
                                if ui.button("Copy connect address").clicked() {
                                    let endpoint = copy_endpoint(&self.ip, self.profile.port);
                                    if let Ok(mut clipboard) = arboard::Clipboard::new() {
                                        let _ = clipboard.set_text(endpoint.clone());
                                    }
                                    ui.ctx().copy_text(endpoint);
                                    self.copy_toast = Some(Instant::now());
                                }
                                if self
                                    .copy_toast
                                    .is_some_and(|when| when.elapsed() < Duration::from_secs(2))
                                {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(80, 220, 120),
                                        "Copied",
                                    );
                                }
                            });
                            if let Some(ping) = self.snapshot.ping_ms {
                                // A2S round trip: two network trips plus the
                                // server's own frame time. Locally the network
                                // part is under 1 ms, so this number is mostly
                                // srcds frame/tick time, not internet latency.
                                let text = if ping > 5 {
                                    format!(
                                        "Server response: {ping} ms. Normal for a local 100 tick server: the real network path is under 1 ms, the rest is the server frame."
                                    )
                                } else {
                                    format!("Server response: {ping} ms")
                                };
                                ui.label(
                                    egui::RichText::new(text)
                                        .small()
                                        .color(if ping > 5 {
                                            egui::Color32::from_rgb(255, 190, 120)
                                        } else {
                                            egui::Color32::from_rgb(80, 220, 120)
                                        }),
                                );
                            }
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if !self.snapshot_ready {
                            ui.colored_label(egui::Color32::GRAY, "Checking...");
                        } else if !self.docker_ok {
                            if ui.button("Retry").clicked() {
                                self.check_docker();
                            }
                            if ui.button("Start Docker Desktop").clicked() {
                                match docker::launch_desktop() {
                                    Ok(()) => {
                                        self.status = "Docker Desktop is starting...".to_string()
                                    }
                                    Err(error) => self.status = format!("Error: {error}"),
                                }
                            }
                        } else if !created {
                            if ui
                                .button(egui::RichText::new("Set up server").strong())
                                .clicked()
                            {
                                self.tab = Tab::Containers;
                            }
                        } else if running {
                            if ui.button("Stop").clicked() {
                                self.docker_action("stop", "stop");
                            }
                        } else if ui
                            .button(egui::RichText::new("Start server").strong())
                            .clicked()
                        {
                            self.docker_action("start", "start");
                        }
                        if let Some(action) = &self.pending_action {
                            let text = match action.as_str() {
                                "stop" => "Stopping...",
                                "start" => "Starting...",
                                _ => "Working...",
                            };
                            ui.colored_label(egui::Color32::from_rgb(255, 190, 90), text);
                        }
                    });
                });
            });
    }

    fn dashboard(&mut self, ui: &mut egui::Ui) {
        ui.set_width(ui.available_width());
        ui.heading(format!("Server: {}", self.profile.hostname));
        ui.add_space(8.0);
        self.connection_card(ui);
        ui.add_space(12.0);

        // Lifecycle buttons live directly under the status card, where the
        // user looks first.
        egui::Frame::group(ui.style())
            .inner_margin(12.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if !self.docker_ok {
                        ui.colored_label(egui::Color32::GRAY, "Start Docker to control the server");
                    } else {
                        let running = self.snapshot.state == "running";
                        let created = self.snapshot.created;
                        let start = ui.add_enabled(created && !running, egui::Button::new("start"));
                        if start.on_hover_text("Start a stopped container").clicked() {
                            self.docker_action("start", "start");
                        }
                        ui.add_space(12.0);
                        let stop = ui.add_enabled(running, egui::Button::new("stop"));
                        if stop.on_hover_text("Stop a running container").clicked() {
                            self.docker_action("stop", "stop");
                        }
                        ui.add_space(12.0);
                        let restart = ui.add_enabled(running, egui::Button::new("restart"));
                        if restart
                            .on_hover_text("Restart a running container")
                            .clicked()
                        {
                            self.docker_action("restart", "restart");
                        }
                        ui.add_space(12.0);
                    }
                    if let Some(action) = &self.pending_action {
                        let text = match action.as_str() {
                            "stop" => "Stopping...",
                            "start" => "Starting...",
                            "restart" => "Restarting...",
                            "remove" => "Removing...",
                            "create" => "Creating...",
                            _ => "Working...",
                        };
                        ui.colored_label(egui::Color32::from_rgb(255, 190, 90), text);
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
                if !self.vpn_adapters.is_empty()
                    && self.snapshot.state == "running"
                    && self.snapshot.query.map.is_none()
                {
                    ui.add_space(6.0);
                    ui.colored_label(
                        egui::Color32::from_rgb(255, 190, 90),
                        format!(
                            "VPN is on ({}). Steam may not initialize while it is active: the game client needs UDP to Steam. Turn the VPN off, or add Docker/Steam to its split tunneling.",
                            self.vpn_adapters.join(", ")
                        ),
                    );
                }
            });
        ui.add_space(12.0);

        ui.group(|ui| {
            ui.horizontal(|ui| {
                let top = ui.cursor().min.y + 8.0;
                ui.vertical(|ui| {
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
                    });
                });
                let graph_x = ui.cursor().min.x + 12.0;
                let graph =
                    egui::Rect::from_min_size(egui::pos2(graph_x, top), egui::vec2(180.0, 48.0));
                self.cpu_graph(ui, graph);
                ui.allocate_rect(graph, egui::Sense::hover());
            });
            if let Some((current, total)) = self.snapshot.install
                && current < total
            {
                ui.add_space(6.0);
                let width = (ui.available_width() - 12.0).max(200.0);
                ui.add_sized(
                    [width, 18.0],
                    egui::ProgressBar::new(current as f32 / total as f32).text(format!(
                        "Installing server: {} / {} MB",
                        current / 1000,
                        total / 1000
                    )),
                );
            }
        });

        ui.add_space(12.0);
        ui.group(|ui| {
            ui.horizontal(|ui| {
                ui.label(format!("LAN IP: {}", self.ip));
                ui.add_space(8.0);
                ui.label(format!("Port: {}", self.profile.port));
                if ui
                    .button("Change port")
                    .on_hover_text(
                        "Change the published game port. 27015 is reserved for the L4D2 client.",
                    )
                    .clicked()
                {
                    self.port_popup = true;
                    self.port_edit = self.profile.port.to_string();
                }
                ui.add_space(6.0);
                if ui
                    .button("Copy LAN")
                    .on_hover_text("Copy LAN IP:port to clipboard")
                    .clicked()
                {
                    let endpoint = copy_endpoint(&self.ip, self.profile.port);
                    if let Ok(mut clipboard) = arboard::Clipboard::new() {
                        let _ = clipboard.set_text(endpoint.clone());
                    }
                    ui.ctx().copy_text(endpoint);
                    self.copy_toast = Some(Instant::now());
                }
                if self
                    .copy_toast
                    .is_some_and(|when| when.elapsed() < Duration::from_secs(2))
                {
                    ui.colored_label(egui::Color32::from_rgb(80, 220, 120), "Copied");
                }
            });
            ui.label(
                egui::RichText::new(format!(
                    "Use the LAN address above from this PC and from LAN players. The L4D2 client always binds UDP 27015, so ServerBox publishes the server on port {port} instead. Do not use 127.0.0.1.",
                    port = self.profile.port
                ))
                .small()
                .color(egui::Color32::from_rgb(255, 190, 120)),
            );
        });

        ui.add_space(16.0);
        ui.heading("Quick settings");
        ui.add_space(8.0);
        egui::Frame::group(ui.style())
            .inner_margin(14.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Hostname");
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut self.profile.hostname)
                                .desired_width(420.0),
                        )
                        .changed()
                    {
                        self.dirty.insert("quick".to_string());
                    }
                });
                ui.add_space(12.0);
                self.map_chapter_row(ui);
                ui.add_space(12.0);
                self.mode_difficulty_row(ui);
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.label("Max players")
                        .on_hover_text("Maximum number of players on this server");
                    if ui
                        .add(egui::TextEdit::singleline(&mut self.players_edit).desired_width(80.0))
                        .changed()
                    {
                        self.dirty.insert("quick".to_string());
                    }
                });
                ui.add_space(12.0);
                let save = ui.add_enabled(
                    self.dirty.contains("quick"),
                    egui::Button::new("Save quick settings"),
                );
                if save.clicked() {
                    self.save_profile();
                    self.mark_saved("quick");
                }
                self.saved_check(ui, "quick");
            });
    }

    fn containers_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Server");
        ui.label(
            "One server in one container. Profiles with different configs live in the Config tab.",
        );
        ui.add_space(10.0);

        egui::Frame::group(ui.style())
            .inner_margin(14.0)
            .show(ui, |ui| {
                ui.heading("Server settings");
                ui.add_space(6.0);
                ui.label("Docker container name");
                ui.text_edit_singleline(&mut self.profile.container_name);
                ui.add_space(8.0);
                ui.label("Server image");
                ui.text_edit_singleline(&mut self.image);
                ui.add_space(10.0);
                ui.label("Container resources");
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Slider::new(&mut self.profile.memory_mb, 1024..=4608)
                                .step_by(512.0)
                                .text("RAM (MB)"),
                        )
                        .changed()
                    {
                        self.dirty.insert("resources".to_string());
                    }
                    help(
                        ui,
                        "4096 MB is the practical 32-bit srcds ceiling; the extra 512 MB is container page cache. The Docker daemon is outside this limit.",
                    );
                });
                ui.horizontal(|ui| {
                    if ui
                        .add(egui::Slider::new(&mut self.profile.cpu_cores, 1..=2).text("CPU cores"))
                        .changed()
                    {
                        self.dirty.insert("resources".to_string());
                    }
                    help(
                        ui,
                        "30 tick without addons: 1 core is enough. 30 tick with many addons: 2 cores. 100 tick costs ~3x more but still runs mainly on one thread — prefer a high clock over core count. More cores only help several servers.",
                    );
                });
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Slider::new(&mut self.profile.disk_gb, 10..=80)
                                .step_by(5.0)
                                .text("Disk (GB)"),
                        )
                        .changed()
                    {
                        self.dirty.insert("resources".to_string());
                    }
                    help(
                        ui,
                        "Disk space for the Docker writable layer. 30 GB is the default; the game files live in the image and do not use this space.",
                    );
                });
                let apply = ui.add_enabled(
                    self.snapshot.created && self.dirty.contains("resources"),
                    egui::Button::new("Save & apply limits"),
                );
                if apply
                    .on_hover_text(
                        "Saves resource limits and recreates the container to apply them automatically",
                    )
                    .clicked()
                {
                    self.save_profile();
                    self.mark_saved("resources");
                }
                self.saved_check(ui, "resources");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label("RCON password");
                    let reveal = ui
                        .button("Show")
                        .on_hover_text("Hold to reveal the RCON password")
                        .is_pointer_button_down_on();
                    if reveal {
                        ui.ctx().request_repaint();
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.profile.rcon_password)
                            .password(!reveal)
                            .desired_width(240.0),
                    );
                    help(
                        ui,
                        "Password for the RCON console (remote server administration). Use a strong one if the server is online; friends do not need it to join.",
                    );
                });
                ui.add_space(10.0);
                ui.separator();
                ui.heading("Internet access");
                ui.label(
                    egui::RichText::new(format!(
                        "Friends connect to your public IP:{port}. Forward UDP and TCP {port} on your router and allow it in Windows Firewall. A Steam group is optional — leave it empty to disable — and the server stays visible on the LAN either way.",
                        port = self.profile.port
                    ))
                    .small(),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Steam group ID");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.profile.steam_group)
                            .desired_width(260.0)
                            .hint_text("optional, leave empty to disable"),
                    );
                    help(
                        ui,
                        "Optional. Numeric ID of your Steam group; it is applied live after the server starts and only affects browser/group listing. Leave it empty (or 0) to disable — the server works without it and is still visible on the LAN.",
                    );
                });
                ui.add_space(10.0);
                let save = ui.add_enabled(
                    self.dirty.contains("servers"),
                    egui::Button::new("Save server settings"),
                );
                if save.clicked() {
                    self.save_profile();
                    self.mark_saved("servers");
                }
                self.saved_check(ui, "servers");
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
                    if let Some(action) = &self.pending_action {
                        let text = match action.as_str() {
                            "create" => "Creating container and installing the server...",
                            "remove" => "Removing container...",
                            "start" => "Starting...",
                            "stop" => "Stopping...",
                            "restart" => "Restarting...",
                            _ => "Working...",
                        };
                        ui.colored_label(egui::Color32::from_rgb(255, 190, 90), text);
                        ui.add_space(6.0);
                    }
                    ui.horizontal(|ui| {
                        let create = ui.add_enabled(
                            !self.snapshot.created,
                            egui::Button::new("Create container"),
                        );
                        if create
                            .on_hover_text("Create and start this server in Docker")
                            .clicked()
                        {
                            self.create_docker_container();
                        }
                        ui.add_space(10.0);
                        let remove = ui.add_enabled(
                            self.snapshot.created,
                            egui::Button::new("Remove container"),
                        );
                        if remove
                            .on_hover_text("Delete the Docker container (game files inside container are removed; host cfg/addons are kept)")
                            .clicked()
                        {
                            self.confirm_remove_container = true;
                        }
                    });
                }
            });
    }

    fn addons_tab(&mut self, ui: &mut egui::Ui) {
        // The page is taller than most windows once both addon lists are shown,
        // so keep it scrollable.
        egui::ScrollArea::vertical()
            .id_salt("addons_page")
            .auto_shrink([false, false])
            .show(ui, |ui| self.addons_page(ui));
    }

    fn addons_page(&mut self, ui: &mut egui::Ui) {
        ui.heading("Addons");
        ui.label(
            egui::RichText::new(
                "The server needs map packs and VScript addons (they change game logic), and one click copies your whole library anyway. Only pure cosmetic addons are optional: they are labelled \"no maps\" and merely cost some memory.",
            ),
        );
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            match &self.sync_diff {
                Some(diff) if diff.synced() => {
                    ui.colored_label(egui::Color32::from_rgb(80, 220, 120), "All synced!");
                }
                Some(diff) => {
                    ui.colored_label(
                        egui::Color32::from_rgb(255, 190, 90),
                        format!(
                            "Not synced: missing {} / extra {}",
                            diff.missing, diff.extra
                        ),
                    );
                }
                None => {
                    ui.colored_label(egui::Color32::GRAY, "Sync status unknown");
                }
            }
            ui.add_space(12.0);
            if ui.button("Refresh status").clicked() {
                self.refresh_server_addons();
            }
            ui.add_space(12.0);
            let game = PathBuf::from(self.local_game_path.trim());
            let server = self.paths.addons_dir(&self.profile.id);
            let backups = self.paths.backups_dir(&self.profile.id);
            let ptx = self.ptx.clone();
            let sync = ui
                .add_enabled(
                    !self.local_addons.is_empty() && !self.syncing,
                    egui::Button::new("Sync all addons from my game")
                        .min_size(egui::vec2(0.0, 28.0)),
                )
                .on_hover_text(
                    "Copies every addon from your game to the server and removes server-only leftovers.",
                );
            if sync.clicked() {
                self.syncing = true;
                self.sync_done = 0;
                self.sync_total = 0;
                self.dispatch("sync", async move {
                    let report = addons::sync_all(&game, &server, &backups, move |done, total| {
                        let _ = ptx.send((done, total));
                    })?;
                    Ok(report.to_string())
                });
                self.addons_restart_notice = true;
            }
        });

        // Plain summary of what the server has, without opening Advanced.
        let mut map_packs = self.map_pack_titles.clone();
        map_packs.sort();
        ui.add_space(6.0);
        if self.server_addons.is_empty() {
            ui.colored_label(
                egui::Color32::from_rgb(255, 190, 90),
                "The server has no addons yet. Click \"Sync all addons from my game\".",
            );
        } else if !self.campaign_scan_done {
            ui.label(
                egui::RichText::new(format!(
                    "On the server: {} addons, scanning for maps...",
                    self.server_addons.len()
                ))
                .small()
                .color(egui::Color32::GRAY),
            );
        } else {
            let scripts = self.server_scripts.len();
            let cosmetic = self
                .server_addons
                .len()
                .saturating_sub(map_packs.len())
                .saturating_sub(scripts);
            let mut text = format!("On the server: {} addons", self.server_addons.len());
            if map_packs.is_empty() {
                text.push_str(" (no map packs yet)");
            } else {
                let shown: Vec<String> = map_packs.iter().take(3).cloned().collect();
                let extra = map_packs.len().saturating_sub(shown.len());
                text.push_str(&format!(", maps: {}", shown.join(", ")));
                if extra > 0 {
                    text.push_str(&format!(" and {extra} more"));
                }
            }
            if scripts > 0 {
                text.push_str(&format!(" • {scripts} script addons"));
            }
            if cosmetic > 0 {
                text.push_str(&format!(" • {cosmetic} cosmetic"));
            }
            ui.label(
                egui::RichText::new(text)
                    .small()
                    .color(egui::Color32::from_rgb(80, 220, 120)),
            );
        }
        if !self.game_path_is_valid() && !self.local_game_path.trim().is_empty() {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.colored_label(
                    egui::Color32::from_rgb(255, 110, 110),
                    "Left 4 Dead 2 folder not found.",
                );
                if ui.button("Auto-detect").clicked() {
                    self.detect_game();
                }
            });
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

        ui.add_space(8.0);
        let advanced = egui::CollapsingHeader::new("Advanced: manage every addon file")
            .default_open(false)
            .show(ui, |ui| {
        if self.art_total > 0 {
            ui.add(
                egui::ProgressBar::new(self.art_loaded as f32 / self.art_total as f32).text(
                    format!("Loading addon art {}/{}", self.art_loaded, self.art_total),
                ),
            );
            ui.ctx().request_repaint();
        }
        ui.columns(2, |columns| {
            columns[0].group(|ui| {
                ui.label("Local game folder");
                ui.horizontal(|ui| {
                    let width = (ui.available_width() - 100.0).max(120.0);
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut self.local_game_path)
                                .desired_width(width),
                        )
                        .changed()
                    {
                        self.game_path_warning = !self.game_path_is_valid();
                    }
                    ui.add_space(6.0);
                    if ui.button("Auto-detect").clicked() {
                        self.detect_game();
                    }
                });
                if !self.game_path_is_valid() {
                    ui.colored_label(
                        egui::Color32::from_rgb(255, 110, 110),
                        "Game folder not found — specify the path to Left 4 Dead 2 (or Auto-detect). Only the game folder is needed; Steam and Docker paths are detected automatically.",
                    );
                }
            });
            columns[1].group(|ui| {
                ui.label("Drop .vpk here to install on this server");
                if ui.button("Choose .vpk file...").clicked()
                    && let Some(path) = rfd::FileDialog::new()
                        .add_filter("VPK", &["vpk"])
                        .pick_file()
                {
                    self.install_paths(vec![path]);
                }
            });
        });

        ui.add_space(10.0);
        ui.add_space(6.0);
        let game_root_for_actions = PathBuf::from(self.local_game_path.trim());
        let server_dir_for_actions = self.paths.addons_dir(&self.profile.id);
        let selected_game_vec: Vec<String> = self.selected_game.iter().cloned().collect();
        let selected_server_vec: Vec<String> = self.selected_server.iter().cloned().collect();
        ui.columns(2, |columns| {
            columns[0].heading("In the game");
            columns[0].horizontal(|ui| {
                ui.label(format!("{} addons", self.local_addons.len()));
                ui.add_space(8.0);
                if ui.button("Refresh game list").clicked() {
                    self.refresh_local_addons();
                }
                ui.add_space(8.0);
                let mut all = self.selected_game.len() == self.local_addons.len()
                    && !self.local_addons.is_empty();
                if ui.checkbox(&mut all, "Select all").changed() {
                    if all {
                        self.selected_game =
                            self.local_addons.iter().map(|e| e.path.clone()).collect();
                    } else {
                        self.selected_game.clear();
                    }
                }
            });
            let game_entries = self.local_addons.clone();
            let game_titles = self.addon_titles.clone();
            let game_selected = self.selected_game.clone();
            let row_height = 36.0;
            egui::ScrollArea::vertical()
                .id_salt("game_addons_scroll")
                .max_height(300.0)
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
                                    self.toggle_game(&entry.path, selected);
                                }
                                self.addon_icon(ui, &entry.path);
                                if self.local_scripts.contains(&entry.path) {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(120, 190, 255),
                                        "scripts",
                                    )
                                    .on_hover_text(
                                        "This addon ships VScripts, which the server can run.",
                                    );
                                }
                                if self.local_client_only.contains(&entry.path) {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(255, 190, 120),
                                        "no maps",
                                    )
                                    .on_hover_text(
                                        "Cosmetic addon: no maps and no scripts, so the server does not need it, but it is copied and works.",
                                    );
                                }
                                let title = title_for(&entry.path, &game_titles);
                                ui.add(egui::Label::new(title).truncate())
                                    .on_hover_text(entry.path.as_str());
                            });
                        }
                    },
                );
            columns[0].add_space(8.0);
            columns[0].horizontal(|ui| {
                let copy = ui.add_enabled(
                    !selected_game_vec.is_empty(),
                    egui::Button::new("Copy selected to server"),
                );
                if copy.clicked() {
                    self.syncing = true;
                    self.sync_done = 0;
                    self.sync_total = selected_game_vec.len();
                    let game = game_root_for_actions.clone();
                    let server = server_dir_for_actions.clone();
                    let ptx = self.ptx.clone();
                    self.dispatch("copy", async move {
                        let count = addons::copy_selected_to_server_with_progress(
                            &game,
                            &server,
                            &selected_game_vec,
                            |done, total| {
                                let _ = ptx.send((done, total));
                            },
                        )?;
                        Ok(format!("Copied {count} addons"))
                    });
                    self.addons_restart_notice = true;
                }
            });

            columns[1].heading("On the server");
            columns[1].horizontal(|ui| {
                ui.label(format!("{} addons", self.server_addons.len()));
                ui.add_space(8.0);
                if ui.button("Refresh").clicked() {
                    self.refresh_server_addons();
                }
                ui.add_space(8.0);
                let mut all = self.selected_server.len() == self.server_addons.len()
                    && !self.server_addons.is_empty();
                if ui.checkbox(&mut all, "Select all").changed() {
                    if all {
                        self.selected_server =
                            self.server_addons.iter().map(|e| e.path.clone()).collect();
                    } else {
                        self.selected_server.clear();
                    }
                }
            });
            let server_entries = self.server_addons.clone();
            let server_titles = self.addon_titles.clone();
            let server_selected = self.selected_server.clone();
            egui::ScrollArea::vertical()
                .id_salt("server_addons_scroll")
                .max_height(300.0)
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
                                    self.toggle_server(&entry.path, selected);
                                }
                                self.addon_icon(ui, &entry.path);
                                if self.server_scripts.contains(&entry.path) {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(120, 190, 255),
                                        "scripts",
                                    )
                                    .on_hover_text(
                                        "This addon ships VScripts. The server runs them, so it is useful server-side.",
                                    );
                                }
                                if self.server_client_only.contains(&entry.path) {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(255, 190, 120),
                                        "no maps",
                                    )
                                    .on_hover_text(
                                        "Cosmetic addon: no maps and no scripts. The server loads it anyway; it only costs extra memory.",
                                    );
                                }
                                let title = title_for(&entry.path, &server_titles);
                                ui.add(egui::Label::new(title).truncate())
                                    .on_hover_text(entry.path.as_str());
                            });
                        }
                    },
                );
            columns[1].add_space(8.0);
            columns[1].horizontal(|ui| {
                let delete = ui.add_enabled(
                    !selected_server_vec.is_empty(),
                    egui::Button::new("Delete selected from server"),
                );
                if delete.clicked() {
                    self.confirm_delete_selected_addons = true;
                }
                ui.add_space(8.0);
                let delete_all = ui.add_enabled(
                    !self.server_addons.is_empty(),
                    egui::Button::new("Delete all from server"),
                );
                if delete_all.clicked() {
                    self.confirm_delete_all_addons = true;
                }
            });
        });
            });
        if advanced.header_response.clicked() {
            self.preload_addon_art();
        }

        if !self.local_client_only_scanned && !self.local_addons.is_empty() {
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new("Scanning addons for maps...")
                    .small()
                    .color(egui::Color32::GRAY),
            );
        }
        if !self.local_client_only.is_empty() {
            ui.add_space(10.0);
            ui.separator();
            egui::CollapsingHeader::new(format!(
                "{} addons without maps (cosmetic)",
                self.local_client_only.len()
            ))
            .default_open(false)
            .show(ui, |ui| {
            ui.label(
                egui::RichText::new(
                    "They are copied and loaded like the rest. A server does not need them, so they only add memory use; keep them if you want the same visuals on the server.",
                )
                .small(),
            );
            let mut paths: Vec<String> = self.local_client_only.iter().cloned().collect();
            paths.sort();
            egui::ScrollArea::vertical()
                .id_salt("client_only_addons")
                .max_height(220.0)
                .show(ui, |ui| {
                    for path in paths {
                        let title = title_for(&path, &self.addon_titles);
                        ui.label(format!("- {title} ({path})"));
                    }
                });
            });
        }
        if self.snapshot.crash {
            ui.add_space(10.0);
            ui.colored_label(
                egui::Color32::from_rgb(255, 110, 110),
                "The server stopped unexpectedly.",
            );
            ui.label(
                egui::RichText::new(format!(
                    "Last map: {}. Open Advanced and disable the addon you added last (its checkbox), then start the server again.",
                    self.snapshot
                        .query
                        .map
                        .as_deref()
                        .unwrap_or(&self.profile.map)
                ))
                .small(),
            );
        }
        if self.addons_restart_notice {
            ui.add_space(8.0);
            ui.colored_label(
                egui::Color32::from_rgb(255, 190, 90),
                "Restart the server to apply addon changes (or change the map).",
            );
        }
        if self.sync_total > 0 {
            let width = (ui.available_width() - 24.0).max(240.0);
            ui.add_sized(
                [width, 18.0],
                egui::ProgressBar::new(self.sync_done as f32 / self.sync_total as f32).text(
                    format!("Copying addons: {}/{}", self.sync_done, self.sync_total),
                ),
            );
        }
    }

    fn config_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Profile");
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let profiles: Vec<(String, String)> = self
                .profiles
                .iter()
                .map(|p| (p.id.clone(), p.hostname.clone()))
                .collect();
            let selected = profiles
                .iter()
                .find(|(id, _)| id == &self.profile.id)
                .map(|(_, name)| name.clone())
                .unwrap_or_default();
            let mut chosen_id = self.profile.id.clone();
            egui::ComboBox::from_label("Active profile")
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    for (id, name) in profiles {
                        ui.selectable_value(&mut chosen_id, id, name);
                    }
                });
            if chosen_id != self.profile.id {
                if self.dirty.is_empty() {
                    self.switch_server(&chosen_id);
                } else {
                    self.pending_profile_switch = Some(chosen_id);
                }
            }
            ui.add_space(8.0);
            if ui.button("New profile...").clicked() {
                self.new_profile_name.clear();
                self.create_profile_open = true;
            }
            ui.add_space(8.0);
            if ui.button("Rename...").clicked() {
                self.rename_profile_text = self.profile.hostname.clone();
                self.rename_profile_open = true;
            }
            ui.add_space(8.0);
            let delete =
                ui.add_enabled(self.profiles.len() > 1, egui::Button::new("Delete profile"));
            if delete.clicked() {
                self.delete_profile_open = true;
            }
        });
        ui.label(
            egui::RichText::new(
                "Server settings are applied automatically: the app recreates and starts the container when needed. Config file edits on disk apply after restart/recreate.",
            )
            .small(),
        );
        ui.add_space(10.0);
        ui.heading("Quick presets");
        ui.horizontal(|ui| {
            let setup30 = ui
                .button("Stage 30 tick (casual)")
                .on_hover_text("Stages 30 tick config and removes -tickrate 100. Click Save to apply.");
            if setup30.clicked() {
                self.stage_tickrate_preset(30);
            }
            ui.add_space(8.0);
            let setup_btn = ui
                .add_enabled(
                    !self.install_100tick_active,
                    egui::Button::new("Stage 100 tick (ideal)"),
                )
                .on_hover_text("Stages 100 tick config + -tickrate 100. Click Save to apply; required components are installed automatically when needed.");
            if setup_btn.clicked() {
                self.stage_tickrate_preset(100);
            }
            let installed =
                serverbox_core::tickrate::is_100tick_installed(&self.paths, &self.profile.id);
            if installed && !self.install_100tick_active {
                ui.label(
                    egui::RichText::new("All components installed")
                        .color(egui::Color32::from_rgb(120, 200, 120)),
                );
            }
        });
        if self.install_100tick_active {
            let total = self.install_100tick_total.max(1);
            let done = self.install_100tick_done.min(total);
            ui.add(
                egui::ProgressBar::new(done as f32 / total as f32)
                    .text(format!("{done}/{total} {}", self.install_100tick_status)),
            );
        }
        ui.label(
            egui::RichText::new(
                "100 tick preset is CR master-aligned (Competitive Rework). Setup applies the config, adds -tickrate 100, installs current MetaMod/SourceMod/L4DToolZ/CR fixes, then recreates and starts the container automatically. Recreate reuses the image's game files.",
            )
            .small(),
        );
        ui.add_space(12.0);
        ui.separator();
        ui.heading("Launch arguments");
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui
                .add(egui::TextEdit::singleline(&mut self.profile.extra_args).desired_width(420.0))
                .changed()
            {
                self.dirty.insert("args".to_string());
            }
            help(
                ui,
                "Extra srcds arguments (e.g. -tickrate 100). Requires container recreate.",
            );
        });
        let save = ui.add_enabled(
            self.dirty.contains("args"),
            egui::Button::new("Save launch arguments"),
        );
        if save.clicked() {
            self.save_profile();
            self.mark_saved("args");
        }
        self.saved_check(ui, "args");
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
                            let path = self
                                .paths
                                .cfg_dir(&self.profile.id)
                                .join(&self.config_selected);
                            match config::read_text(&path) {
                                Ok(text) => {
                                    self.config_text = text.clone();
                                    self.saved_config_text = text;
                                }
                                Err(error) => {
                                    self.report_error("cannot read config file", error);
                                    self.config_text.clear();
                                    self.saved_config_text.clear();
                                }
                            }
                        }
                    }
                });
            ui.add_space(8.0);
            if ui
                .button("Reload from file")
                .on_hover_text("Re-read the config and update GUI settings from it")
                .clicked()
            {
                self.dirty.clear();
                self.sync_profile_from_cfg();
                self.refresh_config_files();
            }
            ui.add_space(8.0);
            let save = ui.add_enabled(self.dirty.contains("config"), egui::Button::new("Save"));
            if save.clicked() {
                self.save_config_text();
                self.mark_saved("config");
            }
            self.saved_check(ui, "config");
        });
        ui.add_space(6.0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            if ui
                .add(
                    egui::TextEdit::multiline(&mut self.config_text)
                        .desired_width(f32::INFINITY)
                        .desired_rows(34)
                        .code_editor(),
                )
                .changed()
            {
                self.dirty.insert("config".to_string());
            }
        });
    }

    fn motd_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("News of the day (MOTD)");
        ui.label(
            egui::RichText::new(
                "Shown when a player connects. HTML: h1-h3, p, b, i, br, font color, links and images. Saved to cfg/motd.txt.",
            )
            .small(),
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.checkbox(
                &mut self.profile.motd_enabled,
                "Enable news of the day on the server",
            );
            ui.add_space(8.0);
            let save = ui.add_enabled(self.dirty.contains("servers"), egui::Button::new("Save"));
            if save.clicked() {
                self.save_profile();
                self.mark_saved("servers");
            }
        });
        ui.add_space(8.0);
        ui.columns(2, |columns| {
            columns[0].heading("Editor");
            let editor_width = columns[0].available_width();
            if columns[0]
                .add_sized(
                    [editor_width, 360.0],
                    egui::TextEdit::multiline(&mut self.motd_text)
                        .desired_width(f32::INFINITY)
                        .code_editor(),
                )
                .changed()
            {
                self.dirty.insert("motd".to_string());
            }
            columns[0].add_space(8.0);
            columns[0].horizontal(|ui| {
                let save = ui.add_enabled(self.dirty.contains("motd"), egui::Button::new("Save MOTD"));
                if save.clicked() {
                    self.save_motd();
                }
                self.saved_check(ui, "motd");
                ui.add_space(8.0);
                if ui.button("Upload image").clicked() {
                    self.upload_motd_image();
                }
                ui.add_space(8.0);
                if ui.button("Insert image URL").clicked() {
                    self.image_url_popup = true;
                }
            });
            columns[0].colored_label(
                egui::Color32::GRAY,
                "Images are stored in this server's data folder. For the game to show them, host that folder over http and set the URL prefix below.",
            );
            columns[0].horizontal(|ui| {
                ui.label("Image URL prefix");
                ui.add(
                    egui::TextEdit::singleline(&mut self.motd_image_url_prefix)
                        .desired_width(240.0),
                );
                help(
                    ui,
                    "Public http URL of the folder with uploaded images, e.g. http://example.com/motd_images. Empty = relative path (preview only).",
                );
            });
            columns[0].add_space(4.0);
            columns[0].label("Uploaded images:");
            let images = self.motd_images.clone();
            egui::ScrollArea::vertical()
                .id_salt("motd_images")
                .max_height(90.0)
                .show(&mut columns[0], |ui| {
                    for name in images {
                        ui.horizontal(|ui| {
                            ui.label(&name);
                            if ui.button("Insert").clicked() {
                                self.insert_motd_image(&name);
                            }
                            if ui.button("Delete").clicked() {
                                self.confirm_delete_motd_image = Some(name.clone());
                            }
                        });
                    }
                });
            if self.image_url_popup {
                egui::Window::new("Insert image URL")
                    .collapsible(false)
                    .resizable(false)
                    .show(columns[0].ctx(), |ui| {
                        ui.label("Direct URL to the image:");
                        ui.text_edit_singleline(&mut self.image_url_edit);
                        ui.horizontal(|ui| {
                            if ui.button("Insert").clicked() {
                                let url = self.image_url_edit.trim();
                                if !url.is_empty() {
                                    self.motd_text.push_str(&format!(
                                        "\n<img src=\"{url}\" style=\"width:100%;height:100%;\">\n"
                                    ));
                                    self.dirty.insert("motd".to_string());
                                }
                                self.image_url_edit.clear();
                                self.image_url_popup = false;
                            }
                            if ui.button("Cancel").clicked() {
                                self.image_url_popup = false;
                            }
                        });
                    });
            }

            columns[1].heading("Preview (fixed 760 px, similar to in-game 2:1 panel)");
            egui::ScrollArea::horizontal()
                .id_salt("motd_preview_hscroll")
                .show(&mut columns[1], |ui| {
                    egui::Frame::group(ui.style())
                        .fill(egui::Color32::from_rgb(24, 28, 32))
                        .inner_margin(14.0)
                        .show(ui, |ui| {
                            ui.set_width(760.0);
                            egui::ScrollArea::vertical()
                                .max_height(332.0)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.add_space(4.0);
                                    let html = self.motd_text.clone();
                                    render_motd_html(self, ui, &html);
                                    ui.add_space(8.0);
                                    ui.separator();
                                    ui.colored_label(egui::Color32::GRAY, "Shown on connect");
                                });
                        });
                });
        });
    }

    fn info_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("L4D2 ServerBox");
        ui.add_space(10.0);
        ui.label(format!("Version: {}", serverbox_core::VERSION));
        ui.label(format!("Author: {}", serverbox_core::AUTHOR));
        ui.label("License: GPL-3.0-only");
        ui.horizontal(|ui| {
            ui.label("Repository:");
            external_link(
                self,
                ui,
                "NexPG/L4D2-ServerBox on GitHub",
                serverbox_core::REPOSITORY,
            );
        });
        ui.add_space(10.0);
        ui.heading("How the server is installed");
        ui.label(
            "On first start the Docker image downloads the left4dead2 dedicated-server files (app 222860) from Valve's Steam servers using SteamCMD with anonymous login. No Steam account or login is required. The download happens once per container, not once per PC: if you remove the container, its installed game files are removed too and the next Create downloads them again. Your configs, profiles and addons stay on this PC.",
        );
        ui.label(
            "You only need to point the Addons tab at your installed Left 4 Dead 2 folder if you want to copy addons. Steam and Docker paths are detected automatically; Docker Desktop must be installed and running.",
        );
        ui.add_space(10.0);
        ui.label("Copyright (C) 2026 NexPG");
        ui.label(
            "Not affiliated with Valve Corporation. Left 4 Dead 2 and its content belong to Valve.",
        );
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
            let width = (ui.available_width() - 90.0).max(120.0);
            ui.add(
                egui::TextEdit::singleline(&mut self.console_input)
                    .id_source("rcon_input")
                    .desired_width(width),
            );
            if ui.button("Send").clicked() || enter {
                self.send_console_command();
            }
        });
    }
}

fn copy_endpoint(ip: &str, port: u16) -> String {
    format!("{ip}:{port}")
}

fn motd_attr(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let start = tag.to_ascii_lowercase().find(&needle)? + needle.len();
    let rest = tag[start..].trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return Some(rest.split_whitespace().next()?.to_string());
    }
    let end = rest[1..].find(quote)? + 1;
    Some(rest[1..end].to_string())
}

fn motd_color(value: &str) -> Option<egui::Color32> {
    let value = value.trim();
    if let Some(hex) = value.strip_prefix('#')
        && hex.len() == 6
        && let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&hex[0..2], 16),
            u8::from_str_radix(&hex[2..4], 16),
            u8::from_str_radix(&hex[4..6], 16),
        )
    {
        return Some(egui::Color32::from_rgb(r, g, b));
    }
    Some(match value.to_ascii_lowercase().as_str() {
        "red" => egui::Color32::RED,
        "green" => egui::Color32::GREEN,
        "blue" => egui::Color32::BLUE,
        "yellow" => egui::Color32::YELLOW,
        "orange" => egui::Color32::from_rgb(255, 165, 0),
        "white" => egui::Color32::WHITE,
        "gray" | "grey" => egui::Color32::GRAY,
        _ => return None,
    })
}

fn motd_flush(
    ui: &mut egui::Ui,
    text: &str,
    bold: bool,
    italic: bool,
    size: f32,
    color: Option<egui::Color32>,
    link: &Option<String>,
) {
    if text.is_empty() {
        return;
    }
    let mut rich = egui::RichText::new(text);
    if bold {
        rich = rich.strong();
    }
    if italic {
        rich = rich.italics();
    }
    if size > 0.0 {
        rich = rich.size(size);
    }
    if let Some(color) = color {
        rich = rich.color(color);
    }
    if let Some(url) = link {
        ui.hyperlink_to(rich, url.clone());
    } else {
        ui.label(rich);
    }
}

/// Minimal HTML preview for MOTD: headings, paragraphs, bold, italic,
/// colours, links, images, line breaks and common entities.
fn render_motd_html(app: &mut ServerBoxApp, ui: &mut egui::Ui, html: &str) {
    let chars: Vec<char> = html.chars().collect();
    let mut index = 0;
    let mut text = String::new();
    let (mut bold, mut italic) = (false, false);
    let (mut size, mut color, mut link) = (0.0_f32, None, None);

    while index < chars.len() {
        if chars[index] != '<' {
            if chars[index] == '&' {
                let rest: String = chars[index..].iter().take(8).collect();
                let entity = [
                    ("&amp;", '&'),
                    ("&lt;", '<'),
                    ("&gt;", '>'),
                    ("&quot;", '"'),
                    ("&nbsp;", ' '),
                    ("&#39;", '\''),
                ]
                .iter()
                .find(|(name, _)| rest.starts_with(name));
                if let Some((name, value)) = entity {
                    text.push(*value);
                    index += name.chars().count();
                    continue;
                }
            }
            text.push(chars[index]);
            index += 1;
            continue;
        }

        motd_flush(ui, &text, bold, italic, size, color, &link);
        text.clear();
        let start = index;
        while index < chars.len() && chars[index] != '>' {
            index += 1;
        }
        let raw: String = chars[start + 1..index.min(chars.len())].iter().collect();
        let trimmed = raw.trim().to_ascii_lowercase();
        let closing = trimmed.starts_with('/');
        let name = trimmed
            .trim_start_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        match name {
            "h1" => size = if closing { 0.0 } else { 22.0 },
            "h2" => size = if closing { 0.0 } else { 18.0 },
            "h3" => size = if closing { 0.0 } else { 15.0 },
            "p" | "div" | "ul" | "ol" | "li" => ui.add_space(if closing { 4.0 } else { 2.0 }),
            "br" => ui.add_space(8.0),
            "b" | "strong" => bold = !closing,
            "i" | "em" => italic = !closing,
            "a" => {
                link = if closing {
                    None
                } else {
                    motd_attr(&raw, "href")
                }
            }
            "font" => {
                color = if closing {
                    None
                } else {
                    motd_attr(&raw, "color").and_then(|c| motd_color(&c))
                }
            }
            "img" if !closing => {
                if let Some(src) = motd_attr(&raw, "src") {
                    let local = src
                        .strip_prefix("motd_images/")
                        .or_else(|| src.strip_prefix("motd_images\\"));
                    if let Some(name) = local
                        && !name.contains('/')
                        && !name.contains('\\')
                        && !name.contains("..")
                    {
                        let path = app.paths.motd_images_dir(&app.profile.id).join(name);
                        let key = format!("motdimg:{name}");
                        if let Some(texture) = app.texture_for(ui.ctx(), &key, &[path]) {
                            let [w, h] = texture.size();
                            let scale = (720.0 / w as f32).min(1.0);
                            let size = egui::vec2(w as f32 * scale, h as f32 * scale);
                            let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                            ui.painter().image(
                                texture.id(),
                                rect,
                                egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                ),
                                egui::Color32::WHITE,
                            );
                        } else {
                            ui.label(
                                egui::RichText::new(format!("[missing image] {name}")).small(),
                            );
                        }
                    } else {
                        ui.label(egui::RichText::new(format!("[external image] {src}")).small());
                    }
                }
            }
            _ => {}
        }
        index += 1;
    }
    motd_flush(ui, &text, bold, italic, size, color, &link);
}

fn titles_to_u64(titles: &HashMap<String, String>) -> HashMap<u64, String> {
    titles
        .iter()
        .filter_map(|(id, title)| Some((id.parse::<u64>().ok()?, title.clone())))
        .collect()
}

fn set_dirty(dirty: &mut HashSet<String>, key: &str, value: bool) {
    if value {
        dirty.insert(key.to_string());
    } else {
        dirty.remove(key);
    }
}

fn help(ui: &mut egui::Ui, text: &str) {
    ui.label(
        egui::RichText::new("?")
            .color(egui::Color32::from_rgba_unmultiplied(130, 200, 255, 150))
            .small(),
    )
    .on_hover_text(text);
}

/// Clickable link that really opens the default browser on Windows.
/// `egui::hyperlink_to` alone is not wired up in this minimal eframe build.
fn external_link(app: &mut ServerBoxApp, ui: &mut egui::Ui, label: &str, url: &str) {
    let response = ui.add(
        egui::Label::new(
            egui::RichText::new(label)
                .color(egui::Color32::from_rgb(90, 180, 255))
                .underline(),
        )
        .sense(egui::Sense::click()),
    );
    if response.clicked()
        && let Err(error) = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
    {
        app.report_error("cannot open browser", error);
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(url);
}

fn local_ip() -> String {
    if let Some(ip) = serverbox_core::net::best_lan_ipv4() {
        return ip.to_string();
    }
    // Fallback for unusual machines without a detectable physical adapter.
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
        return title.clone();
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
        self.refresh_dirty();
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
        if self.last_title != self.profile.hostname {
            self.last_title = self.profile.hostname.clone();
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Title(format!(
                    "L4D2 ServerBox — {}",
                    self.profile.hostname
                )));
        }
        self.drain_messages();
        if self.last_docker_check.elapsed() > Duration::from_secs(15) {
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
        if self.last_snapshot.elapsed() > Duration::from_secs(5) {
            self.refresh_snapshot();
        }

        let previous_tab = self.tab;
        let close_requested = ui.input(|input| input.raw.viewport().close_requested());
        if close_requested && !self.dirty.is_empty() && !self.pending_close {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.pending_close = true;
        }
        egui::Panel::bottom("status_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                let text = if self.game_path_warning && !self.status.contains("Game folder") {
                    "Game folder not found — specify the path to Left 4 Dead 2 in Addons"
                        .to_string()
                } else {
                    self.status.clone()
                };
                let color = if text.starts_with("Error")
                    || text.contains("Game folder not found")
                    || text.contains("failed")
                {
                    egui::Color32::from_rgb(255, 110, 110)
                } else if text.contains("not found") || text.contains("OFFLINE") {
                    egui::Color32::from_rgb(255, 190, 90)
                } else {
                    egui::Color32::GRAY
                };
                ui.colored_label(color, text);
            });
        });
        egui::Panel::left("tabs")
            .resizable(false)
            .default_size(180.0)
            .show(ui, |ui| {
                ui.selectable_value(&mut self.tab, Tab::Dashboard, "Overview");
                ui.selectable_value(&mut self.tab, Tab::Containers, "Server");
                ui.selectable_value(&mut self.tab, Tab::Addons, "Addons");
                ui.selectable_value(&mut self.tab, Tab::Config, "Config");
                ui.selectable_value(&mut self.tab, Tab::Motd, "MOTD");
                ui.selectable_value(&mut self.tab, Tab::Console, "Console");
                ui.selectable_value(&mut self.tab, Tab::Info, "Info");
            });
        if self.tab != previous_tab && !self.dirty.is_empty() {
            self.pending_tab = Some(self.tab);
            self.tab = previous_tab;
        }
        if self.tab != previous_tab
            && self.dirty.is_empty()
            && matches!(self.tab, Tab::Dashboard | Tab::Containers | Tab::Config)
        {
            self.sync_profile_from_cfg();
            self.refresh_config_files();
        }

        egui::CentralPanel::default().show(ui, |ui| match self.tab {
            Tab::Addons => self.addons_tab(ui),
            Tab::Console => self.console_tab(ui),
            Tab::Info => self.info_tab(ui),
            _ => {
                egui::ScrollArea::vertical().show(ui, |ui| match self.tab {
                    Tab::Dashboard => self.dashboard(ui),
                    Tab::Containers => self.containers_tab(ui),
                    Tab::Config => self.config_tab(ui),
                    Tab::Motd => self.motd_tab(ui),
                    _ => unreachable!(),
                });
            }
        });

        if self.pending_tab.is_some() {
            let mut open = true;
            egui::Window::new("Unsaved changes")
                .open(&mut open)
                .show(ui.ctx(), |ui| {
                    ui.label("You have unsaved changes. Save them before switching?");
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() {
                            self.save_all();
                            if let Some(tab) = self.pending_tab.take() {
                                self.tab = tab;
                            }
                        }
                        ui.add_space(8.0);
                        if ui.button("Discard").clicked() {
                            self.discard_changes();
                            if let Some(tab) = self.pending_tab.take() {
                                self.tab = tab;
                            }
                        }
                        ui.add_space(8.0);
                        if ui.button("Cancel").clicked() {
                            self.pending_tab = None;
                        }
                    });
                });
            if !open {
                self.pending_tab = None;
            }
        }
        if self.pending_close {
            let mut open = true;
            egui::Window::new("Unsaved changes")
                .open(&mut open)
                .show(ui.ctx(), |ui| {
                    ui.label("You have unsaved changes. Save them before closing?");
                    ui.horizontal(|ui| {
                        if ui.button("Save and close").clicked() {
                            self.save_all();
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        ui.add_space(8.0);
                        if ui.button("Discard and close").clicked() {
                            self.discard_changes();
                            self.pending_close = false;
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        ui.add_space(8.0);
                        if ui.button("Cancel").clicked() {
                            self.pending_close = false;
                        }
                    });
                });
            if !open {
                self.pending_close = false;
            }
        }

        if let Some(id) = self.pending_profile_switch.clone() {
            let mut open = true;
            egui::Window::new("Unsaved changes")
                .open(&mut open)
                .show(ui.ctx(), |ui| {
                    ui.label("Save changes before switching profile?");
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() {
                            self.save_all();
                            self.pending_profile_switch = None;
                            self.switch_server(&id);
                        }
                        ui.add_space(8.0);
                        if ui.button("Discard").clicked() {
                            self.discard_changes();
                            self.pending_profile_switch = None;
                            self.switch_server(&id);
                        }
                        ui.add_space(8.0);
                        if ui.button("Cancel").clicked() {
                            self.pending_profile_switch = None;
                        }
                    });
                });
            if !open {
                self.pending_profile_switch = None;
            }
        }
        if self.create_profile_open {
            let mut open = true;
            egui::Window::new("New profile")
                .open(&mut open)
                .show(ui.ctx(), |ui| {
                    ui.label("Profile name");
                    ui.text_edit_singleline(&mut self.new_profile_name);
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let create = ui.add_enabled(
                            !self.new_profile_name.trim().is_empty(),
                            egui::Button::new("Create"),
                        );
                        if create.clicked() {
                            self.create_profile_ui();
                        }
                        ui.add_space(8.0);
                        if ui.button("Cancel").clicked() {
                            self.create_profile_open = false;
                        }
                    });
                });
            if !open {
                self.create_profile_open = false;
            }
        }
        if self.rename_profile_open {
            let mut open = true;
            egui::Window::new("Rename profile")
                .open(&mut open)
                .show(ui.ctx(), |ui| {
                    ui.label("New name");
                    ui.text_edit_singleline(&mut self.rename_profile_text);
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let changed = self.rename_profile_text.trim() != self.profile.hostname
                            && !self.rename_profile_text.trim().is_empty();
                        let save = ui.add_enabled(changed, egui::Button::new("Save"));
                        if save.clicked() {
                            self.rename_profile_ui();
                        }
                        ui.add_space(8.0);
                        if ui.button("Cancel").clicked() {
                            self.rename_profile_open = false;
                        }
                    });
                });
            if !open {
                self.rename_profile_open = false;
            }
        }
        if self.delete_profile_open {
            let mut open = true;
            egui::Window::new("Delete profile?")
                .open(&mut open)
                .show(ui.ctx(), |ui| {
                    ui.label(format!("Delete profile \"{}\"?", self.profile.hostname));
                    ui.label("Profile settings will be removed from L4D2ServerBox.");
                    ui.label("Docker container and server files on disk are not removed.");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Cancel").clicked() {
                            self.delete_profile_open = false;
                        }
                        ui.add_space(8.0);
                        if ui.button("Delete").clicked() {
                            self.delete_profile_ui();
                        }
                    });
                });
            if !open {
                self.delete_profile_open = false;
            }
        }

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

        let mut remove_open = self.confirm_remove_container;
        egui::Window::new("Remove container?")
            .open(&mut remove_open)
            .show(ui.ctx(), |ui| {
                ui.label(format!(
                    "Remove Docker container \"{}\"?",
                    self.profile.container_name
                ));
                ui.label("The container and game files inside it will be removed.");
                ui.label("Host cfg/addons/profile files are kept.");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        self.confirm_remove_container = false;
                    }
                    ui.add_space(8.0);
                    if ui.button("Remove").clicked() {
                        self.confirm_remove_container = false;
                        self.docker_action("remove", "remove");
                    }
                });
            });
        self.confirm_remove_container = remove_open;

        let mut del_sel_open = self.confirm_delete_selected_addons;
        egui::Window::new("Delete selected addons?")
            .open(&mut del_sel_open)
            .show(ui.ctx(), |ui| {
                let count = self.selected_server.len();
                ui.label(format!("Delete {count} selected addon(s) from the server?"));
                ui.label("The .vpk files will be removed from this profile's addons folder.");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        self.confirm_delete_selected_addons = false;
                    }
                    ui.add_space(8.0);
                    if ui.button("Delete").clicked() {
                        let server_dir = self.paths.addons_dir(&self.profile.id);
                        let selected: Vec<String> = self.selected_server.iter().cloned().collect();
                        match addons::remove_addons(&server_dir, &selected, false) {
                            Ok(count) => {
                                self.status = format!("Deleted {count} addons");
                                if count > 0 {
                                    self.addons_restart_notice = true;
                                }
                            }
                            Err(error) => self.status = format!("Error: {error}"),
                        }
                        self.selected_server.clear();
                        self.refresh_server_addons();
                        self.confirm_delete_selected_addons = false;
                    }
                });
            });
        self.confirm_delete_selected_addons = del_sel_open;

        let mut del_all_open = self.confirm_delete_all_addons;
        egui::Window::new("Delete all addons?")
            .open(&mut del_all_open)
            .show(ui.ctx(), |ui| {
                ui.label("Delete ALL addons from this server profile?");
                ui.label("All .vpk files in this profile's addons folder will be removed.");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        self.confirm_delete_all_addons = false;
                    }
                    ui.add_space(8.0);
                    if ui.button("Delete all").clicked() {
                        let server_dir = self.paths.addons_dir(&self.profile.id);
                        match addons::remove_addons(&server_dir, &[], true) {
                            Ok(count) => {
                                self.status = format!("Deleted {count} addons");
                                if count > 0 {
                                    self.addons_restart_notice = true;
                                }
                            }
                            Err(error) => self.status = format!("Error: {error}"),
                        }
                        self.selected_server.clear();
                        self.refresh_server_addons();
                        self.confirm_delete_all_addons = false;
                    }
                });
            });
        self.confirm_delete_all_addons = del_all_open;

        if let Some(name) = self.confirm_delete_motd_image.clone() {
            let mut open = true;
            egui::Window::new("Delete MOTD image?")
                .open(&mut open)
                .show(ui.ctx(), |ui| {
                    ui.label(format!("Delete image \"{name}\" from MOTD images?"));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Cancel").clicked() {
                            self.confirm_delete_motd_image = None;
                        }
                        ui.add_space(8.0);
                        if ui.button("Delete").clicked() {
                            self.delete_motd_image(&name);
                            self.confirm_delete_motd_image = None;
                        }
                    });
                });
            if !open {
                self.confirm_delete_motd_image = None;
            }
        }

        let mut popup_open = self.port_popup;
        egui::Window::new("Change port")
            .open(&mut popup_open)
            .show(ui.ctx(), |ui| {
                ui.label(format!("Server IP: {}", self.ip));
                ui.horizontal(|ui| {
                    ui.label("Port");
                    ui.text_edit_singleline(&mut self.port_edit);
                });
                ui.label(
                    egui::RichText::new(serverbox_core::config::PORT_HINT)
                        .small()
                        .color(egui::Color32::from_rgb(255, 190, 120)),
                );
                ui.add_space(6.0);
                if ui.button("Save").clicked() {
                    match self.port_edit.trim().parse::<u16>() {
                        Ok(port) => match serverbox_core::config::validate_game_port(port) {
                            Ok(()) => {
                                self.profile.port = port;
                                self.port_popup = false;
                                self.save_profile();
                            }
                            Err(error) => self.status = format!("Error: {error}"),
                        },
                        Err(_) => self.status = "Port must be a number (1-65535)".to_string(),
                    }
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
            .with_inner_size([1094.0, 898.0])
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_endpoint_includes_ip_and_port() {
        assert_eq!(copy_endpoint("10.81.135.230", 27015), "10.81.135.230:27015");
    }

    #[test]
    fn workshop_title_has_no_id_suffix() {
        let titles = HashMap::from([("1643520526".to_string(), "Whispers of Winter".to_string())]);
        let title = title_for("workshop/1643520526.vpk", &titles);
        assert_eq!(title, "Whispers of Winter");
        assert!(!title.contains('['));
    }

    #[test]
    fn unknown_addon_uses_file_name() {
        let title = title_for("workshop/123.vpk", &HashMap::new());
        assert_eq!(title, "workshop/123.vpk");
    }
}
