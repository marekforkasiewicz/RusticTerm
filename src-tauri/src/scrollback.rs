// Per-session scrollback persistence (T6, 0.3.0).
//
// Sidecar file <config_dir>/scrollback.json:
//   {"version":1,"buffers":{"<session-uuid>":{"lines":[String],"saved_at":u64}}}
// RULING (deviation from the scope's "migrate sessions.json"): the sidecar
// never touches the sessions.json format — lower risk, same acceptance gates.
// Absent or corrupt file => empty buffers, never an error.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Caps per session (tested constants).
pub const MAX_LINES: usize = 5000;
pub const MAX_BYTES: usize = 1_000_000;

#[derive(Debug, Default, Serialize, Deserialize)]
struct Buffer {
    #[serde(default)]
    lines: Vec<String>,
    #[serde(default)]
    saved_at: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Doc {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    buffers: BTreeMap<String, Buffer>,
}

/// Pure: keeps the TAIL of `lines`, dropping leading lines until the total
/// byte count (sum of UTF-8 line lengths) is <= max_bytes AND len <= max_lines.
pub fn prune(lines: Vec<String>, max_lines: usize, max_bytes: usize) -> Vec<String> {
    let mut out = lines;
    while out.len() > max_lines {
        out.remove(0);
    }
    loop {
        let bytes: usize = out.iter().map(|l| l.len()).sum();
        if bytes <= max_bytes || out.is_empty() {
            break;
        }
        out.remove(0);
    }
    out
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Sidecar store: full-file rewrite under a mutex (small file — simplicity
/// over incremental writes, decision recorded in the plan). Missing/corrupt
/// file degrades to empty buffers.
pub struct ScrollbackStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl ScrollbackStore {
    pub fn open(dir: impl AsRef<Path>) -> Self {
        Self {
            path: dir.as_ref().join("scrollback.json"),
            lock: Mutex::new(()),
        }
    }

    /// Test/gate aid: the sidecar path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read_doc(&self) -> Doc {
        fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str::<Doc>(&text).ok())
            .unwrap_or_default()
    }

    fn write_doc(&self, doc: &Doc) {
        // Terminal output can contain secrets — the sidecar
        // goes through the shared private writer (0600 from creation).
        if let Ok(text) = serde_json::to_string_pretty(doc) {
            let _ = crate::fsutil::atomic_write_str(&self.path, &text);
        }
    }

    pub fn save(&self, session_id: &str, lines: Vec<String>) {
        let _guard = self.lock.lock();
        let pruned = prune(lines, MAX_LINES, MAX_BYTES);
        let mut doc = self.read_doc();
        doc.version = 1;
        doc.buffers.insert(
            session_id.to_string(),
            Buffer {
                lines: pruned,
                saved_at: now_unix(),
            },
        );
        self.write_doc(&doc);
    }

    pub fn load(&self, session_id: &str) -> Vec<String> {
        let _guard = self.lock.lock();
        self.read_doc()
            .buffers
            .get(session_id)
            .map(|b| b.lines.clone())
            .unwrap_or_default()
    }

    pub fn clear(&self, session_id: &str) {
        let _guard = self.lock.lock();
        let mut doc = self.read_doc();
        doc.buffers.remove(session_id);
        self.write_doc(&doc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(i: usize) -> String {
        // 1024-byte line with a unique, ordered prefix.
        format!("{:06}{}", i, "y".repeat(1024 - 6))
    }

    #[test]
    #[cfg(unix)]
    fn scrollback_file_is_private() {
        // Terminal output can contain secrets; the sidecar
        // must be 0600 like every other config file.
        let dir = tempfile::tempdir().unwrap();
        let store = ScrollbackStore::open(dir.path());
        store.save("s1", vec!["secret command".to_string()]);
        assert_eq!(crate::fsutil::file_mode(store.path()), 0o600);
    }

    #[test]
    fn prune_keeps_tail_within_both_caps() {
        let input: Vec<String> = (0..300).map(line).collect();
        // Both caps bite: 300 lines x 1 KiB = ~300 KiB, caps 100 lines / 200 KiB.
        let out = prune(input.clone(), 100, 200 * 1024);
        assert!(out.len() <= 100, "line cap exceeded: {}", out.len());
        let bytes: usize = out.iter().map(|l| l.len()).sum();
        assert!(bytes <= 200 * 1024, "byte cap exceeded: {}", bytes);
        // The TAIL survives, newest last.
        assert_eq!(out.last().unwrap(), input.last().unwrap());
        assert_eq!(out.first().unwrap(), input[300 - out.len()].as_str());

        // Exact byte boundary: sum == max_bytes keeps everything …
        let exact = vec![line(0), line(1), line(2)]; // 3 x 1024 = 3072
        let kept = prune(exact.clone(), 1000, 3 * 1024);
        assert_eq!(kept.len(), 3, "exact byte boundary must keep all");
        // … one byte over drops the leading line.
        let over = prune(vec![line(0), line(1), line(2), line(3)], 1000, 3 * 1024);
        assert_eq!(over.len(), 3);
        assert_eq!(over.first().unwrap(), line(1).as_str());
        assert_eq!(over.last().unwrap(), line(3).as_str());
    }

    #[test]
    fn scrollback_store_roundtrip_and_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = ScrollbackStore::open(dir.path());

        // Missing file => empty, never an error.
        assert!(store.load("s1").is_empty());

        store.save("s1", vec!["alpha".into(), "beta".into()]);
        store.save("s2", vec!["gamma".into()]);
        assert_eq!(store.load("s1"), vec!["alpha", "beta"]);
        assert_eq!(store.load("s2"), vec!["gamma"]);

        // Overwrite semantics: a second save replaces the buffer.
        store.save("s1", vec!["only".into()]);
        assert_eq!(store.load("s1"), vec!["only"]);
        assert_eq!(store.load("s2"), vec!["gamma"]);

        store.clear("s1");
        assert!(store.load("s1").is_empty());
        assert_eq!(store.load("s2"), vec!["gamma"]);

        // Corrupt file => empty buffers, no panic; saving recovers the file.
        std::fs::write(store.path(), b"not json{{").unwrap();
        assert!(store.load("s1").is_empty());
        store.save("s1", vec!["recovered".into()]);
        assert_eq!(store.load("s1"), vec!["recovered"]);
    }

    #[test]
    fn scrollback_prunes_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let store = ScrollbackStore::open(dir.path());

        // Line cap: 6000 short lines => at most MAX_LINES, tail kept.
        let many: Vec<String> = (0..6000).map(|i| format!("L{:05}", i)).collect();
        store.save("big", many.clone());
        let loaded = store.load("big");
        assert_eq!(loaded.len(), MAX_LINES);
        assert_eq!(loaded.last().unwrap(), many.last().unwrap());

        // Byte cap: 1200 x 1 KiB = ~1.2 MiB => pruned under MAX_BYTES.
        let fat: Vec<String> = (0..1200).map(line).collect();
        store.save("fat", fat);
        let loaded = store.load("fat");
        let bytes: usize = loaded.iter().map(|l| l.len()).sum();
        assert!(bytes <= MAX_BYTES, "byte cap exceeded on save: {}", bytes);
        assert!(loaded.len() <= MAX_LINES);
    }
}
