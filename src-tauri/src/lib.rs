pub mod backend;
pub mod configio;
pub mod fsutil;
pub mod import;
pub mod known_hosts;
pub mod legacy;
pub mod manager;
pub mod scrollback;
pub mod sessions;
pub mod sftp;
pub mod vault;

use std::sync::{Arc, Mutex};

use base64::Engine;
use tauri::{ipc::Channel, Emitter, Manager, State};
use uuid::Uuid;

use backend::{ChunkSink, ExitReason, TermChunk};
use import::{dedupe, parse_sources, tabby_config_path, ImportCandidate};
use known_hosts::KnownHosts;
use manager::{AuthPromptRequest, HostKeyRequest, ManagerEvents, TerminalManager};
use scrollback::ScrollbackStore;
use sessions::{SerialPortInfo, Session, SessionSpec, Settings, Store};
use sftp::{Entry, RemoteStat, SftpPool, SftpProgress};

pub struct AppState {
    pub store: Arc<Store>,
    pub manager: Arc<TerminalManager>,
    pub sftp: Arc<SftpPool>,
    pub scrollback: Arc<ScrollbackStore>,
}

/// ChunkSink that forwards chunks into a Tauri channel (frontend).
struct ChannelSink(Channel<TermChunk>);

impl ChunkSink for ChannelSink {
    fn push(&self, chunk: TermChunk) {
        let _ = self.0.send(chunk);
    }
}

fn parse_id(id: &str) -> Result<Uuid, String> {
    Uuid::parse_str(id).map_err(|e| format!("bad terminal id: {}", e))
}

fn reason_json(reason: &ExitReason) -> serde_json::Value {
    match reason {
        ExitReason::Clean(code) => serde_json::json!({ "kind": "clean", "code": code }),
        ExitReason::Error(msg) => serde_json::json!({ "kind": "error", "message": msg }),
    }
}

#[tauri::command]
async fn open_terminal(
    state: State<'_, AppState>,
    mut spec: SessionSpec,
    size: (u16, u16),
    session_id: Option<String>,
    on_chunk: Channel<TermChunk>,
) -> Result<String, String> {
    // Keyring (Task 11): recover a missing password for the saved session
    // before opening; the sessions.json copy stays the fallback.
    if let Some(sid) = session_id.as_deref() {
        vault::fill_from_keyring(&mut spec, sid);
    }
    let id = state
        .manager
        .open(spec, size, Arc::new(ChannelSink(on_chunk)))
        .await
        .map_err(|e| e.to_string())?;
    Ok(id.to_string())
}

#[tauri::command]
fn write_terminal(state: State<'_, AppState>, id: String, data_b64: String) -> Result<(), String> {
    let id = parse_id(&id)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_b64)
        .map_err(|e| e.to_string())?;
    state.manager.write(id, &bytes).map_err(|e| e.to_string())
}

#[tauri::command]
fn resize_terminal(state: State<'_, AppState>, id: String, cols: u16, rows: u16) {
    if let Ok(id) = parse_id(&id) {
        state.manager.resize(id, cols, rows);
    }
}

/// RDP desktop resize in pixels. Routed through the terminal's input channel
/// as a JSON payload; the RDP backend maps it to an RDP Resize input event.
/// `scale` is the device pixel ratio (integer, >= 1) used for HiDPI sizing.
#[tauri::command]
fn rdp_resize(
    state: State<'_, AppState>,
    id: String,
    width: u16,
    height: u16,
    scale: Option<u32>,
) -> Result<(), String> {
    let id = parse_id(&id)?;
    let payload = serde_json::to_vec(&serde_json::json!({
        "kind": "resize",
        "width": width,
        "height": height,
        "scale": scale.unwrap_or(1),
    }))
    .map_err(|e| e.to_string())?;
    state.manager.write(id, &payload).map_err(|e| e.to_string())
}

#[tauri::command]
fn close_terminal(state: State<'_, AppState>, id: String) {
    if let Ok(id) = parse_id(&id) {
        state.manager.close(id);
    }
}

#[tauri::command]
fn list_sessions(state: State<'_, AppState>) -> Vec<Session> {
    state.store.list_sessions()
}

#[tauri::command]
fn save_session(state: State<'_, AppState>, session: Session) -> Session {
    let saved = state.store.upsert_session(session);
    // F6: the OS credential store is the preferred home for passwords. On a
    // successful store write, strip the plaintext copy from sessions.json.
    // An empty password field means "keep what is stored" — never clobber the
    // secret with "". Without a usable store, the plaintext stays (graceful
    // degradation).
    if let Some(pw) = vault::password_of(&saved.spec) {
        if pw.is_empty() {
            return saved;
        }
        if vault::store_password(&saved.id.to_string(), pw).is_ok() {
            let mut stripped = saved.clone();
            vault::strip_plaintext(&mut stripped.spec);
            return state.store.upsert_session(stripped);
        }
    }
    saved
}

#[tauri::command]
fn delete_session(state: State<'_, AppState>, id: String) -> bool {
    match Uuid::parse_str(&id) {
        Ok(id) => {
            let ok = state.store.delete_session(id);
            if ok {
                vault::forget_password(&id.to_string());
            }
            ok
        }
        Err(_) => false,
    }
}

#[tauri::command]
fn touch_session(state: State<'_, AppState>, id: String) {
    if let Ok(id) = Uuid::parse_str(&id) {
        state.store.touch_session(id);
    }
}

/// T3 (0.2.0): persist a new session order (drag reorder). `ids` must be a
/// permutation of all stored session ids; anything else is an error.
#[tauri::command]
fn reorder_sessions(state: State<'_, AppState>, ids: Vec<String>) -> Result<(), String> {
    let mut parsed = Vec::with_capacity(ids.len());
    for id in &ids {
        parsed.push(Uuid::parse_str(id).map_err(|e| format!("bad session id {}: {}", id, e))?);
    }
    state
        .store
        .reorder_sessions(parsed)
        .map_err(|e| e.to_string())
}

/// T4 (0.2.0): scan the Tabby config and the OpenSSH client config, returning
/// import candidates deduplicated against the current sessions. A missing
/// file yields nothing — never an error.
#[tauri::command]
fn import_scan(state: State<'_, AppState>) -> Vec<ImportCandidate> {
    let tabby = tabby_config_path().and_then(|p| std::fs::read_to_string(p).ok());
    let ssh = dirs::home_dir()
        .map(|h| h.join(".ssh").join("config"))
        .and_then(|p| std::fs::read_to_string(p).ok());
    let candidates = parse_sources(tabby.as_deref(), ssh.as_deref());
    dedupe(candidates, &state.store.list_sessions())
}

/// T4 (0.2.0): persist the accepted (non-duplicate) candidates as new
/// sessions. Passwords are never copied — the parsers emit Interactive auth
/// (or a key path only). Returns how many sessions were saved.
#[tauri::command]
fn import_apply(state: State<'_, AppState>, items: Vec<ImportCandidate>) -> usize {
    let mut saved = 0;
    for item in items {
        if item.duplicate {
            continue;
        }
        state
            .store
            .upsert_session(Session::new(&item.name, item.spec));
        saved += 1;
    }
    saved
}

/// T3 (0.3.0): export the full configuration as one JSON string. The webview
/// saves it via a Blob anchor download — no file IO happens here. With
/// include_secrets the keyring refills missing passwords first, so the file
/// carries the real secret only on explicit opt-in.
#[tauri::command]
fn config_export(state: State<'_, AppState>, include_secrets: bool) -> Result<String, String> {
    let mut sessions = state.store.list_sessions();
    if include_secrets {
        for s in sessions.iter_mut() {
            crate::vault::fill_from_keyring(&mut s.spec, &s.id.to_string());
        }
    }
    let doc =
        crate::configio::build_export(&state.store.get_settings(), &sessions, include_secrets);
    serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())
}

/// T3 (0.3.0): parse an imported config file and preview it against the
/// current sessions (duplicate flags per row). Never writes anything.
#[tauri::command]
fn config_import_preview(
    state: State<'_, AppState>,
    text: String,
) -> Result<crate::configio::ImportPreview, String> {
    let doc = crate::configio::parse_import(&text)?;
    Ok(crate::configio::dedupe_import(
        doc,
        &state.store.list_sessions(),
    ))
}

/// T3 (0.3.0): apply accepted import rows. Backs sessions.json up FIRST
/// (timestamped), then upserts every sent session whose id is NOT already in
/// the store (non-destructive: existing ids are skipped, reported as such).
/// When `settings` is Some, the exported settings replace the current ones.
#[tauri::command]
fn config_import_apply(
    state: State<'_, AppState>,
    items: Vec<Session>,
    settings: Option<Settings>,
) -> crate::configio::ImportSummary {
    let mut added = 0;
    let mut skipped = 0;
    if !items.is_empty() {
        state.store.backup_sessions_now();
        let existing_ids: std::collections::HashSet<Uuid> = state
            .store
            .list_sessions()
            .into_iter()
            .map(|s| s.id)
            .collect();
        for s in items {
            if existing_ids.contains(&s.id) {
                skipped += 1;
                continue;
            }
            state.store.upsert_session(s);
            added += 1;
        }
    }
    if let Some(settings) = settings {
        state.store.set_settings(&settings);
    }
    crate::configio::ImportSummary { added, skipped }
}

#[tauri::command]
fn list_serial_ports() -> Vec<SerialPortInfo> {
    backend::serial::list_ports()
}

#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> Settings {
    state.store.get_settings()
}

#[tauri::command]
fn set_settings(state: State<'_, AppState>, settings: Settings) -> Settings {
    state.store.set_settings(&settings);
    state.store.get_settings()
}

#[tauri::command]
fn save_workspace(state: State<'_, AppState>, json: String) {
    state.store.save_workspace(&json);
}

#[tauri::command]
fn load_workspace(state: State<'_, AppState>) -> String {
    state.store.load_workspace()
}

/// User answered a host-key prompt. Forwards the decision to the manager,
/// which resolves the parked question (and persists the key on accept).
#[tauri::command]
fn verify_host(
    state: State<'_, AppState>,
    host: String,
    fingerprint: String,
    accept: bool,
) -> bool {
    tracing::info!(
        "host-key decision for {} {} accept={}",
        host,
        fingerprint,
        accept
    );
    state.manager.resolve_host_key(&fingerprint, accept);
    accept
}

/// User answered a keyboard-interactive challenge. Forwards the answers to
/// the manager, which resolves the parked question for that terminal.
#[tauri::command]
fn resolve_auth_prompt(
    state: State<'_, AppState>,
    id: String,
    answers: Vec<String>,
) -> Result<(), String> {
    let id = parse_id(&id)?;
    state.manager.resolve_auth_prompt(id, answers);
    Ok(())
}

fn parse_sftp_id(id: &str) -> Result<Uuid, String> {
    Uuid::parse_str(id).map_err(|e| format!("bad sftp id: {}", e))
}

/// Open a fresh SSH+SFTP connection for an ssh session spec; returns the pool
/// id used by the other sftp_* commands. Host-key prompts route through the
/// manager's gate; a prompt for a non-terminal id has no pane to render it,
/// so such connections block until the key is answered elsewhere.
#[tauri::command]
async fn sftp_open(state: State<'_, AppState>, spec: SessionSpec) -> Result<String, String> {
    let id = Uuid::new_v4();
    let resolver = state.manager.ssh_hostkey_resolver(id);
    state
        .sftp
        .connect(&spec, resolver)
        .await
        .map(|u| u.to_string())
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn sftp_list(
    state: State<'_, AppState>,
    id: String,
    path: Option<String>,
) -> Result<Vec<Entry>, String> {
    let id = parse_sftp_id(&id)?;
    state
        .sftp
        .list(id, path.as_deref())
        .await
        .map_err(|e| e.to_string())
}

/// Download a remote file into the OS downloads directory. Returns the target
/// directory on success. `token` is a frontend-generated transfer id: it keys
/// the cancel flag (see `sftp_cancel`) and every progress event carries it so
/// the UI can route events to the right row.
#[tauri::command]
async fn sftp_download(
    state: State<'_, AppState>,
    id: String,
    remote: String,
    token: String,
    on_progress: Channel<SftpProgress>,
) -> Result<String, String> {
    let id = parse_sftp_id(&id)?;
    let dir = dirs::download_dir().ok_or_else(|| "no downloads directory found".to_string())?;
    let cancel = state.sftp.begin_cancel(&id.to_string(), &token);
    let sink = on_progress.clone();
    let mut report = move |p: SftpProgress| {
        let _ = sink.send(p);
    };
    let res = state
        .sftp
        .download(
            id,
            &remote,
            &dir.to_string_lossy(),
            &token,
            Some(cancel),
            Some(&mut report),
        )
        .await;
    state.sftp.end_cancel(&token);
    res.map_err(|e| e.to_string())?;
    Ok(dir.to_string_lossy().into_owned())
}

/// Upload a local filesystem path to a remote path.
#[tauri::command]
async fn sftp_upload(
    state: State<'_, AppState>,
    id: String,
    local_path: String,
    remote_path: String,
) -> Result<(), String> {
    let id = parse_sftp_id(&id)?;
    state
        .sftp
        .upload(id, &local_path, &remote_path)
        .await
        .map_err(|e| e.to_string())
}

/// Upload raw bytes (webview file picker) as `remote_dir/name`. Same token /
/// progress contract as `sftp_download`.
#[tauri::command]
async fn sftp_upload_data(
    state: State<'_, AppState>,
    id: String,
    remote_dir: String,
    name: String,
    data_b64: String,
    token: String,
    on_progress: Channel<SftpProgress>,
) -> Result<(), String> {
    let id = parse_sftp_id(&id)?;
    let data = base64::engine::general_purpose::STANDARD
        .decode(data_b64)
        .map_err(|e| e.to_string())?;
    let cancel = state.sftp.begin_cancel(&id.to_string(), &token);
    let sink = on_progress.clone();
    let mut report = move |p: SftpProgress| {
        let _ = sink.send(p);
    };
    let res = state
        .sftp
        .upload_data(
            id,
            &remote_dir,
            &name,
            &data,
            &token,
            Some(cancel),
            Some(&mut report),
        )
        .await;
    state.sftp.end_cancel(&token);
    res.map_err(|e| e.to_string())
}

/// Trip the cancel flag of an in-flight transfer. False when the token is
/// unknown (already finished or never started) — the UI treats that as a no-op.
#[tauri::command]
fn sftp_cancel(state: State<'_, AppState>, id: String, token: String) -> Result<bool, String> {
    let _ = parse_sftp_id(&id)?;
    Ok(state.sftp.request_cancel(&id, &token))
}

#[tauri::command]
async fn sftp_close(state: State<'_, AppState>, id: String) -> Result<(), String> {
    if let Ok(id) = parse_sftp_id(&id) {
        state.sftp.close(id).await;
    }
    Ok(())
}

// --- T2 (0.6.0): file-panel ops backing the mkdir/rename/delete/properties
// UI. All mirror the sftp_list pattern: parse the pool id, delegate, stringify
// the error. ------------------------------------------------------------------

#[tauri::command]
async fn sftp_mkdir(state: State<'_, AppState>, id: String, path: String) -> Result<(), String> {
    let id = parse_sftp_id(&id)?;
    state.sftp.mkdir(id, &path).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn sftp_rename(
    state: State<'_, AppState>,
    id: String,
    from: String,
    to: String,
    overwrite: bool,
) -> Result<(), String> {
    let id = parse_sftp_id(&id)?;
    state
        .sftp
        .rename(id, &from, &to, overwrite)
        .await
        .map_err(|e| e.to_string())
}

/// Delete a file or directory (directories recursively; symlinks are
/// unlinked as links). The error string names every path that failed.
#[tauri::command]
async fn sftp_remove(state: State<'_, AppState>, id: String, path: String) -> Result<(), String> {
    let id = parse_sftp_id(&id)?;
    state
        .sftp
        .remove(id, &path)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn sftp_stat(
    state: State<'_, AppState>,
    id: String,
    path: String,
) -> Result<RemoteStat, String> {
    let id = parse_sftp_id(&id)?;
    state.sftp.stat(id, &path).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn sftp_chmod(
    state: State<'_, AppState>,
    id: String,
    path: String,
    mode: u32,
) -> Result<(), String> {
    let id = parse_sftp_id(&id)?;
    state
        .sftp
        .chmod(id, &path, mode)
        .await
        .map_err(|e| e.to_string())
}

/// Read a remote file for the panel editor, returned base64 (same encoding
/// as `sftp_upload_data`'s `data_b64`). The `max` cap is enforced server-side
/// via a stat-first check — M6.
#[tauri::command]
async fn sftp_read(
    state: State<'_, AppState>,
    id: String,
    path: String,
    max: u64,
) -> Result<String, String> {
    let id = parse_sftp_id(&id)?;
    let data = state
        .sftp
        .read(id, &path, max)
        .await
        .map_err(|e| e.to_string())?;
    Ok(base64::engine::general_purpose::STANDARD.encode(data))
}

/// T6 (0.3.0): per-session scrollback persistence (sidecar scrollback.json).
/// save prunes internally (MAX_LINES/MAX_BYTES); load never errors — an
/// absent or corrupt sidecar yields an empty buffer.
#[tauri::command]
fn save_scrollback(state: State<'_, AppState>, session_id: String, lines: Vec<String>) {
    state.scrollback.save(&session_id, lines);
}

#[tauri::command]
fn load_scrollback(state: State<'_, AppState>, session_id: String) -> Vec<String> {
    state.scrollback.load(&session_id)
}

#[tauri::command]
fn clear_scrollback(state: State<'_, AppState>, session_id: String) {
    state.scrollback.clear(&session_id);
}

/// F8: report a frontend JS error into the app log (rusticterm.log). Before F8
/// the webview's console was invisible to headless gates, so a broken
/// frontend could look "healthy" in automation; every window 'error' and
/// unhandled promise rejection is forwarded here and logged at warn level.
///
/// Messages prefixed `dbg:` are gate/layout diagnostics, not errors.
/// They are dropped by default and only logged (info level, content
/// unchanged, no "js error" wording) when RUSTICTERM_UI_DEBUG=1 — gates that
/// read those probes set the env var themselves. Real JS errors are always
/// logged at warn level, regardless of the flag.
#[tauri::command]
fn report_js_error(message: String) {
    // Only consult the env flag for dbg:-prefixed reports; real errors never
    // depend on it (and this keeps the flag read off the hot error path).
    let dbg_enabled = message.starts_with("dbg:") && dbg_reports_enabled();
    match js_report_route(&message, dbg_enabled) {
        JsReportRoute::Drop => {}
        JsReportRoute::Info => {
            tracing::info!(target: "rusticterm_lib::js", "{}", sanitize_js_error(&message));
        }
        JsReportRoute::Warn => {
            tracing::warn!(target: "rusticterm_lib::js", "js error: {}", sanitize_js_error(&message));
        }
    }
}

/// Where a webview JS report goes. Pure decision, testable without
/// env vars or a subscriber.
#[derive(Debug, Clone, PartialEq, Eq)]
enum JsReportRoute {
    /// `dbg:` diagnostic with RUSTICTERM_UI_DEBUG unset — dropped.
    Drop,
    /// `dbg:` diagnostic with RUSTICTERM_UI_DEBUG=1 — info level, content
    /// unchanged so the gates' `dbg: ` / probe-substring greps keep working.
    Info,
    /// Real JS error — always warn level with the "js error: " prefix.
    Warn,
}

/// Route a webview report. Only a leading `dbg:` marks a diagnostic;
/// a message that merely mentions "dbg:" later is a real error.
fn js_report_route(message: &str, dbg_enabled: bool) -> JsReportRoute {
    if message.starts_with("dbg:") {
        if dbg_enabled {
            JsReportRoute::Info
        } else {
            JsReportRoute::Drop
        }
    } else {
        JsReportRoute::Warn
    }
}

/// RUSTICTERM_UI_DEBUG=1 opts into `dbg:` diagnostic lines. Only the
/// exact value "1" enables them.
fn dbg_reports_enabled() -> bool {
    std::env::var("RUSTICTERM_UI_DEBUG")
        .map(|v| v == "1")
        .unwrap_or(false)
}

/// Cap on the length of a logged JS error report.
const JS_ERROR_MAX_LEN: usize = 500;

/// Sanitize a webview-reported error before it reaches the log: control
/// characters (newlines, tabs, ESC, NUL…) become spaces so a single report
/// can never forge log lines, and the entry is capped in length.
fn sanitize_js_error(message: &str) -> String {
    message
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(JS_ERROR_MAX_LEN)
        .collect()
}

/// 0.4.2: version string for the settings modal (user request). Pure
/// compile-time value — the crate version, which is what the release
/// pipeline stamps onto the artifacts.
#[tauri::command]
fn app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// 2026-12-30: native clipboard bridge (user report: copy/paste dead in
/// SSH on Windows). The async web clipboard is blocked inside Tauri's
/// embedded webviews — WebView2 denies `readText` (no permission handler)
/// and WebKitGTK denies both directions — so the right-click Copy/Paste
/// menu silently no-op'd. arboard reaches the OS clipboard directly on
/// Windows (Win32 API), macOS (NSPasteboard) and Linux (X11 selection or
/// Wayland data-control), giving every platform the same behaviour.
/// Clipboard I/O can block (X11 round-trips, locked Win32 clipboard), so
/// both commands run off the main thread.
///
/// The handle is an app-lifetime singleton (never dropped) on purpose:
/// arboard's Linux `Clipboard` has a Drop impl that hands the data to a
/// clipboard manager and DESTROYS its X11 server window when the last
/// non-global handle goes away. That is designed for process exit, but with
/// a per-command `new()`+drop it silently empties the clipboard after every
/// operation (ownership reverts to none — reproduced 2026-12-30: `xprop
/// -root CLIPBOARD` "not found" seconds after a successful `set_text`).
/// Windows/macOS handles are stateless, so the singleton is a no-op there.
static CLIPBOARD: std::sync::Mutex<Option<std::sync::Mutex<arboard::Clipboard>>> =
    std::sync::Mutex::new(None);

fn with_clipboard<T>(
    f: impl FnOnce(&mut arboard::Clipboard) -> Result<T, String>,
) -> Result<T, String> {
    let mut outer = CLIPBOARD.lock().map_err(|e| e.to_string())?;
    if outer.is_none() {
        let cb = arboard::Clipboard::new().map_err(|e| format!("clipboard open: {e}"))?;
        *outer = Some(std::sync::Mutex::new(cb));
    }
    let inner = outer.as_ref().expect("initialized above");
    let mut guard = inner.lock().map_err(|e| e.to_string())?;
    f(&mut guard)
}

#[tauri::command]
async fn clip_read() -> Result<String, String> {
    tracing::info!(target: "rusticterm_lib", "clip_read: requesting clipboard");
    let text = tauri::async_runtime::spawn_blocking(|| {
        with_clipboard(|cb| cb.get_text().map_err(|e| format!("clipboard read: {e}")))
    })
    .await
    .map_err(|e| e.to_string())??;
    tracing::info!(target: "rusticterm_lib", "clip_read: got {} chars", text.len());
    Ok(text)
}

#[tauri::command]
async fn clip_write(text: String) -> Result<(), String> {
    tracing::info!(target: "rusticterm_lib", "clip_write: setting {} chars", text.len());
    tauri::async_runtime::spawn_blocking(move || {
        with_clipboard(|cb| {
            cb.set_text(text)
                .map_err(|e| format!("clipboard write: {e}"))
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    tracing::info!(target: "rusticterm_lib", "clip_write: done");
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Best-effort logging: file under the config dir, stderr fallback.
    let config_dir = dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("rusticterm");
    // Up to 0.5.0 the app was called Termix: carry its data over once.
    legacy::migrate_config_dir(&config_dir);
    let _ = fsutil::ensure_dir_private(&config_dir);
    // Tighten the config dir (0700) and every file the app knows about to
    // 0600 before anything reads or writes them. Symlinks and unknown files
    // are never touched.
    fsutil::repair_private_perms(&config_dir);
    // M6 (deliberate ruling): append mode, not File::create's truncation —
    // log history survives restarts. The file is best-effort diagnostics at
    // info level only, so unbounded growth stays small in practice; stderr
    // remains the fallback when the file cannot be opened.
    // on unix the log is born 0600 (it can contain input fragments and
    // error messages).
    let mut log_opts = std::fs::OpenOptions::new();
    log_opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        log_opts.mode(fsutil::PRIVATE_FILE_MODE);
    }
    let log_result = log_opts.open(config_dir.join("rusticterm.log"));
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "rusticterm_lib=info,tauri=warn".into());
    match log_result {
        Ok(file) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(std::sync::Mutex::new(file))
                .try_init();
        }
        Err(_) => {
            let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
        }
    }

    tauri::Builder::default()
        // F3: second launch in the same session raises the running window
        // instead of opening a second copy. The init callback runs inside the
        // FIRST instance when another process starts; it then focuses "main"
        // and the plugin exits the second process.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.show();
                let _ = win.unminimize();
                let _ = win.set_focus();
            }
        }))
        .setup(move |app| {
            let store = Arc::new(Store::open(config_dir.clone()));
            // F6: one-shot migration of plaintext session passwords into the
            // OS credential store; sessions.json.bak keeps the pristine copy.
            // Without a usable store the plaintext stays and a warning logs.
            vault::migrate_at_startup(&store, &vault::store_password);
            // Once the migration is proven complete, drop the pristine
            // plaintext backup; any doubt keeps it. This runs unconditionally —
            // even when no migration happened this run — so a leftover .bak
            // from a previous run is still cleaned up when it is safe to do so.
            vault::cleanup_backup(&config_dir, &vault::load_password);
            let hostkeys = Arc::new(Mutex::new(KnownHosts::load(store.known_hosts_path())));
            let app_handle = app.handle().clone();
            let exit_handle = app_handle.clone();
            let hostkey_handle = app_handle.clone();
            let auth_handle = app_handle.clone();
            let manager = Arc::new(TerminalManager::new(
                ManagerEvents {
                    on_exit: Arc::new(move |id, reason| {
                        let _ = exit_handle.emit(
                            "term-exit",
                            serde_json::json!({ "id": id.to_string(), "reason": reason_json(&reason) }),
                        );
                    }),
                    on_hostkey: Arc::new(move |req: HostKeyRequest| {
                        let _ = hostkey_handle.emit(
                            "host-key-request",
                            serde_json::json!({
                                "id": req.id.to_string(),
                                "host": req.host,
                                "fingerprint": req.fingerprint,
                                // F5: set when a stored key changed; the UI
                                // warns with old + new fingerprint.
                                "old_fingerprint": req.old_fingerprint
                            }),
                        );
                    }),
                    on_auth: Arc::new(move |req: AuthPromptRequest| {
                        let _ = auth_handle.emit(
                            "auth-prompt-request",
                            serde_json::json!({
                                "id": req.id.to_string(),
                                "prompts": req.prompts.iter().map(|p| serde_json::json!({
                                    "text": p.text,
                                    "echo": p.echo
                                })).collect::<Vec<_>>()
                            }),
                        );
                    }),
                },
                Arc::clone(&store),
                hostkeys,
            ));
            app.manage(AppState {
                store,
                manager,
                sftp: Arc::new(SftpPool::default()),
                scrollback: Arc::new(ScrollbackStore::open(config_dir.clone())),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            open_terminal,
            write_terminal,
            resize_terminal,
            rdp_resize,
            close_terminal,
            list_sessions,
            save_session,
            delete_session,
            touch_session,
            reorder_sessions,
            import_scan,
            import_apply,
            config_export,
            config_import_preview,
            config_import_apply,
            list_serial_ports,
            get_settings,
            set_settings,
            save_workspace,
            load_workspace,
            verify_host,
            resolve_auth_prompt,
            sftp_open,
            sftp_list,
            sftp_download,
            sftp_upload,
            sftp_upload_data,
            sftp_cancel,
            sftp_close,
            sftp_mkdir,
            sftp_rename,
            sftp_remove,
            sftp_stat,
            sftp_chmod,
            sftp_read,
            save_scrollback,
            load_scrollback,
            clear_scrollback,
            report_js_error,
            app_version,
            clip_read,
            clip_write
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    /// T5 (0.6.0): OS→webview file drops must stay DISABLED in the window
    /// config so the webview's own HTML5 drag events reach the SFTP panel.
    /// The real tauri-utils key is `drag_drop_enabled` (config.rs:2343,
    /// serde camelCase `dragDropEnabled`, default true); the rev-2 design's
    /// `fileDropEnabled` never existed and serde would silently ignore it.
    /// Red before T5: the key is absent from tauri.conf.json.
    #[test]
    fn drag_drop_disabled_in_window_config() {
        let raw = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tauri.conf.json"))
            .expect("tauri.conf.json readable");
        let conf: serde_json::Value = serde_json::from_str(&raw).expect("valid json");
        let wins = conf["app"]["windows"]
            .as_array()
            .expect("app.windows array");
        assert!(!wins.is_empty(), "at least one window configured");
        assert_eq!(
            wins[0]["dragDropEnabled"],
            serde_json::Value::Bool(false),
            "T5: dragDropEnabled must be false so HTML5 drops reach the webview"
        );
        assert!(
            wins[0].get("fileDropEnabled").is_none(),
            "the non-existent rev-2 key must not creep back in"
        );
    }

    /// F8: a JS error reported from the webview must reach rusticterm.log, so a
    /// headless UI gate can assert a clean frontend instead of trusting the
    /// invisible console. Red before F8: report_js_error does not exist yet.
    #[test]
    fn js_errors_reach_the_log() {
        use std::io::Write;

        struct Shared(Arc<Mutex<Vec<u8>>>);
        impl Write for Shared {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().write(buf)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.0.lock().unwrap().flush()
            }
        }

        let buf = Arc::new(Mutex::new(Vec::new()));
        let handle = Arc::clone(&buf);
        let make = move || Shared(Arc::clone(&handle));
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter("rusticterm_lib=info")
            .with_writer(make)
            .finish();
        // set_default is process-global; a later call is a no-op, which is
        // fine because every assertion in this suite reads only its own buffer.
        // The returned guard resets the default subscriber when dropped, so
        // it must stay bound for the whole test (NOT `let _ = ...`, which
        // drops it immediately).
        let _guard = tracing::subscriber::set_default(subscriber);

        super::report_js_error("TypeError: undefined is not a function".to_string());

        let logged = String::from_utf8_lossy(&buf.lock().unwrap()).to_string();
        assert!(
            logged.contains("TypeError: undefined is not a function"),
            "js error missing from log: {logged:?}"
        );
    }

    /// A webview error report must never forge log lines
    /// (control chars become spaces) and never flood the log (length cap).
    #[test]
    fn sanitize_js_error_strips_control_chars() {
        let out = super::sanitize_js_error("a\nb\r\t\x00\x1b[31mred\x1b[0m");
        assert!(
            !out.chars().any(|c| c.is_control()),
            "no control chars may reach the log: {out:?}"
        );
        assert!(out.starts_with("a b"), "word separation kept: {out:?}");
    }

    #[test]
    fn sanitize_js_error_caps_length() {
        let out = super::sanitize_js_error(&"x".repeat(10_000));
        assert_eq!(out.chars().count(), super::JS_ERROR_MAX_LEN);
    }

    // ---- `dbg:` diagnostics are opt-in via RUSTICTERM_UI_DEBUG ----
    //
    // `dbg:` lines (layout probes, gate aids) used to hit rusticterm.log at
    // warn level on every run. They are now dropped unless the operator sets
    // RUSTICTERM_UI_DEBUG=1; real JS errors are always logged as before.

    /// Serializes the tests that mutate RUSTICTERM_UI_DEBUG (std::env is
    /// process-global). Poison-tolerant: one failing assertion must not
    /// cascade into unrelated env tests.
    fn lock_ui_debug_env() -> std::sync::MutexGuard<'static, ()> {
        static UI_DEBUG_ENV_LOCK: Mutex<()> = Mutex::new(());
        UI_DEBUG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Run `f` with a capturing subscriber installed as this thread's default
    /// and return everything it logged. `set_default` is thread-local, so
    /// this never interferes with other tests' subscribers.
    fn capture_js_log(f: impl FnOnce()) -> String {
        use std::io::Write;

        struct Shared(Arc<Mutex<Vec<u8>>>);
        impl Write for Shared {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().write(buf)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.0.lock().unwrap().flush()
            }
        }

        let buf = Arc::new(Mutex::new(Vec::new()));
        let handle = Arc::clone(&buf);
        let make = move || Shared(Arc::clone(&handle));
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter("rusticterm_lib=info")
            .with_writer(make)
            .finish();
        // The guard resets the default when dropped; it must stay bound for
        // the whole capture (NOT `let _ = ...`, which drops it immediately).
        let _guard = tracing::subscriber::set_default(subscriber);
        f();
        let captured = buf.lock().unwrap();
        String::from_utf8_lossy(&captured).to_string()
    }

    /// Pure decision table: dbg reports follow the env flag, real errors
    /// always warn regardless of it.
    #[test]
    fn js_report_route_decisions() {
        use super::JsReportRoute as R;
        // dbg: dropped without the env flag, info with it.
        assert_eq!(
            super::js_report_route("dbg: rect kind=button x=1", false),
            R::Drop
        );
        assert_eq!(
            super::js_report_route("dbg: rect kind=button x=1", true),
            R::Info
        );
        assert_eq!(super::js_report_route("dbg:", true), R::Info);
        // Real errors: always warn, env flag irrelevant.
        assert_eq!(
            super::js_report_route("TypeError: undefined is not a function", false),
            R::Warn
        );
        assert_eq!(
            super::js_report_route("TypeError: undefined is not a function", true),
            R::Warn
        );
        // A message that merely mentions dbg: mid-string is a real error.
        assert_eq!(
            super::js_report_route("Error: see dbg: docs", false),
            R::Warn
        );
    }

    /// The env flag: only the exact value "1" enables dbg reports.
    #[test]
    fn dbg_reports_enabled_reads_env() {
        let _lock = lock_ui_debug_env();
        std::env::remove_var("RUSTICTERM_UI_DEBUG");
        assert!(
            !super::dbg_reports_enabled(),
            "unset must disable dbg reports"
        );
        std::env::set_var("RUSTICTERM_UI_DEBUG", "1");
        assert!(super::dbg_reports_enabled(), "=1 must enable dbg reports");
        std::env::set_var("RUSTICTERM_UI_DEBUG", "0");
        assert!(!super::dbg_reports_enabled(), "=0 must disable dbg reports");
        std::env::set_var("RUSTICTERM_UI_DEBUG", "");
        assert!(
            !super::dbg_reports_enabled(),
            "empty must disable dbg reports"
        );
        std::env::remove_var("RUSTICTERM_UI_DEBUG");
    }

    /// End-to-end through report_js_error: without the env flag a dbg report
    /// leaves the log completely empty; real errors still land in it.
    #[test]
    fn dbg_reports_dropped_by_default() {
        let _lock = lock_ui_debug_env();
        std::env::remove_var("RUSTICTERM_UI_DEBUG");
        let logged = capture_js_log(|| {
            super::report_js_error("dbg: rect kind=button id=btn-files x=10".to_string());
        });
        assert!(
            !logged.contains("dbg:"),
            "dbg reports must not reach the log by default: {logged:?}"
        );
        // Real errors are unaffected by the flag.
        let logged = capture_js_log(|| {
            super::report_js_error("TypeError: undefined is not a function".to_string());
        });
        assert!(
            logged.contains("js error: TypeError: undefined is not a function"),
            "real js errors must always be logged: {logged:?}"
        );
    }

    /// End-to-end with the env flag: dbg reports reach the log with their
    /// content unchanged (gates grep the `dbg: ` prefix and the probe
    /// substrings) and without the words "js error".
    #[test]
    fn dbg_reports_reach_log_with_env_flag() {
        let _lock = lock_ui_debug_env();
        std::env::set_var("RUSTICTERM_UI_DEBUG", "1");
        let logged = capture_js_log(|| {
            super::report_js_error("dbg: rect kind=button id=btn-files x=10".to_string());
        });
        std::env::remove_var("RUSTICTERM_UI_DEBUG");
        assert!(
            logged.contains("dbg: rect kind=button id=btn-files x=10"),
            "dbg content must reach the log unchanged with the env flag: {logged:?}"
        );
        assert!(
            !logged.contains("js error"),
            "dbg lines must not carry the js-error wording: {logged:?}"
        );
    }

    /// Every relative import in the frontend must resolve to a file that
    /// exists. Regression for v0.1.0/v0.1.1: js/ipc.js imported
    /// './vendor/tauri/core.js' instead of '../vendor/tauri/core.js', so the
    /// webview served index.html for the module URL and app.js never ran
    /// (empty dark window). cargo test and node --check cannot see this:
    /// node --check never resolves import specifiers, and Tauri answers 200.
    #[test]
    fn frontend_relative_imports_resolve() {
        let frontend = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("frontend");

        let mut checked_files = 0usize;
        let mut checked_imports = 0usize;
        let mut broken: Vec<String> = Vec::new();

        let mut stack = vec![frontend.join("js"), frontend.join("vendor/tauri")];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir)
                .unwrap_or_else(|e| panic!("cannot read frontend dir {}: {}", dir.display(), e))
            {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().and_then(|e| e.to_str()) != Some("js") {
                    continue;
                }
                let src = std::fs::read_to_string(&path).expect("utf-8 frontend file");
                checked_files += 1;
                for spec in relative_specifiers(&src) {
                    checked_imports += 1;
                    let target = normalize(&path.parent().unwrap().join(&spec));
                    if !target.exists() {
                        broken.push(format!(
                            "{}: '{}' -> missing {}",
                            path.display(),
                            spec,
                            target.display()
                        ));
                    }
                }
            }
        }

        assert!(
            checked_files >= 12,
            "expected to check at least 12 frontend files, found {}",
            checked_files
        );
        assert!(
            checked_imports >= 15,
            "expected to check at least 15 frontend imports, found {}",
            checked_imports
        );
        assert!(
            broken.is_empty(),
            "broken relative imports:\n{}",
            broken.join("\n")
        );
    }

    /// Extract every relative import specifier ('./x' or '../x') from static
    /// `from '...'` / `from "..."` and dynamic `import('...')` statements.
    /// Bare specifiers (@tauri-apps/...) are resolved by the webview and are
    /// out of scope.
    fn relative_specifiers(src: &str) -> Vec<String> {
        let mut out = Vec::new();
        for (kw, _rest) in [("from", true), ("import", false)] {
            let bytes = src.as_bytes();
            let klen = kw.len();
            let mut i = 0usize;
            while i + klen < bytes.len() {
                if !src.is_char_boundary(i) || !src.is_char_boundary(i + klen) {
                    i += 1;
                    continue;
                }
                if !src[i..i + klen].eq_ignore_ascii_case(kw) {
                    i += 1;
                    continue;
                }
                // keyword must not be part of a longer identifier
                let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
                let after = bytes[i + klen];
                let after_ok = if kw == "from" {
                    after == b' ' || after == b'\t' || after == b'\n' || after == b'\r'
                } else {
                    after == b'('
                };
                i += klen;
                if !before_ok || !after_ok {
                    continue;
                }
                // skip whitespace
                while i < bytes.len() && (bytes[i] as char).is_whitespace() {
                    i += 1;
                }
                if i >= bytes.len() {
                    break;
                }
                let quote = bytes[i];
                if quote != b'\'' && quote != b'"' {
                    continue;
                }
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                if i >= bytes.len() {
                    break;
                }
                let spec = &src[start..i];
                if spec.starts_with("./") || spec.starts_with("../") {
                    out.push(spec.to_string());
                }
                i += 1;
            }
        }
        out
    }

    /// Collapse '.' and '..' path segments so '../vendor/tauri/core.js'
    /// resolves against the importing file's directory.
    fn normalize(path: &std::path::Path) -> std::path::PathBuf {
        use std::path::{Component, PathBuf};
        let mut out = PathBuf::new();
        for comp in path.components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                other => out.push(other),
            }
        }
        out
    }

    /// Task 1 (0.3.0): the release webview is hardened — a CSP policy is set
    /// on app.security and devtools are explicitly disabled on the window.
    /// Red before hardening: csp is null and devtools is absent.
    #[test]
    fn config_hardened_csp_and_devtools() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tauri.conf.json");
        let text = std::fs::read_to_string(&path).expect("tauri.conf.json readable");
        let conf: serde_json::Value = serde_json::from_str(&text).expect("valid json");
        let csp = conf["app"]["security"]["csp"]
            .as_str()
            .expect("app.security.csp must be a string, not null");
        assert!(csp.contains("default-src"), "csp lacks default-src: {csp}");
        assert!(csp.contains("script-src"), "csp lacks script-src: {csp}");
        let win = &conf["app"]["windows"][0];
        assert_eq!(
            win["devtools"],
            serde_json::Value::Bool(false),
            "window devtools must be false"
        );
        assert_eq!(
            win["title"],
            serde_json::Value::String("RusticTerm".into()),
            "window title kept"
        );
    }

    /// 0.4.2: the settings modal shows the app version (user request).
    /// `app_version` must return the crate version as X.Y.Z and stay in
    /// sync with the tauri.conf.json version field the release pipeline
    /// reads. Red before implementation: no app_version command exists.
    #[test]
    fn app_version_is_semver_and_matches_conf() {
        let v = super::app_version();
        let parts: Vec<&str> = v.split('.').collect();
        assert_eq!(parts.len(), 3, "expected X.Y.Z, got {v:?}");
        for p in &parts {
            assert!(
                !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()),
                "non-numeric version part in {v:?}"
            );
        }
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tauri.conf.json");
        let text = std::fs::read_to_string(&path).expect("tauri.conf.json readable");
        let conf: serde_json::Value = serde_json::from_str(&text).expect("valid json");
        assert_eq!(
            conf["version"].as_str().unwrap_or(""),
            v,
            "Cargo.toml and tauri.conf.json versions drifted"
        );
    }
}
