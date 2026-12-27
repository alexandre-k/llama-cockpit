use crate::api::{ApiClient, fmt_num};
use crate::explain::format_failure;
use crate::show;
use anyhow::Result;
use chrono::Local;
use futures_util::StreamExt;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::IsTerminal;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const QUIET_PATHS: &[&str] = &[
    "/health",
    "/v1/models",
    "/props",
    "/slots",
    "/metrics",
    "/upstream/",
    "/api/",
    "/logs",
    "/running",
    "/ui",
];

fn now_hms() -> String {
    Local::now().format("%H:%M:%S").to_string()
}

fn who(ip: &str, headers: Option<&Value>) -> String {
    let ua = headers
        .and_then(|h| h.get("User-Agent").or_else(|| h.get("user-agent")))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let me = ip.is_empty() || ip == "127.0.0.1" || ip == "::1" || ip == "localhost";
    let name = if me { "this PC" } else { ip };
    let app: String = ua
        .split('/')
        .next()
        .unwrap_or("")
        .split(' ')
        .next()
        .unwrap_or("")
        .chars()
        .take(24)
        .collect();
    if app.is_empty() {
        name.to_string()
    } else {
        format!("{name} ({app})")
    }
}

fn is_quiet(path: &str) -> bool {
    QUIET_PATHS.iter().any(|p| path.starts_with(p))
}

async fn activity_entry(api: &ApiClient, id: u64) -> Option<Value> {
    let val = api
        .get_json("/api/metrics/activity?limit=50", Duration::from_secs(5))
        .await?;
    val.get("data")?
        .as_array()?
        .iter()
        .find(|r| r.get("id").and_then(|v| v.as_u64()) == Some(id))
        .cloned()
}

async fn print_finished(api: &ApiClient, r: &Value, tty: bool) {
    let (rd, g, d, b, o) = if tty {
        ("\x1b[1;31m", "\x1b[32m", "\x1b[2m", "\x1b[1m", "\x1b[0m")
    } else {
        ("", "", "", "", "")
    };
    let path = r.get("req_path").and_then(|v| v.as_str()).unwrap_or("");
    if is_quiet(path) {
        return;
    }
    let status = r
        .get("resp_status_code")
        .and_then(|v| v.as_u64())
        .unwrap_or(200) as u16;
    let err_msg = r.get("error_msg").and_then(|v| v.as_str()).unwrap_or("");
    let src_ip = r
        .get("src")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .replace("ip:", "");
    let src = who(&src_ip, None);
    let model = r.get("model").and_then(|v| v.as_str());
    if status >= 400 || !err_msg.is_empty() {
        eprintln!(
            "{rd}✗{o} {d}{}{o} {}",
            now_hms(),
            format_failure(
                &api.cfg,
                err_msg,
                Some(status),
                model,
                Some(&src),
                Some(path),
                "   "
            )
        );
        return;
    }
    let t = r.get("tokens").unwrap_or(&Value::Null);
    let inp = t.get("input_tokens").and_then(|v| v.as_i64()).unwrap_or(-1);
    let cache = t.get("cache_tokens").and_then(|v| v.as_i64()).unwrap_or(-1);
    let outp = t
        .get("output_tokens")
        .and_then(|v| v.as_i64())
        .unwrap_or(-1);
    let think = t
        .get("reasoning_tokens")
        .and_then(|v| v.as_i64())
        .unwrap_or(-1);
    let tps = t
        .get("tokens_per_second")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let secs = r.get("duration_ms").and_then(|v| v.as_f64()).unwrap_or(0.0) / 1000.0;
    let id = r.get("id").and_then(|v| v.as_u64()).unwrap_or(0);

    let mut read_s = format!(
        "read {}",
        if inp >= 0 {
            fmt_num(inp as u64)
        } else {
            "?".into()
        }
    );
    if cache > 0 {
        read_s.push_str(&format!(" ({} cached)", fmt_num(cache as u64)));
    }
    let mut write_s = format!(
        "wrote {}",
        if outp >= 0 {
            fmt_num(outp as u64)
        } else {
            "?".into()
        }
    );
    if think > 0 {
        write_s.push_str(&format!(" ({} thinking)", fmt_num(think as u64)));
    }
    let mut parts = vec![read_s, write_s];
    if tps > 0.0 {
        parts.push(format!("{tps:.1} tok/s"));
    }
    eprintln!(
        "{g}✓{o} {d}{}{o} {src} · {b}{}{o} · {} · {secs:.1}s  {d}#{id}{o}",
        now_hms(),
        model.unwrap_or(""),
        parts.join(" · ")
    );

    if let Some(cap) = show::capture(api, r).await {
        let c = show::parse_capture(&cap);
        let q = show::last_user(&c.messages);
        if !q.is_empty() {
            eprintln!("   {d}Q: {}{o}", show::one_line(&q, 100));
        }
        if !c.reasoning.is_empty() {
            eprintln!("   {d}thought: {}{o}", show::one_line(&c.reasoning, 92));
        }
        if !c.answer.is_empty() {
            eprintln!(
                "   {d}A: {}   (all: llm show {id}){o}",
                show::one_line(&c.answer, 100)
            );
        }
    }
}

pub async fn run_watch_until(api: ApiClient, mut stop_rx: oneshot::Receiver<()>) {
    let tty = std::io::stderr().is_terminal();
    let (y, c, d, b, o) = if tty {
        ("\x1b[33m", "\x1b[36m", "\x1b[2m", "\x1b[1m", "\x1b[0m")
    } else {
        ("", "", "", "", "")
    };
    let mut seen: HashMap<String, Instant> = HashMap::new();
    let mut last_state: HashMap<String, String> = HashMap::new();
    let mut long_note: HashMap<String, u64> = HashMap::new();
    let mut backoff = 1u64;

    loop {
        if stop_rx.try_recv().is_ok() {
            return;
        }
        let req = api
            .http_no_timeout
            .get(api.url("/api/events"))
            .headers(api.headers())
            .send();

        let resp = tokio::select! {
            _ = &mut stop_rx => return,
            r = req => match r {
                Ok(resp) => resp,
                Err(_) => {
                    tokio::select! {
                        _ = &mut stop_rx => return,
                        _ = tokio::time::sleep(Duration::from_secs(backoff)) => {}
                    }
                    backoff = (backoff * 2).min(10);
                    continue;
                }
            }
        };

        if resp.status().as_u16() == 404 {
            eprintln!("{d}(the live request log needs a newer llama-swap: llm start --update){o}");
            return;
        }
        if !resp.status().is_success() {
            tokio::select! {
                _ = &mut stop_rx => return,
                _ = tokio::time::sleep(Duration::from_secs(backoff)) => {}
            }
            backoff = (backoff * 2).min(10);
            continue;
        }

        backoff = 1;
        let mut raw_buf: Vec<u8> = Vec::new();
        let mut stream = resp.bytes_stream();
        loop {
            let next = tokio::select! {
                _ = &mut stop_rx => return,
                n = stream.next() => n,
            };
            let Some(Ok(bytes)) = next else { break };
            raw_buf.extend_from_slice(&bytes);
            while let Some(pos) = raw_buf.iter().position(|&b| b == b'\n') {
                let line_bytes: Vec<u8> = raw_buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line_bytes).trim().to_string();
                if !line.starts_with("data:") {
                    continue;
                }
                let Ok(env) = serde_json::from_str::<Value>(line[5..].trim()) else {
                    continue;
                };
                let data_str = env.get("data").and_then(|v| v.as_str()).unwrap_or("null");
                let Ok(data) = serde_json::from_str::<Value>(data_str) else {
                    continue;
                };
                match env.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                    "modelStatus" => {
                        if let Some(arr) = data.as_array() {
                            for m in arr {
                                let mid = m
                                    .get("id")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let st = m
                                    .get("state")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                if let Some(prev) = last_state.get(&mid) {
                                    if prev != &st {
                                        let icon = match st.as_str() {
                                            "starting" => "⏳ loading",
                                            "ready" => {
                                                "● ready (in memory, GPU idle until a request)"
                                            }
                                            "stopping" => "◌ unloading",
                                            "stopped" => "○ unloaded (GPU memory freed)",
                                            other => other,
                                        };
                                        eprintln!("{c}{} {mid}: {icon}{o}", now_hms());
                                    }
                                }
                                last_state.insert(mid, st);
                            }
                        }
                    }
                    "inflight" => {
                        let reqs: Vec<Value> =
                            if let Some(arr) = data.get("requests").and_then(|v| v.as_array()) {
                                arr.clone()
                            } else if let Some(q) = data.get("request").filter(|v| !v.is_null()) {
                                vec![q.clone()]
                            } else {
                                Vec::new()
                            };
                        for q in reqs {
                            let qid = q
                                .get("id")
                                .and_then(|v| {
                                    v.as_str()
                                        .map(|s| s.to_string())
                                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                                })
                                .unwrap_or_default();
                            let path = q.get("req_path").and_then(|v| v.as_str()).unwrap_or("");
                            if is_quiet(path) {
                                continue;
                            }
                            let ip = q.get("remote_ip").and_then(|v| v.as_str()).unwrap_or("");
                            let hdrs = q.get("req_headers");
                            let model = q.get("model").and_then(|v| v.as_str()).unwrap_or("?");
                            if !seen.contains_key(&qid) {
                                seen.insert(qid.clone(), Instant::now());
                                let method = q.get("method").and_then(|v| v.as_str()).unwrap_or("");
                                eprintln!(
                                    "{y}→{o} {d}{}{o} {} → {b}{model}{o} {d}{method} {path}{o}",
                                    now_hms(),
                                    who(ip, hdrs)
                                );
                            }
                            let el = q.get("elapsed_ms").and_then(|v| v.as_f64()).unwrap_or(0.0)
                                / 1000.0;
                            let step = (el / 60.0) as u64;
                            if step >= 1 && long_note.get(&qid).copied().unwrap_or(0) < step {
                                long_note.insert(qid.clone(), step);
                                let rb = q.get("resp_bytes").and_then(|v| v.as_u64()).unwrap_or(0);
                                eprintln!(
                                    "{y}…{o} {d}{}{o} still working for {} on {model}: {el:.0}s, {} bytes sent so far",
                                    now_hms(),
                                    who(ip, hdrs),
                                    fmt_num(rb)
                                );
                            }
                        }
                        if data.get("operation").and_then(|v| v.as_str()) == Some("remove") {
                            let rid = data
                                .get("id")
                                .and_then(|v| {
                                    v.as_str()
                                        .map(|s| s.to_string())
                                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                                })
                                .unwrap_or_default();
                            seen.remove(&rid);
                            long_note.remove(&rid);
                        }
                    }
                    "activity" => {
                        if let Some(id) = data.get("id").and_then(|v| v.as_u64()) {
                            if let Some(entry) = activity_entry(&api, id).await {
                                print_finished(&api, &entry, tty).await;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        tokio::select! {
            _ = &mut stop_rx => return,
            _ = tokio::time::sleep(Duration::from_secs(backoff)) => {}
        }
        backoff = (backoff * 2).min(10);
    }
}

pub async fn cmd_watch(api: &ApiClient) -> Result<()> {
    let (_tx, rx) = oneshot::channel::<()>();
    tokio::select! {
        _ = run_watch_until(api.clone(), rx) => Ok(()),
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}

pub fn is_failed(r: &Value) -> bool {
    let st = r
        .get("resp_status_code")
        .and_then(|v| v.as_u64())
        .unwrap_or(200);
    let msg = r.get("error_msg").and_then(|v| v.as_str()).unwrap_or("");
    st >= 400 || !msg.is_empty()
}

#[derive(Debug, Clone)]
pub enum WatchEntryKind {
    ModelStatus,
    InflightStart,
    InflightLong,
    FinishedOk,
    FinishedError,
    Info,
}

#[derive(Debug, Clone)]
pub struct WatchEntry {
    pub time: String,
    pub kind: WatchEntryKind,
    pub summary: String,
    pub detail_lines: Vec<String>,
    pub request_id: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ErrorEntry {
    pub time: String,
    pub explanation: crate::explain::FailureExplanation,
}

pub fn build_error_entry(api: &ApiClient, r: &Value) -> ErrorEntry {
    let time: String = r
        .get("timestamp")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .chars()
        .skip(11)
        .take(8)
        .collect();
    let explanation = crate::explain::explain_failure(
        &api.cfg,
        r.get("error_msg").and_then(|v| v.as_str()).unwrap_or(""),
        r.get("resp_status_code")
            .and_then(|v| v.as_u64())
            .map(|n| n as u16),
        r.get("model").and_then(|v| v.as_str()),
        r.get("src").and_then(|v| v.as_str()),
        r.get("req_path").and_then(|v| v.as_str()),
    );
    ErrorEntry { time, explanation }
}

pub async fn fetch_errors(api: &ApiClient, last: usize) -> Result<Vec<ErrorEntry>, String> {
    let rows = show::activity(api, 500).await.map_err(|e| {
        format!("Cannot read llama-swap's request log ({e}). Is it running? (llm start)")
    })?;
    let mut failed: Vec<Value> = rows.into_iter().filter(is_failed).collect();
    failed.sort_by_key(|r| r.get("id").and_then(|v| v.as_u64()).unwrap_or(0));
    let start = failed.len().saturating_sub(last);
    Ok(failed[start..]
        .iter()
        .map(|r| build_error_entry(api, r))
        .collect())
}

async fn build_finished_entry(api: &ApiClient, r: &Value) -> Option<WatchEntry> {
    let path = r.get("req_path").and_then(|v| v.as_str()).unwrap_or("");
    if is_quiet(path) {
        return None;
    }
    let id = r.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
    let status = r
        .get("resp_status_code")
        .and_then(|v| v.as_u64())
        .unwrap_or(200) as u16;
    let err_msg = r.get("error_msg").and_then(|v| v.as_str()).unwrap_or("");
    let src_ip = r
        .get("src")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .replace("ip:", "");
    let src = who(&src_ip, None);
    let model = r.get("model").and_then(|v| v.as_str());
    let time = now_hms();

    if status >= 400 || !err_msg.is_empty() {
        let ex = crate::explain::explain_failure(
            &api.cfg,
            err_msg,
            Some(status),
            model,
            Some(&src),
            Some(path),
        );
        return Some(WatchEntry {
            time,
            kind: WatchEntryKind::FinishedError,
            summary: ex.header,
            detail_lines: vec![
                format!("Server said: {}", ex.server_said),
                format!("Why: {}", ex.why),
                format!("Fix: {}", ex.fix),
            ],
            request_id: if id > 0 { Some(id) } else { None },
        });
    }

    let t = r.get("tokens").unwrap_or(&Value::Null);
    let inp = t.get("input_tokens").and_then(|v| v.as_i64()).unwrap_or(-1);
    let cache = t.get("cache_tokens").and_then(|v| v.as_i64()).unwrap_or(-1);
    let outp = t
        .get("output_tokens")
        .and_then(|v| v.as_i64())
        .unwrap_or(-1);
    let think = t
        .get("reasoning_tokens")
        .and_then(|v| v.as_i64())
        .unwrap_or(-1);
    let tps = t
        .get("tokens_per_second")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let secs = r.get("duration_ms").and_then(|v| v.as_f64()).unwrap_or(0.0) / 1000.0;

    let mut read_s = format!(
        "read {}",
        if inp >= 0 {
            fmt_num(inp as u64)
        } else {
            "?".into()
        }
    );
    if cache > 0 {
        read_s.push_str(&format!(" ({} cached)", fmt_num(cache as u64)));
    }
    let mut write_s = format!(
        "wrote {}",
        if outp >= 0 {
            fmt_num(outp as u64)
        } else {
            "?".into()
        }
    );
    if think > 0 {
        write_s.push_str(&format!(" ({} thinking)", fmt_num(think as u64)));
    }
    let mut parts = vec![read_s, write_s];
    if tps > 0.0 {
        parts.push(format!("{tps:.1} tok/s"));
    }
    let summary = format!(
        "{src} · {} · {} · {secs:.1}s  #{id}",
        model.unwrap_or(""),
        parts.join(" · ")
    );
    let mut detail_lines = Vec::new();
    if let Some(cap) = show::capture(api, r).await {
        let c = show::parse_capture(&cap);
        let q = show::last_user(&c.messages);
        if !q.is_empty() {
            detail_lines.push(format!("Q: {}", show::one_line(&q, 100)));
        }
        if !c.reasoning.is_empty() {
            detail_lines.push(format!("thought: {}", show::one_line(&c.reasoning, 92)));
        }
        if !c.answer.is_empty() {
            detail_lines.push(format!("A: {}", show::one_line(&c.answer, 100)));
        }
    }
    Some(WatchEntry {
        time,
        kind: WatchEntryKind::FinishedOk,
        summary,
        detail_lines,
        request_id: if id > 0 { Some(id) } else { None },
    })
}

pub async fn stream_watch_events(
    api: ApiClient,
    tx: tokio::sync::mpsc::UnboundedSender<WatchEntry>,
    mut stop_rx: oneshot::Receiver<()>,
) {
    let mut seen: HashMap<String, Instant> = HashMap::new();
    let mut last_state: HashMap<String, String> = HashMap::new();
    let mut long_note: HashMap<String, u64> = HashMap::new();
    let mut backoff = 1u64;

    loop {
        if stop_rx.try_recv().is_ok() {
            return;
        }
        let req = api
            .http_no_timeout
            .get(api.url("/api/events"))
            .headers(api.headers())
            .send();

        let resp = tokio::select! {
            _ = &mut stop_rx => return,
            r = req => match r {
                Ok(resp) => resp,
                Err(_) => {
                    tokio::select! {
                        _ = &mut stop_rx => return,
                        _ = tokio::time::sleep(Duration::from_secs(backoff)) => {}
                    }
                    backoff = (backoff * 2).min(10);
                    continue;
                }
            }
        };

        if resp.status().as_u16() == 404 {
            let _ = tx.send(WatchEntry {
                time: now_hms(),
                kind: WatchEntryKind::Info,
                summary: "(the live request log needs a newer llama-swap: llm start --update)"
                    .into(),
                detail_lines: Vec::new(),
                request_id: None,
            });
            return;
        }
        if !resp.status().is_success() {
            tokio::select! {
                _ = &mut stop_rx => return,
                _ = tokio::time::sleep(Duration::from_secs(backoff)) => {}
            }
            backoff = (backoff * 2).min(10);
            continue;
        }

        backoff = 1;
        let mut raw_buf: Vec<u8> = Vec::new();
        let mut stream = resp.bytes_stream();
        loop {
            let next = tokio::select! {
                _ = &mut stop_rx => return,
                n = stream.next() => n,
            };
            let Some(Ok(bytes)) = next else { break };
            raw_buf.extend_from_slice(&bytes);
            while let Some(pos) = raw_buf.iter().position(|&b| b == b'\n') {
                let line_bytes: Vec<u8> = raw_buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line_bytes).trim().to_string();
                if !line.starts_with("data:") {
                    continue;
                }
                let Ok(env) = serde_json::from_str::<Value>(line[5..].trim()) else {
                    continue;
                };
                let data_str = env.get("data").and_then(|v| v.as_str()).unwrap_or("null");
                let Ok(data) = serde_json::from_str::<Value>(data_str) else {
                    continue;
                };
                match env.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                    "modelStatus" => {
                        if let Some(arr) = data.as_array() {
                            for m in arr {
                                let mid = m
                                    .get("id")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let st = m
                                    .get("state")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                if let Some(prev) = last_state.get(&mid) {
                                    if prev != &st {
                                        let icon = match st.as_str() {
                                            "starting" => "⏳ loading",
                                            "ready" => {
                                                "● ready (in memory, GPU idle until a request)"
                                            }
                                            "stopping" => "◌ unloading",
                                            "stopped" => "○ unloaded (GPU memory freed)",
                                            other => other,
                                        };
                                        let _ = tx.send(WatchEntry {
                                            time: now_hms(),
                                            kind: WatchEntryKind::ModelStatus,
                                            summary: format!("{mid}: {icon}"),
                                            detail_lines: Vec::new(),
                                            request_id: None,
                                        });
                                    }
                                }
                                last_state.insert(mid, st);
                            }
                        }
                    }
                    "inflight" => {
                        let reqs: Vec<Value> =
                            if let Some(arr) = data.get("requests").and_then(|v| v.as_array()) {
                                arr.clone()
                            } else if let Some(q) = data.get("request").filter(|v| !v.is_null()) {
                                vec![q.clone()]
                            } else {
                                Vec::new()
                            };
                        for q in reqs {
                            let qid = q
                                .get("id")
                                .and_then(|v| {
                                    v.as_str()
                                        .map(|s| s.to_string())
                                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                                })
                                .unwrap_or_default();
                            let path = q.get("req_path").and_then(|v| v.as_str()).unwrap_or("");
                            if is_quiet(path) {
                                continue;
                            }
                            let ip = q.get("remote_ip").and_then(|v| v.as_str()).unwrap_or("");
                            let hdrs = q.get("req_headers");
                            let model = q.get("model").and_then(|v| v.as_str()).unwrap_or("?");
                            if !seen.contains_key(&qid) {
                                seen.insert(qid.clone(), Instant::now());
                                let method = q.get("method").and_then(|v| v.as_str()).unwrap_or("");
                                let _ = tx.send(WatchEntry {
                                    time: now_hms(),
                                    kind: WatchEntryKind::InflightStart,
                                    summary: format!("{} → {model} {method} {path}", who(ip, hdrs)),
                                    detail_lines: Vec::new(),
                                    request_id: None,
                                });
                            }
                            let el = q.get("elapsed_ms").and_then(|v| v.as_f64()).unwrap_or(0.0)
                                / 1000.0;
                            let step = (el / 60.0) as u64;
                            if step >= 1 && long_note.get(&qid).copied().unwrap_or(0) < step {
                                long_note.insert(qid.clone(), step);
                                let rb = q.get("resp_bytes").and_then(|v| v.as_u64()).unwrap_or(0);
                                let _ = tx.send(WatchEntry {
                                    time: now_hms(),
                                    kind: WatchEntryKind::InflightLong,
                                    summary: format!(
                                        "still working for {} on {model}: {el:.0}s, {} bytes sent so far",
                                        who(ip, hdrs),
                                        fmt_num(rb)
                                    ),
                                    detail_lines: Vec::new(),
                                    request_id: None,
                                });
                            }
                        }
                        if data.get("operation").and_then(|v| v.as_str()) == Some("remove") {
                            let rid = data
                                .get("id")
                                .and_then(|v| {
                                    v.as_str()
                                        .map(|s| s.to_string())
                                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                                })
                                .unwrap_or_default();
                            seen.remove(&rid);
                            long_note.remove(&rid);
                        }
                    }
                    "activity" => {
                        if let Some(id) = data.get("id").and_then(|v| v.as_u64()) {
                            if let Some(entry) = activity_entry(&api, id).await {
                                if let Some(we) = build_finished_entry(&api, &entry).await {
                                    let _ = tx.send(we);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        tokio::select! {
            _ = &mut stop_rx => return,
            _ = tokio::time::sleep(Duration::from_secs(backoff)) => {}
        }
        backoff = (backoff * 2).min(10);
    }
}

fn show_err(api: &ApiClient, r: &Value, tty: bool) -> String {
    let (rd, d, o) = if tty {
        ("\x1b[1;31m", "\x1b[2m", "\x1b[0m")
    } else {
        ("", "", "")
    };
    let t: String = r
        .get("timestamp")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .chars()
        .skip(11)
        .take(8)
        .collect();
    let msg = format_failure(
        &api.cfg,
        r.get("error_msg").and_then(|v| v.as_str()).unwrap_or(""),
        r.get("resp_status_code")
            .and_then(|v| v.as_u64())
            .map(|n| n as u16),
        r.get("model").and_then(|v| v.as_str()),
        r.get("src").and_then(|v| v.as_str()),
        r.get("req_path").and_then(|v| v.as_str()),
        "   ",
    );
    format!("{rd}✗{o} {d}{t}{o} {msg}")
}

pub async fn cmd_errors(api: &ApiClient, last: usize, watch_mode: bool) -> Result<()> {
    let tty = std::io::stderr().is_terminal();
    if !watch_mode {
        let rows = show::activity(api, 500).await.map_err(|e| {
            anyhow::anyhow!(
                "Cannot read llama-swap's request log ({e}). Is it running? (llm start)"
            )
        })?;
        let mut failed: Vec<Value> = rows.into_iter().filter(is_failed).collect();
        if failed.is_empty() {
            println!("No failed requests in llama-swap's recent history.");
            return Ok(());
        }
        failed.sort_by_key(|r| r.get("id").and_then(|v| v.as_u64()).unwrap_or(0));
        let start = failed.len().saturating_sub(last);
        for r in &failed[start..] {
            println!("{}\n", show_err(api, r, tty));
        }
        return Ok(());
    }

    let mut seen = HashSet::new();
    let mut ready = false;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(()),
            _ = tokio::time::sleep(Duration::from_secs(2)) => {
                if let Ok(mut rows) = show::activity(api, 100).await {
                    if !ready {
                        for r in &rows {
                            if let Some(id) = r.get("id").and_then(|v| v.as_u64()) {
                                seen.insert(id);
                            }
                        }
                        ready = true;
                        continue;
                    }
                    rows.sort_by_key(|r| r.get("id").and_then(|v| v.as_u64()).unwrap_or(0));
                    for r in rows {
                        if let Some(id) = r.get("id").and_then(|v| v.as_u64()) {
                            if seen.insert(id) && is_failed(&r) {
                                eprintln!("\n{}\n", show_err(api, &r, tty));
                            }
                        }
                    }
                }
            }
        }
    }
}
