//! `@mercari` Chat integration: uses a local ~2B model on `llama-swap` + the independent
//! `mercari-mcp` stdio MCP server to search `jp.mercari.com` and present matching products
//! with picture URLs and `mercari.jp` links.

use crate::api::{ApiClient, ApiError, RunStats, StreamEvent};
use crate::config::InstalledModelRow;
use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// A Mercari product card with optional downloaded thumbnail bytes for TUI preview & zoom.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MercariProductCard {
    pub id: String,
    pub name: String,
    pub price: u64,
    pub condition: String,
    pub url: String,
    pub photo_url: String,
    #[serde(default)]
    pub photo_urls: Vec<String>,
    pub description: String,
    #[serde(default)]
    pub relevance_note: String,
    #[serde(default)]
    pub relevance_rank: usize,
    #[serde(skip)]
    pub image_bytes: Option<Vec<u8>>,
    #[serde(skip)]
    pub images_bytes: Vec<Option<Vec<u8>>>,
}

impl MercariProductCard {
    pub fn all_photo_urls(&self) -> Vec<String> {
        if !self.photo_urls.is_empty() {
            self.photo_urls.clone()
        } else if !self.photo_url.is_empty() {
            vec![self.photo_url.clone()]
        } else {
            Vec::new()
        }
    }

    pub fn photo_count(&self) -> usize {
        if !self.photo_urls.is_empty() {
            self.photo_urls.len()
        } else if !self.photo_url.is_empty() {
            1
        } else {
            0
        }
    }

    pub fn photo_bytes_at(&self, idx: usize) -> Option<&[u8]> {
        self.images_bytes
            .get(idx)
            .and_then(|o| o.as_deref())
            .or_else(|| {
                if idx == 0 {
                    self.image_bytes.as_deref()
                } else {
                    None
                }
            })
    }

    pub fn photo_url_at(&self, idx: usize) -> Option<&str> {
        self.photo_urls
            .get(idx)
            .map(|s| s.as_str())
            .or_else(|| {
                if idx == 0 && !self.photo_url.is_empty() {
                    Some(self.photo_url.as_str())
                } else {
                    None
                }
            })
    }
}

/// Download Mercari product images in parallel for the given URLs.
pub async fn fetch_mercari_images_for_urls(urls: &[String]) -> Vec<Option<Vec<u8>>> {
    let img_client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .user_agent("Mozilla/5.0")
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let img_futs = urls.iter().map(|u| {
        let c = img_client.clone();
        let u = u.clone();
        async move {
            if u.is_empty() {
                return None;
            }
            let resp = c.get(&u).send().await.ok()?;
            if !resp.status().is_success() {
                return None;
            }
            resp.bytes().await.ok().map(|b| b.to_vec())
        }
    });
    futures_util::future::join_all(img_futs).await
}

/// Refetch images for any Mercari cards whose `image_bytes` or `images_bytes` are missing.
pub async fn refetch_mercari_card_images(
    cards: &[MercariProductCard],
) -> Vec<(String, usize, Vec<u8>)> {
    let mut targets: Vec<(String, usize, String)> = Vec::new();
    for card in cards {
        let urls = card.all_photo_urls();
        for (idx, url) in urls.into_iter().enumerate() {
            if !url.is_empty() && card.photo_bytes_at(idx).is_none() {
                targets.push((card.id.clone(), idx, url));
            }
        }
    }
    if targets.is_empty() {
        return Vec::new();
    }
    let urls: Vec<String> = targets.iter().map(|(_, _, u)| u.clone()).collect();
    let results = fetch_mercari_images_for_urls(&urls).await;
    targets
        .into_iter()
        .zip(results)
        .filter_map(|((id, idx, _), bytes_opt)| bytes_opt.map(|b| (id, idx, b)))
        .collect()
}

/// Upgrade Mercari thumbnail URLs (e.g. `w=240`) to 720px (`w=720`) when not already `orig`.
pub fn upgrade_mercari_photo_to_720px(url: &str) -> String {
    if url.is_empty() || url.contains("/orig/") {
        return url.to_string();
    }
    if let Some(pos) = url.find("/c!/w=") {
        let after = &url[pos + 6..];
        if let Some(slash) = after.find('/') {
            return format!("{}/c!/w=720{}", &url[..pos], &after[slash..]);
        }
    }
    url.to_string()
}

fn mercari_targets() -> [agent_chat_core::MentionTarget; 1] {
    [agent_chat_core::MentionTarget::new(
        "mercari",
        "Mercari",
        "Search jp.mercari.com via local mercari-mcp",
    )]
}

/// If `raw` contains `@mercari <criteria>`, return `Some(criteria)`.
pub fn extract_mercari_query(raw: &str) -> Option<String> {
    let targets = mercari_targets();
    let parsed = agent_chat_core::parse_agent_mentions(raw, &targets);
    if parsed.matched.is_empty() || parsed.stripped_text.is_empty() {
        None
    } else {
        Some(parsed.stripped_text)
    }
}

fn is_specialized_non_general(id: &str, file: &str) -> bool {
    let combined = format!("{} {}", id.to_ascii_lowercase(), file.to_ascii_lowercase());
    const SKIP: &[&str] = &[
        "translate",
        "nllb",
        "ocr",
        "embed",
        "rerank",
        "whisper",
        "tts",
        "stt",
        "coder-only",
    ];
    SKIP.iter().any(|kw| combined.contains(kw))
}

/// Choose an appropriate general-purpose local ~2B model from installed models on `llama-swap`,
/// skipping translation/OCR/embedding-only models and falling back to `chat_model` or `default_model`.
pub fn select_mercari_model(
    installed: &[InstalledModelRow],
    chat_model: &str,
    default_model: &str,
) -> String {
    let tiers = ["2b", "1.7b", "1.5b", "3b", "1b", "4b"];
    for tier in tiers {
        if let Some(m) = installed.iter().find(|m| {
            if is_specialized_non_general(&m.id, &m.file) {
                return false;
            }
            let id_l = m.id.to_ascii_lowercase();
            let file_l = m.file.to_ascii_lowercase();
            id_l.contains(tier) || file_l.contains(tier)
        }) {
            return m.id.clone();
        }
    }
    if !chat_model.trim().is_empty() && !is_specialized_non_general(chat_model, "") {
        chat_model.to_string()
    } else if !is_specialized_non_general(default_model, "") {
        default_model.to_string()
    } else if !chat_model.trim().is_empty() {
        chat_model.to_string()
    } else {
        default_model.to_string()
    }
}

/// Parse structured Mercari search arguments from a 2B model's JSON response.
pub fn parse_mercari_search_params(raw: &str, fallback_query: &str) -> Value {
    let trimmed = raw.trim();
    let candidate = if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if end > start {
            &trimmed[start..=end]
        } else {
            trimmed
        }
    } else {
        trimmed
    };

    if let Ok(mut v) = serde_json::from_str::<Value>(candidate) {
        if let Some(obj) = v.as_object_mut() {
            let kw_ok = obj
                .get("keyword")
                .and_then(|k| k.as_str())
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            if kw_ok {
                obj.entry("status").or_insert_with(|| json!(["on_sale"]));
                obj.entry("limit").or_insert_with(|| json!(12));
                return v;
            }
        }
    }

    json!({
        "keyword": fallback_query.trim(),
        "status": ["on_sale"],
        "limit": 12
    })
}

fn strip_html_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Extract `(title, snippet)` pairs from DuckDuckGo HTML search results.
pub fn parse_duckduckgo_html(html: &str, max_results: usize) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = html;
    while out.len() < max_results {
        let Some(title_pos) = rest.find("class=\"result__a\"") else {
            break;
        };
        let after_a = &rest[title_pos..];
        let Some(gt) = after_a.find('>') else {
            break;
        };
        let Some(end_a) = after_a[gt + 1..].find("</a>") else {
            break;
        };
        let title = strip_html_tags(&after_a[gt + 1..gt + 1 + end_a]);
        let after_title = &after_a[gt + 1 + end_a + 4..];

        let snippet = if let Some(snip_pos) = after_title.find("class=\"result__snippet\"") {
            let s_part = &after_title[snip_pos..];
            if let Some(s_gt) = s_part.find('>') {
                if let Some(s_end) = s_part[s_gt + 1..]
                    .find("</a>")
                    .or_else(|| s_part[s_gt + 1..].find("</div>"))
                {
                    strip_html_tags(&s_part[s_gt + 1..s_gt + 1 + s_end])
                } else {
                    String::new()
                }
            } else {
                String::new()
            }
        } else {
            String::new()
        };

        if !title.is_empty() {
            out.push((title, snippet));
        }
        rest = after_title;
    }
    out
}

/// Perform a lightweight web search via DuckDuckGo HTML to discover product/phone model names.
pub async fn web_search_snippets(query: &str, max_results: usize) -> Vec<(String, String)> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .user_agent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36")
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let encoded: String = query
        .trim()
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    let url = format!("https://html.duckduckgo.com/html/?q={encoded}");
    let Ok(resp) = client.get(&url).send().await else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(body) = resp.text().await else {
        return Vec::new();
    };
    parse_duckduckgo_html(&body, max_results)
}

/// Strip any URLs or Mercari item IDs (`m12345678+`) from LLM prose that are NOT in `allowed_urls`/`allowed_ids`
/// so a small local model can never present hallucinated Mercari links to the user.
pub fn sanitize_mercari_answer(
    answer: &str,
    allowed_urls: &[&str],
    allowed_ids: &[&str],
) -> String {
    let mut out = String::with_capacity(answer.len());
    for line in answer.lines() {
        let mut line_out = String::with_capacity(line.len());
        for tok in line.split_inclusive(char::is_whitespace) {
            let trimmed = tok.trim_end();
            let ws = &tok[trimmed.len()..];
            let clean = trimmed.trim_matches(|c: char| {
                matches!(
                    c,
                    '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>' | ',' | '.' | ';'
                )
            });
            if clean.starts_with("http://") || clean.starts_with("https://") {
                if allowed_urls.iter().any(|u| *u == clean) {
                    line_out.push_str(tok);
                } else {
                    line_out.push_str("[unverified-link-removed]");
                    line_out.push_str(ws);
                }
            } else if clean.starts_with('m')
                && clean.len() >= 10
                && clean[1..].chars().all(|c| c.is_ascii_digit())
                && !allowed_ids.iter().any(|id| *id == clean)
            {
                line_out.push_str("[unverified-id-removed]");
                line_out.push_str(ws);
            } else {
                line_out.push_str(tok);
            }
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line_out);
    }
    out
}

/// Parse a JSON array of 1..=5 product/phone model names from an LLM response.
pub fn parse_model_candidates_json(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let candidate = if let (Some(start), Some(end)) = (trimmed.find('['), trimmed.rfind(']')) {
        if end > start {
            &trimmed[start..=end]
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    let mut out = Vec::new();
    if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(candidate) {
        for v in arr {
            if let Some(s) = v.as_str() {
                let clean = s.trim();
                if !clean.is_empty()
                    && clean.len() <= 60
                    && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(clean))
                {
                    out.push(clean.to_string());
                    if out.len() >= 5 {
                        break;
                    }
                }
            }
        }
    }
    out
}

fn find_mercari_mcp_bin() -> PathBuf {
    if let Ok(p) = std::env::var("MERCARI_MCP_BIN") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return pb;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sib = dir.join("mercari-mcp");
            if sib.exists() {
                return sib;
            }
        }
    }
    for rel in ["target/release/mercari-mcp", "target/debug/mercari-mcp"] {
        let pb = PathBuf::from(rel);
        if pb.exists() {
            return pb;
        }
    }
    PathBuf::from("mercari-mcp")
}

struct McpStdioClient {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpStdioClient {
    async fn spawn() -> Result<Self> {
        let bin = find_mercari_mcp_bin();
        let mut child = Command::new(&bin)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                anyhow!(
                    "Failed to launch mercari-mcp ({}): {e}. Build it with `cargo build -p mercari-mcp`.",
                    bin.display()
                )
            })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("missing mercari-mcp stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("missing mercari-mcp stdout"))?;
        let mut client = Self {
            _child: child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
        };
        client.initialize().await?;
        Ok(client)
    }

    async fn send_json(&mut self, val: &Value) -> Result<()> {
        let mut line = serde_json::to_string(val)?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        self.send_json(&req).await?;

        let mut line = String::new();
        loop {
            line.clear();
            let n = self.stdout.read_line(&mut line).await?;
            if n == 0 {
                return Err(anyhow!("mercari-mcp closed stdout unexpectedly"));
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let resp: Value = serde_json::from_str(trimmed)?;
            if resp.get("id").and_then(|v| v.as_u64()) == Some(id) {
                if let Some(err) = resp.get("error") {
                    return Err(anyhow!("mercari-mcp error: {err}"));
                }
                return Ok(resp.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    async fn initialize(&mut self) -> Result<()> {
        let _ = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "llama-cockpit", "version": env!("CARGO_PKG_VERSION") }
                }),
            )
            .await?;
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .await?;
        Ok(())
    }

    async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<Value> {
        let res = self
            .request(
                "tools/call",
                json!({
                    "name": name,
                    "arguments": arguments
                }),
            )
            .await?;
        if res.get("isError").and_then(|v| v.as_bool()) == Some(true) {
            let msg = res
                .get("content")
                .and_then(|c| c.get(0))
                .and_then(|c| c.get("text"))
                .and_then(|t| t.as_str())
                .unwrap_or("unknown tool error");
            return Err(anyhow!("mercari-mcp `{name}` failed: {msg}"));
        }
        Ok(res)
    }

    async fn list_tools(&mut self) -> Result<Vec<Value>> {
        let res = self.request("tools/list", json!({})).await?;
        Ok(res
            .get("tools")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default())
    }
}

/// Returns `true` if the Agent tab site string targets the local `mercari-mcp` crate.
pub fn is_local_mercari_site(site: &str) -> bool {
    let s = site.trim().to_ascii_lowercase();
    s == "mercari-mcp" || s == "stdio://mercari-mcp" || s == "local://mercari-mcp"
}

/// List tools exposed by the local `mercari-mcp` stdio server for the Agent tab.
pub async fn list_mercari_tools() -> Result<Vec<crate::agent::Tool>> {
    let mut mcp = McpStdioClient::spawn().await?;
    let raw_tools = mcp.list_tools().await?;
    let mut out = Vec::new();
    for t in raw_tools {
        let name = t
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if name.is_empty() {
            continue;
        }
        let about = t
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let args = if name == "mercari_search" {
            r#"{"keyword": "pixel 10 white", "limit": 10}"#.to_string()
        } else if name == "mercari_get_item" {
            r#"{"id": "m12345678901"}"#.to_string()
        } else {
            "{}".to_string()
        };
        out.push(crate::agent::Tool {
            name,
            about,
            price: Some("free (local stdio)".into()),
            args,
        });
    }
    Ok(out)
}

/// Call a tool on the local `mercari-mcp` stdio server for the Agent tab.
pub async fn call_mercari_tool_for_agent(
    name: &str,
    args_json: &str,
) -> Result<crate::agent::Reply> {
    let args: Value = if args_json.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(args_json).map_err(|e| anyhow!("Invalid JSON args: {e}"))?
    };
    let mut mcp = McpStdioClient::spawn().await?;
    let res = mcp.call_tool(name, args).await?;
    let text = res
        .get("content")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("text"))
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string();
    Ok(crate::agent::Reply::note(text))
}

/// Run the full `@mercari` workflow in Chat:
/// 1. Select local ~2B model on `llama-swap`.
/// 2. Use the 2B model to convert user criteria into Mercari search parameters.
/// 3. Call `mercari-mcp` (`mercari_search` + `mercari_get_item` for top items).
/// 4. Stream the 2B model's product recommendations + verified Mercari links and picture URLs.
pub async fn run_mercari_chat_search(
    api: &ApiClient,
    criteria: &str,
    model: &str,
    mut on_event: impl FnMut(StreamEvent) + Send,
    mut on_cards: impl FnMut(Vec<MercariProductCard>) + Send,
) -> Result<(String, String, RunStats), ApiError> {
    let mut trace = String::new();
    let mut push_trace = |msg: &str, on_ev: &mut dyn FnMut(StreamEvent)| {
        if !trace.is_empty() {
            trace.push('\n');
        }
        trace.push_str(msg);
        on_ev(StreamEvent::ReasoningDelta(format!("{msg}\n")));
    };

    push_trace(
        &format!("[1] Parsing criteria with {model}..."),
        &mut on_event,
    );
    on_event(StreamEvent::Status(format!(
        "using {model} to parse Mercari criteria..."
    )));

    let parse_prompt = format!(
        "Convert this Mercari Japan shopping request into a JSON search object.\n\
         Request: \"{criteria}\"\n\n\
         Output ONLY JSON with keys:\n\
         - \"keyword\": short search string (product name + key attribute like color, e.g. \"Pixel 10 white\" or \"Pixel 10\")\n\
         - \"exclude_keyword\": optional words to exclude (e.g. \"ジャンク ケース フィルム\" when buying a phone)\n\
         - \"price_max\": optional integer max JPY (omit or null if not specified)\n\
         - \"item_condition_id\": optional array of integers 1..6 (1=New, 2=Like New, 3=Good; use [1,2,3] if user wants good condition)\n\
         - \"limit\": 12\n\
         No explanation, JSON only."
    );

    let parse_body = json!({
        "model": model,
        "messages": [{"role": "user", "content": parse_prompt}],
        "temperature": 0.1,
        "max_tokens": 160,
    });

    let search_args = match api.stream_chat_with_events(parse_body, |_| {}).await {
        Ok((ans, _, _)) => parse_mercari_search_params(&ans, criteria),
        Err(e) => return Err(e),
    };

    let kw = search_args
        .get("keyword")
        .and_then(|v| v.as_str())
        .unwrap_or(criteria)
        .to_string();
    push_trace(
        &format!("[2] Initial Mercari search: {search_args}"),
        &mut on_event,
    );
    on_event(StreamEvent::Status(format!(
        "searching jp.mercari.com via mercari-mcp for \"{kw}\"..."
    )));

    let mut mcp = McpStdioClient::spawn()
        .await
        .map_err(|e| ApiError::Server(e.to_string()))?;

    let search_res = mcp
        .call_tool("mercari_search", search_args.clone())
        .await
        .map_err(|e| ApiError::Server(e.to_string()))?;

    let mut items: Vec<Value> = search_res
        .get("structuredContent")
        .and_then(|s| s.get("items"))
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default();

    let mut discovered_models: Vec<String> = Vec::new();
    if items.is_empty() {
        push_trace(
            &format!(
                "[3] 0 listings for \"{kw}\" — falling back to web search for the full request..."
            ),
            &mut on_event,
        );
        on_event(StreamEvent::Status(
            "0 Mercari results; searching web for matching product models...".into(),
        ));

        let web_q_prompt = format!(
            "Turn this shopping requirement into a concise web search query (5-10 words) to find specific product or smartphone model names.\n\
             Requirement: \"{criteria}\"\n\
             Output ONLY the search query string, no quotes or explanation."
        );
        let web_q_body = json!({
            "model": model,
            "messages": [{"role": "user", "content": web_q_prompt}],
            "temperature": 0.1,
            "max_tokens": 60,
        });
        let web_query = match api.stream_chat_with_events(web_q_body, |_| {}).await {
            Ok((ans, _, _)) => {
                let q = ans.trim().trim_matches('"').to_string();
                if q.is_empty() {
                    criteria.to_string()
                } else {
                    q
                }
            }
            Err(_) => criteria.to_string(),
        };
        push_trace(
            &format!("[4] Web search query: \"{web_query}\""),
            &mut on_event,
        );

        let snippets = web_search_snippets(&web_query, 6).await;
        let snippet_text = if snippets.is_empty() {
            push_trace(
                "[5] Web search returned no snippets; asking model for candidate models directly.",
                &mut on_event,
            );
            "(no web snippets available)".to_string()
        } else {
            push_trace(
                &format!("[5] Found {} web results:", snippets.len()),
                &mut on_event,
            );
            let mut s = String::new();
            for (i, (t, sn)) in snippets.iter().enumerate() {
                push_trace(&format!("    {}. {} — {}", i + 1, t, sn), &mut on_event);
                s.push_str(&format!("{}. {} — {}\n", i + 1, t, sn));
            }
            s
        };

        on_event(StreamEvent::Status(
            "extracting candidate product models from web results...".into(),
        ));
        let extract_prompt = format!(
            "User requirement: \"{criteria}\"\n\n\
             Web search results:\n{snippet_text}\n\n\
             Based on the user requirement and web results, list 3 to 5 specific product/smartphone model names to search on Mercari Japan.\n\
             Return ONLY a JSON array of short model names (e.g. [\"POCO F6\", \"Nothing Phone 2a\", \"Xiaomi 13T Pro\"]). No prose."
        );
        let extract_body = json!({
            "model": model,
            "messages": [{"role": "user", "content": extract_prompt}],
            "temperature": 0.2,
            "max_tokens": 120,
        });
        if let Ok((ans, _, _)) = api.stream_chat_with_events(extract_body, |_| {}).await {
            discovered_models = parse_model_candidates_json(&ans);
        }

        if !discovered_models.is_empty() {
            push_trace(
                &format!(
                    "[6] Candidate models to search on Mercari: {}",
                    discovered_models.join(", ")
                ),
                &mut on_event,
            );
            let mut seen_ids = HashSet::new();
            for candidate in &discovered_models {
                on_event(StreamEvent::Status(format!(
                    "searching Mercari for \"{candidate}\"..."
                )));
                let mut per_args = search_args.clone();
                if let Some(obj) = per_args.as_object_mut() {
                    obj.insert("keyword".into(), json!(candidate));
                    obj.insert("limit".into(), json!(5));
                }
                if let Ok(res) = mcp.call_tool("mercari_search", per_args).await {
                    let found = res
                        .get("structuredContent")
                        .and_then(|s| s.get("items"))
                        .and_then(|a| a.as_array())
                        .cloned()
                        .unwrap_or_default();
                    push_trace(
                        &format!("    -> \"{candidate}\": {} listings", found.len()),
                        &mut on_event,
                    );
                    for it in found {
                        let id = it
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        if !id.is_empty() && seen_ids.insert(id) {
                            items.push(it);
                        }
                    }
                }
                if items.len() >= 12 {
                    break;
                }
            }
        }
    }

    if items.is_empty() {
        let tried = if discovered_models.is_empty() {
            format!("\"{kw}\"")
        } else {
            format!(
                "\"{kw}\" and web-discovered models ({})",
                discovered_models.join(", ")
            )
        };
        let msg = format!(
            "No on-sale listings found on jp.mercari.com for {tried} (searched via mercari-mcp using {model}). Try broadening your criteria."
        );
        on_event(StreamEvent::ContentDelta(msg.clone()));
        return Ok((
            msg,
            trace,
            RunStats {
                model: model.to_string(),
                t_total: 0.0,
                t_load: 0.0,
                timings: Value::Null,
                info: Default::default(),
                think_tokens: 0,
            },
        ));
    }

    // Guardrail: enforce price_max if specified, and filter out obvious cases/films/junk
    // unless the user explicitly asked for them.
    let price_max_cap = search_args
        .get("price_max")
        .and_then(|v| v.as_u64())
        .filter(|&p| p > 0);
    let crit_low = criteria.to_ascii_lowercase();
    let wants_acc = crit_low.contains("case")
        || crit_low.contains("junk")
        || criteria.contains("ケース")
        || criteria.contains("フィルム")
        || criteria.contains("ジャンク");
    if let Some(cap) = price_max_cap {
        let under: Vec<Value> = items
            .iter()
            .filter(|it| it.get("price").and_then(|v| v.as_u64()).unwrap_or(0) <= cap)
            .cloned()
            .collect();
        if !under.is_empty() {
            items = under;
        }
    }
    if !wants_acc {
        const ACC_WORDS: &[&str] = &[
            "ケース",
            "カバー",
            "フィルム",
            "保護ガラス",
            "空箱",
            "箱のみ",
            "ジャンク",
        ];
        let non_acc: Vec<Value> = items
            .iter()
            .filter(|it| {
                let name = it.get("name").and_then(|v| v.as_str()).unwrap_or("");
                !ACC_WORDS.iter().any(|w| name.contains(w))
            })
            .cloned()
            .collect();
        if !non_acc.is_empty() {
            items = non_acc;
        }
    }

    on_event(StreamEvent::Status(format!(
        "found {} listings; fetching details & photos for top 5...",
        items.len()
    )));

    let mut enriched = Vec::new();
    for item in items.iter().take(5) {
        let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
        if id.is_empty() {
            continue;
        }
        let detail = mcp
            .call_tool("mercari_get_item", json!({ "id": id }))
            .await
            .ok()
            .and_then(|r| r.get("structuredContent").cloned());

        let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let price = item.get("price").and_then(|v| v.as_u64()).unwrap_or(0);
        let cond = item
            .get("condition_label")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown");
        let url = item.get("url").and_then(|v| v.as_str()).unwrap_or("");
        let mut photos: Vec<String> = detail
            .as_ref()
            .and_then(|d| d.get("photos"))
            .and_then(|p| p.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .map(upgrade_mercari_photo_to_720px)
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        if photos.is_empty() {
            if let Some(raw) = item.get("image_url").and_then(|v| v.as_str()) {
                let up = upgrade_mercari_photo_to_720px(raw);
                if !up.is_empty() {
                    photos.push(up);
                }
            }
        }
        let photo = photos.first().cloned().unwrap_or_default();
        let desc = detail
            .as_ref()
            .and_then(|d| d.get("description"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .chars()
            .take(280)
            .collect::<String>()
            .replace('\n', " ");

        enriched.push((
            id.to_string(),
            name.to_string(),
            price,
            cond.to_string(),
            url.to_string(),
            photo,
            photos,
            desc,
        ));
    }

    // Download all published product photos in parallel for the TUI overview & zoom modal
    let mut flat_urls: Vec<String> = Vec::new();
    let mut photo_counts: Vec<usize> = Vec::with_capacity(enriched.len());
    for (_, _, _, _, _, _, photos, _) in &enriched {
        photo_counts.push(photos.len());
        flat_urls.extend(photos.iter().cloned());
    }
    let flat_bytes = fetch_mercari_images_for_urls(&flat_urls).await;
    let mut bytes_iter = flat_bytes.into_iter();

    let cards: Vec<MercariProductCard> = enriched
        .iter()
        .zip(photo_counts.into_iter())
        .enumerate()
        .map(
            |(rank, ((id, name, price, cond, url, photo, photos, desc), count))| {
                let images_bytes: Vec<Option<Vec<u8>>> = (&mut bytes_iter).take(count).collect();
                let image_bytes = images_bytes.first().cloned().flatten();
                MercariProductCard {
                    id: id.clone(),
                    name: name.clone(),
                    price: *price,
                    condition: cond.clone(),
                    url: url.clone(),
                    photo_url: photo.clone(),
                    photo_urls: photos.clone(),
                    description: desc.clone(),
                    relevance_note: String::new(),
                    relevance_rank: rank,
                    image_bytes,
                    images_bytes,
                }
            },
        )
        .collect();
    on_cards(cards.clone());

    let mut catalog_text = String::new();
    for (i, (_id, name, price, cond, url, photo, photos, desc)) in enriched.iter().enumerate() {
        catalog_text.push_str(&format!(
            "[{}] {} | ¥{} | {} | {} photos | Link: {} | Photo: {}\n    Desc: {}\n",
            i + 1,
            name,
            price,
            cond,
            photos.len(),
            url,
            photo,
            desc
        ));
    }

    on_event(StreamEvent::Status(format!(
        "evaluating & ranking matches with {model}..."
    )));

    let eval_prompt = format!(
        "You are a helpful Mercari Japan shopping assistant.\n\
         User criteria: \"{criteria}\"\n\n\
         Real listings fetched from jp.mercari.com:\n{catalog_text}\n\
         Instructions:\n\
         - ONLY discuss the numbered listings [1]..[{}] above. NEVER invent, modify, or guess any product, price, spec, or URL.\n\
         - Start your response with one line per listing ordered from MOST relevant to LEAST relevant to the user's criteria, using this exact format:\n\
           RANK [N]: <1 concise sentence explaining why this item matches or misses the user's criteria>\n\
         - After the RANK lines, add a brief overall recommendation summarizing condition/battery/color notes from descriptions.\n\
         - If a spec (RAM, SoC, battery health, SIM-free) is not written in the title or description, say \"not listed in description\"—never guess.\n\
         - Do NOT write URLs yourself (exact verified links are appended automatically below).",
        enriched.len()
    );

    let eval_body = json!({
        "model": model,
        "messages": [{"role": "user", "content": eval_prompt}],
        "temperature": 0.1,
        "max_tokens": 550,
    });

    let (raw_answer, eval_reasoning, stats) = api
        .stream_chat_with_events(eval_body, |ev| on_event(ev))
        .await?;

    let ranking = parse_mercari_ranking(&raw_answer, cards.len());
    let ranked_cards: Vec<MercariProductCard> = ranking
        .into_iter()
        .enumerate()
        .filter_map(|(rank_pos, (orig_idx, note))| {
            cards.get(orig_idx).cloned().map(|mut c| {
                c.relevance_rank = rank_pos;
                c.relevance_note = note;
                c
            })
        })
        .collect();
    if !ranked_cards.is_empty() {
        on_cards(ranked_cards);
    }

    let allowed_urls: Vec<&str> = enriched
        .iter()
        .map(|(_, _, _, _, url, _, _, _)| url.as_str())
        .collect();
    let allowed_ids: Vec<&str> = enriched
        .iter()
        .map(|(id, _, _, _, _, _, _, _)| id.as_str())
        .collect();
    let mut answer = sanitize_mercari_answer(&raw_answer, &allowed_urls, &allowed_ids);

    let full_reasoning = if eval_reasoning.trim().is_empty() {
        trace
    } else if trace.trim().is_empty() {
        eval_reasoning
    } else {
        format!("{trace}\n\n{eval_reasoning}")
    };

    // Append a guaranteed verified links & photos block so the user always has exact clickable URLs
    let mut verified_block = format!("\n\nVerified jp.mercari.com listings (model: {model}):");
    for (i, (_id, name, price, cond, url, photo, _photos, _desc)) in enriched.iter().enumerate() {
        verified_block.push_str(&format!(
            "\n\n{}. {} — ¥{} ({})\n   {}\n   Photo: {}",
            i + 1,
            name,
            price,
            cond,
            url,
            if photo.is_empty() {
                "(none)"
            } else {
                photo.as_str()
            }
        ));
    }
    on_event(StreamEvent::ContentDelta(verified_block.clone()));
    answer.push_str(&verified_block);

    Ok((answer, full_reasoning, stats))
}

/// Parse `RANK [N]: <comment>` lines from the LLM's evaluation into ordered `(0_based_idx, comment)` pairs.
pub fn parse_mercari_ranking(raw: &str, count: usize) -> Vec<(usize, String)> {
    let mut out = Vec::with_capacity(count);
    let mut seen = vec![false; count];
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(open) = trimmed.find('[') else {
            continue;
        };
        let Some(close_rel) = trimmed[open + 1..].find(']') else {
            continue;
        };
        let prefix = trimmed[..open].trim();
        let prefix_upper = prefix.to_ascii_uppercase();
        let looks_like_rank_prefix = prefix.is_empty()
            || prefix_upper.starts_with("RANK")
            || prefix.ends_with('.')
            || prefix.ends_with('-')
            || prefix.ends_with('*');
        if !looks_like_rank_prefix {
            continue;
        }
        let num_str = trimmed[open + 1..open + 1 + close_rel].trim();
        let Ok(one_based) = num_str.parse::<usize>() else {
            continue;
        };
        if one_based == 0 || one_based > count {
            continue;
        }
        let idx = one_based - 1;
        if seen[idx] {
            continue;
        }
        let rest = trimmed[open + 1 + close_rel + 1..]
            .trim_start_matches(|c: char| c == ':' || c == '-' || c == '—' || c.is_whitespace())
            .trim();
        seen[idx] = true;
        out.push((idx, rest.to_string()));
    }
    for (idx, was_seen) in seen.into_iter().enumerate() {
        if !was_seen {
            out.push((idx, String::new()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_mercari_query() {
        assert_eq!(
            extract_mercari_query("@mercari pixel 10, with good battery condition, white"),
            Some("pixel 10, with good battery condition, white".to_string())
        );
        assert_eq!(
            extract_mercari_query("hey @Mercari   macbook air m2  "),
            Some("hey macbook air m2".to_string())
        );
        assert_eq!(extract_mercari_query("normal chat message"), None);
        assert_eq!(extract_mercari_query("email@mercari.com"), None);
        assert_eq!(extract_mercari_query("@mercari   "), None);
    }

    #[test]
    fn test_select_mercari_model_prefers_2b() {
        let mk = |id: &str| InstalledModelRow {
            id: id.to_string(),
            file: format!("{id}.gguf"),
            size_bytes: 0,
            has_vision: false,
            catalog_mmproj: None,
            ctx_size: 8192,
            is_custom_ctx: false,
            is_default: false,
        };
        let installed = vec![
            mk("translategemma-2b"),
            mk("qwen3.5-9b"),
            mk("gemma-3-4b"),
            mk("qwen3-2b-instruct"),
        ];
        assert_eq!(
            select_mercari_model(&installed, "qwen3.5-9b", "qwen3.5-9b"),
            "qwen3-2b-instruct"
        );
        assert_eq!(
            select_mercari_model(&[], "qwen3.5-9b", "qwen3.5-9b"),
            "qwen3.5-9b"
        );
    }

    #[test]
    fn test_parse_mercari_search_params_with_fences_and_fallback() {
        let raw =
            "```json\n{\"keyword\": \"Pixel 10 white\", \"item_condition_id\": [1, 2, 3]}\n```";
        let parsed = parse_mercari_search_params(raw, "fallback");
        assert_eq!(parsed["keyword"], "Pixel 10 white");
        assert_eq!(parsed["status"], json!(["on_sale"]));

        let fb = parse_mercari_search_params("not json", "pixel 10");
        assert_eq!(fb["keyword"], "pixel 10");
    }

    #[test]
    fn test_parse_duckduckgo_html_and_model_candidates() {
        let html = r#"
            <div class="result">
                <a class="result__a" href="https://example.com">Best Snapdragon Phones Under 60000 JPY</a>
                <a class="result__snippet">POCO F6 and Nothing Phone (2a) Plus offer 12GB RAM and Snapdragon NPU.</a>
            </div>
        "#;
        let snippets = parse_duckduckgo_html(html, 5);
        assert_eq!(snippets.len(), 1);
        assert_eq!(snippets[0].0, "Best Snapdragon Phones Under 60000 JPY");
        assert!(snippets[0].1.contains("POCO F6"));

        let models =
            parse_model_candidates_json("```json\n[\"POCO F6\", \"Nothing Phone (2a) Plus\"]\n```");
        assert_eq!(models, vec!["POCO F6", "Nothing Phone (2a) Plus"]);
    }

    #[test]
    fn test_sanitize_mercari_answer_strips_hallucinated_links_and_ids() {
        let raw = "Check [1] at https://jp.mercari.com/item/m11111111111 or fake https://jp.mercari.com/item/m99999999999 and id m88888888888.";
        let clean = sanitize_mercari_answer(
            raw,
            &["https://jp.mercari.com/item/m11111111111"],
            &["m11111111111"],
        );
        assert!(clean.contains("https://jp.mercari.com/item/m11111111111"));
        assert!(!clean.contains("m99999999999"));
        assert!(!clean.contains("m88888888888"));
        assert!(clean.contains("[unverified-link-removed]"));
        assert!(clean.contains("[unverified-id-removed]"));
    }

    #[test]
    fn test_parse_mercari_ranking() {
        let raw = "RANK [3]: Best match, SIM-free white Pixel 10 under budget.\n\
                   RANK [1]: Good condition, slightly higher price.\n\
                   - [2]: Missing battery details.";
        let ranked = parse_mercari_ranking(raw, 4);
        assert_eq!(ranked.len(), 4);
        assert_eq!(
            ranked[0],
            (2, "Best match, SIM-free white Pixel 10 under budget.".to_string())
        );
        assert_eq!(
            ranked[1],
            (0, "Good condition, slightly higher price.".to_string())
        );
        assert_eq!(ranked[2], (1, "Missing battery details.".to_string()));
        assert_eq!(ranked[3], (3, String::new()));
    }
}
