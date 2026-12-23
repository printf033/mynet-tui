use crate::app::{App, TranscriptItem, ViewMode};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, List, ListItem, Padding, Paragraph, Row, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Table, Wrap,
};

const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

fn context_percent(context_tokens: u64, context_window_tokens: Option<u64>) -> String {
    match context_window_tokens.filter(|limit| *limit > 0) {
        Some(limit) => format!(
            "{:>3}% ",
            ((context_tokens as u128 * 100 / limit as u128).min(100)) as u8
        ),
        None => "--% ".to_string(),
    }
}

fn tool_label(agent_id: &str, name: &str) -> String {
    if agent_id.is_empty() || agent_id == "default" {
        name.to_string()
    } else {
        format!("{agent_id}/{name}")
    }
}

pub fn render(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Header
            Constraint::Min(5),    // Transcript
            Constraint::Length(4), // Composer
            Constraint::Length(1), // Footer hints
        ])
        .split(area);

    render_header(frame, app, chunks[0]);
    match app.view_mode {
        ViewMode::Chat => {
            render_transcript(frame, app, chunks[1]);
            render_composer(frame, app, chunks[2]);
            render_footer(frame, app, chunks[3]);
            render_command_popup(frame, app, chunks[2]);
        }
        ViewMode::Network => {
            let net_area = Rect::new(
                chunks[1].x,
                chunks[1].y,
                chunks[1].width,
                chunks[1].height + chunks[2].height,
            );
            render_network(frame, app, net_area);
            render_footer(frame, app, chunks[3]);
        }
        ViewMode::Config => {
            let cfg_area = Rect::new(
                chunks[1].x,
                chunks[1].y,
                chunks[1].width,
                chunks[1].height + chunks[2].height,
            );
            render_config(frame, app, cfg_area);
            render_footer(frame, app, chunks[3]);
        }
        ViewMode::Channels => {
            let ch_area = Rect::new(
                chunks[1].x,
                chunks[1].y,
                chunks[1].width,
                chunks[1].height + chunks[2].height,
            );
            render_channels(frame, app, ch_area);
            render_footer(frame, app, chunks[3]);
        }
        ViewMode::Sessions => {
            let sessions_area = Rect::new(
                chunks[1].x,
                chunks[1].y,
                chunks[1].width,
                chunks[1].height + chunks[2].height,
            );
            render_sessions(frame, app, sessions_area);
            render_footer(frame, app, chunks[3]);
        }
    }
}

fn render_header(frame: &mut Frame, app: &App, area: Rect) {
    let status = if app.streaming {
        let sp = SPINNER[app.spinner_tick % SPINNER.len()];
        let elapsed = app
            .streaming_started_at
            .map(|started| started.elapsed())
            .unwrap_or_default();
        let connection = app.request_status.as_deref().unwrap_or("Connecting");
        Span::styled(
            format!(
                " {sp} Working {} · {connection} ",
                crate::client::format_elapsed(elapsed)
            ),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
    } else if let Some(request_status) = app.request_status.as_deref() {
        let color = if request_status.starts_with("Failed") {
            Color::Red
        } else {
            Color::Green
        };
        Span::styled(format!(" ● {request_status} "), Style::default().fg(color))
    } else {
        Span::styled(" ● ready ", Style::default().fg(Color::Green))
    };

    let line = Line::from(vec![
        Span::raw(" "),
        Span::styled(
            if app.model.is_empty() {
                "model: not configured"
            } else {
                app.model.as_str()
            },
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" │ agents: "),
        Span::styled(
            app.agents.len().to_string(),
            Style::default().fg(Color::Magenta),
        ),
        Span::raw(" │ conns: "),
        Span::styled(
            app.net.connections.len().to_string(),
            Style::default().fg(Color::Blue),
        ),
        Span::raw(" │ ctx: "),
        Span::styled(
            context_percent(app.context_tokens, app.context_window_tokens),
            Style::default().fg(Color::Cyan),
        ),
        Span::raw(" │ tokens: "),
        Span::styled(
            app.total_usage.total_tokens.to_string(),
            Style::default().fg(Color::Gray),
        ),
        Span::raw(" │"),
        status,
    ]);

    let header = Paragraph::new(line).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray)),
    );
    frame.render_widget(header, area);
}

fn parse_inline_markdown(line: &str, base_style: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut rest = line;

    fn nearest_marker(text: &str) -> Option<(usize, &'static str)> {
        let mut result: Option<(usize, &'static str)> = None;
        for marker in ["**", "__", "~~", "`", "*", "_"] {
            if let Some(pos) = text.find(marker) {
                let replace = match result {
                    None => true,
                    Some((best_pos, best_marker)) => {
                        pos < best_pos || (pos == best_pos && marker.len() > best_marker.len())
                    }
                };
                if replace {
                    result = Some((pos, marker));
                }
            }
        }
        result
    }

    while !rest.is_empty() {
        let Some((pos, marker)) = nearest_marker(rest) else {
            spans.push(Span::styled(rest.to_string(), base_style));
            break;
        };
        if pos > 0 {
            spans.push(Span::styled(rest[..pos].to_string(), base_style));
        }

        let after = &rest[pos + marker.len()..];
        if let Some(end) = after.find(marker) {
            let style = match marker {
                "**" | "__" => base_style.fg(Color::White).add_modifier(Modifier::BOLD),
                "`" => base_style.fg(Color::Yellow),
                "*" | "_" => base_style.fg(Color::Gray).add_modifier(Modifier::ITALIC),
                "~~" => base_style
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::CROSSED_OUT),
                _ => base_style,
            };
            spans.push(Span::styled(after[..end].to_string(), style));
            rest = &after[end + marker.len()..];
        } else {
            // Streaming text may end in the middle of a markdown token.
            // Keep the text visible without leaking an unmatched delimiter.
            spans.push(Span::styled(after.to_string(), base_style));
            rest = "";
        }
    }
    spans
}

fn render_markdown_lines(content: &str) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut in_code_block = false;
    for raw in content.lines() {
        let trimmed = raw.trim_start();
        if trimmed.starts_with("```") {
            in_code_block = !in_code_block;
            continue;
        }
        if in_code_block {
            out.push(Line::from(vec![
                Span::raw("    ".to_string()),
                Span::styled(raw.to_string(), Style::default().fg(Color::Yellow)),
            ]));
            continue;
        }
        if trimmed.is_empty() {
            out.push(Line::raw(""));
            continue;
        }
        if trimmed.starts_with("---") || trimmed.starts_with("***") || trimmed.starts_with("___") {
            out.push(Line::from(Span::styled(
                "  ─────────────────────────────────────",
                Style::default().fg(Color::DarkGray),
            )));
            continue;
        }
        if let Some(heading) = trimmed
            .strip_prefix("### ")
            .or_else(|| trimmed.strip_prefix("## "))
            .or_else(|| trimmed.strip_prefix("# "))
        {
            out.push(Line::from(vec![
                Span::raw("  ".to_string()),
                Span::styled(
                    heading.to_string(),
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
            continue;
        }
        if let Some(quote) = trimmed.strip_prefix("> ") {
            let mut spans = vec![Span::styled(
                "  │ ",
                Style::default()
                    .fg(Color::Blue)
                    .add_modifier(Modifier::BOLD),
            )];
            spans.extend(parse_inline_markdown(
                quote,
                Style::default().fg(Color::Gray),
            ));
            out.push(Line::from(spans));
            continue;
        }

        let bullet = ["- ", "* ", "+ "]
            .iter()
            .find_map(|prefix| trimmed.strip_prefix(prefix))
            .or_else(|| {
                let dot = trimmed.find(". ");
                dot.and_then(|dot| {
                    let (number, rest) = trimmed.split_at(dot);
                    if !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()) {
                        rest.strip_prefix(". ")
                    } else {
                        None
                    }
                })
            });
        if let Some(text) = bullet {
            let mut spans = vec![Span::styled(
                "  • ",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )];
            spans.extend(parse_inline_markdown(text, Style::default()));
            out.push(Line::from(spans));
            continue;
        }

        let mut spans = vec![Span::raw("  ".to_string())];
        spans.extend(parse_inline_markdown(raw, Style::default()));
        out.push(Line::from(spans));
    }
    out
}

fn render_transcript(frame: &mut Frame, app: &mut App, area: Rect) {
    app.transcript_rect = area;
    app.tool_output_hit_rects.clear();
    let inner_width = area.width.saturating_sub(3).max(1);
    let inner_height = area.height.saturating_sub(2);
    app.transcript_text_rect = Rect::new(area.x + 1, area.y + 1, inner_width, inner_height);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut output_ranges: Vec<(usize, usize, usize)> = Vec::new();

    for (item_idx, item) in app.transcript.iter().enumerate() {
        match item {
            TranscriptItem::User(text) => {
                for (i, l) in text.lines().enumerate() {
                    let prefix = if i == 0 { "› " } else { "  " };
                    lines.push(Line::from(vec![
                        Span::styled(
                            prefix,
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            l.to_string(),
                            Style::default()
                                .fg(Color::White)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]));
                }
                lines.push(Line::raw(""));
            }
            TranscriptItem::Assistant {
                reasoning,
                content,
                reasoning_complete,
                reasoning_duration_secs,
            } => {
                if !reasoning.is_empty() {
                    let label = if *reasoning_complete {
                        match reasoning_duration_secs {
                            Some(duration) if *duration >= 1.0 => format!(
                                "Thought for {:.1}s",
                                duration
                            ),
                            _ => "Thought".to_string(),
                        }
                    } else {
                        format!(
                            "Thinking… {}",
                            SPINNER[app.spinner_tick % SPINNER.len()]
                        )
                    };
                    lines.push(Line::from(vec![
                        Span::styled(
                            "  … ",
                            Style::default()
                                .fg(Color::Gray)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            label,
                            Style::default()
                                .fg(Color::Gray)
                                .add_modifier(Modifier::ITALIC),
                        ),
                    ]));
                    for line in render_markdown_lines(reasoning) {
                        let mut spans = vec![Span::styled(
                            "  ╎ ",
                            Style::default().fg(Color::DarkGray),
                        )];
                        spans.extend(line.spans);
                        lines.push(Line::from(spans));
                    }
                }
                lines.extend(render_markdown_lines(content));
                lines.push(Line::raw(""));
            }
            TranscriptItem::Tool {
                agent_id,
                name,
                args: _,
                output,
                ok,
                finished,
                ..
            } => {
                let badge = if !*finished {
                    Span::styled(" [running]", Style::default().fg(Color::Yellow))
                } else if *ok {
                    Span::styled(" [ok]", Style::default().fg(Color::Green))
                } else {
                    Span::styled(" [err]", Style::default().fg(Color::Red))
                };
                lines.push(Line::from(vec![
                    Span::styled("  ⚙ ", Style::default().fg(Color::Magenta)),
                    Span::styled(
                        tool_label(agent_id, name),
                        Style::default()
                            .fg(Color::Magenta)
                            .add_modifier(Modifier::BOLD),
                    ),
                    badge,
                ]));
                if !output.is_empty() {
                    let output_lines: Vec<&str> = output.lines().collect();
                    let expanded = app.expanded_tool_outputs.contains(&item_idx);
                    let visible = if expanded {
                        output_lines.len()
                    } else {
                        output_lines.len().min(2)
                    };
                    let output_start = lines.len();
                    for line in output_lines.iter().take(visible) {
                        let color = if !*finished || !*ok {
                            Color::Red
                        } else {
                            Color::Gray
                        };
                        lines.push(Line::from(Span::styled(
                            format!("    {line}"),
                            Style::default().fg(color),
                        )));
                    }
                    if output_lines.len() > 2 {
                        let hint = if expanded {
                            "    [click to collapse]".to_string()
                        } else {
                            format!(
                                "    ... {} more lines (click to expand)",
                                output_lines.len() - 2
                            )
                        };
                        lines.push(Line::from(Span::styled(
                            hint,
                            Style::default().fg(Color::DarkGray),
                        )));
                    }
                    output_ranges.push((item_idx, output_start, lines.len()));
                }
                lines.push(Line::raw(""));
            }
            TranscriptItem::System(msg) => {
                lines.push(Line::from(Span::styled(
                    format!("  • {msg}"),
                    Style::default().fg(Color::Yellow),
                )));
                lines.push(Line::raw(""));
            }
        }
    }

    let mut visual_offsets = Vec::with_capacity(lines.len() + 1);
    let mut visual_line_count = 0usize;
    for line in &lines {
        visual_offsets.push(visual_line_count);
        let line_width = line
            .spans
            .iter()
            .map(|span| unicode_width::UnicodeWidthStr::width(span.content.as_ref()))
            .sum::<usize>();
        visual_line_count += line_width.max(1).div_ceil(inner_width as usize);
    }
    visual_offsets.push(visual_line_count);
    let para = Paragraph::new(lines)
        .block(
            Block::default()
                .title(" Transcript ")
                .borders(Borders::ALL)
                .padding(Padding::right(1))
                .border_style(Style::default().fg(Color::DarkGray)),
        )
        .wrap(Wrap { trim: false });
    let total_visual_lines = visual_line_count;
    let total_lines = total_visual_lines.min(u16::MAX as usize) as u16;
    let max_scroll = total_lines.saturating_sub(inner_height);
    app.transcript_max_scroll = max_scroll;
    if app.auto_scroll {
        app.scroll_offset = max_scroll;
    } else {
        app.scroll_offset = app.scroll_offset.min(max_scroll);
    }
    if app.scroll_offset == max_scroll {
        app.auto_scroll = true;
    }

    let scroll = app.scroll_offset;
    for (idx, start, end) in output_ranges {
        let start = visual_offsets[start].min(u16::MAX as usize) as u16;
        let end = visual_offsets[end].min(u16::MAX as usize) as u16;
        if end <= scroll {
            continue;
        }
        let top = start.saturating_sub(scroll);
        let bottom = end.saturating_sub(scroll).min(inner_height);
        if bottom > top && top < inner_height {
            app.tool_output_hit_rects.push((
                idx,
                Rect::new(area.x + 1, area.y + 1 + top, inner_width, bottom - top),
            ));
        }
    }
    frame.render_widget(para.scroll((scroll, 0)), area);
    app.transcript_visible_cells = (0..inner_height)
        .map(|row| {
            let mut cells = Vec::with_capacity(inner_width as usize);
            let mut continuation_cells = 0;
            for column in 0..inner_width {
                if continuation_cells > 0 {
                    cells.push(String::new());
                    continuation_cells -= 1;
                    continue;
                }
                let symbol = frame.buffer_mut()[(
                    app.transcript_text_rect.x + column,
                    app.transcript_text_rect.y + row,
                )]
                    .symbol()
                    .to_string();
                continuation_cells =
                    unicode_width::UnicodeWidthStr::width(symbol.as_str()).saturating_sub(1);
                cells.push(symbol);
            }
            cells
        })
        .collect();
    if area.width >= 4 && inner_height > 0 {
        let scrollbar_area = Rect::new(area.x + area.width - 2, area.y + 1, 1, inner_height);
        app.transcript_scrollbar_rect = scrollbar_area;
        if total_lines > inner_height {
            let scroll_range = usize::from(max_scroll);
            let mut state = ScrollbarState::new(scroll_range.saturating_add(1))
                .position(scroll as usize)
                .viewport_content_length(inner_height as usize);
            frame.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight)
                    .begin_symbol(None)
                    .end_symbol(None)
                    .track_symbol(Some("│"))
                    .thumb_symbol("┃")
                    .track_style(Style::default().fg(Color::DarkGray))
                    .thumb_style(Style::default().fg(Color::Cyan)),
                scrollbar_area,
                &mut state,
            );
        }
    } else {
        app.transcript_scrollbar_rect = Rect::default();
    }

    if !app.auto_scroll && area.width >= 12 && area.height >= 3 {
        let button_width = 10;
        let button_area = Rect::new(
            area.x + area.width - button_width - 2,
            area.y + area.height - 2,
            button_width,
            1,
        );
        app.transcript_bottom_button_rect = button_area;
        frame.render_widget(
            Paragraph::new(" ↓ Bottom ").style(
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            button_area,
        );
    } else {
        app.transcript_bottom_button_rect = Rect::default();
    }

    if let Some((anchor, head)) = app.transcript_selection {
        let (start, end) = if (anchor.row, anchor.column) <= (head.row, head.column) {
            (anchor, head)
        } else {
            (head, anchor)
        };
        for row in start.row..=end.row {
            if row >= inner_height {
                continue;
            }
            let (from, to) = if start.row == end.row {
                (start.column, end.column)
            } else if row == start.row {
                (start.column, inner_width.saturating_sub(1))
            } else if row == end.row {
                (0, end.column)
            } else {
                (0, inner_width.saturating_sub(1))
            };
            for column in from..=to.min(inner_width.saturating_sub(1)) {
                let position = ratatui::layout::Position::new(
                    app.transcript_text_rect.x + column,
                    app.transcript_text_rect.y + row,
                );
                if !app.transcript_bottom_button_rect.contains(position) {
                    frame.buffer_mut()[(position.x, position.y)].set_bg(Color::Blue);
                }
            }
        }
    }
}

fn render_sessions(frame: &mut Frame, app: &mut App, area: Rect) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(4), Constraint::Length(3)])
        .split(area);
    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(38), Constraint::Percentage(62)])
        .split(rows[0]);
    let picker = &mut app.session_picker;
    let list_height = panes[0].height.saturating_sub(2) as usize;
    let visible_sessions = (list_height / 2).max(1);
    if picker.selected < picker.list_scroll {
        picker.list_scroll = picker.selected;
    } else if picker.selected >= picker.list_scroll + visible_sessions {
        picker.list_scroll = picker.selected + 1 - visible_sessions;
    }

    let now = crate::session::unix_now_secs();
    let items = picker
        .filtered
        .iter()
        .enumerate()
        .skip(picker.list_scroll)
        .take(visible_sessions)
        .map(|(index, meta)| {
            let selected = index == picker.selected;
            let style = if selected {
                Style::default().fg(Color::Black).bg(Color::Cyan)
            } else {
                Style::default()
            };
            let title = crate::session::truncate_chars(
                &meta.title,
                panes[0].width.saturating_sub(4) as usize,
            );
            let detail = format!(
                "{} · {} msgs · {} tokens{}",
                crate::session::format_relative_age(meta.updated_at, now),
                meta.message_count,
                meta.total_tokens,
                if meta.archived { " · archived" } else { "" }
            );
            ListItem::new(vec![
                Line::from(Span::styled(title, style.add_modifier(Modifier::BOLD))),
                Line::from(Span::styled(detail, style)),
            ])
            .style(style)
        })
        .collect::<Vec<_>>();
    let list_title = format!(
        " Sessions ({}/{}) · {} ",
        picker.filtered.len(),
        picker.all_sessions.len(),
        picker.sort_mode.label()
    );
    frame.render_widget(
        List::new(items).block(
            Block::default()
                .title(list_title)
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan)),
        ),
        panes[0],
    );

    let mut preview_lines = Vec::new();
    if let Some(meta) = picker.selected_meta() {
        preview_lines.push(Line::from(Span::styled(
            meta.title.clone(),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )));
        preview_lines.push(Line::from(format!(
            "ID: {}  Model: {}",
            crate::session::truncate_id(&meta.id),
            meta.model
        )));
        preview_lines.push(Line::from(format!(
            "Workspace: {}  Updated: {}",
            crate::session::workspace_label(&meta.workspace),
            crate::session::format_relative_age(meta.updated_at, now)
        )));
        preview_lines.push(Line::raw(""));
        if let Some(saved) = &picker.current_preview {
            if !saved.transcript.is_empty() {
                for item in &saved.transcript {
                    match item {
                        TranscriptItem::User(text) => {
                            preview_lines.extend(render_markdown_lines(&format!("› {text}")));
                        }
                        TranscriptItem::Assistant { content, .. } => {
                            preview_lines.extend(render_markdown_lines(content));
                        }
                        TranscriptItem::Tool { name, output, .. } => {
                            preview_lines.push(Line::from(Span::styled(
                                format!("⚙ {name}"),
                                Style::default().fg(Color::Magenta),
                            )));
                            preview_lines.extend(render_markdown_lines(output));
                        }
                        TranscriptItem::System(text) => {
                            preview_lines.push(Line::from(Span::styled(
                                text.clone(),
                                Style::default().fg(Color::Yellow),
                            )));
                        }
                    }
                }
            } else {
                for message in &saved.messages {
                    preview_lines.push(Line::from(Span::styled(
                        format!("{}:", message.role),
                        Style::default()
                            .fg(Color::Magenta)
                            .add_modifier(Modifier::BOLD),
                    )));
                    preview_lines.extend(render_markdown_lines(&message.content));
                }
            }
        } else if let Some(error) = &picker.preview_error {
            preview_lines.push(Line::from(Span::styled(
                format!("Preview unavailable: {error}"),
                Style::default().fg(Color::Red),
            )));
        }
    } else if let Some(error) = &picker.load_error {
        preview_lines.push(Line::from(Span::styled(
            format!("Unable to load sessions: {error}"),
            Style::default().fg(Color::Red),
        )));
    } else {
        preview_lines.push(Line::raw("No sessions found."));
    }

    let preview_inner_width = panes[1].width.saturating_sub(2).max(1);
    let preview_inner_height = panes[1].height.saturating_sub(2);
    let preview = Paragraph::new(preview_lines)
        .block(
            Block::default()
                .title(" Preview ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray)),
        )
        .wrap(Wrap { trim: false });
    picker.preview_max_scroll = preview
        .line_count(preview_inner_width)
        .saturating_sub(preview_inner_height as usize)
        .min(u16::MAX as usize) as u16;
    picker.preview_scroll = picker.preview_scroll.min(picker.preview_max_scroll);
    frame.render_widget(preview.scroll((picker.preview_scroll, 0)), panes[1]);

    let controls = if picker.search_mode {
        format!("Search: {}_", picker.search_input)
    } else if picker.rename_mode {
        format!("Rename: {}_", picker.rename_input)
    } else if let Some(target) = &picker.confirm_resume {
        format!(
            "Resume '{}' and replace current session? Enter/y confirm, Esc cancel",
            target.title
        )
    } else if let Some(target) = &picker.confirm_delete {
        format!("Delete {}? y/n", crate::session::truncate_id(target))
    } else {
        picker.status.as_deref().unwrap_or(
            "j/k select · Enter resume · / search · r rename · e archive · d delete · s sort · a workspace · x archived · Esc back",
        ).to_string()
    };
    frame.render_widget(
        Paragraph::new(controls).block(Block::default().title(" Controls ").borders(Borders::ALL)),
        rows[1],
    );
}

fn wrap_composer_input(
    input: &str,
    cursor: usize,
    width: u16,
) -> (Vec<Line<'static>>, (usize, usize)) {
    let width = usize::from(width.max(1));
    let cursor = cursor.min(input.len());
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut row = 0usize;
    let mut column = 0usize;
    let mut cursor_position = None;

    for (byte_index, character) in input.char_indices() {
        if character == '\n' {
            if byte_index == cursor {
                cursor_position = Some((row, column));
            }
            lines.push(Line::raw(std::mem::take(&mut line)));
            row += 1;
            column = 0;
            continue;
        }

        let char_width = unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
        if char_width > 0 && column + char_width > width {
            lines.push(Line::raw(std::mem::take(&mut line)));
            row += 1;
            column = 0;
        }
        if byte_index == cursor {
            cursor_position = Some((row, column));
        }
        line.push(character);
        column += char_width;
    }

    if cursor == input.len() {
        cursor_position = Some((
            row,
            if column == width {
                column.saturating_sub(1)
            } else {
                column
            },
        ));
    }
    lines.push(Line::raw(line));
    (lines, cursor_position.unwrap_or((row, column)))
}

fn render_composer(frame: &mut Frame, app: &mut App, area: Rect) {
    app.composer_rect = area;
    let title = if app.streaming {
        let elapsed = app
            .streaming_started_at
            .map(|started| started.elapsed())
            .unwrap_or_default();
        format!(
            " Composer (Working · {}) ",
            crate::client::format_elapsed(elapsed)
        )
    } else {
        " Composer (Enter send, /help commands) ".to_string()
    };
    let inner_width = area.width.saturating_sub(2).max(1);
    let inner_height = area.height.saturating_sub(2).max(1);
    let (lines, (cursor_row, cursor_column)) =
        wrap_composer_input(&app.input, app.cursor, inner_width);
    let max_scroll = lines.len().saturating_sub(inner_height as usize);
    let max_scroll = max_scroll.min(u16::MAX as usize) as u16;
    if app.composer_follow_cursor {
        let cursor_row = cursor_row.min(u16::MAX as usize) as u16;
        if cursor_row < app.composer_scroll {
            app.composer_scroll = cursor_row;
        } else if cursor_row >= app.composer_scroll.saturating_add(inner_height) {
            app.composer_scroll = cursor_row
                .saturating_add(1)
                .saturating_sub(inner_height)
                .min(max_scroll);
        }
    } else {
        app.composer_scroll = app.composer_scroll.min(max_scroll);
    }
    let para = Paragraph::new(lines).block(
        Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(Style::default().fg(if app.streaming {
                Color::Yellow
            } else {
                Color::Cyan
            })),
    );
    frame.render_widget(para.scroll((app.composer_scroll, 0)), area);

    let cx = (area.x + 1 + cursor_column.min(u16::MAX as usize) as u16)
        .min(area.x + area.width.saturating_sub(2));
    let cy = (area.y + 1)
        .saturating_add((cursor_row as u16).saturating_sub(app.composer_scroll))
        .min(area.y + area.height.saturating_sub(2));
    frame.set_cursor_position((cx, cy));
}

fn format_bytes(b: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let fb = b as f64;
    if fb >= GB {
        format!("{:.2} GiB", fb / GB)
    } else if fb >= MB {
        format!("{:.2} MiB", fb / MB)
    } else if fb >= KB {
        format!("{:.1} KiB", fb / KB)
    } else {
        format!("{b} B")
    }
}

fn render_network(frame: &mut Frame, app: &App, area: Rect) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Traffic summary
            Constraint::Length(3), // Subscription Group Tabs (Throne-style)
            Constraint::Min(8),    // Group Nodes
            Constraint::Length(7), // Active Connections
        ])
        .split(area);

    let active_label = app
        .active_node
        .as_ref()
        .map(|(g, n)| format!("{g}/{n}"))
        .unwrap_or_else(|| "none".to_string());
    let notice_or_hint = app
        .net_notice
        .as_deref()
        .unwrap_or("←/→ Group  ↑/↓ Node  Enter Select  t Test  u Pull  Esc Back");

    let summary = Line::from(vec![
        Span::styled(" ↑ ", Style::default().fg(Color::Green)),
        Span::styled(
            format!("{}/s", format_bytes(app.net.up_rate)),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ↓ ", Style::default().fg(Color::Cyan)),
        Span::styled(
            format!("{}/s", format_bytes(app.net.down_rate)),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            " │ Rules:{} Conns:{} │ Active: {} │ {}",
            app.net.rules_count,
            app.net.connections.len(),
            active_label,
            notice_or_hint
        )),
    ]);
    let summary_box = Paragraph::new(summary).block(
        Block::default()
            .title(" Kernel Network (Throne) ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan)),
    );
    frame.render_widget(summary_box, rows[0]);

    // Group Tabs
    let mut tab_spans = Vec::new();
    if app.sub_groups.is_empty() {
        tab_spans.push(Span::styled(
            " No groups in ./local/ — press 'u' or run /pull_net ",
            Style::default().fg(Color::DarkGray),
        ));
    } else {
        for (idx, g) in app.sub_groups.iter().enumerate() {
            let label = format!(" {} ({}) ", g.name, g.nodes.len());
            if idx == app.selected_group {
                tab_spans.push(Span::styled(
                    label,
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ));
            } else {
                tab_spans.push(Span::styled(label, Style::default().fg(Color::Gray)));
            }
            tab_spans.push(Span::raw(" "));
        }
    }
    let tabs_box = Paragraph::new(Line::from(tab_spans)).block(
        Block::default()
            .title(" Groups (←/→ or Tab) ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Blue)),
    );
    frame.render_widget(tabs_box, rows[1]);

    // Nodes Table for selected group
    let (group_title, node_rows): (String, Vec<Row>) =
        if let Some(group) = app.sub_groups.get(app.selected_group) {
            let title = format!(" Nodes: {} [{}] ", group.name, group.source_file);
            let r = group
                .nodes
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let is_sel = i == app.selected_node;
                    let is_act = app
                        .active_node
                        .as_ref()
                        .is_some_and(|(ag, an)| ag == &group.name && an == &n.name);
                    let marker = match (is_sel, is_act) {
                        (true, true) => "▶ ●",
                        (true, false) => "▶  ",
                        (false, true) => "  ●",
                        (false, false) => "   ",
                    };
                    let style = if is_sel {
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD)
                    } else if is_act {
                        Style::default().fg(Color::Green)
                    } else {
                        Style::default()
                    };
                    let latency_cell = match n.latency_ms {
                        None => Cell::from("-").style(Style::default().fg(Color::DarkGray)),
                        Some(-2) => Cell::from("udp ok").style(Style::default().fg(Color::Green)),
                        Some(ms) if ms < 0 => {
                            Cell::from("timeout").style(Style::default().fg(Color::Red))
                        }
                        Some(ms) => {
                            let c = if ms < 200 {
                                Color::Green
                            } else if ms < 500 {
                                Color::Yellow
                            } else {
                                Color::Red
                            };
                            Cell::from(format!("{ms} ms")).style(Style::default().fg(c))
                        }
                    };
                    Row::new(vec![
                        Cell::from(marker),
                        Cell::from(n.name.as_str()),
                        Cell::from(n.kind.as_str()),
                        Cell::from(format!("{}:{}", n.server, n.port)),
                        latency_cell,
                    ])
                    .style(style)
                })
                .collect();
            (title, r)
        } else {
            (" Nodes ".to_string(), Vec::new())
        };

    let nodes_table = Table::new(
        node_rows,
        [
            Constraint::Length(4),
            Constraint::Percentage(38),
            Constraint::Percentage(14),
            Constraint::Percentage(32),
            Constraint::Percentage(12),
        ],
    )
    .header(
        Row::new(vec!["", "Node", "Type", "Server:Port", "Latency"]).style(
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
    )
    .block(
        Block::default()
            .title(group_title)
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray)),
    );
    let mut table_state = ratatui::widgets::TableState::default();
    if app
        .sub_groups
        .get(app.selected_group)
        .is_some_and(|g| !g.nodes.is_empty())
    {
        table_state.select(Some(app.selected_node));
    }
    frame.render_stateful_widget(nodes_table, rows[2], &mut table_state);

    let conn_rows: Vec<Row> = app
        .net
        .connections
        .iter()
        .map(|c| {
            Row::new(vec![
                Cell::from(c.id.as_str()),
                Cell::from(c.network.as_str()),
                Cell::from(c.target.as_str()),
                Cell::from(c.outbound.as_str()),
                Cell::from(format_bytes(c.upload)),
                Cell::from(format_bytes(c.download)),
            ])
        })
        .collect();
    let conns_table = Table::new(
        conn_rows,
        [
            Constraint::Length(8),
            Constraint::Length(6),
            Constraint::Percentage(38),
            Constraint::Percentage(20),
            Constraint::Length(12),
            Constraint::Length(12),
        ],
    )
    .header(
        Row::new(vec!["ID", "Net", "Target", "Outbound", "↑ Up", "↓ Down"]).style(
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
    )
    .block(
        Block::default()
            .title(" Active Connections ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray)),
    );
    frame.render_widget(conns_table, rows[3]);
}

fn render_config(frame: &mut Frame, app: &App, area: Rect) {
    let Some(doc) = &app.lua_config else {
        let p = Paragraph::new(
            "No config.lua found. Set MYNET_CONFIG=/path/to/config.lua or run from mynet root.",
        )
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Kernel Lua Config "),
        );
        frame.render_widget(p, area);
        return;
    };

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(5), Constraint::Length(3)])
        .split(area);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(28), Constraint::Percentage(72)])
        .split(rows[0]);

    let sec_items: Vec<ListItem> = doc
        .sections
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let style = if i == app.cfg_section {
                Style::default()
                    .fg(Color::Black)
                    .bg(if app.cfg_pane == 0 {
                        Color::Cyan
                    } else {
                        Color::DarkGray
                    })
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            ListItem::new(format!(" {} ({})", s.name, s.items.len())).style(style)
        })
        .collect();

    let sec_list = List::new(sec_items).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Sections ")
            .border_style(Style::default().fg(if app.cfg_pane == 0 {
                Color::Cyan
            } else {
                Color::DarkGray
            })),
    );
    frame.render_widget(sec_list, cols[0]);

    let mut item_rows: Vec<ListItem> = Vec::new();
    if let Some(sec) = doc.sections.get(app.cfg_section) {
        for (i, item) in sec.items.iter().enumerate() {
            let selected = i == app.cfg_item;
            let tag = if item.hot { "[热]" } else { "[启动]" };
            let val_str = if selected && let Some(buf) = &app.cfg_editing {
                format!("{buf}_")
            } else {
                item.value.clone()
            };
            let style = if selected {
                Style::default()
                    .fg(Color::Black)
                    .bg(if app.cfg_pane == 1 {
                        Color::Cyan
                    } else {
                        Color::DarkGray
                    })
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            item_rows
                .push(ListItem::new(format!(" {tag} {:<24} = {}", item.key, val_str)).style(style));
        }
    }

    let items_list = List::new(item_rows).block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!(" {} ", doc.path.display()))
            .border_style(Style::default().fg(if app.cfg_pane == 1 {
                Color::Cyan
            } else {
                Color::DarkGray
            })),
    );
    frame.render_widget(items_list, cols[1]);

    let status_text = app.cfg_status.as_deref().unwrap_or(
        "Tab/h/l: Pane | j/k: Move | Enter/Space: Toggle/Edit | s: Save | r: Save & Reload | Esc: Back",
    );
    let status = Paragraph::new(status_text)
        .block(Block::default().borders(Borders::ALL).title(" Controls "));
    frame.render_widget(status, rows[1]);
}

fn render_footer(frame: &mut Frame, app: &App, area: Rect) {
    let copy_hint = "Click+drag to select/copy";
    if !app.net.online {
        let text = format!(
            " ⚠ 内核未连接 ({}) │ {copy_hint} │ PgUp/PgDn scroll │ Ctrl+C quit",
            app.clash_url,
        );
        let footer = Paragraph::new(Span::styled(
            text,
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ));
        frame.render_widget(footer, area);
    } else {
        let text = format!(
            " API: {} │ {copy_hint} │ PgUp/PgDn scroll │ Ctrl+C quit",
            app.clash_url,
        );
        let footer = Paragraph::new(Span::styled(text, Style::default().fg(Color::DarkGray)));
        frame.render_widget(footer, area);
    }
}

fn render_command_popup(frame: &mut Frame, app: &App, composer_area: Rect) {
    let matches = app.matching_commands();
    if matches.is_empty() {
        return;
    }
    let height = (matches.len() as u16 + 2).min(composer_area.y);
    if height < 3 {
        return;
    }
    let width = 56u16.min(composer_area.width);
    let popup_area = Rect::new(
        composer_area.x,
        composer_area.y.saturating_sub(height),
        width,
        height,
    );

    let selected = app.cmd_selected.min(matches.len() - 1);
    let lines: Vec<Line> = matches
        .iter()
        .enumerate()
        .map(|(i, cmd)| {
            let is_sel = i == selected;
            let name_style = if is_sel {
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            };
            let desc_style = if is_sel {
                Style::default().fg(Color::White).bg(Color::DarkGray)
            } else {
                Style::default().fg(Color::Gray)
            };
            Line::from(vec![
                Span::styled(format!(" {:<10} ", cmd.name), name_style),
                Span::styled(format!(" {} ", cmd.desc), desc_style),
            ])
        })
        .collect();

    let popup = Paragraph::new(lines).block(
        Block::default()
            .title(" Commands (Tab/Enter) ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan)),
    );
    frame.render_widget(ratatui::widgets::Clear, popup_area);
    frame.render_widget(popup, popup_area);
}

fn mask_api_key(key: &str) -> String {
    let t = key.trim();
    if t.is_empty() {
        return "(empty)".to_string();
    }
    if t.len() <= 8 {
        return "****".to_string();
    }
    format!("{}****{}", &t[..3], &t[t.len() - 4..])
}

fn render_channels(frame: &mut Frame, app: &App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(5), Constraint::Length(3)])
        .split(area);

    let Some(doc) = app.lua_config.as_ref() else {
        let msg = Paragraph::new("config.lua not found. Set MYNET_CONFIG or run from mynet root.")
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" Channels (9router-style) "),
            )
            .style(Style::default().fg(Color::Red));
        frame.render_widget(msg, chunks[0]);
        return;
    };

    let active_channel = doc.active_channel_index();

    let rows: Vec<Row> = doc
        .channels
        .iter()
        .enumerate()
        .map(|(i, ch)| {
            let is_active = active_channel == Some(i);
            let active_cell = if is_active { "●" } else { " " };
            let enabled_cell = if ch.enabled { "ON" } else { "OFF" };
            let test_cell = match app.ch_test_results.get(i) {
                Some(crate::app::ChannelTestStatus::Testing) => "Testing...".to_string(),
                Some(crate::app::ChannelTestStatus::Ok(ms)) => format!("OK ({ms}ms)"),
                Some(crate::app::ChannelTestStatus::Err(e)) => {
                    let short: String = e.chars().take(18).collect();
                    format!("ERR: {short}")
                }
                _ => "-".to_string(),
            };
            let style = if i == app.ch_selected {
                Style::default()
                    .bg(Color::DarkGray)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD)
            } else if !ch.enabled {
                Style::default().fg(Color::DarkGray)
            } else if is_active {
                Style::default().fg(Color::Green)
            } else {
                Style::default()
            };
            Row::new(vec![
                Cell::from(active_cell),
                Cell::from(ch.name.clone()),
                Cell::from(ch.provider.clone()),
                Cell::from(ch.model.clone()),
                Cell::from(ch.base_url.clone()),
                Cell::from(mask_api_key(&ch.api_key)),
                Cell::from(enabled_cell),
                Cell::from(ch.priority.to_string()),
                Cell::from(test_cell),
            ])
            .style(style)
        })
        .collect();

    let header = Row::new(vec![
        " ", "Name", "Provider", "Model", "Base URL", "API Key", "State", "Prio", "Health",
    ])
    .style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    );

    let table = Table::new(
        rows,
        [
            Constraint::Length(2),
            Constraint::Length(16),
            Constraint::Length(18),
            Constraint::Length(22),
            Constraint::Min(22),
            Constraint::Length(13),
            Constraint::Length(6),
            Constraint::Length(5),
            Constraint::Length(14),
        ],
    )
    .header(header)
    .block(Block::default().borders(Borders::ALL).title(format!(
        " LLM Channels ({}) — Stored in {} ",
        doc.channels.len(),
        doc.path.display()
    )));

    frame.render_widget(table, chunks[0]);

    let status_text = app.ch_status.as_deref().unwrap_or(
        "Enter/a: Activate | n: New | e: Edit | d: Delete | Space: Toggle | t: Test | Esc: Back",
    );
    let status_bar = Paragraph::new(status_text)
        .block(Block::default().borders(Borders::ALL).title(" Actions "))
        .style(Style::default().fg(Color::Yellow));
    frame.render_widget(status_bar, chunks[1]);

    if let Some(form) = app.ch_form.as_ref() {
        render_channel_form(frame, form, area);
    }
}

fn render_channel_form(frame: &mut Frame, form: &crate::app::ChannelForm, area: Rect) {
    let w = area.width.min(72);
    let h = 15u16.min(area.height);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let popup = Rect::new(x, y, w, h);

    let title = if form.editing_idx.is_some() {
        " Edit Channel (Tab/Up/Down: field, Enter: save, Esc: cancel) "
    } else {
        " New Channel (Tab/Up/Down: field, Enter: save, Esc: cancel) "
    };

    let fields = [
        ("Name", form.name.as_str()),
        ("Provider", form.provider.as_str()),
        ("Base URL", form.base_url.as_str()),
        ("API Key", form.api_key.as_str()),
        ("Model", form.model.as_str()),
        ("Enabled", if form.enabled { "true" } else { "false" }),
        ("Priority", form.priority.as_str()),
    ];

    let lines: Vec<Line> = fields
        .iter()
        .enumerate()
        .map(|(idx, (label, val))| {
            let active = idx == form.field_idx;
            let prefix = if active { "> " } else { "  " };
            let style = if active {
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            Line::from(Span::styled(format!("{prefix}{label:<10}: {val}"), style))
        })
        .collect();

    let modal = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .title(title)
            .border_style(Style::default().fg(Color::Cyan)),
    );
    frame.render_widget(ratatui::widgets::Clear, popup);
    frame.render_widget(modal, popup);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn line_text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn context_usage_uses_discovered_window() {
        assert_eq!(context_percent(0, None), "--% ");
        assert_eq!(context_percent(50_000, Some(100_000)), " 50% ");
        assert_eq!(context_percent(150_000, Some(100_000)), "100% ");
    }

    #[test]
    fn default_agent_is_not_shown_as_tool_prefix() {
        assert_eq!(tool_label("default", "ls"), "ls");
        assert_eq!(tool_label("", "ls"), "ls");
        assert_eq!(tool_label("router-ops", "ls"), "router-ops/ls");
    }

    #[test]
    fn inline_bold_removes_delimiters() {
        let spans = parse_inline_markdown("A **bold** word", Style::default());
        let text: String = spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text, "A bold word");
        assert!(spans.iter().any(
            |span| span.content.as_ref() == "bold" && span.style.add_modifier == Modifier::BOLD
        ));
    }

    #[test]
    fn streaming_incomplete_bold_does_not_leak_delimiter() {
        let spans = parse_inline_markdown("Still **streaming", Style::default());
        let text: String = spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text, "Still streaming");
    }

    #[test]
    fn renders_common_block_markdown() {
        let lines = render_markdown_lines(
            "# Title\n\n- First\n1. Second\n> Quote\n```rust\nlet x = 1;\n```",
        );
        assert!(line_text(&lines[0]).contains("Title"));
        assert!(line_text(&lines[2]).contains("•"));
        assert!(line_text(&lines[3]).contains("•"));
        assert!(line_text(&lines[4]).contains("│"));
        assert!(line_text(&lines[5]).contains("let x = 1;"));
    }

    #[test]
    fn composer_wrap_matches_cjk_cell_width_and_cursor() {
        let (lines, cursor) = wrap_composer_input("你好abc世界", 9, 6);
        assert_eq!(
            lines.iter().map(line_text).collect::<Vec<_>>(),
            ["你好ab", "c世界"]
        );
        assert_eq!(cursor, (1, 1));
    }

    #[test]
    fn reasoning_markdown_removes_delimiters() {
        let lines = render_markdown_lines("Thought **bold**");
        let text = lines.iter().map(line_text).collect::<Vec<_>>().concat();
        assert_eq!(text, "  Thought bold");
        assert!(lines.iter().flat_map(|line| &line.spans).any(|span| {
            span.content == "bold" && span.style.add_modifier.contains(Modifier::BOLD)
        }));
    }

    #[test]
    fn transcript_scrollbar_maps_clicks_to_scroll_position() {
        let mut app = App::new(String::new(), String::new(), String::new());
        app.transcript = (0..20)
            .map(|index| TranscriptItem::System(format!("entry {index}")))
            .collect();
        let area = Rect::new(0, 0, 60, 8);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| render_transcript(frame, &mut app, area))
            .unwrap();

        assert!(app.transcript_max_scroll > 0);
        assert!(app.transcript_scrollbar_rect.height > 0);
        let track = app.transcript_scrollbar_rect;
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(track.x, track.y)].symbol(), "│");
        assert_eq!(buffer[(track.x, track.bottom() - 1)].symbol(), "┃");

        app.scroll_offset = 0;
        app.auto_scroll = false;
        terminal
            .draw(|frame| render_transcript(frame, &mut app, area))
            .unwrap();

        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(track.x, track.y)].symbol(), "┃");
        assert_eq!(buffer[(track.x, track.bottom() - 1)].symbol(), "│");
        assert!(
            app.transcript_scrollbar_rect
                .intersection(app.transcript_bottom_button_rect)
                .is_empty()
        );
        let track_top = app.transcript_scrollbar_rect.y;
        let track_bottom = app.transcript_scrollbar_rect.bottom() - 1;
        app.begin_transcript_scrollbar_drag(track_top);
        app.drag_transcript_scrollbar_to(track_bottom);
        assert_eq!(app.scroll_offset, app.transcript_max_scroll);
        app.end_transcript_scrollbar_drag();
        app.begin_transcript_scrollbar_drag(track_bottom);
        app.drag_transcript_scrollbar_to(track_top);
        assert_eq!(app.scroll_offset, 0);
        app.end_transcript_scrollbar_drag();
    }

    #[test]
    fn tool_output_click_toggles_expansion_and_collapse() {
        let mut app = App::new(String::new(), String::new(), String::new());
        app.transcript.clear();
        app.transcript.push(TranscriptItem::Tool {
            run_id: "run-test".into(),
            agent_id: String::new(),
            name: "test".into(),
            args: String::new(),
            output: "one\ntwo\nthree\nfour".into(),
            ok: true,
            finished: true,
        });

        let area = Rect::new(0, 0, 60, 12);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        terminal
            .draw(|frame| render_transcript(frame, &mut app, area))
            .unwrap();
        let (item_idx, collapsed_rect) = app.tool_output_hit_rects[0];
        assert_eq!(collapsed_rect.height, 3);

        let click = ratatui::layout::Position::new(
            collapsed_rect.x,
            collapsed_rect.y + collapsed_rect.height - 1,
        );
        assert!(app.toggle_tool_output_at(click));
        assert!(app.expanded_tool_outputs.contains(&item_idx));
        terminal
            .draw(|frame| render_transcript(frame, &mut app, area))
            .unwrap();
        let (_, expanded_rect) = app.tool_output_hit_rects[0];
        assert_eq!(expanded_rect.height, 5);

        assert!(app.toggle_tool_output_at(ratatui::layout::Position::new(
            expanded_rect.x,
            expanded_rect.y,
        )));
        assert!(!app.expanded_tool_outputs.contains(&item_idx));
        terminal
            .draw(|frame| render_transcript(frame, &mut app, area))
            .unwrap();
        assert_eq!(app.tool_output_hit_rects[0].1.height, 3);
        assert!(!app.toggle_tool_output_at(ratatui::layout::Position::new(59, 11)));
    }
}
