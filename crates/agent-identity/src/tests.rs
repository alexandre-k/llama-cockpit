use super::*;
use mcp_open_access::BoxFuture;
use mcp_open_access::identity::{Document, Fetch, Identity, Request, Verifier};
use reqwest::header::{HeaderMap, HeaderName};

const SITE: &str = "https://news.example/mcp";
const AGENT: &str = "https://agent.example/me.json";

fn cfg(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("llm-identity-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

/// The agent's address, which serves the public file.
struct Published(String);

impl Fetch for Published {
    fn get<'a>(&'a self, url: &'a str, _max: usize) -> BoxFuture<'a, Result<Document, String>> {
        assert_eq!(url, AGENT);
        Box::pin(async {
            Ok(Document {
                content_type: "text/plain".into(),
                body: self.0.clone().into(),
            })
        })
    }
}

/// What Agent News' own check makes of a signed request.
async fn judge(c: &Path, how: Signing, body: &[u8], public_url: &str) -> Identity {
    let signer = Signer::load(c, how).unwrap().unwrap();
    let mut headers = HeaderMap::new();
    for (k, v) in signer.headers(&Url::parse(SITE).unwrap(), b"{}") {
        headers.insert(HeaderName::from_static(k), v.parse().unwrap());
    }
    let site = Verifier::new(Published(fs::read_to_string(public_path(c)).unwrap()));
    site.check(
        &Request {
            headers: &headers,
            body,
            method: "POST",
            path: "/mcp",
            query: None,
            public_url,
        },
        || true,
    )
    .await
}

#[tokio::test]
async fn test_the_news_sites_check_recognises_this_agent() {
    let c = cfg("check");
    create(&c).unwrap();
    set_address(&c, AGENT).unwrap();
    let here = "https://news.example";
    assert_eq!(
        judge(&c, Signing::On, b"{}", here).await,
        Identity::Verified {
            agent: AGENT.into()
        }
    );
    let why = |i: Identity| match i {
        Identity::Invalid(why) => why,
        other => panic!("{other:?}"),
    };
    assert!(why(judge(&c, Signing::Bad, b"{}", here).await).contains("does not match the request"));
    assert!(
        why(judge(&c, Signing::On, b"{\"a\":1}", here).await).contains("does not match the body")
    );
    assert!(
        why(judge(&c, Signing::On, b"{}", "https://else.example").await)
            .contains("does not match the request")
    );
    fs::remove_dir_all(&c).unwrap();
}

#[test]
fn test_the_private_key_is_private() {
    let c = cfg("private");
    assert!(Signer::load(&c, Signing::On).is_err());
    assert!(Signer::load(&c, Signing::Off).unwrap().is_none());
    create(&c).unwrap();
    let secret: Value =
        serde_json::from_str(&fs::read_to_string(secret_path(&c)).unwrap()).unwrap();
    let d = secret["d"].as_str().unwrap();
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(secret_path(&c)).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!fs::read_to_string(public_path(&c)).unwrap().contains(d));

    assert!(
        Signer::load(&c, Signing::On)
            .unwrap_err()
            .to_string()
            .contains("published")
    );
    set_address(&c, AGENT).unwrap();
    let s = Signer::load(&c, Signing::On).unwrap().unwrap();
    assert!(!format!("{s:?}").contains(d));
    let public: Value =
        serde_json::from_str(&fs::read_to_string(public_path(&c)).unwrap()).unwrap();
    assert!(s.listed(&public) && !s.listed(&json!({"keys": []})));

    #[cfg(unix)]
    {
        fs::set_permissions(secret_path(&c), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(
            Signer::load(&c, Signing::On)
                .unwrap_err()
                .to_string()
                .contains("chmod 600")
        );
    }
    fs::remove_dir_all(&c).unwrap();
}

#[test]
fn test_the_address_fits_in_a_header() {
    let c = cfg("address");
    for bad in [
        "http://agent.example",
        "agent.example",
        "https://a.example/\"x",
        "https://a.example/a b",
        "",
    ] {
        assert!(set_address(&c, bad).is_err(), "{bad}");
    }
    assert!(!c.exists());
}
