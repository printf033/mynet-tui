mod app;
mod client;
mod lua_config;
mod session;
mod subs;
mod ui;

use app::{App, TranscriptItem, ViewMode};
use base64::Engine;
use clap::Parser;
use client::{
    ClientEvent, MynetClient, RunIdRegistry, filter_owned_run_events, register_descendant_run_ids,
};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    EventStream, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::execute;
use crossterm::style::Print;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures_util::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use session::{AutoResumeDecision, PersistenceActor, SessionStore, truncate_id};
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex};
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

    #[arg(short = 'c', long = "continue")]
    continue_latest: bool,

    /// Always start a fresh session (overrides --continue)
    #[arg(long = "fresh")]
    fresh: bool,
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
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let res = run_loop(&mut terminal, client, cli).await;

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture,
        DisableBracketedPaste
    )?;
    terminal.show_cursor()?;

    match res {
        Ok(failures) => {
            for f in failures {
                eprintln!("mynet-tui persistence error: {f}");
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

async fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    client: MynetClient,
    cli: Cli,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let mut app = App::new(String::new(), cli.openai_url, cli.clash_url);
    let store = SessionStore::default_location();
    let actor = PersistenceActor::spawn(store.clone());

    // Apply startup auto-continue policy ("no surprise resume").
    match store.decide_auto_resume(cli.continue_latest, cli.fresh, &app.workspace) {
        AutoResumeDecision::Disabled | AutoResumeDecision::ForcedFresh => {}
        AutoResumeDecision::Resume {
            session,
            skipped_unreadable,
        } => {
            let note = if skipped_unreadable > 0 {
                Some(format!("skipped {skipped_unreadable} unreadable"))
            } else {
                Some("auto-continued".to_string())
            };
            app.apply_loaded_session(*session, note.as_deref());
        }
        AutoResumeDecision::NoSession => {
            app.transcript.push(TranscriptItem::System(
                "No previous session for this workspace — starting fresh.".into(),
            ));
        }
        AutoResumeDecision::Unreadable {
            id,
            reason,
            skipped_unreadable,
        } => {
            app.transcript.push(TranscriptItem::System(format!(
                "Auto-continue skipped {skipped_unreadable} unreadable session(s); newest {} failed: {reason} — starting fresh.",
                truncate_id(&id)
            )));
        }
    }

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<ClientEvent>();
    let run_ids: RunIdRegistry = Arc::new(Mutex::new(VecDeque::new()));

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
        let bg_run_ids = Arc::clone(&run_ids);
        tokio::spawn(async move {
            // Establish a baseline for this TUI session. The Core keeps a bounded
            // telemetry buffer, so starting at zero would replay tool calls from
            // previous TUI processes into the new transcript. Keep retrying the
            // baseline if Core is temporarily unavailable instead of falling
            // back to zero and replaying the old buffer later.
            let mut since_seq: Option<u64> = None;
            let mut tick = tokio::time::interval(Duration::from_millis(500));
            loop {
                tick.tick().await;
                if let Ok(snap) = bg_client.fetch_agents().await {
                    let _ = bg_tx.send(ClientEvent::AgentsUpdated(snap));
                }
                if let Ok(snap) = bg_client.fetch_network_snapshot().await {
                    let _ = bg_tx.send(ClientEvent::NetworkUpdated(snap));
                }
                if let Ok(sessions) = bg_client.fetch_agent_sessions().await {
                    register_descendant_run_ids(&bg_run_ids, &sessions);
                }
                let cursor = since_seq.unwrap_or(0);
                if let Ok((latest, events)) = bg_client.fetch_agent_events(cursor).await {
                    let events = filter_owned_run_events(events, &bg_run_ids);
                    if since_seq.is_none() {
                        since_seq = Some(latest);
                    } else {
                        since_seq = Some(latest.max(cursor));
                    }
                    if !events.is_empty() {
                        let _ = bg_tx.send(ClientEvent::KernelEvents(latest, events));
                    }
                }
            }
        });
    }

    let mut term_events = EventStream::new();
    let mut spinner_tick = tokio::time::interval(Duration::from_millis(200));
    let mut next_redraw = tokio::time::Instant::now();
    let mut native_clipboard = NativeClipboard::new();
    let mut active_stream: Option<tokio::task::JoinHandle<()>> = None;

    loop {
        let now = tokio::time::Instant::now();
        if now >= next_redraw {
            terminal.draw(|f| ui::render(f, &mut app))?;
            next_redraw = now + Duration::from_millis(100);
        }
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
                for _ in 0..255 {
                    let Ok(next) = ev_rx.try_recv() else {
                        break;
                    };
                    app.handle_client_event(next);
                }
                if let Some(snap) = app.take_persist_snapshot() {
                    actor.save_async(snap);
                }
            }
            Some(Ok(te)) = term_events.next() => {
                if let Event::Mouse(mouse) = te {
                    let pos = ratatui::layout::Position::new(mouse.column, mouse.row);
                    match mouse.kind {
                        MouseEventKind::Down(MouseButton::Left)
                            if app.transcript_bottom_button_rect.contains(pos) => {
                            app.jump_to_transcript_bottom();
                        }
                        MouseEventKind::Down(MouseButton::Left)
                            if app.view_mode == ViewMode::Chat
                                && app.transcript_scrollbar_rect.contains(pos) =>
                        {
                            app.begin_transcript_scrollbar_drag(mouse.row);
                        }
                        MouseEventKind::Down(MouseButton::Left)
                            if app.view_mode == ViewMode::Chat
                                && app.composer_rect.contains(pos) =>
                        {
                            app.begin_composer_selection(pos);
                        }
                        MouseEventKind::Down(MouseButton::Left)
                            if app.view_mode == ViewMode::Chat =>
                        {
                            if !app.begin_transcript_selection(pos) {
                                app.toggle_tool_output_at(pos);
                            }
                        }
                        MouseEventKind::Drag(MouseButton::Left)
                            if app.view_mode == ViewMode::Chat =>
                        {
                            if app.composer_selection_anchor.is_some() {
                                app.update_composer_selection(pos);
                            } else if app.transcript_scrollbar_drag_grab.is_some() {
                                app.drag_transcript_scrollbar_to(mouse.row);
                            } else if app.transcript_selection_anchor.is_some() {
                                app.update_transcript_selection(pos);
                            } else {
                                app.drag_transcript_scrollbar_to(mouse.row);
                            }
                        }
                        MouseEventKind::Up(MouseButton::Left) => {
                            app.end_transcript_scrollbar_drag();
                            app.end_composer_selection(pos);
                            let (selected_text, click) = app.end_transcript_selection(pos);
                            if let Some(text) = selected_text.as_deref() {
                                app.request_status = Some(format!("Selected {} bytes", text.len()));
                            }
                            if let Some(position) = click {
                                app.toggle_tool_output_at(position);
                            }
                        }
                        MouseEventKind::ScrollUp => {
                            if app.view_mode == ViewMode::Chat {
                                if app.composer_rect.contains(pos) {
                                    app.scroll_composer(-3, app.composer_scroll);
                                } else {
                                    // The transcript is the default wheel target in Chat. This
                                    // also handles the first wheel event after restoring a
                                    // session, before a fresh draw has updated the hit rectangle.
                                    app.scroll_transcript_up(3);
                                }
                            } else if app.view_mode == ViewMode::Sessions {
                                app.session_picker.preview_scroll =
                                    app.session_picker.preview_scroll.saturating_sub(3);
                            }
                        }
                        MouseEventKind::ScrollDown => {
                            if app.view_mode == ViewMode::Chat {
                                if app.composer_rect.contains(pos) {
                                    app.scroll_composer(3, u16::MAX);
                                } else {
                                    // The transcript is the default wheel target in Chat. This
                                    // also handles the first wheel event after restoring a
                                    // session, before a fresh draw has updated the hit rectangle.
                                    app.scroll_transcript_down(3);
                                }
                            } else if app.view_mode == ViewMode::Sessions {
                                app.session_picker.preview_scroll = app
                                    .session_picker
                                    .preview_scroll
                                    .saturating_add(3)
                                    .min(app.session_picker.preview_max_scroll);
                            }
                        }
                        _ => {}
                    }
                } else if let Event::Key(key) = te && key.kind == KeyEventKind::Press {
                    app.clear_composer_selection();
                    if app.view_mode == ViewMode::Chat
                        && (key.code == KeyCode::F(2)
                            || key.modifiers.contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT)
                                && matches!(key.code, KeyCode::Char('c' | 'C')))
                    {
                        if let Some(text) = app.transcript_selected_text.as_deref() {
                            let byte_count = text.len();
                            match copy_to_clipboard(terminal, text, &mut native_clipboard) {
                                Ok(()) => {
                                    app.request_status = Some(format!("Copied {byte_count} bytes"));
                                }
                                Err(err) => {
                                    app.request_status = Some(format!("Failed to copy: {err}"));
                                }
                            }
                        } else {
                            app.request_status =
                                Some("No transcript selection to copy".into());
                        }
                    } else if app.view_mode == ViewMode::Chat
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('c')
                    {
                        if app.streaming {
                            if let Some(task) = active_stream.take() {
                                task.abort();
                            }
                            let _ = ev_tx.send(ClientEvent::StreamCancelled);
                        }
                    } else {
                        handle_key(
                            &mut app,
                            key,
                            &client,
                            &ev_tx,
                            &actor,
                            &run_ids,
                            &mut active_stream,
                        )
                        .await;
                    }
                    if let Some(snap) = app.take_persist_snapshot() {
                        actor.save_async(snap);
                    }
                } else if let Event::Paste(text) = te
                    && app.view_mode == ViewMode::Chat
                {
                    app.insert_text(&text);
                }
                next_redraw = tokio::time::Instant::now();
            }
        }
    }
    if let Some(snap) = app.take_persist_snapshot() {
        actor.save_async(snap);
    }
    let report = actor.shutdown().await;
    Ok(report.failures)
}

fn open_sessions_view(app: &mut App, store: &SessionStore) {
    let current_id = app.session_meta.id.clone();
    app.session_picker.search_mode = false;
    app.session_picker.rename_mode = false;
    app.session_picker.confirm_delete = None;
    app.session_picker.confirm_resume = None;
    app.session_picker.status = None;
    app.session_picker
        .refresh_from_store(store, &app.workspace, Some(&current_id));
    app.view_mode = ViewMode::Sessions;
}

async fn flush_current_session(app: &mut App, actor: &PersistenceActor) {
    if let Some(snap) = app.take_persist_snapshot() {
        actor.save_async(snap);
    }
    let report = actor.flush().await;
    if !report.failures.is_empty() {
        app.transcript.push(TranscriptItem::System(format!(
            "Persistence warning: {}",
            report.failures.join("; ")
        )));
    }
}

async fn load_session_by_id(app: &mut App, actor: &PersistenceActor, id: &str) {
    if app.streaming {
        app.transcript.push(TranscriptItem::System(
            "Cannot switch sessions while streaming. Wait for the current reply to finish.".into(),
        ));
        return;
    }
    flush_current_session(app, actor).await;
    match actor.store().load_session(id) {
        Ok(saved) => {
            app.apply_loaded_session(saved, None);
            app.view_mode = ViewMode::Chat;
        }
        Err(err) => {
            let msg = format!("Failed to load session {}: {err}", truncate_id(id));
            if app.view_mode == ViewMode::Sessions {
                app.session_picker.status = Some(msg);
            } else {
                app.transcript.push(TranscriptItem::System(msg));
            }
        }
    }
}

/// Mirrors Codewhale's clipboard.rs fallback chain for copy:
/// tmux `load-buffer -w -` (works with tmux's default `allow-passthrough off`),
/// then Wayland `wl-copy`, native arboard (X11/Wayland), xclip, and finally
/// OSC 52. SSH sessions without forwarded X11 target the terminal client.
const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(2);

struct NativeClipboard {
    clipboard: Option<arboard::Clipboard>,
    init_attempted: bool,
    init_pending:
        Option<std::sync::mpsc::Receiver<Result<arboard::Clipboard, String>>>,
}

impl NativeClipboard {
    fn new() -> Self {
        Self {
            clipboard: None,
            init_attempted: false,
            init_pending: None,
        }
    }

    fn set_text(&mut self, text: &str) -> io::Result<()> {
        if self.clipboard.is_none() && !self.init_attempted {
            let rx = match self.init_pending.take() {
                Some(rx) => rx,
                None => {
                    let (tx, rx) = std::sync::mpsc::channel();
                    std::thread::Builder::new()
                        .name("mynet-tui-clipboard-init".into())
                        .spawn(move || {
                            let _ = tx.send(
                                arboard::Clipboard::new().map_err(|err| err.to_string()),
                            );
                        })
                        .map_err(|err| {
                            io::Error::other(format!("failed to start clipboard: {err}"))
                        })?;
                    rx
                }
            };
            match rx.recv_timeout(CLIPBOARD_TIMEOUT) {
                Ok(Ok(clipboard)) => {
                    self.clipboard = Some(clipboard);
                    self.init_attempted = true;
                }
                Ok(Err(err)) => {
                    self.init_attempted = true;
                    return Err(io::Error::other(format!(
                        "native clipboard unavailable: {err}"
                    )));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    self.init_pending = Some(rx);
                    return Err(io::Error::other(format!(
                        "native clipboard initialization timed out after {CLIPBOARD_TIMEOUT:?}"
                    )));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.init_attempted = true;
                    return Err(io::Error::other("native clipboard initialization stopped"));
                }
            }
        }

        self.clipboard
            .as_mut()
            .ok_or_else(|| io::Error::other("native clipboard unavailable"))?
            .set_text(text.to_string())
            .map_err(|err| io::Error::other(format!("native clipboard unavailable: {err}")))
    }
}

fn copy_to_clipboard(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    text: &str,
    native_clipboard: &mut NativeClipboard,
) -> io::Result<()> {
    let in_tmux = std::env::var_os("TMUX").is_some_and(|value| !value.is_empty());
    if terminal_client_only() {
        if in_tmux && write_text_to_child("tmux", &["load-buffer", "-w", "-"], text).is_ok() {
            return Ok(());
        }
        return write_osc52(terminal, text);
    }
    if in_tmux && write_text_to_child("tmux", &["load-buffer", "-w", "-"], text).is_ok() {
        return Ok(());
    }
    if cfg!(target_os = "linux")
        && std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        && write_text_to_child("wl-copy", &["--type", "text/plain;charset=utf-8"], text).is_ok()
    {
        return Ok(());
    }
    if native_clipboard.set_text(text).is_ok() {
        return Ok(());
    }
    // xclip fallback: works whenever DISPLAY is set (including XWayland),
    // even if the arboard wayland-data-control backend cannot connect.
    if write_text_to_child("xclip", &["-selection", "clipboard"], text).is_ok() {
        return Ok(());
    }
    write_osc52(terminal, text)
}

fn terminal_client_only() -> bool {
    let in_ssh_session = ["SSH_CLIENT", "SSH_CONNECTION", "SSH_TTY"]
        .into_iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
    terminal_client_only_for(in_ssh_session, std::env::var("DISPLAY").ok().as_deref())
}

fn terminal_client_only_for(in_ssh_session: bool, display: Option<&str>) -> bool {
    in_ssh_session
        && !display.is_some_and(|value| {
            ["localhost:", "127.0.0.1:", "[::1]:", "::1:"]
                .iter()
                .any(|prefix| value.starts_with(prefix))
        })
}

fn write_osc52(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    text: &str,
) -> io::Result<()> {
    execute!(terminal.backend_mut(), Print(osc52_sequence(text)?))
}

fn osc52_sequence(text: &str) -> io::Result<String> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    Ok(format!("\x1b]52;c;{encoded}\x07"))
}

fn write_text_to_child(program: &str, args: &[&str], text: &str) -> io::Result<()> {
    use std::process::{Command, Stdio};
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| io::Error::other(format!("failed to run {program}: {err}")))?;
    let Some(mut stdin) = child.stdin.take() else {
        stop_child(&mut child);
        return Err(io::Error::other("clipboard child stdin unavailable"));
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let data = text.as_bytes().to_vec();
    if let Err(err) = std::thread::Builder::new()
        .name("mynet-tui-clipboard-input".into())
        .spawn(move || {
            use std::io::Write as _;
            let result = stdin.write_all(&data).and_then(|_| stdin.flush());
            let _ = tx.send(result);
        })
    {
        stop_child(&mut child);
        return Err(io::Error::other(format!(
            "failed to start clipboard input writer: {err}"
        )));
    }
    let write_result = rx.recv_timeout(CLIPBOARD_TIMEOUT).map_err(|_| {
        io::Error::other(format!(
            "{program} did not accept input within {CLIPBOARD_TIMEOUT:?}"
        ))
    });
    match write_result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            stop_child(&mut child);
            return Err(err);
        }
        Err(err) => {
            stop_child(&mut child);
            return Err(err);
        }
    }
    // Clipboard owners such as wl-copy stay alive to serve later paste
    // requests. Treat a fully-written pipe as success instead of killing
    // the owner merely because it has not exited.
    match child.try_wait() {
        Ok(Some(status)) if status.success() => Ok(()),
        Ok(Some(status)) => Err(io::Error::other(format!("{program} exited with {status}"))),
        Ok(None) => Ok(()),
        Err(err) => {
            stop_child(&mut child);
            Err(io::Error::other(format!(
                "failed to wait for {program}: {err}"
            )))
        }
    }
}

fn stop_child(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

async fn handle_key(
    app: &mut App,
    key: crossterm::event::KeyEvent,
    client: &MynetClient,
    ev_tx: &mpsc::UnboundedSender<ClientEvent>,
    actor: &PersistenceActor,
    run_ids: &RunIdRegistry,
    active_stream: &mut Option<tokio::task::JoinHandle<()>>,
) {
    if app.view_mode == ViewMode::Sessions {
        handle_sessions_key(app, key, actor).await;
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
            KeyCode::Char('p') => {
                app.net_notice = Some("Pulling subscriptions...".to_string());
                let c = client.clone();
                let tx = ev_tx.clone();
                tokio::spawn(async move {
                    let msg = c.pull_subscription_to_local("").await;
                    let _ = tx.send(ClientEvent::PullNetFinished(msg));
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
                    handle_slash(app, cmd.name, client, ev_tx, actor).await;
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
                handle_slash(app, &text, client, ev_tx, actor).await;
                return;
            }
            app.record_user_message(text);
            if let Some(snap) = app.take_persist_snapshot() {
                actor.save_async(snap);
            }

            let c = client.clone();
            let model = app.model.clone();
            let msgs = app.messages.clone();
            let tx = ev_tx.clone();
            let run_ids = Arc::clone(run_ids);
            *active_stream = Some(tokio::spawn(async move {
                c.stream_chat(model, msgs, tx, run_ids).await;
            }));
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
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => app.insert_char(c),
        _ => {}
    }
}

async fn handle_sessions_key(
    app: &mut App,
    key: crossterm::event::KeyEvent,
    actor: &PersistenceActor,
) {
    let store = actor.store().clone();
    let workspace = app.workspace.clone();

    if app.session_picker.search_mode {
        match key.code {
            KeyCode::Enter => {
                app.session_picker.search_mode = false;
                app.session_picker.status = if app.session_picker.search_input.is_empty() {
                    None
                } else {
                    Some(format!("Filter: '{}'", app.session_picker.search_input))
                };
            }
            KeyCode::Esc => {
                app.session_picker.search_mode = false;
                app.session_picker.search_input.clear();
                app.session_picker.apply_filter(&workspace, None);
                app.session_picker.refresh_preview(&store);
                app.session_picker.status = Some("Search cleared".into());
            }
            KeyCode::Backspace => {
                app.session_picker.search_input.pop();
                app.session_picker.apply_filter(&workspace, None);
                app.session_picker.refresh_preview(&store);
            }
            KeyCode::Char(c) if !c.is_control() => {
                app.session_picker.search_input.push(c);
                app.session_picker.apply_filter(&workspace, None);
                app.session_picker.refresh_preview(&store);
            }
            _ => {}
        }
        return;
    }

    if app.session_picker.rename_mode {
        match key.code {
            KeyCode::Esc => {
                app.session_picker.rename_mode = false;
                app.session_picker.rename_input.clear();
                app.session_picker.status = Some("Rename cancelled".into());
            }
            KeyCode::Backspace => {
                app.session_picker.rename_input.pop();
            }
            KeyCode::Char(c) if !c.is_control() => {
                app.session_picker.rename_input.push(c);
            }
            KeyCode::Enter => {
                let new_title = app.session_picker.rename_input.trim().to_string();
                app.session_picker.rename_mode = false;
                app.session_picker.rename_input.clear();
                let Some(id) = app.session_picker.selected_meta().map(|m| m.id.clone()) else {
                    return;
                };
                if id == app.session_meta.id {
                    flush_current_session(app, actor).await;
                }
                match store.rename_session(&id, &new_title) {
                    Ok(updated) => {
                        if id == app.session_meta.id {
                            app.session_meta.title = updated.title.clone();
                            app.session_meta.title_is_custom = true;
                        }
                        app.session_picker
                            .refresh_from_store(&store, &workspace, Some(&id));
                        app.session_picker.status = Some(format!(
                            "Renamed {} -> \"{}\"",
                            truncate_id(&id),
                            updated.title
                        ));
                    }
                    Err(err) => {
                        app.session_picker.status = Some(format!("Rename failed: {err}"));
                    }
                }
            }
            _ => {}
        }
        return;
    }

    if let Some(target_id) = app.session_picker.confirm_delete.clone() {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                app.session_picker.confirm_delete = None;
                let still_selected = app
                    .session_picker
                    .selected_meta()
                    .is_some_and(|m| m.id == target_id);
                if !still_selected {
                    app.session_picker.status = Some("Delete cancelled".into());
                    return;
                }
                if target_id == app.session_meta.id {
                    app.session_picker.status =
                        Some("Cannot delete the currently active session".into());
                    return;
                }
                actor.cancel_pending(&target_id);
                match store.delete_session(&target_id) {
                    Ok(()) => {
                        app.session_picker.preview_cache.remove(&target_id);
                        app.session_picker
                            .refresh_from_store(&store, &workspace, None);
                        app.session_picker.status =
                            Some(format!("Deleted session {}", truncate_id(&target_id)));
                    }
                    Err(err) => {
                        app.session_picker.status = Some(format!("Delete failed: {err}"));
                    }
                }
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                app.session_picker.confirm_delete = None;
                app.session_picker.status = Some("Delete cancelled".into());
            }
            _ => {}
        }
        return;
    }

    if let Some(target) = app.session_picker.confirm_resume.clone() {
        match key.code {
            KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                app.session_picker.confirm_resume = None;
                load_session_by_id(app, actor, &target.id).await;
            }
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                app.session_picker.confirm_resume = None;
                app.session_picker.status = Some("Resume cancelled".into());
            }
            _ => {}
        }
        return;
    }

    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => {
            app.view_mode = ViewMode::Chat;
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if !app.session_picker.filtered.is_empty() {
                app.session_picker.selected = app.session_picker.selected.saturating_sub(1);
                app.session_picker.refresh_preview(&store);
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if !app.session_picker.filtered.is_empty() {
                let last = app.session_picker.filtered.len() - 1;
                app.session_picker.selected = (app.session_picker.selected + 1).min(last);
                app.session_picker.refresh_preview(&store);
            }
        }
        KeyCode::PageUp => {
            app.session_picker.preview_scroll = app.session_picker.preview_scroll.saturating_sub(5);
        }
        KeyCode::PageDown => {
            app.session_picker.preview_scroll = app
                .session_picker
                .preview_scroll
                .saturating_add(5)
                .min(app.session_picker.preview_max_scroll);
        }
        KeyCode::Enter => {
            let Some(meta) = app.session_picker.selected_meta().cloned() else {
                app.session_picker.status = Some("No session selected".into());
                return;
            };
            if meta.id == app.session_meta.id {
                app.view_mode = ViewMode::Chat;
                return;
            }
            if app.session_has_content {
                app.session_picker.confirm_resume = Some(meta);
            } else {
                load_session_by_id(app, actor, &meta.id).await;
            }
        }
        KeyCode::Char('/') => {
            app.session_picker.search_mode = true;
            app.session_picker.search_input.clear();
            app.session_picker.status = Some("Search title, id, model, or workspace".into());
        }
        KeyCode::Char('s') | KeyCode::Char('S') => {
            app.session_picker.sort_mode = app.session_picker.sort_mode.next();
            app.session_picker.apply_filter(&workspace, None);
            app.session_picker.refresh_preview(&store);
            app.session_picker.status =
                Some(format!("Sort: {}", app.session_picker.sort_mode.label()));
        }
        KeyCode::Char('a') | KeyCode::Char('A') => {
            app.session_picker.show_all_workspaces = !app.session_picker.show_all_workspaces;
            app.session_picker.apply_filter(&workspace, None);
            app.session_picker.refresh_preview(&store);
            app.session_picker.status = Some(if app.session_picker.show_all_workspaces {
                "Showing sessions from all workspaces".into()
            } else {
                "Showing sessions for current workspace".into()
            });
        }
        KeyCode::Char('r') | KeyCode::Char('R') => {
            if let Some(title) = app.session_picker.selected_meta().map(|m| m.title.clone()) {
                app.session_picker.rename_mode = true;
                app.session_picker.rename_input = title;
                app.session_picker.status = None;
            }
        }
        KeyCode::Char('e') | KeyCode::Char('E') => {
            let Some(meta) = app.session_picker.selected_meta().cloned() else {
                return;
            };
            if meta.id == app.session_meta.id {
                flush_current_session(app, actor).await;
            }
            let next_archived = !meta.archived;
            match store.set_archived(&meta.id, next_archived) {
                Ok(_) => {
                    if meta.id == app.session_meta.id {
                        app.session_meta.archived = next_archived;
                    }
                    app.session_picker
                        .refresh_from_store(&store, &workspace, Some(&meta.id));
                    app.session_picker.status = Some(if next_archived {
                        format!("Archived {}", truncate_id(&meta.id))
                    } else {
                        format!("Restored {}", truncate_id(&meta.id))
                    });
                }
                Err(err) => {
                    app.session_picker.status = Some(format!("Archive failed: {err}"));
                }
            }
        }
        KeyCode::Char('x') | KeyCode::Char('X') => {
            app.session_picker.show_archived = !app.session_picker.show_archived;
            app.session_picker.apply_filter(&workspace, None);
            app.session_picker.refresh_preview(&store);
            app.session_picker.status = Some(if app.session_picker.show_archived {
                "Showing archived sessions".into()
            } else {
                "Hiding archived sessions".into()
            });
        }
        KeyCode::Char('d') | KeyCode::Char('D') => {
            let Some(meta) = app.session_picker.selected_meta().cloned() else {
                return;
            };
            if meta.id == app.session_meta.id {
                app.session_picker.status =
                    Some("Cannot delete the currently active session".into());
                return;
            }
            app.session_picker.confirm_delete = Some(meta.id);
            app.session_picker.status = Some("Delete selected session? (y/n)".into());
        }
        _ => {}
    }
}

async fn handle_slash(
    app: &mut App,
    cmd: &str,
    client: &MynetClient,
    ev_tx: &mpsc::UnboundedSender<ClientEvent>,
    actor: &PersistenceActor,
) {
    let mut parts = cmd.splitn(2, ' ');
    let head = parts.next().unwrap_or("");
    let _arg = parts.next().unwrap_or("").trim();

    match head {
        "/quit" | "/exit" => {
            app.should_quit = true;
        }
        "/new" => {
            if app.streaming {
                app.transcript.push(TranscriptItem::System(
                    "Cannot start a new session while streaming.".into(),
                ));
                return;
            }
            let had_content = app.session_has_content;
            let prev_id = app.session_meta.id.clone();
            flush_current_session(app, actor).await;
            let notice = if had_content {
                format!(
                    "Saved session {} and started a new conversation.",
                    truncate_id(&prev_id)
                )
            } else {
                "Started a new conversation.".to_string()
            };
            app.reset_to_new_session(&notice);
        }
        "/sessions" => {
            if app.streaming {
                app.transcript.push(TranscriptItem::System(
                    "Cannot browse sessions while streaming.".into(),
                ));
                return;
            }
            flush_current_session(app, actor).await;
            open_sessions_view(app, actor.store());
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
        "/help" => {
            app.transcript.push(TranscriptItem::System(
                "Commands: /help, /sessions, /new, /agents, /net, /config, /channels, /reload, /quit".into()
            ));
        }
        _ => {
            app.transcript
                .push(TranscriptItem::System(format!("Unknown command: {head}")));
        }
    }
    app.auto_scroll = true;
}

#[cfg(test)]
mod tests {
    use super::{osc52_sequence, terminal_client_only_for, write_text_to_child};

    #[test]
    fn ssh_copy_targets_terminal_unless_x11_is_forwarded() {
        assert!(!terminal_client_only_for(false, None));
        assert!(terminal_client_only_for(true, None));
        assert!(terminal_client_only_for(true, Some(":0")));
        assert!(!terminal_client_only_for(true, Some("localhost:10.0")));
        assert!(!terminal_client_only_for(true, Some("127.0.0.1:10.0")));
    }
    #[test]
    fn osc52_copy_encodes_large_selections() {
        assert_eq!(
            osc52_sequence("hello").unwrap(),
            "\x1b]52;c;aGVsbG8=\x07"
        );
        assert!(osc52_sequence(&"x".repeat(8 * 1024 * 1024)).is_ok());
    }

    #[test]
    fn clipboard_helper_accepts_large_payloads_without_waiting_for_owner_exit() {
        write_text_to_child("cat", &[], &"x".repeat(1024 * 1024)).unwrap();
    }
}
