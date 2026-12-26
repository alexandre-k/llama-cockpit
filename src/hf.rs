//! Hugging Face OAuth 2.0 Device Code flow (public app, no client secret) and
//! zero-friction token resolution for model downloads.
//!
//! Token fallback order:
//! 1. `$LLM_HOME/hf-token.json` (`0600`, auto-refreshed via `refresh_token`)
//! 2. `HF_TOKEN` environment variable
//! 3. `$HF_HOME/token` or `~/.cache/huggingface/token`
//! 4. Unauthenticated

use crate::config::{say, AppConfig};
use crate::identity;
use anyhow::{anyhow, bail, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64_URL;
use base64::Engine;
use rand::RngCore;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const DEFAULT_HF_BASE: &str = "https://huggingface.co";
const EARLY_REFRESH_SECS: i64 = 120;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredHfToken {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HfDeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub interval: u64,
    pub expires_in: u64,
}

pub fn token_path(cfg: &AppConfig) -> PathBuf {
    cfg.llm_home.join("hf-token.json")
}

pub fn client_path(cfg: &AppConfig) -> PathBuf {
    cfg.llm_home.join("hf-client.json")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredHfClient {
    pub client_id: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub userinfo_endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_authorization_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
}

#[derive(Debug, Clone)]
pub struct OidcEndpoints {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub userinfo_endpoint: String,
    pub registration_endpoint: String,
    pub device_authorization_endpoint: Option<String>,
}

pub fn is_headless_or_ssh() -> bool {
    std::env::var("SSH_CONNECTION").is_ok()
        || std::env::var("SSH_TTY").is_ok()
        || (std::env::var("DISPLAY").is_err() && std::env::var("WAYLAND_DISPLAY").is_err())
}

pub fn load_stored_client(cfg: &AppConfig) -> Option<StoredHfClient> {
    let raw = fs::read_to_string(client_path(cfg)).ok()?;
    serde_json::from_str::<StoredHfClient>(&raw).ok()
}

pub fn save_stored_client(cfg: &AppConfig, client: &StoredHfClient) -> Result<()> {
    let json = serde_json::to_string_pretty(client)?;
    identity::write_private(&client_path(cfg), &json)
}

pub async fn discover_oidc(base: &str) -> OidcEndpoints {
    let fallback = OidcEndpoints {
        authorization_endpoint: format!("{base}/oauth/authorize"),
        token_endpoint: format!("{base}/oauth/token"),
        userinfo_endpoint: format!("{base}/oauth/userinfo"),
        registration_endpoint: format!("{base}/oauth/register"),
        device_authorization_endpoint: Some(format!("{base}/oauth/device")),
    };
    let Ok(resp) = hf_http()
        .get(format!("{base}/.well-known/openid-configuration"))
        .header("accept", "application/json")
        .send()
        .await
    else {
        return fallback;
    };
    if !resp.status().is_success() {
        return fallback;
    }
    let Ok(v) = resp.json::<Value>().await else {
        return fallback;
    };
    OidcEndpoints {
        authorization_endpoint: v["authorization_endpoint"]
            .as_str()
            .unwrap_or(&fallback.authorization_endpoint)
            .to_string(),
        token_endpoint: v["token_endpoint"]
            .as_str()
            .unwrap_or(&fallback.token_endpoint)
            .to_string(),
        userinfo_endpoint: v["userinfo_endpoint"]
            .as_str()
            .unwrap_or(&fallback.userinfo_endpoint)
            .to_string(),
        registration_endpoint: v["registration_endpoint"]
            .as_str()
            .unwrap_or(&fallback.registration_endpoint)
            .to_string(),
        device_authorization_endpoint: v["device_authorization_endpoint"]
            .as_str()
            .map(String::from)
            .or(fallback.device_authorization_endpoint),
    }
}

/// Register a public OAuth client via RFC 7591 and cache it in `$LLM_HOME/hf-client.json` (`0600`).
pub async fn register_dynamic_client(
    cfg: &AppConfig,
    base: &str,
    redirect_uri: &str,
) -> Result<StoredHfClient, String> {
    let oidc = discover_oidc(base).await;
    let body = json!({
        "client_name": "llama-cockpit",
        "token_endpoint_auth_method": "none",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "scope": "openid profile read-repos gated-repos",
    });
    let resp = hf_http()
        .post(&oidc.registration_endpoint)
        .header("accept", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Hugging Face dynamic client registration failed: {e}"))?;
    let status = resp.status();
    let v: Value = resp
        .json()
        .await
        .map_err(|_| format!("Hugging Face registration returned HTTP {status}"))?;
    let client_id = v["client_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            let err = v["error_description"]
                .as_str()
                .or_else(|| v["error"].as_str())
                .unwrap_or("missing client_id");
            format!("Hugging Face registration error: {err}")
        })?
        .to_string();
    let stored = StoredHfClient {
        client_id,
        authorization_endpoint: oidc.authorization_endpoint,
        token_endpoint: oidc.token_endpoint,
        userinfo_endpoint: oidc.userinfo_endpoint,
        device_authorization_endpoint: oidc.device_authorization_endpoint,
        redirect_uri: Some(redirect_uri.to_string()),
    };
    save_stored_client(cfg, &stored).map_err(|e| format!("Failed to save hf-client.json: {e}"))?;
    Ok(stored)
}

fn generate_pkce() -> (String, String, String) {
    let mut verifier_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut verifier_bytes);
    let verifier = B64_URL.encode(verifier_bytes);
    let challenge = B64_URL.encode(Sha256::digest(verifier.as_bytes()));
    let mut state_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut state_bytes);
    let state = B64_URL.encode(state_bytes);
    (verifier, challenge, state)
}

/// Bind an ephemeral loopback listener, ensure a public client is registered, and return
/// `(listener, client, auth_url, state, code_verifier)`.
pub async fn prepare_pkce_login(
    cfg: &AppConfig,
    base: &str,
) -> Result<(TcpListener, StoredHfClient, String, String, String), String> {
    let cached = load_stored_client(cfg);
    let cached_port = cached
        .as_ref()
        .and_then(|c| c.redirect_uri.as_deref())
        .and_then(|u| Url::parse(u).ok())
        .and_then(|u| u.port());

    let listener = match cached_port {
        Some(p) => match TcpListener::bind(("127.0.0.1", p)).await {
            Ok(l) => l,
            Err(_) => TcpListener::bind("127.0.0.1:0")
                .await
                .map_err(|e| format!("Failed to bind loopback callback listener: {e}"))?,
        },
        None => TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("Failed to bind loopback callback listener: {e}"))?,
    };
    let port = listener
        .local_addr()
        .map_err(|e| format!("Failed to read callback port: {e}"))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    let client = if let Some(cid) = hf_client_id() {
        let oidc = discover_oidc(base).await;
        StoredHfClient {
            client_id: cid,
            authorization_endpoint: oidc.authorization_endpoint,
            token_endpoint: oidc.token_endpoint,
            userinfo_endpoint: oidc.userinfo_endpoint,
            device_authorization_endpoint: oidc.device_authorization_endpoint,
            redirect_uri: Some(redirect_uri.clone()),
        }
    } else if let Some(c) = cached.filter(|c| c.redirect_uri.as_deref() == Some(redirect_uri.as_str())) {
        c
    } else {
        register_dynamic_client(cfg, base, &redirect_uri).await?
    };

    let (verifier, challenge, state) = generate_pkce();
    let mut auth_url = Url::parse(&client.authorization_endpoint).map_err(|e| e.to_string())?;
    auth_url
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &client.client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", "openid profile read-repos gated-repos")
        .append_pair("state", &state)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");

    Ok((listener, client, auth_url.to_string(), state, verifier))
}

/// Wait for the loopback OAuth callback, verify `state`, and exchange `code` + PKCE `verifier` for tokens.
pub async fn finish_pkce_login(
    cfg: &AppConfig,
    listener: TcpListener,
    client: &StoredHfClient,
    expected_state: &str,
    verifier: &str,
) -> Result<StoredHfToken, String> {
    let redirect_uri = client
        .redirect_uri
        .as_deref()
        .ok_or("Missing redirect_uri for PKCE exchange")?;
    let (mut sock, _) = tokio::time::timeout(Duration::from_secs(300), listener.accept())
        .await
        .map_err(|_| "Timed out waiting for browser OAuth callback.".to_string())?
        .map_err(|e| format!("Callback accept error: {e}"))?;

    let mut buf = [0u8; 4096];
    let n = sock.read(&mut buf).await.unwrap_or(0);
    let req = String::from_utf8_lossy(&buf[..n]);
    let target = req
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/");
    let parsed = Url::parse(&format!("http://127.0.0.1{target}")).map_err(|e| e.to_string())?;

    let mut code_opt = None;
    let mut state_opt = None;
    let mut err_opt = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "code" => code_opt = Some(v.into_owned()),
            "state" => state_opt = Some(v.into_owned()),
            "error" | "error_description" => err_opt = Some(v.into_owned()),
            _ => {}
        }
    }

    if let Some(err) = err_opt {
        let html = "<html><body><h3>Authentication cancelled or failed.</h3><p>You can close this tab.</p></body></html>";
        let resp = format!(
            "HTTP/1.1 400 Bad Request\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{html}",
            html.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
        return Err(format!("Hugging Face OAuth error: {err}"));
    }

    if state_opt.as_deref() != Some(expected_state) {
        let html = "<html><body><h3>Invalid OAuth state.</h3></body></html>";
        let resp = format!(
            "HTTP/1.1 400 Bad Request\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{html}",
            html.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
        return Err("OAuth state mismatch".into());
    }

    let code = code_opt.ok_or("Missing authorization code in callback")?;
    let html = "<html><body><h3>Connected to Hugging Face!</h3><p>You can close this tab and return to llama-cockpit.</p></body></html>";
    let resp = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{html}",
        html.len()
    );
    let _ = sock.write_all(resp.as_bytes()).await;

    let token_resp = hf_http()
        .post(&client.token_endpoint)
        .header("accept", "application/json")
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", redirect_uri),
            ("client_id", client.client_id.as_str()),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .map_err(|e| format!("Failed to exchange OAuth code: {e}"))?;
    let status = token_resp.status();
    let v: Value = token_resp
        .json()
        .await
        .map_err(|_| format!("Hugging Face token endpoint returned HTTP {status}"))?;
    if let Some(err) = v["error"].as_str() {
        let desc = v["error_description"].as_str().unwrap_or(err);
        return Err(format!("Hugging Face token exchange failed: {desc}"));
    }
    finalize_token_response_with_userinfo(cfg, &client.userinfo_endpoint, &v).await
}

pub fn hf_base() -> String {
    if cfg!(debug_assertions) {
        if let Ok(u) = std::env::var("LLM_TEST_HF") {
            let trimmed = u.trim().trim_end_matches('/').to_string();
            if !trimmed.is_empty() {
                return trimmed;
            }
        }
    }
    DEFAULT_HF_BASE.to_string()
}

pub fn hf_client_id() -> Option<String> {
    std::env::var("LLM_HF_CLIENT_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Returns `true` only for `huggingface.co`, `*.huggingface.co`, or `hf.co` (never `xethub.hf.co` or S3).
pub fn is_hf_auth_host(url: &Url) -> bool {
    let Some(host) = url.host_str().map(|h| h.to_ascii_lowercase()) else {
        return false;
    };
    if cfg!(debug_assertions) {
        if let Ok(test_base) = std::env::var("LLM_TEST_HF") {
            if let Ok(tu) = Url::parse(test_base.trim()) {
                if tu.host_str().map(|h| h.to_ascii_lowercase()) == Some(host.clone())
                    && tu.port_or_known_default() == url.port_or_known_default()
                {
                    return true;
                }
            }
        }
    }
    url.scheme() == "https"
        && (host == "huggingface.co" || host.ends_with(".huggingface.co") || host == "hf.co")
}

fn hf_http() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent("llama-cockpit/0.1")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default()
}

pub fn load_stored(cfg: &AppConfig) -> Option<StoredHfToken> {
    let raw = fs::read_to_string(token_path(cfg)).ok()?;
    serde_json::from_str::<StoredHfToken>(&raw).ok()
}

pub fn save_stored(cfg: &AppConfig, tok: &StoredHfToken) -> Result<()> {
    let json = serde_json::to_string_pretty(tok)?;
    identity::write_private(&token_path(cfg), &json)
}

pub fn logout(cfg: &AppConfig) -> Result<bool> {
    match fs::remove_file(token_path(cfg)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub async fn start_device_flow(base: &str, client_id: &str) -> Result<HfDeviceCode, String> {
    let resp = hf_http()
        .post(format!("{base}/oauth/device"))
        .header("accept", "application/json")
        .form(&[
            ("client_id", client_id),
            ("scope", "openid profile read-repos gated-repos"),
        ])
        .send()
        .await
        .map_err(|e| format!("Failed to reach Hugging Face OAuth: {e}"))?;
    let status = resp.status();
    let v: Value = resp
        .json()
        .await
        .map_err(|_| format!("Hugging Face returned HTTP {status} for device code"))?;
    let Some(device_code) = v["device_code"].as_str() else {
        let err = v["error_description"]
            .as_str()
            .or_else(|| v["error"].as_str())
            .unwrap_or("missing device_code");
        return Err(format!("Hugging Face device flow error: {err}"));
    };
    let user_code = v["user_code"]
        .as_str()
        .ok_or("Hugging Face response missing user_code")?
        .to_string();
    let verification_uri = v["verification_uri_complete"]
        .as_str()
        .or_else(|| v["verification_uri"].as_str())
        .unwrap_or("https://huggingface.co/oauth/device")
        .to_string();
    Ok(HfDeviceCode {
        device_code: device_code.to_string(),
        user_code,
        verification_uri,
        interval: v["interval"].as_u64().unwrap_or(5).max(1),
        expires_in: v["expires_in"].as_u64().unwrap_or(600),
    })
}

pub async fn poll_device_token(
    cfg: &AppConfig,
    base: &str,
    client_id: &str,
    dc: &HfDeviceCode,
) -> Result<StoredHfToken, String> {
    let mut wait = dc.interval;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(dc.expires_in);
    let client = hf_http();
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        let Ok(resp) = client
            .post(format!("{base}/oauth/token"))
            .header("accept", "application/json")
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", dc.device_code.as_str()),
                ("client_id", client_id),
            ])
            .send()
            .await
        else {
            continue;
        };
        let Ok(v) = resp.json::<Value>().await else {
            continue;
        };
        match v["error"].as_str() {
            None => {
                return finalize_token_response(cfg, base, &v).await;
            }
            Some("authorization_pending") => {}
            Some("slow_down") => {
                wait = v["interval"].as_u64().unwrap_or(wait + 5).max(wait + 5);
            }
            Some(err) => {
                let desc = v["error_description"].as_str().unwrap_or(err);
                return Err(format!("Hugging Face OAuth failed: {desc}"));
            }
        }
    }
    Err("Hugging Face device code expired before approval.".into())
}

async fn refresh_stored_token(
    cfg: &AppConfig,
    base: &str,
    client_id: &str,
    refresh_token: &str,
) -> Option<StoredHfToken> {
    let resp = hf_http()
        .post(format!("{base}/oauth/token"))
        .header("accept", "application/json")
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", client_id),
        ])
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let v: Value = resp.json().await.ok()?;
    finalize_token_response(cfg, base, &v).await.ok()
}

async fn finalize_token_response(
    cfg: &AppConfig,
    base: &str,
    v: &Value,
) -> Result<StoredHfToken, String> {
    finalize_token_response_with_userinfo(cfg, &format!("{base}/oauth/userinfo"), v).await
}

async fn finalize_token_response_with_userinfo(
    cfg: &AppConfig,
    userinfo_endpoint: &str,
    v: &Value,
) -> Result<StoredHfToken, String> {
    let access_token = v["access_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("Hugging Face token response missing access_token")?
        .to_string();
    let refresh_token = v["refresh_token"].as_str().map(String::from);
    let expires_at = v["expires_in"]
        .as_i64()
        .map(|s| chrono::Utc::now().timestamp() + s);
    let username = fetch_userinfo_url(userinfo_endpoint, &access_token).await;
    let stored = StoredHfToken {
        access_token,
        refresh_token,
        expires_at,
        username,
    };
    save_stored(cfg, &stored).map_err(|e| format!("Failed to save hf-token.json: {e}"))?;
    Ok(stored)
}

pub async fn fetch_userinfo(base: &str, access_token: &str) -> Option<String> {
    fetch_userinfo_url(&format!("{base}/oauth/userinfo"), access_token).await
}

async fn fetch_userinfo_url(userinfo_endpoint: &str, access_token: &str) -> Option<String> {
    let resp = hf_http()
        .get(userinfo_endpoint)
        .bearer_auth(access_token)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let v: Value = resp.json().await.ok()?;
    v["preferred_username"]
        .as_str()
        .or_else(|| v["name"].as_str())
        .or_else(|| v["sub"].as_str())
        .map(String::from)
}

/// Resolve an HF token using the fallback order:
/// 1. `$LLM_HOME/hf-token.json` (auto-refreshed if expired)
/// 2. `HF_TOKEN` env var
/// 3. `$HF_HOME/token` or `~/.cache/huggingface/token`
/// 4. `None`
pub async fn resolve_token(cfg: &AppConfig) -> Option<String> {
    if let Some(stored) = load_stored(cfg) {
        let now = chrono::Utc::now().timestamp();
        let valid = stored
            .expires_at
            .is_none_or(|exp| exp > now + EARLY_REFRESH_SECS);
        if valid {
            return Some(stored.access_token);
        }
        let effective_cid = hf_client_id().or_else(|| load_stored_client(cfg).map(|c| c.client_id));
        if let (Some(rt), Some(cid)) = (stored.refresh_token.as_deref(), effective_cid) {
            if let Some(refreshed) = refresh_stored_token(cfg, &hf_base(), &cid, rt).await {
                return Some(refreshed.access_token);
            }
        }
        // If refresh_token wasn't available or failed, fall through to env/cache.
    }

    if let Ok(tok) = std::env::var("HF_TOKEN") {
        let t = tok.trim().to_string();
        if !t.is_empty() {
            return Some(t);
        }
    }

    let cache_tok_path = std::env::var("HF_HOME")
        .ok()
        .map(|h| PathBuf::from(h).join("token"))
        .or_else(|| dirs::home_dir().map(|h| h.join(".cache/huggingface/token")));
    if let Some(p) = cache_tok_path {
        if let Ok(raw) = fs::read_to_string(p) {
            let t = raw.trim().to_string();
            if !t.is_empty() {
                return Some(t);
            }
        }
    }

    None
}

pub fn connection_status(cfg: &AppConfig) -> String {
    if let Some(stored) = load_stored(cfg) {
        if let Some(u) = stored.username {
            return format!("Connected as @{u}");
        }
        return "Connected (hf-token.json)".into();
    }
    if std::env::var("HF_TOKEN").ok().is_some_and(|s| !s.trim().is_empty()) {
        return "Connected (HF_TOKEN)".into();
    }
    let cache_tok_path = std::env::var("HF_HOME")
        .ok()
        .map(|h| PathBuf::from(h).join("token"))
        .or_else(|| dirs::home_dir().map(|h| h.join(".cache/huggingface/token")));
    if cache_tok_path.is_some_and(|p| p.exists()) {
        return "Connected (hf cache token)".into();
    }
    "Not connected".into()
}

pub async fn save_manual_token(cfg: &AppConfig, token: &str) -> Result<StoredHfToken> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        bail!("Token cannot be empty.");
    }
    let username = fetch_userinfo(&hf_base(), trimmed).await;
    let stored = StoredHfToken {
        access_token: trimmed.to_string(),
        refresh_token: None,
        expires_at: None,
        username,
    };
    save_stored(cfg, &stored)?;
    Ok(stored)
}

// ---------------------------------------------------------------------------
// CLI subcommands (`llm hf login|status|logout`)
// ---------------------------------------------------------------------------

pub async fn cmd_login(cfg: &AppConfig, token_opt: Option<&str>) -> Result<()> {
    if let Some(tok) = token_opt {
        let stored = save_manual_token(cfg, tok).await?;
        let who = stored.username.as_deref().unwrap_or("Hugging Face");
        say(&format!("Saved Hugging Face token for {who} ({})", token_path(cfg).display()));
        return Ok(());
    }
    let base = hf_base();
    if let Some(client_id) = hf_client_id() {
        if is_headless_or_ssh() {
            let dc = start_device_flow(&base, &client_id).await.map_err(|e| anyhow!(e))?;
            println!("Open {}", dc.verification_uri);
            println!("Enter code: {} (waiting for approval...)", dc.user_code);
            let stored = poll_device_token(cfg, &base, &client_id, &dc)
                .await
                .map_err(|e| anyhow!(e))?;
            let who = stored.username.as_deref().unwrap_or("Hugging Face");
            say(&format!("Connected to Hugging Face as {who}"));
            return Ok(());
        }
    } else if is_headless_or_ssh() {
        let oidc = discover_oidc(&base).await;
        let reg = register_dynamic_client(cfg, &base, "http://127.0.0.1/callback")
            .await
            .map_err(|e| anyhow!(e))?;
        if oidc.device_authorization_endpoint.is_some() {
            if let Ok(dc) = start_device_flow(&base, &reg.client_id).await {
                println!("Open {}", dc.verification_uri);
                println!("Enter code: {} (waiting for approval...)", dc.user_code);
                let stored = poll_device_token(cfg, &base, &reg.client_id, &dc)
                    .await
                    .map_err(|e| anyhow!(e))?;
                let who = stored.username.as_deref().unwrap_or("Hugging Face");
                say(&format!("Connected to Hugging Face as {who}"));
                return Ok(());
            }
        }
        bail!(
            "Headless/SSH session without Device Flow support on registered client. \
             Set LLM_HF_CLIENT_ID for Device Flow or run `llm hf login --token <hf_...>`."
        );
    }

    let (listener, client, auth_url, state, verifier) =
        prepare_pkce_login(cfg, &base).await.map_err(|e| anyhow!(e))?;
    println!("Open this URL in your browser to sign in to Hugging Face:\n  {auth_url}\n");
    let _ = std::process::Command::new("xdg-open")
        .arg(&auth_url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let stored = finish_pkce_login(cfg, listener, &client, &state, &verifier)
        .await
        .map_err(|e| anyhow!(e))?;
    let who = stored.username.as_deref().unwrap_or("Hugging Face");
    say(&format!("Connected to Hugging Face as {who}"));
    Ok(())
}

pub fn cmd_status(cfg: &AppConfig) -> Result<()> {
    println!("Hugging Face: {}", connection_status(cfg));
    if token_path(cfg).exists() {
        println!("Token file:   {} (0600)", token_path(cfg).display());
    }
    Ok(())
}

pub fn cmd_logout(cfg: &AppConfig) -> Result<()> {
    if logout(cfg)? {
        say("Removed Hugging Face token from ~/llm/hf-token.json.");
    } else {
        println!("No stored Hugging Face token found.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_hf_auth_host_strips_cdn_and_third_party() {
        assert!(is_hf_auth_host(&Url::parse("https://huggingface.co/model.gguf").unwrap()));
        assert!(is_hf_auth_host(&Url::parse("https://cdn-lfs.huggingface.co/file").unwrap()));
        assert!(is_hf_auth_host(&Url::parse("https://hf.co/model").unwrap()));
        assert!(!is_hf_auth_host(&Url::parse("https://xethub.hf.co/blob").unwrap()));
        assert!(!is_hf_auth_host(&Url::parse("https://s3.amazonaws.com/bucket/file").unwrap()));
        assert!(!is_hf_auth_host(&Url::parse("http://huggingface.co/insecure").unwrap()));
    }

    #[tokio::test]
    async fn test_hf_device_flow_polling_persistence_and_refresh() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let poll_count = Arc::new(AtomicUsize::new(0));
        let poll_c = poll_count.clone();

        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let first = req.lines().next().unwrap_or("");
                let (status, body) = if first.starts_with("POST /oauth/device ") {
                    (
                        "200 OK",
                        r#"{"device_code":"dev123","user_code":"ABCD-1234","verification_uri":"https://huggingface.co/oauth/device","interval":1,"expires_in":60}"#.to_string(),
                    )
                } else if first.starts_with("POST /oauth/token ") {
                    if req.contains("grant_type=refresh_token") {
                        (
                            "200 OK",
                            r#"{"access_token":"hf_refreshed_tok","refresh_token":"rt_2","expires_in":3600}"#.to_string(),
                        )
                    } else {
                        let k = poll_c.fetch_add(1, Ordering::SeqCst);
                        match k {
                            0 => ("400 Bad Request", r#"{"error":"authorization_pending"}"#.to_string()),
                            1 => ("400 Bad Request", r#"{"error":"slow_down","interval":1}"#.to_string()),
                            _ => (
                                "200 OK",
                                r#"{"access_token":"hf_initial_tok","refresh_token":"rt_1","expires_in":3600}"#.to_string(),
                            ),
                        }
                    }
                } else if first.starts_with("GET /oauth/userinfo ") {
                    ("200 OK", r#"{"preferred_username":"alice_hf"}"#.to_string())
                } else {
                    ("404 Not Found", "{}".to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let tmp = std::env::temp_dir().join(format!("llm-test-hf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let mut cfg = AppConfig::load().unwrap();
        cfg.llm_home = tmp.clone();

        let dc = start_device_flow(&base, "pub-client-1").await.unwrap();
        assert_eq!(dc.user_code, "ABCD-1234");

        let stored = poll_device_token(&cfg, &base, "pub-client-1", &dc).await.unwrap();
        assert_eq!(stored.access_token, "hf_initial_tok");
        assert_eq!(stored.username.as_deref(), Some("alice_hf"));
        assert_eq!(connection_status(&cfg), "Connected as @alice_hf");

        let mode = std::fs::metadata(token_path(&cfg)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "hf-token.json must be 0600");

        let refreshed = refresh_stored_token(&cfg, &base, "pub-client-1", "rt_1")
            .await
            .unwrap();
        assert_eq!(refreshed.access_token, "hf_refreshed_tok");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn test_hf_rfc7591_dynamic_registration_and_pkce_flow() {
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let base_c = base.clone();

        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let first = req.lines().next().unwrap_or("");
                let (status, body) = if first.starts_with("GET /.well-known/openid-configuration ") {
                    (
                        "200 OK",
                        json!({
                            "authorization_endpoint": format!("{base_c}/oauth/authorize"),
                            "token_endpoint": format!("{base_c}/oauth/token"),
                            "userinfo_endpoint": format!("{base_c}/oauth/userinfo"),
                            "registration_endpoint": format!("{base_c}/oauth/register"),
                        })
                        .to_string(),
                    )
                } else if first.starts_with("POST /oauth/register ") {
                    assert!(req.contains("llama-cockpit"));
                    assert!(req.contains(r#""token_endpoint_auth_method":"none""#));
                    ("201 Created", r#"{"client_id":"dyn_client_7591"}"#.to_string())
                } else if first.starts_with("POST /oauth/token ") {
                    assert!(req.contains("grant_type=authorization_code"));
                    assert!(req.contains("client_id=dyn_client_7591"));
                    assert!(req.contains("code_verifier="));
                    (
                        "200 OK",
                        r#"{"access_token":"hf_pkce_tok","refresh_token":"rt_pkce","expires_in":3600}"#.to_string(),
                    )
                } else if first.starts_with("GET /oauth/userinfo ") {
                    ("200 OK", r#"{"preferred_username":"bob_pkce"}"#.to_string())
                } else {
                    ("404 Not Found", "{}".to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let tmp = std::env::temp_dir().join(format!("llm-test-pkce-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let mut cfg = AppConfig::load().unwrap();
        cfg.llm_home = tmp.clone();

        let (listener, client, auth_url, state, verifier) =
            prepare_pkce_login(&cfg, &base).await.unwrap();
        assert_eq!(client.client_id, "dyn_client_7591");
        assert!(auth_url.contains("code_challenge_method=S256"));
        let client_mode = std::fs::metadata(client_path(&cfg)).unwrap().permissions().mode() & 0o777;
        assert_eq!(client_mode, 0o600);

        // Simulate browser redirect to the loopback callback
        let redirect_uri = client.redirect_uri.clone().unwrap();
        let state_c = state.clone();
        tokio::spawn(async move {
            let cb = format!("{redirect_uri}?code=auth_code_99&state={state_c}");
            let _ = reqwest::get(&cb).await;
        });

        let stored = finish_pkce_login(&cfg, listener, &client, &state, &verifier)
            .await
            .unwrap();
        assert_eq!(stored.access_token, "hf_pkce_tok");
        assert_eq!(stored.username.as_deref(), Some("bob_pkce"));
        assert_eq!(connection_status(&cfg), "Connected as @bob_pkce");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
