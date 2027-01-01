// Config export/import (T3, 0.3.0): one JSON file carrying the full RusticTerm
// configuration (settings + sessions). Pure functions only — the Tauri
// commands in lib.rs wire these to the Store/vault. Secrets travel only on
// explicit opt-in (include_secrets): otherwise every SSH password degrades
// to Interactive and every RDP password becomes None (vault::strip_plaintext).
use serde::{Deserialize, Serialize};

use crate::sessions::{Session, SessionSpec, Settings};

/// The on-disk shape of an exported config. Version 1 forever unless a
/// breaking change forces a bump; parse_import rejects anything newer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExportDoc {
    pub version: u8,
    pub exported_at: i64,
    pub settings: Settings,
    pub sessions: Vec<Session>,
}

/// One row of the import preview: the session as it would be applied plus
/// the duplicate flag computed against the current store.
#[derive(Clone, Debug, Serialize)]
pub struct PreviewRow {
    pub session: Session,
    pub duplicate: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ImportPreview {
    pub sessions: Vec<PreviewRow>,
    pub settings: Settings,
}

/// Result of applying an import: how many sessions were added vs skipped
/// because their id already exists in the store (non-destructive upsert).
#[derive(Clone, Copy, Debug, Serialize)]
pub struct ImportSummary {
    pub added: usize,
    pub skipped: usize,
}

/// Build the export document. With include_secrets=false every secret is
/// stripped (SSH password ⇒ Interactive, RDP password ⇒ None). The keyring
/// refill happens in the command layer, keeping this function pure.
pub fn build_export(settings: &Settings, sessions: &[Session], include_secrets: bool) -> ExportDoc {
    let mut out = Vec::with_capacity(sessions.len());
    for s in sessions {
        let mut clone = s.clone();
        if !include_secrets {
            crate::vault::strip_plaintext(&mut clone.spec);
        }
        out.push(clone);
    }
    ExportDoc {
        version: 1,
        exported_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
        settings: settings.clone(),
        sessions: out,
    }
}

/// Parse and validate an imported config file. Rejects garbage and
/// version > 1; an empty sessions list is valid.
pub fn parse_import(text: &str) -> Result<ExportDoc, String> {
    let doc: ExportDoc =
        serde_json::from_str(text).map_err(|e| format!("invalid config file: {e}"))?;
    if doc.version > 1 {
        return Err(format!(
            "unsupported config version {} (expected 1)",
            doc.version
        ));
    }
    Ok(doc)
}

/// Mark every imported session as duplicate when it collides with an
/// existing one: same id, OR both SSH with same host+port+user, OR both
/// serial with same device, OR same name + same spec type otherwise.
pub fn dedupe_import(doc: ExportDoc, existing: &[Session]) -> ImportPreview {
    let sessions = doc
        .sessions
        .iter()
        .map(|s| PreviewRow {
            session: s.clone(),
            duplicate: existing.iter().any(|e| is_duplicate(s, e)),
        })
        .collect();
    ImportPreview {
        sessions,
        settings: doc.settings,
    }
}

/// Duplicate predicate for one imported session against one existing one.
pub fn is_duplicate(a: &Session, b: &Session) -> bool {
    if a.id == b.id {
        return true;
    }
    match (&a.spec, &b.spec) {
        (
            SessionSpec::Ssh {
                host, port, user, ..
            },
            SessionSpec::Ssh {
                host: h2,
                port: p2,
                user: u2,
                ..
            },
        ) => host == h2 && port == p2 && user == u2,
        (SessionSpec::Serial { device, .. }, SessionSpec::Serial { device: d2, .. }) => {
            device == d2
        }
        _ => std::mem::discriminant(&a.spec) == std::mem::discriminant(&b.spec) && a.name == b.name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::{Parity, SessionSpec, SshAuth};

    fn ssh(host: &str, port: u16, user: &str, auth: SshAuth) -> Session {
        Session::new(
            &format!("{user}@{host}"),
            SessionSpec::Ssh {
                host: host.into(),
                port,
                user: user.into(),
                auth,
                jump: None,
                forwards: vec![],
                agent: false,
            },
        )
    }

    fn rdp_with_password(host: &str) -> Session {
        Session::new(
            &format!("rdp {host}"),
            SessionSpec::Rdp {
                host: host.into(),
                port: 3389,
                user: Some("u".into()),
                password: Some("s3cret".into()),
                domain: None,
                width: 1280,
                height: 720,
            },
        )
    }

    fn local(name: &str) -> Session {
        Session::new(
            name,
            SessionSpec::Local {
                shell: None,
                args: vec![],
            },
        )
    }

    fn serial(dev: &str) -> Session {
        Session::new(
            dev,
            SessionSpec::Serial {
                device: dev.into(),
                baud: 115200,
                data_bits: 8,
                parity: Parity::None,
                stop_bits: 1,
            },
        )
    }

    /// Round trip: build ⇒ serialize ⇒ parse preserves sessions (auth kinds
    /// included) and settings.
    #[test]
    fn export_roundtrip_preserves_sessions() {
        let settings = Settings::default();
        let sessions = vec![
            ssh("box1", 22, "fork", SshAuth::Password("pw1".into())),
            ssh("box2", 2222, "root", SshAuth::Interactive),
            rdp_with_password("win1"),
            local("shell"),
            serial("/dev/ttyUSB0"),
        ];
        let doc = build_export(&settings, &sessions, true);
        assert_eq!(doc.version, 1);
        let text = serde_json::to_string(&doc).expect("serializes");
        let back = parse_import(&text).expect("parses back");
        assert_eq!(back.sessions, sessions, "sessions must survive round trip");
        assert_eq!(back.settings, settings, "settings must survive round trip");
    }

    /// Without opt-in: SSH password ⇒ Interactive, RDP password ⇒ None;
    /// everything else untouched.
    #[test]
    fn export_strips_passwords_unless_requested() {
        let settings = Settings::default();
        let ssh_s = ssh("box1", 22, "fork", SshAuth::Password("pw1".into()));
        let rdp_s = rdp_with_password("win1");
        let loc_s = local("shell");
        let doc = build_export(
            &settings,
            &[ssh_s.clone(), rdp_s.clone(), loc_s.clone()],
            false,
        );
        match &doc.sessions[0].spec {
            SessionSpec::Ssh { auth, .. } => {
                assert_eq!(*auth, SshAuth::Interactive, "ssh password stripped")
            }
            other => panic!("expected ssh, got {:?}", other),
        }
        match &doc.sessions[1].spec {
            SessionSpec::Rdp { password, .. } => {
                assert!(password.is_none(), "rdp password stripped")
            }
            other => panic!("expected rdp, got {:?}", other),
        }
        assert_eq!(doc.sessions[2], loc_s, "secret-less specs untouched");
    }

    /// Garbage and future versions are rejected; empty sessions is fine.
    #[test]
    fn parse_import_rejects_bad_version_and_garbage() {
        assert!(parse_import("not json at all").is_err());
        let settings = Settings::default();
        let mut doc = build_export(&settings, &[], true);
        doc.version = 2;
        let text = serde_json::to_string(&doc).unwrap();
        assert!(parse_import(&text).is_err(), "version 2 must be rejected");
        doc.version = 1;
        let text = serde_json::to_string(&doc).unwrap();
        let back = parse_import(&text).expect("version 1 ok");
        assert!(back.sessions.is_empty());
    }

    /// Duplicate rules: id, ssh host+port+user, serial device, name+type.
    #[test]
    fn dedupe_marks_id_hostportuser_and_serial_device() {
        let existing = vec![
            ssh("box1", 22, "fork", SshAuth::Interactive),
            serial("/dev/ttyUSB0"),
            local("shell"),
        ];
        // Same id as existing[0] (id wins even if host differs).
        let mut same_id = ssh("other", 22, "x", SshAuth::Interactive);
        same_id.id = existing[0].id;
        // Same ssh host+port+user, different id.
        let same_target = ssh("box1", 22, "fork", SshAuth::Interactive);
        // Different port on the same host is NOT a duplicate.
        let diff_port = ssh("box1", 2222, "fork", SshAuth::Interactive);
        // Same serial device.
        let same_dev = serial("/dev/ttyUSB0");
        // Same name AND type as local("shell").
        let same_name_type = local("shell");
        // Same name, different type.
        let same_name_other_type = {
            let mut s = local("shell");
            s.spec = SessionSpec::Telnet {
                host: "h".into(),
                port: 23,
            };
            s
        };
        let doc = ExportDoc {
            version: 1,
            exported_at: 0,
            settings: Settings::default(),
            sessions: vec![
                same_id,
                same_target,
                diff_port,
                same_dev,
                same_name_type,
                same_name_other_type,
                ssh("fresh", 22, "nobody", SshAuth::Interactive),
            ],
        };
        let preview = dedupe_import(doc, &existing);
        let flags: Vec<bool> = preview.sessions.iter().map(|r| r.duplicate).collect();
        assert_eq!(
            flags,
            vec![true, true, false, true, true, false, false],
            "duplicate flags wrong: {:?}",
            preview
                .sessions
                .iter()
                .map(|r| (&r.session.name, r.duplicate))
                .collect::<Vec<_>>()
        );
        assert_eq!(preview.settings, Settings::default());
    }
}
