use crate::client::{
    AgentInfo, ChatMessage, ClientEvent, KernelEvent, NetworkSnapshot, UsageStats,
};
use crate::session::{
    PreviewCache, SavedSession, SessionMeta, SessionQuery, SessionSortMode, SessionStore,
    current_workspace, derive_title, generate_session_id, select_sessions, truncate_id,
    unix_now_secs,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Chat,
    Network,
    Config,
    Channels,
    Sessions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TranscriptPoint {
    pub row: u16,
    pub column: u16,
}

fn selected_text_from_cells(
    cells: &[Vec<String>],
    selection: Option<(TranscriptPoint, TranscriptPoint)>,
) -> Option<String> {
    let (anchor, head) = selection?;
    let (start, end) = if (anchor.row, anchor.column) <= (head.row, head.column) {
        (anchor, head)
    } else {
        (head, anchor)
    };
    let mut selected = String::new();
    for (index, row) in (start.row..=end.row).enumerate() {
        let cells = cells.get(row as usize)?;
        let from = if row == start.row { start.column } else { 0 } as usize;
        let to = if row == end.row {
            end.column.saturating_add(1)
        } else {
            cells.len() as u16
        } as usize;
        let line = cells
            .iter()
            .skip(from)
            .take(to.saturating_sub(from))
            .map(String::as_str)
            .collect::<String>();
        if index > 0 {
            selected.push('\n');
        }
        selected.push_str(line.trim_end());
    }
    (!selected.is_empty()).then_some(selected)
}

#[derive(Default)]
pub struct SessionPickerState {
    pub all_sessions: Vec<SessionMeta>,
    pub filtered: Vec<SessionMeta>,
    pub selected: usize,
    pub list_scroll: usize,
    pub preview_scroll: u16,
    pub preview_max_scroll: u16,
    pub preview_cache: PreviewCache,
    pub current_preview: Option<SavedSession>,
    pub preview_error: Option<String>,
    pub search_mode: bool,
    pub search_input: String,
    pub sort_mode: SessionSortMode,
    pub show_all_workspaces: bool,
    pub show_archived: bool,
    pub rename_mode: bool,
    pub rename_input: String,
    pub confirm_delete: Option<String>,
    pub confirm_resume: Option<SessionMeta>,
    pub status: Option<String>,
    pub load_error: Option<String>,
}

impl SessionPickerState {
    pub fn refresh_from_store(
        &mut self,
        store: &SessionStore,
        workspace: &str,
        prefer_id: Option<&str>,
    ) {
        self.preview_cache.clear();
        self.current_preview = None;
        self.preview_error = None;
        match store.list_meta() {
            Ok(list) => {
                self.all_sessions = list;
                self.load_error = None;
                self.apply_filter(workspace, prefer_id);
                self.refresh_preview(store);
            }
            Err(err) => {
                self.all_sessions.clear();
                self.filtered.clear();
                self.selected = 0;
                self.load_error = Some(err);
            }
        }
    }

    pub fn apply_filter(&mut self, workspace: &str, prefer_id: Option<&str>) {
        let query = SessionQuery {
            workspace_scope: if self.show_all_workspaces {
                None
            } else {
                Some(workspace.to_string())
            },
            show_archived: self.show_archived,
            hide_empty: true,
            search: self.search_input.clone(),
            sort: self.sort_mode,
        };
        let keep_id = prefer_id
            .map(|s| s.to_string())
            .or_else(|| self.selected_meta().map(|m| m.id.clone()));
        self.filtered = select_sessions(&self.all_sessions, &query)
            .into_iter()
            .cloned()
            .collect();
        if self.filtered.is_empty() {
            self.selected = 0;
            self.list_scroll = 0;
            return;
        }
        if let Some(id) = keep_id
            && let Some(pos) = self.filtered.iter().position(|m| m.id == id)
        {
            self.selected = pos;
        } else {
            self.selected = self.selected.min(self.filtered.len() - 1);
        }
    }

    pub fn selected_meta(&self) -> Option<&SessionMeta> {
        self.filtered.get(self.selected)
    }

    pub fn refresh_preview(&mut self, store: &SessionStore) {
        self.preview_scroll = 0;
        self.preview_max_scroll = 0;
        self.preview_error = None;
        let Some(id) = self.selected_meta().map(|m| m.id.clone()) else {
            self.current_preview = None;
            return;
        };
        if let Some(cached) = self.preview_cache.get(&id) {
            self.current_preview = Some(cached.clone());
            return;
        }
        match store.load_session(&id) {
            Ok(saved) => {
                self.preview_cache.insert(id, saved.clone());
                self.current_preview = Some(saved);
            }
            Err(err) => {
                self.current_preview = None;
                self.preview_error = Some(err);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelTestStatus {
    Untested,
    Testing,
    Ok(u128),
    Err(String),
}

#[derive(Debug, Clone)]
pub struct ChannelForm {
    pub editing_idx: Option<usize>,
    pub field_idx: usize,
    pub name: String,
    pub provider: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub max_context_tokens: String,
    pub enabled: bool,
    pub priority: String,
}

impl ChannelForm {
    pub fn new_empty() -> Self {
        Self {
            editing_idx: None,
            field_idx: 0,
            name: String::new(),
            provider: "openai-compatible".to_string(),
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: String::new(),
            model: "gpt-4o".to_string(),
            max_context_tokens: "0".to_string(),
            enabled: true,
            priority: "1".to_string(),
        }
    }

    pub fn from_channel(idx: usize, ch: &crate::lua_config::ChannelConfig) -> Self {
        Self {
            editing_idx: Some(idx),
            field_idx: 0,
            name: ch.name.clone(),
            provider: ch.provider.clone(),
            base_url: ch.base_url.clone(),
            api_key: ch.api_key.clone(),
            model: ch.model.clone(),
            max_context_tokens: ch.max_context_tokens.to_string(),
            enabled: ch.enabled,
            priority: ch.priority.to_string(),
        }
    }

    pub fn active_field_mut(&mut self) -> Option<&mut String> {
        match self.field_idx {
            0 => Some(&mut self.name),
            1 => Some(&mut self.provider),
            2 => Some(&mut self.base_url),
            3 => Some(&mut self.api_key),
            4 => Some(&mut self.model),
            6 => Some(&mut self.priority),
            _ => None,
        }
    }

    pub fn to_channel(&self) -> crate::lua_config::ChannelConfig {
        crate::lua_config::ChannelConfig {
            name: if self.name.trim().is_empty() {
                "unnamed".to_string()
            } else {
                self.name.trim().to_string()
            },
            provider: self.provider.trim().to_string(),
            base_url: self.base_url.trim().to_string(),
            api_key: self.api_key.trim().to_string(),
            model: self.model.trim().to_string(),
            max_context_tokens: self.max_context_tokens.trim().parse::<u32>().unwrap_or(0),
            enabled: self.enabled,
            priority: self.priority.trim().parse::<i32>().unwrap_or(1),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TranscriptItem {
    User(String),
    Assistant {
        reasoning: String,
        content: String,
        #[serde(default)]
        reasoning_complete: bool,
        #[serde(default)]
        reasoning_duration_secs: Option<f32>,
    },
    Tool {
        #[serde(default)]
        run_id: String,
        agent_id: String,
        name: String,
        #[serde(default)]
        args: String,
        output: String,
        ok: bool,
        finished: bool,
    },
    System(String),
}

pub struct SlashCommand {
    pub name: &'static str,
    pub desc: &'static str,
    pub takes_arg: bool,
}

pub const SLASH_COMMANDS: &[SlashCommand] = &[
    SlashCommand {
        name: "/help",
        desc: "Show available commands",
        takes_arg: false,
    },
    SlashCommand {
        name: "/agents",
        desc: "List active AgentGroup members",
        takes_arg: false,
    },
    SlashCommand {
        name: "/net",
        desc: "Toggle Kernel Network Monitor (Throne-style)",
        takes_arg: false,
    },
    SlashCommand {
        name: "/config",
        desc: "Toggle Kernel Lua Config Editor & Hot Reload",
        takes_arg: false,
    },
    SlashCommand {
        name: "/channels",
        desc: "Toggle LLM Channel Manager (9router-style)",
        takes_arg: false,
    },
    SlashCommand {
        name: "/reload",
        desc: "Hot-reload mynet kernel Lua configuration",
        takes_arg: false,
    },
    SlashCommand {
        name: "/sessions",
        desc: "Browse, search, and resume saved sessions",
        takes_arg: false,
    },
    SlashCommand {
        name: "/new",
        desc: "Start a new conversation (saves current)",
        takes_arg: false,
    },
    SlashCommand {
        name: "/quit",
        desc: "Exit",
        takes_arg: false,
    },
    SlashCommand {
        name: "/exit",
        desc: "Exit",
        takes_arg: false,
    },
];

pub struct App {
    pub model: String,
    pub openai_url: String,
    pub clash_url: String,
    pub input: String,
    pub cursor: usize,
    pub history: Vec<String>,
    pub history_idx: Option<usize>,
    pub cmd_selected: usize,
    pub messages: Vec<ChatMessage>,
    pub transcript: Vec<TranscriptItem>,
    pub agents: Vec<AgentInfo>,
    pub net: NetworkSnapshot,
    pub sub_groups: Vec<crate::subs::SubGroup>,
    pub selected_group: usize,
    pub selected_node: usize,
    pub active_node: Option<(String, String)>,
    pub net_notice: Option<String>,
    pub lua_config: Option<crate::lua_config::LuaConfigDoc>,
    pub cfg_section: usize,
    pub cfg_item: usize,
    pub cfg_pane: usize,
    pub cfg_editing: Option<String>,
    pub cfg_status: Option<String>,
    pub ch_selected: usize,
    pub ch_form: Option<ChannelForm>,
    pub ch_status: Option<String>,
    pub ch_test_results: Vec<ChannelTestStatus>,
    pub view_mode: ViewMode,
    pub total_usage: UsageStats,
    pub context_tokens: u64,
    pub context_window_tokens: Option<u64>,
    pub turn_has_context_update: bool,
    pub streaming: bool,
    pub streaming_started_at: Option<std::time::Instant>,
    pub request_status: Option<String>,
    pub spinner_tick: usize,
    pub scroll_offset: u16,
    pub transcript_max_scroll: u16,
    pub auto_scroll: bool,
    pub transcript_rect: ratatui::layout::Rect,
    pub transcript_bottom_button_rect: ratatui::layout::Rect,
    pub transcript_scrollbar_rect: ratatui::layout::Rect,
    pub transcript_scrollbar_drag_grab: Option<u16>,
    pub transcript_text_rect: ratatui::layout::Rect,
    pub transcript_visible_cells: Vec<Vec<String>>,
    pub transcript_visible_cells_offset: u16,
    pub transcript_selection_cells: Vec<Option<Vec<String>>>,
    pub transcript_selected_text: Option<String>,
    pub transcript_selection: Option<(TranscriptPoint, TranscriptPoint)>,
    pub transcript_selection_anchor: Option<TranscriptPoint>,
    pub transcript_selection_dragged: bool,
    pub transcript_pending_click: Option<ratatui::layout::Position>,
    pub composer_text_rect: ratatui::layout::Rect,
    pub composer_visible_cells: Vec<Vec<String>>,
    pub composer_selection: Option<(TranscriptPoint, TranscriptPoint)>,
    pub composer_selection_anchor: Option<TranscriptPoint>,
    pub composer_selection_dragged: bool,
    pub expanded_tool_outputs: std::collections::HashSet<usize>,
    pub tool_output_hit_rects: Vec<(usize, ratatui::layout::Rect)>,
    pub composer_rect: ratatui::layout::Rect,
    pub composer_scroll: u16,
    pub composer_follow_cursor: bool,
    pub last_event_seq: u64,
    pub workspace: String,
    pub session_meta: SessionMeta,
    pub session_has_content: bool,
    pub session_dirty: bool,
    pub session_picker: SessionPickerState,
    pub should_quit: bool,
}

fn resolve_model(model: &str, config: Option<&crate::lua_config::LuaConfigDoc>) -> String {
    if !model.trim().is_empty() {
        return model.to_string();
    }

    config
        .and_then(|c| {
            c.active_channel_index()
                .map(|idx| c.channels[idx].model.as_str())
        })
        .unwrap_or_default()
        .to_string()
}

impl App {
    pub fn new(model: String, openai_url: String, clash_url: String) -> Self {
        let lua_config = crate::lua_config::find_config_path()
            .and_then(|p| crate::lua_config::LuaConfigDoc::load(p).ok());
        let resolved_model = resolve_model(&model, lua_config.as_ref());
        let workspace = current_workspace();
        let session_meta = SessionMeta::new(
            generate_session_id(),
            workspace.clone(),
            resolved_model.clone(),
        );
        let mut app = Self {
            model: resolved_model,
            openai_url,
            clash_url,
            input: String::new(),
            cursor: 0,
            history: Vec::new(),
            history_idx: None,
            cmd_selected: 0,
            messages: Vec::new(),
            transcript: Vec::new(),
            agents: Vec::new(),
            net: NetworkSnapshot::default(),
            sub_groups: crate::subs::load_local_groups(),
            selected_group: 0,
            selected_node: 0,
            active_node: None,
            net_notice: None,
            lua_config,
            cfg_section: 0,
            cfg_item: 0,
            cfg_pane: 0,
            cfg_editing: None,
            cfg_status: None,
            ch_selected: 0,
            ch_form: None,
            ch_status: None,
            ch_test_results: Vec::new(),
            view_mode: ViewMode::Chat,
            total_usage: UsageStats::default(),
            context_tokens: 0,
            context_window_tokens: None,
            turn_has_context_update: false,
            streaming: false,
            streaming_started_at: None,
            request_status: None,
            spinner_tick: 0,
            scroll_offset: 0,
            transcript_max_scroll: 0,
            auto_scroll: true,
            transcript_rect: ratatui::layout::Rect::default(),
            transcript_bottom_button_rect: ratatui::layout::Rect::default(),
            transcript_scrollbar_rect: ratatui::layout::Rect::default(),
            transcript_scrollbar_drag_grab: None,
            transcript_text_rect: ratatui::layout::Rect::default(),
            transcript_visible_cells: Vec::new(),
            transcript_visible_cells_offset: 0,
            transcript_selection_cells: Vec::new(),
            transcript_selected_text: None,
            transcript_selection: None,
            transcript_selection_anchor: None,
            transcript_selection_dragged: false,
            transcript_pending_click: None,
            composer_text_rect: ratatui::layout::Rect::default(),
            composer_visible_cells: Vec::new(),
            composer_selection: None,
            composer_selection_anchor: None,
            composer_selection_dragged: false,
            expanded_tool_outputs: std::collections::HashSet::new(),
            tool_output_hit_rects: Vec::new(),
            composer_rect: ratatui::layout::Rect::default(),
            composer_scroll: 0,
            composer_follow_cursor: true,
            last_event_seq: 0,
            workspace,
            session_meta,
            session_has_content: false,
            session_dirty: false,
            session_picker: SessionPickerState::default(),
            should_quit: false,
        };
        app.transcript.push(TranscriptItem::System(
            "Connected to mynet Core AI Kernel. Type a prompt or /help for commands.".into(),
        ));
        app
    }

    pub fn matching_commands(&self) -> Vec<&'static SlashCommand> {
        if !self.input.starts_with('/') || self.input.contains(' ') {
            return Vec::new();
        }
        let prefix = self.input.as_str();
        SLASH_COMMANDS
            .iter()
            .filter(|c| c.name.starts_with(prefix))
            .collect()
    }

    pub fn insert_char(&mut self, c: char) {
        self.clear_composer_selection();
        self.input.insert(self.cursor, c);
        self.cursor += c.len_utf8();
        self.cmd_selected = 0;
        self.composer_follow_cursor = true;
    }

    pub fn insert_text(&mut self, text: &str) {
        self.clear_composer_selection();
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let text = normalized
            .chars()
            .filter(|character| !character.is_control() || *character == '\n')
            .collect::<String>();
        self.input.insert_str(self.cursor, &text);
        self.cursor += text.len();
        self.cmd_selected = 0;
        self.composer_follow_cursor = true;
    }

    pub fn backspace(&mut self) {
        self.clear_composer_selection();
        if self.cursor == 0 {
            return;
        }
        let prev = self.input[..self.cursor]
            .char_indices()
            .next_back()
            .map(|(idx, _)| idx)
            .unwrap_or(0);
        self.input.drain(prev..self.cursor);
        self.cursor = prev;
        self.cmd_selected = 0;
        self.composer_follow_cursor = true;
    }

    pub fn move_left(&mut self) {
        self.clear_composer_selection();
        if self.cursor > 0 {
            self.cursor = self.input[..self.cursor]
                .char_indices()
                .next_back()
                .map(|(idx, _)| idx)
                .unwrap_or(0);
        }
        self.composer_follow_cursor = true;
    }

    pub fn move_right(&mut self) {
        self.clear_composer_selection();
        if self.cursor < self.input.len()
            && let Some(ch) = self.input[self.cursor..].chars().next()
        {
            self.cursor += ch.len_utf8();
        }
        self.composer_follow_cursor = true;
    }

    pub fn history_prev(&mut self) {
        self.clear_composer_selection();
        if self.history.is_empty() {
            return;
        }
        let next = match self.history_idx {
            None => self.history.len() - 1,
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_idx = Some(next);
        self.input = self.history[next].clone();
        self.cursor = self.input.len();
        self.composer_follow_cursor = true;
    }

    pub fn history_next(&mut self) {
        self.clear_composer_selection();
        let Some(idx) = self.history_idx else {
            return;
        };
        if idx + 1 >= self.history.len() {
            self.history_idx = None;
            self.input.clear();
            self.cursor = 0;
        } else {
            let next = idx + 1;
            self.history_idx = Some(next);
            self.input = self.history[next].clone();
            self.cursor = self.input.len();
        }
        self.composer_follow_cursor = true;
    }

    pub fn take_input(&mut self) -> String {
        self.clear_composer_selection();
        let s = std::mem::take(&mut self.input);
        self.cursor = 0;
        self.history_idx = None;
        self.composer_scroll = 0;
        self.composer_follow_cursor = true;
        let trimmed = s.trim().to_string();
        if !trimmed.is_empty() && self.history.last().is_none_or(|last| last != &trimmed) {
            self.history.push(trimmed.clone());
        }
        trimmed
    }

    pub fn scroll_composer(&mut self, amount: i16, max_scroll: u16) {
        self.composer_follow_cursor = false;
        self.composer_scroll = if amount.is_negative() {
            self.composer_scroll.saturating_sub(amount.unsigned_abs())
        } else {
            self.composer_scroll
                .saturating_add(amount as u16)
                .min(max_scroll)
        };
    }

    // Keep selection scrolling contiguous when several wheel events precede a redraw.
    pub fn scroll_transcript_up(&mut self, amount: u16) {
        self.auto_scroll = false;
        let amount = if self.transcript_selection_anchor.is_some() {
            amount.min(self.transcript_text_rect.height.saturating_sub(1).max(1))
        } else {
            amount
        };
        let mut next = self
            .scroll_offset
            .min(self.transcript_max_scroll)
            .saturating_sub(amount);
        if self.transcript_selection_anchor.is_some() {
            if let Some((cached_start, _)) = self.cached_transcript_row_range() {
                let overlap = usize::from(self.transcript_text_rect.height.saturating_sub(1));
                next = next.max(cached_start.saturating_sub(overlap) as u16);
            }
        }
        self.scroll_offset = next;
    }

    pub fn scroll_transcript_down(&mut self, amount: u16) {
        let amount = if self.transcript_selection_anchor.is_some() {
            amount.min(self.transcript_text_rect.height.saturating_sub(1).max(1))
        } else {
            amount
        };
        let mut next = self
            .scroll_offset
            .saturating_add(amount)
            .min(self.transcript_max_scroll);
        if self.transcript_selection_anchor.is_some() {
            if let Some((_, cached_end)) = self.cached_transcript_row_range() {
                next = next.min(cached_end.saturating_add(1).min(u16::MAX as usize) as u16);
            }
        }
        self.scroll_offset = next;
        self.auto_scroll = self.scroll_offset == self.transcript_max_scroll;
    }

    pub fn jump_to_transcript_bottom(&mut self) {
        let mut next = self.transcript_max_scroll;
        if self.transcript_selection_anchor.is_some() {
            if let Some((_, cached_end)) = self.cached_transcript_row_range() {
                next = next.min(cached_end.saturating_add(1).min(u16::MAX as usize) as u16);
            }
        }
        self.scroll_offset = next;
        self.auto_scroll = next == self.transcript_max_scroll;
    }

    fn scrollbar_thumb_metrics(&self) -> (u16, u16) {
        let track = self.transcript_scrollbar_rect;
        if track.height == 0 {
            return (0, 0);
        }
        let visible = track.height;
        let total = self.transcript_max_scroll.saturating_add(visible);
        let thumb = if total == 0 {
            track.height
        } else {
            (u32::from(track.height) * u32::from(visible) / u32::from(total))
                .max(1)
                .min(u32::from(track.height)) as u16
        };
        (thumb, track.height.saturating_sub(thumb))
    }

    fn set_transcript_scroll_from_thumb_top(&mut self, top: u16, travel: u16) {
        if travel == 0 || self.transcript_max_scroll == 0 {
            return;
        }
        let top = top.min(travel);
        self.scroll_offset =
            ((u32::from(top) * u32::from(self.transcript_max_scroll)) / u32::from(travel)) as u16;
        self.auto_scroll = self.scroll_offset == self.transcript_max_scroll;
    }

    pub fn begin_transcript_scrollbar_drag(&mut self, row: u16) {
        let track = self.transcript_scrollbar_rect;
        let (thumb, travel) = self.scrollbar_thumb_metrics();
        if track.height == 0 || travel == 0 || self.transcript_max_scroll == 0 {
            self.transcript_scrollbar_drag_grab = None;
            return;
        }
        let pointer = row.saturating_sub(track.y).min(track.height - 1);
        let thumb_top = ((u32::from(self.scroll_offset) * u32::from(travel))
            / u32::from(self.transcript_max_scroll)) as u16;
        if pointer >= thumb_top && pointer < thumb_top.saturating_add(thumb) {
            self.transcript_scrollbar_drag_grab = Some(pointer - thumb_top);
        } else {
            let grab = thumb / 2;
            let top = pointer.saturating_sub(grab).min(travel);
            self.set_transcript_scroll_from_thumb_top(top, travel);
            self.transcript_scrollbar_drag_grab = Some(grab);
        }
    }

    pub fn drag_transcript_scrollbar_to(&mut self, row: u16) {
        let track = self.transcript_scrollbar_rect;
        let (_, travel) = self.scrollbar_thumb_metrics();
        let Some(grab) = self.transcript_scrollbar_drag_grab else {
            return;
        };
        if track.height == 0 || travel == 0 {
            return;
        }
        let pointer = row.saturating_sub(track.y).min(track.height - 1);
        self.set_transcript_scroll_from_thumb_top(pointer.saturating_sub(grab), travel);
    }

    pub fn end_transcript_scrollbar_drag(&mut self) {
        self.transcript_scrollbar_drag_grab = None;
    }

    fn clear_transcript_selection(&mut self) {
        self.transcript_selection = None;
        self.transcript_selected_text = None;
        self.transcript_selection_anchor = None;
        self.transcript_selection_dragged = false;
        self.transcript_pending_click = None;
        self.transcript_selection_cells.clear();
    }

    pub fn cache_visible_transcript_rows(&mut self) {
        if self.transcript_selection_anchor.is_none() {
            return;
        }
        let start = usize::from(self.transcript_visible_cells_offset);
        for (row, cells) in self.transcript_visible_cells.iter().enumerate() {
            let index = start + row;
            if index >= self.transcript_selection_cells.len() {
                self.transcript_selection_cells
                    .resize_with(index + 1, || None);
            }
            self.transcript_selection_cells[index] = Some(cells.clone());
        }
    }

    fn cached_transcript_row_range(&self) -> Option<(usize, usize)> {
        let viewport_start = usize::from(self.transcript_visible_cells_offset);
        let viewport_end =
            viewport_start.saturating_add(usize::from(self.transcript_text_rect.height));
        let cached_rows = &self.transcript_selection_cells;
        let probe = (viewport_start..viewport_end.min(cached_rows.len()))
            .find(|&row| cached_rows[row].is_some())
            .or_else(|| {
                (viewport_start.saturating_sub(usize::from(self.transcript_text_rect.height))
                    ..viewport_start.min(cached_rows.len()))
                    .rev()
                    .find(|&row| cached_rows[row].is_some())
            })?;

        let mut start = probe;
        while start > 0 && cached_rows[start - 1].is_some() {
            start -= 1;
        }
        let mut end = probe;
        while end + 1 < cached_rows.len() && cached_rows[end + 1].is_some() {
            end += 1;
        }
        Some((start, end))
    }

    fn transcript_point(&self, position: ratatui::layout::Position) -> Option<TranscriptPoint> {
        let rect = self.transcript_text_rect;
        if rect.width == 0 || rect.height == 0 {
            return None;
        }
        Some(TranscriptPoint {
            row: self.transcript_visible_cells_offset.saturating_add(
                position
                    .y
                    .saturating_sub(rect.y)
                    .min(rect.height.saturating_sub(1)),
            ),
            column: position
                .x
                .saturating_sub(rect.x)
                .min(rect.width.saturating_sub(1)),
        })
    }

    pub fn begin_transcript_selection(&mut self, position: ratatui::layout::Position) -> bool {
        if !self.transcript_text_rect.contains(position) {
            return false;
        }
        let Some(point) = self.transcript_point(position) else {
            return false;
        };
        self.clear_composer_selection();
        self.clear_transcript_selection();
        self.transcript_selection_anchor = Some(point);
        self.transcript_selection_dragged = false;
        self.transcript_pending_click = Some(position);
        self.cache_visible_transcript_rows();
        true
    }

    pub fn update_transcript_selection(&mut self, position: ratatui::layout::Position) {
        let Some(anchor) = self.transcript_selection_anchor else {
            return;
        };
        let Some(head) = self.transcript_point(position) else {
            return;
        };
        self.transcript_selection_dragged |= anchor != head;
        self.transcript_selection = if self.transcript_selection_dragged && anchor != head {
            Some((anchor, head))
        } else {
            None
        };
    }

    pub fn end_transcript_selection(
        &mut self,
        position: ratatui::layout::Position,
    ) -> (Option<String>, Option<ratatui::layout::Position>) {
        if self.transcript_selection_anchor.is_none() {
            return (None, None);
        }
        self.cache_visible_transcript_rows();
        self.update_transcript_selection(position);
        let click = if self.transcript_selection_dragged {
            None
        } else {
            self.transcript_pending_click
        };
        let selected_text = if self.transcript_selection_dragged {
            self.selected_transcript_text()
        } else {
            self.transcript_selection = None;
            None
        };
        self.transcript_selected_text = selected_text.clone();
        self.transcript_selection_cells.clear();
        self.transcript_selection_anchor = None;
        self.transcript_pending_click = None;
        self.transcript_selection_dragged = false;
        (selected_text, click)
    }

    fn selected_transcript_text(&self) -> Option<String> {
        let (anchor, head) = self.transcript_selection?;
        let (start, end) = if (anchor.row, anchor.column) <= (head.row, head.column) {
            (anchor, head)
        } else {
            (head, anchor)
        };
        let rows: Vec<Vec<String>> = (start.row as usize..=end.row as usize)
            .map(|idx| {
                self.transcript_selection_cells
                    .get(idx)
                    .and_then(|row| row.clone())
                    .unwrap_or_default()
            })
            .collect();
        selected_text_from_cells(
            &rows,
            Some((
                TranscriptPoint {
                    row: 0,
                    column: start.column,
                },
                TranscriptPoint {
                    row: end.row.saturating_sub(start.row),
                    column: end.column,
                },
            )),
        )
    }

    pub fn clear_composer_selection(&mut self) {
        self.composer_selection = None;
        self.composer_selection_anchor = None;
        self.composer_selection_dragged = false;
    }

    fn composer_point(&self, position: ratatui::layout::Position) -> Option<TranscriptPoint> {
        let rect = self.composer_text_rect;
        if rect.width == 0 || rect.height == 0 {
            return None;
        }
        Some(TranscriptPoint {
            row: position
                .y
                .saturating_sub(rect.y)
                .min(rect.height.saturating_sub(1)),
            column: position
                .x
                .saturating_sub(rect.x)
                .min(rect.width.saturating_sub(1)),
        })
    }

    pub fn begin_composer_selection(&mut self, position: ratatui::layout::Position) -> bool {
        if !self.composer_text_rect.contains(position) {
            return false;
        }
        let Some(point) = self.composer_point(position) else {
            return false;
        };
        self.clear_transcript_selection();
        self.clear_composer_selection();
        self.composer_selection_anchor = Some(point);
        true
    }

    pub fn update_composer_selection(&mut self, position: ratatui::layout::Position) {
        let Some(anchor) = self.composer_selection_anchor else {
            return;
        };
        let Some(head) = self.composer_point(position) else {
            return;
        };
        self.composer_selection_dragged |= anchor != head;
        self.composer_selection = if self.composer_selection_dragged && anchor != head {
            Some((anchor, head))
        } else {
            None
        };
    }

    pub fn end_composer_selection(
        &mut self,
        position: ratatui::layout::Position,
    ) -> Option<String> {
        if self.composer_selection_anchor.is_none() {
            return None;
        }
        self.update_composer_selection(position);
        let selected_text = self
            .composer_selection_dragged
            .then(|| self.selected_composer_text())
            .flatten();
        self.composer_selection_anchor = None;
        self.composer_selection_dragged = false;
        selected_text
    }

    fn selected_composer_text(&self) -> Option<String> {
        selected_text_from_cells(&self.composer_visible_cells, self.composer_selection)
    }

    pub fn toggle_tool_output_at(&mut self, position: ratatui::layout::Position) -> bool {
        let Some(item_idx) = self
            .tool_output_hit_rects
            .iter()
            .find(|(_, rect)| rect.contains(position))
            .map(|(item_idx, _)| *item_idx)
        else {
            return false;
        };
        if !self.expanded_tool_outputs.remove(&item_idx) {
            self.expanded_tool_outputs.insert(item_idx);
        }
        true
    }

    pub fn record_user_message(&mut self, text: String) {
        if !self.session_meta.title_is_custom && !self.session_has_content {
            self.session_meta.title = derive_title(&text);
        }
        if self.session_meta.model.is_empty() && !self.model.is_empty() {
            self.session_meta.model = self.model.clone();
        }
        self.session_has_content = true;
        self.session_dirty = true;
        self.transcript.push(TranscriptItem::User(text.clone()));
        self.messages.push(ChatMessage {
            role: "user".into(),
            content: text,
        });
        self.streaming = true;
        self.streaming_started_at = Some(std::time::Instant::now());
        self.request_status = Some("Connecting".into());
        self.auto_scroll = true;
    }

    pub fn snapshot_session(&mut self) -> SavedSession {
        self.session_meta.updated_at = unix_now_secs();
        self.session_meta.message_count = self.messages.len();
        self.session_meta.total_tokens = self.total_usage.total_tokens;
        self.session_meta.context_tokens = self.context_tokens;
        if !self.model.is_empty() {
            self.session_meta.model = self.model.clone();
        }
        SavedSession {
            meta: self.session_meta.clone(),
            messages: self.messages.clone(),
            transcript: self.transcript.clone(),
            total_usage: self.total_usage.clone(),
        }
    }

    pub fn take_persist_snapshot(&mut self) -> Option<SavedSession> {
        if !self.session_dirty || !self.session_has_content {
            return None;
        }
        self.session_dirty = false;
        Some(self.snapshot_session())
    }

    pub fn reset_to_new_session(&mut self, notice: &str) {
        self.clear_transcript_selection();
        self.session_meta = SessionMeta::new(
            generate_session_id(),
            self.workspace.clone(),
            self.model.clone(),
        );
        self.session_has_content = false;
        self.session_dirty = false;
        self.messages.clear();
        self.transcript.clear();
        self.total_usage = UsageStats::default();
        self.context_tokens = 0;
        self.streaming = false;
        self.streaming_started_at = None;
        self.request_status = None;
        self.scroll_offset = 0;
        self.auto_scroll = true;
        self.transcript
            .push(TranscriptItem::System(notice.to_string()));
    }

    pub fn apply_loaded_session(&mut self, saved: SavedSession, notice_suffix: Option<&str>) {
        self.clear_transcript_selection();
        let saved_model = saved.meta.model.clone();
        let title = saved.meta.title.clone();
        let id = saved.meta.id.clone();
        self.session_meta = saved.meta;
        self.messages = saved.messages;
        self.transcript = saved.transcript;
        for item in &mut self.transcript {
            if let TranscriptItem::Assistant {
                reasoning,
                reasoning_complete,
                ..
            } = item
                && !reasoning.is_empty()
            {
                *reasoning_complete = true;
            }
        }
        self.total_usage = saved.total_usage;
        self.context_tokens = self.session_meta.context_tokens;
        self.session_has_content = !self.messages.is_empty()
            || self
                .transcript
                .iter()
                .any(|item| matches!(item, TranscriptItem::User(_)));
        self.session_dirty = false;
        self.streaming = false;
        self.streaming_started_at = None;
        self.request_status = None;
        self.scroll_offset = 0;
        self.auto_scroll = true;
        if self.model.is_empty() && !saved_model.is_empty() {
            self.model = saved_model.clone();
        }
        let mut msg = format!(
            "Resumed session {} — \"{}\" ({} msgs)",
            truncate_id(&id),
            title,
            self.messages.len()
        );
        if let Some(suffix) = notice_suffix {
            msg.push_str(&format!(" [{suffix}]"));
        }
        self.transcript.push(TranscriptItem::System(msg));
    }

    pub fn handle_client_event(&mut self, ev: ClientEvent) {
        match ev {
            ClientEvent::ReasoningDelta(r) => {
                self.ensure_assistant_tail();
                if let Some(TranscriptItem::Assistant {
                    reasoning,
                    reasoning_complete,
                    ..
                }) = self.transcript.last_mut()
                {
                    *reasoning_complete = false;
                    reasoning.push_str(&r);
                }
            }
            ClientEvent::TextDelta(t) => {
                self.ensure_assistant_tail();
                if let Some(TranscriptItem::Assistant {
                    reasoning,
                    content,
                    reasoning_complete,
                    reasoning_duration_secs,
                }) = self.transcript.last_mut()
                {
                    if !reasoning.is_empty() && !*reasoning_complete {
                        let duration = self
                            .streaming_started_at
                            .map(|started| started.elapsed().as_secs_f32())
                            .unwrap_or_default();
                        *reasoning_complete = true;
                        *reasoning_duration_secs = Some(duration);
                    }
                    content.push_str(&t);
                }
            }
            ClientEvent::Usage(u) => {
                if !self.turn_has_context_update {
                    let ctx = if u.total_tokens > 0 {
                        u.total_tokens
                    } else {
                        u.prompt_tokens.saturating_add(u.completion_tokens)
                    };
                    if ctx > 0 {
                        self.context_tokens = ctx;
                    }
                }
                self.total_usage.prompt_tokens += u.prompt_tokens;
                self.total_usage.completion_tokens += u.completion_tokens;
                self.total_usage.total_tokens += u.total_tokens;
            }
            ClientEvent::ContextWindowUpdated(limit) => {
                self.context_window_tokens = Some(limit);
            }
            ClientEvent::RequestStatus(status) => {
                self.request_status = Some(status);
            }
            event @ (ClientEvent::StreamDone | ClientEvent::StreamCancelled) => {
                let cancelled = matches!(event, ClientEvent::StreamCancelled);
                self.streaming = false;
                self.streaming_started_at = None;
                self.turn_has_context_update = false;
                if cancelled {
                    self.request_status = Some("Cancelled".into());
                }
                if let Some(TranscriptItem::Assistant {
                    reasoning,
                    content,
                    reasoning_complete,
                    reasoning_duration_secs,
                }) = self.transcript.last_mut()
                {
                    if !reasoning.is_empty() && !*reasoning_complete {
                        *reasoning_complete = true;
                        *reasoning_duration_secs = Some(0.0);
                    }
                    if !content.is_empty() {
                        self.messages.push(ChatMessage {
                            role: "assistant".into(),
                            content: content.clone(),
                        });
                    }
                }
                if self.session_has_content {
                    self.session_dirty = true;
                }
            }
            ClientEvent::StreamError(err) => {
                self.streaming = false;
                self.streaming_started_at = None;
                self.turn_has_context_update = false;
                if self
                    .request_status
                    .as_deref()
                    .map_or(true, |status| !status.starts_with("Failed"))
                {
                    self.request_status = Some("Failed · request error".into());
                }
                self.transcript
                    .push(TranscriptItem::System(format!("Error: {err}")));
                if self.session_has_content {
                    self.session_dirty = true;
                }
            }
            ClientEvent::KernelEvents(latest, events) => {
                self.last_event_seq = latest;
                let mut changed = false;
                for ke in events {
                    changed |= self.apply_kernel_event(ke);
                }
                if changed && self.session_has_content && !self.streaming {
                    self.session_dirty = true;
                }
            }
            ClientEvent::AgentsUpdated(snap) => {
                self.agents = snap.agents;
            }
            ClientEvent::NetworkUpdated(snap) => {
                self.net = snap;
            }
            ClientEvent::PullNetResult(msg) => {
                self.transcript.push(TranscriptItem::System(msg));
            }
            ClientEvent::PullNetFinished(msg) => {
                self.sub_groups = crate::subs::load_local_groups();
                if self.sub_groups.is_empty() {
                    self.selected_group = 0;
                } else if self.selected_group >= self.sub_groups.len() {
                    self.selected_group = self.sub_groups.len() - 1;
                }
                self.selected_node = 0;
                self.net_notice = Some(msg);
            }
            ClientEvent::NodeTested {
                group,
                node,
                latency_ms,
            } => {
                if let Some(g) = self.sub_groups.iter_mut().find(|g| g.name == group)
                    && let Some(n) = g.nodes.iter_mut().find(|n| n.name == node)
                {
                    n.latency_ms = Some(latency_ms);
                }
            }
        }
    }

    fn ensure_assistant_tail(&mut self) {
        if !matches!(
            self.transcript.last(),
            Some(TranscriptItem::Assistant { .. })
        ) {
            self.transcript.push(TranscriptItem::Assistant {
                reasoning: String::new(),
                content: String::new(),
                reasoning_complete: false,
                reasoning_duration_secs: None,
            });
        }
    }

    fn apply_kernel_event(&mut self, ke: KernelEvent) -> bool {
        match ke.kind.as_str() {
            "tool_start" => {
                let args = if !ke.args.is_empty() {
                    ke.args
                } else {
                    ke.output
                };
                self.transcript.push(TranscriptItem::Tool {
                    run_id: ke.run_id,
                    agent_id: ke.agent_id,
                    name: ke.name,
                    args,
                    output: String::new(),
                    ok: true,
                    finished: false,
                });
                true
            }
            "tool_result" => {
                if let Some(TranscriptItem::Tool {
                    output,
                    ok,
                    finished,
                    ..
                }) = self.transcript.iter_mut().rev().find(|item| {
                    matches!(
                        item,
                        TranscriptItem::Tool {
                            run_id,
                            agent_id,
                            name,
                            finished: false,
                            ..
                        } if *name == ke.name
                            && *agent_id == ke.agent_id
                            && *run_id == ke.run_id
                    )
                }) {
                    *output = ke.output;
                    *ok = ke.ok;
                    *finished = true;
                } else {
                    self.transcript.push(TranscriptItem::Tool {
                        run_id: ke.run_id,
                        agent_id: ke.agent_id,
                        name: ke.name,
                        args: String::new(),
                        output: ke.output,
                        ok: ke.ok,
                        finished: true,
                    });
                }
                true
            }
            "usage" => {
                let changed = ke.context_tokens > 0 && self.context_tokens != ke.context_tokens;
                if ke.context_tokens > 0 {
                    self.context_tokens = ke.context_tokens;
                    self.turn_has_context_update = true;
                }
                changed
            }
            "compaction" => {
                if let Some(after) = parse_compaction_tokens(&ke.output) {
                    self.context_tokens = after;
                    self.turn_has_context_update = true;
                }
                self.transcript
                    .push(TranscriptItem::System(format!("[compact] {}", ke.output)));
                true
            }
            _ => false,
        }
    }
}

fn parse_compaction_tokens(output: &str) -> Option<u64> {
    let idx = output.find("est_tokens=")?;
    let rest = &output[idx + "est_tokens=".len()..];
    let arrow = rest.find("->")?;
    let after_str = &rest[arrow + 2..];
    let digits: String = after_str
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u64>().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(channels: Vec<crate::lua_config::ChannelConfig>) -> crate::lua_config::LuaConfigDoc {
        crate::lua_config::LuaConfigDoc {
            path: std::path::PathBuf::new(),
            lines: Vec::new(),
            sections: Vec::new(),
            channels,
        }
    }

    #[test]
    fn resolves_model_from_active_channel() {
        let mut channel = crate::lua_config::ChannelConfig::default();
        channel.model = "channel-model".into();
        let config = config(vec![channel]);

        assert_eq!(resolve_model("", Some(&config)), "channel-model");
    }

    #[test]
    fn resolves_model_from_highest_priority_channel() {
        let mut lower = crate::lua_config::ChannelConfig::default();
        lower.model = "lower-priority".into();
        lower.priority = 1;
        let mut higher = crate::lua_config::ChannelConfig::default();
        higher.model = "higher-priority".into();
        higher.priority = 2;
        let config = config(vec![lower, higher]);

        assert_eq!(resolve_model("", Some(&config)), "higher-priority");
    }

    #[test]
    fn activating_channel_makes_it_the_selected_channel() {
        let mut lower = crate::lua_config::ChannelConfig::default();
        lower.priority = 1;
        let mut higher = crate::lua_config::ChannelConfig::default();
        higher.priority = 2;
        let mut config = config(vec![lower, higher]);

        assert_eq!(config.activate_channel(0).unwrap().priority, 3);
        assert_eq!(config.active_channel_index(), Some(0));
    }

    #[test]
    fn transcript_drag_selects_visible_text_for_copy() {
        let mut app = App::new(String::new(), String::new(), String::new());
        app.transcript_text_rect = ratatui::layout::Rect::new(10, 5, 6, 2);
        app.transcript_visible_cells = vec![
            "hello ".chars().map(|c| c.to_string()).collect(),
            "world ".chars().map(|c| c.to_string()).collect(),
        ];

        assert!(app.begin_transcript_selection(ratatui::layout::Position::new(10, 5)));
        app.update_transcript_selection(ratatui::layout::Position::new(14, 5));
        let (selected, click) = app.end_transcript_selection(ratatui::layout::Position::new(14, 5));

        assert_eq!(selected.as_deref(), Some("hello"));
        assert_eq!(click, None);
    }

    #[test]
    fn transcript_selection_uses_displayed_page_until_redraw() {
        let mut app = App::new(String::new(), String::new(), String::new());
        app.transcript_text_rect = ratatui::layout::Rect::new(10, 5, 3, 2);
        app.transcript_max_scroll = 4;
        app.transcript_visible_cells = ["abc", "def"]
            .map(|line| line.chars().map(|c| c.to_string()).collect())
            .to_vec();

        assert!(app.begin_transcript_selection(ratatui::layout::Position::new(10, 5)));
        app.scroll_transcript_down(2);
        assert_eq!(app.scroll_offset, 1);
        assert_eq!(app.transcript_visible_cells_offset, 0);

        let (selected, _) = app.end_transcript_selection(ratatui::layout::Position::new(12, 6));
        assert_eq!(selected.as_deref(), Some("abc\ndef"));
    }

    #[test]
    fn transcript_drag_selection_survives_page_scroll() {
        let mut app = App::new(String::new(), String::new(), String::new());
        app.transcript_text_rect = ratatui::layout::Rect::new(10, 5, 3, 2);
        app.transcript_max_scroll = 4;
        app.transcript_visible_cells = ["abc", "def"]
            .map(|line| line.chars().map(|c| c.to_string()).collect())
            .to_vec();

        assert!(app.begin_transcript_selection(ratatui::layout::Position::new(10, 5)));
        app.cache_visible_transcript_rows();

        app.scroll_transcript_down(5);
        app.transcript_visible_cells = ["def", "ghi"]
            .map(|line| line.chars().map(|c| c.to_string()).collect())
            .to_vec();
        app.transcript_visible_cells_offset = app.scroll_offset;
        app.cache_visible_transcript_rows();
        app.scroll_transcript_down(5);
        app.transcript_visible_cells = ["ghi", "jkl"]
            .map(|line| line.chars().map(|c| c.to_string()).collect())
            .to_vec();
        app.transcript_visible_cells_offset = app.scroll_offset;
        app.cache_visible_transcript_rows();

        let (selected, click) = app.end_transcript_selection(ratatui::layout::Position::new(12, 6));
        assert_eq!(selected.as_deref(), Some("abc\ndef\nghi\njkl"));
        assert_eq!(click, None);
        let selection = app.transcript_selection;
        app.scroll_transcript_up(1);
        assert_eq!(app.transcript_selection, selection);
    }

    #[test]
    fn transcript_selection_scroll_bursts_do_not_skip_uncached_rows() {
        let mut app = App::new(String::new(), String::new(), String::new());
        app.transcript_text_rect = ratatui::layout::Rect::new(10, 5, 3, 2);
        app.transcript_max_scroll = 4;
        app.transcript_visible_cells = ["abc", "def"]
            .map(|line| line.chars().map(|c| c.to_string()).collect())
            .to_vec();

        assert!(app.begin_transcript_selection(ratatui::layout::Position::new(10, 5)));
        for _ in 0..8 {
            app.scroll_transcript_down(5);
        }
        assert_eq!(app.scroll_offset, 2);

        app.transcript_visible_cells = ["ghi", "jkl"]
            .map(|line| line.chars().map(|c| c.to_string()).collect())
            .to_vec();
        app.transcript_visible_cells_offset = app.scroll_offset;
        app.cache_visible_transcript_rows();
        for _ in 0..8 {
            app.scroll_transcript_down(5);
        }
        assert_eq!(app.scroll_offset, 4);

        app.transcript_visible_cells = ["mno", "pqr"]
            .map(|line| line.chars().map(|c| c.to_string()).collect())
            .to_vec();
        app.transcript_visible_cells_offset = app.scroll_offset;
        app.cache_visible_transcript_rows();
        let (selected, _) = app.end_transcript_selection(ratatui::layout::Position::new(12, 6));

        assert_eq!(selected.as_deref(), Some("abc\ndef\nghi\njkl\nmno\npqr"));
    }

    #[test]
    fn transcript_click_is_deferred_for_existing_click_actions() {
        let mut app = App::new(String::new(), String::new(), String::new());
        app.transcript_text_rect = ratatui::layout::Rect::new(10, 5, 6, 2);
        let click_pos = ratatui::layout::Position::new(12, 5);

        assert!(app.begin_transcript_selection(click_pos));
        let (selected, click) = app.end_transcript_selection(click_pos);

        assert_eq!(selected, None);
        assert_eq!(click, Some(click_pos));
    }

    #[test]
    fn composer_drag_selects_visible_text_for_copy() {
        let mut app = App::new(String::new(), String::new(), String::new());
        app.composer_text_rect = ratatui::layout::Rect::new(10, 5, 6, 2);
        app.composer_visible_cells = vec![
            "hello ".chars().map(|c| c.to_string()).collect(),
            "world ".chars().map(|c| c.to_string()).collect(),
        ];

        assert!(app.begin_composer_selection(ratatui::layout::Position::new(10, 5)));
        app.update_composer_selection(ratatui::layout::Position::new(14, 5));

        assert_eq!(
            app.end_composer_selection(ratatui::layout::Position::new(14, 5))
                .as_deref(),
            Some("hello")
        );
    }

    #[test]
    fn explicit_model_takes_precedence() {
        let config = config(Vec::new());

        assert_eq!(
            resolve_model("explicit-model", Some(&config)),
            "explicit-model"
        );
    }

    #[test]
    fn lazy_session_skips_empty_persist_and_saves_after_user_prompt() {
        let mut app = App::new(
            "gpt-4o".into(),
            "http://127.0.0.1:4221/v1".into(),
            "http://127.0.0.1:4221".into(),
        );
        assert!(app.take_persist_snapshot().is_none());

        app.record_user_message("Hello world\nsecond line".into());
        assert_eq!(app.session_meta.title, "Hello world");
        let snap = app.take_persist_snapshot().expect("should emit snapshot");
        assert_eq!(snap.messages.len(), 1);
        assert!(app.take_persist_snapshot().is_none());

        app.handle_client_event(ClientEvent::TextDelta("Hi!".into()));
        app.handle_client_event(ClientEvent::StreamDone);
        let snap2 = app
            .take_persist_snapshot()
            .expect("should save after stream done");
        assert_eq!(snap2.messages.len(), 2);
        assert_eq!(snap2.meta.message_count, 2);

        let prev_id = app.session_meta.id.clone();
        app.reset_to_new_session("new");
        assert_ne!(app.session_meta.id, prev_id);
        assert!(!app.session_has_content);
        assert!(app.take_persist_snapshot().is_none());

        app.apply_loaded_session(snap2, None);
        assert_eq!(app.session_meta.id, prev_id);
        assert_eq!(app.messages.len(), 2);
        assert!(app.session_has_content);
        assert!(!app.session_dirty);
    }

    #[test]
    fn cancelled_stream_stops_and_persists_partial_response() {
        let mut app = App::new(String::new(), String::new(), String::new());
        app.record_user_message("hello".into());
        app.handle_client_event(ClientEvent::TextDelta("partial".into()));
        app.handle_client_event(ClientEvent::StreamCancelled);

        assert!(!app.streaming);
        assert_eq!(app.request_status.as_deref(), Some("Cancelled"));
        assert_eq!(app.messages.last().unwrap().content, "partial");
        assert!(app.session_dirty);
    }

    #[test]
    fn pasted_text_is_inserted_at_cursor_with_normalized_newlines() {
        let mut app = App::new(
            "gpt-4o".into(),
            "http://127.0.0.1:4221/v1".into(),
            "http://127.0.0.1:4221".into(),
        );
        app.insert_text("前后");
        app.move_left();
        app.insert_text("中文\r\n输入");

        assert_eq!(app.input, "前中文\n输入后");
        assert_eq!(app.cursor, "前中文\n输入".len());
        assert!(app.composer_follow_cursor);
    }

    #[test]
    fn resume_keeps_active_channel_model_when_configured() {
        let mut app = App::new(
            "active-model".into(),
            "http://127.0.0.1:4221/v1".into(),
            "http://127.0.0.1:4221".into(),
        );
        let mut meta =
            SessionMeta::new("old-1".into(), app.workspace.clone(), "stale-model".into());
        meta.title = "Old chat".into();
        let saved = SavedSession {
            meta,
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "hi".into(),
            }],
            transcript: vec![TranscriptItem::User("hi".into())],
            total_usage: UsageStats::default(),
        };
        app.apply_loaded_session(saved, None);
        assert_eq!(app.model, "active-model");
        assert_eq!(app.session_meta.model, "stale-model");
    }

    #[test]
    fn compaction_and_usage_kernel_events_update_context_tokens() {
        let mut app = App::new(
            "m".into(),
            "http://127.0.0.1:4221/v1".into(),
            "http://127.0.0.1:4221".into(),
        );
        app.context_tokens = 100_000;
        app.context_window_tokens = Some(100_000);

        // 1. 收到 compaction 事件应立即把 ctx 降下来
        app.handle_client_event(ClientEvent::KernelEvents(
            1,
            vec![KernelEvent {
                seq: 1,
                run_id: "r1".into(),
                agent_id: "default".into(),
                kind: "compaction".into(),
                name: String::new(),
                args: String::new(),
                output: "compacted messages 18 -> 5 (pruned_tools=3, truncated=0, freed_bytes=40000, est_tokens=98000->12500)".into(),
                ok: true,
                context_tokens: 0,
            }],
        ));
        assert_eq!(app.context_tokens, 12_500);

        // 2. 收到单步 usage 内核事件应更新为最新真实上下文大小
        app.handle_client_event(ClientEvent::KernelEvents(
            2,
            vec![KernelEvent {
                seq: 2,
                run_id: "r1".into(),
                agent_id: "default".into(),
                kind: "usage".into(),
                name: String::new(),
                args: String::new(),
                output: String::new(),
                ok: true,
                context_tokens: 14_200,
            }],
        ));
        assert_eq!(app.context_tokens, 14_200);

        // 3. 流末尾累加的 ClientEvent::Usage 不应把 ctx 重新覆盖回 290k（100%），但 total_usage 仍正常累加
        app.handle_client_event(ClientEvent::Usage(UsageStats {
            prompt_tokens: 280_000,
            completion_tokens: 10_000,
            total_tokens: 290_000,
        }));
        assert_eq!(app.context_tokens, 14_200);
        assert_eq!(app.total_usage.total_tokens, 290_000);

        // 4. StreamDone 后重置标记，下一轮如果没有内核事件仍能正常回退到 ClientEvent::Usage
        app.handle_client_event(ClientEvent::StreamDone);
        app.handle_client_event(ClientEvent::Usage(UsageStats {
            prompt_tokens: 20_000,
            completion_tokens: 500,
            total_tokens: 20_500,
        }));
        assert_eq!(app.context_tokens, 20_500);
    }

    #[test]
    fn tool_results_match_their_run_when_names_repeat() {
        let mut app = App::new(
            "m".into(),
            "http://127.0.0.1:4221/v1".into(),
            "http://127.0.0.1:4221".into(),
        );
        let event = |run_id: &str, kind: &str, output: &str| KernelEvent {
            seq: 0,
            run_id: run_id.into(),
            agent_id: "default".into(),
            kind: kind.into(),
            name: "same-tool".into(),
            args: String::new(),
            output: output.into(),
            ok: true,
            context_tokens: 0,
        };
        app.handle_client_event(ClientEvent::KernelEvents(
            2,
            vec![
                event("run-a", "tool_start", ""),
                event("run-b", "tool_start", ""),
            ],
        ));
        app.handle_client_event(ClientEvent::KernelEvents(
            4,
            vec![
                event("run-b", "tool_result", "output-b"),
                event("run-a", "tool_result", "output-a"),
            ],
        ));

        let outputs = app
            .transcript
            .iter()
            .filter_map(|item| match item {
                TranscriptItem::Tool {
                    run_id,
                    output,
                    finished,
                    ..
                } if *finished => Some((run_id.as_str(), output.as_str())),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(outputs, [("run-a", "output-a"), ("run-b", "output-b")]);
    }
}
