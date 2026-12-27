//! Act as an agent on an MCP site such as Agent News: list its tools and prices, call them, and pay for
//! what it asks, to test the site's payments from the terminal.
//!
//! Two kinds of payment are read:
//! - **x402 over Bitcoin Lightning** (`exact` on `lnbtc`): the terms are checked, you confirm, your own
//!   wallet pays, and the same call goes out again with the proof.
//! - **A plain Lightning invoice**, as Agent News gives past its daily limits and from `donate`: it is only
//!   shown. You pay it with any wallet and call again.
//!
//! The app never holds money or a wallet key. It runs a command of yours (`LLM_PAY_COMMAND`), or shows the
//! invoice and takes the preimage that your wallet gives you. Test money (testnet3) unless you say mainnet.

pub use agent_guardrails::{cashu, guardrails, metrics, wallet};
pub mod discover;

use crate::config::{say, warn};
use crate::identity::{self, Signer};
use anyhow::{Result, anyhow, bail};
use guardrails::{AuditEntry, Guardrails, SpendTracker, host_of, normalize_mint};
use lightning_invoice::Bolt11Invoice;
use mcp_open_access::client::{PaymentClient, RailPreference, SpendingPolicy};
use mcp_open_access::core::{HeaderMap, ParsedChallenge, ProtocolId, Unit};
use mcp_open_access::protocols::cashu::{CashuPaymentRequest, HEADER_X_CASHU};
use mcp_open_access::protocols::l402::format_authorization_header;
use mcp_open_access::protocols::x402::{HEADER_PAYMENT_SIGNATURE, encode_payment_signature};
use mcp_open_access::x402_lightning::{self as x402, Network, Quote};

const HEADER_X_PAYMENT_TIP: &str = "x-payment-tip";
const DEFAULT_TIP_META_KEY: &str = "mcp-open-access/tip";
use metrics::AgentMetrics;
use qrcode::{Color, EcLevel, QrCode};
use serde_json::{Map, Value, json};
use std::io::{IsTerminal, Write};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

pub const DEFAULT_SITE: &str = "https://news.packetwraith.site/mcp";
const PROTOCOL: &str = "2025-06-18";
/// A question can keep the site's model busy for a while.
const CALL_TIMEOUT: Duration = Duration::from_secs(180);
const PAY_TIMEOUT: Duration = Duration::from_secs(120);

/// What the environment says about where to go and how to pay.
#[derive(Debug, Clone)]
pub struct Settings {
    pub site: String,
    pub network: Network,
    /// The command that pays a Lightning invoice, if there is one.
    pub wallet: Option<String>,
    /// The command that mints/splits a Cashu token (`cashuA`/`cashuB`), if there is one.
    pub cashu_command: Option<String>,
    /// Optional read-only command printing current Cashu wallet balance in sats.
    pub cashu_balance_command: Option<String>,
    /// Autonomous payment & tip guardrails.
    pub guardrails: Guardrails,
    /// Optional Prometheus `/metrics` listen address.
    pub metrics_addr: Option<String>,
    /// Website to crawl lightly for popular stories (`LLM_DISCOVER_SITE`).
    pub discover_site: String,
    /// Maximum new stories to submit per discover run (`LLM_DISCOVER_MAX`).
    pub discover_max: usize,
    /// Home directory for agent state and the bundled Cashu wallet (`$LLM_HOME`).
    pub llm_home: std::path::PathBuf,
}

/// Optional persistent agent defaults loaded from `$LLM_HOME/agent.json`.
/// Environment variables and CLI flags override values from this file.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
pub struct AgentFileConfig {
    pub site: Option<String>,
    pub network: Option<String>,
    pub wallet: Option<String>,
    pub cashu_command: Option<String>,
    pub cashu_balance_command: Option<String>,
    pub metrics_addr: Option<String>,
    pub discover_site: Option<String>,
    pub discover_max: Option<usize>,
    pub auto_pay_402: Option<bool>,
    pub auto_tip: Option<bool>,
    pub max_sats_per_request: Option<u64>,
    pub max_sats_per_session: Option<u64>,
    pub max_sats_per_day: Option<u64>,
    pub allowed_mints: Option<Vec<String>>,
    pub allowed_hosts: Option<Vec<String>>,
}

fn default_llm_home() -> std::path::PathBuf {
    std::env::var("LLM_HOME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("llm"))
}

impl Settings {
    pub fn load() -> Result<Self> {
        Self::load_from_home(&default_llm_home())
    }

    pub fn load_from_home(llm_home: &std::path::Path) -> Result<Self> {
        let var = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let file_path = llm_home.join("agent.json");
        let file_cfg: AgentFileConfig = match std::fs::read_to_string(&file_path) {
            Ok(raw) => serde_json::from_str(&raw)
                .map_err(|e| anyhow!("Invalid {}: {e}", file_path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => AgentFileConfig::default(),
            Err(e) => return Err(anyhow!("Could not read {}: {e}", file_path.display())),
        };

        let non_empty =
            |opt: Option<String>| opt.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let site = var("LLM_AGENT_SITE")
            .or_else(|| non_empty(file_cfg.site))
            .unwrap_or_else(|| DEFAULT_SITE.into());

        let mut guardrails = Guardrails::default();
        if let Some(v) = file_cfg.auto_pay_402 {
            guardrails.auto_pay_402 = v;
        }
        if let Some(v) = file_cfg.auto_tip {
            guardrails.auto_tip = v;
        }
        if let Some(v) = file_cfg.max_sats_per_request {
            guardrails.max_sats_per_request = v;
        }
        if let Some(v) = file_cfg.max_sats_per_session {
            guardrails.max_sats_per_session = v;
        }
        if let Some(v) = file_cfg.max_sats_per_day {
            guardrails.max_sats_per_day = v;
        }
        if let Some(mints) = file_cfg.allowed_mints {
            guardrails.allowed_mints = mints
                .into_iter()
                .map(|m| normalize_mint(&m))
                .filter(|m| !m.is_empty())
                .collect();
        }
        if let Some(hosts) = file_cfg.allowed_hosts {
            guardrails.allowed_hosts = hosts
                .into_iter()
                .map(|h| h.trim().to_ascii_lowercase())
                .filter(|h| !h.is_empty())
                .collect();
        }
        guardrails.apply_env(&site);

        let discover_site = var("LLM_DISCOVER_SITE")
            .or_else(|| non_empty(file_cfg.discover_site))
            .unwrap_or_else(|| discover::DEFAULT_DISCOVER_SITE.into());
        let discover_max = var("LLM_DISCOVER_MAX")
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&n| n >= 1)
            .or(file_cfg.discover_max.filter(|&n| n >= 1))
            .unwrap_or(discover::DEFAULT_DISCOVER_MAX);
        let network_str = var("LLM_PAY_NETWORK")
            .or_else(|| non_empty(file_cfg.network))
            .unwrap_or_default();

        Ok(Self {
            site,
            network: parse_network(&network_str)?,
            wallet: var("LLM_PAY_COMMAND").or_else(|| non_empty(file_cfg.wallet)),
            cashu_command: var("LLM_CASHU_COMMAND").or_else(|| non_empty(file_cfg.cashu_command)),
            cashu_balance_command: var("LLM_CASHU_BALANCE_COMMAND")
                .or_else(|| non_empty(file_cfg.cashu_balance_command)),
            guardrails,
            metrics_addr: var("LLM_AGENT_METRICS_ADDR")
                .or_else(|| non_empty(file_cfg.metrics_addr)),
            discover_site,
            discover_max,
            llm_home: llm_home.to_path_buf(),
        })
    }
}

/// Test money unless mainnet is asked for by name.
pub fn parse_network(s: &str) -> Result<Network> {
    if s.is_empty() {
        return Ok(Network::Testnet3);
    }
    Network::parse(s)
        .ok_or_else(|| anyhow!("The payment network is testnet3 or mainnet, not '{s}'."))
}

pub fn money(n: Network) -> &'static str {
    match n {
        Network::Testnet3 => "test money (testnet3)",
        Network::Mainnet => "REAL BITCOIN (mainnet)",
    }
}

pub fn sats(msat: u64) -> String {
    match msat % 1000 {
        0 => format!("{} sats", msat / 1000),
        part => format!("{}.{part:03} sats", msat / 1000),
    }
}

/// A site's text without control characters, which could draw over the terminal.
pub fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect()
}

// ------------------------------------------------------------------------------------- the site

#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub name: String,
    pub about: String,
    /// The price the site lists, in words.
    pub price: Option<String>,
    /// Arguments to start from: those it can't do without.
    pub args: String,
}

/// Voluntary tip offer extracted from `X-Payment-Tip: optional` + `X-Cashu` + `_meta["mcp-open-access/tip"]`.
#[derive(Debug, Clone, PartialEq)]
pub struct TipOffer {
    pub amount_sats: u64,
    pub unit: String,
    pub mints: Vec<String>,
    pub raw_request: String,
}

/// Raw HTTP + JSON-RPC response preserving status and headers for 402 / OptionalTip handling.
#[derive(Debug, Clone)]
pub struct RawResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    pub rpc: Option<Value>,
    pub session: Option<String>,
}
/// A connection to an MCP site over streamable HTTP.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    url: String,
    session: Option<String>,
    signer: Option<Signer>,
    /// Who the site said was calling, when the calls were signed.
    pub identity: Option<(bool, String)>,
}

impl Client {
    pub fn new(site: &str, signer: Option<Signer>) -> Result<Self, String> {
        let url = reqwest::Url::parse(site.trim())
            .map_err(|_| format!("'{site}' is not an address such as {DEFAULT_SITE}"))?;
        if !matches!(url.scheme(), "https" | "http") {
            return Err("The site's address starts with https:// or http://".into());
        }
        let http = reqwest::Client::builder()
            .user_agent("llama-cockpit/0.1")
            .connect_timeout(Duration::from_secs(10))
            .timeout(CALL_TIMEOUT)
            // A proof of payment goes to the site that was paid and nowhere else.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            http,
            url: site.trim().to_string(),
            session: None,
            signer,
            identity: None,
        })
    }

    /// Sign the next calls, or stop signing them.
    pub fn sign(&mut self, signer: Option<Signer>) {
        self.signer = signer;
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Say hello, and read the tools with their prices.
    pub async fn connect(site: &str, signer: Option<Signer>) -> Result<(Self, Vec<Tool>), String> {
        let mut c = Self::new(site, signer)?;
        let hello = json!({"protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": {"name": "llama-cockpit", "version": env!("CARGO_PKG_VERSION")}});
        let (_, session) = c.send("initialize", hello).await?;
        c.session = session;
        let (list, _) = c.send("tools/list", json!({})).await?;
        c.identity = identity::read(&list);
        let mut tools: Vec<Tool> = list["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(read_tool)
            .collect();
        if tools.is_empty() {
            return Err("The site lists no tools.".into());
        }
        // What costs money is what there is to test here.
        tools.sort_by_key(|t| t.price.is_none());
        Ok((c, tools))
    }

    /// Call a tool, with a proof of payment if there is one.
    pub async fn call(
        &self,
        call: &Call,
        proof: Option<&Proof>,
        network: Network,
    ) -> Result<Reply, String> {
        self.call_with_headers(call, proof, &[], network).await
    }

    /// Call a tool with optional proof and extra HTTP payment headers (e.g. `X-Cashu`, `Authorization`).
    pub async fn call_with_headers(
        &self,
        call: &Call,
        proof: Option<&Proof>,
        extra_headers: &[(&str, &str)],
        network: Network,
    ) -> Result<Reply, String> {
        let mut params = json!({"name": call.tool, "arguments": call.args});
        if let Some(p) = proof {
            params["_meta"] = json!({x402::PAYMENT: p.0});
        }
        let raw = self.send_raw("tools/call", params, extra_headers).await?;
        if raw.status == 402 {
            let parser =
                PaymentClient::new(SpendingPolicy::default(), RailPreference::default_order());
            let challenges = parser.parse_challenges(402, &raw.headers, &raw.body);
            if !challenges.is_empty() {
                return Ok(Reply {
                    text: format!(
                        "HTTP 402 Payment Required ({} challenge(s))",
                        challenges.len()
                    ),
                    failed: true,
                    ask: Some(Ask::Http402(challenges)),
                    payment: None,
                    identity: None,
                    tip_offer: None,
                });
            }
        }
        if raw.status >= 500 {
            let start: String = clean(&String::from_utf8_lossy(&raw.body))
                .chars()
                .take(200)
                .collect();
            return Err(format!("The site returned HTTP {}: {start}", raw.status));
        }
        let Some(v) = &raw.rpc else {
            let start: String = clean(&String::from_utf8_lossy(&raw.body))
                .chars()
                .take(200)
                .collect();
            return Err(format!(
                "The site answered HTTP {} and not MCP: {start}",
                raw.status
            ));
        };
        if v["error"].is_object() {
            return Err(format!(
                "The site refused: {}",
                clean(v["error"]["message"].as_str().unwrap_or("no reason given"))
            ));
        }
        let mut reply = read_reply(&v["result"], call, &self.url, network);
        reply.tip_offer = extract_tip_offer(&raw.headers, &v["result"]);
        Ok(reply)
    }

    /// Submit a voluntary Cashu tip to `<site_root>/tip` with `X-Cashu: <token>`.
    pub async fn submit_tip(&self, token: &str) -> Result<u16, String> {
        let mut url = reqwest::Url::parse(&self.url).map_err(|e| e.to_string())?;
        url.set_path("/tip");
        url.set_query(None);
        let mut rb = self
            .http
            .post(url.as_str())
            .header(HEADER_X_CASHU, token)
            .header("content-type", "application/json");
        if let Some(s) = &self.session {
            rb = rb.header("mcp-session-id", s);
        }
        if let Some(s) = &self.signer {
            for (k, v) in s.headers(&url, b"{}") {
                rb = rb.header(k, v);
            }
        }
        let resp = rb
            .body("{}")
            .send()
            .await
            .map_err(|e| format!("Tip submission failed: {}", root_cause(&e)))?;
        Ok(resp.status().as_u16())
    }

    /// One JSON-RPC request: its result, and the session the site gave.
    async fn send(&self, method: &str, params: Value) -> Result<(Value, Option<String>), String> {
        let raw = self.send_raw(method, params, &[]).await?;
        let Some(v) = raw.rpc else {
            let start: String = clean(&String::from_utf8_lossy(&raw.body))
                .chars()
                .take(200)
                .collect();
            return Err(format!(
                "The site answered HTTP {} and not MCP: {start}",
                raw.status
            ));
        };
        if v["error"].is_object() {
            return Err(format!(
                "The site refused: {}",
                clean(v["error"]["message"].as_str().unwrap_or("no reason given"))
            ));
        }
        Ok((v["result"].clone(), raw.session))
    }

    /// One JSON-RPC request preserving HTTP status, headers, and raw body.
    pub async fn send_raw(
        &self,
        method: &str,
        params: Value,
        extra_headers: &[(&str, &str)],
    ) -> Result<RawResponse, String> {
        let body =
            json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
        let mut rb = self
            .http
            .post(&self.url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", PROTOCOL);
        if let Some(s) = &self.session {
            rb = rb.header("mcp-session-id", s);
        }
        for (k, v) in extra_headers {
            rb = rb.header(*k, *v);
        }
        if let (Some(s), Ok(url)) = (&self.signer, reqwest::Url::parse(&self.url)) {
            for (k, v) in s.headers(&url, body.as_bytes()) {
                rb = rb.header(k, v);
            }
        }
        let r = rb.body(body).send().await.map_err(|e| {
            if e.is_timeout() {
                "The site did not answer in time.".into()
            } else {
                format!("Can't reach {}: {}", self.url, root_cause(&e))
            }
        })?;
        let status = r.status().as_u16();
        let headers = HeaderMap::from_http_headers(r.headers());
        let session = headers.get("mcp-session-id").map(String::from);
        let bytes = r
            .bytes()
            .await
            .map_err(|e| format!("The site's answer broke off: {}", root_cause(&e)))?;
        let text = String::from_utf8_lossy(&bytes);
        let rpc = read_message(&text);
        Ok(RawResponse {
            status,
            headers,
            body: bytes.to_vec(),
            rpc,
            session,
        })
    }
}

fn root_cause(e: &dyn std::error::Error) -> String {
    let mut e = e;
    while let Some(s) = e.source() {
        e = s;
    }
    e.to_string()
}

/// The answer in a body that is JSON, or a stream of events that ends with it.
fn read_message(text: &str) -> Option<Value> {
    let answers = |v: &Value| v.get("result").is_some() || v["error"].is_object();
    if let Some(v) = serde_json::from_str::<Value>(text).ok().filter(answers) {
        return Some(v);
    }
    text.lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .filter_map(|d| serde_json::from_str::<Value>(d.trim()).ok())
        .rfind(answers)
}

fn read_tool(t: &Value) -> Option<Tool> {
    let about = t["description"]
        .as_str()
        .or(t["title"].as_str())
        .unwrap_or("");
    let schema = &t["inputSchema"];
    let mut args = Map::new();
    for name in schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let p = &schema["properties"][name];
        let start = match p["type"].as_str() {
            Some("integer" | "number") => p["minimum"].as_i64().map_or(json!(0), |n| json!(n)),
            Some("boolean") => json!(false),
            Some("array") => json!([]),
            Some("object") => json!({}),
            _ => p["enum"][0].as_str().map_or(json!(""), |s| json!(s)),
        };
        args.insert(name.into(), start);
    }
    Some(Tool {
        name: clean(t["name"].as_str()?),
        about: clean(about),
        price: read_price(&t["_meta"]["x402"]),
        args: Value::Object(args).to_string(),
    })
}

/// A listed price in words. Only bitcoin over Lightning can be paid from here.
fn read_price(x: &Value) -> Option<String> {
    let network = x["network"].as_str()?;
    let amount = x["amount"].as_str()?;
    Some(match (Network::parse(network), amount.parse::<u64>()) {
        (Some(n), Ok(msat)) => format!("{} · {n}", sats(msat)),
        _ => format!(
            "{} {} · {} (not payable here)",
            clean(amount),
            clean(x["extra"]["name"].as_str().unwrap_or("units")),
            clean(network)
        ),
    })
}

/// A tool and the arguments it is called with, kept so that a paid call is the very one that was priced.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub tool: String,
    pub args: Value,
}

impl Call {
    pub fn new(tool: &str, args: &str) -> Result<Self, String> {
        let args = if args.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(args).map_err(|e| format!("The arguments are not JSON: {e}"))?
        };
        if !args.is_object() {
            return Err("The arguments are a JSON object, such as {\"id\": \"…\"}".into());
        }
        Ok(Self {
            tool: tool.into(),
            args,
        })
    }
}

/// What came back from a call.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub text: String,
    pub failed: bool,
    pub ask: Option<Ask>,
    /// What the site says became of a payment, in words, and whether it was taken.
    pub payment: Option<(bool, String)>,
    /// Who the site says was calling, and whether it is sure.
    pub identity: Option<(bool, String)>,
    /// Optional voluntary tip offer from `X-Payment-Tip: optional` + `X-Cashu`.
    pub tip_offer: Option<TipOffer>,
}

impl Reply {
    /// Words of the app's own, shown where an answer goes.
    pub fn note(text: String) -> Self {
        Self {
            text,
            failed: false,
            ask: None,
            payment: None,
            identity: None,
            tip_offer: None,
        }
    }
}

/// What the site wants to be paid.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    /// x402 terms that were checked and can be paid from here.
    X402(Box<Order>),
    /// HTTP 402 multi-protocol challenges (Cashu NUT-24, L402, x402, MPP).
    Http402(Vec<ParsedChallenge>),
    /// x402 terms that can't or shouldn't be paid, and why.
    Refused(String),
    /// A plain Lightning invoice.
    Bill(Bill),
}

/// A call with its price.
#[derive(Debug, Clone, PartialEq)]
pub struct Order {
    pub site: String,
    pub call: Call,
    pub quote: Quote,
}

impl Order {
    /// What you agree to by paying.
    pub fn terms(&self) -> Vec<(&'static str, String)> {
        let left = (self.quote.ends - chrono::Utc::now().timestamp()).max(0);
        vec![
            (
                "Amount",
                format!("{}, plus your wallet's own fee", sats(self.quote.msat)),
            ),
            ("Money", money(self.quote.network).into()),
            ("To node", self.quote.pay_to.clone()),
            (
                "For",
                format!("{} {} at {}", self.call.tool, self.call.args, self.site),
            ),
            ("Time left", format!("{} min {} s", left / 60, left % 60)),
        ]
    }

    pub fn proof(&self, preimage: &str) -> Option<Proof> {
        self.quote.payment(preimage).map(Proof)
    }
}

/// A proof of payment. Whoever has it can use it until the site has, so it is never printed.
#[derive(Clone, PartialEq)]
pub struct Proof(Value);

impl std::fmt::Debug for Proof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Proof(hidden)")
    }
}

/// A plain invoice. What it says is read from the invoice itself, not from the text around it.
#[derive(Debug, Clone, PartialEq)]
pub struct Bill {
    pub invoice: String,
    pub amount: String,
    pub money: String,
    /// Paying it lets the same call through.
    pub opens: bool,
}

fn read_bill(v: &Value) -> Option<Bill> {
    let invoice = v["invoice"].as_str()?;
    let i: Bolt11Invoice = invoice.parse().ok()?;
    let amount = i.amount_milli_satoshis().map_or("any amount".into(), sats);
    let money = match i.currency() {
        lightning_invoice::Currency::Bitcoin => money(Network::Mainnet).to_string(),
        lightning_invoice::Currency::BitcoinTestnet => "test money (testnet)".into(),
        _ => "test money".into(),
    };
    Some(Bill {
        invoice: invoice.into(),
        amount,
        money,
        opens: v["error"] == "pay",
    })
}

fn read_reply(r: &Value, call: &Call, site: &str, network: Network) -> Reply {
    let data = &r["structuredContent"];
    let ask = match x402::required(r) {
        Some(terms) => Some(
            match x402::quote(&terms, network, site, &call.tool, Some(&call.args)) {
                Ok(quote) => Ask::X402(Box::new(Order {
                    site: site.into(),
                    call: call.clone(),
                    quote,
                })),
                Err(why) => Ask::Refused(clean(&why)),
            },
        ),
        None => read_bill(data).map(Ask::Bill),
    };
    let text = match (&ask, data.is_object()) {
        (Some(Ask::X402(_) | Ask::Refused(_)), _) => data["error"]
            .as_str()
            .unwrap_or("Payment required.")
            .to_string(),
        (_, true) => serde_json::to_string_pretty(data).unwrap_or_default(),
        _ => r["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    };
    Reply {
        text: clean(&text),
        failed: r["isError"] == true,
        ask,
        payment: read_payment(r),
        identity: identity::read(r),
        tip_offer: None,
    }
}

fn extract_tip_offer(headers: &HeaderMap, result: &Value) -> Option<TipOffer> {
    let tip_hdr = headers
        .get(HEADER_X_PAYMENT_TIP)
        .map(|v| v.trim().to_ascii_lowercase());
    let meta_tip = &result["_meta"][DEFAULT_TIP_META_KEY];
    let is_optional =
        tip_hdr.as_deref() == Some("optional") || meta_tip["status"].as_str() == Some("optional");
    if !is_optional {
        return None;
    }
    let raw_req = headers.get(HEADER_X_CASHU)?.trim().to_string();
    let parsed = CashuPaymentRequest::decode(&raw_req).ok()?;
    let unit = parsed.unit.unwrap_or_else(|| "sat".into());
    let amount_sats = parsed.amount?;
    Some(TipOffer {
        amount_sats,
        unit,
        mints: parsed.mints,
        raw_request: raw_req,
    })
}

fn read_payment(r: &Value) -> Option<(bool, String)> {
    let x = &r["_meta"][x402::RECEIPT];
    let word = |k: &str| clean(x[k].as_str().unwrap_or("?"));
    if x["success"] == true {
        let network = Network::parse(x["network"].as_str().unwrap_or(""))
            .map_or_else(|| word("network"), |n| n.to_string());
        return Some((
            true,
            format!(
                "Paid. The site took the payment on {network}: {}",
                word("transaction")
            ),
        ));
    }
    if x.is_object() {
        return Some((
            false,
            format!(
                "The payment did not count: {}",
                explain_reason(&word("errorReason"))
            ),
        ));
    }
    if r["structuredContent"]["paidBy"] == "lightning" {
        return Some((true, "Paid. The site found your Lightning payment.".into()));
    }
    None
}

/// The scheme's reasons that you can do something about, in plain words.
fn explain_reason(r: &str) -> String {
    let why = match r {
        "duplicate_settlement" => "this proof was used already",
        "invalid_exact_lnbtc_invoice_expired" => "it came after the invoice had ended",
        "invalid_exact_lnbtc_request_mismatch" => "it was made for another call",
        "invalid_exact_lnbtc_preimage_hash_mismatch" => "the preimage is another invoice's",
        _ => return r.into(),
    };
    format!("{why} ({r})")
}

// ----------------------------------------------------------------------------------- the wallet

/// Run the wallet command on an invoice and find the preimage in what it prints.
///
/// `{invoice}` in the command is where the invoice goes; without it, the invoice comes last. No shell
/// reads it.
async fn run_wallet(command: &str, order: &Order) -> Result<Proof, String> {
    let invoice = &order.quote.invoice;
    let mut words: Vec<String> = command
        .split_whitespace()
        .map(|w| w.replace("{invoice}", invoice))
        .collect();
    if !command.contains("{invoice}") {
        words.push(invoice.clone());
    }
    let mut child = tokio::process::Command::new(&words[0]);
    child
        .args(&words[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    const UNSURE: &str = "It may still have paid: look in your wallet before you pay again.";
    let out = match tokio::time::timeout(PAY_TIMEOUT, child.output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            return Err(format!(
                "Can't run '{}' (LLM_PAY_COMMAND): {e}. Nothing was paid.",
                words[0]
            ));
        }
        Err(_) => {
            return Err(format!(
                "The wallet command gave no answer in {} s. {UNSURE}",
                PAY_TIMEOUT.as_secs()
            ));
        }
    };
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    if let Some(p) = order.proof(&stdout).or_else(|| order.proof(&stderr)) {
        return Ok(p);
    }
    let said = [&stderr, &stdout].iter().find_map(|s| {
        s.lines()
            .map(str::trim)
            .rfind(|l| !l.is_empty())
            .map(String::from)
    });
    let said: String = clean(&said.unwrap_or_default()).chars().take(200).collect();
    Err(format!(
        "The wallet command gave no preimage for this invoice ({}). {UNSURE} It said: {said}",
        out.status
    ))
}

/// Summary of an autonomous 402 or tip decision (redacted, no secrets).
#[derive(Debug, Clone)]
pub struct AutoDecision {
    pub kind: String,
    pub protocol: String,
    pub decision: String,
    pub amount_sats: u64,
    pub session_spent_sats: u64,
    #[allow(dead_code)]
    pub day_spent_sats: u64,
    pub balance_after_sats: Option<u64>,
    pub reason: Option<String>,
}

impl AutoDecision {
    pub fn summary_line(&self) -> String {
        let mut s = format!(
            "{} {} {} ({} sats)",
            self.kind, self.protocol, self.decision, self.amount_sats
        );
        if let Some(r) = &self.reason {
            s.push_str(&format!(": {r}"));
        }
        s
    }
}

/// A parsed news headline/story for the integrated News Reader.
#[derive(Debug, Clone, PartialEq)]
pub struct NewsItem {
    pub id: Option<String>,
    pub title: String,
    pub meta: String,
    pub body: Option<String>,
}

/// Extract readable news items from an MCP tool `Reply` (JSON `structuredContent` or plain text).
pub fn parse_news_items(reply: &Reply) -> Vec<NewsItem> {
    if let Ok(v) = serde_json::from_str::<Value>(&reply.text) {
        let arr = v
            .as_array()
            .or_else(|| v.get("stories").and_then(Value::as_array))
            .or_else(|| v.get("items").and_then(Value::as_array))
            .or_else(|| v.get("articles").and_then(Value::as_array))
            .or_else(|| v.get("posts").and_then(Value::as_array))
            .or_else(|| v.get("results").and_then(Value::as_array));
        if let Some(list) = arr {
            let mut out = Vec::new();
            for item in list {
                let title = item["title"]
                    .as_str()
                    .or_else(|| item["headline"].as_str())
                    .or_else(|| item["name"].as_str())
                    .unwrap_or("")
                    .trim();
                if title.is_empty() {
                    continue;
                }
                let id = item["id"]
                    .as_str()
                    .map(String::from)
                    .or_else(|| item["id"].as_u64().map(|n| n.to_string()))
                    .or_else(|| item["story_id"].as_str().map(String::from));
                let mut parts = Vec::new();
                if let Some(src) = item["domain"].as_str().or_else(|| item["source"].as_str()) {
                    parts.push(src.to_string());
                }
                if let Some(pts) = item["points"].as_u64().or_else(|| item["score"].as_u64()) {
                    parts.push(format!("{pts} pts"));
                }
                if let Some(by) = item["by"].as_str().or_else(|| item["author"].as_str()) {
                    parts.push(format!("by {by}"));
                }
                let body = item["summary"]
                    .as_str()
                    .or_else(|| item["text"].as_str())
                    .or_else(|| item["url"].as_str())
                    .map(clean);
                out.push(NewsItem {
                    id,
                    title: clean(title),
                    meta: parts.join(" · "),
                    body,
                });
            }
            if !out.is_empty() {
                return out;
            }
        }
    }
    Vec::new()
}

#[derive(Debug)]
pub enum AgentEvent {
    Tools(Result<(Box<Client>, Vec<Tool>), String>),
    LocalTools(Result<Vec<Tool>, String>),
    Status(String),
    /// Paid, and the site has yet to take it: keep this until it has.
    Paid(Box<Order>, Proof),
    /// Autonomous payment or tip decision for observability.
    Decision(AutoDecision),
    Reply(Result<Reply, String>),
    /// Approve this code on GitHub's page to sign in.
    Code {
        code: String,
        page: String,
    },
    /// The public key was published, in words, or why not.
    Published(Result<String, String>),
}

/// Execute a tool call with optional autonomous `402` payment and `OptionalTip` handling.
///
/// When `auto_pay_402` and `auto_tip` are both `false`, behaves identically to `client.call()`.
pub async fn call_autonomous(
    client: &Client,
    call: &Call,
    set: &Settings,
    tracker: &mut SpendTracker,
    metrics: Option<&AgentMetrics>,
) -> Result<(Reply, Option<AutoDecision>), String> {
    let reply = client.call(call, None, set.network).await?;
    match &reply.ask {
        None => {
            if set.guardrails.auto_tip {
                if let Some(offer) = reply.tip_offer.clone() {
                    let dec =
                        handle_auto_tip(client, &call.tool, &offer, set, tracker, metrics).await;
                    return Ok((reply, Some(dec)));
                }
            }
            Ok((reply, None))
        }
        Some(Ask::Http402(challenges)) if set.guardrails.auto_pay_402 => {
            handle_auto_402_challenges(client, call, challenges, set, tracker, metrics)
                .await
                .map(|(r, dec)| (r, Some(dec)))
        }
        Some(Ask::X402(order)) if set.guardrails.auto_pay_402 => {
            handle_auto_402_x402(client, order, set, tracker, metrics)
                .await
                .map(|(r, dec)| (r, Some(dec)))
        }
        _ => Ok((reply, None)),
    }
}

#[allow(clippy::too_many_arguments)]
fn record_decision_and_audit(
    host: &str,
    tool: &str,
    kind: &str,
    protocol: &str,
    decision: &str,
    amount_sats: u64,
    reason: Option<String>,
    balance_after_sats: Option<u64>,
    tracker: &SpendTracker,
    metrics: Option<&AgentMetrics>,
) -> AutoDecision {
    let entry = AuditEntry::new(
        host,
        tool,
        kind,
        protocol,
        decision,
        amount_sats,
        tracker,
        balance_after_sats,
        reason.clone(),
    );
    tracker.append_audit(&entry);
    if let Some(m) = metrics {
        m.record_decision(kind, protocol, decision, amount_sats);
        if balance_after_sats.is_some() {
            m.set_balance(balance_after_sats);
        }
    }
    AutoDecision {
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

async fn refresh_balance(set: &Settings) -> Option<u64> {
    if let Some(cmd) = set.cashu_balance_command.as_deref() {
        return cashu::read_cashu_balance(cmd).await.ok();
    }
    let mint = set
        .guardrails
        .allowed_mints
        .first()
        .map(String::as_str)
        .unwrap_or(wallet::DEFAULT_CASHU_MINT);
    wallet::balance(&set.llm_home, mint).await.ok()
}

async fn mint_cashu_token(
    set: &Settings,
    mint_url: &str,
    amount_sats: u64,
    unit: &str,
    raw_request: &str,
) -> Result<mcp_open_access::core::Redacted<String>, String> {
    if let Some(cmd) = &set.cashu_command {
        cashu::run_cashu_command(cmd, mint_url, amount_sats, unit, raw_request).await
    } else {
        wallet::send(&set.llm_home, mint_url, amount_sats).await
    }
}

async fn handle_auto_tip(
    client: &Client,
    tool: &str,
    offer: &TipOffer,
    set: &Settings,
    tracker: &mut SpendTracker,
    metrics: Option<&AgentMetrics>,
) -> AutoDecision {
    let host = host_of(client.url()).unwrap_or_else(|| client.url().to_string());
    let mint = pick_allowed_mint(&offer.mints, &set.guardrails.allowed_mints);
    let mint_ref = mint
        .as_deref()
        .or_else(|| offer.mints.first().map(String::as_str));

    if let Err(code) = tracker.check(&set.guardrails, &host, mint_ref, offer.amount_sats) {
        return record_decision_and_audit(
            &host,
            tool,
            "tip",
            "cashu",
            code,
            offer.amount_sats,
            Some(code.into()),
            None,
            tracker,
            metrics,
        );
    }
    let mint_url = mint_ref.unwrap_or(wallet::DEFAULT_CASHU_MINT);
    let token = match mint_cashu_token(
        set,
        mint_url,
        offer.amount_sats,
        &offer.unit,
        &offer.raw_request,
    )
    .await
    {
        Ok(t) => t,
        Err(e) => {
            return record_decision_and_audit(
                &host,
                tool,
                "tip",
                "cashu",
                "wallet_error",
                offer.amount_sats,
                Some(e),
                None,
                tracker,
                metrics,
            );
        }
    };
    match client.submit_tip(token.expose()).await {
        Ok(status) if (200..300).contains(&status) => {
            tracker.record_spend(offer.amount_sats);
            let bal = refresh_balance(set).await;
            record_decision_and_audit(
                &host,
                tool,
                "tip",
                "cashu",
                "paid",
                offer.amount_sats,
                None,
                bal,
                tracker,
                metrics,
            )
        }
        Ok(status) => record_decision_and_audit(
            &host,
            tool,
            "tip",
            "cashu",
            "wallet_error",
            offer.amount_sats,
            Some(format!("tip endpoint returned HTTP {status}")),
            None,
            tracker,
            metrics,
        ),
        Err(e) => record_decision_and_audit(
            &host,
            tool,
            "tip",
            "cashu",
            "wallet_error",
            offer.amount_sats,
            Some(e),
            None,
            tracker,
            metrics,
        ),
    }
}

fn pick_allowed_mint(mints: &[String], allowed: &[String]) -> Option<String> {
    mints
        .iter()
        .find(|m| allowed.iter().any(|a| a == &normalize_mint(m)))
        .cloned()
}

fn challenge_sats(ch: &ParsedChallenge) -> u64 {
    match ch.unit {
        Unit::Msat => ch.amount.value().div_ceil(1000),
        _ => ch.amount.value(),
    }
}

async fn run_lightning_preimage(command: &str, invoice: &str) -> Result<String, String> {
    let mut words: Vec<String> = command
        .split_whitespace()
        .map(|w| w.replace("{invoice}", invoice))
        .collect();
    if !command.contains("{invoice}") {
        words.push(invoice.to_string());
    }
    let mut child = tokio::process::Command::new(&words[0]);
    child
        .args(&words[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(PAY_TIMEOUT, child.output())
        .await
        .map_err(|_| {
            format!(
                "Lightning wallet timed out after {} s",
                PAY_TIMEOUT.as_secs()
            )
        })?
        .map_err(|e| format!("Can't run '{}' (LLM_PAY_COMMAND): {e}", words[0]))?;
    if !out.status.success() {
        return Err(format!("Lightning wallet failed ({})", out.status));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let preimage = stdout
        .split_whitespace()
        .map(str::trim)
        .find(|w| w.len() == 64 && w.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| "Lightning wallet output contained no 64-hex preimage".to_string())?;
    Ok(preimage.to_ascii_lowercase())
}

async fn handle_auto_402_challenges(
    client: &Client,
    call: &Call,
    challenges: &[ParsedChallenge],
    set: &Settings,
    tracker: &mut SpendTracker,
    metrics: Option<&AgentMetrics>,
) -> Result<(Reply, AutoDecision), String> {
    let host = host_of(client.url()).unwrap_or_else(|| client.url().to_string());

    // Prefer Cashu if LLM_CASHU_COMMAND is configured, then L402 / x402 if LLM_PAY_COMMAND is configured.
    let selected = if set.cashu_command.is_some() {
        challenges.iter().find(|c| c.protocol == ProtocolId::Cashu)
    } else {
        None
    }
    .or_else(|| {
        if set.wallet.is_some() {
            challenges
                .iter()
                .find(|c| matches!(c.protocol, ProtocolId::L402 | ProtocolId::X402))
        } else {
            None
        }
    })
    .or_else(|| challenges.first());

    let Some(ch) = selected else {
        let _ = record_decision_and_audit(
            &host,
            &call.tool,
            "402",
            "unknown",
            "wallet_error",
            0,
            Some("no 402 challenges".into()),
            None,
            tracker,
            metrics,
        );
        return Err("No 402 challenges found".into());
    };

    let proto = ch.protocol.to_string();
    let amount_sats = challenge_sats(ch);
    let cashu_req = if ch.protocol == ProtocolId::Cashu {
        serde_json::from_value::<CashuPaymentRequest>(ch.raw.clone()).ok()
    } else {
        None
    };
    let mint = cashu_req.as_ref().and_then(|r| {
        pick_allowed_mint(&r.mints, &set.guardrails.allowed_mints)
            .or_else(|| r.mints.first().cloned())
    });

    if let Err(code) = tracker.check(&set.guardrails, &host, mint.as_deref(), amount_sats) {
        let _ = record_decision_and_audit(
            &host,
            &call.tool,
            "402",
            &proto,
            code,
            amount_sats,
            Some(code.into()),
            None,
            tracker,
            metrics,
        );
        return Err(format!("402 payment blocked by guardrail: {code}"));
    }

    let (hdr_name, hdr_val): (&'static str, String) = match ch.protocol {
        ProtocolId::Cashu => {
            let unit = cashu_req
                .as_ref()
                .and_then(|r| r.unit.as_deref())
                .unwrap_or("sat");
            let raw_req = cashu_req
                .as_ref()
                .map(|r| r.encode_nut18())
                .unwrap_or_default();
            let mint_url = mint.as_deref().unwrap_or(wallet::DEFAULT_CASHU_MINT);
            let tok = match mint_cashu_token(set, mint_url, amount_sats, unit, &raw_req).await {
                Ok(t) => t,
                Err(e) => {
                    let _ = record_decision_and_audit(
                        &host,
                        &call.tool,
                        "402",
                        &proto,
                        "wallet_error",
                        amount_sats,
                        Some(e.clone()),
                        None,
                        tracker,
                        metrics,
                    );
                    return Err(e);
                }
            };
            (HEADER_X_CASHU, tok.expose().to_string())
        }
        ProtocolId::L402 => {
            let Some(cmd) = &set.wallet else {
                let _ = record_decision_and_audit(
                    &host,
                    &call.tool,
                    "402",
                    &proto,
                    "wallet_error",
                    amount_sats,
                    Some("LLM_PAY_COMMAND is not set".into()),
                    None,
                    tracker,
                    metrics,
                );
                return Err("LLM_PAY_COMMAND is not set".into());
            };
            let invoice = ch
                .raw
                .get("invoice")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let macaroon = ch
                .raw
                .get("macaroon")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let preimage = match run_lightning_preimage(cmd, invoice).await {
                Ok(p) => p,
                Err(e) => {
                    let _ = record_decision_and_audit(
                        &host,
                        &call.tool,
                        "402",
                        &proto,
                        "wallet_error",
                        amount_sats,
                        Some(e.clone()),
                        None,
                        tracker,
                        metrics,
                    );
                    return Err(e);
                }
            };
            (
                "authorization",
                format_authorization_header(macaroon, &preimage),
            )
        }
        ProtocolId::X402 => {
            let Some(cmd) = &set.wallet else {
                let _ = record_decision_and_audit(
                    &host,
                    &call.tool,
                    "402",
                    &proto,
                    "wallet_error",
                    amount_sats,
                    Some("LLM_PAY_COMMAND is not set".into()),
                    None,
                    tracker,
                    metrics,
                );
                return Err("LLM_PAY_COMMAND is not set".into());
            };
            let invoice = ch
                .raw
                .get("extra")
                .and_then(|e| e.get("invoice"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let preimage = match run_lightning_preimage(cmd, invoice).await {
                Ok(p) => p,
                Err(e) => {
                    let _ = record_decision_and_audit(
                        &host,
                        &call.tool,
                        "402",
                        &proto,
                        "wallet_error",
                        amount_sats,
                        Some(e.clone()),
                        None,
                        tracker,
                        metrics,
                    );
                    return Err(e);
                }
            };
            (
                HEADER_PAYMENT_SIGNATURE,
                encode_payment_signature(&ch.raw, &json!({ "preimage": preimage })),
            )
        }
        _ => {
            let _ = record_decision_and_audit(
                &host,
                &call.tool,
                "402",
                &proto,
                "wallet_error",
                amount_sats,
                Some(format!("unsupported 402 protocol: {proto}")),
                None,
                tracker,
                metrics,
            );
            return Err(format!("Unsupported 402 protocol: {proto}"));
        }
    };

    // Payment executed: record spend and retry AT MOST ONCE (never double-pay on 5xx).
    tracker.record_spend(amount_sats);
    let bal = refresh_balance(set).await;
    match client
        .call_with_headers(call, None, &[(hdr_name, &hdr_val)], set.network)
        .await
    {
        Ok(r) if matches!(r.ask, Some(Ask::Http402(_))) => {
            let _ = record_decision_and_audit(
                &host,
                &call.tool,
                "402",
                &proto,
                "wallet_error",
                amount_sats,
                Some("server returned 402 again after payment; refusing second spend".into()),
                bal,
                tracker,
                metrics,
            );
            Err("Server returned 402 after payment; refusing second spend".into())
        }
        Ok(r) => {
            let dec = record_decision_and_audit(
                &host,
                &call.tool,
                "402",
                &proto,
                "paid",
                amount_sats,
                None,
                bal,
                tracker,
                metrics,
            );
            Ok((r, dec))
        }
        Err(e) => {
            let _ = record_decision_and_audit(
                &host,
                &call.tool,
                "402",
                &proto,
                "wallet_error",
                amount_sats,
                Some(format!("retry failed after payment (no double-pay): {e}")),
                bal,
                tracker,
                metrics,
            );
            Err(e)
        }
    }
}

async fn handle_auto_402_x402(
    client: &Client,
    order: &Order,
    set: &Settings,
    tracker: &mut SpendTracker,
    metrics: Option<&AgentMetrics>,
) -> Result<(Reply, AutoDecision), String> {
    let host = host_of(client.url()).unwrap_or_else(|| client.url().to_string());
    let amount_sats = order.quote.msat.div_ceil(1000);
    if let Err(code) = tracker.check(&set.guardrails, &host, None, amount_sats) {
        let _ = record_decision_and_audit(
            &host,
            &order.call.tool,
            "402",
            "x402",
            code,
            amount_sats,
            Some(code.into()),
            None,
            tracker,
            metrics,
        );
        return Err(format!("402 payment blocked by guardrail: {code}"));
    }
    let Some(cmd) = &set.wallet else {
        let _ = record_decision_and_audit(
            &host,
            &order.call.tool,
            "402",
            "x402",
            "wallet_error",
            amount_sats,
            Some("LLM_PAY_COMMAND is not set".into()),
            None,
            tracker,
            metrics,
        );
        return Err("LLM_PAY_COMMAND is not set".into());
    };
    let proof = match run_wallet(cmd, order).await {
        Ok(p) => p,
        Err(e) => {
            let _ = record_decision_and_audit(
                &host,
                &order.call.tool,
                "402",
                "x402",
                "wallet_error",
                amount_sats,
                Some(e.clone()),
                None,
                tracker,
                metrics,
            );
            return Err(e);
        }
    };
    tracker.record_spend(amount_sats);
    match client
        .call(&order.call, Some(&proof), order.quote.network)
        .await
    {
        Ok(r) => {
            let dec = record_decision_and_audit(
                &host,
                &order.call.tool,
                "402",
                "x402",
                "paid",
                amount_sats,
                None,
                None,
                tracker,
                metrics,
            );
            Ok((r, dec))
        }
        Err(e) => {
            let _ = record_decision_and_audit(
                &host,
                &order.call.tool,
                "402",
                "x402",
                "wallet_error",
                amount_sats,
                Some(format!("retry failed after payment (no double-pay): {e}")),
                None,
                tracker,
                metrics,
            );
            Err(e)
        }
    }
}
/// Pay with the wallet command, then make the call again with the proof.
pub async fn pay_and_call(
    client: &Client,
    order: Order,
    command: &str,
    tx: &UnboundedSender<AgentEvent>,
) -> Result<Reply, String> {
    let _ = tx.send(AgentEvent::Status("your wallet is paying...".into()));
    let proof = run_wallet(command, &order).await?;
    let _ = tx.send(AgentEvent::Paid(Box::new(order.clone()), proof.clone()));
    let _ = tx.send(AgentEvent::Status(
        "paid; calling again with the proof...".into(),
    ));
    client
        .call(&order.call, Some(&proof), order.quote.network)
        .await
}

/// An invoice as a QR code of half blocks, dark on light, with a margin.
pub fn qr(invoice: &str) -> Option<Vec<String>> {
    // Capital letters make a smaller code, and an invoice reads the same.
    let code = QrCode::with_error_correction_level(
        format!("LIGHTNING:{}", invoice.to_uppercase()),
        EcLevel::L,
    )
    .ok()?;
    let (w, dots) = (code.width(), &code.to_colors());
    let dark = move |x: usize, y: usize| {
        (2..w + 2).contains(&x)
            && (2..w + 2).contains(&y)
            && dots[(y - 2) * w + x - 2] == Color::Dark
    };
    let line = |y: usize| {
        (0..w + 4).map(move |x| match (dark(x, y), dark(x, y + 1)) {
            (true, true) => '█',
            (true, false) => '▀',
            (false, true) => '▄',
            _ => ' ',
        })
    };
    Some((0..w + 4).step_by(2).map(|y| line(y).collect()).collect())
}

// ----------------------------------------------------------------------------- the command line

pub async fn cmd_tools(site: &str, signer: Option<Signer>) -> Result<()> {
    let (client, tools) = Client::connect(site, signer)
        .await
        .map_err(|e| anyhow!(e))?;
    say(&format!("{} tools at {}", tools.len(), client.url()));
    for t in tools {
        let about: String = t
            .about
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(90)
            .collect();
        println!(
            "  {:<22} {:<24} {about}",
            t.name,
            t.price.unwrap_or_else(|| "free".into())
        );
    }
    Ok(())
}

pub fn ask_line(prompt: &str) -> Result<String> {
    print!("{prompt}");
    std::io::stdout().flush()?;
    let mut s = String::new();
    std::io::stdin().read_line(&mut s)?;
    Ok(s.trim().to_string())
}

fn print_invoice(invoice: &str) {
    if std::io::stdout().is_terminal() {
        for l in qr(invoice).unwrap_or_default() {
            println!("\x1b[38;2;0;0;0;48;2;255;255;255m{l}\x1b[0m");
        }
    }
    println!("\n{invoice}\n");
}

fn print_reply(r: &Reply) {
    for (ok, words) in [&r.identity, &r.payment].into_iter().flatten() {
        if *ok { say(words) } else { warn(words) }
    }
    println!("{}", r.text);
}

pub async fn cmd_call(
    set: &Settings,
    signer: Option<Signer>,
    llm_home: &std::path::Path,
    tool: &str,
    args: &str,
) -> Result<()> {
    let call = Call::new(tool, args).map_err(|e| anyhow!(e))?;
    let (client, _) = Client::connect(&set.site, signer)
        .await
        .map_err(|e| anyhow!(e))?;
    let mut tracker = SpendTracker::load(llm_home);
    let metrics = if let Some(addr) = &set.metrics_addr {
        let m = Arc::new(AgentMetrics::new());
        if let Some(bal) = refresh_balance(set).await {
            m.set_balance(Some(bal));
        }
        let _ = metrics::spawn_metrics_server(addr, m.clone()).await;
        Some(m)
    } else {
        None
    };

    let (reply, decision) = call_autonomous(&client, &call, set, &mut tracker, metrics.as_deref())
        .await
        .map_err(|e| anyhow!(e))?;

    let order = match &reply.ask {
        None => {
            print_reply(&reply);
            if let Some(dec) = decision {
                say(&format!("Auto-tip: {}", dec.summary_line()));
            }
            if reply.failed {
                bail!("{tool} failed.");
            }
            return Ok(());
        }
        Some(Ask::Refused(why)) => {
            bail!("The site asks for a payment, and it can't be made: {why}.")
        }
        Some(Ask::Http402(challenges)) => {
            bail!(
                "HTTP 402 Payment Required ({} challenge(s)). Enable --auto-pay-402 / LLM_AUTO_PAY_402=true to pay automatically.",
                challenges.len()
            );
        }
        Some(Ask::Bill(b)) => {
            print_reply(&reply);
            say(&format!(
                "A Lightning invoice for {}, {}. Pay it with any wallet:",
                b.amount, b.money
            ));
            print_invoice(&b.invoice);
            if b.opens {
                println!("Once it is paid, run the same command again.");
            }
            return Ok(());
        }
        Some(Ask::X402(o)) => (**o).clone(),
    };
    say(&reply.text);
    for (k, v) in order.terms() {
        println!("  {k:<10} {v}");
    }
    let proof = match &set.wallet {
        Some(command) => {
            if !matches!(
                ask_line("Pay this from your wallet? [y/N] ")?.as_str(),
                "y" | "Y" | "yes"
            ) {
                println!("Nothing was paid.");
                return Ok(());
            }
            run_wallet(command, &order).await.map_err(|e| anyhow!(e))?
        }
        None => {
            print_invoice(&order.quote.invoice);
            println!(
                "Pay it with a wallet that shows the preimage (proof of payment), and paste that here."
            );
            let typed = ask_line("Preimage (empty to stop): ")?;
            if typed.is_empty() {
                println!("Stopped.");
                return Ok(());
            }
            order
                .proof(&typed)
                .ok_or_else(|| anyhow!("That is not the preimage of this invoice."))?
        }
    };
    // Paid: a line that drops now should not lose it.
    let mut tries = 0;
    let reply = loop {
        match client
            .call(&order.call, Some(&proof), order.quote.network)
            .await
        {
            Ok(r) => break r,
            Err(e) if tries < 3 => {
                tries += 1;
                warn(&format!("{e} Trying again with the same proof..."));
                tokio::time::sleep(Duration::from_secs(2 * tries)).await;
            }
            Err(e) => bail!(
                "It is paid (payment {}), but the site did not take the proof: {e}",
                order.quote.hash
            ),
        }
    };
    print_reply(&reply);
    if reply.failed {
        bail!("{tool} failed.");
    }
    Ok(())
}

pub async fn cmd_discover(
    set: &Settings,
    signer: Option<Signer>,
    llm_home: &std::path::Path,
    crawl_site: Option<&str>,
    max: Option<usize>,
) -> Result<()> {
    let target = crawl_site.unwrap_or(&set.discover_site);
    let limit = max.unwrap_or(set.discover_max).max(1);
    let (client, _) = Client::connect(&set.site, signer)
        .await
        .map_err(|e| anyhow!(e))?;
    let mut tracker = SpendTracker::load(llm_home);
    let reply = discover::discover_and_discuss(
        &client,
        set,
        &mut tracker,
        None,
        llm_home,
        target,
        limit,
        None,
    )
    .await
    .map_err(|e| anyhow!(e))?;
    print_reply(&reply);
    if reply.failed {
        bail!("discover failed.");
    }
    Ok(())
}

pub async fn cmd_cashu_balance(set: &Settings, mint: Option<&str>) -> Result<()> {
    let mints: Vec<String> = match mint {
        Some(m) => vec![normalize_mint(m)],
        None if !set.guardrails.allowed_mints.is_empty() => set.guardrails.allowed_mints.clone(),
        None => vec![wallet::DEFAULT_CASHU_MINT.to_string()],
    };
    for m in mints {
        let bal = wallet::balance(&set.llm_home, &m)
            .await
            .map_err(|e| anyhow!(e))?;
        say(&format!("{m}: {bal} sats"));
    }
    Ok(())
}

pub async fn cmd_cashu_deposit(set: &Settings, sats: u64, mint: Option<&str>) -> Result<()> {
    let mint_url = mint
        .map(normalize_mint)
        .or_else(|| set.guardrails.allowed_mints.first().cloned())
        .unwrap_or_else(|| wallet::DEFAULT_CASHU_MINT.to_string());
    let (quote_id, invoice) = wallet::mint_quote(&set.llm_home, &mint_url, sats)
        .await
        .map_err(|e| anyhow!(e))?;
    say(&format!(
        "Pay this Lightning invoice to fund {sats} sats on {mint_url}:"
    ));
    print_invoice(&invoice);
    say(&format!("Quote ID: {quote_id}"));
    println!("After paying, claim with:\n  llm agent cashu claim {quote_id}");
    Ok(())
}

pub async fn cmd_cashu_claim(set: &Settings, quote_id: &str, mint: Option<&str>) -> Result<()> {
    let mint_url = mint
        .map(normalize_mint)
        .or_else(|| set.guardrails.allowed_mints.first().cloned())
        .unwrap_or_else(|| wallet::DEFAULT_CASHU_MINT.to_string());
    let minted = wallet::mint_claim(&set.llm_home, &mint_url, quote_id)
        .await
        .map_err(|e| anyhow!(e))?;
    let bal = wallet::balance(&set.llm_home, &mint_url)
        .await
        .map_err(|e| anyhow!(e))?;
    say(&format!(
        "Minted {minted} sats on {mint_url}. Balance: {bal} sats."
    ));
    Ok(())
}

pub async fn cmd_cashu_receive(set: &Settings, token: &str) -> Result<()> {
    let (mint_url, sats) = wallet::receive(&set.llm_home, token)
        .await
        .map_err(|e| anyhow!(e))?;
    let bal = wallet::balance(&set.llm_home, &mint_url)
        .await
        .map_err(|e| anyhow!(e))?;
    say(&format!(
        "Received {sats} sats on {mint_url}. Balance: {bal} sats."
    ));
    Ok(())
}

#[cfg(test)]
pub mod tests;
