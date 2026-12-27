use super::*;

    fn test_app() -> App {
        let cfg = crate::config::test_config();
        let api = ApiClient::new(&cfg, None);
        let (tx, _rx) = mpsc::unbounded_channel();
        App::new(cfg, api, tx, Tab::Dashboard)
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn test_tab_navigation_and_parsing() {
        assert_eq!(Tab::from_str_name("models"), Some(Tab::Models));
        assert_eq!(Tab::from_str_name("OCR"), Some(Tab::AnalyzeOcr));
        assert_eq!(Tab::from_str_name("eval"), Some(Tab::BenchEval));
        assert_eq!(Tab::from_str_name("nope"), None);
        assert_eq!(Tab::Dashboard.next(), Tab::Models);
        assert_eq!(Tab::Dashboard.prev(), Tab::Agent);

        let mut app = test_app();
        app.handle_key(key(KeyCode::Char('3')));
        assert_eq!(app.tab, Tab::Chat);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.tab, Tab::Logs);
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(app.tab, Tab::Chat);
    }

    #[test]
    fn test_editing_mode_gates_global_keys() {
        let mut app = test_app();
        app.tab = Tab::Chat;
        app.handle_key(key(KeyCode::Char('i')));
        assert_eq!(app.mode, InputMode::Editing);

        for c in ['q', '1', 'j', 'k', '?'] {
            app.handle_key(key(KeyCode::Char(c)));
        }
        assert!(!app.should_quit);
        assert_eq!(app.tab, Tab::Chat);
        assert!(app.modal.is_none());
        assert_eq!(app.chat.input.value(), "q1jk?");

        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.mode, InputMode::Normal);
    }

    #[test]
    fn test_modal_gates_quit() {
        let mut app = test_app();
        app.handle_key(key(KeyCode::Char('?')));
        assert_eq!(app.mode, InputMode::Modal);
        assert!(matches!(app.modal, Some(Modal::Help)));
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.mode, InputMode::Normal);
        assert!(app.modal.is_none());
    }

    #[test]
    fn test_quit_confirms_when_job_running() {
        let mut app = test_app();
        app.models.job_running = true;
        app.handle_key(key(KeyCode::Char('q')));
        assert!(!app.should_quit);
        match app.modal {
            Some(Modal::Confirm { ref message, .. }) => {
                assert!(message.contains("Model download"), "message was: {message}");
            }
            _ => panic!("expected Confirm modal"),
        }
        app.handle_key(key(KeyCode::Char('y')));
        assert!(app.should_quit);
    }

    #[tokio::test]
    async fn test_retry_last_chat_trims_error_and_prepares_stream() {
        let mut app = test_app();
        app.tab = Tab::Chat;
        app.chat.push_user_message("hello world".into());
        app.chat.api_messages.pop(); // simulate ChatDone(Err) popping user msg
        app.chat.history.push(ChatMessage {
            role: ChatRole::Error,
            content: "connection refused".into(),
        });

        app.handle_key(key(KeyCode::Char('r')));
        assert!(app.chat.streaming);
        assert_eq!(app.chat.history.len(), 1);
        assert!(matches!(app.chat.history[0].role, ChatRole::User));
        assert_eq!(app.chat.api_messages.len(), 1);
        assert_eq!(app.chat.api_messages[0]["content"], "hello world");
        if let Some(h) = app.chat_handle.take() {
            h.abort();
        }
    }

    /// Take the app's own events until its agent step has ended.
    async fn settle(app: &mut App, rx: &mut mpsc::UnboundedReceiver<AppEvent>) {
        while app.agent.running {
            let ev = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.expect("in time").unwrap();
            app.handle_event(ev);
        }
    }

    fn screen(app: &App, w: u16, h: u16) -> String {
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        t.draw(|f| crate::tui::ui::draw(f, app)).unwrap();
        let b = t.backend().buffer().clone();
        (0..h).map(|y| (0..w).map(|x| b[(x, y)].symbol()).collect::<String>() + "\n").collect()
    }

    #[tokio::test]
    async fn test_agent_pays_only_on_y() {
        use crate::agent::tests::{preimage, site};
        let (url, seen) = site().await;
        let mut app = test_app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        app.event_tx = tx;
        app.agent.site.set_value(url);
        app.agent.network = Network::Testnet3;
        app.agent.wallet = Some(format!("echo {}", preimage()));

        app.handle_key(key(KeyCode::Char('8')));
        assert_eq!(app.tab, Tab::Agent);
        assert!(seen.lock().unwrap().is_empty(), "no network before it is asked for");
        app.handle_key(key(KeyCode::Char('r')));
        settle(&mut app, &mut rx).await;
        app.handle_key(key(KeyCode::Enter));
        settle(&mut app, &mut rx).await;
        assert!(app.agent.order().is_some());
        for (w, h) in [(80, 24), (120, 40)] {
            assert!(screen(&app, w, h).contains("100 sats"));
        }

        app.handle_key(key(KeyCode::Char('p')));
        assert!(matches!(app.modal, Some(Modal::Pay(_))));
        let s = screen(&app, 80, 24);
        assert!(s.contains("[y]") && s.contains("Time left") && s.contains("test money"), "{s}");
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Pay(_))), "Enter is not a yes to money");
        app.handle_key(key(KeyCode::Esc));
        assert!(!app.agent.running && app.modal.is_none());

        // The QR code needs room, and any key leaves it.
        app.handle_key(key(KeyCode::Char('Q')));
        assert!(screen(&app, 80, 24).contains("too small"));
        assert!(screen(&app, 120, 50).contains("▀"));
        app.handle_key(key(KeyCode::Char('q')));
        assert!(!app.agent.show_qr && !app.should_quit);

        app.handle_key(key(KeyCode::Char('p')));
        app.handle_key(key(KeyCode::Char('y')));
        app.handle_key(key(KeyCode::Esc));
        assert!(app.agent.running, "a payment on its way is not stopped");
        settle(&mut app, &mut rx).await;
        assert!(app.agent.paid.is_none());
        assert!(screen(&app, 80, 24).contains("Paid. The site took the payment"));
    }

    #[tokio::test]
    async fn test_agent_takes_a_typed_preimage_and_keeps_it_for_its_site() {
        use crate::agent::tests::{preimage, site};
        let (url, _) = site().await;
        let mut app = test_app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        app.event_tx = tx;
        app.agent.site.set_value(url.clone());
        app.agent.network = Network::Testnet3;
        app.agent.wallet = None;
        app.tab = Tab::Agent;
        app.handle_key(key(KeyCode::Char('r')));
        settle(&mut app, &mut rx).await;
        app.handle_key(key(KeyCode::Enter));
        settle(&mut app, &mut rx).await;
        app.handle_key(key(KeyCode::Char('i')));
        "nonsense".chars().for_each(|c| app.handle_key(key(KeyCode::Char(c))));
        app.handle_key(key(KeyCode::Enter));
        assert!(!app.agent.running && app.agent.paid.is_none());

        // Another site never sees the proof.
        let order = app.agent.order().unwrap().clone();
        let proof = order.proof(&preimage()).unwrap();
        let (other, seen) = site().await;
        app.agent.site.set_value(other);
        app.handle_key(key(KeyCode::Char('r')));
        settle(&mut app, &mut rx).await;
        app.send_agent_proof(order, proof);
        assert!(!app.agent.running && app.agent.paid.is_some());
        assert_eq!(seen.lock().unwrap().len(), 2);
        // Back at the first, p sends it.
        app.agent.site.set_value(url);
        app.handle_key(key(KeyCode::Char('r')));
        settle(&mut app, &mut rx).await;
        app.handle_key(key(KeyCode::Char('p')));
        settle(&mut app, &mut rx).await;
        assert!(app.agent.paid.is_none());
    }

    #[test]
    fn test_the_key_is_published_only_on_y() {
        let mut app = test_app();
        app.cfg.llm_home = std::env::temp_dir().join(format!("llm-publish-{}", std::process::id()));
        app.tab = Tab::Agent;
        app.handle_key(key(KeyCode::Char('P')));
        assert!(app.modal.is_none(), "no key yet");
        app.handle_key(key(KeyCode::Char('g')));
        assert!(matches!(app.modal, Some(Modal::Publish(_))));
        let s = screen(&app, 80, 24);
        assert!(s.contains("[y]") && s.contains("Ed25519") && s.contains("Seen by"), "{s}");
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Publish(_))));
        app.handle_key(key(KeyCode::Esc));
        assert!(app.modal.is_none() && !app.agent.running);
        std::fs::remove_dir_all(&app.cfg.llm_home).unwrap();
    }
