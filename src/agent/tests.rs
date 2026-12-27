use super::*;
use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::{Secp256k1, SecretKey};
use lightning_invoice::{Currency, InvoiceBuilder, PaymentSecret};
use mcp_open_access::x402_lightning::{PAYMENT, RECEIPT, request_hash};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PREIMAGE: [u8; 32] = [7; 32];

pub fn preimage() -> String {
    "07".repeat(32)
}

/// A testnet invoice bound to a call, as a Lightning node signs it.
pub fn invoice(site: &str, tool: &str, args: &Value, sats: u64) -> (String, String) {
    let key = SecretKey::from_slice(&[41; 32]).unwrap();
    let secp = Secp256k1::new();
    let bound = sha256::Hash::from_byte_array(request_hash(site, tool, Some(args)).unwrap());
    let i = InvoiceBuilder::new(Currency::BitcoinTestnet)
        .description_hash(bound)
        .payment_hash(sha256::Hash::hash(&PREIMAGE))
        .payment_secret(PaymentSecret([3; 32]))
        .duration_since_epoch(Duration::from_secs(chrono::Utc::now().timestamp() as u64))
        .expiry_time(Duration::from_secs(600))
        .min_final_cltv_expiry_delta(144)
        .amount_milli_satoshis(sats * 1000)
        .build_signed(|h| secp.sign_ecdsa_recoverable(h, &key))
        .unwrap();
    (i.to_string(), key.public_key(&secp).to_string())
}

pub fn priced(site: &str, tool: &str, args: &Value, sats: u64) -> Value {
    let (invoice, node) = invoice(site, tool, args, sats);
    let accepts = json!([{
        "scheme": "exact", "network": Network::Testnet3.id(), "amount": (sats * 1000).to_string(), "asset": "BTC",
        "payTo": node, "maxTimeoutSeconds": 600,
        "extra": {
            "assetTransferMethod": "bolt11", "paymentFlow": "upfront", "invoice": invoice, "requestBindingProfile": "mcp:1",
            "requestBindingParams": {"server": site, "metadata": []},
            "requestHash": request_hash(site, tool, Some(args)).unwrap().map(|b| format!("{b:02x}")).concat(),
        },
    }]);
    json!({"isError": true, "structuredContent": {"x402Version": 2, "error": "Payment required", "resource": {"url": "mcp://tool/tip"}, "accepts": accepts}})
}

/// A site that sells one tool, and keeps what it was sent.
pub async fn site() -> (String, Arc<Mutex<Vec<Value>>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", l.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (site, log) = (url.clone(), seen.clone());
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let mut buf = Vec::new();
            let body = loop {
                let mut part = [0; 4096];
                let n = s.read(&mut part).await.unwrap();
                buf.extend_from_slice(&part[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let len = head.lines().find_map(|l| {
                    l.to_lowercase()
                        .strip_prefix("content-length:")
                        .map(|n| n.trim().parse::<usize>().unwrap())
                });
                if body.len() >= len.unwrap_or(0) {
                    break body.to_string();
                }
            };
            let v: Value = serde_json::from_str(&body).unwrap();
            let p = &v["params"];
            let result = match v["method"].as_str().unwrap() {
                "initialize" => json!({"protocolVersion": PROTOCOL}),
                "tools/list" => json!({"tools": [
                    {"name": "latest", "description": "News", "inputSchema": {"required": ["n", "topic"], "properties": {"n": {"type": "integer", "minimum": 1}, "topic": {"enum": ["ai", "rust"]}}}},
                    {"name": "tip", "description": "Thanks", "_meta": {"x402": {"network": Network::Testnet3.id(), "amount": "100000"}}},
                ]}),
                _ if p["_meta"][PAYMENT].is_object() => json!({
                    "structuredContent": {"thanks": "yes"},
                    "_meta": {RECEIPT: {"success": true, "network": Network::Testnet3.id(), "transaction": "abc"}},
                }),
                _ => priced(&site, "tip", &p["arguments"], 100),
            };
            log.lock().unwrap().push(v.clone());
            // As an event stream, which a site may choose.
            let out = format!(
                "event: message\ndata: {}\n\n",
                json!({"jsonrpc": "2.0", "id": 1, "result": result})
            );
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nmcp-session-id: s1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                out.len()
            );
            let _ = s.write_all((head + &out).as_bytes()).await;
        }
    });
    (url, seen)
}

#[test]
fn test_money_is_a_test_unless_asked() {
    assert_eq!(parse_network("").unwrap(), Network::Testnet3);
    assert_eq!(parse_network("mainnet").unwrap(), Network::Mainnet);
    assert!(parse_network("mainet").is_err());
    assert_eq!(sats(100_000), "100 sats");
    assert_eq!(sats(1_500), "1.500 sats");
}

#[tokio::test]
async fn test_pays_and_repeats_the_same_call() {
    let (url, seen) = site().await;
    let (client, tools) = Client::connect(&url, None).await.unwrap();
    assert_eq!(tools[1].args, r#"{"n":1,"topic":"ai"}"#);
    assert_eq!(tools[1].price, None);
    assert_eq!(tools[0].price.as_deref(), Some("100 sats · testnet3"));

    let call = Call::new("tip", r#"{"amount_sats": 100}"#).unwrap();
    let reply = client.call(&call, None, Network::Testnet3).await.unwrap();
    let Some(Ask::X402(order)) = reply.ask else {
        panic!("{reply:?}")
    };
    assert_eq!(order.quote.msat, 100_000);

    // The wallet gets the invoice as one word and prints the preimage among other things.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let wallet = format!("echo paid {{invoice}} preimage: {}", preimage());
    let paid = pay_and_call(&client, *order.clone(), &wallet, &tx)
        .await
        .unwrap();
    assert_eq!(
        paid.payment,
        Some((
            true,
            "Paid. The site took the payment on testnet3: abc".into()
        ))
    );
    assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(|e| matches!(e, AgentEvent::Paid(..))));

    let seen = seen.lock().unwrap();
    let last = &seen.last().unwrap()["params"];
    assert_eq!(
        (&last["name"], &last["arguments"]),
        (&json!("tip"), &json!({"amount_sats": 100}))
    );
    assert_eq!(last["_meta"][PAYMENT]["payload"]["preimage"], preimage());
}

#[tokio::test]
async fn test_a_wallet_without_a_preimage_is_not_a_payment() {
    let (url, _) = site().await;
    let (client, _) = Client::connect(&url, None).await.unwrap();
    let call = Call::new("tip", "").unwrap();
    let Some(Ask::X402(order)) = client
        .call(&call, None, Network::Testnet3)
        .await
        .unwrap()
        .ask
    else {
        panic!()
    };
    let wrong = format!("echo {}", "08".repeat(32));
    assert!(
        run_wallet(&wrong, &order)
            .await
            .unwrap_err()
            .contains("may still have paid")
    );
    assert!(
        run_wallet("/no/such/wallet", &order)
            .await
            .unwrap_err()
            .contains("Nothing was paid")
    );
    assert_eq!(
        format!("{:?}", order.proof(&preimage()).unwrap()),
        "Proof(hidden)"
    );
}

#[test]
fn test_refuses_terms_for_another_call_or_network() {
    let site = "https://news.example/mcp";
    let r = priced(site, "tip", &json!({}), 100);
    let ask = |tool: &str, site: &str, n: Network| {
        read_reply(&r, &Call::new(tool, "").unwrap(), site, n).ask
    };
    assert!(matches!(
        ask("tip", site, Network::Testnet3),
        Some(Ask::X402(_))
    ));
    assert!(matches!(
        ask("tip", site, Network::Mainnet),
        Some(Ask::Refused(_))
    ));
    assert!(matches!(
        ask("other", site, Network::Testnet3),
        Some(Ask::Refused(_))
    ));
    assert!(matches!(
        ask("tip", "https://else.example/mcp", Network::Testnet3),
        Some(Ask::Refused(_))
    ));
}

#[test]
fn test_reads_a_plain_invoice_from_the_invoice() {
    let (i, _) = invoice("https://news.example/mcp", "ask", &json!({}), 500);
    // The words around it may lie; the invoice can't.
    let r = json!({"isError": true, "structuredContent": {"error": "pay", "price_sats": 1, "invoice": i}});
    let reply = read_reply(
        &r,
        &Call::new("ask", "").unwrap(),
        "https://news.example/mcp",
        Network::Testnet3,
    );
    let Some(Ask::Bill(b)) = reply.ask else {
        panic!()
    };
    assert_eq!(
        (b.amount.as_str(), b.money.as_str(), b.opens),
        ("500 sats", "test money (testnet)", true)
    );
    let code = qr(&b.invoice).unwrap();
    let w = code[0].chars().count();
    assert!(code.iter().all(|l| l.chars().count() == w) && code.len() == w.div_ceil(2));

    let paid = json!({"structuredContent": {"answer": "…", "paidBy": "lightning"}});
    let reply = read_reply(
        &paid,
        &Call::new("ask", "").unwrap(),
        "https://news.example/mcp",
        Network::Testnet3,
    );
    assert!(reply.payment.unwrap().0);
}

#[test]
fn test_a_site_cannot_draw_on_the_terminal() {
    assert_eq!(clean("a\x1b[2Jb\nc"), "a[2Jb\nc");
    assert!(Call::new("x", "[1]").is_err());
    assert!(read_message("<html>").is_none());
}

// ---------------------------------------------------------------------------
// Autonomous OptionalTip / 402 Cashu NUT-24 & Guardrails Tests
// ---------------------------------------------------------------------------

async fn mock_mcp_server(
    mode: &'static str,
    mint: &'static str,
    sats: u64,
) -> (String, Arc<Mutex<Vec<(String, String)>>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", l.local_addr().unwrap());
    let log: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let log_c = log.clone();

    let creq = CashuPaymentRequest {
        id: Some("req-1".into()),
        amount: Some(sats),
        unit: Some("sat".into()),
        mints: vec![mint.into()],
        description: Some("test".into()),
        nut10: None,
    }
    .encode_nut18();

    tokio::spawn(async move {
        let mut call_count = 0usize;
        while let Ok((mut s, _)) = l.accept().await {
            let mut buf = Vec::new();
            let (head, body) = loop {
                let mut part = [0; 4096];
                let n = s.read(&mut part).await.unwrap_or(0);
                if n == 0 {
                    break (String::new(), String::new());
                }
                buf.extend_from_slice(&part[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let len = head
                    .lines()
                    .find_map(|l| {
                        l.to_lowercase()
                            .strip_prefix("content-length:")
                            .map(|n| n.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if body.len() >= len {
                    break (head.to_string(), body.to_string());
                }
            };
            let first_line = head.lines().next().unwrap_or("");
            let path = first_line
                .split_whitespace()
                .nth(1)
                .unwrap_or("/mcp")
                .to_string();
            let x_cashu = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("x-cashu")
                        .then(|| v.trim().to_string())
                })
                .unwrap_or_default();

            if path == "/tip" {
                log_c.lock().unwrap().push((path, x_cashu));
                let out = r#"{"status":"tipped"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nx-payment-tip: settled\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{out}",
                    out.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
                continue;
            }

            let v: Value = serde_json::from_str(&body).unwrap_or_default();
            let method = v["method"].as_str().unwrap_or("");
            log_c
                .lock()
                .unwrap()
                .push((method.to_string(), x_cashu.clone()));

            if method == "initialize" {
                let out =
                    json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": PROTOCOL}})
                        .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nmcp-session-id: s1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{out}",
                    out.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
                continue;
            }
            if method == "tools/list" {
                let out = json!({"jsonrpc": "2.0", "id": 1, "result": {"tools": [{"name": "front_page", "description": "News"}]}}).to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{out}",
                    out.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
                continue;
            }

            call_count += 1;
            match mode {
                "optional_tip" => {
                    let out = json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "result": {
                            "content": [{"type": "text", "text": "hello world"}],
                            "_meta": {"mcp-open-access/tip": {"status": "optional", "amount": sats, "unit": "sat"}}
                        }
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nx-payment-tip: optional\r\nx-cashu: {creq}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{out}",
                        out.len()
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                }
                "mandatory_402_ok" => {
                    if x_cashu.starts_with("cashuB") {
                        let out = json!({"jsonrpc": "2.0", "id": 1, "result": {"content": [{"type": "text", "text": "paid ok"}]}}).to_string();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{out}",
                            out.len()
                        );
                        let _ = s.write_all(resp.as_bytes()).await;
                    } else {
                        let resp = format!(
                            "HTTP/1.1 402 Payment Required\r\nx-cashu: {creq}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                        );
                        let _ = s.write_all(resp.as_bytes()).await;
                    }
                }
                "mandatory_402_then_500" => {
                    if call_count == 1 && x_cashu.is_empty() {
                        let resp = format!(
                            "HTTP/1.1 402 Payment Required\r\nx-cashu: {creq}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                        );
                        let _ = s.write_all(resp.as_bytes()).await;
                    } else {
                        let out = "upstream error";
                        let resp = format!(
                            "HTTP/1.1 500 Internal Server Error\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{out}",
                            out.len()
                        );
                        let _ = s.write_all(resp.as_bytes()).await;
                    }
                }
                _ => {}
            }
        }
    });
    (url, log)
}

fn test_settings(site: &str, mint: &str, max_req: u64, max_sess: u64, max_day: u64) -> Settings {
    let host = host_of(site).unwrap();
    Settings {
        site: site.into(),
        network: Network::Testnet3,
        wallet: None,
        cashu_command: Some("echo cashuBmocktoken123456".into()),
        cashu_balance_command: Some("echo 42".into()),
        guardrails: Guardrails {
            auto_pay_402: true,
            auto_tip: true,
            max_sats_per_request: max_req,
            max_sats_per_session: max_sess,
            max_sats_per_day: max_day,
            allowed_mints: vec![normalize_mint(mint)],
            allowed_hosts: vec![host],
        },
        metrics_addr: None,
        discover_site: crate::agent::discover::DEFAULT_DISCOVER_SITE.into(),
        discover_max: crate::agent::discover::DEFAULT_DISCOVER_MAX,
        llm_home: std::env::temp_dir(),
    }
}

#[tokio::test]
async fn test_optional_tip_auto_pays_and_redacts_audit_log() {
    let mint = "https://mint.minibits.cash/Bitcoin";
    let (url, seen) = mock_mcp_server("optional_tip", mint, 2).await;
    let tmp = std::env::temp_dir().join(format!("llm-test-tip-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let set = test_settings(&url, mint, 5, 100, 500);
    let mut tracker = SpendTracker::load(&tmp);
    let metrics = AgentMetrics::new();

    let (client, _) = Client::connect(&url, None).await.unwrap();
    let call = Call::new("front_page", "{}").unwrap();
    let (reply, dec) = call_autonomous(&client, &call, &set, &mut tracker, Some(&metrics))
        .await
        .unwrap();

    assert_eq!(reply.text, "hello world");
    let dec = dec.expect("expected AutoDecision");
    assert_eq!(dec.decision, "paid");
    assert_eq!(dec.amount_sats, 2);
    assert_eq!(dec.balance_after_sats, Some(42));
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|(p, tok)| p == "/tip" && tok == "cashuBmocktoken123456")
    );

    let audit = std::fs::read_to_string(tmp.join("agent-payments.jsonl")).unwrap();
    assert!(audit.contains(r#""decision":"paid""#));
    assert!(
        !audit.contains("cashuBmocktoken123456"),
        "token must be redacted from audit log"
    );
    let prom = metrics.render_prometheus();
    assert!(prom.contains("llama_cockpit_wallet_balance_sats 42"));
    assert!(prom.contains(r#"llama_cockpit_sats_spent_total{protocol="cashu",kind="tip"} 2"#));
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn test_optional_tip_skips_over_cap_or_untrusted_mint() {
    let mint = "https://mint.minibits.cash/Bitcoin";
    let (url, seen) = mock_mcp_server("optional_tip", mint, 10).await;
    let tmp = std::env::temp_dir().join(format!("llm-test-skip-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);

    // 1. Over request cap (10 > 5)
    let set = test_settings(&url, mint, 5, 100, 500);
    let mut tracker = SpendTracker::load(&tmp);
    let (client, _) = Client::connect(&url, None).await.unwrap();
    let call = Call::new("front_page", "{}").unwrap();
    let (reply, dec) = call_autonomous(&client, &call, &set, &mut tracker, None)
        .await
        .unwrap();
    assert_eq!(reply.text, "hello world");
    assert_eq!(dec.unwrap().decision, "skipped_cap_request");
    assert!(!seen.lock().unwrap().iter().any(|(p, _)| p == "/tip"));

    // 2. Unlisted mint
    let set_bad_mint = test_settings(&url, "https://other.mint/Bitcoin", 20, 100, 500);
    let (reply2, dec2) = call_autonomous(&client, &call, &set_bad_mint, &mut tracker, None)
        .await
        .unwrap();
    assert_eq!(reply2.text, "hello world");
    assert_eq!(dec2.unwrap().decision, "skipped_mint");

    let audit = std::fs::read_to_string(tmp.join("agent-payments.jsonl")).unwrap();
    assert!(audit.contains(r#""decision":"skipped_cap_request""#));
    assert!(audit.contains(r#""decision":"skipped_mint""#));
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn test_mandatory_402_pays_once_and_never_double_pays_on_500() {
    let mint = "https://mint.minibits.cash/Bitcoin";
    let (url, _) = mock_mcp_server("mandatory_402_ok", mint, 3).await;
    let tmp = std::env::temp_dir().join(format!("llm-test-402-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let set = test_settings(&url, mint, 5, 100, 500);
    let mut tracker = SpendTracker::load(&tmp);
    let (client, _) = Client::connect(&url, None).await.unwrap();
    let call = Call::new("front_page", "{}").unwrap();
    let (reply, dec) = call_autonomous(&client, &call, &set, &mut tracker, None)
        .await
        .unwrap();
    assert_eq!(reply.text, "paid ok");
    assert_eq!(dec.unwrap().decision, "paid");
    assert_eq!(tracker.session_spent_sats(), 3);

    // 500 after payment must NOT retry payment a second time
    let (url500, seen500) = mock_mcp_server("mandatory_402_then_500", mint, 3).await;
    let set500 = test_settings(&url500, mint, 5, 100, 500);
    let (client500, _) = Client::connect(&url500, None).await.unwrap();
    let err = call_autonomous(&client500, &call, &set500, &mut tracker, None)
        .await
        .unwrap_err();
    assert!(err.contains("500"));
    let paid_calls = seen500
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, tok)| m == "tools/call" && !tok.is_empty())
        .count();
    assert_eq!(paid_calls, 1, "must retry at most once after payment");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn test_session_and_daily_cap_exhaustion_blocks_spend() {
    let mint = "https://mint.minibits.cash/Bitcoin";
    let (url, _) = mock_mcp_server("optional_tip", mint, 4).await;
    let tmp = std::env::temp_dir().join(format!("llm-test-caps-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);

    // Session cap = 5: first tip (4) succeeds, second tip (4 -> 8 > 5) is skipped_cap_session.
    let set_sess = test_settings(&url, mint, 5, 5, 500);
    let mut tracker = SpendTracker::load(&tmp);
    let (client, _) = Client::connect(&url, None).await.unwrap();
    let call = Call::new("front_page", "{}").unwrap();

    let (_, d1) = call_autonomous(&client, &call, &set_sess, &mut tracker, None)
        .await
        .unwrap();
    assert_eq!(d1.unwrap().decision, "paid");

    let (_, d2) = call_autonomous(&client, &call, &set_sess, &mut tracker, None)
        .await
        .unwrap();
    assert_eq!(d2.unwrap().decision, "skipped_cap_session");

    // New session (session cap = 100), but day cap = 5 (already spent 4 today -> 8 > 5) -> skipped_cap_day.
    let set_day = test_settings(&url, mint, 5, 100, 5);
    let mut tracker2 = SpendTracker::load(&tmp);
    let (_, d3) = call_autonomous(&client, &call, &set_day, &mut tracker2, None)
        .await
        .unwrap();
    assert_eq!(d3.unwrap().decision, "skipped_cap_day");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_parse_news_items_extracts_stories() {
    let reply = Reply::note(
        json!({
            "stories": [
                {
                    "id": "42",
                    "title": "Rust 2024 Released",
                    "domain": "blog.rust-lang.org",
                    "points": 310,
                    "by": "alice",
                    "summary": "Edition highlights."
                }
            ]
        })
        .to_string(),
    );
    let items = parse_news_items(&reply);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id.as_deref(), Some("42"));
    assert_eq!(items[0].title, "Rust 2024 Released");
    assert_eq!(items[0].meta, "blog.rust-lang.org · 310 pts · by alice");
    assert_eq!(items[0].body.as_deref(), Some("Edition highlights."));
}

#[tokio::test]
async fn test_agent_unsigned_by_default_and_standalone_signs_without_github() {
    let tmp = std::env::temp_dir().join(format!("llm-test-id-optin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let mut cfg = crate::config::AppConfig::load().unwrap();
    cfg.llm_home = tmp.clone();

    assert_eq!(identity::Signing::from_env(), identity::Signing::Off);
    assert_eq!(identity::status(&cfg), identity::IdentityStatus::Disabled);

    identity::create(&cfg).unwrap();
    identity::set_address(
        &cfg,
        "https://agent.example.com/.well-known/http-message-signatures-directory",
    )
    .unwrap();
    assert!(matches!(
        identity::status(&cfg),
        identity::IdentityStatus::Local { .. }
    ));
    let signer = identity::Signer::load(&cfg, identity::Signing::On)
        .unwrap()
        .unwrap();

    let (url, _) = mock_mcp_server("optional_tip", "https://mint.minibits.cash/Bitcoin", 1).await;
    let (client, _) = Client::connect(&url, Some(signer)).await.unwrap();
    assert_eq!(client.url(), url);

    identity::disable(&cfg).unwrap();
    assert_eq!(identity::status(&cfg), identity::IdentityStatus::Disabled);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_settings_load_from_agent_json() {
    let dir = std::env::temp_dir().join(format!("llm-agent-cfg-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("agent.json"),
        r#"{
            "auto_tip": true,
            "max_sats_per_request": 7,
            "allowed_mints": ["https://mint.minibits.cash/Bitcoin/"],
            "cashu_command": "cdk-cli send --mint {mint} --amount {amount} --unit {unit}",
            "discover_max": 2
        }"#,
    )
    .unwrap();

    let set = Settings::load_from_home(&dir).unwrap();
    assert!(set.guardrails.auto_tip);
    assert_eq!(set.guardrails.max_sats_per_request, 7);
    assert_eq!(
        set.guardrails.allowed_mints,
        vec!["https://mint.minibits.cash/Bitcoin".to_string()]
    );
    assert_eq!(
        set.cashu_command.as_deref(),
        Some("cdk-cli send --mint {mint} --amount {amount} --unit {unit}")
    );
    assert_eq!(set.discover_max, 2);
    let _ = std::fs::remove_dir_all(&dir);
}
