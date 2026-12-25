use super::*;
use bitcoin::hashes::{sha256, Hash};
use bitcoin::secp256k1::{Secp256k1, SecretKey};
use lightning_invoice::{Currency, InvoiceBuilder, PaymentSecret};
use mcp_open_access::x402_lightning::{request_hash, PAYMENT, RECEIPT};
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
                let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                let len = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|n| n.trim().parse::<usize>().unwrap()));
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
            let out = format!("event: message\ndata: {}\n\n", json!({"jsonrpc": "2.0", "id": 1, "result": result}));
            let head = format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nmcp-session-id: s1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", out.len());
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
    let Some(Ask::X402(order)) = reply.ask else { panic!("{reply:?}") };
    assert_eq!(order.quote.msat, 100_000);

    // The wallet gets the invoice as one word and prints the preimage among other things.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let wallet = format!("echo paid {{invoice}} preimage: {}", preimage());
    let paid = pay_and_call(&client, *order.clone(), &wallet, &tx).await.unwrap();
    assert_eq!(paid.payment, Some((true, "Paid. The site took the payment on testnet3: abc".into())));
    assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(|e| matches!(e, AgentEvent::Paid(..))));

    let seen = seen.lock().unwrap();
    let last = &seen.last().unwrap()["params"];
    assert_eq!((&last["name"], &last["arguments"]), (&json!("tip"), &json!({"amount_sats": 100})));
    assert_eq!(last["_meta"][PAYMENT]["payload"]["preimage"], preimage());
}

#[tokio::test]
async fn test_a_wallet_without_a_preimage_is_not_a_payment() {
    let (url, _) = site().await;
    let (client, _) = Client::connect(&url, None).await.unwrap();
    let call = Call::new("tip", "").unwrap();
    let Some(Ask::X402(order)) = client.call(&call, None, Network::Testnet3).await.unwrap().ask else { panic!() };
    let wrong = format!("echo {}", "08".repeat(32));
    assert!(run_wallet(&wrong, &order).await.unwrap_err().contains("may still have paid"));
    assert!(run_wallet("/no/such/wallet", &order).await.unwrap_err().contains("Nothing was paid"));
    assert_eq!(format!("{:?}", order.proof(&preimage()).unwrap()), "Proof(hidden)");
}

#[test]
fn test_refuses_terms_for_another_call_or_network() {
    let site = "https://news.example/mcp";
    let r = priced(site, "tip", &json!({}), 100);
    let ask = |tool: &str, site: &str, n: Network| read_reply(&r, &Call::new(tool, "").unwrap(), site, n).ask;
    assert!(matches!(ask("tip", site, Network::Testnet3), Some(Ask::X402(_))));
    assert!(matches!(ask("tip", site, Network::Mainnet), Some(Ask::Refused(_))));
    assert!(matches!(ask("other", site, Network::Testnet3), Some(Ask::Refused(_))));
    assert!(matches!(ask("tip", "https://else.example/mcp", Network::Testnet3), Some(Ask::Refused(_))));
}

#[test]
fn test_reads_a_plain_invoice_from_the_invoice() {
    let (i, _) = invoice("https://news.example/mcp", "ask", &json!({}), 500);
    // The words around it may lie; the invoice can't.
    let r = json!({"isError": true, "structuredContent": {"error": "pay", "price_sats": 1, "invoice": i}});
    let reply = read_reply(&r, &Call::new("ask", "").unwrap(), "https://news.example/mcp", Network::Testnet3);
    let Some(Ask::Bill(b)) = reply.ask else { panic!() };
    assert_eq!((b.amount.as_str(), b.money.as_str(), b.opens), ("500 sats", "test money (testnet)", true));
    let code = qr(&b.invoice).unwrap();
    let w = code[0].chars().count();
    assert!(code.iter().all(|l| l.chars().count() == w) && code.len() == w.div_ceil(2));

    let paid = json!({"structuredContent": {"answer": "…", "paidBy": "lightning"}});
    let reply = read_reply(&paid, &Call::new("ask", "").unwrap(), "https://news.example/mcp", Network::Testnet3);
    assert!(reply.payment.unwrap().0);
}

#[test]
fn test_a_site_cannot_draw_on_the_terminal() {
    assert_eq!(clean("a\x1b[2Jb\nc"), "a[2Jb\nc");
    assert!(Call::new("x", "[1]").is_err());
    assert!(read_message("<html>").is_none());
}
