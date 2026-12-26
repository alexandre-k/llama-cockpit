//! This app's own agent identity, to test how a site recognises agents (Web Bot Auth).
//!
//! The agent signs each request with HTTP Message Signatures (RFC 9421, Ed25519) and names the https address
//! where its public key is published. A site that reads the key there and finds that it fits knows that the
//! caller controls that address. See draft-ietf-webbotauth-httpsig-protocol.
//!
//! Files in `$LLM_HOME`:
//! - `agent-key.json`: the private key, for the owner only (0600). Never shown.
//! - `agent-keys-public.json`: the public key, ready to publish anywhere on https.
//! - `agent-address`: where it is published, by this app (`github.rs`) or by you.

use crate::config::{say, warn, AppConfig};
use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as B64};
use base64::Engine;
use ed25519_dalek::{Signer as _, SigningKey};
use rand::RngCore;
use reqwest::Url;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

const WELL_KNOWN: &str = "/.well-known/http-message-signatures-directory";
/// Long enough for two clocks that differ a little, and too short to be worth copying.
const LIFE: i64 = 300;

/// What to do with the next calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Signing {
    #[default]
    Off,
    On,
    /// A signature that is wrong on purpose, to see the site refuse it.
    Bad,
}

impl Signing {
    pub fn from_env() -> Self {
        let on = std::env::var("LLM_AGENT_SIGN")
            .ok()
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
            .unwrap_or(false);
        if on {
            Self::On
        } else {
            Self::Off
        }
    }

    pub fn next(self) -> Self {
        match self {
            Signing::Off => Signing::On,
            Signing::On => Signing::Bad,
            Signing::Bad => Signing::Off,
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Signing::Off => "not signed",
            Signing::On => "signed",
            Signing::Bad => "signed badly on purpose",
        }
    }
}

fn secret_path(cfg: &AppConfig) -> PathBuf {
    cfg.llm_home.join("agent-key.json")
}

pub fn public_path(cfg: &AppConfig) -> PathBuf {
    cfg.llm_home.join("agent-keys-public.json")
}

fn address_path(cfg: &AppConfig) -> PathBuf {
    cfg.llm_home.join("agent-address")
}

/// Human-readable identity status for Tab 8 (`Agent`) and `llm agent identity show`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityStatus {
    Disabled,
    Local { url: String },
    GitHub { user: String, url: String },
}

impl IdentityStatus {
    pub fn label(&self) -> String {
        match self {
            Self::Disabled => "Disabled (anonymous)".into(),
            Self::Local { .. } => "Active (local key + custom URL)".into(),
            Self::GitHub { user, .. } => format!("Active (linked to GitHub @{user})"),
        }
    }
}

pub fn status(cfg: &AppConfig) -> IdentityStatus {
    let Some(url) = address(cfg).filter(|_| exists(cfg)) else {
        return IdentityStatus::Disabled;
    };
    if crate::github::is_published(cfg) {
        if let Some(user) = Url::parse(&url)
            .ok()
            .and_then(|u| u.path_segments().and_then(|mut s| s.next().map(String::from)))
        {
            return IdentityStatus::GitHub { user, url };
        }
    }
    IdentityStatus::Local { url }
}

/// Disable/unlink agent identity without deleting the local keypair.
pub fn disable(cfg: &AppConfig) -> Result<()> {
    for p in [address_path(cfg), cfg.llm_home.join("agent-gist.json")] {
        match fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub fn exists(cfg: &AppConfig) -> bool {
    secret_path(cfg).exists()
}

/// The address where the public key is published, as you gave it.
pub fn address(cfg: &AppConfig) -> Option<String> {
    fs::read_to_string(address_path(cfg)).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

pub fn set_address(cfg: &AppConfig, address: &str) -> Result<()> {
    let address = address.trim();
    check_address(address)?;
    fs::create_dir_all(&cfg.llm_home)?;
    fs::write(address_path(cfg), format!("{address}\n"))?;
    Ok(())
}

fn check_address(address: &str) -> Result<Url> {
    // It goes into a header between quotes.
    let plain = address.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\'));
    let url = Url::parse(address).ok().filter(|u| plain && u.scheme() == "https" && u.host_str().is_some());
    url.ok_or_else(|| anyhow!("The address of your public key starts with https:// and is the file's own, such as https://example.com/agent.json"))
}

fn public_jwk(x: &str) -> Value {
    json!({"kty": "OKP", "crv": "Ed25519", "x": x})
}

/// The key's name: the thumbprint of RFC 7638.
fn thumbprint(x: &str) -> String {
    B64.encode(Sha256::digest(format!(r#"{{"crv":"Ed25519","kty":"OKP","x":"{x}"}}"#)))
}

/// What anyone may know of a key: these four fields, for a real key.
pub fn public_jwk_of(x: &str) -> Option<Value> {
    B64.decode(x).ok().filter(|b| b.len() == 32)?;
    let mut jwk = public_jwk(x);
    jwk["kid"] = json!(thumbprint(x));
    Some(jwk)
}

/// Write a file that only its owner can read, from its first byte, and put it in the old one's place.
pub fn write_private(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let new = path.with_extension("new");
    let _ = fs::remove_file(&new);
    let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
    writeln!(f, "{text}")?;
    f.sync_all()?;
    fs::rename(&new, path)?;
    Ok(())
}

/// Make a key pair and write both files. Returns the key's name.
pub fn create(cfg: &AppConfig) -> Result<String> {
    let mut seed = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut seed);
    let x = B64.encode(SigningKey::from_bytes(&seed).verifying_key().as_bytes());
    let mut secret = public_jwk(&x);
    secret["d"] = json!(B64.encode(seed));

    fs::create_dir_all(&cfg.llm_home)?;
    write_private(&secret_path(cfg), &secret.to_string())?;
    let public = public_jwk_of(&x).context("no key")?;
    fs::write(public_path(cfg), format!("{}\n", serde_json::to_string_pretty(&json!({"keys": [public]}))?))?;
    Ok(thumbprint(&x))
}

/// Signs requests as this agent.
#[derive(Clone)]
pub struct Signer {
    key: SigningKey,
    keyid: String,
    agent: String,
    bad: bool,
}

impl std::fmt::Debug for Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Signer({} as {}, key hidden)", self.keyid, self.agent)
    }
}

impl Signer {
    /// The signer for the next calls: none when they go unsigned.
    pub fn load(cfg: &AppConfig, how: Signing) -> Result<Option<Self>> {
        if how == Signing::Off {
            return Ok(None);
        }
        let path = secret_path(cfg);
        let mode = match fs::metadata(&path) {
            Ok(m) => m.permissions().mode(),
            Err(_) => bail!("There is no agent key yet. Make one with: llm agent identity new"),
        };
        if mode & 0o077 != 0 {
            bail!("Others can read {}. Run: chmod 600 {}", path.display(), path.display());
        }
        let agent = address(cfg).ok_or_else(|| anyhow!("Your public key isn't published yet: llm agent identity publish"))?;
        check_address(&agent)?;
        let jwk: Value = serde_json::from_str(&fs::read_to_string(&path)?).map_err(|_| anyhow!("{} is not a key", path.display()))?;
        let seed = jwk["d"].as_str().and_then(|d| B64.decode(d).ok()).and_then(|d| <[u8; 32]>::try_from(d).ok());
        let key = SigningKey::from_bytes(&seed.with_context(|| format!("{} is not a key", path.display()))?);
        let keyid = thumbprint(&B64.encode(key.verifying_key().as_bytes()));
        Ok(Some(Self { key, keyid, agent, bad: how == Signing::Bad }))
    }

    pub fn agent(&self) -> &str {
        &self.agent
    }

    /// The headers that sign this request: for this site, from this agent, with this body.
    pub fn headers(&self, url: &Url, body: &[u8]) -> Vec<(&'static str, String)> {
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        let authority = url.port().map_or(host.clone(), |p| format!("{host}:{p}"));
        let digest = format!("sha-256=:{}:", STANDARD.encode(Sha256::digest(body)));
        let mut nonce = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut nonce);
        let created = chrono::Utc::now().timestamp();
        let params = format!(
            r#"("@authority" "signature-agent";key="sig" "content-digest");created={created};expires={};keyid="{}";alg="ed25519";nonce="{}";tag="web-bot-auth""#,
            created + LIFE,
            self.keyid,
            B64.encode(nonce)
        );
        let base = format!(
            "\"@authority\": {authority}\n\"signature-agent\";key=\"sig\": \"{}\"\n\"content-digest\": {digest}\n\"@signature-params\": {params}",
            self.agent
        );
        let mut signature = self.key.sign(base.as_bytes()).to_bytes();
        if self.bad {
            signature[0] ^= 1;
        }
        vec![
            ("content-digest", digest),
            ("signature-agent", format!("sig=\"{}\"", self.agent)),
            ("signature-input", format!("sig={params}")),
            ("signature", format!("sig=:{}:", STANDARD.encode(signature))),
        ]
    }

    /// Whether the address really lists this key, read as a site reads it.
    pub async fn published(&self) -> Result<(), String> {
        let mut url = Url::parse(&self.agent).map_err(|e| e.to_string())?;
        if url.path() == "/" {
            url.set_path(WELL_KNOWN);
        }
        let http = reqwest::Client::builder()
            .user_agent("llama-cockpit/0.1")
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        let r = http.get(url.clone()).send().await.map_err(|_| format!("{url} can't be reached"))?;
        if r.status().is_redirection() {
            return Err(format!("{url} sends you on to another address: use that one"));
        }
        if r.status() != 200 {
            return Err(format!("{url} answers {}", r.status()));
        }
        let set: Value = r.text().await.ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        self.listed(&set).then_some(()).ok_or_else(|| format!("{url} does not list this key: publish the public file there"))
    }

    fn listed(&self, set: &Value) -> bool {
        let keys = set["keys"].as_array().into_iter().flatten();
        keys.filter_map(|k| k["x"].as_str()).any(|x| thumbprint(x) == self.keyid)
    }
}

/// What a site says of who called, in words: `_meta["<site>/identity"]` on its results.
pub fn read(result: &Value) -> Option<(bool, String)> {
    let id = result["_meta"].as_object()?.iter().find(|(k, _)| k.ends_with("/identity"))?.1;
    let word = |k: &str| crate::agent::clean(id[k].as_str().unwrap_or("?"));
    Some(match id["status"].as_str()? {
        "verified" => (true, format!("The site recognised this agent: {}", word("agent"))),
        "invalid" => (false, format!("The site refused the signature: {}", word("why"))),
        _ => (false, format!("The site could not check the signature: {}", word("why"))),
    })
}

/// What to do with a new key.
pub fn next_steps(cfg: &AppConfig) -> String {
    format!(
        "Publish {} at any https address that answers without a redirect, such as a public GitHub repository's or gist's \"Raw\" address. \
         Then say where it is: llm agent identity address https://…",
        public_path(cfg).display()
    )
}

// ----------------------------------------------------------------------------- the command line

pub async fn cmd_new(cfg: &AppConfig) -> Result<()> {
    if exists(cfg) {
        let too = if crate::github::is_published(cfg) { " Your gist gets the new one if you re-publish." } else { "" };
        let typed = crate::agent::ask_line(&format!("There is an agent key already. Replace it? Sites stop knowing the old one.{too} [y/N] "))?;
        if !matches!(typed.as_str(), "y" | "Y" | "yes") {
            println!("Kept.");
            return Ok(());
        }
    }
    let keyid = create(cfg)?;
    say(&format!("New agent key {keyid}"));
    println!("Next (choose one):");
    println!("  - Standalone URL: llm agent identity address https://<domain>/.well-known/http-message-signatures-directory");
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
    println!("Address:     {}", address(cfg).unwrap_or_else(|| "(not set: use `address URL` or `publish`)".into()));
    println!("Public file: {}", public_path(cfg).display());
    print!("{}", fs::read_to_string(public_path(cfg)).unwrap_or_default());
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
    let (client, _) = crate::agent::Client::connect(site, Some(signer)).await.map_err(|e| anyhow!(e))?;
    match client.identity {
        Some((true, words)) => say(&words),
        Some((false, words)) if bad && published.is_ok() => say(&format!("{words}. That is right: it was wrong on purpose.")),
        Some((false, words)) => bail!("{words}"),
        None => bail!("The site says nothing about who called."),
    }
    if bad {
        println!("It still answered, as it does to anyone.");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
