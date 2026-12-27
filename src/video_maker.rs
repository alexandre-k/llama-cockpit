use crate::config::AppConfig;
use futures_util::SinkExt;
use serde::{Deserialize, Serialize};
use std::fs;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

pub const DEFAULT_VIDEO_MAKER_WS_URL: &str = "ws://127.0.0.1:3000/ws/speak";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AvatarMode {
    #[default]
    Llm,
    Repeat,
}

impl AvatarMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AvatarMode::Llm => "llm",
            AvatarMode::Repeat => "repeat",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            AvatarMode::Llm => "LLM",
            AvatarMode::Repeat => "REPEAT",
        }
    }

    pub fn toggle(&mut self) {
        *self = match self {
            AvatarMode::Llm => AvatarMode::Repeat,
            AvatarMode::Repeat => AvatarMode::Llm,
        };
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VideoMakerMessage {
    Speak {
        turn_id: String,
        mode: String,
        record: bool,
        text: String,
        lang: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        voice: Option<String>,
    },
    EndTurn {
        turn_id: String,
    },
    Interrupt {
        turn_id: String,
    },
}

/// Buffers streamed LLM tokens and flushes complete sentences/clauses at punctuation or newline boundaries.
#[derive(Debug, Default)]
pub struct SentenceChunker {
    buf: String,
}

impl SentenceChunker {
    pub fn new() -> Self {
        Self { buf: String::new() }
    }

    /// Push a streamed token delta and return any completed sentence/clause chunks.
    pub fn push_delta(&mut self, delta: &str) -> Vec<String> {
        if delta.is_empty() {
            return Vec::new();
        }
        self.buf.push_str(delta);
        self.drain_complete_chunks()
    }

    /// Flush any remaining buffered text at the end of a stream or script.
    pub fn flush_remaining(&mut self) -> Option<String> {
        let trimmed = self.buf.trim().to_string();
        self.buf.clear();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }

    /// Split a complete string into sentence/clause chunks (used for Repeat / Promo Script mode).
    pub fn chunk_text(text: &str) -> Vec<String> {
        let mut chunker = Self::new();
        let mut out = chunker.push_delta(text);
        if let Some(rest) = chunker.flush_remaining() {
            out.push(rest);
        }
        out
    }

    fn drain_complete_chunks(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        loop {
            let Some(split_byte_end) = self.find_split_point() else {
                break;
            };
            let head = self.buf[..split_byte_end].trim().to_string();
            self.buf.drain(..split_byte_end);
            if !head.is_empty() {
                out.push(head);
            }
        }
        out
    }

    /// Returns the byte offset immediately after a sentence/clause boundary, if one is ready to flush.
    fn find_split_point(&self) -> Option<usize> {
        let mut chars = self.buf.char_indices().peekable();
        let mut prev_char: Option<char> = None;

        while let Some((idx, ch)) = chars.next() {
            let next_byte = idx + ch.len_utf8();
            let next_char = chars.peek().map(|&(_, c)| c);

            match ch {
                '!' | '?' | '。' | '！' | '？' | '\n' => {
                    return Some(next_byte);
                }
                '.' => {
                    // Wait for the next character so we don't split inside decimals (e.g. `3.5`)
                    // or ellipses (`...`) before the following token arrives.
                    let Some(nc) = next_char else {
                        return None;
                    };
                    let is_decimal =
                        prev_char.is_some_and(|p| p.is_ascii_digit()) && nc.is_ascii_digit();
                    let is_ellipsis = nc == '.';
                    if !is_decimal && !is_ellipsis {
                        return Some(next_byte);
                    }
                }
                _ => {}
            }
            prev_char = Some(ch);
        }
        None
    }
}

/// Resolve the `video-maker` WebSocket URL from `VIDEO_MAKER_WS_URL`, `~/llm/settings.json`, or default.
pub fn resolve_ws_url(cfg: &AppConfig) -> String {
    if let Ok(env_url) = std::env::var("VIDEO_MAKER_WS_URL") {
        let trimmed = env_url.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Ok(raw) = fs::read_to_string(cfg.settings_path()) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(u) = v.get("video_maker_ws_url").and_then(|x| x.as_str()) {
                let trimmed = u.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
    }
    DEFAULT_VIDEO_MAKER_WS_URL.to_string()
}

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Non-blocking WebSocket client handle that streams `VideoMakerMessage`s on a background task.
#[derive(Clone)]
pub struct VideoMakerClient {
    tx: mpsc::UnboundedSender<VideoMakerMessage>,
    pub ws_url: String,
}

impl VideoMakerClient {
    pub fn spawn(ws_url: String, error_tx: Option<mpsc::UnboundedSender<String>>) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<VideoMakerMessage>();
        let url_clone = ws_url.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let mut conn: Option<WsStream> = None;
                while let Some(msg) = rx.recv().await {
                    let Ok(payload) = serde_json::to_string(&msg) else {
                        continue;
                    };
                    if let Err(err) = send_with_reconnect(&url_clone, &mut conn, &payload).await {
                        if let Some(ref etx) = error_tx {
                            let _ = etx.send(err);
                        }
                    }
                }
                if let Some(mut ws) = conn {
                    let _ = ws.close(None).await;
                }
            });
        }
        Self { tx, ws_url }
    }

    pub fn send(&self, msg: VideoMakerMessage) {
        let _ = self.tx.send(msg);
    }

    pub fn send_speak(
        &self,
        turn_id: &str,
        mode: AvatarMode,
        record: bool,
        text: String,
        lang: &str,
        voice: Option<&str>,
    ) {
        self.send(VideoMakerMessage::Speak {
            turn_id: turn_id.to_string(),
            mode: mode.as_str().to_string(),
            record,
            text,
            lang: lang.to_string(),
            voice: voice
                .filter(|v| !v.trim().is_empty())
                .map(|v| v.to_string()),
        });
    }

    pub fn send_end_turn(&self, turn_id: &str) {
        self.send(VideoMakerMessage::EndTurn {
            turn_id: turn_id.to_string(),
        });
    }

    pub fn send_interrupt(&self, turn_id: &str) {
        self.send(VideoMakerMessage::Interrupt {
            turn_id: turn_id.to_string(),
        });
    }
}

async fn send_with_reconnect(
    ws_url: &str,
    conn: &mut Option<WsStream>,
    payload: &str,
) -> Result<(), String> {
    if conn.is_none() {
        let (ws, _) = connect_async(ws_url)
            .await
            .map_err(|e| format!("video-maker WS connect failed ({ws_url}): {e}"))?;
        *conn = Some(ws);
    }

    if let Some(ws) = conn.as_mut() {
        if ws.send(Message::Text(payload.into())).await.is_ok() {
            return Ok(());
        }
    }

    // Connection may have gone stale; reconnect once and retry.
    *conn = None;
    let (mut ws, _) = connect_async(ws_url)
        .await
        .map_err(|e| format!("video-maker WS reconnect failed ({ws_url}): {e}"))?;
    ws.send(Message::Text(payload.into()))
        .await
        .map_err(|e| format!("video-maker WS send failed ({ws_url}): {e}"))?;
    *conn = Some(ws);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentence_chunker_splits_english_boundaries() {
        let mut chunker = SentenceChunker::new();
        assert!(chunker.push_delta("Hello ").is_empty());
        assert_eq!(
            chunker.push_delta("world! How are you?"),
            vec!["Hello world!", "How are you?"]
        );
    }

    #[test]
    fn sentence_chunker_handles_cjk_and_newlines() {
        let chunks = SentenceChunker::chunk_text("こんにちは。元気ですか？\nはい！\n最後の文");
        assert_eq!(
            chunks,
            vec!["こんにちは。", "元気ですか？", "はい！", "最後の文"]
        );
    }

    #[test]
    fn sentence_chunker_preserves_decimals_and_ellipses() {
        let mut chunker = SentenceChunker::new();
        assert!(chunker.push_delta("Qwen3.").is_empty());
        assert!(chunker.push_delta("5 costs 1.").is_empty());
        assert_eq!(
            chunker.push_delta("50 dollars. Next..."),
            vec!["Qwen3.5 costs 1.50 dollars."]
        );
        assert_eq!(chunker.flush_remaining(), Some("Next...".to_string()));
    }

    #[test]
    fn video_maker_message_serializes_expected_schema() {
        let speak = VideoMakerMessage::Speak {
            turn_id: "turn-123".into(),
            mode: "llm".into(),
            record: true,
            text: "Hello world.".into(),
            lang: "en".into(),
            voice: None,
        };
        let v: serde_json::Value = serde_json::to_value(&speak).unwrap();
        assert_eq!(v["type"], "speak");
        assert_eq!(v["turn_id"], "turn-123");
        assert_eq!(v["mode"], "llm");
        assert_eq!(v["record"], true);
        assert_eq!(v["text"], "Hello world.");
        assert_eq!(v["lang"], "en");
        assert!(v.get("voice").is_none());

        let end = VideoMakerMessage::EndTurn {
            turn_id: "turn-123".into(),
        };
        let ve: serde_json::Value = serde_json::to_value(&end).unwrap();
        assert_eq!(
            ve,
            serde_json::json!({"type": "end_turn", "turn_id": "turn-123"})
        );

        let intr = VideoMakerMessage::Interrupt {
            turn_id: "turn-123".into(),
        };
        let vi: serde_json::Value = serde_json::to_value(&intr).unwrap();
        assert_eq!(
            vi,
            serde_json::json!({"type": "interrupt", "turn_id": "turn-123"})
        );
    }
}
