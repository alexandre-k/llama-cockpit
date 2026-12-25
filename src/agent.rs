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

use crate::config::{say, warn};
use crate::identity::{self, Signer};
use anyhow::{anyhow, bail, Result};
use lightning_invoice::Bolt11Invoice;
use mcp_open_access::x402_lightning::{self as x402, Network, Quote};
use qrcode::{Color, EcLevel, QrCode};
use serde_json::{json, Map, Value};
use std::io::{IsTerminal, Write};
use std::process::Stdio;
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
    /// The command that pays an invoice, if there is one.
    pub wallet: Option<String>,
}

impl Settings {
    pub fn load() -> Result<Self> {
        let var = |k: &str| std::env::var(k).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        Ok(Self {
            site: var("LLM_AGENT_SITE").unwrap_or_else(|| DEFAULT_SITE.into()),
            network: parse_network(&var("LLM_PAY_NETWORK").unwrap_or_default())?,
            wallet: var("LLM_PAY_COMMAND"),
        })
    }
}

/// Test money unless mainnet is asked for by name.
pub fn parse_network(s: &str) -> Result<Network> {
    if s.is_empty() {
        return Ok(Network::Testnet3);
    }
    Network::parse(s).ok_or_else(|| anyhow!("The payment network is testnet3 or mainnet, not '{s}'."))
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
    s.chars().filter(|c| matches!(c, '\n' | '\t') || !c.is_control()).collect()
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
        let url = reqwest::Url::parse(site.trim()).map_err(|_| format!("'{site}' is not an address such as {DEFAULT_SITE}"))?;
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
        Ok(Self { http, url: site.trim().to_string(), session: None, signer, identity: None })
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
        let mut tools: Vec<Tool> = list["tools"].as_array().into_iter().flatten().filter_map(read_tool).collect();
        if tools.is_empty() {
            return Err("The site lists no tools.".into());
        }
        // What costs money is what there is to test here.
        tools.sort_by_key(|t| t.price.is_none());
        Ok((c, tools))
    }

    /// Call a tool, with a proof of payment if there is one.
    pub async fn call(&self, call: &Call, proof: Option<&Proof>, network: Network) -> Result<Reply, String> {
        let mut params = json!({"name": call.tool, "arguments": call.args});
        if let Some(p) = proof {
            params["_meta"] = json!({x402::PAYMENT: p.0});
        }
        let (result, _) = self.send("tools/call", params).await?;
        Ok(read_reply(&result, call, &self.url, network))
    }

    /// One JSON-RPC request: its result, and the session the site gave.
    async fn send(&self, method: &str, params: Value) -> Result<(Value, Option<String>), String> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
        let mut rb = self
            .http
            .post(&self.url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", PROTOCOL);
        if let Some(s) = &self.session {
            rb = rb.header("mcp-session-id", s);
        }
        if let (Some(s), Ok(url)) = (&self.signer, reqwest::Url::parse(&self.url)) {
            for (k, v) in s.headers(&url, body.as_bytes()) {
                rb = rb.header(k, v);
            }
        }
        let r = rb.body(body).send().await.map_err(|e| {
            if e.is_timeout() { "The site did not answer in time.".into() } else { format!("Can't reach {}: {}", self.url, root_cause(&e)) }
        })?;
        let status = r.status();
        let session = r.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()).map(String::from);
        let text = r.text().await.map_err(|e| format!("The site's answer broke off: {}", root_cause(&e)))?;
        let Some(v) = read_message(&text) else {
            let start: String = clean(&text).chars().take(200).collect();
            return Err(format!("The site answered HTTP {status} and not MCP: {start}"));
        };
        if v["error"].is_object() {
            return Err(format!("The site refused: {}", clean(v["error"]["message"].as_str().unwrap_or("no reason given"))));
        }
        Ok((v["result"].clone(), session))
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
    let about = t["description"].as_str().or(t["title"].as_str()).unwrap_or("");
    let schema = &t["inputSchema"];
    let mut args = Map::new();
    for name in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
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
    Some(Tool { name: clean(t["name"].as_str()?), about: clean(about), price: read_price(&t["_meta"]["x402"]), args: Value::Object(args).to_string() })
}

/// A listed price in words. Only bitcoin over Lightning can be paid from here.
fn read_price(x: &Value) -> Option<String> {
    let network = x["network"].as_str()?;
    let amount = x["amount"].as_str()?;
    Some(match (Network::parse(network), amount.parse::<u64>()) {
        (Some(n), Ok(msat)) => format!("{} · {n}", sats(msat)),
        _ => format!("{} {} · {} (not payable here)", clean(amount), clean(x["extra"]["name"].as_str().unwrap_or("units")), clean(network)),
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
        let args = if args.trim().is_empty() { json!({}) } else { serde_json::from_str(args).map_err(|e| format!("The arguments are not JSON: {e}"))? };
        if !args.is_object() {
            return Err("The arguments are a JSON object, such as {\"id\": \"…\"}".into());
        }
        Ok(Self { tool: tool.into(), args })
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
}

impl Reply {
    /// Words of the app's own, shown where an answer goes.
    pub fn note(text: String) -> Self {
        Self { text, failed: false, ask: None, payment: None, identity: None }
    }
}

/// What the site wants to be paid.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    /// x402 terms that were checked and can be paid from here.
    X402(Box<Order>),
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
            ("Amount", format!("{}, plus your wallet's own fee", sats(self.quote.msat))),
            ("Money", money(self.quote.network).into()),
            ("To node", self.quote.pay_to.clone()),
            ("For", format!("{} {} at {}", self.call.tool, self.call.args, self.site)),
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
    Some(Bill { invoice: invoice.into(), amount, money, opens: v["error"] == "pay" })
}

fn read_reply(r: &Value, call: &Call, site: &str, network: Network) -> Reply {
    let data = &r["structuredContent"];
    let ask = match x402::required(r) {
        Some(terms) => Some(match x402::quote(&terms, network, site, &call.tool, Some(&call.args)) {
            Ok(quote) => Ask::X402(Box::new(Order { site: site.into(), call: call.clone(), quote })),
            Err(why) => Ask::Refused(clean(&why)),
        }),
        None => read_bill(data).map(Ask::Bill),
    };
    let text = match (&ask, data.is_object()) {
        (Some(Ask::X402(_) | Ask::Refused(_)), _) => data["error"].as_str().unwrap_or("Payment required.").to_string(),
        (_, true) => serde_json::to_string_pretty(data).unwrap_or_default(),
        _ => r["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n"),
    };
    Reply { text: clean(&text), failed: r["isError"] == true, ask, payment: read_payment(r), identity: identity::read(r) }
}

fn read_payment(r: &Value) -> Option<(bool, String)> {
    let x = &r["_meta"][x402::RECEIPT];
    let word = |k: &str| clean(x[k].as_str().unwrap_or("?"));
    if x["success"] == true {
        let network = Network::parse(x["network"].as_str().unwrap_or("")).map_or_else(|| word("network"), |n| n.to_string());
        return Some((true, format!("Paid. The site took the payment on {network}: {}", word("transaction"))));
    }
    if x.is_object() {
        return Some((false, format!("The payment did not count: {}", explain_reason(&word("errorReason")))));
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
    let mut words: Vec<String> = command.split_whitespace().map(|w| w.replace("{invoice}", invoice)).collect();
    if !command.contains("{invoice}") {
        words.push(invoice.clone());
    }
    let mut child = tokio::process::Command::new(&words[0]);
    child.args(&words[1..]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    const UNSURE: &str = "It may still have paid: look in your wallet before you pay again.";
    let out = match tokio::time::timeout(PAY_TIMEOUT, child.output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return Err(format!("Can't run '{}' (LLM_PAY_COMMAND): {e}. Nothing was paid.", words[0])),
        Err(_) => return Err(format!("The wallet command gave no answer in {} s. {UNSURE}", PAY_TIMEOUT.as_secs())),
    };
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if let Some(p) = order.proof(&stdout).or_else(|| order.proof(&stderr)) {
        return Ok(p);
    }
    let said = [&stderr, &stdout].iter().find_map(|s| s.lines().map(str::trim).rfind(|l| !l.is_empty()).map(String::from));
    let said: String = clean(&said.unwrap_or_default()).chars().take(200).collect();
    Err(format!("The wallet command gave no preimage for this invoice ({}). {UNSURE} It said: {said}", out.status))
}

#[derive(Debug)]
pub enum AgentEvent {
    Tools(Result<(Box<Client>, Vec<Tool>), String>),
    Status(String),
    /// Paid, and the site has yet to take it: keep this until it has.
    Paid(Box<Order>, Proof),
    Reply(Result<Reply, String>),
    /// Approve this code on GitHub's page to sign in.
    Code { code: String, page: String },
    /// The public key was published, in words, or why not.
    Published(Result<String, String>),
}

/// Pay with the wallet command, then make the call again with the proof.
pub async fn pay_and_call(client: &Client, order: Order, command: &str, tx: &UnboundedSender<AgentEvent>) -> Result<Reply, String> {
    let _ = tx.send(AgentEvent::Status("your wallet is paying...".into()));
    let proof = run_wallet(command, &order).await?;
    let _ = tx.send(AgentEvent::Paid(Box::new(order.clone()), proof.clone()));
    let _ = tx.send(AgentEvent::Status("paid; calling again with the proof...".into()));
    client.call(&order.call, Some(&proof), order.quote.network).await
}

/// An invoice as a QR code of half blocks, dark on light, with a margin.
pub fn qr(invoice: &str) -> Option<Vec<String>> {
    // Capital letters make a smaller code, and an invoice reads the same.
    let code = QrCode::with_error_correction_level(format!("LIGHTNING:{}", invoice.to_uppercase()), EcLevel::L).ok()?;
    let (w, dots) = (code.width(), &code.to_colors());
    let dark = move |x: usize, y: usize| (2..w + 2).contains(&x) && (2..w + 2).contains(&y) && dots[(y - 2) * w + x - 2] == Color::Dark;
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
    let (client, tools) = Client::connect(site, signer).await.map_err(|e| anyhow!(e))?;
    say(&format!("{} tools at {}", tools.len(), client.url()));
    for t in tools {
        let about: String = t.about.lines().next().unwrap_or("").chars().take(90).collect();
        println!("  {:<22} {:<24} {about}", t.name, t.price.unwrap_or_else(|| "free".into()));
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
        if *ok {
            say(words)
        } else {
            warn(words)
        }
    }
    println!("{}", r.text);
}

pub async fn cmd_call(set: &Settings, signer: Option<Signer>, tool: &str, args: &str) -> Result<()> {
    let call = Call::new(tool, args).map_err(|e| anyhow!(e))?;
    let (client, _) = Client::connect(&set.site, signer).await.map_err(|e| anyhow!(e))?;
    let reply = client.call(&call, None, set.network).await.map_err(|e| anyhow!(e))?;
    let order = match &reply.ask {
        None => {
            print_reply(&reply);
            if reply.failed {
                bail!("{tool} failed.");
            }
            return Ok(());
        }
        Some(Ask::Refused(why)) => bail!("The site asks for a payment, and it can't be made: {why}."),
        Some(Ask::Bill(b)) => {
            print_reply(&reply);
            say(&format!("A Lightning invoice for {}, {}. Pay it with any wallet:", b.amount, b.money));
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
            if !matches!(ask_line("Pay this from your wallet? [y/N] ")?.as_str(), "y" | "Y" | "yes") {
                println!("Nothing was paid.");
                return Ok(());
            }
            run_wallet(command, &order).await.map_err(|e| anyhow!(e))?
        }
        None => {
            print_invoice(&order.quote.invoice);
            println!("Pay it with a wallet that shows the preimage (proof of payment), and paste that here.");
            let typed = ask_line("Preimage (empty to stop): ")?;
            if typed.is_empty() {
                println!("Stopped.");
                return Ok(());
            }
            order.proof(&typed).ok_or_else(|| anyhow!("That is not the preimage of this invoice."))?
        }
    };
    // Paid: a line that drops now should not lose it.
    let mut tries = 0;
    let reply = loop {
        match client.call(&order.call, Some(&proof), order.quote.network).await {
            Ok(r) => break r,
            Err(e) if tries < 3 => {
                tries += 1;
                warn(&format!("{e} Trying again with the same proof..."));
                tokio::time::sleep(Duration::from_secs(2 * tries)).await;
            }
            Err(e) => bail!("It is paid (payment {}), but the site did not take the proof: {e}", order.quote.hash),
        }
    };
    print_reply(&reply);
    if reply.failed {
        bail!("{tool} failed.");
    }
    Ok(())
}

#[cfg(test)]
pub mod tests;
