use super::*;

impl App {
    pub fn spawn_status_refresh(&self) {
        let cfg = self.cfg.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let snap = tokio::task::spawn_blocking(move || install::gather_status(&cfg))
                .await
                .ok();
            if let Some(s) = snap {
                let _ = tx.send(AppEvent::StatusUpdated(s));
            }
        });
    }

    pub fn spawn_models_refresh(&self, rescan: bool) {
        let cfg = self.cfg.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                let rows =
                    config::list_installed_models_detailed(&cfg, rescan).map_err(|e| e.to_string());
                let ram = install::avail_ram_gb();
                (rows, ram)
            })
            .await;
            if let Ok((rows, avail_ram_gb)) = res {
                let _ = tx.send(AppEvent::InstalledModelsLoaded { rows, avail_ram_gb });
            }
        });
    }

    pub fn spawn_cleanup_scan(&self) {
        let root = self.cfg.models_dir.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            if let Ok(report) =
                tokio::task::spawn_blocking(move || orphans::analyze_cleanup(&root)).await
            {
                let _ = tx.send(AppEvent::CleanupLoaded(report));
            }
        });
    }

    pub fn spawn_errors_refresh(&self) {
        let api = self.api.clone();
        let last = self.logs.errors_last;
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let res = watch::fetch_errors(&api, last).await;
            let _ = tx.send(AppEvent::ErrorsLoaded(res));
        });
    }

    pub fn spawn_conversations_refresh(&self) {
        let api = self.api.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let res = show::fetch_recent_conversations(&api, 100).await;
            let _ = tx.send(AppEvent::ConversationsLoaded(res));
        });
    }

    pub fn spawn_conversation_detail(&self, row: serde_json::Value) {
        let api = self.api.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let detail = show::fetch_conversation_detail(&api, &row).await;
            let _ = tx.send(AppEvent::ConversationDetailLoaded(detail));
        });
    }

    pub fn spawn_diag(&mut self) {
        self.open_modal(Modal::DiagView {
            loading: true,
            releases: Vec::new(),
            error: None,
            scroll: 0,
        });
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let res = install::fetch_diag().await.map_err(|e| e.to_string());
            let _ = tx.send(AppEvent::DiagLoaded(res));
        });
    }

    pub fn request_gpu_action(&mut self, action: PendingGpuAction) {
        let needs_sudo = matches!(action, PendingGpuAction::StartServer { .. })
            && !install::is_nvidia_uvm_loaded();
        if needs_sudo {
            self.open_modal(Modal::Confirm {
                title: "Load NVIDIA Driver Module".into(),
                message: "nvidia_uvm is not loaded. Suspend the TUI briefly to run 'sudo modprobe nvidia_uvm' interactively?".into(),
                action: ConfirmAction::SuspendForGpuOn(action),
                alt_label: Some("Start without sudo".into()),
                alt_action: Some(action),
            });
            return;
        }
        self.execute_gpu_action(action);
    }

    pub fn execute_gpu_action(&mut self, action: PendingGpuAction) {
        match action {
            PendingGpuAction::StartServer { update } => {
                self.start_managed_server(update);
            }
            PendingGpuAction::Install { update } => {
                self.start_install_task(update);
            }
        }
    }

    pub(super) fn start_install_task(&mut self, update: bool) {
        if self.dashboard.install_running {
            self.toast("Install/update is already running.", ToastKind::Warn);
            return;
        }
        self.dashboard.install_running = true;
        self.dashboard.show_logs = true;
        self.dashboard.install_progress = None;
        self.dashboard.push_log(if update {
            "Starting update...".into()
        } else {
            "Starting install...".into()
        });
        let cfg = self.cfg.clone();
        let tx = self.event_tx.clone();
        self.install_handle = Some(tokio::spawn(async move {
            let (ptx, mut prx) = mpsc::unbounded_channel::<ProgressMsg>();
            let tx_fwd = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(msg) = prx.recv().await {
                    let _ = tx_fwd.send(AppEvent::InstallProgress(msg));
                }
            });
            let res = install::run_install_progress(&cfg, update, &ptx)
                .await
                .map_err(|e| e.to_string());
            drop(ptx);
            let _ = fwd.await;
            let _ = tx.send(AppEvent::InstallDone(res));
        }));
    }

    pub(super) fn start_managed_server(&mut self, update: bool) {
        if self.has_owned_server() {
            self.toast(
                "TUI-managed llama-swap is already running.",
                ToastKind::Warn,
            );
            return;
        }
        if install::port_open(self.cfg.port) {
            self.toast(
                format!(
                    "Port {} is already in use by an external server.",
                    self.cfg.port
                ),
                ToastKind::Warn,
            );
            return;
        }
        let swap_bin = self.cfg.bin_dir.join("llama-swap");
        if !swap_bin.exists() && !update {
            self.toast(
                "Not installed yet. Press 'I' to install first.",
                ToastKind::Warn,
            );
            return;
        }
        self.dashboard.show_logs = true;
        if update {
            self.dashboard.install_running = true;
            self.dashboard
                .push_log("Checking for updates before starting server...".into());
            let cfg = self.cfg.clone();
            let tx = self.event_tx.clone();
            self.install_handle = Some(tokio::spawn(async move {
                let (ptx, mut prx) = mpsc::unbounded_channel::<ProgressMsg>();
                let tx_fwd = tx.clone();
                let fwd = tokio::spawn(async move {
                    while let Some(msg) = prx.recv().await {
                        let _ = tx_fwd.send(AppEvent::InstallProgress(msg));
                    }
                });
                let _ = install::install_llamacpp_progress(&cfg, true, &ptx).await;
                let _ = install::install_swap_progress(&cfg, true, &ptx).await;
                drop(ptx);
                let _ = fwd.await;
                let _ = tx.send(AppEvent::InstallDone(Ok("__start_after_update__".into())));
            }));
            return;
        }
        self.spawn_llama_swap_child();
    }

    pub(super) fn spawn_llama_swap_child(&mut self) {
        if let Err(e) = config::write_config(&self.cfg) {
            self.toast(
                format!("Failed to write config.yaml: {e}"),
                ToastKind::Error,
            );
            return;
        }
        let swap_bin = self.cfg.bin_dir.join("llama-swap");
        let active = self.cfg.active_config_path();
        let mut cmd = tokio::process::Command::new(&swap_bin);
        cmd.args([
            "--config",
            &active.to_string_lossy(),
            "--listen",
            &self.cfg.listen_addr,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

        match cmd.spawn() {
            Ok(mut child) => {
                if let Some(stdout) = child.stdout.take() {
                    let tx = self.event_tx.clone();
                    tokio::spawn(async move {
                        let mut lines = BufReader::new(stdout).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            let _ = tx.send(AppEvent::ServerOutput(line));
                        }
                    });
                }
                if let Some(stderr) = child.stderr.take() {
                    let tx = self.event_tx.clone();
                    tokio::spawn(async move {
                        let mut lines = BufReader::new(stderr).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            let _ = tx.send(AppEvent::ServerOutput(line));
                        }
                    });
                }
                self.dashboard
                    .push_log(format!("Started llama-swap on {}", self.cfg.listen_addr));
                self.dashboard.server_owned = true;
                self.server_child = Some(child);
                self.toast("Started llama-swap.", ToastKind::Ok);
                self.spawn_status_refresh();
            }
            Err(e) => {
                self.toast(format!("Failed to start llama-swap: {e}"), ToastKind::Error);
            }
        }
    }

    pub async fn stop_managed_server(&mut self) {
        let Some(mut child) = self.server_child.take() else {
            return;
        };
        #[cfg(unix)]
        if let Some(pid) = child.id() {
            unsafe {
                libc::kill(pid as i32, libc::SIGTERM);
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        let _ = child.kill().await;
        self.dashboard.server_owned = false;
        self.dashboard.push_log("Stopped llama-swap.".into());
        self.toast("Stopped llama-swap.", ToastKind::Info);
        self.spawn_status_refresh();
    }

    pub async fn shutdown_tasks(&mut self) {
        if let Some(tx) = self.eval_cancel_tx.take() {
            let _ = tx.send(());
        }
        if let Some(h) = self.eval_handle.take() {
            let _ = tokio::time::timeout(Duration::from_secs(5), h).await;
        }
        for h in [
            self.install_handle.take(),
            self.model_job_handle.take(),
            self.chat_handle.take(),
            self.analyze_handle.take(),
            self.ocr_handle.take(),
            self.bench_handle.take(),
            self.agent_handle.take(),
        ]
        .into_iter()
        .flatten()
        {
            h.abort();
        }
        self.stop_managed_server().await;
    }

    pub(super) fn handle_settings_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('v') => self.settings.reveal_key = !self.settings.reveal_key,
            KeyCode::Char('b') => {
                self.open_modal(Modal::BrowserEdit {
                    input: TextInput::new(self.cfg.browser_cmd()),
                    error: None,
                });
            }
            KeyCode::Char('o') => match config::apply_key_action(&self.cfg, "on") {
                Ok(r) => {
                    self.settings.last_message = Some(r.message.clone());
                    self.toast("API key turned on. Restart server to apply.", ToastKind::Ok);
                    self.spawn_status_refresh();
                }
                Err(e) => self.toast(format!("{e}"), ToastKind::Error),
            },
            KeyCode::Char('f') => {
                self.open_modal(Modal::Confirm {
                    title: "Turn Off API Key".into(),
                    message: "Anyone on your network will be able to access the server without a key. Turn off API key?".into(),
                    action: ConfirmAction::KeyOff,
                    alt_label: None,
                    alt_action: None,
                });
            }
            KeyCode::Char('n') => {
                self.open_modal(Modal::Confirm {
                    title: "Rotate API Key".into(),
                    message: "Generating a new key invalidates the old key after restarting llama-swap. Continue?".into(),
                    action: ConfirmAction::KeyNew,
                    alt_label: None,
                    alt_action: None,
                });
            }
            KeyCode::Char('r') => match config::write_config(&self.cfg) {
                Ok(_) => {
                    self.settings.last_message = Some(
                        "Regenerated config.yaml and models.txt. Restart llama-swap to apply."
                            .into(),
                    );
                    self.toast("Regenerated config.yaml.", ToastKind::Ok);
                    self.spawn_models_refresh(false);
                    self.spawn_status_refresh();
                }
                Err(e) => self.toast(format!("{e}"), ToastKind::Error),
            },
            KeyCode::Char('H') => self.start_hf_oauth(),
            KeyCode::Char('D') => match hf::logout(&self.cfg) {
                Ok(true) => {
                    self.settings.last_message = Some("Disconnected Hugging Face token.".into());
                    self.toast("Disconnected from Hugging Face.", ToastKind::Ok);
                }
                Ok(false) => self.toast("No stored Hugging Face token.", ToastKind::Info),
                Err(e) => self.toast(format!("{e}"), ToastKind::Error),
            },
            _ => {}
        }
    }

    pub(super) fn start_hf_oauth(&mut self) {
        if self.settings.hf_connecting {
            return;
        }
        self.settings.hf_connecting = true;
        self.settings.hf_code = None;
        let cfg = self.cfg.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let base = hf::hf_base();
            if let Some(client_id) = hf::hf_client_id().filter(|_| hf::is_headless_or_ssh()) {
                let dc = match hf::start_device_flow(&base, &client_id).await {
                    Ok(d) => d,
                    Err(e) => {
                        let _ = tx.send(AppEvent::HfAuthDone(Err(e)));
                        return;
                    }
                };
                let _ = tx.send(AppEvent::HfDeviceCode {
                    code: dc.user_code.clone(),
                    uri: dc.verification_uri.clone(),
                });
                let res = hf::poll_device_token(&cfg, &base, &client_id, &dc)
                    .await
                    .map(|s| {
                        let who = s.username.unwrap_or_else(|| "Hugging Face".into());
                        format!("Connected to Hugging Face as @{who}")
                    });
                let _ = tx.send(AppEvent::HfAuthDone(res));
                return;
            }

            let (listener, client, auth_url, state, verifier) =
                match hf::prepare_pkce_login(&cfg, &base).await {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = tx.send(AppEvent::HfAuthDone(Err(e)));
                        return;
                    }
                };
            let _ = tx.send(AppEvent::HfDeviceCode {
                code: "Browser PKCE".into(),
                uri: auth_url.clone(),
            });
            let _ = cfg.open_in_browser(&auth_url);
            let res = hf::finish_pkce_login(&cfg, listener, &client, &state, &verifier)
                .await
                .map(|s| {
                    let who = s.username.unwrap_or_else(|| "Hugging Face".into());
                    format!("Connected to Hugging Face as @{who}")
                });
            let _ = tx.send(AppEvent::HfAuthDone(res));
        });
    }
}
