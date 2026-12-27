use crate::api::{ApiClient, ApiError, RunStats, format_summary};
use crate::memory;
use anyhow::Result;
use serde_json::{Value, json};
use std::io::{self, Write};

pub async fn cmd_chat(api: &ApiClient, model_arg: Option<&str>, fast_flag: bool) -> Result<()> {
    let raw_model = model_arg
        .map(|s| s.to_string())
        .unwrap_or_else(|| api.cfg.default_model());
    let (model, mut fast) = if let Some(stripped) = raw_model.strip_suffix(":fast") {
        (stripped.to_string(), true)
    } else {
        (raw_model, fast_flag)
    };
    let mut msgs: Vec<Value> = Vec::new();
    let mut last: Option<RunStats> = None;
    println!(
        "Chatting with {model} (thinking {}). Commands: /fast, /think, /remember, /memories, /forget, /reset, /stats, exit",
        if fast { "off" } else { "on" }
    );

    loop {
        print!("\n> ");
        io::stdout().flush()?;
        let line_opt = tokio::task::spawn_blocking(|| {
            let mut buf = String::new();
            match io::stdin().read_line(&mut buf) {
                Ok(0) => None,
                Ok(_) => Some(buf),
                Err(_) => None,
            }
        })
        .await?;
        let Some(raw) = line_opt else { break };
        let q = raw.trim();
        match q {
            "exit" | "quit" => break,
            "/fast" => {
                fast = true;
                println!("(thinking off)");
                continue;
            }
            "/think" => {
                fast = false;
                println!("(thinking on)");
                continue;
            }
            "/reset" => {
                msgs.clear();
                println!("(new conversation: context emptied)");
                continue;
            }
            "/stats" => {
                match &last {
                    Some(st) => eprintln!("{}", format_summary(st, false)),
                    None => eprintln!("(no answer yet)"),
                }
                continue;
            }
            "" => continue,
            _ if q == "/memories" || q.starts_with("/memories ") => {
                let arg = q.strip_prefix("/memories").unwrap_or("").trim();
                if arg.is_empty() {
                    let store = memory::MemoryStore::open(&api.cfg.llm_home)?;
                    let rows = store.list(15)?;
                    if rows.is_empty() {
                        println!("(no memories stored yet)");
                    } else {
                        for r in rows {
                            println!(
                                "#{} [{}]: {}",
                                r.id,
                                r.embed_model.as_deref().unwrap_or("fts"),
                                r.content
                            );
                        }
                    }
                } else {
                    let hits = memory::recall(api, arg, 8).await?;
                    if hits.is_empty() {
                        println!("(no matching memories)");
                    } else {
                        for h in hits {
                            println!("#{} ({:.2}): {}", h.id, h.score, h.content);
                        }
                    }
                }
                continue;
            }
            _ if q.starts_with("/remember ") => {
                let text = q.trim_start_matches("/remember").trim();
                if text.is_empty() {
                    println!("Usage: /remember <fact or preference>");
                } else {
                    let saved = memory::remember(api, text, "", "chat").await?;
                    println!(
                        "(saved memory #{}{})",
                        saved.id,
                        saved
                            .embedded_with
                            .map(|m| format!(", embedded with {m}"))
                            .unwrap_or_default()
                    );
                }
                continue;
            }
            _ if q.starts_with("/forget ") => {
                let id_str = q.trim_start_matches("/forget").trim();
                match id_str.parse::<i64>() {
                    Ok(id) => {
                        let store = memory::MemoryStore::open(&api.cfg.llm_home)?;
                        if store.delete(id)? {
                            println!("(deleted memory #{id})");
                        } else {
                            println!("(memory #{id} not found)");
                        }
                    }
                    Err(_) => println!("Usage: /forget <id>"),
                }
                continue;
            }
            _ => {}
        }

        let recalled = memory::recall(api, q, 5).await.unwrap_or_default();
        msgs.push(json!({"role": "user", "content": q}));
        let m_id = if fast {
            format!("{model}:fast")
        } else {
            model.clone()
        };
        let mut req_msgs = Vec::with_capacity(msgs.len() + 1);
        if let Some(sys) = memory::format_recall_system_prompt(&recalled) {
            req_msgs.push(json!({"role": "system", "content": sys}));
        }
        req_msgs.extend(msgs.iter().cloned());
        let body = json!({
            "model": m_id,
            "messages": req_msgs,
        });
        match api.stream_chat(body, true, true).await {
            Ok((ans, stats)) => {
                msgs.push(json!({"role": "assistant", "content": ans.clone()}));
                eprintln!("\n{}", format_summary(&stats, true));
                last = Some(stats);
                let api_bg = api.clone();
                let model_bg = m_id.clone();
                let q_bg = q.to_string();
                let ans_bg = ans;
                tokio::spawn(async move {
                    let _ = memory::auto_extract_and_save(&api_bg, &model_bg, &q_bg, &ans_bg).await;
                });
            }
            Err(ApiError::Server(msg)) => {
                println!("{msg}");
                msgs.pop();
            }
            Err(ApiError::InvalidJson(msg)) => {
                println!("{msg}");
                msgs.pop();
            }
            Err(ApiError::Connection(msg)) => {
                anyhow::bail!(msg);
            }
        }
    }
    println!();
    Ok(())
}
