//! External Cashu NUT-24 wallet command execution (`LLM_CASHU_COMMAND`) and
//! read-only balance reporting (`LLM_CASHU_BALANCE_COMMAND`).
//!
//! The app holds no Cashu proofs or private keys; it delegates token minting/splitting
//! to user-configured external commands and validates only the `cashuA`/`cashuB` prefix.

use mcp_open_access::core::Redacted;
use std::process::Stdio;
use std::time::Duration;

const CASHU_TIMEOUT: Duration = Duration::from_secs(120);
const BALANCE_TIMEOUT: Duration = Duration::from_secs(15);

/// Run `LLM_CASHU_COMMAND` without a shell, substituting `{mint}`, `{amount}`, `{unit}`,
/// and `{request}`. Validates that stdout begins with `cashuA` or `cashuB`.
pub async fn run_cashu_command(
    command: &str,
    mint: &str,
    amount_sats: u64,
    unit: &str,
    request: &str,
) -> Result<Redacted<String>, String> {
    let amount_str = amount_sats.to_string();
    let words: Vec<String> = command
        .split_whitespace()
        .map(|w| {
            w.replace("{mint}", mint)
                .replace("{amount}", &amount_str)
                .replace("{unit}", unit)
                .replace("{request}", request)
        })
        .collect();
    if words.is_empty() {
        return Err("LLM_CASHU_COMMAND is empty".into());
    }

    let mut child = tokio::process::Command::new(&words[0]);
    child
        .args(&words[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let out = tokio::time::timeout(CASHU_TIMEOUT, child.output())
        .await
        .map_err(|_| {
            format!(
                "Cashu wallet command timed out after {} s",
                CASHU_TIMEOUT.as_secs()
            )
        })?
        .map_err(|e| format!("Can't run '{}' (LLM_CASHU_COMMAND): {e}", words[0]))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let msg: String = stderr.trim().chars().take(160).collect();
        return Err(format!(
            "Cashu wallet command failed ({}): {msg}",
            out.status
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let token = stdout
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string();

    if !is_valid_cashu_token(&token) {
        return Err("Cashu wallet command did not output a valid cashuA/cashuB token".into());
    }
    Ok(Redacted::new(token))
}

/// Validate that a Cashu token starts with `cashuA` or `cashuB` and has no whitespace/control chars.
pub fn is_valid_cashu_token(token: &str) -> bool {
    (token.starts_with("cashuA") || token.starts_with("cashuB"))
        && token.len() > 8
        && !token.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Run `LLM_CASHU_BALANCE_COMMAND` without a shell and parse the integer satoshi balance.
pub async fn read_cashu_balance(command: &str) -> Result<u64, String> {
    let words: Vec<String> = command.split_whitespace().map(String::from).collect();
    if words.is_empty() {
        return Err("LLM_CASHU_BALANCE_COMMAND is empty".into());
    }

    let mut child = tokio::process::Command::new(&words[0]);
    child
        .args(&words[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let out = tokio::time::timeout(BALANCE_TIMEOUT, child.output())
        .await
        .map_err(|_| "Cashu balance command timed out".to_string())?
        .map_err(|e| format!("Can't run '{}' (LLM_CASHU_BALANCE_COMMAND): {e}", words[0]))?;

    if !out.status.success() {
        return Err(format!("Cashu balance command failed ({})", out.status));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let trimmed = stdout.trim();
    let num_str: String = trimmed
        .split_whitespace()
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_digit())
        .collect();
    num_str
        .parse::<u64>()
        .map_err(|_| format!("Could not parse satoshi balance from '{trimmed}'"))
}
