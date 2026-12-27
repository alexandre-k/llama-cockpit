//! Publish the agent's public key to a GitHub gist, so that sites can read it.
//!
//! Signing in is GitHub's OAuth device flow: the app shows a code, you approve it in a browser, and it gets a
//! token that can write gists and nothing else. That needs the public client ID of an OAuth app (no secret).
//! Without one, the sign-in of GitHub's own `gh` command is used, for this one task and never stored.
//!
//! Files in `$LLM_HOME`:
//! - `github-token.json`: the sign-in, for the owner only (0600). Never shown.
//! - `agent-gist.json`: which gist holds the key, so that a new key goes to the same one.

use crate::agent::AgentEvent;
use crate::config::{AppConfig, say};
use crate::identity;
use anyhow::{Result, anyhow, bail};
use reqwest::Url;
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

/// The OAuth app's public client ID (HOWTO.md, section 8). `LLM_GITHUB_CLIENT_ID` replaces it.
const CLIENT_ID: &str = "";
const FILE: &str = "llama-cockpit-agent.json";
/// How long before its end a token is renewed.
const EARLY: i64 = 120;

/// A secret that nothing prints.
#[derive(Clone, PartialEq)]
struct Token(String);

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(hidden)")
    }
}

fn token_path(cfg: &AppConfig) -> PathBuf {
    cfg.llm_home.join("github-token.json")
}

fn gist_path(cfg: &AppConfig) -> PathBuf {
    cfg.llm_home.join("agent-gist.json")
}

/// The gist that holds the key: its id, and the address that sites read.
fn known_gist(cfg: &AppConfig) -> Option<(String, String)> {
    let v: Value = serde_json::from_str(&fs::read_to_string(gist_path(cfg)).ok()?).ok()?;
    Some((v["id"].as_str()?.into(), v["address"].as_str()?.into()))
}

/// Whether sites read this agent's key from a gist that this app made.
pub fn is_published(cfg: &AppConfig) -> bool {
    known_gist(cfg).is_some_and(|(_, address)| identity::address(cfg).as_deref() == Some(&address))
}

#[derive(Debug, Clone)]
pub struct GitHub {
    http: reqwest::Client,
    api: String,
    login: String,
    client_id: Option<String>,
    gh: String,
    /// Read the address afterwards, as a site does. Off with a stand-in, which has no such address.
    check: bool,
}

impl GitHub {
    pub fn new() -> Result<Self> {
        let var = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let (mut api, mut login) = (
            "https://api.github.com".to_string(),
            "https://github.com".to_string(),
        );
        // A stand-in for tests. A release build talks to GitHub and nobody else.
        if cfg!(debug_assertions) {
            if let Some(u) = var("LLM_TEST_GITHUB") {
                (api, login) = (u.clone(), u);
            }
        }
        let client_id = var("LLM_GITHUB_CLIENT_ID")
            .or_else(|| Some(CLIENT_ID.to_string()).filter(|s| !s.is_empty()));
        let real = api == "https://api.github.com";
        Self::at(&api, &login, client_id, "gh").map(|g| Self { check: real, ..g })
    }

    fn at(api: &str, login: &str, client_id: Option<String>, gh: &str) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent("llama-cockpit/0.1")
            .timeout(Duration::from_secs(20))
            // The token goes to GitHub's API and nowhere else.
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            http,
            api: api.into(),
            login: login.into(),
            client_id,
            gh: gh.into(),
            check: false,
        })
    }

    /// Whose sign-in will be used, in words.
    fn how(&self, cfg: &AppConfig) -> &'static str {
        if token_path(cfg).exists() {
            "the GitHub sign-in you gave this app"
        } else if self.client_id.is_some() {
            "next, you approve it in your browser, for gists only"
        } else {
            "your gh command's sign-in, for this only"
        }
    }

    /// What is about to be published, and where: to be read before saying yes.
    pub fn plan(&self, cfg: &AppConfig) -> Result<String> {
        let place = if is_published(cfg) {
            "the gist that has your key now"
        } else {
            "a new gist, not listed on your profile"
        };
        Ok(format!(
            "Where:    {place}\nFile:     {}\nSeen by:  anyone with its address, which has your GitHub user name in it. Sites that you sign calls to get that address.\nSign-in:  {}",
            public_file(cfg)?,
            self.how(cfg)
        ))
    }

    // ---- signing in

    async fn form(&self, path: &str, fields: &[(&str, &str)]) -> Result<Value, String> {
        let url = Url::parse_with_params(&format!("{}{path}", self.login), fields)
            .map_err(|e| e.to_string())?;
        // The fields go in the body: an address can end up in a log.
        let body = url.query().unwrap_or("").to_string();
        let r = self
            .http
            .post(format!("{}{path}", self.login))
            .header("accept", "application/json")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|_| "GitHub can't be reached.".to_string())?;
        let status = r.status();
        let text = r.text().await.unwrap_or_default();
        serde_json::from_str(&text)
            .map_err(|_| format!("GitHub answered HTTP {status} to the sign-in."))
    }

    /// GitHub's device flow: show a code, and wait until it is approved.
    async fn sign_in(
        &self,
        cfg: &AppConfig,
        id: &str,
        tx: &UnboundedSender<AgentEvent>,
    ) -> Result<Token, String> {
        let v = self
            .form(
                "/login/device/code",
                &[("client_id", id), ("scope", "gist")],
            )
            .await?;
        let (Some(device), Some(code)) = (v["device_code"].as_str(), v["user_code"].as_str())
        else {
            return Err(explain(&v));
        };
        let page = v["verification_uri"]
            .as_str()
            .unwrap_or("https://github.com/login/device");
        let _ = tx.send(AgentEvent::Code {
            code: crate::agent::clean(code),
            page: crate::agent::clean(page),
        });
        let mut wait = v["interval"].as_u64().unwrap_or(5);
        let end = tokio::time::Instant::now()
            + Duration::from_secs(v["expires_in"].as_u64().unwrap_or(900));
        while tokio::time::Instant::now() < end {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            let fields = [
                ("client_id", id),
                ("device_code", device),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ];
            // A line that drops for a moment doesn't end the wait.
            let Ok(v) = self.form("/login/oauth/access_token", &fields).await else {
                continue;
            };
            match v["error"].as_str() {
                None => return self.keep(cfg, &v),
                Some("authorization_pending") => {}
                Some("slow_down") => wait = v["interval"].as_u64().unwrap_or(wait + 5).max(wait),
                Some(_) => return Err(explain(&v)),
            }
        }
        Err("The code ended before it was approved. Try again for a new one.".into())
    }

    fn keep(&self, cfg: &AppConfig, v: &Value) -> Result<Token, String> {
        let token = v["access_token"]
            .as_str()
            .filter(|t| !t.is_empty())
            .ok_or("GitHub gave no sign-in.")?;
        let ends = v["expires_in"]
            .as_i64()
            .map(|s| chrono::Utc::now().timestamp() + s);
        let saved =
            json!({"access_token": token, "refresh_token": v["refresh_token"], "ends": ends});
        identity::write_private(&token_path(cfg), &saved.to_string())
            .map_err(|e| format!("The sign-in can't be saved: {e}"))?;
        Ok(Token(token.into()))
    }

    /// The sign-in from before, renewed when its time is up. None: sign in again.
    async fn saved(&self, cfg: &AppConfig) -> Option<Token> {
        let v: Value = serde_json::from_str(&fs::read_to_string(token_path(cfg)).ok()?).ok()?;
        if v["ends"]
            .as_i64()
            .is_none_or(|t| t > chrono::Utc::now().timestamp() + EARLY)
        {
            return Some(Token(v["access_token"].as_str()?.into()));
        }
        let fields = [
            ("client_id", self.client_id.as_deref()?),
            ("grant_type", "refresh_token"),
            ("refresh_token", v["refresh_token"].as_str()?),
        ];
        let new = self.form("/login/oauth/access_token", &fields).await.ok()?;
        self.keep(cfg, &new).ok()
    }

    async fn token(
        &self,
        cfg: &AppConfig,
        tx: &UnboundedSender<AgentEvent>,
    ) -> Result<Token, String> {
        if let Some(t) = self.saved(cfg).await {
            return Ok(t);
        }
        if let Some(id) = &self.client_id {
            return self.sign_in(cfg, id, tx).await;
        }
        let out = tokio::process::Command::new(&self.gh)
            .args(["auth", "token", "--hostname", "github.com"])
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        let out = tokio::time::timeout(Duration::from_secs(10), out)
            .await
            .ok()
            .and_then(Result::ok);
        let token = out
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
        token.filter(|t| !t.is_empty()).map(Token).ok_or_else(|| {
            "There is no GitHub sign-in to use. Run gh auth login, or set LLM_GITHUB_CLIENT_ID (HOWTO.md, section 8).".into()
        })
    }

    // ---- the gist

    async fn write(
        &self,
        token: &Token,
        id: Option<&str>,
        content: &str,
    ) -> Result<(u16, Value), String> {
        let mut body = json!({"description": "Public key of my agent (Web Bot Auth), kept by llama-cockpit", "files": {FILE: {"content": content}}});
        let rb = match id {
            Some(id) => self.http.patch(format!("{}/gists/{id}", self.api)),
            None => {
                body["public"] = json!(false);
                self.http.post(format!("{}/gists", self.api))
            }
        };
        let r = rb
            .bearer_auth(&token.0)
            .header("accept", "application/vnd.github+json")
            .header("content-type", "application/json")
            .header("x-github-api-version", "2026-03-10")
            .body(body.to_string())
            .send()
            .await
            .map_err(|_| "GitHub can't be reached.".to_string())?;
        let status = r.status().as_u16();
        Ok((
            status,
            r.text()
                .await
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default(),
        ))
    }

    /// Put the public key in the gist, a new one or the one from before, and make that this agent's address.
    pub async fn publish(
        &self,
        cfg: &AppConfig,
        tx: &UnboundedSender<AgentEvent>,
    ) -> Result<String, String> {
        let content = public_file(cfg).map_err(|e| e.to_string())?;
        let token = self.token(cfg, tx).await?;
        let _ = tx.send(AgentEvent::Status("publishing the public key...".into()));
        let old = known_gist(cfg)
            .filter(|_| is_published(cfg))
            .map(|(id, _)| id);
        let (status, gist) = self.write(&token, old.as_deref(), &content).await?;
        match status {
            200 | 201 => {}
            401 => {
                let _ = fs::remove_file(token_path(cfg));
                return Err("GitHub no longer takes this sign-in. Try again to sign in anew.".into());
            }
            404 if old.is_some() => {
                let _ = fs::remove_file(gist_path(cfg));
                return Err("The gist from before is gone, or belongs to another account. Publish again to make a new one.".into());
            }
            403 | 404 => return Err("GitHub refused: this sign-in may not write gists. With gh, run: gh auth refresh --scopes gist".into()),
            _ => return Err(format!("GitHub answered HTTP {status}: {}", crate::agent::clean(gist["message"].as_str().unwrap_or("no reason given")))),
        }
        let id = gist["id"]
            .as_str()
            .ok_or("GitHub's answer names no gist.")?;
        let address = newest(gist["files"][FILE]["raw_url"].as_str().unwrap_or(""))
            .ok_or("GitHub's answer has no address for the file.")?;
        fs::write(
            gist_path(cfg),
            json!({"id": id, "address": address}).to_string(),
        )
        .map_err(|e| e.to_string())?;
        identity::set_address(cfg, &address).map_err(|e| e.to_string())?;
        Ok(if old.is_some() {
            format!(
                "Your new public key is at {address}\nGitHub can show the old file for some minutes, and sites look again after five. \
                 So give it about ten minutes. A site can go on taking the old key for up to an hour."
            )
        } else {
            let checked = match identity::Signer::load(cfg, identity::Signing::On) {
                Ok(Some(s)) if self.check => s.published().await.err(),
                _ => None,
            };
            match checked {
                None => {
                    format!("Your public key is at {address}\nSites can recognise this agent now.")
                }
                Some(why) => format!(
                    "Your public key is at {address}\nIt can't be read there yet, so check again in a few minutes: {why}"
                ),
            }
        })
    }
}

/// The file to publish, built from the known public parts of a key. Whatever else is in the file on disk stays
/// there.
fn public_file(cfg: &AppConfig) -> Result<String> {
    let path = identity::public_path(cfg);
    let text = fs::read_to_string(&path)
        .map_err(|_| anyhow!("There is no agent key yet. Make one with: llm agent identity new"))?;
    let set: Value = serde_json::from_str(&text).unwrap_or_default();
    let keys: Vec<Value> = set["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|k| identity::public_jwk_of(k["x"].as_str()?))
        .collect();
    if keys.is_empty() {
        bail!("{} holds no public key.", path.display());
    }
    Ok(json!({"keys": keys}).to_string())
}

/// A gist file's address without its revision, which always gives the newest version.
/// GitHub gives `…/<user>/<gist>/raw/<revision>/<file>`.
fn newest(raw_url: &str) -> Option<String> {
    let url = Url::parse(raw_url)
        .ok()
        .filter(|u| u.scheme() == "https" && u.host_str() == Some("gist.githubusercontent.com"))?;
    let parts: Vec<&str> = url.path_segments()?.collect();
    let [user, gist, "raw", .., file] = parts[..] else {
        return None;
    };
    Some(format!(
        "https://gist.githubusercontent.com/{user}/{gist}/raw/{file}"
    ))
}

/// GitHub's reasons for refusing a sign-in, in plain words.
fn explain(v: &Value) -> String {
    match v["error"].as_str().unwrap_or("") {
        "access_denied" => "You turned the sign-in down on GitHub. Nothing was published.".into(),
        "expired_token" | "token_expired" => {
            "The code ended before it was approved. Try again for a new one.".into()
        }
        "device_flow_disabled" => {
            "The OAuth app on GitHub needs \"Enable Device Flow\" ticked in its settings.".into()
        }
        "incorrect_client_credentials" | "Not Found" => {
            "GitHub doesn't know this client ID. Check LLM_GITHUB_CLIENT_ID.".into()
        }
        "" => "GitHub gave no code to sign in with. Check LLM_GITHUB_CLIENT_ID.".into(),
        other => format!("GitHub refused the sign-in: {}", crate::agent::clean(other)),
    }
}

/// Forget the sign-in here. Returns whether there was one.
pub fn sign_out(cfg: &AppConfig) -> Result<bool> {
    match fs::remove_file(token_path(cfg)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

// ----------------------------------------------------------------------------- the command line

/// Publish the key, asking first unless it goes to the gist that already has it.
pub async fn cmd_publish(cfg: &AppConfig) -> Result<()> {
    let hub = GitHub::new()?;
    println!("{}\n", hub.plan(cfg)?);
    if !is_published(cfg)
        && !matches!(
            crate::agent::ask_line("Publish it? [y/N] ")?.as_str(),
            "y" | "Y" | "yes"
        )
    {
        println!(
            "Nothing was published. To do it yourself:\n{}",
            identity::next_steps(cfg)
        );
        return Ok(());
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let show = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            if let AgentEvent::Code { code, page } = ev {
                println!(
                    "Open {page}\nand type this code: {code}\nWaiting for you to approve it (Ctrl+C stops)..."
                );
            }
        }
    });
    let done = hub.publish(cfg, &tx).await;
    drop(tx);
    let _ = show.await;
    say(&done.map_err(|e| anyhow!(e))?);
    Ok(())
}

pub fn cmd_sign_out(cfg: &AppConfig) -> Result<()> {
    if sign_out(cfg)? {
        say("Signed out of GitHub here. Your gist stays.");
        println!(
            "To take the permission back on GitHub too: https://github.com/settings/applications"
        );
    } else {
        println!("This app has no GitHub sign-in.");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
