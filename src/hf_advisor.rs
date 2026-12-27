//! Local LLM-assisted Hugging Face GGUF search and model/quantization advisor.
//!
//! Uses the user's local LLM running on `llama-swap` (via `ApiClient`) to:
//! 1. Translate natural-language model requests into effective Hugging Face GGUF search terms.
//! 2. Evaluate and rank matching Hugging Face repositories for the user's hardware and goal.
//! 3. Recommend the best GGUF quantization file inside a repository given available RAM/VRAM.

use crate::api::{ApiClient, StreamEvent};
use crate::install::{self, HfRepo, HfRepoFiles};
use serde_json::{Value, json};
use std::collections::HashSet;

/// Snapshot of local hardware and installed models passed to the LLM advisor.
#[derive(Debug, Clone)]
pub struct HardwareContext {
    pub avail_ram_gb: u64,
    pub gpu_summary: Option<String>,
    pub installed_ids: Vec<String>,
}

impl HardwareContext {
    pub fn format_for_prompt(&self) -> String {
        let mut parts = Vec::new();
        if self.avail_ram_gb > 0 {
            parts.push(format!("Free RAM: ~{} GB", self.avail_ram_gb));
        }
        if let Some(ref gpu) = self.gpu_summary {
            parts.push(format!("GPU: {gpu}"));
        }
        if !self.installed_ids.is_empty() {
            let list: Vec<&str> = self
                .installed_ids
                .iter()
                .take(12)
                .map(|s| s.as_str())
                .collect();
            parts.push(format!("Already installed: {}", list.join(", ")));
        }
        if parts.is_empty() {
            "Hardware info unavailable".to_string()
        } else {
            parts.join(" | ")
        }
    }
}

/// Result of an AI-assisted Hugging Face GGUF search.
#[derive(Debug, Clone)]
pub struct HfAiSearchResult {
    pub repos: Vec<HfRepo>,
    pub used_ai: bool,
    pub queries: Vec<String>,
    pub note: Option<String>,
}

/// Events emitted by the HF AI advisor tasks.
#[derive(Debug)]
pub enum HfAdvisorEvent {
    Status(String),
    Delta(String),
    Done {
        picked_repo: Option<String>,
        picked_file: Option<String>,
    },
    Error(String),
}

/// Parse a JSON array of 1..=3 short search strings from an LLM response.
/// Tolerates markdown code fences or surrounding prose.
pub fn parse_search_queries(raw: &str, fallback_query: &str) -> Vec<String> {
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
        for item in arr {
            if let Some(s) = item.as_str() {
                let s = s.trim();
                if !s.is_empty()
                    && s.len() <= 80
                    && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(s))
                {
                    out.push(s.to_string());
                    if out.len() >= 3 {
                        break;
                    }
                }
            }
        }
    }

    if out.is_empty() {
        let fb = fallback_query.trim();
        if !fb.is_empty() {
            out.push(fb.to_string());
        }
    }
    out
}

/// Extract `PICK: <repo_id>` or `PICK_FILE: <filename>` from the advisor's response.
pub fn parse_pick_line(text: &str, prefix: &str) -> Option<String> {
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix(prefix) {
            let val = rest.trim().trim_matches('`').trim_matches('"').trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// Strip leading `PICK:` / `PICK_FILE:` metadata lines from display text once parsed,
/// or keep the rest of the explanation clean.
pub fn clean_recommendation_text(text: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    let mut skipped_leading = false;
    for line in text.lines() {
        let t = line.trim();
        if !skipped_leading && (t.starts_with("PICK:") || t.starts_with("PICK_FILE:")) {
            skipped_leading = true;
            continue;
        }
        if skipped_leading && lines.is_empty() && t.is_empty() {
            continue;
        }
        lines.push(line);
    }
    lines.join("\n")
}

/// Interleave per-query Hugging Face results (preserving each query's top download matches)
/// so high-download generic queries never drown out the user's exact keyword results.
pub fn merge_hf_search_results(per_query: Vec<Vec<HfRepo>>, limit: usize) -> Vec<HfRepo> {
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    let max_len = per_query.iter().map(|v| v.len()).max().unwrap_or(0);
    for idx in 0..max_len {
        for list in &per_query {
            if let Some(r) = list.get(idx) {
                if seen.insert(r.id.clone()) {
                    merged.push(r.clone());
                    if merged.len() >= limit {
                        return merged;
                    }
                }
            }
        }
    }
    merged
}

/// Ask the local LLM on llama-swap to turn a user query into 1-3 Hugging Face GGUF search terms,
/// then search Hugging Face and merge/deduplicate results while preserving keyword matches.
///
/// If llama-swap is unreachable or errors, falls back to a direct HF search with `user_query`.
pub async fn ai_search_hf_gguf(
    api: &ApiClient,
    model: &str,
    user_query: &str,
    hw: &HardwareContext,
) -> anyhow::Result<HfAiSearchResult> {
    let q_trimmed = user_query.trim();
    if q_trimmed.is_empty() {
        return Ok(HfAiSearchResult {
            repos: Vec::new(),
            used_ai: false,
            queries: Vec::new(),
            note: None,
        });
    }

    let prompt = format!(
        "You help a user search Hugging Face for GGUF models.\n\
         User request: \"{q_trimmed}\"\n\
         User hardware: {}\n\n\
         Return ONLY a JSON array of 1 to 3 concise Hugging Face search strings.\n\
         Rules:\n\
         - Keep the user's domain/topic keywords (e.g. \"chinese medicine\", \"TCM\", \"medical\") and add relevant domain model names or synonyms.\n\
         - Do NOT include \"GGUF\" or quantization suffixes like Q4_K_M.\n\
         - No prose, only the JSON array.",
        hw.format_for_prompt()
    );

    let body = json!({
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
        "temperature": 0.2,
        "max_tokens": 120,
    });

    let mut used_ai = false;
    let mut note = None;
    let mut queries = match api.stream_chat_with_events(body, |_| {}).await {
        Ok((answer, _reasoning, _stats)) => {
            used_ai = true;
            parse_search_queries(&answer, q_trimmed)
        }
        Err(e) => {
            note = Some(format!(
                "Local LLM offline ({e}); showing direct Hugging Face results."
            ));
            vec![q_trimmed.to_string()]
        }
    };

    // Always include the user's exact keywords first so domain/topic searches (e.g. "chinese medicine")
    // are never dropped by the LLM's query rewrite.
    if used_ai && !queries.iter().any(|x| x.eq_ignore_ascii_case(q_trimmed)) {
        queries.insert(0, q_trimmed.to_string());
        queries.truncate(3);
    }

    let futs = queries.iter().map(|q| install::search_hf_gguf(q));
    let results = futures_util::future::join_all(futs).await;
    let mut first_err = None;
    let mut per_query = Vec::with_capacity(results.len());
    for res in results {
        match res {
            Ok(repos) => per_query.push(repos),
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }

    let merged = merge_hf_search_results(per_query, 25);
    if merged.is_empty() {
        if let Some(err) = first_err {
            return Err(err);
        }
    }

    Ok(HfAiSearchResult {
        repos: merged,
        used_ai,
        queries,
        note,
    })
}

/// Stream a recommendation from the local LLM for which Hugging Face repository to pick.
pub async fn stream_recommend_repos<F>(
    api: &ApiClient,
    model: &str,
    user_query: &str,
    searched_queries: &[String],
    repos: &[HfRepo],
    hw: &HardwareContext,
    mut on_event: F,
) where
    F: FnMut(HfAdvisorEvent) + Send,
{
    if repos.is_empty() {
        on_event(HfAdvisorEvent::Done {
            picked_repo: None,
            picked_file: None,
        });
        return;
    }

    let mut list_lines = String::new();
    for (i, r) in repos.iter().take(15).enumerate() {
        let vis = if r.has_vision_tag { " [vision]" } else { "" };
        list_lines.push_str(&format!(
            "{}. {} ({} downloads){}\n",
            i + 1,
            r.id,
            r.downloads,
            vis
        ));
    }

    let query_disp = if user_query.trim().is_empty() {
        "(general recommendation)".to_string()
    } else {
        user_query.trim().to_string()
    };
    let searched_disp = if searched_queries.is_empty() {
        query_disp.clone()
    } else {
        searched_queries.join(", ")
    };

    let prompt = format!(
        "You are a local LLM advisor helping the user choose the best Hugging Face GGUF repository.\n\
         User goal / keywords: \"{query_disp}\"\n\
         Hugging Face search terms used: {searched_disp}\n\
         Hardware: {}\n\n\
         Candidate repositories:\n{list_lines}\n\
         Instructions:\n\
         - Line 1 MUST be exactly: PICK: <exact_repo_id_from_list>\n\
         - ONLY cite repository IDs and download counts from the candidate list above; never invent models or numbers.\n\
         - Then give a concise 3-5 bullet explanation:\n\
           1. Why the top pick was chosen for \"{query_disp}\" (domain/topic relevance, quantizer reputation like unsloth/bartowski/Qwen/ggml-org, and fit for RAM/VRAM).\n\
           2. 1-2 runner-ups from the list and why they are relevant.\n\
           3. If none of the candidates are specialized for \"{query_disp}\", state that clearly and explain why the top pick is the best fallback.",
        hw.format_for_prompt()
    );

    let body = json!({
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
        "temperature": 0.1,
        "max_tokens": 350,
    });

    let res = api
        .stream_chat_with_events(body, |ev| match ev {
            StreamEvent::Status(s) => on_event(HfAdvisorEvent::Status(s)),
            StreamEvent::PromptProgress {
                processed, total, ..
            } => on_event(HfAdvisorEvent::Status(format!(
                "reading prompt {processed}/{total}..."
            ))),
            StreamEvent::ContentDelta(d) => on_event(HfAdvisorEvent::Delta(d)),
            _ => {}
        })
        .await;

    match res {
        Ok((answer, _reasoning, _stats)) => {
            let picked = parse_pick_line(&answer, "PICK:").and_then(|p| {
                repos
                    .iter()
                    .find(|r| r.id.eq_ignore_ascii_case(&p))
                    .map(|r| r.id.clone())
            });
            on_event(HfAdvisorEvent::Done {
                picked_repo: picked,
                picked_file: None,
            });
        }
        Err(e) => on_event(HfAdvisorEvent::Error(e.to_string())),
    }
}

/// Stream a recommendation from the local LLM for which GGUF quantization file to download.
pub async fn stream_recommend_file<F>(
    api: &ApiClient,
    model: &str,
    user_query: &str,
    files: &HfRepoFiles,
    hw: &HardwareContext,
    mut on_event: F,
) where
    F: FnMut(HfAdvisorEvent) + Send,
{
    if files.ggufs.is_empty() {
        on_event(HfAdvisorEvent::Done {
            picked_repo: None,
            picked_file: None,
        });
        return;
    }

    let mut file_lines = String::new();
    for (i, f) in files.ggufs.iter().take(25).enumerate() {
        let base = f.path.rsplit('/').next().unwrap_or(&f.path);
        let gib = f.size_bytes as f64 / 1_073_741_824.0;
        file_lines.push_str(&format!("{}. {} ({:.2} GiB)\n", i + 1, base, gib));
    }
    let mmproj_note = match &files.best_mmproj {
        Some(m) => {
            let base = m.path.rsplit('/').next().unwrap_or(&m.path);
            let gib = m.size_bytes as f64 / 1_073_741_824.0;
            format!("Auto-vision projector available: {base} ({gib:.2} GiB)")
        }
        None => "No vision projector (text-only)".to_string(),
    };

    let query_disp = if user_query.trim().is_empty() {
        "(general use)".to_string()
    } else {
        user_query.trim().to_string()
    };

    let prompt = format!(
        "You are a local LLM advisor helping the user pick the best GGUF file in repo `{}`.\n\
         User goal: \"{query_disp}\"\n\
         Hardware: {}\n\
         {mmproj_note}\n\n\
         GGUF files:\n{file_lines}\n\
         Instructions:\n\
         - Line 1 MUST be exactly: PICK_FILE: <exact_filename_from_list>\n\
         - ONLY cite filenames and sizes from the GGUF files list above; never invent filenames or numbers.\n\
         - Then explain briefly (3-4 short bullets) why this quantization is the best balance of quality, speed, and RAM/VRAM fit, and mention one smaller or larger alternative if relevant.",
        files.repo_id,
        hw.format_for_prompt()
    );

    let body = json!({
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
        "temperature": 0.1,
        "max_tokens": 320,
    });

    let res = api
        .stream_chat_with_events(body, |ev| match ev {
            StreamEvent::Status(s) => on_event(HfAdvisorEvent::Status(s)),
            StreamEvent::PromptProgress {
                processed, total, ..
            } => on_event(HfAdvisorEvent::Status(format!(
                "reading prompt {processed}/{total}..."
            ))),
            StreamEvent::ContentDelta(d) => on_event(HfAdvisorEvent::Delta(d)),
            _ => {}
        })
        .await;

    match res {
        Ok((answer, _reasoning, _stats)) => {
            let picked = parse_pick_line(&answer, "PICK_FILE:").and_then(|p| {
                files
                    .ggufs
                    .iter()
                    .find(|f| {
                        let base = f.path.rsplit('/').next().unwrap_or(&f.path);
                        base.eq_ignore_ascii_case(&p) || f.path.eq_ignore_ascii_case(&p)
                    })
                    .map(|f| f.path.clone())
            });
            on_event(HfAdvisorEvent::Done {
                picked_repo: None,
                picked_file: picked,
            });
        }
        Err(e) => on_event(HfAdvisorEvent::Error(e.to_string())),
    }
}

/// Stream a comparison of selected models/files from the user's default LLM on `llama-swap`.
pub async fn stream_compare_models<F>(
    api: &ApiClient,
    model: &str,
    user_query: &str,
    candidates: &[String],
    hw: &HardwareContext,
    mut on_event: F,
) where
    F: FnMut(HfAdvisorEvent) + Send,
{
    if candidates.is_empty() {
        on_event(HfAdvisorEvent::Done {
            picked_repo: None,
            picked_file: None,
        });
        return;
    }

    let mut list = String::new();
    for (i, c) in candidates.iter().enumerate() {
        list.push_str(&format!("{}. {}\n", i + 1, c));
    }

    let goal = if user_query.trim().is_empty() {
        "(general local use)".to_string()
    } else {
        user_query.trim().to_string()
    };

    let prompt = format!(
        "You are a local LLM advisor comparing candidate models for the user.\n\
         User goal: \"{goal}\"\n\
         Hardware: {}\n\n\
         Models to compare:\n{list}\n\
         Instructions:\n\
         - Compare the candidates concisely on: (1) storage required (GiB) & RAM/VRAM fit, (2) expected quality & speed, (3) strengths/use-cases.\n\
         - ONLY cite model names and GiB sizes from the list above; never invent numbers.\n\
         - End with a clear 1-sentence recommendation for which one to pick and why.",
        hw.format_for_prompt()
    );

    let body = json!({
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
        "temperature": 0.2,
        "max_tokens": 450,
    });

    let res = api
        .stream_chat_with_events(body, |ev| match ev {
            StreamEvent::Status(s) => on_event(HfAdvisorEvent::Status(s)),
            StreamEvent::PromptProgress {
                processed, total, ..
            } => on_event(HfAdvisorEvent::Status(format!(
                "reading prompt {processed}/{total}..."
            ))),
            StreamEvent::ContentDelta(d) => on_event(HfAdvisorEvent::Delta(d)),
            _ => {}
        })
        .await;

    match res {
        Ok(_) => on_event(HfAdvisorEvent::Done {
            picked_repo: None,
            picked_file: None,
        }),
        Err(e) => on_event(HfAdvisorEvent::Error(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_search_queries_json_and_fences() {
        let raw =
            "```json\n[\"Qwen2.5-Coder-7B\", \"Qwen3-8B\", \"DeepSeek-R1-Distill-Qwen-7B\"]\n```";
        let q = parse_search_queries(raw, "best 7b coding model");
        assert_eq!(
            q,
            vec![
                "Qwen2.5-Coder-7B",
                "Qwen3-8B",
                "DeepSeek-R1-Distill-Qwen-7B"
            ]
        );
    }

    #[test]
    fn test_parse_search_queries_fallback_on_garbage() {
        let q = parse_search_queries("Sorry, I cannot help.", "qwen3.5");
        assert_eq!(q, vec!["qwen3.5"]);
    }

    #[test]
    fn test_parse_pick_line_and_clean_text() {
        let raw = "PICK: unsloth/Qwen3.5-9B-GGUF\n\n- Best overall quantizer\n- Fits in 16 GB RAM";
        assert_eq!(
            parse_pick_line(raw, "PICK:"),
            Some("unsloth/Qwen3.5-9B-GGUF".to_string())
        );
        let cleaned = clean_recommendation_text(raw);
        assert_eq!(cleaned, "- Best overall quantizer\n- Fits in 16 GB RAM");
    }

    #[test]
    fn test_merge_hf_search_results_preserves_keyword_matches() {
        let exact_kw = vec![HfRepo {
            id: "tcm/chinese-medicine-7b-gguf".into(),
            downloads: 420,
            has_vision_tag: false,
        }];
        let generic = (0..25)
            .map(|i| HfRepo {
                id: format!("org/Qwen2.5-7B-Instruct-GGUF-{i}"),
                downloads: 100_000 - i as u64,
                has_vision_tag: false,
            })
            .collect();
        let merged = merge_hf_search_results(vec![exact_kw, generic], 25);
        assert_eq!(merged[0].id, "tcm/chinese-medicine-7b-gguf");
        assert_eq!(merged.len(), 25);
    }
}
