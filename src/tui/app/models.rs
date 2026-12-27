use super::*;

impl App {
    pub(super) fn start_model_download(&mut self, catalog_name: String, vision: bool) {
        if self.models.job_running {
            self.toast("A model download is already running.", ToastKind::Warn);
            return;
        }
        self.models.job_running = true;
        self.models.job_status = format!("Downloading {catalog_name}...");
        self.models.job_progress = None;
        let cfg = self.cfg.clone();
        let tx = self.event_tx.clone();
        self.model_job_handle = Some(tokio::spawn(async move {
            let (ptx, mut prx) = mpsc::unbounded_channel::<ProgressMsg>();
            let tx_fwd = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(msg) = prx.recv().await {
                    let _ = tx_fwd.send(AppEvent::ModelJobProgress(msg));
                }
            });
            let res = install::add_model_progress(&cfg, &catalog_name, vision, &ptx)
                .await
                .map_err(|e| e.to_string());
            drop(ptx);
            let _ = fwd.await;
            let _ = tx.send(AppEvent::ModelJobDone(res));
        }));
    }

    pub(super) fn start_mmproj_download(&mut self, catalog_name: String) {
        if self.models.job_running {
            self.toast("A model download is already running.", ToastKind::Warn);
            return;
        }
        self.models.job_running = true;
        self.models.job_status = format!("Downloading vision part for {catalog_name}...");
        self.models.job_progress = None;
        let cfg = self.cfg.clone();
        let tx = self.event_tx.clone();
        self.model_job_handle = Some(tokio::spawn(async move {
            let (ptx, mut prx) = mpsc::unbounded_channel::<ProgressMsg>();
            let tx_fwd = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(msg) = prx.recv().await {
                    let _ = tx_fwd.send(AppEvent::ModelJobProgress(msg));
                }
            });
            let res = install::download_mmproj_progress(&cfg, &catalog_name, &ptx)
                .await
                .map_err(|e| e.to_string());
            drop(ptx);
            let _ = fwd.await;
            let _ = tx.send(AppEvent::ModelJobDone(res));
        }));
    }

    pub(super) fn hf_advisor_model(&self) -> String {
        if let Some(ref m) = self.models.hf_ai_model {
            return m.clone();
        }
        if let Some(ref mon) = self.dashboard.monitor {
            if let Some(ready) = mon.models.iter().find(|m| m.state == "ready") {
                return ready.id.clone();
            }
        }
        self.cfg.default_model()
    }

    pub(super) fn hf_hw_context(&self) -> HardwareContext {
        let avail_ram_gb = if self.models.avail_ram_gb > 0 {
            self.models.avail_ram_gb
        } else {
            install::avail_ram_gb()
        };
        let gpu_summary = self
            .dashboard
            .monitor
            .as_ref()
            .and_then(|m| m.gpu.as_ref())
            .map(|g| {
                format!(
                    "{} ({:.1}/{:.1} GB VRAM used)",
                    g.name,
                    g.used / 1024.0,
                    g.total / 1024.0
                )
            });
        let installed_ids = self.models.installed.iter().map(|m| m.id.clone()).collect();
        HardwareContext {
            avail_ram_gb,
            gpu_summary,
            installed_ids,
        }
    }

    pub(super) fn cancel_hf_ai(&mut self) {
        if let Some(h) = self.hf_ai_handle.take() {
            h.abort();
        }
        self.models.hf_ai_running = false;
        self.models.hf_ai_status.clear();
    }

    pub(super) fn start_hf_search(&mut self) {
        let query = self.models.hf_query.value().trim().to_string();
        if query.is_empty() {
            return;
        }
        self.cancel_hf_ai();
        self.models.hf_searching = true;
        self.models.hf_error = None;
        self.models.hf_files = None;
        self.models.hf_focus_files = false;
        self.models.hf_ai_answer.clear();
        self.models.hf_ai_error = None;
        self.models.hf_ai_picked_repo = None;
        self.models.hf_ai_picked_file = None;
        self.models.hf_ai_queries.clear();
        self.models.hf_ai_scroll = 0;

        let tx = self.event_tx.clone();
        if self.models.hf_ai_enabled {
            self.models.hf_ai_running = true;
            self.models.hf_ai_status = "Planning Hugging Face search...".into();
            let api = self.api.clone();
            let model = self.hf_advisor_model();
            let hw = self.hf_hw_context();
            self.hf_ai_handle = Some(tokio::spawn(async move {
                let res = hf_advisor::ai_search_hf_gguf(&api, &model, &query, &hw)
                    .await
                    .map_err(|e| e.to_string());
                let _ = tx.send(AppEvent::HfSearchAiLoaded(res));
            }));
        } else {
            self.models.hf_ai_queries = vec![query.clone()];
            tokio::spawn(async move {
                let res = install::search_hf_gguf(&query)
                    .await
                    .map_err(|e| e.to_string());
                let _ = tx.send(AppEvent::HfSearchLoaded(res));
            });
        }
    }

    pub(super) fn start_hf_ai_recommend_repos(&mut self) {
        if self.models.hf_repos.is_empty() {
            return;
        }
        self.cancel_hf_ai();
        self.models.hf_ai_running = true;
        self.models.hf_ai_status = "Evaluating repositories...".into();
        self.models.hf_ai_answer.clear();
        self.models.hf_ai_error = None;
        self.models.hf_ai_picked_repo = None;
        self.models.hf_ai_scroll = 0;

        let api = self.api.clone();
        let model = self.hf_advisor_model();
        let query = self.models.hf_query.value().to_string();
        let searched_queries = self.models.hf_ai_queries.clone();
        let repos = self.models.hf_repos.clone();
        let hw = self.hf_hw_context();
        let tx = self.event_tx.clone();
        self.hf_ai_handle = Some(tokio::spawn(async move {
            hf_advisor::stream_recommend_repos(
                &api,
                &model,
                &query,
                &searched_queries,
                &repos,
                &hw,
                |ev| {
                    let _ = tx.send(AppEvent::HfAdvisor(ev));
                },
            )
            .await;
        }));
    }

    pub(super) fn start_hf_ai_recommend_file(&mut self) {
        let Some(files) = self.models.hf_files.clone() else {
            return;
        };
        if files.ggufs.is_empty() {
            return;
        }
        self.cancel_hf_ai();
        self.models.hf_ai_running = true;
        self.models.hf_ai_status = "Evaluating GGUF quantizations...".into();
        self.models.hf_ai_answer.clear();
        self.models.hf_ai_error = None;
        self.models.hf_ai_picked_file = None;
        self.models.hf_ai_scroll = 0;

        let api = self.api.clone();
        let model = self.hf_advisor_model();
        let query = self.models.hf_query.value().to_string();
        let hw = self.hf_hw_context();
        let tx = self.event_tx.clone();
        self.hf_ai_handle = Some(tokio::spawn(async move {
            hf_advisor::stream_recommend_file(&api, &model, &query, &files, &hw, |ev| {
                let _ = tx.send(AppEvent::HfAdvisor(ev));
            })
            .await;
        }));
    }

    pub(super) fn current_hf_compare_candidate(
        &self,
    ) -> Option<crate::tui::tabs::models::CompareCandidate> {
        use crate::tui::tabs::models::CompareCandidate;
        if self.models.hf_focus_files {
            let files = self.models.hf_files.as_ref()?;
            let f = files.ggufs.get(self.models.hf_file_sel)?;
            let base = f.path.rsplit('/').next().unwrap_or(&f.path).to_string();
            return Some(CompareCandidate {
                key: format!("{}/{}", files.repo_id, f.path),
                repo_id: files.repo_id.clone(),
                file_name: Some(base),
                size_bytes: Some(f.size_bytes),
                mmproj_bytes: files.best_mmproj.as_ref().map(|m| m.size_bytes),
                url: format!(
                    "https://huggingface.co/{}/blob/main/{}",
                    files.repo_id, f.path
                ),
            });
        }
        let repo = self.models.hf_repos.get(self.models.hf_repo_sel)?;
        Some(CompareCandidate {
            key: repo.id.clone(),
            repo_id: repo.id.clone(),
            file_name: None,
            size_bytes: None,
            mmproj_bytes: None,
            url: format!("https://huggingface.co/{}", repo.id),
        })
    }

    pub(super) fn toggle_hf_compare(&mut self) {
        let Some(cand) = self.current_hf_compare_candidate() else {
            self.toast("Nothing highlighted to select.", ToastKind::Info);
            return;
        };
        if let Some(pos) = self
            .models
            .compare_list
            .iter()
            .position(|c| c.key == cand.key)
        {
            self.models.compare_list.remove(pos);
            self.toast(
                format!(
                    "Removed from compare ({} selected)",
                    self.models.compare_list.len()
                ),
                ToastKind::Info,
            );
        } else {
            self.models.compare_list.push(cand);
            self.toast(
                format!(
                    "Selected for compare ({} selected)",
                    self.models.compare_list.len()
                ),
                ToastKind::Ok,
            );
        }
    }

    pub(super) fn copy_hf_selection(&mut self) {
        if !self.models.compare_list.is_empty() {
            let text = self
                .models
                .compare_list
                .iter()
                .enumerate()
                .map(|(i, c)| format!("{}. {}", i + 1, c.format_line()))
                .collect::<Vec<_>>()
                .join("\n");
            self.copy_to_clipboard(&text);
            return;
        }
        if let Some(cand) = self.current_hf_compare_candidate() {
            self.copy_to_clipboard(&cand.format_line());
        } else {
            self.toast("Nothing selected to copy.", ToastKind::Info);
        }
    }

    pub(super) fn start_hf_ai_compare(&mut self) {
        let mut candidates: Vec<String> = self
            .models
            .compare_list
            .iter()
            .map(|c| c.format_line())
            .collect();
        if candidates.len() == 1 {
            if let Some(cur) = self.current_hf_compare_candidate() {
                if self.models.compare_list.first().map(|c| &c.key) != Some(&cur.key) {
                    candidates.push(cur.format_line());
                }
            }
        }
        if candidates.is_empty() {
            if self.models.hf_focus_files {
                if let Some(files) = &self.models.hf_files {
                    let mm = files.best_mmproj.as_ref().map(|m| m.size_bytes);
                    for f in files.ggufs.iter().take(5) {
                        let base = f.path.rsplit('/').next().unwrap_or(&f.path);
                        let sz = crate::orphans::fmt_gib(f.size_bytes);
                        let mm_note = mm
                            .map(|m| format!(" (+ {} vision)", crate::orphans::fmt_gib(m)))
                            .unwrap_or_default();
                        candidates
                            .push(format!("{} / {} — {}{}", files.repo_id, base, sz, mm_note));
                    }
                }
            } else {
                for r in self.models.hf_repos.iter().take(5) {
                    candidates.push(format!(
                        "{} (downloads: {}, vision: {})",
                        r.id, r.downloads, r.has_vision_tag
                    ));
                }
            }
        }
        if candidates.is_empty() {
            self.toast("Search or select models first (/ or x).", ToastKind::Info);
            return;
        }

        self.cancel_hf_ai();
        self.models.hf_ai_running = true;
        self.models.hf_ai_status = "Comparing models...".into();
        self.models.hf_ai_answer.clear();
        self.models.hf_ai_error = None;
        self.models.hf_ai_scroll = 0;
        let api = self.api.clone();
        let model = self
            .models
            .hf_ai_model
            .clone()
            .unwrap_or_else(|| self.cfg.default_model());
        let query = self.models.hf_query.value().trim().to_string();
        let hw = self.hf_hw_context();
        let tx = self.event_tx.clone();
        self.hf_ai_handle = Some(tokio::spawn(async move {
            hf_advisor::stream_compare_models(&api, &model, &query, &candidates, &hw, |ev| {
                let _ = tx.send(AppEvent::HfAdvisor(ev));
            })
            .await;
        }));
    }

    pub(super) fn start_hf_files(&mut self, repo_id: String) {
        self.models.hf_searching = true;
        self.models.hf_error = None;
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let res = install::fetch_hf_repo_files(&repo_id)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(AppEvent::HfFilesLoaded(res));
        });
    }

    pub(super) fn start_hf_download(&mut self) {
        if self.models.job_running {
            self.toast("A model download is already running.", ToastKind::Warn);
            return;
        }
        let Some(files) = &self.models.hf_files else {
            return;
        };
        let Some(gguf) = files.ggufs.get(self.models.hf_file_sel) else {
            return;
        };
        let repo_id = files.repo_id.clone();
        let gguf_path = gguf.path.clone();
        let mmproj_path = files.best_mmproj.as_ref().map(|m| m.path.clone());
        let fname = gguf_path
            .rsplit('/')
            .next()
            .unwrap_or(&gguf_path)
            .to_string();
        self.models.job_running = true;
        self.models.job_status = format!("Downloading {fname}...");
        self.models.job_progress = None;
        let cfg = self.cfg.clone();
        let tx = self.event_tx.clone();
        self.model_job_handle = Some(tokio::spawn(async move {
            let (ptx, mut prx) = mpsc::unbounded_channel::<ProgressMsg>();
            let tx_fwd = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(msg) = prx.recv().await {
                    let _ = tx_fwd.send(AppEvent::ModelJobProgress(msg));
                }
            });
            let res = install::download_hf_model_progress(
                &cfg,
                &repo_id,
                &gguf_path,
                mmproj_path.as_deref(),
                &ptx,
            )
            .await
            .map_err(|e| e.to_string());
            drop(ptx);
            let _ = fwd.await;
            let _ = tx.send(AppEvent::ModelJobDone(res));
        }));
    }

    pub(super) fn handle_models_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Left | KeyCode::Char('h') => {
                self.models.sub_view = self.models.sub_view.prev();
                return;
            }
            KeyCode::Right | KeyCode::Char('l') => {
                self.models.sub_view = self.models.sub_view.next();
                return;
            }
            KeyCode::Char('X') => {
                if let Some(h) = self.model_job_handle.take() {
                    h.abort();
                    self.models.job_running = false;
                    self.models.job_progress = None;
                    self.models.job_status = "Cancelled.".into();
                    self.toast("Download cancelled.", ToastKind::Warn);
                }
                return;
            }
            _ => {}
        }

        match self.models.sub_view {
            ModelsSubView::Installed => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    if !self.models.installed.is_empty() {
                        self.models.installed_sel =
                            (self.models.installed_sel + 1).min(self.models.installed.len() - 1);
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.models.installed_sel = self.models.installed_sel.saturating_sub(1);
                }
                KeyCode::Char('d') => {
                    if let Some(m) = self.models.installed.get(self.models.installed_sel) {
                        let id = m.id.clone();
                        match config::set_default_model(&self.cfg, &id) {
                            Ok(()) => {
                                self.toast(format!("Default model: {id}"), ToastKind::Ok);
                                self.spawn_models_refresh(false);
                                self.spawn_status_refresh();
                            }
                            Err(e) => self.toast(format!("{e}"), ToastKind::Error),
                        }
                    }
                }
                KeyCode::Char('c') => {
                    if let Some(m) = self.models.installed.get(self.models.installed_sel) {
                        self.open_modal(Modal::CtxEdit {
                            model_id: m.id.clone(),
                            input: TextInput::new(m.ctx_size.to_string()),
                            error: None,
                        });
                    }
                }
                KeyCode::Char('v') => {
                    if let Some(m) = self.models.installed.get(self.models.installed_sel) {
                        if let Some(cat_name) = m.catalog_mmproj {
                            self.start_mmproj_download(cat_name.to_string());
                        } else {
                            self.toast(
                                "No missing catalog vision part for this model.",
                                ToastKind::Info,
                            );
                        }
                    }
                }
                KeyCode::Char('r') => {
                    self.spawn_models_refresh(true);
                    self.toast("Rescanned models & regenerated config.yaml.", ToastKind::Ok);
                }
                _ => {}
            },
            ModelsSubView::Catalog => {
                let indices = self.models.filtered_catalog_indices();
                match key.code {
                    KeyCode::Down | KeyCode::Char('j') => {
                        if !indices.is_empty() {
                            self.models.catalog_sel =
                                (self.models.catalog_sel + 1).min(indices.len() - 1);
                        }
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.models.catalog_sel = self.models.catalog_sel.saturating_sub(1);
                    }
                    KeyCode::Char('/') => {
                        self.models.filtering = true;
                        self.mode = InputMode::Editing;
                    }
                    KeyCode::Char('v') => {
                        self.models.catalog_vision = !self.models.catalog_vision;
                    }
                    KeyCode::Enter | KeyCode::Char('a') => {
                        if let Some(&idx) = indices.get(self.models.catalog_sel) {
                            let entry = &CATALOG[idx];
                            let vis = self.models.catalog_vision && !entry.mmproj.is_empty();
                            self.start_model_download(entry.name.to_string(), vis);
                        }
                    }
                    KeyCode::Char('4') => {
                        self.start_model_download("qwen3.5-4b".into(), false);
                    }
                    KeyCode::Char('c') => {
                        if let Some(&idx) = indices.get(self.models.catalog_sel) {
                            let c = &CATALOG[idx];
                            let txt = format!(
                                "{} — {} GiB, ~{}G RAM — {} (https://huggingface.co/{})",
                                c.name, c.gb, c.ram, c.what, c.repo
                            );
                            self.copy_to_clipboard(&txt);
                        }
                    }
                    _ => {}
                }
            }
            ModelsSubView::HuggingFace => match key.code {
                KeyCode::Char('/') => {
                    self.models.filtering = true;
                    self.mode = InputMode::Editing;
                }
                KeyCode::Char(' ') => {
                    if self.models.hf_files.is_some() {
                        self.models.hf_focus_files = !self.models.hf_focus_files;
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if self.models.hf_focus_files {
                        if let Some(files) = &self.models.hf_files {
                            if !files.ggufs.is_empty() {
                                self.models.hf_file_sel =
                                    (self.models.hf_file_sel + 1).min(files.ggufs.len() - 1);
                            }
                        }
                    } else if !self.models.hf_repos.is_empty() {
                        self.models.hf_repo_sel =
                            (self.models.hf_repo_sel + 1).min(self.models.hf_repos.len() - 1);
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if self.models.hf_focus_files {
                        self.models.hf_file_sel = self.models.hf_file_sel.saturating_sub(1);
                    } else {
                        self.models.hf_repo_sel = self.models.hf_repo_sel.saturating_sub(1);
                    }
                }
                KeyCode::Enter | KeyCode::Char('a') => {
                    if self.models.hf_focus_files {
                        self.start_hf_download();
                    } else if let Some(repo) = self.models.hf_repos.get(self.models.hf_repo_sel) {
                        self.start_hf_files(repo.id.clone());
                    }
                }
                KeyCode::Char('r') => {
                    if self.models.hf_focus_files && self.models.hf_files.is_some() {
                        self.start_hf_ai_recommend_file();
                    } else if !self.models.hf_repos.is_empty() {
                        self.start_hf_ai_recommend_repos();
                    } else if self.models.hf_files.is_some() {
                        self.start_hf_ai_recommend_file();
                    } else {
                        self.toast("Search for a model first (press /).", ToastKind::Info);
                    }
                }
                KeyCode::Char('t') => {
                    self.models.hf_ai_enabled = !self.models.hf_ai_enabled;
                    self.toast(
                        if self.models.hf_ai_enabled {
                            "HF AI search & advisor ON"
                        } else {
                            "HF AI search & advisor OFF"
                        },
                        ToastKind::Info,
                    );
                }
                KeyCode::Char('s') => {
                    self.models.hf_sort = self.models.hf_sort.toggle();
                    self.models.sort_hf_repos();
                    self.models.hf_repo_sel = 0;
                    self.toast(
                        format!("Sorted repositories by: {}", self.models.hf_sort.label()),
                        ToastKind::Info,
                    );
                }
                KeyCode::Char('m') => self.open_model_picker(ModelPickerTarget::HfAdvisorModel),
                KeyCode::Char('x') => self.toggle_hf_compare(),
                KeyCode::Char('c') => self.copy_hf_selection(),
                KeyCode::Char('C') => self.start_hf_ai_compare(),
                KeyCode::Char('J') => {
                    self.models.hf_ai_scroll = self.models.hf_ai_scroll.saturating_add(1);
                }
                KeyCode::Char('K') => {
                    self.models.hf_ai_scroll = self.models.hf_ai_scroll.saturating_sub(1);
                }
                KeyCode::Char('X') | KeyCode::Esc => {
                    if self.models.hf_ai_running {
                        self.cancel_hf_ai();
                        self.toast("AI recommendation cancelled.", ToastKind::Info);
                    }
                }
                _ => {}
            },
            ModelsSubView::Cleanup => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    self.models.cleanup_scroll = self.models.cleanup_scroll.saturating_add(1);
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.models.cleanup_scroll = self.models.cleanup_scroll.saturating_sub(1);
                }
                KeyCode::Char('r') => {
                    self.spawn_cleanup_scan();
                    self.toast("Rescanning models directory...", ToastKind::Info);
                }
                KeyCode::Char('m') => {
                    let cmds = self
                        .models
                        .cleanup
                        .as_ref()
                        .map(|c| c.rename_commands.clone())
                        .unwrap_or_default();
                    self.open_modal(Modal::RenameCommands {
                        commands: cmds,
                        scroll: 0,
                    });
                }
                _ => {}
            },
        }
    }
}
