use crate::config::AppConfig;
use crate::explain::format_failure;
use futures_util::StreamExt;
use reqwest::Client;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, IsTerminal, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

#[derive(Clone)]
pub struct ApiClient {
    pub cfg: AppConfig,
    pub host: String,
    pub http: Client,
    pub http_no_timeout: Client,
}

#[derive(Debug, Clone)]
pub enum StreamEvent {
    Status(String),
    PromptProgress {
        processed: u64,
        total: u64,
        cache: u64,
        rate_tps: f64,
    },
    ReasoningDelta(String),
    ContentDelta(String),
    Timings {
        predicted_n: u64,
        predicted_per_second: f64,
        cache_n: u64,
        prompt_n: u64,
        n_ctx: Option<u64>,
    },
}

impl ApiClient {
    pub fn new(cfg: &AppConfig, host_override: Option<&str>) -> Self {
        let host = host_override
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| cfg.local_host());
        let http = Client::builder().build().unwrap_or_else(|_| Client::new());
        let http_no_timeout = Client::builder().build().unwrap_or_else(|_| Client::new());
        Self {
            cfg: cfg.clone(),
            host,
            http,
            http_no_timeout,
        }
    }

    pub fn headers(&self) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(k) = self.cfg.api_key() {
            if let Ok(val) = HeaderValue::from_str(&format!("Bearer {k}")) {
                h.insert(AUTHORIZATION, val);
            }
        }
        h
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.host, path)
    }

    pub async fn get_json(&self, path: &str, timeout: Duration) -> Option<Value> {
        let resp = self
            .http
            .get(self.url(path))
            .headers(self.headers())
            .timeout(timeout)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json::<Value>().await.ok()
    }

    pub async fn get_json_checked(&self, path: &str, timeout: Duration) -> Result<Value, ApiError> {
        let resp = self
            .http
            .get(self.url(path))
            .headers(self.headers())
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| ApiError::Connection(e.to_string()))?;
        let text = resp
            .text()
            .await
            .map_err(|e| ApiError::Connection(e.to_string()))?;
        serde_json::from_str::<Value>(&text).map_err(|e| ApiError::InvalidJson(e.to_string()))
    }

    pub async fn model_info(&self, model: &str) -> ModelInfo {
        let base = model.split(':').next().unwrap_or(model);
        let Some(d) = self
            .get_json(
                &format!("/upstream/{base}/v1/models"),
                Duration::from_secs(5),
            )
            .await
        else {
            return ModelInfo::default();
        };
        let meta = d
            .get("data")
            .and_then(|v| v.get(0))
            .and_then(|v| v.get("meta"));
        let Some(m) = meta else {
            return ModelInfo::default();
        };
        ModelInfo {
            n_ctx: m.get("n_ctx").and_then(|v| v.as_u64()),
            n_ctx_train: m.get("n_ctx_train").and_then(|v| v.as_u64()),
            n_params: m.get("n_params").and_then(|v| v.as_u64()),
            size: m.get("size").and_then(|v| v.as_u64()),
        }
    }

    pub async fn server_snapshot(&self, model: &str) -> ServerSnapshot {
        let base = model.split(':').next().unwrap_or(model);
        let running = self
            .get_json("/running", Duration::from_secs(2))
            .await
            .and_then(|v| v.get("running").and_then(|r| r.as_array()).cloned())
            .unwrap_or_default();
        let mut loaded = HashMap::new();
        for m in running {
            if let Some(id) = m.get("model").and_then(|v| v.as_str()) {
                loaded.insert(id.to_string(), m);
            }
        }
        let mut busy = false;
        if loaded
            .get(base)
            .and_then(|v| v.get("state"))
            .and_then(|v| v.as_str())
            == Some("ready")
        {
            if let Some(Value::Array(slots)) = self
                .get_json(&format!("/upstream/{base}/slots"), Duration::from_secs(2))
                .await
            {
                busy = !slots.is_empty()
                    && slots.iter().all(|s| {
                        s.get("is_processing")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false)
                    });
            }
        }
        ServerSnapshot { loaded, busy }
    }

    pub async fn waiting_reason(&self, model: &str, before: &ServerSnapshot) -> String {
        let base = model.split(':').next().unwrap_or(model);
        let running_arr = self
            .get_json("/running", Duration::from_secs(2))
            .await
            .and_then(|v| v.get("running").and_then(|r| r.as_array()).cloned())
            .unwrap_or_default();
        let mut running = HashMap::new();
        for m in running_arr {
            if let Some(id) = m.get("model").and_then(|v| v.as_str()) {
                running.insert(id.to_string(), m);
            }
        }
        let mine = running.get(base);
        let state = mine
            .and_then(|m| m.get("state"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let others: Vec<&String> = before
            .loaded
            .iter()
            .filter(|(k, v)| {
                k.as_str() != base
                    && matches!(
                        v.get("state").and_then(|s| s.as_str()),
                        Some("ready") | Some("starting")
                    )
            })
            .map(|(k, _)| k)
            .collect();
        if state != "ready" {
            if state == "stopping" {
                return format!("{base} is being unloaded; it will be loaded again");
            }
            if !others.is_empty() {
                let joined = others
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return format!(
                    "switching models: {joined} was loaded and only one fits, so it is unloaded and {base} loaded instead"
                );
            }
            let ttl = mine
                .and_then(|m| m.get("ttl").and_then(|v| v.as_u64()))
                .or_else(|| {
                    before
                        .loaded
                        .get(base)
                        .and_then(|m| m.get("ttl").and_then(|v| v.as_u64()))
                })
                .unwrap_or(900);
            return format!(
                "loading {base} into memory (not loaded: first use since 'llm start', or unloaded after {ttl}s idle)"
            );
        }
        if before.busy {
            return format!(
                "{base} is busy with another request; yours waits its turn (see who: llm watch)"
            );
        }
        format!("{base} is loaded; reading your message")
    }

    pub async fn stream_chat_with_events(
        &self,
        mut body: Value,
        mut on_event: impl FnMut(StreamEvent) + Send,
    ) -> Result<(String, String, RunStats), ApiError> {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("stream".into(), json!(true));
            obj.insert("timings_per_token".into(), json!(true));
            obj.insert("return_progress".into(), json!(true));
            obj.insert("stream_options".into(), json!({"include_usage": true}));
        }
        let model = body
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let t0 = Instant::now();
        let before = self.server_snapshot(&model).await;

        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        let (status_tx, mut status_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let sp_client = self.clone();
        let sp_model = model.clone();
        let sp_handle = tokio::spawn(async move {
            let mut why = "waiting for the server".to_string();
            let mut checked = Instant::now() - Duration::from_secs(10);
            loop {
                tokio::select! {
                    _ = &mut stop_rx => break,
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {
                        if checked.elapsed() > Duration::from_secs(2) {
                            checked = Instant::now();
                            why = sp_client.waiting_reason(&sp_model, &before).await;
                        }
                        let _ = status_tx.send(format!("{why} ... {:.0}s", t0.elapsed().as_secs_f64()));
                    }
                }
            }
        });

        let send_fut = self
            .http
            .post(self.url("/v1/chat/completions"))
            .headers(self.headers())
            .timeout(Duration::from_secs(3600))
            .json(&body)
            .send();
        tokio::pin!(send_fut);

        let send_res = loop {
            tokio::select! {
                res = &mut send_fut => break res,
                Some(msg) = status_rx.recv() => {
                    on_event(StreamEvent::Status(msg));
                }
            }
        };

        let resp = match send_res {
            Ok(r) => r,
            Err(e) => {
                let _ = stop_tx.send(());
                let _ = sp_handle.await;
                return Err(ApiError::Connection(format!(
                    "Cannot reach the model server ({e}). Start it in another terminal with: llm start"
                )));
            }
        };

        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let raw = resp.text().await.unwrap_or_default();
            let _ = stop_tx.send(());
            let _ = sp_handle.await;
            let msg = serde_json::from_str::<Value>(&raw)
                .ok()
                .and_then(|j| {
                    if let Some(e) = j.get("error") {
                        if let Some(s) = e.as_str() {
                            return Some(s.to_string());
                        }
                        if let Some(s) = e.get("message").and_then(|m| m.as_str()) {
                            return Some(s.to_string());
                        }
                    }
                    j.get("message")
                        .and_then(|m| m.as_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or_else(|| raw.chars().take(1000).collect());
            return Err(ApiError::Server(format_failure(
                &self.cfg,
                &msg,
                Some(status),
                Some(&model),
                None,
                None,
                "   ",
            )));
        }

        let mut stop_tx_opt = Some(stop_tx);
        let mut info = ModelInfo::default();
        let mut answer = String::new();
        let mut reasoning = String::new();
        let mut think_chunks: u64 = 0;
        let mut think_tokens: Option<u64> = None;
        let mut tm = Value::Object(Default::default());
        let mut t_load: Option<f64> = None;
        let mut raw_buf: Vec<u8> = Vec::new();
        let mut stream = resp.bytes_stream();

        while let Some(chunk_res) = stream.next().await {
            while let Ok(msg) = status_rx.try_recv() {
                if t_load.is_none() {
                    on_event(StreamEvent::Status(msg));
                }
            }
            let bytes = match chunk_res {
                Ok(b) => b,
                Err(e) => {
                    if let Some(tx) = stop_tx_opt.take() {
                        let _ = tx.send(());
                    }
                    let _ = sp_handle.await;
                    return Err(ApiError::Connection(format!("Stream interrupted: {e}")));
                }
            };
            raw_buf.extend_from_slice(&bytes);
            while let Some(pos) = raw_buf.iter().position(|&b| b == b'\n') {
                let line_bytes: Vec<u8> = raw_buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line_bytes).trim().to_string();
                if !line.starts_with("data:") || line == "data: [DONE]" {
                    continue;
                }
                let Ok(chunk) = serde_json::from_str::<Value>(line[5..].trim()) else {
                    continue;
                };
                if t_load.is_none() {
                    t_load = Some(t0.elapsed().as_secs_f64());
                    if let Some(tx) = stop_tx_opt.take() {
                        let _ = tx.send(());
                    }
                    info = self.model_info(&model).await;
                }
                if let Some(t) = chunk.get("timings") {
                    if !t.is_null() {
                        tm = t.clone();
                        on_event(StreamEvent::Timings {
                            predicted_n: tm
                                .get("predicted_n")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0),
                            predicted_per_second: tm
                                .get("predicted_per_second")
                                .and_then(|v| v.as_f64())
                                .unwrap_or(0.0),
                            cache_n: tm.get("cache_n").and_then(|v| v.as_u64()).unwrap_or(0),
                            prompt_n: tm.get("prompt_n").and_then(|v| v.as_u64()).unwrap_or(0),
                            n_ctx: info.n_ctx,
                        });
                    }
                }
                if let Some(pp) = chunk.get("prompt_progress") {
                    let tot = pp.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
                    if tot > 0 {
                        let done = pp.get("processed").and_then(|v| v.as_u64()).unwrap_or(0);
                        let cache = pp.get("cache").and_then(|v| v.as_u64()).unwrap_or(0);
                        let time_ms = pp
                            .get("time_ms")
                            .and_then(|v| v.as_f64())
                            .unwrap_or(1.0)
                            .max(1.0);
                        let rate = (done.saturating_sub(cache)) as f64 / time_ms * 1000.0;
                        on_event(StreamEvent::PromptProgress {
                            processed: done,
                            total: tot,
                            cache,
                            rate_tps: rate,
                        });
                    }
                }
                let Some(d) = chunk
                    .get("choices")
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("delta"))
                else {
                    continue;
                };
                if let Some(rc) = d
                    .get("reasoning_content")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    think_chunks += 1;
                    reasoning.push_str(rc);
                    on_event(StreamEvent::ReasoningDelta(rc.to_string()));
                }
                if let Some(ct) = d
                    .get("content")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    if answer.is_empty() {
                        think_tokens = if think_chunks > 0 {
                            let pred = tm
                                .get("predicted_n")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(think_chunks + 1);
                            Some(pred.saturating_sub(1))
                        } else {
                            Some(0)
                        };
                    }
                    answer.push_str(ct);
                    on_event(StreamEvent::ContentDelta(ct.to_string()));
                }
            }
        }

        if let Some(tx) = stop_tx_opt.take() {
            let _ = tx.send(());
        }
        let _ = sp_handle.await;

        let final_think = think_tokens.unwrap_or_else(|| {
            if think_chunks > 0 {
                tm.get("predicted_n")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(think_chunks)
            } else {
                0
            }
        });

        Ok((
            answer,
            reasoning,
            RunStats {
                model,
                t_total: t0.elapsed().as_secs_f64(),
                t_load: t_load.unwrap_or(0.0),
                timings: tm,
                info,
                think_tokens: final_think,
            },
        ))
    }

    pub async fn stream_chat(
        &self,
        mut body: Value,
        show_thinking: bool,
        print_out: bool,
    ) -> Result<(String, RunStats), ApiError> {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("stream".into(), json!(true));
            obj.insert("timings_per_token".into(), json!(true));
            obj.insert("return_progress".into(), json!(true));
            obj.insert("stream_options".into(), json!({"include_usage": true}));
        }
        let model = body
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let st = Arc::new(StatusLine::new());
        let t0 = Instant::now();
        let before = self.server_snapshot(&model).await;

        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        let sp_client = self.clone();
        let sp_model = model.clone();
        let sp_st = st.clone();
        let sp_handle = tokio::spawn(async move {
            let mut why = "waiting for the server".to_string();
            let mut checked = Instant::now() - Duration::from_secs(10);
            loop {
                tokio::select! {
                    _ = &mut stop_rx => break,
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {
                        if checked.elapsed() > Duration::from_secs(2) {
                            checked = Instant::now();
                            why = sp_client.waiting_reason(&sp_model, &before).await;
                        }
                        sp_st.show(&format!("{why} ... {:.0}s", t0.elapsed().as_secs_f64()));
                    }
                }
            }
        });

        let send_res = self
            .http
            .post(self.url("/v1/chat/completions"))
            .headers(self.headers())
            .timeout(Duration::from_secs(3600))
            .json(&body)
            .send()
            .await;

        let resp = match send_res {
            Ok(r) => r,
            Err(e) => {
                let _ = stop_tx.send(());
                let _ = sp_handle.await;
                st.clear();
                return Err(ApiError::Connection(format!(
                    "Cannot reach the model server ({e}). Start it in another terminal with: llm start"
                )));
            }
        };

        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let raw = resp.text().await.unwrap_or_default();
            let _ = stop_tx.send(());
            let _ = sp_handle.await;
            st.clear();
            let msg = serde_json::from_str::<Value>(&raw)
                .ok()
                .and_then(|j| {
                    if let Some(e) = j.get("error") {
                        if let Some(s) = e.as_str() {
                            return Some(s.to_string());
                        }
                        if let Some(s) = e.get("message").and_then(|m| m.as_str()) {
                            return Some(s.to_string());
                        }
                    }
                    j.get("message")
                        .and_then(|m| m.as_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or_else(|| raw.chars().take(1000).collect());
            return Err(ApiError::Server(format_failure(
                &self.cfg,
                &msg,
                Some(status),
                Some(&model),
                None,
                None,
                "   ",
            )));
        }

        let mut stop_tx_opt = Some(stop_tx);
        let mut info = ModelInfo::default();
        let mut answer = String::new();
        let mut think_chunks: u64 = 0;
        let mut think_tokens: Option<u64> = None;
        let mut tm = Value::Object(Default::default());
        let mut t_load: Option<f64> = None;
        let mut raw_buf: Vec<u8> = Vec::new();

        let mut stream = resp.bytes_stream();
        let mut stdout = io::stdout();
        let mut stderr = io::stderr();
        let tty_err = stderr.is_terminal();

        while let Some(chunk_res) = stream.next().await {
            let bytes = match chunk_res {
                Ok(b) => b,
                Err(e) => {
                    if let Some(tx) = stop_tx_opt.take() {
                        let _ = tx.send(());
                    }
                    let _ = sp_handle.await;
                    st.clear();
                    return Err(ApiError::Connection(format!("Stream interrupted: {e}")));
                }
            };
            raw_buf.extend_from_slice(&bytes);
            while let Some(pos) = raw_buf.iter().position(|&b| b == b'\n') {
                let line_bytes: Vec<u8> = raw_buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line_bytes).trim().to_string();
                if !line.starts_with("data:") || line == "data: [DONE]" {
                    continue;
                }
                let Ok(chunk) = serde_json::from_str::<Value>(line[5..].trim()) else {
                    continue;
                };
                if t_load.is_none() {
                    t_load = Some(t0.elapsed().as_secs_f64());
                    if let Some(tx) = stop_tx_opt.take() {
                        let _ = tx.send(());
                    }
                    info = self.model_info(&model).await;
                }
                if let Some(t) = chunk.get("timings") {
                    if !t.is_null() {
                        tm = t.clone();
                    }
                }
                if let Some(pp) = chunk.get("prompt_progress") {
                    let tot = pp.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
                    if tot > 0 {
                        let done = pp.get("processed").and_then(|v| v.as_u64()).unwrap_or(0);
                        let cache = pp.get("cache").and_then(|v| v.as_u64()).unwrap_or(0);
                        let time_ms = pp
                            .get("time_ms")
                            .and_then(|v| v.as_f64())
                            .unwrap_or(1.0)
                            .max(1.0);
                        let rate = (done.saturating_sub(cache)) as f64 / time_ms * 1000.0;
                        let pct = (done as f64 / tot as f64) * 100.0;
                        let mut msg = format!(
                            "reading the text: {} / {} tokens ({pct:.0}%)",
                            fmt_num(done),
                            fmt_num(tot)
                        );
                        if done > cache {
                            msg.push_str(&format!(" · {} tok/s", fmt_num(rate.round() as u64)));
                        }
                        if cache > 0 {
                            msg.push_str(&format!(" · {} reused from cache", fmt_num(cache)));
                        }
                        st.show(&msg);
                    }
                }
                let Some(d) = chunk
                    .get("choices")
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("delta"))
                else {
                    continue;
                };
                if let Some(rc) = d
                    .get("reasoning_content")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    think_chunks += 1;
                    if show_thinking {
                        if tty_err {
                            let _ = write!(stderr, "\x1b[2m{rc}\x1b[0m");
                        } else {
                            let _ = write!(stderr, "{rc}");
                        }
                        let _ = stderr.flush();
                    } else {
                        let pred = tm
                            .get("predicted_n")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(think_chunks);
                        let pps = tm
                            .get("predicted_per_second")
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0);
                        let ctx_s = ctx_text(&tm, &info);
                        st.show(&format!(
                            "thinking · {} tokens · {pps:.1} tok/s · {ctx_s}",
                            fmt_num(pred)
                        ));
                    }
                }
                if let Some(ct) = d
                    .get("content")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    if answer.is_empty() {
                        st.clear();
                        think_tokens = if think_chunks > 0 {
                            let pred = tm
                                .get("predicted_n")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(think_chunks + 1);
                            Some(pred.saturating_sub(1))
                        } else {
                            Some(0)
                        };
                        if show_thinking && think_chunks > 0 {
                            let _ = write!(stderr, "\n\n");
                            let _ = stderr.flush();
                        }
                    }
                    answer.push_str(ct);
                    if print_out {
                        let _ = write!(stdout, "{ct}");
                        let _ = stdout.flush();
                    }
                }
            }
        }

        if let Some(tx) = stop_tx_opt.take() {
            let _ = tx.send(());
        }
        let _ = sp_handle.await;
        st.clear();

        let final_think = think_tokens.unwrap_or_else(|| {
            if think_chunks > 0 {
                tm.get("predicted_n")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(think_chunks)
            } else {
                0
            }
        });

        Ok((
            answer,
            RunStats {
                model,
                t_total: t0.elapsed().as_secs_f64(),
                t_load: t_load.unwrap_or(0.0),
                timings: tm,
                info,
                think_tokens: final_think,
            },
        ))
    }
}

#[derive(Debug)]
pub enum ApiError {
    Connection(String),
    Server(String),
    InvalidJson(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Connection(s) | ApiError::Server(s) | ApiError::InvalidJson(s) => {
                write!(f, "{s}")
            }
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct ModelInfo {
    pub n_ctx: Option<u64>,
    pub n_ctx_train: Option<u64>,
    pub n_params: Option<u64>,
    pub size: Option<u64>,
}

#[derive(Debug, Default, Clone)]
pub struct ServerSnapshot {
    pub loaded: HashMap<String, Value>,
    pub busy: bool,
}

#[derive(Debug, Clone)]
pub struct RunStats {
    pub model: String,
    pub t_total: f64,
    pub t_load: f64,
    pub timings: Value,
    pub info: ModelInfo,
    pub think_tokens: u64,
}

pub fn fmt_num(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

pub fn fmt_opt_num(n: Option<u64>) -> String {
    n.map(fmt_num).unwrap_or_else(|| "?".to_string())
}

fn term_cols() -> usize {
    #[cfg(unix)]
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDERR_FILENO, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col > 1 {
            return ws.ws_col as usize;
        }
    }
    80
}

pub struct StatusLine {
    on: bool,
    text: Mutex<String>,
}

impl StatusLine {
    pub fn new() -> Self {
        Self {
            on: io::stderr().is_terminal(),
            text: Mutex::new(String::new()),
        }
    }

    pub fn show(&self, msg: &str) {
        if !self.on {
            return;
        }
        let max_c = term_cols().saturating_sub(1);
        let clipped: String = msg.chars().take(max_c).collect();
        if let Ok(mut guard) = self.text.lock() {
            *guard = clipped.clone();
            let mut err = io::stderr();
            let _ = write!(err, "\r\x1b[2K\x1b[2m{clipped}\x1b[0m");
            let _ = err.flush();
        }
    }

    pub fn clear(&self) {
        if !self.on {
            return;
        }
        if let Ok(mut guard) = self.text.lock() {
            if !guard.is_empty() {
                guard.clear();
                let mut err = io::stderr();
                let _ = write!(err, "\r\x1b[2K");
                let _ = err.flush();
            }
        }
    }
}

fn ctx_text(tm: &Value, info: &ModelInfo) -> String {
    let used = tm.get("cache_n").and_then(|v| v.as_u64()).unwrap_or(0)
        + tm.get("prompt_n").and_then(|v| v.as_u64()).unwrap_or(0)
        + tm.get("predicted_n").and_then(|v| v.as_u64()).unwrap_or(0);
    match (info.n_ctx, used) {
        (Some(tot), u) if tot > 0 && u > 0 => {
            format!(
                "context {} / {} ({:.0}%)",
                fmt_num(u),
                fmt_num(tot),
                (u as f64 / tot as f64) * 100.0
            )
        }
        (_, u) if u > 0 => format!("context {} tokens", fmt_num(u)),
        _ => String::new(),
    }
}

pub fn format_summary_plain(stats: &RunStats, compact: bool) -> String {
    format_summary_inner(stats, compact, false)
}

pub fn format_summary(stats: &RunStats, compact: bool) -> String {
    format_summary_inner(stats, compact, io::stderr().is_terminal())
}

fn format_summary_inner(stats: &RunStats, compact: bool, tty: bool) -> String {
    let (dim, yel, off) = if tty {
        ("\x1b[2m", "\x1b[33m", "\x1b[0m")
    } else {
        ("", "", "")
    };
    let tm = &stats.timings;
    let cache_n = tm.get("cache_n").and_then(|v| v.as_u64()).unwrap_or(0);
    let prompt_n = tm.get("prompt_n").and_then(|v| v.as_u64()).unwrap_or(0);
    let prompt = cache_n + prompt_n;
    let generated = tm.get("predicted_n").and_then(|v| v.as_u64()).unwrap_or(0);
    let think = stats.think_tokens;
    let used = prompt + generated;
    let tot = stats.info.n_ctx;
    let mx = stats.info.n_ctx_train;
    let left = tot.map(|t| t.saturating_sub(used));
    let warn = match tot {
        Some(t) if t > 0 && (used as f64 / t as f64) > 0.85 => {
            format!("\n  {yel}Context almost full: shorten the text, or in chat type /reset.{off}")
        }
        _ => String::new(),
    };
    let pps = tm
        .get("predicted_per_second")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let rps = tm
        .get("prompt_per_second")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let p_ms = tm.get("prompt_ms").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let g_ms = tm
        .get("predicted_ms")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);

    if compact {
        let th_part = if think > 0 {
            format!(" ({} thinking)", fmt_num(think))
        } else {
            String::new()
        };
        let ctx_part = match (tot, left) {
            (Some(t), Some(l)) if t > 0 => format!(
                " · context {}/{} ({:.0}%, {} left)",
                fmt_num(used),
                fmt_num(t),
                (used as f64 / t as f64) * 100.0,
                fmt_num(l)
            ),
            _ => format!(" · context {}/?", fmt_num(used)),
        };
        return format!(
            "{dim}  [{} tok @ {pps:.1} tok/s{th_part}{ctx_part}]{off}{warn}",
            fmt_num(generated)
        );
    }

    let model_val = match (stats.info.n_params, stats.info.size) {
        (Some(np), Some(sz)) => format!(
            "{}  ({:.1}B parameters, {:.1} GB)",
            stats.model,
            np as f64 / 1e9,
            sz as f64 / 1e9
        ),
        _ => stats.model.clone(),
    };
    let time_val = if stats.t_load > 2.0 {
        format!(
            "{:.0}s total, {:.0}s before the first output (model load + queue)",
            stats.t_total, stats.t_load
        )
    } else {
        format!("{:.0}s total", stats.t_total)
    };
    let read_val = format!(
        "{} tokens{}{}",
        fmt_num(prompt),
        if cache_n > 0 {
            format!(" ({} reused)", fmt_num(cache_n))
        } else {
            String::new()
        },
        if prompt_n > 0 {
            format!(
                " at {} tok/s, {:.1}s",
                fmt_num(rps.round() as u64),
                p_ms / 1000.0
            )
        } else {
            String::new()
        }
    );
    let write_val = format!(
        "{} tokens{} at {pps:.1} tok/s, {:.0}s",
        fmt_num(generated),
        if think > 0 {
            format!(
                " ({} thinking + {} answer)",
                fmt_num(think),
                fmt_num(generated.saturating_sub(think))
            )
        } else {
            String::new()
        },
        g_ms / 1000.0
    );
    let ctx_val = match (tot, left) {
        (Some(t), Some(l)) if t > 0 => format!(
            "{} of {} tokens used ({:.0}%), {} left{}",
            fmt_num(used),
            fmt_num(t),
            (used as f64 / t as f64) * 100.0,
            fmt_num(l),
            mx.map(|m| format!("; this model supports up to {}", fmt_num(m)))
                .unwrap_or_default()
        ),
        _ => format!(
            "{} tokens used{}",
            fmt_num(used),
            mx.map(|m| format!("; this model supports up to {}", fmt_num(m)))
                .unwrap_or_default()
        ),
    };

    let rows = [
        ("Model", model_val),
        ("Time", time_val),
        ("Reading", read_val),
        ("Writing", write_val),
        ("Context", ctx_val),
    ];
    let body = rows
        .iter()
        .map(|(k, v)| format!("  {k:<7}  {v}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!("\n{dim}{body}{off}{warn}")
}
