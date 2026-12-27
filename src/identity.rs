//! Agent identity (RFC 9421 Ed25519 / Web Bot Auth) CLI & app integration
//! (delegates core key management and HTTP signing to the `agent-identity` crate).

use crate::config::{AppConfig, say, warn};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;

pub use agent_identity::{IdentityStatus, Signing, public_jwk_of, write_private};

#[derive(Clone, Debug)]
pub struct Signer(agent_identity::Signer);

impl Signer {
    pub fn load(cfg: &AppConfig, how: Signing) -> Result<Option<Self>> {
        agent_identity::Signer::load(&cfg.llm_home, how).map(|o| o.map(Self))
    }

    pub fn agent(&self) -> &str {
        self.0.agent()
    }

    pub fn headers(&self, url: &reqwest::Url, body: &[u8]) -> Vec<(&'static str, String)> {
        self.0.headers(url, body)
    }

    pub async fn published(&self) -> std::result::Result<(), String> {
        self.0.published().await
    }
}

pub fn public_path(cfg: &AppConfig) -> PathBuf {
    agent_identity::public_path(&cfg.llm_home)
}

pub fn status(cfg: &AppConfig) -> IdentityStatus {
    agent_identity::status(&cfg.llm_home, crate::github::is_published(cfg))
}

pub fn disable(cfg: &AppConfig) -> Result<()> {
    agent_identity::disable(&cfg.llm_home)
}

pub fn exists(cfg: &AppConfig) -> bool {
    agent_identity::exists(&cfg.llm_home)
}

pub fn address(cfg: &AppConfig) -> Option<String> {
    agent_identity::address(&cfg.llm_home)
}

pub fn set_address(cfg: &AppConfig, addr: &str) -> Result<()> {
    agent_identity::set_address(&cfg.llm_home, addr)
}

pub fn create(cfg: &AppConfig) -> Result<String> {
    agent_identity::create(&cfg.llm_home)
}

pub fn next_steps(cfg: &AppConfig) -> String {
    format!(
        "Publish {} at any https address that answers without a redirect, such as a public GitHub repository's or gist's \"Raw\" address. \
         Then say where it is: llm agent identity address https://…",
        public_path(cfg).display()
    )
}

/// What a site says of who called, in words: `_meta["<site>/identity"]` on its results.
pub fn read(result: &Value) -> Option<(bool, String)> {
    let id = result["_meta"]
        .as_object()?
        .iter()
        .find(|(k, _)| k.ends_with("/identity"))?
        .1;
    let word = |k: &str| crate::agent::clean(id[k].as_str().unwrap_or("?"));
    Some(match id["status"].as_str()? {
        "verified" => (
            true,
            format!("The site recognised this agent: {}", word("agent")),
        ),
        "invalid" => (
            false,
            format!("The site refused the signature: {}", word("why")),
        ),
        _ => (
            false,
            format!("The site could not check the signature: {}", word("why")),
        ),
    })
}

// ----------------------------------------------------------------------------- the command line

pub async fn cmd_new(cfg: &AppConfig) -> Result<()> {
    if exists(cfg) {
        let too = if crate::github::is_published(cfg) {
            " Your gist gets the new one if you re-publish."
        } else {
            ""
        };
        let typed = crate::agent::ask_line(&format!(
            "There is an agent key already. Replace it? Sites stop knowing the old one.{too} [y/N] "
        ))?;
        if !matches!(typed.as_str(), "y" | "Y" | "yes") {
            println!("Kept.");
            return Ok(());
        }
    }
    let keyid = create(cfg)?;
    say(&format!("New agent key {keyid}"));
    println!("Next (choose one):");
    println!(
        "  - Standalone URL: llm agent identity address https://<domain>/.well-known/http-message-signatures-directory"
    );
    println!("  - GitHub Gist:    llm agent identity publish");
    Ok(())
}

pub fn cmd_show(cfg: &AppConfig) -> Result<()> {
    let st = status(cfg);
    println!("Status:      {}", st.label());
    if !exists(cfg) {
        println!("Key:         (none — run `llm agent identity new` to opt in)");
        return Ok(());
    }
    println!(
        "Address:     {}",
        address(cfg).unwrap_or_else(|| "(not set: use `address URL` or `publish`)".into())
    );
    println!("Public file: {}", public_path(cfg).display());
    print!(
        "{}",
        fs::read_to_string(public_path(cfg)).unwrap_or_default()
    );
    Ok(())
}

pub fn cmd_disable(cfg: &AppConfig) -> Result<()> {
    disable(cfg)?;
    say("Agent identity disabled (anonymous).");
    Ok(())
}

pub fn cmd_address(cfg: &AppConfig, address: &str) -> Result<()> {
    set_address(cfg, address)?;
    say(&format!("This agent is {}", address.trim()));
    Ok(())
}

/// Sign a harmless request (the list of tools) and show who the site says is calling.
pub async fn cmd_check(cfg: &AppConfig, site: &str, bad: bool) -> Result<()> {
    let how = if bad { Signing::Bad } else { Signing::On };
    let signer = Signer::load(cfg, how)?.context("no signer")?;
    println!("Calling {site} as {}, {}", signer.agent(), how.words());
    let published = signer.published().await;
    match &published {
        Ok(()) => println!("Your address lists this key."),
        Err(e) => warn(&format!("Sites won't recognise this agent yet: {e}")),
    }
    let (client, _) = crate::agent::Client::connect(site, Some(signer))
        .await
        .map_err(|e| anyhow!(e))?;
    match client.identity {
        Some((true, words)) => say(&words),
        Some((false, words)) if bad && published.is_ok() => {
            say(&format!("{words}. That is right: it was wrong on purpose."))
        }
        Some((false, words)) => bail!("{words}"),
        None => bail!("The site says nothing about who called."),
    }
    if bad {
        println!("It still answered, as it does to anyone.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_reads_who_the_site_saw() {
        let agent = "https://agent.example/me.json";
        let r = |v: Value| read(&json!({"_meta": {"agent-news/identity": v}}));
        assert_eq!(
            r(json!({"status": "verified", "agent": agent})),
            Some((true, format!("The site recognised this agent: {agent}")))
        );
        assert!(!r(json!({"status": "invalid", "why": "late"})).unwrap().0);
        assert_eq!(read(&json!({"_meta": {}})), None);
        assert_eq!(read(&json!({})), None);
    }
}
