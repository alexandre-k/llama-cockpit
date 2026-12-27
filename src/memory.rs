use crate::api::ApiClient;
use crate::config::AppConfig;
use anyhow::{Context, Result};
use chrono::{DateTime, Local, TimeZone};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const EMBED_TIMEOUT: Duration = Duration::from_secs(6);
const EXTRACT_TIMEOUT: Duration = Duration::from_secs(18);

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct MemoryEntry {
    pub id: i64,
    pub content: String,
    pub tags: String,
    pub source: String,
    pub embed_model: Option<String>,
    pub has_embedding: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct MemoryHit {
    pub id: i64,
    pub content: String,
    pub tags: String,
    pub score: f32,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct SavedMemory {
    pub id: i64,
    pub embedded_with: Option<String>,
}

pub fn memory_db_path(llm_home: &Path) -> PathBuf {
    llm_home.join("memory.db")
}

pub struct MemoryStore {
    conn: Connection,
}

impl MemoryStore {
    pub fn open(llm_home: &Path) -> Result<Self> {
        std::fs::create_dir_all(llm_home)
            .with_context(|| format!("creating {}", llm_home.display()))?;
        Self::open_path(&memory_db_path(llm_home))
    }

    pub fn open_path(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)
            .with_context(|| format!("opening SQLite memory db at {}", path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS memories (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 content TEXT NOT NULL,
                 tags TEXT NOT NULL DEFAULT '',
                 source TEXT NOT NULL DEFAULT 'manual',
                 embedding BLOB,
                 embed_model TEXT,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL
             );
             CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
                 content,
                 tags,
                 content='memories',
                 content_rowid='id'
             );
             CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
                 INSERT INTO memories_fts(rowid, content, tags)
                 VALUES (new.id, new.content, new.tags);
             END;
             CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
                 INSERT INTO memories_fts(memories_fts, rowid, content, tags)
                 VALUES ('delete', old.id, old.content, old.tags);
             END;
             CREATE TRIGGER IF NOT EXISTS memories_au AFTER UPDATE ON memories BEGIN
                 INSERT INTO memories_fts(memories_fts, rowid, content, tags)
                 VALUES ('delete', old.id, old.content, old.tags);
                 INSERT INTO memories_fts(rowid, content, tags)
                 VALUES (new.id, new.content, new.tags);
             END;",
        )
        .context("initializing memory.db schema")?;
        Ok(Self { conn })
    }

    pub fn add(
        &self,
        content: &str,
        tags: &str,
        source: &str,
        embedding: Option<&[f32]>,
        embed_model: Option<&str>,
    ) -> Result<i64> {
        let now = unix_now();
        let blob = embedding.map(encode_embedding);
        self.conn.execute(
            "INSERT INTO memories (content, tags, source, embedding, embed_model, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                content.trim(),
                tags.trim(),
                source.trim(),
                blob,
                embed_model,
                now,
                now
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn list(&self, limit: usize) -> Result<Vec<MemoryEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, content, tags, source, embed_model, embedding IS NOT NULL, created_at, updated_at
             FROM memories
             ORDER BY updated_at DESC, id DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(MemoryEntry {
                id: r.get(0)?,
                content: r.get(1)?,
                tags: r.get(2)?,
                source: r.get(3)?,
                embed_model: r.get(4)?,
                has_embedding: r.get(5)?,
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn count(&self) -> Result<usize> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?;
        Ok(n.max(0) as usize)
    }

    pub fn delete(&self, id: i64) -> Result<bool> {
        let changed = self
            .conn
            .execute("DELETE FROM memories WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    pub fn clear(&self) -> Result<usize> {
        let changed = self.conn.execute("DELETE FROM memories", [])?;
        Ok(changed)
    }

    pub fn has_similar(&self, content: &str, embedding: Option<&[f32]>) -> Result<bool> {
        let norm = content.trim();
        let exact: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE LOWER(TRIM(content)) = LOWER(TRIM(?1))",
            params![norm],
            |r| r.get(0),
        )?;
        if exact > 0 {
            return Ok(true);
        }
        if let Some(q_vec) = embedding {
            if !q_vec.is_empty() {
                let mut stmt = self
                    .conn
                    .prepare("SELECT embedding FROM memories WHERE embedding IS NOT NULL")?;
                let rows = stmt.query_map([], |r| r.get::<_, Vec<u8>>(0))?;
                for row in rows {
                    if let Some(vec) = decode_embedding(&row?) {
                        if vec.len() == q_vec.len() && cosine_similarity(q_vec, &vec) >= 0.90 {
                            return Ok(true);
                        }
                    }
                }
            }
        }
        Ok(false)
    }

    pub fn set_embedding(&self, id: i64, embedding: &[f32], embed_model: &str) -> Result<()> {
        let blob = encode_embedding(embedding);
        self.conn.execute(
            "UPDATE memories SET embedding = ?1, embed_model = ?2, updated_at = ?3 WHERE id = ?4",
            params![blob, embed_model, unix_now(), id],
        )?;
        Ok(())
    }

    pub fn entries_needing_embedding(&self, target_model: &str) -> Result<Vec<(i64, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, content FROM memories
             WHERE embedding IS NULL OR embed_model IS NULL OR embed_model != ?1
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![target_model], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Hybrid FTS5 BM25 + cosine-similarity vector search.
    pub fn search(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        limit: usize,
    ) -> Result<Vec<MemoryHit>> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        let mut fts_scores: HashMap<i64, f32> = HashMap::new();
        if let Some(fts_q) = build_fts_query(query) {
            let mut stmt = self.conn.prepare(
                "SELECT m.id, bm25(memories_fts) AS rank
                 FROM memories_fts
                 JOIN memories m ON m.id = memories_fts.rowid
                 WHERE memories_fts MATCH ?1
                 ORDER BY rank ASC
                 LIMIT ?2",
            )?;
            let fetch_limit = (limit * 4).max(20) as i64;
            let rows = stmt.query_map(params![fts_q, fetch_limit], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))
            })?;
            for row in rows {
                let (id, rank) = row?;
                // SQLite bm25() returns negative numbers (more negative = stronger match).
                let norm = (1.0 / (1.0 + (-rank).max(0.0) * 0.25)) as f32;
                let strength = (1.0 - norm).max(0.15);
                fts_scores.insert(id, strength);
            }
        }

        let mut sem_scores: HashMap<i64, f32> = HashMap::new();
        let mut cached_meta: HashMap<i64, (String, String, i64)> = HashMap::new();

        if let Some(q_vec) = query_embedding {
            if !q_vec.is_empty() {
                let mut stmt = self.conn.prepare(
                    "SELECT id, content, tags, created_at, embedding
                     FROM memories
                     WHERE embedding IS NOT NULL",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Vec<u8>>(4)?,
                    ))
                })?;
                for row in rows {
                    let (id, content, tags, created_at, blob) = row?;
                    if let Some(vec) = decode_embedding(&blob) {
                        if vec.len() == q_vec.len() {
                            let sim = cosine_similarity(q_vec, &vec).clamp(0.0, 1.0);
                            if sim >= 0.25 || fts_scores.contains_key(&id) {
                                sem_scores.insert(id, sim);
                                cached_meta.insert(id, (content, tags, created_at));
                            }
                        }
                    }
                }
            }
        }

        let mut candidate_ids: Vec<i64> = fts_scores
            .keys()
            .chain(sem_scores.keys())
            .copied()
            .collect();
        candidate_ids.sort_unstable();
        candidate_ids.dedup();

        let mut hits = Vec::with_capacity(candidate_ids.len());
        for id in candidate_ids {
            let (content, tags, created_at) = if let Some(meta) = cached_meta.remove(&id) {
                meta
            } else {
                let row: Option<(String, String, i64)> = self
                    .conn
                    .query_row(
                        "SELECT content, tags, created_at FROM memories WHERE id = ?1",
                        params![id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                let Some(meta) = row else { continue };
                meta
            };

            let fts = fts_scores.get(&id).copied();
            let sem = sem_scores.get(&id).copied();
            let score = match (sem, fts) {
                (Some(s), Some(l)) => 0.70 * s + 0.30 * l,
                (Some(s), None) => s,
                (None, Some(l)) => l,
                (None, None) => 0.0,
            };
            hits.push(MemoryHit {
                id,
                content,
                tags,
                score,
                created_at,
            });
        }

        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.created_at.cmp(&a.created_at))
        });
        hits.truncate(limit);
        Ok(hits)
    }
}

pub fn select_embedding_model(cfg: &AppConfig) -> Option<String> {
    let installed = cfg.read_installed_models();
    if let Some((id, _, _)) = installed.iter().find(|(id, _, _)| id == "qwen3-embed") {
        return Some(id.clone());
    }
    installed
        .into_iter()
        .find(|(id, file, _)| {
            let low_id = id.to_lowercase();
            let low_file = file.to_lowercase();
            (low_id.contains("embed") || low_file.contains("embed"))
                && !low_id.contains("rerank")
                && !low_file.contains("rerank")
        })
        .map(|(id, _, _)| id)
}

pub async fn fetch_embedding(api: &ApiClient, model: &str, input: &str) -> Result<Vec<f32>> {
    let body = json!({
        "model": model,
        "input": input,
    });
    let resp = api
        .http
        .post(api.url("/v1/embeddings"))
        .headers(api.headers())
        .timeout(EMBED_TIMEOUT)
        .json(&body)
        .send()
        .await
        .context("requesting /v1/embeddings")?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        anyhow::bail!("embeddings endpoint returned {status}: {text}");
    }
    let val: serde_json::Value = resp.json().await.context("parsing embeddings JSON")?;
    let arr = val
        .get("data")
        .and_then(|d| d.get(0))
        .and_then(|item| item.get("embedding"))
        .and_then(|e| e.as_array())
        .context("missing data[0].embedding in /v1/embeddings response")?;
    let mut vec = Vec::with_capacity(arr.len());
    for v in arr {
        let f = v
            .as_f64()
            .context("non-numeric value in embedding vector")? as f32;
        vec.push(f);
    }
    Ok(vec)
}

pub async fn remember(
    api: &ApiClient,
    content: &str,
    tags: &str,
    source: &str,
) -> Result<SavedMemory> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        anyhow::bail!("memory content cannot be empty");
    }
    let embed_model = select_embedding_model(&api.cfg);
    let embedding = match embed_model.as_deref() {
        Some(m) => fetch_embedding(api, m, trimmed).await.ok(),
        None => None,
    };
    let used_model = if embedding.is_some() {
        embed_model
    } else {
        None
    };

    let llm_home = api.cfg.llm_home.clone();
    let content_owned = trimmed.to_string();
    let tags_owned = tags.trim().to_string();
    let source_owned = source.trim().to_string();
    let used_model_clone = used_model.clone();

    let id = tokio::task::spawn_blocking(move || -> Result<i64> {
        let store = MemoryStore::open(&llm_home)?;
        store.add(
            &content_owned,
            &tags_owned,
            &source_owned,
            embedding.as_deref(),
            used_model_clone.as_deref(),
        )
    })
    .await??;

    Ok(SavedMemory {
        id,
        embedded_with: used_model,
    })
}

pub async fn recall(api: &ApiClient, query: &str, limit: usize) -> Result<Vec<MemoryHit>> {
    let db_path = memory_db_path(&api.cfg.llm_home);
    if !db_path.exists() {
        return Ok(Vec::new());
    }
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let embed_model = select_embedding_model(&api.cfg);
    let query_vec = match embed_model.as_deref() {
        Some(m) => fetch_embedding(api, m, trimmed).await.ok(),
        None => None,
    };

    let llm_home = api.cfg.llm_home.clone();
    let query_owned = trimmed.to_string();
    tokio::task::spawn_blocking(move || -> Result<Vec<MemoryHit>> {
        let store = MemoryStore::open(&llm_home)?;
        if store.count()? == 0 {
            return Ok(Vec::new());
        }
        store.search(&query_owned, query_vec.as_deref(), limit)
    })
    .await?
}

pub fn parse_extracted_facts(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(|s| s.trim_start())
        .unwrap_or(trimmed);
    let stripped = stripped
        .strip_suffix("```")
        .map(|s| s.trim_end())
        .unwrap_or(stripped);

    let json_slice = if let (Some(start), Some(end)) = (stripped.find('['), stripped.rfind(']')) {
        if end > start {
            &stripped[start..=end]
        } else {
            stripped
        }
    } else {
        stripped
    };

    let Ok(arr) = serde_json::from_str::<Vec<String>>(json_slice) else {
        return Vec::new();
    };
    arr.into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| s.len() >= 6 && s.len() <= 300)
        .take(3)
        .collect()
}

pub async fn auto_extract_and_save(
    api: &ApiClient,
    model: &str,
    user_msg: &str,
    assistant_msg: &str,
) -> Result<Vec<SavedMemory>> {
    let u = user_msg.trim();
    let a = assistant_msg.trim();
    if u.len() < 12 || a.is_empty() || model.trim().is_empty() {
        return Ok(Vec::new());
    }
    let fast_model = if model.ends_with(":fast") {
        model.to_string()
    } else {
        format!("{model}:fast")
    };

    // Cap exchange length so extraction stays fast and within context.
    let u_clip: String = u.chars().take(1200).collect();
    let a_clip: String = a.chars().take(1200).collect();

    let body = json!({
        "model": fast_model,
        "temperature": 0.1,
        "max_tokens": 256,
        "stream": false,
        "messages": [
            {
                "role": "system",
                "content": "Extract 0 to 3 durable, standalone facts about the user's activities, projects, hardware, preferences, or environment from this chat exchange. Ignore greetings, generic trivia, or things the assistant invented. Return ONLY a JSON array of short third-person strings (e.g. [\"User is building...\"]), or [] if nothing is worth remembering."
            },
            {
                "role": "user",
                "content": format!("User: {u_clip}\nAssistant: {a_clip}")
            }
        ]
    });

    let resp = api
        .http
        .post(api.url("/v1/chat/completions"))
        .headers(api.headers())
        .timeout(EXTRACT_TIMEOUT)
        .json(&body)
        .send()
        .await
        .context("requesting memory extraction")?;
    if !resp.status().is_success() {
        return Ok(Vec::new());
    }
    let val: serde_json::Value = resp.json().await.unwrap_or_default();
    let content = val
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|s| s.as_str())
        .unwrap_or("");

    let facts = parse_extracted_facts(content);
    if facts.is_empty() {
        return Ok(Vec::new());
    }

    let embed_model = select_embedding_model(&api.cfg);
    let mut saved = Vec::new();
    for fact in facts {
        let embedding = match embed_model.as_deref() {
            Some(m) => fetch_embedding(api, m, &fact).await.ok(),
            None => None,
        };
        let used_model = if embedding.is_some() {
            embed_model.clone()
        } else {
            None
        };
        let llm_home = api.cfg.llm_home.clone();
        let fact_owned = fact.clone();
        let used_model_clone = used_model.clone();
        let inserted = tokio::task::spawn_blocking(move || -> Result<Option<i64>> {
            let store = MemoryStore::open(&llm_home)?;
            if store.has_similar(&fact_owned, embedding.as_deref())? {
                return Ok(None);
            }
            let id = store.add(
                &fact_owned,
                "auto,activity",
                "auto-chat",
                embedding.as_deref(),
                used_model_clone.as_deref(),
            )?;
            Ok(Some(id))
        })
        .await??;

        if let Some(id) = inserted {
            saved.push(SavedMemory {
                id,
                embedded_with: used_model,
            });
        }
    }
    Ok(saved)
}

pub async fn reindex_embeddings(api: &ApiClient) -> Result<(usize, String)> {
    let Some(model) = select_embedding_model(&api.cfg) else {
        anyhow::bail!("No embedding model installed. Run `llm add qwen3-embed` first.");
    };
    let llm_home = api.cfg.llm_home.clone();
    let model_clone = model.clone();
    let pending = tokio::task::spawn_blocking(move || -> Result<Vec<(i64, String)>> {
        let store = MemoryStore::open(&llm_home)?;
        store.entries_needing_embedding(&model_clone)
    })
    .await??;

    let mut updated = 0usize;
    for (id, content) in pending {
        let vec = fetch_embedding(api, &model, &content).await?;
        let llm_home = api.cfg.llm_home.clone();
        let model_clone = model.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let store = MemoryStore::open(&llm_home)?;
            store.set_embedding(id, &vec, &model_clone)
        })
        .await??;
        updated += 1;
    }
    Ok((updated, model))
}

pub fn format_recall_system_prompt(hits: &[MemoryHit]) -> Option<String> {
    if hits.is_empty() {
        return None;
    }
    let mut out = String::from(
        "Relevant memories from previous sessions (use only if helpful; do not invent details):\n",
    );
    for h in hits {
        if h.tags.is_empty() {
            out.push_str(&format!("- {}\n", h.content));
        } else {
            out.push_str(&format!("- [{}] {}\n", h.tags, h.content));
        }
    }
    Some(out)
}

pub fn format_timestamp(ts: i64) -> String {
    let dt: Option<DateTime<Local>> = Local.timestamp_opt(ts, 0).single();
    dt.map(|d| d.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| ts.to_string())
}

pub fn build_fts_query(raw: &str) -> Option<String> {
    let mut terms: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in raw.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '-' {
            cur.push(ch);
        } else if !cur.is_empty() {
            terms.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        terms.push(cur);
    }

    let filtered: Vec<String> = terms
        .into_iter()
        .filter(|t| t.chars().count() >= 2)
        .take(12)
        .map(|t| format!("\"{}\"", t.replace('"', "")))
        .collect();

    if filtered.is_empty() {
        None
    } else {
        Some(filtered.join(" OR "))
    }
}

pub fn encode_embedding(vec: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vec.len() * 4);
    for &v in vec {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    bytes
}

pub fn decode_embedding(bytes: &[u8]) -> Option<Vec<f32>> {
    if bytes.is_empty() || bytes.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        out.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Some(out)
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xf = x as f64;
        let yf = y as f64;
        dot += xf * yf;
        na += xf * xf;
        nb += yf * yf;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom <= 1e-12 {
        0.0
    } else {
        (dot / denom) as f32
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db() -> (PathBuf, MemoryStore) {
        let dir = std::env::temp_dir().join(format!("llm-mem-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("memory.db");
        let store = MemoryStore::open_path(&db).unwrap();
        (dir, store)
    }

    #[test]
    fn crud_and_fts_search() {
        let (dir, store) = temp_db();
        let id1 = store
            .add(
                "User's workstation has an RTX 4090 with 24GB VRAM.",
                "hardware,gpu",
                "manual",
                None,
                None,
            )
            .unwrap();
        let id2 = store
            .add(
                "Prefers concise Rust answers without boilerplate.",
                "prefs",
                "manual",
                None,
                None,
            )
            .unwrap();

        assert_eq!(store.count().unwrap(), 2);
        let all = store.list(10).unwrap();
        assert_eq!(all.len(), 2);

        let hits = store
            .search("What GPU VRAM does my workstation have?", None, 5)
            .unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].id, id1);

        assert!(store.delete(id2).unwrap());
        assert_eq!(store.count().unwrap(), 1);
        assert_eq!(store.clear().unwrap(), 1);
        assert_eq!(store.count().unwrap(), 0);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hybrid_vector_and_fts_ranking() {
        let (dir, store) = temp_db();
        let v_gpu = [1.0f32, 0.0, 0.0];
        let v_food = [0.0f32, 1.0, 0.0];

        let id_gpu = store
            .add(
                "Local CUDA graphics card setup",
                "hardware",
                "manual",
                Some(&v_gpu),
                Some("qwen3-embed"),
            )
            .unwrap();
        let _id_food = store
            .add(
                "Favorite ramen shop in Shibuya",
                "food",
                "manual",
                Some(&v_food),
                Some("qwen3-embed"),
            )
            .unwrap();

        // Query has no overlapping FTS keywords with "Local CUDA graphics card setup",
        // so semantic similarity must surface it.
        let hits = store
            .search("video memory", Some(&[0.98, 0.05, 0.0]), 5)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, id_gpu);
        assert!(hits[0].score > 0.9);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn embedding_blob_roundtrip_and_cosine() {
        let v = vec![0.25f32, -0.5, 1.5, 0.0];
        let bytes = encode_embedding(&v);
        let decoded = decode_embedding(&bytes).unwrap();
        assert_eq!(v, decoded);
        assert!((cosine_similarity(&v, &decoded) - 1.0).abs() < 1e-6);
        assert!(cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
    }

    #[test]
    fn parse_facts_and_dedup() {
        let fenced = "```json\n[\"User works on llama-cockpit in Rust\", \"ok\", \"User prefers SQLite over graph DBs\"]\n```";
        let facts = parse_extracted_facts(fenced);
        assert_eq!(facts.len(), 2);
        assert_eq!(facts[0], "User works on llama-cockpit in Rust");

        let (dir, store) = temp_db();
        let v = [1.0f32, 0.0, 0.0];
        store
            .add(
                "User works on llama-cockpit in Rust",
                "auto",
                "auto-chat",
                Some(&v),
                Some("qwen3-embed"),
            )
            .unwrap();
        assert!(
            store
                .has_similar("user works on llama-cockpit in rust", None)
                .unwrap()
        );
        assert!(
            store
                .has_similar("Different phrasing", Some(&[0.99, 0.05, 0.0]))
                .unwrap()
        );
        assert!(
            !store
                .has_similar("User likes green tea", Some(&[0.0, 1.0, 0.0]))
                .unwrap()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn format_recall_prompt_handles_empty_and_nonempty() {
        assert!(format_recall_system_prompt(&[]).is_none());
        let prompt = format_recall_system_prompt(&[MemoryHit {
            id: 1,
            content: "Lives in Tokyo".into(),
            tags: "profile".into(),
            score: 0.9,
            created_at: 0,
        }])
        .unwrap();
        assert!(prompt.contains("[profile] Lives in Tokyo"));
    }
}
