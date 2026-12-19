// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

//! Optional internet access through playit.gg.
//!
//! A dedicated `srcds` cannot use the Steam client's lobby/NAT traversal, so
//! friends outside the LAN normally need a router port forward. playit.gg
//! relays UDP through its own network, so the router is never touched.
//!
//! The utility never stores a playit password. The user approves a fresh agent
//! in the browser (`https://playit.gg/claim/<code>`) and only the agent key
//! comes back. That key is all the local agent container needs.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bollard::models::{ContainerCreateBody, HostConfig};
use serde_json::{Value, json};

use crate::config::{LABEL_PROFILE, ServerProfile};
use crate::error::{Error, Result};

/// playit HTTP API. The agent itself uses the same endpoints.
pub const API_BASE: &str = "https://api.playit.gg";
/// Browser page where the user approves a new agent.
pub const CLAIM_BASE: &str = "https://playit.gg/claim/";
/// Official agent image. It runs next to the game container and shares its
/// loopback interface, so no host installation is needed. Pinned to a known
/// release: a future agent major version must not silently change the protocol
/// under existing installs.
pub const AGENT_IMAGE: &str = "ghcr.io/playit-cloud/playit-agent:2.1.0";
/// Label that marks the relay container as ServerBox-managed without making it
/// look like a game server to the container list.
pub const LABEL_PLAYIT: &str = "serverbox.playit";
/// Where the user creates the L4D2 tunnel and copies the public address.
pub const DASHBOARD_URL: &str = "https://playit.gg/account/tunnels";
/// A claim code is valid for a short time; a user who leaves the browser open
/// still has plenty of time to approve it.
pub const CLAIM_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// State returned by `/claim/setup` while the browser page is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimState {
    WaitingForUserVisit,
    WaitingForUser,
    UserAccepted,
    UserRejected,
}

impl ClaimState {
    pub fn from_api(value: &str) -> Option<Self> {
        match value {
            "WaitingForUserVisit" => Some(Self::WaitingForUserVisit),
            "WaitingForUser" => Some(Self::WaitingForUser),
            "UserAccepted" => Some(Self::UserAccepted),
            "UserRejected" => Some(Self::UserRejected),
            _ => None,
        }
    }

    /// Text shown while the claim loop waits for the browser.
    pub fn describe(self) -> &'static str {
        match self {
            Self::WaitingForUserVisit => "Waiting for you to open the playit link…",
            Self::WaitingForUser => "Waiting for you to approve the agent in the browser…",
            Self::UserAccepted => "Approved. Finishing setup…",
            Self::UserRejected => "The agent was not approved in the browser.",
        }
    }
}

/// Envelope used by every playit endpoint: `{ "status": ... , "data": ... }`.
#[derive(Debug, Clone, PartialEq)]
pub enum ApiReply {
    Success(Value),
    Fail(Value),
    Error(String),
}

/// Parse the common `status`/`data` envelope. Playit answers HTTP 400 with a
/// normal JSON body for expected states such as "not approved yet", so the
/// caller must inspect the body instead of the HTTP status.
pub fn parse_reply(body: &str) -> Result<ApiReply> {
    let json: Value = serde_json::from_str(body)
        .map_err(|error| Error::Other(format!("playit sent an unexpected reply: {error}")))?;
    match json.get("status").and_then(Value::as_str) {
        Some("success") => Ok(ApiReply::Success(
            json.get("data").cloned().unwrap_or(Value::Null),
        )),
        Some("fail") => Ok(ApiReply::Fail(
            json.get("data").cloned().unwrap_or(Value::Null),
        )),
        Some("error") => {
            let message = json
                .pointer("/data/message")
                .and_then(Value::as_str)
                .unwrap_or("unknown playit error");
            Ok(ApiReply::Error(message.to_string()))
        }
        other => Err(Error::Other(format!(
            "playit sent an unknown status: {other:?}"
        ))),
    }
}

/// Encode five random bytes as the ten lowercase hex characters playit expects.
pub fn claim_code_from_bytes(bytes: [u8; 5]) -> String {
    let mut code = String::with_capacity(10);
    for byte in bytes {
        code.push_str(&format!("{byte:02x}"));
    }
    code
}

/// Fresh claim code. Five bytes are enough: the code only authorises the
/// browser step and expires quickly.
pub fn generate_claim_code() -> Result<String> {
    let mut bytes = [0u8; 5];
    getrandom::fill(&mut bytes)
        .map_err(|error| Error::Other(format!("cannot generate a playit code: {error}")))?;
    Ok(claim_code_from_bytes(bytes))
}

/// Browser URL for a claim code. Only the exact ten-hex format is accepted so
/// a pasted value cannot redirect the user to another site.
pub fn claim_url(code: &str) -> Result<String> {
    let code = code.trim();
    if code.len() != 10 || !code.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::InvalidInput("invalid playit claim code".into()));
    }
    Ok(format!("{CLAIM_BASE}{code}"))
}

/// A playit agent key is hex (the daemon rejects anything else). Keeping the
/// same rule here means a password accidentally pasted into the key field is
/// rejected before it reaches Docker.
pub fn secret_looks_valid(secret: &str) -> bool {
    let secret = secret.trim();
    secret.len() >= 16
        && secret.len().is_multiple_of(2)
        && secret.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Successful `/claim/setup` reply.
pub fn claim_state_from_reply(reply: ApiReply) -> Result<ClaimState> {
    match reply {
        ApiReply::Success(value) => {
            let raw = value.as_str().unwrap_or_default();
            ClaimState::from_api(raw)
                .ok_or_else(|| Error::Other(format!("playit sent an unknown claim state: {raw:?}")))
        }
        ApiReply::Fail(value) => {
            let code = value.as_str().unwrap_or("unknown");
            Err(Error::Other(claim_fail_message(code)))
        }
        ApiReply::Error(message) => Err(Error::Other(friendly_api_error(&message))),
    }
}

fn claim_fail_message(code: &str) -> String {
    match code {
        "InvalidCode" | "CodeExpired" => {
            "the playit code expired; connect playit.gg again".to_string()
        }
        "VersionTextTooLong" => "playit rejected the client version".to_string(),
        other => format!("playit setup failed: {other}"),
    }
}

/// Turn playit's machine error names into text a player can act on.
fn friendly_api_error(message: &str) -> String {
    match message {
        "InvalidAgentKey" | "MalformedSecret" | "InvalidSecret" => {
            "playit rejected this agent key; connect playit.gg again".to_string()
        }
        "InvalidCode" | "CodeExpired" => {
            "the playit code expired; connect playit.gg again".to_string()
        }
        other => format!("playit: {other}"),
    }
}

/// Successful `/claim/exchange` reply carries the agent key.
pub fn secret_from_reply(reply: ApiReply) -> Result<String> {
    match reply {
        ApiReply::Success(value) => {
            let secret = value
                .get("secret_key")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string();
            if !secret_looks_valid(&secret) {
                return Err(Error::Other(
                    "playit returned an invalid agent key; connect playit.gg again".into(),
                ));
            }
            Ok(secret)
        }
        ApiReply::Fail(value) => {
            let code = value.as_str().unwrap_or("unknown");
            Err(Error::Other(match code {
                "NotAccepted" => "the agent is not approved in the browser yet".to_string(),
                "UserRejected" => "the agent was rejected in the browser".to_string(),
                "CodeExpired" | "CodeNotFound" => {
                    "the playit code expired; connect playit.gg again".to_string()
                }
                other => format!("playit setup failed: {other}"),
            }))
        }
        ApiReply::Error(message) => Err(Error::Other(friendly_api_error(&message))),
    }
}

/// One tunnel shown on the playit account. `display_address` is the public
/// address friends type after `connect`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tunnel {
    pub name: String,
    pub address: String,
    /// `tcp`, `udp` or `both`.
    pub port_type: String,
    pub disabled: bool,
    /// Where the relay forwards traffic inside the agent network namespace.
    pub local_ip: Option<String>,
    pub local_port: Option<u16>,
}

/// Everything the agent reports: tunnels plus the account plan. The login and
/// email are not exposed by the agent key, only the account permissions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentStatus {
    pub tunnels: Vec<Tunnel>,
    pub has_premium: bool,
}

/// Parse `/v1/agents/rundata`. Disabled tunnels are kept so the UI can explain
/// why there is no address instead of silently showing nothing.
pub fn agent_status_from_reply(reply: ApiReply) -> Result<AgentStatus> {
    let value = match reply {
        ApiReply::Success(value) => value,
        ApiReply::Fail(value) => {
            let code = value.as_str().unwrap_or("unknown");
            return Err(Error::Other(match code {
                "InvalidSecret" | "MalformedSecret" => {
                    "playit rejected the agent key; connect playit.gg again".to_string()
                }
                other => format!("playit rejected the request: {other}"),
            }));
        }
        ApiReply::Error(message) => return Err(Error::Other(friendly_api_error(&message))),
    };
    let Some(list) = value.get("tunnels").and_then(Value::as_array) else {
        return Err(Error::Other(
            "playit did not return a tunnel list for this agent".into(),
        ));
    };
    let has_premium = value
        .pointer("/permissions/has_premium")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut tunnels = Vec::new();
    for item in list {
        let address = item
            .get("display_address")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if address.is_empty() {
            continue;
        }
        let mut local_ip = None;
        let mut local_port = None;
        if let Some(fields) = item
            .pointer("/agent_config/fields")
            .and_then(Value::as_array)
        {
            for field in fields {
                let name = field
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let value = field
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim();
                match name {
                    "local_ip" => local_ip = Some(value.to_string()),
                    "local_port" => local_port = value.parse::<u16>().ok(),
                    _ => {}
                }
            }
        }
        tunnels.push(Tunnel {
            name: item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Tunnel")
                .to_string(),
            address: address.to_string(),
            port_type: item
                .get("port_type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase(),
            disabled: item
                .get("disabled_reason")
                .is_some_and(|reason| !reason.is_null()),
            local_ip,
            local_port,
        });
    }
    Ok(AgentStatus {
        tunnels,
        has_premium,
    })
}

/// Backwards-compatible helper for callers that only need the tunnel list.
pub fn tunnels_from_reply(reply: ApiReply) -> Result<Vec<Tunnel>> {
    Ok(agent_status_from_reply(reply)?.tunnels)
}

/// Why a tunnel cannot reach this server, if the origin is known.
///
/// The relay shares the game container's network namespace, so the tunnel must
/// point at loopback and at the profile port. playit's Left 4 Dead 2 preset
/// defaults to 27015, the client port, which is exactly the wrong value for a
/// dedicated server on the same PC.
pub fn tunnel_target_problem(tunnel: &Tunnel, expected_port: u16) -> Option<String> {
    if let Some(port) = tunnel.local_port
        && port != expected_port
    {
        return Some(format!(
            "playit sends this tunnel to local port {port}, but the server uses {expected_port}. Open the tunnel settings on playit.gg and set the local port to {expected_port}."
        ));
    }
    if let Some(ip) = &tunnel.local_ip {
        let ip = ip.trim();
        if !matches!(ip, "127.0.0.1" | "localhost" | "::1" | "[::1]") {
            return Some(format!(
                "playit sends this tunnel to {ip}, but the relay shares the server loopback. Set the tunnel local address to localhost (127.0.0.1) on playit.gg."
            ));
        }
    }
    None
}

/// Prefer an enabled UDP tunnel: L4D2 gameplay is UDP only. `both` also works,
/// while a TCP-only tunnel would show an address that the game cannot use.
pub fn preferred_tunnel(tunnels: &[Tunnel]) -> Option<&Tunnel> {
    tunnels
        .iter()
        .find(|tunnel| !tunnel.disabled && matches!(tunnel.port_type.as_str(), "udp" | "both"))
        .or_else(|| tunnels.iter().find(|tunnel| !tunnel.disabled))
}

/// Split a playit `host:port` address. IPv6 literals must be bracketed.
pub fn split_host_port(address: &str) -> Option<(&str, u16)> {
    let address = address.trim();
    if let Some(rest) = address.strip_prefix('[') {
        let (host, port) = rest.split_once("]:")?;
        return Some((host, port.trim().parse().ok()?));
    }
    let (host, port) = address.rsplit_once(':')?;
    let host = host.trim();
    if host.is_empty() {
        return None;
    }
    Some((host, port.trim().parse().ok()?))
}

/// Prefer the IPv4 literal for the public address.
///
/// playit publishes both an AAAA and an A record. The L4D2 client can pick the
/// IPv6 address first and fail without falling back on a network without
/// global IPv6, which looks exactly like an unreachable server. The A record
/// always works, so resolve it once for display and copy.
pub fn ipv4_address(address: &str) -> Option<String> {
    let (host, port) = split_host_port(address)?;
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Some(format!("{ip}:{port}"));
    }
    let addrs = (host, port).to_socket_addrs().ok()?;
    let ip = addrs
        .filter_map(|address| match address.ip() {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        })
        .next()?;
    Some(format!("{ip}:{port}"))
}

async fn post(path: &str, body: Value, secret: Option<&str>) -> Result<ApiReply> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|error| Error::Other(format!("playit: {error}")))?;
    let mut request = client
        .post(format!("{API_BASE}{path}"))
        .header("User-Agent", format!("L4D2ServerBox/{}", crate::VERSION))
        .json(&body);
    if let Some(secret) = secret {
        request = request.header("Authorization", format!("Agent-Key {}", secret.trim()));
    }
    let response = request
        .send()
        .await
        .map_err(|error| Error::Other(format!("playit is unreachable: {error}")))?;
    let body = response
        .text()
        .await
        .map_err(|error| Error::Other(format!("playit: {error}")))?;
    parse_reply(&body)
}

/// Register the claim code. Must be called once before the browser page can
/// approve it.
pub async fn claim_setup(code: &str) -> Result<ClaimState> {
    let reply = post(
        "/claim/setup",
        json!({
            "code": code,
            "agent_type": "self-managed",
            "version": format!("serverbox {}", crate::VERSION),
        }),
        None,
    )
    .await?;
    claim_state_from_reply(reply)
}

/// Trade an approved claim code for the agent key.
pub async fn claim_exchange(code: &str) -> Result<String> {
    let reply = post("/claim/exchange", json!({ "code": code }), None).await?;
    secret_from_reply(reply)
}

/// Wait for the browser approval, then return the agent key. `cancel` lets the
/// UI stop the wait without leaving a task behind.
pub async fn wait_for_claim<F>(code: &str, cancel: &AtomicBool, mut progress: F) -> Result<String>
where
    F: FnMut(&str),
{
    let deadline = Instant::now() + CLAIM_TIMEOUT;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(Error::Other("playit setup was cancelled".into()));
        }
        if Instant::now() >= deadline {
            return Err(Error::Other(
                "playit setup timed out; connect playit.gg again".into(),
            ));
        }
        match claim_setup(code).await {
            Ok(ClaimState::UserAccepted) => break,
            Ok(ClaimState::UserRejected) => {
                return Err(Error::Other(
                    "the playit agent was not approved in the browser".into(),
                ));
            }
            Ok(state) => progress(state.describe()),
            Err(error) => progress(&format!("{error}; retrying")),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    progress("Approved. Finishing setup…");
    for _ in 0..10 {
        if cancel.load(Ordering::SeqCst) {
            return Err(Error::Other("playit setup was cancelled".into()));
        }
        match claim_exchange(code).await {
            Ok(secret) => return Ok(secret),
            Err(error) if Instant::now() < deadline => {
                progress(&format!("{error}; retrying"));
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            Err(error) => return Err(error),
        }
    }
    Err(Error::Other(
        "playit did not return an agent key; connect playit.gg again".into(),
    ))
}

/// Tunnels and plan for the agent behind `secret`.
pub async fn fetch_status(secret: &str) -> Result<AgentStatus> {
    if !secret_looks_valid(secret) {
        return Err(Error::InvalidInput(
            "connect playit.gg before loading tunnels".into(),
        ));
    }
    let reply = post("/v1/agents/rundata", json!({}), Some(secret)).await?;
    agent_status_from_reply(reply)
}

/// Tunnel list for the account behind `secret`.
pub async fn fetch_tunnels(secret: &str) -> Result<Vec<Tunnel>> {
    Ok(fetch_status(secret).await?.tunnels)
}

/// Container name for the relay that belongs to this server.
pub fn agent_container_name(profile: &ServerProfile) -> String {
    format!("{}-playit", profile.container_name)
}

/// True when a server start should also bring the tunnel online: the user
/// opted in and a key is actually configured.
pub fn should_start(profile: &ServerProfile) -> bool {
    profile.playit_enabled && secret_looks_valid(&profile.playit_secret)
}

/// True when a server start action should bring the relay online. The game
/// container must actually be running, even if the map is still loading and
/// A2S is not answering yet.
pub fn should_start_for_container(profile: &ServerProfile, container_running: bool) -> bool {
    container_running && should_start(profile)
}

/// Container spec for the playit agent.
///
/// The agent shares the game container's network namespace, so the default
/// playit tunnel origin (`localhost:<game port>`) works without editing the
/// tunnel. The key is passed as an environment variable, never as a CLI
/// argument, so it does not appear in `docker ps` command lines.
pub fn agent_create_body(profile: &ServerProfile, secret: &str) -> ContainerCreateBody {
    let mut labels = HashMap::new();
    labels.insert(LABEL_PLAYIT.to_string(), "true".to_string());
    labels.insert(LABEL_PROFILE.to_string(), profile.id.clone());
    labels.insert(
        "serverbox.name".to_string(),
        format!("{} internet tunnel", profile.hostname),
    );
    ContainerCreateBody {
        image: Some(AGENT_IMAGE.to_string()),
        env: Some(vec![
            format!("SECRET_KEY={}", secret.trim()),
            "PLAYIT_LOG=info".to_string(),
        ]),
        host_config: Some(HostConfig {
            network_mode: Some(format!("container:{}", profile.container_name)),
            ..HostConfig::default()
        }),
        labels: Some(labels),
        ..ContainerCreateBody::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_code_and_url_use_the_ten_hex_format() {
        let code = claim_code_from_bytes([0x00, 0x0a, 0xff, 0x10, 0x9c]);
        assert_eq!(code, "000aff109c");
        assert_eq!(code.len(), 10);

        assert_eq!(
            claim_url(&code).unwrap(),
            "https://playit.gg/claim/000aff109c"
        );
        // A pasted URL or a short code must never become a claim link.
        assert!(claim_url("https://evil.example").is_err());
        assert!(claim_url("123").is_err());
        assert!(claim_url("zzzzzzzzzz").is_err());
        assert_eq!(
            claim_url("ABCDEF1234").unwrap(),
            "https://playit.gg/claim/ABCDEF1234"
        );
    }

    #[test]
    fn claim_setup_states_are_mapped_and_unknown_ones_rejected() {
        assert_eq!(
            claim_state_from_reply(ApiReply::Success(json!("WaitingForUserVisit"))).unwrap(),
            ClaimState::WaitingForUserVisit
        );
        assert_eq!(
            claim_state_from_reply(ApiReply::Success(json!("UserAccepted"))).unwrap(),
            ClaimState::UserAccepted
        );
        assert_eq!(
            claim_state_from_reply(ApiReply::Success(json!("UserRejected"))).unwrap(),
            ClaimState::UserRejected
        );
        assert!(
            claim_state_from_reply(ApiReply::Success(json!("SomethingElse"))).is_err(),
            "an unknown state must stop the loop instead of spinning forever"
        );
        let expired = claim_state_from_reply(ApiReply::Fail(json!("CodeExpired")))
            .unwrap_err()
            .to_string();
        assert!(expired.contains("expired"), "got: {expired}");
    }

    #[test]
    fn reply_envelope_handles_success_fail_and_error() {
        assert_eq!(
            parse_reply(r#"{"status":"success","data":"x"}"#).unwrap(),
            ApiReply::Success(json!("x"))
        );
        assert_eq!(
            parse_reply(r#"{"status":"fail","data":"CodeNotFound"}"#).unwrap(),
            ApiReply::Fail(json!("CodeNotFound"))
        );
        assert_eq!(
            parse_reply(r#"{"status":"error","data":{"message":"boom"}}"#).unwrap(),
            ApiReply::Error("boom".into())
        );
        assert!(parse_reply("not json").is_err());
        assert!(parse_reply(r#"{"status":"weird"}"#).is_err());
    }

    #[test]
    fn agent_key_must_be_hex_not_a_password() {
        assert!(secret_looks_valid("0123456789abcdef"));
        assert!(secret_looks_valid(" 0123456789ABCDEF "));
        assert!(
            !secret_looks_valid("my-playit-password"),
            "a password pasted by mistake must not reach the agent"
        );
        assert!(
            !secret_looks_valid("abc"),
            "a short key is not an agent key"
        );
        assert!(
            !secret_looks_valid("0123456789abcde"),
            "an odd-length hex string is not a key"
        );
        assert!(
            !secret_looks_valid("0123456789abcdef0"),
            "an odd-length hex string is not a key even when it is long"
        );
        assert!(!secret_looks_valid(""));
    }

    #[test]
    fn exchange_reply_returns_only_a_valid_secret() {
        assert_eq!(
            secret_from_reply(ApiReply::Success(json!({
                "secret_key": "0123456789abcdef"
            })))
            .unwrap(),
            "0123456789abcdef"
        );
        assert!(
            secret_from_reply(ApiReply::Success(json!({ "secret_key": "not-hex" }))).is_err(),
            "an invalid key must not be saved"
        );
        let pending = secret_from_reply(ApiReply::Fail(json!("NotAccepted")))
            .unwrap_err()
            .to_string();
        assert!(pending.contains("not approved"), "got: {pending}");
    }

    #[test]
    fn reads_tunnel_addresses_and_prefers_udp() {
        let body = r#"{
            "status": "success",
            "data": {
                "tunnels": [
                    {"name": "web", "display_address": "web.example:80", "port_type": "tcp", "disabled_reason": null,
                     "agent_config": {"fields": [{"name": "local_ip", "value": "127.0.0.1"}, {"name": "local_port", "value": "80"}]}},
                    {"name": "l4d2", "display_address": "l4d2.example:27016", "port_type": "udp", "disabled_reason": null,
                     "agent_config": {"fields": [{"name": "local_ip", "value": "127.0.0.1"}, {"name": "local_port", "value": "27016"}]}},
                    {"name": "off", "display_address": "off.example:1", "port_type": "udp", "disabled_reason": "ByUser"}
                ]
            }
        }"#;
        let tunnels = tunnels_from_reply(parse_reply(body).unwrap()).unwrap();
        assert_eq!(tunnels.len(), 3);
        assert!(!tunnels[0].disabled, "a null reason means enabled");
        assert!(
            tunnels[2].disabled,
            "a disabled_reason must hide the tunnel from the address picker"
        );
        assert_eq!(tunnels[1].local_ip.as_deref(), Some("127.0.0.1"));
        assert_eq!(tunnels[1].local_port, Some(27016));
        let preferred = preferred_tunnel(&tunnels).expect("a UDP tunnel");
        assert_eq!(
            preferred.address, "l4d2.example:27016",
            "friends must get the UDP address, not the TCP one"
        );
        // A disabled UDP tunnel must be skipped.
        let mut disabled = tunnels.clone();
        disabled[1].disabled = true;
        assert_eq!(
            preferred_tunnel(&disabled).unwrap().address,
            "web.example:80"
        );
        // An empty list is not an error.
        assert!(preferred_tunnel(&[]).is_none());
    }

    #[test]
    fn public_address_prefers_the_ipv4_literal_and_keeps_the_port() {
        assert_eq!(
            split_host_port("example.com:27016"),
            Some(("example.com", 27016))
        );
        assert_eq!(split_host_port("[::1]:27016"), Some(("::1", 27016)));
        assert_eq!(split_host_port("example.com"), None);
        assert_eq!(split_host_port(":27016"), None);

        assert_eq!(
            ipv4_address("147.185.221.220:11353").as_deref(),
            Some("147.185.221.220:11353"),
            "a copied address must keep the tunnel port"
        );
        assert_eq!(
            ipv4_address("192.168.1.90:27016").as_deref(),
            Some("192.168.1.90:27016")
        );
        assert_eq!(ipv4_address("not an address"), None);
    }

    #[test]
    fn agent_status_reports_the_plan() {
        let body =
            r#"{"status":"success","data":{"tunnels":[],"permissions":{"has_premium":true}}}"#;
        let status = agent_status_from_reply(parse_reply(body).unwrap()).unwrap();
        assert!(status.has_premium);
        assert!(status.tunnels.is_empty());

        let body = r#"{"status":"success","data":{"tunnels":[]}}"#;
        assert!(
            !agent_status_from_reply(parse_reply(body).unwrap())
                .unwrap()
                .has_premium,
            "a missing permissions block means the free plan"
        );
    }

    #[test]
    fn tunnel_origin_must_match_the_server_port_and_loopback() {
        let tunnel = Tunnel {
            name: "L4D2".into(),
            address: "x.ply.gg:1".into(),
            port_type: "udp".into(),
            disabled: false,
            local_ip: Some("127.0.0.1".into()),
            local_port: Some(27016),
        };
        assert_eq!(tunnel_target_problem(&tunnel, 27016), None);

        let wrong_port = Tunnel {
            local_port: Some(27015),
            ..tunnel.clone()
        };
        let problem = tunnel_target_problem(&wrong_port, 27016).unwrap();
        assert!(
            problem.contains("27015") && problem.contains("27016"),
            "the warning must name both ports, got: {problem}"
        );

        let wrong_ip = Tunnel {
            local_ip: Some("host.docker.internal".into()),
            ..tunnel.clone()
        };
        let problem = tunnel_target_problem(&wrong_ip, 27016).unwrap();
        assert!(
            problem.contains("localhost"),
            "the warning must tell the user to use loopback, got: {problem}"
        );

        let unknown = Tunnel {
            local_ip: None,
            local_port: None,
            ..tunnel
        };
        assert_eq!(
            tunnel_target_problem(&unknown, 27016),
            None,
            "an older API without origin fields must not block a working tunnel"
        );
    }

    #[test]
    fn invalid_tunnel_reply_is_reported() {
        let error = tunnels_from_reply(ApiReply::Fail(json!("InvalidSecret")))
            .unwrap_err()
            .to_string();
        assert!(error.contains("rejected the agent key"), "got: {error}");
        let error = tunnels_from_reply(ApiReply::Success(json!({})))
            .unwrap_err()
            .to_string();
        assert!(error.contains("tunnel list"), "got: {error}");
    }

    #[test]
    fn playit_machine_errors_become_actionable_text() {
        assert!(
            friendly_api_error("InvalidAgentKey").contains("rejected this agent key"),
            "an invalid key must tell the user to reconnect, not print a raw API code"
        );
        assert!(friendly_api_error("CodeExpired").contains("expired"));
        assert_eq!(friendly_api_error("SomethingNew"), "playit: SomethingNew");
        let error = tunnels_from_reply(ApiReply::Error("InvalidAgentKey".into()))
            .unwrap_err()
            .to_string();
        assert!(error.contains("connect playit.gg again"), "got: {error}");
    }

    #[test]
    fn agent_shares_the_server_network_and_keeps_the_key_out_of_args() {
        let profile = ServerProfile {
            id: "default".to_string(),
            container_name: "l4d2-serverbox".to_string(),
            hostname: "My server".to_string(),
            ..ServerProfile::default()
        };
        let secret = "0123456789abcdef";
        let body = agent_create_body(&profile, secret);
        assert_eq!(body.image.as_deref(), Some(AGENT_IMAGE));
        assert!(
            AGENT_IMAGE.ends_with(":2.1.0") && !AGENT_IMAGE.ends_with(":latest"),
            "a floating agent tag could change the tunnel protocol without an app update"
        );
        assert_eq!(
            body.host_config.as_ref().unwrap().network_mode.as_deref(),
            Some("container:l4d2-serverbox"),
            "the agent must share the server loopback so localhost:27016 works"
        );
        let env = body.env.unwrap();
        assert!(
            env.contains(&format!("SECRET_KEY={secret}")),
            "the key must be passed to the agent"
        );
        assert!(
            body.cmd.is_none(),
            "the key must not be repeated on the command line"
        );
        let labels = body.labels.unwrap();
        assert_eq!(labels.get(LABEL_PLAYIT).map(String::as_str), Some("true"));
        assert_eq!(
            labels.get(LABEL_PROFILE).map(String::as_str),
            Some("default")
        );
        assert_eq!(agent_container_name(&profile), "l4d2-serverbox-playit");
    }

    #[test]
    fn agent_name_stays_profile_specific() {
        let first = ServerProfile {
            container_name: "l4d2-serverbox".to_string(),
            ..ServerProfile::default()
        };
        let second = ServerProfile {
            id: "server2".to_string(),
            container_name: "l4d2-serverbox-server2".to_string(),
            ..ServerProfile::default()
        };
        assert_ne!(
            agent_container_name(&first),
            agent_container_name(&second),
            "two servers must not fight over one relay container"
        );
    }

    #[test]
    fn a_server_starts_the_tunnel_only_when_enabled_and_configured() {
        let configured = ServerProfile {
            playit_enabled: true,
            playit_secret: "0123456789abcdef".to_string(),
            ..ServerProfile::default()
        };
        assert!(should_start(&configured));
        assert!(
            should_start_for_container(&configured, true),
            "a running game container must bring the enabled relay online"
        );
        assert!(
            !should_start_for_container(&configured, false),
            "a stopped game container has no network namespace to share"
        );

        let disabled = ServerProfile {
            playit_enabled: false,
            ..configured.clone()
        };
        assert!(
            !should_start(&disabled),
            "a user who only saved a key must not publish without opting in"
        );

        let missing_key = ServerProfile {
            playit_secret: String::new(),
            ..configured
        };
        assert!(
            !should_start(&missing_key),
            "without a key there is nothing to start"
        );
    }
}
