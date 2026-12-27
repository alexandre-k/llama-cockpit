use crate::config::stem_quant;
use anyhow::Result;
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

fn read_u32(f: &mut File) -> std::io::Result<u32> {
    let mut b = [0u8; 4];
    f.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64(f: &mut File) -> std::io::Result<u64> {
    let mut b = [0u8; 8];
    f.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn read_str(f: &mut File) -> std::io::Result<String> {
    let len = read_u64(f)? as usize;
    if len > 16 * 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "string too large",
        ));
    }
    let mut buf = vec![0u8; len];
    f.read_exact(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).to_string())
}

fn scalar_size(t: u32) -> Option<u64> {
    match t {
        0 | 1 | 7 => Some(1),
        2 | 3 => Some(2),
        4 | 5 | 6 => Some(4),
        10 | 11 | 12 => Some(8),
        _ => None,
    }
}

fn gguf_meta(path: &Path) -> Option<HashMap<String, String>> {
    let mut f = File::open(path).ok()?;
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).ok()?;
    if &magic != b"GGUF" {
        return None;
    }
    let ver = read_u32(&mut f).ok()?;
    if ver < 2 {
        return None;
    }
    let _ntensors = read_u64(&mut f).ok()?;
    let nkv = read_u64(&mut f).ok()?;
    let mut meta = HashMap::new();
    for _ in 0..nkv {
        let k = read_str(&mut f).ok()?;
        let t = read_u32(&mut f).ok()?;
        let val_opt: Option<String> = match t {
            8 => Some(read_str(&mut f).ok()?),
            9 => {
                let et = read_u32(&mut f).ok()?;
                let n = read_u64(&mut f).ok()?;
                if et == 8 {
                    for _ in 0..n {
                        let slen = read_u64(&mut f).ok()?;
                        f.seek(SeekFrom::Current(slen as i64)).ok()?;
                    }
                } else {
                    let sz = scalar_size(et)?;
                    f.seek(SeekFrom::Current((sz.checked_mul(n)?) as i64))
                        .ok()?;
                }
                None
            }
            0 => {
                let mut b = [0u8; 1];
                f.read_exact(&mut b).ok()?;
                Some(b[0].to_string())
            }
            1 => {
                let mut b = [0u8; 1];
                f.read_exact(&mut b).ok()?;
                Some((b[0] as i8).to_string())
            }
            2 => {
                let mut b = [0u8; 2];
                f.read_exact(&mut b).ok()?;
                Some(u16::from_le_bytes(b).to_string())
            }
            3 => {
                let mut b = [0u8; 2];
                f.read_exact(&mut b).ok()?;
                Some(i16::from_le_bytes(b).to_string())
            }
            4 => Some(read_u32(&mut f).ok()?.to_string()),
            5 => {
                let mut b = [0u8; 4];
                f.read_exact(&mut b).ok()?;
                Some(i32::from_le_bytes(b).to_string())
            }
            6 => {
                let mut b = [0u8; 4];
                f.read_exact(&mut b).ok()?;
                Some(f32::from_le_bytes(b).to_string())
            }
            7 => {
                let mut b = [0u8; 1];
                f.read_exact(&mut b).ok()?;
                Some((b[0] != 0).to_string())
            }
            10 => Some(read_u64(&mut f).ok()?.to_string()),
            11 => {
                let mut b = [0u8; 8];
                f.read_exact(&mut b).ok()?;
                Some(i64::from_le_bytes(b).to_string())
            }
            12 => {
                let mut b = [0u8; 8];
                f.read_exact(&mut b).ok()?;
                Some(f64::from_le_bytes(b).to_string())
            }
            _ => return None,
        };
        if let Some(v) = val_opt {
            if k.starts_with("general.")
                || k.starts_with("clip.")
                || k.ends_with(".embedding_length")
                || k.ends_with(".architecture")
            {
                meta.insert(k, v);
            }
        }
    }
    Some(meta)
}

fn quick_hash(path: &Path, size: u64) -> String {
    let mut h = Sha256::new();
    let chunk = 1u64 << 20;
    if let Ok(mut f) = File::open(path) {
        let offsets = [
            0u64,
            (size / 2).saturating_sub(chunk),
            size.saturating_sub(chunk),
        ];
        let mut buf = vec![0u8; chunk as usize];
        for off in offsets {
            if f.seek(SeekFrom::Start(off)).is_ok() {
                if let Ok(n) = f.read(&mut buf) {
                    h.update(&buf[..n]);
                }
            }
        }
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    format!("{size}:{hex}")
}

pub fn fmt_gb(n: u64) -> String {
    if n >= 100_000_000 {
        format!("{:.1} GB", n as f64 / 1e9)
    } else {
        format!("{:.0} MB", n as f64 / 1e6)
    }
}

pub fn fmt_gib(n: u64) -> String {
    const GIB: f64 = 1_073_741_824.0;
    const MIB: f64 = 1_048_576.0;
    if n >= 104_857_600 {
        format!("{:.2} GiB", n as f64 / GIB)
    } else {
        format!("{:.0} MiB", n as f64 / MIB)
    }
}

fn norm(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn pref_rank(f: &str) -> usize {
    let low = f.to_lowercase();
    for (i, o) in ["q8_0", "f16", "bf16", "f32"].iter().enumerate() {
        let re = Regex::new(&format!(r"(^|[^a-z0-9]){o}")).unwrap();
        if re.is_match(&low) {
            return i;
        }
    }
    9
}

#[derive(Clone)]
struct GgufEntry {
    path: PathBuf,
    rel: String,
    file: String,
    size: u64,
    name: String,
    dim: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RemovableItem {
    pub rel: String,
    pub size: u64,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct CleanupReport {
    pub root: PathBuf,
    pub model_count: usize,
    pub projector_count: usize,
    pub removable: Vec<RemovableItem>,
    pub total_removable_bytes: u64,
    pub notes: Vec<String>,
    pub rename_commands: Vec<String>,
    pub owners: Vec<(String, Vec<String>)>,
}

pub fn analyze_cleanup(root: &Path) -> CleanupReport {
    let mut all_files = Vec::new();
    let skip = ["blobs", "manifests", "metadata"];
    if root.is_dir() {
        crate::config::walk_files(root, &skip, &mut all_files);
    }

    let mut models: Vec<GgufEntry> = Vec::new();
    let mut projs: Vec<GgufEntry> = Vec::new();
    let mut broken: Vec<(String, u64)> = Vec::new();

    for (dir, fname) in all_files {
        if !fname.ends_with(".gguf") {
            continue;
        }
        let p = dir.join(&fname);
        let rel = p.strip_prefix(root).unwrap_or(&p).display().to_string();
        let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        let Some(meta) = gguf_meta(&p) else {
            broken.push((rel, size));
            continue;
        };
        let name = meta.get("general.name").cloned().unwrap_or_default();
        let arch = meta
            .get("general.architecture")
            .cloned()
            .unwrap_or_default();
        let is_proj = fname.to_lowercase().starts_with("mmproj") || arch == "clip";
        let dim = if !is_proj {
            meta.get(&format!("{arch}.embedding_length")).cloned()
        } else {
            meta.get("clip.vision.projection_dim")
                .or_else(|| meta.get("clip.projection_dim"))
                .cloned()
        };
        let entry = GgufEntry {
            path: p,
            rel,
            file: fname,
            size,
            name,
            dim,
        };
        if is_proj {
            projs.push(entry);
        } else {
            models.push(entry);
        }
    }

    let mut remove: Vec<RemovableItem> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut rename_commands: Vec<String> = Vec::new();
    for (rel, sz) in broken {
        remove.push(RemovableItem {
            rel,
            size: sz,
            reason: "not a readable GGUF file (an unfinished or broken download)".into(),
        });
    }

    let mut seen_hash: HashMap<String, String> = HashMap::new();
    for e in &models {
        let k = quick_hash(&e.path, e.size);
        if let Some(orig) = seen_hash.get(&k) {
            remove.push(RemovableItem {
                rel: e.rel.clone(),
                size: e.size,
                reason: format!("identical copy of {orig}"),
            });
        } else {
            seen_hash.insert(k, e.rel.clone());
        }
    }

    let removed_set: HashSet<String> = remove.iter().map(|r| r.rel.clone()).collect();
    let mut by_name: HashMap<(String, u64), GgufEntry> = HashMap::new();
    let mut dupes: Vec<(GgufEntry, GgufEntry)> = Vec::new();
    for e in &models {
        if removed_set.contains(&e.rel) || e.name.is_empty() {
            continue;
        }
        let key = (norm(&e.name), (e.size as f64 / 5e7).round() as u64);
        if let Some(o) = by_name.get(&key) {
            dupes.push((e.clone(), o.clone()));
        } else {
            by_name.insert(key, e.clone());
        }
    }

    let mut owners_log: Vec<(String, Vec<String>)> = Vec::new();
    let mut groups: HashMap<String, Vec<(GgufEntry, &'static str)>> = HashMap::new();

    for p in &projs {
        let pst = if p.file.to_lowercase().starts_with("mmproj") {
            let s = stem_quant(&p.file);
            let rest: String = s.chars().skip(6).collect();
            norm(rest.trim_start_matches(['-', '_']))
        } else {
            String::new()
        };
        let pdir = p.path.parent();
        let by_file: Vec<&GgufEntry> = models
            .iter()
            .filter(|m| {
                m.path.parent() == pdir && !pst.is_empty() && norm(&stem_quant(&m.file)) == pst
            })
            .collect();
        let (own, how): (Vec<&GgufEntry>, &'static str) = if !by_file.is_empty() {
            (by_file, "file name")
        } else {
            let pn = norm(&p.name).replace("mmproj", "");
            let by_meta: Vec<&GgufEntry> = models
                .iter()
                .filter(|m| {
                    p.dim.is_some()
                        && m.dim == p.dim
                        && !pn.is_empty()
                        && (pn.contains(&norm(&m.name)) || norm(&m.name).contains(&pn))
                })
                .collect();
            if !by_meta.is_empty() {
                (by_meta, "built-in name")
            } else {
                let by_dim: Vec<&GgufEntry> = models
                    .iter()
                    .filter(|m| p.dim.is_some() && m.dim == p.dim)
                    .collect();
                (by_dim, "size match only")
            }
        };
        owners_log.push((p.rel.clone(), own.iter().map(|m| m.rel.clone()).collect()));
        if own.is_empty() {
            let label = if p.name.is_empty() {
                "unnamed"
            } else {
                &p.name
            };
            remove.push(RemovableItem {
                rel: p.rel.clone(),
                size: p.size,
                reason: format!("vision projector ({label}) for a model that is not here"),
            });
        } else if own.len() == 1 || how != "size match only" {
            groups
                .entry(own[0].rel.clone())
                .or_default()
                .push((p.clone(), how));
        } else {
            let label = if p.name.is_empty() {
                "unnamed"
            } else {
                &p.name
            };
            let list = own
                .iter()
                .map(|m| m.rel.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            notes.push(format!(
                "{p_rel} ({label}) fits several models: {list}. Not sure which: leave it, or test.",
                p_rel = p.rel
            ));
        }
    }

    for (mrel, mut ps) in groups.clone() {
        ps.sort_by_key(|(p, _)| pref_rank(&p.file));
        let (keep, keep_how) = &ps[0];
        for (extra, _) in &ps[1..] {
            remove.push(RemovableItem {
                rel: extra.rel.clone(),
                size: extra.size,
                reason: format!(
                    "extra precision of the projector for {mrel} (llm uses {})",
                    keep.file
                ),
            });
        }
        if *keep_how != "file name" {
            let q = if pref_rank(&keep.file) == 0 {
                "Q8_0"
            } else {
                "F16"
            };
            let base = stem_quant(
                Path::new(&mrel)
                    .file_name()
                    .unwrap_or_default()
                    .to_str()
                    .unwrap_or(""),
            );
            let want = format!("mmproj-{base}-{q}.gguf");
            let dest = keep.path.parent().unwrap_or(root).join(&want);
            let mv_cmd = format!("mv '{}' '{}'", keep.path.display(), dest.display());
            rename_commands.push(mv_cmd.clone());
            notes.push(format!(
                "{} belongs to {mrel} (found by its {keep_how}). Rename it to {want} so llm pairs it automatically:\n      {mv_cmd}",
                keep.rel
            ));
        }
    }

    for (e, o) in dupes {
        let (keep, drop_) = if groups.contains_key(&o.rel) && !groups.contains_key(&e.rel) {
            (o, e)
        } else if groups.contains_key(&e.rel) && !groups.contains_key(&o.rel) {
            (e, o)
        } else {
            (o, e)
        };
        let why = if groups.contains_key(&keep.rel) {
            " (its vision projector files are named after it)"
        } else {
            ""
        };
        notes.push(format!(
            "{} and {} are the same model ({}, {}) from different uploads. Keep {}{why}; removing the other frees {}.",
            drop_.rel, keep.rel, keep.name, fmt_gb(keep.size), keep.rel, fmt_gb(drop_.size)
        ));
    }

    let blobs_dir = root.join("blobs");
    let man_dir = root.join("manifests");
    if blobs_dir.is_dir() {
        let mut refs = HashSet::new();
        let mut names = Vec::new();
        let mut man_files = Vec::new();
        if man_dir.is_dir() {
            crate::config::walk_files(&man_dir, &[], &mut man_files);
        }
        for (d, fn_) in man_files {
            let p = d.join(&fn_);
            let Ok(txt) = fs::read_to_string(&p) else {
                continue;
            };
            let Ok(j) = serde_json::from_str::<Value>(&txt) else {
                continue;
            };
            names.push(p.strip_prefix(&man_dir).unwrap_or(&p).display().to_string());
            if let Some(dig) = j
                .get("config")
                .and_then(|c| c.get("digest"))
                .and_then(|v| v.as_str())
            {
                refs.insert(dig.replace(':', "-"));
            }
            if let Some(layers) = j.get("layers").and_then(|v| v.as_array()) {
                for l in layers {
                    if let Some(dig) = l.get("digest").and_then(|v| v.as_str()) {
                        refs.insert(dig.replace(':', "-"));
                    }
                }
            }
        }
        let mut total = 0u64;
        if let Ok(rd) = fs::read_dir(&blobs_dir) {
            for entry in rd.flatten() {
                let fn_ = entry.file_name().to_string_lossy().to_string();
                let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
                total += sz;
                if !refs.contains(&fn_) {
                    remove.push(RemovableItem {
                        rel: format!("blobs/{fn_}"),
                        size: sz,
                        reason: "Ollama blob not used by any Ollama model here".into(),
                    });
                }
            }
        }
        let model_list = if names.is_empty() {
            "none".into()
        } else {
            names.join(", ")
        };
        let summary = format!(
            "blobs/, manifests/, metadata/ are an Ollama-format store ({}; models: {model_list}). llm and llama.cpp do not use them. If you no longer use Ollama with this folder, all three folders can go.",
            fmt_gb(total)
        );
        notes.push(summary);
    }

    let total_removable_bytes = remove.iter().map(|r| r.size).sum();
    CleanupReport {
        root: root.to_path_buf(),
        model_count: models.len(),
        projector_count: projs.len(),
        removable: remove,
        total_removable_bytes,
        notes,
        rename_commands,
        owners: owners_log,
    }
}

pub fn cmd_cleanup(root: &Path) -> Result<()> {
    let report = analyze_cleanup(root);
    println!(
        "Checked {} models and {} vision projectors in {}\n",
        report.model_count,
        report.projector_count,
        report.root.display()
    );
    if !report.removable.is_empty() {
        println!("Safe to remove:");
        for item in &report.removable {
            println!(
                "  {:>8}  {}\n            {}",
                fmt_gb(item.size),
                item.rel,
                item.reason
            );
        }
        println!("\n  Total: {}", fmt_gb(report.total_removable_bytes));
    } else {
        println!("Nothing that is clearly unused.");
    }
    if !report.notes.is_empty() {
        println!("\nWorth a look:");
        for n in report.notes {
            println!("  - {n}");
        }
    }
    println!("\nOwners found for vision projectors:");
    for (rel, own) in report.owners {
        let list = if own.is_empty() {
            "(none)".into()
        } else {
            own.join(", ")
        };
        println!("  {rel}  ->  {list}");
    }
    Ok(())
}
