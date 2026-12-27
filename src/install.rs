use crate::api::ApiClient;
use crate::config::{
    AppConfig, CATALOG, DEFAULT_MODEL_FILE, DEFAULT_MODEL_URL, say, warn, write_config,
};
use crate::watch;
use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;
use futures_util::StreamExt;
use regex::Regex;
use reqwest::Client;
use reqwest::header::{ACCEPT, RANGE, USER_AGENT};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::net::{TcpStream, ToSocketAddrs};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tar::Archive;
use tokio::sync::oneshot;

fn http_client() -> Client {
    Client::builder()
        .user_agent("llama-cockpit/0.1")
        .build()
        .unwrap_or_else(|_| Client::new())
}

fn have(cmd: &str) -> bool {
    #[cfg(unix)]
    {
        Command::new("sh")
            .args(["-c", &format!("command -v {cmd} >/dev/null 2>&1")])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        Command::new("where")
            .arg(cmd)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

pub fn free_gb(path: &Path) -> u64 {
    #[cfg(unix)]
    {
        let c_path = std::ffi::CString::new(path.to_string_lossy().as_bytes()).ok();
        let Some(cp) = c_path else { return 0 };
        unsafe {
            let mut st: libc::statvfs = std::mem::zeroed();
            if libc::statvfs(cp.as_ptr(), &mut st) == 0 {
                let bytes = (st.f_bavail as u128) * (st.f_frsize as u128);
                return (bytes / (1024 * 1024 * 1024)) as u64;
            }
        }
        0
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        100
    }
}

fn is_root_user() -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::geteuid() == 0 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub fn avail_ram_gb() -> u64 {
    let Ok(txt) = fs::read_to_string("/proc/meminfo") else {
        return 0;
    };
    for line in txt.lines() {
        if let Some(rest) = line.strip_prefix("MemAvailable:") {
            let kb: u64 = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            return kb / 1_048_576;
        }
    }
    0
}

pub fn port_open(port: u16) -> bool {
    let addr = format!("127.0.0.1:{port}");
    addr.to_socket_addrs()
        .ok()
        .and_then(|mut it| it.next())
        .map(|sa| TcpStream::connect_timeout(&sa, Duration::from_millis(400)).is_ok())
        .unwrap_or(false)
}

pub fn lan_ip(cfg: &AppConfig) -> String {
    if cfg.listen_host != "0.0.0.0" {
        return cfg.listen_host.clone();
    }
    if let Ok(out) = Command::new("ip")
        .args(["-4", "route", "get", "1.1.1.1"])
        .output()
    {
        let s = String::from_utf8_lossy(&out.stdout);
        let parts: Vec<&str> = s.split_whitespace().collect();
        for w in parts.windows(2) {
            if w[0] == "src" {
                return w[1].to_string();
            }
        }
    }
    "127.0.0.1".to_string()
}

pub fn firewall_blocked_hint(cfg: &AppConfig) -> Option<String> {
    if cfg.listen_host != "0.0.0.0" || !have("firewall-cmd") {
        return None;
    }
    let running = Command::new("firewall-cmd")
        .arg("--state")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !running {
        return None;
    }
    let allowed = Command::new("firewall-cmd")
        .arg(format!("--query-port={}/tcp", cfg.port))
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !allowed {
        Some(format!(
            "sudo firewall-cmd --permanent --add-port={}/tcp && sudo firewall-cmd --reload",
            cfg.port
        ))
    } else {
        None
    }
}

fn firewall_hint(cfg: &AppConfig) {
    if let Some(cmd) = firewall_blocked_hint(cfg) {
        println!("    Other devices are blocked by the firewall. To allow them (once):");
        println!("      {cmd}");
    }
}

pub fn is_nvidia_uvm_loaded() -> bool {
    Command::new("lsmod")
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .any(|l| l.starts_with("nvidia_uvm "))
        })
        .unwrap_or(false)
}

pub fn gpu_on(cfg: &AppConfig) {
    if is_nvidia_uvm_loaded() {
        return;
    }
    let _ = Command::new("sudo")
        .args(["modprobe", "nvidia_uvm"])
        .status();
    if cfg.unload_nvidia_drm {
        let _ = Command::new("sudo")
            .args(["modprobe", "-r", "nvidia_drm", "nvidia_modeset"])
            .stderr(std::process::Stdio::null())
            .status();
    }
    let _ = Command::new("sudo")
        .args(["nvidia-modprobe", "-u", "-c=0"])
        .stderr(std::process::Stdio::null())
        .status();
}

#[derive(Debug, Clone)]
pub enum ProgressMsg {
    Log(String),
    Warn(String),
    Download {
        file: String,
        done_bytes: u64,
        total_bytes: Option<u64>,
        pct: Option<u8>,
        retry: Option<(u32, String)>,
    },
}

#[derive(Debug, Clone)]
pub struct StatusSnapshot {
    pub lcpp_tag: String,
    pub swap_tag: String,
    pub lcpp_installed: bool,
    pub swap_installed: bool,
    pub server_running: bool,
    pub lan_url: String,
    pub ui_url: String,
    pub api_key_on: bool,
    pub api_key_missing: bool,
    pub using_custom_config: bool,
    pub model_count: usize,
    pub default_model: String,
    pub disk_used: String,
    pub comfyui_detected: bool,
    pub firewall_hint: Option<String>,
    pub nvidia_uvm_loaded: bool,
}

pub fn gather_status(cfg: &AppConfig) -> StatusSnapshot {
    let lcpp_raw = fs::read_to_string(cfg.lcpp_dir.join(".tag"))
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let lcpp_installed = !lcpp_raw.is_empty() && cfg.lcpp_dir.join("llama-server").exists();
    let lcpp_tag = if lcpp_raw.is_empty() {
        "not installed".into()
    } else {
        lcpp_raw
    };

    let swap_raw = fs::read_to_string(cfg.bin_dir.join(".swap-tag"))
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let swap_installed = !swap_raw.is_empty() && cfg.bin_dir.join("llama-swap").exists();
    let swap_tag = if swap_raw.is_empty() {
        "not installed".into()
    } else {
        swap_raw
    };

    let model_count = cfg.read_installed_models().len();
    let server_running = port_open(cfg.port);
    let ip = lan_ip(cfg);
    let lan_url = format!("http://{ip}:{}", cfg.port);
    let ui_url = format!("{lan_url}/ui");
    let key_off = cfg.key_off();
    let has_key = cfg.api_key().is_some();
    let disk_used = Command::new("du")
        .args(["-sh", &cfg.llm_home.to_string_lossy()])
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .next()
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| "0".into());

    StatusSnapshot {
        lcpp_tag,
        swap_tag,
        lcpp_installed,
        swap_installed,
        server_running,
        lan_url,
        ui_url,
        api_key_on: !key_off && has_key,
        api_key_missing: !key_off && !has_key,
        using_custom_config: cfg.llm_home.join("config.custom.yaml").exists(),
        model_count,
        default_model: cfg.default_model(),
        disk_used,
        comfyui_detected: port_open(8188),
        firewall_hint: firewall_blocked_hint(cfg),
        nvidia_uvm_loaded: is_nvidia_uvm_loaded(),
    }
}

#[derive(Debug, Clone)]
pub struct DiagRelease {
    pub tag: String,
    pub prerelease: bool,
    pub total_assets: usize,
    pub linux_assets: Vec<String>,
}

pub async fn fetch_diag() -> Result<Vec<DiagRelease>> {
    let client = http_client();
    let releases: Value = client
        .get("https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=5")
        .header(ACCEPT, "application/vnd.github+json")
        .header(USER_AGENT, "llama-cockpit/0.1")
        .send()
        .await?
        .json()
        .await?;
    let mut out = Vec::new();
    if let Some(arr) = releases.as_array() {
        for r in arr {
            let tag = r
                .get("tag_name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let prerelease = r
                .get("prerelease")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let assets = r
                .get("assets")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let mut linux_assets = Vec::new();
            for a in &assets {
                let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if name.contains("ubuntu") || name.contains("linux") {
                    linux_assets.push(name.to_string());
                }
            }
            out.push(DiagRelease {
                tag,
                prerelease,
                total_assets: assets.len(),
                linux_assets,
            });
        }
    }
    Ok(out)
}

pub async fn send_with_hf_auth(
    url: &str,
    range: Option<u64>,
    hf_token: Option<&str>,
) -> Result<reqwest::Response> {
    let client = reqwest::Client::builder()
        .user_agent("llama-cockpit/0.1")
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(3600))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let mut current = reqwest::Url::parse(url)?;
    for _ in 0..10 {
        let mut req = client.get(current.clone());
        if let Some(tok) = hf_token {
            if crate::hf::is_hf_auth_host(&current) {
                req = req.bearer_auth(tok);
            }
        }
        if let Some(existing) = range {
            if existing > 0 {
                req = req.header(RANGE, format!("bytes={existing}-"));
            }
        }
        let resp = req.send().await?;
        if resp.status().is_redirection() {
            if let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            {
                current = current.join(loc)?;
                continue;
            }
        }
        return Ok(resp);
    }
    bail!("Too many redirects downloading {url}")
}

fn hf_http_error(status: u16, url: &str) -> Option<anyhow::Error> {
    match status {
        401 => Some(anyhow::anyhow!(
            "HTTP 401 Unauthorized from {url}. Run `llm hf login` (or set HF_TOKEN) to authenticate."
        )),
        403 => Some(anyhow::anyhow!(
            "HTTP 403 Forbidden (gated repo or license required) for {url}. Accept the model's license on Hugging Face and run `llm hf login`."
        )),
        429 => Some(anyhow::anyhow!(
            "HTTP 429 Too Many Requests from {url}. Run `llm hf login` to raise rate limits or retry later."
        )),
        _ => None,
    }
}

async fn resolve_hf_token_for(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if !crate::hf::is_hf_auth_host(&parsed) {
        return None;
    }
    let cfg = AppConfig::load().ok()?;
    crate::hf::resolve_token(&cfg).await
}

pub async fn download_resumable_progress(
    url: &str,
    dest: &Path,
    tx: &tokio::sync::mpsc::UnboundedSender<ProgressMsg>,
) -> Result<()> {
    let fname = dest
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    if dest.exists() && fs::metadata(dest).map(|m| m.len() > 0).unwrap_or(false) {
        let _ = tx.send(ProgressMsg::Log(format!("have {fname}")));
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let _ = tx.send(ProgressMsg::Log(format!("get  {fname}")));
    let part = PathBuf::from(format!("{}.part", dest.display()));
    let hf_token = resolve_hf_token_for(url).await;

    let mut attempt = 0u32;
    loop {
        attempt += 1;
        let existing = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        let resp = match send_with_hf_auth(url, Some(existing), hf_token.as_deref()).await {
            Ok(r) => r,
            Err(e) if attempt < 5 => {
                let msg = format!("Download error ({e}), retrying ({attempt}/5)...");
                let _ = tx.send(ProgressMsg::Download {
                    file: fname.clone(),
                    done_bytes: existing,
                    total_bytes: None,
                    pct: None,
                    retry: Some((attempt, msg.clone())),
                });
                let _ = tx.send(ProgressMsg::Warn(msg));
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
            Err(e) => return Err(e),
        };
        let status_code = resp.status().as_u16();
        if status_code == 416 {
            break;
        }
        if let Some(err) = hf_http_error(status_code, url) {
            return Err(err);
        }
        if !resp.status().is_success() {
            if attempt < 5 {
                let msg = format!("HTTP {}, retrying ({attempt}/5)...", resp.status());
                let _ = tx.send(ProgressMsg::Download {
                    file: fname.clone(),
                    done_bytes: existing,
                    total_bytes: None,
                    pct: None,
                    retry: Some((attempt, msg)),
                });
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
            bail!("HTTP {} downloading {url}", resp.status());
        }
        let append = resp.status().as_u16() == 206 && existing > 0;
        let total = resp
            .content_length()
            .map(|len| if append { existing + len } else { len });
        let mut file = if append {
            OpenOptions::new().append(true).open(&part)?
        } else {
            File::create(&part)?
        };
        let mut done = if append { existing } else { 0 };
        let mut stream = resp.bytes_stream();
        let mut last_pct = usize::MAX;
        let mut err_retry = None;
        while let Some(item) = stream.next().await {
            match item {
                Ok(chunk) => {
                    file.write_all(&chunk)?;
                    done += chunk.len() as u64;
                    let pct = total
                        .filter(|&x| x > 0)
                        .map(|t| ((done as f64 / t as f64) * 100.0).min(100.0) as u8);
                    let p_key = pct
                        .map(|p| p as usize)
                        .unwrap_or(done as usize / (1024 * 1024));
                    if p_key != last_pct {
                        last_pct = p_key;
                        let _ = tx.send(ProgressMsg::Download {
                            file: fname.clone(),
                            done_bytes: done,
                            total_bytes: total,
                            pct,
                            retry: None,
                        });
                    }
                }
                Err(e) => {
                    err_retry = Some(e);
                    break;
                }
            }
        }
        file.flush()?;
        if let Some(e) = err_retry {
            if attempt < 5 {
                let msg = format!("Stream interrupted ({e}), resuming ({attempt}/5)...");
                let _ = tx.send(ProgressMsg::Download {
                    file: fname.clone(),
                    done_bytes: done,
                    total_bytes: total,
                    pct: total
                        .filter(|&x| x > 0)
                        .map(|t| ((done as f64 / t as f64) * 100.0) as u8),
                    retry: Some((attempt, msg.clone())),
                });
                let _ = tx.send(ProgressMsg::Warn(msg));
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
            return Err(e.into());
        }
        break;
    }
    fs::rename(&part, dest)?;
    let _ = tx.send(ProgressMsg::Log(format!("done {fname}")));
    Ok(())
}

async fn latest_asset_silent(repo: &str, pattern: &str) -> Result<Option<(String, String)>> {
    let url = format!("https://api.github.com/repos/{repo}/releases?per_page=40");
    let client = http_client();
    let resp = client
        .get(&url)
        .header(ACCEPT, "application/vnd.github+json")
        .header(USER_AGENT, "llama-cockpit/0.1")
        .send()
        .await;
    let r = match resp {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => bail!(
            "GitHub returned HTTP {} for {repo} (rate limit of 60 requests/hr may be reached).",
            r.status()
        ),
        Err(e) => bail!("GitHub did not answer for {repo} ({e})."),
    };
    let releases: Value = r.json().await?;
    let rx = Regex::new(pattern)?;
    if let Some(arr) = releases.as_array() {
        for rel in arr {
            if rel.get("draft").and_then(|v| v.as_bool()).unwrap_or(false) {
                continue;
            }
            if let Some(assets) = rel.get("assets").and_then(|v| v.as_array()) {
                for a in assets {
                    let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    if rx.is_match(name) {
                        if let (Some(tag), Some(dl)) = (
                            rel.get("tag_name").and_then(|v| v.as_str()),
                            a.get("browser_download_url").and_then(|v| v.as_str()),
                        ) {
                            return Ok(Some((tag.to_string(), dl.to_string())));
                        }
                    }
                }
            }
        }
    }
    Ok(None)
}

pub async fn install_llamacpp_progress(
    cfg: &AppConfig,
    update: bool,
    tx: &tokio::sync::mpsc::UnboundedSender<ProgressMsg>,
) -> Result<()> {
    let tag_file = cfg.lcpp_dir.join(".tag");
    let cur = fs::read_to_string(&tag_file)
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if !cur.is_empty() && cfg.lcpp_dir.join("llama-server").exists() && !update {
        let _ = tx.send(ProgressMsg::Log(format!("llama.cpp {cur} (installed)")));
        return Ok(());
    }
    let Some((tag, url)) = latest_asset_silent(
        "ggml-org/llama.cpp",
        r"^llama-.*-bin-ubuntu-cuda-[0-9.]+-x64\.tar\.gz$",
    )
    .await?
    else {
        bail!("No llama.cpp CUDA build found in recent releases. Check Diag.");
    };
    if cur == tag {
        let _ = tx.send(ProgressMsg::Log(format!("llama.cpp {tag} (up to date)")));
        return Ok(());
    }
    let cudart = latest_asset_silent(
        "ggml-org/llama.cpp",
        r"^cudart-llama-.*-bin-ubuntu-cuda-[0-9.]+-x64\.tar\.gz$",
    )
    .await
    .ok()
    .flatten();
    let _ = tx.send(ProgressMsg::Log(format!(
        "Installing llama.cpp {tag} (CUDA build)"
    )));
    let tmp = temp_subdir("llm-lcpp")?;
    let llama_tgz = tmp.join("llama.tgz");
    download_resumable_progress(&url, &llama_tgz, tx).await?;
    let cudart_tgz = tmp.join("cudart.tgz");
    if let Some((_, curl_url)) = cudart {
        download_resumable_progress(&curl_url, &cudart_tgz, tx).await?;
    }
    let new_dir = PathBuf::from(format!("{}.new", cfg.lcpp_dir.display()));
    let _ = fs::remove_dir_all(&new_dir);
    fs::create_dir_all(&new_dir)?;
    unpack_tgz_strip1(&llama_tgz, &new_dir)?;
    if cudart_tgz.exists() {
        unpack_tgz_strip1(&cudart_tgz, &new_dir)?;
    }
    fs::write(new_dir.join(".tag"), format!("{tag}\n"))?;
    let _ = fs::remove_dir_all(&cfg.lcpp_dir);
    fs::rename(&new_dir, &cfg.lcpp_dir)?;
    let _ = fs::remove_dir_all(&tmp);
    let _ = tx.send(ProgressMsg::Log(format!("Installed llama.cpp {tag}")));
    Ok(())
}

pub async fn install_swap_progress(
    cfg: &AppConfig,
    update: bool,
    tx: &tokio::sync::mpsc::UnboundedSender<ProgressMsg>,
) -> Result<()> {
    let tag_file = cfg.bin_dir.join(".swap-tag");
    let cur = fs::read_to_string(&tag_file)
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let swap_bin = cfg.bin_dir.join("llama-swap");
    if !cur.is_empty() && swap_bin.exists() && !update {
        let _ = tx.send(ProgressMsg::Log(format!("llama-swap {cur} (installed)")));
        return Ok(());
    }
    let Some((tag, url)) =
        latest_asset_silent("mostlygeek/llama-swap", r"_linux_amd64\.tar\.gz$").await?
    else {
        bail!("Could not find llama-swap on GitHub.");
    };
    if cur == tag {
        let _ = tx.send(ProgressMsg::Log(format!("llama-swap {tag} (up to date)")));
        return Ok(());
    }
    let _ = tx.send(ProgressMsg::Log(format!("Installing llama-swap {tag}")));
    fs::create_dir_all(&cfg.bin_dir)?;
    let tmp = temp_subdir("llm-swap")?;
    let tgz = tmp.join("swap.tgz");
    download_resumable_progress(&url, &tgz, tx).await?;
    unpack_single_binary(&tgz, "llama-swap", &swap_bin)?;
    fs::write(&tag_file, format!("{tag}\n"))?;
    let _ = fs::remove_dir_all(&tmp);
    let _ = tx.send(ProgressMsg::Log(format!("Installed llama-swap {tag}")));
    Ok(())
}

pub async fn run_install_progress(
    cfg: &AppConfig,
    update: bool,
    tx: &tokio::sync::mpsc::UnboundedSender<ProgressMsg>,
) -> Result<String> {
    if update && port_open(cfg.port) {
        bail!("llama-swap is running. Stop it first, or use Start with --update.");
    }
    if is_root_user() {
        bail!("Run as your normal user.");
    }
    let gb = free_gb(&cfg.home_dir);
    if gb < 2 {
        bail!("Only {gb} GB free; llama.cpp + llama-swap need about 1 GB.");
    }
    fs::create_dir_all(&cfg.llm_home)?;
    fs::create_dir_all(&cfg.models_dir)?;
    install_llamacpp_progress(cfg, update, tx).await?;
    install_swap_progress(cfg, update, tx).await?;
    if !cfg.key_off() && cfg.api_key().is_none() {
        cfg.create_api_key()?;
        let _ = tx.send(ProgressMsg::Log(format!(
            "Created API key: {}",
            cfg.key_file.display()
        )));
    }
    let mut all = Vec::new();
    crate::config::walk_files(
        &cfg.models_dir,
        &["blobs", "manifests", "metadata"],
        &mut all,
    );
    let has_main = all
        .iter()
        .any(|(_, f)| f.ends_with(".gguf") && !f.to_lowercase().starts_with("mmproj"));
    if !has_main {
        let _ = tx.send(ProgressMsg::Log(
            "No models found: downloading Qwen3.5 4B, Q4_K_M (2.7 GB)".into(),
        ));
        download_resumable_progress(
            DEFAULT_MODEL_URL,
            &cfg.models_dir.join(DEFAULT_MODEL_FILE),
            tx,
        )
        .await?;
    }
    let def = write_config(cfg)?;
    let _ = tx.send(ProgressMsg::Log(format!("Default model: {def}")));

    // Check shared libs and devices without invoking sudo
    let server = cfg.lcpp_dir.join("llama-server");
    if let Ok(out) = Command::new("ldd").arg(&server).output() {
        let s = String::from_utf8_lossy(&out.stdout);
        let missing: Vec<&str> = s
            .lines()
            .filter(|l| l.contains("not found"))
            .filter_map(|l| l.split_whitespace().next())
            .collect();
        if !missing.is_empty() {
            bail!(
                "llama-server is missing system libraries: {}",
                missing.join(" ")
            );
        }
    }
    if !is_nvidia_uvm_loaded() {
        let _ = tx.send(ProgressMsg::Warn(
            "nvidia_uvm module is not loaded. Use Dashboard Start (which can suspend for sudo modprobe).".into(),
        ));
    } else if let Ok(out) = Command::new(&server).arg("--list-devices").output() {
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let cuda_lines: Vec<&str> = combined
            .lines()
            .filter(|l| l.to_lowercase().contains("cuda0"))
            .collect();
        if cuda_lines.is_empty() {
            let _ = tx.send(ProgressMsg::Warn(
                "llama.cpp did not report CUDA0 in --list-devices.".into(),
            ));
        } else {
            for line in cuda_lines {
                let _ = tx.send(ProgressMsg::Log(line.trim_start().to_string()));
            }
        }
    }
    Ok(if update {
        "Update complete.".into()
    } else {
        "Install complete. Ready to start server.".into()
    })
}

pub async fn add_model_progress(
    cfg: &AppConfig,
    catalog_name: &str,
    vision: bool,
    tx: &tokio::sync::mpsc::UnboundedSender<ProgressMsg>,
) -> Result<String> {
    let use_vision = vision || catalog_name == "glm-ocr";
    let Some(entry) = CATALOG.iter().find(|c| c.name == catalog_name) else {
        bail!("Unknown model '{catalog_name}'.");
    };
    let need_gb = entry
        .gb
        .split('.')
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(1)
        + 1;
    let free = free_gb(&cfg.home_dir);
    if free <= need_gb {
        bail!(
            "Only {free} GB free on disk; {} needs {} GB. Check Cleanup.",
            entry.name,
            entry.gb
        );
    }
    let avail = avail_ram_gb();
    if avail < entry.ram {
        let _ = tx.send(ProgressMsg::Warn(format!(
            "Only {avail} GB RAM free; {} runs best with {} GB free.",
            entry.name, entry.ram
        )));
    }
    let _ = tx.send(ProgressMsg::Log(format!(
        "Downloading {} ({} GB) -> {}",
        entry.file,
        entry.gb,
        cfg.models_dir.display()
    )));
    let model_url = format!(
        "https://huggingface.co/{}/resolve/main/{}",
        entry.repo, entry.file
    );
    download_resumable_progress(&model_url, &cfg.models_dir.join(entry.file), tx).await?;
    if use_vision {
        if entry.mmproj.is_empty() {
            bail!("{} has no image-reading part.", entry.name);
        }
        let _ = tx.send(ProgressMsg::Log(format!(
            "Downloading image part ({})",
            entry.mmproj
        )));
        let mmp_url = format!(
            "https://huggingface.co/{}/resolve/main/{}",
            entry.repo, entry.mmproj
        );
        download_resumable_progress(
            &mmp_url,
            &cfg.models_dir.join(format!("mmproj-{}", entry.file)),
            tx,
        )
        .await?;
    }
    write_config(cfg)?;
    let id = cfg
        .read_installed_models()
        .into_iter()
        .find(|(_, f, _)| f == entry.file)
        .map(|(i, _, _)| i)
        .unwrap_or_default();
    let low_f = entry.file.to_lowercase();
    if low_f.contains("embedding") || low_f.contains("reranker") {
        return Ok(format!(
            "Added '{id}' (search model). Restart server to load."
        ));
    }
    if !id.is_empty() {
        fs::write(cfg.default_model_path(), format!("{id}\n"))?;
    }
    Ok(format!(
        "Added '{id}' and set as default. Restart server to apply."
    ))
}

pub async fn download_mmproj_progress(
    cfg: &AppConfig,
    catalog_name: &str,
    tx: &tokio::sync::mpsc::UnboundedSender<ProgressMsg>,
) -> Result<String> {
    let Some(entry) = CATALOG.iter().find(|c| c.name == catalog_name) else {
        bail!("Unknown catalog model '{catalog_name}'.");
    };
    if entry.mmproj.is_empty() {
        bail!("{} has no image-reading part.", entry.name);
    }
    let _ = tx.send(ProgressMsg::Log(format!(
        "Downloading image part ({}) for {}",
        entry.mmproj, entry.name
    )));
    let mmp_url = format!(
        "https://huggingface.co/{}/resolve/main/{}",
        entry.repo, entry.mmproj
    );
    download_resumable_progress(
        &mmp_url,
        &cfg.models_dir.join(format!("mmproj-{}", entry.file)),
        tx,
    )
    .await?;
    write_config(cfg)?;
    Ok(format!(
        "Downloaded vision part for {}. Restart server to apply.",
        entry.name
    ))
}

async fn download_resumable(url: &str, dest: &Path) -> Result<()> {
    let fname = dest.file_name().unwrap_or_default().to_string_lossy();
    if dest.exists() && fs::metadata(dest).map(|m| m.len() > 0).unwrap_or(false) {
        println!("    have {fname}");
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    println!("    get  {fname}");
    let part = PathBuf::from(format!("{}.part", dest.display()));
    let hf_token = resolve_hf_token_for(url).await;

    let mut attempt = 0u32;
    loop {
        attempt += 1;
        let existing = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        let resp = match send_with_hf_auth(url, Some(existing), hf_token.as_deref()).await {
            Ok(r) => r,
            Err(e) if attempt < 5 => {
                warn(&format!("Download error ({e}), retrying ({attempt}/5)..."));
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
            Err(e) => return Err(e),
        };
        let status_code = resp.status().as_u16();
        if status_code == 416 {
            // Range already satisfied
            break;
        }
        if let Some(err) = hf_http_error(status_code, url) {
            return Err(err);
        }
        if !resp.status().is_success() {
            if attempt < 5 {
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
            bail!("HTTP {} downloading {url}", resp.status());
        }
        let append = resp.status().as_u16() == 206 && existing > 0;
        let total = resp
            .content_length()
            .map(|len| if append { existing + len } else { len });
        let mut file = if append {
            OpenOptions::new().append(true).open(&part)?
        } else {
            File::create(&part)?
        };
        let mut done = if append { existing } else { 0 };
        let mut stream = resp.bytes_stream();
        let mut last_pct = usize::MAX;
        let mut err_retry = None;
        while let Some(item) = stream.next().await {
            match item {
                Ok(chunk) => {
                    file.write_all(&chunk)?;
                    done += chunk.len() as u64;
                    if let Some(t) = total.filter(|&x| x > 0) {
                        let pct = ((done as f64 / t as f64) * 100.0) as usize;
                        if pct != last_pct {
                            last_pct = pct;
                            eprint!(
                                "\r    {pct:3}%  ({:.1} / {:.1} MB)",
                                done as f64 / 1e6,
                                t as f64 / 1e6
                            );
                            let _ = io::stderr().flush();
                        }
                    }
                }
                Err(e) => {
                    err_retry = Some(e);
                    break;
                }
            }
        }
        file.flush()?;
        if let Some(e) = err_retry {
            if attempt < 5 {
                eprintln!();
                warn(&format!(
                    "Stream interrupted ({e}), resuming ({attempt}/5)..."
                ));
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
            return Err(e.into());
        }
        eprintln!();
        break;
    }
    fs::rename(&part, dest)?;
    Ok(())
}

async fn latest_asset(repo: &str, pattern: &str) -> Option<(String, String)> {
    let url = format!("https://api.github.com/repos/{repo}/releases?per_page=40");
    let client = http_client();
    let resp = client
        .get(&url)
        .header(ACCEPT, "application/vnd.github+json")
        .header(USER_AGENT, "llama-cockpit/0.1")
        .send()
        .await
        .ok();
    let Some(r) = resp.filter(|r| r.status().is_success()) else {
        warn(&format!(
            "GitHub did not answer for {repo} (offline, or the hourly limit of 60 requests was reached: wait and retry)."
        ));
        return None;
    };
    let releases: Value = r.json().await.ok()?;
    let rx = Regex::new(pattern).ok()?;
    for rel in releases.as_array()? {
        if rel.get("draft").and_then(|v| v.as_bool()).unwrap_or(false) {
            continue;
        }
        if let Some(assets) = rel.get("assets").and_then(|v| v.as_array()) {
            for a in assets {
                let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if rx.is_match(name) {
                    let tag = rel.get("tag_name").and_then(|v| v.as_str())?.to_string();
                    let dl = a
                        .get("browser_download_url")
                        .and_then(|v| v.as_str())?
                        .to_string();
                    return Some((tag, dl));
                }
            }
        }
    }
    None
}

fn unpack_tgz_strip1(tgz: &Path, dest_dir: &Path) -> Result<()> {
    let file = File::open(tgz)?;
    let gz = GzDecoder::new(file);
    let mut archive = Archive::new(gz);
    for entry_res in archive.entries()? {
        let mut entry = entry_res?;
        let path = entry.path()?.into_owned();
        let mut comps = path.components();
        comps.next(); // strip first component
        let rel: PathBuf = comps
            .filter(|c| {
                !matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
            .collect();
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dest_dir.join(&rel);
        if entry.header().entry_type().is_dir() {
            fs::create_dir_all(&target)?;
        } else {
            if let Some(p) = target.parent() {
                fs::create_dir_all(p)?;
            }
            entry.unpack(&target)?;
        }
    }
    Ok(())
}

fn unpack_single_binary(tgz: &Path, bin_name: &str, dest_path: &Path) -> Result<()> {
    let file = File::open(tgz)?;
    let gz = GzDecoder::new(file);
    let mut archive = Archive::new(gz);
    for entry_res in archive.entries()? {
        let mut entry = entry_res?;
        let path = entry.path()?.into_owned();
        if path.file_name().and_then(|n| n.to_str()) == Some(bin_name) {
            if let Some(p) = dest_path.parent() {
                fs::create_dir_all(p)?;
            }
            entry.unpack(dest_path)?;
            #[cfg(unix)]
            fs::set_permissions(dest_path, fs::Permissions::from_mode(0o755))?;
            return Ok(());
        }
    }
    bail!(
        "Binary '{bin_name}' not found inside archive {}",
        tgz.display()
    );
}

fn temp_subdir(prefix: &str) -> Result<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub async fn install_llamacpp(cfg: &AppConfig, update: bool) -> Result<()> {
    let tag_file = cfg.lcpp_dir.join(".tag");
    let cur = fs::read_to_string(&tag_file)
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if !cur.is_empty() && cfg.lcpp_dir.join("llama-server").exists() && !update {
        println!("    llama.cpp {cur} (installed; update with: llm update)");
        return Ok(());
    }
    let Some((tag, url)) = latest_asset(
        "ggml-org/llama.cpp",
        r"^llama-.*-bin-ubuntu-cuda-[0-9.]+-x64\.tar\.gz$",
    )
    .await
    else {
        bail!(
            "No llama.cpp CUDA build found in the recent releases. Run: llm diag and open an issue with the output."
        );
    };
    if cur == tag {
        println!("    llama.cpp {tag} (up to date)");
        return Ok(());
    }
    let cudart = latest_asset(
        "ggml-org/llama.cpp",
        r"^cudart-llama-.*-bin-ubuntu-cuda-[0-9.]+-x64\.tar\.gz$",
    )
    .await;
    say(&format!("llama.cpp {tag} (CUDA build)"));
    let tmp = temp_subdir("llm-lcpp")?;
    let llama_tgz = tmp.join("llama.tgz");
    download_resumable(&url, &llama_tgz).await?;
    let cudart_tgz = tmp.join("cudart.tgz");
    if let Some((_, curl_url)) = cudart {
        download_resumable(&curl_url, &cudart_tgz).await?;
    }
    let new_dir = PathBuf::from(format!("{}.new", cfg.lcpp_dir.display()));
    let _ = fs::remove_dir_all(&new_dir);
    fs::create_dir_all(&new_dir)?;
    unpack_tgz_strip1(&llama_tgz, &new_dir)?;
    if cudart_tgz.exists() {
        unpack_tgz_strip1(&cudart_tgz, &new_dir)?;
    }
    fs::write(new_dir.join(".tag"), format!("{tag}\n"))?;
    let _ = fs::remove_dir_all(&cfg.lcpp_dir);
    fs::rename(&new_dir, &cfg.lcpp_dir)?;
    let _ = fs::remove_dir_all(&tmp);
    Ok(())
}

pub async fn install_swap(cfg: &AppConfig, update: bool) -> Result<()> {
    let tag_file = cfg.bin_dir.join(".swap-tag");
    let cur = fs::read_to_string(&tag_file)
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let swap_bin = cfg.bin_dir.join("llama-swap");
    if !cur.is_empty() && swap_bin.exists() && !update {
        println!("    llama-swap {cur} (installed; update with: llm update)");
        return Ok(());
    }
    let Some((tag, url)) = latest_asset("mostlygeek/llama-swap", r"_linux_amd64\.tar\.gz$").await
    else {
        bail!("Could not find llama-swap on GitHub.");
    };
    if cur == tag {
        println!("    llama-swap {tag} (up to date)");
        return Ok(());
    }
    say(&format!("llama-swap {tag}"));
    fs::create_dir_all(&cfg.bin_dir)?;
    let tmp = temp_subdir("llm-swap")?;
    let tgz = tmp.join("swap.tgz");
    download_resumable(&url, &tgz).await?;
    unpack_single_binary(&tgz, "llama-swap", &swap_bin)?;
    fs::write(&tag_file, format!("{tag}\n"))?;
    let _ = fs::remove_dir_all(&tmp);
    Ok(())
}

fn check_runs(cfg: &AppConfig) -> Result<()> {
    let server = cfg.lcpp_dir.join("llama-server");
    if let Ok(out) = Command::new("ldd").arg(&server).output() {
        let s = String::from_utf8_lossy(&out.stdout);
        let missing: Vec<&str> = s
            .lines()
            .filter(|l| l.contains("not found"))
            .filter_map(|l| l.split_whitespace().next())
            .collect();
        if !missing.is_empty() {
            bail!(
                "llama-server is missing system libraries: {} (check your system libraries / CUDA installation)",
                missing.join(" ")
            );
        }
    }
    gpu_on(cfg);
    let out = Command::new(&server).arg("--list-devices").output()?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let cuda_lines: Vec<&str> = combined
        .lines()
        .filter(|l| l.to_lowercase().contains("cuda0"))
        .collect();
    if cuda_lines.is_empty() {
        for line in combined
            .lines()
            .rev()
            .take(5)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            eprintln!("{line}");
        }
        bail!("llama.cpp does not see the NVIDIA GPU (see above).");
    }
    for line in cuda_lines {
        println!("    {}", line.trim_start());
    }
    Ok(())
}

pub async fn cmd_install(cfg: &AppConfig, update: bool) -> Result<()> {
    if update && port_open(cfg.port) {
        bail!(
            "llama-swap is running. Stop it (Ctrl+C in its terminal) first, or use: llm start --update"
        );
    }
    if is_root_user() {
        bail!("Run as your normal user.");
    }
    let gb = free_gb(&cfg.home_dir);
    if gb < 2 {
        bail!("Only {gb} GB free; llama.cpp + llama-swap need about 1 GB.");
    }
    fs::create_dir_all(&cfg.llm_home)?;
    fs::create_dir_all(&cfg.models_dir)?;
    install_llamacpp(cfg, update).await?;
    install_swap(cfg, update).await?;
    if !cfg.key_off() && cfg.api_key().is_none() {
        cfg.create_api_key()?;
        say(&format!(
            "Created an API key for network access: {}",
            cfg.key_file.display()
        ));
    }
    say(&format!("Models in {}", cfg.models_dir.display()));
    let mut all = Vec::new();
    crate::config::walk_files(
        &cfg.models_dir,
        &["blobs", "manifests", "metadata"],
        &mut all,
    );
    let has_main = all
        .iter()
        .any(|(_, f)| f.ends_with(".gguf") && !f.to_lowercase().starts_with("mmproj"));
    if !has_main {
        say("No models found: downloading Qwen3.5 4B, Q4_K_M (2.7 GB)");
        download_resumable(DEFAULT_MODEL_URL, &cfg.models_dir.join(DEFAULT_MODEL_FILE)).await?;
    }
    let def = write_config(cfg)?;
    for (id, _, _) in cfg.read_installed_models() {
        println!("    {id}");
    }
    say(&format!(
        "Default model for analyze/chat: {def}   (change with: llm default NAME)"
    ));
    say("Checking the GPU");
    check_runs(cfg)?;
    let ip = lan_ip(cfg);
    println!();
    println!("Ready.");
    println!("  Start the server (leave it open):   llm start");
    println!("  In another terminal:");
    println!("    Analyse an article:   llm analyze ~/news/article.txt");
    println!("                          llm analyze https://example.com/some-article --lang ja");
    println!("    Chat:                 llm chat");
    println!("    Live overview:        llm monitor");
    println!("  Recommended models:     llm add     (then measure with: llm bench)");
    println!("  Web page (models, logs): http://{ip}:{}/ui", cfg.port);
    println!(
        "  Any OpenAI-compatible app: base URL http://{ip}:{}/v1, model = a name from 'llm models',",
        cfg.port
    );
    println!(
        "                             API key = the contents of {}",
        cfg.key_file.display()
    );
    println!("    (Qwen3.5 models also have a \":fast\" name with thinking off)");
    Ok(())
}

pub async fn cmd_start(cfg: &AppConfig, update: bool) -> Result<()> {
    if update {
        say("Checking for newer builds");
        if let Err(e) = install_llamacpp(cfg, true).await {
            warn(&format!(
                "Could not update llama.cpp ({e}); starting with the installed build."
            ));
        }
        if let Err(e) = install_swap(cfg, true).await {
            warn(&format!(
                "Could not update llama-swap ({e}); starting with the installed version."
            ));
        }
    }
    let swap_bin = cfg.bin_dir.join("llama-swap");
    if !swap_bin.exists() {
        bail!("Not installed yet. Run: llm install");
    }
    write_config(cfg)?;
    if port_open(8188) {
        warn(
            "ComfyUI appears to be running on port 8188 and may use most of the GPU memory. Stop it first if needed.",
        );
    }
    gpu_on(cfg);
    let ip = lan_ip(cfg);
    say(&format!(
        "llama-swap on http://{ip}:{} (this PC: http://127.0.0.1:{}). Models load on first request.",
        cfg.port, cfg.port
    ));
    if cfg.key_off() || cfg.api_key().is_none() {
        warn(
            "No API key: anyone on your network can use this server. (Turn the key on with: llm key on)",
        );
    } else if let Some(k) = cfg.api_key() {
        println!("    API key: {k}   (other apps send it as: Authorization: Bearer <key>)");
    }
    firewall_hint(cfg);
    println!("    Ctrl+C to stop.");
    if cfg.llm_home.join("config.custom.yaml").exists() {
        say("Using your config.custom.yaml");
    }

    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let api = ApiClient::new(cfg, None);
    let watch_task = tokio::spawn(async move {
        watch::run_watch_until(api, stop_rx).await;
    });

    let active = cfg.active_config_path();
    let mut child = tokio::process::Command::new(&swap_bin)
        .args([
            "--config",
            &active.to_string_lossy(),
            "--listen",
            &cfg.listen_addr,
        ])
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("Failed to launch {}", swap_bin.display()))?;

    tokio::select! {
        res = child.wait() => {
            let status = res?;
            let _ = stop_tx.send(());
            let _ = watch_task.await;
            if !status.success() {
                std::process::exit(status.code().unwrap_or(1));
            }
        }
        _ = tokio::signal::ctrl_c() => {
            #[cfg(unix)]
            if let Some(pid) = child.id() {
                unsafe { libc::kill(pid as i32, libc::SIGTERM); }
            }
            let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
            let _ = child.kill().await;
            let _ = stop_tx.send(());
            let _ = watch_task.await;
        }
    }
    Ok(())
}

pub async fn cmd_add(cfg: &AppConfig, name: Option<&str>, vision: bool) -> Result<()> {
    let Some(want) = name else {
        println!(
            "Models you can add (add --vision to also get the image-reading part, where one exists):"
        );
        for c in CATALOG {
            let vis_hint = if c.mmproj.is_empty() {
                ""
            } else {
                " [--vision]"
            };
            println!("  {:<19} {:>5} GB  {}{}", c.name, c.gb, c.what, vis_hint);
        }
        println!("Usage: llm add NAME [--vision]");
        return Ok(());
    };
    let use_vision = vision || want == "glm-ocr";
    let Some(entry) = CATALOG.iter().find(|c| c.name == want) else {
        bail!("Unknown model '{want}'. See: llm add");
    };
    let need_gb = entry
        .gb
        .split('.')
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(1)
        + 1;
    let free = free_gb(&cfg.home_dir);
    if free <= need_gb {
        bail!(
            "Only {free} GB free on disk; {} needs {} GB. Try: llm cleanup",
            entry.name,
            entry.gb
        );
    }
    let avail = avail_ram_gb();
    if avail < entry.ram {
        warn(&format!(
            "Only {avail} GB of RAM is available right now; {} runs best with {} GB free.",
            entry.name, entry.ram
        ));
        warn(
            "It will still work, but slower (parts are read from disk). Close big apps before using it.",
        );
    }
    say(&format!(
        "Downloading {} ({} GB) -> {}",
        entry.file,
        entry.gb,
        cfg.models_dir.display()
    ));
    let model_url = format!(
        "https://huggingface.co/{}/resolve/main/{}",
        entry.repo, entry.file
    );
    download_resumable(&model_url, &cfg.models_dir.join(entry.file)).await?;
    if use_vision {
        if entry.mmproj.is_empty() {
            bail!("{} has no image-reading part.", entry.name);
        }
        say(&format!(
            "Downloading the image-reading part ({})",
            entry.mmproj
        ));
        let mmp_url = format!(
            "https://huggingface.co/{}/resolve/main/{}",
            entry.repo, entry.mmproj
        );
        download_resumable(
            &mmp_url,
            &cfg.models_dir.join(format!("mmproj-{}", entry.file)),
        )
        .await?;
    }
    write_config(cfg)?;
    let id = cfg
        .read_installed_models()
        .into_iter()
        .find(|(_, f, _)| f == entry.file)
        .map(|(i, _, _)| i)
        .unwrap_or_default();
    let low_f = entry.file.to_lowercase();
    if low_f.contains("embedding") || low_f.contains("reranker") {
        say(&format!(
            "Added as '{id}' (a search model: apps call it at /v1/embeddings or /v1/rerank). Restart 'llm start'."
        ));
        return Ok(());
    }
    if !id.is_empty() {
        fs::write(cfg.default_model_path(), format!("{id}\n"))?;
    }
    say(&format!(
        "Added as '{id}' and set as the default. Restart 'llm start', then try: llm bench"
    ));
    Ok(())
}

pub fn cmd_status(cfg: &AppConfig) -> Result<()> {
    let lcpp_tag = fs::read_to_string(cfg.lcpp_dir.join(".tag"))
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "not installed".into());
    let swap_tag = fs::read_to_string(cfg.bin_dir.join(".swap-tag"))
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "not installed".into());
    let count = cfg.read_installed_models().len();
    let server = if port_open(cfg.port) {
        format!("running on http://{}:{}", lan_ip(cfg), cfg.port)
    } else {
        "stopped".into()
    };
    let disk = Command::new("du")
        .args(["-sh", &cfg.llm_home.to_string_lossy()])
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .next()
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| "0".into());
    println!("llama.cpp:   {lcpp_tag}");
    println!("llama-swap:  {swap_tag}");
    println!("Models dir:  {} ({count} models)", cfg.models_dir.display());
    println!("Default:     {}", cfg.default_model());
    println!("Server:      {server}");
    println!("Disk used:   {disk}");
    Ok(())
}

pub async fn cmd_diag() -> Result<()> {
    let client = http_client();
    let releases: Value = client
        .get("https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=5")
        .header(ACCEPT, "application/vnd.github+json")
        .header(USER_AGENT, "llama-cockpit/0.1")
        .send()
        .await?
        .json()
        .await?;
    if let Some(arr) = releases.as_array() {
        for r in arr {
            let tag = r.get("tag_name").and_then(|v| v.as_str()).unwrap_or("");
            let pre = if r
                .get("prerelease")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                "prerelease"
            } else {
                ""
            };
            let assets = r
                .get("assets")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            println!("{tag} {pre} {} assets", assets.len());
            for a in assets {
                let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if name.contains("ubuntu") || name.contains("linux") {
                    println!("    {name}");
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Hugging Face Hub GGUF Search & Auto-Vision Download
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct HfRepo {
    pub id: String,
    pub downloads: u64,
    pub has_vision_tag: bool,
}

#[derive(Debug, Clone)]
pub struct HfFile {
    pub path: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct HfRepoFiles {
    pub repo_id: String,
    pub ggufs: Vec<HfFile>,
    pub best_mmproj: Option<HfFile>,
}

fn encode_query_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub async fn search_hf_gguf(query: &str) -> Result<Vec<HfRepo>> {
    let q = encode_query_component(query.trim());
    let url = format!(
        "https://huggingface.co/api/models?search={q}&filter=gguf&sort=downloads&direction=-1&limit=25"
    );
    let hf_token = resolve_hf_token_for(&url).await;
    let resp = send_with_hf_auth(&url, None, hf_token.as_deref()).await?;
    if let Some(err) = hf_http_error(resp.status().as_u16(), &url) {
        return Err(err);
    }
    if !resp.status().is_success() {
        bail!("Hugging Face search returned HTTP {}", resp.status());
    }
    let arr: Vec<Value> = resp.json().await?;
    let mut repos = Vec::new();
    for item in arr {
        let Some(id) = item["id"].as_str().or_else(|| item["modelId"].as_str()) else {
            continue;
        };
        let downloads = item["downloads"].as_u64().unwrap_or(0);
        let has_vision_tag = item["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|t| {
                let tl = t.to_ascii_lowercase();
                tl.contains("vision")
                    || tl.contains("image-text-to-text")
                    || tl.contains("multimodal")
            });
        repos.push(HfRepo {
            id: id.to_string(),
            downloads,
            has_vision_tag,
        });
    }
    Ok(repos)
}

pub fn parse_hf_repo_files(repo_id: &str, entries: &[Value]) -> HfRepoFiles {
    let mut ggufs = Vec::new();
    let mut mmprojs = Vec::new();

    for entry in entries {
        if entry["type"].as_str() != Some("file") {
            continue;
        }
        let Some(path) = entry["path"].as_str() else {
            continue;
        };
        let lower = path.to_ascii_lowercase();
        if !lower.ends_with(".gguf") {
            continue;
        }
        let size_bytes = entry["size"].as_u64().unwrap_or(0);
        let file = HfFile {
            path: path.to_string(),
            size_bytes,
        };
        let base = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
        if base.contains("mmproj") {
            mmprojs.push(file);
        } else {
            ggufs.push(file);
        }
    }

    let quant_rank = |p: &str| -> u8 {
        let l = p.to_ascii_lowercase();
        if l.contains("q4_k_m") {
            0
        } else if l.contains("q4_k_s") {
            1
        } else if l.contains("q5_k_m") {
            2
        } else if l.contains("q8_0") {
            3
        } else if l.contains("q6_k") {
            4
        } else {
            5
        }
    };
    ggufs.sort_by(|a, b| {
        quant_rank(&a.path)
            .cmp(&quant_rank(&b.path))
            .then(a.path.cmp(&b.path))
    });

    let mmproj_rank = |p: &str| -> u8 {
        let l = p.to_ascii_lowercase();
        if l.contains("q8_0") {
            0
        } else if l.contains("f16") {
            1
        } else if l.contains("bf16") {
            2
        } else if l.contains("f32") {
            3
        } else {
            4
        }
    };
    mmprojs.sort_by(|a, b| {
        mmproj_rank(&a.path)
            .cmp(&mmproj_rank(&b.path))
            .then(a.path.cmp(&b.path))
    });

    HfRepoFiles {
        repo_id: repo_id.to_string(),
        ggufs,
        best_mmproj: mmprojs.into_iter().next(),
    }
}

pub async fn fetch_hf_repo_files(repo_id: &str) -> Result<HfRepoFiles> {
    let url = format!("https://huggingface.co/api/models/{repo_id}/tree/main");
    let hf_token = resolve_hf_token_for(&url).await;
    let resp = send_with_hf_auth(&url, None, hf_token.as_deref()).await?;
    if let Some(err) = hf_http_error(resp.status().as_u16(), &url) {
        return Err(err);
    }
    if !resp.status().is_success() {
        bail!(
            "Hugging Face repo '{repo_id}' returned HTTP {}",
            resp.status()
        );
    }
    let entries: Vec<Value> = resp.json().await?;
    Ok(parse_hf_repo_files(repo_id, &entries))
}

pub async fn download_hf_model_progress(
    cfg: &AppConfig,
    repo_id: &str,
    gguf_path: &str,
    mmproj_path: Option<&str>,
    tx: &tokio::sync::mpsc::UnboundedSender<ProgressMsg>,
) -> Result<String> {
    let fname = gguf_path.rsplit('/').next().unwrap_or(gguf_path);
    let url = format!("https://huggingface.co/{repo_id}/resolve/main/{gguf_path}");
    let _ = tx.send(ProgressMsg::Log(format!(
        "Downloading {repo_id}/{gguf_path}"
    )));
    download_resumable_progress(&url, &cfg.models_dir.join(fname), tx).await?;

    let mut note = String::new();
    if let Some(mmp) = mmproj_path {
        let mmp_url = format!("https://huggingface.co/{repo_id}/resolve/main/{mmp}");
        let mmp_dest = cfg.models_dir.join(format!("mmproj-{fname}"));
        let _ = tx.send(ProgressMsg::Log(format!(
            "Auto-downloading vision projector {mmp}"
        )));
        download_resumable_progress(&mmp_url, &mmp_dest, tx).await?;
        note = " (+ vision mmproj)".into();
    }

    write_config(cfg)?;
    Ok(format!(
        "Downloaded {fname}{note}. Ready in Installed models."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_parse_hf_repo_files_auto_selects_mmproj_and_q4() {
        let entries = vec![
            json!({"type": "file", "path": "README.md", "size": 1000}),
            json!({"type": "file", "path": "Qwen3.5-4B-Q8_0.gguf", "size": 4_500_000_000u64}),
            json!({"type": "file", "path": "Qwen3.5-4B-Q4_K_M.gguf", "size": 2_700_000_000u64}),
            json!({"type": "file", "path": "mmproj-F16.gguf", "size": 800_000_000u64}),
            json!({"type": "file", "path": "mmproj-Q8_0.gguf", "size": 450_000_000u64}),
        ];
        let parsed = parse_hf_repo_files("unsloth/Qwen3.5-4B-GGUF", &entries);
        assert_eq!(parsed.ggufs.len(), 2);
        assert_eq!(parsed.ggufs[0].path, "Qwen3.5-4B-Q4_K_M.gguf");
        assert_eq!(parsed.best_mmproj.unwrap().path, "mmproj-Q8_0.gguf");
    }

    #[tokio::test]
    async fn test_hf_redirect_strips_bearer_token_and_surfaces_401_403_429() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // CDN server (different origin) that must NOT receive Authorization header
        let cdn = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cdn_addr = cdn.local_addr().unwrap();
        let cdn_saw_auth = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cdn_saw_auth_c = cdn_saw_auth.clone();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = cdn.accept().await {
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                if req.contains("authorization:") {
                    cdn_saw_auth_c.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                let body = "ok-cdn";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        // HF origin server that expects Bearer token and redirects to CDN
        let hf_srv = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hf_addr = hf_srv.local_addr().unwrap();
        let hf_url = format!("http://{hf_addr}");
        // SAFETY: test-only env var for the mock HF endpoint; no concurrent readers in this test.
        unsafe {
            std::env::set_var("LLM_TEST_HF", &hf_url);
        }

        let hf_saw_auth = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hf_saw_auth_c = hf_saw_auth.clone();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = hf_srv.accept().await {
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                if req.contains("authorization: bearer hf_secret_test") {
                    hf_saw_auth_c.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nlocation: http://{cdn_addr}/blob\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });

        let resp = send_with_hf_auth(
            &format!("{hf_url}/resolve/main/model.gguf"),
            None,
            Some("hf_secret_test"),
        )
        .await
        .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        assert!(hf_saw_auth.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!cdn_saw_auth.load(std::sync::atomic::Ordering::SeqCst));

        assert!(
            hf_http_error(401, "https://huggingface.co/x")
                .unwrap()
                .to_string()
                .contains("llm hf login")
        );
        assert!(
            hf_http_error(403, "https://huggingface.co/x")
                .unwrap()
                .to_string()
                .contains("license")
        );
        assert!(
            hf_http_error(429, "https://huggingface.co/x")
                .unwrap()
                .to_string()
                .contains("rate limits")
        );
    }
}
