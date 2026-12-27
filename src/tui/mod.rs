pub mod app;
pub mod event;
pub mod tabs;
pub mod text;
pub mod ui;

use crate::api::ApiClient;
use crate::config::AppConfig;
use crate::install;
use crate::monitor::MonitorCollector;
use crate::tui::app::{App, Tab};
use crate::tui::event::AppEvent;
use crate::watch;
use anyhow::Result;
use crossterm::event::{
    self as ct_event, DisableMouseCapture, EnableMouseCapture, Event as CtEvent,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::io::{self, Stdout};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc as std_mpsc};
use std::thread;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

fn restore_terminal_best_effort() {
    let _ = disable_raw_mode();
    let _ = execute!(
        io::stdout(),
        LeaveAlternateScreen,
        DisableMouseCapture,
        crossterm::cursor::Show
    );
}

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    active: bool,
}

impl TerminalGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(e) = execute!(stdout, EnterAlternateScreen, EnableMouseCapture) {
            let _ = disable_raw_mode();
            return Err(e.into());
        }
        let backend = CrosstermBackend::new(stdout);
        let terminal = match Terminal::new(backend) {
            Ok(t) => t,
            Err(e) => {
                restore_terminal_best_effort();
                return Err(e.into());
            }
        };
        Ok(Self {
            terminal,
            active: true,
        })
    }

    fn suspend(&mut self) -> Result<()> {
        if !self.active {
            return Ok(());
        }
        disable_raw_mode()?;
        execute!(
            self.terminal.backend_mut(),
            LeaveAlternateScreen,
            DisableMouseCapture,
            crossterm::cursor::Show
        )?;
        self.active = false;
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        if self.active {
            return Ok(());
        }
        enable_raw_mode()?;
        execute!(
            self.terminal.backend_mut(),
            EnterAlternateScreen,
            EnableMouseCapture
        )?;
        self.terminal.clear()?;
        self.active = true;
        Ok(())
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.active {
            restore_terminal_best_effort();
            self.active = false;
        }
    }
}

struct InputReader {
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    ack_rx: std_mpsc::Receiver<()>,
    handle: Option<thread::JoinHandle<()>>,
}

impl InputReader {
    fn spawn(tx: mpsc::UnboundedSender<AppEvent>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let (ack_tx, ack_rx) = std_mpsc::channel();

        let stop_c = stop.clone();
        let paused_c = paused.clone();
        let handle = thread::spawn(move || {
            let mut sent_pause_ack = false;
            while !stop_c.load(Ordering::Relaxed) {
                if paused_c.load(Ordering::Relaxed) {
                    if !sent_pause_ack {
                        let _ = ack_tx.send(());
                        sent_pause_ack = true;
                    }
                    thread::sleep(Duration::from_millis(25));
                    continue;
                }
                sent_pause_ack = false;
                if let Ok(true) = ct_event::poll(Duration::from_millis(50)) {
                    if let Ok(ev) = ct_event::read() {
                        match ev {
                            CtEvent::Key(k) => {
                                let _ = tx.send(AppEvent::Key(k));
                            }
                            CtEvent::Mouse(m) => {
                                let _ = tx.send(AppEvent::Mouse(m));
                            }
                            CtEvent::Resize(_, _) => {
                                let _ = tx.send(AppEvent::Resize);
                            }
                            _ => {}
                        }
                    }
                }
            }
        });

        Self {
            stop,
            paused,
            ack_rx,
            handle: Some(handle),
        }
    }

    fn pause(&mut self) {
        self.paused.store(true, Ordering::Relaxed);
        let _ = self.ack_rx.recv_timeout(Duration::from_millis(250));
    }

    fn resume(&mut self) {
        self.paused.store(false, Ordering::Relaxed);
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub async fn run_tui(
    cfg: AppConfig,
    api: ApiClient,
    tab_opt: Option<&str>,
    agent_set: crate::agent::Settings,
) -> Result<()> {
    let initial_tab = match tab_opt {
        Some(name) => Tab::from_str_name(name).ok_or_else(|| {
            anyhow::anyhow!(
                "Unknown tab '{name}'. Options: dashboard, models, chat, logs, analyze, bench, settings, agent"
            )
        })?,
        None => Tab::Dashboard,
    };

    // Install panic hook to always restore terminal state
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal_best_effort();
        prev_hook(info);
    }));

    let mut guard = TerminalGuard::enter()?;
    let image_picker = ratatui_image::picker::Picker::from_query_stdio()
        .unwrap_or_else(|_| ratatui_image::picker::Picker::halfblocks());
    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<AppEvent>();
    let mut input = InputReader::spawn(event_tx.clone());

    let mut app = App::new(cfg.clone(), api.clone(), event_tx.clone(), initial_tab);
    app.chat.set_image_picker(image_picker);
    app.agent.apply_settings(agent_set, &cfg.llm_home);
    if let Some(addr) = app.agent.settings.metrics_addr.clone() {
        let m = Arc::new(crate::agent::metrics::AgentMetrics::new());
        app.agent.metrics = Some(m.clone());
        tokio::spawn(async move {
            let _ = crate::agent::metrics::spawn_metrics_server(&addr, m).await;
        });
    }
    app.trigger_initial_loads();

    // Background monitor collector (2s refresh)
    let (mon_stop_tx, mut mon_stop_rx) = oneshot::channel::<()>();
    let mon_api = api.clone();
    let mon_tx = event_tx.clone();
    let mon_task = tokio::spawn(async move {
        let mut collector = MonitorCollector::new(mon_api);
        loop {
            let snap = collector.collect().await;
            if mon_tx.send(AppEvent::MonitorUpdated(snap)).is_err() {
                break;
            }
            tokio::select! {
                _ = &mut mon_stop_rx => break,
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
        }
    });

    // Background watch stream
    let (watch_stop_tx, watch_stop_rx) = oneshot::channel::<()>();
    let watch_api = api.clone();
    let (wtx, mut wrx) = mpsc::unbounded_channel();
    let watch_fwd_tx = event_tx.clone();
    let watch_fwd = tokio::spawn(async move {
        while let Some(item) = wrx.recv().await {
            if watch_fwd_tx.send(AppEvent::WatchItem(item)).is_err() {
                break;
            }
        }
    });
    let watch_task = tokio::spawn(async move {
        watch::stream_watch_events(watch_api, wtx, watch_stop_rx).await;
    });

    let mut tick_iv = tokio::time::interval(Duration::from_millis(120));
    let mut refresh_iv = tokio::time::interval(Duration::from_secs(2));

    let res: Result<()> = loop {
        if let Err(e) = guard.terminal.draw(|f| ui::draw(f, &mut app)) {
            break Err(e.into());
        }

        tokio::select! {
            Some(ev) = event_rx.recv() => {
                app.handle_event(ev);
                // Drain any queued events quickly before redrawing
                while let Ok(more) = event_rx.try_recv() {
                    app.handle_event(more);
                }
            }
            _ = tick_iv.tick() => {
                app.handle_event(AppEvent::Tick);
            }
            _ = refresh_iv.tick() => {
                app.handle_event(AppEvent::RefreshTick);
            }
        }

        if let Some(pending) = app.suspend_request.take() {
            input.pause();
            let _ = guard.suspend();
            let cfg_clone = app.cfg.clone();
            let _ = tokio::task::spawn_blocking(move || install::gpu_on(&cfg_clone)).await;
            if let Err(e) = guard.resume() {
                break Err(e);
            }
            input.resume();
            app.execute_gpu_action(pending);
        }

        if app.should_quit {
            break Ok(());
        }
    };

    let _ = mon_stop_tx.send(());
    let _ = watch_stop_tx.send(());
    mon_task.abort();
    watch_task.abort();
    watch_fwd.abort();
    app.shutdown_tasks().await;
    input.stop();
    drop(guard);
    res
}
