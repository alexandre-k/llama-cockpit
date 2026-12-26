//! `@doctor` Chat integration: routes health/medicine questions to installed
//! Ayurveda and Traditional Chinese Medicine (TCM) models on `llama-swap`.

use crate::api::{ApiClient, ModelInfo, RunStats, StreamEvent};
use crate::config::InstalledModelRow;
use serde_json::json;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorModelSelection {
    pub ayurveda: Vec<String>,
    pub chinese_medicine: Vec<String>,
}

impl DoctorModelSelection {
    pub fn is_empty(&self) -> bool {
        self.ayurveda.is_empty() && self.chinese_medicine.is_empty()
    }

    pub fn all_labels(&self) -> Vec<String> {
        let mut out = Vec::new();
        for id in &self.ayurveda {
            out.push(format!("Ayurveda: {id}"));
        }
        for id in &self.chinese_medicine {
            out.push(format!("Chinese Medicine: {id}"));
        }
        out
    }
}

fn find_doctor_token_span(raw: &str) -> Option<(usize, usize)> {
    let lower = raw.to_ascii_lowercase();
    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find("@doctor") {
        let start = search_from + rel;
        let end = start + "@doctor".len();
        let before_ok = start == 0
            || raw[..start]
                .chars()
                .next_back()
                .map(|c| c.is_whitespace())
                .unwrap_or(true);
        let after_ok = end == raw.len()
            || raw[end..]
                .chars()
                .next()
                .map(|c| c.is_whitespace())
                .unwrap_or(true);
        if before_ok && after_ok {
            return Some((start, end));
        }
        search_from = end;
    }
    None
}

/// Return `true` if `raw` contains the `@doctor` mention token.
pub fn has_doctor_mention(raw: &str) -> bool {
    find_doctor_token_span(raw).is_some()
}

/// If `raw` contains `@doctor <question>`, return `Some(question)`.
pub fn extract_doctor_query(raw: &str) -> Option<String> {
    let (start, end) = find_doctor_token_span(raw)?;
    let before = raw[..start].trim();
    let after = raw[end..].trim();
    let combined = match (before.is_empty(), after.is_empty()) {
        (true, true) => return None,
        (true, false) => after.to_string(),
        (false, true) => before.to_string(),
        (false, false) => format!("{before} {after}"),
    };
    Some(combined)
}

fn is_ayurveda_model(id: &str, file: &str) -> bool {
    let combined = format!("{} {}", id.to_ascii_lowercase(), file.to_ascii_lowercase());
    combined.contains("ayur")
}

fn is_chinese_medicine_model(id: &str, file: &str) -> bool {
    let combined = format!("{} {}", id.to_ascii_lowercase(), file.to_ascii_lowercase());
    const KW: &[&str] = &[
        "shizhen",
        "tcm",
        "zhongyi",
        "chinese-med",
        "chinese_med",
        "chinesemed",
        "kampo",
    ];
    KW.iter().any(|k| combined.contains(k))
}

/// Select installed Ayurveda and Chinese medicine models from `installed` (or fallback
/// `(id, file, has_vision)` rows from `AppConfig::read_installed_models`).
pub fn select_doctor_models(
    installed: &[InstalledModelRow],
    fallback_rows: &[(String, String, bool)],
) -> DoctorModelSelection {
    let mut ayurveda = Vec::new();
    let mut chinese_medicine = Vec::new();

    let mut push_if_match = |id: &str, file: &str| {
        if is_ayurveda_model(id, file) && !ayurveda.iter().any(|x| x == id) {
            ayurveda.push(id.to_string());
        }
        if is_chinese_medicine_model(id, file) && !chinese_medicine.iter().any(|x| x == id) {
            chinese_medicine.push(id.to_string());
        }
    };

    if !installed.is_empty() {
        for m in installed {
            push_if_match(&m.id, &m.file);
        }
    } else {
        for (id, file, _) in fallback_rows {
            push_if_match(id, file);
        }
    }

    DoctorModelSelection {
        ayurveda,
        chinese_medicine,
    }
}

/// Run `@doctor` sequentially across all installed Ayurveda and Chinese medicine models,
/// streaming UTF-8 output and combining their responses.
pub async fn run_doctor_chat(
    api: &ApiClient,
    question: &str,
    selection: &DoctorModelSelection,
    fast: bool,
    mut on_event: impl FnMut(StreamEvent) + Send,
) -> Result<(String, String, RunStats), String> {
    if selection.is_empty() {
        return Err(
            "No Ayurveda or Chinese medicine models are installed. Install `shizhen-7b` (Chinese medicine) or `ayurparam` (Ayurveda) in the Models tab."
                .to_string(),
        );
    }

    let mut specialists: Vec<(&'static str, String, &'static str)> = Vec::new();
    for id in &selection.ayurveda {
        specialists.push((
            "Ayurveda",
            id.clone(),
            "You are an Ayurveda medicine specialist. Answer the user's question clearly, accurately, and practically. Always reply in UTF-8 and in the same language as the user's question (e.g. Japanese if asked in Japanese).",
        ));
    }
    for id in &selection.chinese_medicine {
        specialists.push((
            "Chinese Medicine (TCM)",
            id.clone(),
            "You are a Traditional Chinese Medicine (TCM) specialist. Answer the user's question clearly, accurately, and practically. Always reply in UTF-8 and in the same language as the user's question (e.g. Japanese if asked in Japanese).",
        ));
    }

    let mut full_answer = String::new();
    let mut full_reasoning = String::new();
    let mut total_t = 0.0f64;
    let mut total_load = 0.0f64;
    let mut total_gen = 0u64;
    let mut total_prompt = 0u64;
    let mut total_cache = 0u64;
    let mut total_think = 0u64;
    let mut last_pps = 0.0f64;
    let mut last_info = ModelInfo::default();
    let mut succeeded = 0usize;
    let mut used_models = Vec::new();

    for (idx, (label, base_id, sys_prompt)) in specialists.iter().enumerate() {
        if idx > 0 {
            let sep = "\n\n";
            full_answer.push_str(sep);
            on_event(StreamEvent::ContentDelta(sep.to_string()));
        }

        let header = format!("### {label} ({base_id})\n");
        full_answer.push_str(&header);
        on_event(StreamEvent::ContentDelta(header));
        on_event(StreamEvent::Status(format!(
            "Consulting {label} ({base_id})..."
        )));

        let model_id = if fast && !base_id.ends_with(":fast") {
            format!("{base_id}:fast")
        } else {
            base_id.clone()
        };

        let body = json!({
            "model": model_id,
            "messages": [
                {"role": "system", "content": sys_prompt},
                {"role": "user", "content": question}
            ]
        });

        match api
            .stream_chat_with_events(body, |ev| match ev {
                StreamEvent::ContentDelta(d) => on_event(StreamEvent::ContentDelta(d)),
                StreamEvent::ReasoningDelta(d) => on_event(StreamEvent::ReasoningDelta(d)),
                StreamEvent::Status(s) => on_event(StreamEvent::Status(s)),
                StreamEvent::PromptProgress {
                    processed,
                    total,
                    cache,
                    rate_tps,
                } => on_event(StreamEvent::PromptProgress {
                    processed,
                    total,
                    cache,
                    rate_tps,
                }),
                StreamEvent::Timings {
                    predicted_n,
                    predicted_per_second,
                    cache_n,
                    prompt_n,
                    n_ctx,
                } => on_event(StreamEvent::Timings {
                    predicted_n,
                    predicted_per_second,
                    cache_n,
                    prompt_n,
                    n_ctx,
                }),
            })
            .await
        {
            Ok((ans, reasoning, st)) => {
                succeeded += 1;
                used_models.push(base_id.clone());
                full_answer.push_str(ans.trim());
                if !reasoning.is_empty() {
                    if !full_reasoning.is_empty() {
                        full_reasoning.push_str("\n\n");
                    }
                    full_reasoning.push_str(&format!("[{label}: {base_id}]\n{reasoning}"));
                }
                total_t += st.t_total;
                total_load += st.t_load;
                total_gen += st.timings.get("predicted_n").and_then(|v| v.as_u64()).unwrap_or(0);
                total_prompt += st.timings.get("prompt_n").and_then(|v| v.as_u64()).unwrap_or(0);
                total_cache += st.timings.get("cache_n").and_then(|v| v.as_u64()).unwrap_or(0);
                total_think += st.think_tokens;
                if let Some(pps) = st.timings.get("predicted_per_second").and_then(|v| v.as_f64()) {
                    if pps > 0.0 {
                        last_pps = pps;
                    }
                }
                last_info = st.info;
            }
            Err(e) => {
                let err_txt = format!("(Error from {base_id}: {e})");
                full_answer.push_str(&err_txt);
                on_event(StreamEvent::ContentDelta(err_txt));
            }
        }
    }

    if succeeded == 0 {
        return Err(format!("@doctor failed on all models:\n{full_answer}"));
    }

    let mut missing_notes = Vec::new();
    if selection.ayurveda.is_empty() {
        missing_notes.push("Ayurveda (install `ayurparam` in Models tab)");
    }
    if selection.chinese_medicine.is_empty() {
        missing_notes.push("Chinese medicine (install `shizhen-7b` in Models tab)");
    }
    if !missing_notes.is_empty() {
        let note = format!(
            "\n\n*Note: No installed model found for {}.*",
            missing_notes.join(" or ")
        );
        full_answer.push_str(&note);
        on_event(StreamEvent::ContentDelta(note));
    }

    let model_label = format!("doctor ({})", used_models.join(" + "));
    let stats = RunStats {
        model: model_label,
        t_total: total_t,
        t_load: total_load,
        timings: json!({
            "predicted_n": total_gen,
            "prompt_n": total_prompt,
            "cache_n": total_cache,
            "predicted_per_second": last_pps,
        }),
        info: last_info,
        think_tokens: total_think,
    };

    Ok((full_answer, full_reasoning, stats))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, file: &str) -> InstalledModelRow {
        InstalledModelRow {
            id: id.to_string(),
            file: file.to_string(),
            size_bytes: 0,
            has_vision: false,
            is_default: false,
            ctx_size: 16384,
            is_custom_ctx: false,
            catalog_mmproj: None,
        }
    }

    #[test]
    fn test_extract_doctor_query() {
        assert_eq!(
            extract_doctor_query("@doctor 頭痛に効く漢方とアーユルヴェーダは？"),
            Some("頭痛に効く漢方とアーユルヴェーダは？".to_string())
        );
        assert_eq!(
            extract_doctor_query("  @Doctor   ginger tea for digestion "),
            Some("ginger tea for digestion".to_string())
        );
        assert_eq!(extract_doctor_query("@doctor   "), None);
        assert!(has_doctor_mention("@doctor"));
        assert!(!has_doctor_mention("email@doctor.com"));
        assert_eq!(extract_doctor_query("hello world"), None);
    }

    #[test]
    fn test_select_doctor_models() {
        let installed = vec![
            row("qwen3.5-2b-q4_k_m", "Qwen3.5-2B-Q4_K_M.gguf"),
            row(
                "shizhengpt-7b-llm.i1-q4_k_m",
                "ShizhenGPT-7B-LLM.i1-Q4_K_M.gguf",
            ),
            row("ayurparam-q4_k_m", "AyurParam-Q4_K_M.gguf"),
        ];
        let sel = select_doctor_models(&installed, &[]);
        assert_eq!(sel.ayurveda, vec!["ayurparam-q4_k_m"]);
        assert_eq!(sel.chinese_medicine, vec!["shizhengpt-7b-llm.i1-q4_k_m"]);
    }

    #[test]
    fn test_select_doctor_models_fallback() {
        let fallback = vec![(
            "shizhengpt-7b-llm.i1-q4_k_m".to_string(),
            "ShizhenGPT-7B-LLM.i1-Q4_K_M.gguf".to_string(),
            false,
        )];
        let sel = select_doctor_models(&[], &fallback);
        assert!(sel.ayurveda.is_empty());
        assert_eq!(sel.chinese_medicine, vec!["shizhengpt-7b-llm.i1-q4_k_m"]);
    }
}
