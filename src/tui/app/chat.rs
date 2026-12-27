use super::*;

impl App {
    pub fn refetch_missing_mercari_images(&self) {
        let missing: Vec<mercari::MercariProductCard> = self
            .chat
            .mercari_cards
            .iter()
            .filter(|p| {
                let urls = p.card.all_photo_urls();
                (0..urls.len()).any(|idx| p.card.photo_bytes_at(idx).is_none())
            })
            .map(|p| p.card.clone())
            .collect();
        if missing.is_empty() {
            return;
        }
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let imgs = mercari::refetch_mercari_card_images(&missing).await;
            if !imgs.is_empty() {
                let _ = tx.send(AppEvent::MercariImagesRefetched(imgs));
            }
        });
    }

    pub(super) fn restore_chat_session(&mut self, s: crate::tui::tabs::chat::SavedChatSession) {
        save_chat_session(&self.cfg.llm_home, &self.chat);
        self.chat.restore_session(s);
        self.refetch_missing_mercari_images();
    }

    pub(super) fn send_chat_input(&mut self) {
        let raw = self.chat.input.value().trim().to_string();
        if raw.is_empty() {
            return;
        }
        self.chat.input.clear();
        if raw == "/export" || raw.starts_with("/export ") {
            let arg = raw.strip_prefix("/export").unwrap_or("").trim();
            let custom = if arg.is_empty() { None } else { Some(arg) };
            self.export_current_chat_markdown(custom);
            return;
        }
        if raw == "/avatar" || raw.starts_with("/avatar ") {
            let arg = raw
                .strip_prefix("/avatar")
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            self.chat.avatar_enabled = match arg.as_str() {
                "on" | "1" | "true" => true,
                "off" | "0" | "false" => false,
                _ => !self.chat.avatar_enabled,
            };
            self.chat.history.push(ChatMessage {
                role: ChatRole::Notice,
                content: format!(
                    "(video-maker avatar: {} · ws: {})",
                    if self.chat.avatar_enabled {
                        "ON"
                    } else {
                        "OFF"
                    },
                    self.video_maker.ws_url
                ),
            });
            return;
        }
        if raw == "/mode" || raw.starts_with("/mode ") {
            let arg = raw
                .strip_prefix("/mode")
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            match arg.as_str() {
                "llm" | "chat" => self.chat.avatar_mode = AvatarMode::Llm,
                "repeat" | "promo" | "script" => self.chat.avatar_mode = AvatarMode::Repeat,
                _ => self.chat.avatar_mode.toggle(),
            }
            self.chat.history.push(ChatMessage {
                role: ChatRole::Notice,
                content: format!("(avatar mode: {})", self.chat.avatar_mode.label()),
            });
            return;
        }
        if raw == "/record" || raw.starts_with("/record ") {
            let arg = raw
                .strip_prefix("/record")
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            self.chat.avatar_record = match arg.as_str() {
                "on" | "1" | "true" => true,
                "off" | "0" | "false" => false,
                _ => !self.chat.avatar_record,
            };
            self.chat.history.push(ChatMessage {
                role: ChatRole::Notice,
                content: format!(
                    "(video-maker record: {})",
                    if self.chat.avatar_record { "ON" } else { "OFF" }
                ),
            });
            return;
        }
        if raw == "/lang" || raw.starts_with("/lang ") {
            let arg = raw
                .strip_prefix("/lang")
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if matches!(arg.as_str(), "en" | "ja" | "fr") {
                self.chat.avatar_lang = arg;
                self.chat.history.push(ChatMessage {
                    role: ChatRole::Notice,
                    content: format!("(avatar lang: {})", self.chat.avatar_lang),
                });
            } else {
                self.chat.history.push(ChatMessage {
                    role: ChatRole::Notice,
                    content: "Usage: /lang <en|ja|fr>".into(),
                });
            }
            return;
        }
        if raw == "/voice" || raw.starts_with("/voice ") {
            let arg = raw.strip_prefix("/voice").unwrap_or("").trim();
            if arg.is_empty() || arg.eq_ignore_ascii_case("off") || arg.eq_ignore_ascii_case("none")
            {
                self.chat.avatar_voice = None;
            } else {
                self.chat.avatar_voice = Some(arg.to_string());
            }
            self.chat.history.push(ChatMessage {
                role: ChatRole::Notice,
                content: format!(
                    "(avatar voice: {})",
                    self.chat.avatar_voice.as_deref().unwrap_or("default")
                ),
            });
            return;
        }
        if let Some(script) = raw.strip_prefix("/repeat ") {
            let script = script.trim();
            if !script.is_empty() {
                self.send_repeat_to_video_maker(script);
                return;
            }
        }
        match raw.as_str() {
            "exit" | "quit" => {
                self.mode = InputMode::Normal;
                self.chat.history.push(ChatMessage {
                    role: ChatRole::Notice,
                    content: "(left chat input; press 'q' to quit app)".into(),
                });
                return;
            }
            "/fast" => {
                self.chat.fast = true;
                self.chat.history.push(ChatMessage {
                    role: ChatRole::Notice,
                    content: "(thinking off)".into(),
                });
                return;
            }
            "/think" => {
                self.chat.fast = false;
                self.chat.history.push(ChatMessage {
                    role: ChatRole::Notice,
                    content: "(thinking on)".into(),
                });
                return;
            }
            "/reset" | "/new" => {
                self.new_chat_session();
                return;
            }
            "/retry" => {
                self.retry_last_chat();
                return;
            }
            "/stats" => {
                let text = match &self.chat.last_stats {
                    Some(st) => format_summary_plain(st, false),
                    None => "(no answer yet)".into(),
                };
                self.chat.history.push(ChatMessage {
                    role: ChatRole::Notice,
                    content: text,
                });
                return;
            }
            "/history" => {
                save_chat_session(&self.cfg.llm_home, &self.chat);
                let sessions = list_saved_chat_sessions(&self.cfg.llm_home);
                if sessions.is_empty() {
                    self.toast(
                        "No saved conversations in ~/llm/chats yet.",
                        ToastKind::Info,
                    );
                } else {
                    self.open_modal(Modal::ChatHistory {
                        sessions,
                        selected: 0,
                    });
                }
                return;
            }
            _ => {}
        }

        if raw == "/memory" || raw.starts_with("/memory ") {
            let arg = raw
                .strip_prefix("/memory")
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            match arg.as_str() {
                "on" => self.chat.memory_enabled = true,
                "off" => self.chat.memory_enabled = false,
                "" => self.chat.memory_enabled = !self.chat.memory_enabled,
                _ => {
                    self.chat.history.push(ChatMessage {
                        role: ChatRole::Notice,
                        content: "Usage: /memory [on|off]".into(),
                    });
                    return;
                }
            }
            self.chat.history.push(ChatMessage {
                role: ChatRole::Notice,
                content: format!(
                    "(automatic memory recall {})",
                    if self.chat.memory_enabled {
                        "on"
                    } else {
                        "off"
                    }
                ),
            });
            return;
        }

        if raw == "/remember" || raw.starts_with("/remember ") {
            let text = raw
                .strip_prefix("/remember")
                .unwrap_or("")
                .trim()
                .to_string();
            if text.is_empty() {
                self.chat.history.push(ChatMessage {
                    role: ChatRole::Notice,
                    content: "Usage: /remember <fact or preference>".into(),
                });
                return;
            }
            let api = self.api.clone();
            let tx = self.event_tx.clone();
            self.chat.history.push(ChatMessage {
                role: ChatRole::Notice,
                content: format!("(saving memory: \"{text}\"...)"),
            });
            tokio::spawn(async move {
                match crate::memory::remember(&api, &text, "", "tui-chat").await {
                    Ok(saved) => {
                        let msg = match saved.embedded_with {
                            Some(m) => format!("(saved memory #{} — embedded with {m})", saved.id),
                            None => format!("(saved memory #{} — FTS5 index)", saved.id),
                        };
                        let _ = tx.send(AppEvent::ChatNotice(msg));
                    }
                    Err(e) => {
                        let _ = tx.send(AppEvent::ChatNotice(format!("(memory save failed: {e})")));
                    }
                }
            });
            return;
        }

        if raw == "/memories" || raw.starts_with("/memories ") {
            let q = raw
                .strip_prefix("/memories")
                .unwrap_or("")
                .trim()
                .to_string();
            self.open_memory_modal(q);
            return;
        }

        if raw == "/forget" || raw.starts_with("/forget ") {
            let id_str = raw.strip_prefix("/forget").unwrap_or("").trim();
            match id_str.parse::<i64>() {
                Ok(id) => {
                    match crate::memory::MemoryStore::open(&self.cfg.llm_home)
                        .and_then(|s| s.delete(id))
                    {
                        Ok(true) => self.chat.history.push(ChatMessage {
                            role: ChatRole::Notice,
                            content: format!("(deleted memory #{id})"),
                        }),
                        Ok(false) => self.chat.history.push(ChatMessage {
                            role: ChatRole::Notice,
                            content: format!("(memory #{id} not found)"),
                        }),
                        Err(e) => {
                            self.toast(format!("Memory delete failed: {e}"), ToastKind::Error)
                        }
                    }
                }
                Err(_) => {
                    self.chat.history.push(ChatMessage {
                        role: ChatRole::Notice,
                        content: "Usage: /forget <id>".into(),
                    });
                }
            }
            return;
        }

        if doctor::has_doctor_mention(&raw) && doctor::extract_doctor_query(&raw).is_none() {
            self.chat.history.push(ChatMessage {
                role: ChatRole::Notice,
                content: "Usage: @doctor <your health or medicine question>".into(),
            });
            return;
        }

        if self.chat.streaming {
            self.toast(
                "Wait for current reply or press Esc to cancel.",
                ToastKind::Warn,
            );
            return;
        }
        self.chat.push_user_message(raw.clone());
        append_chat_history_markdown(
            &self.cfg.llm_home,
            &mut self.chat.chat_log_path,
            "you",
            &raw,
        );
        save_chat_session(&self.cfg.llm_home, &self.chat);
        self.dispatch_chat_prompt(raw);
    }

    pub(super) fn retry_last_chat(&mut self) {
        if self.chat.streaming {
            self.toast(
                "Wait for current reply or press Esc to cancel.",
                ToastKind::Warn,
            );
            return;
        }
        let Some(user_idx) = self
            .chat
            .history
            .iter()
            .rposition(|m| matches!(m.role, ChatRole::User))
        else {
            self.toast("No user message to re-execute.", ToastKind::Info);
            return;
        };
        let raw = self.chat.history[user_idx].content.clone();
        self.chat.history.truncate(user_idx + 1);
        while self
            .chat
            .api_messages
            .last()
            .and_then(|m| m.get("role").and_then(|r| r.as_str()))
            == Some("assistant")
        {
            self.chat.api_messages.pop();
        }
        let already_has_user = self
            .chat
            .api_messages
            .last()
            .map(|m| {
                m.get("role").and_then(|r| r.as_str()) == Some("user")
                    && m.get("content").and_then(|c| c.as_str()) == Some(raw.as_str())
            })
            .unwrap_or(false);
        if !already_has_user {
            self.chat
                .api_messages
                .push(json!({"role": "user", "content": raw}));
        }
        save_chat_session(&self.cfg.llm_home, &self.chat);
        self.dispatch_chat_prompt(raw);
    }

    pub(super) fn send_repeat_to_video_maker(&mut self, text: &str) {
        let turn_id = uuid::Uuid::new_v4().to_string();
        let chunks = SentenceChunker::chunk_text(text);
        let count = chunks.len();
        for chunk in chunks {
            self.video_maker.send_speak(
                &turn_id,
                AvatarMode::Repeat,
                self.chat.avatar_record,
                chunk,
                &self.chat.avatar_lang,
                self.chat.avatar_voice.as_deref(),
            );
        }
        self.video_maker.send_end_turn(&turn_id);
        self.chat.history.push(ChatMessage {
            role: ChatRole::Notice,
            content: format!(
                "(sent {count} chunk{} to video-maker [repeat{}])",
                if count == 1 { "" } else { "s" },
                if self.chat.avatar_record {
                    " · REC"
                } else {
                    ""
                }
            ),
        });
    }

    pub(super) fn dispatch_chat_prompt(&mut self, raw: String) {
        if self.chat.avatar_enabled && self.chat.avatar_mode == AvatarMode::Repeat {
            self.send_repeat_to_video_maker(&raw);
            return;
        }

        self.chat.streaming = true;
        self.chat.stream_status = "waiting for server...".into();
        self.chat.live_reasoning.clear();
        self.chat.live_answer.clear();
        self.chat.live_tokens = 0;
        self.chat.live_tps = 0.0;
        self.chat.scroll_from_bottom = 0;

        if let Some(question) = doctor::extract_doctor_query(&raw) {
            let fallback_rows = self.cfg.read_installed_models();
            let selection = doctor::select_doctor_models(&self.models.installed, &fallback_rows);
            let labels = selection.all_labels();
            let notice = if labels.is_empty() {
                "(@doctor: no Ayurveda or Chinese medicine models installed)".to_string()
            } else {
                format!("(@doctor consulting {})", labels.join(" · "))
            };
            self.chat.history.push(ChatMessage {
                role: ChatRole::Notice,
                content: notice,
            });
            let api = self.api.clone();
            let tx = self.event_tx.clone();
            let fast = self.chat.fast;
            self.chat_handle = Some(tokio::spawn(async move {
                let tx_ev = tx.clone();
                let res = doctor::run_doctor_chat(&api, &question, &selection, fast, move |ev| {
                    let _ = tx_ev.send(AppEvent::ChatStream(ev));
                })
                .await;
                let _ = tx.send(AppEvent::ChatDone(res));
            }));
            return;
        }

        if let Some(criteria) = mercari::extract_mercari_query(&raw) {
            let model_id = mercari::select_mercari_model(
                &self.models.installed,
                &self.chat.model,
                &self.cfg.default_model(),
            );
            let model_id = if self.chat.fast && !model_id.ends_with(":fast") {
                format!("{model_id}:fast")
            } else {
                model_id
            };
            self.chat.history.push(ChatMessage {
                role: ChatRole::Notice,
                content: format!("(@mercari using local model `{model_id}` + mercari-mcp)"),
            });
            let api = self.api.clone();
            let tx = self.event_tx.clone();
            self.chat_handle = Some(tokio::spawn(async move {
                let tx_ev = tx.clone();
                let tx_cards = tx.clone();
                let res = mercari::run_mercari_chat_search(
                    &api,
                    &criteria,
                    &model_id,
                    move |ev| {
                        let _ = tx_ev.send(AppEvent::ChatStream(ev));
                    },
                    move |cards| {
                        let _ = tx_cards.send(AppEvent::MercariResults(cards));
                    },
                )
                .await
                .map_err(|e| e.to_string());
                let _ = tx.send(AppEvent::ChatDone(res));
            }));
            return;
        }

        let model_id = if self.chat.fast && !self.chat.model.ends_with(":fast") {
            format!("{}:fast", self.chat.model)
        } else {
            self.chat.model.clone()
        };
        let base_messages = self.chat.api_messages.clone();
        let memory_enabled = self.chat.memory_enabled;
        let query_for_memory = raw.clone();
        self.chat.last_user_prompt = Some(raw);
        let api = self.api.clone();
        let tx = self.event_tx.clone();
        let avatar_enabled = self.chat.avatar_enabled;
        let avatar_record = self.chat.avatar_record;
        let avatar_lang = self.chat.avatar_lang.clone();
        let avatar_voice = self.chat.avatar_voice.clone();
        let turn_id = uuid::Uuid::new_v4().to_string();
        self.chat.active_turn_id = if avatar_enabled {
            Some(turn_id.clone())
        } else {
            None
        };
        let vm = self.video_maker.clone();
        self.chat_handle = Some(tokio::spawn(async move {
            let mut messages = base_messages;
            if memory_enabled {
                if let Ok(hits) = crate::memory::recall(&api, &query_for_memory, 5).await {
                    if let Some(sys) = crate::memory::format_recall_system_prompt(&hits) {
                        messages.insert(0, json!({"role": "system", "content": sys}));
                    }
                }
            }
            let body = json!({
                "model": model_id,
                "messages": messages,
            });
            let tx_ev = tx.clone();
            let mut chunker = SentenceChunker::new();
            let res = api
                .stream_chat_with_events(body, |ev| {
                    if avatar_enabled {
                        if let StreamEvent::ContentDelta(ref delta) = ev {
                            for sentence in chunker.push_delta(delta) {
                                vm.send_speak(
                                    &turn_id,
                                    AvatarMode::Llm,
                                    avatar_record,
                                    sentence,
                                    &avatar_lang,
                                    avatar_voice.as_deref(),
                                );
                            }
                        }
                    }
                    let _ = tx_ev.send(AppEvent::ChatStream(ev));
                })
                .await
                .map_err(|e| e.to_string());
            if avatar_enabled {
                if let Some(rest) = chunker.flush_remaining() {
                    vm.send_speak(
                        &turn_id,
                        AvatarMode::Llm,
                        avatar_record,
                        rest,
                        &avatar_lang,
                        avatar_voice.as_deref(),
                    );
                }
                vm.send_end_turn(&turn_id);
            }
            let _ = tx.send(AppEvent::ChatDone(res));
        }));
    }

    pub(super) fn copy_to_clipboard(&mut self, text: &str) {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let candidates: &[(&str, &[&str])] = &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ];
        for (prog, args) in candidates {
            if let Ok(mut child) = Command::new(prog)
                .args(*args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(text.as_bytes());
                }
                if child.wait().map(|s| s.success()).unwrap_or(false) {
                    self.toast(format!("Copied: {text}"), ToastKind::Ok);
                    return;
                }
            }
        }
        self.toast(
            format!("No clipboard tool (wl-copy/xclip/xsel): {text}"),
            ToastKind::Warn,
        );
    }

    pub(super) fn launch_browser(&mut self, target: &str) {
        match self.cfg.open_in_browser(target) {
            Ok(_) => self.toast(format!("Opening {target}"), ToastKind::Info),
            Err(e) => self.toast(
                format!(
                    "Browser launch failed ({}): {e}. Press 'b' in Settings to change.",
                    self.cfg.browser_cmd()
                ),
                ToastKind::Error,
            ),
        }
    }

    pub(super) fn last_chat_url(&self) -> Option<String> {
        for msg in self.chat.history.iter().rev() {
            for word in msg.content.split_whitespace().rev() {
                let clean = word.trim_matches(|c: char| {
                    matches!(
                        c,
                        '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>' | ',' | '.' | ';'
                    )
                });
                if clean.starts_with("http://") || clean.starts_with("https://") {
                    return Some(clean.to_string());
                }
            }
        }
        None
    }

    pub(super) fn open_mercari_picture(
        &mut self,
        card: &crate::mercari::MercariProductCard,
        pic_idx: usize,
    ) {
        if let Some(bytes) = card.photo_bytes_at(pic_idx) {
            let dir = self.cfg.llm_home.join("chats").join("images");
            if std::fs::create_dir_all(&dir).is_ok() {
                let path = dir.join(format!("{}_{}.jpg", card.id, pic_idx + 1));
                if std::fs::write(&path, bytes).is_ok() {
                    let s = path.display().to_string();
                    self.launch_browser(&s);
                    return;
                }
            }
        }
        if let Some(url) = card.photo_url_at(pic_idx) {
            let url = crate::mercari::upgrade_mercari_photo_to_720px(url);
            self.launch_browser(&url);
            return;
        }
        self.toast("No photo available for this item.", ToastKind::Warn);
    }

    pub(super) fn export_current_chat_markdown(&mut self, custom_path: Option<&str>) {
        match export_chat_markdown(&self.cfg.llm_home, &self.chat, custom_path) {
            Ok(path) => {
                self.toast(
                    format!("Exported chat to {}", path.display()),
                    ToastKind::Ok,
                );
            }
            Err(e) => {
                self.toast(format!("Export failed: {e}"), ToastKind::Warn);
            }
        }
    }

    pub(super) fn new_chat_session(&mut self) {
        if self.chat.streaming {
            if let Some(h) = self.chat_handle.take() {
                h.abort();
            }
            if self.chat.avatar_enabled {
                if let Some(tid) = self.chat.active_turn_id.take() {
                    self.video_maker.send_interrupt(&tid);
                }
            }
            self.chat.streaming = false;
        }
        save_chat_session(&self.cfg.llm_home, &self.chat);
        self.chat.reset();
        self.toast(
            "Started new chat (press '[' or 'H' to switch back).",
            ToastKind::Info,
        );
    }

    pub(super) fn switch_chat_relative(&mut self, delta: isize) {
        if self.chat.streaming {
            self.toast(
                "Wait for current reply or press Esc to cancel.",
                ToastKind::Warn,
            );
            return;
        }
        save_chat_session(&self.cfg.llm_home, &self.chat);
        let sessions = list_saved_chat_sessions(&self.cfg.llm_home);
        if sessions.is_empty() {
            self.toast(
                "No saved conversations in ~/llm/chats yet.",
                ToastKind::Info,
            );
            return;
        }
        let cur_idx = self
            .chat
            .chat_log_path
            .as_ref()
            .and_then(|p| sessions.iter().position(|s| &s.log_path == p));
        let target_idx = match cur_idx {
            Some(idx) => {
                let next = idx as isize + delta;
                if next < 0 {
                    self.toast("Already at newest saved chat.", ToastKind::Info);
                    return;
                }
                let next = next as usize;
                if next >= sessions.len() {
                    self.toast("Already at oldest saved chat.", ToastKind::Info);
                    return;
                }
                next
            }
            None => {
                if delta > 0 {
                    0
                } else {
                    self.toast("Already at newest chat.", ToastKind::Info);
                    return;
                }
            }
        };
        let target = sessions[target_idx].clone();
        let preview = target.preview();
        self.restore_chat_session(target);
        self.toast(
            format!(
                "Chat {}/{}: {}",
                target_idx + 1,
                sessions.len(),
                crate::tui::text::truncate_display(&preview, 44)
            ),
            ToastKind::Ok,
        );
    }

    pub(super) fn handle_mouse(&mut self, mouse: MouseEvent) {
        if self.tab != Tab::Chat || self.modal.is_some() {
            return;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let hit = self
                    .chat
                    .link_regions
                    .borrow()
                    .iter()
                    .find(|h| {
                        mouse.column >= h.rect.x
                            && mouse.column < h.rect.x + h.rect.width
                            && mouse.row >= h.rect.y
                            && mouse.row < h.rect.y + h.rect.height
                    })
                    .map(|h| h.url.clone());
                if let Some(url) = hit {
                    self.launch_browser(&url);
                }
            }
            MouseEventKind::ScrollUp => {
                self.chat.scroll_from_bottom = self.chat.scroll_from_bottom.saturating_add(3);
            }
            MouseEventKind::ScrollDown => {
                self.chat.scroll_from_bottom = self.chat.scroll_from_bottom.saturating_sub(3);
            }
            _ => {}
        }
    }

    pub(super) fn handle_chat_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('l') {
            self.new_chat_session();
            return;
        }
        match key.code {
            KeyCode::Char('i') | KeyCode::Enter => {
                self.mode = InputMode::Editing;
            }
            KeyCode::Char('n') => {
                self.new_chat_session();
            }
            KeyCode::Char('r') => {
                self.retry_last_chat();
            }
            KeyCode::Char('[') => {
                self.switch_chat_relative(1);
            }
            KeyCode::Char(']') => {
                self.switch_chat_relative(-1);
            }
            KeyCode::Char('m') => self.open_model_picker(ModelPickerTarget::ChatModel),
            KeyCode::Char('t') => {
                self.chat.fast = !self.chat.fast;
                self.toast(
                    if self.chat.fast {
                        "Thinking off (:fast)"
                    } else {
                        "Thinking on"
                    },
                    ToastKind::Info,
                );
            }
            KeyCode::Char('R') => {
                self.chat.show_reasoning = !self.chat.show_reasoning;
            }
            KeyCode::Char('A') => {
                self.chat.avatar_enabled = !self.chat.avatar_enabled;
                self.toast(
                    if self.chat.avatar_enabled {
                        format!("video-maker avatar ON ({})", self.video_maker.ws_url)
                    } else {
                        "video-maker avatar OFF".into()
                    },
                    ToastKind::Info,
                );
            }
            KeyCode::Char('M') => {
                self.chat.avatar_mode.toggle();
                self.toast(
                    format!("Avatar mode: {}", self.chat.avatar_mode.label()),
                    ToastKind::Info,
                );
            }
            KeyCode::Char('W') => {
                self.chat.avatar_record = !self.chat.avatar_record;
                self.toast(
                    if self.chat.avatar_record {
                        "video-maker record ON"
                    } else {
                        "video-maker record OFF"
                    },
                    ToastKind::Info,
                );
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.chat.scroll_from_bottom = self.chat.scroll_from_bottom.saturating_add(2);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.chat.scroll_from_bottom = self.chat.scroll_from_bottom.saturating_sub(2);
            }
            KeyCode::PageUp => {
                self.chat.scroll_from_bottom = self.chat.scroll_from_bottom.saturating_add(10);
            }
            KeyCode::PageDown => {
                self.chat.scroll_from_bottom = self.chat.scroll_from_bottom.saturating_sub(10);
            }
            KeyCode::Left | KeyCode::Char('h') => {
                if !self.chat.mercari_cards.is_empty() {
                    let n = self.chat.mercari_cards.len();
                    self.chat.mercari_sel = if self.chat.mercari_sel == 0 {
                        n - 1
                    } else {
                        self.chat.mercari_sel - 1
                    };
                }
            }
            KeyCode::Right | KeyCode::Char('l') => {
                if !self.chat.mercari_cards.is_empty() {
                    self.chat.mercari_sel =
                        (self.chat.mercari_sel + 1) % self.chat.mercari_cards.len();
                }
            }
            KeyCode::Char('z') => {
                if !self.chat.mercari_cards.is_empty() {
                    let cards = self
                        .chat
                        .mercari_cards
                        .iter()
                        .map(|p| p.card.clone())
                        .collect();
                    let selected = self.chat.mercari_sel.min(self.chat.mercari_cards.len() - 1);
                    self.open_modal(Modal::MercariZoom {
                        cards,
                        selected,
                        pic_idx: 0,
                    });
                }
            }
            KeyCode::Char('s') => {
                if !self.chat.mercari_cards.is_empty() {
                    self.chat.mercari_sort = self.chat.mercari_sort.next();
                    self.chat.sort_mercari_cards();
                    self.toast(
                        format!("Sorted Mercari cards by: {}", self.chat.mercari_sort.label()),
                        ToastKind::Info,
                    );
                }
            }
            KeyCode::Char('o') => {
                if let Some(prev) = self.chat.mercari_cards.get(self.chat.mercari_sel) {
                    let url = prev.card.url.clone();
                    self.launch_browser(&url);
                } else if let Some(url) = self.last_chat_url() {
                    self.launch_browser(&url);
                } else {
                    self.toast(
                        "No URL in chat to open. Configure browser in Settings ('b').",
                        ToastKind::Info,
                    );
                }
            }
            KeyCode::Char('c') => {
                if let Some(prev) = self.chat.mercari_cards.get(self.chat.mercari_sel) {
                    let url = prev.card.url.clone();
                    self.copy_to_clipboard(&url);
                }
            }
            KeyCode::Char('H') => {
                save_chat_session(&self.cfg.llm_home, &self.chat);
                let sessions = list_saved_chat_sessions(&self.cfg.llm_home);
                if sessions.is_empty() {
                    self.toast(
                        "No saved conversations in ~/llm/chats yet.",
                        ToastKind::Info,
                    );
                } else {
                    self.open_modal(Modal::ChatHistory {
                        sessions,
                        selected: 0,
                    });
                }
            }
            KeyCode::Char('E') => {
                self.export_current_chat_markdown(None);
            }
            KeyCode::Char('Y') => {
                self.open_memory_modal(String::new());
            }
            KeyCode::Char('p') => {
                if let Some(card) = self
                    .chat
                    .mercari_cards
                    .get(self.chat.mercari_sel)
                    .map(|p| p.card.clone())
                {
                    self.open_mercari_picture(&card, 0);
                }
            }
            KeyCode::Char('v') => {
                if !self.chat.mercari_cards.is_empty() {
                    self.chat.show_mercari_overview = !self.chat.show_mercari_overview;
                }
            }
            KeyCode::Esc => {
                if self.chat.streaming {
                    if let Some(h) = self.chat_handle.take() {
                        h.abort();
                    }
                    if self.chat.avatar_enabled {
                        if let Some(tid) = self.chat.active_turn_id.take() {
                            self.video_maker.send_interrupt(&tid);
                        }
                    }
                    self.chat.streaming = false;
                    self.chat.api_messages.pop();
                    self.chat.history.push(ChatMessage {
                        role: ChatRole::Notice,
                        content: "(stream cancelled)".into(),
                    });
                }
            }
            _ => {}
        }
    }
}
