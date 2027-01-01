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
        SessionSpec::Ssh { auth, .. } => match auth {
            SshAuth::Password(p) => Some(p.as_str()),
            _ => None,
        },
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
}
