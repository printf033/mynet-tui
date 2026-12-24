use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueKind {
    Bool,
    Number,
    String,
    Other,
}

#[derive(Debug, Clone)]
pub struct ConfigItem {
    pub key: String,
    pub value: String,
    pub kind: ValueKind,
    pub hot: bool,
    pub comment: String,
    pub line_idx: usize,
}

#[derive(Debug, Clone)]
pub struct ConfigSection {
    pub name: String,
    pub items: Vec<ConfigItem>,
}

#[derive(Debug, Clone)]
pub struct ChannelConfig {
    pub name: String,
    pub provider: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub max_context_tokens: u32,
    pub enabled: bool,
    pub priority: i32,
}

impl Default for ChannelConfig {
    fn default() -> Self {
        Self {
            name: "new-channel".to_string(),
            provider: "openai-compatible".to_string(),
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: String::new(),
            model: "gpt-4o".to_string(),
            max_context_tokens: 0,
            enabled: true,
            priority: 1,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LuaConfigDoc {
    pub path: PathBuf,
    pub lines: Vec<String>,
    pub sections: Vec<ConfigSection>,
    pub channels: Vec<ChannelConfig>,
}

pub fn find_config_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("MYNET_CONFIG") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return Some(pb);
        }
    }
    let candidates = ["config.lua", "../config.lua", "../../config.lua"];
    for c in candidates {
        let p = Path::new(c);
        if p.exists() {
            return Some(p.to_path_buf());
        }
    }
    None
}

fn detect_kind(val: &str) -> ValueKind {
    let v = val.trim();
    if v == "true" || v == "false" {
        ValueKind::Bool
    } else if v.starts_with('"') && v.ends_with('"') && v.len() >= 2 {
        ValueKind::String
    } else if v.parse::<f64>().is_ok() {
        ValueKind::Number
    } else {
        ValueKind::Other
    }
}

impl LuaConfigDoc {
    pub fn load(path: PathBuf) -> Result<Self, String> {
        let content = fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        let lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
        let mut sections: Vec<ConfigSection> = Vec::new();
        let mut current_section: Option<ConfigSection> = None;
        let mut brace_depth: i32 = 0;
        let mut pending_comment = String::new();
        let mut pending_hot = false;

        for (idx, raw_line) in lines.iter().enumerate() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                pending_comment.clear();
                pending_hot = false;
                continue;
            }
            if trimmed.starts_with("--") {
                let c = trimmed.trim_start_matches('-').trim();
                if c.contains("[热]") {
                    pending_hot = true;
                } else if c.contains("[启动]") {
                    pending_hot = false;
                }
                if !c.starts_with("---") {
                    if !pending_comment.is_empty() {
                        pending_comment.push(' ');
                    }
                    pending_comment.push_str(c);
                }
                continue;
            }

            if brace_depth == 0 {
                // Check for top-level section: `name = {`
                if let Some(eq_pos) = trimmed.find('=') {
                    let name = trimmed[..eq_pos].trim();
                    let rhs = trimmed[eq_pos + 1..].trim();
                    if rhs.starts_with('{') && !rhs.ends_with('}') && !name.is_empty() {
                        current_section = Some(ConfigSection {
                            name: name.to_string(),
                            items: Vec::new(),
                        });
                        brace_depth = 1;
                        pending_comment.clear();
                        pending_hot = false;
                        continue;
                    }
                }
            } else if brace_depth == 1 {
                if trimmed == "}" || trimmed == "}," {
                    if let Some(sec) = current_section.take() {
                        sections.push(sec);
                    }
                    brace_depth = 0;
                    pending_comment.clear();
                    pending_hot = false;
                    continue;
                }

                // Parse `key = value` (only single-line simple values)
                if let Some(eq_pos) = trimmed.find('=') {
                    let key = trimmed[..eq_pos].trim();
                    let mut rhs = trimmed[eq_pos + 1..].trim();
                    // Strip trailing inline comment if not inside quotes
                    if !rhs.starts_with('"') {
                        if let Some(cpos) = rhs.find("--") {
                            rhs = rhs[..cpos].trim();
                        }
                    }
                    let rhs_clean = rhs.trim_end_matches(',').trim();
                    if !key.is_empty() && !rhs_clean.starts_with('{') {
                        let kind = detect_kind(rhs_clean);
                        if let Some(sec) = current_section.as_mut() {
                            sec.items.push(ConfigItem {
                                key: key.to_string(),
                                value: rhs_clean.to_string(),
                                kind,
                                hot: pending_hot,
                                comment: pending_comment.clone(),
                                line_idx: idx,
                            });
                        }
                    } else {
                        // Nested table, track brace depth
                        let opens = trimmed.matches('{').count() as i32;
                        let closes = trimmed.matches('}').count() as i32;
                        brace_depth += opens - closes;
                    }
                    pending_comment.clear();
                    pending_hot = false;
                    continue;
                }
            } else {
                let opens = trimmed.matches('{').count() as i32;
                let closes = trimmed.matches('}').count() as i32;
                brace_depth += opens - closes;
            }

            pending_comment.clear();
            pending_hot = false;
        }

        let channels = parse_channels(&lines);

        Ok(Self {
            path,
            lines,
            sections,
            channels,
        })
    }

    pub fn update_item(&mut self, sec_idx: usize, item_idx: usize, new_val: String) {
        let Some(sec) = self.sections.get_mut(sec_idx) else {
            return;
        };
        let Some(item) = sec.items.get_mut(item_idx) else {
            return;
        };
        item.value = new_val.clone();
        item.kind = detect_kind(&new_val);

        if let Some(line) = self.lines.get_mut(item.line_idx) {
            if let Some(eq_pos) = line.find('=') {
                let prefix = &line[..=eq_pos];
                let rhs = line[eq_pos + 1..].trim();
                let has_comma = rhs.trim_end().ends_with(',');
                let comma = if has_comma { "," } else { "" };
                *line = format!("{prefix} {new_val}{comma}");
            }
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let mut out = self.lines.join("\n");
        out.push('\n');
        fs::write(&self.path, out)
            .map_err(|e| format!("Failed to write {}: {e}", self.path.display()))
    }

    pub fn active_channel_index(&self) -> Option<usize> {
        self.channels
            .iter()
            .enumerate()
            .filter(|(_, ch)| ch.enabled && !ch.base_url.is_empty() && !ch.model.is_empty())
            .max_by_key(|(_, ch)| ch.priority)
            .map(|(idx, _)| idx)
    }

    pub fn activate_channel(&mut self, idx: usize) -> Option<ChannelConfig> {
        let channel = self.channels.get_mut(idx)?;
        if !channel.enabled || channel.base_url.is_empty() || channel.model.is_empty() {
            return None;
        }

        let max_priority = self
            .channels
            .iter()
            .filter(|ch| ch.enabled)
            .map(|ch| ch.priority)
            .max();
        if max_priority == Some(i32::MAX) {
            for channel in self.channels.iter_mut().filter(|ch| ch.enabled) {
                channel.priority = 0;
            }
            self.channels[idx].priority = 1;
        } else {
            self.channels[idx].priority = max_priority.unwrap_or(0) + 1;
        }
        Some(self.channels[idx].clone())
    }

    pub fn save_channels(&mut self) -> Result<(), String> {
        let mut new_block = Vec::new();
        new_block.push("channels = {".to_string());
        for ch in &self.channels {
            new_block.push("    {".to_string());
            new_block.push(format!("        name = \"{}\",", escape_lua_str(&ch.name)));
            new_block.push(format!(
                "        provider = \"{}\",",
                escape_lua_str(&ch.provider)
            ));
            new_block.push(format!(
                "        baseUrl = \"{}\",",
                escape_lua_str(&ch.base_url)
            ));
            new_block.push(format!(
                "        apiKey = \"{}\",",
                escape_lua_str(&ch.api_key)
            ));
            new_block.push(format!(
                "        model = \"{}\",",
                escape_lua_str(&ch.model)
            ));
            new_block.push(format!(
                "        maxContextTokens = {},",
                ch.max_context_tokens
            ));
            new_block.push(format!("        enabled = {},", ch.enabled));
            new_block.push(format!("        priority = {},", ch.priority));
            new_block.push("    },".to_string());
        }
        new_block.push("}".to_string());

        let mut start_idx = None;
        let mut end_idx = None;
        let mut depth = 0i32;
        for (i, line) in self.lines.iter().enumerate() {
            let trimmed = line.trim();
            if start_idx.is_none() {
                if trimmed.starts_with("channels") && trimmed.contains('=') && trimmed.contains('{')
                {
                    let after_eq = trimmed.split_once('=').map(|(_, r)| r.trim()).unwrap_or("");
                    if after_eq.starts_with('{') {
                        start_idx = Some(i);
                        depth = trimmed.matches('{').count() as i32
                            - trimmed.matches('}').count() as i32;
                        if depth <= 0 {
                            end_idx = Some(i);
                            break;
                        }
                    }
                }
            } else {
                depth += trimmed.matches('{').count() as i32 - trimmed.matches('}').count() as i32;
                if depth <= 0 {
                    end_idx = Some(i);
                    break;
                }
            }
        }

        match (start_idx, end_idx) {
            (Some(s), Some(e)) => {
                self.lines.splice(s..=e, new_block);
            }
            _ => {
                self.lines.push(String::new());
                self.lines.extend(new_block);
            }
        }

        self.save()
    }
}

fn strip_lua_quotes(s: &str) -> &str {
    let t = s.trim();
    if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

fn escape_lua_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn parse_channels(lines: &[String]) -> Vec<ChannelConfig> {
    let mut channels = Vec::new();
    let mut in_channels = false;
    let mut depth = 0i32;
    let mut current: Option<ChannelConfig> = None;

    for raw in lines {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with("--") {
            continue;
        }
        if !in_channels {
            if trimmed.starts_with("channels") && trimmed.contains('=') && trimmed.contains('{') {
                let after_eq = trimmed.split_once('=').map(|(_, r)| r.trim()).unwrap_or("");
                if after_eq.starts_with('{') {
                    in_channels = true;
                    depth =
                        trimmed.matches('{').count() as i32 - trimmed.matches('}').count() as i32;
                    if depth <= 0 {
                        in_channels = false;
                    }
                }
            }
            continue;
        }

        let opens = trimmed.matches('{').count() as i32;
        let closes = trimmed.matches('}').count() as i32;

        if depth == 1 && trimmed.starts_with('{') {
            current = Some(ChannelConfig::default());
            depth += opens - closes;
            if depth == 1 {
                if let Some(ch) = current.take() {
                    channels.push(ch);
                }
            }
            continue;
        }

        if depth == 2 {
            if trimmed == "}" || trimmed == "}," {
                if let Some(ch) = current.take() {
                    channels.push(ch);
                }
                depth += opens - closes;
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                let key = k.trim();
                let val_raw = v.trim().trim_end_matches(',').trim();
                let val_str = strip_lua_quotes(val_raw).to_string();
                if let Some(ch) = current.as_mut() {
                    match key {
                        "name" => ch.name = val_str,
                        "provider" => ch.provider = val_str,
                        "baseUrl" => ch.base_url = val_str,
                        "apiKey" => ch.api_key = val_str,
                        "model" => ch.model = val_str,
                        "maxContextTokens" => {
                            ch.max_context_tokens = val_raw.parse::<u32>().unwrap_or(0)
                        }
                        "enabled" => ch.enabled = val_raw == "true",
                        "priority" => ch.priority = val_raw.parse::<i32>().unwrap_or(1),
                        _ => {}
                    }
                }
            }
        }

        depth += opens - closes;
        if depth <= 0 {
            if let Some(ch) = current.take() {
                channels.push(ch);
            }
            break;
        }
    }

    channels
}

#[cfg(test)]
mod tests {
    use super::parse_channels;

    #[test]
    fn parses_channel_context_window() {
        let lines = [
            "channels = {",
            "  {",
            "    name = \"qwen\",",
            "    maxContextTokens = 65536,",
            "  },",
            "}",
        ]
        .map(str::to_string);

        let channels = parse_channels(&lines);

        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].max_context_tokens, 65_536);
    }
}
