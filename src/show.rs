use crate::api::ApiClient;
use anyhow::{Result, bail};
use base64::Engine;
use serde_json::Value;
use std::io::IsTerminal;
use std::time::Duration;

const SKIP_PREFIXES: &[&str] = &[
    "/health",
    "/v1/models",
    "/api/",
    "/upstream/",
    "/logs",
    "/running",
];

pub async fn activity(api: &ApiClient, limit: usize) -> Result<Vec<Value>, String> {
    let val = api
        .get_json_checked(
            &format!("/api/metrics/activity?limit={limit}"),
            Duration::from_secs(10),
        )
        .await
        .map_err(|e| match e {
            crate::api::ApiError::InvalidJson(_) => {
                "This llama-swap version has no request log API. Update it: llm start --update"
                    .to_string()
            }
            other => format!("Cannot reach llama-swap ({other}). Is it running? (llm start)"),
        })?;
    Ok(val
        .get("data")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default())
}

pub async fn capture(api: &ApiClient, entry: &Value) -> Option<Value> {
    let cid = entry.get("capture_id").and_then(|v| {
        v.as_str()
            .map(|s| s.to_string())
            .or_else(|| v.as_u64().map(|n| n.to_string()))
    })?;
    if cid.is_empty() || entry.get("has_capture").and_then(|v| v.as_bool()) == Some(false) {
        return None;
    }
    api.get_json(&format!("/api/captures/{cid}"), Duration::from_secs(10))
        .await
}

fn decode_bytes_field(v: Option<&Value>) -> String {
    let Some(val) = v else { return String::new() };
    if let Some(s) = val.as_str() {
        if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(s) {
            return String::from_utf8_lossy(&decoded).to_string();
        }
        return s.to_string();
    }
    if let Some(arr) = val.as_array() {
        let bytes: Vec<u8> = arr
            .iter()
            .filter_map(|b| b.as_u64().map(|n| n as u8))
            .collect();
        return String::from_utf8_lossy(&bytes).to_string();
    }
    String::new()
}

pub fn text_of(content: Option<&Value>) -> String {
    let Some(c) = content else {
        return String::new();
    };
    if let Some(s) = c.as_str() {
        return s.to_string();
    }
    if let Some(arr) = c.as_array() {
        let mut parts = Vec::new();
        for p in arr {
            let Some(t) = p.get("type").and_then(|v| v.as_str()) else {
                continue;
            };
            match t {
                "text" => parts.push(
                    p.get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                ),
                "image_url" | "input_image" | "image" => parts.push("[image]".to_string()),
                "input_audio" | "audio" => parts.push("[audio]".to_string()),
                other => parts.push(format!("[{other}]")),
            }
        }
        return parts.join("\n");
    }
    c.to_string()
}

pub struct ParsedCapture {
    pub request: Value,
    pub messages: Vec<Value>,
    pub reasoning: String,
    pub answer: String,
    pub tool_calls: Vec<Value>,
}

pub fn parse_capture(cap: &Value) -> ParsedCapture {
    let req_raw = decode_bytes_field(cap.get("req_body"));
    let resp_raw = decode_bytes_field(cap.get("resp_body"));
    let request: Value = if req_raw.is_empty() {
        Value::Object(Default::default())
    } else {
        serde_json::from_str(&req_raw).unwrap_or_else(|_| serde_json::json!({"_raw": req_raw}))
    };

    let mut reasoning = String::new();
    let mut answer = String::new();
    let mut tool_calls = Vec::new();
    let head: String = resp_raw.chars().take(200).collect();

    if head.contains("data:") || resp_raw.contains("\ndata:") {
        for line in resp_raw.lines() {
            let t = line.trim();
            if !t.starts_with("data:") || t == "data: [DONE]" {
                continue;
            }
            let Ok(ch) = serde_json::from_str::<Value>(t[5..].trim()) else {
                continue;
            };
            if let Some(choices) = ch.get("choices").and_then(|v| v.as_array()) {
                for c in choices {
                    let d = c.get("delta").unwrap_or(&Value::Null);
                    if let Some(r) = d.get("reasoning_content").and_then(|v| v.as_str()) {
                        reasoning.push_str(r);
                    }
                    if let Some(a) = d.get("content").and_then(|v| v.as_str()) {
                        answer.push_str(a);
                    }
                    if let Some(tcs) = d.get("tool_calls").and_then(|v| v.as_array()) {
                        tool_calls.extend(tcs.iter().cloned());
                    }
                }
            }
        }
    } else if let Ok(j) = serde_json::from_str::<Value>(&resp_raw) {
        if let Some(choices) = j.get("choices").and_then(|v| v.as_array()) {
            for c in choices {
                let m = c.get("message").unwrap_or(&Value::Null);
                if let Some(r) = m.get("reasoning_content").and_then(|v| v.as_str()) {
                    reasoning.push_str(r);
                }
                let a = text_of(m.get("content"));
                if !a.is_empty() {
                    answer.push_str(&a);
                } else if let Some(tx) = c.get("text").and_then(|v| v.as_str()) {
                    answer.push_str(tx);
                }
                if let Some(tcs) = m.get("tool_calls").and_then(|v| v.as_array()) {
                    tool_calls.extend(tcs.iter().cloned());
                }
            }
        }
        if let Some(err) = j.get("error") {
            let msg = err
                .get("message")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| err.to_string());
            answer.push_str(&format!("[error] {msg}"));
        }
    } else {
        answer.push_str(&resp_raw.chars().take(2000).collect::<String>());
    }

    let messages = if let Some(arr) = request.get("messages").and_then(|v| v.as_array()) {
        arr.clone()
    } else if let Some(p) = request.get("prompt").and_then(|v| v.as_str()) {
        vec![serde_json::json!({"role": "user", "content": p})]
    } else {
        Vec::new()
    };

    ParsedCapture {
        request,
        messages,
        reasoning: reasoning.trim().to_string(),
        answer: answer.trim().to_string(),
        tool_calls,
    }
}

pub fn last_user(msgs: &[Value]) -> String {
    for m in msgs.iter().rev() {
        if m.get("role").and_then(|v| v.as_str()) == Some("user") {
            return text_of(m.get("content"));
        }
    }
    String::new()
}

pub fn one_line(s: &str, width: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = flat.chars().collect();
    if chars.len() <= width {
        flat
    } else {
        let mut out: String = chars.into_iter().take(width.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

pub fn chat_rows(rows: Vec<Value>) -> Vec<Value> {
    rows.into_iter()
        .filter(|r| {
            let p = r.get("req_path").and_then(|v| v.as_str()).unwrap_or("");
            !SKIP_PREFIXES.iter().any(|pre| p.starts_with(pre))
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct ActivitySummary {
    pub id: u64,
    pub time: String,
    pub status: u64,
    pub src: String,
    pub model: String,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub duration_s: f64,
    pub raw: Value,
}

#[derive(Debug, Clone)]
pub struct ConversationMessage {
    pub role: String,
    pub body: String,
}

#[derive(Debug, Clone)]
pub struct ConversationDetail {
    pub summary: ActivitySummary,
    pub has_capture: bool,
    pub settings: Vec<String>,
    pub messages: Vec<ConversationMessage>,
    pub reasoning: String,
    pub answer: String,
    pub tool_calls: Vec<(String, String)>,
}

pub fn summarize_activity_row(r: &Value) -> ActivitySummary {
    let ts = r.get("timestamp").and_then(|v| v.as_str()).unwrap_or("");
    let time: String = ts.chars().skip(11).take(8).collect();
    let status = r
        .get("resp_status_code")
        .and_then(|v| v.as_u64())
        .unwrap_or(200);
    let tok = r.get("tokens").unwrap_or(&Value::Null);
    let input_tokens = tok.get("input_tokens").and_then(|v| v.as_i64());
    let output_tokens = tok.get("output_tokens").and_then(|v| v.as_i64());
    let duration_s = r.get("duration_ms").and_then(|v| v.as_f64()).unwrap_or(0.0) / 1000.0;
    let id = r.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
    let src = r
        .get("src")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .replace("ip:", "");
    let model = r
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    ActivitySummary {
        id,
        time,
        status,
        src,
        model,
        input_tokens,
        output_tokens,
        duration_s,
        raw: r.clone(),
    }
}

pub async fn fetch_recent_conversations(
    api: &ApiClient,
    limit: usize,
) -> Result<Vec<ActivitySummary>, String> {
    let mut rows = chat_rows(activity(api, limit).await?);
    rows.sort_by_key(|r| r.get("id").and_then(|v| v.as_u64()).unwrap_or(0));
    Ok(rows.iter().map(summarize_activity_row).collect())
}

pub async fn fetch_conversation_detail(api: &ApiClient, row: &Value) -> ConversationDetail {
    let summary = summarize_activity_row(row);
    let Some(cap) = capture(api, row).await else {
        return ConversationDetail {
            summary,
            has_capture: false,
            settings: Vec::new(),
            messages: Vec::new(),
            reasoning: String::new(),
            answer: String::new(),
            tool_calls: Vec::new(),
        };
    };
    let c = parse_capture(&cap);
    let mut settings = Vec::new();
    for k in [
        "temperature",
        "top_p",
        "max_tokens",
        "max_completion_tokens",
        "stream",
    ] {
        if let Some(v) = c.request.get(k) {
            settings.push(format!("{k}={v}"));
        }
    }
    if let Some(tools) = c.request.get("tools").and_then(|v| v.as_array()) {
        let names: Vec<&str> = tools
            .iter()
            .map(|t| {
                t.get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|n| n.as_str())
                    .unwrap_or("?")
            })
            .collect();
        settings.push(format!("tools={}", names.join(", ")));
    }
    if let Some(tk) = c.request.get("chat_template_kwargs") {
        settings.push(format!("template={tk}"));
    }

    let mut messages = Vec::with_capacity(c.messages.len());
    for m in &c.messages {
        let role = m
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or("?")
            .to_string();
        let mut body = text_of(m.get("content"));
        if let Some(tcs) = m.get("tool_calls").and_then(|v| v.as_array()) {
            let calls: Vec<String> = tcs
                .iter()
                .map(|t| {
                    let f = t.get("function").unwrap_or(&Value::Null);
                    format!(
                        "[calls {}({})]",
                        f.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                        f.get("arguments").and_then(|v| v.as_str()).unwrap_or("")
                    )
                })
                .collect();
            if !calls.is_empty() {
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(&calls.join("\n"));
            }
        }
        messages.push(ConversationMessage { role, body });
    }

    let mut tool_calls = Vec::new();
    for t in &c.tool_calls {
        let f = t.get("function").unwrap_or(&Value::Null);
        if let Some(name) = f
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            let args = f.get("arguments").and_then(|v| v.as_str()).unwrap_or("");
            tool_calls.push((name.to_string(), args.to_string()));
        }
    }

    ConversationDetail {
        summary,
        has_capture: true,
        settings,
        messages,
        reasoning: c.reasoning,
        answer: c.answer,
        tool_calls,
    }
}

fn header(r: &Value, tty: bool) -> String {
    let (b, d, g, rd, o) = if tty {
        ("\x1b[1m", "\x1b[2m", "\x1b[32m", "\x1b[31m", "\x1b[0m")
    } else {
        ("", "", "", "", "")
    };
    let ts = r.get("timestamp").and_then(|v| v.as_str()).unwrap_or("");
    let t: String = ts.chars().skip(11).take(8).collect();
    let st = r
        .get("resp_status_code")
        .and_then(|v| v.as_u64())
        .unwrap_or(200);
    let mark = if st < 400 {
        format!("{g}✓{o}")
    } else {
        format!("{rd}✗ {st}{o}")
    };
    let tok = r.get("tokens").unwrap_or(&Value::Null);
    let inp = tok
        .get("input_tokens")
        .and_then(|v| v.as_i64())
        .map(|n| n.to_string())
        .unwrap_or_else(|| "?".into());
    let outp = tok
        .get("output_tokens")
        .and_then(|v| v.as_i64())
        .map(|n| n.to_string())
        .unwrap_or_else(|| "?".into());
    let dur = r.get("duration_ms").and_then(|v| v.as_f64()).unwrap_or(0.0) / 1000.0;
    let id = r.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
    let src = r
        .get("src")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .replace("ip:", "");
    let model = r.get("model").and_then(|v| v.as_str()).unwrap_or("");
    format!(
        "{mark} {b}#{id}{o} {d}{t}{o} {src} · {b}{model}{o} · read {inp} · wrote {outp} · {dur:.1}s"
    )
}

async fn print_full(api: &ApiClient, r: &Value, history: bool, reasoning: bool, tty: bool) {
    let (b, d, y, g, o) = if tty {
        ("\x1b[1m", "\x1b[2m", "\x1b[33m", "\x1b[32m", "\x1b[0m")
    } else {
        ("", "", "", "", "")
    };
    println!("{}", header(r, tty));
    let Some(cap) = capture(api, r).await else {
        println!(
            "  {d}(no stored copy: it was too large, or older than what llama-swap keeps){o}\n"
        );
        return;
    };
    let c = parse_capture(&cap);
    let mut opts = Vec::new();
    for k in [
        "temperature",
        "top_p",
        "max_tokens",
        "max_completion_tokens",
        "stream",
    ] {
        if let Some(v) = c.request.get(k) {
            opts.push(format!("{k}={v}"));
        }
    }
    if let Some(tools) = c.request.get("tools").and_then(|v| v.as_array()) {
        let names: Vec<&str> = tools
            .iter()
            .map(|t| {
                t.get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|n| n.as_str())
                    .unwrap_or("?")
            })
            .collect();
        opts.push(format!("tools={}", names.join(", ")));
    }
    if let Some(tk) = c.request.get("chat_template_kwargs") {
        opts.push(format!("template={tk}"));
    }
    if !opts.is_empty() {
        println!("  {d}settings: {}{o}", opts.join(", "));
    }

    let msgs: Vec<&Value> = if history {
        c.messages.iter().collect()
    } else {
        let u: Vec<&Value> = c
            .messages
            .iter()
            .filter(|m| m.get("role").and_then(|v| v.as_str()) == Some("user"))
            .collect();
        u.last().copied().into_iter().collect()
    };
    if !history && c.messages.len() > 1 {
        println!("  {d}({} earlier messages hidden){o}", c.messages.len() - 1);
    }
    for m in msgs {
        let role = m.get("role").and_then(|v| v.as_str()).unwrap_or("?");
        let col = match role {
            "system" | "tool" => d,
            "user" => y,
            _ => "",
        };
        let mut body = text_of(m.get("content"));
        if let Some(tcs) = m.get("tool_calls").and_then(|v| v.as_array()) {
            let calls: Vec<String> = tcs
                .iter()
                .map(|t| {
                    let f = t.get("function").unwrap_or(&Value::Null);
                    format!(
                        "[calls {}({})]",
                        f.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                        f.get("arguments").and_then(|v| v.as_str()).unwrap_or("")
                    )
                })
                .collect();
            if !calls.is_empty() {
                body.push('\n');
                body.push_str(&calls.join("\n"));
            }
        }
        println!("\n  {b}{col}{role}{o}");
        if body.is_empty() {
            println!("    {d}(empty){o}");
        } else {
            println!("    {col}{}{o}", body.replace('\n', "\n    "));
        }
    }
    if !c.reasoning.is_empty() {
        if reasoning {
            println!("\n  {b}{d}reasoning{o}");
            println!("    {d}{}{o}", c.reasoning.replace('\n', "\n    "));
        } else {
            println!(
                "\n  {d}(reasoning hidden: {} characters){o}",
                c.reasoning.chars().count()
            );
        }
    }
    println!("\n  {b}{g}answer{o}");
    if c.answer.is_empty() {
        println!("    {d}(no text){o}");
    } else {
        println!("    {}", c.answer.replace('\n', "\n    "));
    }
    for t in &c.tool_calls {
        let f = t.get("function").unwrap_or(&Value::Null);
        if let Some(name) = f
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            let args = f.get("arguments").and_then(|v| v.as_str()).unwrap_or("");
            println!("    [tool call: {name}({args})]");
        }
    }
    println!();
}

pub async fn cmd_show(
    api: &ApiClient,
    target: Option<&str>,
    follow: bool,
    no_history: bool,
    no_reasoning: bool,
    force_history: bool,
) -> Result<()> {
    let tty = std::io::stdout().is_terminal();
    let d = if tty { "\x1b[2m" } else { "" };
    let o = if tty { "\x1b[0m" } else { "" };
    let mut rows = chat_rows(activity(api, 200).await.map_err(|e| anyhow::anyhow!(e))?);

    if follow {
        let mut seen: std::collections::HashSet<u64> = rows
            .iter()
            .filter_map(|r| r.get("id").and_then(|v| v.as_u64()))
            .collect();
        println!("{d}Waiting for requests (Ctrl+C to stop) ...{o}\n");
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => return Ok(()),
                _ = tokio::time::sleep(Duration::from_secs(2)) => {
                    let Ok(all) = activity(api, 50).await else { continue };
                    let mut fresh: Vec<Value> = chat_rows(all)
                        .into_iter()
                        .filter(|r| {
                            r.get("id").and_then(|v| v.as_u64()).map(|id| !seen.contains(&id)).unwrap_or(false)
                        })
                        .collect();
                    fresh.sort_by_key(|r| r.get("id").and_then(|v| v.as_u64()).unwrap_or(0));
                    for r in fresh {
                        if let Some(id) = r.get("id").and_then(|v| v.as_u64()) {
                            seen.insert(id);
                        }
                        print_full(api, &r, force_history, !no_reasoning, tty).await;
                    }
                }
            }
        }
    }

    let Some(want) = target else {
        if rows.is_empty() {
            println!("No requests yet.");
            return Ok(());
        }
        rows.sort_by_key(|r| r.get("id").and_then(|v| v.as_u64()).unwrap_or(0));
        let start = rows.len().saturating_sub(20);
        for r in &rows[start..] {
            let mut q = String::new();
            if let Some(cap) = capture(api, r).await {
                let parsed = parse_capture(&cap);
                q = one_line(&last_user(&parsed.messages), 70);
            }
            if q.is_empty() {
                println!("{}", header(r, tty));
            } else {
                println!("{}\n     {d}{q}{o}", header(r, tty));
            }
        }
        println!("\n{d}Full conversation: llm show ID   (or: llm show last){o}");
        return Ok(());
    };

    let pick = if want == "last" {
        rows.into_iter()
            .max_by_key(|r| r.get("id").and_then(|v| v.as_u64()).unwrap_or(0))
    } else {
        let stripped = want.trim_start_matches('#');
        rows.into_iter().find(|r| {
            r.get("id").and_then(|v| v.as_u64()).map(|n| n.to_string())
                == Some(stripped.to_string())
        })
    };
    let Some(row) = pick else {
        bail!("No request #{want} (see the list: llm show)");
    };
    print_full(api, &row, !no_history, !no_reasoning, tty).await;
    Ok(())
}
