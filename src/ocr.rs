use crate::api::{ApiClient, RunStats, StreamEvent, format_summary};
use anyhow::{Result, bail};
use base64::Engine;
use image::{DynamicImage, GenericImageView, ImageFormat, Luma};
use regex::Regex;
use serde_json::json;
use std::fs;
use std::io::Cursor;
use std::path::Path;

const LATEX_PROMPT: &str = "Transcribe this handwritten page into LaTeX, exactly as written, top to bottom. \
Write the prose as normal LaTeX text and every formula in math mode ($...$ inline, \\[...\\] or align* \
for displayed equations), with fractions as \\frac, limits as \\lim_{n \\to \\infty} and so on. \
Leave out words and symbols that are crossed out. Keep the author's wording and do not solve, correct or \
comment on the mathematics. If a word cannot be read, write \\textbf{[?]}. Output only the LaTeX body, \
without \\documentclass or \\begin{document}.";

const VISION_PREF: &[&str] = &[
    r"qwen3\.6-35b",
    r"qwen.?qwen3\.5-9b|^qwen3\.5-9b",
    r"gemma-4-26b",
    r"qwen3\.5-35b",
    r"gemma-4-e4b",
    r"qwen3\.5-4b",
    r"qwen3\.5-2b",
];

fn pick_vision_model(api: &ApiClient) -> Result<String> {
    let vis: Vec<String> = api
        .cfg
        .read_installed_models()
        .into_iter()
        .filter(|(id, _, v)| *v && !id.contains("glm-ocr"))
        .map(|(id, _, _)| id)
        .collect();
    for p in VISION_PREF {
        let re = Regex::new(p).unwrap();
        if let Some(m) = vis.iter().find(|m| re.is_match(m)) {
            return Ok(m.clone());
        }
    }
    if let Some(m) = vis.first() {
        return Ok(m.clone());
    }
    bail!(
        "No general vision model installed. Best for handwriting: llm add qwen3.6-35b --vision (or the lighter llm add qwen3.5-9b --vision), then restart llm start"
    )
}

fn pick_ocr_model(api: &ApiClient) -> Result<String> {
    let rows = api.cfg.read_installed_models();
    for (id, _, vis) in &rows {
        if id.contains("glm-ocr") && *vis {
            return Ok(id.clone());
        }
    }
    if rows.iter().any(|(id, _, _)| id.contains("glm-ocr")) {
        bail!(
            "GLM-OCR has no image part yet. Run: llm add glm-ocr --vision, then restart llm start"
        );
    }
    bail!("GLM-OCR is not installed. Run: llm add glm-ocr")
}

/// Minimal JPEG EXIF orientation tag parser (returns 1..=8, default 1).
fn jpeg_exif_orientation(data: &[u8]) -> u16 {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return 1;
    }
    let mut i = 2usize;
    while i + 4 < data.len() {
        if data[i] != 0xFF {
            break;
        }
        let marker = data[i + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        let seg_len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if seg_len < 2 || i + 2 + seg_len > data.len() {
            break;
        }
        if marker == 0xE1 && seg_len >= 14 && &data[i + 4..i + 10] == b"Exif\0\0" {
            let tiff = &data[i + 10..i + 2 + seg_len];
            let le = match &tiff[0..2] {
                b"II" => true,
                b"MM" => false,
                _ => return 1,
            };
            let ru16 = |off: usize| -> Option<u16> {
                let s = tiff.get(off..off + 2)?;
                Some(if le {
                    u16::from_le_bytes([s[0], s[1]])
                } else {
                    u16::from_be_bytes([s[0], s[1]])
                })
            };
            let ru32 = |off: usize| -> Option<u32> {
                let s = tiff.get(off..off + 4)?;
                Some(if le {
                    u32::from_le_bytes([s[0], s[1], s[2], s[3]])
                } else {
                    u32::from_be_bytes([s[0], s[1], s[2], s[3]])
                })
            };
            let Some(ifd_off) = ru32(4).map(|x| x as usize) else {
                return 1;
            };
            let Some(count) = ru16(ifd_off).map(|x| x as usize) else {
                return 1;
            };
            for idx in 0..count {
                let entry = ifd_off + 2 + idx * 12;
                if ru16(entry) == Some(0x0112) {
                    return ru16(entry + 8).unwrap_or(1);
                }
            }
            return 1;
        }
        i += 2 + seg_len;
    }
    1
}

fn apply_orientation(im: DynamicImage, ori: u16) -> DynamicImage {
    match ori {
        2 => im.fliph(),
        3 => im.rotate180(),
        4 => im.flipv(),
        5 => im.rotate90().fliph(),
        6 => im.rotate90(),
        7 => im.rotate270().fliph(),
        8 => im.rotate270(),
        _ => im,
    }
}

/// Separable box blur matching Pillow's BoxBlur(r) with clamped edges.
fn box_blur_gray(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut tmp = vec![0.0f32; w * h];
    let mut dst = vec![0.0f32; w * h];
    let win = (2 * r + 1) as f32;
    // horizontal pass
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        let mut sum = 0.0f32;
        for dx in -(r as isize)..=(r as isize) {
            let cx = dx.clamp(0, (w - 1) as isize) as usize;
            sum += row[cx];
        }
        tmp[y * w] = sum / win;
        for x in 1..w {
            let rem = (x as isize - r as isize - 1).clamp(0, (w - 1) as isize) as usize;
            let add = (x as isize + r as isize).clamp(0, (w - 1) as isize) as usize;
            sum += row[add] - row[rem];
            tmp[y * w + x] = sum / win;
        }
    }
    // vertical pass
    for x in 0..w {
        let mut sum = 0.0f32;
        for dy in -(r as isize)..=(r as isize) {
            let cy = dy.clamp(0, (h - 1) as isize) as usize;
            sum += tmp[cy * w + x];
        }
        dst[x] = sum / win;
        for y in 1..h {
            let rem = (y as isize - r as isize - 1).clamp(0, (h - 1) as isize) as usize;
            let add = (y as isize + r as isize).clamp(0, (h - 1) as isize) as usize;
            sum += tmp[add * w + x] - tmp[rem * w + x];
            dst[y * w + x] = sum / win;
        }
    }
    dst
}

fn find_columns(im: &DynamicImage) -> Vec<f64> {
    let gray = im.to_luma8();
    let (ow, oh) = gray.dimensions();
    if ow < 10 || oh < 10 {
        return Vec::new();
    }
    let thumb: image::ImageBuffer<Luma<u8>, Vec<u8>> = if ow > 1000 || oh > 1000 {
        DynamicImage::ImageLuma8(gray)
            .thumbnail(1000, 1000)
            .to_luma8()
    } else {
        gray
    };
    let (w, h) = (thumb.width() as usize, thumb.height() as usize);
    let a: Vec<f32> = thumb.as_raw().iter().map(|&v| v as f32).collect();
    let paper = box_blur_gray(&a, w, h, 25);

    let y0 = (h as f64 * 0.03) as usize;
    let y1 = ((h as f64 * 0.97) as usize).max(y0 + 1).min(h);
    let nrows = y1 - y0;
    let half = (w / 60).max(3);
    if w <= 2 * half + 1 {
        return Vec::new();
    }
    let num_x = w - 2 * half;
    let thresh = ((half as f64) * 0.5).max(4.0) as u32;
    let mut busy_counts = vec![0u32; num_x];

    let mut row_pref = vec![0u32; w + 1];
    for y in y0..y1 {
        row_pref[0] = 0;
        let off = y * w;
        for x in 0..w {
            let is_ink = if a[off + x] < paper[off + x] - 40.0 {
                1
            } else {
                0
            };
            row_pref[x + 1] = row_pref[x] + is_ink;
        }
        for i in 0..num_x {
            let near = row_pref[i + 2 * half + 1] - row_pref[i];
            if near > thresh {
                busy_counts[i] += 1;
            }
        }
    }
    let busy: Vec<f64> = busy_counts
        .iter()
        .map(|&c| c as f64 / nrows as f64)
        .collect();
    let xs: Vec<f64> = (0..num_x).map(|i| (i + half) as f64 / w as f64).collect();

    let mut mid: Vec<f64> = busy
        .iter()
        .zip(xs.iter())
        .filter(|&(_, &x)| x > 0.1 && x < 0.9)
        .map(|(&b, _)| b)
        .collect();
    if mid.is_empty() {
        return Vec::new();
    }
    mid.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let med = if mid.len() % 2 == 1 {
        mid[mid.len() / 2]
    } else {
        (mid[mid.len() / 2 - 1] + mid[mid.len() / 2]) / 2.0
    };
    if med <= 0.0 {
        return Vec::new();
    }

    let mut cuts: Vec<f64> = Vec::new();
    let mut start: Option<usize> = None;
    for i in 0..=num_x {
        let is_gap = i < num_x && xs[i] > 0.15 && xs[i] < 0.85 && busy[i] < 0.35 * med;
        if is_gap && start.is_none() {
            start = Some(i);
        } else if !is_gap {
            if let Some(st) = start.take() {
                if xs[i - 1] - xs[st] >= 0.02 {
                    let x = (xs[st] + xs[i - 1]) / 2.0;
                    let rounded = (x * 1000.0).round() / 1000.0;
                    if cuts
                        .last()
                        .map(|&last| rounded - last > 0.2)
                        .unwrap_or(true)
                    {
                        cuts.push(rounded);
                    }
                }
            }
        }
    }
    cuts
}

fn prepare_parts_with_notice(
    path: &Path,
    crop: Option<&str>,
    split: &str,
    max_side: u32,
) -> Result<(Vec<(Vec<u8>, &'static str)>, Option<String>)> {
    let raw = fs::read(path)?;
    let ori = jpeg_exif_orientation(&raw);
    let mut im = apply_orientation(image::load_from_memory(&raw)?, ori);
    im = DynamicImage::ImageRgb8(im.to_rgb8());

    if let Some(c) = crop {
        let vals: Vec<u32> = c.split(',').filter_map(|s| s.trim().parse().ok()).collect();
        if vals.len() != 4 {
            bail!("--crop must be X,Y,WIDTH,HEIGHT in pixels");
        }
        im = im.crop_imm(vals[0], vals[1], vals[2], vals[3]);
    }

    let mut notice = None;
    let cut_fracs: Vec<f64> = match split {
        "auto" | "" => {
            let found = find_columns(&im);
            if !found.is_empty() {
                let pcts: Vec<String> =
                    found.iter().map(|x| format!("{:.0}%", x * 100.0)).collect();
                notice = Some(format!(
                    "Found {} columns (cut at {} of the width; change with --split, or --split none)",
                    found.len() + 1,
                    pcts.join(", ")
                ));
            }
            found
        }
        "none" => Vec::new(),
        custom => {
            let mut v: Vec<f64> = custom
                .split(',')
                .filter_map(|s| s.trim().parse::<f64>().ok())
                .filter(|&x| x > 0.0 && x < 1.0)
                .collect();
            v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            v
        }
    };

    let has_split = !cut_fracs.is_empty();
    let mut bounds = vec![0.0];
    bounds.extend(cut_fracs);
    bounds.push(1.0);

    let (iw, ih) = im.dimensions();
    let mut out = Vec::new();
    for win in bounds.windows(2) {
        let (a, b) = (win[0], win[1]);
        let pad = if has_split { 0.01 } else { 0.0 };
        let x0 = ((a - pad).max(0.0) * iw as f64) as u32;
        let x1 = ((b + pad).min(1.0) * iw as f64) as u32;
        let w = x1.saturating_sub(x0).max(1);
        let mut part = im.crop_imm(x0, 0, w, ih);
        if part.width().max(part.height()) > max_side {
            part = part.thumbnail(max_side, max_side);
        }
        let mut png_bytes = Cursor::new(Vec::new());
        part.write_to(&mut png_bytes, ImageFormat::Png)?;
        out.push((png_bytes.into_inner(), "image/png"));
    }
    Ok((out, notice))
}

fn prepare_parts(
    path: &Path,
    crop: Option<&str>,
    split: &str,
    max_side: u32,
) -> Result<Vec<(Vec<u8>, &'static str)>> {
    let (parts, notice) = prepare_parts_with_notice(path, crop, split, max_side)?;
    if let Some(msg) = notice {
        eprintln!("{msg}");
    }
    Ok(parts)
}

#[derive(Debug, Clone)]
pub enum OcrEvent {
    Notice(String),
    ColumnStart {
        index: usize,
        total: usize,
    },
    Stream(StreamEvent),
    ColumnDone {
        stats: RunStats,
    },
    Done {
        stuck: bool,
        saved_path: Option<String>,
    },
}

#[allow(clippy::too_many_arguments)]
pub async fn run_ocr_streaming(
    api: &ApiClient,
    image_path: &str,
    mode: &str,
    split: &str,
    model_opt: Option<&str>,
    crop: Option<&str>,
    max_tokens: u64,
    out_opt: Option<&str>,
    tx: tokio::sync::mpsc::UnboundedSender<OcrEvent>,
) -> Result<()> {
    let p = Path::new(image_path);
    if !p.is_file() {
        bail!("Not found: {image_path}");
    }
    let latex = mode == "latex";
    let mut model = match model_opt.filter(|s| !s.trim().is_empty()) {
        Some(m) => m.to_string(),
        None if latex => pick_vision_model(api)?,
        None => pick_ocr_model(api)?,
    };
    if latex && model.to_lowercase().contains("qwen") && !model.contains(':') {
        model.push_str(":fast");
    }
    let prompt = if latex || !model.contains("glm-ocr") {
        LATEX_PROMPT
    } else {
        match mode {
            "formula" => "Formula Recognition:",
            "table" => "Table Recognition:",
            _ => "Text Recognition:",
        }
    };

    let p_owned = p.to_path_buf();
    let crop_owned = crop.map(|s| s.to_string());
    let split_owned = split.to_string();
    let (parts, notice) = tokio::task::spawn_blocking(move || {
        prepare_parts_with_notice(&p_owned, crop_owned.as_deref(), &split_owned, 2048)
    })
    .await??;
    if let Some(msg) = notice {
        let _ = tx.send(OcrEvent::Notice(msg));
    }
    if parts.len() > 1 {
        let _ = tx.send(OcrEvent::Notice(format!(
            "Reading with {model}, {} columns one by one",
            parts.len()
        )));
    } else {
        let _ = tx.send(OcrEvent::Notice(format!("Reading with {model}")));
    }

    let fence_start = Regex::new(r"^```(?:latex|tex)?\s*").unwrap();
    let fence_end = Regex::new(r"\s*```\s*$").unwrap();
    let mut texts = Vec::new();
    let mut stuck = false;
    let total = parts.len();

    for (i, (data, mime)) in parts.iter().enumerate() {
        let _ = tx.send(OcrEvent::ColumnStart {
            index: i + 1,
            total,
        });
        let b64 = base64::engine::general_purpose::STANDARD.encode(data);
        let url = format!("data:{mime};base64,{b64}");
        let mut body = json!({
            "model": model,
            "max_tokens": max_tokens,
            "dry_multiplier": 0.8,
            "dry_allowed_length": 4,
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "image_url", "image_url": {"url": url}},
                    {"type": "text", "text": prompt}
                ]
            }]
        });
        if let Some(obj) = body.as_object_mut() {
            if latex {
                obj.insert("temperature".into(), json!(0.2));
                obj.insert("top_p".into(), json!(0.8));
            } else {
                obj.insert("temperature".into(), json!(0));
                obj.insert("top_k".into(), json!(1));
            }
        }
        let tx_ev = tx.clone();
        let (raw_text, _reasoning, stats) = api
            .stream_chat_with_events(body, move |ev| {
                let _ = tx_ev.send(OcrEvent::Stream(ev));
            })
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        let _ = tx.send(OcrEvent::ColumnDone {
            stats: stats.clone(),
        });
        let t1 = fence_start.replace(raw_text.trim(), "").to_string();
        let clean = fence_end.replace(&t1, "").to_string();
        let pred_n = stats
            .timings
            .get("predicted_n")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        stuck |= has_repeat_loop(&clean) || pred_n >= max_tokens;
        texts.push(clean);
    }

    let mut full = texts.join("\n\n");
    let mut saved_path = None;
    if let Some(out_path) = out_opt.filter(|s| !s.trim().is_empty()) {
        if out_path.ends_with(".tex") {
            full = format!(
                "\\documentclass{{article}}\n\\usepackage{{amsmath,amssymb}}\n\\usepackage[utf8]{{inputenc}}\n\\begin{{document}}\n\n{full}\n\n\\end{{document}}\n"
            );
        }
        fs::write(out_path, &full)?;
        saved_path = Some(out_path.to_string());
    }
    let _ = tx.send(OcrEvent::Done { stuck, saved_path });
    Ok(())
}

fn has_repeat_loop(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let tail: String = chars
        .iter()
        .skip(chars.len().saturating_sub(2000))
        .collect();
    let t = tail.trim_end();
    let tc: Vec<char> = t.chars().collect();
    let n = tc.len();
    for chunk_len in 2..=40 {
        if n < chunk_len * 9 {
            continue;
        }
        let pat = &tc[n - chunk_len..n];
        let mut matched = true;
        for rep in 1..9 {
            let start = n - chunk_len * (rep + 1);
            if &tc[start..start + chunk_len] != pat {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
    }
    false
}

pub async fn cmd_ocr(
    api: &ApiClient,
    image_path: &str,
    mode: &str,
    split: &str,
    model_opt: Option<&str>,
    crop: Option<&str>,
    max_tokens: u64,
    out_opt: Option<&str>,
) -> Result<()> {
    let p = Path::new(image_path);
    if !p.is_file() {
        bail!("Not found: {image_path}");
    }
    let latex = mode == "latex";
    let mut model = match model_opt {
        Some(m) => m.to_string(),
        None if latex => pick_vision_model(api)?,
        None => pick_ocr_model(api)?,
    };
    if latex && model.to_lowercase().contains("qwen") && !model.contains(':') {
        model.push_str(":fast");
    }
    let prompt = if latex || !model.contains("glm-ocr") {
        LATEX_PROMPT
    } else {
        match mode {
            "formula" => "Formula Recognition:",
            "table" => "Table Recognition:",
            _ => "Text Recognition:",
        }
    };

    let parts = prepare_parts(p, crop, split, 2048)?;
    if parts.len() > 1 {
        eprintln!("Reading with {model}, {} columns one by one", parts.len());
    } else {
        eprintln!("Reading with {model}");
    }

    let fence_start = Regex::new(r"^```(?:latex|tex)?\s*").unwrap();
    let fence_end = Regex::new(r"\s*```\s*$").unwrap();
    let mut texts = Vec::new();
    let mut stuck = false;

    for (i, (data, mime)) in parts.iter().enumerate() {
        if parts.len() > 1 {
            println!("\n% --- column {} ---", i + 1);
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(data);
        let url = format!("data:{mime};base64,{b64}");
        let mut body = json!({
            "model": model,
            "max_tokens": max_tokens,
            "dry_multiplier": 0.8,
            "dry_allowed_length": 4,
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "image_url", "image_url": {"url": url}},
                    {"type": "text", "text": prompt}
                ]
            }]
        });
        if let Some(obj) = body.as_object_mut() {
            if latex {
                obj.insert("temperature".into(), json!(0.2));
                obj.insert("top_p".into(), json!(0.8));
            } else {
                obj.insert("temperature".into(), json!(0));
                obj.insert("top_k".into(), json!(1));
            }
        }
        let (raw_text, stats) = api
            .stream_chat(body, false, true)
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        println!();
        eprintln!("{}", format_summary(&stats, true));
        let t1 = fence_start.replace(raw_text.trim(), "").to_string();
        let clean = fence_end.replace(&t1, "").to_string();
        let pred_n = stats
            .timings
            .get("predicted_n")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        stuck |= has_repeat_loop(&clean) || pred_n >= max_tokens;
        texts.push(clean);
    }

    let mut full = texts.join("\n\n");
    if stuck {
        eprintln!(
            "\nThe model got stuck repeating itself. Usually this means the image is too hard for it as a whole:\n  \
             - crop to one block of text or one formula (--crop X,Y,W,H) and use --mode formula for math\n  \
             - use a sharper, straight-on photo with even light (handwriting is the hardest case)\n  \
             - or try a general vision model: --model qwen3.5-4b-q4_k_m"
        );
    }
    if let Some(out_path) = out_opt {
        if out_path.ends_with(".tex") {
            full = format!(
                "\\documentclass{{article}}\n\\usepackage{{amsmath,amssymb}}\n\\usepackage[utf8]{{inputenc}}\n\\begin{{document}}\n\n{full}\n\n\\end{{document}}\n"
            );
        }
        fs::write(out_path, full)?;
        let fname = Path::new(out_path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        if out_path.ends_with(".tex") {
            eprintln!("Saved to {out_path} (compile with: pdflatex {fname})");
        } else {
            eprintln!("Saved to {out_path}");
        }
    }
    Ok(())
}
