//! SFTP panel support: per-id SSH+SFTP connections backing the file panel
//! (browse / upload / download). The SSH half reuses the shared auth path
//! from `backend::ssh` (`connect_stream`), so host-key gating and key/password
//! auth behave exactly like the terminal backend.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use russh_sftp::client::SftpSession;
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
pub(crate) fn entry_from(name: &str, is_dir: bool, size: u64, mtime: Option<SystemTime>) -> Entry {
    let mtime = mtime.map(|t| match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    });
    Entry {
        name: name.to_string(),
        is_dir,
        size,
        mtime,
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
    pub async fn connect(&self, spec: &SessionSpec, hostkey: HostKeyResolver) -> anyhow::Result<Uuid> {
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
            Arc::new(tokio::sync::Mutex::new(SftpConn { _handle: handle, sftp })),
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
        self.write_remote(id, &remote, data, token, cancel, prog).await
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
            if let Err(e) = tokio::io::AsyncWriteExt::write_all(&mut file, &data[off..off + len])
                .await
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
        let e = entry_from("notes.txt", false, 4096, Some(t));
        assert_eq!(e.name, "notes.txt");
        assert!(!e.is_dir);
        assert_eq!(e.size, 4096);
        assert_eq!(e.mtime, Some(1_700_000_000));

        let d = entry_from("projects", true, 0, None);
        assert_eq!(d.name, "projects");
        assert!(d.is_dir);
        assert_eq!(d.size, 0);
        assert_eq!(d.mtime, None);

        // Pre-epoch timestamps map to negative seconds.
        let neg = entry_from("old", false, 1, Some(UNIX_EPOCH - Duration::from_secs(5)));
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
        Attrs, Data, File, FileAttributes, Handle as SftpFileHandle, Name, OpenFlags, Status,
        StatusCode, SftpHandle, SftpString,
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
    /// HashMap<String, bytes> standing in for the remote filesystem.
    #[derive(Clone)]
    struct TestSftpServer {
        fs: Arc<std::sync::Mutex<HashMap<String, Vec<u8>>>>,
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
        fs: Arc<std::sync::Mutex<HashMap<String, Vec<u8>>>>,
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
        fs: Arc<std::sync::Mutex<HashMap<String, Vec<u8>>>>,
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
                fs.entry(name.clone()).or_default();
            } else if !fs.contains_key(&name) {
                return Err(StatusCode::NoSuchFile);
            }
            drop(fs);
            Ok(SftpFileHandle {
                id,
                handle: SftpHandle::from(format!("{name}\u{1}")),
            })
        }

        async fn close(
            &mut self,
            id: u32,
            _handle: SftpHandle,
        ) -> Result<Status, Self::Error> {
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
            let data = self.fs.lock().unwrap().get(&name).cloned().unwrap_or_default();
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
            let buf = fs.entry(name).or_default();
            let start = offset as usize;
            let need = start + data.len();
            if buf.len() < need {
                buf.resize(need, 0);
            }
            buf[start..need].copy_from_slice(&data);
            Ok(test_status(id))
        }

        async fn fstat(
            &mut self,
            id: u32,
            handle: SftpHandle,
        ) -> Result<Attrs, Self::Error> {
            let name = decode_test_handle(&handle);
            let len = self
                .fs
                .lock()
                .unwrap()
                .get(&name)
                .map(|v| v.len() as u64)
                .unwrap_or(0);
            Ok(Attrs {
                id,
                attrs: FileAttributes {
                    size: Some(len),
                    ..Default::default()
                },
            })
        }

        async fn stat(
            &mut self,
            id: u32,
            path: SftpString,
        ) -> Result<Attrs, Self::Error> {
            let name = path;
            let len = self
                .fs
                .lock()
                .unwrap()
                .get(&name)
                .map(|v| v.len() as u64)
                .unwrap_or(0);
            Ok(Attrs {
                id,
                attrs: FileAttributes {
                    size: Some(len),
                    ..Default::default()
                },
            })
        }

        async fn opendir(
            &mut self,
            id: u32,
            path: SftpString,
        ) -> Result<SftpFileHandle, Self::Error> {
            Ok(SftpFileHandle {
                id,
                handle: SftpHandle::from(path.into_bytes()),
            })
        }

        async fn readdir(
            &mut self,
            id: u32,
            handle: SftpHandle,
        ) -> Result<Name, Self::Error> {
            let key = handle.as_bytes().to_vec();
            let mut listed = self.listed.lock().unwrap();
            if listed.contains(&key) {
                return Err(StatusCode::Eof);
            }
            listed.insert(key);
            drop(listed);
            let fs = self.fs.lock().unwrap();
            let mut names: Vec<&String> = fs.keys().collect();
            names.sort();
            Ok(Name {
                id,
                files: names
                    .into_iter()
                    .map(|n| File::new(n.as_str(), FileAttributes::dummy()))
                    .collect(),
            })
        }
    }

    /// Start the in-memory SSH+SFTP server on an ephemeral port.
    async fn start_sftp_test_server(fs: Arc<std::sync::Mutex<HashMap<String, Vec<u8>>>>) -> u16 {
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
        let fs: Arc<std::sync::Mutex<HashMap<String, Vec<u8>>>> =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        {
            let mut g = fs.lock().unwrap();
            let content: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
            g.insert("big.bin".into(), content);
        }
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let pool = SftpPool::default();
        let id = pool.connect(&sftp_test_spec(port), auto_accept_hostkeys()).await.unwrap();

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
        let fs: Arc<std::sync::Mutex<HashMap<String, Vec<u8>>>> =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        {
            let mut g = fs.lock().unwrap();
            g.insert(
                "huge.bin".into(),
                vec![7u8; 4 * 1024 * 1024], // 4 MiB — plenty of chunks
            );
        }
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let pool = SftpPool::default();
        let id = pool.connect(&sftp_test_spec(port), auto_accept_hostkeys()).await.unwrap();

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
        let fs: Arc<std::sync::Mutex<HashMap<String, Vec<u8>>>> =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        let port = start_sftp_test_server(Arc::clone(&fs)).await;
        let pool = SftpPool::default();
        let id = pool.connect(&sftp_test_spec(port), auto_accept_hostkeys()).await.unwrap();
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

        let evs = events.lock().unwrap();
        let last = evs.last().unwrap();
        assert_eq!(last.state, "done");
        assert_eq!(last.done, 200_000);
        assert_eq!(last.total, 200_000);
        assert_eq!(last.kind, "upload");
        assert_eq!(last.transfer, "tok-up");
        drop(evs);
        let landed = fs.lock().unwrap().get("up.bin").cloned().unwrap();
        assert_eq!(landed, data);

        // Cancel path: fresh connection, cancel after the first event.
        let id2 = pool.connect(&sftp_test_spec(port), auto_accept_hostkeys()).await.unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel2 = Arc::clone(&cancel);
        let events2: Arc<std::sync::Mutex<Vec<SftpProgress>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let ev2 = Arc::clone(&events2);
        let mut cb2 = move |p: SftpProgress| {
            ev2.lock().unwrap().push(p);
            if ev2.lock().unwrap().len() >= 1 {
                cancel2.store(true, Ordering::Relaxed);
            }
        };
        pool.upload_data(id2, ".", "up2.bin", &data, "tok-up2", Some(Arc::clone(&cancel)), Some(&mut cb2))
            .await
            .unwrap();
        pool.close(id2).await;

        let evs2 = events2.lock().unwrap();
        assert_eq!(evs2.last().unwrap().state, "cancelled");
        assert!(evs2.last().unwrap().done < 200_000);
    }
}