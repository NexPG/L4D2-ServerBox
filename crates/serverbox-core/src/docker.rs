// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bollard::Docker;
use bollard::container::LogOutput;
use bollard::models::{ContainerCreateBody, HostConfig, PortBinding};
use bollard::query_parameters::{
    CreateContainerOptionsBuilder, CreateImageOptionsBuilder, ListContainersOptionsBuilder,
    LogsOptionsBuilder, RemoveContainerOptionsBuilder, StatsOptionsBuilder,
    StopContainerOptionsBuilder,
};
use futures_util::StreamExt;

use crate::config::{AppPaths, LABEL_MANAGED, LABEL_PROFILE, ServerProfile};
use crate::error::{Error, Result};

/// Hide the console window that Windows would otherwise flash for every
/// `docker` process spawned by the GUI.
fn quiet(command: tokio::process::Command) -> tokio::process::Command {
    #[cfg(windows)]
    {
        let mut command = command;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        command
    }
    #[cfg(not(windows))]
    {
        command
    }
}

/// Derived image that turns the upstream image's symlinked `cfg`/`addons`
/// directories into real directories so Docker volumes can be mounted over
/// them. The base image's 9 GB of game files are reused as layers.
///
/// The game's own 32-bit `libstdc++`/`libgcc_s` are deliberately kept: newer
/// builds make the engine deadlock while it scans a large addons folder, so it
/// stops after `Server is hibernating` and never reaches `Host_NewGame` or
/// Steam. MetaMod/SourceMod run fine with the libs shipped in the base image.
pub const RUNTIME_IMAGE_PREFIX: &str = "l4d2-serverbox:runtime";

/// Bumped whenever `runtime_dockerfile` or the entrypoint changes so existing
/// installs rebuild the derived image instead of silently reusing a stale one.
const RUNTIME_IMAGE_VERSION: u32 = 6;

/// Stable per-base tag so switching the base image never reuses a stale runtime.
pub fn runtime_image_tag(base: &str) -> String {
    let seeded = format!("{RUNTIME_IMAGE_VERSION}|{base}");
    let hash = seeded.bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    format!("{RUNTIME_IMAGE_PREFIX}-{hash:016x}")
}

/// Container entrypoint: starts the MOTD image server, supervises `srcds` and
/// writes a host-visible crash report whenever the engine dies unexpectedly.
/// It keeps the original auto-restart loop (10 seconds) so a crash still
/// recovers automatically, while copying the end of `console.log` before the
/// next start overwrites it.
pub fn runtime_entrypoint_script() -> &'static str {
    r#"#!/bin/sh
# L4D2 ServerBox container entrypoint: serves MOTD images and records crash reports.

LOG_DIR=/var/log/serverbox
CONSOLE_LOG=/home/louis/l4d2/left4dead2/console.log
MAX_REPORTS=20
MAX_LINES=400

START_MAP=""
previous=""
for arg in "$@"; do
  if [ "$previous" = "+map" ]; then
    START_MAP="$arg"
  fi
  previous="$arg"
done

mkdir -p /home/louis/l4d2/left4dead2/motd_images 2>/dev/null || true
mkdir -p "$LOG_DIR" 2>/dev/null || true
/bin/busybox httpd -f -p 27080 -h /home/louis/l4d2/left4dead2/motd_images >/dev/null 2>&1 &

stopping=0
child=""
sleeper=""

stop_server() {
  stopping=1
  if [ -n "$sleeper" ]; then
    kill "$sleeper" 2>/dev/null
  fi
  if [ -n "$child" ]; then
    kill -TERM "$child" 2>/dev/null
  fi
}
trap stop_server TERM INT

describe_status() {
  code=$1
  if [ "$code" -gt 128 ]; then
    signal=$((code - 128))
    case "$signal" in
      4) label="SIGILL (illegal instruction)" ;;
      6) label="SIGABRT (abort)" ;;
      7) label="SIGBUS (bus error)" ;;
      8) label="SIGFPE (arithmetic exception)" ;;
      9) label="SIGKILL (killed, possibly out of memory)" ;;
      11) label="SIGSEGV (segmentation fault)" ;;
      *) label="signal $signal" ;;
    esac
    printf 'signal %s: %s' "$signal" "$label"
  else
    printf 'exit code %s' "$code"
  fi
}

write_report() {
  code=$1
  stamp=$(date -u '+%Y%m%d-%H%M%S')
  report="$LOG_DIR/crash-$stamp.log"
  suffix=1
  while [ -e "$report" ]; do
    report="$LOG_DIR/crash-$stamp-$suffix.log"
    suffix=$((suffix + 1))
  done
  {
    echo "=== L4D2 ServerBox crash report ==="
    echo "Time: $(date -u '+%Y-%m-%d %H:%M:%S UTC')"
    echo "Server: ${HOSTNAME:-unknown}"
    echo "Map at launch: ${START_MAP:-unknown}"
    echo "Reason: $(describe_status "$code")"
    echo
    echo "--- Engine console.log (last $MAX_LINES lines) ---"
    if [ -f "$CONSOLE_LOG" ]; then
      tail -n "$MAX_LINES" "$CONSOLE_LOG" 2>/dev/null
    else
      echo "(console.log was not created)"
    fi
    echo "--- End of console.log ---"
  } > "$report" 2>/dev/null || true
  if [ -s "$report" ]; then
    echo "Crash report saved: $report"
  else
    echo "Warning: could not write crash report to $report"
  fi
}

prune_reports() {
  count=$(find "$LOG_DIR" -maxdepth 1 -type f -name 'crash-*.log' 2>/dev/null | wc -l)
  while [ "$count" -gt "$MAX_REPORTS" ]; do
    oldest=$(ls -1t "$LOG_DIR"/crash-*.log 2>/dev/null | tail -n 1)
    [ -n "$oldest" ] || break
    rm -f "$oldest" || break
    count=$((count - 1))
  done
}

while :; do
  if [ "$stopping" -ne 0 ]; then
    exit 0
  fi
  echo "Server will auto-restart if there is a crash."
  ./srcds_run -norestart "$@" &
  child=$!
  wait "$child"
  code=$?
  child=""
  if [ "$stopping" -ne 0 ]; then
    exit 0
  fi
  if [ "$code" -eq 0 ]; then
    exit 0
  fi
  write_report "$code"
  prune_reports
  echo "$(date -u): Server crash recorded ($(describe_status "$code")); restart in 10 seconds"
  sleep 10 &
  sleeper=$!
  wait "$sleeper" 2>/dev/null
  sleeper=""
done
"#
}

pub fn runtime_dockerfile(base: &str) -> String {
    format!(
        "FROM {base}\n\
         USER root\n\
         RUN rm -f /home/louis/l4d2/left4dead2/addons /home/louis/l4d2/left4dead2/cfg \\\n\
         && mkdir -p /home/louis/l4d2/left4dead2/addons /home/louis/l4d2/left4dead2/cfg /home/louis/l4d2/left4dead2/ems \\\n\
         && chown louis:louis /home/louis/l4d2/left4dead2/ems \\\n\
         && ln -sfn cfg/motd.txt /home/louis/l4d2/left4dead2/motd.txt\n\
         COPY --from=busybox:1.36-musl /bin/busybox /bin/busybox\n\
         COPY serverbox-entrypoint.sh /usr/local/bin/serverbox-entrypoint.sh\n\
         RUN chmod +x /usr/local/bin/serverbox-entrypoint.sh && chown louis:louis /usr/local/bin/serverbox-entrypoint.sh\n\
         EXPOSE 27080\n\
         USER louis\n"
    )
}

/// Docker volume that holds the engine-visible addons. The engine does not
/// reliably enumerate a Windows bind-mounted directory, so the host addons are
/// mirrored into a volume inside the Docker VM.
pub fn addons_volume_name(profile_id: &str) -> String {
    format!("serverbox-addons-{profile_id}")
}

/// Docker volume for the engine-visible cfg directory (same Windows bind
/// limitation as addons; the cfg is tiny, so a full mirror is cheap).
pub fn cfg_volume_name(profile_id: &str) -> String {
    format!("serverbox-cfg-{profile_id}")
}

/// Docker volume for the VScript `ems` settings directory. The engine writes
/// to it at runtime (settings, admin lists, caches), so it must survive
/// container recreation and is only replaced on an explicit user sync.
pub fn ems_volume_name(profile_id: &str) -> String {
    format!("serverbox-ems-{profile_id}")
}

/// Where the engine looks for VScript settings inside the container.
pub const EMS_MOUNT: &str = "/home/louis/l4d2/left4dead2/ems";

/// Game root inside the container. Relative `fs` paths resolve here.
pub const GAME_ROOT: &str = "/home/louis/l4d2";

/// Engine console log produced by `-condebug`. VScript `printl` output lands
/// here even when Docker's stdout is silent.
pub const CONSOLE_LOG_PATH: &str = "/home/louis/l4d2/left4dead2/console.log";

/// Mount point for the profile's host crash-log folder inside the container.
pub const CONTAINER_CRASH_DIR: &str = "/var/log/serverbox";

/// VScript directory used by `script run` and `script_execute`.
pub const VSCRIPT_DIR: &str = "/home/louis/l4d2/left4dead2/scripts/vscripts";

/// Mirror written by the optional VScript `printl` capture shim.
pub const VSCRIPT_RUNTIME_LOG: &str = "/home/louis/l4d2/left4dead2/ems/serverbox.log";

/// TCP port served by the tiny static HTTP server inside the game container.
/// L4D2's MOTD HTML panel cannot read files from the server filesystem, so the
/// uploaded images must be reachable over HTTP.
pub const MOTD_HTTP_PORT: u16 = 27080;

#[derive(Debug, Clone)]
pub struct ContainerBrief {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
    pub profile: String,
}

impl std::fmt::Display for ContainerBrief {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} [{}] — {} ({})",
            self.name, self.state, self.image, self.status
        )
    }
}

#[derive(Debug, Clone, Default)]
pub struct ResourceStats {
    /// Memory used by the container, excluding reclaimable page cache.
    pub memory_mb: Option<f64>,
    /// The container's Docker memory limit.
    pub memory_limit_mb: Option<f64>,
    pub cpu_percent: Option<f32>,
}

fn command_matches_profile(cmd: &[String], profile: &ServerProfile) -> bool {
    cmd == srcds_args(profile)
}

fn normalize_docker_bind_source(source: &str) -> String {
    let mut value = source.replace('\\', "/").to_ascii_lowercase();
    if let Some(rest) = value.strip_prefix("/run/desktop/mnt/host/") {
        let rest = rest.to_string();
        if rest.len() >= 2 && rest.as_bytes()[1] == b'/' {
            value = format!("{}:/{}", &rest[..1], &rest[2..]);
        }
    }
    value.trim_end_matches('/').to_string()
}

fn motd_images_bind_matches(bind: &str, profile_id: &str, paths: &AppPaths) -> bool {
    let Some(source) = bind.strip_suffix(":/home/louis/l4d2/left4dead2/motd_images:ro") else {
        return false;
    };
    normalize_docker_bind_source(source)
        == normalize_docker_bind_source(&crate::config::docker_host_path(
            &paths.motd_images_dir(profile_id),
        ))
}

fn crash_logs_bind_matches(bind: &str, profile_id: &str, paths: &AppPaths) -> bool {
    let Some(source) = bind.strip_suffix(&format!(":{CONTAINER_CRASH_DIR}")) else {
        return false;
    };
    normalize_docker_bind_source(source)
        == normalize_docker_bind_source(&crate::config::docker_host_path(
            &paths.crashes_dir(profile_id),
        ))
}

/// A stopped container keeps its original motd_images and crash-log bind
/// paths. After the user moves the data folder, starting the old container
/// would mount stale paths, so it must be recreated just like a stale launch
/// command. Older containers without the crash-log mount also need a recreate.
fn container_config_matches(
    cmd: &[String],
    binds: &[String],
    profile: &ServerProfile,
    paths: &AppPaths,
) -> bool {
    command_matches_profile(cmd, profile)
        && binds
            .iter()
            .any(|bind| motd_images_bind_matches(bind, &profile.id, paths))
        && binds
            .iter()
            .any(|bind| crash_logs_bind_matches(bind, &profile.id, paths))
}

/// Memory actually used by the container, excluding reclaimable page cache.
///
/// Docker's `usage` includes the page cache, which makes the game look much
/// larger than it is. The CLI subtracts `total_inactive_file` on cgroups v1
/// and `inactive_file` on cgroups v2; use the same rule.
fn docker_memory_used_mb(stats: &bollard::models::ContainerMemoryStats) -> Option<f64> {
    let usage = stats.usage?;
    let inactive = stats
        .stats
        .as_ref()
        .and_then(|values| {
            values
                .get("total_inactive_file")
                .or_else(|| values.get("inactive_file"))
        })
        .copied()
        .unwrap_or(0);
    Some(usage.saturating_sub(inactive) as f64 / (1024.0 * 1024.0))
}

#[derive(Clone)]
pub struct DockerClient {
    inner: Docker,
}

impl DockerClient {
    /// Connect through the local Docker Engine (named pipe on Windows).
    pub fn connect() -> Result<Self> {
        let inner = Docker::connect_with_local_defaults()?
            .with_timeout(std::time::Duration::from_secs(300));
        Ok(Self { inner })
    }

    pub async fn ping(&self) -> Result<String> {
        let response = self.inner.ping().await?;
        Ok(format!("{response:?}"))
    }

    pub async fn list_managed(&self) -> Result<Vec<ContainerBrief>> {
        let mut filters: HashMap<String, Vec<String>> = HashMap::new();
        filters.insert("label".to_string(), vec![format!("{LABEL_MANAGED}=true")]);
        let options = ListContainersOptionsBuilder::default()
            .all(true)
            .filters(&filters)
            .build();
        let containers = self.inner.list_containers(Some(options)).await?;
        Ok(containers
            .into_iter()
            .map(|c| ContainerBrief {
                id: c.id.unwrap_or_default(),
                name: c
                    .names
                    .unwrap_or_default()
                    .first()
                    .map(|n| n.trim_start_matches('/').to_string())
                    .unwrap_or_default(),
                image: c.image.unwrap_or_default(),
                state: c
                    .state
                    .map(|state| format!("{state:?}").to_lowercase())
                    .unwrap_or_else(|| "unknown".to_string()),
                status: c.status.unwrap_or_default(),
                profile: c
                    .labels
                    .as_ref()
                    .and_then(|labels| labels.get(LABEL_PROFILE))
                    .cloned()
                    .unwrap_or_default(),
            })
            .collect())
    }

    pub async fn exists(&self, name: &str) -> bool {
        self.inner.inspect_container(name, None).await.is_ok()
    }

    /// True when the container was created with the command the current
    /// profile would generate and still mounts the current data folder for
    /// MOTD images. A stale command or moved data folder needs a recreate.
    pub async fn container_matches_profile(
        &self,
        name: &str,
        profile: &ServerProfile,
        paths: &AppPaths,
    ) -> Result<bool> {
        let info = self.inner.inspect_container(name, None).await?;
        let cmd = info
            .config
            .and_then(|config| config.cmd)
            .unwrap_or_default();
        let binds = info
            .host_config
            .and_then(|host| host.binds)
            .unwrap_or_default();
        Ok(container_config_matches(&cmd, &binds, profile, paths))
    }

    /// True when the container was created with the command the current
    /// profile would generate. A stopped server may have an old map/tickrate
    /// baked into its command, so starting it without a recreate would launch
    /// the stale settings.
    pub async fn container_command_matches(
        &self,
        name: &str,
        profile: &ServerProfile,
    ) -> Result<bool> {
        let info = self.inner.inspect_container(name, None).await?;
        let cmd = info
            .config
            .and_then(|config| config.cmd)
            .unwrap_or_default();
        Ok(command_matches_profile(&cmd, profile))
    }

    /// The host port currently published for the game's UDP socket, if any.
    /// Used to detect containers created by older versions that still point at
    /// the client-conflicting 27015 port.
    pub async fn published_game_port(&self, name: &str) -> Result<Option<u16>> {
        let info = self.inner.inspect_container(name, None).await?;
        let bindings = info
            .host_config
            .and_then(|host| host.port_bindings)
            .unwrap_or_default();
        for (container_port, binding) in bindings {
            if !container_port.ends_with("/udp") {
                continue;
            }
            let host_port = binding
                .and_then(|list| list.first().cloned())
                .and_then(|binding| binding.host_port);
            if let Some(host_port) = host_port
                && let Ok(port) = host_port.parse::<u16>()
            {
                return Ok(Some(port));
            }
        }
        Ok(None)
    }

    pub async fn image_exists(&self, image: &str) -> bool {
        self.inner.inspect_image(image).await.is_ok()
    }

    /// Local image ID, or `None` when the image is not present. Used to detect
    /// that a pulled `latest` tag actually changed.
    pub async fn image_id(&self, image: &str) -> Result<Option<String>> {
        match self.inner.inspect_image(image).await {
            Ok(info) => Ok(info.id),
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => Ok(None),
            Err(error) => Err(Error::Docker(error)),
        }
    }

    /// Pull an image and forward progress messages to `report`.
    pub async fn pull_image<F>(&self, image: &str, report: F) -> Result<()>
    where
        F: Fn(&str),
    {
        let options = CreateImageOptionsBuilder::default()
            .from_image(image)
            .build();
        let mut stream = self.inner.create_image(Some(options), None, None);
        while let Some(item) = stream.next().await {
            let info = item?;
            if let Some(detail) = info.error_detail {
                return Err(Error::Pull(
                    detail
                        .message
                        .unwrap_or_else(|| "unknown pull error".into()),
                ));
            }
            if let Some(status) = info.status {
                match info.progress_detail {
                    Some(progress) => report(&format!(
                        "{status}: {}/{}",
                        progress.current.unwrap_or(0),
                        progress.total.unwrap_or(0)
                    )),
                    None => report(&status),
                }
            }
        }
        Ok(())
    }

    /// Build the derived runtime image (real cfg/addons dirs + current 32-bit
    /// libs) on first use. The base game files are shared layers, so this is a
    /// small, fast local build.
    pub async fn ensure_runtime_image(&self, base: &str, paths: &AppPaths) -> Result<String> {
        if !self.image_exists(base).await {
            self.pull_image(base, |_| {}).await?;
        }
        // Tag by the base image ID, not its name: a pulled `latest` must build
        // a fresh derived image instead of reusing the previous base layers.
        let base_id = self.image_id(base).await?.ok_or_else(|| {
            Error::Other(format!("image {base} is not available after pulling it"))
        })?;
        let tag = runtime_image_tag(&base_id);
        if self.image_exists(&tag).await {
            return Ok(tag);
        }
        let context = paths.runtime_dir();
        tokio::fs::create_dir_all(&context).await?;
        let dockerfile = context.join("Dockerfile");
        tokio::fs::write(&dockerfile, runtime_dockerfile(base)).await?;
        let entrypoint = context.join("serverbox-entrypoint.sh");
        tokio::fs::write(
            &entrypoint,
            runtime_entrypoint_script().replace("\r\n", "\n"),
        )
        .await?;
        let output = quiet(tokio::process::Command::new("docker"))
            .arg("build")
            .arg("-t")
            .arg(&tag)
            .arg("-f")
            .arg(&dockerfile)
            .arg(&context)
            .output()
            .await
            .map_err(|e| Error::Other(format!("docker build: {e}")))?;
        if !output.status.success() {
            return Err(Error::Other(format!(
                "could not build the ServerBox runtime image: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(tag)
    }

    /// Mirror the host addons directory into a Docker volume that the engine
    /// can enumerate reliably. The host directory remains the source of truth.
    pub async fn sync_addons_volume(
        &self,
        profile: &ServerProfile,
        paths: &AppPaths,
        image: &str,
    ) -> Result<()> {
        let volume = addons_volume_name(&profile.id);
        let host = crate::config::docker_host_path(&paths.addons_dir(&profile.id));
        let output = quiet(tokio::process::Command::new("docker"))
            .args([
                "run",
                "--rm",
                "--user",
                "0",
                "--entrypoint",
                "sh",
                "-v",
                &format!("{host}:/src:ro"),
                "-v",
                &format!("{volume}:/dst"),
                image,
                "-c",
                addons_mirror_script(),
            ])
            .output()
            .await
            .map_err(|e| Error::Other(format!("docker addon sync: {e}")))?;
        if !output.status.success() {
            return Err(Error::Other(format!(
                "could not sync addons into the Docker volume: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(())
    }

    /// Signature stored inside the addons volume after the last successful
    /// mirror. Reading it from the volume (not from the host) also detects a
    /// deleted or replaced volume.
    pub async fn addons_volume_signature(
        &self,
        profile: &ServerProfile,
        image: &str,
    ) -> Result<Option<String>> {
        let volume = addons_volume_name(&profile.id);
        let output = quiet(tokio::process::Command::new("docker"))
            .args([
                "run",
                "--rm",
                "-v",
                &format!("{volume}:/dst"),
                "--entrypoint",
                "sh",
                image,
                "-c",
                "cat /dst/.serverbox-addons-signature 2>/dev/null || true",
            ])
            .output()
            .await
            .map_err(|error| Error::Other(format!("docker addon signature: {error}")))?;
        if !output.status.success() {
            return Err(Error::Other(format!(
                "could not read the addons volume signature: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
        Ok((!value.is_empty()).then_some(value))
    }

    /// VPK files that currently exist in the engine volume, relative to its
    /// root. The marker alone cannot notice a stray file added outside the
    /// app, so this list proves that the volume really mirrors the host.
    pub async fn addons_volume_files(
        &self,
        profile: &ServerProfile,
        image: &str,
    ) -> Result<Vec<String>> {
        let volume = addons_volume_name(&profile.id);
        let output = quiet(tokio::process::Command::new("docker"))
            .args([
                "run",
                "--rm",
                "-v",
                &format!("{volume}:/dst"),
                "--entrypoint",
                "find",
                image,
                "/dst",
                "-type",
                "f",
                "(",
                "-name",
                "*.vpk",
                "-o",
                "-name",
                "*.vpk.disabled",
                ")",
            ])
            .output()
            .await
            .map_err(|error| Error::Other(format!("docker addon listing: {error}")))?;
        if !output.status.success() {
            return Err(Error::Other(format!(
                "could not list the addons volume: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let mut files: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.strip_prefix("/dst/"))
            .map(str::to_string)
            .collect();
        files.sort();
        Ok(files)
    }

    async fn write_addons_volume_signature(
        &self,
        profile: &ServerProfile,
        image: &str,
        signature: &str,
    ) -> Result<()> {
        let volume = addons_volume_name(&profile.id);
        let output = quiet(tokio::process::Command::new("docker"))
            .args([
                "run",
                "--rm",
                "-v",
                &format!("{volume}:/dst"),
                "-e",
                &format!("SIGNATURE={signature}"),
                "--entrypoint",
                "sh",
                image,
                "-c",
                "printf '%s' \"$SIGNATURE\" > /dst/.serverbox-addons-signature",
            ])
            .output()
            .await
            .map_err(|error| Error::Other(format!("docker addon signature write: {error}")))?;
        if !output.status.success() {
            return Err(Error::Other(format!(
                "could not write the addons volume signature: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(())
    }

    /// Mirror the host addons exactly when their fingerprint changed. The
    /// volume is the engine's real addons folder; a top-up alone leaves deleted
    /// VPKs behind forever, which is how a server ends up with more addons than
    /// the GUI lists.
    pub async fn ensure_addons_volume(
        &self,
        profile: &ServerProfile,
        paths: &AppPaths,
        image: &str,
    ) -> Result<()> {
        if let Err(error) = crate::tickrate::ensure_crash_fix_installed(paths, &profile.id).await {
            tracing::warn!("crash fix could not be installed: {error}");
        }
        let addons_dir = paths.addons_dir(&profile.id);
        crate::addons::write_addon_list(&addons_dir)?;
        let wanted = crate::addons::addons_signature(&addons_dir)?;
        let current = self.addons_volume_signature(profile, image).await?;
        if current.as_deref() == Some(wanted.as_str()) {
            let expected =
                crate::addons::addon_file_paths(&crate::addons::server_addons(&addons_dir)?);
            if self.addons_volume_files(profile, image).await? == expected {
                return Ok(());
            }
        }
        self.sync_addons_volume(profile, paths, image).await?;
        self.write_addons_volume_signature(profile, image, &wanted)
            .await
    }

    /// Remove deleted addons from the engine volume right away.
    ///
    /// Without this, deleting in the GUI only changes the host folder and the
    /// server keeps mounting the old VPK until its next start. The new marker
    /// also prevents the next start from doing a pointless full mirror.
    pub async fn remove_addons_from_volume_for_profile(
        &self,
        profile: &ServerProfile,
        paths: &AppPaths,
        names: &[String],
        all: bool,
    ) -> Result<()> {
        let base = profile_image(profile, paths)?;
        let image = self.ensure_runtime_image(&base, paths).await?;
        let volume = addons_volume_name(&profile.id);
        let host = crate::config::docker_host_path(&paths.addons_dir(&profile.id));
        let mut command = tokio::process::Command::new("docker");
        command
            .arg("run")
            .arg("--rm")
            .arg("--user")
            .arg("0")
            .arg("--entrypoint")
            .arg("sh")
            .arg("-v")
            .arg(format!("{host}:/src:ro"))
            .arg("-v")
            .arg(format!("{volume}:/dst"))
            .arg(&image)
            .arg("-c")
            .arg(addon_removal_script(all))
            .arg("sh");
        if !all {
            for name in names {
                command.arg(name);
            }
        }
        let output = quiet(command)
            .output()
            .await
            .map_err(|error| Error::Other(format!("docker addon removal: {error}")))?;
        if !output.status.success() {
            return Err(Error::Other(format!(
                "could not remove addons from the Docker volume: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let addons_dir = paths.addons_dir(&profile.id);
        let expected = crate::addons::addon_file_paths(&crate::addons::server_addons(&addons_dir)?);
        let actual = self.addons_volume_files(profile, &image).await?;
        if actual != expected {
            // Legacy extra VPKs are still in the volume. Leave the old marker
            // in place so the next start performs the full mirror and removes
            // them; writing the new marker here would hide them forever.
            return Ok(());
        }
        let signature = crate::addons::addons_signature(&addons_dir)?;
        self.write_addons_volume_signature(profile, &image, &signature)
            .await
    }

    /// True when the container was created with the `ems` volume mounted.
    /// Containers from older versions need one recreate to get it.
    pub async fn has_ems_mount(&self, name: &str) -> Result<bool> {
        let info = self.inner.inspect_container(name, None).await?;
        Ok(info
            .mounts
            .unwrap_or_default()
            .iter()
            .any(|mount| mount.destination.as_deref() == Some(EMS_MOUNT)))
    }

    /// Replace the server's VScript `ems` folder with the client copy.
    ///
    /// The server writes to `ems` at runtime (settings, admins, caches), so
    /// this is a deliberate full replace requested by the user, not a startup
    /// mirror. The container must exist and be stopped: replacing files under
    /// a running addon can leave it with a half-written settings file. The
    /// current volume is copied to `backups/ems-<timestamp>` first.
    pub async fn sync_ems_volume(
        &self,
        profile: &ServerProfile,
        paths: &AppPaths,
        client_ems: &Path,
    ) -> Result<PathBuf> {
        if !client_ems.is_dir() {
            return Err(Error::InvalidInput(format!(
                "ems folder not found in your game: {}",
                client_ems.display()
            )));
        }
        let name = &profile.container_name;
        if !self.exists(name).await {
            return Err(Error::InvalidInput(
                "create the server container before syncing EMS".into(),
            ));
        }
        if !self.has_ems_mount(name).await? {
            return Err(Error::InvalidInput(
                "this container predates EMS support: recreate it once, then sync again".into(),
            ));
        }
        if self.state(name).await?.as_str() == "running" {
            return Err(Error::InvalidInput(
                "stop the server before syncing EMS".into(),
            ));
        }

        let backup = paths.backups_dir(&profile.id).join(format!(
            "ems-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_secs())
                .unwrap_or(0)
        ));
        tokio::fs::create_dir_all(&backup).await?;

        let base = profile_image(profile, paths)?;
        let image = self.ensure_runtime_image(&base, paths).await?;
        let volume = ems_volume_name(&profile.id);
        let src = crate::config::docker_host_path(client_ems);
        let dst = crate::config::docker_host_path(&backup);
        let output = quiet(tokio::process::Command::new("docker"))
            .args([
                "run",
                "--rm",
                "--user",
                "0",
                "--entrypoint",
                "sh",
                "-v",
                &format!("{src}:/src:ro"),
                "-v",
                &format!("{volume}:/dst"),
                "-v",
                &format!("{dst}:/backup"),
                &image,
                "-c",
                ems_sync_script(),
            ])
            .output()
            .await
            .map_err(|e| Error::Other(format!("docker ems sync: {e}")))?;
        if !output.status.success() {
            return Err(Error::Other(format!(
                "could not sync the ems folder: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(backup)
    }

    /// Mirror the host cfg directory into a Docker volume (the engine's `exec`
    /// does not reliably read a Windows bind-mounted cfg).
    pub async fn sync_cfg_volume(
        &self,
        profile: &ServerProfile,
        paths: &AppPaths,
        image: &str,
    ) -> Result<()> {
        let volume = cfg_volume_name(&profile.id);
        let host = crate::config::docker_host_path(&paths.cfg_dir(&profile.id));
        let output = quiet(tokio::process::Command::new("docker"))
            .args([
                "run",
                "--rm",
                "--user",
                "0",
                "--entrypoint",
                "sh",
                "-v",
                &format!("{host}:/src:ro"),
                "-v",
                &format!("{volume}:/dst"),
                image,
                "-c",
                cfg_sync_script(),
            ])
            .output()
            .await
            .map_err(|e| Error::Other(format!("docker cfg sync: {e}")))?;
        if !output.status.success() {
            return Err(Error::Other(format!(
                "could not sync cfg into the Docker volume: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(())
    }

    /// Ensure the core SourceMod stack is present in the Docker addons volume
    /// without touching the user's selected VPKs.
    pub async fn ensure_core_addons_volume(
        &self,
        profile: &ServerProfile,
        paths: &AppPaths,
        image: &str,
    ) -> Result<()> {
        let volume = addons_volume_name(&profile.id);
        let host = crate::config::docker_host_path(&paths.addons_dir(&profile.id));
        let output = quiet(tokio::process::Command::new("docker"))
            .args([
                "run",
                "--rm",
                "--user",
                "0",
                "--entrypoint",
                "sh",
                "-v",
                &format!("{host}:/src:ro"),
                "-v",
                &format!("{volume}:/dst"),
                image,
                "-c",
                "mkdir -p /dst && \
                 rm -f /dst/metamod/stripper.vdf /dst/metamod_x64.vdf && \
                 cp -a /src/metamod /src/sourcemod /src/l4dtoolz.so /src/l4dtoolz.vdf /src/metamod.vdf /dst/ 2>/dev/null || true; \
                 sed -i '/stripper/d' /dst/metamod/metaplugins.ini 2>/dev/null || true; \
                 chown -R louis:louis /dst",
            ])
            .output()
            .await
            .map_err(|e| Error::Other(format!("docker core addon sync: {e}")))?;
        if !output.status.success() {
            return Err(Error::Other(format!(
                "could not sync core addons into the Docker volume: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(())
    }

    /// Full mirror of the host addons into the volume, used after the user
    /// explicitly copies/selects addons. The core-only path is the safe default.
    pub async fn sync_full_addons_for_profile(
        &self,
        profile: &ServerProfile,
        paths: &AppPaths,
    ) -> Result<()> {
        let base = profile_image(profile, paths)?;
        let image = self.ensure_runtime_image(&base, paths).await?;
        if let Err(error) = crate::tickrate::ensure_crash_fix_installed(paths, &profile.id).await {
            tracing::warn!("crash fix could not be installed: {error}");
        }
        let addons_dir = paths.addons_dir(&profile.id);
        crate::addons::write_addon_list(&addons_dir)?;
        self.sync_addons_volume(profile, paths, &image).await?;
        let signature = crate::addons::addons_signature(&addons_dir)?;
        self.write_addons_volume_signature(profile, &image, &signature)
            .await?;
        self.sync_cfg_volume(profile, paths, &image).await
    }

    /// Ensure the runtime image exists and sync the host addons into its volume.
    pub async fn sync_addons_for_profile(
        &self,
        profile: &ServerProfile,
        paths: &AppPaths,
    ) -> Result<()> {
        let base = profile_image(profile, paths)?;
        let image = self.ensure_runtime_image(&base, paths).await?;
        if let Err(error) = crate::tickrate::ensure_crash_fix_installed(paths, &profile.id).await {
            tracing::warn!("crash fix could not be installed: {error}");
        }
        self.ensure_core_addons_volume(profile, paths, &image)
            .await?;
        self.sync_cfg_volume(profile, paths, &image).await
    }

    /// Create the game server container. Addons and cfg are host-owned bind
    /// mounts so the utility can sync files without entering the container.
    pub async fn create_server(&self, profile: &ServerProfile, paths: &AppPaths) -> Result<String> {
        for dir in [
            paths.addons_dir(&profile.id),
            paths.cfg_dir(&profile.id),
            paths.motd_images_dir(&profile.id),
            paths.workshop_dir(&profile.id),
            paths.backups_dir(&profile.id),
            paths.crashes_dir(&profile.id),
        ] {
            tokio::fs::create_dir_all(dir).await?;
        }

        crate::config::validate_game_port(profile.port)?;
        if !crate::net::is_port_available(profile.port) {
            return Err(Error::InvalidInput(format!(
                "game port {} is already in use; close the program that owns it or choose another port",
                profile.port
            )));
        }
        if !crate::net::is_port_available(MOTD_HTTP_PORT) {
            return Err(Error::InvalidInput(format!(
                "MOTD image port {MOTD_HTTP_PORT} is already in use; close the program that owns it"
            )));
        }
        ensure_map_installed(profile, paths)?;
        let mut port_bindings = game_port_bindings(profile.port);
        // Netcon can execute arbitrary server commands: never expose it to the
        // internet. Only the local utility needs it to bootstrap RCON.
        let netcon_binding = PortBinding {
            host_ip: Some("127.0.0.1".to_string()),
            host_port: Some(crate::rcon::NETCON_PORT.to_string()),
        };
        port_bindings.insert(
            format!("{}/tcp", crate::rcon::NETCON_PORT),
            Some(vec![netcon_binding]),
        );
        port_bindings.extend(motd_http_port_binding());

        // Launch `srcds_run` directly instead of the image entrypoint. The
        // entrypoint runs SteamCMD `app_update` on every container start, which
        // takes 30-60 s even when the game files are already in the image. The
        // direct command keeps the one-click start in seconds.
        // `+exec server.cfg` must NOT be added here: srcds executes server.cfg
        // itself on map start.
        let extra = extra_args_for(profile);

        let mut labels = HashMap::new();
        labels.insert(LABEL_MANAGED.to_string(), "true".to_string());
        labels.insert(LABEL_PROFILE.to_string(), profile.id.clone());
        labels.insert("serverbox.name".to_string(), profile.hostname.clone());

        let env = vec![
            format!("HOSTNAME={}", profile.hostname),
            format!("PORT={}", profile.port),
            format!("DEFAULT_MAP={}", profile.map),
            format!("DEFAULT_MODE={}", profile.game_mode),
            format!("MOTD={}", u8::from(profile.motd_enabled)),
            // sv_steamgroup is applied live through RCON after startup. Passing it
            // here makes the entrypoint add +sv_steamgroup, which blocks srcds
            // before the map loads while Steam is slow or unreachable.
            "STEAM_GROUP=0".to_string(),
            // left4devops/l4d2 wraps RCON_PASSWORD in literal quotes, so we set
            // rcon_password via netcon after startup instead.
            format!("NET_CON_PORT={}", crate::rcon::NETCON_PORT),
            format!("NET_CON_PASSWORD={}", crate::rcon::NETCON_PASSWORD),
            format!("EXTRA_ARGS={extra}"),
        ];

        let base_image = profile_image(profile, paths)?;
        let image = self.ensure_runtime_image(&base_image, paths).await?;
        self.ensure_addons_volume(profile, paths, &image).await?;
        self.sync_cfg_volume(profile, paths, &image).await?;
        let volume = addons_volume_name(&profile.id);
        let cfg_volume = cfg_volume_name(&profile.id);
        let ems_volume = ems_volume_name(&profile.id);
        let (auto_set, auto_threads) = crate::cpu::server_cpuset(profile.cpu_cores);
        let available = crate::cpu::available_cores();
        let (cpuset, threads) =
            match crate::cpu::manual_cpuset(&profile.cpu_set, profile.cpu_cores, &available) {
                Some(manual) => {
                    let count = manual.split(',').count() as u32;
                    (manual, count)
                }
                None => (auto_set, auto_threads),
            };
        let body = ContainerCreateBody {
            image: Some(image),
            cmd: Some(srcds_args(profile)),
            entrypoint: Some(vec!["/usr/local/bin/serverbox-entrypoint.sh".to_string()]),
            working_dir: Some("/home/louis/l4d2".to_string()),
            env: Some(env),
            exposed_ports: Some({
                let mut ports = game_exposed_ports(profile.port);
                ports.push(format!("{}/tcp", crate::rcon::NETCON_PORT));
                ports.push(format!("{MOTD_HTTP_PORT}/tcp"));
                ports
            }),
            host_config: Some(HostConfig {
                binds: Some(vec![
                    format!("{volume}:/addons"),
                    format!("{cfg_volume}:/cfg"),
                    format!("{ems_volume}:{EMS_MOUNT}"),
                    format!("{volume}:/home/louis/l4d2/left4dead2/addons"),
                    format!("{cfg_volume}:/home/louis/l4d2/left4dead2/cfg"),
                    format!(
                        "{}:/home/louis/l4d2/left4dead2/motd_images:ro",
                        crate::config::docker_host_path(&paths.motd_images_dir(&profile.id))
                    ),
                    format!(
                        "{}:{CONTAINER_CRASH_DIR}",
                        crate::config::docker_host_path(&paths.crashes_dir(&profile.id))
                    ),
                ]),
                port_bindings: Some(port_bindings),
                memory: Some(i64::from(profile.memory_mb) * 1024 * 1024),
                // Pin the container to the last performance cores (plus their
                // SMT siblings). The first cores stay free for Windows and the
                // game; on Intel hybrid CPUs the exact P/E map is used.
                cpuset_cpus: (!cpuset.is_empty()).then_some(cpuset),
                nano_cpus: Some(i64::from(threads) * 1_000_000_000),
                storage_opt: Some(HashMap::from([(
                    "size".to_string(),
                    format!("{}G", profile.disk_gb),
                )])),
                ..HostConfig::default()
            }),
            labels: Some(labels),
            ..ContainerCreateBody::default()
        };

        let options = CreateContainerOptionsBuilder::default()
            .name(&profile.container_name)
            .build();
        let response = self.inner.create_container(Some(options), body).await?;
        Ok(response.id)
    }

    pub async fn start(&self, name: &str) -> Result<()> {
        self.inner.start_container(name, None).await?;
        Ok(())
    }

    pub async fn stop(&self, name: &str) -> Result<()> {
        let options = StopContainerOptionsBuilder::default().t(30).build();
        if self.inner.stop_container(name, Some(options)).await.is_ok() {
            return Ok(());
        }
        // Large VPK sets can make srcds ignore SIGTERM for a long time.
        // Force-kill instead of leaving the GUI waiting on Docker.
        self.inner
            .kill_container(name, None)
            .await
            .map_err(Error::Docker)?;
        Ok(())
    }

    pub async fn restart(&self, name: &str) -> Result<()> {
        // Docker's restart endpoint waits for both stop and start and can hang
        // with a busy srcds. Split it into two explicit operations.
        self.stop(name).await?;
        self.start(name).await
    }

    pub async fn remove(&self, name: &str) -> Result<()> {
        let options = RemoveContainerOptionsBuilder::default().force(true).build();
        self.inner.remove_container(name, Some(options)).await?;
        Ok(())
    }

    /// Remove a container when it exists. Used for the optional playit agent,
    /// which is absent until the user publishes the server.
    pub async fn remove_if_exists(&self, name: &str) -> Result<()> {
        let options = RemoveContainerOptionsBuilder::default().force(true).build();
        match self.inner.remove_container(name, Some(options)).await {
            Ok(()) => Ok(()),
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => Ok(()),
            Err(error) => Err(Error::Docker(error)),
        }
    }

    /// State of this profile's playit relay container.
    pub async fn playit_state(&self, profile: &ServerProfile) -> Result<String> {
        let name = crate::playit::agent_container_name(profile);
        if !self.exists(&name).await {
            return Ok("not created".to_string());
        }
        self.state(&name).await
    }

    /// Start the playit relay next to a running server.
    ///
    /// The relay joins the game container's network namespace, so the default
    /// playit tunnel origin (`localhost:<port>`) resolves to the game server
    /// without the user editing the tunnel. A shared network namespace only
    /// lives as long as one start of the game container, so the relay is
    /// recreated on every server start instead of being reused.
    pub async fn ensure_playit(&self, profile: &ServerProfile) -> Result<()> {
        let secret = profile.playit_secret.trim();
        if !crate::playit::secret_looks_valid(secret) {
            return Err(Error::InvalidInput(
                "connect playit.gg before starting the internet tunnel".into(),
            ));
        }
        let game = &profile.container_name;
        if !self.exists(game).await {
            return Err(Error::InvalidInput(
                "create the server container before starting the internet tunnel".into(),
            ));
        }
        if self.state(game).await?.as_str() != "running" {
            return Err(Error::InvalidInput(
                "start the server before starting the internet tunnel".into(),
            ));
        }

        let name = crate::playit::agent_container_name(profile);
        self.remove_if_exists(&name).await?;
        if !self.image_exists(crate::playit::AGENT_IMAGE).await {
            self.pull_image(crate::playit::AGENT_IMAGE, |_| {}).await?;
        }
        let options = CreateContainerOptionsBuilder::default().name(&name).build();
        self.inner
            .create_container(
                Some(options),
                crate::playit::agent_create_body(profile, secret),
            )
            .await?;
        self.start(&name).await?;
        Ok(())
    }

    /// Remove the relay. Called before the game container is stopped,
    /// restarted, recreated or removed, because the relay shares its network
    /// namespace and must not outlive it.
    pub async fn remove_playit(&self, profile: &ServerProfile) -> Result<()> {
        let name = crate::playit::agent_container_name(profile);
        self.remove_if_exists(&name).await
    }

    /// CPU threads the container is actually allowed to use.
    ///
    /// Reads the real Docker limit instead of trusting the saved profile: a
    /// profile edited without a recreate must not distort the CPU percentage.
    pub async fn cpu_limit_threads(&self, name: &str) -> Result<Option<u32>> {
        let info = self.inner.inspect_container(name, None).await?;
        let Some(host) = info.host_config else {
            return Ok(None);
        };
        if let Some(nano) = host.nano_cpus
            && nano > 0
        {
            let threads = (nano as u64).div_ceil(1_000_000_000).max(1) as u32;
            return Ok(Some(threads));
        }
        if let Some(set) = host.cpuset_cpus
            && !set.trim().is_empty()
        {
            return Ok(Some(set.split(',').count() as u32));
        }
        Ok(None)
    }

    /// One-shot resource sample. CPU is an approximation based on the Docker
    /// cumulative counters; it is intentionally displayed as approximate.
    pub async fn resource_stats(&self, name: &str, limit_threads: u32) -> Result<ResourceStats> {
        let options = StatsOptionsBuilder::default()
            .stream(false)
            .one_shot(true)
            .build();
        let mut first_stream = self.inner.stats(name, Some(options.clone()));
        let Some(first_result) = first_stream.next().await else {
            return Ok(ResourceStats::default());
        };
        let first = first_result?;
        let (memory_mb, memory_limit_mb) = first
            .memory_stats
            .as_ref()
            .map(|stats| {
                (
                    docker_memory_used_mb(stats),
                    stats.limit.map(|limit| limit as f64 / (1024.0 * 1024.0)),
                )
            })
            .unwrap_or((None, None));

        // A one-shot sample usually has identical cpu/precpu counters, so take
        // a second sample shortly afterwards to get a real delta.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let mut second_stream = self.inner.stats(name, Some(options));
        let Some(second_result) = second_stream.next().await else {
            return Ok(ResourceStats {
                memory_mb,
                memory_limit_mb,
                cpu_percent: None,
            });
        };
        let second = second_result?;

        let cpu_percent = (|| {
            let current = second.cpu_stats.as_ref()?;
            let previous = first.cpu_stats.as_ref()?;
            let total_now = current.cpu_usage.as_ref()?.total_usage?;
            let total_before = previous.cpu_usage.as_ref()?.total_usage?;
            let system_now = current.system_cpu_usage?;
            let system_before = previous.system_cpu_usage?;
            let system_delta = system_now.checked_sub(system_before)?;
            if system_delta == 0 {
                return None;
            }
            let cpu_delta = total_now.checked_sub(total_before)?;
            let cores = current.online_cpus.unwrap_or(1) as f64;
            let raw = ((cpu_delta as f64 / system_delta as f64) * cores * 100.0) as f32;
            Some(crate::cpu::normalize_cpu_percent(raw, limit_threads))
        })();

        Ok(ResourceStats {
            memory_mb,
            memory_limit_mb,
            cpu_percent,
        })
    }

    /// Apply new memory/CPU limits to a running container without recreating it.
    pub async fn update_resources(&self, name: &str, memory_mb: u32, cpu_cores: u32) -> Result<()> {
        use bollard::models::ContainerUpdateBody;

        let body = ContainerUpdateBody {
            memory: Some(i64::from(memory_mb) * 1024 * 1024),
            nano_cpus: {
                let (_, threads) = crate::cpu::server_cpuset(cpu_cores);
                Some(i64::from(threads) * 1_000_000_000)
            },
            ..ContainerUpdateBody::default()
        };
        self.inner.update_container(name, body).await?;
        Ok(())
    }

    /// State string such as `running` or `exited`.
    pub async fn state(&self, name: &str) -> Result<String> {
        let info = self.inner.inspect_container(name, None).await?;
        let state = info
            .state
            .and_then(|s| s.status)
            .map(|s| format!("{s:?}").to_lowercase())
            .unwrap_or_else(|| "unknown".to_string());
        Ok(state)
    }

    /// Bring the server online and recover automatically if it never answers.
    ///
    /// A container can stay "running" while `srcds` hangs during Steam
    /// initialization (stale Steam pipe/registry inside the container). A
    /// restart clears most cases; recreating the container clears the rest.
    /// Both are tried automatically so the user never has to do it.
    pub async fn ensure_online(
        &self,
        profile: &ServerProfile,
        paths: &AppPaths,
        ready_timeout: Duration,
        mut progress: impl FnMut(String),
    ) -> Result<OnlineReport> {
        ensure_map_installed(profile, paths)?;
        let name = &profile.container_name;
        if !self.exists(name).await {
            progress("creating the container".to_string());
            self.create_server(profile, paths).await?;
            self.start(name).await?;
        } else if self.state(name).await?.as_str() != "running" {
            // The engine only sees the addons volume, while the map picker
            // lists the host folder: top up the volume so a newly added
            // campaign cannot be selectable but invisible to srcds.
            let image = self
                .ensure_runtime_image(&profile_image(profile, paths)?, paths)
                .await?;
            progress("syncing addons".to_string());
            self.ensure_addons_volume(profile, paths, &image).await?;
            progress("starting the container".to_string());
            self.start(name).await?;
        }

        // Some engines ignore `+map` while Steam initializes and stay
        // hibernating. Netcon is up early, so keep asking it to load the map
        // until the server answers. Retrying matters: the first attempt can
        // arrive before the console is ready and is discarded.
        let mut report = OnlineReport::default();
        let mut ready_deadline = tokio::time::Instant::now() + ready_timeout;
        let hard_deadline = tokio::time::Instant::now() + SLOW_START_TIMEOUT;
        let mut last_logs = String::new();
        let mut map_sent = false;
        let mut map_sent_at = tokio::time::Instant::now();
        let mut retried_map = false;
        let mut online = false;
        while tokio::time::Instant::now() < hard_deadline {
            let address = std::net::SocketAddr::from(([127, 0, 0, 1], profile.port));
            if crate::status::query(address).await.map.is_some() {
                online = true;
                break;
            }
            if tokio::time::Instant::now() >= ready_deadline {
                // A big addons folder or a custom campaign can take minutes to
                // load. Keep waiting while the log changes; only give up when
                // the engine stopped making progress.
                let logs = self.logs(name, 300).await.unwrap_or_default();
                if startup_progressed(&logs, &last_logs) {
                    last_logs = logs;
                    ready_deadline = tokio::time::Instant::now() + SLOW_START_STALL;
                    progress("still loading the map and addons".to_string());
                } else {
                    break;
                }
            }
            if map_sent && !retried_map && map_sent_at.elapsed() > Duration::from_secs(25) {
                // Give a stalled load one more push, but never loop reloads.
                map_sent = false;
                retried_map = true;
            }
            if !map_sent
                && crate::rcon::load_map_netcon(&profile.map, &profile.game_mode)
                    .await
                    .is_ok()
            {
                map_sent = true;
                map_sent_at = tokio::time::Instant::now();
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        if online {
            report.online = true;
            return Ok(report);
        }

        if let Ok(logs) = self.logs(name, 200).await
            && is_steam_stall(&logs)
        {
            report.steam_waits = 1;
            progress("Steam is not answering yet".to_string());
        }
        Ok(report)
    }

    pub async fn logs(&self, name: &str, tail: usize) -> Result<String> {
        let options = LogsOptionsBuilder::default()
            .stdout(true)
            .stderr(true)
            .tail(&tail.to_string())
            .follow(false)
            .build();
        let mut stream = self.inner.logs(name, Some(options));
        let mut lines = Vec::new();
        while let Some(item) = stream.next().await {
            match item? {
                LogOutput::StdOut { message } | LogOutput::StdErr { message } => {
                    lines.push(String::from_utf8_lossy(&message).trim_end().to_string());
                }
                LogOutput::Console { message } => {
                    lines.push(String::from_utf8_lossy(&message).trim_end().to_string());
                }
                LogOutput::StdIn { .. } => {}
            }
        }
        Ok(lines.join("\n"))
    }

    /// Run a command inside the game container and return its stdout.
    pub async fn exec(&self, name: &str, args: &[&str]) -> Result<String> {
        let output = quiet(tokio::process::Command::new("docker"))
            .arg("exec")
            .arg(name)
            .args(args)
            .output()
            .await
            .map_err(|error| Error::Other(format!("docker exec: {error}")))?;
        if !output.status.success() {
            return Err(Error::Other(format!(
                "docker exec failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }

    /// Run a shell snippet inside the game container.
    pub async fn exec_shell(&self, name: &str, script: &str) -> Result<String> {
        self.exec(name, &["sh", "-c", script]).await
    }

    /// Copy a file from the container to the host. The parent directory is
    /// created first; `docker cp` cannot create a missing host parent.
    pub async fn copy_from_container(
        &self,
        name: &str,
        container_path: &str,
        host_path: &Path,
    ) -> Result<()> {
        if let Some(parent) = host_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let output = quiet(tokio::process::Command::new("docker"))
            .arg("cp")
            .arg(format!("{name}:{container_path}"))
            .arg(host_path)
            .output()
            .await
            .map_err(|error| Error::Other(format!("docker cp out: {error}")))?;
        if !output.status.success() {
            return Err(Error::Other(format!(
                "could not copy {container_path} out of the container: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(())
    }

    /// Copy a host file into the container, creating its parent directory.
    pub async fn copy_to_container(
        &self,
        host_path: &Path,
        name: &str,
        container_path: &str,
    ) -> Result<()> {
        if !host_path.is_file() {
            return Err(Error::NotFound(format!(
                "local file not found: {}",
                host_path.display()
            )));
        }
        if let Some(parent) = std::path::Path::new(container_path).parent()
            && let Some(parent) = parent.to_str()
        {
            self.exec(name, &["mkdir", "-p", parent]).await?;
        }
        let output = quiet(tokio::process::Command::new("docker"))
            .arg("cp")
            .arg(host_path)
            .arg(format!("{name}:{container_path}"))
            .output()
            .await
            .map_err(|error| Error::Other(format!("docker cp in: {error}")))?;
        if !output.status.success() {
            return Err(Error::Other(format!(
                "could not copy {} into the container: {}",
                host_path.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(())
    }

    /// Tail the engine's `console.log`. This is the stream that contains
    /// VScript `printl` output; Docker's stdout does not.
    pub async fn console_log(&self, name: &str, tail: usize) -> Result<String> {
        let tail = tail.max(1);
        self.exec(
            name,
            &[
                "sh",
                "-c",
                &format!("tail -n {tail} {CONSOLE_LOG_PATH} 2>/dev/null"),
            ],
        )
        .await
    }
}

/// Remove a user-supplied `-tickrate N` pair so the profile value is the only
/// one passed to the entrypoint.
fn without_tickrate_arg(args: &str) -> String {
    let mut kept = Vec::new();
    let mut skip_next = false;
    for token in args.split_whitespace() {
        if skip_next {
            skip_next = false;
            continue;
        }
        if token == "-tickrate" {
            skip_next = true;
            continue;
        }
        kept.push(token);
    }
    kept.join(" ")
}

/// EXTRA_ARGS for the image entrypoint.
///
/// The entrypoint appends this **before** `-game left4dead2`, so it must not
/// contain `+exec server.cfg` (srcds already execs server.cfg on map start)
/// or any other command that needs the game module to exist.
pub fn extra_args_for(profile: &ServerProfile) -> String {
    let mut extra = format!(
        "-tickrate {} +maxplayers {} +z_difficulty {}",
        profile.tickrate, profile.max_players, profile.difficulty
    );
    let user = without_tickrate_arg(profile.extra_args.trim());
    if !user.is_empty() {
        extra.push(' ');
        extra.push_str(&user);
    }
    extra
}

/// Arguments for `srcds_run` when the app launches the server directly.
///
/// The upstream entrypoint runs SteamCMD `app_update` before every start,
/// which costs up to a minute even though the game files already live in the
/// image. Bypassing the entrypoint keeps the one-click start in seconds.
pub fn srcds_args(profile: &ServerProfile) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-condebug".into(),
        "+sv_logecho".into(),
        "1".into(),
        "+hostname".into(),
        profile.hostname.clone(),
        "+sv_region".into(),
        "255".into(),
        "+motd_enabled".into(),
        u8::from(profile.motd_enabled).to_string(),
        "+sv_lan".into(),
        "0".into(),
    ];
    args.extend(
        extra_args_for(profile)
            .split_whitespace()
            .map(str::to_string),
    );
    let gslt = profile.gslt.trim();
    if !gslt.is_empty() {
        // A GSLT gives the server a stable Steam identity instead of an
        // anonymous game-server login.
        args.push("+sv_setsteamaccount".into());
        args.push(gslt.to_string());
    }
    args.extend([
        "-port".to_string(),
        profile.port.to_string(),
        "-netconport".to_string(),
        crate::rcon::NETCON_PORT.to_string(),
        "-netconpassword".to_string(),
        crate::rcon::NETCON_PASSWORD.to_string(),
    ]);
    // The mode must be active before the level starts. server.cfg is executed
    // after the map loads, so setting mp_gamemode there is too late: survival
    // and scavenge would run a coop map with no director.
    args.extend(["+mp_gamemode".to_string(), profile.game_mode.clone()]);
    // `+map` must be last: the engine starts the level as soon as it sees it,
    // and any `+` command placed after it may never be applied.
    args.extend(["+map".to_string(), profile.map.clone()]);
    args
}

fn game_port_bindings(port: u16) -> HashMap<String, Option<Vec<PortBinding>>> {
    let host_port = port.to_string();
    let binding = vec![PortBinding {
        host_ip: None,
        host_port: Some(host_port),
    }];
    HashMap::from([
        (format!("{port}/tcp"), Some(binding.clone())),
        (format!("{port}/udp"), Some(binding)),
    ])
}

fn game_exposed_ports(port: u16) -> Vec<String> {
    vec![format!("{port}/tcp"), format!("{port}/udp")]
}

fn motd_http_port_binding() -> HashMap<String, Option<Vec<PortBinding>>> {
    HashMap::from([(
        format!("{MOTD_HTTP_PORT}/tcp"),
        Some(vec![PortBinding {
            host_ip: None,
            host_port: Some(MOTD_HTTP_PORT.to_string()),
        }]),
    )])
}

fn profile_image(profile: &ServerProfile, paths: &AppPaths) -> Result<String> {
    let config = paths.load_config()?;
    let _ = profile;
    Ok(config.image)
}

/// Typical Docker Desktop executable locations on Windows.
pub fn desktop_exe_path() -> Option<PathBuf> {
    let program_files = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:/Program Files"));
    let candidates = [
        program_files.join("Docker/Docker/Docker Desktop.exe"),
        PathBuf::from("C:/Program Files/Docker/Docker/Docker Desktop.exe"),
        PathBuf::from("C:/Program Files (x86)/Docker/Docker/Docker Desktop.exe"),
    ];
    candidates.into_iter().find(|path| path.is_file())
}

/// Ask Docker Desktop to start. Returns a friendly error when not installed.
pub fn launch_desktop() -> Result<()> {
    let path = desktop_exe_path()
        .ok_or_else(|| Error::NotFound("Docker Desktop.exe was not found".into()))?;
    std::process::Command::new(path).spawn()?;
    Ok(())
}

/// How long to wait for the game to answer A2S before a recovery step.
pub const ONLINE_TIMEOUT: Duration = Duration::from_secs(45);

/// Upper bound for a slow but healthy start. A large addons folder (hundreds
/// of VPKs) can take many minutes to mount on Windows Docker, so the readiness
/// wait keeps extending while the log still grows.
pub const SLOW_START_TIMEOUT: Duration = Duration::from_secs(20 * 60);

/// How long the engine may stay silent (no new log lines) during a slow start
/// before it is considered stalled. Custom campaigns can load a big VPK and
/// print nothing for a while.
pub const SLOW_START_STALL: Duration = Duration::from_secs(180);

/// How many extra readiness windows to wait through while Steam is not
/// answering before giving up. Each round is `ONLINE_TIMEOUT` long.
pub const STEAM_WAIT_ROUNDS: u8 = 0;

/// True while a running server is still making startup progress. The tail
/// window has a fixed line count, so the length saturates and only the content
/// tells whether new lines arrived. A crash loop restarts the engine forever
/// and never comes online, so it must not count as progress.
pub fn startup_progressed(logs: &str, previous_logs: &str) -> bool {
    logs != previous_logs
        && logs
            .matches("Server will auto-restart if there is a crash.")
            .count()
            <= 1
}

/// Recovery step after the server did not answer within the readiness timeout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnlineStep {
    /// Restart the container (clears most Steam-init hangs).
    Restart,
    /// Delete and recreate the container (clears stale writable-layer state).
    Recreate,
    /// Give up and report the failure to the user.
    GiveUp,
}

/// What the automatic recovery did before the server came online.
#[derive(Debug, Clone, Copy, Default)]
pub struct OnlineReport {
    pub online: bool,
    pub restarts: u8,
    pub recreates: u8,
    /// Rounds spent waiting for Steam to answer (no restart, just patience).
    pub steam_waits: u8,
}

impl std::fmt::Display for OnlineReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.online {
            match (self.restarts, self.recreates) {
                (0, 0) => write!(f, "server ready"),
                (r, 0) => write!(f, "server ready after {r} automatic restart"),
                (r, c) => write!(
                    f,
                    "server ready after {r} restart and {c} automatic container recreate"
                ),
            }
        } else if self.steam_waits > 0 {
            write!(
                f,
                "server did not start: Steam is not answering (waited {} rounds)",
                self.steam_waits
            )
        } else {
            write!(f, "server did not start")
        }
    }
}

/// True while `srcds` is stuck in Steam initialization and has not reached the
/// game. Restarting does not help in that state (it only adds another Steam
/// login attempt); waiting does. See `ensure_online`.
pub fn is_steam_stall(logs: &str) -> bool {
    logs.contains("SteamAPI_Init")
        && !logs.contains("VAC secure mode")
        && !logs.contains("Loading map")
}

/// Choose the next recovery step after a failed readiness wait.
pub fn next_online_step(restarts: u8, recreates: u8) -> OnlineStep {
    if restarts < 1 {
        OnlineStep::Restart
    } else if recreates < 1 {
        OnlineStep::Recreate
    } else {
        OnlineStep::GiveUp
    }
}

/// Poll A2S until the game answers or the timeout expires.
pub async fn wait_until_online(port: u16, timeout: Duration) -> bool {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if crate::status::query(address).await.map.is_some() {
            return true;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    false
}

/// Parse the last SteamCMD download progress line from container logs.
/// Example: `Downloading update (575 of 42,739 KB)...`
pub fn steamcmd_progress(logs: &str) -> Option<(u64, u64)> {
    for line in logs.lines().rev() {
        let start = line.find("Downloading update (")? + "Downloading update (".len();
        let rest = &line[start..];
        let end = rest.find(" KB)")?;
        let pair = &rest[..end];
        let (current, total) = pair.split_once(" of ")?;
        let current = current.replace(',', "").trim().parse::<u64>().ok()?;
        let total = total.replace(',', "").trim().parse::<u64>().ok()?;
        if total > 0 {
            return Some((current, total));
        }
    }
    None
}

/// Ensure a path is usable as a Docker bind source before creating a server.
pub fn validate_bind_source(path: &Path) -> Result<()> {
    if !path.exists() {
        return Err(Error::InvalidInput(format!(
            "path does not exist: {}",
            path.display()
        )));
    }
    Ok(())
}

/// Refuse to start a server whose map is not installed. srcds accepts `+map`
/// for a missing custom campaign, then hangs right after `Server is
/// hibernating`: it never reaches `Host_NewGame`, never connects to Steam and
/// never gets a token, which looks exactly like a Steam failure.
pub fn ensure_map_installed(profile: &ServerProfile, paths: &AppPaths) -> Result<()> {
    let addons = paths.addons_dir(&profile.id);
    if crate::catalog::map_available_in_addons(&profile.map, &addons) {
        return Ok(());
    }
    Err(Error::InvalidInput(format!(
        "map '{}' is not installed in the server addons: add the workshop campaign (Addons tab) or choose another map",
        profile.map
    )))
}

/// Script that replaces the engine `ems` volume with the client copy. The
/// server writes its own settings there at runtime, so a sync is a deliberate
/// full replace: back up the current volume first, then copy the client one.
/// Script that makes the engine volume an exact copy of the host addons
/// folder. `rm -rf /dst/*` misses dotfiles, so delete every VPK explicitly
/// before the copy; the signature marker itself is not a VPK and stays.
pub fn addons_mirror_script() -> &'static str {
    "find /dst -type f \\( -name '*.vpk' -o -name '*.vpk.disabled' \\) -delete && \
     rm -rf /dst/* && \
     cp -a /src/. /dst/ && \
     chown -R louis:louis /dst"
}

/// Script that removes deleted VPKs from the engine volume. The addon names
/// arrive as positional arguments so spaces and nested `workshop/` paths stay
/// intact; `all` removes every mounted or disabled VPK in one pass.
pub fn addon_removal_script(all: bool) -> &'static str {
    if all {
        "find /dst -type f \\( -name '*.vpk' -o -name '*.vpk.disabled' \\) -delete && \
         if [ -f /src/addonlist.txt ]; then cp -a /src/addonlist.txt /dst/addonlist.txt; fi && \
         chown -R louis:louis /dst"
    } else {
        "for name in \"$@\"; do rm -f \"/dst/$name\" \"/dst/$name.disabled\"; done && \
         if [ -f /src/addonlist.txt ]; then cp -a /src/addonlist.txt /dst/addonlist.txt; fi && \
         chown -R louis:louis /dst"
    }
}

pub fn ems_sync_script() -> &'static str {
    "mkdir -p /backup && cp -a /dst/. /backup/ 2>/dev/null || true; \
     rm -rf /dst/* && \
     cp -a /src/. /dst/ && \
     chown -R louis:louis /dst"
}

/// Script that mirrors the user's cfg into the engine-facing Docker volume.
///
/// The volume mounts over the image's `/cfg`, which also holds the engine's
/// default configs (`valve.rc`, `moddefaults.txt`, `config_default.cfg`, ...).
/// Wiping the volume before copying the user's files removes those defaults
/// and srcds never reaches `Host_NewGame`: it prints `Server is hibernating`,
/// hangs, never connects to Steam and never gets a token. Seed the image
/// defaults first (without clobbering edited files), then overlay the user's
/// cfg, which stays the source of truth.
pub fn cfg_sync_script() -> &'static str {
    "mkdir -p /dst && \
     cp -a -n /cfg/. /dst/ 2>/dev/null || true; \
     cp -a /src/. /dst/ && \
     chown -R louis:louis /dst"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn docker_memory_excludes_reclaimable_page_cache() {
        let mib = 1024 * 1024;
        let mut stats = bollard::models::ContainerMemoryStats {
            usage: Some(800 * mib),
            ..Default::default()
        };
        assert_eq!(docker_memory_used_mb(&stats), Some(800.0));

        stats.stats = Some(HashMap::from([("inactive_file".to_string(), 200 * mib)]));
        assert_eq!(
            docker_memory_used_mb(&stats),
            Some(600.0),
            "cgroup v2 page cache must be removed like docker stats does"
        );

        stats.stats = Some(HashMap::from([
            ("total_inactive_file".to_string(), 300 * mib),
            ("inactive_file".to_string(), 200 * mib),
        ]));
        assert_eq!(
            docker_memory_used_mb(&stats),
            Some(500.0),
            "cgroup v1 total_inactive_file has priority"
        );

        stats.usage = Some(100 * mib);
        stats.stats = Some(HashMap::from([("inactive_file".to_string(), 200 * mib)]));
        assert_eq!(
            docker_memory_used_mb(&stats),
            Some(0.0),
            "a cache larger than usage must not underflow"
        );

        assert_eq!(
            docker_memory_used_mb(&bollard::models::ContainerMemoryStats::default()),
            None
        );
    }

    #[test]
    fn parses_steamcmd_progress() {
        let logs = "line\nDownloading update (575 of 42,739 KB)...\nother\nDownloading update (1234 of 42,739 KB)...";
        assert_eq!(steamcmd_progress(logs), Some((1234, 42739)));
        assert_eq!(
            steamcmd_progress("Success! App '222860' fully installed."),
            None
        );
    }

    #[test]
    fn recovery_restarts_then_recreates_then_gives_up() {
        // A hung container that never answers must be restarted once, then
        // recreated once, and only then reported as failed.
        assert_eq!(next_online_step(0, 0), OnlineStep::Restart);
        assert_eq!(next_online_step(1, 0), OnlineStep::Recreate);
        assert_eq!(next_online_step(1, 1), OnlineStep::GiveUp);
        assert_eq!(next_online_step(3, 2), OnlineStep::GiveUp);
    }

    #[test]
    fn extra_args_carry_tickrate_and_never_exec() {
        let profile = ServerProfile {
            tickrate: 100,
            max_players: 4,
            difficulty: "normal".to_string(),
            extra_args: "-tickrate 30 +sv_lan 0".to_string(),
            ..Default::default()
        };
        let extra = extra_args_for(&profile);
        assert!(extra.contains("-tickrate 100"));
        assert!(
            !extra.contains("-tickrate 30"),
            "a stale tickrate in extra args must be replaced, not duplicated"
        );
        assert_eq!(extra.matches("-tickrate").count(), 1);
        assert!(extra.contains("+maxplayers 4"));
        assert!(extra.contains("+z_difficulty normal"));
        assert!(extra.contains("+sv_lan 0"));
        assert!(
            !extra.contains("+exec"),
            "exec before -game stalls the server before Host_NewGame"
        );
    }

    #[test]
    fn stale_container_command_needs_a_recreate() {
        let profile = ServerProfile::default();
        let cmd = srcds_args(&profile);
        assert!(command_matches_profile(&cmd, &profile));

        let mut changed = profile.clone();
        changed.map = "wow_map5".to_string();
        assert!(
            !command_matches_profile(&cmd, &changed),
            "a saved map change must force a recreate instead of starting the old map"
        );

        let mut changed = profile.clone();
        changed.tickrate = 100;
        assert!(!command_matches_profile(&cmd, &changed));
    }

    #[test]
    fn moved_data_folder_marks_the_motd_bind_stale() {
        let profile = ServerProfile::default();
        let cmd = srcds_args(&profile);
        let old_paths = AppPaths {
            root: std::path::PathBuf::from("C:/Users/user/AppData/Roaming/L4D2ServerBox/data"),
        };
        let new_paths = AppPaths {
            root: std::path::PathBuf::from("D:/ServerBoxData"),
        };
        let target = "/home/louis/l4d2/left4dead2/motd_images:ro";
        let old_bind = format!(
            "/run/desktop/mnt/host/c/Users/user/AppData/Roaming/L4D2ServerBox/data/servers/default/motd_images:{}",
            target
        );
        let old_crash = format!(
            "/run/desktop/mnt/host/c/Users/user/AppData/Roaming/L4D2ServerBox/data/logs/crashes/default:{}",
            CONTAINER_CRASH_DIR
        );
        assert!(
            container_config_matches(
                &cmd,
                &[old_bind.clone(), old_crash.clone()],
                &profile,
                &old_paths
            ),
            "Docker Desktop's /run/desktop/mnt/host path must compare equal to C:/"
        );
        let new_bind = format!("D:/ServerBoxData/servers/default/motd_images:{}", target);
        assert!(
            !container_config_matches(
                &cmd,
                &[old_bind.clone(), old_crash.clone()],
                &profile,
                &new_paths
            ),
            "a moved data folder must recreate the container instead of mounting the old path"
        );
        let new_crash = format!(
            "D:/ServerBoxData/logs/crashes/default:{}",
            CONTAINER_CRASH_DIR
        );
        assert!(container_config_matches(
            &cmd,
            &[new_bind.clone(), new_crash.clone()],
            &profile,
            &new_paths
        ));
        assert!(
            !container_config_matches(&cmd, &[new_bind], &profile, &new_paths),
            "an old container without the crash-log mount must be recreated"
        );
    }

    #[test]
    fn srcds_args_launch_the_map_and_the_profile_tickrate() {
        let profile = ServerProfile {
            map: "c8m1_apartment".to_string(),
            game_mode: "survival".to_string(),
            tickrate: 100,
            port: 27016,
            extra_args: "-tickrate 30".to_string(),
            ..Default::default()
        };
        let args = srcds_args(&profile);
        assert_eq!(args.first().map(String::as_str), Some("-condebug"));
        assert!(
            args.iter().any(|arg| arg == "-condebug"),
            "runtime VScript printl must be written to console.log"
        );
        assert!(args.iter().any(|arg| arg == "+sv_logecho"));
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "+map" && pair[1] == "c8m1_apartment"),
            "the direct launch must pass the map to +map"
        );
        assert_eq!(
            args.last().map(String::as_str),
            Some("c8m1_apartment"),
            "nothing may follow the map argument: srcds ignores later + commands"
        );
        assert_eq!(
            args.iter().filter(|arg| *arg == "+map").count(),
            1,
            "the map must be started exactly once"
        );
        assert_eq!(args.iter().filter(|arg| *arg == "-tickrate").count(), 1);
        assert!(args.contains(&"100".to_string()));
        assert!(!args.iter().any(|arg| arg == "30"), "stale tickrate leaked");
        let mode_at = args
            .iter()
            .position(|arg| arg == "+mp_gamemode")
            .expect("the mode must be set before the map");
        assert_eq!(args[mode_at + 1], "survival");
        let map_at = args.iter().position(|arg| arg == "+map").unwrap();
        assert!(mode_at < map_at, "mp_gamemode must come before +map");
        assert!(
            !args
                .iter()
                .any(|arg| arg == "+exec" || arg.contains("server.cfg")),
            "srcds executes server.cfg itself on map start"
        );
        let map_at = args.iter().position(|arg| arg == "+map").unwrap();
        let maxplayers_at = args
            .iter()
            .position(|arg| arg == "+maxplayers")
            .expect("maxplayers must be passed");
        assert!(
            maxplayers_at < map_at,
            "+ commands after +map are ignored; maxplayers must come first"
        );
    }

    #[test]
    fn gslt_is_passed_to_the_launch_before_the_map() {
        let online = ServerProfile {
            gslt: "ABC123".to_string(),
            ..Default::default()
        };
        let args = srcds_args(&online);
        assert!(args.contains(&"+sv_setsteamaccount".to_string()));
        assert!(args.contains(&"ABC123".to_string()));
        let token = args
            .iter()
            .position(|arg| arg == "+sv_setsteamaccount")
            .unwrap();
        let map = args.iter().position(|arg| arg == "+map").unwrap();
        assert!(
            token < map,
            "the token must be applied before the map starts"
        );

        let online = ServerProfile::default();
        assert!(
            !srcds_args(&online).contains(&"+sv_setsteamaccount".to_string()),
            "an empty token must not be passed"
        );
    }

    #[test]
    fn detects_a_steam_initialization_stall() {
        let stalled = "Game_srv.so loaded for \"Left 4 Dead 2\"\n\
                       [S_API] SteamAPI_Init(): Loaded '/home/louis/.steam/sdk32/steamclient.so' OK.\n\
                       [S_API FAIL] SteamAPI_Init() failed; create pipe failed.";
        assert!(is_steam_stall(stalled));

        let ready = "SteamAPI_Init(): OK\nVAC secure mode is activated.";
        assert!(!is_steam_stall(ready));

        let loading = "SteamAPI_Init(): OK\nLoading map c1m1_hotel";
        assert!(!is_steam_stall(loading));

        // No Steam log at all: not a Steam stall, use the normal recovery.
        assert!(!is_steam_stall("Server is hibernating"));
    }

    #[test]
    fn missing_custom_map_is_rejected_before_start() {
        let dir = std::env::temp_dir().join(format!("serverbox_map_check_{}", std::process::id()));
        let paths = AppPaths { root: dir.clone() };
        let missing = ServerProfile {
            map: "tumtara_legacy".to_string(),
            ..Default::default()
        };
        std::fs::create_dir_all(paths.addons_dir(&missing.id)).unwrap();
        let error = ensure_map_installed(&missing, &paths)
            .expect_err("a map no server VPK ships must not reach srcds")
            .to_string();
        assert!(error.contains("tumtara_legacy"));
        assert!(error.contains("not installed"), "got: {error}");

        let official = ServerProfile {
            map: "c1m1_hotel".to_string(),
            ..Default::default()
        };
        assert!(ensure_map_installed(&official, &paths).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn startup_progress_keeps_waiting_but_stops_on_a_crash_loop() {
        // New log output means the addons/map are still loading. The tail
        // window has a fixed length, so only the content proves progress.
        assert!(startup_progressed(
            "Loading addon script a\nLoading addon script b",
            "Loading addon script a"
        ));
        // No new output: the engine is stalled.
        let stalled = "Loading addon script a";
        assert!(!startup_progressed(stalled, stalled));
        // A crash loop grows the log forever but never comes online.
        let looping = "Server will auto-restart if there is a crash.\n\
                       #Game_srv.so loaded for \"Left 4 Dead 2\"\n\
                       Server is hibernating\n\
                       Server will auto-restart if there is a crash.\n";
        assert!(!startup_progressed(looping, ""));
        // VAC can appear before the map starts answering A2S; new log lines
        // after it still mean the engine is loading, not stalled.
        let ready =
            "Server will auto-restart if there is a crash.\nVAC secure mode is activated.\nmore";
        assert!(startup_progressed(ready, ""));
        assert!(!startup_progressed(ready, ready));
    }

    #[test]
    fn online_report_mentions_what_was_recovered() {
        let plain = OnlineReport {
            online: true,
            ..Default::default()
        };
        assert_eq!(plain.to_string(), "server ready");
        let restarted = OnlineReport {
            online: true,
            restarts: 1,
            recreates: 0,
            steam_waits: 0,
        };
        assert!(restarted.to_string().contains("automatic restart"));
        let recreated = OnlineReport {
            online: true,
            restarts: 1,
            recreates: 1,
            steam_waits: 0,
        };
        assert!(recreated.to_string().contains("recreate"));
        let failed = OnlineReport::default();
        assert_eq!(failed.to_string(), "server did not start");
        let steam = OnlineReport {
            online: false,
            steam_waits: 4,
            ..Default::default()
        };
        assert!(steam.to_string().contains("Steam is not answering"));
    }

    #[test]
    fn cfg_sync_keeps_the_image_default_configs() {
        let script = cfg_sync_script();
        assert!(
            script.contains("/cfg/."),
            "the image defaults (valve.rc, moddefaults.txt) must be seeded into the volume"
        );
        assert!(
            script.contains("cp -a -n /cfg/."),
            "seeding defaults must not clobber user-edited files"
        );
        assert!(
            !script.contains("rm -rf /dst"),
            "wiping the cfg volume deletes valve.rc and srcds never reaches Host_NewGame"
        );
        assert!(
            script.contains("cp -a /src/."),
            "the user's cfg must still overwrite the defaults"
        );
    }

    #[test]
    fn validate_bind_source_rejects_missing_path() {
        let missing = PathBuf::from("Z:/definitely-missing-l4d2sb-path");
        let err = validate_bind_source(&missing).unwrap_err().to_string();
        assert!(err.contains("path does not exist"));
    }

    #[test]
    fn container_brief_display_includes_name_state_and_image() {
        let brief = ContainerBrief {
            id: "1".to_string(),
            name: "srv".to_string(),
            image: "img".to_string(),
            state: "running".to_string(),
            status: "Up".to_string(),
            profile: "default".to_string(),
        };
        let text = brief.to_string();
        assert!(text.contains("srv"));
        assert!(text.contains("running"));
        assert!(text.contains("img"));
    }

    #[test]
    fn game_ports_follow_profile_port_not_client_default() {
        let bindings = game_port_bindings(27016);
        assert!(!bindings.contains_key("27015/tcp"));
        assert!(!bindings.contains_key("27015/udp"));
        let udp = bindings
            .get("27016/udp")
            .expect("UDP binding for the profile port")
            .as_ref()
            .expect("binding list");
        assert_eq!(udp[0].host_port.as_deref(), Some("27016"));
        let tcp = bindings
            .get("27016/tcp")
            .expect("TCP binding for the profile port")
            .as_ref()
            .expect("binding list");
        assert_eq!(tcp[0].host_port.as_deref(), Some("27016"));

        let exposed = game_exposed_ports(27016);
        assert!(exposed.contains(&"27016/udp".to_string()));
        assert!(!exposed.contains(&"27015/udp".to_string()));
    }

    #[test]
    fn motd_http_port_is_published() {
        let bindings = motd_http_port_binding();
        let binding = bindings
            .get(&format!("{MOTD_HTTP_PORT}/tcp"))
            .expect("MOTD image HTTP binding")
            .as_ref()
            .expect("binding list");
        assert_eq!(
            binding[0].host_port.as_deref(),
            Some(MOTD_HTTP_PORT.to_string().as_str())
        );
    }

    #[test]
    fn profile_port_validation_rejects_client_and_netcon_ports() {
        assert!(crate::config::validate_game_port(27015).is_err());
        assert!(crate::config::validate_game_port(27017).is_err());
        assert!(crate::config::validate_game_port(27016).is_ok());
    }

    #[test]
    fn runtime_image_tag_is_stable_and_base_specific() {
        assert_eq!(
            runtime_image_tag("left4devops/l4d2:latest"),
            runtime_image_tag("left4devops/l4d2:latest")
        );
        assert_ne!(
            runtime_image_tag("left4devops/l4d2:latest"),
            runtime_image_tag("other/image:latest")
        );
        assert!(runtime_image_tag("x").starts_with(RUNTIME_IMAGE_PREFIX));
    }

    #[test]
    fn runtime_dockerfile_keeps_the_game_libs_and_fixes_symlinks() {
        let dockerfile = runtime_dockerfile("left4devops/l4d2:latest");
        assert!(dockerfile.contains("FROM left4devops/l4d2:latest"));
        assert!(
            !dockerfile.contains("COPY libstdc++"),
            "replacing the game's libstdc++ deadlocks the engine while scanning addons"
        );
        assert!(
            !dockerfile.contains("COPY libgcc_s"),
            "replacing the game's libgcc_s deadlocks the engine while scanning addons"
        );
        assert!(dockerfile.contains("rm -f /home/louis/l4d2/left4dead2/addons"));
        assert!(dockerfile.contains(
            "mkdir -p /home/louis/l4d2/left4dead2/addons /home/louis/l4d2/left4dead2/cfg /home/louis/l4d2/left4dead2/ems"
        ));
        // Build the marker from the constant so a mutation of the Dockerfile
        // line cannot rewrite the assertion too.
        let ems_owner = format!("chown louis:louis {EMS_MOUNT}");
        assert!(
            dockerfile.contains(&ems_owner),
            "a fresh ems volume must be writable by the game user"
        );
        let motd_link = format!("ln -sfn cfg/{}", "motd.txt");
        assert!(
            dockerfile.contains(&motd_link),
            "the engine reads left4dead2/motd.txt, so it must point at the cfg volume"
        );
        assert!(dockerfile.contains("USER louis"));
        assert!(
            dockerfile.contains("COPY --from=busybox:1.36-musl /bin/busybox /bin/busybox"),
            "the runtime image needs a static HTTP server for MOTD images"
        );
        assert!(
            dockerfile
                .contains("COPY serverbox-entrypoint.sh /usr/local/bin/serverbox-entrypoint.sh"),
            "the crash-log supervisor must be copied into the runtime image"
        );
        assert!(dockerfile.contains("chmod +x /usr/local/bin/serverbox-entrypoint.sh"));
        let script = runtime_entrypoint_script();
        assert!(script.contains("busybox httpd"));
        assert!(script.contains("/home/louis/l4d2/left4dead2/motd_images"));
        let expose = format!("EXPOSE {MOTD_HTTP_PORT}");
        assert!(dockerfile.contains(&expose));
        assert!(dockerfile.contains("/usr/local/bin/serverbox-entrypoint.sh"));
    }

    #[test]
    fn runtime_entrypoint_records_crash_reports_and_keeps_auto_restart() {
        let script = runtime_entrypoint_script();
        assert!(
            script.contains("./srcds_run -norestart \"$@\""),
            "the supervisor must observe the engine's exit status"
        );
        assert!(script.contains("tail -n \"$MAX_LINES\" \"$CONSOLE_LOG\""));
        assert!(script.contains("crash-$stamp.log"));
        assert!(script.contains("SIGSEGV (segmentation fault)"));
        assert!(script.contains("Reason: $(describe_status \"$code\")"));
        assert!(script.contains("MAX_REPORTS=20"));
        assert!(script.contains("Server will auto-restart if there is a crash."));
        assert!(script.contains("sleep 10"));
        assert!(script.contains("trap stop_server TERM INT"));
        assert!(
            !script.contains("sv_setsteamaccount") && !script.contains("netconpassword"),
            "crash reports must not copy secret launch arguments"
        );
    }

    #[test]
    fn runtime_image_tag_changes_when_the_dockerfile_changes() {
        // A changed Dockerfile must produce a new tag, otherwise existing
        // installs keep the broken image that hangs on startup.
        let base = "left4devops/l4d2:latest";
        let legacy = format!(
            "{RUNTIME_IMAGE_PREFIX}-{:016x}",
            base.bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
            })
        );
        assert_ne!(runtime_image_tag(base), legacy);
        assert!(runtime_image_tag(base).starts_with(RUNTIME_IMAGE_PREFIX));
    }

    #[test]
    fn addons_volume_is_profile_specific() {
        assert_eq!(addons_volume_name("default"), "serverbox-addons-default");
        assert_ne!(addons_volume_name("default"), addons_volume_name("server2"));
        assert_eq!(cfg_volume_name("default"), "serverbox-cfg-default");
        assert_ne!(cfg_volume_name("default"), cfg_volume_name("server2"));
        assert_eq!(ems_volume_name("default"), "serverbox-ems-default");
        assert_ne!(ems_volume_name("default"), ems_volume_name("server2"));
    }

    #[test]
    fn ems_sync_backs_up_then_replaces_the_volume() {
        let script = ems_sync_script();
        // Build the marker from parts so the mutation of the script does not
        // also rewrite this assertion.
        let backup_marker = format!("cp -a /dst/. {}", "/backup/");
        assert!(
            script.contains(&backup_marker),
            "the current server ems must be backed up before it is replaced"
        );
        assert!(
            script.contains("rm -rf /dst/*"),
            "the sync is a full replace, not a merge"
        );
        assert!(
            script.contains("cp -a /src/. /dst/"),
            "the client ems must become the new content"
        );
        assert!(script.contains("chown -R louis:louis /dst"));
    }

    #[test]
    fn addon_mirror_script_removes_hidden_stale_vpks_before_copying() {
        let script = addons_mirror_script();
        // Build the marker from parts so a mutation of the script does not
        // also rewrite this assertion.
        let find_command = format!("find {} -type f", "/dst");
        assert!(
            script.contains(&find_command),
            "a hidden or nested stale VPK must not survive the full mirror"
        );
        assert!(
            script.contains("-name '*.vpk'") && script.contains("-name '*.vpk.disabled'"),
            "both enabled and disabled VPKs must be deleted"
        );
        assert!(
            script.contains("rm -rf /dst/*"),
            "the mirror must still remove every visible detail of the old volume"
        );
        assert!(
            script.contains("cp -a /src/. /dst/"),
            "the host folder must become the new volume content"
        );
    }

    #[test]
    fn addon_removal_script_deletes_enabled_and_disabled_vpks() {
        let selected = addon_removal_script(false);
        assert!(
            selected.contains("/dst/$name.disabled"),
            "deleting a disabled addon must remove its renamed file too"
        );
        assert!(
            selected.contains("cp -a /src/addonlist.txt /dst/addonlist.txt"),
            "the engine list must match the remaining files immediately"
        );

        let all = addon_removal_script(true);
        assert!(
            all.contains("-name '*.vpk'") && all.contains("-name '*.vpk.disabled'"),
            "delete all must remove both enabled and disabled VPKs"
        );
        assert!(
            all.contains("cp -a /src/addonlist.txt /dst/addonlist.txt"),
            "delete all must also clear the engine addon list"
        );
    }
}
