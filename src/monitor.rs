use crate::api::{ApiClient, fmt_num, fmt_opt_num};
use crate::show;
use anyhow::Result;
use chrono::Local;
use futures_util::StreamExt;
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const THINK_OPEN: &[&str] = &[
    "<think>",
    "<|channel|>analysis",
    "<|start_thinking|>",
    "<thought>",
    "<|thought|>",
];
const THINK_CLOSE: &[&str] = &[
    "</think>",
    "<|end|>",
    "<|end_thinking|>",
    "</thought>",
    "<|/thought|>",
    "<channel|>",
];

struct InflightState {
    map: HashMap<String, Value>,
}

fn spawn_event_follower(api: ApiClient, state: Arc<Mutex<InflightState>>) {
    tokio::spawn(async move {
        loop {
            let Ok(resp) = api
                .http_no_timeout
                .get(api.url("/api/events"))
                .headers(api.headers())
                .send()
                .await
            else {
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            };
            let mut raw_buf: Vec<u8> = Vec::new();
            let mut stream = resp.bytes_stream();
            while let Some(Ok(bytes)) = stream.next().await {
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
                    if env.get("type").and_then(|v| v.as_str()) != Some("inflight") {
                        continue;
                    }
                    let data_s = env.get("data").and_then(|v| v.as_str()).unwrap_or("{}");
                    let Ok(d) = serde_json::from_str::<Value>(data_s) else {
                        continue;
                    };
                    if let Ok(mut guard) = state.lock() {
                        match d.get("operation").and_then(|v| v.as_str()).unwrap_or("") {
                            "snapshot" => {
                                guard.map.clear();
                                if let Some(arr) = d.get("requests").and_then(|v| v.as_array()) {
                                    for q in arr {
                                        if let Some(id) = q.get("id").and_then(|v| {
                                            v.as_str()
                                                .map(|s| s.to_string())
                                                .or_else(|| v.as_u64().map(|n| n.to_string()))
                                        }) {
                                            guard.map.insert(id, q.clone());
                                        }
                                    }
                                }
                            }
                            "upsert" => {
                                if let Some(q) = d.get("request").filter(|v| !v.is_null()) {
                                    if let Some(id) = q.get("id").and_then(|v| {
                                        v.as_str()
                                            .map(|s| s.to_string())
                                            .or_else(|| v.as_u64().map(|n| n.to_string()))
                                    }) {
                                        guard.map.insert(id, q.clone());
                                    }
                                }
                            }
                            "remove" => {
                                if let Some(id) = d.get("id").and_then(|v| {
                                    v.as_str()
                                        .map(|s| s.to_string())
                                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                                }) {
                                    guard.map.remove(&id);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });
}

fn requests_for(state: &Arc<Mutex<InflightState>>, model: &str) -> Vec<Value> {
    let skip = [
        "/health",
        "/v1/models",
        "/slots",
        "/props",
        "/api/",
        "/logs",
        "/upstream/",
    ];
    let Ok(guard) = state.lock() else {
        return Vec::new();
    };
    guard
        .map
        .values()
        .filter(|q| {
            let m = q
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .split(':')
                .next()
                .unwrap_or("");
            let path = q.get("req_path").and_then(|v| v.as_str()).unwrap_or("");
            m == model && !skip.iter().any(|s| path.starts_with(s))
        })
        .cloned()
        .collect()
}

fn who_req(q: &Value) -> String {
    let ip = q.get("remote_ip").and_then(|v| v.as_str()).unwrap_or("");
    let hdrs = q.get("req_headers");
    let ua = hdrs
        .and_then(|h| h.get("User-Agent").or_else(|| h.get("user-agent")))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let name = if ip.is_empty() || ip == "127.0.0.1" || ip == "::1" {
        "this PC"
    } else {
        ip
    };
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

fn thinking_mode(params: &Value, prompt: &str) -> &'static str {
    let gp = params
        .get("generation_prompt")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let tail_chars: Vec<char> = prompt.chars().collect();
    let tail: String = tail_chars
        .iter()
        .skip(tail_chars.len().saturating_sub(200))
        .collect();
    let probe = if !gp.is_empty() { gp } else { tail.as_str() };
    if THINK_CLOSE.iter().any(|c| probe.contains(c)) && THINK_OPEN.iter().any(|o| probe.contains(o))
    {
        return "off";
    }
    let last40_chars: Vec<char> = probe.chars().collect();
    let last40: String = last40_chars
        .iter()
        .skip(last40_chars.len().saturating_sub(40))
        .collect();
    let rtrim = probe.trim_end();
    if THINK_OPEN.iter().any(|o| rtrim.ends_with(o))
        || THINK_OPEN.iter().any(|o| last40.contains(o))
    {
        return "on";
    }
    "n/a"
}

fn phase(slot: &Value, mode: &str) -> &'static str {
    let busy = slot
        .get("is_processing")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !busy {
        return "idle";
    }
    let nt = slot
        .get("next_token")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .unwrap_or(&Value::Null);
    let n_dec = nt.get("n_decoded").and_then(|v| v.as_u64()).unwrap_or(0);
    if n_dec == 0 {
        return "reading";
    }
    let generated = slot.get("generated").and_then(|v| v.as_str()).unwrap_or("");
    if mode == "on" && !THINK_CLOSE.iter().any(|c| generated.contains(c)) {
        return "thinking";
    }
    if mode == "n/a"
        && THINK_OPEN.iter().any(|o| generated.contains(o))
        && !THINK_CLOSE.iter().any(|c| generated.contains(c))
    {
        return "thinking";
    }
    "answering"
}

fn last_user_text(prompt: &str) -> &str {
    let markers = [
        ("<|im_start|>user\n", "<|im_end|>"),
        ("<start_of_turn>user\n", "<end_of_turn>"),
        ("<|turn>user\n", "<turn|>"),
        ("<|start_header_id|>user<|end_header_id|>", "<|eot_id|>"),
        ("[INST]", "[/INST]"),
        ("<|user|>", "<|end|>"),
    ];
    for (start, end) in markers {
        if let Some(i) = prompt.rfind(start) {
            let seg = &prompt[i + start.len()..];
            return match seg.find(end) {
                Some(j) => &seg[..j],
                None => seg,
            };
        }
    }
    let mut idx = prompt.len().saturating_sub(300);
    while idx < prompt.len() && !prompt.is_char_boundary(idx) {
        idx += 1;
    }
    &prompt[idx..]
}

fn count_turns(prompt: &str) -> usize {
    [
        "<|im_start|>user",
        "<start_of_turn>user",
        "<|turn>user",
        "<|start_header_id|>user",
        "[INST]",
    ]
    .iter()
    .map(|t| prompt.matches(t).count())
    .sum()
}

fn media_count(text: &str) -> usize {
    let re =
        Regex::new(r"<__media__>|<\|vision_start\|>|<start_of_image>|<\|image\|>|<image>").unwrap();
    re.find_iter(text).count()
}

fn settings_text(params: &Value) -> String {
    let mut bits = Vec::new();
    if let Some(t) = params.get("temperature").and_then(|v| v.as_f64()) {
        bits.push(format!("temp {t:.2}"));
    }
    for (k, lab) in [("top_p", "top_p"), ("top_k", "top_k"), ("min_p", "min_p")] {
        if let Some(v) = params.get(k) {
            if let Some(f) = v.as_f64() {
                if f != 0.0 && f != 1.0 && f != -1.0 && !(k == "min_p" && f <= 0.0) {
                    if v.is_i64() || v.is_u64() {
                        bits.push(format!("{lab} {}", v));
                    } else {
                        bits.push(format!("{lab} {f:.3}"));
                    }
                }
            }
        }
    }
    for (k, lab) in [
        ("presence_penalty", "presence"),
        ("repeat_penalty", "repeat"),
    ] {
        if let Some(f) = params.get(k).and_then(|v| v.as_f64()) {
            if f != 0.0 && f != 1.0 {
                bits.push(format!("{lab} {f:.3}"));
            }
        }
    }
    let mx = params
        .get("max_tokens")
        .or_else(|| params.get("n_predict"))
        .and_then(|v| v.as_i64());
    match mx {
        None | Some(-1) => bits.push("answer limit: none".into()),
        Some(n) if n >= 0 => bits.push(format!("answer limit: {} tokens", fmt_num(n as u64))),
        _ => {}
    }
    if params
        .get("grammar")
        .and_then(|v| v.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false)
    {
        bits.push("structured output (JSON/grammar)".into());
    }
    if params
        .get("grammar_triggers")
        .and_then(|v| v.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(false)
    {
        bits.push("tools available".into());
    }
    if params.get("stream").and_then(|v| v.as_bool()) == Some(false) {
        bits.push("not streamed".into());
    }
    if let Some(cf) = params
        .get("chat_format")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        bits.push(format!("format {cf}"));
    }
    bits.join(" · ")
}

fn effort_of(req: &Value) -> String {
    let mut bits = Vec::new();
    let eff = req
        .get("reasoning_effort")
        .and_then(|v| v.as_str())
        .or_else(|| {
            req.get("reasoning")
                .and_then(|r| r.get("effort"))
                .and_then(|v| v.as_str())
        });
    if let Some(e) = eff {
        bits.push(format!("effort {e}"));
    }
    if let Some(k) = req.get("chat_template_kwargs") {
        if let Some(b) = k.get("enable_thinking").and_then(|v| v.as_bool()) {
            bits.push(if b {
                "thinking on".into()
            } else {
                "thinking off".into()
            });
        } else if let Some(t) = k.get("thinking") {
            bits.push(format!("thinking {t}"));
        }
    }
    for key in [
        "thinking_budget_tokens",
        "reasoning_budget",
        "thinking_budget",
        "max_thinking_tokens",
    ] {
        if let Some(v) = req.get(key).filter(|v| !v.is_null()) {
            bits.push(format!("thinking budget {v}"));
        }
    }
    if let Some(bt) = req
        .get("thinking")
        .and_then(|t| t.get("budget_tokens"))
        .filter(|v| !v.is_null())
    {
        bits.push(format!("thinking budget {bt}"));
    }
    if bits.is_empty() {
        "model default".into()
    } else {
        bits.join(", ")
    }
}

fn mib(x: f64) -> String {
    if x >= 1024.0 {
        format!("{:.1} GB", x / 1024.0)
    } else {
        format!("{x:.0} MB")
    }
}

fn bar(frac: f64, width: usize, tty: bool) -> String {
    let (dim, yel, off) = if tty {
        ("\x1b[2m", "\x1b[33m", "\x1b[0m")
    } else {
        ("", "", "")
    };
    let f = frac.clamp(0.0, 1.0);
    let full = (f * width as f64) as usize;
    let col = if f > 0.85 { yel } else { "" };
    format!(
        "{col}{}{dim}{}{off}",
        "█".repeat(full),
        "░".repeat(width.saturating_sub(full))
    )
}

#[derive(Debug, Clone)]
pub struct GpuInfo {
    pub name: String,
    pub used: f64,
    pub total: f64,
    pub util: String,
    pub temp: String,
    pub power: String,
}

#[derive(Debug, Clone, Default)]
pub struct RamInfo {
    pub total_mib: f64,
    pub used_mib: f64,
    pub server_rss_mib: f64,
}

#[derive(Debug, Clone, Default)]
pub struct DiskInfo {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
    pub models_bytes: u64,
    pub models_dir: String,
}

#[derive(Debug, Clone, Default)]
pub struct LoadReport {
    pub layers: Option<(u64, u64)>,
    pub w_gpu: Option<f64>,
    pub w_cpu: Option<f64>,
    pub kv_mib: Option<f64>,
    pub kv_cells: Option<u64>,
    pub spare_vram_note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SlotSnapshot {
    pub ctx: u64,
    pub used: u64,
    pub busy: bool,
    pub phase: String,
    pub sender: String,
    pub elapsed_s: Option<f64>,
    pub waiting_count: usize,
    pub prompt_processed: u64,
    pub prompt_cache: u64,
    pub decoded: u64,
    pub live_tps: Option<f64>,
    pub n_remain: Option<i64>,
    pub thinking_mode: String,
    pub settings: String,
    pub question: String,
    pub images: usize,
    pub turns: usize,
    pub latest_snippet: String,
}

#[derive(Debug, Clone)]
pub struct LoadedModelSnapshot {
    pub id: String,
    pub state: String,
    pub ttl: Option<u64>,
    pub n_params: Option<u64>,
    pub size: Option<u64>,
    pub n_ctx: Option<u64>,
    pub n_ctx_train: Option<u64>,
    pub slots: Vec<SlotSnapshot>,
    pub last_finished: String,
    pub load_report: LoadReport,
}

#[derive(Debug, Clone)]
pub struct MonitorSnapshot {
    pub timestamp: String,
    pub server_online: bool,
    pub models: Vec<LoadedModelSnapshot>,
    pub gpu: Option<GpuInfo>,
    pub ram: RamInfo,
    pub disk: DiskInfo,
}

pub fn mib_str(x: f64) -> String {
    mib(x)
}

pub struct MonitorCollector {
    api: ApiClient,
    inflight: Arc<Mutex<InflightState>>,
    follower_handle: tokio::task::JoinHandle<()>,
    report_cache: HashMap<String, LoadReport>,
    last_cache: HashMap<u64, String>,
    last_decoded: HashMap<(String, u64), u64>,
    last_t: HashMap<(String, u64), Instant>,
    disk_t: Instant,
    cached_models_sz: u64,
    cached_du: (u64, u64, u64),
    tag_re: Regex,
}

impl Drop for MonitorCollector {
    fn drop(&mut self) {
        self.follower_handle.abort();
    }
}

impl MonitorCollector {
    pub fn new(api: ApiClient) -> Self {
        let inflight = Arc::new(Mutex::new(InflightState {
            map: HashMap::new(),
        }));
        let api_clone = api.clone();
        let st_clone = inflight.clone();
        let follower_handle = tokio::spawn(async move {
            loop {
                let Ok(resp) = api_clone
                    .http_no_timeout
                    .get(api_clone.url("/api/events"))
                    .headers(api_clone.headers())
                    .send()
                    .await
                else {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    continue;
                };
                let mut raw_buf: Vec<u8> = Vec::new();
                let mut stream = resp.bytes_stream();
                while let Some(Ok(bytes)) = stream.next().await {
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
                        if env.get("type").and_then(|v| v.as_str()) != Some("inflight") {
                            continue;
                        }
                        let data_s = env.get("data").and_then(|v| v.as_str()).unwrap_or("{}");
                        let Ok(d) = serde_json::from_str::<Value>(data_s) else {
                            continue;
                        };
                        if let Ok(mut guard) = st_clone.lock() {
                            match d.get("operation").and_then(|v| v.as_str()).unwrap_or("") {
                                "snapshot" => {
                                    guard.map.clear();
                                    if let Some(arr) = d.get("requests").and_then(|v| v.as_array())
                                    {
                                        for q in arr {
                                            if let Some(id) = q.get("id").and_then(|v| {
                                                v.as_str()
                                                    .map(|s| s.to_string())
                                                    .or_else(|| v.as_u64().map(|n| n.to_string()))
                                            }) {
                                                guard.map.insert(id, q.clone());
                                            }
                                        }
                                    }
                                }
                                "upsert" => {
                                    if let Some(q) = d.get("request").filter(|v| !v.is_null()) {
                                        if let Some(id) = q.get("id").and_then(|v| {
                                            v.as_str()
                                                .map(|s| s.to_string())
                                                .or_else(|| v.as_u64().map(|n| n.to_string()))
                                        }) {
                                            guard.map.insert(id, q.clone());
                                        }
                                    }
                                }
                                "remove" => {
                                    if let Some(id) = d.get("id").and_then(|v| {
                                        v.as_str()
                                            .map(|s| s.to_string())
                                            .or_else(|| v.as_u64().map(|n| n.to_string()))
                                    }) {
                                        guard.map.remove(&id);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });

        Self {
            api,
            inflight,
            follower_handle,
            report_cache: HashMap::new(),
            last_cache: HashMap::new(),
            last_decoded: HashMap::new(),
            last_t: HashMap::new(),
            disk_t: Instant::now() - Duration::from_secs(120),
            cached_models_sz: 0,
            cached_du: (0, 0, 0),
            tag_re: Regex::new(r"<[^>]{1,40}>").unwrap(),
        }
    }

    pub async fn collect(&mut self) -> MonitorSnapshot {
        let timestamp = Local::now().format("%H:%M:%S").to_string();
        let refresh_disk = self.disk_t.elapsed() > Duration::from_secs(60);
        let models_dir = self.api.cfg.models_dir.clone();
        let home_dir = self.api.cfg.home_dir.clone();
        let prev_sz = self.cached_models_sz;
        let prev_du = self.cached_du;

        let (gpu, (tot_mib, avail_mib), rss_mib, disk_res) =
            tokio::task::spawn_blocking(move || {
                let gpu = query_gpu();
                let mem = meminfo_mib();
                let rss = server_rss_mib();
                let disk = if refresh_disk {
                    let target = if models_dir.is_dir() {
                        &models_dir
                    } else {
                        &home_dir
                    };
                    let msz = if models_dir.is_dir() {
                        dir_size(&models_dir)
                    } else {
                        0
                    };
                    let du = disk_usage(target).unwrap_or((0, 0, 0));
                    (msz, du)
                } else {
                    (prev_sz, prev_du)
                };
                (gpu, mem, rss, disk)
            })
            .await
            .unwrap_or((None, (0.0, 0.0), 0.0, (prev_sz, prev_du)));

        if refresh_disk {
            self.disk_t = Instant::now();
            self.cached_models_sz = disk_res.0;
            self.cached_du = disk_res.1;
        }

        let ram = RamInfo {
            total_mib: tot_mib,
            used_mib: (tot_mib - avail_mib).max(0.0),
            server_rss_mib: rss_mib,
        };
        let disk = DiskInfo {
            total_bytes: self.cached_du.0,
            used_bytes: self.cached_du.1,
            free_bytes: self.cached_du.2,
            models_bytes: self.cached_models_sz,
            models_dir: self.api.cfg.models_dir.display().to_string(),
        };

        let Some(running) = self.api.get_json("/running", Duration::from_secs(3)).await else {
            return MonitorSnapshot {
                timestamp,
                server_online: false,
                models: Vec::new(),
                gpu,
                ram,
                disk,
            };
        };

        let mut models = Vec::new();
        let arr = running
            .get("running")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        for m in arr {
            let mid = m
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let state = m
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let ttl = m.get("ttl").and_then(|v| v.as_u64());
            if state != "ready" {
                models.push(LoadedModelSnapshot {
                    id: mid,
                    state,
                    ttl,
                    n_params: None,
                    size: None,
                    n_ctx: None,
                    n_ctx_train: None,
                    slots: Vec::new(),
                    last_finished: String::new(),
                    load_report: LoadReport::default(),
                });
                continue;
            }
            let info = self.api.model_info(&mid).await;
            let raw_slots = self
                .api
                .get_json(&format!("/upstream/{mid}/slots"), Duration::from_secs(3))
                .await
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
            let asking = requests_for(&self.inflight, &mid);
            let mut slots = Vec::new();
            for s in raw_slots {
                let ctx = s
                    .get("n_ctx")
                    .and_then(|v| v.as_u64())
                    .or(info.n_ctx)
                    .unwrap_or(0);
                let busy = s
                    .get("is_processing")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let used = s
                    .get("n_prompt_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let nt = s
                    .get("next_token")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .unwrap_or(&Value::Null);
                let dec = nt.get("n_decoded").and_then(|v| v.as_u64()).unwrap_or(0);
                let sid = s.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                let key = (mid.clone(), sid);
                let mut live_tps = None;
                if busy {
                    if let (Some(&prev_d), Some(&prev_t)) =
                        (self.last_decoded.get(&key), self.last_t.get(&key))
                    {
                        let dt = prev_t.elapsed().as_secs_f64();
                        if dec > prev_d && dt > 0.0 {
                            live_tps = Some((dec - prev_d) as f64 / dt);
                        }
                    }
                }
                self.last_decoded.insert(key.clone(), dec);
                self.last_t.insert(key, Instant::now());

                if !busy {
                    slots.push(SlotSnapshot {
                        ctx,
                        used,
                        busy: false,
                        phase: "idle".into(),
                        sender: String::new(),
                        elapsed_s: None,
                        waiting_count: 0,
                        prompt_processed: 0,
                        prompt_cache: 0,
                        decoded: 0,
                        live_tps: None,
                        n_remain: None,
                        thinking_mode: "n/a".into(),
                        settings: String::new(),
                        question: String::new(),
                        images: 0,
                        turns: 0,
                        latest_snippet: String::new(),
                    });
                    continue;
                }

                let params = s.get("params").unwrap_or(&Value::Null);
                let prompt = s.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
                let generated = s.get("generated").and_then(|v| v.as_str()).unwrap_or("");
                let mode = thinking_mode(params, prompt);
                let ph = phase(&s, mode);
                let (sender, elapsed_s) = if let Some(q) = asking.first() {
                    let el = q
                        .get("elapsed_ms")
                        .and_then(|v| v.as_f64())
                        .map(|ms| ms / 1000.0);
                    (who_req(q), el)
                } else {
                    ("unknown sender".to_string(), None)
                };
                let prompt_processed = s
                    .get("n_prompt_tokens_processed")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let prompt_cache = s
                    .get("n_prompt_tokens_cache")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let n_remain = nt.get("n_remain").and_then(|v| v.as_i64());
                let ask = last_user_text(prompt);
                let turns = count_turns(prompt);
                let images = media_count(ask);
                let stripped = self.tag_re.replace_all(ask, " ");
                let question = show::one_line(&stripped, 90);
                let latest_snippet = if !generated.is_empty() {
                    let tail = if ph == "answering" {
                        generated.rsplit("</think>").next().unwrap_or(generated)
                    } else {
                        generated
                    };
                    let joined = tail.split_whitespace().collect::<Vec<_>>().join(" ");
                    let jc: Vec<char> = joined.chars().collect();
                    jc.iter().skip(jc.len().saturating_sub(95)).collect()
                } else {
                    String::new()
                };

                slots.push(SlotSnapshot {
                    ctx,
                    used,
                    busy: true,
                    phase: ph.to_string(),
                    sender,
                    elapsed_s,
                    waiting_count: asking.len(),
                    prompt_processed,
                    prompt_cache,
                    decoded: dec,
                    live_tps,
                    n_remain,
                    thinking_mode: mode.to_string(),
                    settings: settings_text(params),
                    question,
                    images,
                    turns,
                    latest_snippet,
                });
            }

            let last_fin = last_finished(&self.api, &mid, &mut self.last_cache).await;
            let mut lr = load_report(&self.api, &mid, &mut self.report_cache).await;
            if let (Some(kv_mib), Some(kv_cells)) = (lr.kv_mib, lr.kv_cells) {
                let per_tok = if kv_cells > 0 {
                    kv_mib / kv_cells as f64
                } else {
                    0.0
                };
                if let Some(ref g) = gpu {
                    if per_tok > 0.0 {
                        let spare = (g.total - g.used - 300.0).max(0.0);
                        if spare > 50.0 {
                            let more = (spare / per_tok) as u64;
                            let est = kv_cells + more;
                            let capped = info.n_ctx_train.map(|m| est.min(m)).unwrap_or(est);
                            lr.spare_vram_note = Some(format!(
                                "spare VRAM {}: ~{} more ctx tokens (~{} total), or more layers",
                                mib(spare),
                                fmt_num(more),
                                fmt_num(capped)
                            ));
                        }
                    }
                }
            }

            models.push(LoadedModelSnapshot {
                id: mid,
                state,
                ttl,
                n_params: info.n_params,
                size: info.size,
                n_ctx: info.n_ctx,
                n_ctx_train: info.n_ctx_train,
                slots,
                last_finished: last_fin,
                load_report: lr,
            });
        }

        MonitorSnapshot {
            timestamp,
            server_online: true,
            models,
            gpu,
            ram,
            disk,
        }
    }
}

fn query_gpu() -> Option<GpuInfo> {
    let out = Command::new("nvidia-smi")
        .args([
            "--query-gpu=name,memory.used,memory.total,utilization.gpu,temperature.gpu,power.draw",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()?;
    let line = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()?
        .to_string();
    let p: Vec<&str> = line.split(',').map(|s| s.trim()).collect();
    if p.len() < 6 {
        return None;
    }
    Some(GpuInfo {
        name: p[0].to_string(),
        used: p[1].parse().ok()?,
        total: p[2].parse().ok()?,
        util: p[3].to_string(),
        temp: p[4].to_string(),
        power: p[5].to_string(),
    })
}

fn meminfo_mib() -> (f64, f64) {
    let Ok(txt) = fs::read_to_string("/proc/meminfo") else {
        return (0.0, 0.0);
    };
    let mut tot = 0.0;
    let mut avail = 0.0;
    for line in txt.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            tot = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0)
                / 1024.0;
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0)
                / 1024.0;
        }
    }
    (tot, avail)
}

fn server_rss_mib() -> f64 {
    let Ok(rd) = fs::read_dir("/proc") else {
        return 0.0;
    };
    let mut total = 0.0;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let cmd_path = format!("/proc/{name}/cmdline");
        if let Ok(cmd) = fs::read(&cmd_path) {
            let first = cmd.split(|&b| b == 0).next().unwrap_or(&[]);
            if first.windows(12).any(|w| w == b"llama-server") {
                if let Ok(st) = fs::read_to_string(format!("/proc/{name}/status")) {
                    for line in st.lines() {
                        if let Some(rest) = line.strip_prefix("VmRSS:") {
                            total += rest
                                .split_whitespace()
                                .next()
                                .and_then(|s| s.parse::<f64>().ok())
                                .unwrap_or(0.0)
                                / 1024.0;
                        }
                    }
                }
            }
        }
    }
    total
}

fn dir_size(path: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(path) else { return 0 };
    let mut total = 0u64;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total += dir_size(&p);
        } else if let Ok(m) = p.metadata() {
            total += m.len();
        }
    }
    total
}

fn disk_usage(path: &Path) -> Option<(u64, u64, u64)> {
    #[cfg(unix)]
    {
        let c_path = std::ffi::CString::new(path.to_string_lossy().as_bytes()).ok()?;
        unsafe {
            let mut st: libc::statvfs = std::mem::zeroed();
            if libc::statvfs(c_path.as_ptr(), &mut st) == 0 {
                let total = (st.f_blocks as u64).saturating_mul(st.f_frsize as u64);
                let free = (st.f_bavail as u64).saturating_mul(st.f_frsize as u64);
                let used =
                    total.saturating_sub((st.f_bfree as u64).saturating_mul(st.f_frsize as u64));
                return Some((total, used, free));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    None
}

async fn load_report(
    api: &ApiClient,
    mid: &str,
    cache: &mut HashMap<String, LoadReport>,
) -> LoadReport {
    if let Some(r) = cache.get(mid) {
        return r.clone();
    }
    let mut buf = Vec::new();
    if let Ok(Ok(resp)) = tokio::time::timeout(
        Duration::from_millis(1200),
        api.http_no_timeout
            .get(api.url(&format!("/logs/stream/{mid}")))
            .headers(api.headers())
            .send(),
    )
    .await
    {
        let mut stream = resp.bytes_stream();
        while buf.len() < 4_000_000 {
            match tokio::time::timeout(Duration::from_millis(1000), stream.next()).await {
                Ok(Some(Ok(chunk))) => buf.extend_from_slice(&chunk),
                _ => break,
            }
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let block = if let Some(idx) = text.rfind("llama_model_loader: loaded meta data") {
        &text[idx..]
    } else {
        let mut s = text.len().saturating_sub(60_000);
        while s < text.len() && !text.is_char_boundary(s) {
            s += 1;
        }
        &text[s..]
    };

    let mut r = LoadReport::default();
    let re_layers = Regex::new(r"offloaded (\d+)/(\d+) layers to GPU").unwrap();
    if let Some(cap) = re_layers.captures_iter(block).last() {
        if let (Ok(a), Ok(b)) = (cap[1].parse(), cap[2].parse()) {
            r.layers = Some((a, b));
        }
    }
    let re_w = Regex::new(r"load_tensors:\s+(\S+) model buffer size =\s+([\d.]+) MiB").unwrap();
    let mut gpu_w = 0.0;
    let mut cpu_w = 0.0;
    for cap in re_w.captures_iter(block) {
        let dev = &cap[1];
        let sz: f64 = cap[2].parse().unwrap_or(0.0);
        if dev.starts_with("CUDA") {
            gpu_w += sz;
        } else {
            cpu_w += sz;
        }
    }
    if gpu_w > 0.0 || cpu_w > 0.0 {
        r.w_gpu = Some(gpu_w);
        r.w_cpu = Some(cpu_w);
    }
    let re_kv = Regex::new(r"llama_kv_cache: size =\s+([\d.]+) MiB \(\s*(\d+) cells").unwrap();
    if let Some(cap) = re_kv.captures_iter(block).last() {
        if let (Ok(sz), Ok(cells)) = (cap[1].parse(), cap[2].parse()) {
            r.kv_mib = Some(sz);
            r.kv_cells = Some(cells);
        }
    }
    if r.kv_cells.is_some() {
        cache.insert(mid.to_string(), r.clone());
    }
    r
}

async fn last_finished(api: &ApiClient, mid: &str, cache: &mut HashMap<u64, String>) -> String {
    let Ok(rows) = show::activity(api, 30).await else {
        return String::new();
    };
    let best = rows
        .into_iter()
        .filter(|r| {
            let m = r
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .split(':')
                .next()
                .unwrap_or("");
            let p = r.get("req_path").and_then(|v| v.as_str()).unwrap_or("");
            m == mid && p.starts_with("/v1/")
        })
        .max_by_key(|r| r.get("id").and_then(|v| v.as_u64()).unwrap_or(0));
    let Some(r) = best else { return String::new() };
    let id = r.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
    if let Some(cached) = cache.get(&id) {
        return cached.clone();
    }
    let mut eff = "?".to_string();
    if let Some(cap) = show::capture(api, &r).await {
        eff = effort_of(&show::parse_capture(&cap).request);
    }
    let t = r.get("tokens").unwrap_or(&Value::Null);
    let inp = t.get("input_tokens").and_then(|v| v.as_u64());
    let outp = t.get("output_tokens").and_then(|v| v.as_u64());
    let think = t
        .get("reasoning_tokens")
        .and_then(|v| v.as_i64())
        .unwrap_or(-1);
    let tps = t
        .get("tokens_per_second")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let st = r
        .get("resp_status_code")
        .and_then(|v| v.as_u64())
        .unwrap_or(200);
    let ts: String = r
        .get("timestamp")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .chars()
        .skip(11)
        .take(8)
        .collect();
    let src = r
        .get("src")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .replace("ip:", "");
    let dur = r.get("duration_ms").and_then(|v| v.as_f64()).unwrap_or(0.0) / 1000.0;
    let line = format!(
        "#{id} {ts} {src} · {}{eff} · read {} · wrote {}{}{tps_s} · {dur:.0}s   (llm show {id})",
        if st >= 400 {
            format!("FAILED {st} · ")
        } else {
            String::new()
        },
        fmt_opt_num(inp),
        fmt_opt_num(outp),
        if think > 0 {
            format!(" ({} thinking)", fmt_num(think as u64))
        } else {
            String::new()
        },
        tps_s = if tps > 0.0 {
            format!(" · {tps:.1} tok/s")
        } else {
            String::new()
        },
    );
    cache.insert(id, line.clone());
    line
}

pub async fn cmd_monitor(api: &ApiClient, once: bool) -> Result<()> {
    let tty = io::stdout().is_terminal();
    let (b, d, y, o) = if tty {
        ("\x1b[1m", "\x1b[2m", "\x1b[33m", "\x1b[0m")
    } else {
        ("", "", "", "")
    };
    let inflight = Arc::new(Mutex::new(InflightState {
        map: HashMap::new(),
    }));
    spawn_event_follower(api.clone(), inflight.clone());
    let tag_re = Regex::new(r"<[^>]{1,40}>").unwrap();

    let mut report_cache = HashMap::new();
    let mut last_cache = HashMap::new();
    let mut last_decoded: HashMap<(String, u64), u64> = HashMap::new();
    let mut last_t: HashMap<(String, u64), Instant> = HashMap::new();
    let mut disk_t = Instant::now() - Duration::from_secs(120);
    let mut cached_models_sz = 0u64;
    let mut cached_du = (0u64, 0u64, 0u64);

    if once {
        tokio::time::sleep(Duration::from_millis(1200)).await;
    }

    loop {
        let mut lines = Vec::new();
        let now = Local::now().format("%H:%M:%S");
        lines.push(format!(
            "{b}llm monitor{o}  {d}{now} · llama-swap on {} · Ctrl+C to quit{o}",
            api.host
        ));
        lines.push(String::new());

        match api.get_json("/running", Duration::from_secs(5)).await {
            None => {
                lines.push(format!(
                    "{y}llama-swap is not running.{o} Start it with: llm start"
                ));
            }
            Some(running) => {
                let models = running
                    .get("running")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                if models.is_empty() {
                    lines.push("No model loaded. A model starts when the first request arrives (analyze, chat, an app).".into());
                }
                for m in models {
                    let mid = m
                        .get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let state = m.get("state").and_then(|v| v.as_str()).unwrap_or("");
                    let ttl = m
                        .get("ttl")
                        .and_then(|v| v.as_u64())
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "?".into());
                    lines.push(format!(
                        "{b}Model{o}    {mid}  {d}({state}, unloads after {ttl}s idle){o}"
                    ));
                    if state != "ready" {
                        continue;
                    }
                    let info = api.model_info(&mid).await;
                    if let (Some(np), Some(sz)) = (info.n_params, info.size) {
                        lines.push(format!(
                            "         {:.1}B parameters, file {:.1} GB",
                            np as f64 / 1e9,
                            sz as f64 / 1e9
                        ));
                    }
                    let slots = api
                        .get_json(&format!("/upstream/{mid}/slots"), Duration::from_secs(5))
                        .await
                        .and_then(|v| v.as_array().cloned())
                        .unwrap_or_default();
                    let asking = requests_for(&inflight, &mid);
                    for s in slots {
                        let ctx = s
                            .get("n_ctx")
                            .and_then(|v| v.as_u64())
                            .or(info.n_ctx)
                            .unwrap_or(0);
                        let busy = s
                            .get("is_processing")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let used = s
                            .get("n_prompt_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                        let nt = s
                            .get("next_token")
                            .and_then(|v| v.as_array())
                            .and_then(|a| a.first())
                            .unwrap_or(&Value::Null);
                        let dec = nt.get("n_decoded").and_then(|v| v.as_u64()).unwrap_or(0);
                        let sid = s.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                        let key = (mid.clone(), sid);
                        let mut rate = String::new();
                        if busy {
                            if let (Some(&prev_d), Some(&prev_t)) =
                                (last_decoded.get(&key), last_t.get(&key))
                            {
                                let dt = prev_t.elapsed().as_secs_f64();
                                if dec > prev_d && dt > 0.0 {
                                    rate = format!("{:.1} tok/s", (dec - prev_d) as f64 / dt);
                                }
                            }
                        }
                        last_decoded.insert(key.clone(), dec);
                        last_t.insert(key, Instant::now());
                        let frac = if ctx > 0 {
                            used as f64 / ctx as f64
                        } else {
                            0.0
                        };
                        let ctx_tail = if ctx > 0 {
                            format!(
                                " ({:.0}%, {} left)",
                                frac * 100.0,
                                fmt_num(ctx.saturating_sub(used))
                            )
                        } else {
                            String::new()
                        };
                        lines.push(format!(
                            "Context  {} {} / {} tokens{ctx_tail}",
                            bar(frac, 24, tty),
                            fmt_num(used),
                            fmt_num(ctx)
                        ));
                        if !busy {
                            lines.push(format!("Now      {d}idle: the model is loaded but not working (GPU nearly idle){o}"));
                            continue;
                        }
                        let params = s.get("params").unwrap_or(&Value::Null);
                        let prompt = s.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
                        let generated = s.get("generated").and_then(|v| v.as_str()).unwrap_or("");
                        let mode = thinking_mode(params, prompt);
                        let ph = phase(&s, mode);
                        let (src, el_s) = if let Some(q) = asking.first() {
                            let el = q.get("elapsed_ms").and_then(|v| v.as_f64()).unwrap_or(0.0)
                                / 1000.0;
                            (who_req(q), format!(" · {el:.0}s so far"))
                        } else {
                            ("unknown sender".to_string(), String::new())
                        };
                        let extra_q = if asking.len() > 1 {
                            format!(" · {} waiting/running", asking.len())
                        } else {
                            String::new()
                        };
                        lines.push(format!("Request  from {b}{src}{o}{el_s}{extra_q}"));
                        let label = match ph {
                            "reading" => format!("{y}READING the input{o}"),
                            "thinking" => format!("{y}THINKING{o}"),
                            "answering" => format!("{y}WRITING the answer{o}"),
                            other => other.to_string(),
                        };
                        if ph == "reading" {
                            let done = s
                                .get("n_prompt_tokens_processed")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0);
                            let cache = s
                                .get("n_prompt_tokens_cache")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0);
                            lines.push(format!("Now      {label}: {} tokens in the prompt, {} reused from cache, {} new processed", fmt_num(used), fmt_num(cache), fmt_num(done)));
                        } else {
                            let left = nt.get("n_remain").and_then(|v| v.as_i64());
                            let left_s = left
                                .filter(|&n| n >= 0)
                                .map(|n| format!(" · up to {} more allowed", fmt_num(n as u64)))
                                .unwrap_or_default();
                            let rate_s = if !rate.is_empty() {
                                format!(" · {rate}")
                            } else {
                                String::new()
                            };
                            lines.push(format!(
                                "Now      {label} · {} tokens written{rate_s}{left_s}",
                                fmt_num(dec)
                            ));
                        }
                        let mode_desc = match mode {
                            "on" => " (the model reasons before answering)",
                            "off" => " (answers directly)",
                            _ => " (not a thinking model, or not detectable)",
                        };
                        lines.push(format!("Thinking {mode}{mode_desc}"));
                        lines.push(format!("Settings {d}{}{o}", settings_text(params)));
                        let ask = last_user_text(prompt);
                        let turns = count_turns(prompt);
                        let imgs = media_count(ask);
                        let stripped = tag_re.replace_all(ask, " ");
                        let img_s = if imgs > 0 {
                            format!(" (+{imgs} image{})", if imgs > 1 { "s" } else { "" })
                        } else {
                            String::new()
                        };
                        let turn_s = if turns > 1 {
                            format!(" {d}· turn {turns} of the conversation{o}")
                        } else {
                            String::new()
                        };
                        lines.push(format!(
                            "Question {d}{}{o}{img_s}{turn_s}",
                            show::one_line(&stripped, 90)
                        ));
                        if !generated.is_empty() {
                            let tail = if ph == "answering" {
                                generated.rsplit("</think>").next().unwrap_or(generated)
                            } else {
                                generated
                            };
                            let joined = tail.split_whitespace().collect::<Vec<_>>().join(" ");
                            let jc: Vec<char> = joined.chars().collect();
                            let last_words: String =
                                jc.iter().skip(jc.len().saturating_sub(95)).collect();
                            lines.push(format!("Latest   {d}…{last_words}{o}"));
                        }
                    }
                    let last = last_finished(api, &mid, &mut last_cache).await;
                    if !last.is_empty() {
                        lines.push(format!("Last     {d}{last}{o}"));
                    }
                    let lr = load_report(api, &mid, &mut report_cache).await;
                    if let Some(mx) = info.n_ctx_train {
                        lines.push(format!(
                            "         configured context {} tokens · model maximum {}",
                            fmt_opt_num(info.n_ctx),
                            fmt_num(mx)
                        ));
                    }
                    if let Some((a, b_)) = lr.layers {
                        let note = if a >= b_ {
                            String::new()
                        } else {
                            format!(" {d}(rest on the CPU: slower){o}")
                        };
                        lines.push(format!("Layout   {a}/{b_} layers on the GPU{note}"));
                    }
                    if let (Some(wg), Some(wc)) = (lr.w_gpu, lr.w_cpu) {
                        lines.push(format!("Weights  {} on GPU · {} in RAM", mib(wg), mib(wc)));
                    }
                    if let (Some(kv_mib), Some(kv_cells)) = (lr.kv_mib, lr.kv_cells) {
                        let per_tok = if kv_cells > 0 {
                            kv_mib / kv_cells as f64
                        } else {
                            0.0
                        };
                        let mut extra = String::new();
                        if let Some(g) = query_gpu() {
                            if per_tok > 0.0 {
                                let spare = (g.total - g.used - 300.0).max(0.0);
                                if spare > 50.0 {
                                    let more = (spare / per_tok) as u64;
                                    let est = kv_cells + more;
                                    let capped =
                                        info.n_ctx_train.map(|m| est.min(m)).unwrap_or(est);
                                    extra = format!(
                                        "\n         {d}spare GPU memory {}: room for about {} more tokens of context (≈{} total), or for more model layers{o}",
                                        mib(spare),
                                        fmt_num(more),
                                        fmt_num(capped)
                                    );
                                }
                            }
                        }
                        lines.push(format!(
                            "KV cache {} for {} tokens ({:.0} KB per token){extra}",
                            mib(kv_mib),
                            fmt_num(kv_cells),
                            per_tok * 1024.0
                        ));
                    }
                    lines.push(String::new());
                }
                if let Some(g) = query_gpu() {
                    let frac = if g.total > 0.0 { g.used / g.total } else { 0.0 };
                    lines.push(format!(
                        "{b}GPU{o}      {} {} / {} · {}% busy · {}°C · {} W  {d}{}{o}",
                        bar(frac, 24, tty),
                        mib(g.used),
                        mib(g.total),
                        g.util,
                        g.temp,
                        g.power,
                        g.name
                    ));
                } else {
                    lines.push(format!(
                        "{b}GPU{o}      {d}nvidia-smi not available (driver not loaded?){o}"
                    ));
                }
                let (tot, avail) = meminfo_mib();
                let used = tot - avail;
                let mfrac = if tot > 0.0 { used / tot } else { 0.0 };
                lines.push(format!(
                    "{b}RAM{o}      {} {} / {} used · llama-server {}",
                    bar(mfrac, 24, tty),
                    mib(used),
                    mib(tot),
                    mib(server_rss_mib())
                ));
                if disk_t.elapsed() > Duration::from_secs(60) {
                    disk_t = Instant::now();
                    let target = if api.cfg.models_dir.is_dir() {
                        &api.cfg.models_dir
                    } else {
                        &api.cfg.home_dir
                    };
                    cached_models_sz = if api.cfg.models_dir.is_dir() {
                        dir_size(&api.cfg.models_dir)
                    } else {
                        0
                    };
                    cached_du = disk_usage(target).unwrap_or((0, 0, 0));
                }
                let (dtot, dused, dfree) = cached_du;
                let dfrac = if dtot > 0 {
                    dused as f64 / dtot as f64
                } else {
                    0.0
                };
                lines.push(format!(
                    "{b}Disk{o}     {} {:.1} GB free of {:.0} GB · models {:.1} GB in {}",
                    bar(dfrac, 24, tty),
                    dfree as f64 / 1e9,
                    dtot as f64 / 1e9,
                    cached_models_sz as f64 / 1e9,
                    api.cfg.models_dir.display()
                ));
            }
        }

        let frame = lines.join("\n");
        if once || !tty {
            println!("{frame}");
            return Ok(());
        }
        let mut out = io::stdout();
        let _ = write!(out, "\x1b[H\x1b[2J{frame}\n");
        let _ = out.flush();

        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!();
                return Ok(());
            }
            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
        }
    }
}
