use anyhow::{Context, Result};
use rand::RngCore;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::IsTerminal;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub const DEFAULT_MODEL_FILE: &str = "Qwen3.5-4B-Q4_K_M.gguf";
pub const DEFAULT_MODEL_URL: &str =
    "https://huggingface.co/unsloth/Qwen3.5-4B-GGUF/resolve/main/Qwen3.5-4B-Q4_K_M.gguf";

#[derive(Debug, Clone, Copy)]
pub struct CatalogEntry {
    pub name: &'static str,
    pub file: &'static str,
    pub repo: &'static str,
    pub gb: &'static str,
    pub ram: u64,
    pub what: &'static str,
    pub mmproj: &'static str,
}

pub const CATALOG: &[CatalogEntry] = &[
    CatalogEntry {
        name: "qwen3.5-0.8b",
        file: "Qwen3.5-0.8B-Q4_K_M.gguf",
        repo: "unsloth/Qwen3.5-0.8B-GGUF",
        gb: "0.6",
        ram: 1,
        what: "fastest (100+ tok/s): simple chat and short translations only",
        mmproj: "mmproj-F16.gguf",
    },
    CatalogEntry {
        name: "qwen3.5-2b",
        file: "Qwen3.5-2B-Q4_K_M.gguf",
        repo: "unsloth/Qwen3.5-2B-GGUF",
        gb: "1.3",
        ram: 1,
        what: "very fast (~70 tok/s): everyday chat, translation; with --vision: fast image reading",
        mmproj: "mmproj-F16.gguf",
    },
    CatalogEntry {
        name: "qwen3.5-4b",
        file: "Qwen3.5-4B-Q4_K_M.gguf",
        repo: "unsloth/Qwen3.5-4B-GGUF",
        gb: "2.7",
        ram: 1,
        what: "fast (~40 tok/s): fits fully on a 4 GB GPU",
        mmproj: "mmproj-F16.gguf",
    },
    CatalogEntry {
        name: "qwen3.5-9b",
        file: "Qwen_Qwen3.5-9B-Q4_K_M.gguf",
        repo: "bartowski/Qwen_Qwen3.5-9B-GGUF",
        gb: "6.2",
        ram: 7,
        what: "math and physics step by step, teaching, light coding (~8 tok/s)",
        mmproj: "mmproj-Qwen_Qwen3.5-9B-f16.gguf",
    },
    CatalogEntry {
        name: "qwen3.5-35b",
        file: "Qwen3.5-35B-A3B-UD-Q3_K_XL.gguf",
        repo: "unsloth/Qwen3.5-35B-A3B-GGUF",
        gb: "16.6",
        ram: 18,
        what: "TIGHT: MoE, stronger Japanese and tool use (~18 tok/s)",
        mmproj: "mmproj-F16.gguf",
    },
    CatalogEntry {
        name: "qwen3.6-35b",
        file: "Qwen3.6-35B-A3B-UD-IQ3_XXS.gguf",
        repo: "unsloth/Qwen3.6-35B-A3B-GGUF",
        gb: "13.2",
        ram: 14,
        what: "deep: 35B MoE, experts in RAM (~20 tok/s)",
        mmproj: "mmproj-F16.gguf",
    },
    CatalogEntry {
        name: "qwen3.6-35b-q4",
        file: "Qwen3.6-35B-A3B-UD-IQ4_XS.gguf",
        repo: "unsloth/Qwen3.6-35B-A3B-GGUF",
        gb: "17.7",
        ram: 19,
        what: "TIGHT: deep, higher quality: needs more free RAM (~16 tok/s)",
        mmproj: "mmproj-F16.gguf",
    },
    CatalogEntry {
        name: "gemma4-e2b",
        file: "gemma-4-E2B-it-Q4_K_M.gguf",
        repo: "unsloth/gemma-4-E2B-it-GGUF",
        gb: "3.1",
        ram: 2,
        what: "Google, fast (~30 tok/s), 140+ languages; with --vision: images",
        mmproj: "mmproj-F16.gguf",
    },
    CatalogEntry {
        name: "gemma4-e4b",
        file: "google_gemma-4-E4B-it-Q4_K_M.gguf",
        repo: "bartowski/google_gemma-4-E4B-it-GGUF",
        gb: "5.4",
        ram: 6,
        what: "Google, small chat that reads images (~10 tok/s)",
        mmproj: "mmproj-google_gemma-4-E4B-it-f16.gguf",
    },
    CatalogEntry {
        name: "gemma4-26b",
        file: "gemma-4-26B-A4B-it-UD-IQ4_XS.gguf",
        repo: "unsloth/gemma-4-26B-A4B-it-GGUF",
        gb: "13.6",
        ram: 15,
        what: "Google MoE (3.8B active): second opinion next to Qwen3.6, ~12-20 tok/s",
        mmproj: "mmproj-F16.gguf",
    },
    CatalogEntry {
        name: "gemma4-26b-qat",
        file: "gemma-4-26B_q4_0-it.gguf",
        repo: "google/gemma-4-26B-A4B-it-qat-q4_0-gguf",
        gb: "14.4",
        ram: 16,
        what: "Google's own quantization-aware Q4_0 of Gemma 4 26B (~12 tok/s)",
        mmproj: "gemma-4-26B-it-mmproj.gguf",
    },
    CatalogEntry {
        name: "gpt-oss-20b",
        file: "gpt-oss-20b-MXFP4.gguf",
        repo: "ggml-org/gpt-oss-20b-GGUF",
        gb: "12.1",
        ram: 13,
        what: "OpenAI MoE: reasoning, coding and tool use (~18 tok/s)",
        mmproj: "",
    },
    CatalogEntry {
        name: "qwen3-coder-30b",
        file: "Qwen3-Coder-30B-A3B-Instruct-Q3_K_M.gguf",
        repo: "unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF",
        gb: "14.7",
        ram: 16,
        what: "TIGHT: coding help and agent-style coding, MoE (~18 tok/s)",
        mmproj: "",
    },
    CatalogEntry {
        name: "devstral-24b",
        file: "mistralai_Devstral-Small-2-24B-Instruct-2512-Q4_K_M.gguf",
        repo: "bartowski/mistralai_Devstral-Small-2-24B-Instruct-2512-GGUF",
        gb: "14.3",
        ram: 15,
        what: "coding agent for real projects; dense 24B, slow (~3 tok/s)",
        mmproj: "",
    },
    CatalogEntry {
        name: "phi4-reasoning",
        file: "microsoft_Phi-4-reasoning-plus-Q4_K_M.gguf",
        repo: "bartowski/microsoft_Phi-4-reasoning-plus-GGUF",
        gb: "9.1",
        ram: 10,
        what: "hard math and logic problems; dense 15B (~4 tok/s)",
        mmproj: "",
    },
    CatalogEntry {
        name: "hy-mt2-1.8b",
        file: "Hy-MT2-1.8B-Q4_K_M.gguf",
        repo: "tencent/Hy-MT2-1.8B-GGUF",
        gb: "1.2",
        ram: 1,
        what: "translation specialist (Tencent, 33+ languages, Apache-2.0), fast like plamo",
        mmproj: "",
    },
    CatalogEntry {
        name: "hy-mt2-7b",
        file: "Hy-MT2-7B-Q4_K_M.gguf",
        repo: "tencent/Hy-MT2-7B-GGUF",
        gb: "4.6",
        ram: 5,
        what: "translation, 30+ languages, better than 1.8B (~12 tok/s)",
        mmproj: "",
    },
    CatalogEntry {
        name: "hy-mt2-30b",
        file: "Hy-MT2-30B-A3B-Q4_K_M.gguf",
        repo: "tencent/Hy-MT2-30B-A3B-GGUF",
        gb: "18.2",
        ram: 19,
        what: "TIGHT: highest-quality Hy-MT2 translation, MoE (~15 tok/s)",
        mmproj: "",
    },
    CatalogEntry {
        name: "plamo3-2b",
        file: "plamo-3-translate-2b-Q4_K_M.gguf",
        repo: "pfnet/plamo-3-translate-2b-GGUF",
        gb: "1.8",
        ram: 2,
        what: "Japanese-English and other translation, fast (~50 tok/s)",
        mmproj: "",
    },
    CatalogEntry {
        name: "plamo3-8b",
        file: "plamo-3-translate-8b-Q4_K_M.gguf",
        repo: "pfnet/plamo-3-translate-8b-GGUF",
        gb: "5.3",
        ram: 6,
        what: "best-quality local Japanese translation (~10 tok/s)",
        mmproj: "",
    },
    CatalogEntry {
        name: "swallow-8b",
        file: "Qwen3-Swallow-8B-RL-v0.2-Q4_K_M.gguf",
        repo: "mmnga-o/Qwen3-Swallow-8B-RL-v0.2-gguf",
        gb: "5.0",
        ram: 6,
        what: "Japanese explanations, dictionary-style use, Japanese-English (~10 tok/s)",
        mmproj: "",
    },
    CatalogEntry {
        name: "swallow-30b",
        file: "Qwen3-Swallow-30B-A3B-RL-v0.2-Q3_K_M.gguf",
        repo: "mmnga-o/Qwen3-Swallow-30B-A3B-RL-v0.2-gguf",
        gb: "14.7",
        ram: 16,
        what: "TIGHT: stronger Japanese answers, MoE (~15 tok/s)",
        mmproj: "",
    },
    CatalogEntry {
        name: "glm-ocr",
        file: "GLM-OCR-Q8_0.gguf",
        repo: "ggml-org/GLM-OCR-GGUF",
        gb: "1.0",
        ram: 1,
        what: "photos of math and tables to LaTeX and text (add with --vision)",
        mmproj: "mmproj-GLM-OCR-Q8_0.gguf",
    },
    CatalogEntry {
        name: "qwen3-embed",
        file: "Qwen3-Embedding-0.6B-Q8_0.gguf",
        repo: "Qwen/Qwen3-Embedding-0.6B-GGUF",
        gb: "0.6",
        ram: 1,
        what: "file search by meaning: /v1/embeddings (not for chat)",
        mmproj: "",
    },
    CatalogEntry {
        name: "qwen3-rerank",
        file: "Qwen3-Reranker-0.6B-q4_k_m.gguf",
        repo: "Mungert/Qwen3-Reranker-0.6B-GGUF",
        gb: "0.4",
        ram: 1,
        what: "re-sorts search results, best match first: /v1/rerank (not for chat)",
        mmproj: "",
    },
    CatalogEntry {
        name: "shizhen-7b",
        file: "ShizhenGPT-7B-LLM.i1-Q4_K_M.gguf",
        repo: "mradermacher/ShizhenGPT-7B-LLM-i1-GGUF",
        gb: "4.7",
        ram: 5,
        what: "traditional Chinese medicine questions (~12 tok/s)",
        mmproj: "",
    },
    CatalogEntry {
        name: "ayurparam",
        file: "AyurParam-Q4_K_M.gguf",
        repo: "arunmcops/AyurParam-GGUF",
        gb: "1.8",
        ram: 2,
        what: "Ayurveda questions and classical texts (community GGUF, ~45 tok/s)",
        mmproj: "",
    },
    CatalogEntry {
        name: "muslim-6b",
        file: "Muslim-6B-PRO-Q4_K_M.gguf",
        repo: "NightPrince/Muslim-6B-PRO-GGUF",
        gb: "3.7",
        ram: 4,
        what: "Islamic assistant, Arabic and English (~15 tok/s)",
        mmproj: "",
    },
    CatalogEntry {
        name: "bible-24b",
        file: "Christian-Bible-Expert-v2.0-24B.i1-Q4_K_M.gguf",
        repo: "mradermacher/Christian-Bible-Expert-v2.0-24B-i1-GGUF",
        gb: "14.3",
        ram: 15,
        what: "Bible study from one Christian viewpoint; dense 24B (~3 tok/s)",
        mmproj: "",
    },
    CatalogEntry {
        name: "huihui-qwen3.5-9b",
        file: "Huihui-Qwen3.5-9B-abliterated.Q4_K_M.gguf",
        repo: "mradermacher/Huihui-Qwen3.5-9B-abliterated-GGUF",
        gb: "5.6",
        ram: 6,
        what: "uncensored Qwen3.5-9B (refusals removed, ~8 tok/s)",
        mmproj: "Huihui-Qwen3.5-9B-abliterated.mmproj-f16.gguf",
    },
    CatalogEntry {
        name: "huihui-gemma4-26b",
        file: "Huihui-gemma-4-26B-A4B-it-qat-q4_0-unquantized-abliterated-Q4_K.gguf",
        repo: "huihui-ai/Huihui-gemma-4-26B-A4B-it-qat-q4_0-unquantized-abliterated-GGUF",
        gb: "16.8",
        ram: 18,
        what: "uncensored Gemma 4 26B (refusals removed, ~12 tok/s)",
        mmproj: "mmproj-model-bf16.gguf",
    },
    CatalogEntry {
        name: "huihui-qwen3.5-35b",
        file: "Huihui-Qwen3.5-35B-A3B-abliterated.i1-IQ3_XXS.gguf",
        repo: "mradermacher/Huihui-Qwen3.5-35B-A3B-abliterated-i1-GGUF",
        gb: "13.5",
        ram: 15,
        what: "TIGHT: uncensored Qwen3.5-35B, 3-bit (~18 tok/s)",
        mmproj: "",
    },
];

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub home_dir: PathBuf,
    pub llm_home: PathBuf,
    pub models_dir: PathBuf,
    pub bin_dir: PathBuf,
    pub lcpp_dir: PathBuf,
    pub port: u16,
    pub listen_host: String,
    pub listen_addr: String,
    pub key_file: PathBuf,
    pub nokey_flag: PathBuf,
    pub ttl: String,
    pub capture_mb: String,
    pub log_level: String,
    pub unload_nvidia_drm: bool,
}

impl AppConfig {
    pub fn load() -> Result<Self> {
        let home_dir = dirs::home_dir().context("Could not determine home directory")?;
        let llm_home = std::env::var("LLM_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir.join("llm"));
        let models_dir = if let Ok(m) = std::env::var("LLM_MODELS") {
            if !m.is_empty() {
                PathBuf::from(m)
            } else {
                default_models_dir(&home_dir, &llm_home)
            }
        } else {
            default_models_dir(&home_dir, &llm_home)
        };
        let port: u16 = std::env::var("LLM_PORT")
            .ok()
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse().ok())
            .unwrap_or(9931);
        let listen_host = std::env::var("LLM_HOST")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "0.0.0.0".to_string());
        let listen_addr = format!("{listen_host}:{port}");
        let key_file = llm_home.join("api-key");
        let nokey_flag = llm_home.join("no-key");
        let bin_dir = llm_home.join("bin");
        let lcpp_dir = llm_home.join("llama.cpp");
        let ttl = std::env::var("LLM_TTL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "900".into());
        let capture_mb = std::env::var("LLM_CAPTURE_MB")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "64".into());
        let log_level = std::env::var("LLM_LOGLEVEL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "warn".into());
        let unload_nvidia_drm = std::env::var("LLM_UNLOAD_NVIDIA_DRM").as_deref() == Ok("1");

        Ok(Self {
            home_dir,
            llm_home,
            models_dir,
            bin_dir,
            lcpp_dir,
            port,
            listen_host,
            listen_addr,
            key_file,
            nokey_flag,
            ttl,
            capture_mb,
            log_level,
            unload_nvidia_drm,
        })
    }

    pub fn key_off(&self) -> bool {
        std::env::var("LLM_NO_KEY")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
            || self.nokey_flag.exists()
    }

    pub fn api_key(&self) -> Option<String> {
        if self.key_off() {
            return None;
        }
        let text = fs::read_to_string(&self.key_file).ok()?;
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }

    pub fn active_config_path(&self) -> PathBuf {
        let custom = self.llm_home.join("config.custom.yaml");
        if custom.exists() {
            custom
        } else {
            self.llm_home.join("config.yaml")
        }
    }

    pub fn settings_path(&self) -> PathBuf {
        self.llm_home.join("settings.json")
    }

    /// Browser command configured in `~/llm/settings.json`, defaulting to Flatpak Firefox.
    pub fn browser_cmd(&self) -> String {
        if let Ok(raw) = fs::read_to_string(self.settings_path()) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(b) = v.get("browser").and_then(|x| x.as_str()) {
                    let t = b.trim();
                    if !t.is_empty() {
                        return t.to_string();
                    }
                }
            }
        }
        "flatpak run org.mozilla.firefox".to_string()
    }

    /// Persist browser command to `~/llm/settings.json`.
    pub fn set_browser_cmd(&self, cmd: &str) -> Result<()> {
        fs::create_dir_all(&self.llm_home)?;
        let path = self.settings_path();
        let mut obj = fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        let trimmed = cmd.trim();
        let val = if trimmed.is_empty() {
            "flatpak run org.mozilla.firefox"
        } else {
            trimmed
        };
        obj.insert("browser".into(), serde_json::Value::String(val.to_string()));
        let json = serde_json::to_string_pretty(&serde_json::Value::Object(obj))?;
        fs::write(&path, format!("{json}\n"))?;
        Ok(())
    }

    /// Parse a browser command string into `(program, args)`, respecting single and double quotes.
    pub fn parse_browser_cmd(cmd: &str) -> (String, Vec<String>) {
        let mut tokens = Vec::new();
        let mut cur = String::new();
        let mut quote: Option<char> = None;
        for ch in cmd.trim().chars() {
            match quote {
                Some(q) if ch == q => quote = None,
                Some(_) => cur.push(ch),
                None if ch == '\'' || ch == '"' => quote = Some(ch),
                None if ch.is_whitespace() => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                }
                None => cur.push(ch),
            }
        }
        if !cur.is_empty() {
            tokens.push(cur);
        }
        if tokens.is_empty() {
            return ("xdg-open".to_string(), Vec::new());
        }
        let prog = tokens.remove(0);
        (prog, tokens)
    }

    /// Build `(program, args)` for opening `target` with `cmd`.
    /// For `flatpak` opening a local file, inserts `--file-forwarding` right after `run`
    /// (before the application ID) and wraps `target` in `@@ ... @@`.
    pub fn build_browser_args(cmd: &str, target: &str) -> (String, Vec<String>) {
        let (prog, mut args) = Self::parse_browser_cmd(cmd);
        let is_local_file = !target.starts_with("http://")
            && !target.starts_with("https://")
            && Path::new(target).exists();
        let is_flatpak = Path::new(&prog).file_name().and_then(|s| s.to_str()) == Some("flatpak");
        if is_flatpak && is_local_file {
            if !args.iter().any(|a| a == "--file-forwarding") {
                if let Some(run_idx) = args.iter().position(|a| a == "run") {
                    args.insert(run_idx + 1, "--file-forwarding".to_string());
                } else {
                    args.insert(0, "--file-forwarding".to_string());
                }
            }
            args.push("@@".to_string());
            args.push(target.to_string());
            args.push("@@".to_string());
        } else {
            args.push(target.to_string());
        }
        (prog, args)
    }

    /// Open a URL or file using the configured browser command (e.g. `flatpak run org.mozilla.firefox`).
    /// Detaches stdin/stdout/stderr so browser output never corrupts the TUI.
    pub fn open_in_browser(&self, target: &str) -> std::io::Result<std::process::Child> {
        let cmd = self.browser_cmd();
        let (prog, args) = Self::build_browser_args(&cmd, target);
        let mut c = std::process::Command::new(&prog);
        c.args(&args);
        c.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
    }

    pub fn models_txt_path(&self) -> PathBuf {
        self.llm_home.join("models.txt")
    }

    pub fn default_model_path(&self) -> PathBuf {
        self.llm_home.join("default-model")
    }

    pub fn ctx_conf_path(&self) -> PathBuf {
        self.llm_home.join("ctx.conf")
    }

    pub fn default_model(&self) -> String {
        fs::read_to_string(self.default_model_path())
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "qwen3.5-4b".to_string())
    }

    pub fn local_host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    pub fn create_api_key(&self) -> Result<String> {
        use base64::Engine;
        fs::create_dir_all(&self.llm_home)?;
        let mut raw = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut raw);
        let b64 = base64::engine::general_purpose::STANDARD.encode(raw);
        let alnum: String = b64.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        let key = format!("sk-{alnum}");
        fs::write(&self.key_file, format!("{key}\n"))?;
        #[cfg(unix)]
        fs::set_permissions(&self.key_file, fs::Permissions::from_mode(0o600))?;
        Ok(key)
    }

    pub fn read_installed_models(&self) -> Vec<(String, String, bool)> {
        let Ok(content) = fs::read_to_string(self.models_txt_path()) else {
            return Vec::new();
        };
        content
            .lines()
            .filter_map(|line| {
                let mut parts = line.split('\t');
                let id = parts.next()?.trim();
                let file = parts.next()?.trim();
                let vis = parts.next().unwrap_or("").trim() == "vision";
                if id.is_empty() {
                    None
                } else {
                    Some((id.to_string(), file.to_string(), vis))
                }
            })
            .collect()
    }
}

fn default_models_dir(home: &Path, llm_home: &Path) -> PathBuf {
    let cache = home.join(".cache").join("llama");
    if cache.is_dir() {
        cache
    } else {
        llm_home.join("models")
    }
}

pub fn say(msg: &str) {
    if std::io::stdout().is_terminal() {
        println!("\x1b[1;32m==>\x1b[0m {msg}");
    } else {
        println!("==> {msg}");
    }
}

pub fn warn(msg: &str) {
    if std::io::stderr().is_terminal() {
        eprintln!("\x1b[1;33m!!\x1b[0m  {msg}");
    } else {
        eprintln!("!!  {msg}");
    }
}

pub fn fail_line(msg: &str) {
    if std::io::stderr().is_terminal() {
        eprintln!("\x1b[1;31mxx\x1b[0m  {msg}");
    } else {
        eprintln!("xx  {msg}");
    }
}

pub fn stem_quant(name: &str) -> String {
    let base = name.strip_suffix(".gguf").unwrap_or(name);
    let re = Regex::new(r"(?i)[-_.]((UD-)?I?Q\d\w*|F16|BF16|F32|f16|bf16|f32|fp16)$").unwrap();
    re.replace(base, "").to_string()
}

pub fn walk_files(root: &Path, skip_dirs: &[&str], out: &mut Vec<(PathBuf, String)>) {
    let Ok(rd) = fs::read_dir(root) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        let path = entry.path();
        if path.is_dir() {
            if !skip_dirs.contains(&name.as_str()) {
                walk_files(&path, skip_dirs, out);
            }
        } else if path.is_file() {
            out.push((root.to_path_buf(), name));
        }
    }
}

fn yaml_quote(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

pub fn write_config(cfg: &AppConfig) -> Result<String> {
    fs::create_dir_all(&cfg.llm_home)?;
    let server = cfg.lcpp_dir.join("llama-server");
    let skip = ["blobs", "manifests", "metadata"];
    let mut all_files = Vec::new();
    if cfg.models_dir.is_dir() {
        walk_files(&cfg.models_dir, &skip, &mut all_files);
    }

    let mut mains = Vec::new();
    let mut mmprojs = Vec::new();
    let mut templates = Vec::new();
    for (dir, fname) in all_files {
        if fname.ends_with(".gguf") {
            if fname.to_lowercase().starts_with("mmproj") {
                mmprojs.push((dir, fname));
            } else {
                mains.push((dir, fname));
            }
        } else if fname.ends_with(".jinja") {
            templates.push((dir, fname));
        }
    }

    let pick_mmproj = |d: &Path, f: &str| -> Option<PathBuf> {
        let want = stem_quant(f).to_lowercase();
        let mut cands: Vec<&(PathBuf, String)> = mmprojs
            .iter()
            .filter(|(dd, ff)| {
                dd == d && ff.len() >= 7 && stem_quant(&ff[7..]).to_lowercase() == want
            })
            .collect();
        if cands.is_empty() && d != cfg.models_dir.as_path() {
            let mains_here = mains.iter().filter(|(dd, _)| dd == d).count();
            if mains_here == 1 {
                cands = mmprojs.iter().filter(|(dd, _)| dd == d).collect();
            }
        }
        let order = ["q8_0", "f16", "bf16", "f32"];
        cands.sort_by_key(|(_, ff)| {
            let low = ff.to_lowercase();
            order
                .iter()
                .position(|o| {
                    let pat = format!(r"(^|[^a-z0-9]){o}");
                    Regex::new(&pat).map(|r| r.is_match(&low)).unwrap_or(false)
                })
                .unwrap_or(9)
        });
        cands.first().map(|(dd, ff)| dd.join(ff))
    };

    let pick_template = |d: &Path, f: &str| -> Option<PathBuf> {
        let fl = f.to_lowercase();
        for (dd, ff) in &templates {
            let pre = ff
                .replace(".jinja", "")
                .replace("-chat_template", "")
                .replace("_chat_template", "")
                .to_lowercase();
            if dd == d && fl.starts_with(&pre) {
                return Some(dd.join(ff));
            }
        }
        None
    };

    let mut ctx_map: HashMap<String, u64> = HashMap::new();
    if let Ok(text) = fs::read_to_string(cfg.ctx_conf_path()) {
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some((k, v)) = trimmed.split_once(' ') {
                if let Ok(n) = v.trim().parse::<u64>() {
                    ctx_map.insert(k.to_string(), n);
                }
            }
        }
    }

    let id_re = Regex::new(r"[^a-z0-9._-]+").unwrap();
    let qwen35_re = Regex::new(r"(^|[_-])qwen(3[._][56]|4)").unwrap();
    let moe_re = Regex::new(r"-a\d+(\.\d+)?b|gemma-4-26b|gpt-oss").unwrap();

    let mut used = HashSet::new();
    let mut entries: Vec<(String, String, bool, String)> = Vec::new();

    for (d, f) in &mains {
        let base_no_ext = &f[..f.len() - 5];
        let mut mid = id_re
            .replace_all(&base_no_ext.to_lowercase(), "-")
            .to_string();
        while used.contains(&mid) {
            mid.push_str("-2");
        }
        used.insert(mid.clone());

        let low = f.to_lowercase();
        let qwen35 = qwen35_re.is_match(&low);
        let embed = low.contains("embedding");
        let rerank = low.contains("reranker");
        let moe = moe_re.is_match(&low);

        let ctx_size = ctx_map.get(&mid).copied().unwrap_or(16384);
        let full_path = d.join(f);
        let mut cmd = vec![
            "${server}".to_string(),
            format!("--model {}", full_path.display()),
            format!("--ctx-size {ctx_size}"),
            "--cache-type-k q8_0 --cache-type-v q8_0".to_string(),
        ];
        if qwen35 {
            cmd.push("--temp 1.0 --top-p 0.95 --top-k 20 --presence-penalty 1.5".into());
        }
        if low.contains("gemma-4") {
            cmd.push("--temp 1.0 --top-p 0.95 --top-k 64".into());
        }
        if low.contains("glm-ocr") {
            cmd.push(
                "--temp 0 --top-k 1 --dry-multiplier 0.8 --dry-allowed-length 4 --n-predict 4096"
                    .into(),
            );
        }
        if low.starts_with("hy-mt") {
            cmd.push("--temp 0.7 --top-p 0.6 --top-k 20 --repeat-penalty 1.05".into());
        }
        if embed {
            cmd.push("--embeddings --pooling last --batch-size 8192 --ubatch-size 8192".into());
        }
        if rerank {
            cmd.push("--reranking --batch-size 8192 --ubatch-size 8192".into());
        }
        if moe {
            cmd.push("--batch-size 2048 --ubatch-size 1024".into());
        }

        let mm = pick_mmproj(d, f);
        let has_vision = mm.is_some();
        if let Some(ref mm_path) = mm {
            let m_size = fs::metadata(&full_path).map(|m| m.len()).unwrap_or(0);
            let mm_size = fs::metadata(mm_path).map(|m| m.len()).unwrap_or(0);
            let small = (m_size + mm_size) < 2_600_000_000;
            if small {
                cmd.push(format!("--mmproj {}", mm_path.display()));
            } else {
                cmd.push(format!(
                    "--mmproj {} --no-mmproj-offload",
                    mm_path.display()
                ));
            }
        }
        if let Some(tpl_path) = pick_template(d, f) {
            cmd.push(format!("--chat-template-file {}", tpl_path.display()));
        }

        let display_name = format!("{base_no_ext}{}", if has_vision { " (vision)" } else { "" });
        let mut lines = vec![
            format!("  {}:", yaml_quote(&mid)),
            format!("    name: {}", yaml_quote(&display_name)),
            "    cmd: |".to_string(),
        ];
        for c in cmd {
            lines.push(format!("      {c}"));
        }
        lines.push(format!("    ttl: {}", cfg.ttl));
        if qwen35 {
            lines.push("    filters:".into());
            lines.push("      setParamsByID:".into());
            lines.push("        \"${MODEL_ID}\":".into());
            lines.push("          chat_template_kwargs:".into());
            lines.push("            enable_thinking: true".into());
            lines.push("        \"${MODEL_ID}:fast\":".into());
            lines.push("          chat_template_kwargs:".into());
            lines.push("            enable_thinking: false".into());
        }
        entries.push((mid, f.clone(), has_vision, lines.join("\n")));
    }

    let auth = match cfg.api_key() {
        Some(k) => format!("apiKeys:\n  - {}", yaml_quote(&k)),
        None => "# apiKeys: none (llm key off): no key needed".to_string(),
    };

    let body = if entries.is_empty() {
        "  {}".to_string()
    } else {
        entries
            .iter()
            .map(|(_, _, _, y)| y.as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    };

    let yaml = format!(
        r#"# Generated by llm from the models in {models_dir}. Rewritten on every 'llm start'.
# To hand-tune: copy this file to {custom_cfg} and edit that one instead.
healthCheckTimeout: 300
# keep copies of recent requests and answers in memory (for: llm show); compressed MB, nothing on disk.
# LLM_CAPTURE_MB=0 llm start turns this off.
captureBuffer: {capture_mb}
logLevel: {log_level}
{auth}
startPort: 10001

macros:
  # --fit (on by default) sizes GPU layers to the free graphics memory; keep a 300 MB margin.
  server: >-
    {server} --port ${{PORT}} --host 127.0.0.1 --jinja --fit-target 300

models:
{body}
"#,
        models_dir = cfg.models_dir.display(),
        custom_cfg = cfg.llm_home.join("config.custom.yaml").display(),
        capture_mb = cfg.capture_mb,
        log_level = cfg.log_level,
        auth = auth,
        server = server.display(),
        body = body,
    );
    let custom_cfg = cfg.llm_home.join("config.custom.yaml");
    if custom_cfg.exists() {
        fs::copy(&custom_cfg, cfg.llm_home.join("config.yaml"))?;
    } else {
        fs::write(cfg.llm_home.join("config.yaml"), yaml)?;
    }

    let mut mtxt = String::new();
    for (mid, f, vis, _) in &entries {
        mtxt.push_str(&format!(
            "{mid}\t{f}\t{}\n",
            if *vis { "vision" } else { "" }
        ));
    }
    fs::write(cfg.models_txt_path(), mtxt)?;

    // Also persist catalog.txt for convenience/inspection
    let mut cat_txt = String::new();
    for c in CATALOG {
        cat_txt.push_str(&format!(
            "{}|{}|{}|{}|{}|{}|{}\n",
            c.name, c.file, c.repo, c.gb, c.ram, c.what, c.mmproj
        ));
    }
    let _ = fs::write(cfg.llm_home.join("catalog.txt"), cat_txt);

    let chat_ids: Vec<&str> = entries
        .iter()
        .map(|(m, _, _, _)| m.as_str())
        .filter(|m| !m.contains("embedding") && !m.contains("reranker"))
        .collect();

    let mut cur = fs::read_to_string(cfg.default_model_path())
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    if !chat_ids.contains(&cur.as_str()) {
        let prefs = [
            r"qwen3\.6-35b",
            r"qwen3\.5-4b",
            r"qwen3\.5-9b",
            r"qwen3\.5",
            r"qwen3",
            r"gemma-?3",
            r".",
        ];
        cur = String::new();
        'outer: for p in prefs {
            let re = Regex::new(p).unwrap();
            for m in &chat_ids {
                if re.is_match(m) {
                    cur = (*m).to_string();
                    break 'outer;
                }
            }
        }
        if !cur.is_empty() {
            fs::write(cfg.default_model_path(), format!("{cur}\n"))?;
        }
    }

    Ok(cur)
}

pub fn read_ctx_map(cfg: &AppConfig) -> HashMap<String, u64> {
    let mut ctx_map: HashMap<String, u64> = HashMap::new();
    if let Ok(text) = fs::read_to_string(cfg.ctx_conf_path()) {
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some((k, v)) = trimmed.split_once(' ') {
                if let Ok(n) = v.trim().parse::<u64>() {
                    ctx_map.insert(k.to_string(), n);
                }
            }
        }
    }
    ctx_map
}

pub struct KeyActionResult {
    pub message: String,
}

pub fn apply_key_action(cfg: &AppConfig, action: &str) -> Result<KeyActionResult> {
    match action {
        "off" => {
            fs::create_dir_all(&cfg.llm_home)?;
            fs::write(&cfg.nokey_flag, "")?;
            write_config(cfg)?;
            Ok(KeyActionResult {
                message: "API key turned off. Restart 'llm start'. Apps on your network can now connect without a key.".into(),
            })
        }
        "on" => {
            let _ = fs::remove_file(&cfg.nokey_flag);
            let key = match cfg.api_key() {
                Some(k) => k,
                None => cfg.create_api_key()?,
            };
            write_config(cfg)?;
            Ok(KeyActionResult {
                message: format!("API key turned on. Restart 'llm start'. Key: {key}"),
            })
        }
        "new" => {
            let key = cfg.create_api_key()?;
            write_config(cfg)?;
            Ok(KeyActionResult {
                message: format!("New key (the old one stops working after a restart): {key}"),
            })
        }
        other => anyhow::bail!("Unknown key action '{other}'. Usage: llm key [show|on|off|new]"),
    }
}

pub fn cmd_key(cfg: &AppConfig, action: &str) -> Result<()> {
    if action == "show" {
        if cfg.key_off() {
            println!("API key: off (anyone on your network can connect). Turn on: llm key on");
        } else if let Some(k) = cfg.api_key() {
            println!("API key: on. Key: {k}");
        } else {
            println!("API key: not created yet. Create one: llm key on");
        }
        return Ok(());
    }
    let res = apply_key_action(cfg, action)?;
    say(&res.message);
    Ok(())
}

pub fn set_ctx(cfg: &AppConfig, model_id: &str, size: Option<u64>) -> Result<u64> {
    write_config(cfg)?;
    let conf = cfg.ctx_conf_path();
    let models = cfg.read_installed_models();
    if !models.iter().any(|(m, _, _)| m == model_id) {
        anyhow::bail!("No model named '{model_id}'. See: llm models");
    }

    let existing = fs::read_to_string(&conf).unwrap_or_default();
    let mut lines: Vec<String> = existing
        .lines()
        .filter(|l| !l.starts_with(&format!("{model_id} ")))
        .map(|l| l.to_string())
        .collect();

    let applied = match size {
        None => 16384,
        Some(n) if n >= 2048 => {
            lines.push(format!("{model_id} {n}"));
            n
        }
        Some(_) => {
            anyhow::bail!("SIZE must be a number of tokens, 2048 or more (e.g. 32768).");
        }
    };

    fs::create_dir_all(&cfg.llm_home)?;
    let mut content = lines.join("\n");
    if !content.is_empty() {
        content.push('\n');
    }
    fs::write(&conf, content)?;
    write_config(cfg)?;
    Ok(applied)
}

pub fn cmd_ctx(cfg: &AppConfig, model: Option<&str>, size: Option<&str>) -> Result<()> {
    write_config(cfg)?;
    let models = cfg.read_installed_models();

    let Some(id) = model else {
        let map = read_ctx_map(cfg);
        println!("{:<45} {}", "MODEL", "CONTEXT (tokens)");
        for (mid, _, _) in models {
            let sz = map
                .get(&mid)
                .map(|n| n.to_string())
                .unwrap_or_else(|| "16384 (default)".into());
            println!("{mid:<45} {sz}");
        }
        println!(
            "Change: llm ctx MODEL SIZE   (e.g. 32768)   ·   back to default: llm ctx MODEL default"
        );
        return Ok(());
    };

    let size_arg = size.unwrap_or("");
    let parsed_size = if size_arg == "default" {
        None
    } else if let Ok(n) = size_arg.parse::<u64>() {
        Some(n)
    } else {
        anyhow::bail!("SIZE must be a number of tokens, 2048 or more (e.g. 32768), or 'default'.");
    };

    let applied = set_ctx(cfg, id, parsed_size)?;
    say(&format!(
        "{id}: context {applied} tokens. Restart 'llm start' to apply."
    ));
    println!(
        "    More context uses more memory: if the model then gets slower or fails to load, lower it again."
    );
    println!("    After restarting, 'llm monitor' shows the memory it uses and how much is left.");
    Ok(())
}

pub fn set_default_model(cfg: &AppConfig, name: &str) -> Result<()> {
    write_config(cfg)?;
    let models = cfg.read_installed_models();
    if !models.iter().any(|(m, _, _)| m == name) {
        anyhow::bail!("No model named '{name}'. See: llm models");
    }
    fs::write(cfg.default_model_path(), format!("{name}\n"))?;
    Ok(())
}

pub fn cmd_default(cfg: &AppConfig, name: &str) -> Result<()> {
    set_default_model(cfg, name)?;
    say(&format!("Default model: {name}"));
    Ok(())
}

#[derive(Debug, Clone)]
pub struct InstalledModelRow {
    pub id: String,
    pub file: String,
    pub size_bytes: u64,
    pub has_vision: bool,
    pub is_default: bool,
    pub ctx_size: u64,
    pub is_custom_ctx: bool,
    pub catalog_mmproj: Option<&'static str>,
}

pub fn list_installed_models_detailed(
    cfg: &AppConfig,
    rescan: bool,
) -> Result<Vec<InstalledModelRow>> {
    if rescan {
        write_config(cfg)?;
    }
    let def = cfg.default_model();
    let ctx_map = read_ctx_map(cfg);
    let models = cfg.read_installed_models();
    let mut rows = Vec::with_capacity(models.len());
    for (id, file, has_vision) in models {
        let custom_ctx = ctx_map.get(&id).copied();
        let catalog_mmproj = if !has_vision {
            CATALOG
                .iter()
                .find(|c| c.file == file && !c.mmproj.is_empty())
                .map(|c| c.name)
        } else {
            None
        };
        let size_bytes = fs::metadata(cfg.models_dir.join(&file))
            .map(|m| m.len())
            .unwrap_or(0);
        rows.push(InstalledModelRow {
            is_default: id == def,
            ctx_size: custom_ctx.unwrap_or(16384),
            is_custom_ctx: custom_ctx.is_some(),
            id,
            file,
            size_bytes,
            has_vision,
            catalog_mmproj,
        });
    }
    Ok(rows)
}

pub fn cmd_models(cfg: &AppConfig) -> Result<()> {
    write_config(cfg)?;
    let def = cfg.default_model();
    let models = cfg.read_installed_models();
    println!("{:<45} {}", "NAME (for --model)", "FILE");
    let mut missing = Vec::new();
    for (id, f, vis) in models {
        let mut extra = "";
        if !vis {
            for c in CATALOG {
                if c.file == f && !c.mmproj.is_empty() {
                    extra = "   (image part available)";
                    missing.push(c.name);
                    break;
                }
            }
        }
        let vflag = if vis { "   (vision)" } else { "" };
        let dflag = if id == def { "   <- default" } else { "" };
        println!("{id:<45} {f}{vflag}{extra}{dflag}");
    }
    println!();
    println!(
        "(vision) = reads images. Models from elsewhere: put the mmproj file in the same folder as the model."
    );
    for name in missing {
        println!(
            "To let {name} read images: llm add {name} --vision   (downloads only the image part)"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_stem_quant() {
        assert_eq!(stem_quant("Qwen3.5-4B-Q4_K_M.gguf"), "Qwen3.5-4B");
        assert_eq!(
            stem_quant("Qwen3.5-35B-A3B-UD-IQ3_XXS.gguf"),
            "Qwen3.5-35B-A3B"
        );
        assert_eq!(stem_quant("mmproj-F16.gguf"), "mmproj");
    }

    #[test]
    fn test_yaml_quote() {
        assert_eq!(yaml_quote("a\"b\\c"), "\"a\\\"b\\\\c\"");
    }

    #[test]
    fn test_build_browser_args_flatpak_file_forwarding_order() {
        let tmp = std::env::temp_dir().join(format!("llm_browser_test_{}.jpg", std::process::id()));
        std::fs::write(&tmp, b"jpg").unwrap();
        let path_str = tmp.to_string_lossy().to_string();

        let (prog, args) =
            AppConfig::build_browser_args("flatpak run org.mozilla.firefox", &path_str);
        assert_eq!(prog, "flatpak");
        assert_eq!(
            args,
            vec![
                "run",
                "--file-forwarding",
                "org.mozilla.firefox",
                "@@",
                path_str.as_str(),
                "@@"
            ]
        );

        let (prog2, args2) = AppConfig::build_browser_args(
            "/usr/bin/flatpak --user run --branch=stable org.mozilla.firefox",
            &path_str,
        );
        assert_eq!(prog2, "/usr/bin/flatpak");
        assert_eq!(
            args2,
            vec![
                "--user",
                "run",
                "--file-forwarding",
                "--branch=stable",
                "org.mozilla.firefox",
                "@@",
                path_str.as_str(),
                "@@"
            ]
        );

        let (prog3, args3) = AppConfig::build_browser_args(
            "flatpak run --file-forwarding org.mozilla.firefox",
            &path_str,
        );
        assert_eq!(prog3, "flatpak");
        assert_eq!(
            args3,
            vec![
                "run",
                "--file-forwarding",
                "org.mozilla.firefox",
                "@@",
                path_str.as_str(),
                "@@"
            ]
        );

        let (prog4, args4) = AppConfig::build_browser_args(
            "flatpak run org.mozilla.firefox",
            "https://jp.mercari.com/item/m123",
        );
        assert_eq!(prog4, "flatpak");
        assert_eq!(
            args4,
            vec![
                "run",
                "org.mozilla.firefox",
                "https://jp.mercari.com/item/m123"
            ]
        );

        let (prog5, args5) = AppConfig::build_browser_args("xdg-open", &path_str);
        assert_eq!(prog5, "xdg-open");
        assert_eq!(args5, vec![path_str.as_str()]);

        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(test)]
pub fn test_config() -> AppConfig {
    AppConfig {
        home_dir: PathBuf::from("/tmp"),
        llm_home: PathBuf::from("/tmp/llm-test"),
        models_dir: PathBuf::from("/tmp/llm-test/models"),
        bin_dir: PathBuf::from("/tmp/llm-test/bin"),
        lcpp_dir: PathBuf::from("/tmp/llm-test/llama.cpp"),
        port: 9931,
        listen_host: "127.0.0.1".into(),
        listen_addr: "127.0.0.1:9931".into(),
        key_file: PathBuf::from("/tmp/llm-test/api-key"),
        nokey_flag: PathBuf::from("/tmp/llm-test/no-key"),
        ttl: "900".into(),
        capture_mb: "64".into(),
        log_level: "warn".into(),
        unload_nvidia_drm: false,
    }
}
