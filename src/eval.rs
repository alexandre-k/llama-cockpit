use crate::api::ApiClient;
use anyhow::{Result, bail};
use chrono::Local;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

fn lang_name(code: &str) -> &str {
    match code {
        "en" => "English",
        "ja" => "Japanese",
        "es" => "Spanish",
        "pt" => "Portuguese",
        "zh" => "Chinese",
        "fr" => "French",
        "hi" => "Hindi",
        "de" => "German",
        "th" => "Thai",
        "km" => "Khmer",
        "vi" => "Vietnamese",
        other => other,
    }
}

const GLOSS: &[&str] = &[
    "The city council approved a new budget on Tuesday, but several members warned that public transport fares could rise next year.",
    "Sorry I'm late: the train stopped for twenty minutes because of heavy rain. Could we start the meeting at three instead?",
    "Honestly, the movie was better than I expected, although the ending felt a bit rushed.",
];

fn source_texts(lang: &str) -> Option<&'static [&'static str; 3]> {
    match lang {
        "ja" => Some(&[
            "市議会は火曜日に新しい予算案を可決したが、複数の議員が来年は公共交通機関の運賃が上がる可能性があると警告した。",
            "遅れてすみません。大雨のせいで電車が20分止まってしまいました。会議を3時からにしてもらえますか？",
            "正直に言うと、映画は思っていたより良かったけど、結末は少し駆け足な感じがした。",
        ]),
        "es" => Some(&[
            "El ayuntamiento aprobó el martes un nuevo presupuesto, pero varios concejales advirtieron que las tarifas del transporte público podrían subir el próximo año.",
            "Perdón por llegar tarde: el tren se detuvo veinte minutos por la lluvia intensa. ¿Podríamos empezar la reunión a las tres?",
            "La verdad, la película fue mejor de lo que esperaba, aunque el final me pareció un poco apresurado.",
        ]),
        "pt" => Some(&[
            "A câmara municipal aprovou um novo orçamento na terça-feira, mas vários vereadores alertaram que as tarifas do transporte público podem subir no próximo ano.",
            "Desculpe o atraso: o trem ficou parado vinte minutos por causa da chuva forte. Podemos começar a reunião às três?",
            "Sinceramente, o filme foi melhor do que eu esperava, embora o final tenha parecido um pouco apressado.",
        ]),
        "zh" => Some(&[
            "市议会周二批准了新的预算，但多名议员警告说，明年公共交通票价可能会上涨。",
            "抱歉我来晚了——因为大雨，火车停了二十分钟。我们能不能改到三点开会？",
            "说实话，这部电影比我预想的要好，不过结尾感觉有点仓促。",
        ]),
        "fr" => Some(&[
            "Le conseil municipal a approuvé mardi un nouveau budget, mais plusieurs élus ont averti que les tarifs des transports en commun pourraient augmenter l'an prochain.",
            "Désolé pour le retard : le train s'est arrêté vingt minutes à cause de fortes pluies. Pourrait-on plutôt commencer la réunion à quinze heures ?",
            "Franchement, le film était meilleur que ce à quoi je m'attendais, même si la fin m'a paru un peu bâclée.",
        ]),
        "hi" => Some(&[
            "नगर परिषद ने मंगलवार को नया बजट मंज़ूर किया, लेकिन कई सदस्यों ने चेतावनी दी कि अगले साल सार्वजनिक परिवहन का किराया बढ़ सकता है।",
            "देर से आने के लिए माफ़ कीजिए — तेज़ बारिश की वजह से ट्रेन बीस मिनट तक रुकी रही। क्या हम मीटिंग तीन बजे शुरू कर सकते हैं?",
            "सच कहूँ तो फ़िल्म मेरी उम्मीद से बेहतर थी, हालाँकि अंत थोड़ा जल्दबाज़ी में लगा।",
        ]),
        _ => None,
    }
}

fn reference_texts(lang: &str) -> Option<&'static [&'static str; 3]> {
    match lang {
        "en" => Some(&[
            "The city council approved a new budget on Tuesday, but several members warned that public transport fares could rise next year.",
            "Sorry I'm late: the train stopped for twenty minutes because of heavy rain. Could we start the meeting at three instead?",
            "Honestly, the movie was better than I expected, although the ending felt a bit rushed.",
        ]),
        "de" => Some(&[
            "Der Stadtrat hat am Dienstag einen neuen Haushalt beschlossen, doch mehrere Mitglieder warnten, dass die Fahrpreise im öffentlichen Nahverkehr im nächsten Jahr steigen könnten.",
            "Entschuldigung für die Verspätung: Der Zug stand wegen starken Regens zwanzig Minuten still. Könnten wir das Treffen stattdessen um drei Uhr beginnen?",
            "Ehrlich gesagt war der Film besser, als ich erwartet hatte, auch wenn das Ende etwas überhastet wirkte.",
        ]),
        _ => None,
    }
}

fn script_regex(lang: &str) -> Option<&'static str> {
    match lang {
        "ja" => Some(r"[\u{3040}-\u{30FF}\u{4E00}-\u{9FFF}]"),
        "zh" => Some(r"[\u{4E00}-\u{9FFF}]"),
        "th" => Some(r"[\u{0E00}-\u{0E7F}]"),
        "km" => Some(r"[\u{1780}-\u{17FF}]"),
        "hi" => Some(r"[\u{0900}-\u{097F}]"),
        "vi" => Some(r"[ăâđêôơưạảấầẩẫậắằẳẵặẹẻẽếềểễệỉịọỏốồổỗộớờởỡợụủứừửữựỳỵỷỹ]"),
        _ => None,
    }
}

pub const DEFAULT_PAIRS: &[&str] = &[
    "ja-en", "es-en", "pt-en", "zh-en", "ja-th", "es-km", "fr-vi", "hi-de",
];
const CODE_SUFFIX: &str =
    "\n\nReply with only the code in one ```python block. No explanation, no example usage.";

struct CodingTask {
    name: &'static str,
    prompt: &'static str,
    tests: &'static [&'static str],
}

const CODING: &[CodingTask] = &[
    CodingTask {
        name: "is_palindrome",
        prompt: "Write a Python function `is_palindrome(s: str) -> bool` that returns True if `s` reads the same forwards and backwards, ignoring case, spaces and punctuation.",
        tests: &[
            "assert is_palindrome('A man, a plan, a canal: Panama')",
            "assert is_palindrome('')",
            "assert not is_palindrome('hello')",
            "assert is_palindrome('No lemon, no melon')",
            "assert not is_palindrome('ab')",
        ],
    },
    CodingTask {
        name: "merge_intervals",
        prompt: "Write a Python function `merge_intervals(intervals: list[list[int]]) -> list[list[int]]` that merges overlapping or touching intervals and returns them sorted by start.",
        tests: &[
            "assert merge_intervals([[1,3],[2,6],[8,10],[15,18]]) == [[1,6],[8,10],[15,18]]",
            "assert merge_intervals([[1,4],[4,5]]) == [[1,5]]",
            "assert merge_intervals([]) == []",
            "assert merge_intervals([[5,7],[1,2]]) == [[1,2],[5,7]]",
            "assert merge_intervals([[1,10],[2,3]]) == [[1,10]]",
        ],
    },
    CodingTask {
        name: "top_words",
        prompt: "Write a Python function `top_words(text: str, n: int) -> list[tuple[str, int]]` that returns the `n` most frequent words (lowercased, letters and apostrophes only) as (word, count) pairs, most frequent first, ties broken alphabetically.",
        tests: &[
            "assert top_words('the cat and the hat', 2) == [('the', 2), ('and', 1)]",
            "assert top_words('b a b a c', 3) == [('a', 2), ('b', 2), ('c', 1)]",
            "assert top_words('Hello, hello! HELLO.', 1) == [('hello', 3)]",
            "assert top_words('', 3) == []",
        ],
    },
    CodingTask {
        name: "parse_duration",
        prompt: "Write a Python function `parse_duration(s: str) -> int` that converts strings like '1h30m', '45s' or '2h5s' into a number of seconds. Each unit (h, m, s) appears at most once, in that order. Raise ValueError for anything invalid, including an empty string.",
        tests: &[
            "assert parse_duration('1h30m') == 5400",
            "assert parse_duration('45s') == 45",
            "assert parse_duration('2h5s') == 7205",
            "assert parse_duration('1h2m3s') == 3723",
            "try:\n    parse_duration('')\n    raise AssertionError('empty string accepted')\nexcept ValueError:\n    pass",
            "try:\n    parse_duration('5x')\n    raise AssertionError('5x accepted')\nexcept ValueError:\n    pass",
        ],
    },
    CodingTask {
        name: "roman_to_int",
        prompt: "Write a Python function `roman_to_int(s: str) -> int` that converts a Roman numeral (I to MMMCMXCIX) to an integer.",
        tests: &[
            "assert roman_to_int('III') == 3",
            "assert roman_to_int('LVIII') == 58",
            "assert roman_to_int('MCMXCIV') == 1994",
            "assert roman_to_int('IX') == 9",
            "assert roman_to_int('MMMCMXCIX') == 3999",
        ],
    },
];

struct ChatTask {
    name: &'static str,
    msgs: &'static [(&'static str, &'static str)],
    check_kind: &'static str,
    check_val: &'static str,
}

const CHAT: &[ChatTask] = &[
    ChatTask {
        name: "explain",
        msgs: &[(
            "user",
            "Explain to a 12-year-old why the sky is blue, in 3 or 4 sentences.",
        )],
        check_kind: "lang",
        check_val: "en",
    },
    ChatTask {
        name: "ja-advice",
        msgs: &[(
            "user",
            "週末に京都で一日だけ過ごすなら、どこに行くべき？3つ提案して、それぞれ一言で理由も教えて。",
        )],
        check_kind: "lang",
        check_val: "ja",
    },
    ChatTask {
        name: "es-message",
        msgs: &[(
            "user",
            "Escribe un mensaje breve y amable para cancelar una cena con un amigo esta noche.",
        )],
        check_kind: "lang",
        check_val: "es",
    },
    ChatTask {
        name: "memory",
        msgs: &[
            ("user", "Hi, I'm Lena and I'm allergic to peanuts."),
            (
                "assistant",
                "Nice to meet you, Lena! Thanks for telling me about your peanut allergy.",
            ),
            (
                "user",
                "Suggest one quick snack I could eat now, and say my name in your answer.",
            ),
        ],
        check_kind: "contains",
        check_val: "Lena",
    },
    ChatTask {
        name: "reasoning",
        msgs: &[(
            "user",
            "A bat and a ball cost 1.10 euros in total. The bat costs 1.00 euro more than the ball. How much does the ball cost? Answer in one sentence.",
        )],
        check_kind: "contains",
        check_val: "0.05|0,05|5 cent|five cent",
    },
];

#[derive(Clone)]
enum PlanItem {
    Coding(&'static CodingTask),
    Chat(&'static ChatTask),
    Translation { s: String, t: String, i: usize },
}

pub fn chrf(hyp: &str, ref_s: &str) -> f64 {
    let h: Vec<char> = hyp
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(|c| c.to_lowercase())
        .collect();
    let r: Vec<char> = ref_s
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(|c| c.to_lowercase())
        .collect();
    if h.is_empty() || r.is_empty() {
        return 0.0;
    }
    let mut ps = Vec::new();
    let mut rs = Vec::new();
    for k in 1..=6 {
        if h.len() < k || r.len() < k {
            continue;
        }
        let mut hg: HashMap<&[char], usize> = HashMap::new();
        let mut rg: HashMap<&[char], usize> = HashMap::new();
        for w in h.windows(k) {
            *hg.entry(w).or_insert(0) += 1;
        }
        for w in r.windows(k) {
            *rg.entry(w).or_insert(0) += 1;
        }
        let matched: usize = hg
            .iter()
            .map(|(g, &c)| c.min(*rg.get(g).unwrap_or(&0)))
            .sum();
        let htot: usize = hg.values().sum();
        let rtot: usize = rg.values().sum();
        ps.push(matched as f64 / htot as f64);
        rs.push(matched as f64 / rtot as f64);
    }
    if ps.is_empty() {
        return 0.0;
    }
    let p = ps.iter().sum::<f64>() / ps.len() as f64;
    let rr = rs.iter().sum::<f64>() / rs.len() as f64;
    if p + rr == 0.0 {
        0.0
    } else {
        100.0 * 5.0 * p * rr / (4.0 * p + rr)
    }
}

fn clean_text(text: &str) -> String {
    let re = Regex::new(r"(?s)<think>.*?</think>").unwrap();
    let t = re.replace_all(text, "").trim().to_string();
    let chars: Vec<char> = t.chars().collect();
    if chars.len() > 2 && "\"“「『".contains(chars[0]) && "\"”」』".contains(*chars.last().unwrap())
    {
        chars[1..chars.len() - 1]
            .iter()
            .collect::<String>()
            .trim()
            .to_string()
    } else {
        t
    }
}

fn extract_code(text: &str) -> String {
    let re = Regex::new(r"(?s)```(?:python|py)?\s*\n(.*?)```").unwrap();
    re.captures_iter(text)
        .filter_map(|c| c.get(1).map(|m| m.as_str()))
        .max_by_key(|s| s.len())
        .map(|s| s.to_string())
        .unwrap_or_else(|| text.to_string())
}

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn run_python_tests(code: &str, tests: &[&str]) -> (usize, usize, String) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("llm-eval-{}-{nanos}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    let _guard = TempDirGuard(dir.clone());

    let mut passed = 0usize;
    let mut log = Vec::new();
    for (idx, t) in tests.iter().enumerate() {
        let prog = format!("{code}\n\n{t}\n");
        let mut cmd = tokio::process::Command::new("python3");
        cmd.args(["-I", "-c", &prog])
            .current_dir(&dir)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(|| {
                let cpu = libc::rlimit {
                    rlim_cur: 10,
                    rlim_max: 10,
                };
                libc::setrlimit(libc::RLIMIT_CPU, &cpu);
                let mem = libc::rlimit {
                    rlim_cur: 1 << 30,
                    rlim_max: 1 << 30,
                };
                libc::setrlimit(libc::RLIMIT_AS, &mem);
                let fsz = libc::rlimit {
                    rlim_cur: 1 << 20,
                    rlim_max: 1 << 20,
                };
                libc::setrlimit(libc::RLIMIT_FSIZE, &fsz);
                Ok(())
            });
        }
        let first_line = t.lines().next().unwrap_or("");
        let (ok, killed, err) = match cmd.spawn() {
            Err(e) => (false, false, e.to_string()),
            Ok(child) => {
                match tokio::time::timeout(Duration::from_secs(15), child.wait_with_output()).await
                {
                    Err(_) => (false, true, "timed out".to_string()),
                    Ok(Err(e)) => (false, false, e.to_string()),
                    Ok(Ok(out)) => {
                        let ok = out.status.success();
                        #[cfg(unix)]
                        let killed = out.status.signal().is_some();
                        #[cfg(not(unix))]
                        let killed = false;
                        let stderr = String::from_utf8_lossy(&out.stderr);
                        let last = stderr
                            .trim()
                            .lines()
                            .last()
                            .unwrap_or(if killed {
                                "killed (CPU or memory limit)"
                            } else {
                                ""
                            })
                            .to_string();
                        (ok, killed, last)
                    }
                }
            }
        };
        if ok {
            passed += 1;
            log.push(format!("PASS {first_line}"));
        } else {
            log.push(format!("FAIL {first_line}   -> {err}"));
        }
        if killed && idx + 1 < tests.len() {
            log.push(format!(
                "(stopped: the code hangs or uses too much CPU or memory; {} tests skipped)",
                tests.len() - idx - 1
            ));
            break;
        }
    }
    (passed, tests.len(), log.join("\n"))
}

fn tr_prompt(text: &str, tgt: &str) -> String {
    format!(
        "Translate the following segment into {}, without additional explanation: {text}",
        lang_name(tgt)
    )
}

async fn ask(
    api: &ApiClient,
    model: &str,
    msgs: Value,
    fast: bool,
    max_tokens: Option<u64>,
) -> Result<(String, Value), (bool, String)> {
    let thinking =
        model.starts_with("qwen3.5") || model.starts_with("qwen3.6") || model.starts_with("qwen4");
    let mid = if fast && thinking {
        format!("{model}:fast")
    } else {
        model.to_string()
    };
    let mut body = json!({"model": mid, "messages": msgs});
    if let Some(mx) = max_tokens {
        body.as_object_mut()
            .unwrap()
            .insert("max_tokens".into(), json!(mx));
    }
    match api.stream_chat(body, false, false).await {
        Ok((ans, st)) => {
            let tm = &st.timings;
            let sp = json!({
                "tps": tm.get("predicted_per_second").and_then(|v| v.as_f64()).unwrap_or(0.0),
                "tokens": tm.get("predicted_n").and_then(|v| v.as_u64()).unwrap_or(0),
                "think": st.think_tokens,
                "secs": st.t_total,
                "load": st.t_load,
            });
            Ok((ans, sp))
        }
        Err(crate::api::ApiError::Connection(e)) => Err((true, e)),
        Err(e) => Err((false, e.to_string())),
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn summarize(results: &Value) -> Vec<(String, String, String, String, String, usize)> {
    let models = results
        .get("models")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let items = results
        .get("items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut rows = Vec::new();
    for mv in models {
        let m = mv.as_str().unwrap_or("").to_string();
        let its: Vec<&Value> = items
            .iter()
            .filter(|i| i.get("model").and_then(|v| v.as_str()) == Some(&m))
            .collect();
        let cod: Vec<&&Value> = its
            .iter()
            .filter(|i| {
                i.get("kind").and_then(|v| v.as_str()) == Some("coding")
                    && i.get("passed").and_then(|v| v.as_u64()).is_some()
            })
            .collect();
        let cht: Vec<&&Value> = its
            .iter()
            .filter(|i| {
                i.get("kind").and_then(|v| v.as_str()) == Some("chat")
                    && i.get("ok").and_then(|v| v.as_bool()).is_some()
            })
            .collect();
        let trn: Vec<&&Value> = its
            .iter()
            .filter(|i| {
                i.get("kind").and_then(|v| v.as_str()) == Some("translation")
                    && i.get("score").and_then(|v| v.as_f64()).is_some()
            })
            .collect();
        let tps: Vec<f64> = its
            .iter()
            .filter_map(|i| {
                i.get("speed")
                    .and_then(|s| s.get("tps"))
                    .and_then(|v| v.as_f64())
            })
            .filter(|&x| x > 0.0)
            .collect();
        let errors = its.iter().filter(|i| i.get("error").is_some()).count();

        let cod_s = if cod.is_empty() {
            "-".into()
        } else {
            let p: u64 = cod
                .iter()
                .filter_map(|i| i.get("passed").and_then(|v| v.as_u64()))
                .sum();
            let t: u64 = cod
                .iter()
                .filter_map(|i| i.get("total").and_then(|v| v.as_u64()))
                .sum();
            format!("{p}/{t} tests")
        };
        let cht_s = if cht.is_empty() {
            "-".into()
        } else {
            let ok = cht
                .iter()
                .filter(|i| i.get("ok").and_then(|v| v.as_bool()) == Some(true))
                .count();
            format!("{ok}/{} checks", cht.len())
        };
        let trn_s = if trn.is_empty() {
            "-".into()
        } else {
            let sum: f64 = trn
                .iter()
                .filter_map(|i| i.get("score").and_then(|v| v.as_f64()))
                .sum();
            format!("{:.1}", sum / trn.len() as f64)
        };
        let tps_s = if tps.is_empty() {
            "-".into()
        } else {
            format!("{:.1}", tps.iter().sum::<f64>() / tps.len() as f64)
        };
        rows.push((m, cod_s, cht_s, trn_s, tps_s, errors));
    }
    rows
}

fn print_summary(results: &Value) {
    eprintln!("\nSummary");
    eprintln!(
        "  {:<34} {:<12} {:<11} {:<12} {:<6} errors",
        "model", "coding", "chat", "translation", "tok/s"
    );
    for (m, c, ch, tr, tps, err) in summarize(results) {
        eprintln!("  {m:<34} {c:<12} {ch:<11} {tr:<12} {tps:<6} {err}");
    }
}

fn write_report(results: &Value, path: &PathBuf) {
    let models: Vec<String> = results
        .get("models")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let items = results
        .get("items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut by: BTreeMap<(String, String), HashMap<String, Value>> = BTreeMap::new();
    let mut order: Vec<(String, String)> = Vec::new();
    for it in items {
        let k = (
            it.get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            it.get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        );
        if !by.contains_key(&k) {
            order.push(k.clone());
        }
        let m = it
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        by.entry(k).or_default().insert(m, it);
    }

    let badge = |ok: bool, text: &str| {
        format!(
            "<span class=\"b {}\">{}</span>",
            if ok { "ok" } else { "bad" },
            esc(text)
        )
    };
    let speed_html = |it: &Value| {
        let sp = it.get("speed").unwrap_or(&Value::Null);
        let tps = sp.get("tps").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let secs = sp.get("secs").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let think = sp.get("think").and_then(|v| v.as_u64()).unwrap_or(0);
        let mut s = format!("{tps:.1} tok/s · {secs:.1}s");
        if think > 0 {
            s.push_str(&format!(" · {think} thinking tokens"));
        }
        format!("<div class=\"sp\">{s}</div>")
    };

    let mut parts = String::new();
    for (kind, title, intro) in [
        (
            "coding",
            "Coding",
            "Each answer is run against unit tests in a throwaway folder (10 s CPU and 1 GB memory limit).",
        ),
        (
            "chat",
            "Conversation",
            "Automatic checks are simple (right language, remembers a name, correct answer): read the answers too.",
        ),
        (
            "translation",
            "Translation",
            "chrF is a 0-100 character-overlap score against the reference (or, for Thai, Khmer and Vietnamese, the back-translation against the English meaning). Above ~60 is usually good; compare models rather than trusting the number.",
        ),
    ] {
        let keys: Vec<&(String, String)> = order.iter().filter(|(k, _)| k == kind).collect();
        if keys.is_empty() {
            continue;
        }
        parts.push_str(&format!(
            "<h2>{title}</h2><p class='intro'>{}</p>",
            esc(intro)
        ));
        for key in keys {
            let map = &by[key];
            let first = map.values().next().unwrap();
            let mut head = format!("<h3>{}</h3>", esc(&key.1));
            if kind == "coding" {
                head.push_str(&format!(
                    "<div class='q'>{}</div>",
                    esc(first.get("prompt").and_then(|v| v.as_str()).unwrap_or(""))
                ));
            } else if kind == "chat" {
                if let Some(hist) = first.get("history").and_then(|v| v.as_array()) {
                    for h in hist {
                        let role = h.get("role").and_then(|v| v.as_str()).unwrap_or("");
                        let ct = h.get("content").and_then(|v| v.as_str()).unwrap_or("");
                        head.push_str(&format!(
                            "<div class='h'><b>{}:</b> {}</div>",
                            esc(role),
                            esc(ct)
                        ));
                    }
                }
                head.push_str(&format!(
                    "<div class='q'><b>user:</b> {}</div>",
                    esc(first.get("prompt").and_then(|v| v.as_str()).unwrap_or(""))
                ));
            } else {
                let s = first.get("src_lang").and_then(|v| v.as_str()).unwrap_or("");
                let t = first.get("tgt_lang").and_then(|v| v.as_str()).unwrap_or("");
                let src = first.get("source").and_then(|v| v.as_str()).unwrap_or("");
                let gloss = first.get("gloss").and_then(|v| v.as_str()).unwrap_or("");
                let ref_s = first.get("reference").and_then(|v| v.as_str());
                head.push_str(&format!(
                    "<div class='q'><b>{} → {}</b><br>{}",
                    esc(lang_name(s)),
                    esc(lang_name(t)),
                    esc(src)
                ));
                if ref_s != Some(gloss) {
                    head.push_str(&format!("<div class='gl'>Meaning: {}</div>", esc(gloss)));
                }
                if let Some(rf) = ref_s {
                    head.push_str(&format!("<div class='gl'>Reference: {}</div>", esc(rf)));
                }
                head.push_str("</div>");
            }

            let mut cells = String::new();
            for m in &models {
                let Some(it) = map.get(m) else {
                    cells.push_str("<td></td>");
                    continue;
                };
                if let Some(err) = it.get("error").and_then(|v| v.as_str()) {
                    cells.push_str(&format!(
                        "<td>{}<pre>{}</pre></td>",
                        badge(false, "error"),
                        esc(err)
                    ));
                    continue;
                }
                let mut c = String::new();
                if kind == "coding" {
                    if let (Some(p), Some(t)) = (
                        it.get("passed").and_then(|v| v.as_u64()),
                        it.get("total").and_then(|v| v.as_u64()),
                    ) {
                        c.push_str(&badge(p == t, &format!("{p}/{t} tests")));
                    }
                    c.push_str(&format!(
                        "<pre class='code'>{}</pre><details><summary>test log</summary><pre>{}</pre></details>",
                        esc(it.get("output").and_then(|v| v.as_str()).unwrap_or("")),
                        esc(it.get("log").and_then(|v| v.as_str()).unwrap_or(""))
                    ));
                } else if kind == "chat" {
                    let ok = it.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                    let chk = it.get("check").and_then(|v| v.as_str()).unwrap_or("");
                    c.push_str(&badge(ok, &format!("{} {chk}", if ok { "✓" } else { "✗" })));
                    c.push_str(&format!(
                        "<div class='a'>{}</div>",
                        esc(it.get("output").and_then(|v| v.as_str()).unwrap_or(""))
                    ));
                } else {
                    if let Some(sc) = it.get("score").and_then(|v| v.as_f64()) {
                        c.push_str(&badge(sc >= 55.0, &format!("chrF {sc}")));
                    }
                    if it.get("script_ok").and_then(|v| v.as_bool()) == Some(false) {
                        let tl = it.get("tgt_lang").and_then(|v| v.as_str()).unwrap_or("");
                        c.push_str(&badge(false, &format!("not in {} script", lang_name(tl))));
                    }
                    c.push_str(&format!(
                        "<div class='a big'>{}</div>",
                        esc(it.get("output").and_then(|v| v.as_str()).unwrap_or(""))
                    ));
                    if let Some(back) = it.get("back").and_then(|v| v.as_str()) {
                        let by_m = it.get("back_by").and_then(|v| v.as_str()).unwrap_or("");
                        c.push_str(&format!(
                            "<div class='gl'>Back to English ({}): {}</div>",
                            esc(by_m),
                            esc(back)
                        ));
                    }
                }
                cells.push_str(&format!("<td>{c}{}</td>", speed_html(it)));
            }
            let ths: String = models
                .iter()
                .map(|m| format!("<th>{}</th>", esc(m)))
                .collect();
            parts.push_str(&format!(
                "{head}<table><tr>{ths}</tr><tr>{cells}</tr></table>"
            ));
        }
    }

    let srows: String = summarize(results)
        .into_iter()
        .map(|(m, c, ch, tr, tps, err)| {
            format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{err}</td></tr>",
                esc(&m),
                esc(&c),
                esc(&ch),
                esc(&tr),
                esc(&tps)
            )
        })
        .collect();
    let stamp = results.get("stamp").and_then(|v| v.as_str()).unwrap_or("");
    let fast = results
        .get("fast")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let doc = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Model test {stamp}</title>\
        <style>\
        body{{font:15px/1.5 system-ui,sans-serif;max-width:1400px;margin:2em auto;padding:0 1em;color:#222}}\
        h1{{font-size:1.5em}} h2{{margin-top:2em;border-bottom:2px solid #ddd}} h3{{margin:1.5em 0 .3em}}\
        table{{border-collapse:collapse;width:100%;table-layout:fixed}} th,td{{border:1px solid #ddd;padding:.6em;vertical-align:top}}\
        th{{background:#f4f4f4;text-align:left}} pre{{white-space:pre-wrap;font-size:13px;margin:.4em 0}}\
        .code{{background:#f7f7f9;padding:.5em}} .q{{background:#f0f4ff;padding:.6em;border-radius:4px}}\
        .h{{color:#666;font-size:.9em}} .gl{{color:#555;font-size:.9em;margin-top:.3em}} .a{{white-space:pre-wrap}} .big{{font-size:1.1em}}\
        .sp{{color:#888;font-size:.8em;margin-top:.5em}} .intro{{color:#555}}\
        .b{{display:inline-block;padding:0 .5em;border-radius:3px;font-size:.85em;margin:0 .3em .3em 0}}\
        .ok{{background:#d7f5dd;color:#145c26}} .bad{{background:#fde2e1;color:#8a1c1c}}\
        </style></head><body>\
        <h1>Model test · {stamp}</h1>\
        <p>{} · thinking {} for coding and chat · translation always without thinking</p>\
        <table><tr><th>Model</th><th>Coding</th><th>Conversation</th><th>Translation (avg chrF)</th><th>Avg tok/s</th><th>Errors</th></tr>{srows}</table>\
        {parts}</body></html>",
        esc(&models.join(", ")),
        if fast { "off" } else { "on (Qwen models)" },
    );
    let _ = fs::write(path, doc);
}

#[derive(Debug, Clone)]
pub struct BenchRunResult {
    pub run: usize,
    pub reading_tps: f64,
    pub writing_tps: f64,
    pub t_load: f64,
}

#[derive(Debug, Clone)]
pub enum BenchEvent {
    Status(String),
    RunDone(BenchRunResult),
}

pub async fn run_bench_streaming(
    api: &ApiClient,
    model: &str,
    tx: tokio::sync::mpsc::UnboundedSender<BenchEvent>,
) -> Result<()> {
    let para = "The regional parliament debated a proposal on Tuesday to expand public transport funding, \
                with supporters citing congestion data and opponents warning about the cost to taxpayers. ";
    let text = (0..60)
        .map(|i| format!("[{i}] {para}"))
        .collect::<Vec<_>>()
        .join(" ");
    let req_model = if model.starts_with("qwen3.5")
        || model.starts_with("qwen3.6")
        || model.starts_with("qwen4")
    {
        format!("{model}:fast")
    } else {
        model.to_string()
    };
    let body = json!({
        "model": req_model,
        "max_tokens": 300,
        "cache_prompt": false,
        "messages": [{"role": "user", "content": format!("Summarise in 5 bullet points:\n\n{text}")}],
    });
    for run in 1..=2 {
        let _ = tx.send(BenchEvent::Status(format!(
            "Running pass {run}/2 for {model}..."
        )));
        let tx_ev = tx.clone();
        let (_, _, st) = api
            .stream_chat_with_events(body.clone(), move |ev| {
                if let crate::api::StreamEvent::Status(s) = ev {
                    let _ = tx_ev.send(BenchEvent::Status(format!("Run {run}/2: {s}")));
                }
            })
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        let rps = st
            .timings
            .get("prompt_per_second")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let pps = st
            .timings
            .get("predicted_per_second")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let _ = tx.send(BenchEvent::RunDone(BenchRunResult {
            run,
            reading_tps: rps,
            writing_tps: pps,
            t_load: st.t_load,
        }));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct EvalConfig {
    pub what: String,
    pub models: Vec<String>,
    pub judge: Option<String>,
    pub pairs: Vec<String>,
    pub fast: bool,
    pub step: bool,
    pub no_run: bool,
}

#[derive(Debug, Clone)]
pub struct EvalItemRow {
    pub kind: String,
    pub name: String,
    pub model: String,
    pub tps: f64,
    pub secs: f64,
    pub verdict: String,
    pub is_ok: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct EvalSummaryRow {
    pub model: String,
    pub coding: String,
    pub chat: String,
    pub translation: String,
    pub tps: String,
    pub errors: usize,
}

#[derive(Debug, Clone)]
pub enum EvalEvent {
    Started {
        total: usize,
        report_path: PathBuf,
    },
    Status(String),
    ItemDone {
        index: usize,
        total: usize,
        row: EvalItemRow,
        summary: Vec<EvalSummaryRow>,
    },
    StepPause {
        index: usize,
        total: usize,
        name: String,
        output_preview: String,
        test_log: String,
    },
    BackTranslationStart {
        count: usize,
    },
    BackTranslationUpdate {
        done: usize,
        total: usize,
        model: String,
        name: String,
        score: Option<f64>,
        summary: Vec<EvalSummaryRow>,
    },
    Finished {
        report_path: PathBuf,
        summary: Vec<EvalSummaryRow>,
        cancelled: bool,
    },
}

fn summarize_rows(results: &Value) -> Vec<EvalSummaryRow> {
    summarize(results)
        .into_iter()
        .map(
            |(model, coding, chat, translation, tps, errors)| EvalSummaryRow {
                model,
                coding,
                chat,
                translation,
                tps,
                errors,
            },
        )
        .collect()
}

async fn ask_silent(
    api: &ApiClient,
    model: &str,
    msgs: Value,
    fast: bool,
    max_tokens: Option<u64>,
    tx: &tokio::sync::mpsc::UnboundedSender<EvalEvent>,
    label: &str,
) -> Result<(String, Value), (bool, String)> {
    let thinking =
        model.starts_with("qwen3.5") || model.starts_with("qwen3.6") || model.starts_with("qwen4");
    let mid = if fast && thinking {
        format!("{model}:fast")
    } else {
        model.to_string()
    };
    let mut body = json!({"model": mid, "messages": msgs});
    if let Some(mx) = max_tokens {
        body.as_object_mut()
            .unwrap()
            .insert("max_tokens".into(), json!(mx));
    }
    let tx_ev = tx.clone();
    let label_owned = label.to_string();
    match api
        .stream_chat_with_events(body, move |ev| {
            if let crate::api::StreamEvent::Status(s) = ev {
                let _ = tx_ev.send(EvalEvent::Status(format!("{label_owned}: {s}")));
            }
        })
        .await
    {
        Ok((ans, _reasoning, st)) => {
            let tm = &st.timings;
            let sp = json!({
                "tps": tm.get("predicted_per_second").and_then(|v| v.as_f64()).unwrap_or(0.0),
                "tokens": tm.get("predicted_n").and_then(|v| v.as_u64()).unwrap_or(0),
                "think": st.think_tokens,
                "secs": st.t_total,
                "load": st.t_load,
            });
            Ok((ans, sp))
        }
        Err(crate::api::ApiError::Connection(e)) => Err((true, e)),
        Err(e) => Err((false, e.to_string())),
    }
}

pub async fn run_eval_streaming(
    api: ApiClient,
    config: EvalConfig,
    tx: tokio::sync::mpsc::UnboundedSender<EvalEvent>,
    mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
    mut step_rx: tokio::sync::mpsc::UnboundedReceiver<()>,
) -> Result<()> {
    if config.models.is_empty() {
        bail!("Select at least one model.");
    }
    for p in &config.pairs {
        let mut sp = p.split('-');
        let s = sp.next().unwrap_or("");
        let t = sp.next().unwrap_or("");
        if source_texts(s).is_none()
            || !matches!(
                t,
                "en" | "ja" | "es" | "pt" | "zh" | "fr" | "hi" | "de" | "th" | "km" | "vi"
            )
        {
            bail!("Unknown pair '{p}'.");
        }
    }

    let stamp = Local::now().format("%Y%m%d_%H%M%S").to_string();
    let out_dir = api.cfg.llm_home.join("evals").join(&stamp);
    fs::create_dir_all(&out_dir)?;
    let jpath = out_dir.join("results.json");
    let rpath = out_dir.join("report.html");

    let mut plan: Vec<PlanItem> = Vec::new();
    if config.what == "all" || config.what == "coding" {
        for task in CODING {
            plan.push(PlanItem::Coding(task));
        }
    }
    if config.what == "all" || config.what == "chat" {
        for task in CHAT {
            plan.push(PlanItem::Chat(task));
        }
    }
    if config.what == "all" || config.what == "translation" {
        for p in &config.pairs {
            let mut sp = p.split('-');
            let s = sp.next().unwrap_or("").to_string();
            let t = sp.next().unwrap_or("").to_string();
            for i in 0..GLOSS.len() {
                plan.push(PlanItem::Translation {
                    s: s.clone(),
                    t: t.clone(),
                    i,
                });
            }
        }
    }

    let total = plan.len() * config.models.len();
    let _ = tx.send(EvalEvent::Started {
        total,
        report_path: rpath.clone(),
    });

    let mut results = json!({
        "models": config.models,
        "stamp": stamp,
        "what": config.what,
        "fast": config.fast,
        "items": [],
    });
    let mut cancelled = false;

    let mut k = 0usize;
    'models_loop: for model in &config.models {
        for item_plan in &plan {
            if cancel_rx.try_recv().is_ok() {
                cancelled = true;
                break 'models_loop;
            }
            k += 1;
            let (kind, name) = match item_plan {
                PlanItem::Coding(t) => ("coding", t.name.to_string()),
                PlanItem::Chat(t) => ("chat", t.name.to_string()),
                PlanItem::Translation { s, t, i } => ("translation", format!("{s}-{t} #{}", i + 1)),
            };
            let label = format!("[{k}/{total}] {model} · {kind} {name}");
            let _ = tx.send(EvalEvent::Status(format!("Running {label}")));

            let mut item = json!({"kind": kind, "name": name, "model": model});
            let mut conn_err = false;
            let mut is_ok: Option<bool> = None;
            let mut out_preview = String::new();
            let mut test_log = String::new();

            let verdict = match item_plan {
                PlanItem::Coding(task) => {
                    let msgs = json!([{"role": "user", "content": format!("{}{CODE_SUFFIX}", task.prompt)}]);
                    let ask_res = tokio::select! {
                        r = ask_silent(&api, model, msgs, config.fast, None, &tx, &label) => r,
                        _ = &mut cancel_rx => {
                            cancelled = true;
                            break 'models_loop;
                        }
                    };
                    match ask_res {
                        Ok((ans, sp)) => {
                            let code = extract_code(&ans);
                            out_preview = code.clone();
                            item["prompt"] = json!(task.prompt);
                            item["output"] = json!(code);
                            item["speed"] = sp;
                            if config.no_run {
                                item["passed"] = Value::Null;
                                item["total"] = json!(task.tests.len());
                                item["log"] = json!("not run (--no-run)");
                                test_log = "not run (--no-run)".into();
                                "not run".to_string()
                            } else {
                                let (p_, t_, log) = run_python_tests(&code, task.tests).await;
                                item["passed"] = json!(p_);
                                item["total"] = json!(t_);
                                item["log"] = json!(log);
                                test_log = log;
                                is_ok = Some(p_ == t_);
                                format!("{p_}/{t_} tests")
                            }
                        }
                        Err((is_conn, e)) => {
                            conn_err = is_conn;
                            item["error"] = json!(e);
                            is_ok = Some(false);
                            short_err(&e)
                        }
                    }
                }
                PlanItem::Chat(task) => {
                    let msgs_json: Vec<Value> = task
                        .msgs
                        .iter()
                        .map(|(r, c)| json!({"role": r, "content": c}))
                        .collect();
                    let ask_res = tokio::select! {
                        r = ask_silent(&api, model, json!(msgs_json), config.fast, None, &tx, &label) => r,
                        _ = &mut cancel_rx => {
                            cancelled = true;
                            break 'models_loop;
                        }
                    };
                    match ask_res {
                        Ok((ans, sp)) => {
                            let clean = clean_text(&ans);
                            out_preview = clean.clone();
                            let ok = if task.check_kind == "lang" {
                                if let Some(pat) = script_regex(task.check_val) {
                                    Regex::new(pat).unwrap().is_match(&clean)
                                } else if task.check_val == "es" {
                                    Regex::new(r"(?i)\b(el|la|que|de|y|una|un)\b")
                                        .unwrap()
                                        .is_match(&clean)
                                } else {
                                    Regex::new(r"(?i)\b(the|is|and|light)\b")
                                        .unwrap()
                                        .is_match(&clean)
                                }
                            } else {
                                Regex::new(&format!("(?i){}", task.check_val))
                                    .unwrap()
                                    .is_match(&clean)
                            };
                            let chk = if task.check_kind == "lang" {
                                format!("answers in {}", lang_name(task.check_val))
                            } else {
                                format!(
                                    "mentions {}",
                                    task.check_val.split('|').next().unwrap_or("")
                                )
                            };
                            let hist: Vec<Value> = task.msgs[..task.msgs.len().saturating_sub(1)]
                                .iter()
                                .map(|(r, c)| json!({"role": r, "content": c}))
                                .collect();
                            item["prompt"] = json!(task.msgs.last().map(|(_, c)| *c).unwrap_or(""));
                            item["history"] = json!(hist);
                            item["output"] = json!(clean);
                            item["speed"] = sp;
                            item["check"] = json!(chk);
                            item["ok"] = json!(ok);
                            is_ok = Some(ok);
                            format!("{} ({chk})", if ok { "ok" } else { "CHECK FAILED" })
                        }
                        Err((is_conn, e)) => {
                            conn_err = is_conn;
                            item["error"] = json!(e);
                            is_ok = Some(false);
                            short_err(&e)
                        }
                    }
                }
                PlanItem::Translation { s, t, i } => {
                    let src = source_texts(s).unwrap()[*i];
                    let msgs = json!([{"role": "user", "content": tr_prompt(src, t)}]);
                    let ask_res = tokio::select! {
                        r = ask_silent(&api, model, msgs, true, Some(600), &tx, &label) => r,
                        _ = &mut cancel_rx => {
                            cancelled = true;
                            break 'models_loop;
                        }
                    };
                    match ask_res {
                        Ok((ans, sp)) => {
                            let clean = clean_text(&ans);
                            out_preview = clean.clone();
                            let script_ok = script_regex(t)
                                .map(|pat| Regex::new(pat).unwrap().is_match(&clean));
                            item["src_lang"] = json!(s);
                            item["tgt_lang"] = json!(t);
                            item["source"] = json!(src);
                            item["gloss"] = json!(GLOSS[*i]);
                            item["output"] = json!(clean);
                            item["speed"] = sp;
                            item["script_ok"] = match script_ok {
                                Some(b) => json!(b),
                                None => Value::Null,
                            };
                            let mut v = if let Some(refs) = reference_texts(t) {
                                let sc = (chrf(&clean, refs[*i]) * 10.0).round() / 10.0;
                                item["reference"] = json!(refs[*i]);
                                item["score"] = json!(sc);
                                is_ok = Some(sc >= 55.0 && script_ok != Some(false));
                                format!("chrF {sc}")
                            } else {
                                if script_ok == Some(false) {
                                    is_ok = Some(false);
                                }
                                "back-translation pending".to_string()
                            };
                            if script_ok == Some(false) {
                                v.push_str(&format!(" · NOT in {} script", lang_name(t)));
                            }
                            v
                        }
                        Err((is_conn, e)) => {
                            conn_err = is_conn;
                            item["error"] = json!(e);
                            is_ok = Some(false);
                            short_err(&e)
                        }
                    }
                }
            };

            let tps = item
                .get("speed")
                .and_then(|s| s.get("tps"))
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let secs = item
                .get("speed")
                .and_then(|s| s.get("secs"))
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            if let Some(arr) = results.get_mut("items").and_then(|v| v.as_array_mut()) {
                arr.push(item);
            }
            let _ = fs::write(
                &jpath,
                serde_json::to_string_pretty(&results).unwrap_or_default(),
            );
            let _ = tx.send(EvalEvent::ItemDone {
                index: k,
                total,
                row: EvalItemRow {
                    kind: kind.to_string(),
                    name: name.clone(),
                    model: model.clone(),
                    tps,
                    secs,
                    verdict,
                    is_ok,
                },
                summary: summarize_rows(&results),
            });

            if conn_err {
                break;
            }
            if config.step {
                let preview: String = out_preview.chars().take(1500).collect();
                let _ = tx.send(EvalEvent::StepPause {
                    index: k,
                    total,
                    name,
                    output_preview: preview,
                    test_log,
                });
                tokio::select! {
                    opt = step_rx.recv() => {
                        if opt.is_none() {
                            cancelled = true;
                            break 'models_loop;
                        }
                    }
                    _ = &mut cancel_rx => {
                        cancelled = true;
                        break 'models_loop;
                    }
                }
            }
        }
    }

    if !cancelled {
        let mut todo_indices = Vec::new();
        if let Some(arr) = results.get("items").and_then(|v| v.as_array()) {
            for (idx, it) in arr.iter().enumerate() {
                if it.get("kind").and_then(|v| v.as_str()) == Some("translation")
                    && it.get("reference").is_none()
                    && it
                        .get("output")
                        .and_then(|v| v.as_str())
                        .map(|s| !s.is_empty())
                        .unwrap_or(false)
                {
                    todo_indices.push(idx);
                }
            }
        }
        if !todo_indices.is_empty() {
            let bt_total = todo_indices.len();
            let _ = tx.send(EvalEvent::BackTranslationStart { count: bt_total });
            for (j, idx) in todo_indices.iter().enumerate() {
                if cancel_rx.try_recv().is_ok() {
                    cancelled = true;
                    break;
                }
                let (out_txt, m_name, name, gloss) = {
                    let it = &results["items"][*idx];
                    (
                        it["output"].as_str().unwrap_or("").to_string(),
                        it["model"].as_str().unwrap_or("").to_string(),
                        it["name"].as_str().unwrap_or("").to_string(),
                        it["gloss"].as_str().unwrap_or("").to_string(),
                    )
                };
                let judge = config
                    .judge
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&m_name);
                let msgs = json!([{"role": "user", "content": tr_prompt(&out_txt, "en")}]);
                let label = format!("back-tr {}/{} {name}", j + 1, bt_total);
                let ask_res = tokio::select! {
                    r = ask_silent(&api, judge, msgs, true, Some(600), &tx, &label) => r,
                    _ = &mut cancel_rx => {
                        cancelled = true;
                        break;
                    }
                };
                let score_opt = match ask_res {
                    Ok((back, _)) => {
                        let cb = clean_text(&back);
                        let sc = (chrf(&cb, &gloss) * 10.0).round() / 10.0;
                        results["items"][*idx]["back"] = json!(cb);
                        results["items"][*idx]["back_by"] = json!(judge);
                        results["items"][*idx]["score"] = json!(sc);
                        Some(sc)
                    }
                    Err((_, e)) => {
                        let flat: String = e
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(400)
                            .collect();
                        results["items"][*idx]["back"] = json!(format!("ERROR: {flat}"));
                        None
                    }
                };
                let _ = fs::write(
                    &jpath,
                    serde_json::to_string_pretty(&results).unwrap_or_default(),
                );
                let _ = tx.send(EvalEvent::BackTranslationUpdate {
                    done: j + 1,
                    total: bt_total,
                    model: m_name,
                    name,
                    score: score_opt,
                    summary: summarize_rows(&results),
                });
            }
        }
    }

    write_report(&results, &rpath);
    let _ = fs::write(
        &jpath,
        serde_json::to_string_pretty(&results).unwrap_or_default(),
    );
    let _ = tx.send(EvalEvent::Finished {
        report_path: rpath,
        summary: summarize_rows(&results),
        cancelled,
    });
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn cmd_eval(
    api: &ApiClient,
    what: &str,
    models_arg: Option<&str>,
    judge_opt: Option<&str>,
    pairs_opt: Option<&str>,
    fast: bool,
    step: bool,
    no_run: bool,
) -> Result<()> {
    let raw_models = models_arg
        .map(|s| s.to_string())
        .unwrap_or_else(|| api.cfg.default_model());
    let models: Vec<String> = raw_models
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if models.is_empty() {
        bail!("No model given. Use --models NAME (see: llm models)");
    }
    let pairs_vec: Vec<String> = match pairs_opt {
        Some(p) => p
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        None => DEFAULT_PAIRS.iter().map(|s| s.to_string()).collect(),
    };
    for p in &pairs_vec {
        let mut sp = p.split('-');
        let s = sp.next().unwrap_or("");
        let t = sp.next().unwrap_or("");
        if source_texts(s).is_none()
            || !matches!(
                t,
                "en" | "ja" | "es" | "pt" | "zh" | "fr" | "hi" | "de" | "th" | "km" | "vi"
            )
        {
            bail!(
                "Unknown pair '{p}'. Sources: ja, es, pt, zh, fr, hi; targets: en, ja, es, pt, zh, fr, hi, de, th, km, vi"
            );
        }
    }

    let stamp = Local::now().format("%Y%m%d_%H%M%S").to_string();
    let out_dir = api.cfg.llm_home.join("evals").join(&stamp);
    fs::create_dir_all(&out_dir)?;
    let jpath = out_dir.join("results.json");
    let rpath = out_dir.join("report.html");

    let mut plan: Vec<PlanItem> = Vec::new();
    if what == "all" || what == "coding" {
        for task in CODING {
            plan.push(PlanItem::Coding(task));
        }
    }
    if what == "all" || what == "chat" {
        for task in CHAT {
            plan.push(PlanItem::Chat(task));
        }
    }
    if what == "all" || what == "translation" {
        for p in &pairs_vec {
            let mut sp = p.split('-');
            let s = sp.next().unwrap_or("").to_string();
            let t = sp.next().unwrap_or("").to_string();
            for i in 0..GLOSS.len() {
                plan.push(PlanItem::Translation {
                    s: s.clone(),
                    t: t.clone(),
                    i,
                });
            }
        }
    }

    let total = plan.len() * models.len();
    eprintln!(
        "{} tests x {} model(s). Report: {}",
        plan.len(),
        models.len(),
        rpath.display()
    );

    let mut results = json!({
        "models": models,
        "stamp": stamp,
        "what": what,
        "fast": fast,
        "items": [],
    });

    let run_fut = run_all(
        api,
        &models,
        &plan,
        total,
        judge_opt,
        fast,
        step,
        no_run,
        &mut results,
        &jpath,
    );
    tokio::select! {
        _ = run_fut => {}
        _ = tokio::signal::ctrl_c() => {
            eprintln!("\n  Stopped: writing the report with the tests finished so far.");
        }
    }

    write_report(&results, &rpath);
    print_summary(&results);
    eprintln!("\nReport: {}   (open it in a browser)", rpath.display());
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_all(
    api: &ApiClient,
    models: &[String],
    plan: &[PlanItem],
    total: usize,
    judge_opt: Option<&str>,
    fast: bool,
    step: bool,
    no_run: bool,
    results: &mut Value,
    jpath: &PathBuf,
) {
    let mut k = 0usize;
    for model in models {
        eprintln!("\n== {model}");
        for item_plan in plan {
            k += 1;
            let (kind, name) = match item_plan {
                PlanItem::Coding(t) => ("coding", t.name.to_string()),
                PlanItem::Chat(t) => ("chat", t.name.to_string()),
                PlanItem::Translation { s, t, i } => ("translation", format!("{s}-{t} #{}", i + 1)),
            };
            let mut item = json!({"kind": kind, "name": name, "model": model});
            let mut conn_err = false;
            let verdict = match item_plan {
                PlanItem::Coding(task) => {
                    let msgs = json!([{"role": "user", "content": format!("{}{CODE_SUFFIX}", task.prompt)}]);
                    match ask(api, model, msgs, fast, None).await {
                        Ok((ans, sp)) => {
                            let code = extract_code(&ans);
                            item["prompt"] = json!(task.prompt);
                            item["output"] = json!(code);
                            item["speed"] = sp;
                            if no_run {
                                item["passed"] = Value::Null;
                                item["total"] = json!(task.tests.len());
                                item["log"] = json!("not run (--no-run)");
                                "not run".to_string()
                            } else {
                                let (p_, t_, log) = run_python_tests(&code, task.tests).await;
                                item["passed"] = json!(p_);
                                item["total"] = json!(t_);
                                item["log"] = json!(log);
                                format!("{p_}/{t_} tests")
                            }
                        }
                        Err((is_conn, e)) => {
                            conn_err = is_conn;
                            item["error"] = json!(e);
                            short_err(&e)
                        }
                    }
                }
                PlanItem::Chat(task) => {
                    let msgs_json: Vec<Value> = task
                        .msgs
                        .iter()
                        .map(|(r, c)| json!({"role": r, "content": c}))
                        .collect();
                    match ask(api, model, json!(msgs_json), fast, None).await {
                        Ok((ans, sp)) => {
                            let clean = clean_text(&ans);
                            let ok = if task.check_kind == "lang" {
                                if let Some(pat) = script_regex(task.check_val) {
                                    Regex::new(pat).unwrap().is_match(&clean)
                                } else if task.check_val == "es" {
                                    Regex::new(r"(?i)\b(el|la|que|de|y|una|un)\b")
                                        .unwrap()
                                        .is_match(&clean)
                                } else {
                                    Regex::new(r"(?i)\b(the|is|and|light)\b")
                                        .unwrap()
                                        .is_match(&clean)
                                }
                            } else {
                                Regex::new(&format!("(?i){}", task.check_val))
                                    .unwrap()
                                    .is_match(&clean)
                            };
                            let chk = if task.check_kind == "lang" {
                                format!("answers in {}", lang_name(task.check_val))
                            } else {
                                format!(
                                    "mentions {}",
                                    task.check_val.split('|').next().unwrap_or("")
                                )
                            };
                            let hist: Vec<Value> = task.msgs[..task.msgs.len().saturating_sub(1)]
                                .iter()
                                .map(|(r, c)| json!({"role": r, "content": c}))
                                .collect();
                            item["prompt"] = json!(task.msgs.last().map(|(_, c)| *c).unwrap_or(""));
                            item["history"] = json!(hist);
                            item["output"] = json!(clean);
                            item["speed"] = sp;
                            item["check"] = json!(chk);
                            item["ok"] = json!(ok);
                            format!("{} ({chk})", if ok { "ok" } else { "CHECK FAILED" })
                        }
                        Err((is_conn, e)) => {
                            conn_err = is_conn;
                            item["error"] = json!(e);
                            short_err(&e)
                        }
                    }
                }
                PlanItem::Translation { s, t, i } => {
                    let src = source_texts(s).unwrap()[*i];
                    let msgs = json!([{"role": "user", "content": tr_prompt(src, t)}]);
                    match ask(api, model, msgs, true, Some(600)).await {
                        Ok((ans, sp)) => {
                            let clean = clean_text(&ans);
                            let script_ok = script_regex(t)
                                .map(|pat| Regex::new(pat).unwrap().is_match(&clean));
                            item["src_lang"] = json!(s);
                            item["tgt_lang"] = json!(t);
                            item["source"] = json!(src);
                            item["gloss"] = json!(GLOSS[*i]);
                            item["output"] = json!(clean);
                            item["speed"] = sp;
                            item["script_ok"] = match script_ok {
                                Some(b) => json!(b),
                                None => Value::Null,
                            };
                            let mut v = if let Some(refs) = reference_texts(t) {
                                let sc = (chrf(&clean, refs[*i]) * 10.0).round() / 10.0;
                                item["reference"] = json!(refs[*i]);
                                item["score"] = json!(sc);
                                format!("chrF {sc}")
                            } else {
                                "back-translation pending".to_string()
                            };
                            if script_ok == Some(false) {
                                v.push_str(&format!(" · NOT in {} script", lang_name(t)));
                            }
                            v
                        }
                        Err((is_conn, e)) => {
                            conn_err = is_conn;
                            item["error"] = json!(e);
                            short_err(&e)
                        }
                    }
                }
            };

            let tps = item
                .get("speed")
                .and_then(|s| s.get("tps"))
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let secs = item
                .get("speed")
                .and_then(|s| s.get("secs"))
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            eprintln!(
                "  [{k}/{total}] {kind:<11} {name:<16} {tps:5.1} tok/s  {secs:5.1}s  {verdict}"
            );
            if step {
                let out_s: String = item
                    .get("output")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .chars()
                    .take(1500)
                    .collect();
                eprintln!("\n{out_s}\n");
                if let Some(lg) = item
                    .get("log")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    eprintln!("{lg}\n");
                }
                eprint!("  Enter for the next test (Ctrl+C to stop) ");
                let _ = io::stderr().flush();
                let mut dummy = String::new();
                let _ = io::stdin().read_line(&mut dummy);
            }
            if let Some(arr) = results.get_mut("items").and_then(|v| v.as_array_mut()) {
                arr.push(item);
            }
            let _ = fs::write(
                jpath,
                serde_json::to_string_pretty(results).unwrap_or_default(),
            );
            if conn_err {
                break;
            }
        }
    }

    // Back-translation pass
    let mut todo_indices = Vec::new();
    if let Some(arr) = results.get("items").and_then(|v| v.as_array()) {
        for (idx, it) in arr.iter().enumerate() {
            if it.get("kind").and_then(|v| v.as_str()) == Some("translation")
                && it.get("reference").is_none()
                && it
                    .get("output")
                    .and_then(|v| v.as_str())
                    .map(|s| !s.is_empty())
                    .unwrap_or(false)
            {
                todo_indices.push(idx);
            }
        }
    }
    if !todo_indices.is_empty() {
        eprintln!(
            "\n== back-translation to English for checking ({} items)",
            todo_indices.len()
        );
        for (j, idx) in todo_indices.iter().enumerate() {
            let (out_txt, m_name, name, gloss) = {
                let it = &results["items"][*idx];
                (
                    it["output"].as_str().unwrap_or("").to_string(),
                    it["model"].as_str().unwrap_or("").to_string(),
                    it["name"].as_str().unwrap_or("").to_string(),
                    it["gloss"].as_str().unwrap_or("").to_string(),
                )
            };
            let judge = judge_opt.unwrap_or(&m_name);
            let msgs = json!([{"role": "user", "content": tr_prompt(&out_txt, "en")}]);
            match ask(api, judge, msgs, true, Some(600)).await {
                Ok((back, _)) => {
                    let cb = clean_text(&back);
                    let sc = (chrf(&cb, &gloss) * 10.0).round() / 10.0;
                    results["items"][*idx]["back"] = json!(cb);
                    results["items"][*idx]["back_by"] = json!(judge);
                    results["items"][*idx]["score"] = json!(sc);
                    eprintln!(
                        "  [{}/{}] {m_name} {name:<10} back-chrF {sc}",
                        j + 1,
                        todo_indices.len()
                    );
                }
                Err((_, e)) => {
                    let flat: String = e
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(400)
                        .collect();
                    results["items"][*idx]["back"] = json!(format!("ERROR: {flat}"));
                }
            }
            let _ = fs::write(
                jpath,
                serde_json::to_string_pretty(results).unwrap_or_default(),
            );
        }
    }
}

fn short_err(e: &str) -> String {
    let picked: Vec<&str> = e
        .lines()
        .map(|l| l.trim())
        .filter(|l| l.starts_with("Why:") || l.starts_with("Server said:"))
        .collect();
    if !picked.is_empty() {
        let joined: String = picked.join(" · ").chars().take(300).collect();
        format!("ERROR: {joined}")
    } else {
        format!("ERROR: {}", e.lines().next().unwrap_or(e))
    }
}

pub async fn cmd_bench(api: &ApiClient, model_opt: Option<&str>) -> Result<()> {
    let model = model_opt
        .map(|s| s.to_string())
        .unwrap_or_else(|| api.cfg.default_model());
    let para = "The regional parliament debated a proposal on Tuesday to expand public transport funding, \
                with supporters citing congestion data and opponents warning about the cost to taxpayers. ";
    let text = (0..60)
        .map(|i| format!("[{i}] {para}"))
        .collect::<Vec<_>>()
        .join(" ");
    let req_model = if model.starts_with("qwen3.5")
        || model.starts_with("qwen3.6")
        || model.starts_with("qwen4")
    {
        format!("{model}:fast")
    } else {
        model.clone()
    };
    let body = json!({
        "model": req_model,
        "max_tokens": 300,
        "cache_prompt": false,
        "messages": [{"role": "user", "content": format!("Summarise in 5 bullet points:\n\n{text}")}],
    });
    eprintln!("Speed test for {model} (first run includes loading the model) ...");
    for run in 1..=2 {
        let (_, st) = api
            .stream_chat(body.clone(), false, false)
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        let rps = st
            .timings
            .get("prompt_per_second")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let pps = st
            .timings
            .get("predicted_per_second")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let extra = if run == 1 {
            format!(" · {:.0}s until first output", st.t_load)
        } else {
            String::new()
        };
        eprintln!(
            "  run {run}: reading {} tok/s · writing {pps:.1} tok/s{extra}",
            crate::api::fmt_num(rps.round() as u64)
        );
    }
    eprintln!(
        "  (writing speed is what you feel while it answers; reading speed decides the wait before it starts)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_chrf_identical() {
        assert!((chrf("hello world", "hello world") - 100.0).abs() < 1e-6);
    }

    #[test]
    fn test_chrf_multibyte() {
        let sc = chrf("市議会は予算を可決した", "市議会は新しい予算案を可決した");
        assert!(sc > 30.0 && sc < 100.0);
    }
}
