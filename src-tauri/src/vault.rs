//! OS keyring storage for session passwords (Task 11 stretch, reworked by F6).
//!
//! `sessions.json` stays the human-readable store, but the OS credential
//! store (Windows Credential Manager / macOS Keychain / Secret Service) is
//! the preferred home for passwords:
//!
//! - `save_session` mirrors every password into the keyring and, on success,
//!   strips the plaintext copy from sessions.json.
//! - At startup, `migrate_at_startup` moves any remaining plaintext passwords
//!   into the keyring (after backing sessions.json up once). When no store is
//!   available the plaintext stays — graceful degradation, with a warning.
//! - Opening a session refills a missing password from the keyring
//!   (`fill_from_keyring`); an empty stored password counts as missing.
//! - Sessions whose password lives only in the keyring are stored as
//!   `Interactive`; if the keyring ever loses the entry, the SSH backend's
//!   keyboard-interactive challenge asks the user instead of failing silently.

use std::path::Path;

use crate::sessions::{Session, SessionSpec, SshAuth};

/// Service name shared by all RusticTerm keyring entries.
pub const SERVICE: &str = "rusticterm";

/// Service name used up to 0.5.0, when the app was called Termix.
const LEGACY_SERVICE: &str = "termix";

/// Store (or overwrite) a session password in the OS keyring.
pub fn store_password(session_id: &str, password: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(SERVICE, session_id).map_err(|e| e.to_string())?;
    entry.set_password(password).map_err(|e| e.to_string())
}

/// Load a session password from the OS keyring; None when missing or the
/// keyring is unavailable (callers fall back to the sessions.json copy).
pub fn load_password(session_id: &str) -> Option<String> {
    let read = |service| {
        keyring::Entry::new(service, session_id)
            .ok()?
            .get_password()
            .ok()
    };
    if let Some(pw) = read(SERVICE) {
        return Some(pw);
    }
    // Saved under the old app name: use it and copy it to the new one.
    let pw: String = read(LEGACY_SERVICE)?;
    let _ = store_password(session_id, &pw);
    Some(pw)
}

/// Remove a session password from the OS keyring; best effort.
pub fn forget_password(session_id: &str) {
    for service in [SERVICE, LEGACY_SERVICE] {
        if let Ok(entry) = keyring::Entry::new(service, session_id) {
            let _ = entry.delete_credential();
        }
    }
}

/// Extract a password from a session spec, if the spec type carries one
/// (SSH password auth or RDP password).
pub fn password_of(spec: &SessionSpec) -> Option<&str> {
    match spec {
        SessionSpec::Ssh {
            auth: SshAuth::Password(p),
            ..
        } => Some(p.as_str()),
        SessionSpec::Rdp { password, .. } => password.as_deref(),
        _ => None,
    }
}

/// F6: remove the plaintext password from a spec. An SSH password becomes
/// `Interactive` (the keyring copy refills it on open; without it, the
/// keyboard-interactive challenge asks the user). An RDP password becomes
/// none. Specs without a password are untouched.
pub fn strip_plaintext(spec: &mut SessionSpec) {
    match spec {
        SessionSpec::Ssh {
            auth: a @ SshAuth::Password(_),
            ..
        } => *a = SshAuth::Interactive,
        SessionSpec::Rdp { password: p, .. } => *p = None,
        _ => {}
    }
}

/// Mutate a spec so a missing password is filled from `load`. No-op when the
/// spec already carries a non-empty password, or when its auth mode is not
/// eligible (SSH key auth keeps its key file; local/telnet/serial carry no
/// password). F6: an EMPTY password counts as missing, so re-saving a session
/// with a blank password field cannot clobber the stored secret with "".
pub fn fill_from(load: &dyn Fn(&str) -> Option<String>, spec: &mut SessionSpec, session_id: &str) {
    let missing = match password_of(spec) {
        None => true,
        Some("") => true,
        Some(_) => false,
    };
    if !missing {
        return;
    }
    let Some(pw) = load(session_id) else {
        // Nothing in the store: an empty password cannot authenticate, so
        // degrade to Interactive — the keyboard-interactive challenge then
        // asks the user instead of failing silently.
        if let SessionSpec::Ssh {
            auth: a @ SshAuth::Password(_),
            ..
        } = spec
        {
            *a = SshAuth::Interactive;
        }
        return;
    };
    match spec {
        SessionSpec::Ssh {
            auth: a @ (SshAuth::Interactive | SshAuth::Password(_)),
            ..
        } => *a = SshAuth::Password(pw),
        SessionSpec::Rdp { password, .. } => *password = Some(pw),
        _ => {}
    }
}

/// Production wiring of `fill_from` against the OS keyring.
pub fn fill_from_keyring(spec: &mut SessionSpec, session_id: &str) {
    fill_from(&load_password, spec, session_id)
}

/// F6: move every plaintext password in `sessions` into the credential store.
/// `put` stores one (session id, password); tests inject a HashMap fake. On
/// the first failure (no usable OS store) migration stops and the remaining
/// plaintext stays exactly as it was. Returns how many passwords migrated.
pub fn migrate_plaintext_passwords(
    sessions: &mut [Session],
    put: &dyn Fn(&str, &str) -> Result<(), String>,
) -> usize {
    let mut migrated = 0;
    for s in sessions.iter_mut() {
        let Some(pw) = password_of(&s.spec).map(str::to_owned) else {
            continue;
        };
        match put(&s.id.to_string(), &pw) {
            Ok(()) => {
                strip_plaintext(&mut s.spec);
                migrated += 1;
            }
            Err(_) => break, // store unavailable: keep the rest plaintext
        }
    }
    migrated
}

/// F6 startup migration: back sessions.json up once (pristine pre-migration
/// copy), move plaintext passwords into the credential store, and rewrite
/// sessions.json with the stripped specs. `put` is injectable for tests;
/// production passes `store_password`. Returns the number migrated.
pub fn migrate_at_startup(
    store: &crate::sessions::Store,
    put: &dyn Fn(&str, &str) -> Result<(), String>,
) -> usize {
    let mut sessions = store.list_sessions();
    if !sessions.iter().any(|s| password_of(&s.spec).is_some()) {
        return 0;
    }
    let migrated = migrate_plaintext_passwords(&mut sessions, put);
    if migrated > 0 {
        // Backup BEFORE the rewrite: the on-disk file is still pristine.
        let _ = store.backup_sessions_once();
        store.replace_sessions(&sessions);
        tracing::info!(
            "moved {} plaintext password(s) into the OS credential store",
            migrated
        );
    } else {
        tracing::warn!("no usable OS credential store; session passwords stay in sessions.json");
    }
    migrated
}

/// Outcome of the post-migration `sessions.json.bak` cleanup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupCleanup {
    /// No `sessions.json.bak` was present — nothing to do.
    NoBackup,
    /// The backup was removed: every safety condition held.
    Removed,
    /// The backup was kept. The payload is a static, secret-free reason.
    Kept(&'static str),
}

/// Safely remove the pristine pre-migration backup `sessions.json.bak`
/// once the credential-store migration is proven complete. The backup keeps
/// plaintext passwords, so it is removed ONLY when ALL of these hold:
///
/// 1. `sessions.json` exists and parses correctly — a corrupt file is NOT
///    treated as "no sessions" (see `crate::sessions::parse_sessions_file`);
/// 2. `sessions.json` carries no plaintext password (every field the
///    migration moves — SSH password auth, RDP password — is stripped);
/// 3. `sessions.json.bak` is a REGULAR file (never a symlink) and parses;
/// 4. every backup session that has a password AND still exists in
///    `sessions.json` has an identical password in the credential store;
/// 5. no `sessions.json.corrupt-*` preservation copy sits in the directory
///    (sessions.json was damaged at some point — the backup always stays);
/// 6. not every password-carrying backup session may be absent from
///    `sessions.json` — a wholesale replacement (e.g. after corruption)
///    keeps the backup as the last plaintext copy.
///
/// A session the user deleted (absent from the correctly-parsed
/// `sessions.json`) does not block removal on its own — but if NONE of the
/// backup's password sessions exists live any more, the backup stays
/// (condition 6). Any other case — keyring
/// unavailable, read error, missing entry, different password — keeps the
/// copy. Timestamped import backups (`sessions.import-bak-*.json`) are never
/// touched. `get` is injectable for tests (production: `load_password`);
/// errors never block startup — the worst case is "keep the backup". Only
/// the fact and a static reason are logged (no session names, hosts,
/// accounts or passwords). Behaviour is identical on Linux and Windows (no
/// POSIX-only code paths).
pub fn cleanup_backup(dir: &Path, get: &dyn Fn(&str) -> Option<String>) -> BackupCleanup {
    // Log helper: every "kept" decision records only the fact + a static,
    // secret-free reason.
    let kept = |reason: &'static str| -> BackupCleanup {
        tracing::info!("sessions.json.bak kept: {}", reason);
        BackupCleanup::Kept(reason)
    };
    let bak = dir.join("sessions.json.bak");
    // Only the plain .bak is ever considered; import-bak-* files are out of
    // scope by construction (the directory is never enumerated).
    let meta = match std::fs::symlink_metadata(&bak) {
        Ok(m) => m,
        // Absent (or unstat-able): nothing to clean, and nothing removed.
        Err(_) => return BackupCleanup::NoBackup,
    };
    // The backup must be a REGULAR file — a symlink (or anything else) is
    // never followed and never removed.
    if !meta.file_type().is_file() {
        return kept("backup is not a regular file");
    }
    // 5. A preserved corrupt copy in the directory means sessions.json
    // was damaged at some point and may not have been fully recovered — the
    // backup is the last plaintext copy, so it ALWAYS stays then.
    match std::fs::read_dir(dir) {
        Ok(entries) => {
            if entries.flatten().any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(crate::fsutil::CORRUPT_BAK_PREFIX)
            }) {
                return kept("corrupt sessions.json copy present");
            }
        }
        // Cannot enumerate → cannot rule out a corrupt copy → doubt keeps it.
        Err(_) => return kept("config dir cannot be enumerated"),
    }
    // 1. sessions.json must exist and parse (corrupt ≠ empty).
    let live = match std::fs::read_to_string(dir.join("sessions.json")) {
        Ok(text) => match crate::sessions::parse_sessions_file(&text) {
            Some(v) => v,
            None => return kept("sessions.json does not parse"),
        },
        Err(_) => return kept("sessions.json is missing or unreadable"),
    };
    // 2. no plaintext password may remain in sessions.json.
    if live.iter().any(|s| password_of(&s.spec).is_some()) {
        return kept("plaintext password still in sessions.json");
    }
    // 3. the backup must parse.
    let bak_text = match std::fs::read_to_string(&bak) {
        Ok(t) => t,
        Err(_) => return kept("backup is unreadable"),
    };
    let bak_sessions = match crate::sessions::parse_sessions_file(&bak_text) {
        Some(v) => v,
        None => return kept("backup does not parse"),
    };
    // 4. every backup password that still exists live must match the store.
    let live_ids: Vec<_> = live.iter().map(|s| s.id).collect();
    // 6. When the backup carries password sessions but NONE of them
    // exists in sessions.json any more, the live file was replaced wholesale
    // (e.g. after corruption) rather than the sessions being deleted one by
    // one — the backup is then the last plaintext copy and stays.
    let pw_in_bak = bak_sessions
        .iter()
        .any(|bs| password_of(&bs.spec).is_some());
    let pw_still_live = bak_sessions
        .iter()
        .any(|bs| password_of(&bs.spec).is_some() && live_ids.contains(&bs.id));
    if pw_in_bak && !pw_still_live {
        return kept("no backup password session exists in sessions.json");
    }
    for bs in &bak_sessions {
        let Some(pw) = password_of(&bs.spec) else {
            continue; // no password in the backup → nothing to verify
        };
        if !live_ids.contains(&bs.id) {
            continue; // user deleted this session → does not block removal
        }
        match get(&bs.id.to_string()) {
            Some(kr) if kr == pw => {} // verified: store copy == backup copy
            _ => return kept("credential-store password missing or different"),
        }
    }
    // All conditions held → remove the backup.
    match std::fs::remove_file(&bak) {
        Ok(()) => {
            tracing::info!(
                "sessions.json.bak removed: every migrated password verified in the credential store"
            );
            BackupCleanup::Removed
        }
        Err(_) => {
            // Never block startup on a cleanup failure; keep the copy.
            kept("removal failed")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Touches the real OS keyring, so it only runs on request:
    /// `cargo test legacy_password -- --ignored`
    #[test]
    #[ignore]
    fn legacy_password_is_found_copied_and_forgotten() {
        let id = uuid::Uuid::new_v4().to_string();
        let raw = |service: &str| keyring::Entry::new(service, &id).unwrap();
        raw(LEGACY_SERVICE).set_password("old-secret").unwrap();

        assert_eq!(load_password(&id).as_deref(), Some("old-secret"));
        assert_eq!(raw(SERVICE).get_password().unwrap(), "old-secret");

        forget_password(&id);
        assert!(raw(SERVICE).get_password().is_err());
        assert!(raw(LEGACY_SERVICE).get_password().is_err());
    }
    use uuid::Uuid;

    fn ssh_spec(pw: Option<&str>) -> SessionSpec {
        SessionSpec::Ssh {
            host: "h".into(),
            port: 22,
            user: "u".into(),
            auth: match pw {
                Some(p) => SshAuth::Password(p.into()),
                None => SshAuth::Interactive,
            },
            jump: None,
            forwards: Vec::new(),
            agent: false,
        }
    }

    #[test]
    fn extracts_ssh_and_rdp_passwords() {
        assert_eq!(super::password_of(&ssh_spec(Some("pw"))), Some("pw"));
        assert_eq!(super::password_of(&ssh_spec(None)), None);
        let rdp = SessionSpec::Rdp {
            host: "h".into(),
            port: 3389,
            user: Some("u".into()),
            password: Some("secret".into()),
            domain: None,
            width: 1280,
            height: 720,
        };
        assert_eq!(super::password_of(&rdp), Some("secret"));
        let local = SessionSpec::Local {
            shell: None,
            args: vec![],
        };
        assert_eq!(super::password_of(&local), None);
    }

    /// Real keyring round-trip. Environments without a usable OS credential
    /// store must degrade gracefully: store reports Err and load returns None
    /// (the app then relies on the sessions.json copy).
    #[test]
    fn keyring_roundtrip_or_graceful_unavailability() {
        let id = Uuid::new_v4().to_string();
        match super::store_password(&id, "s3cret") {
            Ok(()) => {
                assert_eq!(super::load_password(&id).as_deref(), Some("s3cret"));
                super::forget_password(&id);
                assert_eq!(super::load_password(&id), None);
            }
            Err(_) => {
                // keyring unavailable here; fallback path keeps sessions.json
                assert_eq!(super::load_password(&id), None);
            }
        }
    }

    // ---- F6: secure-store-first with injectable fake stores ---------------

    fn ssh_pw(pw: &str) -> SessionSpec {
        SessionSpec::Ssh {
            host: "h".into(),
            port: 22,
            user: "u".into(),
            auth: SshAuth::Password(pw.into()),
            jump: None,
            forwards: Vec::new(),
            agent: false,
        }
    }

    fn rdp_pw(pw: &str) -> SessionSpec {
        SessionSpec::Rdp {
            host: "h".into(),
            port: 3389,
            user: Some("u".into()),
            password: Some(pw.into()),
            domain: None,
            width: 1280,
            height: 720,
        }
    }

    /// F6 regression: migrate_plaintext_passwords must move every plaintext
    /// password into the injected store and strip it from the specs
    /// (SSH password -> interactive, RDP password -> none). Password-less
    /// sessions are untouched. Pre-fix there was no migration at all: the
    /// plaintext stayed in sessions.json forever.
    #[test]
    fn migrate_moves_plaintext_to_store_and_strips() {
        use std::collections::HashMap;
        let mut sessions = vec![
            crate::sessions::Session::new("a", ssh_pw("secret-a")),
            crate::sessions::Session::new("b", ssh_pw("secret-b")),
            crate::sessions::Session::new("r", rdp_pw("secret-r")),
            crate::sessions::Session::new(
                "l",
                SessionSpec::Local {
                    shell: None,
                    args: vec![],
                },
            ),
        ];
        let fake: std::sync::Arc<std::sync::Mutex<HashMap<String, String>>> = Default::default();
        let f = std::sync::Arc::clone(&fake);
        let put = move |id: &str, pw: &str| -> Result<(), String> {
            f.lock().unwrap().insert(id.to_string(), pw.to_string());
            Ok(())
        };
        let n = super::migrate_plaintext_passwords(&mut sessions, &put);
        assert_eq!(n, 3, "two ssh + one rdp passwords must migrate");

        assert!(matches!(
            sessions[0].spec,
            SessionSpec::Ssh {
                auth: SshAuth::Interactive,
                ..
            }
        ));
        assert!(matches!(
            sessions[1].spec,
            SessionSpec::Ssh {
                auth: SshAuth::Interactive,
                ..
            }
        ));
        match &sessions[2].spec {
            SessionSpec::Rdp { password, .. } => assert!(password.is_none()),
            other => panic!("expected rdp spec, got {:?}", other),
        }
        assert!(matches!(sessions[3].spec, SessionSpec::Local { .. }));

        let map = fake.lock().unwrap();
        assert_eq!(
            map.get(&sessions[0].id.to_string()).map(String::as_str),
            Some("secret-a")
        );
        assert_eq!(
            map.get(&sessions[1].id.to_string()).map(String::as_str),
            Some("secret-b")
        );
        assert_eq!(
            map.get(&sessions[2].id.to_string()).map(String::as_str),
            Some("secret-r")
        );
        assert_eq!(map.len(), 3);
    }

    /// F6: when the credential store rejects the write (no usable OS store),
    /// migration stops and the plaintext stays exactly as it was — the app
    /// degrades gracefully instead of losing passwords.
    #[test]
    fn migrate_keeps_plaintext_when_store_unavailable() {
        let mut sessions = vec![
            crate::sessions::Session::new("a", ssh_pw("secret-a")),
            crate::sessions::Session::new("r", rdp_pw("secret-r")),
        ];
        let put = |_id: &str, _pw: &str| -> Result<(), String> { Err("no store".into()) };
        let n = super::migrate_plaintext_passwords(&mut sessions, &put);
        assert_eq!(n, 0);
        assert!(matches!(
            sessions[0].spec,
            SessionSpec::Ssh {
                auth: SshAuth::Password(_),
                ..
            }
        ));
        match &sessions[1].spec {
            SessionSpec::Rdp { password, .. } => assert_eq!(password.as_deref(), Some("secret-r")),
            other => panic!("expected rdp spec, got {:?}", other),
        }
    }

    /// F6 startup migration: back up sessions.json (pristine copy), move the
    /// plaintext passwords into the store, and rewrite sessions.json with the
    /// stripped specs. The backup keeps the original plaintext; the live file
    /// no longer does.
    #[test]
    fn startup_migration_rewrites_file_and_backs_up() {
        use std::collections::HashMap;
        let dir = tempfile::TempDir::new().unwrap();
        let store = crate::sessions::Store::open(dir.path().to_path_buf());
        let a = store.upsert_session(crate::sessions::Session::new("a", ssh_pw("secret-a")));
        let l = store.upsert_session(crate::sessions::Session::new(
            "l",
            SessionSpec::Local {
                shell: None,
                args: vec![],
            },
        ));

        let fake: std::sync::Arc<std::sync::Mutex<HashMap<String, String>>> = Default::default();
        let f = std::sync::Arc::clone(&fake);
        let put = move |id: &str, pw: &str| -> Result<(), String> {
            f.lock().unwrap().insert(id.to_string(), pw.to_string());
            Ok(())
        };
        let n = super::migrate_at_startup(&store, &put);
        assert_eq!(n, 1);
        assert_eq!(
            fake.lock()
                .unwrap()
                .get(&a.id.to_string())
                .map(String::as_str),
            Some("secret-a")
        );

        // The live file must no longer carry the plaintext.
        let cur = std::fs::read_to_string(dir.path().join("sessions.json")).unwrap();
        assert!(
            !cur.contains("secret-a"),
            "plaintext must be stripped from sessions.json"
        );
        let store2 = crate::sessions::Store::open(dir.path().to_path_buf());
        let list = store2.list_sessions();
        assert_eq!(list.len(), 2);
        let ssh = list
            .iter()
            .find(|s| s.id == a.id)
            .expect("ssh session kept");
        assert!(matches!(
            ssh.spec,
            SessionSpec::Ssh {
                auth: SshAuth::Interactive,
                ..
            }
        ));
        assert!(list.iter().any(|s| s.id == l.id));

        // The backup keeps the pristine pre-migration copy.
        let bak = std::fs::read_to_string(dir.path().join("sessions.json.bak")).unwrap();
        assert!(
            bak.contains("secret-a"),
            "backup must keep the original plaintext"
        );
    }

    /// F6: filling must treat an EMPTY stored password as missing, so a
    /// re-save that leaves the password field blank does not clobber the
    /// keyring copy with "". With nothing in the store at all, an empty
    /// password degrades to Interactive so the challenge can ask the user.
    #[test]
    fn fill_treats_empty_password_as_missing() {
        let mut spec = ssh_pw("");
        super::fill_from(&|_id: &str| Some("real".to_string()), &mut spec, "sid");
        match &spec {
            SessionSpec::Ssh {
                auth: SshAuth::Password(p),
                ..
            } => assert_eq!(p, "real"),
            other => panic!("expected password filled from store, got {:?}", other),
        }

        // A spec that already carries a password is never overwritten.
        let mut spec2 = ssh_pw("kept");
        super::fill_from(&|_id: &str| Some("other".to_string()), &mut spec2, "sid");
        match &spec2 {
            SessionSpec::Ssh {
                auth: SshAuth::Password(p),
                ..
            } => assert_eq!(p, "kept"),
            other => panic!("expected untouched spec, got {:?}", other),
        }

        // Nothing in the store: empty password becomes Interactive (ask user).
        let mut spec3 = ssh_pw("");
        super::fill_from(&|_id: &str| None, &mut spec3, "sid");
        assert!(matches!(
            spec3,
            SessionSpec::Ssh {
                auth: SshAuth::Interactive,
                ..
            }
        ));
    }

    // ---- Safe removal of sessions.json.bak after migration --------
    //
    // The pristine pre-migration backup keeps plaintext passwords, so it is
    // removed ONLY when every safety condition holds; any doubt keeps it.
    // `get` is injectable (production: `load_password`) so these tests never
    // touch the real OS credential store.

    /// Write a sessions file in the on-disk format ({"version":1,"sessions":[…]}).
    fn write_sessions_file(path: &std::path::Path, sessions: &[Session]) {
        let body = serde_json::to_value(sessions).unwrap();
        let doc = serde_json::json!({ "version": 1u32, "sessions": body });
        std::fs::write(path, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
    }

    /// Keyring fake over a fixed id→password map (never the real store).
    fn keyring_fake(
        map: std::collections::HashMap<String, String>,
    ) -> impl Fn(&str) -> Option<String> {
        move |id: &str| map.get(id).cloned()
    }

    /// Happy path: sessions.json parses and carries no plaintext, the backup
    /// parses, and every backup password that still exists live matches the
    /// keyring → the backup is removed. Covers both password-carrying types
    /// (SSH password auth and RDP password) — the only fields migration moves.
    #[test]
    fn cleanup_removes_backup_when_migration_verified() {
        let dir = tempfile::TempDir::new().unwrap();
        let bak_ssh = Session::new("srv", ssh_pw("secret-ssh"));
        let bak_rdp = Session::new("desk", rdp_pw("secret-rdp"));
        write_sessions_file(
            &dir.path().join("sessions.json.bak"),
            &[bak_ssh.clone(), bak_rdp.clone()],
        );
        // live (post-migration): plaintext stripped from both specs
        let mut live_ssh = bak_ssh.clone();
        strip_plaintext(&mut live_ssh.spec);
        let mut live_rdp = bak_rdp.clone();
        strip_plaintext(&mut live_rdp.spec);
        write_sessions_file(&dir.path().join("sessions.json"), &[live_ssh, live_rdp]);

        let mut map = std::collections::HashMap::new();
        map.insert(bak_ssh.id.to_string(), "secret-ssh".to_string());
        map.insert(bak_rdp.id.to_string(), "secret-rdp".to_string());
        let get = keyring_fake(map);
        let out = super::cleanup_backup(dir.path(), &get);
        assert_eq!(out, super::BackupCleanup::Removed);
        assert!(
            !dir.path().join("sessions.json.bak").exists(),
            "a verified backup must be removed"
        );
    }

    /// A corrupt sessions.json must NOT be treated as "no sessions" — the
    /// backup is kept (this is the read_sessions empty-list trap).
    #[test]
    fn cleanup_keeps_backup_when_sessions_json_corrupt() {
        let dir = tempfile::TempDir::new().unwrap();
        let bak_ssh = Session::new("srv", ssh_pw("secret-ssh"));
        write_sessions_file(
            &dir.path().join("sessions.json.bak"),
            std::slice::from_ref(&bak_ssh),
        );
        std::fs::write(dir.path().join("sessions.json"), "{ not valid json").unwrap();
        let mut map = std::collections::HashMap::new();
        map.insert(bak_ssh.id.to_string(), "secret-ssh".to_string());
        let get = keyring_fake(map);
        let out = super::cleanup_backup(dir.path(), &get);
        assert!(
            matches!(out, super::BackupCleanup::Kept(_)),
            "corrupt sessions.json must keep the backup: {out:?}"
        );
        assert!(dir.path().join("sessions.json.bak").exists());
    }

    /// sessions.json missing entirely → condition 1 fails → keep the backup.
    #[test]
    fn cleanup_keeps_backup_when_sessions_json_missing() {
        let dir = tempfile::TempDir::new().unwrap();
        let bak_ssh = Session::new("srv", ssh_pw("secret-ssh"));
        write_sessions_file(
            &dir.path().join("sessions.json.bak"),
            std::slice::from_ref(&bak_ssh),
        );
        // no sessions.json written
        let mut map = std::collections::HashMap::new();
        map.insert(bak_ssh.id.to_string(), "secret-ssh".to_string());
        let get = keyring_fake(map);
        let out = super::cleanup_backup(dir.path(), &get);
        assert!(
            matches!(out, super::BackupCleanup::Kept(_)),
            "missing sessions.json must keep the backup: {out:?}"
        );
        assert!(dir.path().join("sessions.json.bak").exists());
    }

    /// sessions.json still carries a plaintext password (migration did not
    /// finish) → keep the backup.
    #[test]
    fn cleanup_keeps_backup_when_plaintext_remains() {
        let dir = tempfile::TempDir::new().unwrap();
        let s = Session::new("srv", ssh_pw("secret-ssh"));
        let sid = s.id.to_string();
        write_sessions_file(
            &dir.path().join("sessions.json.bak"),
            std::slice::from_ref(&s),
        );
        // live still has the plaintext password
        write_sessions_file(&dir.path().join("sessions.json"), &[s]);
        let mut map = std::collections::HashMap::new();
        map.insert(sid, "secret-ssh".to_string());
        let get = keyring_fake(map);
        let out = super::cleanup_backup(dir.path(), &get);
        assert!(
            matches!(out, super::BackupCleanup::Kept(_)),
            "remaining plaintext must keep the backup: {out:?}"
        );
        assert!(dir.path().join("sessions.json.bak").exists());
    }

    /// The backup must be a REGULAR file — a symlink is never followed nor
    /// removed (its target stays untouched).
    #[cfg(unix)]
    #[test]
    fn cleanup_keeps_backup_when_bak_is_symlink() {
        let dir = tempfile::TempDir::new().unwrap();
        let target = dir.path().join("real-target.json");
        let bak_ssh = Session::new("srv", ssh_pw("secret-ssh"));
        write_sessions_file(&target, std::slice::from_ref(&bak_ssh));
        let mut live = bak_ssh.clone();
        strip_plaintext(&mut live.spec);
        write_sessions_file(&dir.path().join("sessions.json"), &[live]);
        std::os::unix::fs::symlink(&target, dir.path().join("sessions.json.bak")).unwrap();
        let mut map = std::collections::HashMap::new();
        map.insert(bak_ssh.id.to_string(), "secret-ssh".to_string());
        let get = keyring_fake(map);
        let out = super::cleanup_backup(dir.path(), &get);
        assert!(
            matches!(out, super::BackupCleanup::Kept(_)),
            "a symlink backup must be kept: {out:?}"
        );
        assert!(target.exists(), "the symlink target must be untouched");
        assert!(dir
            .path()
            .join("sessions.json.bak")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink());
    }

    /// A corrupt backup does not parse → keep it.
    #[test]
    fn cleanup_keeps_backup_when_bak_corrupt() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("sessions.json.bak"), "{ not valid json").unwrap();
        let s = Session::new("srv", ssh_pw("secret-ssh"));
        let mut live = s.clone();
        strip_plaintext(&mut live.spec);
        write_sessions_file(&dir.path().join("sessions.json"), &[live]);
        let get = keyring_fake(std::collections::HashMap::new());
        let out = super::cleanup_backup(dir.path(), &get);
        assert!(
            matches!(out, super::BackupCleanup::Kept(_)),
            "a corrupt backup must be kept: {out:?}"
        );
        assert!(dir.path().join("sessions.json.bak").exists());
    }

    /// Keyring unavailable (every lookup misses) → keep the backup.
    #[test]
    fn cleanup_keeps_backup_when_keyring_unavailable() {
        let dir = tempfile::TempDir::new().unwrap();
        let bak_ssh = Session::new("srv", ssh_pw("secret-ssh"));
        write_sessions_file(
            &dir.path().join("sessions.json.bak"),
            std::slice::from_ref(&bak_ssh),
        );
        let mut live = bak_ssh.clone();
        strip_plaintext(&mut live.spec);
        write_sessions_file(&dir.path().join("sessions.json"), &[live]);
        // empty map: the keyring "read" returns None for every id
        let get = keyring_fake(std::collections::HashMap::new());
        let out = super::cleanup_backup(dir.path(), &get);
        assert!(
            matches!(out, super::BackupCleanup::Kept(_)),
            "keyring unavailable must keep the backup: {out:?}"
        );
        assert!(dir.path().join("sessions.json.bak").exists());
    }

    /// The keyring holds a DIFFERENT password than the backup → keep it.
    #[test]
    fn cleanup_keeps_backup_when_keyring_password_differs() {
        let dir = tempfile::TempDir::new().unwrap();
        let bak_ssh = Session::new("srv", ssh_pw("old-secret"));
        write_sessions_file(
            &dir.path().join("sessions.json.bak"),
            std::slice::from_ref(&bak_ssh),
        );
        let mut live = bak_ssh.clone();
        strip_plaintext(&mut live.spec);
        write_sessions_file(&dir.path().join("sessions.json"), &[live]);
        let mut map = std::collections::HashMap::new();
        map.insert(bak_ssh.id.to_string(), "DIFFERENT".to_string());
        let get = keyring_fake(map);
        let out = super::cleanup_backup(dir.path(), &get);
        assert!(
            matches!(out, super::BackupCleanup::Kept(_)),
            "a mismatched password must keep the backup: {out:?}"
        );
        assert!(dir.path().join("sessions.json.bak").exists());
    }

    /// A session the user DELETED (present in the backup, absent from the
    /// correctly-parsed sessions.json) does not block removal.
    #[test]
    fn cleanup_removes_when_backup_session_deleted_by_user() {
        let dir = tempfile::TempDir::new().unwrap();
        let kept = Session::new("kept", ssh_pw("secret-kept"));
        let deleted = Session::new("gone", ssh_pw("secret-gone"));
        write_sessions_file(
            &dir.path().join("sessions.json.bak"),
            &[kept.clone(), deleted.clone()],
        );
        // live only has the kept session; "gone" was deleted by the user
        let mut live_kept = kept.clone();
        strip_plaintext(&mut live_kept.spec);
        write_sessions_file(&dir.path().join("sessions.json"), &[live_kept]);
        // NOTE: no keyring entry for the deleted session — it must not be required
        let mut map = std::collections::HashMap::new();
        map.insert(kept.id.to_string(), "secret-kept".to_string());
        let get = keyring_fake(map);
        let out = super::cleanup_backup(dir.path(), &get);
        assert_eq!(
            out,
            super::BackupCleanup::Removed,
            "a user-deleted session must not block removal"
        );
        assert!(!dir.path().join("sessions.json.bak").exists());
    }

    /// When the backup carries password sessions and NONE of them
    /// exists in sessions.json any more, the live file was replaced
    /// wholesale (e.g. after corruption) rather than the sessions being
    /// deleted one by one — the backup is the last plaintext copy and must
    /// stay, even when the keyring still holds every password.
    #[test]
    fn cleanup_keeps_backup_when_no_password_session_exists_live() {
        let dir = tempfile::TempDir::new().unwrap();
        let bak_ssh = Session::new("srv", ssh_pw("secret-ssh"));
        write_sessions_file(
            &dir.path().join("sessions.json.bak"),
            std::slice::from_ref(&bak_ssh),
        );
        // live: a different, password-less session only — the old one is gone.
        write_sessions_file(
            &dir.path().join("sessions.json"),
            &[Session::new(
                "other",
                SessionSpec::Local {
                    shell: None,
                    args: vec![],
                },
            )],
        );
        // The keyring fake holds the matching password — the rule must still
        // keep the backup (the session itself is gone from the live file).
        let mut map = std::collections::HashMap::new();
        map.insert(bak_ssh.id.to_string(), "secret-ssh".to_string());
        let get = keyring_fake(map);
        let out = super::cleanup_backup(dir.path(), &get);
        assert!(
            matches!(out, super::BackupCleanup::Kept(_)),
            "a wholesale replacement must keep the backup: {out:?}"
        );
        assert!(dir.path().join("sessions.json.bak").exists());
    }

    /// A preserved corrupt copy (`sessions.json.corrupt-*`) in the
    /// directory means sessions.json was damaged at some point — the backup
    /// is ALWAYS kept then, even when every other removal condition holds.
    #[test]
    fn cleanup_keeps_backup_when_corrupt_copy_present() {
        let dir = tempfile::TempDir::new().unwrap();
        let bak_ssh = Session::new("srv", ssh_pw("secret-ssh"));
        write_sessions_file(
            &dir.path().join("sessions.json.bak"),
            std::slice::from_ref(&bak_ssh),
        );
        // live (post-migration): plaintext stripped, session still present,
        // keyring matches — every OLD condition for removal would hold.
        let mut live = bak_ssh.clone();
        strip_plaintext(&mut live.spec);
        write_sessions_file(&dir.path().join("sessions.json"), &[live]);
        std::fs::write(
            dir.path().join("sessions.json.corrupt-131415"),
            "damaged bytes",
        )
        .unwrap();
        let mut map = std::collections::HashMap::new();
        map.insert(bak_ssh.id.to_string(), "secret-ssh".to_string());
        let get = keyring_fake(map);
        let out = super::cleanup_backup(dir.path(), &get);
        assert!(
            matches!(out, super::BackupCleanup::Kept(_)),
            "a corrupt copy must keep the backup: {out:?}"
        );
        assert!(dir.path().join("sessions.json.bak").exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("sessions.json.corrupt-131415")).unwrap(),
            "damaged bytes",
            "the corrupt copy must be untouched"
        );
    }

    /// A backup session WITHOUT a password (local shell) is skipped — it
    /// neither needs a keyring entry nor blocks removal.
    #[test]
    fn cleanup_skips_passwordless_backup_sessions() {
        let dir = tempfile::TempDir::new().unwrap();
        let local = Session::new(
            "loc",
            SessionSpec::Local {
                shell: None,
                args: vec![],
            },
        );
        let ssh = Session::new("srv", ssh_pw("secret-ssh"));
        write_sessions_file(
            &dir.path().join("sessions.json.bak"),
            &[local.clone(), ssh.clone()],
        );
        let mut live_local = local.clone();
        let _ = &mut live_local; // Local has nothing to strip
        let mut live_ssh = ssh.clone();
        strip_plaintext(&mut live_ssh.spec);
        write_sessions_file(&dir.path().join("sessions.json"), &[live_local, live_ssh]);
        let mut map = std::collections::HashMap::new();
        map.insert(ssh.id.to_string(), "secret-ssh".to_string());
        // no entry for the local session — must not be required
        let get = keyring_fake(map);
        let out = super::cleanup_backup(dir.path(), &get);
        assert_eq!(out, super::BackupCleanup::Removed);
        assert!(!dir.path().join("sessions.json.bak").exists());
    }

    /// Timestamped import backups are out of scope — cleanup never touches
    /// sessions.import-bak-*.json, whatever the outcome.
    #[test]
    fn cleanup_never_touches_import_bak_files() {
        let dir = tempfile::TempDir::new().unwrap();
        let bak_ssh = Session::new("srv", ssh_pw("secret-ssh"));
        write_sessions_file(
            &dir.path().join("sessions.json.bak"),
            std::slice::from_ref(&bak_ssh),
        );
        let mut live = bak_ssh.clone();
        strip_plaintext(&mut live.spec);
        write_sessions_file(&dir.path().join("sessions.json"), &[live]);
        let import_bak = dir.path().join("sessions.import-bak-123456.json");
        std::fs::write(&import_bak, "import snapshot").unwrap();
        let mut map = std::collections::HashMap::new();
        map.insert(bak_ssh.id.to_string(), "secret-ssh".to_string());
        let get = keyring_fake(map);
        let out = super::cleanup_backup(dir.path(), &get);
        assert_eq!(out, super::BackupCleanup::Removed);
        assert_eq!(
            std::fs::read_to_string(&import_bak).unwrap(),
            "import snapshot",
            "import backups must be untouched"
        );
    }

    /// No sessions.json.bak at all → nothing to do, no error.
    #[test]
    fn cleanup_no_backup_is_noop() {
        let dir = tempfile::TempDir::new().unwrap();
        let s = Session::new("srv", ssh_pw("secret-ssh"));
        let mut live = s.clone();
        strip_plaintext(&mut live.spec);
        write_sessions_file(&dir.path().join("sessions.json"), &[live]);
        let get = keyring_fake(std::collections::HashMap::new());
        let out = super::cleanup_backup(dir.path(), &get);
        assert_eq!(out, super::BackupCleanup::NoBackup);
    }

    /// The logged reason is a static, secret-free string: session names,
    /// hosts, users and passwords never leak into it.
    #[test]
    fn cleanup_reasons_carry_no_session_data() {
        let dir = tempfile::TempDir::new().unwrap();
        let spec = SessionSpec::Ssh {
            host: "SECRET-HOST".into(),
            port: 22,
            user: "SECRET-USER".into(),
            auth: SshAuth::Password("SECRET-PW".into()),
            jump: None,
            forwards: Vec::new(),
            agent: false,
        };
        let s = Session::new("SECRET-NAME", spec);
        write_sessions_file(
            &dir.path().join("sessions.json.bak"),
            std::slice::from_ref(&s),
        );
        // live still carries the plaintext → Kept, but the reason is static
        write_sessions_file(&dir.path().join("sessions.json"), &[s]);
        let get = keyring_fake(std::collections::HashMap::new());
        let out = super::cleanup_backup(dir.path(), &get);
        match out {
            super::BackupCleanup::Kept(reason) => {
                for secret in ["SECRET-NAME", "SECRET-HOST", "SECRET-USER", "SECRET-PW"] {
                    assert!(
                        !reason.contains(secret),
                        "reason must not leak {secret:?}: {reason:?}"
                    );
                }
            }
            other => panic!("expected Kept, got {other:?}"),
        }
    }
}
