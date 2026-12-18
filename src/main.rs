mod app;
mod client;
mod lua_config;
mod subs;
mod ui;

use app::{App, TranscriptItem, ViewMode};
use clap::Parser;
use client::{ChatMessage, ClientEvent, MynetClient};
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event, EventStream, KeyCode, KeyEventKind,
    KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures_util::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::io;
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Parser, Debug)]
#[command(
    name = "mynet-tui",
    about = "Standalone Codewhale-style TUI for mynet Core AI"
)]
struct Cli {
    #[arg(
        long,
        env = "MYNET_OPENAI_URL",
        default_value = "http://127.0.0.1:4221/v1"
    )]
    openai_url: String,

    #[arg(long, env = "MYNET_CLASH_URL", default_value = "http://127.0.0.1:4221")]
    clash_url: String,

    #[arg(long, env = "MYNET_API_KEY", default_value = "")]
    api_key: String,

    #[arg(long, env = "MYNET_CLASH_SECRET", default_value = "")]
    clash_secret: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let client = MynetClient::new(
        cli.openai_url.clone(),
        cli.clash_url.clone(),
        cli.api_key.clone(),
        cli.clash_secret.clone(),
    );

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let res = run_loop(&mut terminal, client, cli).await;

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    res
}

async fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    client: MynetClient,
    cli: Cli,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut app = App::new(String::new(), cli.openai_url, cli.clash_url);
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<ClientEvent>();

    {
        let bg_client = client.clone();
        let bg_tx = ev_tx.clone();
        let model = app.model.clone();
        tokio::spawn(async move {
            if let Ok(limit) = bg_client.fetch_model_context_window(&model).await {
                let _ = bg_tx.send(ClientEvent::ContextWindowUpdated(limit));
            }
        });
    }

    // 后台轮询 Clash 控制面 (/agents, /connections, /agent/events)
    {
        let bg_client = client.clone();
        let bg_tx = ev_tx.clone();
        tokio::spawn(async move {
            let mut since_seq = 0u64;
            let mut tick = tokio::time::interval(Duration::from_millis(500));
            loop {
                tick.tick().await;
                if let Ok(snap) = bg_client.fetch_agents().await {
                    let _ = bg_tx.send(ClientEvent::AgentsUpdated(snap));
                }
                if let Ok(snap) = bg_client.fetch_network_snapshot().await {
                    let _ = bg_tx.send(ClientEvent::NetworkUpdated(snap));
                }
                if let Ok((latest, events)) = bg_client.fetch_agent_events(since_seq).await
                    && !events.is_empty()
                {
                    since_seq = latest;
                    let _ = bg_tx.send(ClientEvent::KernelEvents(latest, events));
                }
            }
        });
    }

    let mut term_events = EventStream::new();
    let mut spinner_tick = tokio::time::interval(Duration::from_millis(120));

    loop {
        terminal.draw(|f| ui::render(f, &mut app))?;
        if app.should_quit {
            break;
        }

        tokio::select! {
            _ = spinner_tick.tick() => {
                if app.streaming {
                    app.spinner_tick = app.spinner_tick.wrapping_add(1);
                }
            }
            Some(ce) = ev_rx.recv() => {
                app.handle_client_event(ce);
            }
            Some(Ok(te)) = term_events.next() => {
                if let Event::Mouse(mouse) = te {
                    let pos = ratatui::layout::Position::new(mouse.column, mouse.row);
                    match mouse.kind {
                        MouseEventKind::Down(MouseButton::Left)
                            if app.transcript_bottom_button_rect.contains(pos) => {
                            app.jump_to_transcript_bottom();
                        }
                        MouseEventKind::ScrollUp => {
                            if app.composer_rect.contains(pos) {
                                app.history_prev();
                            } else if app.transcript_rect.contains(pos) {
                                app.scroll_transcript_up(3);
                            }
                        }
                        MouseEventKind::ScrollDown => {
                            if app.composer_rect.contains(pos) {
                                app.history_next();
                            } else if app.transcript_rect.contains(pos) {
                                app.scroll_transcript_down(3);
                            }
                        }
                        _ => {}
                    }
                } else if let Event::Key(key) = te && key.kind == KeyEventKind::Press {
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('v')
                    {
                        app.text_selection_mode = !app.text_selection_mode;
                        if app.text_selection_mode {
                            execute!(terminal.backend_mut(), DisableMouseCapture)?;
                        } else {
                            execute!(terminal.backend_mut(), EnableMouseCapture)?;
                        }
                    } else {
                        handle_key(&mut app, key, &client, &ev_tx);
                    }
                }
            }
        }
    }
    Ok(())
}

fn handle_key(
    app: &mut App,
    key: crossterm::event::KeyEvent,
    client: &MynetClient,
    ev_tx: &mpsc::UnboundedSender<ClientEvent>,
) {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        app.should_quit = true;
        return;
    }

    if app.view_mode == ViewMode::Channels {
        if let Some(mut form) = app.ch_form.take() {
            match key.code {
                KeyCode::Esc => {
                    app.ch_status = Some("Channel edit cancelled".into());
                }
                KeyCode::Tab | KeyCode::Down => {
                    form.field_idx = (form.field_idx + 1) % 7;
                    app.ch_form = Some(form);
                }
                KeyCode::BackTab | KeyCode::Up => {
                    form.field_idx = if form.field_idx == 0 {
                        6
                    } else {
                        form.field_idx - 1
                    };
                    app.ch_form = Some(form);
                }
                KeyCode::Char(' ') if form.field_idx == 5 => {
                    form.enabled = !form.enabled;
                    app.ch_form = Some(form);
                }
                KeyCode::Backspace => {
                    if let Some(f) = form.active_field_mut() {
                        f.pop();
                    }
                    app.ch_form = Some(form);
                }
                KeyCode::Char(c) => {
                    if let Some(f) = form.active_field_mut() {
                        f.push(c);
                    }
                    app.ch_form = Some(form);
                }
                KeyCode::Enter => {
                    let ch = form.to_channel();
                    if let Some(doc) = app.lua_config.as_mut() {
                        if let Some(idx) = form.editing_idx {
                            if idx < doc.channels.len() {
                                doc.channels[idx] = ch;
                            }
                        } else {
                            doc.channels.push(ch);
                            app.ch_selected = doc.channels.len().saturating_sub(1);
                        }
                        match doc.save_channels() {
                            Ok(()) => {
                                app.ch_status = Some("Channel saved to config.lua".into());
                            }
                            Err(e) => {
                                app.ch_status = Some(format!("Save failed: {e}"));
                            }
                        }
                    }
                }
                _ => {
                    app.ch_form = Some(form);
                }
            }
            return;
        }

        let ch_count = app
            .lua_config
            .as_ref()
            .map(|d| d.channels.len())
            .unwrap_or(0);

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                app.view_mode = ViewMode::Chat;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if ch_count > 0 {
                    app.ch_selected = app.ch_selected.saturating_sub(1);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if ch_count > 0 {
                    app.ch_selected = (app.ch_selected + 1).min(ch_count - 1);
                }
            }
            KeyCode::Char('n') => {
                app.ch_form = Some(crate::app::ChannelForm::new_empty());
            }
            KeyCode::Char('e') => {
                if let Some(doc) = app.lua_config.as_ref() {
                    if let Some(ch) = doc.channels.get(app.ch_selected) {
                        app.ch_form =
                            Some(crate::app::ChannelForm::from_channel(app.ch_selected, ch));
                    }
                }
            }
            KeyCode::Char('d') => {
                if let Some(doc) = app.lua_config.as_mut() {
                    if app.ch_selected < doc.channels.len() {
                        let removed = doc.channels.remove(app.ch_selected);
                        if app.ch_selected >= doc.channels.len() && !doc.channels.is_empty() {
                            app.ch_selected = doc.channels.len() - 1;
                        }
                        match doc.save_channels() {
                            Ok(()) => {
                                app.ch_status = Some(format!("Deleted channel '{}'", removed.name));
                            }
                            Err(e) => {
                                app.ch_status = Some(format!("Delete failed: {e}"));
                            }
                        }
                    }
                }
            }
            KeyCode::Char(' ') => {
                if let Some(doc) = app.lua_config.as_mut() {
                    if let Some(ch) = doc.channels.get_mut(app.ch_selected) {
                        ch.enabled = !ch.enabled;
                        let name = ch.name.clone();
                        let state = if ch.enabled { "enabled" } else { "disabled" };
                        match doc.save_channels() {
                            Ok(()) => {
                                app.ch_status = Some(format!("Channel '{}' {state}", name));
                                app.model = doc
                                    .active_channel_index()
                                    .map(|idx| doc.channels[idx].model.clone())
                                    .unwrap_or_default();
                            }
                            Err(e) => {
                                app.ch_status = Some(format!("Save failed: {e}"));
                            }
                        }
                    }
                }
            }
            KeyCode::Enter | KeyCode::Char('a') => {
                if let Some(doc) = app.lua_config.as_mut() {
                    if let Some(ch) = doc.activate_channel(app.ch_selected) {
                        match doc.save_channels() {
                            Ok(()) => {
                                app.model = ch.model.clone();
                                app.ch_status = Some(format!(
                                    "Activated '{}' ({}) -> hot-reloading kernel...",
                                    ch.name, ch.model
                                ));
                                let c = client.clone();
                                let tx2 = ev_tx.clone();
                                tokio::spawn(async move {
                                    let msg = match c.reload_kernel().await {
                                        Ok(s) => format!("Kernel hot-reloaded: {s}"),
                                        Err(e) => format!("Saved, but hot-reload failed: {e}"),
                                    };
                                    let _ = tx2.send(ClientEvent::PullNetResult(msg));
                                });
                            }
                            Err(e) => {
                                app.ch_status = Some(format!("Failed to activate: {e}"));
                            }
                        }
                    } else {
                        app.ch_status =
                            Some("Activate an enabled channel with a Base URL and model".into());
                    }
                }
            }
            KeyCode::Char('t') => {
                if let Some(doc) = app.lua_config.as_ref() {
                    if let Some(ch) = doc.channels.get(app.ch_selected).cloned() {
                        let idx = app.ch_selected;
                        if app.ch_test_results.len() <= idx {
                            app.ch_test_results
                                .resize(idx + 1, crate::app::ChannelTestStatus::Untested);
                        }
                        app.ch_test_results[idx] = crate::app::ChannelTestStatus::Testing;
                        app.ch_status = Some(format!("Testing '{}'...", ch.name));
                        let url = format!("{}/models", ch.base_url.trim_end_matches('/'));
                        let api_key = ch.api_key.clone();
                        let ch_name = ch.name.clone();
                        let tx2 = ev_tx.clone();
                        tokio::spawn(async move {
                            let start = std::time::Instant::now();
                            let http = reqwest::Client::builder()
                                .timeout(std::time::Duration::from_secs(8))
                                .build();
                            let res = match http {
                                Ok(c) => {
                                    let mut req =
                                        c.get(&url).header("User-Agent", "codex_cli_rs/0.1.0");
                                    if !api_key.is_empty() {
                                        req = req.bearer_auth(&api_key);
                                    }
                                    req.send().await
                                }
                                Err(e) => {
                                    let _ = tx2.send(ClientEvent::PullNetResult(format!(
                                        "Channel '{ch_name}' test error: {e}"
                                    )));
                                    return;
                                }
                            };
                            let ms = start.elapsed().as_millis();
                            let msg = match res {
                                Ok(r) if r.status().is_success() => {
                                    format!("Channel '{ch_name}' OK ({ms}ms)")
                                }
                                Ok(r) => {
                                    format!("Channel '{ch_name}' HTTP {} ({ms}ms)", r.status())
                                }
                                Err(e) => {
                                    format!("Channel '{ch_name}' failed: {e}")
                                }
                            };
                            let _ = tx2.send(ClientEvent::PullNetResult(msg));
                        });
                    }
                }
            }
            _ => {}
        }
        return;
    }

    if app.view_mode == ViewMode::Config {
        if let Some(mut buf) = app.cfg_editing.take() {
            match key.code {
                KeyCode::Esc => {
                    app.cfg_status = Some("Edit cancelled".into());
                }
                KeyCode::Enter => {
                    if let Some(doc) = app.lua_config.as_mut() {
                        doc.update_item(app.cfg_section, app.cfg_item, buf);
                        app.cfg_status =
                            Some("Updated (press 's' to save, 'r' to save & reload)".into());
                    }
                }
                KeyCode::Backspace => {
                    buf.pop();
                    app.cfg_editing = Some(buf);
                }
                KeyCode::Char(c) => {
                    buf.push(c);
                    app.cfg_editing = Some(buf);
                }
                _ => {
                    app.cfg_editing = Some(buf);
                }
            }
            return;
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                app.view_mode = ViewMode::Chat;
            }
            KeyCode::Tab
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::Char('h')
            | KeyCode::Char('l') => {
                app.cfg_pane = if app.cfg_pane == 0 { 1 } else { 0 };
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(doc) = &app.lua_config {
                    if app.cfg_pane == 0 && !doc.sections.is_empty() {
                        app.cfg_section = if app.cfg_section == 0 {
                            doc.sections.len() - 1
                        } else {
                            app.cfg_section - 1
                        };
                        app.cfg_item = 0;
                    } else if let Some(sec) = doc.sections.get(app.cfg_section)
                        && !sec.items.is_empty()
                    {
                        app.cfg_item = if app.cfg_item == 0 {
                            sec.items.len() - 1
                        } else {
                            app.cfg_item - 1
                        };
                    }
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(doc) = &app.lua_config {
                    if app.cfg_pane == 0 && !doc.sections.is_empty() {
                        app.cfg_section = (app.cfg_section + 1) % doc.sections.len();
                        app.cfg_item = 0;
                    } else if let Some(sec) = doc.sections.get(app.cfg_section)
                        && !sec.items.is_empty()
                    {
                        app.cfg_item = (app.cfg_item + 1) % sec.items.len();
                    }
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some(doc) = app.lua_config.as_mut()
                    && let Some(sec) = doc.sections.get(app.cfg_section)
                    && let Some(item) = sec.items.get(app.cfg_item)
                {
                    if item.kind == crate::lua_config::ValueKind::Bool {
                        let next = if item.value == "true" {
                            "false"
                        } else {
                            "true"
                        };
                        doc.update_item(app.cfg_section, app.cfg_item, next.to_string());
                        app.cfg_status =
                            Some("Toggled (press 's' to save, 'r' to save & reload)".into());
                    } else {
                        app.cfg_editing = Some(item.value.clone());
                    }
                }
            }
            KeyCode::Char('s') => {
                if let Some(doc) = &app.lua_config {
                    match doc.save() {
                        Ok(()) => app.cfg_status = Some(format!("Saved {}", doc.path.display())),
                        Err(e) => app.cfg_status = Some(e),
                    }
                }
            }
            KeyCode::Char('r') => {
                if let Some(doc) = &app.lua_config {
                    if let Err(e) = doc.save() {
                        app.cfg_status = Some(e);
                        return;
                    }
                }
                app.cfg_status = Some("Reloading kernel...".into());
                let c = client.clone();
                let tx = ev_tx.clone();
                tokio::spawn(async move {
                    let msg = match c.reload_kernel().await {
                        Ok(s) => format!("Kernel reloaded: {s}"),
                        Err(e) => format!("Reload failed: {e}"),
                    };
                    let _ = tx.send(ClientEvent::PullNetResult(msg));
                });
            }
            _ => {}
        }
        return;
    }

    if app.view_mode == ViewMode::Network {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                app.view_mode = ViewMode::Chat;
            }
            KeyCode::Left | KeyCode::Char('h') => {
                if !app.sub_groups.is_empty() {
                    app.selected_group = if app.selected_group == 0 {
                        app.sub_groups.len() - 1
                    } else {
                        app.selected_group - 1
                    };
                    app.selected_node = 0;
                }
            }
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                if !app.sub_groups.is_empty() {
                    app.selected_group = (app.selected_group + 1) % app.sub_groups.len();
                    app.selected_node = 0;
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(g) = app.sub_groups.get(app.selected_group)
                    && !g.nodes.is_empty()
                {
                    app.selected_node = if app.selected_node == 0 {
                        g.nodes.len() - 1
                    } else {
                        app.selected_node - 1
                    };
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(g) = app.sub_groups.get(app.selected_group)
                    && !g.nodes.is_empty()
                {
                    app.selected_node = (app.selected_node + 1) % g.nodes.len();
                }
            }
            KeyCode::Enter => {
                if let Some(g) = app.sub_groups.get(app.selected_group)
                    && let Some(n) = g.nodes.get(app.selected_node)
                {
                    let gname = g.name.clone();
                    let nname = n.name.clone();
                    app.active_node = Some((gname.clone(), nname.clone()));
                    app.net_notice = Some(format!("Selected: {gname} -> {nname}"));
                    let c = client.clone();
                    let tx = ev_tx.clone();
                    tokio::spawn(async move {
                        if let Err(e) = c.select_proxy(&gname, &nname).await {
                            let _ = tx.send(ClientEvent::PullNetResult(format!(
                                "select_proxy({gname} -> {nname}): {e}"
                            )));
                        }
                    });
                }
            }
            KeyCode::Char('t') => {
                if let Some(g) = app.sub_groups.get(app.selected_group) {
                    let gname = g.name.clone();
                    app.net_notice = Some(format!("Testing {} nodes in {gname}...", g.nodes.len()));
                    for n in &g.nodes {
                        let tx = ev_tx.clone();
                        let g_clone = gname.clone();
                        let n_name = n.name.clone();
                        let kind = n.kind.clone();
                        let server = n.server.clone();
                        let port = n.port;
                        tokio::spawn(async move {
                            let ms = subs::probe_node(&kind, &server, port).await;
                            let _ = tx.send(ClientEvent::NodeTested {
                                group: g_clone,
                                node: n_name,
                                latency_ms: ms,
                            });
                        });
                    }
                }
            }
            KeyCode::Char('u') => {
                app.net_notice = Some("Pulling subscriptions...".to_string());
                let c = client.clone();
                let tx = ev_tx.clone();
                tokio::spawn(async move {
                    let msg = c.pull_subscription_to_local("").await;
                    let _ = tx.send(ClientEvent::PullNetResult(msg));
                });
            }
            _ => {}
        }
        return;
    }

    let matches = app.matching_commands();
    let popup_open = !matches.is_empty();

    match key.code {
        KeyCode::Tab if popup_open => {
            let idx = app.cmd_selected.min(matches.len() - 1);
            let cmd = matches[idx];
            app.input = if cmd.takes_arg {
                format!("{} ", cmd.name)
            } else {
                cmd.name.to_string()
            };
            app.cursor = app.input.len();
            app.cmd_selected = 0;
        }
        KeyCode::F(6) => {
            app.show_raw_response = !app.show_raw_response;
        }
        KeyCode::Enter => {
            if popup_open {
                let idx = app.cmd_selected.min(matches.len() - 1);
                let cmd = matches[idx];
                if cmd.takes_arg && !app.input.starts_with(&format!("{} ", cmd.name)) {
                    app.input = format!("{} ", cmd.name);
                    app.cursor = app.input.len();
                    app.cmd_selected = 0;
                    return;
                }
                if !cmd.takes_arg {
                    app.input.clear();
                    app.cursor = 0;
                    app.cmd_selected = 0;
                    handle_slash(app, cmd.name, client, ev_tx);
                    return;
                }
            }
            if app.streaming {
                return;
            }
            let text = app.take_input();
            if text.is_empty() {
                return;
            }
            if text.starts_with('/') {
                handle_slash(app, &text, client, ev_tx);
                return;
            }
            app.transcript.push(TranscriptItem::User(text.clone()));
            app.messages.push(ChatMessage {
                role: "user".into(),
                content: text,
            });
            app.streaming = true;
            app.auto_scroll = true;

            let c = client.clone();
            let model = app.model.clone();
            let msgs = app.messages.clone();
            let tx = ev_tx.clone();
            tokio::spawn(async move {
                c.stream_chat(model, msgs, tx).await;
            });
        }
        KeyCode::Backspace => app.backspace(),
        KeyCode::Left => app.move_left(),
        KeyCode::Right => app.move_right(),
        KeyCode::Up => {
            if popup_open {
                app.cmd_selected = app.cmd_selected.saturating_sub(1);
            } else {
                app.history_prev();
            }
        }
        KeyCode::Down => {
            if popup_open {
                if app.cmd_selected + 1 < matches.len() {
                    app.cmd_selected += 1;
                }
            } else {
                app.history_next();
            }
        }
        KeyCode::PageUp => app.scroll_transcript_up(5),
        KeyCode::PageDown => app.scroll_transcript_down(5),
        KeyCode::Home => {
            app.auto_scroll = false;
            app.scroll_offset = 0;
        }
        KeyCode::End => app.jump_to_transcript_bottom(),
        KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::ALT) => {
            app.scroll_transcript_up(3);
        }
        KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::ALT) => {
            app.scroll_transcript_down(3);
        }
        KeyCode::Char(c) => app.insert_char(c),
        _ => {}
    }
}

fn handle_slash(
    app: &mut App,
    cmd: &str,
    client: &MynetClient,
    ev_tx: &mpsc::UnboundedSender<ClientEvent>,
) {
    let mut parts = cmd.splitn(2, ' ');
    let head = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("").trim();

    match head {
        "/quit" | "/exit" => {
            app.should_quit = true;
        }
        "/clear" => {
            app.transcript.clear();
            app.messages.clear();
            app.transcript
                .push(TranscriptItem::System("Transcript cleared.".into()));
        }
        "/model" => {
            if arg.is_empty() {
                app.transcript.push(TranscriptItem::System(format!(
                    "Current model: {}",
                    app.model
                )));
            } else {
                app.model = arg.to_string();
                app.context_window_tokens = None;
                app.transcript.push(TranscriptItem::System(format!(
                    "Switched model to: {}",
                    app.model
                )));
                let bg_client = client.clone();
                let bg_tx = ev_tx.clone();
                let model = app.model.clone();
                tokio::spawn(async move {
                    if let Ok(limit) = bg_client.fetch_model_context_window(&model).await {
                        let _ = bg_tx.send(ClientEvent::ContextWindowUpdated(limit));
                    }
                });
            }
        }
        "/agents" => {
            if app.agents.is_empty() {
                app.transcript.push(TranscriptItem::System(
                    "No agents fetched yet (check Clash controller URL).".into(),
                ));
            } else {
                let list = app
                    .agents
                    .iter()
                    .map(|a| {
                        format!(
                            "{} (role={}, model={}, enabled={})",
                            a.id, a.role, a.model, a.enabled
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                app.transcript
                    .push(TranscriptItem::System(format!("Agents: {list}")));
            }
        }
        "/net" => {
            app.view_mode = match app.view_mode {
                ViewMode::Network => ViewMode::Chat,
                _ => ViewMode::Network,
            };
        }
        "/config" => {
            app.view_mode = match app.view_mode {
                ViewMode::Config => ViewMode::Chat,
                _ => ViewMode::Config,
            };
        }
        "/channels" => {
            app.view_mode = match app.view_mode {
                ViewMode::Channels => ViewMode::Chat,
                _ => ViewMode::Channels,
            };
        }
        "/raw" => {
            app.show_raw_response = !app.show_raw_response;
        }
        "/reload" => {
            app.transcript.push(TranscriptItem::System(
                "Sending reload request to mynet kernel...".into(),
            ));
            let c = client.clone();
            let tx = ev_tx.clone();
            tokio::spawn(async move {
                let msg = match c.reload_kernel().await {
                    Ok(s) => format!("Kernel reloaded: {s}"),
                    Err(e) => format!("Reload failed: {e}"),
                };
                let _ = tx.send(ClientEvent::PullNetResult(msg));
            });
        }
        "/pull_net" => {
            app.transcript.push(TranscriptItem::System(
                "Pulling subscription(s) into ./local/ ...".into(),
            ));
            let c = client.clone();
            let tx = ev_tx.clone();
            let url_arg = arg.to_string();
            tokio::spawn(async move {
                let msg = c.pull_subscription_to_local(&url_arg).await;
                let _ = tx.send(ClientEvent::PullNetResult(msg));
            });
        }
        "/help" => {
            app.transcript.push(TranscriptItem::System(
                "Commands: /help, /agents, /net, /config, /reload, /pull_net [url], /model <name>, /clear, /quit".into(),
            ));
        }
        _ => {
            app.transcript
                .push(TranscriptItem::System(format!("Unknown command: {head}")));
        }
    }
    app.auto_scroll = true;
}
