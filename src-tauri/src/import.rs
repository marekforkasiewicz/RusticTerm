//! Import backend (Etap 2 / Task 4): parse Tabby `config.yaml` and the OpenSSH
//! client config (`~/.ssh/config`) into import candidates, deduplicated
//! against existing sessions.
//!
//! Ruling (plan Task 4): no YAML crate — Tabby profiles are flat `key: value`
//! items under a list, so a hand-rolled line parser (~60 lines) is safer than
//! pulling serde_yaml's tree. Secrets are never copied: imported ssh sessions
//! get `SshAuth::Interactive`, or `SshAuth::Key` when the source carried a key
//! path (path only, no passphrase material).
//!
//! Parser limits (documented, deliberate for 0.2.0):
//! - Tabby: inline `#` comments are stripped only from unquoted values;
//!   nested maps inside a profile are flattened (keys collide, last wins).
//! - ssh_config: only `Host`/`HostName`/`Port`/`User` are understood; unknown
//!   directives are ignored; `Include` is NOT followed; a `Match` line ends the
//!   current block so its directives do not leak into the previous host;
//!   wildcard patterns (`*`, `?`) select the identity pattern — a block whose
//!   patterns are all wildcards is skipped; `HostName` (when present) wins over
//!   the pattern as the connection host; the block name is the first
//!   non-wildcard pattern.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::sessions::{Session, SessionSpec, SshAuth};

/// One importable entry surfaced by a scan. `source` identifies the origin
/// ("tabby" or "ssh_config"); `duplicate` is set by [`dedupe`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportCandidate {
    pub source: String,
    pub name: String,
    pub spec: SessionSpec,
    pub duplicate: bool,
}

/// Locate the Tabby config file for the current OS (via `dirs`):
/// Windows `%APPDATA%\tabby\config.yaml`, Linux `~/.config/tabby/config.yaml`,
/// macOS `~/Library/Application Support/tabby/config.yaml`.
pub fn tabby_config_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("tabby").join("config.yaml"))
}

/// Parse both sources (each optional — a missing file yields nothing, never an
/// error) into one candidate list: Tabby entries first, then ssh_config ones.
pub fn parse_sources(tabby: Option<&str>, ssh: Option<&str>) -> Vec<ImportCandidate> {
    let mut out = Vec::new();
    if let Some(text) = tabby {
        out.extend(parse_tabby_text(text));
    }
    if let Some(text) = ssh {
        out.extend(parse_ssh_config_text(text));
    }
    out
}

/// Mark duplicates: a candidate whose (host, port, user) matches an existing
/// ssh session or an earlier candidate gets `duplicate = true`; order and all
/// other fields are preserved. Non-ssh specs are never flagged (the parsers
/// only emit ssh specs today).
pub fn dedupe(mut candidates: Vec<ImportCandidate>, existing: &[Session]) -> Vec<ImportCandidate> {
    let mut seen: Vec<(String, u16, String)> =
        existing.iter().filter_map(|s| ssh_key(&s.spec)).collect();
    for c in candidates.iter_mut() {
        if let Some(key) = ssh_key(&c.spec) {
            if seen.contains(&key) {
                c.duplicate = true;
            } else {
                seen.push(key);
            }
        }
    }
    candidates
}

/// Strip surrounding quotes and an unquoted trailing `# comment`.
fn clean_value(raw: &str) -> String {
    let v = raw.trim();
    if v.len() >= 2
        && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')))
    {
        return v[1..v.len() - 1].to_string();
    }
    match v.find(" #") {
        Some(i) => v[..i].trim().to_string(),
        None => v.to_string(),
    }
}

/// Split "key: value" into (key, cleaned value); None when there is no colon
/// or the key part is empty or contains whitespace.
fn split_kv(line: &str) -> Option<(String, String)> {
    let (k, v) = line.split_once(':')?;
    let k = k.trim();
    if k.is_empty() || k.contains(char::is_whitespace) {
        return None;
    }
    Some((k.to_string(), clean_value(v)))
}

fn kv_get<'a>(kv: &'a [(String, String)], key: &str) -> Option<&'a str> {
    kv.iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// Turn one flat Tabby profile kv list into a candidate (None when not ssh or
/// when the host is missing). Secrets are never copied: no `password` key is
/// read; an identity path becomes SshAuth::Key, otherwise Interactive.
fn profile_from_tabby_kv(kv: Vec<(String, String)>) -> Option<ImportCandidate> {
    let ty = kv_get(&kv, "type")?;
    if !ty.eq_ignore_ascii_case("ssh") {
        return None;
    }
    let host = kv_get(&kv, "host")?.trim();
    if host.is_empty() {
        return None;
    }
    let port = kv_get(&kv, "port")
        .and_then(|p| p.trim().parse::<u16>().ok())
        .unwrap_or(22);
    let user = kv_get(&kv, "user").unwrap_or("").trim().to_string();
    let name = kv_get(&kv, "name")
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or(host)
        .to_string();
    let key_path = kv_get(&kv, "identityFile")
        .or_else(|| kv_get(&kv, "identity"))
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string);
    let auth = match key_path {
        Some(path) => SshAuth::Key {
            path,
            passphrase: None,
        },
        None => SshAuth::Interactive,
    };
    Some(ImportCandidate {
        source: "tabby".into(),
        name,
        spec: SessionSpec::Ssh {
            host: host.to_string(),
            port,
            user,
            auth,
            jump: None,
            forwards: Vec::new(),
            agent: false,
        },
        duplicate: false,
    })
}

/// Minimal flat-YAML parse of a Tabby config: list items (`- key: value` lines
/// plus their indented continuations) become profiles; only `type: ssh`
/// profiles with a non-empty `host` produce candidates. Any other content
/// (top-level keys, comments, blank lines) is ignored.
pub fn parse_tabby_text(text: &str) -> Vec<ImportCandidate> {
    let mut out = Vec::new();
    let mut current: Option<Vec<(String, String)>> = None;
    for line in text.lines() {
        let trimmed = line.trim_end();
        let indent = trimmed.len() - trimmed.trim_start().len();
        let content = trimmed.trim_start();
        if content.is_empty() || content.starts_with('#') {
            continue;
        }
        if let Some(rest) = content.strip_prefix('-') {
            // A new list item starts here; flush the previous one.
            if let Some(prev) = current.take() {
                out.extend(profile_from_tabby_kv(prev));
            }
            let mut kv: Vec<(String, String)> = Vec::new();
            if let Some(pair) = split_kv(rest.trim_start()) {
                kv.push(pair);
            }
            current = Some(kv);
            continue;
        }
        if indent == 0 {
            // Top-level key (`configVersion:`, `profiles:` …): ends any list.
            if let Some(prev) = current.take() {
                out.extend(profile_from_tabby_kv(prev));
            }
            continue;
        }
        // Indented continuation of the current item. Duplicate keys: last wins.
        if let (Some(kv), Some(pair)) = (current.as_mut(), split_kv(content)) {
            kv.retain(|(k, _)| *k != pair.0);
            kv.push(pair);
        }
    }
    if let Some(kv) = current.take() {
        out.extend(profile_from_tabby_kv(kv));
    }
    out
}

struct SshBlock {
    patterns: Vec<String>,
    hostname: Option<String>,
    port: Option<u16>,
    user: Option<String>,
}

/// Finalise one `Host` block: the connection host is `HostName` when present,
/// otherwise the first non-wildcard pattern; the name is that pattern. Blocks
/// whose patterns are all wildcards yield nothing.
fn finish_ssh_block(b: SshBlock) -> Option<ImportCandidate> {
    let pattern = b
        .patterns
        .iter()
        .find(|p| !p.contains('*') && !p.contains('?'))?;
    let host = b.hostname.unwrap_or_else(|| pattern.clone());
    Some(ImportCandidate {
        source: "ssh_config".into(),
        name: pattern.clone(),
        spec: SessionSpec::Ssh {
            host,
            port: b.port.unwrap_or(22),
            user: b.user.unwrap_or_default(),
            auth: SshAuth::Interactive,
            jump: None,
            forwards: Vec::new(),
            agent: false,
        },
        duplicate: false,
    })
}

/// Split "Key value" into the directive keyword and its remainder.
fn split_first_word(s: &str) -> (String, String) {
    match s.split_once(char::is_whitespace) {
        Some((k, v)) => (k.to_string(), v.trim().to_string()),
        None => (s.to_string(), String::new()),
    }
}

/// Minimal OpenSSH client-config parse: `Host` blocks with `HostName`/`Port`/
/// `User`; wildcard-only blocks skipped; `Include` and every other directive
/// ignored; a `Match` line ends the current block. Keywords are matched
/// case-insensitively.
pub fn parse_ssh_config_text(text: &str) -> Vec<ImportCandidate> {
    let mut out = Vec::new();
    let mut block: Option<SshBlock> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (kw, val) = split_first_word(trimmed);
        match kw.to_ascii_lowercase().as_str() {
            "host" => {
                if let Some(b) = block.take() {
                    out.extend(finish_ssh_block(b));
                }
                block = Some(SshBlock {
                    patterns: val.split_whitespace().map(str::to_string).collect(),
                    hostname: None,
                    port: None,
                    user: None,
                });
            }
            "match" => {
                // End the current block; its directives must not leak backwards.
                if let Some(b) = block.take() {
                    out.extend(finish_ssh_block(b));
                }
            }
            _ => {
                // HostName/Port/User apply; everything else (ProxyJump,
                // IdentityFile, Include, …) is ignored.
                if let Some(b) = block.as_mut() {
                    match kw.to_ascii_lowercase().as_str() {
                        "hostname" => {
                            let h = clean_value(&val);
                            b.hostname = if h.is_empty() { None } else { Some(h) };
                        }
                        "port" => b.port = clean_value(&val).parse::<u16>().ok(),
                        "user" => b.user = Some(clean_value(&val)),
                        _ => {}
                    }
                }
            }
        }
    }
    if let Some(b) = block.take() {
        out.extend(finish_ssh_block(b));
    }
    out
}

fn ssh_key(spec: &SessionSpec) -> Option<(String, u16, String)> {
    match spec {
        SessionSpec::Ssh {
            host, port, user, ..
        } => Some((host.clone(), *port, user.clone())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ssh(host: &str, port: u16, user: &str, auth: SshAuth) -> SessionSpec {
        SessionSpec::Ssh {
            host: host.into(),
            port,
            user: user.into(),
            auth,
            jump: None,
            forwards: Vec::new(),
            agent: false,
        }
    }

    /// Tabby fixture: exactly one ssh candidate; non-ssh and host-less profiles
    /// are skipped without panic. Name quotes are stripped.
    #[test]
    fn tabby_fixture_yields_exact_candidate_list() {
        let text = include_str!("../tests/fixtures/tabby_config.yaml");
        let out = parse_tabby_text(text);
        assert_eq!(
            out,
            vec![ImportCandidate {
                source: "tabby".into(),
                name: "Prod box".into(),
                spec: ssh("prod.example.com", 2202, "deploy", SshAuth::Interactive),
                duplicate: false,
            }]
        );
    }

    /// A Tabby profile carrying an identity file becomes SshAuth::Key (path
    /// only — secrets are never copied).
    #[test]
    fn tabby_identity_file_becomes_key_auth() {
        let text = "profiles:\n  - name: keyed\n    type: ssh\n    host: keyed.example\n    user: ops\n    identityFile: /home/ops/.ssh/id_ed25519\n";
        let out = parse_tabby_text(text);
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].spec,
            ssh(
                "keyed.example",
                22,
                "ops",
                SshAuth::Key {
                    path: "/home/ops/.ssh/id_ed25519".into(),
                    passphrase: None,
                }
            )
        );
    }

    /// ssh_config fixture: exactly three candidates in file order; the
    /// wildcard-only block and the Include line are ignored.
    #[test]
    fn ssh_fixture_yields_exact_candidate_list() {
        let text = include_str!("../tests/fixtures/ssh_config");
        let out = parse_ssh_config_text(text);
        assert_eq!(
            out,
            vec![
                ImportCandidate {
                    source: "ssh_config".into(),
                    name: "web1".into(),
                    spec: ssh("web1.internal", 22, "alice", SshAuth::Interactive),
                    duplicate: false,
                },
                ImportCandidate {
                    source: "ssh_config".into(),
                    name: "bastion".into(),
                    spec: ssh("10.0.0.5", 22, "bob", SshAuth::Interactive),
                    duplicate: false,
                },
                ImportCandidate {
                    source: "ssh_config".into(),
                    name: "legacy".into(),
                    spec: ssh("legacy", 22, "carol", SshAuth::Interactive),
                    duplicate: false,
                },
            ]
        );
    }

    /// Unknown directives (IdentityFile inside ssh_config) are ignored; the
    /// auth stays Interactive. Quoted HostName values are unquoted.
    #[test]
    fn ssh_unknown_directives_ignored_and_quotes_stripped() {
        let text = "Host q\n    HostName \"quoted.example\"\n    User dana\n    IdentityFile ~/.ssh/id_rsa\n    StrictHostKeyChecking no\n";
        let out = parse_ssh_config_text(text);
        assert_eq!(
            out,
            vec![ImportCandidate {
                source: "ssh_config".into(),
                name: "q".into(),
                spec: ssh("quoted.example", 22, "dana", SshAuth::Interactive),
                duplicate: false,
            }]
        );
    }

    /// dedupe: an existing session matching a candidate's (host, port, user)
    /// marks it duplicate; repeats among candidates mark the later ones; order
    /// and payloads are untouched otherwise.
    #[test]
    fn dedupe_flags_existing_and_repeats() {
        let existing = vec![Session::new(
            "existing",
            ssh("prod.example.com", 2202, "deploy", SshAuth::Interactive),
        )];
        let mk = |name: &str, host: &str, port: u16, user: &str| ImportCandidate {
            source: "tabby".into(),
            name: name.into(),
            spec: ssh(host, port, user, SshAuth::Interactive),
            duplicate: false,
        };
        let input = vec![
            mk("a", "prod.example.com", 2202, "deploy"), // matches existing -> true
            mk("b", "fresh.example", 22, "root"),        // new -> false
            mk("c", "fresh.example", 22, "root"),        // repeats b -> true
        ];
        let out = dedupe(input.clone(), &existing);
        let flags: Vec<bool> = out.iter().map(|c| c.duplicate).collect();
        assert_eq!(flags, vec![true, false, true]);
        // order preserved, payloads untouched
        assert_eq!(
            out.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            vec!["a", "b", "c"]
        );
        for (o, i) in out.iter().zip(input.iter()) {
            assert_eq!(o.spec, i.spec);
            assert_eq!(o.source, i.source);
        }
    }
}
