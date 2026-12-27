//! Lightweight optional Prometheus `/metrics` endpoint for agent spend observability.
//! Disabled by default; enabled when `LLM_AGENT_METRICS_ADDR` is set.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Debug, Default)]
struct MetricsInner {
    wallet_balance_sats: Option<u64>,
    sats_spent_total: BTreeMap<(String, String), u64>,
    payment_decisions_total: BTreeMap<(String, String, String), u64>,
}

#[derive(Debug, Clone, Default)]
pub struct AgentMetrics {
    inner: Arc<Mutex<MetricsInner>>,
}

impl AgentMetrics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_balance(&self, balance_sats: Option<u64>) {
        if let Ok(mut g) = self.inner.lock() {
            g.wallet_balance_sats = balance_sats;
        }
    }

    pub fn record_decision(&self, kind: &str, protocol: &str, decision: &str, amount_sats: u64) {
        if let Ok(mut g) = self.inner.lock() {
            let dec_key = (kind.to_string(), protocol.to_string(), decision.to_string());
            *g.payment_decisions_total.entry(dec_key).or_insert(0) += 1;
            if decision == "paid" && amount_sats > 0 {
                let spend_key = (protocol.to_string(), kind.to_string());
                *g.sats_spent_total.entry(spend_key).or_insert(0) += amount_sats;
            }
        }
    }

    pub fn render_prometheus(&self) -> String {
        let mut out = String::new();
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        out.push_str("# HELP llama_cockpit_wallet_balance_sats Current external Cashu wallet balance in satoshis.\n");
        out.push_str("# TYPE llama_cockpit_wallet_balance_sats gauge\n");
        if let Some(bal) = g.wallet_balance_sats {
            let _ = writeln!(out, "llama_cockpit_wallet_balance_sats {bal}");
        }

        out.push_str(
            "# HELP llama_cockpit_sats_spent_total Total satoshis spent by protocol and kind.\n",
        );
        out.push_str("# TYPE llama_cockpit_sats_spent_total counter\n");
        for ((protocol, kind), total) in &g.sats_spent_total {
            let _ = writeln!(
                out,
                "llama_cockpit_sats_spent_total{{protocol=\"{}\",kind=\"{}\"}} {total}",
                esc(protocol),
                esc(kind)
            );
        }

        out.push_str("# HELP llama_cockpit_payment_decisions_total Total payment and tip decisions by kind, protocol, and decision.\n");
        out.push_str("# TYPE llama_cockpit_payment_decisions_total counter\n");
        for ((kind, protocol, decision), count) in &g.payment_decisions_total {
            let _ = writeln!(
                out,
                "llama_cockpit_payment_decisions_total{{kind=\"{}\",protocol=\"{}\",decision=\"{}\"}} {count}",
                esc(kind),
                esc(protocol),
                esc(decision)
            );
        }

        out
    }
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Bind and spawn the Prometheus `/metrics` HTTP server on `addr`.
pub async fn spawn_metrics_server(
    addr: &str,
    metrics: Arc<AgentMetrics>,
) -> Result<SocketAddr, String> {
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| format!("Failed to bind LLM_AGENT_METRICS_ADDR '{addr}': {e}"))?;
    let local = listener
        .local_addr()
        .map_err(|e| format!("Failed to read local metrics addr: {e}"))?;

    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let metrics = metrics.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let is_metrics = first_line.starts_with("GET /metrics ");
                let (status, content_type, body) = if is_metrics {
                    (
                        "200 OK",
                        "text/plain; version=0.0.4; charset=utf-8",
                        metrics.render_prometheus(),
                    )
                } else {
                    (
                        "404 Not Found",
                        "text/plain; charset=utf-8",
                        "not found\n".to_string(),
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    Ok(local)
}
