#![cfg_attr(windows, windows_subsystem = "windows")]
// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui;
use serverbox_core::addons::{self, AddonEntry};
use serverbox_core::catalog::{self, Campaign};
use serverbox_core::config::{self, AppConfig, AppPaths, ServerProfile};
use serverbox_core::docker::{self, DockerClient, ResourceStats};
use serverbox_core::playit;
use serverbox_core::status::{self, QueryStatus};
use serverbox_core::{Error, Result, rcon, steam};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Dashboard,
    Containers,
    Internet,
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

/// An in-progress playit.gg browser approval. The background task sends the
/// URL once, then progress, and finally the agent key or an error.
struct PlayitClaim {
    url: String,
    status: String,
    cancel: Arc<AtomicBool>,
}

#[derive(Clone, Default)]
struct Snapshot {
    /// Incremented when a snapshot must be discarded (focus/tab/profile change).
    epoch: u64,
    state: String,
    created: bool,
    resources: ResourceStats,
    query: QueryStatus,
    install: Option<(u64, u64)>,
    published_port: Option<u16>,
    crash: bool,
    /// A2S round trip to the LAN address, in milliseconds.
    lan_ping_ms: Option<u32>,
    /// A2S round trip through the playit relay, when the tunnel is live.
    playit_ping_ms: Option<u32>,
    /// `sv_tickrate` reported by the running server.
    tickrate: Option<u8>,
    /// `mp_gamemode` reported by the running server.
    live_mode: Option<String>,
    /// `z_difficulty` reported by the running server.
    live_difficulty: Option<String>,
    /// The engine is stuck in Steam initialization before loading the map.
    steam_stall: bool,
    /// State of the optional playit relay container.
    playit_state: String,
    /// A Docker container scan actually completed (not a timeout fallback).
    scan_ok: bool,
}

/// Freshness of the snapshot shown by the UI. Pulled out of `ServerBoxApp`
/// so the whole focus/loading lifecycle is unit-testable without egui.
#[derive(Debug, Clone)]
struct SnapshotGate {
    fresh: bool,
    epoch: u64,
    was_active: bool,
    load_started: Instant,
    last_accepted: Instant,
}

impl SnapshotGate {
    fn new(now: Instant) -> Self {
        Self {
            fresh: false,
            epoch: 0,
            was_active: false,
            load_started: now,
            last_accepted: now,
        }
    }

    fn fresh(&self) -> bool {
        self.fresh
    }

    fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Discard the current snapshot and start a new loading window.
    fn invalidate(&mut self, now: Instant) {
        self.fresh = false;
        self.epoch = self.epoch.wrapping_add(1);
        self.load_started = now;
    }

    /// A focus return hides the old snapshot immediately. Repeated active
    /// frames must not invalidate in a loop or the UI stays on Loading.
    fn on_focus(&mut self, active: bool, now: Instant) {
        if active && !self.was_active {
            self.invalidate(now);
        }
        self.was_active = active;
        if !active {
            self.fresh = false;
        }
    }

    /// Accept a snapshot only when it belongs to the current epoch. Returns
    /// false for a result that was started before the last invalidation.
    fn accept(&mut self, epoch: u64, now: Instant) -> bool {
        if epoch != self.epoch {
            return false;
        }
        self.fresh = true;
        self.last_accepted = now;
        true
    }

    fn loading(&self, docker_ok: bool, pending_action: bool) -> bool {
        docker_ok && !self.fresh && !pending_action
    }

    /// A fresh snapshot that is older than this must be reloaded even if no
    /// focus event arrived (minimized/occluded windows can skip frames).
    fn expired(&self, now: Instant, limit: Duration) -> bool {
        self.fresh && now.saturating_duration_since(self.last_accepted) > limit
    }

    /// The app may show a "still loading" hint after this long. The caller
    /// keeps actions hidden because no trustworthy state has arrived yet.
    fn timed_out(&self, now: Instant, limit: Duration) -> bool {
        !self.fresh && now.saturating_duration_since(self.load_started) > limit
    }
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
    last_title_check: Instant,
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

    new_hostname: String,

    saved_profile: ServerProfile,
    config_files: Vec<String>,
    config_selected: String,
    config_text: String,
    saved_config_text: String,
    motd_text: String,
    saved_motd_text: String,
    motd_preview_open: bool,
    motd_images_open: bool,
    addon_tools_open: bool,
    cpu_picker_open: bool,
    cpu_picker_cores: Vec<serverbox_core::cpu::CpuCore>,
    cpu_picker_selected: HashSet<u32>,
    art_preloaded: bool,
    motd_images: Vec<String>,
    motd_image_url_prefix: String,
    game_path_warning: bool,
    pending_action: Option<String>,
    /// Saved settings differ from the running container; the Overview shows a
    /// restart prompt instead of recreating automatically.
    restart_required: bool,
    port_recreate_attempted: bool,

    playit_key_edit: String,
    playit_claim: Option<PlayitClaim>,
    playit_address: Option<String>,
    playit_tunnel_problem: Option<String>,
    playit_plan: Option<bool>,
    playit_fetch_in_flight: Arc<AtomicBool>,
    last_playit_fetch: Instant,
    playit_fetch_error: String,

    console_input: String,
    console_history: Vec<String>,
    history_index: usize,
    console_lines: Vec<ConsoleLine>,

    textures: HashMap<String, egui::TextureHandle>,
    no_texture: HashSet<String>,
    snapshot: Snapshot,
    snapshot_ready: bool,
    snapshot_gate: SnapshotGate,
    last_snapshot: Instant,
    /// Last tab whose statistics were shown; a tab switch forces a refresh.
    last_tab: Tab,
    /// Guards against overlapping Docker/RCON snapshot jobs when the UI asks
    /// for a fresh sample faster than the previous one can finish.
    snapshot_in_flight: Arc<AtomicBool>,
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
        config::ensure_tick_preset(&paths, &mut profile, tick)?;
        config::ensure_default_motd(&paths, &profile)?;
        let profile = match config::apply_cfg_to_profile(&paths, &profile) {
            Ok(profile) => profile,
            Err(error) => {
                startup_warning = format!("Error: cannot read server.cfg: {error}");
                profile
            }
        };

        let campaigns = catalog::campaigns();
        let (campaign_index, chapter_index) =
            catalog::campaign_chapter_for_map(&campaigns, &profile.map).unwrap_or((NO_CAMPAIGN, 0));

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
            last_title_check: Instant::now(),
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
            new_hostname: String::new(),
            saved_profile: profile.clone(),
            config_files: Vec::new(),
            config_selected: String::new(),
            config_text: String::new(),
            saved_config_text: String::new(),
            motd_text: String::new(),
            saved_motd_text: String::new(),
            motd_preview_open: false,
            motd_images_open: false,
            addon_tools_open: false,
            cpu_picker_open: false,
            cpu_picker_cores: Vec::new(),
            cpu_picker_selected: HashSet::new(),
            art_preloaded: false,
            motd_images: Vec::new(),
            motd_image_url_prefix: default_motd_image_prefix(),
            game_path_warning: false,
            pending_action: None,
            restart_required: false,
            port_recreate_attempted: false,
            playit_key_edit: String::new(),
            playit_claim: None,
            playit_address: None,
            playit_tunnel_problem: None,
            playit_plan: None,
            playit_fetch_in_flight: Arc::new(AtomicBool::new(false)),
            last_playit_fetch: Instant::now() - Duration::from_secs(30),
            playit_fetch_error: String::new(),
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
            snapshot_gate: SnapshotGate::new(Instant::now()),
            last_snapshot: Instant::now() - Duration::from_secs(5),
            last_tab: Tab::Dashboard,
            snapshot_in_flight: Arc::new(AtomicBool::new(false)),
        };
        app.players_edit = app.profile.max_players.to_string();
        app.addon_titles = paths.load_titles();
        if std::env::var("SERVERBOX_CPU_PICKER").is_ok() {
            app.tab = Tab::Containers;
            app.cpu_picker_cores = serverbox_core::cpu::available_cores();
            app.cpu_picker_selected = serverbox_core::cpu::server_cpuset(app.profile.cpu_cores)
                .0
                .split(',')
                .filter_map(|id| id.parse::<u32>().ok())
                .collect();
            app.cpu_picker_open = true;
        }
        if let Ok(tab) = std::env::var("SERVERBOX_TAB") {
            app.tab = match tab.as_str() {
                "server" => Tab::Containers,
                "internet" => Tab::Internet,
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

    fn busy(&self) -> bool {
        self.pending_action.is_some() || self.install_100tick_active
    }

    /// True only while the optional playit tunnel is actually forwarding
    /// traffic. The public address is hidden before that: playit can assign a
    /// different address between sessions, so a cached one must not be shown
    /// as if it were usable.
    fn playit_live(&self) -> bool {
        self.profile.playit_enabled
            && self.snapshot.state == "running"
            && self.snapshot.playit_state == "running"
            && self.playit_tunnel_problem.is_none()
    }

    /// A failed scan must hide old metrics and actions just like a pending
    /// snapshot. `scan_ok` is only true after Docker actually answered.
    fn snapshot_ui_loading(&self) -> bool {
        self.snapshot_gate
            .loading(self.docker_ok, self.pending_action.is_some())
            || !server_state_known(self.snapshot_ready, self.snapshot.scan_ok)
    }

    /// Ask for a fresh snapshot after a failed/timed-out scan. Keeps the
    /// actions hidden until the result is accepted by the gate.
    fn retry_snapshot(&mut self) {
        self.snapshot_gate.invalidate(Instant::now());
        self.last_snapshot = Instant::now() - Duration::from_secs(10);
    }

    fn refresh_snapshot(&mut self, full: bool) {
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
        if self.snapshot_in_flight.swap(true, Ordering::SeqCst) {
            return;
        }
        let snapshot_epoch = self.snapshot_gate.epoch();
        self.last_snapshot = Instant::now();
        let name = self.profile.container_name.clone();
        let port = self.profile.port;
        let rcon_password = self.profile.rcon_password.clone();
        let allowed_threads = serverbox_core::cpu::allowed_threads_for(&self.profile);
        let playit_profile = self.profile.clone();
        let playit_enabled = self.profile.playit_enabled;
        let playit_address = self.playit_address.clone();
        let lan_ip = self.ip.clone();
        let previous = self.snapshot.clone();
        let fallback = previous.clone();
        let in_flight = self.snapshot_in_flight.clone();
        self.runtime.spawn(async move {
            let snapshot = tokio::time::timeout(Duration::from_secs(8), async {
                let created = tokio::time::timeout(Duration::from_secs(2), docker.exists(&name))
                    .await
                    .unwrap_or(false);
                let state = if created {
                    tokio::time::timeout(Duration::from_secs(2), docker.state(&name))
                        .await
                        .ok()
                        .and_then(|result| result.ok())
                        .unwrap_or_else(|| "unknown".to_string())
                } else {
                    "not created".to_string()
                };
                let playit_state = tokio::time::timeout(
                    Duration::from_secs(2),
                    docker.playit_state(&playit_profile),
                )
                .await
                .ok()
                .and_then(|result| result.ok())
                .unwrap_or_else(|| "unknown".to_string());

                // The Server and Internet pages only need the container state.
                // Skipping CPU, A2S and RCON there keeps the app quiet when the
                // user is not looking at the Overview statistics.
                if !full {
                    let running = state == "running";
                    let mut snapshot = previous;
                    snapshot.created = created;
                    snapshot.state = state;
                    snapshot.playit_state = playit_state;
                    snapshot.scan_ok = true;
                    if !running {
                        snapshot.resources = ResourceStats::default();
                        snapshot.query = QueryStatus::default();
                        snapshot.install = None;
                        snapshot.crash = false;
                        snapshot.lan_ping_ms = None;
                        snapshot.playit_ping_ms = None;
                        snapshot.tickrate = None;
                        snapshot.live_mode = None;
                        snapshot.live_difficulty = None;
                        snapshot.steam_stall = false;
                    }
                    return snapshot;
                }

                let cpu_limit = if created {
                    tokio::time::timeout(Duration::from_secs(2), docker.cpu_limit_threads(&name))
                        .await
                        .ok()
                        .and_then(|result| result.ok())
                        .flatten()
                } else {
                    None
                };
                let limit_threads = cpu_limit.unwrap_or(allowed_threads);
                let resources = if created {
                    tokio::time::timeout(
                        Duration::from_secs(3),
                        docker.resource_stats(&name, limit_threads),
                    )
                    .await
                    .ok()
                    .and_then(|result| result.ok())
                    .unwrap_or_default()
                } else {
                    ResourceStats::default()
                };

                let local_addr = format!("127.0.0.1:{port}").parse().ok();
                let lan_addr = format!("{lan_ip}:{port}").parse().ok();
                let playit_addr =
                    if playit_enabled && state == "running" && playit_state == "running" {
                        playit_address
                            .as_deref()
                            .and_then(|value| value.parse().ok())
                    } else {
                        None
                    };
                let (query, lan_ping_ms, playit_ping_ms) = tokio::join!(
                    async {
                        match local_addr {
                            Some(address) => {
                                tokio::time::timeout(Duration::from_secs(4), status::query(address))
                                    .await
                                    .unwrap_or_default()
                            }
                            None => QueryStatus::default(),
                        }
                    },
                    async {
                        match lan_addr {
                            Some(address) => {
                                tokio::time::timeout(Duration::from_secs(1), status::query(address))
                                    .await
                                    .ok()
                                    .and_then(|query| query.ping_ms)
                            }
                            None => None,
                        }
                    },
                    async {
                        match playit_addr {
                            Some(address) => tokio::time::timeout(
                                Duration::from_secs(2),
                                status::query_with_timeout(address, Duration::from_millis(1500)),
                            )
                            .await
                            .ok()
                            .and_then(|query| query.ping_ms),
                            None => None,
                        }
                    }
                );

                // Logs are only needed while the map is not up (Steam stall /
                // install progress). Fetching them for a busy server slows the
                // whole snapshot and makes the Overview go stale.
                let logs = if created && query.map.is_none() {
                    tokio::time::timeout(Duration::from_secs(1), docker.logs(&name, 80))
                        .await
                        .ok()
                        .and_then(|result| result.ok())
                } else {
                    None
                };
                // Live cvars are a bonus: never let a slow RCON reply discard
                // the whole snapshot (state/players/resources must stay fresh).
                let (tickrate, live_mode, live_difficulty) = if query.map.is_some() {
                    let probe = async {
                        let (tick, mode, difficulty) = tokio::join!(
                            rcon::command("127.0.0.1", port, &rcon_password, "sv_tickrate"),
                            rcon::command("127.0.0.1", port, &rcon_password, "sm_cvar mp_gamemode"),
                            rcon::command(
                                "127.0.0.1",
                                port,
                                &rcon_password,
                                "sm_cvar z_difficulty"
                            ),
                        );
                        (
                            tick.ok().and_then(|reply| rcon::parse_tickrate(&reply)),
                            mode.ok()
                                .and_then(|reply| rcon::parse_sm_cvar_string(&reply)),
                            difficulty
                                .ok()
                                .and_then(|reply| rcon::parse_sm_cvar_string(&reply)),
                        )
                    };
                    tokio::time::timeout(Duration::from_secs(2), probe)
                        .await
                        .unwrap_or((None, None, None))
                } else {
                    (None, None, None)
                };
                let steam_stall =
                    query.map.is_none() && logs.as_deref().is_some_and(docker::is_steam_stall);
                let install = logs.as_deref().and_then(docker::steamcmd_progress);
                let crash = logs.as_deref().is_some_and(|logs| {
                    logs.contains("pure virtual method called")
                        || logs.contains("core dumped")
                        || logs.contains("Aborted")
                });
                let published_port = if created {
                    tokio::time::timeout(Duration::from_secs(2), docker.published_game_port(&name))
                        .await
                        .ok()
                        .and_then(|result| result.ok())
                        .flatten()
                } else {
                    None
                };
                Snapshot {
                    epoch: snapshot_epoch,
                    state,
                    created,
                    resources,
                    query,
                    install,
                    published_port,
                    crash,
                    lan_ping_ms,
                    playit_ping_ms,
                    tickrate,
                    live_mode,
                    live_difficulty,
                    steam_stall,
                    playit_state,
                    scan_ok: true,
                }
            })
            .await
            .unwrap_or_else(|_| timeout_snapshot(fallback, snapshot_epoch));
            let _ = stx.send(snapshot);
            in_flight.store(false, Ordering::SeqCst);
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
        });
    }

    fn open_crash_folder(&mut self) {
        let dir = self.paths.crashes_dir(&self.profile.id);
        if let Err(error) = std::fs::create_dir_all(&dir) {
            self.report_error("cannot create crash log folder", error);
            return;
        }
        #[cfg(windows)]
        let opened = std::process::Command::new("explorer").arg(&dir).spawn();
        #[cfg(not(windows))]
        let opened = std::process::Command::new("xdg-open").arg(&dir).spawn();
        if let Err(error) = opened {
            self.report_error("cannot open crash log folder", error);
        }
    }

    /// Move every file owned by the app (profiles, addons, cfg, logs, runtime,
    /// backups) to a folder chosen by the user, usually on another disk. The
    /// move runs off the UI thread; the server must be stopped first.
    fn change_data_folder(&mut self) {
        if self.busy() {
            self.status = "Another action is already running".to_string();
            return;
        }
        if self.snapshot.state == "running" || self.snapshot.playit_state == "running" {
            self.status = "Stop the server before moving the data folder".to_string();
            return;
        }
        let Some(folder) = rfd::FileDialog::new()
            .set_title("Choose a folder for L4D2 ServerBox files")
            .pick_folder()
        else {
            return;
        };
        let old_paths = self.paths.clone();
        self.pending_action = Some("data-dir".to_string());
        self.status = "Moving data folder...".to_string();
        let ptx = self.tx.clone();
        let prepaint = self.repaint.clone();
        if let Some(ctx) = &self.repaint {
            ctx.request_repaint();
        }
        self.dispatch("data-dir", async move {
            let moved = tokio::task::spawn_blocking(move || {
                let mut last_emit = Instant::now() - Duration::from_millis(200);
                old_paths.relocate_data_root_with_progress(&folder, |progress| {
                    let now = Instant::now();
                    let final_step = progress.files_done == progress.files_total;
                    if final_step || now.duration_since(last_emit) >= Duration::from_millis(100) {
                        last_emit = now;
                        let text =
                            serverbox_core::config::format_data_relocation_progress(&progress);
                        let _ = ptx.send(action_progress_message(text));
                        if let Some(ctx) = &prepaint {
                            ctx.request_repaint();
                        }
                    }
                })
            })
            .await
            .map_err(|error| Error::Other(format!("data folder move task failed: {error}")))??;
            Ok(format!("OK {}", moved.root.display()))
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
        if matches!(action, "start" | "restart")
            && let Err(error) =
                serverbox_core::docker::ensure_map_installed(&self.profile, &self.paths)
        {
            self.status = format!("Cannot start the server: {error}");
            return;
        }
        self.pending_action = Some(action.to_string());
        if matches!(action, "start" | "restart") {
            // A start/restart reloads the VPK list, so the hint is stale.
            self.addons_restart_notice = false;
        }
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
        let tx = self.tx.clone();
        self.dispatch(label, async move {
            // The relay shares the game container's network namespace, so it
            // must be removed before the game container is stopped, restarted,
            // recreated or removed.
            if matches!(action, "start" | "restart" | "stop" | "remove") {
                let _ = docker.remove_playit(&profile).await;
            }
            let mut recreated = false;
            if matches!(action, "start" | "restart")
                && docker.exists(&name).await
                && !docker
                    .container_matches_profile(&name, &profile, &paths)
                    .await?
            {
                let _ = tx.send(action_progress_message(
                    "saved settings changed: recreating the container",
                ));
                docker.remove(&name).await?;
                docker.create_server(&profile, &paths).await?;
                recreated = true;
            }
            if action == "start" && !recreated {
                docker.sync_addons_for_profile(&profile, &paths).await?;
            }
            let mut note = String::new();
            match action {
                "start" | "restart" => {
                    if action == "restart" && !recreated {
                        docker.stop(&name).await?;
                        docker.sync_addons_for_profile(&profile, &paths).await?;
                    }
                    let ptx = tx.clone();
                    let report = docker
                        .ensure_online(&profile, &paths, docker::ONLINE_TIMEOUT, move |msg| {
                            let _ = ptx.send(action_progress_message(msg));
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
                    let game_running = docker
                        .state(&name)
                        .await
                        .map(|state| state == "running")
                        .unwrap_or(false);
                    if playit::should_start_for_container(&profile, game_running) {
                        match docker.ensure_playit(&profile).await {
                            Ok(()) => note.push_str(", internet tunnel online"),
                            Err(error) => {
                                note.push_str(&format!(", internet tunnel failed: {error}"))
                            }
                        }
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
        if let Err(error) = serverbox_core::docker::ensure_map_installed(&self.profile, &self.paths)
        {
            self.status = format!("Cannot create the server: {error}");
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
            let _ = docker.remove_playit(&profile).await;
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
                    let _ = ptx.send(action_progress_message(msg));
                })
                .await?;
            let mut tunnel = String::new();
            let game_running = docker
                .state(&profile.container_name)
                .await
                .map(|state| state == "running")
                .unwrap_or(false);
            if playit::should_start_for_container(&profile, game_running) {
                match docker.ensure_playit(&profile).await {
                    Ok(()) => tunnel.push_str(", internet tunnel online"),
                    Err(error) => tunnel.push_str(&format!(", internet tunnel failed: {error}")),
                }
            }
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
                    "created container {id} ({report}, initialization failed: {error}{tunnel})"
                ));
            }
            Ok(format!("created container {id} ({report}{tunnel})"))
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

    /// Persist only the playit fields: this must never recreate the container
    /// or touch the game config.
    fn save_playit_settings(&mut self) -> Result<()> {
        self.paths.save_profile(&self.profile)?;
        self.saved_profile.playit_secret = self.profile.playit_secret.clone();
        self.saved_profile.playit_enabled = self.profile.playit_enabled;
        Ok(())
    }

    fn playit_apply_key(&mut self, key: &str) {
        let key = key.trim();
        if !playit::secret_looks_valid(key) {
            self.status =
                "Error: that is not a playit agent key (the key is a long hex string)".to_string();
            return;
        }
        self.profile.playit_secret = key.to_string();
        self.profile.playit_enabled = true;
        self.playit_key_edit.clear();
        self.playit_tunnel_problem = None;
        self.playit_plan = None;
        match self.save_playit_settings() {
            Ok(()) => {
                self.playit_fetch_error.clear();
                self.status =
                    "playit key saved. Create the Left 4 Dead 2 tunnel in playit.gg once, then start the server."
                        .to_string();
                if self.snapshot.state == "running" {
                    self.playit_start();
                } else {
                    self.playit_refresh();
                }
            }
            Err(error) => self.status = format!("Error: {error}"),
        }
    }

    fn playit_connect(&mut self) {
        if self.playit_claim.is_some() {
            return;
        }
        let code = match playit::generate_claim_code() {
            Ok(code) => code,
            Err(error) => {
                self.status = format!("Error: {error}");
                return;
            }
        };
        let url = match playit::claim_url(&code) {
            Ok(url) => url,
            Err(error) => {
                self.status = format!("Error: {error}");
                return;
            }
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let profile_id = self.profile.id.clone();
        self.playit_claim = Some(PlayitClaim {
            url: url.clone(),
            status: "Opening the playit page…".to_string(),
            cancel: cancel.clone(),
        });
        let tx = self.tx.clone();
        let repaint = self.repaint.clone();
        self.runtime.spawn(async move {
            let _ = tx.send(format!("[playit-url] {profile_id} {url}"));
            let progress_tx = tx.clone();
            let progress_id = profile_id.clone();
            let progress_repaint = repaint.clone();
            let result = playit::wait_for_claim(&code, &cancel, move |message| {
                let _ = progress_tx.send(format!("[playit-progress] {progress_id} {message}"));
                if let Some(ctx) = &progress_repaint {
                    ctx.request_repaint();
                }
            })
            .await;
            let message = match result {
                Ok(secret) => format!("[playit-secret] {profile_id} {secret}"),
                Err(_) if cancel.load(Ordering::SeqCst) => {
                    format!("[playit-cancelled] {profile_id}")
                }
                Err(error) => format!("[playit-error] {profile_id} {error}"),
            };
            let _ = tx.send(message);
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
        });
    }

    fn playit_cancel_claim(&mut self) {
        if let Some(claim) = &self.playit_claim {
            claim.cancel.store(true, Ordering::SeqCst);
        }
        self.playit_claim = None;
        self.status = "playit setup cancelled".to_string();
    }

    fn playit_start(&mut self) {
        if self.pending_action.is_some() {
            self.status = "Another action is already running".to_string();
            return;
        }
        if !playit::secret_looks_valid(&self.profile.playit_secret) {
            self.status = "Connect playit.gg before starting the tunnel".to_string();
            return;
        }
        if self.snapshot.state != "running" {
            self.status = "Start the server before starting the tunnel".to_string();
            return;
        }
        self.pending_action = Some("playit-start".to_string());
        if let Some(ctx) = &self.repaint {
            ctx.request_repaint();
        }
        let profile = self.profile.clone();
        self.dispatch("playit-start", async move {
            let docker = DockerClient::connect()?;
            docker.ensure_playit(&profile).await?;
            Ok("internet tunnel started".to_string())
        });
    }

    fn playit_stop(&mut self) {
        if self.pending_action.is_some() {
            self.status = "Another action is already running".to_string();
            return;
        }
        self.pending_action = Some("playit-stop".to_string());
        if let Some(ctx) = &self.repaint {
            ctx.request_repaint();
        }
        let profile = self.profile.clone();
        self.dispatch("playit-stop", async move {
            let docker = DockerClient::connect()?;
            docker.remove_playit(&profile).await?;
            Ok("internet tunnel stopped".to_string())
        });
    }

    /// Toggle the optional playit mode. The key is kept when it is turned off,
    /// so the user can re-enable it without another browser approval.
    fn set_playit_enabled(&mut self, enabled: bool) {
        if self.profile.playit_enabled == enabled {
            return;
        }
        if enabled && !playit::secret_looks_valid(&self.profile.playit_secret) {
            self.tab = Tab::Internet;
            self.status = "Connect playit.gg before enabling it".to_string();
            return;
        }
        self.profile.playit_enabled = enabled;
        if let Err(error) = self.save_playit_settings() {
            self.status = format!("Error: {error}");
            return;
        }
        if enabled {
            if self.snapshot.state == "running" {
                self.playit_start();
            } else {
                self.playit_refresh();
            }
        } else {
            self.playit_tunnel_problem = None;
            if self.pending_action.is_none() {
                self.playit_stop();
            }
        }
    }

    fn playit_disconnect(&mut self) {
        if self.pending_action.is_some() {
            self.status = "Another action is already running".to_string();
            return;
        }
        self.profile.playit_secret.clear();
        self.profile.playit_enabled = false;
        self.playit_address = None;
        self.playit_tunnel_problem = None;
        self.playit_plan = None;
        self.playit_key_edit.clear();
        if let Err(error) = self.save_playit_settings() {
            self.status = format!("Error: {error}");
        }
        self.pending_action = Some("playit-disconnect".to_string());
        let profile = self.profile.clone();
        self.dispatch("playit-disconnect", async move {
            let docker = DockerClient::connect()?;
            docker.remove_playit(&profile).await?;
            Ok("playit disconnected".to_string())
        });
    }

    /// Ask playit which public address belongs to this agent. The address is
    /// already fixed once the tunnel exists, so a slow or offline call only
    /// leaves the previous value in place.
    fn playit_refresh(&mut self) {
        if !playit::secret_looks_valid(&self.profile.playit_secret) {
            self.playit_address = None;
            self.playit_tunnel_problem = None;
            self.playit_plan = None;
            return;
        }
        if self.playit_fetch_in_flight.swap(true, Ordering::SeqCst) {
            return;
        }
        self.last_playit_fetch = Instant::now();
        let secret = self.profile.playit_secret.clone();
        let expected_port = self.profile.port;
        let tx = self.tx.clone();
        let repaint = self.repaint.clone();
        let in_flight = self.playit_fetch_in_flight.clone();
        self.runtime.spawn(async move {
            let result =
                tokio::time::timeout(Duration::from_secs(8), playit::fetch_status(&secret)).await;
            let message = match result {
                Ok(Ok(status)) => {
                    let _ = tx.send(if status.has_premium {
                        "[playit-plan] premium".to_string()
                    } else {
                        "[playit-plan] free".to_string()
                    });
                    match playit::preferred_tunnel(&status.tunnels) {
                        Some(tunnel) => {
                            // playit also publishes an AAAA record; the L4D2
                            // client may try IPv6 first and never fall back. Give
                            // it the A record so Copy always produces a working
                            // address. DNS can block, so keep it off the runtime.
                            let host_address = tunnel.address.clone();
                            let fallback = tunnel.address.clone();
                            let public = tokio::task::spawn_blocking(move || {
                                playit::ipv4_address(&host_address)
                            })
                            .await
                            .ok()
                            .flatten()
                            .unwrap_or(fallback);
                            let address = format!("[playit-address] {public}");
                            match playit::tunnel_target_problem(tunnel, expected_port) {
                                Some(problem) => {
                                    let _ = tx.send(address);
                                    format!("[playit-tunnel-problem] {problem}")
                                }
                                None => {
                                    let _ = tx.send(address);
                                    "[playit-tunnel-ok]".to_string()
                                }
                            }
                        }
                        None => "[playit-no-tunnel]".to_string(),
                    }
                }
                Ok(Err(error)) => format!("[playit-fetch-error] {error}"),
                Err(_) => "[playit-fetch-error] playit did not answer".to_string(),
            };
            let _ = tx.send(message);
            in_flight.store(false, Ordering::SeqCst);
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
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
            let _ = docker.remove_playit(&profile).await;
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
            let mut tunnel = String::new();
            let game_running = docker
                .state(&profile.container_name)
                .await
                .map(|state| state == "running")
                .unwrap_or(false);
            if playit::should_start_for_container(&profile, game_running) {
                match docker.ensure_playit(&profile).await {
                    Ok(()) => tunnel.push_str(", internet tunnel online"),
                    Err(error) => tunnel.push_str(&format!(", internet tunnel failed: {error}")),
                }
            }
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
                Ok(()) => Ok(format!("recreated and started container {id}{tunnel}")),
                Err(error) => Ok(format!(
                    "recreated and started container {id} (initialization failed: {error}{tunnel})"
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
        if let Some(claim) = &self.playit_claim {
            claim.cancel.store(true, Ordering::SeqCst);
        }
        self.playit_claim = None;
        self.playit_address = None;
        self.playit_tunnel_problem = None;
        self.playit_plan = None;
        self.playit_key_edit.clear();
        self.playit_fetch_error.clear();
        self.last_playit_fetch = Instant::now() - Duration::from_secs(30);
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
        if let Err(error) = config::ensure_tick_preset(&self.paths, &mut profile, tick) {
            self.report_error("cannot ensure tick preset", error);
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
        self.sync_campaign_indices();
        self.snapshot = Snapshot::default();
        self.refresh_config_files();
        self.sync_profile_from_cfg();
        self.refresh_server_addons();
        self.refresh_campaigns();
        self.snapshot_gate.invalidate(Instant::now());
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
                let tick_changed = old.tickrate != self.profile.tickrate
                    || old.extra_args != self.profile.extra_args;
                let recreate_needed = !self.snapshot.created
                    || old.container_name != self.profile.container_name
                    || old.port != self.profile.port
                    || old.map != self.profile.map
                    || old.game_mode != self.profile.game_mode
                    || old.difficulty != self.profile.difficulty
                    || old.max_players != self.profile.max_players
                    || old.rcon_password != self.profile.rcon_password
                    || old.steam_group != self.profile.steam_group
                    || old.disk_gb != self.profile.disk_gb
                    || old.cpu_cores != self.profile.cpu_cores
                    || old.cpu_set != self.profile.cpu_set
                    || old.gslt != self.profile.gslt
                    || old_image != self.config.image;
                let docker_update_needed = old.memory_mb != self.profile.memory_mb;
                let live_rcon_needed = old.hostname != self.profile.hostname
                    || old.motd_enabled != self.profile.motd_enabled;
                self.saved_profile = self.profile.clone();
                let running = self.snapshot.state == "running";
                if tick_changed && self.snapshot.created && running {
                    // Do not recreate a running server just because the tick
                    // preset changed: show a restart prompt on the Overview.
                    self.restart_required = true;
                    self.status =
                        "Preset saved. Restart the server on the Overview to apply it.".to_string();
                } else if should_auto_recreate(self.snapshot.created, running, recreate_needed) {
                    self.recreate_docker_container();
                } else if self.snapshot.created && recreate_needed {
                    // Saving while the server is stopped must not start it and
                    // must not nag about starting it; the next Start recreates
                    // the container from the saved command.
                    self.status = "Settings saved".to_string();
                } else if self.snapshot.created && docker_update_needed {
                    self.apply_resources_live();
                    if live_rcon_needed {
                        self.apply_live_rcon();
                    }
                } else if self.snapshot.created && running && live_rcon_needed {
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
            if let Some(url) = claim_payload(&message, "[playit-url] ", &self.profile.id) {
                open_url(self, url);
                continue;
            }
            if let Some(body) = claim_payload(&message, "[playit-progress] ", &self.profile.id) {
                if let Some(claim) = &mut self.playit_claim {
                    claim.status = body.to_string();
                }
                self.status = format!("playit: {body}");
                continue;
            }
            if let Some(secret) = claim_payload(&message, "[playit-secret] ", &self.profile.id) {
                self.playit_claim = None;
                self.playit_apply_key(secret);
                continue;
            }
            if claim_payload(&message, "[playit-cancelled] ", &self.profile.id).is_some() {
                self.playit_claim = None;
                self.status = "playit setup cancelled".to_string();
                continue;
            }
            if let Some(error) = claim_payload(&message, "[playit-error] ", &self.profile.id) {
                self.playit_claim = None;
                self.status = format!("Error: playit setup failed: {error}");
                continue;
            }
            if let Some(plan) = message.strip_prefix("[playit-plan] ") {
                self.playit_plan = Some(plan.trim() == "premium");
                continue;
            }
            if let Some(address) = message.strip_prefix("[playit-address] ") {
                self.playit_address = Some(address.to_string());
                self.playit_fetch_error.clear();
                if let Some(ctx) = &self.repaint {
                    ctx.request_repaint();
                }
                continue;
            }
            if message.starts_with("[playit-no-tunnel]") {
                self.playit_address = None;
                self.playit_tunnel_problem = None;
                self.playit_fetch_error.clear();
                continue;
            }
            if message.starts_with("[playit-tunnel-ok]") {
                self.playit_tunnel_problem = None;
                continue;
            }
            if let Some(problem) = message.strip_prefix("[playit-tunnel-problem] ") {
                self.playit_tunnel_problem = Some(problem.to_string());
                if let Some(ctx) = &self.repaint {
                    ctx.request_repaint();
                }
                continue;
            }
            if let Some(error) = message.strip_prefix("[playit-fetch-error] ") {
                self.playit_fetch_error = error.to_string();
                continue;
            }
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
            if let Some(body) = message.strip_prefix("[progress] ") {
                self.status = body.to_string();
                continue;
            }
            if let Some((label, body)) =
                parse_action_completion(self.pending_action.as_deref(), &message)
            {
                self.pending_action = None;
                // Refresh the state once the action finishes, even on a page
                // without periodic statistics.
                self.last_snapshot = Instant::now() - Duration::from_secs(10);
                self.last_playit_fetch = Instant::now() - Duration::from_secs(30);
                if label == "data-dir"
                    && let Some(root) = body.trim().strip_prefix("OK ")
                {
                    self.paths = AppPaths {
                        root: PathBuf::from(root),
                    };
                    self.addon_titles = self.paths.load_titles();
                    self.refresh_config_files();
                    self.refresh_server_addons();
                    self.refresh_local_addons();
                    self.refresh_campaigns();
                    self.refresh_motd_images();
                    self.status = format!(
                        "[data-dir] Data folder moved to {}; the server container will be recreated on the next start",
                        self.paths.root.display()
                    );
                }
                if matches!(label, "start" | "restart" | "create" | "recreate")
                    && !message.contains("Error:")
                {
                    self.restart_required = false;
                }
                if matches!(label, "start" | "restart" | "create" | "recreate") {
                    self.refresh_campaigns();
                }
                if matches!(label, "start" | "restart") {
                    self.addons_restart_notice = false;
                }
                if !message.contains("Error:")
                    && matches!(
                        label,
                        "start" | "restart" | "create" | "recreate" | "playit-start"
                    )
                {
                    // The relay address is public information but playit only
                    // returns it over the API; refresh right after the action
                    // instead of waiting for the slow periodic poll.
                    self.last_playit_fetch = Instant::now() - Duration::from_secs(30);
                    self.playit_refresh();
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
            } else if !message.starts_with("[data-dir] OK ") {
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
            // Never replace the saved map just because the scan did not list
            // it: custom campaigns are often incomplete in the VPK directory.
            // `sync_campaign_indices` adds a synthetic chapter instead, so the
            // selectors show the real map instead of the first official one.
            self.sync_campaign_indices();
        }
        while let Ok(snapshot) = self.srx.try_recv() {
            if !self.snapshot_gate.accept(snapshot.epoch, Instant::now()) {
                continue;
            }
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
            self.refresh_campaigns();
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
        // Only installed campaigns count. A saved map that is no longer in the
        // server addons must not be invented as a selectable campaign.
        let (campaign_index, chapter_index) =
            catalog::campaign_chapter_for_map(&self.campaigns, &map).unwrap_or((NO_CAMPAIGN, 0));
        self.campaign_index = campaign_index;
        self.chapter_index = chapter_index;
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
        let ids =
            unresolved_workshop_ids(&self.server_addons, &self.local_addons, &self.addon_titles);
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
        self.install_100tick_total = 9;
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
                    "100 tick components installed: {}, {}, {}, {}, {}, {}, {}. Restart the server to load them.",
                    r.metamod,
                    r.sourcemod,
                    r.l4dtoolz,
                    r.vomit_fix,
                    r.tickrate_fixes,
                    r.npc_manager,
                    r.crash_fix
                ),
                Err(error) => format!("Error: {error}"),
            };
            let _ = tx.send(format!("[tickrate] {message}"));
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
        });
    }

    fn remove_100tick_components(&mut self) {
        if self.install_100tick_active {
            return;
        }
        match serverbox_core::tickrate::remove_100tick_components(&self.paths, &self.profile.id) {
            Ok(()) => {
                self.profile.tickrate = 30;
                self.profile.extra_args = config::set_tickrate_arg(&self.profile.extra_args, 30);
                self.save_profile();
                self.refresh_config_files();
                self.status = "100 tick components removed; preset reset to 30 tick.".to_string();
            }
            Err(error) => self.report_error("cannot remove 100 tick components", error),
        }
    }

    fn stage_tickrate_preset(&mut self, tick: u8) {
        let old_text = self.saved_config_text.clone();
        self.profile.tickrate = tick;
        self.profile.extra_args = config::set_tickrate_arg(&self.profile.extra_args, tick);
        let tick = self.profile.tickrate;
        if let Err(error) = config::apply_tick_preset(&self.paths, &mut self.profile, tick) {
            self.report_error("cannot apply tick preset", error);
            return;
        }
        self.refresh_config_files();
        // A preset rewrites server.cfg, so light up the Save buttons for the
        // user to review/save it instead of silently showing "saved".
        self.saved_config_text = old_text;
        self.dirty.insert("config".to_string());
        self.dirty.insert("args".to_string());
        if self.snapshot.created && self.snapshot.tickrate != Some(tick) {
            self.restart_required = true;
        }
        self.status = format!("{tick} tick preset applied");
    }

    fn refresh_config_files(&mut self) {
        if let Err(error) = config::ensure_managed_cfg_lines(&self.paths, &self.profile) {
            self.report_error("cannot restore server.cfg settings", error);
        }
        let tick = self.profile.tickrate;
        if let Err(error) = config::ensure_tick_preset(&self.paths, &mut self.profile, tick) {
            self.report_error("cannot ensure tick preset", error);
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
        if !self.dirty.contains("config") {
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
            self.saved_config_text = self.config_text.clone();
        }
        if !self.dirty.contains("motd") {
            match config::read_text(&self.paths.cfg_dir(&self.profile.id).join("motd.txt")) {
                Ok(text) => self.motd_text = text,
                Err(error) => self.report_error("cannot read MOTD", error),
            }
            self.saved_motd_text = self.motd_text.clone();
        }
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
        let prefix = self.motd_image_prefix();
        let Some(src) = motd_image_src(&prefix, name) else {
            self.status = "MOTD images need an http:// or https:// URL".to_string();
            return;
        };
        self.motd_text.push_str(&format!(
            "\n<img src=\"{src}\" style=\"max-width:100%;height:auto;\">\n"
        ));
        self.dirty.insert("motd".to_string());
    }

    fn motd_image_prefix(&self) -> String {
        let trimmed = self.motd_image_url_prefix.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            default_motd_image_prefix()
        } else {
            trimmed.to_string()
        }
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
        let text = config::ensure_motd_charset(&self.motd_text);
        match config::write_text(&path, &text) {
            Ok(()) => {
                self.motd_text = text.clone();
                self.saved_motd_text = text;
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
        let selected = self.config_selected.clone();
        let is_cfg = selected.to_ascii_lowercase().ends_with(".cfg");
        self.dispatch("config", async move {
            docker.sync_addons_for_profile(&profile, &paths).await?;
            if is_cfg {
                rcon::command(
                    "127.0.0.1",
                    profile.port,
                    &profile.rcon_password,
                    &format!("exec {selected}"),
                )
                .await?;
                Ok("Config saved and applied live".to_string())
            } else {
                Ok("Config saved".to_string())
            }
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
                || p.gslt != s.gslt
                || p.port != s.port,
        );
        set_dirty(
            &mut self.dirty,
            "resources",
            p.memory_mb != s.memory_mb
                || p.cpu_cores != s.cpu_cores
                || p.cpu_set != s.cpu_set
                || p.disk_gb != s.disk_gb,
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
            ui.colored_label(SUCCESS, "Saved!");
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

    /// Deleting from the host folder is not enough: the engine mounts a
    /// separate Docker volume, so the same files must leave it now. Otherwise
    /// the GUI says "deleted" while the server still has the addon.
    fn remove_addons_from_engine_volume(&mut self, names: Vec<String>, all: bool) {
        if names.is_empty() || !self.docker_ok || !self.snapshot.created {
            return;
        }
        if self.pending_action.is_some() {
            // A start/stop is in flight; that flow re-mirrors the volume.
            return;
        }
        self.pending_action = Some("remove-addons".to_string());
        let count = names.len();
        let profile = self.profile.clone();
        let paths = self.paths.clone();
        self.dispatch("remove-addons", async move {
            let docker = DockerClient::connect()?;
            docker
                .remove_addons_from_volume_for_profile(&profile, &paths, &names, all)
                .await?;
            Ok(format!("removed {count} addons from the server"))
        });
    }

    fn install_paths(&mut self, paths: Vec<PathBuf>) {
        if !paths.is_empty() {
            self.addons_restart_notice = true;
        }
        let target = self.paths.addons_dir(&self.profile.id);
        for path in paths {
            let target = target.clone();
            self.dispatch("install", async move {
                let name =
                    tokio::task::spawn_blocking(move || addons::install_addon(&path, &target))
                        .await
                        .map_err(|error| Error::Other(format!("install task failed: {error}")))??;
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

    fn app_icon_texture(&mut self, ctx: &egui::Context) -> Option<egui::TextureHandle> {
        if let Some(texture) = self.textures.get("app:icon") {
            return Some(texture.clone());
        }
        let icon = window_icon()?;
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [icon.width as usize, icon.height as usize],
            &icon.rgba,
        );
        let texture = ctx.load_texture("app:icon", image, egui::TextureOptions::LINEAR);
        self.textures
            .insert("app:icon".to_string(), texture.clone());
        Some(texture)
    }

    fn map_preview(&mut self, ui: &mut egui::Ui, map: &str) {
        let side = 112.0;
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
        painter.rect_filled(rect, 8.0, egui::Color32::from_rgb(r, g, b));
        let font = ui.style().text_styles[&egui::TextStyle::Small].clone();
        let name = if map.is_empty() {
            "No installed map".to_string()
        } else if map.chars().count() > 14 {
            format!("{}…", map.chars().take(13).collect::<String>())
        } else {
            map.to_string()
        };
        painter.text(
            egui::pos2(rect.left() + 8.0, rect.top() + 7.0),
            egui::Align2::LEFT_TOP,
            "MAP",
            font.clone(),
            egui::Color32::from_white_alpha(150),
        );
        painter.text(
            egui::pos2(rect.left() + 8.0, rect.bottom() - 7.0),
            egui::Align2::LEFT_BOTTOM,
            name,
            font,
            egui::Color32::WHITE,
        );
    }

    fn addon_icon(&mut self, ui: &mut egui::Ui, name: &str) {
        let size = egui::vec2(22.0, 22.0);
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
        ui.columns(2, |columns| {
            let campaigns: Vec<(usize, String)> = self
                .campaigns
                .iter()
                .enumerate()
                .map(|(i, c)| (i, c.title.clone()))
                .collect();
            let selected = campaigns
                .get(self.campaign_index)
                .map(|c| c.1.clone())
                .unwrap_or_else(|| {
                    if campaigns.is_empty() {
                        "No installed maps".to_string()
                    } else {
                        "Select an installed map".to_string()
                    }
                });
            labeled_field(&mut columns[0], "Campaign", |ui| {
                egui::ComboBox::from_id_salt("campaign")
                    .width(ui.available_width())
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
            });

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
                .unwrap_or_else(|| {
                    if chapters.is_empty() {
                        "No chapters".to_string()
                    } else {
                        "Select a chapter".to_string()
                    }
                });
            labeled_field(&mut columns[1], "Chapter", |ui| {
                egui::ComboBox::from_id_salt("chapter")
                    .width(ui.available_width())
                    .selected_text(selected)
                    .show_ui(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(260.0)
                            .show(ui, |ui| {
                                for (index, _, label) in chapters {
                                    if ui
                                        .selectable_value(&mut self.chapter_index, index, label)
                                        .changed()
                                    {
                                        self.dirty.insert("quick".to_string());
                                    }
                                }
                            });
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
    }

    fn mode_difficulty_row(&mut self, ui: &mut egui::Ui) {
        ui.columns(3, |columns| {
            let modes = self.mode_options.clone();
            labeled_field(&mut columns[0], "Mode", |ui| {
                egui::ComboBox::from_id_salt("mode")
                    .width(ui.available_width())
                    .selected_text(mode_label(&self.profile.game_mode))
                    .show_ui(ui, |ui| {
                        for mode in modes {
                            if ui
                                .selectable_value(
                                    &mut self.profile.game_mode,
                                    mode.clone(),
                                    mode_label(&mode),
                                )
                                .changed()
                            {
                                self.refresh_campaigns();
                                self.dirty.insert("quick".to_string());
                            }
                        }
                    });
            });

            let allowed = catalog::difficulty_allowed(&self.profile.game_mode);
            let difficulties = self.difficulty_options.clone();
            labeled_field(&mut columns[1], "Difficulty", |ui| {
                ui.add_enabled_ui(allowed, |ui| {
                    egui::ComboBox::from_id_salt("difficulty")
                        .width(ui.available_width())
                        .selected_text(if allowed {
                            difficulty_label(&self.profile.difficulty)
                        } else {
                            "n/a".to_string()
                        })
                        .show_ui(ui, |ui| {
                            for difficulty in difficulties {
                                if ui
                                    .selectable_value(
                                        &mut self.profile.difficulty,
                                        difficulty.clone(),
                                        difficulty_label(&difficulty),
                                    )
                                    .changed()
                                {
                                    self.dirty.insert("quick".to_string());
                                }
                            }
                        });
                });
            });

            labeled_field(&mut columns[2], "Max players", |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.players_edit)
                        .desired_width(ui.available_width()),
                )
                .on_hover_text("Maximum number of players on this server");
                let parsed = self.players_edit.trim().parse::<u8>().ok();
                if let Some(value) = parsed
                    && value >= 1
                    && self.profile.max_players != value
                {
                    self.profile.max_players = value;
                    self.dirty.insert("quick".to_string());
                }
            });
        });
    }

    /// One plain-language card at the top of the Overview: what is happening,
    /// the address players use, and the single action a user needs next.
    fn connection_card(&mut self, ui: &mut egui::Ui) {
        let running = self.snapshot.state == "running";
        let created = self.snapshot.created;
        let loading = self
            .snapshot_gate
            .loading(self.docker_ok, self.pending_action.is_some());
        let slow_loading = self
            .snapshot_gate
            .timed_out(Instant::now(), Duration::from_secs(12));
        let map_ready = catalog::map_available_in_addons(
            &self.profile.map,
            &self.paths.addons_dir(&self.profile.id),
        );
        let busy_label = self.pending_action.as_deref().map(action_status);
        let playit_live = self.playit_live();
        let (lan_address, playit_address) = overview_addresses(
            &self.ip,
            self.profile.port,
            playit_live,
            self.playit_address.as_deref(),
        );
        let (title, subtitle, color) = if loading {
            (
                "Loading server state".to_string(),
                if slow_loading {
                    "Docker is taking longer than usual. Retry if this continues.".to_string()
                } else {
                    "Waiting for a fresh snapshot after the window was in the background."
                        .to_string()
                },
                MUTED,
            )
        } else if let Some(label) = busy_label {
            (
                label.to_string(),
                "Waiting for Docker to finish. Other actions are disabled until then.".to_string(),
                WARNING,
            )
        } else if !self.docker_ok {
            (
                "Docker is not running".to_string(),
                "Start Docker Desktop once. ServerBox keeps everything else ready.".to_string(),
                DANGER,
            )
        } else if !self.snapshot_ready {
            (
                "Looking for an existing container…".to_string(),
                "Docker is still starting up; checking what is already installed.".to_string(),
                MUTED,
            )
        } else if !self.snapshot.scan_ok {
            (
                "Server state unavailable".to_string(),
                "Docker did not answer in time. Retry to read the real server state.".to_string(),
                WARNING,
            )
        } else if !created {
            (
                "Server is not set up yet".to_string(),
                "One click creates the container with the 100 tick setup already applied."
                    .to_string(),
                WARNING,
            )
        } else if running && self.snapshot.query.map.is_none() {
            (
                "Waiting for Steam…".to_string(),
                "The server process is up. Steam has to accept its login before the map loads."
                    .to_string(),
                WARNING,
            )
        } else if running {
            (
                "Server is running — ready to play".to_string(),
                "Players can connect now.".to_string(),
                SUCCESS,
            )
        } else {
            (
                "Server is stopped".to_string(),
                "Start it to play. The map, 100 tick and player count are already saved."
                    .to_string(),
                WARNING,
            )
        };

        egui::Frame::default()
            .fill(ui.visuals().faint_bg_color)
            .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
            .corner_radius(egui::CornerRadius::same(12))
            .inner_margin(egui::Margin::symmetric(18, 16))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    status_dot(ui, color, 13.0);
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.label(egui::RichText::new(title).size(19.0).strong().color(color));
                        ui.add(
                            egui::Label::new(egui::RichText::new(subtitle).size(12.5).color(MUTED))
                                .wrap(),
                        );
                        if !loading {
                            ui.add_space(6.0);
                            ui.horizontal_top(|ui| {
                                ui.vertical(|ui| {
                                    address_grid(
                                        ui,
                                        &lan_address,
                                        self.snapshot.lan_ping_ms,
                                        playit_address
                                            .as_deref()
                                            .map(|address| (address, self.snapshot.playit_ping_ms)),
                                    );
                                });
                                ui.add_space(10.0);
                                if ui
                                    .add_enabled(!self.busy(), egui::Button::new("Change port"))
                                    .on_hover_text(
                                        "Change the published game port. 27015 is reserved for the L4D2 client.",
                                    )
                                    .clicked()
                                {
                                    self.port_popup = true;
                                    self.port_edit = self.profile.port.to_string();
                                }
                            });
                        }
                    });

                    right_aligned(ui, |ui| {
                        if !self.docker_ok {
                            if ui.button("Retry").clicked() {
                                self.check_docker();
                            }
                            ui.add_space(6.0);
                            if ui.button("Start Docker Desktop").clicked() {
                                match docker::launch_desktop() {
                                    Ok(()) => {
                                        self.status = "Docker Desktop is starting...".to_string()
                                    }
                                    Err(error) => self.status = format!("Error: {error}"),
                                }
                            }
                        } else if loading {
                            ui.label(egui::RichText::new("Loading…").color(MUTED));
                            if slow_loading && ui.button("Retry").clicked() {
                                self.retry_snapshot();
                            }
                        } else if let Some(label) = busy_label {
                            ui.label(egui::RichText::new(label).color(WARNING));
                        } else if !self.snapshot_ready {
                            ui.label(egui::RichText::new("Checking…").color(MUTED));
                        } else if !self.snapshot.scan_ok {
                            if ui.button("Retry").clicked() {
                                self.retry_snapshot();
                            }
                        } else if !created {
                            if ui
                                .add_enabled(map_ready, primary_button("Create and start"))
                                .on_disabled_hover_text(
                                    "The saved map is not installed. Pick another map in Quick settings or add the campaign in Addons.",
                                )
                                .clicked()
                            {
                                self.create_docker_container();
                            }
                        } else if running {
                            if ui.button("Stop").clicked() {
                                self.docker_action("stop", "stop");
                            }
                        } else if ui
                            .add_enabled(map_ready, primary_button("Start server"))
                            .on_disabled_hover_text(
                                "The saved map is not installed. Pick another map in Quick settings or add the campaign in Addons.",
                            )
                            .clicked()
                        {
                            self.docker_action("start", "start");
                        }
                    });
                });
            });
    }

    fn dashboard(&mut self, ui: &mut egui::Ui) {
        page_scope(ui, |ui| {
            page_header(
                ui,
                &self.profile.hostname,
                "Your Left 4 Dead 2 dedicated server at a glance.",
            );
            self.connection_card(ui);
            let loading = self.snapshot_ui_loading();
            let map_ready = catalog::map_available_in_addons(
                &self.profile.map,
                &self.paths.addons_dir(&self.profile.id),
            );
            if !map_ready {
                let text = format!(
                    "Saved map '{}' is missing from server addons. Pick an installed map or add the campaign.",
                    self.profile.map
                );
                if notice_action_card(
                    ui,
                    WARNING,
                    "Map is not installed",
                    &text,
                    "Open Addons",
                    true,
                    "Open the Addons tab to add the campaign or choose another map.",
                ) {
                    self.tab = Tab::Addons;
                }
            }
            if !loading
                && restart_prompt_visible(
                    self.snapshot.created,
                    self.snapshot.state == "running",
                    self.restart_required,
                )
                && notice_action_card(
                    ui,
                    WARNING,
                    "Restart required",
                    "Saved tick preset and settings are waiting for a server restart.",
                    "Restart server",
                    !self.busy() && map_ready,
                    "Restart the server to apply the saved settings. The saved map must be installed.",
                )
            {
                self.docker_action("restart", "restart");
            }
            if !loading
                && self.snapshot.state == "running"
                && self.snapshot.query.map.is_some()
                && let Some(actual) = self.snapshot.tickrate
                && actual != self.profile.tickrate
            {
                let expected = self.profile.tickrate;
                if notice_action_card(
                    ui,
                    WARNING,
                    &format!(
                        "Tickrate mismatch: {expected} tick configured, {actual} tick running"
                    ),
                    "The tickrate is a launch option; recreate the container to apply it.",
                    "Recreate now",
                    !self.busy(),
                    "Delete and recreate the container with the saved tickrate.",
                ) {
                    self.recreate_docker_container();
                }
            }
            if self.pull_active || self.pull_total > 0 {
                let fraction = if self.pull_total == 0 {
                    0.0
                } else {
                    self.pull_current as f32 / self.pull_total as f32
                };
                ui.add(egui::ProgressBar::new(fraction).text(format!(
                    "Downloading image: {} MB / {} MB {}",
                    self.pull_current / 1_000_000,
                    self.pull_total / 1_000_000,
                    self.pull_speed
                )));
                ui.add_space(4.0);
            }
            if !loading
                && let Some((current, total)) = self.snapshot.install
                && current < total
            {
                ui.add(
                    egui::ProgressBar::new(current as f32 / total as f32).text(format!(
                        "Installing server: {} / {} MB",
                        current / 1000,
                        total / 1000
                    )),
                );
                ui.add_space(4.0);
            }
            if !loading
                && self.snapshot.state == "running"
                && self.snapshot.query.map.is_none()
                && self.snapshot.steam_stall
            {
                notice_card(
                    ui,
                    WARNING,
                    "Waiting for Steam - nothing is downloading",
                    "The server process is up, but Steam has not finished its login yet, so the map cannot load. This can take a few minutes; restarting Docker Desktop is the only manual step we have tested.",
                );
            }
            ui.add_space(6.0);
            self.metrics_row(ui);
            ui.add_space(10.0);
            self.quick_settings_card(ui);
        });
    }

    /// Four equal tiles: players, tickrate, CPU and RAM.
    fn metrics_row(&mut self, ui: &mut egui::Ui) {
        let gap = 8.0;
        let width = ((ui.available_width() - gap * 3.0) / 4.0).floor();
        let loading = self.snapshot_ui_loading();
        let players = if loading {
            "…".to_string()
        } else {
            format!(
                "{}/{}",
                self.snapshot.query.players.unwrap_or(0),
                self.profile.max_players
            )
        };
        // Show the cvar the server actually runs with. The value in the
        // client's net_graph can read 101-105 because it is measured with
        // timing jitter, not because the tickrate changed.
        let tickrate = if loading {
            "…".to_string()
        } else {
            self.snapshot
                .tickrate
                .unwrap_or(self.profile.tickrate)
                .to_string()
        };
        let cpu = if loading {
            "…".to_string()
        } else {
            cpu_label(self.snapshot.resources.cpu_percent)
        };
        let ram = if loading {
            "…".to_string()
        } else {
            memory_label(
                self.snapshot.resources.memory_mb,
                self.snapshot.resources.memory_limit_mb,
                self.profile.memory_mb,
            )
        };
        ui.horizontal(|ui| {
            stat_tile(ui, width, "Players", &players, SUCCESS);
            stat_tile(ui, width, "Tickrate", &tickrate, ACCENT).on_hover_text(
                "The tickrate the server runs with (sv_tickrate). The client's net_graph can show 101-105 because it measures timing jitter, not a different tickrate.",
            );
            stat_tile(ui, width, "CPU", &cpu, MUTED).on_hover_text(
                "Share of the CPU threads allocated to this server. 100% means every allocated thread is busy; one full thread out of four shows 25%.",
            );
            stat_tile(ui, width, "RAM", &ram, MUTED).on_hover_text(
                "Memory used by the container, excluding reclaimable page cache, out of the allocated limit.",
            );
        });
    }

    fn quick_settings_card(&mut self, ui: &mut egui::Ui) {
        let loading = self.snapshot_ui_loading();
        card(ui, |ui| {
            section_label(ui, "Quick settings");
            ui.add_space(8.0);
            if !loading
                && self.snapshot.state == "running"
                && let Some(live_map) = self.snapshot.query.map.clone()
            {
                let live_mode = self.snapshot.live_mode.clone().unwrap_or_default();
                let live_difficulty = self.snapshot.live_difficulty.clone().unwrap_or_default();
                let differs = live_map != self.profile.map
                    || (!live_mode.is_empty() && live_mode != self.profile.game_mode)
                    || (!live_difficulty.is_empty() && live_difficulty != self.profile.difficulty);
                ui.horizontal(|ui| {
                    status_dot(ui, SUCCESS, 8.0);
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new("Server is running")
                            .size(11.5)
                            .color(MUTED),
                    );
                    if !live_mode.is_empty() {
                        ui.label(
                            egui::RichText::new(mode_label(&live_mode))
                                .size(12.0)
                                .strong(),
                        );
                    }
                    if !live_difficulty.is_empty() {
                        ui.label(
                            egui::RichText::new(format!(
                                "· {}",
                                difficulty_label(&live_difficulty)
                            ))
                            .size(12.0)
                            .color(MUTED),
                        );
                    }
                    if differs {
                        right_aligned(ui, |ui| {
                            if ui
                                .small_button("Use these")
                                .on_hover_text(
                                    "Copy the running map, mode and difficulty into the saved settings",
                                )
                                .clicked()
                            {
                                self.profile.map = live_map.clone();
                                if !live_mode.is_empty() {
                                    self.profile.game_mode = live_mode.clone();
                                }
                                if !live_difficulty.is_empty() {
                                    self.profile.difficulty = live_difficulty.clone();
                                }
                                self.sync_campaign_indices();
                                self.refresh_campaigns();
                                self.dirty.insert("quick".to_string());
                            }
                        });
                    }
                });
                ui.add_space(6.0);
            }
            let map = if !loading && self.snapshot.state == "running" {
                self.snapshot
                    .query
                    .map
                    .clone()
                    .unwrap_or_else(|| self.profile.map.clone())
            } else {
                self.profile.map.clone()
            };
            let map =
                if catalog::map_available_in_addons(&map, &self.paths.addons_dir(&self.profile.id))
                {
                    map
                } else {
                    String::new()
                };
            ui.horizontal_top(|ui| {
                self.map_preview(ui, &map);
                ui.add_space(16.0);
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    labeled_field(ui, "Hostname", |ui| {
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut self.profile.hostname)
                                    .desired_width(f32::INFINITY),
                            )
                            .changed()
                        {
                            self.dirty.insert("quick".to_string());
                        }
                    });
                    ui.add_space(8.0);
                    self.map_chapter_row(ui);
                    ui.add_space(8.0);
                    self.mode_difficulty_row(ui);
                    let mode = self.profile.game_mode.to_ascii_lowercase();
                    if mode == "survival" || mode == "scavenge" {
                        ui.add_space(6.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(
                                    "Survival and Scavenge run on the same campaign maps: the mode changes the rules, there are no separate map files.",
                                )
                                .size(11.5)
                                .color(MUTED),
                            )
                            .wrap(),
                        );
                    }
                    if (mode == "survival" || mode == "scavenge")
                        && !catalog::official_maps().contains(&self.profile.map.as_str())
                    {
                        ui.add_space(6.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(
                                    "Custom campaigns may not contain survival/scavenge data. If the event does not start, pick an official map.",
                                )
                                .size(11.5)
                                .color(WARNING),
                            )
                            .wrap(),
                        );
                    }
                });
            });
            ui.add_space(12.0);
            right_aligned(ui, |ui| {
                self.saved_check(ui, "quick");
                let save = ui.add_enabled(
                    !self.busy() && self.dirty.contains("quick"),
                    primary_button("Save quick settings"),
                );
                if save.clicked() {
                    self.save_profile();
                    self.mark_saved("quick");
                }
            });
        });
    }

    fn containers_tab(&mut self, ui: &mut egui::Ui) {
        page_scope(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            page_header(
                ui,
                "Server",
                "One server in one container. Different configs live in the Config tab.",
            );

            card(ui, |ui| {
                section_label(ui, "Identification");
                ui.add_space(4.0);
                ui.columns(2, |columns| {
                    labeled_field(&mut columns[0], "Docker container name", |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.profile.container_name)
                                .desired_width(ui.available_width()),
                        );
                    });
                    labeled_field(&mut columns[1], "Server image", |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.image)
                                .desired_width(ui.available_width()),
                        );
                    });
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let check = ui
                        .add_enabled(!self.busy(), egui::Button::new("Check image updates"))
                        .on_hover_text(
                            "Pulls the server image and reports whether it changed. A changed image needs a container recreate.",
                        );
                    if check.clicked() {
                        self.pending_action = Some("image-update".to_string());
                        let image = self.image.clone();
                        let ptx = self.tx.clone();
                        self.dispatch("image-update", async move {
                            let docker = DockerClient::connect()?;
                            let before = docker.image_id(&image).await?;
                            let stream = ptx.clone();
                            docker
                                .pull_image(&image, move |line| {
                                    let _ = stream.send(format!("[image] {line}"));
                                })
                                .await?;
                            let after = docker.image_id(&image).await?;
                            Ok(image_update_message(before.as_deref(), after.as_deref()).to_string())
                        });
                    }
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(
                                "Pulls the configured image; a changed image needs a container recreate.",
                            )
                            .size(11.0)
                            .color(MUTED),
                        )
                        .truncate(),
                    );
                });
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);
                section_label(ui, "Container status");
                if !self.docker_ok {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(
                                "Docker is not running. Start Docker Desktop to manage the container.",
                            )
                            .size(11.5)
                            .color(DANGER),
                        )
                        .wrap(),
                    );
                } else {
                    let map_ready = catalog::map_available_in_addons(
                        &self.profile.map,
                        &self.paths.addons_dir(&self.profile.id),
                    );
                    let loading = self
                        .snapshot_gate
                        .loading(self.docker_ok, self.pending_action.is_some());
                    let state_known =
                        server_state_known(self.snapshot_ready, self.snapshot.scan_ok);
                    ui.horizontal(|ui| {
                        let busy = self.busy() || loading;
                        let (label, color) = if let Some(action) = &self.pending_action {
                            let text = if action == "create" {
                                "Creating container"
                            } else {
                                action_status(action)
                            };
                            (text, WARNING)
                        } else if loading {
                            ("Loading server state", MUTED)
                        } else if !self.snapshot_ready {
                            ("Looking for an existing container", MUTED)
                        } else if !state_known {
                            ("Server state unavailable", WARNING)
                        } else if self.snapshot.state == "running" {
                            ("Container running", SUCCESS)
                        } else if self.snapshot.created {
                            ("Container stopped", WARNING)
                        } else {
                            ("Container not created yet", DANGER)
                        };
                        status_dot(ui, color, 10.0);
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new(label).strong().color(color));
                        right_aligned(ui, |ui| {
                            if loading {
                                // Never show a Start/Stop button from the old
                                // snapshot while the fresh one is loading.
                                ui.label(egui::RichText::new("Loading").color(MUTED));
                            } else if !state_known {
                                if self.pending_action.is_none()
                                    && ui.button("Retry").clicked()
                                {
                                    self.retry_snapshot();
                                }
                            } else {
                                let remove = ui.add_enabled(
                                    self.snapshot.created && !busy,
                                    egui::Button::new("Remove"),
                                );
                                if remove
                                    .on_hover_text(
                                        "Delete the container. Host cfg/addons are kept.",
                                    )
                                    .clicked()
                                {
                                    self.confirm_remove_container = true;
                                }
                                ui.add_space(6.0);
                                if self.snapshot.created {
                                    let running = self.snapshot.state == "running";
                                    if ui
                                        .add_enabled(
                                            !busy && running && map_ready,
                                            egui::Button::new("Restart"),
                                        )
                                        .on_disabled_hover_text(
                                            "The saved map is not installed. Pick another map in Quick settings or add the campaign in Addons.",
                                        )
                                        .clicked()
                                    {
                                        self.docker_action("restart", "restart");
                                    }
                                    ui.add_space(6.0);
                                    let toggle = if running {
                                        ui.add_enabled(!busy, egui::Button::new("Stop"))
                                    } else {
                                        ui.add_enabled(!busy && map_ready, primary_button("Start"))
                                            .on_disabled_hover_text(
                                                "The saved map is not installed. Pick another map in Quick settings or add the campaign in Addons.",
                                            )
                                    };
                                    if toggle.clicked() {
                                        let action = if running { "stop" } else { "start" };
                                        self.docker_action(action, action);
                                    }
                                } else if !busy
                                    && self.snapshot.scan_ok
                                    && ui
                                        .add_enabled(map_ready, primary_button("Create and start"))
                                        .on_disabled_hover_text(
                                            "The saved map is not installed. Pick another map in Quick settings or add the campaign in Addons.",
                                        )
                                        .clicked()
                                {
                                    self.create_docker_container();
                                }
                            }
                        });
                    });
                }
            });

            self.playit_summary_card(ui);

            card(ui, |ui| {
                section_label(ui, "Container resources");
                ui.add_space(4.0);
                ui.columns(2, |columns| {
                    field_row(&mut columns[0], "RAM", |ui| {
                        if ui
                            .add(
                                egui::Slider::new(&mut self.profile.memory_mb, 1024..=4608)
                                    .step_by(512.0)
                                    .suffix(" MB"),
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
                    field_row(&mut columns[1], "CPU cores", |ui| {
                        if ui
                            .add(egui::Slider::new(&mut self.profile.cpu_cores, 1..=2))
                            .changed()
                        {
                            // A manual affinity may span more cores than the new
                            // limit allows; fall back to automatic instead.
                            self.profile.cpu_set.clear();
                            self.dirty.insert("resources".to_string());
                        }
                        help(
                            ui,
                            "Two physical cores (four threads with SMT), pinned to the last cores so the game keeps the first ones.",
                        );
                    });
                    field_row(&mut columns[0], "Disk", |ui| {
                        if ui
                            .add(
                                egui::Slider::new(&mut self.profile.disk_gb, 10..=80)
                                    .step_by(5.0)
                                    .suffix(" GB"),
                            )
                            .changed()
                        {
                            self.dirty.insert("resources".to_string());
                        }
                        help(
                            ui,
                            "Docker writable layer. Game files live in the image and do not use it.",
                        );
                    });
                    field_row(&mut columns[1], "CPU affinity", |ui| {
                        if ui.button("Choose cores...").clicked() {
                            self.cpu_picker_cores = serverbox_core::cpu::available_cores();
                            let source = if self.profile.cpu_set.trim().is_empty() {
                                serverbox_core::cpu::server_cpuset(self.profile.cpu_cores).0
                            } else {
                                self.profile.cpu_set.clone()
                            };
                            self.cpu_picker_selected =
                                serverbox_core::cpu::normalize_cpuset(&source)
                                    .map(|set| {
                                        set.split(',')
                                            .filter_map(|id| id.parse::<u32>().ok())
                                            .collect()
                                    })
                                    .unwrap_or_default();
                            self.cpu_picker_open = true;
                        }
                        if !self.profile.cpu_set.trim().is_empty()
                            && ui.small_button("Auto").clicked()
                        {
                            self.profile.cpu_set.clear();
                            self.dirty.insert("resources".to_string());
                        }
                        help(
                            ui,
                            "Automatic picks the last performance cores. Choose cores pins the server to any cores.",
                        );
                    });
                });
                ui.add_space(4.0);
                right_aligned(ui, |ui| {
                    self.saved_check(ui, "resources");
                    let apply = ui.add_enabled(
                        !self.busy() && self.snapshot.created && self.dirty.contains("resources"),
                        primary_button("Save & apply limits"),
                    );
                    if apply
                        .on_hover_text(
                            "Saves resource limits and recreates the container to apply them",
                        )
                        .clicked()
                    {
                        self.save_profile();
                        self.mark_saved("resources");
                    }
                });
            });

            card(ui, |ui| {
                section_label(ui, "Access");
                ui.add_space(4.0);
                field_row(ui, "RCON password", |ui| {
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
                        "Password for the RCON console. Friends do not need it to join.",
                    );
                });
                ui.add_space(4.0);
                field_row(ui, "Steam / GSLT", |ui| {
                    ui.label(egui::RichText::new("Group").size(11.5).color(MUTED));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.profile.steam_group)
                            .desired_width(130.0)
                            .hint_text("optional"),
                    );
                    help(
                        ui,
                        "Optional Steam group ID. Applied live after the server starts and only affects group/browser listing.",
                    );
                    ui.add_space(12.0);
                    ui.label(egui::RichText::new("GSLT").size(11.5).color(MUTED));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.profile.gslt)
                            .desired_width(220.0)
                            .hint_text("optional token"),
                    );
                    help(
                        ui,
                        "Steam Game Server Login Token: a persistent identity for this server, generated on Steam's Game Server Account page. One token per server. It is optional and does not guarantee a fix for No Steam logon.",
                    );
                    external_link(
                        self,
                        ui,
                        "Get a token",
                        "https://steamcommunity.com/dev/managegameservers",
                    );
                });
                ui.add_space(4.0);
                right_aligned(ui, |ui| {
                    self.saved_check(ui, "servers");
                    let save = ui.add_enabled(
                        !self.busy() && self.dirty.contains("servers"),
                        primary_button("Save server settings"),
                    );
                    if save.clicked() {
                        self.save_profile();
                        self.mark_saved("servers");
                    }
                });
            });
        });
    }

    fn internet_tab(&mut self, ui: &mut egui::Ui) {
        page_scope(ui, |ui| {
            page_header(
                ui,
                "Internet access",
                "Let friends connect using the playit.gg address.",
            );
            self.playit_setup_card(ui);
            ui.add_space(12.0);
            card(ui, |ui| {
                section_label(ui, "How it works");
                ui.add_space(6.0);
                ui.scope(|ui| {
                    ui.spacing_mut().item_spacing.x = 64.0;
                    ui.columns(3, |columns| {
                        for (index, column) in columns.iter_mut().enumerate() {
                            let (title, body) = match index {
                                0 => (
                                    "1. Connect playit.gg",
                                    "Approve the agent in your browser. The app stores only the agent key, never your password.",
                                ),
                                1 => (
                                    "2. Create a tunnel",
                                    "On playit.gg: Left 4 Dead 2, UDP, use the same local port as the Server tab, local address localhost.",
                                ),
                                _ => (
                                    "3. Start the server",
                                    "The relay starts with it. Copy the public address and send it to friends.",
                                ),
                            };
                            column.label(egui::RichText::new(title).strong().size(12.5));
                            column.add(
                                egui::Label::new(egui::RichText::new(body).size(11.0).color(MUTED))
                                    .wrap(),
                            );
                        }
                    });
                });
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(
                        "Works behind CGNAT and with a dynamic IP; the playit address does not change.",
                    )
                    .size(11.5)
                    .color(SUCCESS),
                );
            });
        });
    }

    /// Short Server-tab entry point. The full setup lives on the Internet page
    /// so it fits on one screen instead of being the last card on a long page.
    fn playit_summary_card(&mut self, ui: &mut egui::Ui) {
        let connected = playit::secret_looks_valid(&self.profile.playit_secret);
        let agent_running = self.snapshot.playit_state == "running";
        let server_running = self.snapshot.state == "running";
        let text = if self.playit_tunnel_problem.is_some() {
            "Tunnel needs attention"
        } else {
            playit_status_text(
                connected,
                self.profile.playit_enabled,
                self.playit_claim.is_some(),
                agent_running,
                server_running,
            )
        };
        let color = match text {
            "Tunnel running" => SUCCESS,
            "Tunnel stopped" => WARNING,
            "Tunnel needs attention" => WARNING,
            other if other.starts_with("Waiting for browser approval") => WARNING,
            _ => MUTED,
        };
        card(ui, |ui| {
            ui.horizontal(|ui| {
                section_label(ui, "Internet access");
                ui.add_space(6.0);
                badge(ui, "playit.gg", SCRIPT);
                if connected {
                    ui.add_space(10.0);
                    let mut enabled = self.profile.playit_enabled;
                    if ui
                        .add_enabled(!self.busy(), egui::Checkbox::new(&mut enabled, "playit.gg"))
                        .changed()
                    {
                        self.set_playit_enabled(enabled);
                    }
                    help(
                        ui,
                        "Off keeps the server on the LAN only. On starts the relay with the server and shows the playit address on the Overview.",
                    );
                }
                right_aligned(ui, |ui| {
                    if ui
                        .add_enabled(!self.busy(), egui::Button::new("Open Internet page"))
                        .clicked()
                    {
                        self.tab = Tab::Internet;
                    }
                });
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                status_dot(ui, color, 9.0);
                ui.add_space(4.0);
                ui.label(egui::RichText::new(text).strong().color(color));
                if self.playit_live()
                    && let Some(address) = &self.playit_address
                {
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new(format!("connect {address}")).monospace());
                }
                right_aligned(ui, |ui| {
                    if !connected
                        && ui
                            .add_enabled(!self.busy(), primary_button("Connect playit.gg"))
                            .on_hover_text(
                                "Open the Internet page and link this server to playit.gg.",
                            )
                            .clicked()
                    {
                        self.tab = Tab::Internet;
                        self.playit_connect();
                    }
                });
            });
            if let Some(problem) = &self.playit_tunnel_problem {
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(egui::RichText::new(problem).size(11.0).color(WARNING)).wrap(),
                );
            }
        });
    }

    /// Full one-page playit.gg setup: key, status, address and tunnel actions.
    fn playit_setup_card(&mut self, ui: &mut egui::Ui) {
        let connected = playit::secret_looks_valid(&self.profile.playit_secret);
        let agent_running = self.snapshot.playit_state == "running";
        let server_running = self.snapshot.state == "running";
        card(ui, |ui| {
            ui.horizontal(|ui| {
                section_label(ui, "playit.gg");
                right_aligned(ui, |ui| {
                    external_link(self, ui, "Create a tunnel", playit::DASHBOARD_URL);
                });
            });
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        "This service lets friends connect using the address shown below. In the game console, type connect and then that address.",
                    )
                    .size(11.5)
                    .color(MUTED),
                )
                .wrap(),
            );
            ui.add_space(8.0);

            ui.horizontal(|ui| {
                let text = if self.playit_tunnel_problem.is_some() {
                    "Tunnel needs attention"
                } else {
                    playit_status_text(
                        connected,
                        self.profile.playit_enabled,
                        self.playit_claim.is_some(),
                        agent_running,
                        server_running,
                    )
                };
                let color = match text {
                    "Tunnel running" => SUCCESS,
                    "Tunnel stopped"
                    | "Waiting for browser approval…"
                    | "Tunnel needs attention" => WARNING,
                    _ => MUTED,
                };
                status_dot(ui, color, 10.0);
                ui.add_space(4.0);
                ui.label(egui::RichText::new(text).strong().color(color));
            });
            if connected && !self.playit_fetch_error.is_empty() {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&self.playit_fetch_error)
                            .size(11.0)
                            .color(WARNING),
                    )
                    .wrap(),
                );
            }
            if let Some(problem) = self.playit_tunnel_problem.clone() {
                ui.add_space(6.0);
                notice_card(ui, WARNING, "Tunnel points to the wrong place", &problem);
            }
            ui.add_space(8.0);

            if !connected {
                if let Some(claim) = self.playit_claim.as_ref() {
                    let url = claim.url.clone();
                    let status = claim.status.clone();
                    ui.label(egui::RichText::new(&url).monospace().size(12.5));
                    ui.label(egui::RichText::new(status).size(11.5).color(WARNING));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("Open the page again").clicked() {
                            open_url(self, &url);
                        }
                        if ui.button("Cancel").clicked() {
                            self.playit_cancel_claim();
                        }
                    });
                } else {
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!self.busy(), primary_button("Connect playit.gg"))
                            .clicked()
                        {
                            self.playit_connect();
                        }
                        ui.add_space(8.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(
                                    "A browser page opens. Sign in there; this app only keeps the agent key, never your password.",
                                )
                                .size(11.0)
                                .color(MUTED),
                            )
                            .wrap(),
                        );
                    });
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(
                                "After approval, create a Left 4 Dead 2 tunnel in playit.gg with the same local port as this server, local address localhost.",
                            )
                            .size(11.0)
                            .color(MUTED),
                        )
                        .wrap(),
                    );
                    ui.add_space(8.0);
                    ui.collapsing("I already have an agent key", |ui| {
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.playit_key_edit)
                                    .password(true)
                                    .desired_width(300.0)
                                    .hint_text("paste the hex key from playit.gg"),
                            );
                            let save = ui.add_enabled(
                                !self.busy() && !self.playit_key_edit.trim().is_empty(),
                                egui::Button::new("Save key"),
                            );
                            if save.clicked() {
                                let key = self.playit_key_edit.clone();
                                self.playit_apply_key(&key);
                            }
                        });
                        help(
                            ui,
                            "playit.gg → Account → Agents → Docker creates a key. The key is stored in this profile on your PC.",
                        );
                    });
                }
            } else if !self.profile.playit_enabled {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(
                            "playit.gg is off. Turn it on below to publish the server; the LAN address keeps working.",
                        )
                        .size(11.5)
                        .color(MUTED),
                    )
                    .wrap(),
                );
            } else if let Some(address) = self.playit_address.clone().filter(|_| self.playit_live())
            {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("connect {address}"))
                            .monospace()
                            .size(15.0)
                            .strong(),
                    );
                    if ui.button("Copy address").clicked() {
                        let endpoint = format!("connect {address}");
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
                        ui.colored_label(SUCCESS, "Copied");
                    }
                });
            } else if agent_running {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(
                            "The relay is online. Create a Left 4 Dead 2 tunnel in playit.gg once: use the same local port as the server, local address localhost. The public address will appear here automatically.",
                        )
                        .size(11.5)
                        .color(MUTED),
                    )
                    .wrap(),
                );
            } else {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(
                            "Create a Left 4 Dead 2 tunnel in playit.gg once (UDP, use the same local port as the server, local address localhost), then start the server. The public address appears here automatically.",
                        )
                        .size(11.5)
                        .color(MUTED),
                    )
                    .wrap(),
                );
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let mut auto = self.profile.playit_enabled;
                if ui
                    .add_enabled(
                        !self.busy(),
                        egui::Checkbox::new(&mut auto, "Publish via playit.gg"),
                    )
                    .changed()
                {
                    self.set_playit_enabled(auto);
                }
                    help(
                        ui,
                        "When on, starting the server also brings the tunnel online. Stopping the server stops the tunnel.",
                    );
                    ui.add_space(12.0);
                    if agent_running {
                        if ui
                            .add_enabled(!self.busy(), egui::Button::new("Stop tunnel"))
                            .clicked()
                        {
                            self.playit_stop();
                        }
                    } else if server_running
                        && ui
                            .add_enabled(!self.busy(), primary_button("Start tunnel"))
                            .clicked()
                    {
                        self.playit_start();
                    }
                });
            ui.add_space(6.0);
            ui.collapsing("Advanced", |ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!self.busy(), egui::Button::new("Open playit dashboard"))
                            .clicked()
                        {
                            open_url(self, playit::DASHBOARD_URL);
                        }
                        if ui
                            .add_enabled(!self.busy(), egui::Button::new("Disconnect"))
                            .on_hover_text(
                                "Forgets the agent key in this profile and removes the relay container.",
                            )
                            .clicked()
                        {
                            self.playit_disconnect();
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "Agent key: {}",
                                mask_secret(&self.profile.playit_secret)
                            ))
                            .monospace()
                            .size(11.0)
                            .color(MUTED),
                        );
                        ui.add_space(16.0);
                        let plan = plan_label(connected, self.playit_plan);
                        ui.label(
                            egui::RichText::new(format!("Plan: {plan}"))
                                .size(11.0)
                                .color(MUTED),
                        );
                    });
                });
        });
    }

    fn addons_tab(&mut self, ui: &mut egui::Ui) {
        // Load workshop thumbnails once, when the page is first opened.
        if !self.art_preloaded && !self.local_addons.is_empty() {
            self.art_preloaded = true;
            self.preload_addon_art();
        }
        // Addon lists scroll inside their own frames; the page itself is fixed.
        self.addons_page(ui);
    }

    fn addons_page(&mut self, ui: &mut egui::Ui) {
        page_scope(ui, |ui| {
            page_header(
                ui,
                "Addons",
                "Map packs and VScript addons shape the server; cosmetic addons are optional. One click copies your whole library.",
            );

            // Status and the two page-level actions.
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    match &self.sync_diff {
                        Some(diff) if diff.synced() => {
                            status_dot(ui, SUCCESS, 9.0);
                            ui.add_space(2.0);
                            ui.label(egui::RichText::new("All synced").color(SUCCESS));
                        }
                        Some(diff) => {
                            status_dot(ui, WARNING, 9.0);
                            ui.add_space(2.0);
                            ui.label(
                                egui::RichText::new(format!(
                                    "Not synced: missing {} / extra {}",
                                    diff.missing, diff.extra
                                ))
                                .color(WARNING),
                            );
                        }
                        None => {
                            status_dot(ui, MUTED, 9.0);
                            ui.add_space(2.0);
                            ui.label(egui::RichText::new("Sync status unknown").color(MUTED));
                        }
                    }
                    right_aligned(ui, |ui| {
                        let game = PathBuf::from(self.local_game_path.trim());
                        let server = self.paths.addons_dir(&self.profile.id);
                        let backups = self.paths.backups_dir(&self.profile.id);
                        let ptx = self.ptx.clone();
                        let sync = ui
                            .add_enabled(
                                !self.busy()
                                    && !self.local_addons.is_empty()
                                    && !self.syncing,
                                primary_button("Sync all from my game"),
                            )
                            .on_hover_text(
                                "Copies every addon from your game to the server and removes server-only leftovers.",
                            );
                        if sync.clicked() {
                            self.syncing = true;
                            self.sync_done = 0;
                            self.sync_total = 0;
                            self.dispatch("sync", async move {
                                let report = tokio::task::spawn_blocking(move || {
                                    addons::sync_all(&game, &server, &backups, move |done, total| {
                                        let _ = ptx.send((done, total));
                                    })
                                })
                                .await
                                .map_err(|error| {
                                    Error::Other(format!("sync task failed: {error}"))
                                })??;
                                Ok(report.to_string())
                            });
                            self.addons_restart_notice = true;
                        }
                        ui.add_space(6.0);
                        let can_sync_ems = !self.busy()
                            && self.snapshot.created
                            && self.snapshot.state != "running"
                            && !self.local_game_path.trim().is_empty();
                        let ems_button = ui
                            .add_enabled(can_sync_ems, egui::Button::new("Sync EMS"))
                            .on_hover_text(
                                "Replaces the server's ems folder with the one from your game. \
                                 The server must be stopped; the current folder is backed up.",
                            )
                            .on_disabled_hover_text(
                                "Stop the server and set your game folder to sync EMS.",
                            );
                        if ems_button.clicked() {
                            self.pending_action = Some("sync-ems".to_string());
                            let game = PathBuf::from(self.local_game_path.trim());
                            let profile = self.profile.clone();
                            let paths = self.paths.clone();
                            self.dispatch("sync-ems", async move {
                                let docker = DockerClient::connect()?;
                                let ems = addons::ems_dir_for_game_root(&game);
                                let backup =
                                    docker.sync_ems_volume(&profile, &paths, &ems).await?;
                                Ok(format!(
                                    "EMS replaced from your game (backup: {})",
                                    backup.display()
                                ))
                            });
                        }
                        ui.add_space(6.0);
                        if ui.button("Tools...").on_hover_text("Local game folder and install a .vpk file.").clicked() {
                            self.addon_tools_open = true;
                        }
                        ui.add_space(6.0);
                        if ui.button("Refresh").clicked() {
                            self.refresh_local_addons();
                            self.refresh_server_addons();
                            self.refresh_campaigns();
                        }
                    });
                });
            });

            // What the server currently has, as three colored counters.
            let total = self.server_addons.len();
            let maps = self.map_pack_titles.len().min(total);
            let scripts = self.server_scripts.len();
            let cosmetic = total.saturating_sub(maps).saturating_sub(scripts);
            let gap = 8.0;
            let width = ((ui.available_width() - gap * 3.0) / 4.0).floor();
            ui.horizontal(|ui| {
                stat_tile(
                    ui,
                    width,
                    "On the server",
                    &total.to_string(),
                    egui::Color32::WHITE,
                );
                stat_tile(ui, width, "Maps", &maps.to_string(), SUCCESS);
                stat_tile(ui, width, "Scripts", &scripts.to_string(), SCRIPT);
                stat_tile(ui, width, "Cosmetic", &cosmetic.to_string(), DANGER);
            });

            // Notices and progress live above the lists: the lists take the
            // remaining height and shrink instead of pushing anything past the
            // fixed one-page bottom edge.
            if self.sync_total > 0 {
                ui.add_space(6.0);
                ui.add(
                    egui::ProgressBar::new(self.sync_done as f32 / self.sync_total as f32).text(
                        format!("Copying addons: {}/{}", self.sync_done, self.sync_total),
                    ),
                );
            }
            if self.pending_action.as_deref() == Some("sync-ems") {
                ui.add_space(6.0);
                ui.add(
                    egui::ProgressBar::new(1.0)
                        .animate(true)
                        .text("Syncing EMS from your game folder."),
                );
            }
            if self.art_total > 0 {
                ui.add_space(6.0);
                ui.add(
                    egui::ProgressBar::new(self.art_loaded as f32 / self.art_total as f32).text(
                        format!("Loading addon art {}/{}", self.art_loaded, self.art_total),
                    ),
                );
                ui.ctx().request_repaint();
            }
            if !self.local_client_only_scanned && !self.local_addons.is_empty() {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("Scanning addons for maps.")
                        .small()
                        .color(MUTED),
                );
            }
            if self.snapshot.crash {
                ui.add_space(6.0);
                notice_card(
                    ui,
                    DANGER,
                    "The server stopped unexpectedly",
                    &format!(
                        "Last map: {}. The crash report is saved under logs/crashes (Info > Storage, or the CLI `logs crashes`); check it for the last engine error, then start the server again.",
                        self.snapshot
                            .query
                            .map
                            .as_deref()
                            .unwrap_or(&self.profile.map)
                    ),
                );
            }
            if self.addons_restart_notice && self.snapshot.state == "running" {
                ui.add_space(6.0);
                notice_card(
                    ui,
                    WARNING,
                    "Restart needed",
                    "New addon files load when the next map starts - restart the server or change the map.",
                );
            }
            if !self.game_path_is_valid() && !self.local_game_path.trim().is_empty() {
                ui.add_space(6.0);
                notice_card(
                    ui,
                    DANGER,
                    "Left 4 Dead 2 folder not found",
                    "Open Tools and set the path, or press Auto-detect.",
                );
            }
            ui.add_space(8.0);

            self.addon_lists(ui);
        });

        if self.addon_tools_open {
            let mut open = true;
            egui::Window::new("Addon tools and local folder")
                .open(&mut open)
                .resizable(true)
                .default_width(720.0)
                .show(ui.ctx(), |ui| {
                    ui.label("Local game folder");
                    ui.horizontal(|ui| {
                        let width = (ui.available_width() - 110.0).max(180.0);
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
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(
                                    "Game folder not found - specify the path to Left 4 Dead 2 (or Auto-detect). Only the game folder is needed; Steam and Docker paths are detected automatically.",
                                )
                                .size(11.0)
                                .color(DANGER),
                            )
                            .wrap(),
                        );
                    }
                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new("Drop .vpk here to install on this server").strong());
                    if ui.button("Choose .vpk file...").clicked()
                        && let Some(path) = rfd::FileDialog::new()
                            .add_filter("VPK", &["vpk"])
                            .pick_file()
                    {
                        self.install_paths(vec![path]);
                    }
                });
            if !open {
                self.addon_tools_open = false;
            }
        }
    }

    /// The two always-visible addon lists: local game and server.
    fn addon_lists(&mut self, ui: &mut egui::Ui) {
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

        let row_height = 30.0;
        let game_root_for_actions = PathBuf::from(self.local_game_path.trim());
        let server_dir_for_actions = self.paths.addons_dir(&self.profile.id);
        let selected_game_vec: Vec<String> = self.selected_game.iter().cloned().collect();
        let selected_server_vec: Vec<String> = self.selected_server.iter().cloned().collect();
        let list_fill = ui.visuals().extreme_bg_color;
        let list_stroke = ui.visuals().widgets.noninteractive.bg_stroke;
        // Reserve the list header, per-column controls, bottom buttons and
        // frame margins. Any progress bars or notices above shrink this inner
        // list instead of pushing the page below the fixed window edge.
        let list_height = addon_list_height(ui.available_height());

        ui.columns(2, |columns| {
            list_header(&mut columns[0], "In the game", self.local_addons.len());
            let mut all = self.selected_game.len() == self.local_addons.len()
                && !self.local_addons.is_empty();
            columns[0].horizontal(|ui| {
                if ui.button("Refresh").clicked() {
                    self.refresh_local_addons();
                }
                if ui.checkbox(&mut all, "Select all").changed() {
                    if all {
                        self.selected_game =
                            self.local_addons.iter().map(|e| e.path.clone()).collect();
                    } else {
                        self.selected_game.clear();
                    }
                }
            });
            columns[0].add_space(4.0);
            let game_entries = self.local_addons.clone();
            let game_titles = self.addon_titles.clone();
            let game_selected = self.selected_game.clone();
            let game_scanned = self.local_client_only_scanned;
            egui::Frame::default()
                .fill(list_fill)
                .stroke(list_stroke)
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(6.0)
                .show(&mut columns[0], |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("game_addons_scroll")
                        .max_height(list_height)
                        .min_scrolled_height(list_height)
                        .auto_shrink([false, false])
                        .show_rows(ui, row_height, game_entries.len(), |ui, rows| {
                            for index in rows {
                                let entry = &game_entries[index];
                                let kind = addon_badge(
                                    self.local_client_only.contains(&entry.path),
                                    self.local_scripts.contains(&entry.path),
                                );
                                ui.horizontal(|ui| {
                                    ui.set_height(row_height);
                                    let mut selected = game_selected.contains(&entry.path);
                                    if ui.checkbox(&mut selected, "").changed() {
                                        self.toggle_game(&entry.path, selected);
                                    }
                                    self.addon_icon(ui, &entry.path);
                                    badge_sized(ui, kind, game_scanned);
                                    let title = title_for(&entry.path, &game_titles);
                                    let title_width = (ui.available_width() - 2.0).max(40.0);
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(title_width, 20.0),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            let response = ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(title).size(12.5),
                                                )
                                                .truncate(),
                                            );
                                            let _ = response.on_hover_text(entry.path.as_str());
                                        },
                                    );
                                });
                            }
                        });
                });
            columns[0].add_space(8.0);
            columns[0].horizontal(|ui| {
                let copy = ui.add_enabled(
                    !self.busy() && !selected_game_vec.is_empty(),
                    primary_button("Copy selected to server"),
                );
                if copy.clicked() {
                    self.syncing = true;
                    self.sync_done = 0;
                    self.sync_total = selected_game_vec.len();
                    let game = game_root_for_actions.clone();
                    let server = server_dir_for_actions.clone();
                    let ptx = self.ptx.clone();
                    self.dispatch("copy", async move {
                        let count = tokio::task::spawn_blocking(move || {
                            addons::copy_selected_to_server_with_progress(
                                &game,
                                &server,
                                &selected_game_vec,
                                |done, total| {
                                    let _ = ptx.send((done, total));
                                },
                            )
                        })
                        .await
                        .map_err(|error| Error::Other(format!("copy task failed: {error}")))??;
                        Ok(format!("Copied {count} addons"))
                    });
                    self.addons_restart_notice = true;
                }
            });

            list_header(&mut columns[1], "On the server", self.server_addons.len());
            let mut all = self.selected_server.len() == self.server_addons.len()
                && !self.server_addons.is_empty();
            columns[1].horizontal(|ui| {
                if ui.button("Refresh").clicked() {
                    self.refresh_server_addons();
                    self.refresh_campaigns();
                }
                if ui.checkbox(&mut all, "Select all").changed() {
                    if all {
                        self.selected_server =
                            self.server_addons.iter().map(|e| e.path.clone()).collect();
                    } else {
                        self.selected_server.clear();
                    }
                }
            });
            columns[1].add_space(4.0);
            let server_entries = self.server_addons.clone();
            let server_titles = self.addon_titles.clone();
            let server_selected = self.selected_server.clone();
            let server_scanned = self.server_client_only_scanned;
            egui::Frame::default()
                .fill(list_fill)
                .stroke(list_stroke)
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(6.0)
                .show(&mut columns[1], |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("server_addons_scroll")
                        .max_height(list_height)
                        .min_scrolled_height(list_height)
                        .auto_shrink([false, false])
                        .show_rows(ui, row_height, server_entries.len(), |ui, rows| {
                            for index in rows {
                                let entry = &server_entries[index];
                                let kind = addon_badge(
                                    self.server_client_only.contains(&entry.path),
                                    self.server_scripts.contains(&entry.path),
                                );
                                ui.horizontal(|ui| {
                                    ui.set_height(row_height);
                                    let mut selected = server_selected.contains(&entry.path);
                                    if ui.checkbox(&mut selected, "").changed() {
                                        self.toggle_server(&entry.path, selected);
                                    }
                                    self.addon_icon(ui, &entry.path);
                                    badge_sized(ui, kind, server_scanned);
                                    let title = title_for(&entry.path, &server_titles);
                                    let title_width = (ui.available_width() - 2.0).max(40.0);
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(title_width, 20.0),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            let response = ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(title).size(12.5),
                                                )
                                                .truncate(),
                                            );
                                            let _ = response.on_hover_text(entry.path.as_str());
                                        },
                                    );
                                });
                            }
                        });
                });
            columns[1].add_space(8.0);
            columns[1].horizontal(|ui| {
                let delete = ui.add_enabled(
                    !self.busy() && !selected_server_vec.is_empty(),
                    egui::Button::new("Delete selected"),
                );
                if delete.clicked() {
                    self.confirm_delete_selected_addons = true;
                }
                ui.add_space(6.0);
                let delete_all = ui.add_enabled(
                    !self.busy() && !self.server_addons.is_empty(),
                    egui::Button::new("Delete all"),
                );
                if delete_all.clicked() {
                    self.confirm_delete_all_addons = true;
                }
            });
        });
    }

    fn config_tab(&mut self, ui: &mut egui::Ui) {
        page_scope(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            page_header(
                ui,
                "Config",
                "Profiles, tick preset, launch arguments and cfg files. Changes apply automatically.",
            );

            card(ui, |ui| {
                section_label(ui, "Profile");
                ui.add_space(8.0);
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
                    egui::ComboBox::from_id_salt("active_profile")
                        .width(230.0)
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
                    right_aligned(ui, |ui| {
                        let delete = ui.add_enabled(
                            self.profiles.len() > 1,
                            egui::Button::new("Delete profile"),
                        );
                        if delete.clicked() {
                            self.delete_profile_open = true;
                        }
                        ui.add_space(6.0);
                        if ui.button("Rename…").clicked() {
                            self.rename_profile_text = self.profile.hostname.clone();
                            self.rename_profile_open = true;
                        }
                        ui.add_space(6.0);
                        if ui.button("New profile…").clicked() {
                            self.new_profile_name.clear();
                            self.create_profile_open = true;
                        }
                    });
                });
            });

            card(ui, |ui| {
                section_label(ui, "Tick preset");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let current = self.profile.tickrate;
                    let casual = if current == 30 {
                        primary_button("30 tick  ·  casual")
                    } else {
                        egui::Button::new("30 tick  ·  casual")
                    };
                    let setup30 = ui
                        .add_enabled_ui(!self.busy(), |ui| {
                            ui.add_sized([150.0, 42.0], casual)
                        })
                        .inner
                        .on_hover_text(
                            "Stages the 30 tick config and removes -tickrate 100.",
                        );
                    if setup30.clicked() {
                        self.stage_tickrate_preset(30);
                    }
                    ui.add_space(6.0);
                    let recommended = if current == 100 {
                        primary_button("100 tick  ·  recommended")
                    } else {
                        egui::Button::new("100 tick  ·  recommended")
                    };
                    let setup100 = ui
                        .add_enabled_ui(!self.busy(), |ui| {
                            ui.add_sized([185.0, 42.0], recommended)
                        })
                        .inner
                        .on_hover_text(
                            "Stages the 100 tick config and -tickrate 100. It no longer downloads components by itself; use the next button.",
                        );
                    if setup100.clicked() {
                        self.stage_tickrate_preset(100);
                    }
                    let installed = serverbox_core::tickrate::is_100tick_installed(
                        &self.paths,
                        &self.profile.id,
                    );
                    ui.add_space(6.0);
                    let toggle_label = if installed {
                        "Delete 100 tick components"
                    } else {
                        "Download 100 tick components"
                    };
                    let toggle_enabled = if installed {
                        !self.busy() && self.snapshot.state != "running"
                    } else {
                        !self.busy()
                    };
                    let toggle = ui
                        .add_enabled_ui(toggle_enabled, |ui| {
                            ui.add_sized([260.0, 42.0], egui::Button::new(toggle_label))
                        })
                        .inner;
                    let toggle = if installed {
                        toggle
                            .on_hover_text(
                                "Removes MetaMod, SourceMod, L4DToolZ, CR fixes, the vomit fix, the NPC manager and the CUtlRBTree crash fix, then resets the preset to 30 tick. User addons stay. Stop the server first.",
                            )
                            .on_disabled_hover_text(
                                "Stop the server before deleting the components.",
                            )
                    } else {
                        toggle.on_hover_text(
                            "Downloads: MetaMod:Source, SourceMod, L4DToolZ, Boomer vomit fix, Competitive Rework fixes (TickrateFixes + resolve-collision), l4d2_npc_manager (per-class NextBot smoothing + climb fix), and the CUtlRBTree crash fix extension.",
                        )
                    };
                    if toggle.clicked() {
                        if installed {
                            self.remove_100tick_components();
                        } else {
                            self.install_100tick_components();
                        }
                    }
                });
                if self.install_100tick_active {
                    ui.add_space(6.0);
                    let total = self.install_100tick_total.max(1);
                    let done = self.install_100tick_done.min(total);
                    ui.add(
                        egui::ProgressBar::new(done as f32 / total as f32)
                            .text(format!("{done}/{total} {}", self.install_100tick_status)),
                    );
                }
                ui.add_space(6.0);
                let installed_now =
                    serverbox_core::tickrate::is_100tick_installed(&self.paths, &self.profile.id);
                if self.profile.tickrate == 100 && !installed_now {
                    ui.label(
                        egui::RichText::new(
                            "100 tick is selected, but the components are not installed. The server runs at 30 tick until you download them.",
                        )
                        .size(11.5)
                        .color(WARNING),
                    );
                    ui.add_space(4.0);
                }
                ui.label(
                    egui::RichText::new(
                        "The preset only stages config + -tickrate 100. Use the component button to install or remove MetaMod, SourceMod, L4DToolZ, CR fixes and per-class NextBot smoothing.",
                    )
                    .size(11.5)
                    .color(MUTED),
                );
            });

            card(ui, |ui| {
                section_label(ui, "Launch arguments");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let width = (ui.available_width() - 240.0).max(220.0);
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut self.profile.extra_args)
                                .desired_width(width),
                        )
                        .changed()
                    {
                        self.dirty.insert("args".to_string());
                    }
                    help(
                        ui,
                        "Extra srcds arguments (e.g. -tickrate 100). Requires a container recreate.",
                    );
                    let save = ui.add_enabled(
                        !self.busy() && self.dirty.contains("args"),
                        primary_button("Save arguments"),
                    );
                    if save.clicked() {
                        self.save_profile();
                        self.mark_saved("args");
                    }
                    self.saved_check(ui, "args");
                });
            });

            let editor_height = (ui.max_rect().bottom() - ui.cursor().top() - 110.0).max(120.0);
            card(ui, |ui| {
                section_label(ui, "Config files");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let names = self.config_files.clone();
                    egui::ComboBox::from_id_salt("config_file")
                        .width(330.0)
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
                    right_aligned(ui, |ui| {
                        self.saved_check(ui, "config");
                        let save = ui.add_enabled(
                            !self.busy() && self.dirty.contains("config"),
                            primary_button("Save file"),
                        );
                        if save.clicked() {
                            self.save_config_text();
                            self.mark_saved("config");
                        }
                        ui.add_space(6.0);
                        if ui
                            .add_enabled(!self.busy(), egui::Button::new("Reload from file"))
                            .on_hover_text("Re-read the config and update GUI settings from it")
                            .clicked()
                        {
                            self.dirty.clear();
                            self.sync_profile_from_cfg();
                            self.refresh_config_files();
                        }
                    });
                });
                ui.add_space(8.0);
                egui::ScrollArea::vertical()
                    .id_salt("cfg_editor")
                    .max_height(editor_height)
                    .min_scrolled_height(editor_height)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if ui
                            .add(
                                egui::TextEdit::multiline(&mut self.config_text)
                                    .desired_width(f32::INFINITY)
                                    .code_editor(),
                            )
                            .changed()
                        {
                            self.dirty.insert("config".to_string());
                        }
                    });
            });
        });
    }

    fn motd_tab(&mut self, ui: &mut egui::Ui) {
        page_scope(ui, |ui| {
            page_header(
                ui,
                "News of the day",
                "Shown when a player connects. HTML: h1-h3, p, b, i, br, font color, links and images. Saved to cfg/motd.txt.",
            );

            card(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(
                            &mut self.profile.motd_enabled,
                            "Show the news panel when a player connects",
                        )
                        .changed()
                    {
                        self.dirty.insert("servers".to_string());
                    }
                    right_aligned(ui, |ui| {
                        self.saved_check(ui, "servers");
                        let save = ui.add_enabled(
                            !self.busy() && self.dirty.contains("servers"),
                            primary_button("Save setting"),
                        );
                        if save.clicked() {
                            self.save_profile();
                            self.mark_saved("servers");
                        }
                    });
                });
            });

            let editor_height = motd_editor_height(ui.max_rect().bottom() - ui.cursor().top());
            card(ui, |ui| {
                section_label(ui, "Editor");
                ui.add_space(8.0);
                egui::ScrollArea::vertical()
                    .id_salt("motd_editor")
                    .max_height(editor_height)
                    .min_scrolled_height(editor_height)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if ui
                            .add(
                                egui::TextEdit::multiline(&mut self.motd_text)
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(26)
                                    .code_editor(),
                            )
                            .changed()
                        {
                            self.dirty.insert("motd".to_string());
                        }
                    });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let save = ui.add_enabled(
                        !self.busy() && self.dirty.contains("motd"),
                        primary_button("Save MOTD"),
                    );
                    if save.clicked() {
                        self.save_motd();
                    }
                    self.saved_check(ui, "motd");
                    right_aligned(ui, |ui| {
                        if ui.button("Preview").clicked() {
                            self.motd_preview_open = true;
                        }
                        ui.add_space(6.0);
                        if ui.button("Upload image").clicked() {
                            self.upload_motd_image();
                        }
                    });
                });
            });

            card(ui, |ui| {
                section_label(ui, "Images");
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(
                        "Uploaded images are served by the game server automatically. The address below is used in the MOTD; replace it with a public URL if players connect over the internet. Recreate the container once after updating ServerBox.",
                    )
                    .size(11.5)
                    .color(MUTED),
                );
                ui.add_space(8.0);
                field_row(ui, "Image URL prefix", |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.motd_image_url_prefix)
                            .desired_width(320.0),
                    );
                    help(
                        ui,
                        "Address used for uploaded images. The default points at the server's image port; use a public URL for internet players.",
                    );
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let count = self.motd_images.len();
                    if ui.button(format!("Manage images ({count})")).clicked() {
                        self.refresh_motd_images();
                        self.motd_images_open = true;
                    }
                    ui.label(
                        egui::RichText::new("Opens the uploaded images in a separate window.")
                            .size(11.0)
                            .color(MUTED),
                    );
                });
            });
        });

        if self.motd_preview_open {
            let mut open = true;
            egui::Window::new("MOTD preview")
                .open(&mut open)
                .resizable(true)
                .default_width(820.0)
                .show(ui.ctx(), |ui| {
                    ui.label(
                        egui::RichText::new(
                            "Approximate in-game panel, 760 px wide. The game scales it to the client resolution.",
                        )
                        .size(11.5)
                        .color(MUTED),
                    );
                    ui.add_space(8.0);
                    egui::ScrollArea::vertical()
                        .id_salt("motd_preview_scroll")
                        .max_height(620.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            egui::Frame::default()
                                .fill(egui::Color32::from_rgb(28, 24, 20))
                                .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
                                .corner_radius(egui::CornerRadius::same(8))
                                .inner_margin(16.0)
                                .show(ui, |ui| {
                                    ui.set_width(760.0);
                                    let html = self.motd_text.clone();
                                    render_motd_html(self, ui, &html);
                                    ui.add_space(10.0);
                                    ui.separator();
                                    ui.label(
                                        egui::RichText::new("Shown on connect")
                                            .size(11.5)
                                            .color(MUTED),
                                    );
                                });
                        });
                });
            if !open {
                self.motd_preview_open = false;
            }
        }
        if self.motd_images_open {
            let mut open = true;
            egui::Window::new("MOTD images")
                .open(&mut open)
                .resizable(true)
                .default_width(560.0)
                .show(ui.ctx(), |ui| {
                    let images = self.motd_images.clone();
                    if images.is_empty() {
                        ui.label(egui::RichText::new("No images uploaded yet.").color(MUTED));
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("motd_images_window")
                            .max_height(380.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                for name in images {
                                    ui.horizontal(|ui| {
                                        ui.label(egui::RichText::new(&name).monospace());
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.button("Delete").clicked() {
                                                    self.confirm_delete_motd_image =
                                                        Some(name.clone());
                                                }
                                                ui.add_space(6.0);
                                                if ui.button("Insert").clicked() {
                                                    self.insert_motd_image(&name);
                                                }
                                            },
                                        );
                                    });
                                }
                            });
                    }
                });
            if !open {
                self.motd_images_open = false;
            }
        }
    }
    fn info_tab(&mut self, ui: &mut egui::Ui) {
        page_scope(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            page_header(
                ui,
                "Info",
                "About L4D2 ServerBox, its data folder and where components come from.",
            );

            card(ui, |ui| {
                ui.horizontal(|ui| {
                    if let Some(icon) = self.app_icon_texture(ui.ctx()) {
                        ui.add(egui::Image::new(&icon).fit_to_exact_size(egui::vec2(54.0, 54.0)));
                    }
                    ui.add_space(14.0);
                    ui.vertical(|ui| {
                        ui.label(egui::RichText::new("L4D2 ServerBox").size(23.0).strong());
                        ui.label(
                            egui::RichText::new(format!(
                                "Version {}  \u{00b7}  by NexPG  \u{00b7}  GPL-3.0-only",
                                serverbox_core::VERSION
                            ))
                            .size(11.5)
                            .color(MUTED),
                        );
                    });
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    key_label(ui, "Repository");
                    external_link(self, ui, "GitHub", serverbox_core::REPOSITORY);
                    ui.add_space(8.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new("Source code, release notes and issue tracker.")
                                .size(11.0)
                                .color(MUTED),
                        )
                        .truncate(),
                    );
                });
            });

            card(ui, |ui| {
                section_label(ui, "Storage");
                ui.add_space(4.0);
                let path = self.paths.root.display().to_string();
                let running =
                    self.snapshot.state == "running" || self.snapshot.playit_state == "running";
                ui.horizontal(|ui| {
                    let button_width = 124.0;
                    let path_width = (ui.available_width() - button_width - 10.0).max(140.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(path_width, 24.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            let response = ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&path).monospace().size(12.0),
                                )
                                .truncate(),
                            );
                            let _ = response.on_hover_text(&path);
                        },
                    );
                    let button = ui
                        .add_enabled(
                            !self.busy() && !running,
                            egui::Button::new("Change folder..."),
                        )
                        .on_hover_text(
                            "Move profiles, servers, addons, cfg, backups, logs and downloaded components to an empty folder on another disk. Stop the server first.",
                        )
                        .on_disabled_hover_text(if running {
                            "Stop the server before moving the data folder."
                        } else {
                            "Another action is already running."
                        });
                    if button.clicked() {
                        self.change_data_folder();
                    }
                });
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(
                            "All app files live here: profiles, copied addons, cfg, backups, logs and downloaded components. Docker's own image and named volumes are managed by Docker Desktop.",
                        )
                        .size(10.5)
                        .color(MUTED),
                    )
                    .wrap(),
                );
                ui.add_space(4.0);
                let crashes_dir = self.paths.crashes_dir(&self.profile.id);
                let reports = serverbox_core::crash::list_crash_reports(&crashes_dir);
                let summary = match reports.first().and_then(|path| path.file_name()) {
                    Some(name) => format!(
                        "{} saved - latest {}",
                        reports.len(),
                        name.to_string_lossy()
                    ),
                    None => "None saved yet".to_string(),
                };
                let crashes_path = crashes_dir.display().to_string();
                ui.horizontal(|ui| {
                    key_label(ui, "Crash reports");
                    let label = ui.add(
                        egui::Label::new(egui::RichText::new(&summary).size(11.0).color(MUTED))
                            .truncate(),
                    );
                    let _ = label.on_hover_text(&crashes_path);
                    if ui.button("Open folder").clicked() {
                        self.open_crash_folder();
                    }
                });
            });

            card(ui, |ui| {
                section_label(ui, "Downloads and sources");
                ui.add_space(3.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(
                            "Components the utility downloads and installs. Addons and previews come from your local Steam Workshop cache.",
                        )
                        .size(11.0)
                        .color(MUTED),
                    )
                    .wrap(),
                );
                let sources = serverbox_core::DOWNLOAD_SOURCES;
                ui.scope(|ui| {
                    ui.spacing_mut().item_spacing.x = 14.0;
                    ui.columns(3, |columns| {
                        for column in columns.iter_mut() {
                            column.spacing_mut().item_spacing.y = 2.0;
                        }
                        let per_column = sources.len().div_ceil(3);
                        for (index, source) in sources.iter().enumerate() {
                            let column = &mut columns[index / per_column];
                            column.add_space(4.0);
                            column.horizontal(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(source.name).strong().size(11.5),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(source.name);
                                ui.add_space(2.0);
                                external_link(self, ui, "Open", source.url);
                            });
                            column.add(
                                egui::Label::new(
                                    egui::RichText::new(source.note).size(10.5).color(MUTED),
                                )
                                .wrap(),
                            );
                            if let Some(license) = serverbox_core::license_label(source) {
                                column.label(
                                    egui::RichText::new(format!("License: {license}"))
                                        .size(10.0)
                                        .color(MUTED),
                                );
                            }
                        }
                    });
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    key_label(ui, "Server image");
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&self.image)
                                .monospace()
                                .size(11.0)
                                .color(MUTED),
                        )
                        .truncate(),
                    );
                });
            });

            card(ui, |ui| {
                section_label(ui, "Legal");
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new(
                        "Copyright (C) 2026 NexPG. Not affiliated with Valve Corporation. Left 4 Dead 2 and its content belong to Valve.",
                    )
                    .size(11.0)
                    .color(MUTED),
                );
            });
        });
    }

    fn console_tab(&mut self, ui: &mut egui::Ui) {
        page_scope(ui, |ui| {
            page_header(
                ui,
                "Console",
                "Run RCON commands on the running server. Enter sends, up and down arrows repeat history.",
            );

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
                let running = self.snapshot.state == "running";
                status_dot(ui, if running { SUCCESS } else { MUTED }, 9.0);
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new(if running {
                        "Connected to the server"
                    } else {
                        "Server is not running — commands will fail"
                    })
                    .color(if running { SUCCESS } else { MUTED }),
                );
                right_aligned(ui, |ui| {
                    if ui.button("Clear").clicked() {
                        self.console_lines.clear();
                    }
                });
            });
            ui.add_space(8.0);

            let height = (ui.available_height() - 28.0).max(260.0);
            egui::Frame::default()
                .fill(ui.visuals().extreme_bg_color)
                .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
                .corner_radius(egui::CornerRadius::same(10))
                .inner_margin(12.0)
                .show(ui, |ui| {
                    ui.set_min_height(height - 24.0);
                    egui::ScrollArea::vertical()
                        .stick_to_bottom(true)
                        .max_height(height - 70.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            for line in &self.console_lines {
                                let (color, text) = if line.command {
                                    (SUCCESS, egui::RichText::new(&line.text).monospace())
                                } else {
                                    (
                                        egui::Color32::from_rgb(221, 212, 198),
                                        egui::RichText::new(&line.text).monospace(),
                                    )
                                };
                                ui.add(egui::Label::new(text.color(color)).wrap());
                            }
                        });
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(">").monospace().color(SUCCESS));
                        let width = (ui.available_width() - 90.0).max(120.0);
                        let input = ui.add(
                            egui::TextEdit::singleline(&mut self.console_input)
                                .id_source("rcon_input")
                                .desired_width(width),
                        );
                        if ui.memory(|memory| memory.focused().is_none()) {
                            input.request_focus();
                        }
                        if ui.add(primary_button("Send")).clicked() || enter {
                            self.send_console_command();
                        }
                    });
                });
        });
    }
}

const NO_CAMPAIGN: usize = usize::MAX;
const ACCENT: egui::Color32 = egui::Color32::from_rgb(217, 194, 160);
const SUCCESS: egui::Color32 = egui::Color32::from_rgb(143, 203, 137);
const SCRIPT: egui::Color32 = egui::Color32::from_rgb(127, 168, 217);
const WARNING: egui::Color32 = egui::Color32::from_rgb(228, 178, 106);
const DANGER: egui::Color32 = egui::Color32::from_rgb(226, 139, 123);
const MUTED: egui::Color32 = egui::Color32::from_rgb(167, 156, 139);

/// Width every page centres itself inside, so all tabs share one rhythm.
const CONTENT_WIDTH: f32 = 1000.0;

/// Apply the single dark theme used by the whole utility.
fn apply_style(ctx: &egui::Context) {
    for theme in [egui::Theme::Dark, egui::Theme::Light] {
        ctx.style_mut_of(theme, |style| {
            use egui::{Color32, FontFamily, FontId, Shadow, TextStyle, Visuals};

            style.text_styles.insert(
                TextStyle::Heading,
                FontId::new(21.0, FontFamily::Proportional),
            );
            style
                .text_styles
                .insert(TextStyle::Body, FontId::new(14.0, FontFamily::Proportional));
            style.text_styles.insert(
                TextStyle::Button,
                FontId::new(14.0, FontFamily::Proportional),
            );
            style.text_styles.insert(
                TextStyle::Small,
                FontId::new(11.5, FontFamily::Proportional),
            );
            style.text_styles.insert(
                TextStyle::Monospace,
                FontId::new(13.0, FontFamily::Monospace),
            );

            let visuals = &mut style.visuals;
            visuals.dark_mode = true;
            *visuals = Visuals::dark();
            visuals.panel_fill = Color32::from_rgb(19, 16, 13);
            visuals.window_fill = Color32::from_rgb(27, 23, 19);
            visuals.faint_bg_color = Color32::from_rgb(31, 26, 22);
            visuals.extreme_bg_color = Color32::from_rgb(14, 12, 10);
            visuals.override_text_color = Some(Color32::from_rgb(237, 230, 217));
            visuals.weak_text_color = Some(MUTED);
            visuals.hyperlink_color = ACCENT;
            visuals.selection.bg_fill = Color32::from_rgb(138, 111, 74);
            visuals.selection.stroke = egui::Stroke::new(1.0, Color32::WHITE);
            visuals.window_corner_radius = egui::CornerRadius::same(10);
            visuals.menu_corner_radius = egui::CornerRadius::same(8);
            visuals.window_shadow = Shadow {
                offset: [0, 8],
                blur: 24,
                spread: 0,
                color: Color32::from_black_alpha(120),
            };
            visuals.popup_shadow = visuals.window_shadow;
            visuals.window_stroke = egui::Stroke::new(1.0, Color32::from_rgb(58, 50, 42));

            for widget in [
                &mut visuals.widgets.inactive,
                &mut visuals.widgets.hovered,
                &mut visuals.widgets.active,
                &mut visuals.widgets.open,
                &mut visuals.widgets.noninteractive,
            ] {
                widget.corner_radius = egui::CornerRadius::same(7);
            }
            visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(31, 26, 22);
            visuals.widgets.noninteractive.bg_stroke =
                egui::Stroke::new(1.0, Color32::from_rgb(58, 50, 42));
            visuals.widgets.inactive.bg_fill = Color32::from_rgb(44, 38, 31);
            visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(44, 38, 31);
            visuals.widgets.inactive.bg_stroke =
                egui::Stroke::new(1.0, Color32::from_rgb(69, 60, 50));
            visuals.widgets.hovered.bg_fill = Color32::from_rgb(56, 47, 38);
            visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(56, 47, 38);
            visuals.widgets.hovered.bg_stroke =
                egui::Stroke::new(1.0, Color32::from_rgb(90, 76, 61));
            visuals.widgets.active.bg_fill = Color32::from_rgb(67, 56, 45);
            visuals.widgets.active.weak_bg_fill = Color32::from_rgb(67, 56, 45);
            visuals.widgets.active.bg_stroke =
                egui::Stroke::new(1.0, Color32::from_rgb(110, 91, 70));
            visuals.widgets.open.bg_fill = Color32::from_rgb(53, 44, 35);

            style.spacing.item_spacing = egui::vec2(8.0, 8.0);
            style.spacing.button_padding = egui::vec2(12.0, 6.0);
            style.spacing.interact_size = egui::vec2(40.0, 28.0);
            style.spacing.menu_margin = egui::Margin::same(8);
            style.spacing.slider_width = 190.0;
            style.spacing.tooltip_width = 360.0;
            style.visuals.striped = false;
        });
    }
}

/// Space below the MOTD editor that is reserved for its button row, the Images
/// card and the bottom page margin. The editor grows into everything left.
const MOTD_BOTTOM_RESERVE: f32 = 300.0;

fn motd_editor_height(available: f32) -> f32 {
    (available - MOTD_BOTTOM_RESERVE).max(200.0)
}

/// Height reserved below the addon lists for their headers, per-column
/// controls, bottom buttons and frame margins. Notices and progress bars above
/// the lists therefore reduce the list height instead of pushing the page past
/// the fixed one-page bottom edge.
const ADDON_LIST_CHROME: f32 = 148.0;
const ADDON_LIST_MIN_HEIGHT: f32 = 140.0;
const ADDON_LIST_MAX_HEIGHT: f32 = 380.0;

fn addon_list_height(available: f32) -> f32 {
    (available - ADDON_LIST_CHROME).clamp(ADDON_LIST_MIN_HEIGHT, ADDON_LIST_MAX_HEIGHT)
}

/// The content column is already sized by the fixed window layout, so pages
/// just fill it. Kept as a named wrapper so every tab starts the same way.
fn page_scope(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    add(ui);
}

/// Row of controls pinned to the right, with a fixed height so it never
/// stretches the surrounding card.
fn right_aligned(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let width = ui.available_width();
    ui.allocate_ui_with_layout(
        egui::vec2(width, 30.0),
        egui::Layout::right_to_left(egui::Align::Center),
        add,
    );
}

/// Consistent page title block for every tab. User-controlled titles (the
/// server hostname) are truncated with a tooltip instead of pushing text past
/// the fixed page width or wrapping down.
fn page_header(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    let title_response =
        ui.add(egui::Label::new(egui::RichText::new(title).size(22.0).strong()).truncate());
    let _ = title_response.on_hover_text(title);
    ui.add(egui::Label::new(egui::RichText::new(subtitle).size(12.5).color(MUTED)).wrap());
    ui.add_space(10.0);
}

/// Small filled circle used for statuses.
fn status_dot(ui: &mut egui::Ui, color: egui::Color32, diameter: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(diameter, diameter), egui::Sense::hover());
    ui.painter()
        .circle_filled(rect.center(), diameter * 0.5, color);
}

/// Filled accent button for the one main action on a page.
fn primary_button(text: &str) -> egui::Button<'static> {
    egui::Button::new(
        egui::RichText::new(text.to_string())
            .strong()
            .color(egui::Color32::from_rgb(27, 21, 16)),
    )
    .fill(ACCENT)
    .corner_radius(egui::CornerRadius::same(7))
}

/// Equal-width summary tile: small caption on top, big value below.
fn stat_tile(
    ui: &mut egui::Ui,
    width: f32,
    label: &str,
    value: &str,
    color: egui::Color32,
) -> egui::Response {
    let width = width.max(60.0);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 62.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect(
        rect,
        10.0,
        ui.visuals().faint_bg_color,
        ui.visuals().widgets.noninteractive.bg_stroke,
        egui::StrokeKind::Inside,
    );
    let text_x = rect.left() + 14.0;
    let clips = painter.with_clip_rect(rect.shrink2(egui::vec2(10.0, 6.0)));
    let body = ui.style().text_styles[&egui::TextStyle::Body].clone();
    clips.text(
        egui::pos2(text_x, rect.top() + 11.0),
        egui::Align2::LEFT_TOP,
        label,
        egui::FontId::new(11.5, body.family.clone()),
        MUTED,
    );
    clips.text(
        egui::pos2(text_x, rect.top() + 29.0),
        egui::Align2::LEFT_TOP,
        value,
        egui::FontId::new(19.0, body.family),
        color,
    );
    response
}

/// Classify an addon the same way the server does: cosmetics have neither
/// maps nor scripts, scripts ship VScripts, everything else brings maps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AddonBadge {
    Map,
    Script,
    Cosmetic,
}

impl AddonBadge {
    fn for_addon(client_only: bool, has_scripts: bool) -> Self {
        if client_only {
            Self::Cosmetic
        } else if has_scripts {
            Self::Script
        } else {
            Self::Map
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Map => "map",
            Self::Script => "scripts",
            Self::Cosmetic => "cosmetic",
        }
    }

    fn color(self) -> egui::Color32 {
        match self {
            Self::Map => SUCCESS,
            Self::Script => SCRIPT,
            Self::Cosmetic => DANGER,
        }
    }
}

/// One visual container for a group of related controls.
fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::default()
        .fill(ui.visuals().faint_bg_color)
        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(12.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
    ui.add_space(8.0);
}

/// Small accent caption that groups fields inside a card.
fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(12.5).strong().color(ACCENT));
    ui.add_space(2.0);
}

fn addon_badge(client_only: bool, has_scripts: bool) -> AddonBadge {
    AddonBadge::for_addon(client_only, has_scripts)
}

/// Colored chip used for addon kinds and statuses.
fn badge(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    egui::Frame::default()
        .fill(color.gamma_multiply(0.18))
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin {
            left: 5,
            right: 5,
            top: 1,
            bottom: 1,
        })
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(9.5).strong().color(color));
        });
}

/// Left-aligned key label with a fixed width, so rows line up.
fn key_label(ui: &mut egui::Ui, label: &str) {
    ui.allocate_ui_with_layout(
        egui::vec2(150.0, 24.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.label(egui::RichText::new(label).color(MUTED));
        },
    );
}

/// Two-column row: fixed label column, flexible control column.
fn field_row(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        key_label(ui, label);
        add(ui);
    });
}

/// Caption above a full-width control, used by the quick settings grid.
fn labeled_field(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.label(egui::RichText::new(label).size(11.5).color(MUTED));
    ui.add_space(1.0);
    add(ui);
}

/// Sidebar navigation entry: full-width button with an accent when active.
fn nav_item(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let text = egui::RichText::new(label).size(14.0);
    let button = if selected {
        egui::Button::new(text.strong().color(egui::Color32::WHITE))
            .fill(ACCENT.gamma_multiply(0.16))
            .stroke(egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.45)))
    } else {
        egui::Button::new(text.color(MUTED))
            .fill(egui::Color32::TRANSPARENT)
            .stroke(egui::Stroke::NONE)
    };
    let width = ui.available_width();
    ui.add(button.corner_radius(7).min_size(egui::vec2(width, 34.0)))
}

/// Title row of a list panel, with the item count next to the title.
fn list_header(ui: &mut egui::Ui, title: &str, count: usize) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(title).size(15.0).strong());
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(count.to_string())
                .size(12.0)
                .color(MUTED),
        );
    });
    ui.add_space(2.0);
}

/// Fixed-width badge so every addon title starts at the same x.
fn badge_sized(ui: &mut egui::Ui, kind: AddonBadge, scanned: bool) {
    let (text, color) = if scanned {
        (kind.label(), kind.color())
    } else {
        ("scanning", MUTED)
    };
    ui.allocate_ui_with_layout(
        egui::vec2(56.0, 16.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| badge(ui, text, color),
    );
}

/// Compact warning/action row: dot, two wrapped text lines and one button
/// pinned right. Used by the Overview so several simultaneous notices still
/// fit without pushing the one-page layout past its bottom edge.
fn notice_action_card(
    ui: &mut egui::Ui,
    color: egui::Color32,
    title: &str,
    text: &str,
    action: &str,
    enabled: bool,
    hover: &str,
) -> bool {
    let mut clicked = false;
    egui::Frame::default()
        .fill(color.gamma_multiply(0.10))
        .stroke(egui::Stroke::new(1.0, color.gamma_multiply(0.45)))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(12, 7))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                status_dot(ui, color, 8.0);
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    let width = (ui.available_width() - 158.0).max(160.0);
                    ui.set_width(width);
                    ui.add(
                        egui::Label::new(egui::RichText::new(title).strong().color(color)).wrap(),
                    );
                    ui.add(
                        egui::Label::new(egui::RichText::new(text).size(11.5).color(MUTED)).wrap(),
                    );
                });
                right_aligned(ui, |ui| {
                    let button = ui
                        .add_enabled(enabled, primary_button(action))
                        .on_disabled_hover_text(hover);
                    if button.on_hover_text(hover).clicked() {
                        clicked = true;
                    }
                });
            });
        });
    ui.add_space(6.0);
    clicked
}

/// Informational banner: colored dot, short title and one sentence. It is
/// deliberately compact and wraps both lines so a notice pushes the page down
/// as little as possible and never escapes the fixed one-page area.
fn notice_card(ui: &mut egui::Ui, color: egui::Color32, title: &str, text: &str) {
    egui::Frame::default()
        .fill(color.gamma_multiply(0.10))
        .stroke(egui::Stroke::new(1.0, color.gamma_multiply(0.45)))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(12, 7))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                status_dot(ui, color, 8.0);
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    let width = (ui.available_width() - 2.0).max(80.0);
                    ui.set_width(width);
                    ui.add(
                        egui::Label::new(egui::RichText::new(title).strong().color(color)).wrap(),
                    );
                    ui.add(
                        egui::Label::new(egui::RichText::new(text).size(11.5).color(MUTED)).wrap(),
                    );
                });
            });
        });
    ui.add_space(6.0);
}

/// Display name for a live `mp_gamemode` value.
fn mode_label(mode: &str) -> String {
    match mode.to_ascii_lowercase().as_str() {
        "coop" => "Campaign".to_string(),
        "versus" => "Versus".to_string(),
        "survival" => "Survival".to_string(),
        "scavenge" => "Scavenge".to_string(),
        "realism" => "Realism".to_string(),
        other => other.to_string(),
    }
}

/// Display name for a live `z_difficulty` value.
fn difficulty_label(difficulty: &str) -> String {
    match difficulty.to_ascii_lowercase().as_str() {
        "easy" => "Easy".to_string(),
        "normal" => "Normal".to_string(),
        "hard" => "Advanced".to_string(),
        "impossible" => "Expert".to_string(),
        other => other.to_string(),
    }
}

fn copy_endpoint(ip: &str, port: u16) -> String {
    format!("{ip}:{port}")
}

/// Green up to 120 ms, yellow up to 230 ms, red above that.
fn ping_color(ms: u32) -> egui::Color32 {
    if ms <= 120 {
        SUCCESS
    } else if ms <= 230 {
        WARNING
    } else {
        DANGER
    }
}

/// The playit plan shown next to the masked agent key. The agent answers with
/// `has_premium`; until that reply arrives there is no reliable plan to show.
fn plan_label(connected: bool, plan: Option<bool>) -> &'static str {
    if !connected {
        return "—";
    }
    match plan {
        Some(true) => "Premium",
        Some(false) => "Free",
        None => "—",
    }
}

/// One aligned address line: [badge]  address  ping. The caller lays the rows
/// out in a grid so both columns line up.
fn address_row(
    ui: &mut egui::Ui,
    label: &str,
    color: egui::Color32,
    address: &str,
    ping: Option<u32>,
) {
    badge(ui, label, color);
    ui.label(egui::RichText::new(address).monospace().size(15.0).strong());
    match ping {
        Some(ms) => {
            ui.label(
                egui::RichText::new(format!("{ms} ms"))
                    .small()
                    .color(ping_color(ms)),
            )
            .on_hover_text(
                "A2S round trip. LAN is mostly server tick; playit includes the relay path.",
            );
        }
        None => {
            ui.label(egui::RichText::new("—").small().color(MUTED))
                .on_hover_text("Waiting for an A2S reply.");
        }
    }
}

/// LAN and playit rows in one grid, so the addresses start in the same column
/// and the pings line up under each other.
fn address_grid(
    ui: &mut egui::Ui,
    lan_address: &str,
    lan_ping: Option<u32>,
    playit: Option<(&str, Option<u32>)>,
) {
    egui::Grid::new("overview_addresses")
        .num_columns(3)
        .spacing([16.0, 6.0])
        .show(ui, |ui| {
            address_row(ui, "LAN", SUCCESS, lan_address, lan_ping);
            ui.end_row();
            if let Some((address, ping)) = playit {
                address_row(ui, "playit.gg", SCRIPT, address, ping);
                ui.end_row();
            }
        });
}

/// One interval for every statistic on a page. Overview polls faster than the
/// state-only Server/Internet pages; other tabs do not poll at all.
fn poll_interval(tab: Tab) -> Option<Duration> {
    match tab {
        Tab::Dashboard => Some(Duration::from_secs(2)),
        Tab::Containers | Tab::Internet => Some(Duration::from_secs(5)),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PollAction {
    Refresh,
    Wait(Duration),
    Idle,
}

/// What the snapshot poll should do now. `Wait` is important: without a
/// scheduled repaint egui sleeps and the statistics only update on the next
/// mouse or keyboard event, which looks like frozen CPU/RAM/ping values.
fn poll_action(active: bool, tab: Tab, elapsed: Duration) -> PollAction {
    if !active {
        return PollAction::Idle;
    }
    let Some(interval) = poll_interval(tab) else {
        return PollAction::Idle;
    };
    if elapsed >= interval {
        PollAction::Refresh
    } else {
        PollAction::Wait(interval - elapsed)
    }
}

/// Statistics are only refreshed while the utility window is actually in front
/// of the user. A fullscreen game or a minimized window pauses all polling.
fn window_active(focused: bool, minimized: bool, occluded: bool) -> bool {
    focused && !minimized && !occluded
}

/// A timed-out snapshot is accepted by the gate so the UI can leave the
/// endless Loading state. It carries the current epoch but is marked as
/// incomplete, which keeps every Start/Stop action hidden.
fn timeout_snapshot(mut previous: Snapshot, epoch: u64) -> Snapshot {
    previous.epoch = epoch;
    previous.scan_ok = false;
    previous
}

/// The UI may act on the server only after a Docker scan actually completed.
fn server_state_known(snapshot_ready: bool, scan_ok: bool) -> bool {
    snapshot_ready && scan_ok
}

/// A confirmation window stays open only while it is requested and its title
/// bar was not used. An action clears the request first, so the `open` value
/// captured at the start of the frame must not bring the window back.
fn dialog_stays_open(requested: bool, window_open: bool) -> bool {
    requested && window_open
}

/// The Overview always shows the LAN address and adds the playit address only
/// while the optional tunnel is actually live. playit can hand out a different
/// address between sessions, so a cached address must not be shown early.
fn overview_addresses(
    lan_ip: &str,
    port: u16,
    show_playit: bool,
    playit_address: Option<&str>,
) -> (String, Option<String>) {
    let lan = copy_endpoint(lan_ip, port);
    let playit = playit_address.filter(|_| show_playit).map(str::to_string);
    (lan, playit)
}

/// One decimal so an idle server still shows that the sample changes; the
/// value is a share of the allocated threads, not the whole PC.
fn cpu_label(percent: Option<f32>) -> String {
    percent
        .map(|value| format!("{value:.1}%"))
        .unwrap_or_else(|| "n/a".to_string())
}

/// "used / allocated MB" for the RAM tile. A missing or unlimited Docker limit
/// falls back to the profile value the app actually requested.
fn memory_label(used_mb: Option<f64>, limit_mb: Option<f64>, fallback_limit_mb: u32) -> String {
    let Some(used) = used_mb else {
        return "n/a".to_string();
    };
    let limit = limit_mb
        .filter(|limit| *limit > 0.0 && *limit < 1_000_000.0)
        .unwrap_or(fallback_limit_mb as f64);
    format!("{used:.0} / {limit:.0} MB")
}

/// Show that a key exists without copying the whole secret into a screenshot.
fn mask_secret(secret: &str) -> String {
    let secret = secret.trim();
    if secret.len() <= 8 {
        "••••".to_string()
    } else {
        format!("{}…{}", &secret[..4], &secret[secret.len() - 4..])
    }
}

/// A background playit task tags its message with the profile it belongs to.
/// Switching servers while the browser page is open must never save the key to
/// the newly selected server.
fn claim_payload<'a>(message: &'a str, prefix: &str, profile_id: &str) -> Option<&'a str> {
    let rest = message.strip_prefix(prefix)?;
    let (id, payload) = rest.split_once(' ').unwrap_or((rest, ""));
    (id == profile_id).then_some(payload)
}

/// One-line state for the Internet access card.
fn playit_status_text(
    connected: bool,
    enabled: bool,
    claiming: bool,
    agent_running: bool,
    server_running: bool,
) -> &'static str {
    if claiming {
        "Waiting for browser approval…"
    } else if !connected {
        "Not connected"
    } else if !enabled {
        "playit.gg disabled"
    } else if !server_running {
        // The relay shares the game container's network namespace, so a
        // stopped server means there is nothing to publish.
        "Tunnel starts with the server"
    } else if agent_running {
        "Tunnel running"
    } else {
        "Tunnel stopped"
    }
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
                    let prefix = app.motd_image_prefix();
                    let local = src
                        .strip_prefix("motd_images/")
                        .or_else(|| src.strip_prefix("motd_images\\"))
                        .or_else(|| src.strip_prefix(prefix.trim_end_matches('/')))
                        .map(|name| name.trim_start_matches('/'));
                    if let Some(name) = local
                        && !name.is_empty()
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

/// Message shown after checking for image updates. A missing previous image
/// also counts as a change, because it was downloaded just now.
fn image_update_message(before: Option<&str>, after: Option<&str>) -> &'static str {
    if before.is_some() && before == after {
        "Image is up to date"
    } else {
        "Image updated — recreate the container to use it"
    }
}

/// A save may recreate an existing running container, but it must never start
/// a server that the user stopped.
fn should_auto_recreate(created: bool, running: bool, recreate_needed: bool) -> bool {
    created && running && recreate_needed
}

/// The restart reminder only makes sense for an existing running container.
/// A stopped server is simply started later; it does not need a nag.
fn restart_prompt_visible(created: bool, running: bool, restart_required: bool) -> bool {
    created && running && restart_required
}

/// Progress updates keep the action busy until the final `[label]` message.
fn action_progress_message(message: impl std::fmt::Display) -> String {
    format!("[progress] {message}")
}

/// Match only the final message from `dispatch`, never a progress update.
fn parse_action_completion<'a>(
    pending: Option<&str>,
    message: &'a str,
) -> Option<(&'a str, &'a str)> {
    if message.starts_with("[progress] ") {
        return None;
    }
    let rest = message.strip_prefix('[')?;
    let (label, body) = rest.split_once(']')?;
    (pending == Some(label)).then_some((label, body.trim_start()))
}

/// Human status for the action currently running.
fn action_status(action: &str) -> &'static str {
    match action {
        "stop" => "Stopping…",
        "start" => "Starting…",
        "restart" => "Restarting…",
        "create" => "Creating…",
        "recreate" => "Recreating…",
        "remove" => "Removing…",
        "sync-ems" => "Syncing EMS…",
        "remove-addons" => "Removing addons…",
        "image-update" => "Checking image updates…",
        "playit-start" => "Starting the internet tunnel…",
        "playit-stop" => "Stopping the internet tunnel…",
        "playit-disconnect" => "Disconnecting playit.gg…",
        "data-dir" => "Moving data folder",
        _ => "Working…",
    }
}

fn titles_to_u64(titles: &HashMap<String, String>) -> HashMap<u64, String> {
    titles
        .iter()
        .filter_map(|(id, title)| Some((id.parse::<u64>().ok()?, title.clone())))
        .collect()
}

/// Workshop IDs that still need a title. Cached titles are skipped and the
/// same ID appearing in both the server and the local list is requested once.
fn unresolved_workshop_ids(
    server: &[AddonEntry],
    local: &[AddonEntry],
    titles: &HashMap<String, String>,
) -> Vec<u64> {
    let mut ids: Vec<u64> = server
        .iter()
        .chain(local.iter())
        .filter_map(|entry| {
            entry
                .path
                .strip_prefix("workshop/")?
                .trim_end_matches(".vpk")
                .parse::<u64>()
                .ok()
        })
        .filter(|id| !titles.contains_key(&id.to_string()))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn set_dirty(dirty: &mut HashSet<String>, key: &str, value: bool) {
    if value {
        dirty.insert(key.to_string());
    } else {
        dirty.remove(key);
    }
}

fn help(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new("?").color(MUTED).small())
        .on_hover_text(text);
}

fn open_url(app: &mut ServerBoxApp, url: &str) {
    #[cfg(windows)]
    let opened = std::process::Command::new("explorer").arg(url).spawn();
    #[cfg(not(windows))]
    let opened = std::process::Command::new("xdg-open").arg(url).spawn();
    if let Err(error) = opened {
        app.report_error("cannot open browser", error);
    }
}

/// Clickable link that really opens the default browser without flashing a
/// console window on Windows.
fn external_link(app: &mut ServerBoxApp, ui: &mut egui::Ui, label: &str, url: &str) {
    let response = ui.add(
        egui::Label::new(egui::RichText::new(label).color(ACCENT).underline())
            .sense(egui::Sense::click()),
    );
    if response.clicked() {
        open_url(app, url);
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(url);
}

fn default_motd_image_prefix() -> String {
    format!(
        "http://{}:{}",
        local_ip(),
        serverbox_core::docker::MOTD_HTTP_PORT
    )
}

fn motd_image_src(prefix: &str, name: &str) -> Option<String> {
    let prefix = prefix.trim().trim_end_matches('/');
    if !(prefix.starts_with("http://") || prefix.starts_with("https://")) {
        return None;
    }
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains('"')
        || name.contains('<')
        || name.contains('>')
    {
        return None;
    }
    let name = name
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    Some(format!("{prefix}/{name}"))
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
        112 + (hash % 48) as u8,
        82 + ((hash >> 4) % 28) as u8,
        52 + ((hash >> 8) % 24) as u8,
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
        if let Ok(path) = std::env::var("SERVERBOX_SHOT_TO") {
            use std::sync::atomic::{AtomicU32, Ordering};
            static FRAMES: AtomicU32 = AtomicU32::new(0);
            let frame = FRAMES.fetch_add(1, Ordering::Relaxed);
            let after = std::env::var("SERVERBOX_SHOT_AFTER")
                .ok()
                .and_then(|value| value.parse::<u32>().ok())
                .unwrap_or(30);
            if frame == after {
                ui.ctx().request_screenshot(move |image| {
                    let _ = image::save_buffer(
                        &path,
                        image.as_raw(),
                        image.width() as u32,
                        image.height() as u32,
                        image::ColorType::Rgba8,
                    );
                });
            } else {
                ui.ctx().request_repaint();
            }
        }
        self.refresh_dirty();
        if !self.zoom_applied {
            apply_style(ui.ctx());
            ui.ctx().set_zoom_factor(1.0);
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
        // A tab switch always refreshes the state once, even when the periodic
        // statistics are paused on that page.
        if self.tab != self.last_tab {
            self.last_tab = self.tab;
            self.snapshot_gate.invalidate(Instant::now());
            self.last_snapshot = Instant::now() - Duration::from_secs(10);
            self.last_playit_fetch = Instant::now() - Duration::from_secs(30);
        }
        let active = std::env::var("SERVERBOX_FORCE_ACTIVE").is_ok()
            || ui.ctx().input(|input| {
                window_active(
                    input.focused,
                    input.viewport().minimized.unwrap_or(false),
                    input.viewport().occluded.unwrap_or(false),
                )
            });
        // Pick up addons that appeared while a title batch was running, and
        // honour the retry backoff after a failed Steam request.
        if active
            && !self.titles_loading
            && Instant::now() >= self.title_retry_after
            && self.last_title_check.elapsed() >= Duration::from_secs(5)
        {
            self.last_title_check = Instant::now();
            self.load_addon_titles();
        }
        if active && self.last_docker_check.elapsed() > Duration::from_secs(15) {
            self.last_docker_check = Instant::now();
            let tx = self.tx.clone();
            let repaint = ui.ctx().clone();
            self.runtime.spawn(async move {
                let result = tokio::time::timeout(Duration::from_secs(8), async {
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
        let now = Instant::now();
        self.snapshot_gate.on_focus(active, now);
        if self.snapshot_gate.expired(now, Duration::from_secs(8)) {
            // Safety net for a focus event that did not produce an inactive
            // frame (minimized/occluded windows can skip redraws).
            self.snapshot_gate.invalidate(now);
        }
        if active {
            let full = self.tab == Tab::Dashboard;
            if !self.snapshot_gate.fresh() {
                self.refresh_snapshot(full);
            } else {
                match poll_action(active, self.tab, self.last_snapshot.elapsed()) {
                    PollAction::Refresh => self.refresh_snapshot(full),
                    PollAction::Wait(delay) => ui.ctx().request_repaint_after(delay),
                    PollAction::Idle => {}
                }
            }
        }
        // The public tunnel address changes only when the user edits the
        // tunnel, so a slow refresh is enough. Do not poll while no key exists.
        if active
            && self.last_playit_fetch.elapsed() > Duration::from_secs(20)
            && playit::secret_looks_valid(&self.profile.playit_secret)
            && (self.snapshot.state == "running"
                || matches!(self.tab, Tab::Containers | Tab::Internet)
                || self.profile.playit_enabled)
        {
            self.playit_refresh();
        }

        let previous_tab = self.tab;
        let close_requested = ui.input(|input| input.raw.viewport().close_requested());
        if close_requested && !self.dirty.is_empty() && !self.pending_close {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.pending_close = true;
        }
        // Fixed two-column layout. Panels are intentionally not used here:
        // inside eframe's root Ui they report the full window width to their
        // children, which pushed cards past the right edge. Explicit rects keep
        // every page inside the same box.
        let full = ui.max_rect();
        let status_height = 30.0;
        let sidebar_width = 196.0;
        let body_height = (full.height() - status_height).max(0.0);
        let status_rect = egui::Rect::from_min_size(
            egui::pos2(full.left(), full.bottom() - status_height),
            egui::vec2(full.width(), status_height),
        );
        let sidebar_rect =
            egui::Rect::from_min_size(full.min, egui::vec2(sidebar_width, body_height));
        let content_rect = egui::Rect::from_min_size(
            egui::pos2(full.left() + sidebar_width, full.top()),
            egui::vec2((full.width() - sidebar_width).max(0.0), body_height),
        );

        let chrome = egui::Color32::from_rgb(22, 18, 15);
        let divider = egui::Stroke::new(1.0, egui::Color32::from_rgb(48, 40, 33));
        ui.painter().rect_filled(sidebar_rect, 0.0, chrome);
        ui.painter().rect_filled(status_rect, 0.0, chrome);
        ui.painter()
            .vline(sidebar_rect.right(), sidebar_rect.y_range(), divider);
        ui.painter()
            .hline(status_rect.x_range(), status_rect.top(), divider);

        // Status bar.
        {
            let mut status = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(status_rect.shrink2(egui::vec2(14.0, 5.0)))
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            let text = if self.game_path_warning && !self.status.contains("Game folder") {
                "Game folder not found — specify the path to Left 4 Dead 2 in Addons".to_string()
            } else {
                self.status.clone()
            };
            let color = if text.starts_with("Error")
                || text.contains("Game folder not found")
                || text.contains("failed")
            {
                DANGER
            } else if text.contains("not found") || text.contains("OFFLINE") {
                WARNING
            } else {
                MUTED
            };
            let version = serverbox_core::VERSION.to_string();
            let text_width = (status.available_width() - 58.0).max(80.0);
            status.allocate_ui_with_layout(
                egui::vec2(text_width, 20.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    status_dot(ui, color, 8.0);
                    ui.add_space(2.0);
                    let response = ui.add(
                        egui::Label::new(egui::RichText::new(&text).size(12.0).color(color))
                            .truncate(),
                    );
                    let _ = response.on_hover_text(&text);
                },
            );
            status.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(version).size(11.0).color(MUTED));
            });
        }

        // Sidebar.
        {
            let mut side = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(sidebar_rect.shrink2(egui::vec2(12.0, 18.0)))
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            side.set_width(sidebar_rect.width() - 24.0);
            side.label(
                egui::RichText::new("L4D2")
                    .size(21.0)
                    .strong()
                    .color(ACCENT),
            );
            side.label(
                egui::RichText::new("SERVERBOX")
                    .size(10.5)
                    .strong()
                    .color(MUTED),
            );
            side.add_space(18.0);
            for (tab, label) in [
                (Tab::Dashboard, "Overview"),
                (Tab::Containers, "Server"),
                (Tab::Internet, "Internet"),
                (Tab::Addons, "Addons"),
                (Tab::Config, "Config"),
                (Tab::Motd, "MOTD"),
                (Tab::Console, "Console"),
                (Tab::Info, "Info"),
            ] {
                if nav_item(&mut side, self.tab == tab, label).clicked() {
                    self.tab = tab;
                }
                side.add_space(3.0);
            }
            side.add_space(10.0);
        }

        // Docker status pinned to the bottom of the sidebar.
        {
            let dock_rect = egui::Rect::from_min_size(
                egui::pos2(sidebar_rect.left() + 12.0, sidebar_rect.bottom() - 62.0),
                egui::vec2(sidebar_rect.width() - 24.0, 50.0),
            );
            let mut dock = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(dock_rect)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            dock.separator();
            dock.label(
                egui::RichText::new("DOCKER")
                    .size(10.0)
                    .strong()
                    .color(MUTED),
            );
            dock.horizontal(|ui| {
                let (color, text) = if self.docker_ok {
                    (SUCCESS, "Connected")
                } else {
                    (DANGER, "Not running")
                };
                status_dot(ui, color, 8.0);
                ui.add_space(2.0);
                ui.label(egui::RichText::new(text).size(12.0).color(color));
            });
        }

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

        // Page body inside the fixed content box, centred at CONTENT_WIDTH.
        {
            let inner = content_rect.shrink2(egui::vec2(18.0, 16.0));
            let page_width = inner.width().min(CONTENT_WIDTH);
            let page_pad = ((inner.width() - page_width) * 0.5).max(0.0);
            let page_rect = egui::Rect::from_min_size(
                egui::pos2(inner.left() + page_pad, inner.top()),
                egui::vec2(page_width, inner.height()),
            );
            let mut content = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(page_rect)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            match self.tab {
                Tab::Addons => self.addons_tab(&mut content),
                Tab::Console => self.console_tab(&mut content),
                Tab::Info => self.info_tab(&mut content),
                Tab::Dashboard => self.dashboard(&mut content),
                Tab::Internet => self.internet_tab(&mut content),
                Tab::Containers => self.containers_tab(&mut content),
                Tab::Config => self.config_tab(&mut content),
                Tab::Motd => self.motd_tab(&mut content),
            }
        }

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
        if self.cpu_picker_open {
            let mut open = true;
            let max_eff = self
                .cpu_picker_cores
                .iter()
                .map(|core| core.efficiency)
                .max()
                .unwrap_or(0);
            let min_eff = self
                .cpu_picker_cores
                .iter()
                .map(|core| core.efficiency)
                .min()
                .unwrap_or(0);
            let hybrid = max_eff != min_eff;
            let mut groups: std::collections::BTreeMap<(u16, u32), (u8, Vec<u32>)> =
                std::collections::BTreeMap::new();
            for core in &self.cpu_picker_cores {
                groups
                    .entry((core.group, core.core))
                    .or_insert_with(|| (core.efficiency, Vec::new()))
                    .1
                    .push(core.logical);
            }
            let limit = self.profile.cpu_cores as usize;
            let selected_cores = groups
                .iter()
                .filter(|(_, (_, ids))| ids.iter().any(|id| self.cpu_picker_selected.contains(id)))
                .count();
            egui::Window::new("CPU cores")
                .open(&mut open)
                .resizable(true)
                .default_width(500.0)
                .show(ui.ctx(), |ui| {
                    ui.label(
                        egui::RichText::new(
                            "Pick the cores the server may use. Auto uses the last performance cores.",
                        )
                        .size(11.5)
                        .color(MUTED),
                    );
                    ui.add_space(8.0);
                    egui::ScrollArea::vertical()
                        .id_salt("cpu_picker_scroll")
                        .max_height(340.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for (index, ((_group, _core), (efficiency, ids))) in
                                groups.iter().enumerate()
                            {
                                let tag = if hybrid {
                                    if *efficiency == max_eff { "P" } else { "E" }
                                } else {
                                    "CPU"
                                };
                                let core_selected = ids
                                    .iter()
                                    .any(|id| self.cpu_picker_selected.contains(id));
                                for (thread, id) in ids.iter().enumerate() {
                                    let mut checked = self.cpu_picker_selected.contains(id);
                                    let can_toggle = checked
                                        || core_selected
                                        || selected_cores < limit;
                                    let label = if hybrid {
                                        format!(
                                            "Core {} · Thread {}   ({tag}, CPU {id})",
                                            index + 1,
                                            thread
                                        )
                                    } else {
                                        format!(
                                            "Core {} · Thread {}   (CPU {id})",
                                            index + 1,
                                            thread
                                        )
                                    };
                                    ui.add_enabled_ui(can_toggle, |ui| {
                                        if ui.checkbox(&mut checked, label).changed() {
                                            if checked {
                                                self.cpu_picker_selected.insert(*id);
                                            } else {
                                                self.cpu_picker_selected.remove(id);
                                            }
                                        }
                                    })
                                    .response
                                    .on_disabled_hover_text(format!(
                                        "Limit: {} physical core(s). Uncheck another core first.",
                                        limit
                                    ));
                                }
                                ui.add_space(2.0);
                            }
                        });
                    ui.add_space(8.0);
                    let count = self.cpu_picker_selected.len();
                    let over_limit = selected_cores > limit;
                    let color = if over_limit { DANGER } else { MUTED };
                    ui.label(
                        egui::RichText::new(format!(
                            "{} core{} · {count} thread{} · limit {} core{}",
                            selected_cores,
                            if selected_cores == 1 { "" } else { "s" },
                            if count == 1 { "" } else { "s" },
                            limit,
                            if limit == 1 { "" } else { "s" },
                        ))
                        .color(color),
                    );
                    if over_limit {
                        ui.label(
                            egui::RichText::new(
                                "Too many physical cores selected. Uncheck a core or raise the CPU cores limit.",
                            )
                            .size(11.5)
                            .color(DANGER),
                        );
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("Auto (last cores)").clicked() {
                            self.profile.cpu_set.clear();
                            self.dirty.insert("resources".to_string());
                            self.cpu_picker_open = false;
                            self.save_profile();
                        }
                        let apply = ui.add_enabled(
                            count > 0 && !over_limit,
                            primary_button("Apply and recreate"),
                        );
                        if apply.clicked() {
                            let mut ids: Vec<u32> =
                                self.cpu_picker_selected.iter().copied().collect();
                            ids.sort_unstable();
                            self.profile.cpu_set =
                                ids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
                            self.dirty.insert("resources".to_string());
                            self.cpu_picker_open = false;
                            self.save_profile();
                        }
                        if ui.button("Cancel").clicked() {
                            self.cpu_picker_open = false;
                        }
                    });
                });
            if !open {
                self.cpu_picker_open = false;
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
        self.confirm_delete = dialog_stays_open(self.confirm_delete, confirm_open);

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
        self.confirm_remove_container =
            dialog_stays_open(self.confirm_remove_container, remove_open);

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
                        let mut removed = Vec::new();
                        match addons::remove_addons_with_report(&server_dir, &selected, false) {
                            Ok(paths) => {
                                let count = paths.len();
                                self.status = format!("Deleted {count} addons");
                                if count > 0 {
                                    self.addons_restart_notice = true;
                                }
                                removed = paths;
                            }
                            Err(error) => self.status = format!("Error: {error}"),
                        }
                        self.selected_server.clear();
                        self.refresh_server_addons();
                        self.refresh_campaigns();
                        self.confirm_delete_selected_addons = false;
                        self.remove_addons_from_engine_volume(removed, false);
                    }
                });
            });
        self.confirm_delete_selected_addons =
            dialog_stays_open(self.confirm_delete_selected_addons, del_sel_open);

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
                        let mut removed = Vec::new();
                        match addons::remove_addons_with_report(&server_dir, &[], true) {
                            Ok(paths) => {
                                let count = paths.len();
                                self.status = format!("Deleted {count} addons");
                                if count > 0 {
                                    self.addons_restart_notice = true;
                                }
                                removed = paths;
                            }
                            Err(error) => self.status = format!("Error: {error}"),
                        }
                        self.selected_server.clear();
                        self.refresh_server_addons();
                        self.refresh_campaigns();
                        self.confirm_delete_all_addons = false;
                        self.remove_addons_from_engine_volume(removed, true);
                    }
                });
            });
        self.confirm_delete_all_addons =
            dialog_stays_open(self.confirm_delete_all_addons, del_all_open);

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
        self.port_popup = dialog_stays_open(self.port_popup, popup_open);
    }
}

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt().with_env_filter("warn").init();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("L4D2 ServerBox")
            .with_inner_size([1280.0, 900.0])
            .with_min_inner_size(egui::vec2(1280.0, 900.0))
            .with_position(egui::pos2(80.0, 40.0))
            .with_resizable(false)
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

    fn entry(path: &str) -> AddonEntry {
        AddonEntry {
            path: path.to_string(),
            enabled: true,
        }
    }

    #[test]
    fn restart_prompt_hidden_for_stopped_server() {
        assert!(!restart_prompt_visible(true, false, true));
        assert!(!restart_prompt_visible(false, false, true));
        assert!(restart_prompt_visible(true, true, true));
        assert!(!restart_prompt_visible(true, true, false));
    }

    #[test]
    fn saving_settings_never_starts_a_stopped_server() {
        assert!(!should_auto_recreate(true, false, true));
        assert!(!should_auto_recreate(false, false, true));
        assert!(should_auto_recreate(true, true, true));
        assert!(!should_auto_recreate(true, true, false));
    }

    #[test]
    fn action_progress_messages_do_not_end_the_busy_action() {
        let progress = action_progress_message("starting the container");
        assert_eq!(progress, "[progress] starting the container");
        assert!(
            parse_action_completion(Some("start"), &progress).is_none(),
            "a progress message must keep Start disabled until the action finishes"
        );
        assert!(parse_action_completion(Some("data-dir"), &progress).is_none());
        assert!(
            parse_action_completion(Some("progress"), &progress).is_none(),
            "the progress channel itself must never be treated as a completion label"
        );
        assert_eq!(
            parse_action_completion(Some("start"), "[start] start completed for l4d2-serverbox"),
            Some(("start", "start completed for l4d2-serverbox"))
        );
        assert!(parse_action_completion(Some("stop"), "[start] start completed").is_none());
    }

    #[test]
    fn action_status_names_the_new_actions() {
        assert_eq!(action_status("sync-ems"), "Syncing EMS…");
        assert_eq!(action_status("image-update"), "Checking image updates…");
        assert_eq!(action_status("stop"), "Stopping…");
        assert_eq!(
            action_status("playit-start"),
            "Starting the internet tunnel…"
        );
        assert_eq!(
            action_status("playit-stop"),
            "Stopping the internet tunnel…"
        );
        assert_eq!(action_status("whatever"), "Working…");
    }

    #[test]
    fn playit_secret_is_masked() {
        assert_eq!(
            mask_secret("0123456789abcdef"),
            "0123…cdef",
            "the card must not print the whole agent key"
        );
        assert_eq!(mask_secret("short"), "••••");
        assert_eq!(mask_secret(""), "••••");
    }

    #[test]
    fn claim_messages_are_bound_to_their_profile() {
        assert_eq!(
            claim_payload(
                "[playit-secret] default 0123",
                "[playit-secret] ",
                "default"
            ),
            Some("0123")
        );
        assert_eq!(
            claim_payload(
                "[playit-secret] server2 0123",
                "[playit-secret] ",
                "default"
            ),
            None,
            "a key claimed for another server must not be saved here"
        );
        assert_eq!(
            claim_payload(
                "[playit-cancelled] default",
                "[playit-cancelled] ",
                "default"
            ),
            Some("")
        );
        assert_eq!(
            claim_payload("[playit-error] default boom", "[playit-error] ", "default"),
            Some("boom")
        );
        assert_eq!(
            claim_payload("[other] default x", "[playit-secret] ", "default"),
            None
        );
    }

    #[test]
    fn playit_card_explains_every_state() {
        assert_eq!(
            playit_status_text(false, false, false, false, false),
            "Not connected"
        );
        assert_eq!(
            playit_status_text(true, false, false, false, false),
            "playit.gg disabled",
            "a saved key with the internet mode off must stay LAN only"
        );
        assert_eq!(
            playit_status_text(true, true, false, false, false),
            "Tunnel starts with the server"
        );
        assert_eq!(
            playit_status_text(true, true, false, false, true),
            "Tunnel stopped"
        );
        assert_eq!(
            playit_status_text(true, true, false, true, true),
            "Tunnel running"
        );
        assert_eq!(
            playit_status_text(true, true, false, true, false),
            "Tunnel starts with the server",
            "a stopped server has no loopback to publish, even if the relay is still up"
        );
        assert_eq!(
            playit_status_text(false, true, true, false, false),
            "Waiting for browser approval…",
            "an active browser approval wins over the missing key"
        );
    }

    #[test]
    fn image_update_message_distinguishes_a_changed_image() {
        assert_eq!(
            image_update_message(Some("sha256:a"), Some("sha256:a")),
            "Image is up to date"
        );
        assert_eq!(
            image_update_message(Some("sha256:a"), Some("sha256:b")),
            "Image updated — recreate the container to use it"
        );
        assert_eq!(
            image_update_message(None, Some("sha256:b")),
            "Image updated — recreate the container to use it"
        );
    }

    #[test]
    fn motd_image_src_requires_an_http_prefix_and_a_safe_name() {
        assert_eq!(
            motd_image_src("https://example.com/motd_images/", "photo.jpg").as_deref(),
            Some("https://example.com/motd_images/photo.jpg")
        );
        assert!(motd_image_src("motd_images", "photo.jpg").is_none());
        assert!(motd_image_src("https://example.com", "../evil.jpg").is_none());
        assert!(motd_image_src("https://example.com", "a\"b.jpg").is_none());
    }

    #[test]
    fn motd_editor_grows_into_the_available_height() {
        assert_eq!(motd_editor_height(727.0), 427.0);
        assert_eq!(motd_editor_height(300.0), 200.0);
    }

    #[test]
    fn addon_lists_shrink_before_notices_or_progress_overflow_the_page() {
        assert_eq!(addon_list_height(700.0), 380.0);
        assert_eq!(
            addon_list_height(480.0),
            332.0,
            "a 220 px alert stack must take space from the inner list"
        );
        assert_eq!(addon_list_height(100.0), 140.0);
    }

    #[test]
    fn unresolved_workshop_ids_skip_cached_and_dedupe() {
        let server = vec![
            entry("workshop/111.vpk"),
            entry("workshop/222.vpk"),
            entry("santa_monica.vpk"),
        ];
        let local = vec![entry("workshop/222.vpk"), entry("workshop/333.vpk")];
        let mut titles = HashMap::new();
        titles.insert("111".to_string(), "Known addon".to_string());

        // 111 is cached, the non-workshop VPK is ignored, 222 is requested once.
        assert_eq!(
            unresolved_workshop_ids(&server, &local, &titles),
            vec![222, 333]
        );
    }

    #[test]
    fn live_mode_and_difficulty_labels_are_human_readable() {
        assert_eq!(mode_label("coop"), "Campaign");
        assert_eq!(mode_label("SURVIVAL"), "Survival");
        assert_eq!(mode_label("custom"), "custom");
        assert_eq!(difficulty_label("hard"), "Advanced");
        assert_eq!(difficulty_label("Impossible"), "Expert");
    }

    #[test]
    fn addon_badge_colors_map_green_scripts_blue_cosmetic_red() {
        assert_eq!(AddonBadge::for_addon(false, false), AddonBadge::Map);
        assert_eq!(AddonBadge::for_addon(false, true), AddonBadge::Script);
        assert_eq!(
            AddonBadge::for_addon(true, true),
            AddonBadge::Cosmetic,
            "a cosmetic addon wins over a script flag"
        );
        assert_eq!(AddonBadge::Map.label(), "map");
        assert_eq!(AddonBadge::Script.label(), "scripts");
        assert_eq!(AddonBadge::Cosmetic.label(), "cosmetic");
        assert_eq!(AddonBadge::Map.color(), SUCCESS);
        assert_eq!(AddonBadge::Script.color(), SCRIPT);
        assert_eq!(AddonBadge::Cosmetic.color(), DANGER);
    }

    #[test]
    fn fallback_preview_colors_stay_warm() {
        for name in ["c8m1_apartment", "santa_monica", "whisper", "custom_map"] {
            let (r, g, b) = color_for(name);
            assert!(
                r >= g && g >= b,
                "fallback map art must use the warm beige palette, got {name}: ({r}, {g}, {b})"
            );
        }
    }

    #[test]
    fn copy_endpoint_includes_ip_and_port() {
        assert_eq!(copy_endpoint("10.81.135.230", 27015), "10.81.135.230:27015");
    }

    #[test]
    fn playit_plan_label_uses_the_agent_flag() {
        assert_eq!(plan_label(true, Some(true)), "Premium");
        assert_eq!(plan_label(true, Some(false)), "Free");
        assert_eq!(plan_label(true, None), "—");
        assert_eq!(plan_label(false, Some(true)), "—");
    }

    #[test]
    fn ping_colors_follow_the_green_yellow_red_thresholds() {
        assert_eq!(ping_color(0), SUCCESS);
        assert_eq!(ping_color(120), SUCCESS);
        assert_eq!(ping_color(121), WARNING);
        assert_eq!(ping_color(230), WARNING);
        assert_eq!(ping_color(231), DANGER);
    }

    #[test]
    fn memory_tile_shows_used_out_of_the_allocated_limit() {
        assert_eq!(
            memory_label(Some(397.2), Some(4608.0), 4608),
            "397 / 4608 MB"
        );
        assert_eq!(
            memory_label(Some(397.2), Some(0.0), 4608),
            "397 / 4608 MB",
            "an unlimited/zero Docker limit falls back to the profile"
        );
        assert_eq!(
            memory_label(Some(397.2), None, 4608),
            "397 / 4608 MB",
            "a missing Docker limit falls back to the profile"
        );
        assert_eq!(memory_label(None, Some(4608.0), 4608), "n/a");
    }

    #[test]
    fn stats_poll_runs_at_a_steady_interval() {
        assert_eq!(
            poll_action(false, Tab::Dashboard, Duration::from_secs(9)),
            PollAction::Idle,
            "an unfocused window must not poll"
        );
        assert_eq!(
            poll_action(true, Tab::Dashboard, Duration::from_millis(500)),
            PollAction::Wait(Duration::from_millis(1500)),
            "the UI must wake itself up for the rest of the interval"
        );
        assert_eq!(
            poll_action(true, Tab::Dashboard, Duration::from_secs(2)),
            PollAction::Refresh
        );
        assert_eq!(
            poll_action(true, Tab::Containers, Duration::from_secs(3)),
            PollAction::Wait(Duration::from_secs(2))
        );
        assert_eq!(
            poll_action(true, Tab::Internet, Duration::from_secs(5)),
            PollAction::Refresh
        );
        assert_eq!(
            poll_action(true, Tab::Addons, Duration::from_secs(60)),
            PollAction::Idle
        );
    }

    #[test]
    fn cpu_tile_keeps_one_decimal() {
        assert_eq!(cpu_label(Some(1.26)), "1.3%");
        assert_eq!(cpu_label(Some(100.0)), "100.0%");
        assert_eq!(cpu_label(None), "n/a");
    }

    #[test]
    fn stats_pause_when_the_window_is_not_in_front() {
        assert!(window_active(true, false, false));
        assert!(
            !window_active(false, false, false),
            "an unfocused window (fullscreen game, alt-tab) must pause polling"
        );
        assert!(!window_active(true, true, false), "minimized window");
        assert!(!window_active(true, false, true), "fully occluded window");
    }

    #[test]
    fn snapshot_gate_ends_loading_after_a_fresh_snapshot_arrives() {
        let now = Instant::now();
        let mut gate = SnapshotGate::new(now);
        assert!(gate.loading(true, false));
        assert!(
            !gate.accept(1, now),
            "a snapshot from an old epoch must be ignored"
        );
        assert!(gate.loading(true, false));
        assert!(
            !gate.loading(true, true),
            "an action in progress has its own status text"
        );
        assert!(
            !gate.loading(false, false),
            "without Docker the scan state is more useful than a loading label"
        );
        assert!(gate.accept(0, now));
        assert!(
            !gate.loading(true, false),
            "the UI must leave Loading after accepting the current snapshot"
        );
    }

    #[test]
    fn snapshot_gate_focus_return_invalidates_once_and_waits_for_a_new_epoch() {
        let now = Instant::now();
        let mut gate = SnapshotGate::new(now);
        assert!(gate.accept(0, now));
        gate.on_focus(false, now + Duration::from_secs(1));
        assert!(
            gate.loading(true, false),
            "an unfocused window hides the snapshot"
        );
        gate.on_focus(true, now + Duration::from_secs(2));
        assert!(
            gate.loading(true, false),
            "focus return must wait for a new snapshot"
        );
        let epoch = gate.epoch();
        assert!(!gate.accept(0, now + Duration::from_secs(3)));
        assert!(gate.accept(epoch, now + Duration::from_secs(3)));
        assert!(!gate.loading(true, false));
        // Repeated active frames must not invalidate again, or the UI would
        // reload forever.
        gate.on_focus(true, now + Duration::from_secs(4));
        assert!(!gate.loading(true, false));
        assert_eq!(gate.epoch(), epoch);
    }

    #[test]
    fn snapshot_gate_expires_an_old_fresh_snapshot() {
        let now = Instant::now();
        let mut gate = SnapshotGate::new(now);
        assert!(gate.accept(0, now));
        assert!(!gate.expired(now + Duration::from_secs(8), Duration::from_secs(8)));
        assert!(gate.expired(now + Duration::from_secs(9), Duration::from_secs(8)));
        gate.invalidate(now + Duration::from_secs(9));
        assert!(
            !gate.expired(now + Duration::from_secs(60), Duration::from_secs(8)),
            "an already invalidated snapshot needs no second expiry"
        );
    }

    #[test]
    fn a_timed_out_snapshot_is_incomplete_but_ends_loading() {
        let now = Instant::now();
        let mut gate = SnapshotGate::new(now);
        assert!(gate.timed_out(now + Duration::from_secs(12), Duration::from_secs(10)));
        let mut previous = Snapshot {
            state: "running".to_string(),
            created: true,
            scan_ok: true,
            ..Snapshot::default()
        };
        previous.epoch = 0;
        let snapshot = timeout_snapshot(previous, gate.epoch());
        assert_eq!(snapshot.epoch, gate.epoch());
        assert!(
            !snapshot.scan_ok,
            "a timeout must be marked incomplete so no stale Start/Stop is shown"
        );
        assert!(!server_state_known(true, snapshot.scan_ok));
        assert!(gate.accept(snapshot.epoch, now));
        assert!(
            !gate.loading(true, false),
            "a timed-out scan must leave the endless Loading state"
        );
    }

    #[test]
    fn server_actions_need_a_completed_docker_scan() {
        assert!(server_state_known(true, true));
        assert!(!server_state_known(true, false));
        assert!(!server_state_known(false, true));
        assert!(!server_state_known(false, false));
    }

    #[test]
    fn a_confirmed_dialog_closes_even_while_egui_still_reports_it_open() {
        assert!(dialog_stays_open(true, true));
        assert!(
            !dialog_stays_open(false, true),
            "an action clears the request; the stale open flag must not reopen the dialog"
        );
        assert!(
            !dialog_stays_open(true, false),
            "the title-bar X closes the dialog"
        );
    }

    #[test]
    fn overview_keeps_lan_and_adds_playit_only_when_the_tunnel_is_live() {
        let (lan, playit) =
            overview_addresses("192.168.1.90", 27016, false, Some("147.185.221.220:11353"));
        assert_eq!(lan, "192.168.1.90:27016");
        assert_eq!(
            playit, None,
            "a cached playit address must stay hidden until the tunnel is live"
        );

        let (lan, playit) =
            overview_addresses("192.168.1.90", 27016, true, Some("147.185.221.220:11353"));
        assert_eq!(lan, "192.168.1.90:27016", "LAN stays visible");
        assert_eq!(playit.as_deref(), Some("147.185.221.220:11353"));

        let (_, playit) = overview_addresses("192.168.1.90", 27016, true, None);
        assert_eq!(playit, None);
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
