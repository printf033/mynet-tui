use futures_util::StreamExt;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

pub type RunIdRegistry = Arc<Mutex<VecDeque<String>>>;

fn remember_run_id(registry: &RunIdRegistry, run_id: &str) {
    let mut ids = registry.lock().unwrap_or_else(|error| error.into_inner());
    if ids.iter().any(|known| known == run_id) {
        return;
    }
    ids.push_back(run_id.to_string());
    while ids.len() > 64 {
        ids.pop_front();
    }
}

pub fn format_elapsed(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds == 0 {
        format!("{}ms", duration.as_millis())
    } else if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{}h {:02}m", seconds / 3600, (seconds % 3600) / 60)
    }
}

fn send_request_status(
    tx: &UnboundedSender<ClientEvent>,
    started: Instant,
    status: impl AsRef<str>,
) {
    let _ = tx.send(ClientEvent::RequestStatus(format!(
        "{} · {}",
        status.as_ref(),
        format_elapsed(started.elapsed())
    )));
}

fn next_sse_line(buffer: &mut Vec<u8>) -> Option<String> {
    let newline = buffer.iter().position(|byte| *byte == b'\n')?;
    let mut line = buffer.drain(..=newline).collect::<Vec<_>>();
    line.pop();
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Some(String::from_utf8_lossy(&line).into_owned())
}

pub fn register_descendant_run_ids(registry: &RunIdRegistry, sessions: &[AgentRunInfo]) {
    let mut ids = registry.lock().unwrap_or_else(|error| error.into_inner());
    loop {
        let descendants = sessions
            .iter()
            .filter(|session| {
                !session.parent_run_id.is_empty() && ids.contains(&session.parent_run_id)
            })
            .map(|session| session.id.clone())
            .filter(|run_id| !ids.contains(run_id))
            .collect::<Vec<_>>();
        if descendants.is_empty() {
            break;
        }
        for run_id in descendants {
            if ids.contains(&run_id) {
                continue;
            }
            ids.push_back(run_id);
            while ids.len() > 64 {
                ids.pop_front();
            }
        }
    }
}

pub fn filter_owned_run_events(
    events: Vec<KernelEvent>,
    registry: &RunIdRegistry,
) -> Vec<KernelEvent> {
    let ids = registry.lock().unwrap_or_else(|error| error.into_inner());
    events
        .into_iter()
        .filter(|event| ids.contains(&event.run_id))
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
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
pub struct AgentRunInfo {
    pub id: String,
    #[serde(default, rename = "parentRunId")]
    pub parent_run_id: String,
}

#[derive(Debug, Deserialize)]
struct AgentSessionsSnapshot {
    #[serde(default)]
    sessions: Vec<AgentRunInfo>,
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
    pub args: String,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub ok: bool,
    #[serde(default, rename = "contextTokens")]
    pub context_tokens: u64,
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
pub struct InboundRow {
    pub tag: String,
    pub protocol: String,
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, Default)]
pub struct NetworkSnapshot {
    pub online: bool,
    pub up_rate: u64,
    pub down_rate: u64,
    pub upload_total: u64,
    pub download_total: u64,
    pub rules_count: usize,
    pub inbounds: Vec<InboundRow>,
    pub proxies: Vec<ProxyRow>,
    pub connections: Vec<ConnectionRow>,
}

#[derive(Debug, Clone)]
pub enum ClientEvent {
    ReasoningDelta(String),
    TextDelta(String),
    Usage(UsageStats),
    ContextWindowUpdated(u64),
    RequestStatus(String),
    StreamDone,
    StreamCancelled,
    StreamError(String),
    KernelEvents(u64, Vec<KernelEvent>),
    AgentsUpdated(AgentsSnapshot),
    NetworkUpdated(NetworkSnapshot),
    PullNetResult(String),
    PullNetFinished(String),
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
        if let Some(n) = infer_context_window_for_model(model) {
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

    pub async fn fetch_agent_sessions(&self) -> Result<Vec<AgentRunInfo>, String> {
        let resp = self
            .http
            .get(format!("{}/agent/sessions", self.clash_base))
            .headers(self.clash_headers())
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        resp.json::<AgentSessionsSnapshot>()
            .await
            .map(|snapshot| snapshot.sessions)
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
            .get(format!("{}/inbounds", self.clash_base))
            .headers(self.clash_headers())
            .send()
            .await
            && resp.status().is_success()
            && let Ok(v) = resp.json::<serde_json::Value>().await
            && let Some(arr) = v["inbounds"].as_array()
        {
            for inbound in arr {
                snap.inbounds.push(InboundRow {
                    tag: inbound["tag"].as_str().unwrap_or("").to_string(),
                    protocol: inbound["protocol"].as_str().unwrap_or("").to_string(),
                    host: inbound["host"].as_str().unwrap_or("").to_string(),
                    port: inbound["port"].as_u64().unwrap_or(0) as u16,
                });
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
        run_ids: RunIdRegistry,
    ) {
        const MAX_RETRIES: usize = 3;
        let url = format!("{}/chat/completions", self.openai_base);
        let request_started = Instant::now();
        let body = serde_json::json!({
            "model": model,
            "messages": messages,
            "stream": true,
            "stream_options": { "include_usage": true },
        });

        for attempt in 0..=MAX_RETRIES {
            let mut emitted_any_delta = false;
            let mut registered_run_id = None;
            let mut reported_streaming = false;
            send_request_status(
                &tx,
                request_started,
                format!("Connecting · attempt {}/{}", attempt + 1, MAX_RETRIES + 1),
            );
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
                    if attempt < MAX_RETRIES {
                        let delay_ms = 500u64 << attempt;
                        let label = if e.is_timeout() {
                            "Connection timed out"
                        } else {
                            "Connection failed"
                        };
                        send_request_status(
                            &tx,
                            request_started,
                            format!(
                                "{label} · retry {}/{} in {}ms",
                                attempt + 1,
                                MAX_RETRIES,
                                delay_ms
                            ),
                        );
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                    let label = if e.is_timeout() {
                        "Failed · connection timeout"
                    } else {
                        "Failed · connection error"
                    };
                    send_request_status(&tx, request_started, label);
                    let _ = tx.send(ClientEvent::StreamError(format!("request failed: {e}")));
                    return;
                }
            };

            let status = resp.status();
            let peer = resp
                .remote_addr()
                .map(|address| address.to_string())
                .unwrap_or_else(|| "peer unknown".to_string());
            send_request_status(
                &tx,
                request_started,
                format!("Connected · {peer} · HTTP {}", status.as_u16()),
            );
            if !status.is_success() {
                let text = resp.text().await.unwrap_or_default();
                let retryable = matches!(status.as_u16(), 429 | 502 | 503 | 504 | 520..=524);
                if retryable && attempt < MAX_RETRIES {
                    let delay_ms = 500u64 << attempt;
                    send_request_status(
                        &tx,
                        request_started,
                        format!(
                            "HTTP {} · retry {}/{} in {}ms",
                            status.as_u16(),
                            attempt + 1,
                            MAX_RETRIES,
                            delay_ms
                        ),
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                    continue;
                }
                send_request_status(
                    &tx,
                    request_started,
                    format!("Failed · HTTP {}", status.as_u16()),
                );
                let _ = tx.send(ClientEvent::StreamError(format!("HTTP {status}: {text}")));
                return;
            }

            let mut stream = resp.bytes_stream();
            let mut buf = Vec::new();
            let mut should_retry = false;

            while let Some(chunk_res) = stream.next().await {
                let bytes = match chunk_res {
                    Ok(b) => b,
                    Err(e) => {
                        if !emitted_any_delta && attempt < MAX_RETRIES {
                            let delay_ms = 500u64 << attempt;
                            send_request_status(
                                &tx,
                                request_started,
                                format!(
                                    "Stream interrupted · retry {}/{} in {}ms",
                                    attempt + 1,
                                    MAX_RETRIES,
                                    delay_ms
                                ),
                            );
                            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                            should_retry = true;
                            break;
                        }
                        send_request_status(&tx, request_started, "Failed · stream interrupted");
                        let _ = tx.send(ClientEvent::StreamError(format!("stream error: {e}")));
                        return;
                    }
                };
                if !reported_streaming {
                    send_request_status(
                        &tx,
                        request_started,
                        format!("Streaming · {peer} · HTTP {}", status.as_u16()),
                    );
                    reported_streaming = true;
                }
                buf.extend_from_slice(&bytes);

                while let Some(line) = next_sse_line(&mut buf) {
                    let Some(data) = line.strip_prefix("data:") else {
                        continue;
                    };
                    let data = data.trim();
                    if data.is_empty() {
                        continue;
                    }
                    if data == "[DONE]" {
                        send_request_status(
                            &tx,
                            request_started,
                            format!("Completed · {peer} · HTTP {}", status.as_u16()),
                        );
                        let _ = tx.send(ClientEvent::StreamDone);
                        return;
                    }
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(data) {
                        if let Some(run_id) = v["id"].as_str()
                            && !run_id.is_empty()
                            && registered_run_id.as_deref() != Some(run_id)
                        {
                            remember_run_id(&run_ids, run_id);
                            registered_run_id = Some(run_id.to_string());
                        }
                        if let Some(err_msg) = v["error"]["message"].as_str() {
                            let is_timeout = err_msg.to_ascii_lowercase().contains("timed out");
                            if is_timeout && !emitted_any_delta && attempt < MAX_RETRIES {
                                let delay_ms = 500u64 << attempt;
                                send_request_status(
                                    &tx,
                                    request_started,
                                    format!(
                                        "Response timed out · retry {}/{} in {}ms",
                                        attempt + 1,
                                        MAX_RETRIES,
                                        delay_ms
                                    ),
                                );
                                tokio::time::sleep(std::time::Duration::from_millis(delay_ms))
                                    .await;
                                should_retry = true;
                                break;
                            }
                            send_request_status(&tx, request_started, "Failed · response error");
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
                                emitted_any_delta = true;
                                let _ = tx.send(ClientEvent::ReasoningDelta(r.to_string()));
                            }
                            if let Some(t) = c0["delta"]["content"].as_str()
                                && !t.is_empty()
                            {
                                emitted_any_delta = true;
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
                if should_retry {
                    break;
                }
            }
            if should_retry {
                continue;
            }
            send_request_status(
                &tx,
                request_started,
                format!("Completed · {peer} · HTTP {}", status.as_u16()),
            );
            let _ = tx.send(ClientEvent::StreamDone);
            return;
        }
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
            .headers(self.clash_headers())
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

/// Infer a model's context window from an explicit `Nk` hint embedded
/// in the model name (8..=1024). No hardcoded family catalog: guessing
/// is error-prone, so anything without an explicit hint stays unknown.
pub fn infer_context_window_for_model(model: &str) -> Option<u64> {
    let m = model.trim().to_ascii_lowercase();
    if m.is_empty() {
        return None;
    }

    if let Some(n) = explicit_context_window_hint(&m) {
        return Some(n);
    }

    None
}

/// Parse an explicit `_Nk` / `-Nk` context-window hint from a model name.
/// Returns the window in tokens for `N` in `8..=1024`.
fn explicit_context_window_hint(model_lower: &str) -> Option<u64> {
    let bytes = model_lower.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i >= bytes.len() || bytes[i] != b'k' {
                continue;
            }
            let before_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            let after_ok = i + 1 >= bytes.len() || !bytes[i + 1].is_ascii_alphanumeric();
            if !before_ok || !after_ok {
                continue;
            }
            if let Ok(kilo_tokens) = model_lower[start..i].parse::<u64>()
                && (8..=1024).contains(&kilo_tokens)
            {
                return Some(kilo_tokens.saturating_mul(1000));
            }
        } else {
            i += 1;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_time_uses_compact_running_clock_format() {
        assert_eq!(format_elapsed(Duration::from_millis(850)), "850ms");
        assert_eq!(format_elapsed(Duration::from_secs(12)), "12s");
        assert_eq!(format_elapsed(Duration::from_secs(246)), "4m 06s");
        assert_eq!(format_elapsed(Duration::from_secs(3_726)), "1h 02m");
    }

    #[test]
    fn sse_lines_preserve_utf8_split_across_network_chunks() {
        let payload = "data: {\"content\":\"中文🙂\"}\r\n";
        let mut buffer = Vec::new();
        let mut lines = Vec::new();
        for byte in payload.as_bytes() {
            buffer.push(*byte);
            while let Some(line) = next_sse_line(&mut buffer) {
                lines.push(line);
            }
        }
        assert_eq!(lines, ["data: {\"content\":\"中文🙂\"}"]);
        assert!(buffer.is_empty());
    }

    #[test]
    fn telemetry_events_are_filtered_to_this_tuis_run_ids() {
        let registry = Arc::new(Mutex::new(VecDeque::from(["owned".to_string()])));
        let make_event = |run_id: &str| KernelEvent {
            seq: 0,
            run_id: run_id.into(),
            agent_id: "default".into(),
            kind: "tool_start".into(),
            name: "test".into(),
            args: String::new(),
            output: String::new(),
            ok: true,
            context_tokens: 0,
        };
        let events =
            filter_owned_run_events(vec![make_event("other"), make_event("owned")], &registry);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].run_id, "owned");
    }

    #[test]
    fn telemetry_registry_includes_descendants_but_not_other_tuis_runs() {
        let registry = Arc::new(Mutex::new(VecDeque::from(["owned".to_string()])));
        let sessions = [
            AgentRunInfo {
                id: "child".into(),
                parent_run_id: "owned".into(),
            },
            AgentRunInfo {
                id: "grandchild".into(),
                parent_run_id: "child".into(),
            },
            AgentRunInfo {
                id: "other".into(),
                parent_run_id: "foreign".into(),
            },
        ];
        register_descendant_run_ids(&registry, &sessions);
        let ids = registry.lock().unwrap();
        assert!(ids.contains(&"child".to_string()));
        assert!(ids.contains(&"grandchild".to_string()));
        assert!(!ids.contains(&"other".to_string()));
    }

    #[test]
    fn infers_context_window_only_from_explicit_hint() {
        // No hardcoded family guessing: names without an explicit
        // `Nk` hint must stay unknown.
        assert_eq!(infer_context_window_for_model("gemini-2.5-pro"), None);
        assert_eq!(infer_context_window_for_model("claude-3-7-sonnet"), None);
        assert_eq!(infer_context_window_for_model("gpt-4o"), None);
        assert_eq!(infer_context_window_for_model("deepseek-v4"), None);
        assert_eq!(infer_context_window_for_model("unknown-model"), None);
        // Explicit `Nk` hints are still honored.
        assert_eq!(infer_context_window_for_model("my-model-32k"), Some(32_000));
        assert_eq!(
            infer_context_window_for_model("custom_128k_chat"),
            Some(128_000)
        );
    }
}
