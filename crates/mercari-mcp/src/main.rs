//! Independent Mercari Japan (`jp.mercari.com`) MCP stdio server.
//!
//! Implements Model Context Protocol (JSON-RPC 2.0 over stdin/stdout) with:
//! - `mercari_search`: Search `api.mercari.jp/v2/entities:search` using RFC 9449 DPoP ES256 JWTs
//! - `mercari_get_item`: Fetch full item details (`api.mercari.jp/items/get`) including description & all photos

use anyhow::{Result, anyhow};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64_URL;
use rand::RngCore;
use reqwest::Client;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const MERCARI_SEARCH_URL: &str = "https://api.mercari.jp/v2/entities:search";
const MERCARI_ITEM_GET_URL: &str = "https://api.mercari.jp/items/get";
const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MercariItem {
    pub id: String,
    pub name: String,
    pub price: u64,
    pub status: String,
    pub condition_id: Option<u64>,
    pub condition_label: String,
    pub image_url: Option<String>,
    pub thumbnails: Vec<String>,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MercariItemDetail {
    pub id: String,
    pub name: String,
    pub price: u64,
    pub status: String,
    pub condition_label: String,
    pub description: String,
    pub photos: Vec<String>,
    pub url: String,
}

fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

pub fn condition_label(id: Option<u64>) -> &'static str {
    match id {
        Some(1) => "New / Unused",
        Some(2) => "Like New",
        Some(3) => "Good (No noticeable damage)",
        Some(4) => "Slightly damaged / dirty",
        Some(5) => "Damaged / dirty",
        Some(6) => "Poor / Junk",
        _ => "Unknown",
    }
}

/// Generate a fresh RFC 9449 DPoP ES256 JWT for the given HTTP method and URL (without query string).
pub fn create_dpop_jwt(htm: &str, htu: &str) -> Result<String> {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
        .map_err(|_| anyhow!("failed to generate P-256 DPoP keypair"))?;
    let key_pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
        .map_err(|_| anyhow!("failed to parse P-256 DPoP keypair"))?;

    let pub_bytes = key_pair.public_key().as_ref();
    if pub_bytes.len() != 65 || pub_bytes[0] != 0x04 {
        return Err(anyhow!("unexpected P-256 public key format"));
    }
    let x = B64_URL.encode(&pub_bytes[1..33]);
    let y = B64_URL.encode(&pub_bytes[33..65]);

    let header = json!({
        "typ": "dpop+jwt",
        "alg": "ES256",
        "jwk": {
            "kty": "EC",
            "crv": "P-256",
            "x": x,
            "y": y
        }
    });

    let iat = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let payload = json!({
        "iat": iat,
        "jti": uuid_v4(),
        "htm": htm,
        "htu": htu
    });

    let header_b64 = B64_URL.encode(serde_json::to_vec(&header)?);
    let payload_b64 = B64_URL.encode(serde_json::to_vec(&payload)?);
    let signing_input = format!("{header_b64}.{payload_b64}");

    let sig = key_pair
        .sign(&rng, signing_input.as_bytes())
        .map_err(|_| anyhow!("failed to sign DPoP JWT"))?;
    let sig_b64 = B64_URL.encode(sig.as_ref());

    Ok(format!("{signing_input}.{sig_b64}"))
}

#[derive(Debug, Deserialize)]
pub struct SearchArgs {
    pub keyword: String,
    #[serde(default)]
    pub exclude_keyword: Option<String>,
    #[serde(default)]
    pub price_min: Option<u64>,
    #[serde(default)]
    pub price_max: Option<u64>,
    #[serde(default)]
    pub status: Option<Vec<String>>,
    #[serde(default)]
    pub item_condition_id: Option<Vec<u64>>,
    #[serde(default)]
    pub sort: Option<String>,
    #[serde(default)]
    pub order: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

pub fn build_search_body(args: &SearchArgs) -> Value {
    let page_size = args.limit.unwrap_or(15).clamp(1, 30);
    let sort = match args.sort.as_deref() {
        Some("created_time") | Some("newest") => "SORT_CREATED_TIME",
        Some("price") => "SORT_PRICE",
        Some("num_likes") | Some("likes") => "SORT_NUM_LIKES",
        _ => "SORT_SCORE",
    };
    let order = match args.order.as_deref() {
        Some("asc") => "ORDER_ASC",
        _ => "ORDER_DESC",
    };
    let statuses: Vec<&str> = match &args.status {
        Some(v) if !v.is_empty() => v
            .iter()
            .map(|s| match s.as_str() {
                "sold_out" | "STATUS_SOLD_OUT" => "STATUS_SOLD_OUT",
                _ => "STATUS_ON_SALE",
            })
            .collect(),
        _ => vec!["STATUS_ON_SALE"],
    };
    let conditions = args.item_condition_id.clone().unwrap_or_default();

    json!({
        "userId": "",
        "pageSize": page_size,
        "pageToken": "",
        "searchSessionId": uuid_v4(),
        "indexRouting": "INDEX_ROUTING_UNSPECIFIED",
        "thumbnailTypes": [],
        "searchCondition": {
            "keyword": args.keyword.trim(),
            "excludeKeyword": args.exclude_keyword.as_deref().unwrap_or("").trim(),
            "sort": sort,
            "order": order,
            "status": statuses,
            "sizeId": [],
            "categoryId": [],
            "brandId": [],
            "sellerId": [],
            "priceMin": args.price_min.unwrap_or(0),
            "priceMax": args.price_max.unwrap_or(0),
            "itemConditionId": conditions,
            "shippingPayerId": [],
            "shippingFromArea": [],
            "shippingMethod": [],
            "colorId": [],
            "hasCoupon": false,
            "attributes": [],
            "itemTypes": [],
            "skuIds": []
        },
        "defaultDatasets": ["DATASET_TYPE_MERCARI"]
    })
}

fn mercari_client() -> Client {
    Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
        .build()
        .unwrap_or_else(|_| Client::new())
}

pub async fn search_mercari(client: &Client, args: &SearchArgs) -> Result<Vec<MercariItem>> {
    let dpop = create_dpop_jwt("POST", MERCARI_SEARCH_URL)?;
    let body = build_search_body(args);

    let resp = client
        .post(MERCARI_SEARCH_URL)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("X-Platform", "web")
        .header("Origin", "https://jp.mercari.com")
        .header("Referer", "https://jp.mercari.com/")
        .header("DPoP", dpop)
        .json(&body)
        .send()
        .await?;

    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(anyhow!(
            "Mercari search returned HTTP {status}: {}",
            text.chars().take(300).collect::<String>()
        ));
    }

    let data: Value = resp.json().await?;
    let mut items = Vec::new();
    if let Some(arr) = data.get("items").and_then(|v| v.as_array()) {
        for raw in arr {
            let Some(id) = raw.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            let name = raw
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let price = raw
                .get("price")
                .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
                .unwrap_or(0);
            if id.is_empty() || name.is_empty() || price == 0 {
                continue;
            }
            let item_status = raw
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("ITEM_STATUS_ON_SALE")
                .to_string();
            let item_type = raw
                .get("itemType")
                .and_then(|v| v.as_str())
                .unwrap_or("ITEM_TYPE_MERCARI");
            let url = if item_type == "ITEM_TYPE_BEYOND" || !id.starts_with('m') {
                format!("https://jp.mercari.com/shops/product/{id}")
            } else {
                format!("https://jp.mercari.com/item/{id}")
            };
            let cond_id = raw
                .get("itemConditionId")
                .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()));
            let thumbnails: Vec<String> = raw
                .get("thumbnails")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            let image_url = thumbnails.first().cloned().or_else(|| {
                if id.starts_with('m') {
                    Some(format!(
                        "https://static.mercdn.net/item/detail/orig/photos/{id}_1.jpg"
                    ))
                } else {
                    None
                }
            });
            items.push(MercariItem {
                url,
                id: id.to_string(),
                name,
                price,
                status: item_status,
                condition_id: cond_id,
                condition_label: condition_label(cond_id).to_string(),
                image_url,
                thumbnails,
            });
        }
    }
    Ok(items)
}

pub async fn get_mercari_item(client: &Client, item_id: &str) -> Result<MercariItemDetail> {
    let clean_id = item_id
        .trim()
        .trim_start_matches("https://jp.mercari.com/item/")
        .trim_start_matches("https://www.mercari.com/jp/items/")
        .trim_end_matches('/');
    let dpop = create_dpop_jwt("GET", MERCARI_ITEM_GET_URL)?;

    let resp = client
        .get(MERCARI_ITEM_GET_URL)
        .query(&[("id", clean_id)])
        .header("Accept", "application/json")
        .header("X-Platform", "web")
        .header("Origin", "https://jp.mercari.com")
        .header("Referer", "https://jp.mercari.com/")
        .header("DPoP", dpop)
        .send()
        .await?;

    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(anyhow!(
            "Mercari item fetch returned HTTP {status}: {}",
            text.chars().take(300).collect::<String>()
        ));
    }

    let root: Value = resp.json().await?;
    let data = root.get("data").unwrap_or(&root);
    let id = data
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or(clean_id)
        .to_string();
    let name = data
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let price = data
        .get("price")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
        .unwrap_or(0);
    let item_status = data
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let cond_id = data
        .get("item_condition")
        .and_then(|c| c.get("id"))
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()));
    let cond_name = data
        .get("item_condition")
        .and_then(|c| c.get("name"))
        .and_then(|v| v.as_str())
        .map(String::from)
        .unwrap_or_else(|| condition_label(cond_id).to_string());
    let description = data
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let photos: Vec<String> = data
        .get("photos")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();

    Ok(MercariItemDetail {
        url: format!("https://jp.mercari.com/item/{id}"),
        id,
        name,
        price,
        status: item_status,
        condition_label: cond_name,
        description,
        photos,
    })
}

pub fn tools_list_json() -> Value {
    json!({
        "tools": [
            {
                "name": "mercari_search",
                "description": "Search products on Mercari Japan (jp.mercari.com) with keyword, price range, condition, and sorting.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "keyword": { "type": "string", "description": "Search keyword (Japanese or English)" },
                        "exclude_keyword": { "type": "string", "description": "Space-separated keywords to exclude" },
                        "price_min": { "type": "integer", "description": "Minimum price in JPY" },
                        "price_max": { "type": "integer", "description": "Maximum price in JPY" },
                        "status": {
                            "type": "array",
                            "items": { "type": "string", "enum": ["on_sale", "sold_out"] },
                            "description": "Listing status filter (default: [\"on_sale\"])"
                        },
                        "item_condition_id": {
                            "type": "array",
                            "items": { "type": "integer", "minimum": 1, "maximum": 6 },
                            "description": "1=New, 2=Like New, 3=Good, 4=Slightly damaged, 5=Damaged, 6=Junk"
                        },
                        "sort": { "type": "string", "enum": ["score", "created_time", "price", "num_likes"] },
                        "order": { "type": "string", "enum": ["desc", "asc"] },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 30 }
                    },
                    "required": ["keyword"]
                }
            },
            {
                "name": "mercari_get_item",
                "description": "Fetch full details, description, photos, and link for a specific Mercari Japan item ID.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "Mercari item ID (e.g. m12345678901) or item URL" }
                    },
                    "required": ["id"]
                }
            }
        ]
    })
}

pub async fn handle_rpc(client: &Client, req: &Value) -> Option<Value> {
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let id = req.get("id").cloned();

    // Notifications (no id) do not get a response
    let id = match id {
        Some(v) if !v.is_null() => v,
        _ => return None,
    };

    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {
                "tools": {}
            },
            "serverInfo": {
                "name": "mercari-mcp",
                "version": env!("CARGO_PKG_VERSION")
            }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(tools_list_json()),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or(json!({}));
            let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match tool_name {
                "mercari_search" => match serde_json::from_value::<SearchArgs>(args) {
                    Ok(sargs) => match search_mercari(client, &sargs).await {
                        Ok(items) => {
                            let payload = serde_json::to_string_pretty(&items).unwrap_or_default();
                            Ok(json!({
                                "content": [{ "type": "text", "text": payload }],
                                "structuredContent": { "items": items },
                                "isError": false
                            }))
                        }
                        Err(e) => Ok(json!({
                            "content": [{ "type": "text", "text": format!("Error: {e}") }],
                            "isError": true
                        })),
                    },
                    Err(e) => Ok(json!({
                        "content": [{ "type": "text", "text": format!("Invalid arguments: {e}") }],
                        "isError": true
                    })),
                },
                "mercari_get_item" => {
                    let item_id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    if item_id.is_empty() {
                        Ok(json!({
                            "content": [{ "type": "text", "text": "Missing required argument: id" }],
                            "isError": true
                        }))
                    } else {
                        match get_mercari_item(client, item_id).await {
                            Ok(detail) => {
                                let payload =
                                    serde_json::to_string_pretty(&detail).unwrap_or_default();
                                Ok(json!({
                                    "content": [{ "type": "text", "text": payload }],
                                    "structuredContent": detail,
                                    "isError": false
                                }))
                            }
                            Err(e) => Ok(json!({
                                "content": [{ "type": "text", "text": format!("Error: {e}") }],
                                "isError": true
                            })),
                        }
                    }
                }
                other => Err((-32601, format!("Unknown tool: {other}"))),
            }
        }
        other => Err((-32601, format!("Method not found: {other}"))),
    };

    Some(match result {
        Ok(res) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": res
        }),
        Err((code, msg)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": msg }
        }),
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    let client = mercari_client();
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                let mut out = serde_json::to_string(&err_resp)?;
                out.push('\n');
                stdout.write_all(out.as_bytes()).await?;
                stdout.flush().await?;
                continue;
            }
        };

        if let Some(resp) = handle_rpc(&client, &req).await {
            let mut out = serde_json::to_string(&resp)?;
            out.push('\n');
            stdout.write_all(out.as_bytes()).await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dpop_jwt_structure_and_signature_len() {
        let jwt = create_dpop_jwt("POST", MERCARI_SEARCH_URL).expect("dpop jwt");
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);

        let hdr: Value = serde_json::from_slice(&B64_URL.decode(parts[0]).unwrap()).unwrap();
        assert_eq!(hdr["typ"], "dpop+jwt");
        assert_eq!(hdr["alg"], "ES256");
        assert_eq!(hdr["jwk"]["kty"], "EC");
        assert_eq!(hdr["jwk"]["crv"], "P-256");
        assert!(hdr["jwk"].get("d").is_none());

        let pay: Value = serde_json::from_slice(&B64_URL.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(pay["htm"], "POST");
        assert_eq!(pay["htu"], MERCARI_SEARCH_URL);

        let sig = B64_URL.decode(parts[2]).unwrap();
        assert_eq!(sig.len(), 64);
    }

    #[tokio::test]
    async fn test_mcp_initialize_and_tools_list() {
        let client = mercari_client();
        let init = handle_rpc(
            &client,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        )
        .await
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "mercari-mcp");

        let tools = handle_rpc(
            &client,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        )
        .await
        .unwrap();
        let arr = tools["result"]["tools"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["name"], "mercari_search");
        assert_eq!(arr[1]["name"], "mercari_get_item");
    }
}
