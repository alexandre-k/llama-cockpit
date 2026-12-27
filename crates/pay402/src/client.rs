//! Transport and policy orchestration for the multi-protocol HTTP 402 client.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD as B64_URL};
use mcp_open_access::client::{
    CashuWallet, ClientError, LightningWallet, PaymentClient, RailPreference, SpendingPolicy,
    X402Signer,
};
use mcp_open_access::core::{
    HeaderMap, Network, ParsedChallenge, ProblemDetails, ProtocolId, Redacted, RequestSnapshot,
    Unit, parse_and_verify_bolt11,
};
use mcp_open_access::protocols::PaymentExecutor;
use mcp_open_access::protocols::mpp::HEADER_PAYMENT_RECEIPT;
use mcp_open_access::protocols::x402::{HEADER_PAYMENT_RESPONSE, X402SettlementResponse};
use rand::RngCore;
use serde_json::{Value, json};

use crate::wallets::{CashuPaymentExecutor, LightningPaymentExecutor, X402SignerExecutor};

/// Policy verdict for a single parsed 402 challenge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyVerdict {
    Allowed { domain: String },
    Rejected { reason: String },
}

/// Inspected 402 challenge with its policy verdict and extracted invoice (if Lightning).
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct InspectedChallenge {
    pub challenge: ParsedChallenge,
    pub verdict: PolicyVerdict,
    pub has_wallet: bool,
    pub bolt11_invoice: Option<String>,
    pub payment_hash_hex: Option<String>,
}

/// Summary of whether the same Lightning invoice is shared across `x402:lnbtc`, `l402`, and `mpp`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SharedInvoiceSummary {
    pub protocols_sharing: Vec<String>,
    pub payment_hash_hex: Option<String>,
    pub is_shared: bool,
}

/// Parsed settlement receipt or protocol error from a response.
#[derive(Debug, Clone)]
pub enum ParsedReceipt {
    X402(X402SettlementResponse),
    MppReceipt(Value),
    MppReceiptRaw(String),
    Problem(ProblemDetails),
    CashuError { status: u16, detail: String },
    None,
}

/// Result of the initial HTTP request.
#[derive(Debug, Clone)]
pub enum InitialOutcome {
    Success {
        status: u16,
        body: String,
        receipt: ParsedReceipt,
    },
    AuthFailed {
        status: u16,
        body: String,
        www_authenticate: Option<String>,
    },
    PaymentRequired {
        status: u16,
        snapshot: RequestSnapshot,
        challenges: Vec<InspectedChallenge>,
        shared_invoice: SharedInvoiceSummary,
        raw_body: String,
    },
    OtherError {
        status: u16,
        body: String,
        receipt: ParsedReceipt,
    },
}

/// Result of paying a challenge and retrying the HTTP request once.
#[derive(Debug, Clone)]
pub struct RetryOutcome {
    pub protocol: ProtocolId,
    pub rail: String,
    pub amount: u64,
    pub unit: Unit,
    pub idempotency_key: String,
    pub credential_header: String,
    pub status: u16,
    pub body: String,
    pub receipt: ParsedReceipt,
}

/// Redacted ledger entry for a completed or attempted payment.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct LedgerEntry {
    pub protocol: ProtocolId,
    pub rail: String,
    pub amount: u64,
    pub unit: Unit,
    pub domain: String,
    pub status: u16,
    pub reference: Option<String>,
}

/// Tracks session spend by `(ProtocolId, Unit)` and remaining `SpendingPolicy` budget.
#[derive(Debug, Clone, Default)]
pub struct SessionLedger {
    pub by_protocol_unit: BTreeMap<(String, String), u64>,
    pub total_by_unit: BTreeMap<Unit, u64>,
    pub entries: Vec<LedgerEntry>,
}

impl SessionLedger {
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        protocol: &ProtocolId,
        rail: &str,
        amount: u64,
        unit: &Unit,
        domain: &str,
        status: u16,
        reference: Option<String>,
    ) {
        let key = (protocol.to_string(), unit.to_string());
        *self.by_protocol_unit.entry(key).or_insert(0) += amount;
        *self.total_by_unit.entry(unit.clone()).or_insert(0) += amount;
        self.entries.push(LedgerEntry {
            protocol: protocol.clone(),
            rail: rail.to_string(),
            amount,
            unit: unit.clone(),
            domain: domain.to_string(),
            status,
            reference,
        });
    }

    #[must_use]
    pub fn spent_for_unit(&self, unit: &Unit) -> u64 {
        self.total_by_unit.get(unit).copied().unwrap_or(0)
    }

    #[must_use]
    pub fn remaining_for_unit(&self, policy: &SpendingPolicy, unit: &Unit) -> Option<u64> {
        policy
            .max_global
            .get(unit)
            .map(|cap| cap.saturating_sub(self.spent_for_unit(unit)))
    }
}

/// Configuration for building a [`Pay402Session`].
#[derive(Debug, Clone)]
pub struct Pay402Config {
    pub allow_insecure_http_for_tests: bool,
    pub max_per_request: HashMap<Unit, u64>,
    pub max_global: HashMap<Unit, u64>,
    pub max_per_domain: HashMap<Unit, u64>,
    pub allowed_networks: Option<Vec<Network>>,
    pub rail_preference: Vec<RailPreference>,
}

impl Default for Pay402Config {
    fn default() -> Self {
        let mut max_per_request = HashMap::new();
        max_per_request.insert(Unit::Sat, 1_000);
        max_per_request.insert(Unit::Msat, 1_000_000);
        max_per_request.insert(Unit::UsdMicros, 1_000_000);

        let mut max_global = HashMap::new();
        max_global.insert(Unit::Sat, 10_000);
        max_global.insert(Unit::Msat, 10_000_000);
        max_global.insert(Unit::UsdMicros, 10_000_000);

        Self {
            allow_insecure_http_for_tests: false,
            max_per_request,
            max_global,
            max_per_domain: HashMap::new(),
            allowed_networks: None,
            rail_preference: vec![
                RailPreference::Cashu,
                RailPreference::L402,
                RailPreference::MppLightning,
                RailPreference::X402Lnbtc,
            ],
        }
    }
}

impl Pay402Config {
    #[must_use]
    pub fn to_spending_policy(&self) -> SpendingPolicy {
        SpendingPolicy {
            allow_insecure_http_for_tests: self.allow_insecure_http_for_tests,
            max_per_request: self.max_per_request.clone(),
            max_per_domain: self.max_per_domain.clone(),
            max_global: self.max_global.clone(),
            allowed_networks: self.allowed_networks.clone(),
            allowed_units: None,
            allowed_cashu_mints: None,
            min_ttl_secs: 5,
            ..SpendingPolicy::default()
        }
    }
}

/// Multi-protocol HTTP 402 client session combining `PaymentClient`, `PaymentExecutor`s,
/// `SpendingPolicy`, `RailPreference`, and `SessionLedger`.
pub struct Pay402Session {
    http: reqwest::Client,
    config: Pay402Config,
    payment: PaymentClient,
    executors: Vec<Arc<dyn PaymentExecutor>>,
    lightning: Option<Arc<dyn LightningWallet>>,
    cashu: Option<Arc<dyn CashuWallet>>,
    x402_signer: Option<Arc<dyn X402Signer>>,
    mcp_sessions: HashMap<String, String>,
    pub ledger: SessionLedger,
}

impl Pay402Session {
    #[must_use]
    pub fn new(
        config: Pay402Config,
        lightning: Option<Arc<dyn LightningWallet>>,
        cashu: Option<Arc<dyn CashuWallet>>,
        x402_signer: Option<Arc<dyn X402Signer>>,
    ) -> Self {
        let http = reqwest::Client::builder()
            .user_agent("llama-cockpit-pay402/0.1")
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();

        let (payment, executors) =
            build_client_and_executors(&config, &lightning, &cashu, &x402_signer);

        Self {
            http,
            config,
            payment,
            executors,
            lightning,
            cashu,
            x402_signer,
            mcp_sessions: HashMap::new(),
            ledger: SessionLedger::default(),
        }
    }

    #[must_use]
    pub fn config(&self) -> &Pay402Config {
        &self.config
    }

    #[must_use]
    pub fn policy(&self) -> SpendingPolicy {
        self.config.to_spending_policy()
    }

    #[must_use]
    pub fn accept_payment_header(&self) -> Option<String> {
        let mut tokens: Vec<String> = Vec::new();
        for pref in &self.config.rail_preference {
            match pref {
                RailPreference::Cashu if self.cashu.is_some() => tokens.push("cashu/charge".into()),
                RailPreference::L402 if self.lightning.is_some() => {
                    tokens.push("l402/charge".into())
                }
                RailPreference::MppLightning if self.lightning.is_some() => {
                    tokens.push("lightning/charge".into())
                }
                RailPreference::X402Lnbtc if self.lightning.is_some() => {
                    tokens.push("x402/exact".into())
                }
                RailPreference::X402Network(_) if self.x402_signer.is_some() => {
                    tokens.push("x402/exact".into())
                }
                _ => {}
            }
        }
        tokens.dedup();
        if tokens.is_empty() {
            self.payment.accept_payment_header()
        } else {
            Some(tokens.join(", "))
        }
    }

    pub fn set_allow_insecure_http(&mut self, allow: bool) {
        self.config.allow_insecure_http_for_tests = allow;
        self.rebuild_client();
    }

    #[allow(dead_code)]
    pub fn set_rail_preference(&mut self, prefs: Vec<RailPreference>) {
        self.config.rail_preference = prefs;
        self.rebuild_client();
    }

    pub fn move_rail_up(&mut self, idx: usize) {
        if idx > 0 && idx < self.config.rail_preference.len() {
            self.config.rail_preference.swap(idx, idx - 1);
            self.rebuild_client();
        }
    }

    fn rebuild_client(&mut self) {
        let (payment, executors) = build_client_and_executors(
            &self.config,
            &self.lightning,
            &self.cashu,
            &self.x402_signer,
        );
        self.payment = payment;
        self.executors = executors;
    }

    /// Ensures an MCP session ID is initialized for `url` if `body` is a JSON-RPC request.
    async fn ensure_mcp_session(
        &mut self,
        url: &str,
        body: &[u8],
        bearer_token: Option<&Redacted<String>>,
    ) {
        let Some(v) = serde_json::from_slice::<Value>(body).ok() else {
            return;
        };
        if v.get("jsonrpc").is_none() {
            return;
        }
        if v.get("method").and_then(Value::as_str) == Some("initialize") {
            return;
        }
        if self.mcp_sessions.contains_key(url) {
            return;
        }
        let init_body = json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "llama-cockpit-pay402", "version": "0.1.0" }
            }
        })
        .to_string();
        let mut req = self
            .http
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(
                reqwest::header::ACCEPT,
                "application/json, text/event-stream",
            )
            .header("mcp-protocol-version", "2025-06-18")
            .body(init_body);
        if let Some(token) = bearer_token {
            if !token.expose().trim().is_empty() {
                req = req.header(
                    reqwest::header::AUTHORIZATION,
                    format!("Bearer {}", token.expose().trim()),
                );
            }
        }
        if let Ok(resp) = req.send().await {
            if let Some(sid) = resp
                .headers()
                .get("mcp-session-id")
                .and_then(|h| h.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                self.mcp_sessions.insert(url.to_string(), sid.to_string());
            }
        }
    }

    /// Sends the initial HTTP request and inspects any `402` challenges without paying.
    pub async fn send_initial(
        &mut self,
        method: reqwest::Method,
        url: &str,
        body: Vec<u8>,
        bearer_token: Option<&Redacted<String>>,
    ) -> Result<InitialOutcome, String> {
        let is_json_rpc = serde_json::from_slice::<Value>(&body)
            .ok()
            .is_some_and(|v| v.get("jsonrpc").is_some());
        if method == reqwest::Method::POST && is_json_rpc {
            self.ensure_mcp_session(url, &body, bearer_token).await;
        }

        let content_type = (!body.is_empty()).then_some("application/json");
        let snapshot = RequestSnapshot::new(
            method.as_str(),
            url,
            content_type.map(String::from),
            body.clone(),
        );

        let mut req = self.http.request(method, url);
        if let Some(ct) = content_type {
            req = req.header(reqwest::header::CONTENT_TYPE, ct);
        }
        if is_json_rpc {
            req = req
                .header(
                    reqwest::header::ACCEPT,
                    "application/json, text/event-stream",
                )
                .header("mcp-protocol-version", "2025-06-18");
            if let Some(sid) = self.mcp_sessions.get(url) {
                req = req.header("mcp-session-id", sid);
            }
        }
        if let Some(ap) = self.accept_payment_header() {
            req = req.header("Accept-Payment", ap);
        }
        if let Some(token) = bearer_token {
            if !token.expose().trim().is_empty() {
                req = req.header(
                    reqwest::header::AUTHORIZATION,
                    format!("Bearer {}", token.expose().trim()),
                );
            }
        }
        if !body.is_empty() {
            req = req.body(body);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| format!("HTTP request failed: {e}"))?;
        let status = resp.status().as_u16();
        let headers = HeaderMap::from_http_headers(resp.headers());
        let resp_bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("failed reading response body: {e}"))?;
        let body_text = format_response_body(&headers, &resp_bytes);

        if status == 401 || status == 403 {
            return Ok(InitialOutcome::AuthFailed {
                status,
                body: body_text,
                www_authenticate: headers.get("www-authenticate").map(str::to_string),
            });
        }

        if status == 402 {
            let parsed = self.payment.parse_challenges(status, &headers, &resp_bytes);
            let policy = self.policy();
            let inspected: Vec<InspectedChallenge> = parsed
                .into_iter()
                .map(|ch| {
                    let verdict = match self.payment.check_policy(&ch, &snapshot) {
                        Ok(domain) => {
                            if let Some(rem) = self.ledger.remaining_for_unit(&policy, &ch.unit) {
                                if ch.amount.value() > rem {
                                    PolicyVerdict::Rejected {
                                        reason: format!(
                                            "session budget exceeded: {} {} > {} remaining",
                                            ch.amount.value(),
                                            ch.unit,
                                            rem
                                        ),
                                    }
                                } else {
                                    PolicyVerdict::Allowed { domain }
                                }
                            } else {
                                PolicyVerdict::Allowed { domain }
                            }
                        }
                        Err(e) => PolicyVerdict::Rejected {
                            reason: e.to_string(),
                        },
                    };
                    let has_wallet = self.executors.iter().any(|ex| ex.supports(&ch));
                    let bolt11_invoice = extract_bolt11(&ch);
                    let payment_hash_hex = bolt11_invoice
                        .as_deref()
                        .and_then(|inv| parse_and_verify_bolt11(inv, 0, i64::MAX / 2).ok())
                        .map(|d| hex::encode(d.payment_hash));
                    InspectedChallenge {
                        challenge: ch,
                        verdict,
                        has_wallet,
                        bolt11_invoice,
                        payment_hash_hex,
                    }
                })
                .collect();

            let shared_invoice = detect_shared_invoice(&inspected);
            return Ok(InitialOutcome::PaymentRequired {
                status,
                snapshot,
                challenges: inspected,
                shared_invoice,
                raw_body: body_text,
            });
        }

        let receipt = parse_receipt_or_error(status, &headers, &resp_bytes);
        if (200..300).contains(&status) {
            Ok(InitialOutcome::Success {
                status,
                body: body_text,
                receipt,
            })
        } else {
            Ok(InitialOutcome::OtherError {
                status,
                body: body_text,
                receipt,
            })
        }
    }

    /// Selects the preferred challenge index according to `RailPreference` (or `None`).
    #[allow(dead_code)]
    #[must_use]
    pub fn preferred_challenge_index(&self, challenges: &[InspectedChallenge]) -> Option<usize> {
        for pref in &self.config.rail_preference {
            if let Some((idx, _)) = challenges
                .iter()
                .enumerate()
                .find(|(_, c)| pref.matches(&c.challenge) && c.has_wallet)
            {
                return Some(idx);
            }
        }
        challenges.iter().position(|c| c.has_wallet)
    }

    /// Executes payment for `inspected` challenge, attaches credential + `Idempotency-Key`,
    /// retries the request once, and updates `SessionLedger`.
    pub async fn execute_and_retry(
        &mut self,
        inspected: &InspectedChallenge,
        snapshot: &RequestSnapshot,
        bearer_token: Option<&Redacted<String>>,
    ) -> Result<RetryOutcome, String> {
        // Re-check policy & session budget fail-closed before executing payment.
        let domain = self
            .payment
            .check_policy(&inspected.challenge, snapshot)
            .map_err(|e| e.to_string())?;
        let policy = self.policy();
        if let Some(rem) = self
            .ledger
            .remaining_for_unit(&policy, &inspected.challenge.unit)
        {
            if inspected.challenge.amount.value() > rem {
                return Err(format!(
                    "policy rejected payment: session budget exceeded ({} {} > {} remaining)",
                    inspected.challenge.amount.value(),
                    inspected.challenge.unit,
                    rem
                ));
            }
        }

        let executor = self
            .executors
            .iter()
            .find(|ex| ex.supports(&inspected.challenge))
            .ok_or_else(|| ClientError::NoCompatibleRail.to_string())?
            .clone();

        let pay_headers = executor
            .execute(&inspected.challenge, snapshot)
            .await
            .map_err(|e| e.to_string())?;

        let idempotency_key = generate_idempotency_key();
        let method = reqwest::Method::from_bytes(snapshot.method.as_bytes())
            .map_err(|e| format!("invalid method: {e}"))?;
        let mut retry = self.http.request(method, &snapshot.url);
        if let Some(ct) = &snapshot.content_type {
            retry = retry.header(reqwest::header::CONTENT_TYPE, ct);
        }
        retry = retry.header("Idempotency-Key", &idempotency_key);

        let mut credential_header_name = String::new();
        let mut sets_auth_header = false;
        for (k, v) in pay_headers.iter() {
            if k.eq_ignore_ascii_case("authorization") {
                sets_auth_header = true;
            }
            if credential_header_name.is_empty() {
                credential_header_name = k.to_string();
            }
            retry = retry.header(k, v);
        }
        if !sets_auth_header {
            if let Some(token) = bearer_token {
                if !token.expose().trim().is_empty() {
                    retry = retry.header(
                        reqwest::header::AUTHORIZATION,
                        format!("Bearer {}", token.expose().trim()),
                    );
                }
            }
        }
        let is_json_rpc = serde_json::from_slice::<Value>(&snapshot.body)
            .ok()
            .is_some_and(|v| v.get("jsonrpc").is_some());
        if is_json_rpc {
            retry = retry
                .header(
                    reqwest::header::ACCEPT,
                    "application/json, text/event-stream",
                )
                .header("mcp-protocol-version", "2025-06-18");
            if let Some(sid) = self.mcp_sessions.get(&snapshot.url) {
                retry = retry.header("mcp-session-id", sid);
            }
        }
        if !snapshot.body.is_empty() {
            retry = retry.body(snapshot.body.clone());
        }

        let resp = retry
            .send()
            .await
            .map_err(|e| format!("retry HTTP request failed: {e}"))?;
        let status = resp.status().as_u16();
        let resp_headers = HeaderMap::from_http_headers(resp.headers());
        let resp_bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("failed reading retry response body: {e}"))?;
        let body = format_response_body(&resp_headers, &resp_bytes);
        let receipt = parse_receipt_or_error(status, &resp_headers, &resp_bytes);

        let reference = match &receipt {
            ParsedReceipt::X402(r) => Some(r.transaction.clone()),
            ParsedReceipt::MppReceipt(v) => {
                v.get("reference").and_then(Value::as_str).map(String::from)
            }
            _ => None,
        };

        self.ledger.record(
            &inspected.challenge.protocol,
            &inspected.challenge.rail,
            inspected.challenge.amount.value(),
            &inspected.challenge.unit,
            &domain,
            status,
            reference,
        );

        Ok(RetryOutcome {
            protocol: inspected.challenge.protocol.clone(),
            rail: inspected.challenge.rail.clone(),
            amount: inspected.challenge.amount.value(),
            unit: inspected.challenge.unit.clone(),
            idempotency_key,
            credential_header: credential_header_name,
            status,
            body,
            receipt,
        })
    }
}

fn build_client_and_executors(
    config: &Pay402Config,
    lightning: &Option<Arc<dyn LightningWallet>>,
    cashu: &Option<Arc<dyn CashuWallet>>,
    x402_signer: &Option<Arc<dyn X402Signer>>,
) -> (PaymentClient, Vec<Arc<dyn PaymentExecutor>>) {
    let mut client =
        PaymentClient::new(config.to_spending_policy(), config.rail_preference.clone());
    let mut executors: Vec<Arc<dyn PaymentExecutor>> = Vec::new();

    if let Some(ln) = lightning {
        client = client.with_lightning_wallet(ln.clone());
        executors.push(Arc::new(LightningPaymentExecutor::new(
            ProtocolId::X402,
            ln.clone(),
        )));
        executors.push(Arc::new(LightningPaymentExecutor::new(
            ProtocolId::L402,
            ln.clone(),
        )));
        executors.push(Arc::new(LightningPaymentExecutor::new(
            ProtocolId::Mpp,
            ln.clone(),
        )));
    }
    if let Some(c) = cashu {
        client = client.with_cashu_wallet(c.clone());
        executors.push(Arc::new(CashuPaymentExecutor::new(c.clone())));
    }
    if let Some(s) = x402_signer {
        client = client.with_x402_signer(s.clone());
        executors.push(Arc::new(X402SignerExecutor::new(s.clone())));
    }

    (client, executors)
}

#[must_use]
pub fn extract_bolt11(ch: &ParsedChallenge) -> Option<String> {
    match ch.protocol {
        ProtocolId::X402 if ch.rail == "lnbtc" => ch
            .raw
            .get("extra")
            .and_then(|e| e.get("invoice"))
            .and_then(Value::as_str)
            .map(String::from),
        ProtocolId::L402 => ch
            .raw
            .get("invoice")
            .and_then(Value::as_str)
            .map(String::from),
        ProtocolId::Mpp if ch.rail == "lightning" => ch
            .raw
            .get("request_decoded")
            .and_then(|r| r.get("invoice"))
            .and_then(Value::as_str)
            .map(String::from),
        _ => None,
    }
}

#[must_use]
pub fn detect_shared_invoice(challenges: &[InspectedChallenge]) -> SharedInvoiceSummary {
    let mut by_hash: HashMap<String, Vec<String>> = HashMap::new();
    for item in challenges {
        if let Some(hash) = &item.payment_hash_hex {
            let label = format!("{}:{}", item.challenge.protocol, item.challenge.rail);
            let entry = by_hash.entry(hash.clone()).or_default();
            if !entry.contains(&label) {
                entry.push(label);
            }
        }
    }
    for (hash, protos) in by_hash {
        if protos.len() > 1 {
            return SharedInvoiceSummary {
                protocols_sharing: protos,
                payment_hash_hex: Some(hash),
                is_shared: true,
            };
        }
    }
    SharedInvoiceSummary::default()
}

/// Parses `PAYMENT-RESPONSE`, `Payment-Receipt`, RFC 9457 `application/problem+json`, or Cashu errors.
#[must_use]
pub fn parse_receipt_or_error(status: u16, headers: &HeaderMap, body: &[u8]) -> ParsedReceipt {
    if let Some(val) = headers.get(HEADER_PAYMENT_RESPONSE) {
        if let Ok(bytes) = B64_STD.decode(val.trim()) {
            if let Ok(parsed) = serde_json::from_slice::<X402SettlementResponse>(&bytes) {
                return ParsedReceipt::X402(parsed);
            }
        }
    }

    if let Some(val) = headers.get(HEADER_PAYMENT_RECEIPT) {
        if let Ok(bytes) = B64_URL
            .decode(val.trim())
            .or_else(|_| B64_STD.decode(val.trim()))
        {
            if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                return ParsedReceipt::MppReceipt(v);
            }
        }
        return ParsedReceipt::MppReceiptRaw(val.to_string());
    }

    let is_problem = headers
        .get("content-type")
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("application/problem+json"));
    if is_problem {
        if let Ok(prob) = serde_json::from_slice::<ProblemDetails>(body) {
            return ParsedReceipt::Problem(prob);
        }
    }

    if status == 400 || status == 402 {
        if let Ok(prob) = serde_json::from_slice::<ProblemDetails>(body) {
            return ParsedReceipt::Problem(prob);
        }
        if let Ok(v) = serde_json::from_slice::<Value>(body) {
            if let Some(err) = v
                .get("error")
                .or_else(|| v.get("detail"))
                .or_else(|| v.get("reason"))
                .and_then(Value::as_str)
            {
                return ParsedReceipt::CashuError {
                    status,
                    detail: err.to_string(),
                };
            }
        }
    }

    ParsedReceipt::None
}

fn generate_idempotency_key() -> String {
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    format!(
        "{}-{}-{}-{}-{}",
        hex::encode(&b[0..4]),
        hex::encode(&b[4..6]),
        hex::encode(&b[6..8]),
        hex::encode(&b[8..10]),
        hex::encode(&b[10..16])
    )
}

fn sanitize_text(s: &str) -> String {
    s.chars()
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect()
}

fn format_response_body(headers: &HeaderMap, bytes: &[u8]) -> String {
    let raw = String::from_utf8_lossy(bytes);
    let is_sse = headers
        .get("content-type")
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));
    if is_sse {
        let mut messages = Vec::new();
        for line in raw.lines() {
            if let Some(data) = line.strip_prefix("data:") {
                let trimmed = data.trim();
                if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                    if let Ok(pretty) = serde_json::to_string_pretty(&v) {
                        messages.push(pretty);
                        continue;
                    }
                }
                messages.push(trimmed.to_string());
            }
        }
        if !messages.is_empty() {
            return sanitize_text(&messages.join("\n"));
        }
    }
    if let Ok(v) = serde_json::from_slice::<Value>(bytes) {
        if let Ok(pretty) = serde_json::to_string_pretty(&v) {
            return sanitize_text(&pretty);
        }
    }
    sanitize_text(&raw)
}
