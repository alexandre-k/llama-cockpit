//! Hugging Face OAuth 2.0 Device Code & PKCE login and token resolution
//! (delegates core OAuth/token logic to the `hf-oauth` crate).

use crate::config::{AppConfig, say};
use anyhow::{Result, anyhow};
use std::path::PathBuf;

pub use hf_oauth::{
    HfDeviceCode, StoredHfClient, StoredHfToken, discover_oidc, hf_base, hf_client_id,
    is_headless_or_ssh, is_hf_auth_host, start_device_flow,
};

pub fn token_path(cfg: &AppConfig) -> PathBuf {
    hf_oauth::token_path(&cfg.llm_home)
}

#[allow(dead_code)]
pub fn client_path(cfg: &AppConfig) -> PathBuf {
    hf_oauth::client_path(&cfg.llm_home)
}

pub fn logout(cfg: &AppConfig) -> Result<bool> {
    hf_oauth::logout(&cfg.llm_home)
}

pub async fn poll_device_token(
    cfg: &AppConfig,
    base: &str,
    client_id: &str,
    dc: &HfDeviceCode,
) -> std::result::Result<StoredHfToken, String> {
    hf_oauth::poll_device_token(&cfg.llm_home, base, client_id, dc).await
}

pub async fn prepare_pkce_login(
    cfg: &AppConfig,
    base: &str,
) -> std::result::Result<
    (
        tokio::net::TcpListener,
        StoredHfClient,
        String,
        String,
        String,
    ),
    String,
> {
    hf_oauth::prepare_pkce_login(&cfg.llm_home, base).await
}

pub async fn finish_pkce_login(
    cfg: &AppConfig,
    listener: tokio::net::TcpListener,
    client: &StoredHfClient,
    expected_state: &str,
    verifier: &str,
) -> std::result::Result<StoredHfToken, String> {
    hf_oauth::finish_pkce_login(&cfg.llm_home, listener, client, expected_state, verifier).await
}

pub async fn resolve_token(cfg: &AppConfig) -> Option<String> {
    hf_oauth::resolve_token(&cfg.llm_home).await
}

pub fn connection_status(cfg: &AppConfig) -> String {
    hf_oauth::connection_status(&cfg.llm_home)
}

pub async fn save_manual_token(cfg: &AppConfig, token: &str) -> Result<StoredHfToken> {
    hf_oauth::save_manual_token(&cfg.llm_home, token).await
}

pub async fn cmd_login(cfg: &AppConfig, token_opt: Option<&str>) -> Result<()> {
    if let Some(tok) = token_opt {
        let stored = save_manual_token(cfg, tok).await?;
        let who = stored.username.as_deref().unwrap_or("Hugging Face");
        say(&format!(
            "Saved Hugging Face token for {who} ({})",
            token_path(cfg).display()
        ));
        return Ok(());
    }
    let base = hf_base();
    if let Some(client_id) = hf_client_id() {
        if is_headless_or_ssh() {
            let dc = start_device_flow(&base, &client_id)
                .await
                .map_err(|e| anyhow!(e))?;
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
        let reg =
            hf_oauth::register_dynamic_client(&cfg.llm_home, &base, "http://127.0.0.1/callback")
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
        anyhow::bail!(
            "Headless/SSH session without Device Flow support on registered client. \
             Set LLM_HF_CLIENT_ID for Device Flow or run `llm hf login --token <hf_...>`."
        );
    }

    let (listener, client, auth_url, state, verifier) = prepare_pkce_login(cfg, &base)
        .await
        .map_err(|e| anyhow!(e))?;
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
