use super::*;

impl App {
    pub fn load_memory_items_sync(&self, query: &str) -> Vec<MemorySearchItem> {
        let Ok(store) = crate::memory::MemoryStore::open(&self.cfg.llm_home) else {
            return Vec::new();
        };
        let q = query.trim();
        if q.is_empty() {
            return store
                .list(40)
                .unwrap_or_default()
                .into_iter()
                .map(|r| MemorySearchItem {
                    id: r.id,
                    content: r.content,
                    tags: r.tags,
                    meta: format!(
                        "{} · {}",
                        crate::memory::format_timestamp(r.created_at),
                        r.embed_model.as_deref().unwrap_or("fts")
                    ),
                })
                .collect();
        }
        store
            .search(q, None, 25)
            .unwrap_or_default()
            .into_iter()
            .map(|h| MemorySearchItem {
                id: h.id,
                content: h.content,
                tags: h.tags,
                meta: format!(
                    "{:.2} · {}",
                    h.score,
                    crate::memory::format_timestamp(h.created_at)
                ),
            })
            .collect()
    }

    pub fn spawn_memory_hybrid_search(&self, query: String) {
        let api = self.api.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let items = match crate::memory::recall(&api, &query, 25).await {
                Ok(hits) => hits
                    .into_iter()
                    .map(|h| MemorySearchItem {
                        id: h.id,
                        content: h.content,
                        tags: h.tags,
                        meta: format!(
                            "{:.2} · {}",
                            h.score,
                            crate::memory::format_timestamp(h.created_at)
                        ),
                    })
                    .collect(),
                Err(_) => Vec::new(),
            };
            let _ = tx.send(AppEvent::MemorySearchLoaded(items));
        });
    }

    pub fn open_memory_modal(&mut self, initial_query: String) {
        let mut input = TextInput::default();
        if !initial_query.is_empty() {
            input.set_value(&initial_query);
        }
        let items = self.load_memory_items_sync(&initial_query);
        let loading = !initial_query.trim().is_empty();
        if loading {
            self.spawn_memory_hybrid_search(initial_query);
        }
        self.open_modal(Modal::MemorySearch {
            input,
            items,
            selected: 0,
            loading,
        });
    }

    pub(super) fn handle_modal_key(&mut self, key: KeyEvent) {
        let Some(modal) = self.modal.take() else {
            self.mode = InputMode::Normal;
            return;
        };
        match modal {
            Modal::Publish(plan) => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.mode = InputMode::Normal;
                    self.start_publish();
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    self.mode = InputMode::Normal
                }
                _ => self.modal = Some(Modal::Publish(plan)),
            },
            Modal::MercariZoom {
                cards,
                mut selected,
                mut pic_idx,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('z') => {
                    self.mode = InputMode::Normal;
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    if !cards.is_empty() {
                        selected = if selected == 0 {
                            cards.len() - 1
                        } else {
                            selected - 1
                        };
                        pic_idx = 0;
                        self.chat.mercari_sel = selected;
                    }
                    self.modal = Some(Modal::MercariZoom {
                        cards,
                        selected,
                        pic_idx,
                    });
                }
                KeyCode::Right | KeyCode::Char('l') => {
                    if !cards.is_empty() {
                        selected = (selected + 1) % cards.len();
                        pic_idx = 0;
                        self.chat.mercari_sel = selected;
                    }
                    self.modal = Some(Modal::MercariZoom {
                        cards,
                        selected,
                        pic_idx,
                    });
                }
                KeyCode::Up | KeyCode::Char('k') | KeyCode::Char('[') => {
                    if let Some(card) = cards.get(selected) {
                        let total = card.photo_count();
                        if total > 1 {
                            pic_idx = if pic_idx == 0 { total - 1 } else { pic_idx - 1 };
                        }
                    }
                    self.modal = Some(Modal::MercariZoom {
                        cards,
                        selected,
                        pic_idx,
                    });
                }
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Char(']') => {
                    if let Some(card) = cards.get(selected) {
                        let total = card.photo_count();
                        if total > 1 {
                            pic_idx = (pic_idx + 1) % total;
                        }
                    }
                    self.modal = Some(Modal::MercariZoom {
                        cards,
                        selected,
                        pic_idx,
                    });
                }
                KeyCode::Char('o') | KeyCode::Enter => {
                    if let Some(card) = cards.get(selected) {
                        let url = card.url.clone();
                        self.launch_browser(&url);
                    }
                    self.modal = Some(Modal::MercariZoom {
                        cards,
                        selected,
                        pic_idx,
                    });
                }
                KeyCode::Char('p') => {
                    if let Some(card) = cards.get(selected) {
                        self.open_mercari_picture(card, pic_idx);
                    }
                    self.modal = Some(Modal::MercariZoom {
                        cards,
                        selected,
                        pic_idx,
                    });
                }
                KeyCode::Char('c') => {
                    if let Some(card) = cards.get(selected) {
                        self.copy_to_clipboard(&card.url);
                    }
                    self.modal = Some(Modal::MercariZoom {
                        cards,
                        selected,
                        pic_idx,
                    });
                }
                _ => {
                    self.modal = Some(Modal::MercariZoom {
                        cards,
                        selected,
                        pic_idx,
                    });
                }
            },
            Modal::ChatHistory {
                sessions,
                mut selected,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => self.mode = InputMode::Normal,
                KeyCode::Down | KeyCode::Char('j') => {
                    if !sessions.is_empty() {
                        selected = (selected + 1) % sessions.len();
                    }
                    self.modal = Some(Modal::ChatHistory { sessions, selected });
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if !sessions.is_empty() {
                        selected = if selected == 0 {
                            sessions.len() - 1
                        } else {
                            selected - 1
                        };
                    }
                    self.modal = Some(Modal::ChatHistory { sessions, selected });
                }
                KeyCode::Enter => {
                    self.mode = InputMode::Normal;
                    if let Some(s) = sessions.get(selected).cloned() {
                        self.restore_chat_session(s);
                        self.toast("Restored conversation history.", ToastKind::Ok);
                    }
                }
                _ => self.modal = Some(Modal::ChatHistory { sessions, selected }),
            },
            Modal::MemorySearch {
                mut input,
                mut items,
                mut selected,
                mut loading,
            } => {
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('d') {
                    if let Some(item) = items.get(selected).cloned() {
                        if crate::memory::MemoryStore::open(&self.cfg.llm_home)
                            .and_then(|s| s.delete(item.id))
                            .unwrap_or(false)
                        {
                            items.remove(selected);
                            if !items.is_empty() && selected >= items.len() {
                                selected = items.len() - 1;
                            }
                            self.toast(format!("Deleted memory #{}", item.id), ToastKind::Ok);
                        }
                    }
                    self.modal = Some(Modal::MemorySearch {
                        input,
                        items,
                        selected,
                        loading,
                    });
                    return;
                }
                match key.code {
                    KeyCode::Esc => self.mode = InputMode::Normal,
                    KeyCode::Down => {
                        if !items.is_empty() {
                            selected = (selected + 1) % items.len();
                        }
                        self.modal = Some(Modal::MemorySearch {
                            input,
                            items,
                            selected,
                            loading,
                        });
                    }
                    KeyCode::Up => {
                        if !items.is_empty() {
                            selected = if selected == 0 {
                                items.len() - 1
                            } else {
                                selected - 1
                            };
                        }
                        self.modal = Some(Modal::MemorySearch {
                            input,
                            items,
                            selected,
                            loading,
                        });
                    }
                    KeyCode::Delete => {
                        if let Some(item) = items.get(selected).cloned() {
                            if crate::memory::MemoryStore::open(&self.cfg.llm_home)
                                .and_then(|s| s.delete(item.id))
                                .unwrap_or(false)
                            {
                                items.remove(selected);
                                if !items.is_empty() && selected >= items.len() {
                                    selected = items.len() - 1;
                                }
                                self.toast(format!("Deleted memory #{}", item.id), ToastKind::Ok);
                            }
                        }
                        self.modal = Some(Modal::MemorySearch {
                            input,
                            items,
                            selected,
                            loading,
                        });
                    }
                    KeyCode::Enter => {
                        let q = input.value().trim().to_string();
                        if q.is_empty() {
                            items = self.load_memory_items_sync("");
                            selected = 0;
                            loading = false;
                        } else {
                            loading = true;
                            self.spawn_memory_hybrid_search(q);
                        }
                        self.modal = Some(Modal::MemorySearch {
                            input,
                            items,
                            selected,
                            loading,
                        });
                    }
                    KeyCode::Backspace => {
                        input.backspace();
                        items = self.load_memory_items_sync(input.value());
                        selected = 0;
                        self.modal = Some(Modal::MemorySearch {
                            input,
                            items,
                            selected,
                            loading: false,
                        });
                    }
                    KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                        input.insert_char(c);
                        items = self.load_memory_items_sync(input.value());
                        selected = 0;
                        self.modal = Some(Modal::MemorySearch {
                            input,
                            items,
                            selected,
                            loading: false,
                        });
                    }
                    _ => {
                        self.modal = Some(Modal::MemorySearch {
                            input,
                            items,
                            selected,
                            loading,
                        })
                    }
                }
            }
            Modal::BrowserEdit {
                mut input,
                error: _,
            } => match key.code {
                KeyCode::Esc => self.mode = InputMode::Normal,
                KeyCode::Enter => {
                    let val = input.value().trim().to_string();
                    match self.cfg.set_browser_cmd(&val) {
                        Ok(()) => {
                            self.mode = InputMode::Normal;
                            let saved = self.cfg.browser_cmd();
                            self.settings.last_message =
                                Some(format!("Browser saved to settings.json: {saved}"));
                            self.toast(format!("Browser: {saved}"), ToastKind::Ok);
                        }
                        Err(e) => {
                            self.modal = Some(Modal::BrowserEdit {
                                input,
                                error: Some(e.to_string()),
                            });
                        }
                    }
                }
                KeyCode::Backspace => {
                    input.backspace();
                    self.modal = Some(Modal::BrowserEdit { input, error: None });
                }
                KeyCode::Delete => {
                    input.delete();
                    self.modal = Some(Modal::BrowserEdit { input, error: None });
                }
                KeyCode::Left => {
                    input.move_left();
                    self.modal = Some(Modal::BrowserEdit { input, error: None });
                }
                KeyCode::Right => {
                    input.move_right();
                    self.modal = Some(Modal::BrowserEdit { input, error: None });
                }
                KeyCode::Home => {
                    input.home();
                    self.modal = Some(Modal::BrowserEdit { input, error: None });
                }
                KeyCode::End => {
                    input.end();
                    self.modal = Some(Modal::BrowserEdit { input, error: None });
                }
                KeyCode::Char(c) => {
                    input.insert_char(c);
                    self.modal = Some(Modal::BrowserEdit { input, error: None });
                }
                _ => self.modal = Some(Modal::BrowserEdit { input, error: None }),
            },
            Modal::Pay(order) => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.mode = InputMode::Normal;
                    self.start_agent_payment(*order);
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    self.mode = InputMode::Normal
                }
                _ => self.modal = Some(Modal::Pay(order)),
            },
            Modal::Help => {
                if matches!(
                    key.code,
                    KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Enter
                ) {
                    self.mode = InputMode::Normal;
                } else {
                    self.modal = Some(Modal::Help);
                }
            }
            Modal::Confirm {
                title,
                message,
                action,
                alt_label,
                alt_action,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    self.mode = InputMode::Normal;
                }
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    self.mode = InputMode::Normal;
                    if let Some(act) = alt_action {
                        self.execute_gpu_action(act);
                    }
                }
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.mode = InputMode::Normal;
                    match action {
                        ConfirmAction::QuitApp => self.should_quit = true,
                        ConfirmAction::SuspendForGpuOn(act) => {
                            self.suspend_request = Some(act);
                        }
                        ConfirmAction::KeyOff => match config::apply_key_action(&self.cfg, "off") {
                            Ok(r) => {
                                self.settings.last_message = Some(r.message.clone());
                                self.toast(r.message, ToastKind::Warn);
                                self.spawn_status_refresh();
                            }
                            Err(e) => self.toast(format!("{e}"), ToastKind::Error),
                        },
                        ConfirmAction::KeyNew => match config::apply_key_action(&self.cfg, "new") {
                            Ok(r) => {
                                self.settings.last_message = Some(r.message.clone());
                                self.toast("API key rotated.", ToastKind::Ok);
                                self.spawn_status_refresh();
                            }
                            Err(e) => self.toast(format!("{e}"), ToastKind::Error),
                        },
                    }
                }
                _ => {
                    self.modal = Some(Modal::Confirm {
                        title,
                        message,
                        action,
                        alt_label,
                        alt_action,
                    });
                }
            },
            Modal::CtxEdit {
                model_id,
                mut input,
                error: _,
            } => {
                match key.code {
                    KeyCode::Esc => {
                        self.mode = InputMode::Normal;
                    }
                    KeyCode::Enter => {
                        let s = input.value().trim().to_string();
                        let parsed = if s == "default" {
                            Ok(None)
                        } else if let Ok(n) = s.parse::<u64>() {
                            if n >= 2048 {
                                Ok(Some(n))
                            } else {
                                Err("Must be >= 2048 or 'default'.".to_string())
                            }
                        } else {
                            Err("Enter an integer >= 2048 or 'default'.".to_string())
                        };
                        match parsed {
                            Ok(sz) => match config::set_ctx(&self.cfg, &model_id, sz) {
                                Ok(applied) => {
                                    self.mode = InputMode::Normal;
                                    self.toast(
                                    format!("{model_id}: context {applied}. Restart server to apply."),
                                    ToastKind::Ok,
                                );
                                    self.spawn_models_refresh(false);
                                }
                                Err(e) => {
                                    self.modal = Some(Modal::CtxEdit {
                                        model_id,
                                        input,
                                        error: Some(e.to_string()),
                                    });
                                }
                            },
                            Err(e) => {
                                self.modal = Some(Modal::CtxEdit {
                                    model_id,
                                    input,
                                    error: Some(e),
                                });
                            }
                        }
                    }
                    KeyCode::Backspace => {
                        input.backspace();
                        self.modal = Some(Modal::CtxEdit {
                            model_id,
                            input,
                            error: None,
                        });
                    }
                    KeyCode::Delete => {
                        input.delete();
                        self.modal = Some(Modal::CtxEdit {
                            model_id,
                            input,
                            error: None,
                        });
                    }
                    KeyCode::Left => {
                        input.move_left();
                        self.modal = Some(Modal::CtxEdit {
                            model_id,
                            input,
                            error: None,
                        });
                    }
                    KeyCode::Right => {
                        input.move_right();
                        self.modal = Some(Modal::CtxEdit {
                            model_id,
                            input,
                            error: None,
                        });
                    }
                    KeyCode::Char(c) => {
                        input.insert_char(c);
                        self.modal = Some(Modal::CtxEdit {
                            model_id,
                            input,
                            error: None,
                        });
                    }
                    _ => {
                        self.modal = Some(Modal::CtxEdit {
                            model_id,
                            input,
                            error: None,
                        });
                    }
                }
            }
            Modal::DiagView {
                loading,
                releases,
                error,
                mut scroll,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => self.mode = InputMode::Normal,
                KeyCode::Down | KeyCode::Char('j') => {
                    scroll = scroll.saturating_add(1);
                    self.modal = Some(Modal::DiagView {
                        loading,
                        releases,
                        error,
                        scroll,
                    });
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    scroll = scroll.saturating_sub(1);
                    self.modal = Some(Modal::DiagView {
                        loading,
                        releases,
                        error,
                        scroll,
                    });
                }
                _ => {
                    self.modal = Some(Modal::DiagView {
                        loading,
                        releases,
                        error,
                        scroll,
                    });
                }
            },
            Modal::ModelPicker {
                target,
                options,
                mut selected,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => self.mode = InputMode::Normal,
                KeyCode::Down | KeyCode::Char('j') => {
                    if !options.is_empty() {
                        selected = (selected + 1) % options.len();
                    }
                    self.modal = Some(Modal::ModelPicker {
                        target,
                        options,
                        selected,
                    });
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if !options.is_empty() {
                        selected = if selected == 0 {
                            options.len() - 1
                        } else {
                            selected - 1
                        };
                    }
                    self.modal = Some(Modal::ModelPicker {
                        target,
                        options,
                        selected,
                    });
                }
                KeyCode::Enter => {
                    self.mode = InputMode::Normal;
                    if let Some(choice) = options.get(selected) {
                        match target {
                            ModelPickerTarget::ChatModel => {
                                self.chat.model = choice.clone();
                                self.toast(format!("Chat model: {choice}"), ToastKind::Info);
                            }
                            ModelPickerTarget::AnalyzeModel => {
                                let v = if choice.starts_with('(') {
                                    ""
                                } else {
                                    choice.as_str()
                                };
                                self.analyze_ocr.a_model.set_value(v);
                            }
                            ModelPickerTarget::OcrModel => {
                                let v = if choice.starts_with('(') {
                                    ""
                                } else {
                                    choice.as_str()
                                };
                                self.analyze_ocr.o_model.set_value(v);
                            }
                            ModelPickerTarget::BenchModel => {
                                self.bench_eval.bench_model = choice.clone();
                            }
                            ModelPickerTarget::EvalJudge => {
                                self.bench_eval.eval_judge = if choice.starts_with('(') {
                                    None
                                } else {
                                    Some(choice.clone())
                                };
                            }
                            ModelPickerTarget::HfAdvisorModel => {
                                self.models.hf_ai_model = if choice.starts_with('(') {
                                    None
                                } else {
                                    Some(choice.clone())
                                };
                                let label = self.hf_advisor_model();
                                self.toast(
                                    format!("HF AI advisor model: {label}"),
                                    ToastKind::Info,
                                );
                            }
                        }
                    }
                }
                _ => {
                    self.modal = Some(Modal::ModelPicker {
                        target,
                        options,
                        selected,
                    });
                }
            },
            Modal::RenameCommands {
                commands,
                mut scroll,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => self.mode = InputMode::Normal,
                KeyCode::Down | KeyCode::Char('j') => {
                    scroll = scroll.saturating_add(1);
                    self.modal = Some(Modal::RenameCommands { commands, scroll });
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    scroll = scroll.saturating_sub(1);
                    self.modal = Some(Modal::RenameCommands { commands, scroll });
                }
                _ => {
                    self.modal = Some(Modal::RenameCommands { commands, scroll });
                }
            },
        }
    }

    pub(super) fn handle_editing_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Esc {
            if self.tab == Tab::Models {
                self.models.filtering = false;
            }
            self.mode = InputMode::Normal;
            return;
        }

        match self.tab {
            Tab::Models => {
                if self.models.sub_view == ModelsSubView::HuggingFace {
                    match key.code {
                        KeyCode::Enter => {
                            self.models.filtering = false;
                            self.mode = InputMode::Normal;
                            self.start_hf_search();
                        }
                        KeyCode::Backspace => self.models.hf_query.backspace(),
                        KeyCode::Delete => self.models.hf_query.delete(),
                        KeyCode::Left => self.models.hf_query.move_left(),
                        KeyCode::Right => self.models.hf_query.move_right(),
                        KeyCode::Home => self.models.hf_query.home(),
                        KeyCode::End => self.models.hf_query.end(),
                        KeyCode::Char(c) => self.models.hf_query.insert_char(c),
                        _ => {}
                    }
                } else {
                    match key.code {
                        KeyCode::Enter => {
                            self.models.filtering = false;
                            self.mode = InputMode::Normal;
                        }
                        KeyCode::Backspace => {
                            self.models.catalog_filter.backspace();
                            self.models.catalog_sel = 0;
                        }
                        KeyCode::Delete => self.models.catalog_filter.delete(),
                        KeyCode::Left => self.models.catalog_filter.move_left(),
                        KeyCode::Right => self.models.catalog_filter.move_right(),
                        KeyCode::Home => self.models.catalog_filter.home(),
                        KeyCode::End => self.models.catalog_filter.end(),
                        KeyCode::Char(c) => {
                            self.models.catalog_filter.insert_char(c);
                            self.models.catalog_sel = 0;
                        }
                        _ => {}
                    }
                }
            }
            Tab::Chat => {
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('l') {
                    self.chat.reset();
                    return;
                }
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('y') {
                    self.open_memory_modal(String::new());
                    return;
                }
                match key.code {
                    KeyCode::Enter => {
                        if key.modifiers.contains(KeyModifiers::SHIFT)
                            || key.modifiers.contains(KeyModifiers::ALT)
                        {
                            self.chat.input.insert_newline();
                        } else {
                            self.send_chat_input();
                        }
                    }
                    KeyCode::Tab => {
                        let raw = self.chat.input.value().to_string();
                        let ac = chat_autocomplete_candidates(&raw);
                        if let Some((cmd, _)) = ac.first() {
                            if let Some(q) =
                                agent_chat_core::find_active_mention_query(&raw, raw.len())
                            {
                                let mut completed =
                                    String::with_capacity(raw.len() + cmd.len() + 1);
                                completed.push_str(&raw[..q.start]);
                                completed.push_str(cmd);
                                completed.push(' ');
                                completed.push_str(&raw[q.end..]);
                                self.chat.input.set_value(&completed);
                            } else {
                                self.chat.input.set_value(cmd);
                            }
                        }
                    }
                    KeyCode::Backspace => self.chat.input.backspace(),
                    KeyCode::Delete => self.chat.input.delete(),
                    KeyCode::Left => self.chat.input.move_left(),
                    KeyCode::Right => self.chat.input.move_right(),
                    KeyCode::Home => self.chat.input.home(),
                    KeyCode::End => self.chat.input.end(),
                    KeyCode::Up => {
                        self.chat.scroll_from_bottom =
                            self.chat.scroll_from_bottom.saturating_add(2);
                    }
                    KeyCode::Down => {
                        self.chat.scroll_from_bottom =
                            self.chat.scroll_from_bottom.saturating_sub(2);
                    }
                    KeyCode::PageUp => {
                        self.chat.scroll_from_bottom =
                            self.chat.scroll_from_bottom.saturating_add(10);
                    }
                    KeyCode::PageDown => {
                        self.chat.scroll_from_bottom =
                            self.chat.scroll_from_bottom.saturating_sub(10);
                    }
                    KeyCode::Char(c) => self.chat.input.insert_char(c),
                    _ => {}
                }
            }
            Tab::AnalyzeOcr => match key.code {
                KeyCode::Enter => self.mode = InputMode::Normal,
                KeyCode::Backspace => {
                    if let Some(ti) = self.analyze_ocr.active_text_input_mut() {
                        ti.backspace();
                    }
                }
                KeyCode::Delete => {
                    if let Some(ti) = self.analyze_ocr.active_text_input_mut() {
                        ti.delete();
                    }
                }
                KeyCode::Left => {
                    if let Some(ti) = self.analyze_ocr.active_text_input_mut() {
                        ti.move_left();
                    }
                }
                KeyCode::Right => {
                    if let Some(ti) = self.analyze_ocr.active_text_input_mut() {
                        ti.move_right();
                    }
                }
                KeyCode::Home => {
                    if let Some(ti) = self.analyze_ocr.active_text_input_mut() {
                        ti.home();
                    }
                }
                KeyCode::End => {
                    if let Some(ti) = self.analyze_ocr.active_text_input_mut() {
                        ti.end();
                    }
                }
                KeyCode::Char(c) => {
                    if let Some(ti) = self.analyze_ocr.active_text_input_mut() {
                        ti.insert_char(c);
                    }
                }
                _ => {}
            },
            Tab::Agent => match key.code {
                KeyCode::Enter => {
                    self.mode = InputMode::Normal;
                    match self.agent.field {
                        AgentField::Preimage => self.use_typed_preimage(),
                        AgentField::Address => {
                            match identity::set_address(&self.cfg, self.agent.address.value()) {
                                Ok(()) => self.set_agent_signing(Signing::On),
                                Err(e) => self.toast(format!("{e}"), ToastKind::Error),
                            }
                        }
                        AgentField::DiscoverSite => {
                            if self.agent.discover_site.value().trim().is_empty() {
                                self.agent
                                    .discover_site
                                    .set_value(agent::discover::DEFAULT_DISCOVER_SITE);
                            }
                            self.toast(
                                format!(
                                    "Discover site: {}",
                                    self.agent.discover_site.value().trim()
                                ),
                                ToastKind::Info,
                            );
                        }
                        AgentField::Site | AgentField::Args => {}
                    }
                }
                KeyCode::Backspace => self.agent.input_mut().backspace(),
                KeyCode::Delete => self.agent.input_mut().delete(),
                KeyCode::Left => self.agent.input_mut().move_left(),
                KeyCode::Right => self.agent.input_mut().move_right(),
                KeyCode::Home => self.agent.input_mut().home(),
                KeyCode::End => self.agent.input_mut().end(),
                KeyCode::Char(c) => self.agent.input_mut().insert_char(c),
                _ => {}
            },
            _ => {
                self.mode = InputMode::Normal;
            }
        }
    }

    pub(super) fn handle_normal_key(&mut self, key: KeyEvent) {
        if self.agent.show_qr {
            self.agent.show_qr = false;
            return;
        }
        // Global tab shortcuts
        match key.code {
            KeyCode::Char('1') => {
                self.tab = Tab::Dashboard;
                return;
            }
            KeyCode::Char('2') => {
                self.tab = Tab::Models;
                return;
            }
            KeyCode::Char('3') => {
                self.tab = Tab::Chat;
                return;
            }
            KeyCode::Char('4') => {
                self.tab = Tab::Logs;
                return;
            }
            KeyCode::Char('5') => {
                self.tab = Tab::AnalyzeOcr;
                return;
            }
            KeyCode::Char('6') => {
                self.tab = Tab::BenchEval;
                return;
            }
            KeyCode::Char('7') => {
                self.tab = Tab::Settings;
                return;
            }
            KeyCode::Char('8') => {
                self.tab = Tab::Agent;
                return;
            }
            KeyCode::Tab => {
                self.tab = self.tab.next();
                return;
            }
            KeyCode::BackTab => {
                self.tab = self.tab.prev();
                return;
            }
            KeyCode::Char('?') => {
                self.open_modal(Modal::Help);
                return;
            }
            KeyCode::Char('q') => {
                let active = self.active_work_labels();
                if !active.is_empty() {
                    self.open_modal(Modal::Confirm {
                        title: "Quit llm tui".into(),
                        message: format!("Still running: {}. Stop and quit?", active.join(", ")),
                        action: ConfirmAction::QuitApp,
                        alt_label: None,
                        alt_action: None,
                    });
                } else {
                    save_chat_session(&self.cfg.llm_home, &self.chat);
                    self.should_quit = true;
                }
                return;
            }
            _ => {}
        }

        match self.tab {
            Tab::Dashboard => self.handle_dashboard_key(key),
            Tab::Models => self.handle_models_key(key),
            Tab::Chat => self.handle_chat_key(key),
            Tab::Logs => self.handle_logs_key(key),
            Tab::AnalyzeOcr => self.handle_analyze_ocr_key(key),
            Tab::BenchEval => self.handle_bench_eval_key(key),
            Tab::Settings => self.handle_settings_key(key),
            Tab::Agent => self.handle_agent_key(key),
        }
    }

    pub(super) fn handle_dashboard_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('s') => {
                self.request_gpu_action(PendingGpuAction::StartServer { update: false })
            }
            KeyCode::Char('S') => {
                self.request_gpu_action(PendingGpuAction::StartServer { update: true })
            }
            KeyCode::Char('x') => {
                if self.has_owned_server() {
                    if let Some(ref mut child) = self.server_child {
                        #[cfg(unix)]
                        if let Some(pid) = child.id() {
                            unsafe {
                                libc::kill(pid as i32, libc::SIGTERM);
                            }
                        }
                        #[cfg(not(unix))]
                        let _ = child.start_kill();
                    }
                    self.dashboard
                        .push_log("Sending SIGTERM to llama-swap...".into());
                    self.toast("Stopping llama-swap...", ToastKind::Info);
                } else {
                    self.toast("No TUI-owned server to stop.", ToastKind::Info);
                }
            }
            KeyCode::Char('I') => {
                self.request_gpu_action(PendingGpuAction::Install { update: false })
            }
            KeyCode::Char('u') => {
                self.request_gpu_action(PendingGpuAction::Install { update: true })
            }
            KeyCode::Char('d') => self.spawn_diag(),
            KeyCode::Char('l') => self.dashboard.show_logs = !self.dashboard.show_logs,
            KeyCode::Char('r') => {
                self.spawn_status_refresh();
                self.toast("Refreshed status.", ToastKind::Info);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.dashboard.scroll = self.dashboard.scroll.saturating_add(1);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.dashboard.scroll = self.dashboard.scroll.saturating_sub(1);
            }
            _ => {}
        }
    }
}
