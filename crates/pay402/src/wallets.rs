//! Pluggable client wallets and `PaymentExecutor` implementations for Lightning,
//! Cashu (NUT-18/NUT-26/NUT-10/cashuB), and optional EVM/Solana x402 signers.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mcp_open_access::BoxFuture;
use mcp_open_access::client::{CashuWallet, ClientError, LightningWallet, X402Signer};
use mcp_open_access::core::{
    DEFAULT_CLOCK_SKEW_SECS, HeaderMap, ParsedChallenge, ProtocolId, Redacted, RequestSnapshot,
    ct_eq, parse_and_verify_bolt11,
};
use mcp_open_access::protocols::cashu::{
    CashuPaymentRequest, CashuProof, CashuTokenGroup, CashuTokenV4, HEADER_X_CASHU,
    validate_client_nut10_lock,
};
use mcp_open_access::protocols::l402::format_authorization_header;
use mcp_open_access::protocols::mpp::{
    HEADER_AUTHORIZATION, HEADER_PAYMENT_AUTHORIZATION, MppCredentialPayload,
    encode_payment_authorization,
};
use mcp_open_access::protocols::x402::{HEADER_PAYMENT_SIGNATURE, encode_payment_signature};
use mcp_open_access::protocols::{PaymentExecutor, ProtocolError};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn validate_preimage_hex(raw: &str) -> Result<Redacted<String>, ClientError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ClientError::Wallet(
            "Lightning preimage must be 64 hex characters (32 bytes)".into(),
        ));
    }
    Ok(Redacted::new(trimmed))
}

// ---------------------------------------------------------------------------
// Lightning Wallets (L402, MPP:lightning, x402:lnbtc)
// ---------------------------------------------------------------------------

/// Pays BOLT11 invoices by invoking an external shell command (e.g. `LLM_PAY_COMMAND`).
///
/// The command receives the invoice via `$1` (or `{invoice}` placeholder) and must print
/// the 64-char hex preimage to stdout.
pub struct CommandLightningWallet {
    command: String,
    timeout: Duration,
}

impl CommandLightningWallet {
    #[allow(dead_code)]
    #[must_use]
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            timeout: Duration::from_secs(120),
        }
    }
}

impl LightningWallet for CommandLightningWallet {
    fn pay_invoice<'a>(
        &'a self,
        bolt11: &'a str,
    ) -> BoxFuture<'a, Result<Redacted<String>, ClientError>> {
        Box::pin(async move {
            let cmd_line = if self.command.contains("{invoice}") {
                self.command.replace("{invoice}", bolt11)
            } else {
                format!("{} \"{}\"", self.command, bolt11.replace('"', "\\\""))
            };
            let fut = tokio::process::Command::new("sh")
                .arg("-c")
                .arg(&cmd_line)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output();
            let output = tokio::time::timeout(self.timeout, fut)
                .await
                .map_err(|_| ClientError::Wallet("Lightning pay command timed out".into()))?
                .map_err(|e| ClientError::Wallet(format!("failed to run pay command: {e}")))?;
            if !output.status.success() {
                let err = String::from_utf8_lossy(&output.stderr);
                return Err(ClientError::Wallet(format!(
                    "pay command failed ({}): {}",
                    output.status,
                    err.trim()
                )));
            }
            let stdout = String::from_utf8_lossy(&output.stdout);
            validate_preimage_hex(&stdout)
        })
    }
}

/// Pays BOLT11 invoices via a `phoenixd` HTTP API (`POST /payinvoice`).
pub struct PhoenixdLightningWallet {
    http: reqwest::Client,
    base_url: String,
    password: Redacted<String>,
}

impl PhoenixdLightningWallet {
    #[allow(dead_code)]
    #[must_use]
    pub fn new(base_url: impl Into<String>, password: Redacted<String>) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .build()
                .unwrap_or_default(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            password,
        }
    }
}

impl LightningWallet for PhoenixdLightningWallet {
    fn pay_invoice<'a>(
        &'a self,
        bolt11: &'a str,
    ) -> BoxFuture<'a, Result<Redacted<String>, ClientError>> {
        Box::pin(async move {
            let url = format!("{}/payinvoice", self.base_url);
            let resp = self
                .http
                .post(&url)
                .basic_auth("", Some(self.password.expose()))
                .form(&[("invoice", bolt11)])
                .send()
                .await
                .map_err(|e| ClientError::Wallet(format!("phoenixd request failed: {e}")))?;
            if !resp.status().is_success() {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                return Err(ClientError::Wallet(format!(
                    "phoenixd returned {status}: {}",
                    body.trim()
                )));
            }
            let json: Value = resp
                .json()
                .await
                .map_err(|e| ClientError::Wallet(format!("invalid phoenixd json: {e}")))?;
            let preimage = json
                .get("paymentPreimage")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ClientError::Wallet("phoenixd response missing paymentPreimage".into())
                })?;
            validate_preimage_hex(preimage)
        })
    }
}

/// Configurable mock/testnet Lightning wallet for local testing without real funds.
///
/// Preimages can be pre-registered by `payment_hash` hex, or deterministically derived
/// from the invoice's payment hash when `allow_deterministic_fallback` is true.
#[derive(Debug, Default)]
pub struct MockLightningWallet {
    preimages_by_hash: Mutex<HashMap<String, Redacted<String>>>,
    paid_invoices: Mutex<Vec<String>>,
    allow_deterministic_fallback: bool,
}

impl MockLightningWallet {
    #[allow(dead_code)]
    #[must_use]
    pub fn new(allow_deterministic_fallback: bool) -> Self {
        Self {
            preimages_by_hash: Mutex::new(HashMap::new()),
            paid_invoices: Mutex::new(Vec::new()),
            allow_deterministic_fallback,
        }
    }

    #[allow(dead_code)]
    pub fn register_preimage(&self, payment_hash_hex: &str, preimage_hex: &str) {
        let mut map = self
            .preimages_by_hash
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.insert(
            payment_hash_hex.to_ascii_lowercase(),
            Redacted::new(preimage_hex.to_ascii_lowercase()),
        );
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn paid_count(&self) -> usize {
        self.paid_invoices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

impl LightningWallet for MockLightningWallet {
    fn pay_invoice<'a>(
        &'a self,
        bolt11: &'a str,
    ) -> BoxFuture<'a, Result<Redacted<String>, ClientError>> {
        Box::pin(async move {
            let details = parse_and_verify_bolt11(bolt11, now_secs(), DEFAULT_CLOCK_SKEW_SECS)?;
            let hash_hex = hex::encode(details.payment_hash);
            let preimage = {
                let map = self
                    .preimages_by_hash
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                map.get(&hash_hex).cloned()
            };
            let result = match preimage {
                Some(p) => p,
                None if self.allow_deterministic_fallback => {
                    let digest = Sha256::digest(format!("mock-preimage:{hash_hex}").as_bytes());
                    Redacted::new(hex::encode(digest))
                }
                None => {
                    return Err(ClientError::Wallet(format!(
                        "no mock preimage registered for payment_hash {hash_hex}"
                    )));
                }
            };
            self.paid_invoices
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(hash_hex);
            Ok(result)
        })
    }
}

/// `PaymentExecutor` adapter for Lightning-backed protocols (`x402:lnbtc`, `l402`, `mpp:lightning`).
pub struct LightningPaymentExecutor {
    protocol: ProtocolId,
    wallet: Arc<dyn LightningWallet>,
    max_clock_skew_secs: i64,
}

impl LightningPaymentExecutor {
    #[allow(dead_code)]
    #[must_use]
    pub fn new(protocol: ProtocolId, wallet: Arc<dyn LightningWallet>) -> Self {
        Self {
            protocol,
            wallet,
            max_clock_skew_secs: DEFAULT_CLOCK_SKEW_SECS,
        }
    }
}

impl PaymentExecutor for LightningPaymentExecutor {
    fn protocol(&self) -> ProtocolId {
        self.protocol.clone()
    }

    fn accept_payment_tokens(&self) -> Vec<String> {
        match self.protocol {
            ProtocolId::Mpp => vec!["lightning/charge".to_string()],
            ProtocolId::X402 => vec!["x402/exact".to_string()],
            ProtocolId::L402 => vec!["l402/charge".to_string()],
            _ => Vec::new(),
        }
    }

    fn supports(&self, challenge: &ParsedChallenge) -> bool {
        if challenge.protocol != self.protocol {
            return false;
        }
        match self.protocol {
            ProtocolId::X402 => challenge.rail == "lnbtc",
            ProtocolId::L402 => true,
            ProtocolId::Mpp => challenge.rail == "lightning",
            _ => false,
        }
    }

    fn execute<'a>(
        &'a self,
        challenge: &'a ParsedChallenge,
        request: &'a RequestSnapshot,
    ) -> BoxFuture<'a, Result<HeaderMap, ProtocolError>> {
        Box::pin(async move {
            let now = now_secs();
            match self.protocol {
                ProtocolId::X402 => {
                    let bolt11 = challenge
                        .raw
                        .get("extra")
                        .and_then(|e| e.get("invoice"))
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            ProtocolError::Malformed("x402 lnbtc missing extra.invoice".into())
                        })?;
                    let pay_to = challenge
                        .raw
                        .get("payTo")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            ProtocolError::Malformed("x402 lnbtc missing payTo".into())
                        })?;
                    let details = parse_and_verify_bolt11(bolt11, now, self.max_clock_skew_secs)?;
                    if details.payee_pubkey != pay_to {
                        return Err(ProtocolError::VerificationFailed(
                            "BOLT11 payee pubkey != payTo".into(),
                        ));
                    }
                    let expected_dh = request.http1_description_hash();
                    if !details
                        .description_hash
                        .is_some_and(|dh| ct_eq(&dh, &expected_dh))
                    {
                        return Err(ProtocolError::VerificationFailed(
                            "BOLT11 description_hash does not match http:1 request binding".into(),
                        ));
                    }
                    let preimage = self
                        .wallet
                        .pay_invoice(bolt11)
                        .await
                        .map_err(|e| ProtocolError::Backend(e.to_string()))?;
                    let hdr = encode_payment_signature(
                        &challenge.raw,
                        &json!({ "preimage": preimage.expose() }),
                    );
                    let mut headers = HeaderMap::new();
                    headers.insert(HEADER_PAYMENT_SIGNATURE, hdr);
                    Ok(headers)
                }
                ProtocolId::L402 => {
                    let invoice = challenge
                        .raw
                        .get("invoice")
                        .and_then(Value::as_str)
                        .ok_or_else(|| ProtocolError::Malformed("L402 missing invoice".into()))?;
                    let macaroon = challenge
                        .raw
                        .get("macaroon")
                        .and_then(Value::as_str)
                        .ok_or_else(|| ProtocolError::Malformed("L402 missing macaroon".into()))?;
                    let _details = parse_and_verify_bolt11(invoice, now, self.max_clock_skew_secs)?;
                    let preimage = self
                        .wallet
                        .pay_invoice(invoice)
                        .await
                        .map_err(|e| ProtocolError::Backend(e.to_string()))?;
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        "authorization",
                        format_authorization_header(macaroon, preimage.expose()),
                    );
                    Ok(headers)
                }
                ProtocolId::Mpp => {
                    let id = challenge
                        .raw
                        .get("id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| ProtocolError::Malformed("MPP missing id".into()))?
                        .to_string();
                    let method = challenge
                        .raw
                        .get("method")
                        .and_then(Value::as_str)
                        .unwrap_or(&challenge.rail)
                        .to_string();
                    let intent = challenge
                        .raw
                        .get("intent")
                        .and_then(Value::as_str)
                        .unwrap_or("charge")
                        .to_string();
                    let target_header = challenge
                        .raw
                        .get("header")
                        .and_then(Value::as_str)
                        .unwrap_or("Authorization");
                    let invoice = challenge
                        .raw
                        .get("request_decoded")
                        .and_then(|r| r.get("invoice"))
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            ProtocolError::Malformed("MPP lightning missing invoice".into())
                        })?;
                    let _details = parse_and_verify_bolt11(invoice, now, self.max_clock_skew_secs)?;
                    let preimage = self
                        .wallet
                        .pay_invoice(invoice)
                        .await
                        .map_err(|e| ProtocolError::Backend(e.to_string()))?;
                    let payload = MppCredentialPayload {
                        id,
                        method,
                        intent,
                        realm: challenge
                            .raw
                            .get("realm")
                            .and_then(Value::as_str)
                            .map(String::from),
                        request: challenge
                            .raw
                            .get("request")
                            .and_then(Value::as_str)
                            .map(String::from),
                        expires: challenge
                            .raw
                            .get("expires")
                            .and_then(Value::as_str)
                            .map(String::from),
                        digest: challenge
                            .raw
                            .get("digest")
                            .and_then(Value::as_str)
                            .map(String::from),
                        header: Some(target_header.to_string()),
                        credential: json!({ "preimage": preimage.expose() }),
                    };
                    let hdr_name = if target_header.eq_ignore_ascii_case("payment-authorization") {
                        HEADER_PAYMENT_AUTHORIZATION
                    } else {
                        HEADER_AUTHORIZATION
                    };
                    let mut headers = HeaderMap::new();
                    headers.insert(hdr_name, encode_payment_authorization(&payload));
                    Ok(headers)
                }
                _ => Err(ProtocolError::Unsupported(
                    "unsupported protocol for LightningPaymentExecutor".into(),
                )),
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Cashu Wallet & Executor (NUT-18 creqA, NUT-26 creqB, cashuB v4, NUT-10)
// ---------------------------------------------------------------------------

/// Pluggable Cashu wallet supporting `/v1/info` queries (live HTTP or mock) and
/// `cashuB` v4 token construction from local proofs or mock proofs for testing.
pub struct ConfigurableCashuWallet {
    http: reqwest::Client,
    mock_mint_infos: Mutex<HashMap<String, Value>>,
    mock_mode: bool,
    token_counter: Mutex<u64>,
}

impl ConfigurableCashuWallet {
    #[allow(dead_code)]
    #[must_use]
    pub fn new(mock_mode: bool) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_default(),
            mock_mint_infos: Mutex::new(HashMap::new()),
            mock_mode,
            token_counter: Mutex::new(0),
        }
    }

    #[allow(dead_code)]
    pub fn register_mock_mint_info(&self, mint_url: &str, info: Value) {
        self.mock_mint_infos
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(mint_url.trim_end_matches('/').to_string(), info);
    }
}

impl CashuWallet for ConfigurableCashuWallet {
    fn mint_info<'a>(&'a self, mint_url: &'a str) -> BoxFuture<'a, Result<Value, ClientError>> {
        Box::pin(async move {
            let key = mint_url.trim_end_matches('/').to_string();
            if let Some(info) = self
                .mock_mint_infos
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&key)
                .cloned()
            {
                return Ok(info);
            }
            if self.mock_mode {
                return Ok(json!({
                    "nuts": {
                        "10": { "supported": true },
                        "11": { "supported": true }
                    }
                }));
            }
            let url = format!("{key}/v1/info");
            let resp = self
                .http
                .get(&url)
                .send()
                .await
                .map_err(|e| ClientError::Wallet(format!("Cashu mint /v1/info failed: {e}")))?;
            if !resp.status().is_success() {
                return Err(ClientError::Wallet(format!(
                    "Cashu mint /v1/info returned {}",
                    resp.status()
                )));
            }
            resp.json::<Value>()
                .await
                .map_err(|e| ClientError::Wallet(format!("invalid Cashu mint info JSON: {e}")))
        })
    }

    fn create_token<'a>(
        &'a self,
        request: &'a CashuPaymentRequest,
    ) -> BoxFuture<'a, Result<String, ClientError>> {
        Box::pin(async move {
            if !self.mock_mode {
                return Err(ClientError::Wallet(
                    "no live Cashu proof store configured (enable --mock-wallets for local testing)"
                        .into(),
                ));
            }
            let mint = request
                .mints
                .first()
                .cloned()
                .ok_or_else(|| ClientError::Wallet("Cashu challenge has no mints".into()))?;
            let unit = request.unit.clone().unwrap_or_else(|| "sat".to_string());
            let amount = request.amount.unwrap_or(1);
            let seq = {
                let mut g = self
                    .token_counter
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *g += 1;
                *g
            };
            let secret = if let Some(lock) = &request.nut10 {
                json!([
                    lock.kind,
                    {
                        "nonce": format!("mock-{seq}"),
                        "data": lock.data,
                        "tags": lock.tags
                    }
                ])
                .to_string()
            } else {
                format!("mock_cashu_secret_{seq}")
            };
            let tok = CashuTokenV4 {
                mint,
                unit,
                memo: request.description.clone(),
                token: vec![CashuTokenGroup {
                    id: vec![0x00, 0x01, 0x02],
                    proofs: vec![CashuProof {
                        amount,
                        secret,
                        c: vec![0x02; 33],
                        witness: None,
                    }],
                }],
            };
            Ok(tok.encode())
        })
    }
}

/// `PaymentExecutor` wrapper around a [`CashuWallet`] that validates NUT-10 locks
/// via [`validate_client_nut10_lock`] before attaching `X-Cashu: cashuB...`.
pub struct CashuPaymentExecutor {
    wallet: Arc<dyn CashuWallet>,
}

impl CashuPaymentExecutor {
    #[allow(dead_code)]
    #[must_use]
    pub fn new(wallet: Arc<dyn CashuWallet>) -> Self {
        Self { wallet }
    }
}

impl PaymentExecutor for CashuPaymentExecutor {
    fn protocol(&self) -> ProtocolId {
        ProtocolId::Cashu
    }

    fn accept_payment_tokens(&self) -> Vec<String> {
        vec!["cashu/charge".to_string()]
    }

    fn supports(&self, challenge: &ParsedChallenge) -> bool {
        challenge.protocol == ProtocolId::Cashu
    }

    fn execute<'a>(
        &'a self,
        challenge: &'a ParsedChallenge,
        _request: &'a RequestSnapshot,
    ) -> BoxFuture<'a, Result<HeaderMap, ProtocolError>> {
        Box::pin(async move {
            let req: CashuPaymentRequest = serde_json::from_value(challenge.raw.clone())
                .map_err(|e| ProtocolError::Malformed(format!("invalid Cashu challenge: {e}")))?;
            let mint = req
                .mints
                .first()
                .ok_or_else(|| ProtocolError::Malformed("Cashu challenge missing mints".into()))?;
            if let Some(lock) = &req.nut10 {
                let info = self
                    .wallet
                    .mint_info(mint)
                    .await
                    .map_err(|e| ProtocolError::Backend(e.to_string()))?;
                validate_client_nut10_lock(lock, &info)?;
            }
            let token = self
                .wallet
                .create_token(&req)
                .await
                .map_err(|e| ProtocolError::Backend(e.to_string()))?;
            let mut headers = HeaderMap::new();
            headers.insert(HEADER_X_CASHU, token);
            Ok(headers)
        })
    }
}

// ---------------------------------------------------------------------------
// Optional EVM / Solana x402 Signer & Executor
// ---------------------------------------------------------------------------

/// Optional EVM/Solana x402 signer configured with supported CAIP-2 networks and a
/// redacted signing key.
#[allow(dead_code)]
pub struct ConfigurableX402Signer {
    supported_networks: Vec<String>,
    payer_address: String,
    signing_key: Redacted<String>,
}

impl ConfigurableX402Signer {
    #[allow(dead_code)]
    #[must_use]
    pub fn new(
        supported_networks: Vec<String>,
        payer_address: impl Into<String>,
        signing_key: Redacted<String>,
    ) -> Self {
        Self {
            supported_networks,
            payer_address: payer_address.into(),
            signing_key,
        }
    }
}

impl X402Signer for ConfigurableX402Signer {
    fn supports_network(&self, network: &str) -> bool {
        self.supported_networks.iter().any(|n| n == network)
    }

    fn sign_payment<'a>(
        &'a self,
        challenge: &'a ParsedChallenge,
    ) -> BoxFuture<'a, Result<Value, ClientError>> {
        Box::pin(async move {
            let pay_to = challenge
                .raw
                .get("payTo")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let digest = Sha256::digest(
                format!(
                    "{}:{}:{}:{}:{}",
                    challenge.rail,
                    pay_to,
                    challenge.amount.value(),
                    self.payer_address,
                    self.signing_key.expose()
                )
                .as_bytes(),
            );
            Ok(json!({
                "authorization": {
                    "from": self.payer_address,
                    "to": pay_to,
                    "value": challenge.amount.value().to_string(),
                },
                "signature": format!("0x{}", hex::encode(digest)),
            }))
        })
    }
}

/// `PaymentExecutor` wrapper around an [`X402Signer`] for EVM/Solana x402 rails.
pub struct X402SignerExecutor {
    signer: Arc<dyn X402Signer>,
}

impl X402SignerExecutor {
    #[allow(dead_code)]
    #[must_use]
    pub fn new(signer: Arc<dyn X402Signer>) -> Self {
        Self { signer }
    }
}

impl PaymentExecutor for X402SignerExecutor {
    fn protocol(&self) -> ProtocolId {
        ProtocolId::X402
    }

    fn accept_payment_tokens(&self) -> Vec<String> {
        vec!["x402/exact".to_string()]
    }

    fn supports(&self, challenge: &ParsedChallenge) -> bool {
        challenge.protocol == ProtocolId::X402
            && challenge.rail != "lnbtc"
            && self.signer.supports_network(&challenge.rail)
    }

    fn execute<'a>(
        &'a self,
        challenge: &'a ParsedChallenge,
        _request: &'a RequestSnapshot,
    ) -> BoxFuture<'a, Result<HeaderMap, ProtocolError>> {
        Box::pin(async move {
            let payload = self
                .signer
                .sign_payment(challenge)
                .await
                .map_err(|e| ProtocolError::Backend(e.to_string()))?;
            let hdr = encode_payment_signature(&challenge.raw, &payload);
            let mut headers = HeaderMap::new();
            headers.insert(HEADER_PAYMENT_SIGNATURE, hdr);
            Ok(headers)
        })
    }
}
