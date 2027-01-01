//! Known-hosts fingerprint store (host:port -> key algorithm + fingerprint).

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostKey {
    pub algorithm: String,
    pub fingerprint: String,
}

#[derive(Serialize, Deserialize)]
struct HostsFile {
    version: u32,
    hosts: HashMap<String, HostKey>,
}

pub struct KnownHosts {
    path: PathBuf,
    map: HashMap<String, HostKey>,
}

impl KnownHosts {
    /// Load from disk; missing or corrupt file yields an empty store.
    pub fn load(path: PathBuf) -> Self {
        let map = fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<HostsFile>(&t).ok())
            .map(|f| f.hosts)
            .unwrap_or_default();
        KnownHosts { path, map }
    }

    pub fn lookup(&self, host: &str) -> Option<&HostKey> {
        self.map.get(host)
    }

    pub fn insert(&mut self, host: String, key: HostKey) {
        self.map.insert(host, key);
        self.save();
    }

    pub fn save(&self) {
        let file = HostsFile {
            version: 1,
            hosts: self.map.clone(),
        };
        if let Ok(text) = serde_json::to_string_pretty(&file) {
            let _ = crate::fsutil::atomic_write_str(&self.path, &text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_then_reload_finds_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("known_hosts.json");
        let mut kh = KnownHosts::load(path.clone());
        kh.insert(
            "example.com:22".into(),
            HostKey {
                algorithm: "ssh-ed25519".into(),
                fingerprint: "AA:BB".into(),
            },
        );
        let kh2 = KnownHosts::load(path);
        let key = kh2.lookup("example.com:22").expect("key present");
        assert_eq!(key.algorithm, "ssh-ed25519");
        assert_eq!(key.fingerprint, "AA:BB");
        assert!(kh2.lookup("other:22").is_none());
    }

    #[test]
    fn corrupt_file_yields_empty_store() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("known_hosts.json");
        fs::write(&path, b"garbage!!!").unwrap();
        let kh = KnownHosts::load(path);
        assert!(kh.lookup("any:22").is_none());
    }

    #[test]
    #[cfg(unix)]
    fn known_hosts_file_is_private() {
        // Known_hosts goes through the shared private writer.
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("known_hosts.json");
        let mut kh = KnownHosts::load(path.clone());
        kh.insert(
            "example.com:22".into(),
            HostKey {
                algorithm: "ssh-ed25519".into(),
                fingerprint: "AA:BB".into(),
            },
        );
        assert_eq!(crate::fsutil::file_mode(&path), 0o600);
    }
}
