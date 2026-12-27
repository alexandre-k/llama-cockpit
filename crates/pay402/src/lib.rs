//! Multi-protocol HTTP 402 ("Payment Required") client & Ratatui TUI.

pub mod client;
#[cfg(feature = "tui")]
pub mod tui;
pub mod wallets;

#[cfg(test)]
mod tests;

use clap::Args;

/// CLI arguments for `llm pay402` (or `llm 402`).
#[derive(Debug, Clone, Args)]
pub struct Pay402Args {
    /// Initial target URL to inspect or request.
    #[arg(long, default_value = "https://news.packetwraith.site/mcp")]
    pub url: String,
    /// Allow plain http:// URLs (for localhost / local testing only).
    #[arg(long = "allow-insecure-http")]
    pub allow_insecure_http: bool,
    /// Shell command to pay a BOLT11 invoice (receives invoice as $1 or {invoice}; falls back to LLM_PAY_COMMAND).
    #[arg(long = "lightning-cmd")]
    pub lightning_cmd: Option<String>,
    /// Phoenixd base URL (e.g. http://127.0.0.1:9740; falls back to PHOENIXD_URL).
    #[arg(long = "phoenixd-url")]
    pub phoenixd_url: Option<String>,
    /// Phoenixd HTTP Basic password (falls back to PHOENIXD_PASSWORD).
    #[arg(long = "phoenixd-password")]
    pub phoenixd_password: Option<String>,
    /// Enable mock Lightning/Cashu wallets for local testing without real funds.
    #[arg(long = "mock-wallets")]
    pub mock_wallets: bool,
    /// Maximum satoshis allowed per single request.
    #[arg(long = "max-sat", default_value_t = 1000)]
    pub max_sat: u64,
    /// Maximum session budget in satoshis.
    #[arg(long = "session-max-sat", default_value_t = 10_000)]
    pub session_max_sat: u64,
    /// Maximum USD micros allowed per single request (1 USD = 1_000_000 micros).
    #[arg(long = "max-usd-micros", default_value_t = 1_000_000)]
    pub max_usd_micros: u64,
    /// Optional Bearer token for authz-first testing (falls back to PAY402_BEARER_TOKEN).
    #[arg(long = "bearer")]
    pub bearer_token: Option<String>,
}

/// Runs the interactive HTTP 402 TUI.
#[cfg(feature = "tui")]
pub async fn run_tui(args: Pay402Args) -> anyhow::Result<()> {
    tui::run_async(args).await
}
