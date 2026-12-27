use super::*;

impl App {
    pub(super) fn start_analyze(&mut self) {
        if self.analyze_ocr.a_running {
            return;
        }
        let source = self.analyze_ocr.a_source.value().trim().to_string();
        if source.is_empty() {
            self.toast("Enter a source file path or URL.", ToastKind::Warn);
            return;
        }
        let lang = self.analyze_ocr.a_lang.value().trim().to_string();
        let model_opt =
            Some(self.analyze_ocr.a_model.value().trim().to_string()).filter(|s| !s.is_empty());
        let host_opt =
            Some(self.analyze_ocr.a_host.value().trim().to_string()).filter(|s| !s.is_empty());
        let fast = self.analyze_ocr.a_fast;
        let api = ApiClient::new(&self.cfg, host_opt.as_deref());

        self.analyze_ocr.a_running = true;
        self.analyze_ocr.a_status = "starting...".into();
        self.analyze_ocr.a_reasoning.clear();
        self.analyze_ocr.a_output.clear();
        self.analyze_ocr.a_summary.clear();
        self.analyze_ocr.a_saved_path = None;
        self.analyze_ocr.a_error = None;
        self.analyze_ocr.a_scroll = 0;

        let tx = self.event_tx.clone();
        self.analyze_handle = Some(tokio::spawn(async move {
            let (atx, mut arx) = mpsc::unbounded_channel::<AnalyzeEvent>();
            let tx_fwd = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(ev) = arx.recv().await {
                    let _ = tx_fwd.send(AppEvent::Analyze(ev));
                }
            });
            let res = analyze::run_analyze_streaming(
                &api,
                &source,
                if lang.is_empty() {
                    "the same language as the article"
                } else {
                    &lang
                },
                fast,
                model_opt.as_deref(),
                atx,
            )
            .await
            .map_err(|e| e.to_string());
            let _ = fwd.await;
            let _ = tx.send(AppEvent::AnalyzeFinished(res));
        }));
    }

    pub(super) fn start_ocr(&mut self) {
        if self.analyze_ocr.o_running {
            return;
        }
        let image = self.analyze_ocr.o_image.value().trim().to_string();
        if image.is_empty() {
            self.toast("Enter an image path.", ToastKind::Warn);
            return;
        }
        let mode = OCR_MODES[self.analyze_ocr.o_mode_idx % OCR_MODES.len()].to_string();
        let split = self.analyze_ocr.o_split.value().trim().to_string();
        let crop =
            Some(self.analyze_ocr.o_crop.value().trim().to_string()).filter(|s| !s.is_empty());
        let model =
            Some(self.analyze_ocr.o_model.value().trim().to_string()).filter(|s| !s.is_empty());
        let max_tokens = self
            .analyze_ocr
            .o_max_tokens
            .value()
            .trim()
            .parse::<u64>()
            .unwrap_or(4096);
        let out_opt =
            Some(self.analyze_ocr.o_out.value().trim().to_string()).filter(|s| !s.is_empty());

        self.analyze_ocr.o_running = true;
        self.analyze_ocr.o_status = "preparing image...".into();
        self.analyze_ocr.o_output.clear();
        self.analyze_ocr.o_stuck = false;
        self.analyze_ocr.o_saved_path = None;
        self.analyze_ocr.o_error = None;
        self.analyze_ocr.o_scroll = 0;

        let api = self.api.clone();
        let tx = self.event_tx.clone();
        self.ocr_handle = Some(tokio::spawn(async move {
            let (otx, mut orx) = mpsc::unbounded_channel::<OcrEvent>();
            let tx_fwd = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(ev) = orx.recv().await {
                    let _ = tx_fwd.send(AppEvent::Ocr(ev));
                }
            });
            let res = ocr::run_ocr_streaming(
                &api,
                &image,
                &mode,
                if split.is_empty() { "auto" } else { &split },
                model.as_deref(),
                crop.as_deref(),
                max_tokens,
                out_opt.as_deref(),
                otx,
            )
            .await
            .map_err(|e| e.to_string());
            let _ = fwd.await;
            let _ = tx.send(AppEvent::OcrFinished(res));
        }));
    }

    pub(super) fn start_bench(&mut self) {
        if self.bench_eval.bench_running {
            return;
        }
        let model = self.bench_eval.bench_model.clone();
        self.bench_eval.bench_running = true;
        self.bench_eval.bench_status = format!("Starting benchmark for {model}...");
        self.bench_eval.bench_results.clear();
        self.bench_eval.bench_error = None;
        let api = self.api.clone();
        let tx = self.event_tx.clone();
        self.bench_handle = Some(tokio::spawn(async move {
            let (btx, mut brx) = mpsc::unbounded_channel::<BenchEvent>();
            let tx_fwd = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(ev) = brx.recv().await {
                    let _ = tx_fwd.send(AppEvent::Bench(ev));
                }
            });
            let res = eval::run_bench_streaming(&api, &model, btx)
                .await
                .map_err(|e| e.to_string());
            let _ = fwd.await;
            let _ = tx.send(AppEvent::BenchFinished(res));
        }));
    }

    pub(super) fn start_eval(&mut self) {
        if self.bench_eval.eval_running {
            return;
        }
        if self.bench_eval.eval_selected_models.is_empty() {
            self.toast("Select at least one model for eval.", ToastKind::Warn);
            return;
        }
        let pairs = self.bench_eval.selected_pairs();
        let what = EVAL_SUITES[self.bench_eval.eval_suite_idx % EVAL_SUITES.len()].to_string();
        if (what == "all" || what == "translation") && pairs.is_empty() {
            self.toast("Select at least one translation pair.", ToastKind::Warn);
            return;
        }
        let cfg = EvalConfig {
            what,
            models: self.bench_eval.eval_selected_models.clone(),
            judge: self.bench_eval.eval_judge.clone(),
            pairs,
            fast: self.bench_eval.eval_fast,
            step: self.bench_eval.eval_step,
            no_run: self.bench_eval.eval_no_run,
        };
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (step_tx, step_rx) = mpsc::unbounded_channel();
        self.eval_cancel_tx = Some(cancel_tx);
        self.eval_step_tx = Some(step_tx);
        self.bench_eval.eval_running = true;
        self.bench_eval.eval_status = "starting...".into();
        self.bench_eval.eval_done = 0;
        self.bench_eval.eval_total = 0;
        self.bench_eval.eval_items.clear();
        self.bench_eval.eval_summary.clear();
        self.bench_eval.eval_report_path = None;
        self.bench_eval.eval_error = None;
        self.bench_eval.eval_scroll = 0;
        self.bench_eval.eval_step_pause = None;

        let api = self.api.clone();
        let tx = self.event_tx.clone();
        self.eval_handle = Some(tokio::spawn(async move {
            let (etx, mut erx) = mpsc::unbounded_channel::<EvalEvent>();
            let tx_fwd = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(ev) = erx.recv().await {
                    let _ = tx_fwd.send(AppEvent::Eval(ev));
                }
            });
            let res = eval::run_eval_streaming(api, cfg, etx, cancel_rx, step_rx)
                .await
                .map_err(|e| e.to_string());
            let _ = fwd.await;
            let _ = tx.send(AppEvent::EvalFinished(res));
        }));
    }

    // ---- Agent: call an MCP site, and pay it

    /// Run a step of the agent. One at a time, and its last event ends it.
    pub(super) fn handle_logs_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('w') => {
                self.logs.sub_view = LogsSubView::Watch;
                return;
            }
            KeyCode::Char('e') => {
                self.logs.sub_view = LogsSubView::Errors;
                self.spawn_errors_refresh();
                return;
            }
            KeyCode::Char('h') => {
                self.logs.sub_view = LogsSubView::History;
                self.spawn_conversations_refresh();
                return;
            }
            _ => {}
        }
        match self.logs.sub_view {
            LogsSubView::Watch => match key.code {
                KeyCode::Char('p') => self.logs.watch_paused = !self.logs.watch_paused,
                KeyCode::Down | KeyCode::Char('j') => {
                    if !self.logs.watch_entries.is_empty() {
                        self.logs.watch_selected =
                            (self.logs.watch_selected + 1).min(self.logs.watch_entries.len() - 1);
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.logs.watch_selected = self.logs.watch_selected.saturating_sub(1);
                }
                KeyCode::Enter => {
                    if let Some(entry) = self.logs.watch_entries.get(self.logs.watch_selected) {
                        if let Some(rid) = entry.request_id {
                            self.logs.sub_view = LogsSubView::History;
                            if let Some(pos) =
                                self.logs.conversations.iter().position(|c| c.id == rid)
                            {
                                self.logs.conv_selected = pos;
                                let raw = self.logs.conversations[pos].raw.clone();
                                self.spawn_conversation_detail(raw);
                            } else {
                                self.spawn_conversations_refresh();
                            }
                        }
                    }
                }
                _ => {}
            },
            LogsSubView::Errors => match key.code {
                KeyCode::Char('+') | KeyCode::Char('=') => {
                    self.logs.errors_last = (self.logs.errors_last + 5).min(200);
                    self.spawn_errors_refresh();
                }
                KeyCode::Char('-') => {
                    self.logs.errors_last = self.logs.errors_last.saturating_sub(5).max(5);
                    self.spawn_errors_refresh();
                }
                KeyCode::Char('W') => {
                    self.logs.errors_watch = !self.logs.errors_watch;
                }
                KeyCode::Char('r') => self.spawn_errors_refresh(),
                KeyCode::Down | KeyCode::Char('j') => {
                    self.logs.errors_scroll = self.logs.errors_scroll.saturating_add(2);
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.logs.errors_scroll = self.logs.errors_scroll.saturating_sub(2);
                }
                _ => {}
            },
            LogsSubView::History => match key.code {
                KeyCode::Char(' ') => self.logs.detail_focus = !self.logs.detail_focus,
                KeyCode::Char('F') => self.logs.show_follow = !self.logs.show_follow,
                KeyCode::Char('H') => self.logs.show_history = !self.logs.show_history,
                KeyCode::Char('R') => self.logs.show_reasoning = !self.logs.show_reasoning,
                KeyCode::Char('r') => self.spawn_conversations_refresh(),
                KeyCode::Char('g') => {
                    if self.logs.detail_focus {
                        self.logs.detail_scroll = 0;
                    } else if !self.logs.conversations.is_empty() {
                        self.logs.conv_selected = 0;
                        let raw = self.logs.conversations[0].raw.clone();
                        self.spawn_conversation_detail(raw);
                    }
                }
                KeyCode::Char('G') => {
                    if !self.logs.conversations.is_empty() {
                        self.logs.conv_selected = self.logs.conversations.len() - 1;
                        let raw = self.logs.conversations[self.logs.conv_selected].raw.clone();
                        self.spawn_conversation_detail(raw);
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if self.logs.detail_focus {
                        self.logs.detail_scroll = self.logs.detail_scroll.saturating_add(2);
                    } else if !self.logs.conversations.is_empty() {
                        let next =
                            (self.logs.conv_selected + 1).min(self.logs.conversations.len() - 1);
                        if next != self.logs.conv_selected {
                            self.logs.conv_selected = next;
                            let raw = self.logs.conversations[next].raw.clone();
                            self.spawn_conversation_detail(raw);
                        }
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if self.logs.detail_focus {
                        self.logs.detail_scroll = self.logs.detail_scroll.saturating_sub(2);
                    } else if !self.logs.conversations.is_empty() {
                        let prev = self.logs.conv_selected.saturating_sub(1);
                        if prev != self.logs.conv_selected {
                            self.logs.conv_selected = prev;
                            let raw = self.logs.conversations[prev].raw.clone();
                            self.spawn_conversation_detail(raw);
                        }
                    }
                }
                _ => {}
            },
        }
    }

    pub(super) fn handle_analyze_ocr_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('a') => {
                self.analyze_ocr.sub_view = AnalyzeOcrSubView::Analyze;
                return;
            }
            KeyCode::Char('o') => {
                self.analyze_ocr.sub_view = AnalyzeOcrSubView::Ocr;
                return;
            }
            KeyCode::Esc => {
                match self.analyze_ocr.sub_view {
                    AnalyzeOcrSubView::Analyze => {
                        if let Some(h) = self.analyze_handle.take() {
                            h.abort();
                            self.analyze_ocr.a_running = false;
                            self.toast("Analyze cancelled.", ToastKind::Warn);
                        }
                    }
                    AnalyzeOcrSubView::Ocr => {
                        if let Some(h) = self.ocr_handle.take() {
                            h.abort();
                            self.analyze_ocr.o_running = false;
                            self.toast("OCR cancelled.", ToastKind::Warn);
                        }
                    }
                }
                return;
            }
            _ => {}
        }

        match self.analyze_ocr.sub_view {
            AnalyzeOcrSubView::Analyze => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    self.analyze_ocr.a_field = (self.analyze_ocr.a_field + 1) % 7;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.analyze_ocr.a_field = if self.analyze_ocr.a_field == 0 {
                        6
                    } else {
                        self.analyze_ocr.a_field - 1
                    };
                }
                KeyCode::Char('J') => {
                    self.analyze_ocr.a_scroll = self.analyze_ocr.a_scroll.saturating_add(2)
                }
                KeyCode::Char('K') => {
                    self.analyze_ocr.a_scroll = self.analyze_ocr.a_scroll.saturating_sub(2)
                }
                KeyCode::Char('R') => self.start_analyze(),
                KeyCode::Char('m') => self.open_model_picker(ModelPickerTarget::AnalyzeModel),
                KeyCode::Char(' ') => match self.analyze_ocr.a_field {
                    1 => {
                        let cur = self.analyze_ocr.a_lang.value();
                        let idx = LANG_PRESETS.iter().position(|&p| p == cur).unwrap_or(0);
                        self.analyze_ocr
                            .a_lang
                            .set_value(LANG_PRESETS[(idx + 1) % LANG_PRESETS.len()]);
                    }
                    3 => self.analyze_ocr.a_fast = !self.analyze_ocr.a_fast,
                    4 => self.analyze_ocr.a_show_thinking = !self.analyze_ocr.a_show_thinking,
                    _ => {}
                },
                KeyCode::Enter | KeyCode::Char('i') => match self.analyze_ocr.a_field {
                    0 | 1 | 2 | 5 => self.mode = InputMode::Editing,
                    3 => self.analyze_ocr.a_fast = !self.analyze_ocr.a_fast,
                    4 => self.analyze_ocr.a_show_thinking = !self.analyze_ocr.a_show_thinking,
                    6 => self.start_analyze(),
                    _ => {}
                },
                _ => {}
            },
            AnalyzeOcrSubView::Ocr => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    self.analyze_ocr.o_field = (self.analyze_ocr.o_field + 1) % 8;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.analyze_ocr.o_field = if self.analyze_ocr.o_field == 0 {
                        7
                    } else {
                        self.analyze_ocr.o_field - 1
                    };
                }
                KeyCode::Char('J') => {
                    self.analyze_ocr.o_scroll = self.analyze_ocr.o_scroll.saturating_add(2)
                }
                KeyCode::Char('K') => {
                    self.analyze_ocr.o_scroll = self.analyze_ocr.o_scroll.saturating_sub(2)
                }
                KeyCode::Char('R') => self.start_ocr(),
                KeyCode::Char('m') => self.open_model_picker(ModelPickerTarget::OcrModel),
                KeyCode::Char(' ') => {
                    if self.analyze_ocr.o_field == 1 {
                        self.analyze_ocr.o_mode_idx =
                            (self.analyze_ocr.o_mode_idx + 1) % OCR_MODES.len();
                    }
                }
                KeyCode::Enter | KeyCode::Char('i') => match self.analyze_ocr.o_field {
                    0 | 2 | 3 | 4 | 5 | 6 => self.mode = InputMode::Editing,
                    1 => {
                        self.analyze_ocr.o_mode_idx =
                            (self.analyze_ocr.o_mode_idx + 1) % OCR_MODES.len()
                    }
                    7 => self.start_ocr(),
                    _ => {}
                },
                _ => {}
            },
        }
    }

    pub(super) fn handle_bench_eval_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('b') => {
                self.bench_eval.sub_view = BenchEvalSubView::Bench;
                return;
            }
            KeyCode::Char('e') => {
                self.bench_eval.sub_view = BenchEvalSubView::Eval;
                return;
            }
            _ => {}
        }

        match self.bench_eval.sub_view {
            BenchEvalSubView::Bench => match key.code {
                KeyCode::Char('m') => self.open_model_picker(ModelPickerTarget::BenchModel),
                KeyCode::Char('r') | KeyCode::Enter => self.start_bench(),
                KeyCode::Esc => {
                    if let Some(h) = self.bench_handle.take() {
                        h.abort();
                        self.bench_eval.bench_running = false;
                        self.toast("Benchmark cancelled.", ToastKind::Warn);
                    }
                }
                _ => {}
            },
            BenchEvalSubView::Eval => {
                // Step pause intercepts Enter / Esc
                if self.bench_eval.eval_step_pause.is_some() {
                    match key.code {
                        KeyCode::Enter => {
                            self.bench_eval.eval_step_pause = None;
                            if let Some(ref tx) = self.eval_step_tx {
                                let _ = tx.send(());
                            }
                            return;
                        }
                        KeyCode::Esc => {
                            self.bench_eval.eval_step_pause = None;
                            if let Some(tx) = self.eval_cancel_tx.take() {
                                let _ = tx.send(());
                            }
                            return;
                        }
                        _ => return,
                    }
                }
                match key.code {
                    KeyCode::Esc => {
                        if let Some(tx) = self.eval_cancel_tx.take() {
                            let _ = tx.send(());
                            self.toast("Stopping eval & writing report...", ToastKind::Warn);
                        }
                    }
                    KeyCode::Char('r') => self.start_eval(),
                    KeyCode::Char('s') => {
                        self.bench_eval.eval_suite_idx =
                            (self.bench_eval.eval_suite_idx + 1) % EVAL_SUITES.len();
                    }
                    KeyCode::Char('J') => self.open_model_picker(ModelPickerTarget::EvalJudge),
                    KeyCode::Char('f') => self.bench_eval.eval_fast = !self.bench_eval.eval_fast,
                    KeyCode::Char('N') => {
                        self.bench_eval.eval_no_run = !self.bench_eval.eval_no_run
                    }
                    KeyCode::Char('S') => self.bench_eval.eval_step = !self.bench_eval.eval_step,
                    KeyCode::Char('v') => {
                        self.bench_eval.eval_config_section =
                            (self.bench_eval.eval_config_section + 1) % 3;
                    }
                    KeyCode::Left | KeyCode::Char('h') => match self.bench_eval.eval_config_section
                    {
                        1 => {
                            self.bench_eval.eval_model_cursor =
                                self.bench_eval.eval_model_cursor.saturating_sub(1);
                        }
                        2 => {
                            self.bench_eval.eval_pair_cursor =
                                self.bench_eval.eval_pair_cursor.saturating_sub(1);
                        }
                        _ => {}
                    },
                    KeyCode::Right | KeyCode::Char('l') => {
                        match self.bench_eval.eval_config_section {
                            1 => {
                                if !self.models.installed.is_empty() {
                                    self.bench_eval.eval_model_cursor =
                                        (self.bench_eval.eval_model_cursor + 1)
                                            .min(self.models.installed.len() - 1);
                                }
                            }
                            2 => {
                                self.bench_eval.eval_pair_cursor =
                                    (self.bench_eval.eval_pair_cursor + 1)
                                        .min(DEFAULT_PAIRS.len() - 1);
                            }
                            _ => {}
                        }
                    }
                    KeyCode::Char(' ') => match self.bench_eval.eval_config_section {
                        1 => {
                            if let Some(m) =
                                self.models.installed.get(self.bench_eval.eval_model_cursor)
                            {
                                if let Some(pos) = self
                                    .bench_eval
                                    .eval_selected_models
                                    .iter()
                                    .position(|x| x == &m.id)
                                {
                                    self.bench_eval.eval_selected_models.remove(pos);
                                } else {
                                    self.bench_eval.eval_selected_models.push(m.id.clone());
                                }
                            }
                        }
                        2 => {
                            if let Some(b) = self
                                .bench_eval
                                .eval_pairs
                                .get_mut(self.bench_eval.eval_pair_cursor)
                            {
                                *b = !*b;
                            }
                        }
                        _ => {}
                    },
                    KeyCode::Down | KeyCode::Char('j') => {
                        self.bench_eval.eval_scroll = self.bench_eval.eval_scroll.saturating_add(1);
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.bench_eval.eval_scroll = self.bench_eval.eval_scroll.saturating_sub(1);
                    }
                    _ => {}
                }
            }
        }
    }
}
