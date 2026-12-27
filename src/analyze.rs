use crate::api::{ApiClient, RunStats, StreamEvent, format_summary};
use anyhow::{Result, bail};
use chrono::Local;
use reqwest::header::USER_AGENT;
use serde_json::json;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub enum AnalyzeEvent {
    Notice(String),
    Stream(StreamEvent),
    Done {
        stats: RunStats,
        saved_path: PathBuf,
    },
}

pub async fn run_analyze_streaming(
    api: &ApiClient,
    source: &str,
    lang_arg: &str,
    fast: bool,
    model_opt: Option<&str>,
    tx: tokio::sync::mpsc::UnboundedSender<AnalyzeEvent>,
) -> Result<()> {
    let lang = match lang_arg {
        "ja" => "Japanese",
        "en" => "English",
        "fr" => "French",
        "de" => "German",
        "es" => "Spanish",
        "zh" => "Chinese",
        "ko" => "Korean",
        other => other,
    };
    let _ = tx.send(AnalyzeEvent::Notice(format!("Loading source: {source}")));
    let mut text = load_source(api, source).await?.trim().to_string();
    if text.chars().count() < 200 {
        bail!(
            "Got almost no article text. If it is a link, the site may block scripts: copy the article into a .txt file."
        );
    }
    let sample: Vec<char> = text.chars().take(5000).collect();
    let cjk = sample
        .iter()
        .filter(|&&ch| {
            ('\u{3040}'..='\u{9fff}').contains(&ch) || ('\u{ac00}'..='\u{d7af}').contains(&ch)
        })
        .count();
    let limit = if !sample.is_empty() && (cjk as f64) > (sample.len() as f64) * 0.3 {
        8000
    } else {
        30000
    };
    let total_chars = text.chars().count();
    if total_chars > limit {
        let _ = tx.send(AnalyzeEvent::Notice(format!(
            "article is long: using the first {limit} of {total_chars} characters"
        )));
        text = text.chars().take(limit).collect();
    }
    let base_model = model_opt
        .map(|s| s.to_string())
        .unwrap_or_else(|| api.cfg.default_model());
    let model = format!("{base_model}{}", if fast { ":fast" } else { "" });
    let prompt = PROMPT_TMPL.replace("{lang}", lang).replace("{text}", &text);
    let body = json!({
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
    });
    let tx_ev = tx.clone();
    let (answer, _reasoning, stats) = api
        .stream_chat_with_events(body, move |ev| {
            let _ = tx_ev.send(AnalyzeEvent::Stream(ev));
        })
        .await
        .map_err(|e| anyhow::anyhow!(e))?;

    let out_dir = api.cfg.llm_home.join("analyses");
    fs::create_dir_all(&out_dir)?;
    let out_path = out_dir.join(format!(
        "analysis_{}.md",
        Local::now().format("%Y%m%d_%H%M%S")
    ));
    let src_disp = if source.starts_with("http") {
        source.to_string()
    } else {
        fs::canonicalize(source)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| source.to_string())
    };
    let pps = stats
        .timings
        .get("predicted_per_second")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let content = format!(
        "# Analysis\n\nSource: {src_disp}\nModel: {model}\nSpeed: {pps:.1} tok/s, {:.0}s\n\n{answer}\n",
        stats.t_total
    );
    fs::write(&out_path, content)?;
    let _ = tx.send(AnalyzeEvent::Done {
        stats,
        saved_path: out_path,
    });
    Ok(())
}

const PROMPT_TMPL: &str = "You are a careful news analyst. Analyse ONLY the article below. Do not add facts from memory:\n\
if something needs outside knowledge, say it should be checked instead of guessing.\n\n\
Write the analysis in {lang}, with these sections:\n\
1. Summary - 3 to 5 sentences.\n\
2. Key claims - each claim, who makes it, and what evidence the article gives (data, documents, named or anonymous sources, none).\n\
3. Fact vs opinion - which statements are reported facts, which are interpretation or opinion.\n\
4. Framing - tone, loaded words, what is emphasised, whose voices are included or missing.\n\
5. Missing context - questions a reader should ask, and what to verify elsewhere.\n\
6. Reliability - a short overall judgement (well sourced / partly sourced / weakly sourced) and why.\n\n\
ARTICLE:\n\"\"\"\n{text}\n\"\"\"";

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let bytes = s.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(semi_rel) = s[i..].find(';').filter(|&p| p <= 12) {
                let ent = &s[i + 1..i + semi_rel];
                let replaced = match ent {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" | "#39" => Some('\''),
                    "nbsp" => Some(' '),
                    _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                        u32::from_str_radix(&ent[2..], 16)
                            .ok()
                            .and_then(char::from_u32)
                    }
                    _ if ent.starts_with('#') => {
                        ent[1..].parse::<u32>().ok().and_then(char::from_u32)
                    }
                    _ => None,
                };
                if let Some(ch) = replaced {
                    out.push(ch);
                    i += semi_rel + 1;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn html_to_text(raw: &str) -> String {
    const SKIP: &[&str] = &[
        "script", "style", "nav", "header", "footer", "aside", "form", "noscript", "svg",
    ];
    const BREAKS: &[&str] = &["p", "br", "h1", "h2", "h3", "li", "div"];
    let mut out = String::new();
    let mut skip_depth = 0usize;
    let mut i = 0;
    while i < raw.len() {
        let rest = &raw[i..];
        if rest.starts_with("<!--") {
            i += rest.find("-->").map(|p| p + 3).unwrap_or(rest.len());
            continue;
        }
        if rest.starts_with('<') {
            if let Some(end) = rest.find('>') {
                let inner = rest[1..end].trim();
                let is_close = inner.starts_with('/');
                let name: String = inner
                    .trim_start_matches('/')
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .collect::<String>()
                    .to_lowercase();
                if SKIP.contains(&name.as_str()) {
                    if is_close {
                        skip_depth = skip_depth.saturating_sub(1);
                    } else if !inner.ends_with('/') {
                        skip_depth += 1;
                    }
                }
                if !is_close && BREAKS.contains(&name.as_str()) && skip_depth == 0 {
                    out.push('\n');
                }
                i += end + 1;
                continue;
            }
        }
        let next_lt = rest.find('<').unwrap_or(rest.len());
        if next_lt == 0 {
            if skip_depth == 0 {
                out.push('<');
            }
            i += 1;
            continue;
        }
        if skip_depth == 0 {
            out.push_str(&decode_entities(&rest[..next_lt]));
        }
        i += next_lt;
    }
    out.lines()
        .map(|l| l.trim())
        .filter(|l| l.chars().count() > 40)
        .collect::<Vec<_>>()
        .join("\n")
}

async fn load_source(api: &ApiClient, src: &str) -> Result<String> {
    if src.starts_with("http://") || src.starts_with("https://") {
        let raw = api
            .http
            .get(src)
            .header(USER_AGENT, "Mozilla/5.0")
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .await?
            .text()
            .await?;
        Ok(html_to_text(&raw))
    } else {
        Ok(fs::read_to_string(src)?)
    }
}

pub async fn cmd_analyze(
    api: &ApiClient,
    source: &str,
    lang_arg: &str,
    fast: bool,
    model_opt: Option<&str>,
    show_thinking: bool,
) -> Result<()> {
    let lang = match lang_arg {
        "ja" => "Japanese",
        "en" => "English",
        "fr" => "French",
        "de" => "German",
        "es" => "Spanish",
        "zh" => "Chinese",
        "ko" => "Korean",
        other => other,
    };
    let mut text = load_source(api, source).await?.trim().to_string();
    if text.chars().count() < 200 {
        bail!(
            "Got almost no article text. If it is a link, the site may block scripts: copy the article into a .txt file."
        );
    }
    let sample: Vec<char> = text.chars().take(5000).collect();
    let cjk = sample
        .iter()
        .filter(|&&ch| {
            ('\u{3040}'..='\u{9fff}').contains(&ch) || ('\u{ac00}'..='\u{d7af}').contains(&ch)
        })
        .count();
    let limit = if !sample.is_empty() && (cjk as f64) > (sample.len() as f64) * 0.3 {
        8000
    } else {
        30000
    };
    let total_chars = text.chars().count();
    if total_chars > limit {
        eprintln!("(article is long: using the first {limit} of {total_chars} characters)");
        text = text.chars().take(limit).collect();
    }
    let base_model = model_opt
        .map(|s| s.to_string())
        .unwrap_or_else(|| api.cfg.default_model());
    let model = format!("{base_model}{}", if fast { ":fast" } else { "" });
    let prompt = PROMPT_TMPL.replace("{lang}", lang).replace("{text}", &text);
    let body = json!({
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
    });
    let (answer, stats) = api
        .stream_chat(body, show_thinking, true)
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
    eprintln!();
    eprintln!("{}", format_summary(&stats, false));

    let out_dir = api.cfg.llm_home.join("analyses");
    fs::create_dir_all(&out_dir)?;
    let out_path = out_dir.join(format!(
        "analysis_{}.md",
        Local::now().format("%Y%m%d_%H%M%S")
    ));
    let src_disp = if source.starts_with("http") {
        source.to_string()
    } else {
        fs::canonicalize(source)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| source.to_string())
    };
    let pps = stats
        .timings
        .get("predicted_per_second")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let content = format!(
        "# Analysis\n\nSource: {src_disp}\nModel: {model}\nSpeed: {pps:.1} tok/s, {:.0}s\n\n{answer}\n",
        stats.t_total
    );
    fs::write(&out_path, content)?;
    eprintln!("\n  Saved: {}", out_path.display());
    Ok(())
}
