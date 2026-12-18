use crate::client::{
    AgentInfo, ChatMessage, ClientEvent, KernelEvent, NetworkSnapshot, UsageStats,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Chat,
    Network,
    Config,
    Channels,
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
            enabled: self.enabled,
            priority: self.priority.trim().parse::<i32>().unwrap_or(1),
        }
    }
}

#[derive(Debug, Clone)]
pub enum TranscriptItem {
    User(String),
    Assistant {
        reasoning: String,
        content: String,
        raw: String,
    },
    Tool {
        agent_id: String,
        name: String,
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
        name: "/raw",
        desc: "Toggle full raw network response in transcript",
        takes_arg: false,
    },
    SlashCommand {
        name: "/reload",
        desc: "Hot-reload mynet kernel Lua configuration",
        takes_arg: false,
    },
    SlashCommand {
        name: "/pull_net",
        desc: "Pull subscription to ./local/ (/pull_net [url])",
        takes_arg: true,
    },
    SlashCommand {
        name: "/model",
        desc: "Switch target model or agent (/model <name>)",
        takes_arg: true,
    },
    SlashCommand {
        name: "/clear",
        desc: "Clear transcript and history",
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
    pub streaming: bool,
    pub show_raw_response: bool,
    pub spinner_tick: usize,
    pub scroll_offset: u16,
    pub transcript_max_scroll: u16,
    pub auto_scroll: bool,
    pub text_selection_mode: bool,
    pub transcript_rect: ratatui::layout::Rect,
    pub transcript_bottom_button_rect: ratatui::layout::Rect,
    pub composer_rect: ratatui::layout::Rect,
    pub last_event_seq: u64,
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
            streaming: false,
            show_raw_response: false,
            spinner_tick: 0,
            scroll_offset: 0,
            transcript_max_scroll: 0,
            auto_scroll: true,
            text_selection_mode: false,
            transcript_rect: ratatui::layout::Rect::default(),
            transcript_bottom_button_rect: ratatui::layout::Rect::default(),
            composer_rect: ratatui::layout::Rect::default(),
            last_event_seq: 0,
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
        self.input.insert(self.cursor, c);
        self.cursor += c.len_utf8();
        self.cmd_selected = 0;
    }

    pub fn backspace(&mut self) {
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
    }

    pub fn move_left(&mut self) {
        if self.cursor > 0 {
            self.cursor = self.input[..self.cursor]
                .char_indices()
                .next_back()
                .map(|(idx, _)| idx)
                .unwrap_or(0);
        }
    }

    pub fn move_right(&mut self) {
        if self.cursor < self.input.len()
            && let Some(ch) = self.input[self.cursor..].chars().next()
        {
            self.cursor += ch.len_utf8();
        }
    }

    pub fn history_prev(&mut self) {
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
    }

    pub fn history_next(&mut self) {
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
    }

    pub fn take_input(&mut self) -> String {
        let s = std::mem::take(&mut self.input);
        self.cursor = 0;
        self.history_idx = None;
        let trimmed = s.trim().to_string();
        if !trimmed.is_empty() && self.history.last().is_none_or(|last| last != &trimmed) {
            self.history.push(trimmed.clone());
        }
        trimmed
    }

    pub fn scroll_transcript_up(&mut self, amount: u16) {
        self.auto_scroll = false;
        self.scroll_offset = self.scroll_offset.saturating_sub(amount);
    }

    pub fn scroll_transcript_down(&mut self, amount: u16) {
        self.scroll_offset = self
            .scroll_offset
            .saturating_add(amount)
            .min(self.transcript_max_scroll);
        self.auto_scroll = self.scroll_offset == self.transcript_max_scroll;
    }

    pub fn jump_to_transcript_bottom(&mut self) {
        self.scroll_offset = self.transcript_max_scroll;
        self.auto_scroll = true;
    }

    pub fn handle_client_event(&mut self, ev: ClientEvent) {
        match ev {
            ClientEvent::ReasoningDelta(r) => {
                self.ensure_assistant_tail();
                if let Some(TranscriptItem::Assistant { reasoning, .. }) =
                    self.transcript.last_mut()
                {
                    reasoning.push_str(&r);
                }
            }
            ClientEvent::TextDelta(t) => {
                self.ensure_assistant_tail();
                if let Some(TranscriptItem::Assistant { content, .. }) = self.transcript.last_mut()
                {
                    content.push_str(&t);
                }
            }
            ClientEvent::RawResponse(raw) => {
                self.ensure_assistant_tail();
                if let Some(TranscriptItem::Assistant {
                    raw: transcript_raw,
                    ..
                }) = self.transcript.last_mut()
                {
                    transcript_raw.push_str(&raw);
                }
            }
            ClientEvent::Usage(u) => {
                if u.prompt_tokens > 0 {
                    self.context_tokens = u.prompt_tokens;
                }
                self.total_usage.prompt_tokens += u.prompt_tokens;
                self.total_usage.completion_tokens += u.completion_tokens;
                self.total_usage.total_tokens += u.total_tokens;
            }
            ClientEvent::ContextWindowUpdated(limit) => {
                self.context_window_tokens = Some(limit);
            }
            ClientEvent::StreamDone => {
                self.streaming = false;
                if let Some(TranscriptItem::Assistant { content, .. }) = self.transcript.last()
                    && !content.is_empty()
                {
                    self.messages.push(ChatMessage {
                        role: "assistant".into(),
                        content: content.clone(),
                    });
                }
            }
            ClientEvent::StreamError(err) => {
                self.streaming = false;
                self.transcript
                    .push(TranscriptItem::System(format!("Error: {err}")));
            }
            ClientEvent::KernelEvents(latest, events) => {
                self.last_event_seq = latest;
                for ke in events {
                    self.apply_kernel_event(ke);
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
                raw: String::new(),
            });
        }
    }

    fn apply_kernel_event(&mut self, ke: KernelEvent) {
        match ke.kind.as_str() {
            "tool_start" => {
                self.transcript.push(TranscriptItem::Tool {
                    agent_id: ke.agent_id,
                    name: ke.name,
                    output: ke.output,
                    ok: true,
                    finished: false,
                });
            }
            "tool_result" => {
                if let Some(TranscriptItem::Tool {
                    output,
                    ok,
                    finished,
                    ..
                }) = self.transcript.iter_mut().rev().find(|item| {
                    matches!(item, TranscriptItem::Tool { name, finished: false, .. } if *name == ke.name)
                }) {
                    *output = ke.output;
                    *ok = ke.ok;
                    *finished = true;
                } else {
                    self.transcript.push(TranscriptItem::Tool {
                        agent_id: ke.agent_id,
                        name: ke.name,
                        output: ke.output,
                        ok: ke.ok,
                        finished: true,
                    });
                }
            }
            "compaction" => {
                self.transcript
                    .push(TranscriptItem::System(format!("[compact] {}", ke.output)));
            }
            _ => {}
        }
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
    fn explicit_model_takes_precedence() {
        let config = config(Vec::new());

        assert_eq!(
            resolve_model("explicit-model", Some(&config)),
            "explicit-model"
        );
    }
}
