//! `@mercari` Chat integration: uses a local ~2B model on `llama-swap` + the independent
//! `mercari-mcp` stdio MCP server to search `jp.mercari.com` and present matching products
//! with picture URLs and `mercari.jp` links.

use crate::api::{ApiClient, ApiError, RunStats, StreamEvent};
use crate::config::InstalledModelRow;
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// A Mercari product card with optional downloaded thumbnail bytes for TUI preview & zoom.
#[derive(Debug, Clone)]
pub struct MercariProductCard {
    pub id: String,
    pub name: String,
    pub price: u64,
    pub condition: String,
    pub url: String,
    pub photo_url: String,
    pub description: String,
    pub image_bytes: Option<Vec<u8>>,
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

/// If `raw` contains `@mercari <criteria>`, return `Some(criteria)`.
pub fn extract_mercari_query(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let idx = lower.find("@mercari")?;
    let after = raw[idx + "@mercari".len()..].trim();
    if after.is_empty() {
        None
    } else {
        Some(after.to_string())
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
        let stdin = child.stdin.take().ok_or_else(|| anyhow!("missing mercari-mcp stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow!("missing mercari-mcp stdout"))?;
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
        let name = t.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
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
pub async fn call_mercari_tool_for_agent(name: &str, args_json: &str) -> Result<crate::agent::Reply> {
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
        .unwrap_or(criteria);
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

    let items: Vec<Value> = search_res
        .get("structuredContent")
        .and_then(|s| s.get("items"))
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default();

    if items.is_empty() {
        let msg = format!(
            "No on-sale listings found on jp.mercari.com for keyword \"{kw}\" (searched via mercari-mcp using {model}). Try broadening your criteria."
        );
        on_event(StreamEvent::ContentDelta(msg.clone()));
        return Ok((
            msg,
            String::new(),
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
        let photo_raw = detail
            .as_ref()
            .and_then(|d| d.get("photos"))
            .and_then(|p| p.as_array())
            .and_then(|a| a.first())
            .and_then(|v| v.as_str())
            .or_else(|| item.get("image_url").and_then(|v| v.as_str()))
            .unwrap_or("");
        let photo = upgrade_mercari_photo_to_720px(photo_raw);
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
            desc,
        ));
    }

    // Download thumbnail images in parallel for the TUI overview & zoom modal
    let img_client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .user_agent("Mozilla/5.0")
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let img_futs = enriched.iter().map(|(_, _, _, _, _, photo, _)| {
        let c = img_client.clone();
        let u = photo.clone();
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
    let img_results = futures_util::future::join_all(img_futs).await;

    let cards: Vec<MercariProductCard> = enriched
        .iter()
        .zip(img_results.into_iter())
        .map(|((id, name, price, cond, url, photo, desc), image_bytes)| MercariProductCard {
            id: id.clone(),
            name: name.clone(),
            price: *price,
            condition: cond.clone(),
            url: url.clone(),
            photo_url: photo.clone(),
            description: desc.clone(),
            image_bytes,
        })
        .collect();
    on_cards(cards);

    let mut catalog_text = String::new();
    for (i, (_id, name, price, cond, url, photo, desc)) in enriched.iter().enumerate() {
        catalog_text.push_str(&format!(
            "[{}] {} | ¥{} | {} | Link: {} | Photo: {}\n    Desc: {}\n",
            i + 1,
            name,
            price,
            cond,
            url,
            photo,
            desc
        ));
    }

    on_event(StreamEvent::Status(format!(
        "evaluating matches with {model}..."
    )));

    let eval_prompt = format!(
        "You are a helpful Mercari Japan shopping assistant.\n\
         User criteria: \"{criteria}\"\n\n\
         Listings from jp.mercari.com:\n{catalog_text}\n\
         Recommend the best matching products for the user's criteria. \
         For each recommended product, include its title, price in ¥, condition/battery/color notes from the description, its exact Mercari link, and its photo URL."
    );

    let eval_body = json!({
        "model": model,
        "messages": [{"role": "user", "content": eval_prompt}],
        "temperature": 0.3,
        "max_tokens": 500,
    });

    let (mut answer, reasoning, stats) = api
        .stream_chat_with_events(eval_body, |ev| on_event(ev))
        .await?;

    // Append a guaranteed verified links & photos block so the user always has exact clickable URLs
    let mut verified_block = format!("\n\nVerified jp.mercari.com listings (model: {model}):");
    for (i, (_id, name, price, cond, url, photo, _desc)) in enriched.iter().enumerate() {
        verified_block.push_str(&format!(
            "\n\n{}. {} — ¥{} ({})\n   {}\n   Photo: {}",
            i + 1,
            name,
            price,
            cond,
            url,
            if photo.is_empty() { "(none)" } else { photo.as_str() }
        ));
    }
    on_event(StreamEvent::ContentDelta(verified_block.clone()));
    answer.push_str(&verified_block);

    Ok((answer, reasoning, stats))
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
            Some("macbook air m2".to_string())
        );
        assert_eq!(extract_mercari_query("normal chat message"), None);
        assert_eq!(extract_mercari_query("@mercari   "), None);
    }

    #[test]
    fn test_select_mercari_model_prefers_2b() {
        let mk = |id: &str| InstalledModelRow {
            id: id.to_string(),
            file: format!("{id}.gguf"),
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
        let raw = "```json\n{\"keyword\": \"Pixel 10 white\", \"item_condition_id\": [1, 2, 3]}\n```";
        let parsed = parse_mercari_search_params(raw, "fallback");
        assert_eq!(parsed["keyword"], "Pixel 10 white");
        assert_eq!(parsed["status"], json!(["on_sale"]));

        let fb = parse_mercari_search_params("not json", "pixel 10");
        assert_eq!(fb["keyword"], "pixel 10");
    }
}
