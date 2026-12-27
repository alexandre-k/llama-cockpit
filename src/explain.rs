use crate::config::{AppConfig, CATALOG};
use regex::Regex;

struct Rule {
    pattern: &'static str,
    why: &'static str,
    fix: &'static str,
}

const RULES: &[Rule] = &[
    Rule {
        pattern: r"image input is not supported|audio input is not supported|video input is not supported|mmproj",
        why: "The request contains an image (or audio), but this model has no image-reading part loaded.",
        fix: "Send it to a vision model instead (names marked '(vision)' in: llm models), or add one: llm add qwen3.5-2b --vision",
    },
    Rule {
        pattern: r"context size has been exceeded",
        why: "The answer ran out of room: the question fitted, but question + answer (including the model's thinking) reached the context limit while it was writing.",
        fix: "Give the model more room: llm ctx MODEL 32768 (then restart llm start); or turn thinking off (use the model name with :fast); or ask the app for shorter answers (a lower max_tokens).",
    },
    Rule {
        pattern: r"exceed.*context|context.*exceed|exceed_context_size|context size|context length|n_ctx",
        why: "The request is longer than the model's context window (the text, images and chat history together).",
        fix: "Send less: shorter text, smaller or fewer images, or start a new conversation (in chat: /reset). Or give the model a bigger window: llm ctx MODEL 32768 (llm monitor shows how much fits).",
    },
    Rule {
        pattern: r"out of memory|cudaMalloc|failed to allocate|CUDA error|OOM|cuda.*memory",
        why: "The graphics card ran out of memory while working on this request.",
        fix: "Close other GPU programs (e.g. ComfyUI): check with nvidia-smi. Then retry; for big models, a smaller --ctx-size in ~/llm/config.custom.yaml also frees memory.",
    },
    Rule {
        pattern: r"Failed to format input|jinja|chat template|template",
        why: "The model's chat template rejected the shape of the conversation (for example a system message, tool calls, or two messages from the same role in a row).",
        fix: "Try another model, or change the app's settings (turn off tools/function calling or the system prompt). If only one model fails this way, report it with the model name.",
    },
    Rule {
        pattern: r"reasoning_effort|reasoning effort",
        why: "The app asked for a 'reasoning effort' level this model does not offer.",
        fix: "Turn off the reasoning-effort setting in the app, or pick a different level.",
    },
    Rule {
        pattern: r"logprobs is not supported",
        why: "The app asked for token probabilities together with tools and streaming, which llama.cpp cannot do at once.",
        fix: "Turn off 'logprobs' in the app, or turn off streaming.",
    },
    Rule {
        pattern: r"invalid tokens",
        why: "The request contains token IDs this model does not know (often a prompt made for another model).",
        fix: "Send plain text instead of token IDs, or use the model the prompt was made for.",
    },
    Rule {
        pattern: r"unable to start|exited prematurely|upstream.*exit|failed to load model|failed to create_context|health check",
        why: "The model's server could not start.",
        fix: "Look at the model's startup log: curl -s http://127.0.0.1:9931/logs | tail -40   (common causes: the NVIDIA driver is not loaded, the file is broken, or not enough memory).",
    },
    Rule {
        pattern: r"no router for requested model|could not find|model not found|unknown model|no such model|not found",
        why: "No model with that name is configured.",
        fix: "Use one of the names from: llm models   (Qwen3.5/3.6 also accept NAME:fast)",
    },
    Rule {
        pattern: r"unauthorized|invalid api key|\b401\b",
        why: "The request had no API key, or the wrong one.",
        fix: "Use the key from: llm key   (or turn the key off for your network: llm key off)",
    },
    Rule {
        pattern: r"client disconnected",
        why: "The app closed the connection before the answer was finished (it gave up waiting, or was stopped).",
        fix: "Raise the app's timeout. The first request to a model also includes loading it, which can take a minute.",
    },
    Rule {
        pattern: r"slot unavailable|no slot|server busy|\b503\b",
        why: "The model was busy with another request.",
        fix: "Wait and retry, or send fewer requests at once.",
    },
];

pub fn explain_error(cfg: &AppConfig, message: &str, status: Option<u16>) -> (String, String) {
    let text = format!(
        "{message} {}",
        status.map(|s| s.to_string()).unwrap_or_default()
    );
    for rule in RULES {
        let re = Regex::new(&format!("(?i){}", rule.pattern)).unwrap();
        if re.is_match(&text) {
            if rule.why.contains("No model with that name") {
                let names: Vec<String> = cfg
                    .read_installed_models()
                    .into_iter()
                    .map(|(id, _, _)| id)
                    .collect();
                if !names.is_empty() {
                    return (
                        rule.why.to_string(),
                        format!(
                            "Use one of: {}   (Qwen3.5/3.6 also accept NAME:fast)",
                            names.join(", ")
                        ),
                    );
                }
            }
            return (rule.why.to_string(), rule.fix.to_string());
        }
    }
    if status.unwrap_or(0) >= 500 {
        return (
            "The model's server hit an error it did not describe further.".to_string(),
            "See the last lines of the log: curl -s http://127.0.0.1:9931/logs | tail -40"
                .to_string(),
        );
    }
    (
        "The request was refused.".to_string(),
        "Check the message above for details.".to_string(),
    )
}

fn vision_fix(cfg: &AppConfig, model: Option<&str>) -> Option<String> {
    let base = model?.split(':').next()?;
    let models = cfg.read_installed_models();
    let (_, file, _) = models.iter().find(|(id, _, _)| id == base)?;
    for c in CATALOG {
        if c.file == file && !c.mmproj.is_empty() {
            return Some(format!(
                "This model's image part is not downloaded. Get it with: llm add {} --vision (the model itself is not downloaded again), then restart llm start.",
                c.name
            ));
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct FailureExplanation {
    pub header: String,
    pub server_said: String,
    pub why: String,
    pub fix: String,
}

pub fn explain_failure(
    cfg: &AppConfig,
    message: &str,
    status: Option<u16>,
    model: Option<&str>,
    src: Option<&str>,
    path: Option<&str>,
) -> FailureExplanation {
    let (why, mut fix) = explain_error(cfg, message, status);
    let vis_re = Regex::new(r"(?i)image input is not supported|mmproj").unwrap();
    if vis_re.is_match(message) {
        if let Some(vf) = vision_fix(cfg, model) {
            fix = vf;
        }
    }
    let mut header = "Request failed".to_string();
    if let Some(s) = status {
        header.push_str(&format!(" ({s})"));
    }
    if let Some(m) = model.filter(|s| !s.is_empty()) {
        header.push_str(&format!(" · model {m}"));
    }
    if let Some(s) = src.filter(|s| !s.is_empty()) {
        header.push_str(&format!(" · from {s}"));
    }
    if let Some(p) = path.filter(|s| !s.is_empty()) {
        header.push_str(&format!(" · {p}"));
    }
    let server_said: String = message.trim().chars().take(400).collect();
    FailureExplanation {
        header,
        server_said,
        why,
        fix,
    }
}

pub fn format_failure(
    cfg: &AppConfig,
    message: &str,
    status: Option<u16>,
    model: Option<&str>,
    src: Option<&str>,
    path: Option<&str>,
    indent: &str,
) -> String {
    let ex = explain_failure(cfg, message, status, model, src, path);
    format!(
        "{}\n{indent}Server said: {}\n{indent}Why: {}\n{indent}Fix: {}",
        ex.header, ex.server_said, ex.why, ex.fix
    )
}
