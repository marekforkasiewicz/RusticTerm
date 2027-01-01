//! SFTP panel support: per-id SSH+SFTP connections backing the file panel
//! (browse / upload / download). The SSH half reuses the shared auth path
//! from `backend::ssh` (`connect_stream`), so host-key gating and key/password
//! auth behave exactly like the terminal backend.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use russh_sftp::client::error::Error as SftpClientError;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, StatusCode};
use serde::Serialize;
use uuid::Uuid;

use crate::backend::ssh;
use crate::manager::HostKeyResolver;
use crate::sessions::SessionSpec;

/// One directory entry shown in the SFTP panel.
#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// Last-modified time in unix seconds; None when the server omits it.
    pub mtime: Option<i64>,
    /// Raw st_mode word from the server (type bits included); None when the
    /// server omits permissions. Display helpers mask with 0o7777 (T4).
    pub mode: Option<u32>,
}

/// Metadata for one remote path — the properties modal's data source
/// (T2, 0.6.0). `mode` carries the same raw st_mode contract as
/// `Entry::mode`.
#[derive(Clone, Debug, Serialize)]
pub struct RemoteStat {
    pub is_dir: bool,
    pub size: u64,
    pub mtime: Option<i64>,
    pub mode: Option<u32>,
}

/// Progress of a single transfer (T4, 0.3.0). Emitted per chunk while a
/// transfer runs; the final event carries `done`, `cancelled` or `error`.
#[derive(Clone, Debug, Serialize)]
pub struct SftpProgress {
    /// Transfer token — the id `sftp_cancel` looks the transfer up by.
    pub transfer: String,
    /// File name the transfer moves (never a full path).
    pub name: String,
    pub done: u64,
    pub total: u64,
    /// "upload" or "download".
    pub kind: String,
    /// "running", "done", "cancelled" or "error".
    pub state: String,
}

/// Transfer chunk size: 64 KiB, pinned by the 0.3.0 plan.
const CHUNK: usize = 64 * 1024;

/// Pure arithmetic: split `total` bytes into `(offset, len)` pairs of at most
/// `chunk` bytes. Pinned by `chunk_plan_pins`: total 0 => []; 100/64 =>
/// [(0,64),(64,36)].
pub(crate) fn chunk_plan(total: u64, chunk: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut off = 0u64;
    while off < total {
        let len = ((total - off) as usize).min(chunk);
        out.push((off as usize, len));
        off += len as u64;
    }
    out
}

/// Send one progress event through the optional callback.
fn emit_progress(
    prog: &mut Option<&mut (dyn Fn(SftpProgress) + Send)>,
    token: &str,
    name: &str,
    kind: &str,
    done: u64,
    total: u64,
    state: &str,
) {
    if let Some(f) = prog.as_mut() {
        (*f)(SftpProgress {
            transfer: token.to_string(),
            name: name.to_string(),
            done,
            total,
            kind: kind.to_string(),
            state: state.to_string(),
        });
    }
}

/// Pure mapping from raw SFTP facts to an `Entry` (pinned by `sftp_entry_mapping`).
pub(crate) fn entry_from(
    name: &str,
    is_dir: bool,
    size: u64,
    mtime: Option<SystemTime>,
    mode: Option<u32>,
) -> Entry {
    Entry {
        name: name.to_string(),
        is_dir,
        size,
        mtime: mtime.map(sys_secs),
        mode,
    }
}

/// SystemTime → unix seconds; pre-epoch times map to negative seconds
/// (pinned by `sftp_entry_mapping`).
fn sys_secs(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

/// Last path component of a remote (POSIX-style) path, sanitized for local use.
pub(crate) fn remote_file_name(remote: &str) -> String {
    let name = Path::new(remote)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if name.is_empty() || name == "." || name == ".." {
        "download".to_string()
    } else {
        name
    }
}

/// Join a remote directory and file name (SFTP paths are POSIX-style).
fn join_remote(dir: &str, name: &str) -> String {
    let dir = dir.trim_end_matches('/');
    if dir.is_empty() || dir == "." {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// True when a client error means "the path is already gone". Mid-walk
/// removals skip vanished entries instead of reporting them (design M4).
fn is_vanished(e: &SftpClientError) -> bool {
    matches!(
        e,
        SftpClientError::Status(s) if s.status_code == StatusCode::NoSuchFile
    )
}

struct SftpConn {
    /// Keeps the SSH session (and thus the SFTP channel) alive.
    _handle: ssh::SshHandle,
    sftp: SftpSession,
}

/// Pool of SFTP connections keyed by the id returned from `connect`.
#[derive(Default)]
pub struct SftpPool {
    conns: std::sync::Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<SftpConn>>>>,
    /// T4 (0.3.0): per-transfer cancel tokens keyed by the transfer token
    /// string, paired with the connection id they belong to. Deliberately a
    /// SEPARATE map from `conns`: cancelling a transfer must never contend
    /// with (or wait on) the connection mutex the transfer loop holds.
    cancels: std::sync::Mutex<HashMap<String, (String, Arc<AtomicBool>)>>,
}

impl SftpPool {
    /// Register a cancel token for an in-flight transfer on connection `conn`;
    /// the returned flag is checked by the transfer loop before every chunk.
    pub fn begin_cancel(&self, conn: &str, token: &str) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        self.cancels
            .lock()
            .unwrap()
            .insert(token.to_string(), (conn.to_string(), Arc::clone(&flag)));
        flag
    }

    /// Trip the cancel flag of transfer `token` on connection `conn`. False
    /// when no such transfer is registered (finished or never started).
    pub fn request_cancel(&self, conn: &str, token: &str) -> bool {
        match self.cancels.lock().unwrap().get(token) {
            Some((owner, flag)) if owner == conn => {
                flag.store(true, Ordering::Relaxed);
                true
            }
            _ => false,
        }
    }

    /// Forget a token once its transfer finished in any state.
    pub fn end_cancel(&self, token: &str) {
        self.cancels.lock().unwrap().remove(token);
    }
    /// Open a fresh SSH+SFTP connection for an ssh spec; returns the pool id.
    pub async fn connect(
        &self,
        spec: &SessionSpec,
        hostkey: HostKeyResolver,
    ) -> anyhow::Result<Uuid> {
        let (host, port, user, auth) = match spec {
            SessionSpec::Ssh {
                host,
                port,
                user,
                auth,
                ..
            } => (host.clone(), *port, user.clone(), auth.clone()),
            _ => anyhow::bail!("sftp: expected an ssh session"),
        };
        // No auth resolver here: the SFTP panel has no prompt UI of its own,
        // so a keyboard-interactive challenge falls back to empty answers and
        // fails against a checking server (documented limitation, I3 review).
        let handle = ssh::connect_stream(&host, port, &user, &auth, &hostkey, None)
            .await
            .map_err(anyhow::Error::msg)?;
        let channel = handle.channel_open_session().await?;
        channel.request_subsystem(true, "sftp").await?;
        // Pin the duplex channel stream: SftpSession requires Unpin.
        let stream = Box::pin(channel.into_stream());
        let sftp = SftpSession::new(stream).await?;
        let id = Uuid::new_v4();
        self.conns.lock().unwrap().insert(
            id,
            Arc::new(tokio::sync::Mutex::new(SftpConn {
                _handle: handle,
                sftp,
            })),
        );
        Ok(id)
    }

    /// List a directory. `path` None (or empty) lists the login directory
    /// (sshd's default is the user's home directory).
    pub async fn list(&self, id: Uuid, path: Option<&str>) -> anyhow::Result<Vec<Entry>> {
        let conn = self.get(id).await?;
        let guard = conn.lock().await;
        let dir = match path {
            Some(p) if !p.trim().is_empty() => p.to_string(),
            _ => ".".to_string(),
        };
        let mut entries: Vec<Entry> = guard
            .sftp
            .read_dir(dir.as_str())
            .await?
            .map(|e| {
                let md = e.metadata();
                entry_from(
                    &e.file_name().to_string(),
                    e.file_type().is_dir(),
                    md.len(),
                    md.modified().ok(),
                    md.permissions,
                )
            })
            .collect();
        // Directories first, then case-insensitive by name.
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(entries)
    }

    // --- T2 (0.6.0): file-panel ops (mkdir/rename/remove/stat/chmod/read) ---

    /// Create a directory. The server decides what fails (exists, missing
    /// parent, ...); the pool does not pre-stat — one round-trip less.
    pub async fn mkdir(&self, id: Uuid, path: &str) -> anyhow::Result<()> {
        let conn = self.get(id).await?;
        let guard = conn.lock().await;
        guard.sftp.create_dir(path).await?;
        Ok(())
    }

    /// Move/rename a remote path. OpenSSH refuses to rename onto an existing
    /// target, so `overwrite` (confirmed in the UI) parks the old target under
    /// a temporary name first and deletes it only after the move succeeded; a
    /// failed move puts it back. Directories are never replaced: that would
    /// mean a hidden recursive delete.
    pub async fn rename(
        &self,
        id: Uuid,
        from: &str,
        to: &str,
        overwrite: bool,
    ) -> anyhow::Result<()> {
        if from == to {
            return Ok(());
        }
        let conn = self.get(id).await?;
        let guard = conn.lock().await;
        let target = if overwrite {
            guard.sftp.symlink_metadata(to).await.ok()
        } else {
            None
        };
        let Some(md) = target else {
            guard.sftp.rename(from, to).await?;
            return Ok(());
        };
        if md.is_dir() {
            // rmdir succeeds only on an empty directory.
            if guard.sftp.remove_dir(to).await.is_err() {
                anyhow::bail!("{to}: directory is not empty, not replaced");
            }
            guard.sftp.rename(from, to).await?;
            return Ok(());
        }
        let tag = Uuid::new_v4().simple().to_string();
        let parked = format!("{to}.rusticterm-{}", &tag[..8]);
        guard.sftp.rename(to, parked.as_str()).await?;
        if let Err(e) = guard.sftp.rename(from, to).await {
            if guard.sftp.rename(parked.as_str(), to).await.is_err() {
                anyhow::bail!("{e}; the old file is kept as {parked}");
            }
            return Err(e.into());
        }
        guard.sftp.remove_file(parked.as_str()).await?;
        Ok(())
    }

    /// Delete `path`. A file (or symlink) is unlinked; a directory is emptied
    /// depth-first and then removed. Symlinks are unlinked AS LINKS — never
    /// followed and never recursed into (the server's opendir would chase
    /// them into trees outside the target). Mid-walk errors are collected so
    /// one undeletable child does not strand the rest; the aggregated error
    /// names every failure. Entries that vanished mid-walk are skipped.
    pub async fn remove(&self, id: Uuid, path: &str) -> anyhow::Result<()> {
        let conn = self.get(id).await?;
        let guard = conn.lock().await;
        // lstat, not stat: a symlink to a directory must lose only the link,
        // never the contents of its target.
        let md = guard.sftp.symlink_metadata(path).await?;
        if !md.is_dir() {
            guard.sftp.remove_file(path).await?;
            return Ok(());
        }
        let mut errors: Vec<String> = Vec::new();
        // Post-order DFS over an explicit stack: the (path, true) marker is
        // pushed BEFORE the children, so it pops after them all and a
        // directory is rmdir'd only once it is empty. Iterative on purpose —
        // async recursion would need boxed futures and an invented depth cap.
        let mut stack: Vec<(String, bool)> = vec![(path.to_string(), false)];
        while let Some((dir, expanded)) = stack.pop() {
            if expanded {
                if let Err(e) = guard.sftp.remove_dir(dir.as_str()).await {
                    if !is_vanished(&e) {
                        errors.push(format!("{dir}: {e}"));
                    }
                }
                continue;
            }
            stack.push((dir.clone(), true));
            let entries = match guard.sftp.read_dir(dir.as_str()).await {
                Ok(rd) => rd,
                Err(e) => {
                    if !is_vanished(&e) {
                        errors.push(format!("{dir}: {e}"));
                    }
                    continue;
                }
            };
            for entry in entries {
                let child = join_remote(&dir, &entry.file_name().to_string());
                if entry.file_type().is_symlink() || !entry.file_type().is_dir() {
                    // File or symlink: unlink (symlinks are never recursed
                    // into — see the method doc).
                    if let Err(e) = guard.sftp.remove_file(child.as_str()).await {
                        if !is_vanished(&e) {
                            errors.push(format!("{child}: {e}"));
                        }
                    }
                } else {
                    stack.push((child, false));
                }
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            anyhow::bail!(
                "remove failed for {} path(s): {}",
                errors.len(),
                errors.join("; ")
            )
        }
    }

    /// Metadata for one remote path (the properties modal's data source).
    pub async fn stat(&self, id: Uuid, path: &str) -> anyhow::Result<RemoteStat> {
        let conn = self.get(id).await?;
        let guard = conn.lock().await;
        let md = guard.sftp.metadata(path).await?;
        Ok(RemoteStat {
            is_dir: md.is_dir(),
            size: md.len(),
            mtime: md.modified().ok().map(sys_secs),
            mode: md.permissions,
        })
    }

    /// Set the permission bits of `path` (the properties modal's Apply).
    /// Only `mode` travels — timestamps and ownership are out of scope (no
    /// chown in this product, design constraint).
    pub async fn chmod(&self, id: Uuid, path: &str, mode: u32) -> anyhow::Result<()> {
        let conn = self.get(id).await?;
        let guard = conn.lock().await;
        let attrs = FileAttributes {
            permissions: Some(mode),
            ..Default::default()
        };
        guard.sftp.set_metadata(path, attrs).await?;
        Ok(())
    }

    /// Read a remote file fully into memory, capped: the size is stat'd
    /// FIRST and anything above `max` is rejected without reading a byte
    /// (M6 — the panel's edit buffer must not become a memory bomb).
    pub async fn read(&self, id: Uuid, path: &str, max: u64) -> anyhow::Result<Vec<u8>> {
        let conn = self.get(id).await?;
        let guard = conn.lock().await;
        let md = guard.sftp.metadata(path).await?;
        let len = md.len();
        if len > max {
            anyhow::bail!("file too large: {len} bytes (max {max})");
        }
        Ok(guard.sftp.read(path).await?)
    }

    /// Download `remote` into the local directory `local_dir`, reporting
    /// progress per 64 KiB chunk. `token` identifies the transfer for cancel;
    /// `cancel` is tripped by `sftp_cancel` and checked before every chunk;
    /// `prog` receives running/done/cancelled/error events. Returns Ok(()) even
    /// when cancelled — the final event carries the terminal state.
    pub async fn download(
        &self,
        id: Uuid,
        remote: &str,
        local_dir: &str,
        token: &str,
        cancel: Option<Arc<AtomicBool>>,
        mut prog: Option<&mut (dyn Fn(SftpProgress) + Send)>,
    ) -> anyhow::Result<()> {
        let conn = self.get(id).await?;
        let guard = conn.lock().await;
        let mut file = guard.sftp.open(remote).await?;
        // Size is best-effort: a server without usable fstat yields total 0 and
        // the UI simply shows no percentage (frontend guards total == 0).
        let total = file.metadata().await.map(|m| m.len()).unwrap_or(0);
        let name = remote_file_name(remote);
        let target = Path::new(local_dir).join(&name);
        let mut local = tokio::fs::File::create(&target).await?;
        let mut buf = vec![0u8; CHUNK];
        let mut done = 0u64;
        let cancelled = 'transfer: loop {
            if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
                break 'transfer true;
            }
            let n = match tokio::io::AsyncReadExt::read(&mut file, &mut buf).await {
                Ok(0) => break 'transfer false,
                Ok(n) => n,
                Err(e) => {
                    emit_progress(&mut prog, token, &name, "download", done, total, "error");
                    return Err(e.into());
                }
            };
            if let Err(e) = tokio::io::AsyncWriteExt::write_all(&mut local, &buf[..n]).await {
                emit_progress(&mut prog, token, &name, "download", done, total, "error");
                return Err(e.into());
            }
            done += n as u64;
            emit_progress(&mut prog, token, &name, "download", done, total, "running");
        };
        emit_progress(
            &mut prog,
            token,
            &name,
            "download",
            done,
            total,
            if cancelled { "cancelled" } else { "done" },
        );
        Ok(())
    }

    /// Upload the local file `local` to the remote path `remote`.
    pub async fn upload(&self, id: Uuid, local: &str, remote: &str) -> anyhow::Result<()> {
        let data = tokio::fs::read(local).await?;
        self.write_remote(id, remote, &data, "", None, None).await
    }

    /// Upload raw bytes as `remote_dir/name` — the webview file-picker path,
    /// where the browser gives bytes rather than a local filesystem path.
    /// Progress semantics identical to `download`.
    pub async fn upload_data(
        &self,
        id: Uuid,
        remote_dir: &str,
        name: &str,
        data: &[u8],
        token: &str,
        cancel: Option<Arc<AtomicBool>>,
        prog: Option<&mut (dyn Fn(SftpProgress) + Send)>,
    ) -> anyhow::Result<()> {
        let name = remote_file_name(name);
        let remote = join_remote(remote_dir, &name);
        self.write_remote(id, &remote, data, token, cancel, prog)
            .await
    }

    /// Close and forget the connection for `id`; unknown ids are a no-op.
    /// Dropping the connection ends the SSH session and the host-key pump
    /// wired to it.
    pub async fn close(&self, id: Uuid) {
        let arc = self.conns.lock().unwrap().remove(&id);
        if let Some(arc) = arc {
            let guard = arc.lock().await;
            let _ = guard.sftp.close().await;
        }
    }

    /// Clone the connection handle for `id` from the map (short lock, no await).
    async fn get(&self, id: Uuid) -> anyhow::Result<Arc<tokio::sync::Mutex<SftpConn>>> {
        let arc = self.conns.lock().unwrap().get(&id).cloned();
        arc.ok_or_else(|| anyhow::anyhow!("sftp: no connection for {id}"))
    }

    /// Write `data` to `remote` in 64 KiB chunks, honouring `cancel` and
    /// reporting progress exactly like `download`. `upload` calls this with an
    /// empty token and no callbacks (path-based uploads have no progress UI).
    async fn write_remote(
        &self,
        id: Uuid,
        remote: &str,
        data: &[u8],
        token: &str,
        cancel: Option<Arc<AtomicBool>>,
        mut prog: Option<&mut (dyn Fn(SftpProgress) + Send)>,
    ) -> anyhow::Result<()> {
        let conn = self.get(id).await?;
        let guard = conn.lock().await;
        let mut file = guard.sftp.create(remote).await?;
        let name = remote_file_name(remote);
        let total = data.len() as u64;
        let plan = chunk_plan(total, CHUNK);
        let mut done = 0u64;
        let mut idx = 0usize;
        let cancelled = 'transfer: loop {
            if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
                break 'transfer true;
            }
            let Some(&(off, len)) = plan.get(idx) else {
                break 'transfer false;
            };
            if let Err(e) =
                tokio::io::AsyncWriteExt::write_all(&mut file, &data[off..off + len]).await
            {
                emit_progress(&mut prog, token, &name, "upload", done, total, "error");
                return Err(e.into());
            }
            done += len as u64;
            idx += 1;
            emit_progress(&mut prog, token, &name, "upload", done, total, "running");
        };
        // A cancelled transfer leaves a partial file behind; that matches the
        // download behaviour (the local target keeps the partial bytes too).
        let _ = file.close().await;
        emit_progress(
            &mut prog,
            token,
            &name,
            "upload",
            done,
            total,
            if cancelled { "cancelled" } else { "done" },
        );
        Ok(())
    }
}

// ============================================================================
// Tests
// ============================================================================
#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::SshAuth;
    use std::time::Duration;

    #[test]
    fn sftp_entry_mapping() {
        let t = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        // T2 (0.6.0): the fifth argument is the raw st_mode word (Entry.mode);
        // None when the server omits permissions.
        let e = entry_from("notes.txt", false, 4096, Some(t), Some(0o644));
        assert_eq!(e.name, "notes.txt");
        assert!(!e.is_dir);
        assert_eq!(e.size, 4096);
        assert_eq!(e.mtime, Some(1_700_000_000));
        assert_eq!(e.mode, Some(0o644));

        let d = entry_from("projects", true, 0, None, None);
        assert_eq!(d.name, "projects");
        assert!(d.is_dir);
        assert_eq!(d.size, 0);
        assert_eq!(d.mtime, None);
        assert_eq!(d.mode, None);

        // Pre-epoch timestamps map to negative seconds.
        let neg = entry_from(
            "old",
            false,
            1,
            Some(UNIX_EPOCH - Duration::from_secs(5)),
            None,
        );
        assert_eq!(neg.mtime, Some(-5));
    }

    #[test]
    fn remote_file_name_sanitize() {
        assert_eq!(remote_file_name("/home/u/notes.txt"), "notes.txt");
        assert_eq!(remote_file_name("/home/u/dir/"), "dir");
        assert_eq!(remote_file_name("relative.txt"), "relative.txt");
        assert_eq!(remote_file_name("/home/u/"), "u");
        // Odd components fall back to a safe default.
        assert_eq!(remote_file_name("/home/u/.."), "download");
        assert_eq!(remote_file_name(""), "download");
    }

    #[tokio::test]
    async fn sftp_pool_api() {
        let pool = SftpPool::default();
        // Unknown id: list errors, close is a no-op.
        assert!(pool.list(Uuid::new_v4(), None).await.is_err());
        pool.close(Uuid::new_v4()).await;
        // Non-ssh spec is rejected before any network I/O.
        let resolver = HostKeyResolver::channel().0;
        let spec = SessionSpec::Local {
            shell: None,
            args: vec![],
        };
        assert!(pool.connect(&spec, resolver).await.is_err());
    }

    // =========================================================================
    // T4 (0.3.0): chunk arithmetic + transfer progress + cancel.
    // =========================================================================
    use russh::keys::decode_secret_key;
    use russh::server::{Auth, ChannelOpenHandle, Msg, Server as _, Session};
    use russh::{Channel, ChannelId};
    use russh_sftp::protocol::{
        Attrs, Data, File, FileAttributes, FileMode, Handle as SftpFileHandle, Name, OpenFlags,
        SftpHandle, SftpString, Status, StatusCode,
    };
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Fixed ed25519 key for the test server's host identity — the same key
    /// the backend::ssh tests use; duplicated here to keep test modules
    /// decoupled (a shared pub(crate) const would couple them).
    const TEST_KEY_PEM: &str = concat!(
        "-----BEGIN OPENSSH PRIVATE KEY-----\n",
        "b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW\n",
        "QyNTUxOQAAACDdsNpsTljcZJZbivzrgkZF2ECSZGcKXurM9URcpQv+bAAAAJBr1qo3a9aq\n",
        "NwAAAAtzc2gtZWQyNTUxOQAAACDdsNpsTljcZJZbivzrgkZF2ECSZGcKXurM9URcpQv+bA\n",
        "AAAEATKLUTs53Z/YTrLP5iW8CA/b5klk/ntleafr4SoDDzzN2w2mxOWNxklluK/OuCRkXY\n",
        "QJJkZwpe6sz1RFylC/5sAAAAC3Rlcm1peC10ZXN0AQI=\n",
        "-----END OPENSSH PRIVATE KEY-----\n"
    );

    #[test]
    fn chunk_plan_pins() {
        // Pinned by the plan: total 0 => empty; 100/64 => [(0,64),(64,36)].
        assert!(super::chunk_plan(0, 64).is_empty());
        assert_eq!(super::chunk_plan(100, 64), vec![(0, 64), (64, 36)]);
        assert_eq!(super::chunk_plan(64, 64), vec![(0, 64)]);
        assert_eq!(super::chunk_plan(65, 64), vec![(0, 64), (64, 1)]);
        assert_eq!(super::chunk_plan(128, 64), vec![(0, 64), (64, 64)]);
    }

    /// In-memory SSH+SFTP test server: password auth for anything, one shared
    /// TNode tree standing in for the remote filesystem.
    #[derive(Clone)]
    struct TestSftpServer {
        fs: Arc<std::sync::Mutex<TNode>>,
    }

    impl russh::server::Server for TestSftpServer {
        type Handler = TestSftpConn;
        fn new_client(&mut self, _peer: Option<std::net::SocketAddr>) -> Self::Handler {
            TestSftpConn {
                fs: Arc::clone(&self.fs),
                chans: Arc::new(std::sync::Mutex::new(HashMap::new())),
            }
        }
    }

    struct TestSftpConn {
        fs: Arc<std::sync::Mutex<TNode>>,
        /// Session channels parked until a subsystem request claims one.
        chans: Arc<std::sync::Mutex<HashMap<ChannelId, Channel<Msg>>>>,
    }

    impl russh::server::Handler for TestSftpConn {
        type Error = russh::Error;

        async fn auth_password(
            &mut self,
            _user: &str,
            _password: &str,
        ) -> Result<Auth, Self::Error> {
            Ok(Auth::Accept)
        }

        async fn channel_open_session(
            &mut self,
            channel: Channel<Msg>,
            reply: ChannelOpenHandle,
            _session: &mut Session,
        ) -> Result<(), Self::Error> {
            self.chans.lock().unwrap().insert(channel.id(), channel);
            reply.accept().await;
            Ok(())
        }

        async fn subsystem_request(
            &mut self,
            channel_id: ChannelId,
            name: &str,
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            if name != "sftp" {
                session.channel_failure(channel_id)?;
                return Ok(());
            }
            let channel = self
                .chans
                .lock()
                .unwrap()
                .remove(&channel_id)
                .expect("session channel present");
            session.channel_success(channel_id)?;
            let fs_handler = TestSftpFs {
                fs: Arc::clone(&self.fs),
                listed: Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            };
            russh_sftp::server::run(channel.into_stream(), fs_handler).await;
            Ok(())
        }
    }

    struct TestSftpFs {
        fs: Arc<std::sync::Mutex<TNode>>,
        /// opendir handles whose listing has already been delivered once.
        listed: Arc<std::sync::Mutex<std::collections::HashSet<Vec<u8>>>>,
    }

    /// Test handles encode "<name>\u{1}" so the mode byte is never confused
    /// with the file name.
    fn decode_test_handle(handle: &SftpHandle) -> String {
        let bytes = handle.as_bytes();
        let cut = bytes.iter().position(|b| *b == 1).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..cut]).into_owned()
    }

    fn test_status(id: u32) -> Status {
        Status {
            id,
            status_code: StatusCode::Ok,
            error_message: String::new(),
            language_tag: "en".into(),
        }
    }

    impl russh_sftp::server::Handler for TestSftpFs {
        type Error = StatusCode;

        fn unimplemented(&self) -> Self::Error {
            StatusCode::OpUnsupported
        }

        async fn open(
            &mut self,
            id: u32,
            filename: SftpString,
            pflags: OpenFlags,
            _attrs: FileAttributes,
        ) -> Result<SftpFileHandle, Self::Error> {
            let name = filename;
            let writing = pflags.contains(OpenFlags::WRITE)
                || pflags.contains(OpenFlags::APPEND)
                || pflags.contains(OpenFlags::CREATE);
            let mut fs = self.fs.lock().unwrap();
            if writing {
                // The leaf is created or reused; the parent chain must exist.
                let (_, leaf) = split_path(&name);
                if leaf.is_empty() || leaf == "." || leaf == ".." {
                    return Err(StatusCode::Failure);
                }
                let node = parent_mut(&mut fs, &name).ok_or(StatusCode::NoSuchFile)?;
                let entry = node
                    .children
                    .entry(leaf.to_string())
                    .or_insert_with(|| TNode::new_file(Vec::new()));
                if entry.is_dir || entry.symlink.is_some() {
                    return Err(StatusCode::Failure); // not a plain file
                }
                // TRUNCATE (what the client's create() sends) empties the file.
                if pflags.contains(OpenFlags::TRUNCATE) {
                    entry.data.clear();
                }
            } else if resolve(&fs, &name).is_none() {
                return Err(StatusCode::NoSuchFile);
            }
            drop(fs);
            Ok(SftpFileHandle {
                id,
                handle: SftpHandle::from(format!("{name}\u{1}")),
            })
        }

        async fn close(&mut self, id: u32, _handle: SftpHandle) -> Result<Status, Self::Error> {
            Ok(test_status(id))
        }

        async fn read(
            &mut self,
            id: u32,
            handle: SftpHandle,
            offset: u64,
            len: u32,
        ) -> Result<Data, Self::Error> {
            let name = decode_test_handle(&handle);
            let fs = self.fs.lock().unwrap();
            let data = resolve(&fs, &name)
                .map(|n| n.data.clone())
                .unwrap_or_default();
            let start = offset as usize;
            let out = if start >= data.len() {
                Vec::new()
            } else {
                let end = (start + len as usize).min(data.len());
                data[start..end].to_vec()
            };
            Ok(Data { id, data: out })
        }

        async fn write(
            &mut self,
            id: u32,
            handle: SftpHandle,
            offset: u64,
            data: Vec<u8>,
        ) -> Result<Status, Self::Error> {
            let name = decode_test_handle(&handle);
            let mut fs = self.fs.lock().unwrap();
            // open() validated (and created) the leaf; re-resolve mutably.
            let node = resolve_mut(&mut fs, &name).ok_or(StatusCode::NoSuchFile)?;
            let buf = &mut node.data;
            let start = offset as usize;
            let need = start + data.len();
            if buf.len() < need {
                buf.resize(need, 0);
            }
            buf[start..need].copy_from_slice(&data);
            Ok(test_status(id))
        }

        async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Result<Attrs, Self::Error> {
            let name = decode_test_handle(&handle);
            let fs = self.fs.lock().unwrap();
            let node = resolve(&fs, &name).ok_or(StatusCode::NoSuchFile)?;
            Ok(Attrs {
                id,
                attrs: wire_attrs(node),
            })
        }

        async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
            let fs = self.fs.lock().unwrap();
            // STAT follows symlinks (OpenSSH semantics): a dangling link is
            // NoSuchFile, exactly like a missing path.
            let node = resolve_following(&fs, &path).ok_or(StatusCode::NoSuchFile)?;
            Ok(Attrs {
                id,
                attrs: wire_attrs(node),
            })
        }

        /// LSTAT reports the link itself.
        async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
            let fs = self.fs.lock().unwrap();
            let node = resolve(&fs, &path).ok_or(StatusCode::NoSuchFile)?;
            Ok(Attrs {
                id,
                attrs: wire_attrs(node),
            })
        }

        async fn opendir(
            &mut self,
            id: u32,
            path: SftpString,
        ) -> Result<SftpFileHandle, Self::Error> {
            let fs = self.fs.lock().unwrap();
            // OPENDIR follows symlinks, like the real servers do.
            let node = resolve_following(&fs, &path).ok_or(StatusCode::NoSuchFile)?;
            if !node.is_dir {
                return Err(StatusCode::Failure); // ENOTDIR
            }
            drop(fs);
            Ok(SftpFileHandle {
                id,
                handle: SftpHandle::from(path.into_bytes()),
            })
        }

        async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, Self::Error> {
            let key = handle.as_bytes().to_vec();
            let mut listed = self.listed.lock().unwrap();
            if listed.contains(&key) {
                return Err(StatusCode::Eof);
            }
            listed.insert(key.clone());
            drop(listed);
            let path = String::from_utf8_lossy(&key).into_owned();
            let fs = self.fs.lock().unwrap();
            let dir = resolve_following(&fs, &path)
                .filter(|n| n.is_dir)
                .ok_or(StatusCode::NoSuchFile)?;
            // BTreeMap iteration is sorted; the client hides "." / ".." itself.
            let files = dir
                .children
                .iter()
                .map(|(name, node)| File::new(name.as_str(), wire_attrs(node)))
                .collect();
            Ok(Name { id, files })
        }

        // --- T1 (0.6.0): the ops handlers the SFTP file panel builds on ----

        async fn mkdir(
            &mut self,
            id: u32,
            path: SftpString,
            attrs: FileAttributes,
        ) -> Result<Status, Self::Error> {
            let mut fs = self.fs.lock().unwrap();
            let (parent_path, leaf) = split_path(&path);
            if leaf.is_empty() || leaf == "." || leaf == ".." {
                return Err(StatusCode::Failure);
            }
            let mode = attrs.permissions.map(|p| p & 0o7777).unwrap_or(0o755);
            let parent = resolve_mut(&mut fs, parent_path).ok_or(StatusCode::NoSuchFile)?;
            if parent.children.contains_key(leaf) {
                return Err(StatusCode::Failure);
            }
            parent.children.insert(
                leaf.to_string(),
                TNode {
                    is_dir: true,
                    mode,
                    ..Default::default()
                },
            );
            Ok(test_status(id))
        }

        async fn rmdir(&mut self, id: u32, path: SftpString) -> Result<Status, Self::Error> {
            let mut fs = self.fs.lock().unwrap();
            let node = resolve(&fs, &path).ok_or(StatusCode::NoSuchFile)?;
            if node.symlink.is_some() || !node.is_dir {
                return Err(StatusCode::Failure); // rmdir never follows links
            }
            if !node.children.is_empty() {
                // russh-sftp 4.0.0 has no DirectoryNotEmpty variant — Failure
                // is the catch-all OpenSSH itself uses for this case.
                return Err(StatusCode::Failure);
            }
            let (parent_path, leaf) = split_path(&path);
            let parent = resolve_mut(&mut fs, parent_path).ok_or(StatusCode::NoSuchFile)?;
            parent.children.remove(leaf);
            Ok(test_status(id))
        }

        async fn remove(&mut self, id: u32, filename: SftpString) -> Result<Status, Self::Error> {
            let mut fs = self.fs.lock().unwrap();
            let node = resolve(&fs, &filename).ok_or(StatusCode::NoSuchFile)?;
            if node.is_dir {
                return Err(StatusCode::Failure); // REMOVE never removes directories
            }
            if node.locked {
                return Err(StatusCode::Failure); // EACCES/EPERM simulation (T2)
            }
            // Symlinks are unlinked AS LINKS — the target survives.
            let (parent_path, leaf) = split_path(&filename);
            let parent = resolve_mut(&mut fs, parent_path).ok_or(StatusCode::NoSuchFile)?;
            parent.children.remove(leaf);
            Ok(test_status(id))
        }

        async fn rename(
            &mut self,
            id: u32,
            oldpath: SftpString,
            newpath: SftpString,
        ) -> Result<Status, Self::Error> {
            let mut fs = self.fs.lock().unwrap();
            // Cycle guard: a directory may not move into its own subtree.
            if newpath.starts_with(&format!("{oldpath}/")) {
                return Err(StatusCode::Failure);
            }
            let (old_parent_path, old_leaf) = split_path(&oldpath);
            let (new_parent_path, new_leaf) = split_path(&newpath);

            // Take the source out first; every failure path below puts it back.
            let node = resolve_mut(&mut fs, old_parent_path)
                .and_then(|p| p.children.remove(old_leaf))
                .ok_or(StatusCode::NoSuchFile)?;

            // Validate the destination before committing the move.
            let dest_bad = if new_leaf.is_empty() || new_leaf == "." || new_leaf == ".." {
                Some(StatusCode::Failure)
            } else if let Some(parent) = resolve(&fs, new_parent_path) {
                // Like OpenSSH: an existing target is refused.
                parent.children.get(new_leaf).map(|_| StatusCode::Failure)
            } else {
                None // parent missing: the commit below reports NoSuchFile
            };
            if let Some(code) = dest_bad {
                resolve_mut(&mut fs, old_parent_path)
                    .expect("source parent existed moments ago")
                    .children
                    .insert(old_leaf.to_string(), node);
                return Err(code);
            }

            match resolve_mut(&mut fs, new_parent_path) {
                Some(parent) => {
                    parent.children.insert(new_leaf.to_string(), node);
                    Ok(test_status(id))
                }
                None => {
                    resolve_mut(&mut fs, old_parent_path)
                        .expect("source parent existed moments ago")
                        .children
                        .insert(old_leaf.to_string(), node);
                    Err(StatusCode::NoSuchFile)
                }
            }
        }

        async fn setstat(
            &mut self,
            id: u32,
            path: SftpString,
            attrs: FileAttributes,
        ) -> Result<Status, Self::Error> {
            let mut fs = self.fs.lock().unwrap();
            // SETSTAT follows symlinks (OpenSSH semantics): mutate the link's
            // target (root-relative for this test server's simplicity). Only
            // permissions are in scope — the ops surface chmod's; resizing the
            // in-memory buffer or faking atime/mtime would add noise.
            let effective = match resolve(&fs, &path) {
                Some(n) => n.symlink.clone().unwrap_or_else(|| path.clone()),
                None => path.clone(),
            };
            let node = resolve_mut(&mut fs, &effective).ok_or(StatusCode::NoSuchFile)?;
            if let Some(p) = attrs.permissions {
                node.mode = p & 0o7777;
            }
            Ok(test_status(id))
        }
    }

    /// Start the in-memory SSH+SFTP server on an ephemeral port.
    async fn start_sftp_test_server(fs: Arc<std::sync::Mutex<TNode>>) -> u16 {
        let mut config = russh::server::Config::default();
        config.keys = vec![decode_secret_key(TEST_KEY_PEM, None).unwrap()];
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut srv = TestSftpServer { fs };
        tokio::spawn(async move {
            let running = srv.run_on_socket(Arc::new(config), &listener);
            let _ = running.await;
        });
        port
    }

    /// A host-key resolver that answers every prompt with "yes".
    fn auto_accept_hostkeys() -> HostKeyResolver {
        let (resolver, mut rx) = HostKeyResolver::channel();
        tokio::spawn(async move {
            while let Some(ask) = rx.recv().await {
                let _ = ask.reply.send(true);
            }
        });
        resolver
    }

    fn sftp_test_spec(port: u16) -> SessionSpec {
        SessionSpec::Ssh {
            host: "127.0.0.1".into(),
            port,
            user: "u".into(),
            auth: SshAuth::Password("pw".into()),
            jump: None,
            forwards: Vec::new(),
            agent: false,
        }
    }

    #[tokio::test]
    async fn sftp_download_progress_totals() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        {
            let content: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
            seed_file(&fs, "big.bin", &content);
        }
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let pool = SftpPool::default();
        let id = pool
            .connect(&sftp_test_spec(port), auto_accept_hostkeys())
            .await
            .unwrap();

        let dir = tempfile::TempDir::new().unwrap();
        let events: Arc<std::sync::Mutex<Vec<SftpProgress>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let ev = Arc::clone(&events);
        let mut cb = move |p: SftpProgress| ev.lock().unwrap().push(p);

        pool.download(
            id,
            "big.bin",
            dir.path().to_str().unwrap(),
            "tok-dl",
            None,
            Some(&mut cb),
        )
        .await
        .unwrap();
        pool.close(id).await;

        let evs = events.lock().unwrap().clone();
        assert!(!evs.is_empty(), "expected at least one progress event");
        let last = evs.last().unwrap();
        assert_eq!(last.state, "done");
        assert_eq!(last.total, 300_000);
        assert_eq!(last.done, 300_000);
        assert_eq!(last.kind, "download");
        assert_eq!(last.transfer, "tok-dl");
        // Running events: monotone `done`, all <= total.
        let running: Vec<u64> = evs
            .iter()
            .filter(|e| e.state == "running")
            .map(|e| e.done)
            .collect();
        assert!(!running.is_empty(), "expected running progress events");
        for w in running.windows(2) {
            assert!(w[1] >= w[0], "done went backwards: {w:?}");
        }
        assert!(running.iter().all(|d| *d <= 300_000));
        // The local file matches byte for byte.
        let local = std::fs::read(dir.path().join("big.bin")).unwrap();
        assert_eq!(local.len(), 300_000);
        let expected: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        assert_eq!(local, expected);
    }

    #[tokio::test]
    async fn sftp_download_cancel_midway() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        seed_file(&fs, "huge.bin", &vec![7u8; 4 * 1024 * 1024]); // 4 MiB — plenty of chunks
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let pool = SftpPool::default();
        let id = pool
            .connect(&sftp_test_spec(port), auto_accept_hostkeys())
            .await
            .unwrap();

        let dir = tempfile::TempDir::new().unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel2 = Arc::clone(&cancel);
        let events: Arc<std::sync::Mutex<Vec<SftpProgress>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let ev = Arc::clone(&events);
        // Trip the cancel flag once two progress events have landed.
        let mut cb = move |p: SftpProgress| {
            ev.lock().unwrap().push(p);
            if ev.lock().unwrap().len() >= 2 {
                cancel2.store(true, Ordering::Relaxed);
            }
        };

        pool.download(
            id,
            "huge.bin",
            dir.path().to_str().unwrap(),
            "tok-c",
            Some(Arc::clone(&cancel)),
            Some(&mut cb),
        )
        .await
        .unwrap();
        pool.close(id).await;

        let evs = events.lock().unwrap();
        assert!(evs.iter().any(|e| e.state == "running"));
        let last = evs.last().unwrap();
        assert_eq!(last.state, "cancelled");
        assert!(last.done < last.total, "cancelled early: {}", last.done);
    }

    #[tokio::test]
    async fn sftp_upload_data_progress_and_cancel() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let pool = SftpPool::default();
        let id = pool
            .connect(&sftp_test_spec(port), auto_accept_hostkeys())
            .await
            .unwrap();
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 253) as u8).collect();

        // Happy path: progress totals + bytes actually land on the "server".
        let events: Arc<std::sync::Mutex<Vec<SftpProgress>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let ev = Arc::clone(&events);
        let mut cb = move |p: SftpProgress| ev.lock().unwrap().push(p);
        pool.upload_data(id, ".", "up.bin", &data, "tok-up", None, Some(&mut cb))
            .await
            .unwrap();
        pool.close(id).await;

        let evs = events.lock().unwrap().clone();
        let last = evs.last().unwrap();
        assert_eq!(last.state, "done");
        assert_eq!(last.done, 200_000);
        assert_eq!(last.total, 200_000);
        assert_eq!(last.kind, "upload");
        assert_eq!(last.transfer, "tok-up");
        drop(evs);
        let landed = find_file(&fs, "up.bin").expect("upload must land on the tree");
        assert_eq!(landed, data);

        // Cancel path: fresh connection, cancel after the first event.
        let id2 = pool
            .connect(&sftp_test_spec(port), auto_accept_hostkeys())
            .await
            .unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel2 = Arc::clone(&cancel);
        let events2: Arc<std::sync::Mutex<Vec<SftpProgress>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let ev2 = Arc::clone(&events2);
        let mut cb2 = move |p: SftpProgress| {
            ev2.lock().unwrap().push(p);
            if !ev2.lock().unwrap().is_empty() {
                cancel2.store(true, Ordering::Relaxed);
            }
        };
        pool.upload_data(
            id2,
            ".",
            "up2.bin",
            &data,
            "tok-up2",
            Some(Arc::clone(&cancel)),
            Some(&mut cb2),
        )
        .await
        .unwrap();
        pool.close(id2).await;

        let evs2 = events2.lock().unwrap();
        assert_eq!(evs2.last().unwrap().state, "cancelled");
        assert!(evs2.last().unwrap().done < 200_000);
    }

    // =========================================================================
    // T1 (0.6.0): path-aware test filesystem — tree semantics + the five
    // ops handlers (mkdir / rmdir / remove / rename / setstat). Everything
    // drives the in-process server through the real russh-sftp client, so
    // the full protocol path (packet encode -> handler -> packet) is what
    // gets tested; hermetic, no :2222.
    // =========================================================================
    use russh_sftp::client::error::Error as SftpClientError;
    use std::collections::BTreeMap;

    /// Fixed mtime stamped into every FileAttributes the test server sends —
    /// deterministic listings without reading a clock.
    const TEST_MTIME: u32 = 1_700_000_000;

    /// One node of the test tree. `mode` holds pure permission bits
    /// (0o644 file / 0o755 dir); the type bits (DIR/LNK/REG) are OR-ed in
    /// only when attrs go on the wire, mirroring how OpenSSH reports st_mode.
    #[derive(Default, Clone)]
    struct TNode {
        data: Vec<u8>,
        is_dir: bool,
        mode: u32,
        symlink: Option<String>,
        /// Test-only EACCES/EPERM simulation: the remove handler refuses
        /// locked nodes (T2's aggregation test needs a mid-walk failure).
        locked: bool,
        children: BTreeMap<String, TNode>,
    }

    impl TNode {
        fn new_file(data: Vec<u8>) -> Self {
            Self {
                data,
                mode: 0o644,
                ..Default::default()
            }
        }
        fn new_dir() -> Self {
            Self {
                is_dir: true,
                mode: 0o755,
                ..Default::default()
            }
        }
        fn new_symlink(target: &str) -> Self {
            Self {
                symlink: Some(target.to_string()),
                mode: 0o777,
                ..Default::default()
            }
        }
    }

    /// Split a path into (parent, leaf); an empty parent means the start node.
    fn split_path(path: &str) -> (&str, &str) {
        match path.rsplit_once('/') {
            Some((p, l)) => (p, l),
            None => ("", path),
        }
    }

    /// Resolve `path` from `node`: skip ""/"." components, pop on ".."
    /// (clamped at the start node), walk children. None when a component is
    /// missing or an intermediate node is not a directory.
    fn resolve<'a>(node: &'a TNode, path: &str) -> Option<&'a TNode> {
        let mut stack: Vec<&'a TNode> = vec![node];
        for part in path.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    if stack.len() > 1 {
                        stack.pop();
                    }
                }
                name => {
                    let cur = *stack.last()?;
                    stack.push(cur.children.get(name)?);
                }
            }
        }
        stack.last().copied()
    }

    /// Mutable twin of [`resolve`]. Documented divergence: ".." clamps at the
    /// start node and never pops mid-walk — every mutating call the client
    /// makes (SftpPool ops, create/open/write) carries clean paths, and a
    /// mutable parent stack is not borrow-safe without parent pointers.
    fn resolve_mut<'a>(node: &'a mut TNode, path: &str) -> Option<&'a mut TNode> {
        let mut cur = node;
        for part in path.split('/') {
            match part {
                "" | "." | ".." => {}
                name => {
                    cur = cur.children.get_mut(name)?;
                }
            }
        }
        Some(cur)
    }

    /// Mutable parent of `path` — the node a create/remove/rename acts in.
    fn parent_mut<'a>(node: &'a mut TNode, path: &str) -> Option<&'a mut TNode> {
        let (parent, _) = split_path(path);
        resolve_mut(node, parent)
    }

    // --- seeding / inspection helpers ---------------------------------------

    fn seed_file(fs: &Arc<std::sync::Mutex<TNode>>, path: &str, data: &[u8]) {
        let mut root = fs.lock().unwrap();
        let (parent, leaf) = split_path(path);
        let node = resolve_mut(&mut root, parent).expect("seed: parent must exist");
        node.children
            .insert(leaf.to_string(), TNode::new_file(data.to_vec()));
    }

    fn seed_dir(fs: &Arc<std::sync::Mutex<TNode>>, path: &str) {
        let mut root = fs.lock().unwrap();
        let (parent, leaf) = split_path(path);
        let node = resolve_mut(&mut root, parent).expect("seed: parent must exist");
        node.children.insert(leaf.to_string(), TNode::new_dir());
    }

    fn seed_symlink(fs: &Arc<std::sync::Mutex<TNode>>, path: &str, target: &str) {
        let mut root = fs.lock().unwrap();
        let (parent, leaf) = split_path(path);
        let node = resolve_mut(&mut root, parent).expect("seed: parent must exist");
        node.children
            .insert(leaf.to_string(), TNode::new_symlink(target));
    }

    /// Mark an existing node undeletable — EACCES/EPERM stand-in for the
    /// remove handler (test-only; see TNode::locked).
    fn protect_file(fs: &Arc<std::sync::Mutex<TNode>>, path: &str) {
        let mut root = fs.lock().unwrap();
        resolve_mut(&mut root, path)
            .expect("protect: node must exist")
            .locked = true;
    }

    /// File bytes back out of the tree (None when missing or not a plain file).
    fn find_file(fs: &Arc<std::sync::Mutex<TNode>>, path: &str) -> Option<Vec<u8>> {
        let root = fs.lock().unwrap();
        resolve(&root, path)
            .filter(|n| !n.is_dir && n.symlink.is_none())
            .map(|n| n.data.clone())
    }

    /// True when any node sits at `path` (files, dirs, links alike).
    fn exists(fs: &Arc<std::sync::Mutex<TNode>>, path: &str) -> bool {
        let root = fs.lock().unwrap();
        resolve(&root, path).is_some()
    }

    /// STAT/OPENDIR semantics: resolve, then follow a symlink in the FINAL
    /// component to its target (targets are root-relative in this server).
    /// Intermediate components are not chased — T1 only exercises top-level
    /// links, and a bounded hop count keeps a self-referencing link harmless.
    fn resolve_following<'a>(node: &'a TNode, path: &str) -> Option<&'a TNode> {
        let mut cur = resolve(node, path)?;
        for _ in 0..8 {
            match cur.symlink.as_deref() {
                Some(target) => cur = resolve(node, target)?,
                None => break,
            }
        }
        Some(cur)
    }

    /// A node's on-the-wire attributes: pure permission bits OR-ed with the
    /// type bits (DIR/LNK/REG) — the client's file_type() reads those bits,
    /// so omitting them would make every entry look like a file.
    fn wire_attrs(node: &TNode) -> FileAttributes {
        let type_bits = if node.symlink.is_some() {
            FileMode::LNK
        } else if node.is_dir {
            FileMode::DIR
        } else {
            FileMode::REG
        };
        FileAttributes {
            size: Some(node.data.len() as u64),
            permissions: Some(node.mode | type_bits.bits()),
            mtime: Some(TEST_MTIME),
            ..Default::default()
        }
    }

    // --- client + error helpers ----------------------------------------------

    /// Raw russh+SFTP client straight to the test server — T1 lands before
    /// T2's pool methods, so the ops are driven through the protocol layer.
    async fn raw_sftp(port: u16) -> (ssh::SshHandle, SftpSession) {
        let handle = ssh::connect_stream(
            "127.0.0.1",
            port,
            "u",
            &SshAuth::Password("pw".into()),
            &auto_accept_hostkeys(),
            None,
        )
        .await
        .expect("test server reachable");
        let channel = handle
            .channel_open_session()
            .await
            .expect("session channel");
        channel
            .request_subsystem(true, "sftp")
            .await
            .expect("sftp subsystem");
        let stream = Box::pin(channel.into_stream());
        let sftp = SftpSession::new(stream).await.expect("sftp session");
        (handle, sftp)
    }

    /// The status code of a failed client op (panics on a non-status error).
    fn status_of(e: SftpClientError) -> StatusCode {
        match e {
            SftpClientError::Status(s) => s.status_code,
            other => panic!("expected a status error, got {other:?}"),
        }
    }

    /// (name, is_dir, is_symlink) of every entry in a directory listing.
    async fn listing(sftp: &SftpSession, path: &str) -> Vec<(String, bool, bool)> {
        sftp.read_dir(path)
            .await
            .expect("read_dir")
            .map(|e| {
                (
                    e.file_name().to_string(),
                    e.file_type().is_dir(),
                    e.file_type().is_symlink(),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn testfs_mkdir_creates_dir() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let (_h, sftp) = raw_sftp(port).await;

        sftp.create_dir("d1").await.expect("mkdir ok");

        // stat reports a directory with the default 0o755 mode ...
        let md = sftp.metadata("d1").await.expect("stat d1");
        assert!(md.is_dir(), "mkdir target must stat as a dir");
        assert_eq!(
            md.permissions.expect("permissions present") & 0o7777,
            0o755,
            "default dir mode"
        );

        // ... and the root listing carries it with dir type bits.
        let names = listing(&sftp, ".").await;
        assert!(
            names.iter().any(|(n, d, _)| n == "d1" && *d),
            "readdir must list d1 as a dir: {names:?}"
        );

        // mkdir on an existing path fails.
        let err = sftp
            .create_dir("d1")
            .await
            .expect_err("mkdir twice must fail");
        assert_eq!(status_of(err), StatusCode::Failure);
    }

    #[tokio::test]
    async fn testfs_rmdir_empty_only() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        seed_dir(&fs, "empty");
        seed_dir(&fs, "full");
        seed_file(&fs, "full/inner.txt", b"x");
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let (_h, sftp) = raw_sftp(port).await;

        sftp.remove_dir("empty").await.expect("rmdir empty ok");
        assert!(
            !exists(&fs, "empty"),
            "rmdir must remove the dir from the tree"
        );
        assert_eq!(
            status_of(sftp.metadata("empty").await.expect_err("gone")),
            StatusCode::NoSuchFile
        );

        // Non-empty: russh-sftp 4.0.0 has no DirectoryNotEmpty variant —
        // Failure is the catch-all OpenSSH itself uses for this case.
        let err = sftp
            .remove_dir("full")
            .await
            .expect_err("rmdir non-empty must fail");
        assert_eq!(status_of(err), StatusCode::Failure);
        assert!(
            exists(&fs, "full/inner.txt"),
            "failed rmdir must not delete contents"
        );

        let err = sftp
            .remove_dir("missing")
            .await
            .expect_err("rmdir missing must fail");
        assert_eq!(status_of(err), StatusCode::NoSuchFile);
    }

    #[tokio::test]
    async fn testfs_remove_file() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        seed_file(&fs, "f.txt", b"content");
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let (_h, sftp) = raw_sftp(port).await;

        sftp.remove_file("f.txt").await.expect("remove ok");
        assert!(!exists(&fs, "f.txt"), "file must be gone from the tree");

        let err = sftp
            .remove_file("f.txt")
            .await
            .expect_err("remove twice must fail");
        assert_eq!(status_of(err), StatusCode::NoSuchFile);

        // A directory is not removable via REMOVE.
        seed_dir(&fs, "d");
        let err = sftp
            .remove_file("d")
            .await
            .expect_err("remove dir must fail");
        assert_eq!(status_of(err), StatusCode::Failure);
    }

    #[tokio::test]
    async fn testfs_rename_moves_and_refuses_existing() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        seed_file(&fs, "a.txt", b"AAA");
        seed_file(&fs, "b.txt", b"BBB");
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let (_h, sftp) = raw_sftp(port).await;

        // Move: content travels, source disappears.
        sftp.rename("a.txt", "c.txt").await.expect("rename ok");
        assert_eq!(find_file(&fs, "c.txt").as_deref(), Some(&b"AAA"[..]));
        assert!(find_file(&fs, "a.txt").is_none());

        // Existing target: refused like OpenSSH does, nothing changes.
        assert!(sftp.rename("c.txt", "b.txt").await.is_err());
        assert_eq!(find_file(&fs, "b.txt").as_deref(), Some(&b"BBB"[..]));
        assert_eq!(find_file(&fs, "c.txt").as_deref(), Some(&b"AAA"[..]));

        // Missing source.
        let err = sftp
            .rename("nope.txt", "x")
            .await
            .expect_err("rename missing must fail");
        assert_eq!(status_of(err), StatusCode::NoSuchFile);
    }

    #[tokio::test]
    async fn testfs_setstat_updates_permissions() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        seed_file(&fs, "f.txt", b"x");
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let (_h, sftp) = raw_sftp(port).await;

        let attrs = FileAttributes {
            permissions: Some(0o600),
            ..Default::default()
        };
        sftp.set_metadata("f.txt", attrs).await.expect("setstat ok");

        let md = sftp.metadata("f.txt").await.expect("stat after setstat");
        assert_eq!(
            md.permissions.expect("permissions present") & 0o7777,
            0o600,
            "setstat mode must stick (type bits masked off)"
        );
    }

    #[tokio::test]
    async fn testfs_symlink_listed_and_unlinked() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        seed_file(&fs, "target.txt", b"T");
        seed_symlink(&fs, "link", "target.txt");
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let (_h, sftp) = raw_sftp(port).await;

        // The listing carries the symlink type bit ...
        let names = listing(&sftp, ".").await;
        assert!(
            names.iter().any(|(n, _, s)| n == "link" && *s),
            "symlink must list with symlink type: {names:?}"
        );

        // ... REMOVE unlinks the link only; the target survives.
        sftp.remove_file("link").await.expect("unlink ok");
        assert!(!exists(&fs, "link"), "link must be gone");
        assert_eq!(
            find_file(&fs, "target.txt").as_deref(),
            Some(&b"T"[..]),
            "target must survive the unlink"
        );
    }

    #[tokio::test]
    async fn testfs_path_normalization() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        seed_dir(&fs, "a");
        seed_file(&fs, "a/b.txt", b"NESTED");
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let (_h, sftp) = raw_sftp(port).await;

        // Redundant separators / dot components resolve to the same node ...
        let md = sftp.metadata("/./a//b.txt").await.expect("normalized stat");
        assert_eq!(md.len(), 6);
        let content = sftp.read("/./a//b.txt").await.expect("normalized read");
        assert_eq!(content, b"NESTED");

        // ... and ".." cannot escape the root: it resolves against it.
        let err = sftp
            .metadata("../escape")
            .await
            .expect_err("escape must fail");
        assert_eq!(status_of(err), StatusCode::NoSuchFile);

        // "a/../a/b.txt" walks back down into the same tree.
        let md2 = sftp.metadata("a/../a/b.txt").await.expect("dot-dot walk");
        assert_eq!(md2.len(), 6);
    }

    // =========================================================================
    // T2 (0.6.0): pool ops round-trip — mkdir/rename/remove/stat/chmod/read
    // through SftpPool against the in-process server (same harness as the
    // 0.3.0 progress tests).
    // =========================================================================

    #[tokio::test]
    async fn sftp_ops_mkdir() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let pool = SftpPool::default();
        let id = pool
            .connect(&sftp_test_spec(port), auto_accept_hostkeys())
            .await
            .unwrap();

        pool.mkdir(id, "newdir").await.expect("mkdir ok");

        let st = pool.stat(id, "newdir").await.expect("stat newdir");
        assert!(st.is_dir, "mkdir target must stat as a dir");
        assert_eq!(st.mode.map(|m| m & 0o7777), Some(0o755), "default dir mode");

        // The listing carries it as a directory.
        let names = pool.list(id, None).await.unwrap();
        assert!(
            names.iter().any(|e| e.name == "newdir" && e.is_dir),
            "readdir must list newdir as a dir: {names:?}"
        );

        // mkdir on an existing path fails.
        assert!(pool.mkdir(id, "newdir").await.is_err());

        pool.close(id).await;
    }

    #[tokio::test]
    async fn sftp_ops_rename_incl_overwrite() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        seed_file(&fs, "a.txt", b"AAA");
        seed_file(&fs, "b.txt", b"BBB");
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let pool = SftpPool::default();
        let id = pool
            .connect(&sftp_test_spec(port), auto_accept_hostkeys())
            .await
            .unwrap();

        // Move: content travels, source disappears.
        pool.rename(id, "a.txt", "c.txt", false)
            .await
            .expect("rename ok");
        assert_eq!(find_file(&fs, "c.txt").as_deref(), Some(&b"AAA"[..]));
        assert!(find_file(&fs, "a.txt").is_none());

        // Existing target without consent: refused, both files intact.
        assert!(pool.rename(id, "c.txt", "b.txt", false).await.is_err());
        assert_eq!(find_file(&fs, "b.txt").as_deref(), Some(&b"BBB"[..]));

        // A failed move with consent must not lose the old target.
        assert!(pool.rename(id, "nope.txt", "b.txt", true).await.is_err());
        assert_eq!(find_file(&fs, "b.txt").as_deref(), Some(&b"BBB"[..]));

        // Onto itself: a no-op, never a delete.
        pool.rename(id, "b.txt", "b.txt", true)
            .await
            .expect("no-op");
        assert_eq!(find_file(&fs, "b.txt").as_deref(), Some(&b"BBB"[..]));

        // Replace with consent; no parked leftovers.
        pool.rename(id, "c.txt", "b.txt", true)
            .await
            .expect("replace ok");
        assert_eq!(find_file(&fs, "b.txt").as_deref(), Some(&b"AAA"[..]));
        assert!(find_file(&fs, "c.txt").is_none());
        assert_eq!(pool.list(id, Some("/")).await.unwrap().len(), 1);

        // A non-empty directory is never replaced.
        seed_dir(&fs, "d");
        seed_file(&fs, "d/keep.txt", b"K");
        assert!(pool.rename(id, "b.txt", "d", true).await.is_err());
        assert_eq!(find_file(&fs, "d/keep.txt").as_deref(), Some(&b"K"[..]));

        // Missing source fails.
        assert!(pool.rename(id, "nope.txt", "x", false).await.is_err());

        pool.close(id).await;
    }

    #[tokio::test]
    async fn sftp_ops_remove_file() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        seed_file(&fs, "f.txt", b"content");
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let pool = SftpPool::default();
        let id = pool
            .connect(&sftp_test_spec(port), auto_accept_hostkeys())
            .await
            .unwrap();

        pool.remove(id, "f.txt").await.expect("remove ok");
        assert!(!exists(&fs, "f.txt"), "file must be gone from the tree");

        // Removing twice fails (NoSuchFile).
        assert!(pool.remove(id, "f.txt").await.is_err());

        pool.close(id).await;
    }

    #[tokio::test]
    async fn sftp_ops_remove_dir_recursive() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        seed_file(&fs, "outside.txt", b"KEEP");
        seed_dir(&fs, "d");
        seed_file(&fs, "d/inner.txt", b"NESTED");
        seed_dir(&fs, "d/sub");
        seed_file(&fs, "d/sub/deep.txt", b"DEEP");
        // A symlink INSIDE the tree pointing outside it: the walk must unlink
        // the link and never chase it (opendir would follow into the target).
        seed_symlink(&fs, "d/link", "outside.txt");
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let pool = SftpPool::default();
        let id = pool
            .connect(&sftp_test_spec(port), auto_accept_hostkeys())
            .await
            .unwrap();

        pool.remove(id, "d").await.expect("recursive remove ok");

        assert!(!exists(&fs, "d"), "the whole tree must be gone");
        assert_eq!(
            find_file(&fs, "outside.txt").as_deref(),
            Some(&b"KEEP"[..]),
            "the symlink target outside the tree must survive"
        );

        // Removing the gone tree fails.
        assert!(pool.remove(id, "d").await.is_err());

        pool.close(id).await;
    }

    /// Deleting a symlink that points at a directory removes ONLY the link.
    #[tokio::test]
    async fn sftp_ops_remove_symlink_to_dir_keeps_target() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        seed_dir(&fs, "data");
        seed_file(&fs, "data/keep.txt", b"KEEP");
        seed_symlink(&fs, "link", "data");
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let pool = SftpPool::default();
        let id = pool
            .connect(&sftp_test_spec(port), auto_accept_hostkeys())
            .await
            .unwrap();

        pool.remove(id, "link").await.expect("unlink ok");
        assert!(!exists(&fs, "link"));
        assert_eq!(
            find_file(&fs, "data/keep.txt").as_deref(),
            Some(&b"KEEP"[..])
        );

        pool.close(id).await;
    }

    #[tokio::test]
    async fn sftp_ops_remove_aggregates_permission_errors() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        seed_dir(&fs, "d");
        // Sort order puts both locked files BEFORE the free one: if the walk
        // continues past a failure (it must), z-free.txt still gets removed.
        seed_file(&fs, "d/a-lock1.txt", b"x");
        seed_file(&fs, "d/a-lock2.txt", b"y");
        seed_file(&fs, "d/z-free.txt", b"ok");
        protect_file(&fs, "d/a-lock1.txt");
        protect_file(&fs, "d/a-lock2.txt");
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let pool = SftpPool::default();
        let id = pool
            .connect(&sftp_test_spec(port), auto_accept_hostkeys())
            .await
            .unwrap();

        let err = pool
            .remove(id, "d")
            .await
            .expect_err("locked children must fail the remove");
        let msg = err.to_string();
        assert!(
            msg.contains("a-lock1.txt"),
            "aggregated error must name the first failure: {msg}"
        );
        assert!(
            msg.contains("a-lock2.txt"),
            "aggregated error must name the second failure: {msg}"
        );

        // Collect-and-continue: the free child is gone despite the earlier
        // failures; the locked ones and their parent remain.
        assert!(
            !exists(&fs, "d/z-free.txt"),
            "the walk must continue past errors"
        );
        assert!(exists(&fs, "d/a-lock1.txt"));
        assert!(exists(&fs, "d/a-lock2.txt"));
        assert!(exists(&fs, "d"), "the parent must remain (still not empty)");

        pool.close(id).await;
    }

    #[tokio::test]
    async fn sftp_ops_stat() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        seed_file(&fs, "f.txt", b"0123456789");
        seed_dir(&fs, "d");
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let pool = SftpPool::default();
        let id = pool
            .connect(&sftp_test_spec(port), auto_accept_hostkeys())
            .await
            .unwrap();

        let st = pool.stat(id, "f.txt").await.expect("stat file");
        assert!(!st.is_dir);
        assert_eq!(st.size, 10);
        assert_eq!(st.mode.map(|m| m & 0o7777), Some(0o644), "seeded file mode");
        assert_eq!(
            st.mtime,
            Some(TEST_MTIME as i64),
            "the test server stamps a fixed mtime"
        );

        let sd = pool.stat(id, "d").await.expect("stat dir");
        assert!(sd.is_dir);
        assert_eq!(sd.mode.map(|m| m & 0o7777), Some(0o755), "seeded dir mode");

        assert!(pool.stat(id, "missing").await.is_err());

        pool.close(id).await;
    }

    #[tokio::test]
    async fn sftp_ops_chmod_roundtrip() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        seed_file(&fs, "f.txt", b"x");
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let pool = SftpPool::default();
        let id = pool
            .connect(&sftp_test_spec(port), auto_accept_hostkeys())
            .await
            .unwrap();

        pool.chmod(id, "f.txt", 0o600).await.expect("chmod ok");
        let st = pool.stat(id, "f.txt").await.expect("stat after chmod");
        assert_eq!(
            st.mode.map(|m| m & 0o7777),
            Some(0o600),
            "the new mode must stick"
        );

        pool.chmod(id, "f.txt", 0o755).await.expect("chmod back ok");
        let st = pool.stat(id, "f.txt").await.expect("stat after chmod back");
        assert_eq!(st.mode.map(|m| m & 0o7777), Some(0o755));

        assert!(pool.chmod(id, "missing", 0o644).await.is_err());

        pool.close(id).await;
    }

    #[tokio::test]
    async fn sftp_ops_read_cap() {
        let fs: Arc<std::sync::Mutex<TNode>> = Arc::new(std::sync::Mutex::new(TNode::new_dir()));
        seed_file(&fs, "f.txt", b"0123456789"); // 10 bytes
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let pool = SftpPool::default();
        let id = pool
            .connect(&sftp_test_spec(port), auto_accept_hostkeys())
            .await
            .unwrap();

        // Cap below the size: rejected, and the message carries the ACTUAL
        // size and the cap (M6 — stat-first, so no full read happens first).
        let err = pool
            .read(id, "f.txt", 5)
            .await
            .expect_err("over cap must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("file too large"),
            "message names the condition: {msg}"
        );
        assert!(
            msg.contains("10 bytes"),
            "message carries the actual size: {msg}"
        );
        assert!(msg.contains("max 5"), "message carries the cap: {msg}");

        // At the cap and beyond: the full content comes back.
        assert_eq!(
            pool.read(id, "f.txt", 10).await.expect("read at cap"),
            b"0123456789"
        );
        assert_eq!(
            pool.read(id, "f.txt", 99)
                .await
                .expect("read well over cap"),
            b"0123456789"
        );

        assert!(pool.read(id, "missing", 10).await.is_err());

        pool.close(id).await;
    }
}
