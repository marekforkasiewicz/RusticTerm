//! Session and settings models with JSON persistence.
//!
//! Storage layout under the store directory:
//! - `sessions.json`   — `{"version":1,"sessions":[...]}`
//! - `settings.json`   — Settings object
//! - `workspace.json`  — written/read by the frontend via raw-string commands
//! - `known_hosts.json`— managed by `known_hosts.rs`
//!
//! Writes are atomic (tmp file + rename); sessions/settings get mode 0600 on Unix.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SshAuth {
    Password(String),
    Key {
        path: String,
        #[serde(default)]
        passphrase: Option<String>,
    },
    Interactive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Parity {
    None,
    Even,
    Odd,
}

/// T6 (0.2.0): optional jump (bastion) host for SSH sessions. The inner
/// session is tunneled through a direct-tcpip channel on the jump connection.
/// `user`/`auth` omitted ⇒ reuse the target's user/auth (T6 ruling).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JumpSpec {
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub auth: Option<SshAuth>,
}

fn default_ssh_port() -> u16 {
    22
}

/// T6 (0.2.0): port forwardings attached to an SSH session, established at
/// connect time alongside the shell channel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Forward {
    /// -L: listen on 127.0.0.1:bind_port locally, dial dest_host:dest_port
    /// per accepted connection through a direct-tcpip channel.
    Local {
        bind_port: u16,
        dest_host: String,
        dest_port: u16,
    },
    /// -R: ask the server to listen on bind_port; inbound connections are
    /// tunnelled back and dialled to dest_host:dest_port from the client.
    Remote {
        bind_port: u16,
        dest_host: String,
        dest_port: u16,
    },
    /// -D: local SOCKS proxy on bind_port; each CONNECT opens a
    /// direct-tcpip channel to the requested destination.
    Dynamic { bind_port: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SessionSpec {
    Ssh {
        host: String,
        port: u16,
        user: String,
        auth: SshAuth,
        /// T6 (0.2.0): tunnel the session through a jump host.
        #[serde(default)]
        jump: Option<JumpSpec>,
        /// T6 (0.2.0): port forwardings opened at connect time.
        #[serde(default)]
        forwards: Vec<Forward>,
        /// T6 (0.2.0): when true and the auth is Interactive, sign via
        /// ssh-agent instead of prompting.
        #[serde(default)]
        agent: bool,
    },
    Local {
        #[serde(default)]
        shell: Option<String>,
        #[serde(default)]
        args: Vec<String>,
    },
    Telnet {
        host: String,
        port: u16,
    },
    Serial {
        device: String,
        baud: u32,
        data_bits: u8,
        parity: Parity,
        stop_bits: u8,
    },
    Rdp {
        host: String,
        port: u16,
        #[serde(default)]
        user: Option<String>,
        #[serde(default)]
        password: Option<String>,
        #[serde(default)]
        domain: Option<String>,
        #[serde(default = "default_width")]
        width: u16,
        #[serde(default = "default_height")]
        height: u16,
    },
}

fn default_width() -> u16 {
    1280
}
fn default_height() -> u16 {
    720
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Appearance {
    #[serde(default)]
    pub theme: Option<String>,
    #[serde(default)]
    pub font_size: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: Uuid,
    pub name: String,
    #[serde(flatten)]
    pub spec: SessionSpec,
    #[serde(default)]
    pub appearance: Option<Appearance>,
    #[serde(default)]
    pub auto_reconnect: bool,
    #[serde(default)]
    pub last_used: Option<String>,
}

impl Session {
    pub fn new(name: &str, spec: SessionSpec) -> Self {
        Session {
            id: Uuid::new_v4(),
            name: name.to_string(),
            spec,
            appearance: None,
            auto_reconnect: false,
            last_used: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
// 2026-12-30 (settings tabs): struct-level default — an old/partial file
// (missing font_size, scrollback, …) merges per-key defaults instead of
// discarding every stored value (whole-file deserialize failure).
#[serde(default)]
pub struct Settings {
    pub theme: String,
    pub color_scheme: String,
    pub font_size: u8,
    pub font_family: String,
    pub scrollback: usize,
    pub restore_tabs: bool,
    /// T1 (0.2.0): UI language — "pl"/"en"; None = follow system language.
    #[serde(default)]
    pub language: Option<String>,
    /// T3 (0.2.0): collapse state per session-type group ("ssh", "local", …).
    #[serde(default)]
    pub collapsed_groups: HashMap<String, bool>,
    /// T9 (0.6.0): the file panel follows the shell's cwd (OSC 7). Old
    /// settings files lack the key — the struct-level serde default fills
    /// it from `Default`, which is ON (fail-safe: matching the frontend's
    /// `s.follow_cwd !== false` check in settings.js).
    pub follow_cwd: bool,
    /// 0.6.2: resizable panels. Persisted widths of the
    /// file panel and the session sidebar in CSS px; the frontend clamps
    /// them to the window on apply (the STORED value survives a window
    /// shrink). Old settings files lack the keys — struct-level serde
    /// default fills the 0.6.2 defaults (300 / 220; the panel default grew
    /// from the 0.6.1 240 px so long names keep priority — Claude review).
    pub panel_width: u32,
    pub sidebar_width: u32,
    /// 0.6.2: text size of the file panel + session list in px (11..24,
    /// default 14 — 12/13 px was too small on 2560x1440 and a 125%
    /// laptop). Ctrl+wheel over the panel and the Appearance-tab field both
    /// edit it; the terminal's font_size stays independent.
    pub panel_font_size: u8,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: "dark".into(),
            color_scheme: "dark".into(),
            font_size: 16,
            font_family: "'Cascadia Mono','Consolas','DejaVu Sans Mono',monospace".into(),
            scrollback: 5000,
            restore_tabs: false,
            language: None,
            collapsed_groups: HashMap::new(),
            // T9 (0.6.0): follow_cwd defaults ON — old files load with the
            // feature enabled; users opt out via the General-tab toggle.
            follow_cwd: true,
            // 0.6.2: the 0.6.1 CSS widths and the 14 px panel default.
            panel_width: 300,
            sidebar_width: 220,
            panel_font_size: 14,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct SessionsFile {
    version: u32,
    sessions: Vec<Session>,
}

/// Strict parse of a sessions file. Unlike [`Store::read_sessions`]
/// (which degrades a corrupt or missing file to an empty list), this returns
/// `None` when the text does not parse — callers that must tell "corrupt"
/// from "no sessions" (the post-migration backup cleanup) use this instead,
/// so a corrupt sessions.json is never mistaken for an empty one.
pub(crate) fn parse_sessions_file(text: &str) -> Option<Vec<Session>> {
    serde_json::from_str::<SessionsFile>(text)
        .ok()
        .map(|f| f.sessions)
}

/// One enumerated serial port (real enumeration arrives with Task 8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SerialPortInfo {
    pub port_name: String,
    pub port_type: String,
}

pub struct Store {
    dir: PathBuf,
    /// Serializes read-modify-write cycles across concurrent Tauri command
    /// threads so upsert/delete/touch cannot lose updates (M2).
    lock: Mutex<()>,
    /// Path of the `sessions.json.corrupt-*` copy made for the
    /// CURRENT corruption event. Only touched under `lock` (from the
    /// write_sessions path); interior mutability keeps Store usable behind
    /// an Arc. One copy per corruption event — never one per read.
    corrupt_copy: Mutex<Option<PathBuf>>,
}

impl Store {
    pub fn open(dir: PathBuf) -> Self {
        if let Err(e) = crate::fsutil::ensure_dir_private(&dir) {
            tracing::warn!("could not create store dir {}: {}", dir.display(), e);
        }
        Store {
            dir,
            lock: Mutex::new(()),
            corrupt_copy: Mutex::new(None),
        }
    }

    fn sessions_path(&self) -> PathBuf {
        self.dir.join("sessions.json")
    }
    fn settings_path(&self) -> PathBuf {
        self.dir.join("settings.json")
    }

    pub fn workspace_path(&self) -> PathBuf {
        self.dir.join("workspace.json")
    }
    pub fn known_hosts_path(&self) -> PathBuf {
        self.dir.join("known_hosts.json")
    }

    fn read_sessions(&self) -> Vec<Session> {
        let raw = fs::read_to_string(self.sessions_path()).ok();
        match raw {
            None => Vec::new(),
            Some(text) => serde_json::from_str::<SessionsFile>(&text)
                .map(|f| f.sessions)
                .unwrap_or_else(|e| {
                    tracing::warn!("sessions.json corrupt, using empty list: {}", e);
                    Vec::new()
                }),
        }
    }

    fn write_sessions(&self, sessions: &[Session]) -> anyhow::Result<()> {
        let path = self.sessions_path();
        // Inspect what is CURRENTLY on disk before overwriting
        // anything (callers hold the lock):
        // - missing file → normal empty start, plain write;
        // - unreadable file (e.g. no permissions) → never overwrite, error;
        // - corrupt file → preserve the exact bytes first (one copy per
        //   corruption event, never one per read), then replace.
        match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<SessionsFile>(&bytes) {
                Ok(_) => self.clear_corrupt_copy(),
                Err(_) => self.preserve_corrupt(&bytes)?,
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.clear_corrupt_copy(),
            Err(e) => {
                tracing::warn!("sessions.json unreadable ({e}); refusing to overwrite");
                return Err(anyhow::anyhow!(
                    "sessions.json unreadable ({e}); refusing to overwrite it"
                ));
            }
        }
        let file = SessionsFile {
            version: 1,
            sessions: sessions.to_vec(),
        };
        atomic_write_json(&path, &file)?;
        // The event is over: the file parses again (or was created fresh).
        self.clear_corrupt_copy();
        Ok(())
    }

    /// Preserve the exact bytes of a corrupt sessions.json as
    /// `sessions.json.corrupt-<unix>` (0600 from creation, never overwriting
    /// an existing file, never writing through a symlink) BEFORE it gets
    /// replaced. At most ONE copy per corruption event: `corrupt_copy`
    /// remembers this event's copy, so repeated write attempts while the
    /// file stays corrupt never stack copies. Any failure aborts the write —
    /// the corrupt file is left untouched and the caller gets an error.
    fn preserve_corrupt(&self, bytes: &[u8]) -> anyhow::Result<()> {
        let have_copy = {
            let guard = self.corrupt_copy.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_deref()
                .map(|p| {
                    fs::symlink_metadata(p)
                        .map(|m| m.is_file())
                        .unwrap_or(false)
                })
                .unwrap_or(false)
        };
        if have_copy {
            return Ok(());
        }
        let unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let dst = self
            .dir
            .join(format!("{}{unix}", crate::fsutil::CORRUPT_BAK_PREFIX));
        crate::fsutil::write_private_new(&dst, bytes)
            .map_err(|e| anyhow::anyhow!("could not preserve corrupt sessions.json: {e}"))?;
        // Fact only: the name carries a timestamp, no session data.
        tracing::info!(
            "preserved corrupt sessions.json as {}",
            dst.file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default()
        );
        *self.corrupt_copy.lock().unwrap_or_else(|e| e.into_inner()) = Some(dst);
        Ok(())
    }

    fn clear_corrupt_copy(&self) {
        *self.corrupt_copy.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn list_sessions(&self) -> Vec<Session> {
        self.read_sessions()
    }

    /// F6: copy sessions.json to sessions.json.bak ONCE — the pristine
    /// pre-migration copy. Returns whether the backup was created (false when
    /// it already exists or there is nothing to back up); an existing backup
    /// is never overwritten, so the original plaintext survives later runs.
    pub fn backup_sessions_once(&self) -> bool {
        let src = self.sessions_path();
        let bak = self.dir.join("sessions.json.bak");
        if bak.exists() || !src.exists() {
            return false;
        }
        // The pristine pre-migration copy keeps plaintext
        // passwords — it is born 0600 regardless of the source's mode.
        crate::fsutil::copy_private(&src, &bak).is_ok()
    }

    /// T3 (0.3.0): timestamped backup of sessions.json before a config
    /// import overwrites it — unlike backup_sessions_once this creates a NEW
    /// file every call (unix seconds in the name), so repeated imports each
    /// keep their own snapshot. Returns the backup path on success.
    pub fn backup_sessions_now(&self) -> Option<PathBuf> {
        let unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let dst = self.dir.join(format!("sessions.import-bak-{unix}.json"));
        match crate::fsutil::copy_private(&self.sessions_path(), &dst) {
            Ok(_) => Some(dst),
            Err(_) => None,
        }
    }

    /// Replace the entire session list in one atomic write. Used by the F6
    /// startup migration to persist stripped specs.
    pub fn replace_sessions(&self, sessions: &[Session]) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.write_sessions(sessions);
    }

    /// Insert or replace a session. A session arriving without an id (nil,
    /// e.g. a frontend that omitted it) gets a fresh one so two id-less
    /// saves cannot collide (M1). The lock serializes the read-modify-write.
    pub fn upsert_session(&self, s: Session) -> Session {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let id = if s.id == Uuid::nil() {
            Uuid::new_v4()
        } else {
            s.id
        };
        let mut s = s;
        s.id = id;
        let mut all = self.read_sessions();
        match all.iter_mut().find(|x| x.id == id) {
            Some(existing) => *existing = s,
            None => all.push(s),
        }
        let _ = self.write_sessions(&all);
        all.iter().find(|x| x.id == id).cloned().unwrap()
    }

    pub fn delete_session(&self, id: Uuid) -> bool {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.read_sessions();
        let before = all.len();
        all.retain(|x| x.id != id);
        if all.len() == before {
            return false;
        }
        let _ = self.write_sessions(&all);
        true
    }

    pub fn touch_session(&self, id: Uuid) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.read_sessions();
        if let Some(s) = all.iter_mut().find(|x| x.id == id) {
            s.last_used = Some(chrono_now());
            let _ = self.write_sessions(&all);
        }
    }

    /// T3 (0.2.0): rewrite the session list in exactly the given id order.
    /// `ids` must be a permutation of the stored ids: unknown, duplicate or
    /// missing ids are rejected so a buggy caller cannot drop data.
    pub fn reorder_sessions(&self, ids: Vec<Uuid>) -> anyhow::Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let all = self.read_sessions();
        let mut pos: HashMap<Uuid, usize> = HashMap::with_capacity(ids.len());
        for (i, id) in ids.iter().enumerate() {
            pos.insert(*id, i);
        }
        if pos.len() != ids.len() {
            anyhow::bail!("duplicate session id in reorder request");
        }
        if pos.len() != all.len() || !all.iter().all(|s| pos.contains_key(&s.id)) {
            anyhow::bail!("ids must be a permutation of the stored session ids");
        }
        let mut ordered = all;
        ordered.sort_by_key(|s| pos[&s.id]);
        self.write_sessions(&ordered)
    }

    pub fn get_settings(&self) -> Settings {
        fs::read_to_string(self.settings_path())
            .ok()
            .and_then(|t| serde_json::from_str::<Settings>(&t).ok())
            .unwrap_or_default()
    }

    pub fn set_settings(&self, s: &Settings) {
        let _ = atomic_write_json(&self.settings_path(), s);
    }

    /// Raw-string workspace persistence: the frontend owns the JSON shape.
    pub fn save_workspace(&self, text: &str) {
        let _ = crate::fsutil::atomic_write_str(&self.workspace_path(), text);
    }

    pub fn load_workspace(&self) -> String {
        fs::read_to_string(self.workspace_path()).unwrap_or_default()
    }
}

fn chrono_now() -> String {
    // RFC3339 UTC timestamp without pulling chrono (kept off the dep list).
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = secs / 86400;
    let rem = secs % 86400;
    // civil_from_days (Howard Hinnant's algorithm)
    let z = days as i64 + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let yyyy = if m <= 2 { y + 1 } else { y };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        yyyy,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> anyhow::Result<()> {
    let text = serde_json::to_string_pretty(value)?;
    crate::fsutil::atomic_write_str(path, &text)
        .map_err(|e| anyhow::anyhow!("write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn tmp_store() -> (TempDir, Store) {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().to_path_buf());
        (dir, store)
    }

    #[test]
    #[cfg(unix)]
    fn store_open_creates_private_dir() {
        // A fresh config dir is created owner-only (0700).
        let d = TempDir::new().unwrap();
        let sub = d.path().join("rusticterm");
        let _store = Store::open(sub.clone());
        assert_eq!(crate::fsutil::file_mode(&sub), 0o700);
    }

    #[test]
    #[cfg(unix)]
    fn saved_session_file_is_private() {
        let (_d, store) = tmp_store();
        store.upsert_session(Session::new(
            "a",
            SessionSpec::Local {
                shell: None,
                args: vec![],
            },
        ));
        assert_eq!(
            crate::fsutil::file_mode(&store.dir.join("sessions.json")),
            0o600
        );
    }

    #[test]
    #[cfg(unix)]
    fn backup_sessions_once_is_private_regardless_of_source() {
        // Sessions.json.bak is 0600 even when the source is
        // 0644 (the script-seeded legacy state observed on this host).
        let (_d, store) = tmp_store();
        store.upsert_session(Session::new(
            "a",
            SessionSpec::Local {
                shell: None,
                args: vec![],
            },
        ));
        crate::fsutil::set_mode(&store.dir.join("sessions.json"), 0o644);
        assert!(store.backup_sessions_once());
        assert_eq!(
            crate::fsutil::file_mode(&store.dir.join("sessions.json.bak")),
            0o600
        );
    }

    #[test]
    #[cfg(unix)]
    fn backup_sessions_now_is_private_regardless_of_source() {
        let (_d, store) = tmp_store();
        store.upsert_session(Session::new(
            "a",
            SessionSpec::Local {
                shell: None,
                args: vec![],
            },
        ));
        crate::fsutil::set_mode(&store.dir.join("sessions.json"), 0o644);
        let bak = store.backup_sessions_now().expect("backup created");
        assert_eq!(crate::fsutil::file_mode(&bak), 0o600);
    }

    #[test]
    fn roundtrip_session() {
        let (_d, store) = tmp_store();
        let spec = SessionSpec::Ssh {
            host: "example.com".into(),
            port: 22,
            user: "u".into(),
            auth: SshAuth::Password("pw".into()),
            jump: None,
            forwards: Vec::new(),
            agent: false,
        };
        let s = Session::new("prod", spec);
        let saved = store.upsert_session(s.clone());
        assert_eq!(saved.id, s.id);
        let list = store.list_sessions();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "prod");
        match &list[0].spec {
            SessionSpec::Ssh {
                host, port, user, ..
            } => {
                assert_eq!(host, "example.com");
                assert_eq!(*port, 22);
                assert_eq!(user, "u");
            }
            other => panic!("expected ssh spec, got {:?}", other),
        }
        store.delete_session(saved.id);
        assert!(store.list_sessions().is_empty());
    }

    #[test]
    fn upsert_assigns_id_when_missing() {
        let (_d, store) = tmp_store();
        let spec = SessionSpec::Local {
            shell: None,
            args: vec![],
        };
        // M1 regression: a session with a nil id must get a fresh one, and
        // two id-less saves must not collide.
        let mut s = Session::new("a", spec.clone());
        s.id = Uuid::nil();
        let saved = store.upsert_session(s.clone());
        assert_ne!(saved.id, Uuid::nil());
        let mut s2 = Session::new("b", spec);
        s2.id = Uuid::nil();
        let saved2 = store.upsert_session(s2);
        assert_ne!(saved2.id, saved.id);
        let list = store.list_sessions();
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn corrupt_store_falls_back_to_defaults() {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("sessions.json"), b"{{{ not json").unwrap();
        std::fs::write(dir.path().join("settings.json"), b"nope").unwrap();
        let store = Store::open(dir.path().to_path_buf());
        assert!(store.list_sessions().is_empty());
        assert_eq!(store.get_settings(), Settings::default());
    }

    // --- A corrupt sessions.json must never be overwritten lossily ---

    /// Paths of the preserved corrupt copies (`sessions.json.corrupt-*`) in
    /// `dir`, sorted for deterministic assertions.
    fn corrupt_copies(dir: &Path) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().starts_with("sessions.json.corrupt-"))
                    .unwrap_or(false)
            })
            .collect();
        v.sort();
        v
    }

    /// Full data-loss scenario, end to end: corrupt sessions.json →
    /// first write (adding a session) → reopen → startup cleanup. The corrupt
    /// bytes must survive as `sessions.json.corrupt-<unix>` (0600), and the
    /// .bak — whose password sessions no longer exist in the replaced live
    /// file — must be KEPT even though the keyring still holds every password.
    #[test]
    fn corrupt_file_then_add_then_cleanup_keeps_backup_and_preserved_copy() {
        let dir = TempDir::new().unwrap();
        let base = dir.path();
        // Pre-corruption state: a password session, backed up pristine.
        let old = {
            let s = Store::open(base.to_path_buf());
            let saved = s.upsert_session(Session::new(
                "stara",
                SessionSpec::Ssh {
                    host: "h".into(),
                    port: 22,
                    user: "u".into(),
                    auth: SshAuth::Password("oldpw".into()),
                    jump: None,
                    forwards: Vec::new(),
                    agent: false,
                },
            ));
            assert!(s.backup_sessions_once(), "pristine backup must be created");
            saved.id
        };
        // Disk damage: sessions.json no longer parses.
        let corrupt = b"{\"version\": 1, \"sessions\": [{\"id\": ";
        std::fs::write(base.join("sessions.json"), corrupt).unwrap();

        // First write after the damage: adding a session.
        let store = Store::open(base.to_path_buf());
        store.upsert_session(Session::new(
            "nowa",
            SessionSpec::Local {
                shell: None,
                args: vec![],
            },
        ));

        // The corrupt bytes survive 0600 under a timestamped name...
        let copies = corrupt_copies(base);
        assert_eq!(copies.len(), 1, "exactly one preserved copy per corruption");
        assert_eq!(std::fs::read(&copies[0]).unwrap(), corrupt);
        #[cfg(unix)]
        assert_eq!(crate::fsutil::file_mode(&copies[0]), 0o600);
        // ...and the live file parses with the new session.
        let reopened = Store::open(base.to_path_buf());
        let list = reopened.list_sessions();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "nowa");

        // Cleanup at the next startup must NOT remove the .bak: even though
        // the keyring still holds the old password, none of the backup's
        // password sessions exists in the replaced sessions.json.
        let mut map = std::collections::HashMap::new();
        map.insert(old.to_string(), "oldpw".to_string());
        let get = |id: &str| map.get(id).cloned();
        let out = crate::vault::cleanup_backup(base, &get);
        assert!(
            matches!(out, crate::vault::BackupCleanup::Kept(_)),
            "backup must survive: {out:?}"
        );
        assert!(base.join("sessions.json.bak").exists());
    }

    /// A write over a CORRUPT file preserves the exact bytes
    /// first (one 0600 copy, timestamped name) and only then replaces it.
    #[test]
    fn corrupt_write_preserves_exact_bytes_before_replacing() {
        let dir = TempDir::new().unwrap();
        let corrupt = b"{\"version\": 1, \"ses";
        fs::write(dir.path().join("sessions.json"), corrupt).unwrap();
        let store = Store::open(dir.path().to_path_buf());
        store
            .write_sessions(&[Session::new(
                "a",
                SessionSpec::Local {
                    shell: None,
                    args: vec![],
                },
            )])
            .expect("write over a corrupt file must succeed after preserving it");
        let copies = corrupt_copies(dir.path());
        assert_eq!(copies.len(), 1);
        assert_eq!(fs::read(&copies[0]).unwrap(), corrupt);
        #[cfg(unix)]
        assert_eq!(crate::fsutil::file_mode(&copies[0]), 0o600);
        // The live file now parses with the new session.
        assert_eq!(store.list_sessions().len(), 1);
    }

    /// A MISSING file is a normal empty start — plain write,
    /// no copy.
    #[test]
    fn missing_file_write_never_creates_a_corrupt_copy() {
        let (_d, store) = tmp_store();
        store.upsert_session(Session::new(
            "a",
            SessionSpec::Local {
                shell: None,
                args: vec![],
            },
        ));
        assert!(corrupt_copies(&store.dir).is_empty());
    }

    /// An UNREADABLE file (no permissions) is NOT "missing":
    /// the write fails and the file stays untouched — no copy either, since
    /// the bytes cannot even be read to preserve them.
    #[test]
    #[cfg(unix)]
    fn unreadable_sessions_file_is_never_overwritten() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("sessions.json");
        let corrupt = b"{\"version\": 1, \"ses";
        fs::write(&path, corrupt).unwrap();
        crate::fsutil::set_mode(&path, 0o000);
        let store = Store::open(dir.path().to_path_buf());
        let err = store
            .write_sessions(&[Session::new(
                "a",
                SessionSpec::Local {
                    shell: None,
                    args: vec![],
                },
            )])
            .expect_err("an unreadable sessions.json must not be overwritten");
        let _ = err;
        crate::fsutil::set_mode(&path, 0o644); // restore so the check can read
        assert_eq!(
            fs::read(&path).unwrap(),
            corrupt,
            "the file must be untouched"
        );
        assert!(
            corrupt_copies(dir.path()).is_empty(),
            "no copy without readable bytes"
        );
    }

    /// "One copy per corruption event" — when this event's
    /// copy already exists (an earlier write attempt preserved it but the
    /// rewrite failed), a retry must NOT stack a second copy; the existing
    /// one stays untouched.
    #[test]
    fn one_copy_per_corruption_event_not_per_write() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("sessions.json"), b"{{{ bad").unwrap();
        let store = Store::open(dir.path().to_path_buf());
        // An earlier attempt already preserved this event's bytes:
        let existing = dir.path().join("sessions.json.corrupt-1");
        fs::write(&existing, b"{{{ bad").unwrap();
        *store.corrupt_copy.lock().unwrap() = Some(existing.clone());
        store
            .write_sessions(&[Session::new(
                "a",
                SessionSpec::Local {
                    shell: None,
                    args: vec![],
                },
            )])
            .expect("write must succeed reusing the existing copy");
        assert_eq!(
            corrupt_copies(dir.path()).len(),
            1,
            "no second copy for the same event"
        );
        assert_eq!(
            fs::read(&existing).unwrap(),
            b"{{{ bad",
            "the existing copy stays untouched"
        );
    }

    /// "One copy per corruption, not a new one on every
    /// read" — reading stays read-only; copies happen on the write path.
    #[test]
    fn reads_of_a_corrupt_file_never_create_a_copy() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("sessions.json"), b"{{{ not json").unwrap();
        let store = Store::open(dir.path().to_path_buf());
        for _ in 0..3 {
            assert!(store.list_sessions().is_empty());
        }
        assert!(corrupt_copies(dir.path()).is_empty());
    }

    #[test]
    fn touch_updates_last_used() {
        let (dir, store) = tmp_store();
        let spec = SessionSpec::Local {
            shell: None,
            args: vec![],
        };
        let s = store.upsert_session(Session::new("loc", spec));
        store.touch_session(s.id);
        // reload from disk
        let store2 = Store::open(dir.path().to_path_buf());
        let list = store2.list_sessions();
        assert_eq!(list.len(), 1);
        assert!(list[0].last_used.is_some());
    }

    #[test]
    fn settings_persist() {
        let (dir, store) = tmp_store();
        let mut s = store.get_settings();
        s.theme = "light".into();
        s.font_size = 18;
        s.restore_tabs = true;
        store.set_settings(&s);
        let store2 = Store::open(dir.path().to_path_buf());
        let loaded = store2.get_settings();
        assert_eq!(loaded.theme, "light");
        assert_eq!(loaded.font_size, 18);
        assert!(loaded.restore_tabs);
    }

    #[test]
    fn workspace_roundtrip_raw_string() {
        let (dir, store) = tmp_store();
        assert_eq!(store.load_workspace(), "");
        let payload = r#"{"tabs":[{"name":"t","spec":{"type":"local"}}],"activeTab":"a1"}"#;
        store.save_workspace(payload);
        let store2 = Store::open(dir.path().to_path_buf());
        assert_eq!(store2.load_workspace(), payload);
    }

    #[test]
    fn serial_port_info_serializes() {
        let info = SerialPortInfo {
            port_name: "/dev/ttyUSB0".into(),
            port_type: "serial".into(),
        };
        let v = serde_json::to_value(&info).unwrap();
        assert_eq!(v["port_name"], "/dev/ttyUSB0");
        assert_eq!(v["port_type"], "serial");
    }

    #[test]
    fn corrupt_workspace_yields_empty() {
        let dir = TempDir::new().unwrap();
        // 0xFF 0xFE are not valid UTF-8 -> read_to_string errors -> empty.
        std::fs::write(dir.path().join("workspace.json"), b"\xff\xfe\xfd garbage").unwrap();
        let store = Store::open(dir.path().to_path_buf());
        assert_eq!(store.load_workspace(), "");
    }

    /// F6: the startup migration backs sessions.json up ONCE (pristine
    /// pre-migration copy) before rewriting it; later backups must not
    /// clobber the original.
    #[test]
    fn backup_sessions_once_keeps_first_backup() {
        let (dir, store) = tmp_store();
        store.upsert_session(Session::new(
            "a",
            SessionSpec::Local {
                shell: None,
                args: vec![],
            },
        ));
        assert!(store.backup_sessions_once());
        let bak1 = std::fs::read_to_string(dir.path().join("sessions.json.bak")).unwrap();
        assert!(bak1.contains("\"a\""));

        // Mutate, then back up again: the first backup must survive.
        store.upsert_session(Session::new(
            "b",
            SessionSpec::Local {
                shell: None,
                args: vec![],
            },
        ));
        assert!(!store.backup_sessions_once());
        let bak2 = std::fs::read_to_string(dir.path().join("sessions.json.bak")).unwrap();
        assert_eq!(bak1, bak2);
    }

    /// T1 (0.2.0): settings gain an optional `language` field. A file that
    /// carries it must deserialize; an old file without it must still load
    /// (None = follow the system language).
    #[test]
    fn language_field_roundtrips_and_defaults() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"theme":"dark","color_scheme":"dark","font_size":16,"font_family":"mono","scrollback":5000,"restore_tabs":false,"language":"pl"}"#,
        )
        .unwrap();
        let store = Store::open(dir.path().to_path_buf());
        let s = store.get_settings();
        assert_eq!(s.language.as_deref(), Some("pl"));

        // old settings file without the field must still load
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"theme":"dark","color_scheme":"dark","font_size":16,"font_family":"mono","scrollback":5000,"restore_tabs":false}"#,
        )
        .unwrap();
        let store2 = Store::open(dir.path().to_path_buf());
        assert_eq!(store2.get_settings().language, None);
    }

    /// 2026-12-30 (settings tabs): an old/partial settings.json must load with
    /// per-key defaults instead of discarding the whole file — present keys
    /// survive, missing keys take their Default value (tabs gate review
    /// focus 2; the modal opens from whatever the store merged).
    #[test]
    fn partial_settings_file_merges_per_key_defaults() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"theme":"light","color_scheme":"dracula","font_family":"mono","scrollback":8000,"restore_tabs":true}"#,
        )
        .unwrap();
        let store = Store::open(dir.path().to_path_buf());
        let s = store.get_settings();
        assert_eq!(s.theme, "light");
        assert_eq!(s.color_scheme, "dracula");
        assert_eq!(s.scrollback, 8000);
        assert!(s.restore_tabs);
        assert_eq!(s.font_size, Settings::default().font_size);
        assert_eq!(s.language, None);
        // T9 (0.6.0): a 0.5.0-era file has no follow_cwd -> default ON.
        assert!(s.follow_cwd);
    }

    /// T9 (0.6.0): settings gain follow_cwd (file panel follows the shell's
    /// OSC 7 cwd). An old file without the key loads as `true` (fail-safe
    /// default ON), and the bool roundtrips both ways through set_settings.
    #[test]
    fn follow_cwd_defaults_true_and_roundtrips() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"theme":"dark","color_scheme":"dark","font_size":16,"font_family":"mono","scrollback":5000,"restore_tabs":false}"#,
        )
        .unwrap();
        let store = Store::open(dir.path().to_path_buf());
        assert!(
            store.get_settings().follow_cwd,
            "old settings file (no follow_cwd key) must load as true"
        );

        // false round-trips as false …
        let mut s = store.get_settings();
        s.follow_cwd = false;
        store.set_settings(&s);
        let store2 = Store::open(dir.path().to_path_buf());
        assert!(!store2.get_settings().follow_cwd);

        // … and back to true.
        let mut s = store2.get_settings();
        s.follow_cwd = true;
        store.set_settings(&s);
        let store3 = Store::open(dir.path().to_path_buf());
        assert!(store3.get_settings().follow_cwd);
    }

    /// 0.6.2: resizable panels + panel text size. Three new Settings
    /// keys; an old settings file without them must load with the 0.6.2
    /// defaults (struct-level serde default — panel 300 px per the Claude
    /// review, name has priority), and the values round-trip through
    /// set_settings.
    #[test]
    fn panel_size_fields_default_and_roundtrip() {
        let dir = TempDir::new().unwrap();
        // A 0.6.1-era file: no panel_width / sidebar_width / panel_font_size.
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"theme":"dark","color_scheme":"dark","font_size":16,"font_family":"mono","scrollback":5000,"restore_tabs":false}"#,
        )
        .unwrap();
        let store = Store::open(dir.path().to_path_buf());
        let s = store.get_settings();
        assert_eq!(
            s.panel_width, 300,
            "old file: panel gets the 0.6.2 default (name priority)"
        );
        assert_eq!(
            s.sidebar_width, 220,
            "old file: sidebar keeps the 220 px width"
        );
        assert_eq!(
            s.panel_font_size, 14,
            "old file: panel text defaults to 14 px"
        );

        // Drag-persisted values round-trip …
        let mut s = store.get_settings();
        s.panel_width = 512;
        s.sidebar_width = 300;
        s.panel_font_size = 18;
        store.set_settings(&s);
        let store2 = Store::open(dir.path().to_path_buf());
        let s2 = store2.get_settings();
        assert_eq!(s2.panel_width, 512);
        assert_eq!(s2.sidebar_width, 300);
        assert_eq!(s2.panel_font_size, 18);

        // … and a partial file mixing old keys with the new ones keeps both.
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"theme":"light","scrollback":9000,"panel_width":400,"panel_font_size":12}"#,
        )
        .unwrap();
        let store3 = Store::open(dir.path().to_path_buf());
        let s3 = store3.get_settings();
        assert_eq!(s3.theme, "light");
        assert_eq!(s3.scrollback, 9000);
        assert_eq!(s3.panel_width, 400);
        assert_eq!(s3.panel_font_size, 12);
        assert_eq!(s3.sidebar_width, 220, "missing key still takes the default");
    }

    /// F6: replace_sessions rewrites the whole list atomically (the startup
    /// migration uses it to persist stripped specs).
    #[test]
    fn replace_sessions_rewrites_list() {
        let (dir, store) = tmp_store();
        store.upsert_session(Session::new(
            "a",
            SessionSpec::Local {
                shell: None,
                args: vec![],
            },
        ));
        store.upsert_session(Session::new(
            "b",
            SessionSpec::Local {
                shell: None,
                args: vec![],
            },
        ));
        let only_a = store
            .list_sessions()
            .into_iter()
            .filter(|s| s.name == "a")
            .collect::<Vec<_>>();
        store.replace_sessions(&only_a);
        let list = store.list_sessions();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "a");
        let raw = std::fs::read_to_string(dir.path().join("sessions.json")).unwrap();
        assert!(!raw.contains("\"b\""));
    }

    /// T3 (0.2.0): reorder_sessions rewrites sessions.json in exactly the
    /// given id order with byte-identical payloads; unknown, missing or
    /// duplicate ids are rejected so a buggy caller cannot drop data.
    #[test]
    fn reorder_sessions_preserves_payloads_and_rejects_bad_ids() {
        let (_d, store) = tmp_store();
        let mk = |name: &str| {
            store.upsert_session(Session::new(
                name,
                SessionSpec::Local {
                    shell: None,
                    args: vec![],
                },
            ))
        };
        let a = mk("alpha");
        let b = mk("beta");
        let c = mk("gamma");
        let before: std::collections::HashMap<Uuid, String> = store
            .list_sessions()
            .into_iter()
            .map(|s| (s.id, serde_json::to_string(&s).unwrap()))
            .collect();

        store.reorder_sessions(vec![c.id, a.id, b.id]).unwrap();
        let list = store.list_sessions();
        assert_eq!(
            list.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![c.id, a.id, b.id]
        );
        for s in &list {
            assert_eq!(
                serde_json::to_string(s).unwrap(),
                before[&s.id],
                "payload changed for {}",
                s.name
            );
        }

        // unknown id
        assert!(store
            .reorder_sessions(vec![Uuid::new_v4(), a.id, b.id])
            .is_err());
        // missing id
        assert!(store.reorder_sessions(vec![a.id, b.id]).is_err());
        // duplicate id
        assert!(store.reorder_sessions(vec![a.id, a.id, b.id]).is_err());
    }

    /// T3 (0.2.0): settings gain collapsed_groups; an old file without it
    /// loads as an empty map, and the map roundtrips.
    #[test]
    fn collapsed_groups_defaults_empty_and_roundtrips() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"theme":"dark","color_scheme":"dark","font_size":16,"font_family":"mono","scrollback":5000,"restore_tabs":false}"#,
        )
        .unwrap();
        let store = Store::open(dir.path().to_path_buf());
        assert!(store.get_settings().collapsed_groups.is_empty());

        let mut s = store.get_settings();
        s.collapsed_groups.insert("ssh".into(), true);
        store.set_settings(&s);
        let store2 = Store::open(dir.path().to_path_buf());
        assert_eq!(
            store2.get_settings().collapsed_groups.get("ssh"),
            Some(&true)
        );
    }

    /// T6 (0.2.0): a pre-0.2.0 ssh session (no jump/forwards/agent keys)
    /// must deserialize with the new fields defaulted.
    #[test]
    fn old_ssh_spec_deserializes_with_defaults() {
        let spec: SessionSpec = serde_json::from_str(
            r#"{"type":"ssh","host":"old.example","port":22,"user":"u","auth":"Interactive"}"#,
        )
        .unwrap();
        match spec {
            SessionSpec::Ssh {
                host,
                port,
                user,
                auth,
                jump,
                forwards,
                agent,
            } => {
                assert_eq!(host, "old.example");
                assert_eq!(port, 22);
                assert_eq!(user, "u");
                assert_eq!(auth, SshAuth::Interactive);
                assert!(jump.is_none());
                assert!(forwards.is_empty());
                assert!(!agent);
            }
            other => panic!("expected ssh spec, got {:?}", other),
        }
    }

    /// T6 (0.2.0): JumpSpec defaults — port 22, no user, no auth.
    #[test]
    fn jump_spec_defaults() {
        let j: JumpSpec = serde_json::from_str(r#"{"host":"bastion.example"}"#).unwrap();
        assert_eq!(j.host, "bastion.example");
        assert_eq!(j.port, 22);
        assert!(j.user.is_none());
        assert!(j.auth.is_none());
    }

    /// T6 (0.2.0): Forward enum serde roundtrip for all three kinds.
    #[test]
    fn forward_serde_roundtrip() {
        let cases = vec![
            Forward::Local {
                bind_port: 3021,
                dest_host: "dest.example".into(),
                dest_port: 22,
            },
            Forward::Remote {
                bind_port: 3022,
                dest_host: "dest.example".into(),
                dest_port: 80,
            },
            Forward::Dynamic { bind_port: 1080 },
        ];
        for fw in cases {
            let json = serde_json::to_string(&fw).unwrap();
            let back: Forward = serde_json::from_str(&json).unwrap();
            assert_eq!(fw, back);
        }
        // tagged form is stable: kind discriminator is lowercase.
        let json = serde_json::to_string(&Forward::Dynamic { bind_port: 1080 }).unwrap();
        assert_eq!(json, r#"{"kind":"dynamic","bind_port":1080}"#);
    }

    /// T6 (0.2.0): a full ssh spec with every extension field roundtrips
    /// through the session store unchanged.
    #[test]
    fn ssh_spec_with_extensions_roundtrips() {
        let spec = SessionSpec::Ssh {
            host: "target.example".into(),
            port: 22,
            user: "u".into(),
            auth: SshAuth::Interactive,
            jump: Some(JumpSpec {
                host: "bastion.example".into(),
                port: 2222,
                user: Some("jumpuser".into()),
                auth: Some(SshAuth::Password("pw".into())),
            }),
            forwards: vec![Forward::Local {
                bind_port: 3021,
                dest_host: "dest.example".into(),
                dest_port: 5432,
            }],
            agent: true,
        };
        let json = serde_json::to_string(&spec).unwrap();
        let back: SessionSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(spec, back);
    }
}
