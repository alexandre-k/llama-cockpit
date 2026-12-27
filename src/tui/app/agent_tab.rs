use super::*;

impl App {
    pub(super) fn spawn_agent<F>(
        &mut self,
        status: &str,
        work: impl FnOnce(mpsc::UnboundedSender<AgentEvent>) -> F,
    ) where
        F: std::future::Future<Output = AgentEvent> + Send + 'static,
    {
        self.agent.running = true;
        self.agent.status = status.into();
        self.agent.error = None;
        self.agent.scroll = 0;
        let (atx, mut arx) = mpsc::unbounded_channel::<AgentEvent>();
        let work = work(atx);
        let tx = self.event_tx.clone();
        self.agent_handle = Some(tokio::spawn(async move {
            tokio::pin!(work);
            let last = loop {
                tokio::select! {
                    biased;
                    Some(ev) = arx.recv() => { let _ = tx.send(AppEvent::Agent(ev)); }
                    last = &mut work => break last,
                }
            };
            while let Ok(ev) = arx.try_recv() {
                let _ = tx.send(AppEvent::Agent(ev));
            }
            let _ = tx.send(AppEvent::Agent(last));
        }));
    }

    pub(super) fn start_agent_connect(&mut self) {
        let site = self.agent.site.value().trim().to_string();
        if mercari::is_local_mercari_site(&site) {
            self.agent.client = None;
            self.agent.tools.clear();
            self.agent.reply = None;
            self.spawn_agent("connecting to local mercari-mcp...", |_| async move {
                AgentEvent::LocalTools(
                    mercari::list_mercari_tools()
                        .await
                        .map_err(|e| e.to_string()),
                )
            });
            return;
        }
        let signer = match Signer::load(&self.cfg, self.agent.signing) {
            Ok(s) => s,
            Err(e) => return self.toast(format!("{e}"), ToastKind::Error),
        };
        self.agent.client = None;
        self.agent.tools.clear();
        self.agent.reply = None;
        self.spawn_agent("asking the site for its tools...", |_| async move {
            AgentEvent::Tools(
                Client::connect(&site, signer)
                    .await
                    .map(|(c, t)| (Box::new(c), t)),
            )
        });
    }

    pub(super) fn start_agent_call(&mut self) {
        if mercari::is_local_mercari_site(self.agent.site.value()) {
            let Some(tool) = self.agent.tool().cloned() else {
                self.toast("Press r to load mercari-mcp tools first.", ToastKind::Warn);
                return;
            };
            let args = self.agent.args.value().to_string();
            self.agent.reply = None;
            self.spawn_agent("calling mercari-mcp...", |_| async move {
                AgentEvent::Reply(
                    mercari::call_mercari_tool_for_agent(&tool.name, &args)
                        .await
                        .map_err(|e| e.to_string()),
                )
            });
            return;
        }
        let (Some(client), Some(tool)) = (self.agent.client.clone(), self.agent.tool().cloned())
        else {
            self.toast("Press r to load the site's tools first.", ToastKind::Warn);
            return;
        };
        let call = match Call::new(&tool.name, self.agent.args.value()) {
            Ok(c) => c,
            Err(e) => return self.toast(e, ToastKind::Error),
        };
        let mut set = self.agent.settings.clone();
        set.site = client.url().to_string();
        set.network = self.agent.network;
        let mut tracker = self.agent.tracker.clone();
        let metrics = self.agent.metrics.clone();
        self.agent.reply = None;
        self.spawn_agent("calling...", |tx| async move {
            match agent::call_autonomous(&client, &call, &set, &mut tracker, metrics.as_deref())
                .await
            {
                Ok((reply, Some(dec))) => {
                    let _ = tx.send(AgentEvent::Decision(dec));
                    AgentEvent::Reply(Ok(reply))
                }
                Ok((reply, None)) => AgentEvent::Reply(Ok(reply)),
                Err(e) => AgentEvent::Reply(Err(e)),
            }
        });
    }

    pub(super) fn start_agent_discover(&mut self) {
        let site = self.agent.site.value().trim().to_string();
        let signer = match Signer::load(&self.cfg, self.agent.signing) {
            Ok(s) => s,
            Err(e) => return self.toast(format!("{e}"), ToastKind::Error),
        };
        let existing_client = self.agent.client.clone().filter(|c| c.url() == site);
        let existing_tools = self.agent.tools.clone();
        let mut set = self.agent.settings.clone();
        set.site = site.clone();
        set.network = self.agent.network;
        let mut tracker = self.agent.tracker.clone();
        let metrics = self.agent.metrics.clone();
        let llm_home = self.cfg.llm_home.clone();
        let crawl_site = self.agent.discover_site.value().trim().to_string();
        if crawl_site.is_empty() {
            return self.toast(
                "Discover site is empty (press D to set it).",
                ToastKind::Warn,
            );
        }
        let max_per_run = self.agent.discover_max.max(1);
        self.agent.reply = None;
        self.spawn_agent(
            &format!("discovering from {crawl_site}..."),
            |tx| async move {
                let client = match existing_client {
                    Some(c) if !existing_tools.is_empty() => c,
                    _ => match Client::connect(&site, signer).await {
                        Ok((c, t)) => {
                            let _ = tx.send(AgentEvent::Tools(Ok((Box::new(c.clone()), t))));
                            c
                        }
                        Err(e) => return AgentEvent::Reply(Err(e)),
                    },
                };
                AgentEvent::Reply(
                    agent::discover::discover_and_discuss(
                        &client,
                        &set,
                        &mut tracker,
                        metrics.as_deref(),
                        &llm_home,
                        &crawl_site,
                        max_per_run,
                        Some(&tx),
                    )
                    .await,
                )
            },
        );
    }

    pub(super) fn start_news_fetch(&mut self) {
        let site = self.agent.site.value().trim().to_string();
        let signer = match Signer::load(&self.cfg, self.agent.signing) {
            Ok(s) => s,
            Err(e) => return self.toast(format!("{e}"), ToastKind::Error),
        };
        let existing_client = self.agent.client.clone().filter(|c| c.url() == site);
        let existing_tools = self.agent.tools.clone();
        let mut set = self.agent.settings.clone();
        set.site = site.clone();
        set.network = self.agent.network;
        set.guardrails.auto_tip = true;
        let mut tracker = self.agent.tracker.clone();
        let metrics = self.agent.metrics.clone();
        self.agent.news_article = None;
        self.agent.news_scroll = 0;
        self.spawn_agent("loading news (auto-tip)...", |tx| async move {
            let (client, tools) = match existing_client {
                Some(c) if !existing_tools.is_empty() => (c, existing_tools),
                _ => match Client::connect(&site, signer).await {
                    Ok((c, t)) => {
                        let _ = tx.send(AgentEvent::Tools(Ok((Box::new(c.clone()), t.clone()))));
                        (c, t)
                    }
                    Err(e) => return AgentEvent::Reply(Err(e)),
                },
            };
            let tool_name = tools
                .iter()
                .find(|t| t.name == "front_page" || t.name == "latest")
                .map(|t| t.name.clone())
                .unwrap_or_else(|| "front_page".into());
            let Ok(call) = Call::new(&tool_name, "{}") else {
                return AgentEvent::Reply(Err("Invalid news tool call".into()));
            };
            match agent::call_autonomous(&client, &call, &set, &mut tracker, metrics.as_deref())
                .await
            {
                Ok((reply, Some(dec))) => {
                    let _ = tx.send(AgentEvent::Decision(dec));
                    AgentEvent::Reply(Ok(reply))
                }
                Ok((reply, None)) => AgentEvent::Reply(Ok(reply)),
                Err(e) => AgentEvent::Reply(Err(e)),
            }
        });
    }

    pub(super) fn start_news_read(&mut self) {
        let Some(item) = self.agent.news_items.get(self.agent.news_selected).cloned() else {
            return;
        };
        self.agent.news_scroll = 0;
        let story_tool = self
            .agent
            .tools
            .iter()
            .find(|t| {
                matches!(
                    t.name.as_str(),
                    "get_story" | "story" | "read_story" | "item" | "article"
                )
            })
            .map(|t| t.name.clone());
        let (Some(client), Some(tool_name), Some(id)) =
            (self.agent.client.clone(), story_tool, item.id)
        else {
            self.agent.news_article = item.body.or(Some(item.title));
            return;
        };
        let args = serde_json::json!({ "id": id }).to_string();
        let Ok(call) = Call::new(&tool_name, &args) else {
            return;
        };
        let mut set = self.agent.settings.clone();
        set.site = client.url().to_string();
        set.network = self.agent.network;
        set.guardrails.auto_tip = true;
        let mut tracker = self.agent.tracker.clone();
        let metrics = self.agent.metrics.clone();
        self.spawn_agent("reading story (auto-tip)...", |tx| async move {
            match agent::call_autonomous(&client, &call, &set, &mut tracker, metrics.as_deref())
                .await
            {
                Ok((reply, Some(dec))) => {
                    let _ = tx.send(AgentEvent::Decision(dec));
                    AgentEvent::Reply(Ok(reply))
                }
                Ok((reply, None)) => AgentEvent::Reply(Ok(reply)),
                Err(e) => AgentEvent::Reply(Err(e)),
            }
        });
    }

    /// The connection to the site that an order is for: no other site sees its proof.
    pub(super) fn agent_client_for(&mut self, order: &Order) -> Option<Client> {
        let client = self.agent.client.clone().filter(|c| c.url() == order.site);
        if client.is_none() {
            self.toast(
                format!(
                    "That payment is for {}. Go back to that site and press r first.",
                    order.site
                ),
                ToastKind::Warn,
            );
        }
        client
    }

    pub(super) fn start_agent_payment(&mut self, order: Order) {
        let (Some(client), Some(wallet)) =
            (self.agent_client_for(&order), self.agent.wallet.clone())
        else {
            return;
        };
        self.agent.paying = true;
        self.spawn_agent("your wallet is paying...", |tx| async move {
            AgentEvent::Reply(agent::pay_and_call(&client, order, &wallet, &tx).await)
        });
    }

    /// Make the paid call with its proof, the first time or again.
    pub(super) fn send_agent_proof(&mut self, order: Order, proof: Proof) {
        self.agent.paid = Some((order.clone(), proof.clone()));
        let Some(client) = self.agent_client_for(&order) else {
            return;
        };
        self.spawn_agent("calling again with the proof...", |_| async move {
            AgentEvent::Reply(
                client
                    .call(&order.call, Some(&proof), order.quote.network)
                    .await,
            )
        });
    }

    /// Sign the next calls, or not. Without a key or its address, ask for that first.
    pub(super) fn set_agent_signing(&mut self, how: Signing) {
        if how != Signing::Off && !identity::exists(&self.cfg) {
            return self.toast(
                "There is no agent key yet: press g to make one.",
                ToastKind::Warn,
            );
        }
        if how != Signing::Off && identity::address(&self.cfg).is_none() {
            return self.ask_to_publish();
        }
        match Signer::load(&self.cfg, how) {
            Ok(signer) => {
                if let Some(c) = &mut self.agent.client {
                    c.sign(signer);
                }
                self.agent.signing = how;
                self.toast(
                    format!("The next calls are {}.", how.words()),
                    ToastKind::Info,
                );
            }
            Err(e) => self.toast(format!("{e}"), ToastKind::Error),
        }
    }

    /// Show what would be published and where, and wait for a yes.
    pub(super) fn ask_to_publish(&mut self) {
        match GitHub::new().and_then(|g| g.plan(&self.cfg)) {
            Ok(plan) => self.open_modal(Modal::Publish(plan)),
            Err(e) => self.toast(format!("{e}"), ToastKind::Error),
        }
    }

    pub(super) fn start_publish(&mut self) {
        let cfg = self.cfg.clone();
        self.agent.reply = None;
        self.spawn_agent("asking GitHub...", |tx| async move {
            AgentEvent::Published(match GitHub::new() {
                Ok(g) => g.publish(&cfg, &tx).await,
                Err(e) => Err(e.to_string()),
            })
        });
    }

    pub(super) fn make_agent_key(&mut self) {
        if identity::exists(&self.cfg) {
            return self.toast(
                "There is a key already. To replace it: llm agent identity new",
                ToastKind::Info,
            );
        }
        self.agent.error = None;
        match identity::create(&self.cfg) {
            Ok(_) => {
                self.toast("Made an agent key.", ToastKind::Ok);
                self.agent.reply = Some(Reply::note(format!(
                    "Press P to publish the public key to a GitHub gist, or do it yourself and press a.\n\n{}",
                    identity::next_steps(&self.cfg)
                )));
                self.ask_to_publish();
            }
            Err(e) => self.toast(format!("{e}"), ToastKind::Error),
        }
    }

    pub(super) fn use_typed_preimage(&mut self) {
        let typed = self.agent.preimage.value().to_string();
        self.agent.preimage.clear();
        let Some(order) = self.agent.order().cloned() else {
            return;
        };
        match order.proof(&typed) {
            Some(proof) => self.send_agent_proof(order, proof),
            None => self.toast(
                "That is not the preimage of this invoice.",
                ToastKind::Error,
            ),
        }
    }

    pub(super) fn handle_agent_event(&mut self, ev: AgentEvent) {
        match ev {
            AgentEvent::Status(s) => {
                self.agent.status = s;
                return;
            }
            AgentEvent::Paid(order, proof) => {
                self.agent.paying = false;
                self.agent.paid = Some((*order, proof));
                return;
            }
            AgentEvent::Decision(dec) => {
                self.agent.tracker.reload_day();
                self.agent.tracker.set_session_spent(dec.session_spent_sats);
                if let Some(bal) = dec.balance_after_sats {
                    self.agent.balance_sats = Some(bal);
                }
                self.agent.payment_log = self.agent.tracker.recent_audit(100);
                if dec.decision == "paid" {
                    self.toast(
                        format!(
                            "Paid {} ({}): {} sats",
                            dec.kind, dec.protocol, dec.amount_sats
                        ),
                        ToastKind::Ok,
                    );
                } else {
                    self.toast(dec.summary_line(), ToastKind::Warn);
                }
                self.agent.last_decision = Some(dec);
                return;
            }
            AgentEvent::Tools(Ok((client, tools))) => {
                if self.agent.view == AgentView::Tools {
                    self.toast(format!("{} tools.", tools.len()), ToastKind::Ok);
                }
                self.agent.client = Some(*client);
                self.agent.tools = tools;
                self.agent.select(0);
                if matches!(self.agent.view, AgentView::News | AgentView::Payments) {
                    return;
                }
            }
            AgentEvent::LocalTools(Ok(tools)) => {
                self.toast(format!("{} mercari-mcp tools.", tools.len()), ToastKind::Ok);
                self.agent.client = None;
                self.agent.tools = tools;
                self.agent.select(0);
            }
            AgentEvent::LocalTools(Err(e)) => self.agent.error = Some(e),
            AgentEvent::Reply(Ok(reply)) => {
                // The site answered on the payment, whichever way: sending the proof again changes nothing.
                if reply.payment.is_some() {
                    self.agent.paid = None;
                }
                if self.agent.view == AgentView::News {
                    let parsed = agent::parse_news_items(&reply);
                    if !parsed.is_empty() {
                        self.agent.news_items = parsed;
                        self.agent.news_selected = 0;
                        self.agent.news_article = None;
                    } else {
                        self.agent.news_article = Some(reply.text.clone());
                    }
                }
                self.agent.reply = Some(reply);
            }
            AgentEvent::Code { code, page } => {
                self.agent.status = "waiting for you to approve it on GitHub (Esc stops)...".into();
                self.agent.reply = Some(Reply::note(format!(
                    "Open {page}\n\nand type this code:  {code}"
                )));
                return;
            }
            AgentEvent::Published(Ok(words)) => {
                self.agent.reply = Some(Reply::note(words));
                self.set_agent_signing(Signing::On);
            }
            AgentEvent::Published(Err(e)) => {
                self.agent.reply = None;
                self.agent.error = Some(e);
            }
            AgentEvent::Tools(Err(e)) | AgentEvent::Reply(Err(e)) => self.agent.error = Some(e),
        }
        self.agent.running = false;
        self.agent.paying = false;
        self.agent_handle = None;
    }

    pub(super) fn edit_agent_field(&mut self, field: AgentField) {
        self.agent.field = field;
        self.mode = InputMode::Editing;
    }

    pub(super) fn handle_agent_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('J') | KeyCode::PageDown if self.agent.view == AgentView::News => {
                self.agent.news_scroll += 5;
            }
            KeyCode::Char('K') | KeyCode::PageUp if self.agent.view == AgentView::News => {
                self.agent.news_scroll = self.agent.news_scroll.saturating_sub(5);
            }
            KeyCode::Char('J') | KeyCode::PageDown | KeyCode::Down | KeyCode::Char('j')
                if self.agent.view == AgentView::Payments =>
            {
                self.agent.payment_scroll += 1;
            }
            KeyCode::Char('K') | KeyCode::PageUp | KeyCode::Up | KeyCode::Char('k')
                if self.agent.view == AgentView::Payments =>
            {
                self.agent.payment_scroll = self.agent.payment_scroll.saturating_sub(1);
            }
            KeyCode::Char('J') | KeyCode::PageDown => self.agent.scroll += 5,
            KeyCode::Char('K') | KeyCode::PageUp => {
                self.agent.scroll = self.agent.scroll.saturating_sub(5)
            }
            KeyCode::Char('Q') if self.agent.invoice().is_some() => self.agent.show_qr = true,
            KeyCode::Esc if self.agent.paying => self.toast(
                "Your wallet is paying: this can't be stopped here.",
                ToastKind::Warn,
            ),
            KeyCode::Esc if self.agent.running => {
                if let Some(h) = self.agent_handle.take() {
                    h.abort();
                }
                self.agent.running = false;
                self.toast("Stopped.", ToastKind::Info);
            }
            _ if self.agent.running => self.toast("Still working. Esc stops it.", ToastKind::Info),
            KeyCode::Char('w') => {
                self.agent.view = match self.agent.view {
                    AgentView::Tools => AgentView::News,
                    AgentView::News => AgentView::Payments,
                    AgentView::Payments => AgentView::Tools,
                };
                if self.agent.view == AgentView::News && self.agent.news_items.is_empty() {
                    self.start_news_fetch();
                } else if self.agent.view == AgentView::Payments {
                    self.agent.payment_log = self.agent.tracker.recent_audit(100);
                    self.agent.payment_scroll = 0;
                }
            }
            KeyCode::Char('L') => {
                if self.agent.view == AgentView::Payments {
                    self.agent.view = AgentView::Tools;
                } else {
                    self.agent.view = AgentView::Payments;
                    self.agent.payment_log = self.agent.tracker.recent_audit(100);
                    self.agent.payment_scroll = 0;
                }
            }
            KeyCode::Char('d') => self.start_agent_discover(),
            KeyCode::Char('D') => self.edit_agent_field(AgentField::DiscoverSite),
            KeyCode::Char('[') => {
                self.agent.discover_max = self.agent.discover_max.saturating_sub(1).max(1);
                self.toast(
                    format!("Discover max per run: {}", self.agent.discover_max),
                    ToastKind::Info,
                );
            }
            KeyCode::Char(']') => {
                self.agent.discover_max = (self.agent.discover_max + 1).min(10);
                self.toast(
                    format!("Discover max per run: {}", self.agent.discover_max),
                    ToastKind::Info,
                );
            }
            KeyCode::Char('r') if self.agent.view == AgentView::News => self.start_news_fetch(),
            KeyCode::Char('r') if self.agent.view == AgentView::Payments => {
                self.agent.payment_log = self.agent.tracker.recent_audit(100);
                self.agent.payment_scroll = 0;
                self.toast("Payment log reloaded.", ToastKind::Info);
            }
            KeyCode::Down | KeyCode::Char('j') if self.agent.view == AgentView::News => {
                if !self.agent.news_items.is_empty() {
                    self.agent.news_selected =
                        (self.agent.news_selected + 1).min(self.agent.news_items.len() - 1);
                    self.agent.news_scroll = 0;
                }
            }
            KeyCode::Up | KeyCode::Char('k') if self.agent.view == AgentView::News => {
                self.agent.news_selected = self.agent.news_selected.saturating_sub(1);
                self.agent.news_scroll = 0;
            }
            KeyCode::Enter if self.agent.view == AgentView::News => self.start_news_read(),
            KeyCode::Char('r') => self.start_agent_connect(),
            KeyCode::Char('u') => self.edit_agent_field(AgentField::Site),
            KeyCode::Char('e') => self.edit_agent_field(AgentField::Args),
            KeyCode::Char('s') => self.set_agent_signing(self.agent.signing.next()),
            KeyCode::Char('g') => self.make_agent_key(),
            KeyCode::Char('x') => match identity::disable(&self.cfg) {
                Ok(()) => {
                    self.agent.identity_status = identity::status(&self.cfg);
                    self.set_agent_signing(Signing::Off);
                    self.toast("Agent identity disabled (anonymous).", ToastKind::Info);
                }
                Err(e) => self.toast(format!("{e}"), ToastKind::Error),
            },
            KeyCode::Char('P') => self.ask_to_publish(),
            KeyCode::Char('a') => {
                self.agent
                    .address
                    .set_value(identity::address(&self.cfg).unwrap_or_default());
                self.edit_agent_field(AgentField::Address);
            }
            KeyCode::Char('n') => {
                self.agent.network = match self.agent.network {
                    Network::Testnet3 => Network::Mainnet,
                    Network::Mainnet => Network::Testnet3,
                };
                // Terms were read for the other network.
                self.agent.reply = None;
                self.toast(
                    format!("Payments use {}.", agent::money(self.agent.network)),
                    ToastKind::Warn,
                );
            }
            KeyCode::Down | KeyCode::Char('j') => self.agent.select(self.agent.selected + 1),
            KeyCode::Home => self.agent.select(0),
            KeyCode::End => self.agent.select(self.agent.tools.len().saturating_sub(1)),
            KeyCode::Up | KeyCode::Char('k') => {
                self.agent.select(self.agent.selected.saturating_sub(1))
            }
            KeyCode::Enter | KeyCode::Char('c') => self.start_agent_call(),
            KeyCode::Char('i') if self.agent.order().is_some() => {
                self.edit_agent_field(AgentField::Preimage)
            }
            KeyCode::Char('p') => {
                if let Some((order, proof)) = self.agent.paid.clone() {
                    self.send_agent_proof(order, proof);
                } else if let Some(order) = self.agent.order().cloned() {
                    if self.agent.wallet.is_some() {
                        self.open_modal(Modal::Pay(Box::new(order)));
                    } else {
                        self.toast(
                            "Set LLM_PAY_COMMAND to pay from here, or use Q and i.",
                            ToastKind::Warn,
                        );
                    }
                } else {
                    self.toast("Nothing to pay: call a paid tool first.", ToastKind::Info);
                }
            }
            _ => {}
        }
    }
}
