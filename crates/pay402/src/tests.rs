use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD as B64_URL};
use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::{Secp256k1, SecretKey};
use lightning_invoice::{Currency, InvoiceBuilder, PaymentSecret};
use mcp_open_access::client::{PaymentClient, RailPreference, SpendingPolicy};
use mcp_open_access::core::{
    HeaderMap, Network, ProblemDetails, ProtocolId, Redacted, RequestSnapshot, Unit,
};
use mcp_open_access::protocols::cashu::{CashuPaymentRequest, CashuTokenV4, Nut10Lock};
use mcp_open_access::protocols::l402::Macaroon;
use mcp_open_access::protocols::x402::{
    HEADER_PAYMENT_REQUIRED, X402Accept, X402PaymentRequired, X402Resource, X402SettlementResponse,
};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::client::{
    InitialOutcome, ParsedReceipt, Pay402Config, Pay402Session, PolicyVerdict,
    detect_shared_invoice, parse_receipt_or_error,
};
use crate::wallets::{ConfigurableCashuWallet, ConfigurableX402Signer, MockLightningWallet};

const TEST_PREIMAGE: [u8; 32] = [0x42; 32];

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn build_bound_bolt11(
    snapshot: &RequestSnapshot,
    sats: u64,
    ttl_secs: u64,
) -> (String, String, String) {
    let key = SecretKey::from_slice(&[0x19; 32]).expect("valid key");
    let secp = Secp256k1::new();
    let dh = sha256::Hash::from_byte_array(snapshot.http1_description_hash());
    let pay_hash = sha256::Hash::hash(&TEST_PREIMAGE);
    let inv = InvoiceBuilder::new(Currency::BitcoinTestnet)
        .description_hash(dh)
        .payment_hash(pay_hash)
        .payment_secret(PaymentSecret([0x05; 32]))
        .duration_since_epoch(Duration::from_secs(now_secs()))
        .expiry_time(Duration::from_secs(ttl_secs))
        .min_final_cltv_expiry_delta(144)
        .amount_milli_satoshis(sats * 1000)
        .build_signed(|h| secp.sign_ecdsa_recoverable(h, &key))
        .expect("signed invoice");
    (
        inv.to_string(),
        key.public_key(&secp).to_string(),
        hex::encode(pay_hash.to_byte_array()),
    )
}

fn build_mpp_www_authenticate(bolt11: &str, sats: u64, exp: u64) -> String {
    let req_obj = json!({
        "amount": sats.to_string(),
        "unit": "sat",
        "currency": "BTC",
        "invoice": bolt11,
    });
    let req_b64 = B64_URL.encode(serde_json::to_vec(&req_obj).unwrap());
    format!(
        "Payment id=\"mpp-test-1\", realm=\"api.test\", method=\"lightning\", intent=\"charge\", request=\"{req_b64}\", expires=\"{exp}\""
    )
}

#[test]
fn simultaneous_402_challenges_and_shared_invoice() {
    let url = "https://api.example.com/v1/paid";
    let snapshot = RequestSnapshot::new("GET", url, None, Vec::new());
    let (bolt11, pubkey, pay_hash_hex) = build_bound_bolt11(&snapshot, 25, 600);
    let exp = now_secs() + 600;

    let x402_req = X402PaymentRequired {
        x402_version: 2,
        resource: X402Resource {
            url: url.to_string(),
            description: Some("Test resource".into()),
            mime_type: Some("application/json".into()),
        },
        accepts: vec![X402Accept {
            scheme: "exact".into(),
            network: Network::LNBTC_TESTNET3.to_string(),
            amount: "25".into(),
            asset: "BTC".into(),
            pay_to: pubkey,
            max_timeout_seconds: 600,
            extra: json!({
                "invoice": bolt11,
                "requestBindingProfile": "http:1",
            }),
        }],
        error: None,
    };
    let x402_b64 = B64_STD.encode(serde_json::to_vec(&x402_req).unwrap());

    let mac = Macaroon::mint(b"test-root-key", "id-1", Some(url.into()), vec![]);
    let l402_hdr = format!(
        "L402 macaroon=\"{}\", invoice=\"{}\"",
        mac.to_base64(),
        bolt11
    );
    let mpp_hdr = build_mpp_www_authenticate(&bolt11, 25, exp);

    let cashu_req = CashuPaymentRequest {
        id: Some("cashu-1".into()),
        amount: Some(25),
        unit: Some("sat".into()),
        mints: vec!["https://mint.example.com".into()],
        description: Some("Test".into()),
        nut10: Some(Nut10Lock {
            kind: "P2PK".into(),
            data: "02abcdef".into(),
            tags: vec![],
        }),
    };
    let creq_b = cashu_req.encode_nut26().expect("creqB");

    let mut headers = HeaderMap::new();
    headers.insert(HEADER_PAYMENT_REQUIRED, x402_b64);
    headers.append("www-authenticate", l402_hdr);
    headers.append("www-authenticate", mpp_hdr);
    headers.insert("x-cashu", creq_b);

    let client = PaymentClient::new(SpendingPolicy::default(), RailPreference::default_order());
    let parsed = client.parse_challenges(402, &headers, &[]);

    let protos: Vec<ProtocolId> = parsed.iter().map(|c| c.protocol.clone()).collect();
    assert!(protos.contains(&ProtocolId::X402));
    assert!(protos.contains(&ProtocolId::L402));
    assert!(protos.contains(&ProtocolId::Mpp));
    assert!(protos.contains(&ProtocolId::Cashu));

    // Check shared invoice detection across x402:lnbtc, l402, and mpp:lightning.
    let ln = Arc::new(MockLightningWallet::new(true));
    let session = Pay402Session::new(Pay402Config::default(), Some(ln), None, None);
    let inspected: Vec<_> = parsed
        .into_iter()
        .map(|ch| {
            let inv = crate::client::extract_bolt11(&ch);
            crate::client::InspectedChallenge {
                challenge: ch,
                verdict: PolicyVerdict::Allowed {
                    domain: "api.example.com".into(),
                },
                has_wallet: true,
                bolt11_invoice: inv,
                payment_hash_hex: Some(pay_hash_hex.clone()),
            }
        })
        .collect();
    let shared = detect_shared_invoice(&inspected);
    assert!(shared.is_shared);
    assert_eq!(
        shared.payment_hash_hex.as_deref(),
        Some(pay_hash_hex.as_str())
    );
    assert!(shared.protocols_sharing.iter().any(|p| p == "x402:lnbtc"));
    assert!(
        shared
            .protocols_sharing
            .iter()
            .any(|p| p == "l402:lightning")
    );
    assert!(
        shared
            .protocols_sharing
            .iter()
            .any(|p| p == "mpp:lightning")
    );
    drop(session);
}

#[test]
fn spending_policy_fail_closed_rejections() {
    let mut max_per_req = HashMap::new();
    max_per_req.insert(Unit::Sat, 50);
    let policy = SpendingPolicy {
        allow_insecure_http_for_tests: false,
        max_per_request: max_per_req,
        min_ttl_secs: 10,
        ..SpendingPolicy::default()
    };
    let client = PaymentClient::new(policy, RailPreference::default_order());

    let https_snap = RequestSnapshot::new("GET", "https://api.example.com/data", None, vec![]);
    let http_snap = RequestSnapshot::new("GET", "http://localhost:8080/data", None, vec![]);

    let ok_challenge = mcp_open_access::core::ParsedChallenge {
        protocol: ProtocolId::L402,
        rail: "lightning".into(),
        amount: mcp_open_access::core::Amount::new(20),
        unit: Unit::Sat,
        network: Some(Network::BitcoinTestnet3),
        expires_at: Some(now_secs() as i64 + 120),
        raw: json!({}),
    };

    // 1. Non-HTTPS URL rejected when allow_insecure_http_for_tests is false.
    assert!(client.check_policy(&ok_challenge, &http_snap).is_err());
    // HTTPS passes.
    assert!(client.check_policy(&ok_challenge, &https_snap).is_ok());

    // 2. Over-budget amount rejected.
    let mut expensive = ok_challenge.clone();
    expensive.amount = mcp_open_access::core::Amount::new(51);
    assert!(client.check_policy(&expensive, &https_snap).is_err());

    // 3. Expired challenge rejected.
    let mut expired = ok_challenge;
    expired.expires_at = Some(now_secs() as i64 - 5);
    assert!(client.check_policy(&expired, &https_snap).is_err());
}

#[tokio::test]
async fn end_to_end_402_pay_retry_with_receipt_and_idempotency() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/paid");

    let snapshot = RequestSnapshot::new("GET", &url, None, Vec::new());
    let (bolt11, pubkey, pay_hash_hex) = build_bound_bolt11(&snapshot, 10, 600);
    let preimage_hex = hex::encode(TEST_PREIMAGE);

    let url_srv = url.clone();
    let bolt11_srv = bolt11.clone();
    let pubkey_srv = pubkey.clone();
    tokio::spawn(async move {
        for _ in 0..2 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            let lower = req_text.to_ascii_lowercase();

            if lower.contains("payment-signature:") && lower.contains("idempotency-key:") {
                let receipt = X402SettlementResponse {
                    success: true,
                    transaction: "tx-ln-001".into(),
                    network: Network::LNBTC_TESTNET3.to_string(),
                    payer: None,
                    error_reason: None,
                };
                let receipt_b64 = receipt.to_header_value();
                let body = r#"{"ok":true,"data":"secret-payload"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\npayment-response: {receipt_b64}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            } else {
                let x402_req = X402PaymentRequired {
                    x402_version: 2,
                    resource: X402Resource {
                        url: url_srv.clone(),
                        description: None,
                        mime_type: None,
                    },
                    accepts: vec![X402Accept {
                        scheme: "exact".into(),
                        network: Network::LNBTC_TESTNET3.to_string(),
                        amount: "10".into(),
                        asset: "BTC".into(),
                        pay_to: pubkey_srv.clone(),
                        max_timeout_seconds: 600,
                        extra: json!({ "invoice": bolt11_srv }),
                    }],
                    error: None,
                };
                let b64 = B64_STD.encode(serde_json::to_vec(&x402_req).unwrap());
                let body = r#"{"error":"payment_required"}"#;
                let resp = format!(
                    "HTTP/1.1 402 Payment Required\r\npayment-required: {b64}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        }
    });

    let ln = Arc::new(MockLightningWallet::new(false));
    ln.register_preimage(&pay_hash_hex, &preimage_hex);

    let config = Pay402Config {
        allow_insecure_http_for_tests: true,
        rail_preference: vec![RailPreference::X402Lnbtc],
        ..Pay402Config::default()
    };
    let mut session = Pay402Session::new(config, Some(ln.clone()), None, None);

    let initial = session
        .send_initial(reqwest::Method::GET, &url, Vec::new(), None)
        .await
        .expect("initial request");

    let (challenges, snap) = match initial {
        InitialOutcome::PaymentRequired {
            challenges,
            snapshot,
            ..
        } => (challenges, snapshot),
        other => panic!("expected 402, got {other:?}"),
    };
    assert_eq!(challenges.len(), 1);
    assert!(matches!(
        challenges[0].verdict,
        PolicyVerdict::Allowed { .. }
    ));

    let retry = session
        .execute_and_retry(&challenges[0], &snap, None)
        .await
        .expect("pay and retry");
    assert_eq!(retry.status, 200);
    assert_eq!(ln.paid_count(), 1);
    assert_eq!(session.ledger.spent_for_unit(&Unit::Sat), 10);
    match retry.receipt {
        ParsedReceipt::X402(r) => {
            assert!(r.success);
            assert_eq!(r.transaction, "tx-ln-001");
        }
        other => panic!("expected X402 receipt, got {other:?}"),
    }
}

#[tokio::test]
async fn end_to_end_cashu_402_pay_retry() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/cashu");

    tokio::spawn(async move {
        for _ in 0..2 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            let lower = req_text.to_ascii_lowercase();

            if let Some(line) = req_text
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("x-cashu:"))
            {
                let tok_str = line.split_once(':').unwrap().1.trim();
                let decoded = CashuTokenV4::decode(tok_str).expect("valid cashuB token");
                assert_eq!(decoded.total_amount(), Some(5));
                assert!(lower.contains("idempotency-key:"));
                let body = r#"{"paid":"cashu"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            } else {
                let req = CashuPaymentRequest {
                    id: Some("c1".into()),
                    amount: Some(5),
                    unit: Some("sat".into()),
                    mints: vec!["https://mint.local".into()],
                    description: Some("Cashu test".into()),
                    nut10: Some(Nut10Lock {
                        kind: "P2PK".into(),
                        data: "02abcd".into(),
                        tags: vec![],
                    }),
                };
                let creq = req.encode_nut26().unwrap();
                let body = r#"{"error":"cashu_required"}"#;
                let resp = format!(
                    "HTTP/1.1 402 Payment Required\r\nx-cashu: {creq}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        }
    });

    let cashu = Arc::new(ConfigurableCashuWallet::new(true));
    let config = Pay402Config {
        allow_insecure_http_for_tests: true,
        rail_preference: vec![RailPreference::Cashu],
        ..Pay402Config::default()
    };
    let mut session = Pay402Session::new(config, None, Some(cashu), None);
    let initial = session
        .send_initial(reqwest::Method::GET, &url, Vec::new(), None)
        .await
        .unwrap();
    let (challenges, snap) = match initial {
        InitialOutcome::PaymentRequired {
            challenges,
            snapshot,
            ..
        } => (challenges, snapshot),
        other => panic!("expected 402, got {other:?}"),
    };
    let retry = session
        .execute_and_retry(&challenges[0], &snap, None)
        .await
        .unwrap();
    assert_eq!(retry.status, 200);
    assert_eq!(session.ledger.spent_for_unit(&Unit::Sat), 5);
}

#[tokio::test]
async fn authz_401_403_does_not_attempt_payment() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/protected");

    tokio::spawn(async move {
        for status_line in ["401 Unauthorized", "403 Forbidden"] {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await.unwrap();
            let body = r#"{"error":"unauthorized"}"#;
            let resp = format!(
                "HTTP/1.1 {status_line}\r\nwww-authenticate: Bearer realm=\"test\"\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        }
    });

    let ln = Arc::new(MockLightningWallet::new(true));
    let config = Pay402Config {
        allow_insecure_http_for_tests: true,
        ..Pay402Config::default()
    };
    let mut session = Pay402Session::new(config, Some(ln.clone()), None, None);

    for expected_status in [401u16, 403u16] {
        let out = session
            .send_initial(
                reqwest::Method::GET,
                &url,
                Vec::new(),
                Some(&Redacted::new("bad-bearer-token".into())),
            )
            .await
            .unwrap();
        match out {
            InitialOutcome::AuthFailed { status, .. } => assert_eq!(status, expected_status),
            other => panic!("expected AuthFailed({expected_status}), got {other:?}"),
        }
    }
    assert_eq!(ln.paid_count(), 0);
}

#[test]
fn problem_details_and_cashu_400_and_redaction() {
    let prob = ProblemDetails::payment_required("Invalid Proof", "preimage mismatch");
    let mut hdrs = HeaderMap::new();
    hdrs.insert("content-type", ProblemDetails::CONTENT_TYPE);
    match parse_receipt_or_error(402, &hdrs, &prob.to_json_bytes()) {
        ParsedReceipt::Problem(p) => assert_eq!(p.title, "Invalid Proof"),
        other => panic!("expected Problem, got {other:?}"),
    }

    let cashu_err_body = br#"{"error":"token already spent"}"#;
    match parse_receipt_or_error(400, &HeaderMap::new(), cashu_err_body) {
        ParsedReceipt::CashuError { status, detail } => {
            assert_eq!(status, 400);
            assert_eq!(detail, "token already spent");
        }
        other => panic!("expected CashuError, got {other:?}"),
    }

    let secret = Redacted::new("super-secret-preimage-or-bearer".to_string());
    assert!(!format!("{secret:?}").contains("super-secret"));
    assert!(!format!("{secret}").contains("super-secret"));
}

#[tokio::test]
async fn x402_signer_and_cashu_mock_mint_and_rail_preference() {
    let signer = Arc::new(ConfigurableX402Signer::new(
        vec!["eip155:84532".into()],
        "0x1111111111111111111111111111111111111111",
        Redacted::new("0xdeadbeef".into()),
    ));
    let cashu = Arc::new(ConfigurableCashuWallet::new(true));
    cashu.register_mock_mint_info(
        "https://mint.local",
        json!({ "nuts": { "10": { "supported": true }, "11": { "supported": true } } }),
    );
    let mut session = Pay402Session::new(Pay402Config::default(), None, Some(cashu), Some(signer));
    session.set_rail_preference(vec![
        RailPreference::X402Network("eip155:84532".into()),
        RailPreference::Cashu,
    ]);
    let ap = session.accept_payment_header().unwrap_or_default();
    assert!(ap.contains("x402/exact"));
    assert!(ap.contains("cashu/charge"));
    assert!(session.preferred_challenge_index(&[]).is_none());
}

#[tokio::test]
async fn mcp_streamable_http_auto_initializes_and_parses_sse() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/mcp");

    tokio::spawn(async move {
        for _ in 0..2 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            let lower = req_text.to_ascii_lowercase();
            assert!(lower.contains("accept: application/json, text/event-stream"));

            if req_text.contains("\"method\":\"initialize\"") {
                let out = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{\"protocolVersion\":\"2025-06-18\"}}\n\n";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nmcp-session-id: sess-123\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{out}",
                    out.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            } else {
                assert!(lower.contains("mcp-session-id: sess-123"));
                let out = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"lnbc1donate...\"}]}}\n\n";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{out}",
                    out.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        }
    });

    let config = Pay402Config {
        allow_insecure_http_for_tests: true,
        ..Pay402Config::default()
    };
    let mut session = Pay402Session::new(config, None, None, None);
    let body = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"donate","arguments":{}}}"#.to_vec();
    let out = session
        .send_initial(reqwest::Method::POST, &url, body, None)
        .await
        .unwrap();
    match out {
        InitialOutcome::Success { status, body, .. } => {
            assert_eq!(status, 200);
            assert!(body.contains("lnbc1donate..."));
        }
        other => panic!("expected Success, got {other:?}"),
    }
}
