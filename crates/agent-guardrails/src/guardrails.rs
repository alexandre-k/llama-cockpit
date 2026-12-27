//! Spend guardrails, daily spend persistence (`agent-spend.json`), and
//! redacted JSONL audit logging (`agent-payments.jsonl`) for autonomous agent payments.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const DEFAULT_MAX_SATS_PER_REQUEST: u64 = 5;
pub const DEFAULT_MAX_SATS_PER_SESSION: u64 = 100;
pub const DEFAULT_MAX_SATS_PER_DAY: u64 = 500;

/// Autonomous payment configuration and spend guardrails.
#[derive(Debug, Clone)]
pub struct Guardrails {
    pub auto_pay_402: bool,
    pub auto_tip: bool,
    pub max_sats_per_request: u64,
    pub max_sats_per_session: u64,
    pub max_sats_per_day: u64,
    pub allowed_mints: Vec<String>,
    pub allowed_hosts: Vec<String>,
}

impl Default for Guardrails {
    fn default() -> Self {
        Self {
            auto_pay_402: false,
            auto_tip: true,
            max_sats_per_request: DEFAULT_MAX_SATS_PER_REQUEST,
            max_sats_per_session: DEFAULT_MAX_SATS_PER_SESSION,
            max_sats_per_day: DEFAULT_MAX_SATS_PER_DAY,
            allowed_mints: vec![crate::wallet::DEFAULT_CASHU_MINT.to_string()],
            allowed_hosts: Vec::new(),
        }
    }
}

impl Guardrails {
    /// Load guardrails from environment variables, defaulting `allowed_hosts` to `site`'s host when unset.
    #[allow(dead_code)]
    pub fn load(site: &str) -> Self {
        let mut g = Self::default();
        g.apply_env(site);
        g
    }

    /// Apply environment variable overrides on top of existing guardrails, defaulting `allowed_hosts` to `site`'s host when empty.
    pub fn apply_env(&mut self, site: &str) {
        let env_bool = |k: &str| -> Option<bool> {
            std::env::var(k).ok().map(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
        };
        let env_u64 = |k: &str| -> Option<u64> {
            std::env::var(k)
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
        };
        let env_csv = |k: &str| -> Option<Vec<String>> {
            std::env::var(k).ok().map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
        };

        if let Some(v) = env_bool("LLM_AUTO_PAY_402") {
            self.auto_pay_402 = v;
        }
        if let Some(v) = env_bool("LLM_AUTO_TIP") {
            self.auto_tip = v;
        }
        if let Some(v) = env_u64("LLM_MAX_SATS_PER_REQUEST") {
            self.max_sats_per_request = v;
        }
        if let Some(v) = env_u64("LLM_MAX_SATS_PER_SESSION") {
            self.max_sats_per_session = v;
        }
        if let Some(v) = env_u64("LLM_MAX_SATS_PER_DAY") {
            self.max_sats_per_day = v;
        }
        if let Some(mints) = env_csv("LLM_ALLOWED_MINTS") {
            self.allowed_mints = mints.into_iter().map(|m| normalize_mint(&m)).collect();
        }
        if let Some(hosts) = env_csv("LLM_ALLOWED_HOSTS") {
            self.allowed_hosts = hosts.into_iter().map(|h| h.to_ascii_lowercase()).collect();
        } else if self.allowed_hosts.is_empty() {
            self.allowed_hosts = host_of(site)
                .map(|h| vec![h.to_ascii_lowercase()])
                .unwrap_or_default();
        }
    }

    #[allow(dead_code)]
    pub fn any_auto(&self) -> bool {
        self.auto_pay_402 || self.auto_tip
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_overrides(
        &mut self,
        auto_pay_402: bool,
        auto_tip: bool,
        max_sats_per_request: Option<u64>,
        max_sats_per_session: Option<u64>,
        max_sats_per_day: Option<u64>,
        allowed_mints: Option<&str>,
        allowed_hosts: Option<&str>,
    ) {
        if auto_pay_402 {
            self.auto_pay_402 = true;
        }
        if auto_tip {
            self.auto_tip = true;
        }
        if let Some(v) = max_sats_per_request {
            self.max_sats_per_request = v;
        }
        if let Some(v) = max_sats_per_session {
            self.max_sats_per_session = v;
        }
        if let Some(v) = max_sats_per_day {
            self.max_sats_per_day = v;
        }
        if let Some(csv) = allowed_mints {
            self.allowed_mints = csv
                .split(',')
                .map(normalize_mint)
                .filter(|s| !s.is_empty())
                .collect();
        }
        if let Some(csv) = allowed_hosts {
            self.allowed_hosts = csv
                .split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
        }
    }
}

pub fn normalize_mint(mint: &str) -> String {
    mint.trim().trim_end_matches('/').to_string()
}

pub fn host_of(url: &str) -> Option<String> {
    reqwest::Url::parse(url.trim())
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedSpend {
    #[serde(default)]
    days: BTreeMap<String, u64>,
}

/// Tracks in-memory session spend and persisted UTC daily spend in `$LLM_HOME/agent-spend.json`.
#[derive(Debug, Clone)]
pub struct SpendTracker {
    spend_path: PathBuf,
    audit_path: PathBuf,
    session_spent_sats: u64,
    persisted: PersistedSpend,
}

impl SpendTracker {
    pub fn load(llm_home: &Path) -> Self {
        let spend_path = llm_home.join("agent-spend.json");
        let audit_path = llm_home.join("agent-payments.jsonl");
        let persisted = std::fs::read_to_string(&spend_path)
            .ok()
            .and_then(|s| serde_json::from_str::<PersistedSpend>(&s).ok())
            .unwrap_or_default();
        Self {
            spend_path,
            audit_path,
            session_spent_sats: 0,
            persisted,
        }
    }

    pub fn today_utc() -> String {
        Utc::now().format("%Y-%m-%d").to_string()
    }

    pub fn session_spent_sats(&self) -> u64 {
        self.session_spent_sats
    }

    pub fn set_session_spent(&mut self, sats: u64) {
        self.session_spent_sats = sats;
    }

    pub fn day_spent_sats(&self) -> u64 {
        self.persisted
            .days
            .get(&Self::today_utc())
            .copied()
            .unwrap_or(0)
    }

    /// Reload daily spend from disk so concurrent CLI calls share the daily cap.
    pub fn reload_day(&mut self) {
        if let Ok(s) = std::fs::read_to_string(&self.spend_path) {
            if let Ok(p) = serde_json::from_str::<PersistedSpend>(&s) {
                self.persisted = p;
            }
        }
    }

    /// Enforce all guardrails BEFORE running any external wallet command.
    pub fn check(
        &mut self,
        g: &Guardrails,
        host: &str,
        mint: Option<&str>,
        amount_sats: u64,
    ) -> Result<(), &'static str> {
        self.reload_day();
        let host_lc = host.to_ascii_lowercase();
        if !g.allowed_hosts.is_empty() && !g.allowed_hosts.iter().any(|h| h == &host_lc) {
            return Err("skipped_host");
        }
        if let Some(m) = mint {
            let norm = normalize_mint(m);
            if g.allowed_mints.is_empty() || !g.allowed_mints.iter().any(|allowed| allowed == &norm)
            {
                return Err("skipped_mint");
            }
        }
        if amount_sats > g.max_sats_per_request {
            return Err("skipped_cap_request");
        }
        if self.session_spent_sats.saturating_add(amount_sats) > g.max_sats_per_session {
            return Err("skipped_cap_session");
        }
        if self.day_spent_sats().saturating_add(amount_sats) > g.max_sats_per_day {
            return Err("skipped_cap_day");
        }
        Ok(())
    }

    /// Record a completed spend in session and UTC daily persisted state.
    pub fn record_spend(&mut self, amount_sats: u64) {
        self.reload_day();
        self.session_spent_sats = self.session_spent_sats.saturating_add(amount_sats);
        let today = Self::today_utc();
        let entry = self.persisted.days.entry(today).or_insert(0);
        *entry = entry.saturating_add(amount_sats);
        if let Some(parent) = self.spend_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(&self.persisted) {
            let tmp = self.spend_path.with_extension("json.tmp");
            if std::fs::write(&tmp, &json).is_ok() {
                let _ = std::fs::rename(&tmp, &self.spend_path);
            } else {
                let _ = std::fs::write(&self.spend_path, &json);
            }
        }
    }

    /// Append a redacted payment/tip decision to `$LLM_HOME/agent-payments.jsonl`.
    pub fn append_audit(&self, entry: &AuditEntry) {
        if let Some(parent) = self.audit_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(line) = serde_json::to_string(entry) {
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.audit_path)
            {
                let _ = writeln!(f, "{line}");
            }
        }
    }

    /// Read up to `limit` most recent entries from `$LLM_HOME/agent-payments.jsonl` (newest first).
    pub fn recent_audit(&self, limit: usize) -> Vec<AuditEntry> {
        let Ok(raw) = std::fs::read_to_string(&self.audit_path) else {
            return Vec::new();
        };
        let mut entries: Vec<AuditEntry> = raw
            .lines()
            .filter_map(|l| serde_json::from_str::<AuditEntry>(l.trim()).ok())
            .collect();
        entries.reverse();
        entries.truncate(limit);
        entries
    }
}

/// Redacted JSONL audit record for every 402/tip decision.
/// Never stores raw Cashu tokens, Lightning preimages, macaroons, or keys.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub ts: String,
    pub host: String,
    pub tool: String,
    pub kind: String,
    pub protocol: String,
    pub decision: String,
    pub amount_sats: u64,
    pub session_spent_sats: u64,
    pub day_spent_sats: u64,
    pub balance_after_sats: Option<u64>,
    pub reason: Option<String>,
}

impl AuditEntry {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        host: impl Into<String>,
        tool: impl Into<String>,
        kind: impl Into<String>,
        protocol: impl Into<String>,
        decision: impl Into<String>,
        amount_sats: u64,
        tracker: &SpendTracker,
        balance_after_sats: Option<u64>,
        reason: Option<String>,
    ) -> Self {
        Self {
            ts: Utc::now().to_rfc3339(),
            host: host.into(),
            tool: tool.into(),
            kind: kind.into(),
            protocol: protocol.into(),
            decision: decision.into(),
            amount_sats,
            session_spent_sats: tracker.session_spent_sats(),
            day_spent_sats: tracker.day_spent_sats(),
            balance_after_sats,
            reason,
        }
    }
}
