use super::*;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc::unbounded_channel;

const REVISION: &str = "0123456789abcdef0123456789abcdef01234567";

fn cfg(name: &str) -> AppConfig {
    let mut c = crate::config::test_config();
    c.llm_home = std::env::temp_dir().join(format!("llm-github-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&c.llm_home);
    c
}

/// What a stand-in GitHub was sent: method and path, who was signed in, and the body.
type Seen = Arc<Mutex<Vec<(String, String, String)>>>;

/// Answers as GitHub's docs say, with these answers to the wait for approval, in turn.
async fn hub(waits: Vec<Value>) -> (String, Seen) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let seen = Seen::default();
    let (log, mut waits) = (seen.clone(), waits.into_iter());
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let mut buf = Vec::new();
            let (head, body) = loop {
                let mut part = [0; 4096];
                let n = s.read(&mut part).await.unwrap();
                buf.extend_from_slice(&part[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let len = head.lines().find_map(|l| {
                    l.to_lowercase()
                        .strip_prefix("content-length:")
                        .map(|n| n.trim().parse::<usize>().unwrap())
                });
                if body.len() >= len.unwrap_or(0) {
                    break (head.to_string(), body.to_string());
                }
            };
            let what = head
                .lines()
                .next()
                .unwrap()
                .trim_end_matches(" HTTP/1.1")
                .to_string();
            let who = head
                .lines()
                .find_map(|l| l.strip_prefix("authorization: Bearer "))
                .unwrap_or("")
                .to_string();
            let gist = json!({"id": "g1", "owner": {"login": "me"}, "files": {FILE: {"raw_url": format!("https://gist.githubusercontent.com/me/g1/raw/{REVISION}/{FILE}")}}});
            let (status, v) = match what.as_str() {
                "POST /login/device/code" => (
                    200,
                    json!({"device_code": "dev-secret", "user_code": "WDJB-MJHT", "verification_uri": "https://github.com/login/device", "expires_in": 900, "interval": 0}),
                ),
                "POST /login/oauth/access_token" => (
                    200,
                    waits.next().unwrap_or(json!({"error": "expired_token"})),
                ),
                _ if who == "old" => (401, json!({"message": "Bad credentials"})),
                "POST /gists" => (201, gist),
                "PATCH /gists/g1" => (200, gist),
                _ => (404, json!({"message": "Not Found"})),
            };
            log.lock().unwrap().push((what, who, body));
            let v = v.to_string();
            let _ = s
                .write_all(
                    format!(
                        "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{v}",
                        v.len()
                    )
                    .as_bytes(),
                )
                .await;
        }
    });
    (url, seen)
}

fn at(url: &str, client: Option<&str>, gh: &str) -> GitHub {
    GitHub::at(url, url, client.map(String::from), gh).unwrap()
}

/// A stand-in `gh` that prints a token.
fn fake_gh(c: &AppConfig, script: &str) -> String {
    let p = c.llm_home.join("gh");
    fs::write(&p, format!("#!/bin/sh\n{script}\n")).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
    p.display().to_string()
}

#[tokio::test]
async fn test_signs_in_publishes_and_updates_the_same_gist() {
    let c = cfg("flow");
    identity::create(&c).unwrap();
    let secret: Value =
        serde_json::from_str(&fs::read_to_string(c.llm_home.join("agent-key.json")).unwrap())
            .unwrap();
    let d = secret["d"].as_str().unwrap();
    let (url, seen) = hub(vec![
        json!({"error": "authorization_pending"}),
        json!({"access_token": "tok-1", "token_type": "bearer", "scope": "gist"}),
    ])
    .await;
    let g = at(&url, Some("client-1"), "/no/gh");
    let (tx, mut rx) = unbounded_channel();

    assert!(!is_published(&c));
    g.publish(&c, &tx).await.unwrap();
    assert!(
        std::iter::from_fn(|| rx.try_recv().ok())
            .any(|e| matches!(e, AgentEvent::Code { code, .. } if code == "WDJB-MJHT"))
    );
    // The address has no revision in it, so it always gives the newest file.
    let address = format!("https://gist.githubusercontent.com/me/g1/raw/{FILE}");
    assert_eq!(identity::address(&c).as_deref(), Some(address.as_str()));
    assert!(is_published(&c));
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(token_path(&c)).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // A new key goes to the same gist, with the same sign-in.
    let first = public_file(&c).unwrap();
    identity::create(&c).unwrap();
    assert!(g.publish(&c, &tx).await.unwrap().contains("ten minutes"));
    let second = public_file(&c).unwrap();
    assert_ne!(first, second);

    let seen = seen.lock().unwrap().clone();
    let whats: Vec<&str> = seen.iter().map(|s| s.0.as_str()).collect();
    assert_eq!(
        whats,
        [
            "POST /login/device/code",
            "POST /login/oauth/access_token",
            "POST /login/oauth/access_token",
            "POST /gists",
            "PATCH /gists/g1"
        ]
    );
    // It asks for gists and nothing more.
    assert_eq!(seen[0].2, "client_id=client-1&scope=gist");
    // One file goes up, with the public key in it, and the private key is in nothing that was sent.
    for (s, content) in [(&seen[3], &first), (&seen[4], &second)] {
        let v: Value = serde_json::from_str(&s.2).unwrap();
        assert_eq!(
            (s.1.as_str(), &v["files"]),
            ("tok-1", &json!({FILE: {"content": content}}))
        );
    }
    assert_eq!(
        serde_json::from_str::<Value>(&seen[3].2).unwrap()["public"],
        false
    );
    assert!(seen.iter().all(|s| !s.2.contains(d)));

    assert!(sign_out(&c).unwrap() && !sign_out(&c).unwrap());
    assert!(!token_path(&c).exists() && is_published(&c));
    fs::remove_dir_all(&c.llm_home).unwrap();
}

#[test]
fn test_only_public_fields_can_be_published() {
    let c = cfg("public");
    assert!(public_file(&c).is_err());
    identity::create(&c).unwrap();
    // Even with the private key copied over the public file.
    let secret: Value =
        serde_json::from_str(&fs::read_to_string(c.llm_home.join("agent-key.json")).unwrap())
            .unwrap();
    let mut key = secret.clone();
    key["note"] = json!("mine");
    fs::write(
        identity::public_path(&c),
        json!({"keys": [key], "more": secret}).to_string(),
    )
    .unwrap();
    let out = public_file(&c).unwrap();
    assert!(
        !out.contains(secret["d"].as_str().unwrap())
            && !out.contains("mine")
            && !out.contains("more")
    );
    let v: Value = serde_json::from_str(&out).unwrap();
    let mut fields: Vec<&String> = v["keys"][0].as_object().unwrap().keys().collect();
    fields.sort();
    assert_eq!(fields, ["crv", "kid", "kty", "x"]);
    // What is shown before the yes is what goes up.
    let plan = at("http://127.0.0.1:9", None, "gh").plan(&c).unwrap();
    assert!(plan.contains(&out) && plan.contains("user name"));
    fs::write(
        identity::public_path(&c),
        json!({"keys": [{"x": "junk"}]}).to_string(),
    )
    .unwrap();
    assert!(public_file(&c).is_err());
    fs::remove_dir_all(&c.llm_home).unwrap();
}

#[tokio::test]
async fn test_without_a_client_id_it_uses_gh_and_keeps_nothing() {
    let c = cfg("gh");
    identity::create(&c).unwrap();
    let (url, seen) = hub(vec![]).await;
    let (tx, _rx) = unbounded_channel();
    let gh = fake_gh(
        &c,
        "[ \"$*\" = 'auth token --hostname github.com' ] && echo gh-token",
    );
    at(&url, None, &gh).publish(&c, &tx).await.unwrap();
    assert_eq!(seen.lock().unwrap()[0].1, "gh-token");
    assert!(!token_path(&c).exists());
    let dir: String = fs::read_dir(&c.llm_home)
        .unwrap()
        .map(|f| f.unwrap().path())
        .filter(|p| !p.ends_with("gh"))
        .map(|p| fs::read_to_string(p).unwrap())
        .collect();
    assert!(!dir.contains("gh-token"));

    let gh = fake_gh(&c, "echo not logged in >&2; exit 1");
    assert!(
        at(&url, None, &gh)
            .publish(&c, &tx)
            .await
            .unwrap_err()
            .contains("gh auth login")
    );
    fs::remove_dir_all(&c.llm_home).unwrap();
}

#[tokio::test]
async fn test_renews_or_drops_an_old_sign_in() {
    let c = cfg("renew");
    identity::create(&c).unwrap();
    let (tx, _rx) = unbounded_channel();
    let save = |v: Value| identity::write_private(&token_path(&c), &v.to_string()).unwrap();

    save(json!({"access_token": "gone", "refresh_token": "r1", "ends": 1}));
    let (url, seen) = hub(vec![
        json!({"access_token": "tok-2", "refresh_token": "r2", "expires_in": 28800}),
    ])
    .await;
    at(&url, Some("client-1"), "/no/gh")
        .publish(&c, &tx)
        .await
        .unwrap();
    assert!(seen.lock().unwrap()[0].2.contains("refresh_token=r1"));
    assert_eq!(seen.lock().unwrap()[1].1, "tok-2");

    // Turned off on GitHub's side: the sign-in is dropped, and the next try asks again.
    save(json!({"access_token": "old"}));
    assert!(
        at(&url, Some("client-1"), "/no/gh")
            .publish(&c, &tx)
            .await
            .unwrap_err()
            .contains("sign in anew")
    );
    assert!(!token_path(&c).exists());
    fs::remove_dir_all(&c.llm_home).unwrap();
}

#[tokio::test]
async fn test_says_no_plainly() {
    let c = cfg("no");
    identity::create(&c).unwrap();
    let (tx, _rx) = unbounded_channel();
    for (error, words) in [
        ("access_denied", "turned the sign-in down"),
        ("expired_token", "ended before"),
        ("device_flow_disabled", "Enable Device Flow"),
    ] {
        let (url, seen) = hub(vec![json!({"error": error})]).await;
        assert!(
            at(&url, Some("x"), "/no/gh")
                .publish(&c, &tx)
                .await
                .unwrap_err()
                .contains(words)
        );
        assert!(!seen.lock().unwrap().iter().any(|s| s.0.contains("gists")));
    }
    assert!(identity::address(&c).is_none() && !token_path(&c).exists());
    assert_eq!(format!("{:?}", Token("abc".into())), "Token(hidden)");
    fs::remove_dir_all(&c.llm_home).unwrap();
}

#[test]
fn test_the_newest_address() {
    let raw = format!("https://gist.githubusercontent.com/me/g1/raw/{REVISION}/{FILE}");
    assert_eq!(
        newest(&raw).unwrap(),
        format!("https://gist.githubusercontent.com/me/g1/raw/{FILE}")
    );
    for bad in [
        "",
        "http://gist.githubusercontent.com/me/g1/raw/x/f",
        "https://else.example/me/g1/raw/x/f",
        "https://gist.githubusercontent.com/me",
    ] {
        assert!(newest(bad).is_none(), "{bad}");
    }
}
