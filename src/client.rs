use futures_util::StreamExt;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct UsageStats {
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AgentInfo {
    pub id: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub workspace: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AgentsSnapshot {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, rename = "defaultAgent")]
    pub default_agent: String,
    #[serde(default)]
    pub agents: Vec<AgentInfo>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KernelEvent {
    pub seq: u64,
    #[serde(default, rename = "runId")]
    pub run_id: String,
    #[serde(default, rename = "agentId")]
    pub agent_id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub ok: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ConnectionRow {
    pub id: String,
    pub network: String,
    pub target: String,
    pub outbound: String,
    pub upload: u64,
    pub download: u64,
}

#[derive(Debug, Clone, Default)]
pub struct ProxyRow {
    pub name: String,
    pub kind: String,
    pub selected: String,
}

#[derive(Debug, Clone, Default)]
pub struct NetworkSnapshot {
    pub online: bool,
    pub up_rate: u64,
    pub down_rate: u64,
    pub upload_total: u64,
    pub download_total: u64,
    pub rules_count: usize,
    pub proxies: Vec<ProxyRow>,
    pub connections: Vec<ConnectionRow>,
}

#[derive(Debug, Clone)]
pub enum ClientEvent {
    ReasoningDelta(String),
    TextDelta(String),
    RawResponse(String),
    Usage(UsageStats),
    ContextWindowUpdated(u64),
    StreamDone,
    StreamError(String),
    KernelEvents(u64, Vec<KernelEvent>),
    AgentsUpdated(AgentsSnapshot),
    NetworkUpdated(NetworkSnapshot),
    PullNetResult(String),
    NodeTested {
        group: String,
        node: String,
        latency_ms: i64,
    },
}

#[derive(Clone)]
pub struct MynetClient {
    http: reqwest::Client,
    openai_base: String,
    clash_base: String,
    api_key: String,
    clash_secret: String,
}

impl MynetClient {
    pub fn new(
        openai_base: String,
        clash_base: String,
        api_key: String,
        clash_secret: String,
    ) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            http,
            openai_base: openai_base.trim_end_matches('/').to_string(),
            clash_base: clash_base.trim_end_matches('/').to_string(),
            api_key,
            clash_secret,
        }
    }

    fn openai_headers(&self) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if !self.api_key.is_empty()
            && let Ok(val) = HeaderValue::from_str(&format!("Bearer {}", self.api_key))
        {
            h.insert(AUTHORIZATION, val);
        }
        h
    }

    fn clash_headers(&self) -> HeaderMap {
        let mut h = HeaderMap::new();
        if !self.clash_secret.is_empty()
            && let Ok(val) = HeaderValue::from_str(&format!("Bearer {}", self.clash_secret))
        {
            h.insert(AUTHORIZATION, val);
        }
        h
    }

    pub async fn fetch_model_context_window(&self, model: &str) -> Result<u64, String> {
        fn context_limit_from_value(value: &serde_json::Value) -> Option<u64> {
            fn context_limit_recursive(value: &serde_json::Value) -> Option<u64> {
                match value {
                    serde_json::Value::Object(map) => {
                        for key in [
                            "context_window",
                            "contextWindow",
                            "context_length",
                            "contextLength",
                            "max_context",
                            "maxContext",
                            "max_context_length",
                            "maxContextLength",
                            "max_context_tokens",
                            "maxContextTokens",
                            "input_token_limit",
                            "inputTokenLimit",
                        ] {
                            if let Some(n) = map
                                .get(key)
                                .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
                            {
                                return Some(n);
                            }
                        }
                        for child in map.values() {
                            if let Some(n) = context_limit_recursive(child) {
                                return Some(n);
                            }
                        }
                    }
                    serde_json::Value::Array(items) => {
                        for item in items {
                            if let Some(n) = context_limit_recursive(item) {
                                return Some(n);
                            }
                        }
                    }
                    _ => {}
                }
                None
            }
            context_limit_recursive(value)
        }

        let url = format!("{}/models", self.openai_base);
        let resp = self
            .http
            .get(&url)
            .headers(self.openai_headers())
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }

        let headers_limit = resp
            .headers()
            .get("x-context-window")
            .and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok());
        let val = resp
            .json::<serde_json::Value>()
            .await
            .map_err(|e| e.to_string())?;

        if let Some(n) = headers_limit {
            return Ok(n);
        }

        let empty_models: Vec<serde_json::Value> = Vec::new();
        let models = val
            .get("data")
            .and_then(|v| v.as_array())
            .unwrap_or(&empty_models);
        let exact = models.iter().find(|entry| {
            entry
                .get("id")
                .and_then(|v| v.as_str())
                .is_some_and(|id| id == model)
        });
        if let Some(entry) = exact
            && let Some(n) = context_limit_from_value(entry)
        {
            return Ok(n);
        }

        if let Some(n) = context_limit_from_value(&val) {
            return Ok(n);
        }
        Err("model context window metadata not found".to_string())
    }

    pub async fn fetch_agents(&self) -> Result<AgentsSnapshot, String> {
        let url = format!("{}/agents", self.clash_base);
        let resp = self
            .http
            .get(&url)
            .headers(self.clash_headers())
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.json::<AgentsSnapshot>()
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn fetch_network_snapshot(&self) -> Result<NetworkSnapshot, String> {
        let mut snap = NetworkSnapshot::default();

        if let Ok(resp) = self
            .http
            .get(format!("{}/traffic", self.clash_base))
            .headers(self.clash_headers())
            .send()
            .await
            && resp.status().is_success()
            && let Ok(v) = resp.json::<serde_json::Value>().await
        {
            snap.online = true;
            snap.up_rate = v["up"].as_u64().unwrap_or(0);
            snap.down_rate = v["down"].as_u64().unwrap_or(0);
        }

        if let Ok(resp) = self
            .http
            .get(format!("{}/connections", self.clash_base))
            .headers(self.clash_headers())
            .send()
            .await
            && resp.status().is_success()
            && let Ok(v) = resp.json::<serde_json::Value>().await
        {
            snap.online = true;
            snap.upload_total = v["uploadTotal"].as_u64().unwrap_or(0);
            snap.download_total = v["downloadTotal"].as_u64().unwrap_or(0);
            if let Some(arr) = v["connections"].as_array() {
                for c in arr {
                    let host = c["metadata"]["host"].as_str().unwrap_or("");
                    let port = c["metadata"]["destinationPort"].as_str().unwrap_or("");
                    let target = if host.is_empty() {
                        "-".to_string()
                    } else if port.is_empty() {
                        host.to_string()
                    } else {
                        format!("{host}:{port}")
                    };
                    let outbound = c["chains"]
                        .as_array()
                        .and_then(|ch| ch.first())
                        .and_then(|s| s.as_str())
                        .unwrap_or("direct")
                        .to_string();
                    snap.connections.push(ConnectionRow {
                        id: c["id"].as_str().unwrap_or("").to_string(),
                        network: c["metadata"]["network"]
                            .as_str()
                            .unwrap_or("tcp")
                            .to_string(),
                        target,
                        outbound,
                        upload: c["upload"].as_u64().unwrap_or(0),
                        download: c["download"].as_u64().unwrap_or(0),
                    });
                }
            }
        }

        if let Ok(resp) = self
            .http
            .get(format!("{}/proxies", self.clash_base))
            .headers(self.clash_headers())
            .send()
            .await
            && resp.status().is_success()
            && let Ok(v) = resp.json::<serde_json::Value>().await
            && let Some(obj) = v["proxies"].as_object()
        {
            for (name, info) in obj {
                snap.proxies.push(ProxyRow {
                    name: name.clone(),
                    kind: info["type"].as_str().unwrap_or("-").to_string(),
                    selected: info["now"].as_str().unwrap_or("-").to_string(),
                });
            }
            snap.proxies.sort_by(|a, b| a.name.cmp(&b.name));
        }

        if let Ok(resp) = self
            .http
            .get(format!("{}/rules", self.clash_base))
            .headers(self.clash_headers())
            .send()
            .await
            && resp.status().is_success()
            && let Ok(v) = resp.json::<serde_json::Value>().await
        {
            snap.rules_count = v["rules"].as_array().map(|a| a.len()).unwrap_or(0);
        }

        Ok(snap)
    }

    pub async fn fetch_agent_events(
        &self,
        since_seq: u64,
    ) -> Result<(u64, Vec<KernelEvent>), String> {
        let url = format!("{}/agent/events?since={}", self.clash_base, since_seq);
        let resp = self
            .http
            .get(&url)
            .headers(self.clash_headers())
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        let val: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
        let latest = val["latestSeq"].as_u64().unwrap_or(since_seq);
        let events: Vec<KernelEvent> =
            serde_json::from_value(val["events"].clone()).unwrap_or_default();
        Ok((latest, events))
    }

    pub async fn stream_chat(
        &self,
        model: String,
        messages: Vec<ChatMessage>,
        tx: UnboundedSender<ClientEvent>,
    ) {
        let url = format!("{}/chat/completions", self.openai_base);
        let body = serde_json::json!({
            "model": model,
            "messages": messages,
            "stream": true,
            "stream_options": { "include_usage": true },
        });

        let resp = match self
            .http
            .post(&url)
            .headers(self.openai_headers())
            .json(&body)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                let _ = tx.send(ClientEvent::StreamError(format!("request failed: {e}")));
                return;
            }
        };

        let status = resp.status();
        let response_headers = resp
            .headers()
            .iter()
            .map(|(name, value)| {
                format!("{}: {}", name, value.to_str().unwrap_or("?binary?"))
            })
            .collect::<Vec<_>>()
            .join("\n");
        let _ = tx.send(ClientEvent::RawResponse(format!(
            "HTTP {status}\n{response_headers}\n\n"
        )));

        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let _ = tx.send(ClientEvent::RawResponse(text.clone()));
            let _ = tx.send(ClientEvent::StreamError(format!("HTTP {status}: {text}")));
            return;
        }

        let mut stream = resp.bytes_stream();
        let mut buf = String::new();

        while let Some(chunk_res) = stream.next().await {
            let bytes = match chunk_res {
                Ok(b) => b,
                Err(e) => {
                    let _ = tx.send(ClientEvent::StreamError(format!("stream error: {e}")));
                    return;
                }
            };
            buf.push_str(&String::from_utf8_lossy(&bytes));

            while let Some(pos) = buf.find('\n') {
                let line = buf[..pos].trim_end_matches('\r').to_string();
                buf.drain(..=pos);
                let _ = tx.send(ClientEvent::RawResponse(format!("{line}\n")));

                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim();
                if data.is_empty() {
                    continue;
                }
                if data == "[DONE]" {
                    let _ = tx.send(ClientEvent::StreamDone);
                    return;
                }
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(data) {
                    if let Some(err_msg) = v["error"]["message"].as_str() {
                        let _ = tx.send(ClientEvent::StreamError(err_msg.to_string()));
                        return;
                    }
                    if let Some(choices) = v["choices"].as_array()
                        && let Some(c0) = choices.first()
                    {
                        if let Some(r) = c0["delta"]["reasoning_content"]
                            .as_str()
                            .or_else(|| c0["delta"]["reasoning"].as_str())
                            && !r.is_empty()
                        {
                            let _ = tx.send(ClientEvent::ReasoningDelta(r.to_string()));
                        }
                        if let Some(t) = c0["delta"]["content"].as_str()
                            && !t.is_empty()
                        {
                            let _ = tx.send(ClientEvent::TextDelta(t.to_string()));
                        }
                    }
                    if v["usage"].is_object()
                        && let Ok(u) = serde_json::from_value::<UsageStats>(v["usage"].clone())
                    {
                        let _ = tx.send(ClientEvent::Usage(u));
                    }
                }
            }
        }
        let _ = tx.send(ClientEvent::StreamDone);
    }

    pub async fn pull_subscription_to_local(&self, url_arg: &str) -> String {
        let local_dir = std::path::Path::new("local");
        if let Err(e) = std::fs::create_dir_all(local_dir) {
            return format!("pull_net failed to create local/: {e}");
        }

        let mut targets: Vec<(String, String)> = Vec::new();
        if !url_arg.trim().is_empty() {
            targets.push(("custom".to_string(), url_arg.trim().to_string()));
        } else {
            let groups_path = local_dir.join("throne_groups.json");
            let Ok(raw) = std::fs::read_to_string(&groups_path) else {
                return "Usage: /pull_net <url> (or place throne_groups.json in ./local/)".into();
            };
            let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(&raw) else {
                return "pull_net: invalid ./local/throne_groups.json".into();
            };
            for g in arr {
                let name = g["name"].as_str().unwrap_or("sub");
                let url = g["url"].as_str().unwrap_or("");
                if !url.is_empty() {
                    let safe_name: String = name
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                                c
                            } else {
                                '_'
                            }
                        })
                        .collect();
                    targets.push((safe_name, url.to_string()));
                }
            }
            if targets.is_empty() {
                return "pull_net: no subscription URLs found in ./local/throne_groups.json".into();
            }
        }

        let mut reports = Vec::new();
        for (name, url) in targets {
            match self.http.get(&url).send().await {
                Ok(resp) if resp.status().is_success() => match resp.text().await {
                    Ok(body) => {
                        let ts = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or(0);
                        let ext = if body.trim_start().starts_with('{') {
                            "json"
                        } else if body.contains("proxies:") {
                            "yaml"
                        } else {
                            "txt"
                        };
                        let file_path = local_dir.join(format!("sub_{name}_{ts}.{ext}"));
                        match std::fs::write(&file_path, &body) {
                            Ok(_) => reports.push(format!(
                                "saved {} ({} bytes)",
                                file_path.display(),
                                body.len()
                            )),
                            Err(e) => {
                                reports.push(format!("write {} failed: {e}", file_path.display()))
                            }
                        }
                    }
                    Err(e) => reports.push(format!("{name}: read body failed: {e}")),
                },
                Ok(resp) => reports.push(format!("{name}: HTTP {}", resp.status())),
                Err(e) => reports.push(format!("{name}: request failed: {e}")),
            }
        }
        format!("pull_net: {}", reports.join("; "))
    }

    pub async fn select_proxy(&self, group: &str, node: &str) -> Result<(), String> {
        let url = format!("{}/proxies/{}", self.clash_base, group);
        let body = serde_json::json!({ "name": node });
        let resp = self
            .http
            .put(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("request failed: {e}"))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {}", resp.status()))
        }
    }

    pub async fn reload_kernel(&self) -> Result<String, String> {
        let url = format!("{}/reload", self.clash_base);
        let resp = self
            .http
            .post(&url)
            .headers(self.clash_headers())
            .send()
            .await
            .map_err(|e| format!("request failed: {e}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if status.is_success() {
            Ok(if text.is_empty() {
                "reloaded".to_string()
            } else {
                text
            })
        } else {
            Err(format!("HTTP {status}: {text}"))
        }
    }
}
