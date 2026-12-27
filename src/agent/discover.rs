//! Polite story discovery from a configured site (default: `https://stacker.news`)
//! using `gentle-crawl`, and automatic submission to `news.packetwraith.site` via
//! `find_story` -> `discuss_story` -> `job_status`.

use super::metrics::AgentMetrics;
use super::{AgentEvent, Call, Client, Reply, Settings, SpendTracker, call_autonomous};
use gentle_crawl::{
    ACCEPT_HTML, ACCEPT_RSS, FileStore, Kind, Line, MemoryStore, Polite, client_builder, feed,
    public_url, reader, why,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

pub const DEFAULT_DISCOVER_SITE: &str = "https://stacker.news";
pub const DEFAULT_DISCOVER_MAX: usize = 1;
const MAX_HISTORY_ENTRIES: usize = 500;
const MAX_TITLE_CHARS: usize = 220;
const JOB_POLL_INTERVAL: Duration = Duration::from_secs(5);
const JOB_POLL_ATTEMPTS: usize = 36;

/// A candidate story/discussion discovered from the target site's first page or feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredStory {
    pub title: String,
    pub url: String,
    pub summary: String,
    pub published: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HistoryEntry {
    url: String,
    title: String,
    status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    story_id: Option<String>,
    seen_at: i64,
}

/// Persisted list of recently processed stories so repeated runs don't re-submit them.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct DiscoverHistory {
    entries: Vec<HistoryEntry>,
}

impl DiscoverHistory {
    pub fn path(llm_home: &Path) -> PathBuf {
        llm_home.join("agent-discovered.json")
    }

    pub fn load(llm_home: &Path) -> Self {
        let p = Self::path(llm_home);
        let Ok(raw) = std::fs::read_to_string(&p) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self, llm_home: &Path) {
        let p = Self::path(llm_home);
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(p, json);
        }
    }

    pub fn contains(&self, url: &str, title: &str) -> bool {
        let norm_url = normalise_key(url);
        let norm_title = normalise_key(title);
        self.entries.iter().any(|e| {
            (!norm_url.is_empty() && normalise_key(&e.url) == norm_url)
                || (!norm_title.is_empty() && normalise_key(&e.title) == norm_title)
        })
    }

    pub fn record(&mut self, url: &str, title: &str, status: &str, story_id: Option<String>) {
        if self.contains(url, title) {
            return;
        }
        self.entries.push(HistoryEntry {
            url: url.to_string(),
            title: title.to_string(),
            status: status.to_string(),
            story_id,
            seen_at: chrono::Utc::now().timestamp(),
        });
        if self.entries.len() > MAX_HISTORY_ENTRIES {
            let drop_n = self.entries.len() - MAX_HISTORY_ENTRIES;
            self.entries.drain(0..drop_n);
        }
    }
}

fn normalise_key(s: &str) -> String {
    s.trim().trim_end_matches('/').to_ascii_lowercase()
}

fn clip_chars(s: &str, max_chars: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn looks_like_feed_url(url: &reqwest::Url) -> bool {
    let path = url.path().to_ascii_lowercase();
    path.ends_with(".xml")
        || path.ends_with("/rss")
        || path.ends_with("/atom")
        || path.ends_with("/feed")
        || path.contains("/rss/")
        || path.contains("/feed/")
}

/// Convert `gentle_crawl::Feed` items into `DiscoveredStory` entries, deduplicated.
pub fn stories_from_feed(parsed: &feed::Feed) -> Vec<DiscoveredStory> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in &parsed.items {
        let title = item.title.trim();
        let url = item.url.trim();
        if title.is_empty() || url.is_empty() {
            continue;
        }
        let key = normalise_key(url);
        if !seen.insert(key) {
            continue;
        }
        out.push(DiscoveredStory {
            title: title.to_string(),
            url: url.to_string(),
            summary: item.summary.trim().to_string(),
            published: item.published.trim().to_string(),
        });
    }
    out
}

/// Extract stories from Next.js `__NEXT_DATA__` JSON if present (fallback for sites like stacker.news).
pub fn stories_from_next_data(html: &str, base_url: &str) -> Vec<DiscoveredStory> {
    let marker = r#"id="__NEXT_DATA__""#;
    let Some(idx) = html.find(marker) else {
        return Vec::new();
    };
    let Some(gt) = html[idx..].find('>') else {
        return Vec::new();
    };
    let start = idx + gt + 1;
    let Some(end) = html[start..].find("</script>") else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&html[start..start + end]) else {
        return Vec::new();
    };
    let Some(items) = val
        .pointer("/props/pageProps/data/items/items")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let origin = base_url.trim_end_matches('/');
    let mut out = Vec::new();
    for item in items {
        let title = item["title"].as_str().unwrap_or("").trim();
        if title.is_empty() {
            continue;
        }
        let url = item["url"]
            .as_str()
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .or_else(|| item["id"].as_str().map(|id| format!("{origin}/items/{id}")))
            .unwrap_or_default();
        if url.is_empty() {
            continue;
        }
        let sats = item["sats"].as_u64().unwrap_or(0);
        let comments = item["ncomments"].as_u64().unwrap_or(0);
        out.push(DiscoveredStory {
            title: title.to_string(),
            url,
            summary: format!("{sats} sats · {comments} comments"),
            published: item["createdAt"].as_str().unwrap_or("").to_string(),
        });
    }
    out
}

/// Lightly crawl just the first page (or RSS/Atom feed) of `site_url` using `gentle-crawl`.
pub async fn crawl_front_page(
    site_url: &str,
    llm_home: &Path,
) -> Result<Vec<DiscoveredStory>, String> {
    let url = public_url(site_url)?;
    let line = Arc::new(Line::new(1.0));
    let polite = Polite::with_user_agent(
        line.clone(),
        "llama-cockpit/0.1 (polite-discover)",
        "llama-cockpit",
    );
    match FileStore::new(llm_home.join("crawl-cache")) {
        Ok(store) => polite.set_store(Arc::new(store)),
        Err(_) => polite.set_store(Arc::new(MemoryStore::new())),
    }
    let http = client_builder(&line, polite.user_agent())
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {e}"))?;

    reader(why("discover", async {
        if looks_like_feed_url(&url) {
            let fetched = polite
                .get(&http, url, 512 * 1024, ACCEPT_RSS, Kind::Feed)
                .await?;
            let parsed = feed::parse(&fetched.body);
            return Ok(stories_from_feed(&parsed));
        }

        // Fetch only the first page lightly.
        let fetched = polite
            .get(&http, url.clone(), 600 * 1024, ACCEPT_HTML, Kind::Page)
            .await?;

        // 1. Standard RSS/Atom autodiscovery via <link rel="alternate">.
        if let Some(feed_url_str) = feed::discover(&fetched.body, &fetched.url) {
            if let Ok(feed_url) = public_url(&feed_url_str) {
                if let Ok(feed_fetched) = polite
                    .get(&http, feed_url, 512 * 1024, ACCEPT_RSS, Kind::Feed)
                    .await
                {
                    let stories = stories_from_feed(&feed::parse(&feed_fetched.body));
                    if !stories.is_empty() {
                        return Ok(stories);
                    }
                }
            }
        }

        // 2. Well-known /rss fallback (e.g. stacker.news serves /rss without a <link rel="alternate"> tag).
        if let Ok(rss_url) = url
            .join("/rss")
            .and_then(|u| public_url(u.as_str()).map_err(|_| url::ParseError::EmptyHost))
        {
            if let Ok(feed_fetched) = polite
                .get(&http, rss_url, 512 * 1024, ACCEPT_RSS, Kind::Feed)
                .await
            {
                let stories = stories_from_feed(&feed::parse(&feed_fetched.body));
                if !stories.is_empty() {
                    return Ok(stories);
                }
            }
        }

        // 3. Fallback: extract front-page items from __NEXT_DATA__ if present.
        let stories = stories_from_next_data(&fetched.body, &fetched.url);
        if !stories.is_empty() {
            return Ok(stories);
        }

        Err(format!(
            "No feed or front-page stories found at {}",
            fetched.url
        ))
    }))
    .await
}

/// Returns `true` if `find_story` found an existing story covering the query.
pub fn has_existing_story(reply: &Reply) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(&reply.text) else {
        return false;
    };
    if v.get("candidates").and_then(Value::as_array).is_some() {
        return false;
    }
    v.get("story").is_some_and(|s| !s.is_null())
        || v.get("story_id").is_some_and(|s| !s.is_null())
        || v.get("id").is_some_and(|s| !s.is_null())
}

pub fn extract_job_id(reply: &Reply) -> Option<String> {
    let v = serde_json::from_str::<Value>(&reply.text).ok()?;
    for key in ["job", "job_id", "id"] {
        if let Some(s) = v.get(key).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

pub fn parse_job_status(reply: &Reply) -> (Option<String>, Option<String>, Option<String>) {
    let Ok(v) = serde_json::from_str::<Value>(&reply.text) else {
        return (None, None, None);
    };
    let status = v.get("status").and_then(Value::as_str).map(String::from);
    let step = v
        .get("step")
        .or_else(|| v.get("current_step"))
        .and_then(Value::as_str)
        .map(String::from);
    let story_id = v
        .get("story_id")
        .or_else(|| v.get("storyId"))
        .or_else(|| v.get("story").and_then(|s| s.get("id")))
        .and_then(|s| {
            s.as_str()
                .map(String::from)
                .or_else(|| s.as_u64().map(|n| n.to_string()))
        });
    (status, step, story_id)
}

async fn call_mcp_step(
    client: &Client,
    call: &Call,
    set: &Settings,
    tracker: &mut SpendTracker,
    metrics: Option<&AgentMetrics>,
    tx: Option<&UnboundedSender<AgentEvent>>,
) -> Result<Reply, String> {
    let (reply, dec) = call_autonomous(client, call, set, tracker, metrics).await?;
    if let (Some(d), Some(sender)) = (dec, tx) {
        let _ = sender.send(AgentEvent::Decision(d));
    }
    Ok(reply)
}

fn send_status(tx: Option<&UnboundedSender<AgentEvent>>, msg: impl Into<String>) {
    if let Some(sender) = tx {
        let _ = sender.send(AgentEvent::Status(msg.into()));
    }
}

/// Crawl `crawl_site` lightly, pick up to `max_per_run` new stories, and ask
/// `news.packetwraith.site` (`discuss_story`) to discuss them.
pub async fn discover_and_discuss(
    client: &Client,
    set: &Settings,
    tracker: &mut SpendTracker,
    metrics: Option<&AgentMetrics>,
    llm_home: &Path,
    crawl_site: &str,
    max_per_run: usize,
    tx: Option<&UnboundedSender<AgentEvent>>,
) -> Result<Reply, String> {
    let limit = max_per_run.max(1);
    send_status(tx, format!("crawling {crawl_site} (first page)..."));
    let stories = crawl_front_page(crawl_site, llm_home).await?;
    if stories.is_empty() {
        return Err(format!("No stories discovered at {crawl_site}."));
    }

    let mut history = DiscoverHistory::load(llm_home);
    let mut skipped_history = 0usize;
    let mut skipped_existing = 0usize;
    let mut discussed: Vec<String> = Vec::new();
    let mut last_reply: Option<Reply> = None;

    for story in &stories {
        if discussed.len() >= limit {
            break;
        }
        if history.contains(&story.url, &story.title) {
            skipped_history += 1;
            continue;
        }

        send_status(tx, format!("checking: {}", clip_chars(&story.title, 48)));
        let find_args = json!({ "input": story.url }).to_string();
        let find_call = Call::new("find_story", &find_args)?;
        let find_reply = call_mcp_step(client, &find_call, set, tracker, metrics, tx).await?;
        if !find_reply.failed && has_existing_story(&find_reply) {
            history.record(&story.url, &story.title, "existing", None);
            history.save(llm_home);
            skipped_existing += 1;
            continue;
        }

        send_status(
            tx,
            format!("requesting discuss_story: {}", clip_chars(&story.title, 40)),
        );
        let discuss_args = json!({
            "title": clip_chars(&story.title, MAX_TITLE_CHARS),
            "url": story.url,
        })
        .to_string();
        let discuss_call = Call::new("discuss_story", &discuss_args)?;
        let reply = call_mcp_step(client, &discuss_call, set, tracker, metrics, tx).await?;

        // If the site asks for payment/auth/bill, return that Reply immediately so the caller handles it.
        if reply.ask.is_some() || reply.failed {
            return Ok(reply);
        }

        let mut outcome_note = format!("{} ({})", story.title, story.url);
        let mut story_id: Option<String> = None;

        if let Some(job_id) = extract_job_id(&reply) {
            outcome_note.push_str(&format!("\n  job: {job_id}"));
            for attempt in 1..=JOB_POLL_ATTEMPTS {
                send_status(
                    tx,
                    format!(
                        "discussing ({attempt}/{JOB_POLL_ATTEMPTS}): {}",
                        clip_chars(&story.title, 36)
                    ),
                );
                tokio::time::sleep(JOB_POLL_INTERVAL).await;
                let status_call = Call::new("job_status", &json!({ "job": job_id }).to_string())?;
                let status_reply =
                    call_mcp_step(client, &status_call, set, tracker, metrics, tx).await?;
                let (st, step, sid) = parse_job_status(&status_reply);
                if let Some(step_str) = &step {
                    send_status(tx, format!("discussing: {step_str}"));
                }
                if let Some(id) = sid {
                    story_id = Some(id.clone());
                    outcome_note.push_str(&format!("\n  story_id: {id}"));
                }
                match st.as_deref() {
                    Some("done") => {
                        outcome_note.push_str(" [done]");
                        break;
                    }
                    Some("failed") => {
                        outcome_note.push_str(&format!(" [failed: {}]", status_reply.text));
                        break;
                    }
                    _ => {}
                }
            }
        } else {
            outcome_note.push_str(&format!("\n  reply: {}", clip_chars(&reply.text, 200)));
        }

        history.record(&story.url, &story.title, "discussed", story_id);
        history.save(llm_home);
        discussed.push(outcome_note);
        last_reply = Some(reply);
    }

    let mut summary = format!(
        "Discover run on {crawl_site} (max {limit}):\n- Crawled {} stories\n- Skipped {} seen, {} already on site\n- Discussed: {}",
        stories.len(),
        skipped_history,
        skipped_existing,
        discussed.len()
    );
    if !discussed.is_empty() {
        summary.push_str("\n\n");
        summary.push_str(&discussed.join("\n\n"));
    } else {
        summary.push_str("\n\nNo new stories needed discussion.");
    }

    let mut out = Reply::note(summary);
    if let Some(r) = last_reply {
        out.identity = r.identity;
        out.payment = r.payment;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stacker_news_rss_items() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8" ?>
        <rss version="2.0">
          <channel>
            <title>stacker news</title>
            <link>https://stacker.news</link>
            <item>
              <title>Culture is back!</title>
              <link>https://stacker.news/items/1636836</link>
              <pubDate>Fri, 25 Dec 2026 20:27:58 GMT</pubDate>
            </item>
            <item>
              <title>Duplicate link</title>
              <link>https://stacker.news/items/1636836/</link>
            </item>
            <item>
              <title>Second story</title>
              <link>https://example.com/post</link>
            </item>
          </channel>
        </rss>"#;
        let parsed = feed::parse(xml);
        let stories = stories_from_feed(&parsed);
        assert_eq!(stories.len(), 2);
        assert_eq!(stories[0].title, "Culture is back!");
        assert_eq!(stories[0].url, "https://stacker.news/items/1636836");
        assert_eq!(stories[1].title, "Second story");
    }

    #[test]
    fn detects_existing_vs_candidates() {
        let candidates = Reply::note(r#"{"candidates":[{"title":"A"}],"query":"x"}"#.into());
        assert!(!has_existing_story(&candidates));

        let existing = Reply::note(r#"{"story":{"id":"abc123","title":"A"}}"#.into());
        assert!(has_existing_story(&existing));
    }

    #[test]
    fn extracts_job_and_status() {
        let job_reply = Reply::note(r#"{"job":"job_42"}"#.into());
        assert_eq!(extract_job_id(&job_reply).as_deref(), Some("job_42"));

        let status_reply =
            Reply::note(r#"{"status":"done","step":"published","story_id":"st_9"}"#.into());
        let (st, step, sid) = parse_job_status(&status_reply);
        assert_eq!(st.as_deref(), Some("done"));
        assert_eq!(step.as_deref(), Some("published"));
        assert_eq!(sid.as_deref(), Some("st_9"));
    }

    #[test]
    fn history_dedup_and_persistence() {
        let dir = std::env::temp_dir().join(format!("llm-discover-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut h = DiscoverHistory::default();
        h.record(
            "https://stacker.news/items/1/",
            "Hello",
            "discussed",
            Some("s1".into()),
        );
        assert!(h.contains("https://stacker.news/items/1", "other"));
        assert!(h.contains("https://other.example", "hello"));
        h.save(&dir);

        let loaded = DiscoverHistory::load(&dir);
        assert!(loaded.contains("https://stacker.news/items/1", ""));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
