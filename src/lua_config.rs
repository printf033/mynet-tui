use std::fs;
use std::path::PathBuf;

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

#[derive(Debug, Clone, Default)]
pub struct InboundConfig {
    pub tag: String,
    pub protocol: String,
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointKind {
    Inbound,
    Outbound,
}

#[derive(Debug, Clone, Default)]
pub struct OutboundConfig {
    pub tag: String,
    pub kind: String,
    pub host: String,
    pub port: u16,
    pub url: String,
    pub model: String,
}

#[derive(Debug, Clone)]
pub struct LuaConfigDoc {
    pub path: PathBuf,
    pub lines: Vec<String>,
    pub sections: Vec<ConfigSection>,
    pub inbounds: Vec<InboundConfig>,
    pub outbounds: Vec<OutboundConfig>,
}

pub fn find_config_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("MYNET_CONFIG") {
        let p = PathBuf::from(p);
        if p.exists() {
            return Some(p);
        }
    }
    ["config.lua", "../config.lua", "../../config.lua"]
        .into_iter()
        .map(PathBuf::from)
        .find(|p| p.exists())
}

fn detect_kind(v: &str) -> ValueKind {
    let v = v.trim();
    if matches!(v, "true" | "false") {
        ValueKind::Bool
    } else if v.starts_with('"') && v.ends_with('"') {
        ValueKind::String
    } else if v.parse::<f64>().is_ok() {
        ValueKind::Number
    } else {
        ValueKind::Other
    }
}

impl LuaConfigDoc {
    pub fn load(path: PathBuf) -> Result<Self, String> {
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        let lines: Vec<String> = text.lines().map(str::to_string).collect();
        Ok(Self {
            path,
            sections: parse_sections(&lines),
            inbounds: parse_inbounds(&lines),
            outbounds: parse_outbounds(&lines),
            lines,
        })
    }

    pub fn update_item(&mut self, si: usize, ii: usize, value: String) {
        let Some(item) = self.sections.get_mut(si).and_then(|s| s.items.get_mut(ii)) else {
            return;
        };
        item.value = value.clone();
        item.kind = detect_kind(&value);
        if let Some(line) = self.lines.get_mut(item.line_idx) {
            if let Some(eq) = line.find('=') {
                let comma = line.trim_end().ends_with(',');
                *line = format!("{} {}{}", &line[..=eq], value, if comma { "," } else { "" });
            }
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let mut out = self.lines.join("\n");
        out.push('\n');
        fs::write(&self.path, out)
            .map_err(|e| format!("Failed to write {}: {e}", self.path.display()))
    }

    pub fn endpoint_count(&self, kind: EndpointKind) -> usize {
        match kind {
            EndpointKind::Inbound => self.inbounds.len(),
            EndpointKind::Outbound => self.outbounds.len(),
        }
    }

    pub fn endpoint_fields(kind: EndpointKind) -> &'static [&'static str] {
        match kind {
            EndpointKind::Inbound => &[
                "tag",
                "protocol",
                "host",
                "port",
                "username",
                "password",
                "backlog",
                "idleTimeoutSecs",
                "sniffing",
                "outbound",
                "transport.tls.certFile",
                "transport.tls.keyFile",
                "transport.tls.caFile",
                "transport.tls.ciphers",
                "transport.tls.tls13CipherSuites",
                "transport.tls.alpnProtocols",
                "transport.tls.minVersion",
                "transport.tls.maxVersion",
                "transport.tls.sessionTimeout",
                "transport.tls.enableSessionTickets",
                "transport.tls.numTickets",
                "transport.tls.sessionIdContext",
            ],
            EndpointKind::Outbound => &[
                "tag",
                "type",
                "host",
                "port",
                "url",
                "model",
                "password",
                "transport.tls.certFile",
                "transport.tls.keyFile",
                "transport.tls.caFile",
                "transport.tls.ciphers",
                "transport.tls.tls13CipherSuites",
                "transport.tls.alpnProtocols",
                "transport.tls.minVersion",
                "transport.tls.maxVersion",
                "transport.tls.sessionTimeout",
                "transport.tls.enableSessionTickets",
                "transport.tls.numTickets",
                "transport.tls.sessionIdContext",
            ],
        }
    }

    pub fn endpoint_value(&self, kind: EndpointKind, index: usize, field: &str) -> String {
        if kind == EndpointKind::Inbound && field == "outbound" {
            return self.inbound_outbound(index);
        }
        let section = if kind == EndpointKind::Inbound {
            "inbounds"
        } else {
            "outbounds"
        };
        let Some((start, end)) = endpoint_item_bounds(&self.lines, section, index) else {
            return String::new();
        };
        let (name, range) = if let Some(name) = field.strip_prefix("transport.tls.") {
            (
                name,
                nested_table_bounds(&self.lines, start, end, "transport", "tls"),
            )
        } else {
            (field, Some((start, end)))
        };
        if let Some((a, b)) = range {
            if let Some(i) = find_field_line(&self.lines, a, b, name) {
                return rhs(&self.lines, i);
            }
        }
        match field {
            "sniffing" => "false".into(),
            "transport.tls.enableSessionTickets" => "true".into(),
            "port"
            | "backlog"
            | "idleTimeoutSecs"
            | "transport.tls.minVersion"
            | "transport.tls.maxVersion"
            | "transport.tls.sessionTimeout"
            | "transport.tls.numTickets" => "0".into(),
            _ => "\"\"".into(),
        }
    }

    pub fn inbound_outbound(&self, index: usize) -> String {
        let Some(tag) = self.inbounds.get(index).map(|x| x.tag.as_str()) else {
            return String::new();
        };
        let Some((a, b)) = router_rules_bounds(&self.lines) else {
            return String::new();
        };
        let Some((ra, rb)) = route_rule_for_inbound(&self.lines, a, b, tag) else {
            return String::new();
        };
        (ra..=rb)
            .find_map(|i| {
                let (k, v) = self.lines[i].trim().split_once('=')?;
                (k.trim() == "outbound").then(|| strip_quotes(rhs_line(v)))
            })
            .unwrap_or_default()
    }

    pub fn set_inbound_outbound(&mut self, index: usize, outbound: &str) -> Result<(), String> {
        let tag = self
            .inbounds
            .get(index)
            .ok_or("Inbound not found")?
            .tag
            .clone();
        if outbound.trim().is_empty() {
            return Err("Outbound tag cannot be empty".into());
        }
        if !self.outbounds.iter().any(|x| x.tag == outbound.trim()) {
            return Err(format!("Outbound not found: {outbound}"));
        }
        ensure_router_rule(&mut self.lines, &tag, outbound.trim())?;
        let (a, b) = router_rules_bounds(&self.lines).ok_or("router.rules section not found")?;
        if let Some((ra, rb)) = route_rule_for_inbound(&self.lines, a, b, &tag) {
            if let Some(i) = (ra..=rb).find(|&i| self.lines[i].trim_start().starts_with("outbound"))
            {
                let indent = leading(&self.lines[i]);
                self.lines[i] = format!("{indent}outbound = \"{}\",", escape(outbound.trim()));
            }
        } else {
            self.lines.splice(
                b..b,
                [
                    "        {".into(),
                    format!("            inboundTags = {{ \"{}\" }},", escape(&tag)),
                    format!("            outbound = \"{}\",", escape(outbound.trim())),
                    "        },".into(),
                ],
            );
        }
        Ok(())
    }

    pub fn update_endpoint(
        &mut self,
        kind: EndpointKind,
        index: usize,
        field: &str,
        value: &str,
    ) -> Result<(), String> {
        if !Self::endpoint_fields(kind).contains(&field) {
            return Err(format!("Unsupported endpoint field: {field}"));
        }
        if kind == EndpointKind::Inbound && field == "outbound" {
            return self.set_inbound_outbound(index, value);
        }
        let section = if kind == EndpointKind::Inbound {
            "inbounds"
        } else {
            "outbounds"
        };
        let (start, end) =
            endpoint_item_bounds(&self.lines, section, index).ok_or("Endpoint not found")?;
        let name = field.strip_prefix("transport.tls.").unwrap_or(field);
        let formatted = format_lua_value(name, value);
        let (a, b) = if field.starts_with("transport.tls.") {
            if let Some(bounds) = nested_table_bounds(&self.lines, start, end, "transport", "tls") {
                bounds
            } else {
                create_tls_table(&mut self.lines, start, end, name, &formatted);
                self.refresh();
                return Ok(());
            }
        } else {
            (start, end)
        };
        if let Some(i) = find_field_line(&self.lines, a, b, name) {
            let indent = leading(&self.lines[i]);
            let comma = self.lines[i].trim_end().ends_with(',');
            self.lines[i] = format!(
                "{indent}{name} = {formatted}{}",
                if comma { "," } else { "" }
            );
        } else {
            let indent = leading(&self.lines[a + 1]);
            self.lines
                .insert(b, format!("{indent}{name} = {formatted},"));
        }
        self.refresh();
        Ok(())
    }

    pub fn add_endpoint(&mut self, kind: EndpointKind) -> Result<(), String> {
        let section = if kind == EndpointKind::Inbound {
            "inbounds"
        } else {
            "outbounds"
        };
        let start = self
            .lines
            .iter()
            .position(|l| l.trim_start().starts_with(&format!("{section} ")))
            .ok_or("section not found")?;
        let end = endpoint_section_end(&self.lines, start).ok_or("invalid section")?;
        let item = if kind == EndpointKind::Inbound {
            vec![
                "    {".into(),
                "        tag = \"new-inbound\",".into(),
                "        protocol = \"mixed\", ".replace(" ", ""),
                "        host = \"127.0.0.1\",".into(),
                "        port = 8080,".into(),
                "    },".into(),
            ]
        } else {
            vec![
                "    {".into(),
                "        tag = \"new-outbound\",".into(),
                "        type = \"direct\",".into(),
                "    },".into(),
            ]
        };
        self.lines.splice(end..end, item);
        self.refresh();
        Ok(())
    }

    pub fn remove_endpoint(&mut self, kind: EndpointKind, index: usize) -> Result<(), String> {
        let section = if kind == EndpointKind::Inbound {
            "inbounds"
        } else {
            "outbounds"
        };
        let (a, b) =
            endpoint_item_bounds(&self.lines, section, index).ok_or("Endpoint not found")?;
        self.lines.drain(a..=b);
        self.refresh();
        Ok(())
    }
    pub fn active_model(&self) -> Option<String> {
        // An explicit Agent upstream is authoritative. Do not silently display
        // another outbound's model when that tag is missing or malformed.
        if let Some(tag) = self.agent_upstream_outbound() {
            return self
                .outbounds
                .iter()
                .find(|x| x.tag == tag && !x.model.is_empty())
                .map(|x| x.model.clone());
        }
        self.outbounds
            .iter()
            .find(|x| {
                matches!(x.kind.as_str(), "openai" | "openai-compatible") && !x.model.is_empty()
            })
            .map(|x| x.model.clone())
    }

    fn agent_upstream_outbound(&self) -> Option<String> {
        let start = self.lines.iter().position(|line| {
            line.trim().split_once('=').is_some_and(|(name, rhs)| {
                name.trim() == "agent" && rhs.trim_start().starts_with('{')
            })
        })?;
        let end = endpoint_section_end(&self.lines, start)?;
        (start + 1..end)
            .find_map(|index| {
                let (name, value) = self.lines[index].trim().split_once('=')?;
                (name.trim() == "upstreamOutbound").then(|| strip_quotes(rhs_line(value)))
            })
            .filter(|value| !value.is_empty())
    }
    fn refresh(&mut self) {
        self.sections = parse_sections(&self.lines);
        self.inbounds = parse_inbounds(&self.lines);
        self.outbounds = parse_outbounds(&self.lines);
    }
}

fn leading(s: &str) -> String {
    s.chars().take_while(|c| c.is_whitespace()).collect()
}
fn rhs(lines: &[String], i: usize) -> String {
    lines[i]
        .split_once('=')
        .map(|(_, v)| rhs_line(v))
        .unwrap_or_default()
}
fn rhs_line(v: &str) -> String {
    v.split("--")
        .next()
        .unwrap_or(v)
        .trim()
        .trim_end_matches(',')
        .trim()
        .to_string()
}
fn strip_quotes(v: String) -> String {
    let v = v.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        v[1..v.len() - 1].to_string()
    } else {
        v.to_string()
    }
}
fn escape(v: &str) -> String {
    v.replace('\\', "\\\\").replace('"', "\\\"")
}
fn format_lua_value(field: &str, value: &str) -> String {
    let v = value.trim();
    if matches!(
        field,
        "port"
            | "backlog"
            | "idleTimeoutSecs"
            | "minVersion"
            | "maxVersion"
            | "sessionTimeout"
            | "numTickets"
    ) {
        let parsed = if let Some(hex) = v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
            i64::from_str_radix(hex, 16).ok()
        } else {
            v.parse::<i64>().ok()
        };
        return parsed.unwrap_or(0).to_string();
    }
    if matches!(field, "sniffing" | "enableSessionTickets") {
        return if v.eq_ignore_ascii_case("true") {
            "true"
        } else {
            "false"
        }
        .into();
    }
    if (v.starts_with('"') && v.ends_with('"')) || v == "nil" {
        v.into()
    } else {
        format!("\"{}\"", escape(v))
    }
}

fn parse_sections(lines: &[String]) -> Vec<ConfigSection> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim();
        if let Some((raw_name, rhs)) = t.split_once('=') {
            let name = raw_name.trim();
            if rhs.trim_start().starts_with('{')
                && !rhs.trim().ends_with('}')
                && !name.is_empty()
                && !name.contains(char::is_whitespace)
            {
                let start = i;
                let end = endpoint_section_end(lines, start).unwrap_or(start);
                let mut items = Vec::new();
                for j in start + 1..end {
                    let x = lines[j].trim();
                    if let Some((k, v)) = x.split_once('=') {
                        let k = k.trim();
                        if !k.is_empty() && !v.trim_start().starts_with('{') {
                            let val = rhs_line(v);
                            items.push(ConfigItem {
                                key: k.into(),
                                value: val.clone(),
                                kind: detect_kind(&val),
                                hot: true,
                                comment: String::new(),
                                line_idx: j,
                            });
                        }
                    }
                }
                out.push(ConfigSection {
                    name: name.into(),
                    items,
                });
                i = end;
            }
        }
        i += 1;
    }
    out
}
fn parse_inbounds(lines: &[String]) -> Vec<InboundConfig> {
    parse_endpoints(lines, "inbounds", false)
        .into_iter()
        .map(|m| InboundConfig {
            tag: m
                .get("tag")
                .map(|x| strip_quotes(x.clone()))
                .unwrap_or_default(),
            protocol: m
                .get("protocol")
                .or_else(|| m.get("type"))
                .map(|x| strip_quotes(x.clone()))
                .unwrap_or_default(),
            host: m
                .get("host")
                .map(|x| strip_quotes(x.clone()))
                .unwrap_or_else(|| "0.0.0.0".into()),
            port: m.get("port").and_then(|x| x.parse().ok()).unwrap_or(0),
        })
        .collect()
}
fn parse_outbounds(lines: &[String]) -> Vec<OutboundConfig> {
    parse_endpoints(lines, "outbounds", true)
        .into_iter()
        .map(|m| OutboundConfig {
            tag: m
                .get("tag")
                .map(|x| strip_quotes(x.clone()))
                .unwrap_or_default(),
            kind: m
                .get("type")
                .map(|x| strip_quotes(x.clone()))
                .unwrap_or_default(),
            host: m
                .get("host")
                .map(|x| strip_quotes(x.clone()))
                .unwrap_or_default(),
            port: m.get("port").and_then(|x| x.parse().ok()).unwrap_or(0),
            url: m
                .get("url")
                .map(|x| strip_quotes(x.clone()))
                .unwrap_or_default(),
            model: m
                .get("model")
                .or_else(|| m.get("defaultModel"))
                .map(|x| strip_quotes(x.clone()))
                .unwrap_or_default(),
        })
        .collect()
}
fn parse_endpoints(
    lines: &[String],
    section: &str,
    _out: bool,
) -> Vec<std::collections::HashMap<String, String>> {
    let Some(s) = lines
        .iter()
        .position(|l| l.trim_start().starts_with(&format!("{section} ")))
    else {
        return vec![];
    };
    let Some(e) = endpoint_section_end(lines, s) else {
        return vec![];
    };
    let mut out = Vec::new();
    let mut i = s + 1;
    while i < e {
        if lines[i].trim().starts_with('{') {
            let a = i;
            let b = matching_brace(lines, i, e);
            let mut m = std::collections::HashMap::new();
            for l in &lines[a..=b] {
                if let Some((k, v)) = l.trim().split_once('=') {
                    m.insert(k.trim().into(), rhs_line(v));
                }
            }
            out.push(m);
            i = b + 1
        } else {
            i += 1
        }
    }
    out
}
fn matching_brace(lines: &[String], start: usize, end: usize) -> usize {
    let mut d = 0;
    for i in start..=end {
        d += lines[i].matches('{').count() as i32;
        d -= lines[i].matches('}').count() as i32;
        if d == 0 {
            return i;
        }
    }
    end
}
fn endpoint_section_end(lines: &[String], start: usize) -> Option<usize> {
    let mut d = 0;
    for i in start..lines.len() {
        let t = lines[i].trim();
        if t.starts_with("--") {
            continue;
        }
        d += t.matches('{').count() as i32;
        d -= t.matches('}').count() as i32;
        if i > start && d == 0 {
            return Some(i);
        }
    }
    None
}
fn endpoint_item_bounds(lines: &[String], section: &str, wanted: usize) -> Option<(usize, usize)> {
    let s = lines
        .iter()
        .position(|l| l.trim_start().starts_with(&format!("{section} ")))?;
    let e = endpoint_section_end(lines, s)?;
    let mut n = 0;
    let mut i = s + 1;
    while i < e {
        if lines[i].trim().starts_with('{') {
            let b = matching_brace(lines, i, e);
            if n == wanted {
                return Some((i, b));
            }
            n += 1;
            i = b + 1
        } else {
            i += 1
        }
    }
    None
}
fn find_field_line(lines: &[String], a: usize, b: usize, name: &str) -> Option<usize> {
    (a..=b).find(|&i| {
        lines[i]
            .trim()
            .split_once('=')
            .is_some_and(|(k, _)| k.trim() == name)
    })
}
fn nested_table_bounds(
    lines: &[String],
    a: usize,
    b: usize,
    outer: &str,
    inner: &str,
) -> Option<(usize, usize)> {
    let o = find_field_line(lines, a, b, outer)?;
    let e = matching_brace(lines, o, b);
    let i = find_field_line(lines, o + 1, e, inner)?;
    Some((i, matching_brace(lines, i, e)))
}
fn create_tls_table(lines: &mut Vec<String>, a: usize, b: usize, name: &str, value: &str) {
    let tls_fields = [
        ("certFile", "\"\""),
        ("keyFile", "\"\""),
        ("caFile", "\"/etc/ssl/certs/ca-certificates.crt\""),
        ("minVersion", "0x0303"),
        ("maxVersion", "0"),
        ("ciphers", "\"\""),
        ("tls13CipherSuites", "\"\""),
        ("alpnProtocols", "\"\""),
        ("sessionTimeout", "3600"),
        ("enableSessionTickets", "true"),
        ("numTickets", "2"),
        ("sessionIdContext", "\"mynet\""),
    ];
    let mut block: Vec<String> = vec!["tls = {".into()];
    for (field, default_value) in tls_fields {
        let rendered = if field == name { value } else { default_value };
        block.push(format!("    {field} = {rendered},"));
    }
    block.push("},".into());
    if let Some(transport_start) = find_field_line(lines, a, b, "transport")
        && lines[transport_start].contains('{')
    {
        let transport_end = matching_brace(lines, transport_start, b);
        let indent = format!("{}    ", leading(&lines[transport_start]));
        for line in &mut block {
            *line = format!("{indent}{line}");
        }
        lines.splice(transport_end..transport_end, block);
    } else {
        let indent = leading(&lines[a + 1]);
        let mut transport = vec![format!("{indent}transport = {{")];
        transport.extend(block.into_iter().map(|line| format!("{indent}    {line}")));
        transport.push(format!("{indent}}},"));
        lines.splice(b..b, transport);
    }
}
fn router_rules_bounds(lines: &[String]) -> Option<(usize, usize)> {
    let r = lines
        .iter()
        .position(|l| l.trim_start().starts_with("router "))?;
    let e = endpoint_section_end(lines, r)?;
    let s = lines
        .iter()
        .enumerate()
        .skip(r)
        .take(e - r)
        .find(|(_, l)| l.trim_start().starts_with("rules "))
        .map(|(i, _)| i)?;
    Some((s, endpoint_section_end(lines, s)?))
}
fn route_rule_for_inbound(
    lines: &[String],
    a: usize,
    b: usize,
    tag: &str,
) -> Option<(usize, usize)> {
    let mut i = a + 1;
    while i < b {
        if lines[i].trim().starts_with('{') {
            let e = matching_brace(lines, i, b);
            if lines[i..=e]
                .iter()
                .any(|l| l.contains("inboundTags") && l.contains(tag))
            {
                return Some((i, e));
            }
            i = e + 1
        } else {
            i += 1
        }
    }
    None
}
fn ensure_router_rule(lines: &mut Vec<String>, tag: &str, out: &str) -> Result<(), String> {
    if router_rules_bounds(lines).is_some() {
        return Ok(());
    }
    lines.extend([
        "".into(),
        "router = {".into(),
        "    rules = {".into(),
        format!(
            "        {{ inboundTags = {{ \"{}\" }}, outbound = \"{}\" }},",
            escape(tag),
            escape(out)
        ),
        "    },".into(),
        "}".into(),
    ]);
    Ok(())
}
