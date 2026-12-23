use crate::app::TranscriptItem;
use crate::client::{ChatMessage, UsageStats};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot};

pub const SESSION_SCHEMA_VERSION: u32 = 1;
pub const MAX_ACTIVE_SESSIONS: usize = 50;
pub const MAX_SESSION_TITLE_CHARS: usize = 80;
pub const DEFAULT_SESSION_TITLE: &str = "New session";
pub const PREVIEW_CACHE_CAPACITY: usize = 16;
const MAX_AUTO_RESUME_CANDIDATES: usize = 10;

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn generate_session_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let pid = std::process::id();
    let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{millis}-{pid}-{seq}")
}

pub fn current_workspace() -> String {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    canonical_or_self(&cwd)
}

pub fn canonical_or_self(path: &Path) -> String {
    fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

pub fn workspace_matches(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.is_empty() || b.is_empty() {
        return false;
    }
    canonical_or_self(Path::new(a)) == canonical_or_self(Path::new(b))
}

pub fn workspace_label(workspace: &str) -> String {
    if workspace.is_empty() {
        return "-".to_string();
    }
    Path::new(workspace)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| workspace.to_string())
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let kept: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{kept}…")
}

pub fn truncate_id(id: &str) -> &str {
    match id.char_indices().nth(12) {
        Some((idx, _)) => &id[..idx],
        None => id,
    }
}

pub fn derive_title(prompt: &str) -> String {
    let first_line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if first_line.is_empty() {
        return DEFAULT_SESSION_TITLE.to_string();
    }
    truncate_chars(first_line, MAX_SESSION_TITLE_CHARS)
}

pub fn format_relative_age(updated_at: u64, now: u64) -> String {
    let diff = now.saturating_sub(updated_at);
    if diff < 60 {
        "now".to_string()
    } else if diff < 3600 {
        format!("{}m", diff / 60)
    } else if diff < 86400 {
        format!("{}h", diff / 3600)
    } else if diff < 86400 * 30 {
        format!("{}d", diff / 86400)
    } else {
        format!("{}mo", diff / (86400 * 30))
    }
}

pub fn resolve_sessions_dir() -> PathBuf {
    if let Ok(home) = std::env::var("MYNET_TUI_HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("sessions");
        }
    }
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("mynet-tui").join("sessions");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed)
                .join(".local")
                .join("state")
                .join("mynet-tui")
                .join("sessions");
        }
    }
    PathBuf::from(".mynet-tui").join("sessions")
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionMeta {
    pub id: String,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_title")]
    pub title: String,
    #[serde(default)]
    pub title_is_custom: bool,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub message_count: usize,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub context_tokens: u64,
    #[serde(default)]
    pub archived: bool,
}

fn default_schema_version() -> u32 {
    SESSION_SCHEMA_VERSION
}

fn default_title() -> String {
    DEFAULT_SESSION_TITLE.to_string()
}

impl SessionMeta {
    pub fn new(id: String, workspace: String, model: String) -> Self {
        let now = unix_now_secs();
        Self {
            id,
            schema_version: SESSION_SCHEMA_VERSION,
            title: DEFAULT_SESSION_TITLE.to_string(),
            title_is_custom: false,
            created_at: now,
            updated_at: now,
            workspace,
            model,
            message_count: 0,
            total_tokens: 0,
            context_tokens: 0,
            archived: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedSession {
    pub meta: SessionMeta,
    #[serde(default, skip_serializing)]
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub transcript: Vec<TranscriptItem>,
    #[serde(default)]
    pub total_usage: UsageStats,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionSortMode {
    #[default]
    Recent,
    Name,
    Size,
}

impl SessionSortMode {
    pub fn next(self) -> Self {
        match self {
            Self::Recent => Self::Name,
            Self::Name => Self::Size,
            Self::Size => Self::Recent,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Recent => "Recent",
            Self::Name => "Name",
            Self::Size => "Size",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SessionQuery {
    pub workspace_scope: Option<String>,
    pub show_archived: bool,
    pub hide_empty: bool,
    pub search: String,
    pub sort: SessionSortMode,
}

/// Pure offline filter, sort, and stable tie-break seam for every session list surface.
pub fn select_sessions<'a>(
    sessions: &'a [SessionMeta],
    query: &SessionQuery,
) -> Vec<&'a SessionMeta> {
    let needle = query.search.trim().to_ascii_lowercase();
    let mut matched: Vec<&SessionMeta> = sessions
        .iter()
        .filter(|s| query.show_archived || !s.archived)
        .filter(|s| !query.hide_empty || s.message_count > 0)
        .filter(|s| match query.workspace_scope.as_deref() {
            Some(scope) => workspace_matches(&s.workspace, scope),
            None => true,
        })
        .filter(|s| {
            if needle.is_empty() {
                return true;
            }
            s.title.to_ascii_lowercase().contains(&needle)
                || s.id.to_ascii_lowercase().contains(&needle)
                || s.workspace.to_ascii_lowercase().contains(&needle)
                || s.model.to_ascii_lowercase().contains(&needle)
        })
        .collect();

    matched.sort_by(|a, b| match query.sort {
        SessionSortMode::Recent => b
            .updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.id.cmp(&a.id)),
        SessionSortMode::Name => a
            .title
            .to_ascii_lowercase()
            .cmp(&b.title.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id)),
        SessionSortMode::Size => b
            .message_count
            .cmp(&a.message_count)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| b.id.cmp(&a.id)),
    });
    matched
}

/// Bounded LRU cache of loaded `SavedSession` previews for the picker.
#[derive(Default)]
pub struct PreviewCache {
    entries: VecDeque<(String, SavedSession)>,
}

impl PreviewCache {
    pub fn get(&mut self, id: &str) -> Option<&SavedSession> {
        let pos = self.entries.iter().position(|(k, _)| k == id)?;
        let entry = self.entries.remove(pos)?;
        self.entries.push_back(entry);
        self.entries.back().map(|(_, s)| s)
    }

    pub fn insert(&mut self, id: String, session: SavedSession) {
        self.entries.retain(|(k, _)| k != &id);
        self.entries.push_back((id, session));
        while self.entries.len() > PREVIEW_CACHE_CAPACITY {
            self.entries.pop_front();
        }
    }

    pub fn remove(&mut self, id: &str) {
        self.entries.retain(|(k, _)| k != id);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[derive(Debug, Clone)]
pub enum AutoResumeDecision {
    Disabled,
    ForcedFresh,
    Resume {
        session: Box<SavedSession>,
        skipped_unreadable: usize,
    },
    NoSession,
    Unreadable {
        id: String,
        reason: String,
        skipped_unreadable: usize,
    },
}

#[derive(Debug, Clone)]
pub struct SessionStore {
    root: PathBuf,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SessionIndexFile {
    #[serde(default = "default_schema_version")]
    schema_version: u32,
    #[serde(default)]
    sessions: Vec<SessionMeta>,
}

fn is_valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }
    let tmp_name = format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("session"),
        std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);
    {
        let mut file =
            File::create(&tmp_path).map_err(|e| format!("create {}: {e}", tmp_path.display()))?;
        file.write_all(bytes)
            .map_err(|e| format!("write {}: {e}", tmp_path.display()))?;
        file.sync_all()
            .map_err(|e| format!("sync {}: {e}", tmp_path.display()))?;
    }
    fs::rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("rename {} -> {}: {e}", tmp_path.display(), path.display())
    })
}

impl SessionStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn default_location() -> Self {
        Self::new(resolve_sessions_dir())
    }

    fn sessions_subdir(&self) -> PathBuf {
        self.root.join("sessions")
    }

    fn index_path(&self) -> PathBuf {
        self.root.join("index.json")
    }

    fn session_path(&self, id: &str) -> Result<PathBuf, String> {
        if !is_valid_session_id(id) {
            return Err(format!("invalid session id: {id}"));
        }
        Ok(self.sessions_subdir().join(format!("{id}.json")))
    }

    pub fn list_meta(&self) -> Result<Vec<SessionMeta>, String> {
        let idx_path = self.index_path();
        if idx_path.exists()
            && let Ok(raw) = fs::read_to_string(&idx_path)
            && let Ok(parsed) = serde_json::from_str::<SessionIndexFile>(&raw)
        {
            return Ok(parsed.sessions);
        }
        // Rebuild index from session files if missing or unreadable.
        self.rebuild_index()
    }

    pub fn rebuild_index(&self) -> Result<Vec<SessionMeta>, String> {
        let dir = self.sessions_subdir();
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut list = Vec::new();
        let entries = fs::read_dir(&dir).map_err(|e| format!("read {}: {e}", dir.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&path)
                && let Ok(saved) = serde_json::from_str::<SavedSession>(&raw)
            {
                list.push(saved.meta);
            }
        }
        list.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        let _ = self.write_index(&list);
        Ok(list)
    }

    fn write_index(&self, sessions: &[SessionMeta]) -> Result<(), String> {
        let file = SessionIndexFile {
            schema_version: SESSION_SCHEMA_VERSION,
            sessions: sessions.to_vec(),
        };
        let bytes = serde_json::to_vec(&file).map_err(|e| format!("serialize index: {e}"))?;
        write_atomic(&self.index_path(), &bytes)
    }

    pub fn load_session(&self, id: &str) -> Result<SavedSession, String> {
        let path = self.session_path(id)?;
        let raw = fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let mut saved = serde_json::from_str::<SavedSession>(&raw)
            .map_err(|e| format!("parse {}: {e}", path.display()))?;
        if saved.messages.is_empty() {
            saved.messages = saved
                .transcript
                .iter()
                .filter_map(|item| match item {
                    TranscriptItem::User(content) => Some(ChatMessage {
                        role: "user".into(),
                        content: content.clone(),
                    }),
                    TranscriptItem::Assistant { content, .. } if !content.is_empty() => {
                        Some(ChatMessage {
                            role: "assistant".into(),
                            content: content.clone(),
                        })
                    }
                    _ => None,
                })
                .collect();
        }
        Ok(saved)
    }

    /// Resolve an exact id or unique prefix against the metadata list.
    pub fn resolve_id(&self, query: &str) -> Result<String, String> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Err("empty session id".to_string());
        }
        let metas = self.list_meta()?;
        if let Some(exact) = metas.iter().find(|m| m.id == trimmed) {
            return Ok(exact.id.clone());
        }
        let matches: Vec<&SessionMeta> =
            metas.iter().filter(|m| m.id.starts_with(trimmed)).collect();
        match matches.len() {
            0 => Err(format!("session not found: {trimmed}")),
            1 => Ok(matches[0].id.clone()),
            n => Err(format!(
                "ambiguous session id prefix '{trimmed}' ({n} matches)"
            )),
        }
    }

    pub fn save_session(&self, session: &SavedSession) -> Result<(), String> {
        let path = self.session_path(&session.meta.id)?;
        let bytes = serde_json::to_vec(session).map_err(|e| format!("serialize session: {e}"))?;
        write_atomic(&path, &bytes)?;

        let mut metas = self.list_meta().unwrap_or_default();
        if let Some(existing) = metas.iter_mut().find(|m| m.id == session.meta.id) {
            *existing = session.meta.clone();
        } else {
            metas.push(session.meta.clone());
        }
        self.apply_retention_cap(&mut metas, Some(&session.meta.id));
        metas.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        self.write_index(&metas)
    }

    /// Archive oldest active sessions past `MAX_ACTIVE_SESSIONS`, never deleting them.
    fn apply_retention_cap(&self, metas: &mut [SessionMeta], protect_id: Option<&str>) {
        let mut active_indices: Vec<usize> = metas
            .iter()
            .enumerate()
            .filter(|(_, m)| !m.archived)
            .map(|(i, _)| i)
            .collect();
        if active_indices.len() <= MAX_ACTIVE_SESSIONS {
            return;
        }
        active_indices.sort_by(|&a, &b| {
            metas[b]
                .updated_at
                .cmp(&metas[a].updated_at)
                .then_with(|| metas[b].id.cmp(&metas[a].id))
        });
        let mut active_kept = 0usize;
        let mut archived_ids = Vec::new();
        for idx in active_indices {
            if protect_id == Some(metas[idx].id.as_str()) {
                active_kept += 1;
                continue;
            }
            if active_kept < MAX_ACTIVE_SESSIONS {
                active_kept += 1;
            } else {
                metas[idx].archived = true;
                archived_ids.push(metas[idx].id.clone());
            }
        }
        // Keep session files consistent with index metadata.
        for id in archived_ids {
            if let Ok(mut s) = self.load_session(&id) {
                s.meta.archived = true;
                if let Ok(bytes) = serde_json::to_vec_pretty(&s)
                    && let Ok(path) = self.session_path(&id)
                {
                    let _ = write_atomic(&path, &bytes);
                }
            }
        }
    }

    pub fn rename_session(&self, id: &str, new_title: &str) -> Result<SessionMeta, String> {
        let title = truncate_chars(new_title.trim(), MAX_SESSION_TITLE_CHARS);
        if title.is_empty() {
            return Err("title cannot be empty".to_string());
        }
        let mut saved = self.load_session(id)?;
        saved.meta.title = title;
        saved.meta.title_is_custom = true;
        saved.meta.updated_at = unix_now_secs();
        self.save_session(&saved)?;
        Ok(saved.meta)
    }

    pub fn set_archived(&self, id: &str, archived: bool) -> Result<SessionMeta, String> {
        let mut saved = self.load_session(id)?;
        saved.meta.archived = archived;
        saved.meta.updated_at = unix_now_secs();
        self.save_session(&saved)?;
        Ok(saved.meta)
    }

    pub fn delete_session(&self, id: &str) -> Result<(), String> {
        let path = self.session_path(id)?;
        if path.exists() {
            fs::remove_file(&path).map_err(|e| format!("remove {}: {e}", path.display()))?;
        }
        let mut metas = self.list_meta().unwrap_or_default();
        metas.retain(|m| m.id != id);
        self.write_index(&metas)
    }

    /// Decide what session to load at startup ("no surprise resume").
    pub fn decide_auto_resume(
        &self,
        continue_latest: bool,
        force_fresh: bool,
        workspace: &str,
    ) -> AutoResumeDecision {
        if force_fresh {
            return AutoResumeDecision::ForcedFresh;
        }
        if !continue_latest {
            return AutoResumeDecision::Disabled;
        }

        let metas = match self.list_meta() {
            Ok(m) => m,
            Err(reason) => {
                return AutoResumeDecision::Unreadable {
                    id: String::new(),
                    reason,
                    skipped_unreadable: 0,
                };
            }
        };

        let query = SessionQuery {
            workspace_scope: Some(workspace.to_string()),
            show_archived: false,
            hide_empty: true,
            search: String::new(),
            sort: SessionSortMode::Recent,
        };
        let candidates = select_sessions(&metas, &query);
        if candidates.is_empty() {
            return AutoResumeDecision::NoSession;
        }

        let mut skipped = 0usize;
        let mut newest_failure: Option<(String, String)> = None;
        for cand in candidates.into_iter().take(MAX_AUTO_RESUME_CANDIDATES) {
            match self.load_session(&cand.id) {
                Ok(saved) => {
                    if !workspace_matches(&saved.meta.workspace, workspace) {
                        skipped += 1;
                        if newest_failure.is_none() {
                            newest_failure =
                                Some((cand.id.clone(), "workspace mismatch".to_string()));
                        }
                        continue;
                    }
                    return AutoResumeDecision::Resume {
                        session: Box::new(saved),
                        skipped_unreadable: skipped,
                    };
                }
                Err(err) => {
                    skipped += 1;
                    if newest_failure.is_none() {
                        newest_failure = Some((cand.id.clone(), err));
                    }
                }
            }
        }

        let (id, reason) =
            newest_failure.unwrap_or_else(|| (String::new(), "no readable session".to_string()));
        AutoResumeDecision::Unreadable {
            id,
            reason,
            skipped_unreadable: skipped,
        }
    }
}

#[derive(Debug, Default)]
pub struct FlushReport {
    pub failures: Vec<String>,
}

enum ActorCmd {
    Wake,
    Flush(oneshot::Sender<FlushReport>),
    Shutdown(oneshot::Sender<FlushReport>),
}

#[derive(Default)]
struct SharedQueue {
    /// Latest-wins snapshots keyed by session id.
    pending: BTreeMap<String, SavedSession>,
    /// Accumulated persistence failures since last flush report.
    failures: Vec<String>,
}

/// Asynchronous persistence actor with latest-wins coalescing per session id.
#[derive(Clone)]
pub struct PersistenceActor {
    store: SessionStore,
    shared: Arc<Mutex<SharedQueue>>,
    tx: mpsc::Sender<ActorCmd>,
}

impl PersistenceActor {
    pub fn spawn(store: SessionStore) -> Self {
        let shared = Arc::new(Mutex::new(SharedQueue::default()));
        let (tx, mut rx) = mpsc::channel::<ActorCmd>(64);
        let worker_store = store.clone();
        let worker_shared = Arc::clone(&shared);

        tokio::spawn(async move {
            let drain_once = |st: &SessionStore, sh: &Arc<Mutex<SharedQueue>>| {
                let batch: Vec<SavedSession> = {
                    let mut guard = sh.lock().unwrap_or_else(|e| e.into_inner());
                    std::mem::take(&mut guard.pending).into_values().collect()
                };
                if batch.is_empty() {
                    return;
                }
                let mut failures = Vec::new();
                for snap in batch {
                    if let Err(err) = st.save_session(&snap) {
                        failures.push(format!("save {}: {err}", truncate_id(&snap.meta.id)));
                    }
                }
                let mut guard = sh.lock().unwrap_or_else(|e| e.into_inner());
                guard.failures.extend(failures);
                if guard.failures.len() > 64 {
                    let excess = guard.failures.len() - 64;
                    guard.failures.drain(..excess);
                }
            };

            let take_report = |sh: &Arc<Mutex<SharedQueue>>| {
                let mut guard = sh.lock().unwrap_or_else(|e| e.into_inner());
                FlushReport {
                    failures: std::mem::take(&mut guard.failures),
                }
            };

            while let Some(cmd) = rx.recv().await {
                match cmd {
                    ActorCmd::Wake => {
                        // Small coalesce window to fold bursts (e.g. rapid tool events).
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        let st = worker_store.clone();
                        let sh = Arc::clone(&worker_shared);
                        let _ = tokio::task::spawn_blocking(move || drain_once(&st, &sh)).await;
                    }
                    ActorCmd::Flush(reply) => {
                        let st = worker_store.clone();
                        let sh = Arc::clone(&worker_shared);
                        let _ = tokio::task::spawn_blocking(move || drain_once(&st, &sh)).await;
                        let report = take_report(&worker_shared);
                        let _ = reply.send(report);
                    }
                    ActorCmd::Shutdown(reply) => {
                        let st = worker_store.clone();
                        let sh = Arc::clone(&worker_shared);
                        let _ = tokio::task::spawn_blocking(move || drain_once(&st, &sh)).await;
                        let report = take_report(&worker_shared);
                        let _ = reply.send(report);
                        break;
                    }
                }
            }
        });

        Self { store, shared, tx }
    }

    pub fn store(&self) -> &SessionStore {
        &self.store
    }

    /// Queue a snapshot (latest-wins per session id) without blocking the UI loop.
    pub fn save_async(&self, snapshot: SavedSession) {
        {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.pending.insert(snapshot.meta.id.clone(), snapshot);
        }
        let _ = self.tx.try_send(ActorCmd::Wake);
    }

    /// Discard any queued save for a deleted session id.
    pub fn cancel_pending(&self, id: &str) {
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        guard.pending.remove(id);
    }

    pub async fn flush(&self) -> FlushReport {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self.tx.send(ActorCmd::Flush(reply_tx)).await.is_err() {
            return FlushReport {
                failures: vec!["persistence actor stopped".to_string()],
            };
        }
        reply_rx.await.unwrap_or_else(|_| FlushReport {
            failures: vec!["persistence flush cancelled".to_string()],
        })
    }

    pub async fn shutdown(&self) -> FlushReport {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self.tx.send(ActorCmd::Shutdown(reply_tx)).await.is_err() {
            return FlushReport::default();
        }
        reply_rx.await.unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(tag: &str) -> (PathBuf, SessionStore) {
        let dir = std::env::temp_dir().join(format!(
            "mynet_tui_session_test_{tag}_{}_{}",
            std::process::id(),
            ID_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = SessionStore::new(dir.clone());
        (dir, store)
    }

    fn sample_session(
        id: &str,
        title: &str,
        workspace: &str,
        updated_at: u64,
        msg_count: usize,
    ) -> SavedSession {
        let mut meta =
            SessionMeta::new(id.to_string(), workspace.to_string(), "gpt-4o".to_string());
        meta.title = title.to_string();
        meta.updated_at = updated_at;
        meta.message_count = msg_count;
        let messages = (0..msg_count)
            .map(|i| ChatMessage {
                role: if i % 2 == 0 { "user" } else { "assistant" }.into(),
                content: format!("msg {i}"),
            })
            .collect();
        let transcript = (0..msg_count)
            .map(|i| {
                let content = format!("msg {i}");
                if i % 2 == 0 {
                    TranscriptItem::User(content)
                } else {
                    TranscriptItem::Assistant {
                        reasoning: String::new(),
                        content,
                        reasoning_complete: false,
                        reasoning_duration_secs: None,
                    }
                }
            })
            .collect();
        SavedSession {
            meta,
            messages,
            transcript,
            total_usage: UsageStats::default(),
        }
    }

    #[test]
    fn round_trip_and_index_rebuild() {
        let (dir, store) = temp_store("round_trip");
        let s = sample_session("s1", "First chat", "/repo/a", 100, 2);
        store.save_session(&s).unwrap();

        let session_path = store.session_path("s1").unwrap();
        let raw_session = fs::read_to_string(session_path).unwrap();
        assert!(!raw_session.contains("\"messages\""));

        let loaded = store.load_session("s1").unwrap();
        assert_eq!(loaded.meta.title, "First chat");
        assert_eq!(loaded.messages.len(), 2);

        // Corrupt index and confirm automatic rebuild from session files.
        fs::write(store.index_path(), "{broken").unwrap();
        let metas = store.list_meta().unwrap();
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].id, "s1");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn select_sessions_filters_sorts_and_breaks_ties() {
        let sessions = vec![
            sample_session("a1", "Alpha task", "/ws/one", 200, 4).meta,
            sample_session("b2", "Beta task", "/ws/one", 200, 10).meta,
            sample_session("c3", "Other repo", "/ws/two", 300, 6).meta,
            sample_session("d4", "Empty stub", "/ws/one", 400, 0).meta,
            {
                let mut m = sample_session("e5", "Archived chat", "/ws/one", 500, 2).meta;
                m.archived = true;
                m
            },
        ];

        let q = SessionQuery {
            workspace_scope: Some("/ws/one".to_string()),
            show_archived: false,
            hide_empty: true,
            search: String::new(),
            sort: SessionSortMode::Recent,
        };
        let ids: Vec<&str> = select_sessions(&sessions, &q)
            .into_iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(ids, vec!["b2", "a1"]);

        let q_size = SessionQuery {
            sort: SessionSortMode::Size,
            ..q.clone()
        };
        assert_eq!(select_sessions(&sessions, &q_size)[0].id, "b2");

        let q_all = SessionQuery {
            workspace_scope: None,
            show_archived: true,
            search: "archived".to_string(),
            ..q
        };
        let all_ids: Vec<&str> = select_sessions(&sessions, &q_all)
            .into_iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(all_ids, vec!["e5"]);
    }

    #[test]
    fn prefix_resolution_handles_unique_and_ambiguous() {
        let (dir, store) = temp_store("prefix");
        store
            .save_session(&sample_session("abc123", "One", "/ws", 1, 2))
            .unwrap();
        store
            .save_session(&sample_session("abc456", "Two", "/ws", 2, 2))
            .unwrap();
        store
            .save_session(&sample_session("xyz789", "Three", "/ws", 3, 2))
            .unwrap();

        assert_eq!(store.resolve_id("xyz").unwrap(), "xyz789");
        assert_eq!(store.resolve_id("abc123").unwrap(), "abc123");
        assert!(store.resolve_id("abc").unwrap_err().contains("ambiguous"));
        assert!(store.resolve_id("nope").unwrap_err().contains("not found"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_resume_skips_unreadable_and_respects_flags() {
        let (dir, store) = temp_store("autoresume");
        let good = sample_session("good1", "Valid", "/ws/a", 100, 2);
        store.save_session(&good).unwrap();
        let bad = sample_session("bad2", "Broken", "/ws/a", 200, 2);
        store.save_session(&bad).unwrap();
        fs::write(store.session_path("bad2").unwrap(), "not json").unwrap();

        assert!(matches!(
            store.decide_auto_resume(false, false, "/ws/a"),
            AutoResumeDecision::Disabled
        ));
        assert!(matches!(
            store.decide_auto_resume(true, true, "/ws/a"),
            AutoResumeDecision::ForcedFresh
        ));
        match store.decide_auto_resume(true, false, "/ws/a") {
            AutoResumeDecision::Resume {
                session,
                skipped_unreadable,
            } => {
                assert_eq!(session.meta.id, "good1");
                assert_eq!(skipped_unreadable, 1);
            }
            other => panic!("expected Resume, got {other:?}"),
        }
        assert!(matches!(
            store.decide_auto_resume(true, false, "/ws/other"),
            AutoResumeDecision::NoSession
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn retention_cap_archives_oldest_instead_of_deleting() {
        let (dir, store) = temp_store("cap");
        for i in 0..(MAX_ACTIVE_SESSIONS + 3) {
            let s = sample_session(
                &format!("s{i:03}"),
                &format!("Chat {i}"),
                "/ws",
                i as u64 + 1,
                2,
            );
            store.save_session(&s).unwrap();
        }
        let metas = store.list_meta().unwrap();
        assert_eq!(metas.len(), MAX_ACTIVE_SESSIONS + 3);
        let active = metas.iter().filter(|m| !m.archived).count();
        let archived = metas.iter().filter(|m| m.archived).count();
        assert_eq!(active, MAX_ACTIVE_SESSIONS);
        assert_eq!(archived, 3);
        assert!(store.load_session("s000").unwrap().meta.archived);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_cache_evicts_lru() {
        let mut cache = PreviewCache::default();
        for i in 0..=PREVIEW_CACHE_CAPACITY {
            cache.insert(
                format!("s{i}"),
                sample_session(&format!("s{i}"), "t", "/ws", i as u64, 1),
            );
        }
        assert!(cache.get("s0").is_none());
        assert!(cache.get("s1").is_some());
    }

    #[test]
    fn rename_archive_delete_lifecycle() {
        let (dir, store) = temp_store("lifecycle");
        store
            .save_session(&sample_session("s1", "Old", "/ws", 10, 2))
            .unwrap();

        let renamed = store.rename_session("s1", "New Title").unwrap();
        assert_eq!(renamed.title, "New Title");
        assert!(renamed.title_is_custom);

        let archived = store.set_archived("s1", true).unwrap();
        assert!(archived.archived);

        store.delete_session("s1").unwrap();
        assert!(store.list_meta().unwrap().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn persistence_actor_coalesces_and_flushes() {
        let (dir, store) = temp_store("actor");
        let actor = PersistenceActor::spawn(store.clone());

        let s1 = sample_session("s1", "v1", "/ws", 10, 2);
        let s2 = sample_session("s1", "v2", "/ws", 20, 4);
        actor.save_async(s1);
        actor.save_async(s2);

        let report = actor.shutdown().await;
        assert!(report.failures.is_empty());
        let loaded = store.load_session("s1").unwrap();
        assert_eq!(loaded.meta.title, "v2");
        assert_eq!(loaded.messages.len(), 4);

        let _ = fs::remove_dir_all(&dir);
    }
}
