//! TerminalManager: owns backend tasks, routes IO, fires exit events.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::backend::{BackendIo, ChunkSink, Ctrl, ExitReason, TermChunk, TerminalId};
use crate::known_hosts::KnownHosts;
use crate::sessions::{SessionSpec, Store};

#[derive(Clone)]
pub struct ManagerEvents {
    pub on_exit: Arc<dyn Fn(TerminalId, ExitReason) + Send + Sync>,
    /// Fires when a backend needs the user to verify an unknown host key.
    pub on_hostkey: Arc<dyn Fn(HostKeyRequest) + Send + Sync>,
    /// Fires when an SSH backend needs the user to answer a
    /// keyboard-interactive authentication challenge.
    pub on_auth: Arc<dyn Fn(AuthPromptRequest) + Send + Sync>,
}

/// Payload of a host-key prompt forwarded to the frontend.
#[derive(Clone, Debug)]
pub struct HostKeyRequest {
    pub id: TerminalId,
    pub host: String,
    pub fingerprint: String,
    /// F5: the previously stored fingerprint when the host key CHANGED
    /// (None for a genuinely unknown host). The UI warns with both values
    /// when this is set, so the user can spot a rotated/replaced key.
    pub old_fingerprint: Option<String>,
}

/// One pending host-key question awaiting the user's answer.
struct PendingHostKey {
    host: String,
    algorithm: String,
    reply: oneshot::Sender<bool>,
}

/// Question sent from an SSH backend to the manager's host-key pump.
pub struct HostKeyAsk {
    pub host: String,
    pub fingerprint: String,
    pub algorithm: String,
    pub reply: oneshot::Sender<bool>,
}

/// Handle an SSH backend uses to ask whether a host key may be trusted.
#[derive(Clone)]
pub struct HostKeyResolver {
    tx: mpsc::UnboundedSender<HostKeyAsk>,
}

/// One prompt inside an SSH keyboard-interactive challenge. `echo` mirrors
/// russh's Prompt.echo: true means the answer may be shown while typed.
#[derive(Clone, Debug)]
pub struct AuthPrompt {
    pub text: String,
    pub echo: bool,
}

/// Payload of an auth-prompt question forwarded to the frontend.
#[derive(Clone, Debug)]
pub struct AuthPromptRequest {
    pub id: TerminalId,
    pub prompts: Vec<AuthPrompt>,
}

/// One pending auth question awaiting the user's answers.
struct PendingAuth {
    id: TerminalId,
    reply: oneshot::Sender<Vec<String>>,
}

/// Question sent from an SSH backend to the manager's auth pump.
pub struct AuthPromptAsk {
    pub prompts: Vec<AuthPrompt>,
    pub reply: oneshot::Sender<Vec<String>>,
}

/// Handle an SSH backend uses to ask the user for keyboard-interactive answers.
#[derive(Clone)]
pub struct AuthPromptResolver {
    tx: mpsc::UnboundedSender<AuthPromptAsk>,
}

impl AuthPromptResolver {
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<AuthPromptAsk>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (AuthPromptResolver { tx }, rx)
    }

    /// Ask the user for the challenge answers. Blocks until answered; a
    /// dropped pump (terminal closed) resolves to empty answers, which makes
    /// the auth attempt fail rather than hang.
    pub async fn ask(&self, prompts: Vec<AuthPrompt>) -> Vec<String> {
        let (reply_tx, reply_rx) = oneshot::channel();
        let ask = AuthPromptAsk {
            prompts,
            reply: reply_tx,
        };
        if self.tx.send(ask).is_err() {
            return Vec::new();
        }
        reply_rx.await.unwrap_or_default()
    }
}

impl HostKeyResolver {
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<HostKeyAsk>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (HostKeyResolver { tx }, rx)
    }

    /// Ask the user to verify a host key. Blocks until answered; a dropped
    /// pump (terminal closed) resolves to `false`.
    pub async fn confirm(&self, host: &str, fingerprint: &str, algorithm: &str) -> bool {
        let (reply_tx, reply_rx) = oneshot::channel();
        let ask = HostKeyAsk {
            host: host.to_string(),
            fingerprint: fingerprint.to_string(),
            algorithm: algorithm.to_string(),
            reply: reply_tx,
        };
        if self.tx.send(ask).is_err() {
            return false;
        }
        reply_rx.await.unwrap_or(false)
    }
}

#[derive(Clone)]
struct Handle {
    input_tx: mpsc::UnboundedSender<Vec<u8>>,
    ctrl_tx: mpsc::UnboundedSender<Ctrl>,
}

pub struct TerminalManager {
    handles: Arc<Mutex<HashMap<TerminalId, Handle>>>,
    events: ManagerEvents,
    store: Arc<Store>,
    hostkeys: Arc<Mutex<KnownHosts>>,
    pending_hostkeys: Arc<Mutex<HashMap<String, Vec<PendingHostKey>>>>,
    pending_auth: Arc<Mutex<HashMap<String, Vec<PendingAuth>>>>,
}

/// Shared context handed to backends that need manager services.
struct BackendCtx {
    id: TerminalId,
    hostkeys: Arc<Mutex<KnownHosts>>,
    pending: Arc<Mutex<HashMap<String, Vec<PendingHostKey>>>>,
    on_hostkey: Arc<dyn Fn(HostKeyRequest) + Send + Sync>,
    pending_auth: Arc<Mutex<HashMap<String, Vec<PendingAuth>>>>,
    on_auth: Arc<dyn Fn(AuthPromptRequest) + Send + Sync>,
    /// T9 (0.6.0): follow_cwd as stored at connect time (ssh backend only).
    follow_cwd: bool,
}

async fn run_backend(
    spec: &SessionSpec,
    size: (u16, u16),
    io: BackendIo,
    ctx: BackendCtx,
) -> ExitReason {
    match spec {
        SessionSpec::Local { .. } => crate::backend::local::run(spec, size, io).await,
        SessionSpec::Ssh {
            host,
            port,
            user,
            auth,
            jump,
            forwards,
            agent,
        } => {
            let (hostkey, hk_ask_rx) = HostKeyResolver::channel();
            spawn_hostkey_pump(
                ctx.id,
                hk_ask_rx,
                ctx.hostkeys.clone(),
                ctx.pending.clone(),
                ctx.on_hostkey.clone(),
            );
            // I3: keyboard-interactive prompts are forwarded to the user with
            // their real text; the answers come back via resolve_auth_prompt.
            let (auth_prompt, ap_ask_rx) = AuthPromptResolver::channel();
            spawn_auth_pump(
                ctx.id,
                ap_ask_rx,
                ctx.pending_auth.clone(),
                ctx.on_auth.clone(),
            );
            let opts = crate::backend::ssh::SshBackendOptions {
                host: host.clone(),
                port: *port,
                user: user.clone(),
                auth: auth.clone(),
                cols: size.0,
                rows: size.1,
                hostkey: hostkey,
                auth_prompt: Some(auth_prompt),
                // T6 (0.2.0): jump host, port forwardings, ssh-agent.
                jump: jump.clone(),
                forwards: forwards.clone(),
                agent: *agent,
                // T9 (0.6.0): OSC 7 cwd hook installation.
                follow_cwd: ctx.follow_cwd,
            };
            crate::backend::ssh::run(spec, io, opts).await
        }
        SessionSpec::Telnet { .. } => crate::backend::telnet::run(spec, io).await,
        SessionSpec::Serial { .. } => crate::backend::serial::run(spec, io).await,
        SessionSpec::Rdp { .. } => {
            let opts = match crate::backend::rdp::options_from(spec) {
                Some(o) => o,
                None => return ExitReason::Error("rdp spec mismatch".into()),
            };
            crate::backend::rdp::run(spec, io, opts).await
        }
    }
}

/// Consumes auth-prompt asks from an SSH backend: the question is parked
/// against the terminal id and forwarded to the frontend via on_auth;
/// `resolve_auth_prompt` delivers the user's answers back to the waiter.
fn spawn_auth_pump(
    id: TerminalId,
    mut ask_rx: mpsc::UnboundedReceiver<AuthPromptAsk>,
    pending: Arc<Mutex<HashMap<String, Vec<PendingAuth>>>>,
    on_auth: Arc<dyn Fn(AuthPromptRequest) + Send + Sync>,
) {
    tokio::spawn(async move {
        while let Some(ask) = ask_rx.recv().await {
            pending
                .lock()
                .unwrap()
                .entry(id.to_string())
                .or_default()
                .push(PendingAuth {
                    id,
                    reply: ask.reply,
                });
            on_auth(AuthPromptRequest {
                id,
                prompts: ask.prompts,
            });
        }
    });
}

/// Consumes host-key asks from an SSH backend: a known-hosts match auto-resolves,
/// otherwise the question is parked and forwarded to the frontend via on_hostkey.
fn spawn_hostkey_pump(
    id: TerminalId,
    mut ask_rx: mpsc::UnboundedReceiver<HostKeyAsk>,
    hostkeys: Arc<Mutex<KnownHosts>>,
    pending: Arc<Mutex<HashMap<String, Vec<PendingHostKey>>>>,
    on_hostkey: Arc<dyn Fn(HostKeyRequest) + Send + Sync>,
) {
    tokio::spawn(async move {
        while let Some(ask) = ask_rx.recv().await {
            // F5: distinguish a CHANGED key (a stored entry exists but does
            // not match) from a genuinely unknown host, and carry the old
            // fingerprint so the UI can warn with both values.
            let known = hostkeys.lock().unwrap().lookup(&ask.host).cloned();
            let trusted = known
                .as_ref()
                .map(|k| k.fingerprint == ask.fingerprint && k.algorithm == ask.algorithm)
                .unwrap_or(false);
            if trusted {
                let _ = ask.reply.send(true);
                continue;
            }
            let old_fingerprint = known.map(|k| k.fingerprint);
            let fingerprint = ask.fingerprint.clone();
            let entry = PendingHostKey {
                host: ask.host.clone(),
                algorithm: ask.algorithm.clone(),
                reply: ask.reply,
            };
            pending
                .lock()
                .unwrap()
                .entry(fingerprint.clone())
                .or_default()
                .push(entry);
            on_hostkey(HostKeyRequest {
                id,
                host: ask.host,
                fingerprint,
                old_fingerprint,
            });
        }
    });
}

/// End-of-task cleanup shared by `open()` and its tests. Auth questions
/// cannot outlive their terminal, so they are dropped. Host-key questions
/// deliberately SURVIVE the task end (F5): the prompt modal may still be on
/// screen, and a decision arriving later must still resolve/persist —
/// `resolve_host_key` tolerates a dropped reply receiver.
fn drop_terminal_questions(
    pending_auth: &Arc<Mutex<HashMap<String, Vec<PendingAuth>>>>,
    id: TerminalId,
) {
    pending_auth
        .lock()
        .unwrap()
        .retain(|_, list| list.iter().all(|p| p.id != id));
}

impl TerminalManager {
    pub fn new(events: ManagerEvents, store: Arc<Store>, hostkeys: Arc<Mutex<KnownHosts>>) -> Self {
        TerminalManager {
            handles: Arc::new(Mutex::new(HashMap::new())),
            events,
            store,
            hostkeys,
            pending_hostkeys: Arc::new(Mutex::new(HashMap::new())),
            pending_auth: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// The persistent session/settings store.
    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    /// Answer every pending host-key question carrying `fingerprint`. On accept
    /// the key is persisted to known_hosts so future connections auto-resolve.
    pub fn resolve_host_key(&self, fingerprint: &str, accept: bool) {
        let entries = self.pending_hostkeys.lock().unwrap().remove(fingerprint);
        let entries = match entries {
            Some(e) => e,
            None => return,
        };
        for entry in entries {
            if accept {
                self.hostkeys.lock().unwrap().insert(
                    entry.host.clone(),
                    crate::known_hosts::HostKey {
                        algorithm: entry.algorithm.clone(),
                        fingerprint: fingerprint.to_string(),
                    },
                );
            }
            let _ = entry.reply.send(accept);
        }
    }

    /// Deliver a user's answers to the pending keyboard-interactive challenge
    /// of terminal `id`. A terminal has at most one challenge in flight, so
    /// every parked question for that id receives the same answers.
    pub fn resolve_auth_prompt(&self, id: TerminalId, answers: Vec<String>) {
        let entries = self.pending_auth.lock().unwrap().remove(&id.to_string());
        let entries = match entries {
            Some(e) => e,
            None => return,
        };
        for entry in entries {
            let _ = entry.reply.send(answers.clone());
        }
    }

    /// Host-key resolver for an out-of-band SSH connection (e.g. the SFTP
    /// panel), wired to the manager's known-hosts gate. The spawned pump ends
    /// when the returned resolver and its clones are all dropped. `id` labels
    /// any host-key prompt for the frontend; a non-terminal id simply means
    /// no pane resolves the prompt (the connection then blocks until answered).
    pub fn ssh_hostkey_resolver(&self, id: TerminalId) -> HostKeyResolver {
        let (resolver, ask_rx) = HostKeyResolver::channel();
        spawn_hostkey_pump(
            id,
            ask_rx,
            self.hostkeys.clone(),
            self.pending_hostkeys.clone(),
            self.events.on_hostkey.clone(),
        );
        resolver
    }

    /// Start a backend task for `spec`. Output is relayed into `sink`; when the
    /// task ends, the handle is removed and `on_exit` fires.
    pub async fn open(
        &self,
        spec: SessionSpec,
        size: (u16, u16),
        sink: Arc<dyn ChunkSink>,
    ) -> Result<TerminalId> {
        let id = Uuid::new_v4();
        let (output_tx, mut output_rx) = mpsc::unbounded_channel::<TermChunk>();
        let (input_tx, input_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel::<Ctrl>();
        let io = BackendIo {
            output_tx: output_tx.clone(),
            input_rx,
            ctrl_rx,
        };

        // Insert the handle BEFORE spawning any task: a backend that fails
        // fast must find its own handle when it cleans up (otherwise the
        // remove misses and a stale entry stays forever), and write/close
        // callers can never observe a missing entry (I1 review fix).
        self.handles
            .lock()
            .unwrap()
            .insert(id, Handle { input_tx, ctrl_tx });

        // Relay: backend output -> sink (frontend channel in production).
        let relay_sink = sink.clone();
        tokio::spawn(async move {
            while let Some(chunk) = output_rx.recv().await {
                relay_sink.push(chunk);
            }
        });

        // Backend task; on completion remove the handle and notify.
        let handles = self.handles.clone();
        let on_exit = self.events.on_exit.clone();
        let on_hostkey = self.events.on_hostkey.clone();
        let on_auth = self.events.on_auth.clone();
        let hostkeys = self.hostkeys.clone();
        let pending = self.pending_hostkeys.clone();
        let pending_auth = self.pending_auth.clone();
        // T9 (0.6.0): snapshot follow_cwd at connect time — a mid-session
        // toggle affects only future connects (re-injection deferred).
        let follow_cwd = self.store().get_settings().follow_cwd;
        let spec_owned = spec.clone();
        tokio::spawn(async move {
            let ctx = BackendCtx {
                id,
                hostkeys,
                pending: pending.clone(),
                on_hostkey,
                pending_auth: pending_auth.clone(),
                on_auth,
                follow_cwd,
            };
            let reason = run_backend(&spec_owned, size, io, ctx).await;
            handles.lock().unwrap().remove(&id);
            // F5: drop this terminal's auth questions. Parked host-key
            // questions intentionally survive the task end — see
            // drop_terminal_questions; a late decision must still persist.
            drop_terminal_questions(&pending_auth, id);
            on_exit(id, reason);
        });

        Ok(id)
    }

    pub fn write(&self, id: TerminalId, data: &[u8]) -> Result<()> {
        let tx = self
            .handles
            .lock()
            .unwrap()
            .get(&id)
            .map(|h| h.input_tx.clone())
            .ok_or_else(|| anyhow!("no terminal {}", id))?;
        tx.send(data.to_vec())
            .map_err(|e| anyhow!("send failed: {}", e))
    }

    pub fn resize(&self, id: TerminalId, cols: u16, rows: u16) {
        if let Some(h) = self.handles.lock().unwrap().get(&id) {
            let _ = h.ctrl_tx.send(Ctrl::Resize { cols, rows });
        }
    }

    pub fn close(&self, id: TerminalId) {
        if let Some(h) = self.handles.lock().unwrap().get(&id) {
            let _ = h.ctrl_tx.send(Ctrl::Close);
        }
    }

    pub fn count(&self) -> usize {
        self.handles.lock().unwrap().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    #[derive(Clone, Default)]
    struct CollectSink(Arc<Mutex<Vec<u8>>>);

    impl ChunkSink for CollectSink {
        fn push(&self, chunk: TermChunk) {
            if let TermChunk::Data { data } = chunk {
                self.0.lock().unwrap().extend_from_slice(&data);
            }
        }
    }

    #[derive(Clone, Default)]
    struct ByteSink(Arc<Mutex<usize>>);

    impl ChunkSink for ByteSink {
        fn push(&self, chunk: TermChunk) {
            if let TermChunk::Data { data } = chunk {
                *self.0.lock().unwrap() += data.len();
            }
        }
    }

    fn make_manager(
        on_exit: Arc<dyn Fn(TerminalId, ExitReason) + Send + Sync>,
    ) -> Arc<TerminalManager> {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Arc::new(crate::sessions::Store::open(dir.path().to_path_buf()));
        let hostkeys = Arc::new(Mutex::new(crate::known_hosts::KnownHosts::load(
            dir.path().join("known_hosts.json"),
        )));
        std::mem::forget(dir); // keep the temp dir alive for the whole process
        Arc::new(TerminalManager::new(
            ManagerEvents {
                on_exit,
                on_hostkey: Arc::new(|_| {}),
                on_auth: Arc::new(|_| {}),
            },
            store,
            hostkeys,
        ))
    }

    async fn wait_until(timeout: std::time::Duration, pred: impl Fn() -> bool) -> bool {
        let start = std::time::Instant::now();
        while start.elapsed() < timeout {
            if pred() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        pred()
    }

    fn exit_recorder() -> (oneshot::Sender<ExitReason>, oneshot::Receiver<ExitReason>) {
        oneshot::channel()
    }

    /// I1 regression: a backend that fails before `open()` returns must still
    /// remove its own handle. Pre-fix the handle was inserted after the task
    /// spawns, so a fast-fail's `remove` could miss and leave a stale entry.
    /// The race is scheduling-dependent; the loop makes a miss likely.
    #[tokio::test(flavor = "multi_thread")]
    async fn fast_fail_leaves_no_stale_handle() {
        let (tx, _rx) = exit_recorder();
        let tx = Mutex::new(Some(tx));
        let on_exit: Arc<dyn Fn(TerminalId, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(tx) = tx.lock().unwrap().take() {
                    let _ = tx.send(reason);
                }
            });
        let mgr = make_manager(on_exit);
        let sink = CollectSink::default();
        for _ in 0..20 {
            let spec = SessionSpec::Local {
                shell: Some("/nonexistent/rusticterm-no-such-shell".into()),
                args: vec![],
            };
            let _id = mgr
                .open(spec, (24, 80), Arc::new(sink.clone()))
                .await
                .unwrap();
        }
        let ok = wait_until(std::time::Duration::from_secs(5), || mgr.count() == 0).await;
        assert!(ok, "stale handles remain: count = {}", mgr.count());
    }

    /// C1 regression: closing a local tab must terminate the child promptly,
    /// even while the backend's blocking `wait()` is running. Pre-fix, the
    /// ctrl task blocked on the child mutex held across `wait()`, so Close
    /// never reached `kill()` and the shell leaked until it exited naturally.
    /// Multi-thread flavor mirrors the production runtime (current-thread
    /// masked the deadlock by letting the test ride out a natural exit).
    #[tokio::test(flavor = "multi_thread")]
    async fn local_close_kills_promptly() {
        let (tx, rx) = exit_recorder();
        let tx = Mutex::new(Some(tx));
        let on_exit: Arc<dyn Fn(TerminalId, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(tx) = tx.lock().unwrap().take() {
                    let _ = tx.send(reason);
                }
            });
        let mgr = make_manager(on_exit);
        let sink = CollectSink::default();
        let spec = SessionSpec::Local {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), "sleep 300".into()],
        };
        let id = mgr
            .open(spec, (24, 80), Arc::new(sink.clone()))
            .await
            .unwrap();
        // Give the backend a moment to spawn the child before closing.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        mgr.close(id);
        let reason = tokio::time::timeout(std::time::Duration::from_secs(2), rx)
            .await
            .expect("close did not terminate the child within 2s")
            .expect("exit send failed");
        assert!(matches!(
            reason,
            ExitReason::Clean(_) | ExitReason::Error(_)
        ));
        assert_eq!(mgr.count(), 0);
    }

    /// 0.4.3: local shells must advertise true-color (COLORTERM=truecolor)
    /// so color-aware programs (vim/neovim/ls) emit 24-bit sequences.
    #[tokio::test]
    #[cfg_attr(windows, ignore = "uses /bin/sh")]
    async fn local_shell_sets_colorterm() {
        let on_exit: Arc<dyn Fn(TerminalId, ExitReason) + Send + Sync> =
            Arc::new(|_id, _reason| {});
        let mgr = make_manager(on_exit);
        let sink = CollectSink::default();
        let spec = SessionSpec::Local {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), "printenv COLORTERM; sleep 30".into()],
        };
        let id = mgr
            .open(spec, (24, 80), Arc::new(sink.clone()))
            .await
            .unwrap();
        let ok = wait_until(std::time::Duration::from_secs(5), || {
            String::from_utf8_lossy(&sink.0.lock().unwrap()).contains("truecolor")
        })
        .await;
        assert!(ok, "expected COLORTERM=truecolor in local shell env");
        mgr.close(id);
    }

    #[tokio::test]
    #[cfg_attr(windows, ignore = "uses /bin/sh")]
    async fn local_shell_echo() {
        let (tx, rx) = exit_recorder();
        let tx = Mutex::new(Some(tx));
        let on_exit: Arc<dyn Fn(TerminalId, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(tx) = tx.lock().unwrap().take() {
                    let _ = tx.send(reason);
                }
            });
        let mgr = make_manager(on_exit);
        let sink = CollectSink::default();
        let spec = SessionSpec::Local {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), "echo RUSTICTERM_HELLO; sleep 30".into()],
        };
        let id = mgr
            .open(spec, (24, 80), Arc::new(sink.clone()))
            .await
            .unwrap();
        let ok = wait_until(std::time::Duration::from_secs(5), || {
            sink.0
                .lock()
                .unwrap()
                .windows(16)
                .any(|w| w == b"RUSTICTERM_HELLO")
        })
        .await;
        assert!(ok, "expected RUSTICTERM_HELLO in output");
        mgr.close(id);
        let reason = tokio::time::timeout(std::time::Duration::from_secs(5), rx)
            .await
            .expect("exit event timed out")
            .expect("exit send failed");
        assert!(matches!(
            reason,
            ExitReason::Clean(_) | ExitReason::Error(_)
        ));
        assert_eq!(mgr.count(), 0);
    }

    #[tokio::test]
    #[cfg_attr(windows, ignore = "uses /bin/sh")]
    async fn resize_while_running() {
        let (tx, _rx) = exit_recorder();
        let tx = Mutex::new(Some(tx));
        let on_exit: Arc<dyn Fn(TerminalId, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(tx) = tx.lock().unwrap().take() {
                    let _ = tx.send(reason);
                }
            });
        let mgr = make_manager(on_exit);
        let sink = CollectSink::default();
        let spec = SessionSpec::Local {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), "sleep 30".into()],
        };
        let id = mgr
            .open(spec, (24, 80), Arc::new(sink.clone()))
            .await
            .unwrap();
        mgr.resize(id, 100, 30);
        mgr.write(id, b"echo RESIZED\n").unwrap();
        let ok = wait_until(std::time::Duration::from_secs(5), || {
            sink.0.lock().unwrap().windows(7).any(|w| w == b"RESIZED")
        })
        .await;
        assert!(ok, "expected RESIZED in output after resize");
        mgr.close(id);
    }

    #[tokio::test]
    #[cfg_attr(windows, ignore = "uses /bin/sh")]
    async fn flood_output_completes() {
        let (tx, rx) = exit_recorder();
        let tx = Mutex::new(Some(tx));
        let on_exit: Arc<dyn Fn(TerminalId, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(tx) = tx.lock().unwrap().take() {
                    let _ = tx.send(reason);
                }
            });
        let mgr = make_manager(on_exit);
        let sink = ByteSink::default();
        let script = "for i in $(seq 1 2000); do echo line$i; done; sleep 1".to_string();
        let spec = SessionSpec::Local {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), script],
        };
        let id = mgr
            .open(spec, (24, 80), Arc::new(sink.clone()))
            .await
            .unwrap();
        let exited = tokio::time::timeout(std::time::Duration::from_secs(20), rx)
            .await
            .expect("flood did not finish in time");
        assert!(exited.is_ok());
        // PTY reads batch output, so chunk count is not a reliable loss metric;
        // assert delivered bytes instead. 2000 lines >= ~18k bytes on the wire.
        assert!(
            *sink.0.lock().unwrap() >= 10_000,
            "expected >=10000 bytes delivered, got {}",
            sink.0.lock().unwrap()
        );
        assert_eq!(mgr.count(), 0);
        let _ = id;
    }

    #[tokio::test]
    async fn telnet_echo_roundtrip() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (tx, rx) = exit_recorder();
        let tx = Mutex::new(Some(tx));
        let on_exit: Arc<dyn Fn(TerminalId, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(t) = tx.lock().unwrap().take() {
                    let _ = t.send(reason);
                }
            });
        let mgr = make_manager(on_exit);
        let sink = CollectSink::default();

        // Tiny telnet-ish server: offers ECHO on connect, then echoes plain
        // data back, dropping IAC xx opt triples from the client's replies.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let _ = sock.write_all(&[255, 253, 1]).await; // IAC DO ECHO
                let mut buf = [0u8; 4096];
                loop {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let mut plain = Vec::new();
                            let mut i = 0;
                            while i < n {
                                if buf[i] == 255 && i + 2 < n {
                                    i += 3; // skip IAC cmd opt
                                } else {
                                    plain.push(buf[i]);
                                    i += 1;
                                }
                            }
                            if !plain.is_empty() {
                                let mut msg = b"ECHO:".to_vec();
                                msg.extend_from_slice(&plain);
                                if sock.write_all(&msg).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        });

        let spec = SessionSpec::Telnet {
            host: "127.0.0.1".into(),
            port,
        };
        let id = mgr
            .open(spec, (24, 80), Arc::new(sink.clone()))
            .await
            .unwrap();
        mgr.write(id, b"ping\r\n").unwrap();
        let ok = wait_until(std::time::Duration::from_secs(5), || {
            sink.0.lock().unwrap().windows(9).any(|w| w == b"ECHO:ping")
        })
        .await;
        assert!(ok, "expected ECHO:ping in output");
        mgr.close(id);
        let reason = tokio::time::timeout(std::time::Duration::from_secs(5), rx)
            .await
            .expect("exit event timed out")
            .expect("exit send failed");
        assert!(matches!(reason, ExitReason::Clean(_)));
        assert_eq!(mgr.count(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn serial_pty_roundtrip() {
        use serialport::SerialPort;
        use std::io::{Read, Write};

        let (tx, rx) = exit_recorder();
        let tx = Mutex::new(Some(tx));
        let on_exit: Arc<dyn Fn(TerminalId, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(t) = tx.lock().unwrap().take() {
                    let _ = t.send(reason);
                }
            });
        let mgr = make_manager(on_exit);
        let sink = CollectSink::default();

        // A pseudo-terminal pair stands in for a real serial device.
        let (mut master, slave) = serialport::TTYPort::pair().unwrap();
        let device = slave.name().unwrap();
        master
            .set_timeout(std::time::Duration::from_millis(100))
            .unwrap();

        let spec = SessionSpec::Serial {
            device,
            baud: 9600,
            data_bits: 8,
            parity: crate::sessions::Parity::None,
            stop_bits: 1,
        };
        let id = mgr
            .open(spec, (24, 80), Arc::new(sink.clone()))
            .await
            .unwrap();

        // Device -> terminal direction.
        master.write_all(b"dev-hello").unwrap();
        let ok1 = wait_until(std::time::Duration::from_secs(5), || {
            sink.0.lock().unwrap().windows(9).any(|w| w == b"dev-hello")
        })
        .await;
        assert!(ok1, "expected dev-hello in output");

        // Terminal -> device direction.
        mgr.write(id, b"term-data").unwrap();
        let mut buf = [0u8; 32];
        let mut got = false;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !got && std::time::Instant::now() < deadline {
            match master.read(&mut buf) {
                Ok(n) => got = buf[..n].windows(9).any(|w| w == b"term-data"),
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
            }
        }
        assert!(got, "expected term-data on the master side");

        mgr.close(id);
        let reason = tokio::time::timeout(std::time::Duration::from_secs(5), rx)
            .await
            .expect("exit event timed out")
            .expect("exit send failed");
        assert!(matches!(reason, ExitReason::Clean(_)));
        assert_eq!(mgr.count(), 0);
    }

    /// F5 regression: a host-key decision arriving AFTER the backend task
    /// ended must still persist the accepted key, and the parked question
    /// must survive the end-of-task cleanup. Pre-fix open() dropped every
    /// parked host-key question when the task finished, so answering a slow
    /// prompt (or answering after the connect timeout fired) lost the
    /// decision and the next connection prompted again.
    #[tokio::test]
    async fn late_hostkey_decision_persists_after_backend_end() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Arc::new(crate::sessions::Store::open(dir.path().to_path_buf()));
        let hostkeys = Arc::new(Mutex::new(crate::known_hosts::KnownHosts::load(
            dir.path().join("kh.json"),
        )));
        let captured: Arc<Mutex<Vec<HostKeyRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let cap = Arc::clone(&captured);
        let mgr = Arc::new(TerminalManager::new(
            ManagerEvents {
                on_exit: Arc::new(|_, _| {}),
                on_hostkey: Arc::new(move |req: HostKeyRequest| {
                    cap.lock().unwrap().push(req);
                }),
                on_auth: Arc::new(|_| {}),
            },
            store,
            Arc::clone(&hostkeys),
        ));

        let id = Uuid::new_v4();
        let (resolver, ask_rx) = HostKeyResolver::channel();
        let cap2 = Arc::clone(&captured);
        spawn_hostkey_pump(
            id,
            ask_rx,
            Arc::clone(&hostkeys),
            mgr.pending_hostkeys.clone(),
            Arc::new(move |req: HostKeyRequest| {
                cap2.lock().unwrap().push(req);
            }),
        );

        // The backend asks; the question is parked and forwarded to the UI.
        let waiting = tokio::spawn(async move {
            resolver
                .confirm("example.test:22", "SHA256:NEWWWWW", "ssh-ed25519")
                .await
        });
        let asked = wait_until(std::time::Duration::from_secs(5), || {
            !captured.lock().unwrap().is_empty()
        })
        .await;
        assert!(asked, "expected the host-key question to be forwarded");

        // The backend task ends while the question is still parked (e.g. the
        // connect timeout fired): run the same cleanup open() performs.
        drop_terminal_questions(&mgr.pending_auth, id);
        // The waiter is gone too, so the reply channel is dropped.
        waiting.abort();

        // The user's decision arrives late: an accept must still persist the key.
        mgr.resolve_host_key("SHA256:NEWWWWW", true);
        let persisted = hostkeys
            .lock()
            .unwrap()
            .lookup("example.test:22")
            .map(|k| k.fingerprint.clone());
        assert_eq!(
            persisted.as_deref(),
            Some("SHA256:NEWWWWW"),
            "late accept must persist the key"
        );
        std::mem::forget(dir);
    }
}
