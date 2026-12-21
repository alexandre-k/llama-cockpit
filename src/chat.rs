use crate::api::{format_summary, ApiClient, ApiError, RunStats};
use anyhow::Result;
use serde_json::{json, Value};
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
        "Chatting with {model} (thinking {}). Commands: /fast, /think, /reset, /stats, exit",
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
            _ => {}
        }

        msgs.push(json!({"role": "user", "content": q}));
        let m_id = if fast { format!("{model}:fast") } else { model.clone() };
        let body = json!({
            "model": m_id,
            "messages": msgs,
        });
        match api.stream_chat(body, true, true).await {
            Ok((ans, stats)) => {
                msgs.push(json!({"role": "assistant", "content": ans}));
                eprintln!("\n{}", format_summary(&stats, true));
                last = Some(stats);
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
