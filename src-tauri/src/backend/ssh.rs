//! SSH backend over russh: TCP connect, host-key gate, password/key/
//! keyboard-interactive auth, PTY shell channel bridged to BackendIo.
//!
//! T6 (0.2.0) extensions: jump-host chaining (the inner session rides a
//! direct-tcpip channel on the jump connection), -L/-R/-D port forwardings
//! and ssh-agent authentication (russh's built-in agent client — no new
//! crates).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use russh::client;
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::agent::AgentIdentity;
use russh::keys::{load_secret_key, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::ChannelMsg;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::backend::osc7::{
    bash_snippet, fish_snippet, parse_probe_answer, probe_line, zsh_snippet, Osc7Parser, ShellKind,
};
use crate::backend::{BackendIo, Ctrl, ExitReason, TermChunk, TERM_XTERM_256COLOR};
use crate::manager::{AuthPrompt, AuthPromptResolver, HostKeyResolver};
use crate::sessions::{Forward, JumpSpec, SessionSpec, SshAuth};

pub struct SshBackendOptions {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
    pub cols: u16,
    pub rows: u16,
    pub hostkey: HostKeyResolver,
    /// Terminal backends pass a resolver so keyboard-interactive prompts reach
    /// the user; out-of-band connections (the SFTP panel) pass `None` and fall
    /// back to empty answers (documented limitation, I3 review).
    pub auth_prompt: Option<AuthPromptResolver>,
    /// T6 (0.2.0): tunnel through this jump host before connecting.
    pub jump: Option<JumpSpec>,
    /// T6 (0.2.0): port forwardings established at connect time.
    pub forwards: Vec<Forward>,
    /// T6 (0.2.0): when true and auth is Interactive, sign via ssh-agent.
    pub agent: bool,
    /// T9 (0.6.0): install the OSC 7 cwd hook (shell probe + one-line hook)
    /// after the shell starts. Read from settings at connect time; toggling
    /// mid-session affects only future connects (documented, design §5).
    pub follow_cwd: bool,
}

/// Client handler: routes the server key through the manager's host-key gate.
pub(crate) struct SshHandler {
    host_label: String, // "host:port", the known_hosts key format
    resolver: HostKeyResolver,
    rejected: Arc<AtomicBool>,
    /// Set when the server presented a certificate (F4): kept distinct from a
    /// user-rejected host key so connect_stream can emit an accurate message.
    cert_rejected: Arc<AtomicBool>,
    /// T6 (0.2.0): registered -R forwardings, as (remote bind port, dest
    /// host, dest port). When the server pushes a forwarded-tcpip channel on
    /// one of these ports the handler dials the destination locally and
    /// bridges it.
    remotes: Vec<(u32, String, u16)>,
}

/// Concrete client-handle type shared by the SSH backend and the SFTP panel.
pub(crate) type SshHandle = client::Handle<SshHandler>;

impl client::Handler for SshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        if let PublicKeyOrCertificate::PublicKey { key, .. } = server_public_key {
            let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
            let algorithm = key.algorithm().to_string();
            let ok = self
                .resolver
                .confirm(&self.host_label, &fingerprint, &algorithm)
                .await;
            if !ok {
                self.rejected.store(true, Ordering::SeqCst);
            }
            Ok(ok)
        } else {
            // F4: certificates were accepted without verification. Reject them
            // with a distinct flag so connect_stream can tell the user why the
            // connection failed.
            self.cert_rejected.store(true, Ordering::SeqCst);
            Ok(false)
        }
    }

    /// T6 (0.2.0): -R inbound connections. When the server pushes a
    /// forwarded-tcpip channel on a port registered via `remotes`, dial the
    /// mapped destination locally and bridge it; unregistered ports are
    /// rejected by dropping the reply.
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<russh::client::Msg>,
        _connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let mapped = self
            .remotes
            .iter()
            .find(|(p, _, _)| *p == connected_port)
            .map(|(_, host, port)| (host.clone(), *port));
        match mapped {
            Some((dest_host, dest_port)) => {
                reply.accept().await;
                tokio::spawn(async move {
                    if let Ok(tcp) =
                        tokio::net::TcpStream::connect((dest_host.as_str(), dest_port)).await
                    {
                        bridge(channel.into_stream(), tcp).await;
                    }
                });
            }
            None => drop(reply), // auto-reject (AdministrativelyProhibited)
        }
        Ok(())
    }
}

/// Keyboard-interactive: forward every challenge's prompts to the user (when
/// a resolver is present) and send back the user's answers. Without a
/// resolver (SFTP panel), fall back to empty answers — the auth attempt then
/// fails against a checking server rather than hanging.
async fn interactive_auth(
    session: &mut client::Handle<SshHandler>,
    user: &str,
    auth_prompt: Option<&AuthPromptResolver>,
) -> Result<bool, String> {
    use client::KeyboardInteractiveAuthResponse as R;
    let mut resp = session
        .authenticate_keyboard_interactive_start(user.to_string(), Option::<String>::None)
        .await
        .map_err(|e| format!("auth: {e}"))?;
    loop {
        match resp {
            R::Success => return Ok(true),
            R::Failure { .. } => return Ok(false),
            R::InfoRequest { prompts, .. } => {
                let answers = match auth_prompt {
                    Some(resolver) => {
                        let mapped: Vec<AuthPrompt> = prompts
                            .iter()
                            .map(|p| AuthPrompt {
                                text: p.prompt.clone(),
                                echo: p.echo,
                            })
                            .collect();
                        resolver.ask(mapped).await
                    }
                    None => vec![String::new(); prompts.len()],
                };
                resp = session
                    .authenticate_keyboard_interactive_respond(answers)
                    .await
                    .map_err(|e| format!("auth: {e}"))?;
            }
        }
    }
}

/// Open a TCP connection, run the host-key gate, and authenticate. Returns a
/// russh handle ready for channel requests. Shared by the SSH shell backend
/// (`run`) and the SFTP panel (`crate::sftp`). `auth_prompt` routes
/// keyboard-interactive challenges to the user; `None` falls back to empty
/// answers.
pub(crate) async fn connect_stream(
    host: &str,
    port: u16,
    user: &str,
    auth: &SshAuth,
    hostkey: &HostKeyResolver,
    auth_prompt: Option<&AuthPromptResolver>,
) -> Result<SshHandle, String> {
    let stream = tokio::time::timeout(
        Duration::from_secs(120),
        tokio::net::TcpStream::connect((host, port)),
    )
    .await
    .map_err(|_| "ssh connect timed out".to_string())?
    .map_err(|e| format!("ssh connect: {e}"))?;
    session_over(
        stream,
        host,
        port,
        user,
        auth,
        false,
        Vec::new(),
        hostkey,
        auth_prompt,
    )
    .await
}

/// T6 (0.2.0): run the SSH handshake (id exchange, host-key gate, auth) over
/// an already-open stream. Used for direct TCP connections and for jump-host
/// chaining, where the stream is a direct-tcpip channel on the jump
/// connection. `remotes` registers the -R destinations so inbound forwarded
/// channels can be mapped back (see SshHandler).
async fn session_over<R>(
    stream: R,
    host: &str,
    port: u16,
    user: &str,
    auth: &SshAuth,
    agent: bool,
    remotes: Vec<(u32, String, u16)>,
    hostkey: &HostKeyResolver,
    auth_prompt: Option<&AuthPromptResolver>,
) -> Result<SshHandle, String>
where
    R: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    // F4: advertise the OpenSSH certificate variants of our preferred key
    // algorithms. A server holding a host certificate then presents it, where
    // check_server_key rejects it with a clear message instead of the previous
    // silent unverified accept.
    let mut config = client::Config::default();
    config.preferred.host_key_certificates = config.preferred.key.clone();
    let config = Arc::new(config);
    let rejected = Arc::new(AtomicBool::new(false));
    let cert_rejected = Arc::new(AtomicBool::new(false));
    let handler = SshHandler {
        host_label: format!("{host}:{port}"),
        resolver: hostkey.clone(),
        rejected: Arc::clone(&rejected),
        cert_rejected: Arc::clone(&cert_rejected),
        remotes,
    };

    // F5: the host-key gate now waits for a human decision, so the connect
    // timeout must cover a slow answer (~120 s). At 10 s the connection died
    // before the user could reply and the decision was lost.
    let conn = tokio::time::timeout(
        Duration::from_secs(120),
        client::connect_stream(config, stream, handler),
    )
    .await;
    let mut session = match conn {
        Err(_) => return Err("ssh connect timed out".into()),
        Ok(Err(e)) => {
            if cert_rejected.load(Ordering::SeqCst) {
                return Err(
                    "server presented a host certificate; certificates are not supported yet"
                        .into(),
                );
            }
            if rejected.load(Ordering::SeqCst) {
                return Err("host key rejected".into());
            }
            return Err(format!("ssh connect: {e}"));
        }
        Ok(Ok(s)) => s,
    };

    // T6 (0.2.0): pick the credential path. The agent replaces Interactive
    // auth only; an explicit key/password always wins (T6 ruling). The warn
    // flag is reported by run() as a status line.
    let (choice, _warn) = auth_choice(agent, auth, agent_socket().is_some());

    let authed: Result<bool, String> = match choice {
        AuthChoice::Agent => authenticate_agent(&mut session, user).await,
        AuthChoice::Explicit => match auth {
            SshAuth::Password(pw) => session
                .authenticate_password(user.to_string(), pw.clone())
                .await
                .map(|r| r.success())
                .map_err(|e| format!("auth: {e}")),
            SshAuth::Key { path, passphrase } => match load_secret_key(path, passphrase.as_deref())
            {
                Err(e) => Err(format!("key file: {e}")),
                Ok(key) => session
                    .authenticate_publickey(
                        user.to_string(),
                        PrivateKeyWithHashAlg::new(Arc::new(key), None),
                    )
                    .await
                    .map(|r| r.success())
                    .map_err(|e| format!("auth: {e}")),
            },
            SshAuth::Interactive => interactive_auth(&mut session, user, auth_prompt).await,
        },
    };
    match authed {
        Ok(true) => Ok(session),
        Ok(false) => Err("authentication failed".into()),
        Err(e) => Err(e),
    }
}

/// T6 (0.2.0): direct TCP + full handshake (no jump). Shared by run() so the
/// agent flag and -R registrations flow into the handler.
async fn connect_direct(
    ssh: &SshBackendOptions,
    remotes: &[(u32, String, u16)],
) -> Result<SshHandle, String> {
    let stream = tokio::time::timeout(
        Duration::from_secs(120),
        tokio::net::TcpStream::connect((ssh.host.as_str(), ssh.port)),
    )
    .await
    .map_err(|_| "ssh connect timed out".to_string())?
    .map_err(|e| format!("ssh connect: {e}"))?;
    session_over(
        stream,
        &ssh.host,
        ssh.port,
        &ssh.user,
        &ssh.auth,
        ssh.agent,
        remotes.to_vec(),
        &ssh.hostkey,
        ssh.auth_prompt.as_ref(),
    )
    .await
}

/// T6 (0.2.0): connect through a jump host. The inner SSH session rides a
/// direct-tcpip channel on the jump connection; the jump handle is returned
/// so the caller keeps it alive for the session's duration. Jump user/auth
/// omitted ⇒ reuse the target's (T6 ruling).
async fn connect_via_jump(
    ssh: &SshBackendOptions,
    jump: &JumpSpec,
    remotes: &[(u32, String, u16)],
) -> Result<(SshHandle, SshHandle), String> {
    let juser = jump.user.clone().unwrap_or_else(|| ssh.user.clone());
    let jauth = jump.auth.clone().unwrap_or_else(|| ssh.auth.clone());
    let jstream = tokio::time::timeout(
        Duration::from_secs(120),
        tokio::net::TcpStream::connect((jump.host.as_str(), jump.port)),
    )
    .await
    .map_err(|_| "jump connect timed out".to_string())?
    .map_err(|e| format!("jump connect: {e}"))?;
    let jh = session_over(
        jstream,
        &jump.host,
        jump.port,
        &juser,
        &jauth,
        ssh.agent,
        Vec::new(),
        &ssh.hostkey,
        ssh.auth_prompt.as_ref(),
    )
    .await?;
    let tunneled = jh
        .channel_open_direct_tcpip(ssh.host.clone(), ssh.port as u32, ssh.host.clone(), 0u32)
        .await
        .map_err(|e| format!("jump tunnel: {e}"))?;
    let inner = session_over(
        tunneled.into_stream(),
        &ssh.host,
        ssh.port,
        &ssh.user,
        &ssh.auth,
        ssh.agent,
        remotes.to_vec(),
        &ssh.hostkey,
        ssh.auth_prompt.as_ref(),
    )
    .await?;
    Ok((inner, jh))
}

// ============================================================================
// T6 (0.2.0): ssh-agent authentication
// ============================================================================

/// T6 (0.2.0): which credential path an SSH connection takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthChoice {
    /// Use the session's configured auth (password/key/interactive).
    Explicit,
    /// Sign via ssh-agent (only when the agent is reachable).
    Agent,
}

/// Pure decision function (unit-tested per the T6 plan). Returns the choice
/// plus a warning flag: agent requested but no reachable agent ⇒ fall back to
/// the explicit path and tell the user (run() emits a status line). Ruling:
/// the agent replaces Interactive auth only — an explicit key/password wins.
pub fn auth_choice(agent: bool, explicit: &SshAuth, sock_present: bool) -> (AuthChoice, bool) {
    if !agent {
        return (AuthChoice::Explicit, false);
    }
    if !sock_present {
        return (AuthChoice::Explicit, true);
    }
    match explicit {
        SshAuth::Interactive => (AuthChoice::Agent, false),
        _ => (AuthChoice::Explicit, false),
    }
}

/// T6 (0.2.0): the ssh-agent socket path, if one is configured and reachable.
/// Unix: SSH_AUTH_SOCK must point at an existing socket. Windows: OpenSSH sets
/// SSH_AUTH_SOCK to the named-pipe path while the agent service runs, so the
/// same check covers both.
pub fn agent_socket() -> Option<std::path::PathBuf> {
    agent_socket_from(std::env::var("SSH_AUTH_SOCK").ok().as_deref())
}

/// Pure core of [`agent_socket`], unit-testable without touching the env.
pub fn agent_socket_from(sock: Option<&str>) -> Option<std::path::PathBuf> {
    let raw = sock?;
    if raw.is_empty() {
        return None;
    }
    let p = std::path::PathBuf::from(raw);
    p.exists().then_some(p)
}

/// T6 (0.2.0): authenticate via ssh-agent. russh 0.67 ships the agent protocol
/// client and implements `auth::Signer` for it, so signing is delegated to the
/// agent (the plan's hand-rolled fallback is unnecessary). Every identity the
/// agent holds is tried, plain keys first, certificates after.
///
/// The connector is platform-specific (russh 0.67 gates the transports):
/// Unix uses the SSH_AUTH_SOCK unix socket (`connect_env`), Windows the named
/// pipe SSH_AUTH_SOCK points at (the OpenSSH agent service — see
/// [`agent_socket`]). The protocol loop itself lives in [`try_agent_identities`],
/// shared by both transports.
async fn authenticate_agent(handle: &mut SshHandle, user: &str) -> Result<bool, String> {
    #[cfg(unix)]
    let mut agent = AgentClient::connect_env()
        .await
        .map_err(|e| format!("ssh-agent: {e}"))?;
    #[cfg(windows)]
    let mut agent = {
        let pipe =
            agent_socket().ok_or_else(|| "ssh-agent: SSH_AUTH_SOCK is not set".to_string())?;
        AgentClient::connect_named_pipe(pipe)
            .await
            .map_err(|e| format!("ssh-agent: {e}"))?
    };
    try_agent_identities(handle, user, &mut agent).await
}

/// Shared ssh-agent protocol loop: list the agent's identities and try each
/// against the server. Generic over the transport stream because russh 0.67
/// hands out different stream types per platform (`UnixStream` on unix,
/// `NamedPipeClient`/`PageantStream` on windows); `auth::Signer` is implemented
/// for `AgentClient<R>` for any `R: AsyncRead + AsyncWrite + Unpin + Send`.
async fn try_agent_identities<R>(
    handle: &mut SshHandle,
    user: &str,
    agent: &mut AgentClient<R>,
) -> Result<bool, String>
where
    R: AgentStream + Unpin + Send,
{
    let identities = agent
        .request_identities()
        .await
        .map_err(|e| format!("ssh-agent identities: {e}"))?;
    if identities.is_empty() {
        return Err("ssh-agent holds no identities".into());
    }
    for id in &identities {
        let attempt = match id {
            AgentIdentity::PublicKey { key, .. } => {
                handle
                    .authenticate_publickey_with(user.to_string(), key.clone(), None, agent)
                    .await
            }
            AgentIdentity::Certificate { certificate, .. } => {
                handle
                    .authenticate_certificate_with(
                        user.to_string(),
                        certificate.clone(),
                        None,
                        agent,
                    )
                    .await
            }
        };
        if let Ok(res) = attempt {
            if res.success() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

// ============================================================================
// T6 (0.2.0): port forwardings (-L / -R / -D)
// ============================================================================

/// T6 (0.2.0): bidirectional copy between two streams (an SSH channel stream
/// and a TCP stream). Ends when either direction finishes.
pub(crate) async fn bridge<A, B>(ssh: A, tcp: B)
where
    A: AsyncRead + AsyncWrite + Unpin,
    B: AsyncRead + AsyncWrite + Unpin,
{
    let (mut tcp_r, mut tcp_w) = tokio::io::split(tcp);
    let (mut ssh_r, mut ssh_w) = tokio::io::split(ssh);
    let c1 = tokio::io::copy(&mut tcp_r, &mut ssh_w);
    let c2 = tokio::io::copy(&mut ssh_r, &mut tcp_w);
    let _ = tokio::join!(c1, c2);
}

/// T6 (0.2.0): open every configured forwarding on an authenticated handle.
/// Returns one join handle per listener-based forward (abort them to tear the
/// listeners down when the session ends). Local/Dynamic bind a TCP listener
/// on 127.0.0.1; Remote asks the server to listen — the matching inbound
/// channels are handled by SshHandler::server_channel_open_forwarded_tcpip.
pub(crate) async fn establish_forwards(
    handle: &Arc<SshHandle>,
    forwards: &[Forward],
) -> Result<Vec<tokio::task::JoinHandle<()>>, String> {
    let mut tasks = Vec::new();
    for fw in forwards {
        match fw {
            Forward::Local {
                bind_port,
                dest_host,
                dest_port,
            } => {
                let listener = tokio::net::TcpListener::bind(("127.0.0.1", *bind_port))
                    .await
                    .map_err(|e| format!("local forward :{bind_port}: {e}"))?;
                let h = Arc::clone(handle);
                let dest_host = dest_host.clone();
                let dest_port = *dest_port;
                tasks.push(tokio::spawn(async move {
                    loop {
                        let Ok((tcp, _peer)) = listener.accept().await else {
                            break;
                        };
                        let h2 = Arc::clone(&h);
                        let dest_host = dest_host.clone();
                        tokio::spawn(async move {
                            let ch = match h2
                                .channel_open_direct_tcpip(
                                    dest_host.clone(),
                                    dest_port as u32,
                                    dest_host.clone(),
                                    0u32,
                                )
                                .await
                            {
                                Ok(c) => c,
                                Err(_) => return,
                            };
                            bridge(ch.into_stream(), tcp).await;
                        });
                    }
                }));
            }
            Forward::Remote { bind_port, .. } => {
                // Register the request; the destination dial happens when the
                // server pushes the inbound channel (handler override above).
                handle
                    .tcpip_forward("127.0.0.1", *bind_port as u32)
                    .await
                    .map_err(|e| format!("remote forward :{bind_port}: {e}"))?;
            }
            Forward::Dynamic { bind_port } => {
                let listener = tokio::net::TcpListener::bind(("127.0.0.1", *bind_port))
                    .await
                    .map_err(|e| format!("dynamic forward :{bind_port}: {e}"))?;
                let h = Arc::clone(handle);
                tasks.push(tokio::spawn(async move {
                    loop {
                        let Ok((tcp, _peer)) = listener.accept().await else {
                            break;
                        };
                        let h2 = Arc::clone(&h);
                        tokio::spawn(async move {
                            let _ = socks_serve(tcp, &h2).await;
                        });
                    }
                }));
            }
        }
    }
    Ok(tasks)
}

/// T6 (0.2.0): minimal SOCKS proxy for -D. Speaks SOCKS5 (no-auth greeting +
/// CONNECT with IPv4/domain/IPv6 targets) and SOCKS4. Each CONNECT opens a
/// direct-tcpip channel to the requested destination and bridges it.
async fn socks_serve(
    mut tcp: tokio::net::TcpStream,
    handle: &Arc<SshHandle>,
) -> std::io::Result<()> {
    let mut head = [0u8; 2];
    tcp.read_exact(&mut head).await?;
    match head[0] {
        4 => {
            // SOCKS4: port(2) + ipv4(4), then a NUL-terminated userid.
            let mut rest = [0u8; 6];
            tcp.read_exact(&mut rest).await?;
            let port = u16::from_be_bytes([rest[0], rest[1]]);
            let host = format!("{}.{}.{}.{}", rest[2], rest[3], rest[4], rest[5]);
            let mut b = [0u8; 1];
            loop {
                if tcp.read_exact(&mut b).await.is_err() || b[0] == 0 {
                    break;
                }
            }
            open_and_bridge(tcp, handle, host, port, 4).await
        }
        5 => {
            let nmethods = head[1] as usize;
            let mut methods = vec![0u8; nmethods];
            tcp.read_exact(&mut methods).await?;
            // Offer no-authentication only.
            tcp.write_all(&[5u8, 0u8]).await?;
            // Request: VER CD RSV ATYP …
            let mut req = [0u8; 4];
            tcp.read_exact(&mut req).await?;
            if req[1] != 1 {
                // Not CONNECT: generic failure.
                tcp.write_all(&[5u8, 1u8, 0u8, 1u8, 0, 0, 0, 0, 0, 0])
                    .await?;
                return Ok(());
            }
            let host = match req[3] {
                1 => {
                    let mut ip = [0u8; 4];
                    tcp.read_exact(&mut ip).await?;
                    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
                }
                3 => {
                    let mut len = [0u8; 1];
                    tcp.read_exact(&mut len).await?;
                    let mut dom = vec![0u8; len[0] as usize];
                    tcp.read_exact(&mut dom).await?;
                    String::from_utf8_lossy(&dom).into_owned()
                }
                4 => {
                    let mut ip = [0u8; 16];
                    tcp.read_exact(&mut ip).await?;
                    let hextets: Vec<String> = ip
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| format!("{:x}", u16::from_be_bytes([c[0], c[1]])))
                        .collect();
                    format!("[{}]", hextets.join(":"))
                }
                other => {
                    tcp.write_all(&[5u8, 8u8, 0u8, 1u8, 0, 0, 0, 0, 0, 0])
                        .await?;
                    let _ = other;
                    return Ok(());
                }
            };
            let mut pb = [0u8; 2];
            tcp.read_exact(&mut pb).await?;
            let port = u16::from_be_bytes(pb);
            open_and_bridge(tcp, handle, host, port, 5).await
        }
        _ => Ok(()),
    }
}

/// Open the direct-tcpip channel for a SOCKS request, answer the handshake,
/// then bridge. A failed open answers with the matching failure reply.
async fn open_and_bridge(
    mut tcp: tokio::net::TcpStream,
    handle: &Arc<SshHandle>,
    host: String,
    port: u16,
    socks_ver: u8,
) -> std::io::Result<()> {
    let opened = handle
        .channel_open_direct_tcpip(host, port as u32, "127.0.0.1", 0u32)
        .await;
    let ch = match opened {
        Ok(c) => c,
        Err(_) => {
            let reply: [u8; 10] = if socks_ver == 5 {
                [5, 1, 0, 1, 0, 0, 0, 0, 0, 0]
            } else {
                [0, 1, 0, 0, 0, 0, 0, 0, 0, 0]
            };
            return tcp
                .write_all(&reply[..if socks_ver == 5 { 10 } else { 2 }])
                .await;
        }
    };
    if socks_ver == 5 {
        // Success: VER REP RSV ATYP + bind address (all zeros).
        tcp.write_all(&[5u8, 0u8, 0u8, 1u8, 0, 0, 0, 0, 0, 0])
            .await?;
    } else {
        // SOCKS4 success: NULL byte + status 92 + bind address.
        tcp.write_all(&[0u8, 92u8, 0, 0, 0, 0, 0, 0]).await?;
    }
    bridge(ch.into_stream(), tcp).await;
    Ok(())
}

/// Run an SSH session. Returns when the channel closes or Ctrl::Close fires.
pub async fn run(spec: &SessionSpec, mut io: BackendIo, ssh: SshBackendOptions) -> ExitReason {
    if !matches!(spec, SessionSpec::Ssh { .. }) {
        let _ = io.output_tx.send(TermChunk::Status {
            text: "ssh backend: unexpected spec".into(),
            fatal: true,
        });
        return ExitReason::Error("ssh backend: unexpected spec".into());
    }

    // ---- T6 (0.2.0): connect + auth, with jump / agent / -R wiring ---------
    // -R destinations are registered on the handler so inbound forwarded
    // channels can be mapped back (SshHandler + handler override above).
    let remotes: Vec<(u32, String, u16)> = ssh
        .forwards
        .iter()
        .filter_map(|f| match f {
            Forward::Remote {
                bind_port,
                dest_host,
                dest_port,
            } => Some((*bind_port as u32, dest_host.clone(), *dest_port)),
            _ => None,
        })
        .collect();

    // Agent requested but unreachable: warn (non-fatal) and fall back to the
    // configured auth path. auth_choice is the single source of truth.
    let (_choice, warn) = auth_choice(ssh.agent, &ssh.auth, agent_socket().is_some());
    if warn {
        let _ = io.output_tx.send(TermChunk::Status {
            text: "ssh-agent not reachable; using configured auth".into(),
            fatal: false,
        });
    }

    let (session, jump_keepalive): (SshHandle, Option<SshHandle>) = match &ssh.jump {
        Some(jump) => match connect_via_jump(&ssh, jump, &remotes).await {
            Ok((inner, jh)) => (inner, Some(jh)),
            Err(e) => {
                let _ = io.output_tx.send(TermChunk::Status {
                    text: e.clone(),
                    fatal: true,
                });
                return ExitReason::Error(e);
            }
        },
        None => match connect_direct(&ssh, &remotes).await {
            Ok(s) => (s, None),
            Err(e) => {
                let _ = io.output_tx.send(TermChunk::Status {
                    text: e.clone(),
                    fatal: true,
                });
                return ExitReason::Error(e);
            }
        },
    };

    // ---- port forwardings (-L/-R/-D) ---------------------------------------
    let session = Arc::new(session);
    let fw_tasks = match establish_forwards(&session, &ssh.forwards).await {
        Ok(t) => t,
        Err(e) => {
            let _ = io.output_tx.send(TermChunk::Status {
                text: e.clone(),
                fatal: true,
            });
            return ExitReason::Error(e);
        }
    };

    // ---- PTY shell channel --------------------------------------------------
    let mut channel = match session.channel_open_session().await {
        Ok(c) => c,
        Err(e) => return ExitReason::Error(format!("channel open: {e}")),
    };
    if let Err(e) = channel
        .request_pty(
            false,
            TERM_XTERM_256COLOR,
            ssh.cols.max(1) as u32,
            ssh.rows.max(1) as u32,
            0,
            0,
            &[],
        )
        .await
    {
        let _ = io.output_tx.send(TermChunk::Status {
            text: format!("pty request: {e}"),
            fatal: false,
        });
    }
    // 0.4.4: best-effort truecolor advertisement — the server's AcceptEnv
    // whitelist decides whether it lands (want_reply=false: silent otherwise).
    let _ = channel.set_env(false, "COLORTERM", "truecolor").await;
    if let Err(e) = channel.request_shell(true).await {
        return ExitReason::Error(format!("shell request: {e}"));
    }

    // ---- OSC 7 cwd hook (0.6.0, reworked in 0.6.1) --------------------------
    // The shell is detected on a separate exec channel, so nothing is typed
    // into terminals that turn out not to run bash/zsh/fish. The one-line hook
    // goes in only at an idle prompt, and its echo is hidden (CwdPump).
    let mut pump = CwdPump::new(ssh.follow_cwd);
    let (probe_tx, mut probe_rx) = tokio::sync::oneshot::channel::<Option<ShellKind>>();
    let mut probe_pending = ssh.follow_cwd;
    let probe_task = ssh.follow_cwd.then(|| {
        let session = Arc::clone(&session);
        tokio::spawn(async move {
            let kind = tokio::time::timeout(
                Duration::from_millis(PROBE_TIMEOUT_MS),
                probe_shell(&session),
            )
            .await
            .unwrap_or(None);
            let _ = probe_tx.send(kind);
        })
    });
    let hook_until = tokio::time::Instant::now() + Duration::from_millis(HOOK_WINDOW_MS);
    // One deadline (None = parked): quiet window while waiting, give-up while
    // the echo is hidden.
    let mut hook_at: Option<tokio::time::Instant> = None;

    // ---- bridge -------------------------------------------------------------
    let mut exit_code: Option<u32> = None;
    // T5 (0.3.0): a channel close WITHOUT an exit status means the connection
    // was lost (killed sshd, network drop) — report Error so the frontend's
    // auto-reconnect gate fires. A user-initiated close (Ctrl.Close or the UI
    // dropping its input receiver) stays Clean.
    let mut user_close = false;
    loop {
        let hook_fut = async {
            match hook_at {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            msg = channel.wait() => {
                match msg {
                    Some(ChannelMsg::Data { data }) => {
                        let (fwd, cwd) = pump.feed(&data);
                        match pump.phase() {
                            Phase::Waiting => {
                                hook_at = Some(
                                    tokio::time::Instant::now()
                                        + Duration::from_millis(PROMPT_IDLE_MS),
                                );
                            }
                            Phase::Done => hook_at = None,
                            Phase::Hiding => {}
                        }
                        if !fwd.is_empty()
                            && io.output_tx.send(TermChunk::Data { data: fwd }).is_err()
                        {
                            break;
                        }
                        if let Some(path) = cwd {
                            tracing::info!("cwdchunk path={path}");
                            if io.output_tx.send(TermChunk::Cwd { path }).is_err() {
                                break;
                            }
                        }
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        exit_code = Some(exit_status);
                    }
                    Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
                    _ => {}
                }
            }
            input = io.input_rx.recv() => {
                match input {
                    Some(data) => {
                        pump.user_input(&data);
                        if channel.data_bytes(data).await.is_err() {
                            break;
                        }
                    }
                    // The UI dropped its receiver: the pane was closed or the
                    // app is shutting down — not a connection loss.
                    None => {
                        user_close = true;
                        break;
                    }
                }
            }
            ctrl = io.ctrl_rx.recv() => {
                match ctrl {
                    Some(Ctrl::Resize { cols, rows }) => {
                        let _ = channel
                            .window_change(cols.max(1) as u32, rows.max(1) as u32, 0, 0)
                            .await;
                    }
                    Some(Ctrl::Close) => {
                        user_close = true;
                        let _ = channel.eof().await;
                        let _ = channel.close().await;
                        break;
                    }
                    None => {}
                }
            }
            kind = &mut probe_rx, if probe_pending => {
                probe_pending = false;
                let kind = kind.unwrap_or(None);
                tracing::info!("cwdprobe verdict={kind:?}");
                pump.set_shell(kind);
                if pump.phase() == Phase::Waiting {
                    hook_at = Some(
                        tokio::time::Instant::now() + Duration::from_millis(PROMPT_IDLE_MS),
                    );
                }
            }
            _ = hook_fut => {
                hook_at = None;
                match pump.phase() {
                    Phase::Waiting => {
                        if tokio::time::Instant::now() >= hook_until {
                            pump.give_up();
                        } else if let Some(snippet) = pump.take_snippet() {
                            if channel.data_bytes(snippet).await.is_err() {
                                break;
                            }
                            tracing::info!("cwdsnippet injected");
                            hook_at = Some(
                                tokio::time::Instant::now()
                                    + Duration::from_millis(HOOK_GIVEUP_MS),
                            );
                        }
                        // Not at a prompt yet: the next output re-arms.
                    }
                    Phase::Hiding => {
                        // The hook never reported: show what was held back.
                        tracing::info!("cwdsnippet unanswered");
                        let held = pump.give_up();
                        if !held.is_empty()
                            && io.output_tx.send(TermChunk::Data { data: held }).is_err()
                        {
                            break;
                        }
                    }
                    Phase::Done => {}
                }
            }
        }
    }

    if let Some(t) = probe_task {
        t.abort();
    }
    drop(channel);
    // T6 (0.2.0): tear down the forwarding listeners, then drop the jump
    // connection (keeps the tunnel alive for the whole session otherwise).
    for t in &fw_tasks {
        t.abort();
    }
    drop(jump_keepalive);
    match exit_code {
        Some(c) => ExitReason::Clean(c as i32),
        None if user_close => ExitReason::Clean(0),
        None => ExitReason::Error("connection lost".into()),
    }
}

// ============================================================================
// OSC 7 cwd hook (0.6.1): shell detection on its own channel + the pure state
// machine that decides when to type the hook and hides its echo.
// ============================================================================

/// The whole shell probe (channel open + command) must finish within this.
const PROBE_TIMEOUT_MS: u64 = 4_000;
/// Quiet time after the last output before the prompt counts as idle.
const PROMPT_IDLE_MS: u64 = 250;
/// No hook later than this after the shell started.
const HOOK_WINDOW_MS: u64 = 15_000;
/// How long the hook's echo stays hidden if the hook never reports.
const HOOK_GIVEUP_MS: u64 = 3_000;
/// Output kept to judge whether the shell sits at a prompt.
const TAIL_MAX: usize = 4_096;
/// Hidden output beyond this is no snippet echo: give it back.
const HIDDEN_MAX: usize = 64 * 1024;

/// Ask the login shell which shell it is, without touching the terminal.
async fn probe_shell(session: &SshHandle) -> Option<ShellKind> {
    let mut ch = session.channel_open_session().await.ok()?;
    ch.exec(true, probe_line()).await.ok()?;
    let mut out: Vec<u8> = Vec::new();
    while let Some(msg) = ch.wait().await {
        match msg {
            ChannelMsg::Data { data } => {
                out.extend_from_slice(&data);
                if out.len() > HIDDEN_MAX {
                    break;
                }
            }
            ChannelMsg::Failure | ChannelMsg::Eof | ChannelMsg::Close => break,
            _ => {}
        }
    }
    parse_probe_answer(&out)
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Phase {
    /// Waiting for the shell verdict and an idle prompt.
    Waiting,
    /// Hook typed; output is held back until its first OSC 7.
    Hiding,
    /// Finished (hooked, given up or switched off): output passes through.
    Done,
}

/// The OSC 7 parser runs in EVERY phase, also with `follow` off: native OSC 7
/// still flows and the follow toggle is applied in the frontend.
pub(crate) struct CwdPump {
    parser: Osc7Parser,
    phase: Phase,
    shell: Option<ShellKind>,
    tail: Vec<u8>,
    held: Vec<u8>,
}

fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).rposition(|w| w == needle)
}

impl CwdPump {
    pub fn new(follow: bool) -> Self {
        CwdPump {
            parser: Osc7Parser::new(),
            phase: if follow { Phase::Waiting } else { Phase::Done },
            shell: None,
            tail: Vec::new(),
            held: Vec::new(),
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Verdict of the shell probe; None = nothing to hook.
    pub fn set_shell(&mut self, kind: Option<ShellKind>) {
        self.shell = kind;
        if kind.is_none() && self.phase == Phase::Waiting {
            self.phase = Phase::Done;
        }
    }

    /// The user typed before the hook went in: never mix the two, skip it.
    /// Automatic terminal replies (ESC [ ... c/R/n, focus events, OSC/DCS
    /// answers) are not typing.
    pub fn user_input(&mut self, data: &[u8]) {
        if self.phase != Phase::Waiting || data.is_empty() {
            return;
        }
        let reply = match data {
            [0x1b, b'[', .., last] => matches!(last, b'c' | b'R' | b'n' | b'y' | b'I' | b'O'),
            [0x1b, b']' | b'P', ..] => true,
            _ => false,
        };
        if !reply {
            self.phase = Phase::Done;
        }
    }

    /// Feed PTY output; returns (bytes for the terminal, reported cwd).
    pub fn feed(&mut self, data: &[u8]) -> (Vec<u8>, Option<String>) {
        if self.phase != Phase::Hiding {
            if self.phase == Phase::Waiting {
                self.tail.extend_from_slice(data);
                let cut = self.tail.len().saturating_sub(TAIL_MAX);
                self.tail.drain(..cut);
            }
            return (data.to_vec(), self.parser.feed(data));
        }
        for (i, b) in data.iter().enumerate() {
            self.held.push(*b);
            if let Some(path) = self.parser.feed(std::slice::from_ref(b)) {
                // The hook reported: drop its echo and let the shell redraw
                // the prompt over the one already on screen.
                self.phase = Phase::Done;
                self.held.clear();
                let mut out = b"\r\x1b[K".to_vec();
                let rest = &data[i + 1..];
                out.extend_from_slice(rest);
                let later = self.parser.feed(rest);
                return (out, later.or(Some(path)));
            }
        }
        if self.held.len() > HIDDEN_MAX {
            return (self.give_up(), None);
        }
        (Vec::new(), None)
    }

    /// Is the shell sitting at its prompt? bash >= 5.1, zsh and fish switch
    /// bracketed paste on exactly while reading a line; without that signal
    /// the current line must end like a prompt. Full-screen programs: never.
    fn at_prompt(&self) -> bool {
        let t = &self.tail;
        if rfind(t, b"\x1b[?1049h") > rfind(t, b"\x1b[?1049l") {
            return false;
        }
        let on = rfind(t, b"\x1b[?2004h");
        let off = rfind(t, b"\x1b[?2004l");
        if on.is_some() || off.is_some() {
            return on > off;
        }
        let line = t.rsplit(|b| *b == b'\n').next().unwrap_or(b"");
        let text = String::from_utf8_lossy(line);
        // Drop trailing blanks and colour resets (ESC [ ... m).
        let mut s = text.trim_end();
        while let Some(pos) = s.rfind("\x1b[") {
            let seq = &s[pos + 2..];
            let is_sgr = seq.ends_with('m')
                && seq[..seq.len() - 1]
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b == b';');
            if !is_sgr {
                break;
            }
            s = s[..pos].trim_end();
        }
        s.ends_with(['$', '#', '%', '>', '❯', '➜', 'λ'])
    }

    /// The hook line to type now, if everything is ready. At most once: from
    /// here on the output is hidden.
    pub fn take_snippet(&mut self) -> Option<Vec<u8>> {
        if self.phase != Phase::Waiting || !self.at_prompt() {
            return None;
        }
        let s = match self.shell? {
            ShellKind::Bash => bash_snippet(),
            ShellKind::Zsh => zsh_snippet(),
            ShellKind::Fish => fish_snippet(),
        };
        self.phase = Phase::Hiding;
        self.tail = Vec::new();
        Some(s.into_bytes())
    }

    /// Stop trying; returns held-back output so no terminal byte is lost.
    pub fn give_up(&mut self) -> Vec<u8> {
        self.phase = Phase::Done;
        self.tail = Vec::new();
        std::mem::take(&mut self.held)
    }
}

// ============================================================================
// Tests: in-process russh test server + manager-driven scenarios.
// ============================================================================
#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::decode_secret_key;
    use russh::server::{self, Auth, ChannelOpenHandle, Msg, Server, Session, VerifiedPublicKey};
    use russh::{Channel, ChannelId};
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;
    use tokio::sync::oneshot;

    /// Fixed ed25519 key used for both server host key and client key auth.
    const TEST_KEY_PEM: &str = concat!(
        "-----BEGIN OPENSSH PRIVATE KEY-----\n",
        "b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW\n",
        "QyNTUxOQAAACDdsNpsTljcZJZbivzrgkZF2ECSZGcKXurM9URcpQv+bAAAAJBr1qo3a9aq\n",
        "NwAAAAtzc2gtZWQyNTUxOQAAACDdsNpsTljcZJZbivzrgkZF2ECSZGcKXurM9URcpQv+bA\n",
        "AAAEATKLUTs53Z/YTrLP5iW8CA/b5klk/ntleafr4SoDDzzN2w2mxOWNxklluK/OuCRkXY\n",
        "QJJkZwpe6sz1RFylC/5sAAAAC3Rlcm1peC10ZXN0AQI=\n",
        "-----END OPENSSH PRIVATE KEY-----\n"
    );

    #[derive(Clone)]
    struct TestSshServer {
        accept_password: bool,
        accept_key: bool,
        accept_kbd: bool,
        /// T6: server session handle captured at auth success, so tests can
        /// drive -R inbound channels (channel_open_forwarded_tcpip).
        handles: Arc<Mutex<Option<russh::server::Handle>>>,
        /// T5 (0.3.0): the shell channel id, captured at shell_request, so a
        /// test can close it WITHOUT an exit status (simulated connection loss).
        shell_channels: Arc<Mutex<Option<russh::ChannelId>>>,
        /// T6: channel ids bridged by the direct-tcpip override. The generic
        /// data handler must NOT echo those channels — its uppercase reply
        /// would corrupt -L/jump tunnels and race with the bridge.
        tunneled: Arc<Mutex<std::collections::HashSet<russh::ChannelId>>>,
    }

    impl server::Server for TestSshServer {
        type Handler = Self;
        fn new_client(&mut self, _peer: Option<std::net::SocketAddr>) -> Self {
            self.clone()
        }
    }

    impl server::Handler for TestSshServer {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
            if self.accept_password && user == "u" && password == "pw" {
                Ok(Auth::Accept)
            } else {
                Ok(Auth::reject())
            }
        }

        async fn auth_publickey(
            &mut self,
            _user: &str,
            _key: VerifiedPublicKey<'_>,
        ) -> Result<Auth, Self::Error> {
            if self.accept_key {
                Ok(Auth::Accept)
            } else {
                Ok(Auth::reject())
            }
        }

        /// Keyboard-interactive: first call (no response yet) issues a real
        /// prompt ("Password:", echo=false); later calls check the answers
        /// the client sent back. Only accepts when the answer equals "pw".
        async fn auth_keyboard_interactive<'a>(
            &'a mut self,
            _user: &str,
            _submethods: &str,
            response: Option<server::Response<'a>>,
        ) -> Result<Auth, Self::Error> {
            match response {
                None => Ok(Auth::Partial {
                    name: std::borrow::Cow::Borrowed(""),
                    instructions: std::borrow::Cow::Borrowed(""),
                    prompts: vec![(std::borrow::Cow::Borrowed("Password:"), false)].into(),
                }),
                Some(mut resp) => {
                    let mut answers = Vec::new();
                    for ans in resp.by_ref() {
                        answers.push(String::from_utf8_lossy(&ans).into_owned());
                    }
                    if self.accept_kbd && answers.first().map(|s| s == "pw").unwrap_or(false) {
                        Ok(Auth::Accept)
                    } else {
                        Ok(Auth::reject())
                    }
                }
            }
        }

        async fn auth_succeeded(&mut self, session: &mut Session) -> Result<(), Self::Error> {
            // T6: capture the session handle for tests driving -R inbound.
            // NOTE: assign through the guard — Option::as_mut() would skip
            // exactly the None case we need to fill.
            *self.handles.lock().unwrap() = Some(session.handle());
            Ok(())
        }

        /// T6 (0.2.0): accept -R registration requests. The inbound side is
        /// simulated by the test itself via the captured server handle.
        async fn tcpip_forward(
            &mut self,
            _address: &str,
            port: &mut u32,
            _session: &mut Session,
        ) -> Result<bool, Self::Error> {
            let _ = *port; // requested port stands; inbound simulation is external
            Ok(true)
        }

        /// T6 (0.2.0): dial the requested destination and bridge the tunnel,
        /// so -L and jump-host tests can roundtrip real bytes through us.
        async fn channel_open_direct_tcpip(
            &mut self,
            channel: Channel<Msg>,
            host_to_connect: &str,
            port_to_connect: u32,
            _originator_address: &str,
            _originator_port: u32,
            reply: ChannelOpenHandle,
            _session: &mut Session,
        ) -> Result<(), Self::Error> {
            reply.accept().await;
            self.tunneled.lock().unwrap().insert(channel.id());
            if let Ok(tcp) =
                tokio::net::TcpStream::connect((host_to_connect, port_to_connect as u16)).await
            {
                tokio::spawn(async move {
                    super::bridge(channel.into_stream(), tcp).await;
                });
            }
            Ok(())
        }

        async fn channel_open_session(
            &mut self,
            _channel: Channel<Msg>,
            reply: ChannelOpenHandle,
            _session: &mut Session,
        ) -> Result<(), Self::Error> {
            reply.accept().await;
            Ok(())
        }

        async fn shell_request(
            &mut self,
            channel: ChannelId,
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            // T5 (0.3.0): remember the shell channel for connection-loss tests.
            *self.shell_channels.lock().unwrap() = Some(channel);
            session.channel_success(channel)?;
            session.data(channel, b"SSH_OK\n".as_slice())?;
            Ok(())
        }

        async fn data(
            &mut self,
            channel: ChannelId,
            data: &[u8],
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            // T6: channels bridged by the direct-tcpip override carry raw
            // tunnel/jump traffic — leave them alone here.
            if self.tunneled.lock().unwrap().contains(&channel) {
                return Ok(());
            }
            let upper: Vec<u8> = data.iter().map(|b| b.to_ascii_uppercase()).collect();
            session.data(channel, upper)?;
            Ok(())
        }
    }

    /// Start the test server on an ephemeral port; returns the port.
    async fn start_test_server(accept_password: bool, accept_key: bool, accept_kbd: bool) -> u16 {
        start_test_server_ex(accept_password, accept_key, accept_kbd)
            .await
            .0
    }

    /// T6 (0.2.0): like [`start_test_server`] but also returns the shared slot
    /// that receives the server session handle at auth success (for -R tests).
    /// T5 (0.3.0): third element is the shell-channel slot (connection-loss
    /// tests close it without an exit status).
    async fn start_test_server_ex(
        accept_password: bool,
        accept_key: bool,
        accept_kbd: bool,
    ) -> (
        u16,
        Arc<Mutex<Option<russh::server::Handle>>>,
        Arc<Mutex<Option<russh::ChannelId>>>,
    ) {
        let mut config = russh::server::Config::default();
        config.keys = vec![decode_secret_key(TEST_KEY_PEM, None).unwrap()];
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handles: Arc<Mutex<Option<russh::server::Handle>>> = Arc::new(Mutex::new(None));
        let shell_channels: Arc<Mutex<Option<russh::ChannelId>>> = Arc::new(Mutex::new(None));
        let mut srv = TestSshServer {
            accept_password,
            accept_key,
            accept_kbd,
            handles: Arc::clone(&handles),
            shell_channels: Arc::clone(&shell_channels),
            tunneled: Arc::new(Mutex::new(std::collections::HashSet::new())),
        };
        tokio::spawn(async move {
            let running = srv.run_on_socket(Arc::new(config), &listener);
            let _ = running.await;
        });
        (port, handles, shell_channels)
    }

    /// Fingerprint + algorithm of the test key, as the client would report it.
    fn test_key_identity() -> (String, String) {
        let key = decode_secret_key(TEST_KEY_PEM, None).unwrap();
        let pub_key = key.public_key();
        (
            pub_key.algorithm().to_string(),
            pub_key.fingerprint(HashAlg::Sha256).to_string(),
        )
    }

    #[derive(Clone, Default)]
    struct CollectSink(Arc<Mutex<Vec<u8>>>);

    impl crate::backend::ChunkSink for CollectSink {
        fn push(&self, chunk: TermChunk) {
            if let TermChunk::Data { data } = chunk {
                self.0.lock().unwrap().extend_from_slice(&data);
            }
        }
    }

    async fn wait_until(timeout: Duration, pred: impl Fn() -> bool) -> bool {
        let start = std::time::Instant::now();
        while start.elapsed() < timeout {
            if pred() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        pred()
    }

    /// Manager wired for SSH tests. `known` pre-populates known_hosts entries;
    /// `events` receives (host, fingerprint, old_fingerprint) of every
    /// host-key prompt; `auth_events` receives (terminal id, prompt texts) of
    /// every keyboard-interactive challenge.
    struct SshTestEnv {
        mgr: Arc<crate::manager::TerminalManager>,
        sink: CollectSink,
        events: Arc<Mutex<Vec<(String, String, Option<String>)>>>,
        auth_events: Arc<Mutex<Vec<(String, Vec<String>)>>>,
        _dir: tempfile::TempDir,
    }

    fn make_env(
        on_exit: Arc<dyn Fn(uuid::Uuid, ExitReason) + Send + Sync>,
        known: Vec<(String, String, String)>, // (host_label, algorithm, fingerprint)
    ) -> SshTestEnv {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Arc::new(crate::sessions::Store::open(dir.path().to_path_buf()));
        let mut hostkeys = crate::known_hosts::KnownHosts::load(dir.path().join("kh.json"));
        for (host_label, algorithm, fingerprint) in known {
            hostkeys.insert(
                host_label,
                crate::known_hosts::HostKey {
                    algorithm,
                    fingerprint,
                },
            );
        }
        let hostkeys = Arc::new(Mutex::new(hostkeys));
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);
        let auth_events = Arc::new(Mutex::new(Vec::new()));
        let auth_cb = Arc::clone(&auth_events);
        let mgr = Arc::new(crate::manager::TerminalManager::new(
            crate::manager::ManagerEvents {
                on_exit,
                on_hostkey: Arc::new(move |req: crate::manager::HostKeyRequest| {
                    events_cb.lock().unwrap().push((
                        req.host.clone(),
                        req.fingerprint.clone(),
                        req.old_fingerprint.clone(),
                    ));
                }),
                on_auth: Arc::new(move |req: crate::manager::AuthPromptRequest| {
                    auth_cb.lock().unwrap().push((
                        req.id.to_string(),
                        req.prompts.iter().map(|p| p.text.clone()).collect(),
                    ));
                }),
            },
            store,
            hostkeys,
        ));
        SshTestEnv {
            mgr,
            sink: CollectSink::default(),
            events,
            auth_events,
            _dir: dir,
        }
    }

    fn ssh_spec(port: u16, auth: SshAuth) -> SessionSpec {
        SessionSpec::Ssh {
            host: "127.0.0.1".into(),
            port,
            user: "u".into(),
            auth,
            jump: None,
            forwards: Vec::new(),
            agent: false,
        }
    }

    /// T5 (0.3.0): when the ssh connection drops WITHOUT the shell reporting
    /// an exit status, the backend must exit with Error (not Clean(0)) so the
    /// frontend's auto-reconnect gate (reason.kind === 'error') fires. The
    /// server closes the shell channel while the session stays open — exactly
    /// what a killed sshd looks like from the client.
    #[tokio::test]
    async fn ssh_connection_loss_is_error_exit() {
        let (port, handles, shell_channels) = start_test_server_ex(true, true, false).await;
        let (alg, fp) = test_key_identity();
        let (tx, rx) = oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));
        let tx2 = Arc::clone(&tx);
        let on_exit: Arc<dyn Fn(uuid::Uuid, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(t) = tx2.lock().unwrap().take() {
                    let _ = t.send(reason);
                }
            });
        let known = vec![(format!("127.0.0.1:{port}"), alg, fp)];
        let env = make_env(on_exit, known);
        let id = env
            .mgr
            .open(
                ssh_spec(port, SshAuth::Password("pw".into())),
                (24, 80),
                Arc::new(env.sink.clone()),
            )
            .await
            .unwrap();
        let ok = wait_until(Duration::from_secs(15), || {
            env.sink
                .0
                .lock()
                .unwrap()
                .windows(7)
                .any(|w| w == b"SSH_OK\n")
        })
        .await;
        assert!(ok, "expected SSH_OK banner");

        // Wait until the shell channel and the server handle are captured,
        // then close the channel WITHOUT an exit status (connection loss).
        let ready = wait_until(Duration::from_secs(10), || {
            shell_channels.lock().unwrap().is_some() && handles.lock().unwrap().is_some()
        })
        .await;
        assert!(ready, "shell channel or server handle not captured");
        let ch = shell_channels.lock().unwrap().unwrap();
        let handle = handles.lock().unwrap().clone().unwrap();
        handle
            .close(ch)
            .await
            .expect("server-side channel close failed");

        let reason = tokio::time::timeout(Duration::from_secs(15), rx)
            .await
            .expect("exit never reported")
            .expect("on_exit never fired");
        assert!(
            matches!(reason, ExitReason::Error(_)),
            "connection loss must be ExitReason::Error, got {reason:?}"
        );
        env.mgr.close(id);
    }

    #[tokio::test]
    async fn ssh_echo_roundtrip() {
        let port = start_test_server(true, true, false).await;
        let (alg, fp) = test_key_identity();
        let (tx, rx) = oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));
        let tx2 = Arc::clone(&tx);
        let on_exit: Arc<dyn Fn(uuid::Uuid, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(t) = tx2.lock().unwrap().take() {
                    let _ = t.send(reason);
                }
            });
        let known = vec![(format!("127.0.0.1:{port}"), alg, fp)];
        let env = make_env(on_exit, known);
        let id = env
            .mgr
            .open(
                ssh_spec(port, SshAuth::Password("pw".into())),
                (24, 80),
                Arc::new(env.sink.clone()),
            )
            .await
            .unwrap();
        let got_ok = wait_until(Duration::from_secs(15), || {
            env.sink
                .0
                .lock()
                .unwrap()
                .windows(7)
                .any(|w| w == b"SSH_OK\n")
        })
        .await;
        assert!(got_ok, "expected SSH_OK banner");
        env.mgr.write(id, b"ping").unwrap();
        let got_echo = wait_until(Duration::from_secs(15), || {
            env.sink.0.lock().unwrap().windows(4).any(|w| w == b"PING")
        })
        .await;
        assert!(got_echo, "expected PING echo");
        env.mgr.close(id);
        let reason = tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .expect("exit timed out")
            .expect("exit send failed");
        assert!(matches!(
            reason,
            ExitReason::Clean(_) | ExitReason::Error(_)
        ));
        assert_eq!(env.mgr.count(), 0);
    }

    #[tokio::test]
    async fn ssh_unreachable_fails_fast() {
        // Bind then drop: the port is closed.
        let port = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().port()
        };
        let (tx, rx) = oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));
        let tx2 = Arc::clone(&tx);
        let on_exit: Arc<dyn Fn(uuid::Uuid, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(t) = tx2.lock().unwrap().take() {
                    let _ = t.send(reason);
                }
            });
        let env = make_env(on_exit, vec![]);
        let _id = env
            .mgr
            .open(
                ssh_spec(port, SshAuth::Password("pw".into())),
                (24, 80),
                Arc::new(env.sink.clone()),
            )
            .await
            .unwrap();
        let reason = tokio::time::timeout(Duration::from_secs(12), rx)
            .await
            .expect("unreachable host did not fail within 12s")
            .expect("exit send failed");
        match reason {
            ExitReason::Error(msg) => assert!(
                msg.contains("ssh connect") || msg.contains("timed out"),
                "unexpected error text: {msg}"
            ),
            other => panic!("expected Error, got {other:?}"),
        }
        assert_eq!(env.mgr.count(), 0);
    }

    #[tokio::test]
    async fn ssh_key_auth() {
        let port = start_test_server(true, true, false).await;
        let (alg, fp) = test_key_identity();
        let dir = tempfile::TempDir::new().unwrap();
        let key_path = dir.path().join("id_ed25519");
        std::fs::write(&key_path, TEST_KEY_PEM).unwrap();
        let (tx, rx) = oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));
        let tx2 = Arc::clone(&tx);
        let on_exit: Arc<dyn Fn(uuid::Uuid, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(t) = tx2.lock().unwrap().take() {
                    let _ = t.send(reason);
                }
            });
        let known = vec![(format!("127.0.0.1:{port}"), alg, fp)];
        let env = make_env(on_exit, known);
        let id = env
            .mgr
            .open(
                ssh_spec(
                    port,
                    SshAuth::Key {
                        path: key_path.to_string_lossy().into_owned(),
                        passphrase: None,
                    },
                ),
                (24, 80),
                Arc::new(env.sink.clone()),
            )
            .await
            .unwrap();
        let got_ok = wait_until(Duration::from_secs(15), || {
            env.sink
                .0
                .lock()
                .unwrap()
                .windows(7)
                .any(|w| w == b"SSH_OK\n")
        })
        .await;
        assert!(got_ok, "expected SSH_OK with key auth");
        env.mgr.close(id);
        let _ = tokio::time::timeout(Duration::from_secs(10), rx).await;
        assert_eq!(env.mgr.count(), 0);
    }

    #[tokio::test]
    async fn host_key_reject_aborts() {
        let port = start_test_server(true, true, false).await;
        let (tx, _rx) = oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));
        let tx2 = Arc::clone(&tx);
        let on_exit: Arc<dyn Fn(uuid::Uuid, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(t) = tx2.lock().unwrap().take() {
                    let _ = t.send(reason);
                }
            });
        // Empty known_hosts: the pump will emit a host-key-request event.
        let env = make_env(on_exit, vec![]);
        let counter = Arc::new(AtomicUsize::new(0));

        // --- reject path ---
        let id1 = env
            .mgr
            .open(
                ssh_spec(port, SshAuth::Password("pw".into())),
                (24, 80),
                Arc::new(env.sink.clone()),
            )
            .await
            .unwrap();
        let asked = wait_until(Duration::from_secs(15), || {
            !env.events.lock().unwrap().is_empty()
        })
        .await;
        assert!(asked, "expected a host-key-request event");
        let (host, fp, _) = env.events.lock().unwrap()[0].clone();
        env.mgr.resolve_host_key(&fp, false);
        // Exit must arrive with a "host key" error. We reused the single-shot
        // recorder; instead observe via count dropping to 0.
        let gone = wait_until(Duration::from_secs(15), || env.mgr.count() == 0).await;
        assert!(gone, "rejected connection should exit");
        assert!(!host.is_empty() && !fp.is_empty());
        let _ = id1;

        // --- accept path: second connection, accept the prompt ---
        let counter2 = Arc::clone(&counter);
        let id2 = env
            .mgr
            .open(
                ssh_spec(port, SshAuth::Password("pw".into())),
                (24, 80),
                Arc::new(env.sink.clone()),
            )
            .await
            .unwrap();
        let asked2 = wait_until(Duration::from_secs(15), || {
            env.events.lock().unwrap().len() >= 2
        })
        .await;
        assert!(asked2, "expected second host-key-request event");
        let (_, fp2, _) = env.events.lock().unwrap()[1].clone();
        env.mgr.resolve_host_key(&fp2, true);
        let got_ok = wait_until(Duration::from_secs(15), || {
            env.sink
                .0
                .lock()
                .unwrap()
                .windows(7)
                .any(|w| w == b"SSH_OK\n")
        })
        .await;
        assert!(got_ok, "accepted connection should proceed");
        counter2.store(0, Ordering::SeqCst);
        env.mgr.close(id2);
        let gone2 = wait_until(Duration::from_secs(15), || env.mgr.count() == 0).await;
        assert!(gone2);
    }

    /// I3 regression: keyboard-interactive challenges must reach the user
    /// with their real prompt text, and the answers supplied through
    /// resolve_auth_prompt must be sent back to the server. Pre-fix every
    /// prompt was answered with an empty string, so the checking server
    /// rejected and the session died before any output arrived.
    #[tokio::test]
    async fn ssh_keyboard_interactive_prompts_reach_user() {
        let port = start_test_server(false, false, true).await;
        let (alg, fp) = test_key_identity();
        let known = vec![(format!("127.0.0.1:{port}"), alg, fp)];
        let (tx, rx) = oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));
        let tx2 = Arc::clone(&tx);
        let on_exit: Arc<dyn Fn(uuid::Uuid, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(t) = tx2.lock().unwrap().take() {
                    let _ = t.send(reason);
                }
            });
        let env = make_env(on_exit, known);
        let id = env
            .mgr
            .open(
                ssh_spec(port, SshAuth::Interactive),
                (24, 80),
                Arc::new(env.sink.clone()),
            )
            .await
            .unwrap();

        // The challenge must surface with its real prompt text.
        let asked = wait_until(Duration::from_secs(15), || {
            !env.auth_events.lock().unwrap().is_empty()
        })
        .await;
        assert!(asked, "expected a keyboard-interactive event");
        let (_, prompts) = env.auth_events.lock().unwrap()[0].clone();
        assert!(
            prompts.iter().any(|p| p.contains("Password")),
            "prompt text must reach the UI, got {:?}",
            prompts
        );

        // Answer with the correct password; the session must proceed.
        env.mgr.resolve_auth_prompt(id, vec!["pw".to_string()]);
        let got_ok = wait_until(Duration::from_secs(15), || {
            env.sink
                .0
                .lock()
                .unwrap()
                .windows(7)
                .any(|w| w == b"SSH_OK\n")
        })
        .await;
        assert!(got_ok, "answered challenge should authenticate");
        env.mgr.close(id);
        let reason = tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .expect("exit timed out")
            .expect("exit send failed");
        assert!(matches!(
            reason,
            ExitReason::Clean(_) | ExitReason::Error(_)
        ));
        assert_eq!(env.mgr.count(), 0);
    }

    /// Host certificate for TEST_KEY_PEM: signed by a throwaway ed25519 CA,
    /// principal 127.0.0.1, valid 2020-01-01 .. 2099-01-01. Lets the test
    /// server present a certificate instead of a bare key.
    const TEST_CERT_PUB: &str = concat!(
        "ssh-ed25519-cert-v01@openssh.com AAAAIHNzaC1lZDI1NTE5LWNlcnQtdjAxQG9wZW5zc2guY29tAAAAICu",
        "zSWEgO0V9bjdfqE5RlDBRxqubn3GAyhfId9hymTN9AAAAIN2w2mxOWNxklluK/OuCRkXYQJJkZwpe6sz1RFylC/5",
        "sAAAAAAAAAAAAAAACAAAAE3Rlcm1peC10ZXN0LWhvc3RrZXkAAAANAAAACTEyNy4wLjAuMQAAAABeC9LwAAAAAPK",
        "lFXAAAAAAAAAAAAAAAAAAAAAzAAAAC3NzaC1lZDI1NTE5AAAAIKJcO4cfGpFEN8pogJq7K45v1iV2L4WkcWzKb2n",
        "0l5DqAAAAUwAAAAtzc2gtZWQyNTUxOQAAAEA1HM2WPyaKcTSUJaPYo6jOdC1NRCfgxucOdSZzP8y5gHSTkQfbkQD",
        "vdUafdxjed8CmkNE/gbM9NEQ08gb4xJwK termix-test"
    );

    /// Start a test server that additionally presents TEST_CERT_PUB as its
    /// host certificate. Returns the port.
    async fn start_test_server_with_cert() -> u16 {
        let mut config = russh::server::Config::default();
        config.keys = vec![decode_secret_key(TEST_KEY_PEM, None).unwrap()];
        config.certificates = vec![russh::keys::Certificate::from_openssh(TEST_CERT_PUB).unwrap()];
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut srv = TestSshServer {
            accept_password: true,
            accept_key: true,
            accept_kbd: false,
            handles: Arc::new(Mutex::new(None)),
            shell_channels: Arc::new(Mutex::new(None)),
            tunneled: Arc::new(Mutex::new(std::collections::HashSet::new())),
        };
        tokio::spawn(async move {
            let running = srv.run_on_socket(Arc::new(config), &listener);
            let _ = running.await;
        });
        port
    }

    /// F4 regression: a server that presents a host certificate must be
    /// rejected with a message mentioning "certificate", not silently
    /// accepted without verification. Pre-fix the certificate branch returned
    /// Ok(true) and the session proceeded to SSH_OK.
    #[tokio::test]
    async fn ssh_certificate_rejected_with_message() {
        let port = start_test_server_with_cert().await;
        // Pre-populate the bare key so the gate would accept it if a bare key
        // arrives; only a presented certificate can fail this test.
        let (alg, fp) = test_key_identity();
        let known = vec![(format!("127.0.0.1:{port}"), alg, fp)];
        let (tx, rx) = oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));
        let tx2 = Arc::clone(&tx);
        let on_exit: Arc<dyn Fn(uuid::Uuid, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(t) = tx2.lock().unwrap().take() {
                    let _ = t.send(reason);
                }
            });
        let env = make_env(on_exit, known);
        let _id = env
            .mgr
            .open(
                ssh_spec(port, SshAuth::Password("pw".into())),
                (24, 80),
                Arc::new(env.sink.clone()),
            )
            .await
            .unwrap();
        let reason = tokio::time::timeout(Duration::from_secs(15), rx)
            .await
            .expect("certificate rejection did not finish within 15s")
            .expect("exit send failed");
        match reason {
            ExitReason::Error(msg) => assert!(
                msg.to_lowercase().contains("certificate"),
                "error must mention certificate, got: {msg}"
            ),
            other => panic!("expected Error, got {other:?}"),
        }
        assert_eq!(env.mgr.count(), 0);
    }

    /// F5 regression: a CHANGED stored key must surface the old fingerprint
    /// alongside the new one so the UI can warn the user; a genuinely unknown
    /// host must report None. Pre-fix HostKeyRequest carried no old
    /// fingerprint, so the UI could not distinguish the two cases.
    #[tokio::test]
    async fn changed_host_key_reports_old_fingerprint() {
        let port = start_test_server(true, true, false).await;
        let (alg, fp) = test_key_identity();
        let old_fp = "SHA256:OlDkEyChAnGeD000000000000000000000000001".to_string();

        // --- changed: known_hosts holds a DIFFERENT fingerprint ---
        let (tx, _rx) = oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));
        let tx2 = Arc::clone(&tx);
        let on_exit: Arc<dyn Fn(uuid::Uuid, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(t) = tx2.lock().unwrap().take() {
                    let _ = t.send(reason);
                }
            });
        let env = make_env(
            on_exit,
            vec![(format!("127.0.0.1:{port}"), alg, old_fp.clone())],
        );
        let _id = env
            .mgr
            .open(
                ssh_spec(port, SshAuth::Password("pw".into())),
                (24, 80),
                Arc::new(env.sink.clone()),
            )
            .await
            .unwrap();
        let asked = wait_until(Duration::from_secs(15), || {
            !env.events.lock().unwrap().is_empty()
        })
        .await;
        assert!(asked, "expected a host-key-request event");
        let (_, new_fp, old) = env.events.lock().unwrap()[0].clone();
        assert_eq!(
            old.as_deref(),
            Some(old_fp.as_str()),
            "changed key must report the old fingerprint"
        );
        assert_eq!(new_fp, fp);
        env.mgr.resolve_host_key(&new_fp, false);
        let gone = wait_until(Duration::from_secs(15), || env.mgr.count() == 0).await;
        assert!(gone, "rejected connection should exit");

        // --- unknown: empty known_hosts must report NO old fingerprint ---
        let (tx, _rx) = oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));
        let tx2 = Arc::clone(&tx);
        let on_exit2: Arc<dyn Fn(uuid::Uuid, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(t) = tx2.lock().unwrap().take() {
                    let _ = t.send(reason);
                }
            });
        let env2 = make_env(on_exit2, vec![]);
        let _id2 = env2
            .mgr
            .open(
                ssh_spec(port, SshAuth::Password("pw".into())),
                (24, 80),
                Arc::new(env2.sink.clone()),
            )
            .await
            .unwrap();
        let asked2 = wait_until(Duration::from_secs(15), || {
            !env2.events.lock().unwrap().is_empty()
        })
        .await;
        assert!(
            asked2,
            "expected a host-key-request event for the unknown host"
        );
        let (_, _, old2) = env2.events.lock().unwrap()[0].clone();
        assert!(
            old2.is_none(),
            "unknown host must report no old fingerprint, got {:?}",
            old2
        );
        env2.mgr.resolve_host_key(&fp, false);
        let gone2 = wait_until(Duration::from_secs(15), || env2.mgr.count() == 0).await;
        assert!(gone2, "rejected connection should exit");
    }

    // ============================================================================
    // T6 (0.2.0): auth choice, ssh-agent, jump hosts, -L/-R/-D forwardings
    // ============================================================================

    /// Manager + exit-channel wiring shared by the T6 roundtrip tests.
    fn test_exit() -> (
        oneshot::Receiver<ExitReason>,
        Arc<dyn Fn(uuid::Uuid, ExitReason) + Send + Sync>,
    ) {
        let (tx, rx) = oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));
        let tx2 = Arc::clone(&tx);
        let on_exit: Arc<dyn Fn(uuid::Uuid, ExitReason) + Send + Sync> =
            Arc::new(move |_id, reason| {
                if let Some(t) = tx2.lock().unwrap().take() {
                    let _ = t.send(reason);
                }
            });
        (rx, on_exit)
    }

    fn ssh_spec_ext(
        port: u16,
        auth: SshAuth,
        jump: Option<JumpSpec>,
        forwards: Vec<Forward>,
        agent: bool,
    ) -> SessionSpec {
        SessionSpec::Ssh {
            host: "127.0.0.1".into(),
            port,
            user: "u".into(),
            auth,
            jump,
            forwards,
            agent,
        }
    }

    /// Tiny TCP echo server on an ephemeral port; returns the port.
    async fn start_echo_server() -> u16 {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    loop {
                        match tokio::time::timeout(Duration::from_secs(30), s.read(&mut buf)).await
                        {
                            Ok(Ok(0)) | Err(_) => break,
                            Ok(Ok(n)) => {
                                if s.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                            Ok(Err(_)) => break,
                        }
                    }
                });
            }
        });
        port
    }

    /// A free local port (bind :0, then drop the listener).
    /// A port for a forward under test. Tests run in parallel and take their
    /// own ports with `bind(:0)`, so a port found that way and released could
    /// be handed to another test before it is used. These come from below the
    /// range the OS picks from, and no two calls get the same one.
    async fn free_port() -> u16 {
        use std::sync::atomic::{AtomicU16, Ordering};
        static NEXT: AtomicU16 = AtomicU16::new(0);
        let start = (std::process::id() % 10_000) as u16;
        for _ in 0..10_000 {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let port = 20_000 + (start + n % 10_000) % 10_000;
            if tokio::net::TcpListener::bind(("127.0.0.1", port))
                .await
                .is_ok()
            {
                return port;
            }
        }
        panic!("no free port between 20000 and 29999");
    }

    #[test]
    fn auth_choice_matrix() {
        // agent off ⇒ explicit path, silently.
        assert_eq!(
            auth_choice(false, &SshAuth::Interactive, true),
            (AuthChoice::Explicit, false)
        );
        assert_eq!(
            auth_choice(false, &SshAuth::Password("pw".into()), false),
            (AuthChoice::Explicit, false)
        );
        // agent on + interactive + reachable agent ⇒ agent auth.
        assert_eq!(
            auth_choice(true, &SshAuth::Interactive, true),
            (AuthChoice::Agent, false)
        );
        // agent on + interactive, no agent ⇒ explicit + warning.
        assert_eq!(
            auth_choice(true, &SshAuth::Interactive, false),
            (AuthChoice::Explicit, true)
        );
        // agent on + explicit credential ⇒ explicit wins (T6 ruling).
        let key = SshAuth::Key {
            path: "/k".into(),
            passphrase: None,
        };
        assert_eq!(auth_choice(true, &key, true), (AuthChoice::Explicit, false));
    }

    #[test]
    fn agent_socket_detection() {
        let dir = tempfile::TempDir::new().unwrap();
        let p = dir.path().join("agent.sock");
        std::fs::write(&p, b"x").unwrap();
        assert_eq!(agent_socket_from(None), None);
        assert_eq!(agent_socket_from(Some("")), None);
        assert_eq!(agent_socket_from(Some("/definitely/not/here")), None);
        assert_eq!(agent_socket_from(Some(p.to_str().unwrap())), Some(p));
    }

    #[tokio::test]
    async fn ssh_local_forward_roundtrip() {
        // -L: bytes written to the local bind port must reach the destination
        // (the echo server) through a direct-tcpip tunnel and come back.
        let echo_port = start_echo_server().await;
        let server_port = start_test_server(true, true, false).await;
        let bind_port = free_port().await;
        let (rx, on_exit) = test_exit();
        let (alg, fp) = test_key_identity();
        let known = vec![(format!("127.0.0.1:{server_port}"), alg, fp)];
        let env = make_env(on_exit, known);
        let spec = ssh_spec_ext(
            server_port,
            SshAuth::Password("pw".into()),
            None,
            vec![Forward::Local {
                bind_port,
                dest_host: "127.0.0.1".into(),
                dest_port: echo_port,
            }],
            false,
        );
        let id = env
            .mgr
            .open(spec, (24, 80), Arc::new(env.sink.clone()))
            .await
            .unwrap();
        let ok = wait_until(Duration::from_secs(15), || {
            env.sink
                .0
                .lock()
                .unwrap()
                .windows(7)
                .any(|w| w == b"SSH_OK\n")
        })
        .await;
        assert!(ok, "expected SSH_OK banner");

        let mut tcp = tokio::time::timeout(
            Duration::from_secs(10),
            tokio::net::TcpStream::connect(("127.0.0.1", bind_port)),
        )
        .await
        .expect("tunnel connect timed out")
        .unwrap();
        tcp.write_all(b"tunnel-me").await.unwrap();
        let mut buf = [0u8; 9];
        tokio::time::timeout(Duration::from_secs(10), tcp.read_exact(&mut buf))
            .await
            .expect("tunnel echo timed out")
            .unwrap();
        assert_eq!(&buf, b"tunnel-me");

        env.mgr.close(id);
        let _ = tokio::time::timeout(Duration::from_secs(10), rx).await;
    }

    #[tokio::test]
    async fn ssh_remote_forward_roundtrip() {
        // -R: after registering the forwarding, an inbound connection (here:
        // the server opening a forwarded-tcpip channel on the registered port)
        // must be mapped by the client to the destination and bridged.
        let echo_port = start_echo_server().await;
        let (server_port, handles, _shell) = start_test_server_ex(true, true, false).await;
        let bind_port = free_port().await;
        let (rx, on_exit) = test_exit();
        let (alg, fp) = test_key_identity();
        let known = vec![(format!("127.0.0.1:{server_port}"), alg, fp)];
        let env = make_env(on_exit, known);
        let spec = ssh_spec_ext(
            server_port,
            SshAuth::Password("pw".into()),
            None,
            vec![Forward::Remote {
                bind_port,
                dest_host: "127.0.0.1".into(),
                dest_port: echo_port,
            }],
            false,
        );
        let id = env
            .mgr
            .open(spec, (24, 80), Arc::new(env.sink.clone()))
            .await
            .unwrap();
        let ok = wait_until(Duration::from_secs(15), || {
            env.sink
                .0
                .lock()
                .unwrap()
                .windows(7)
                .any(|w| w == b"SSH_OK\n")
        })
        .await;
        assert!(ok, "expected SSH_OK banner");

        // Grab the server session handle (captured at auth success) and push
        // a forwarded-tcpip channel on the registered port — this simulates a
        // client connecting to the server-side listen port.
        let got_handle = wait_until(Duration::from_secs(10), || {
            handles.lock().unwrap().is_some()
        })
        .await;
        assert!(got_handle, "server handle was not captured");
        let handle = handles.lock().unwrap().clone().unwrap();
        let ch = handle
            .channel_open_forwarded_tcpip("127.0.0.1", bind_port as u32, "127.0.0.1", 1234)
            .await
            .unwrap();
        ch.data_bytes(b"ping".to_vec()).await.unwrap();
        let mut stream = ch.into_stream();
        let mut buf = [0u8; 4];
        tokio::time::timeout(Duration::from_secs(10), stream.read_exact(&mut buf))
            .await
            .expect("remote forward echo timed out")
            .unwrap();
        // The echo server answers verbatim (no case transform on this path).
        assert_eq!(&buf, b"ping");

        env.mgr.close(id);
        let _ = tokio::time::timeout(Duration::from_secs(10), rx).await;
    }

    #[tokio::test]
    async fn ssh_jump_roundtrip() {
        // Jump: the inner session rides a direct-tcpip channel on the jump
        // connection. Jump user/auth omitted ⇒ reuse the target's.
        let target_port = start_test_server(true, true, false).await;
        let jump_port = start_test_server(true, true, false).await;
        let (rx, on_exit) = test_exit();
        let (alg, fp) = test_key_identity();
        let known = vec![
            (format!("127.0.0.1:{jump_port}"), alg.clone(), fp.clone()),
            (format!("127.0.0.1:{target_port}"), alg, fp),
        ];
        let env = make_env(on_exit, known);
        let spec = ssh_spec_ext(
            target_port,
            SshAuth::Password("pw".into()),
            Some(JumpSpec {
                host: "127.0.0.1".into(),
                port: jump_port,
                user: None,
                auth: None,
            }),
            Vec::new(),
            false,
        );
        let id = env
            .mgr
            .open(spec, (24, 80), Arc::new(env.sink.clone()))
            .await
            .unwrap();
        let ok = wait_until(Duration::from_secs(20), || {
            env.sink
                .0
                .lock()
                .unwrap()
                .windows(7)
                .any(|w| w == b"SSH_OK\n")
        })
        .await;
        assert!(ok, "expected SSH_OK through the jump tunnel");
        env.mgr.write(id, b"ping").unwrap();
        let echo = wait_until(Duration::from_secs(15), || {
            env.sink.0.lock().unwrap().windows(4).any(|w| w == b"PING")
        })
        .await;
        assert!(echo, "expected PING echo through the jump tunnel");
        env.mgr.close(id);
        let _ = tokio::time::timeout(Duration::from_secs(10), rx).await;
    }

    #[tokio::test]
    async fn ssh_dynamic_forward_socks_roundtrip() {
        // -D: a SOCKS5 CONNECT through the proxy must be dialled by the server
        // side (echo server) and the tunnel bridged both ways.
        let echo_port = start_echo_server().await;
        let server_port = start_test_server(true, true, false).await;
        let bind_port = free_port().await;
        let (rx, on_exit) = test_exit();
        let (alg, fp) = test_key_identity();
        let known = vec![(format!("127.0.0.1:{server_port}"), alg, fp)];
        let env = make_env(on_exit, known);
        let spec = ssh_spec_ext(
            server_port,
            SshAuth::Password("pw".into()),
            None,
            vec![Forward::Dynamic { bind_port }],
            false,
        );
        let id = env
            .mgr
            .open(spec, (24, 80), Arc::new(env.sink.clone()))
            .await
            .unwrap();
        let ok = wait_until(Duration::from_secs(15), || {
            env.sink
                .0
                .lock()
                .unwrap()
                .windows(7)
                .any(|w| w == b"SSH_OK\n")
        })
        .await;
        assert!(ok, "expected SSH_OK banner");

        // Hand-rolled SOCKS5 CONNECT to 127.0.0.1:echo_port.
        let mut tcp = tokio::time::timeout(
            Duration::from_secs(10),
            tokio::net::TcpStream::connect(("127.0.0.1", bind_port)),
        )
        .await
        .expect("socks connect timed out")
        .unwrap();
        tcp.write_all(&[5, 1, 0]).await.unwrap(); // greeting: no auth
        let mut ga = [0u8; 2];
        tokio::time::timeout(Duration::from_secs(10), tcp.read_exact(&mut ga))
            .await
            .expect("socks greeting timed out")
            .unwrap();
        assert_eq!(ga, [5, 0]);
        tcp.write_all(&[5, 1, 0, 1, 127, 0, 0, 1]).await.unwrap(); // CONNECT ipv4
        tcp.write_all(&(echo_port as u16).to_be_bytes())
            .await
            .unwrap();
        let mut rep = [0u8; 10];
        tokio::time::timeout(Duration::from_secs(10), tcp.read_exact(&mut rep))
            .await
            .expect("socks reply timed out")
            .unwrap();
        assert_eq!(rep[0], 5);
        assert_eq!(rep[1], 0, "socks connect should succeed, got {:?}", rep);
        tcp.write_all(b"via-dynamic").await.unwrap();
        let mut buf = [0u8; 11];
        tokio::time::timeout(Duration::from_secs(10), tcp.read_exact(&mut buf))
            .await
            .expect("dynamic echo timed out")
            .unwrap();
        assert_eq!(&buf, b"via-dynamic");

        env.mgr.close(id);
        let _ = tokio::time::timeout(Duration::from_secs(10), rx).await;
    }

    #[tokio::test]
    async fn ssh_agent_auth_roundtrip() {
        // Real ssh-agent + ssh-add: agent auth must succeed against the
        // accept-key test server. Skipped when ssh-agent is unavailable.
        let out = match tokio::process::Command::new("ssh-agent").output().await {
            Ok(o) => o,
            Err(_) => return, // no ssh-agent on this machine
        };
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let sock = stdout
            .lines()
            .find_map(|l| l.strip_prefix("SSH_AUTH_SOCK="))
            .and_then(|l| l.split(';').next())
            .map(|s| s.to_string());
        let Some(sock) = sock else {
            return; // unexpected output; treat as unavailable
        };
        let pid = stdout
            .lines()
            .find_map(|l| l.strip_prefix("SSH_AGENT_PID="))
            .and_then(|l| l.split(';').next())
            .and_then(|s| s.trim().parse::<u32>().ok());

        std::env::set_var("SSH_AUTH_SOCK", &sock);
        let dir = tempfile::TempDir::new().unwrap();
        let key_path = dir.path().join("id_test");
        std::fs::write(&key_path, TEST_KEY_PEM).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let add = tokio::process::Command::new("ssh-add")
            .arg(&key_path)
            .output()
            .await
            .expect("ssh-add spawn failed");
        assert!(
            add.status.success(),
            "ssh-add failed: {}",
            String::from_utf8_lossy(&add.stderr)
        );

        let server_port = start_test_server(true, true, false).await;
        let (rx, on_exit) = test_exit();
        let (alg, fp) = test_key_identity();
        let known = vec![(format!("127.0.0.1:{server_port}"), alg, fp)];
        let env = make_env(on_exit, known);
        let spec = ssh_spec_ext(server_port, SshAuth::Interactive, None, Vec::new(), true);
        let id = env
            .mgr
            .open(spec, (24, 80), Arc::new(env.sink.clone()))
            .await
            .unwrap();
        let ok = wait_until(Duration::from_secs(15), || {
            env.sink
                .0
                .lock()
                .unwrap()
                .windows(7)
                .any(|w| w == b"SSH_OK\n")
        })
        .await;
        assert!(ok, "agent auth should succeed against an accept-key server");

        env.mgr.close(id);
        let _ = tokio::time::timeout(Duration::from_secs(10), rx).await;
        if let Some(pid) = pid {
            let _ = tokio::process::Command::new("kill")
                .arg(pid.to_string())
                .output()
                .await;
        }
    }

    // ---- CwdPump unit tests (pure logic, no PTY) ---------------------------

    const PROMPT: &[u8] = b"\x1b[?2004hfork@tuf:~$ ";

    #[test]
    fn pump_hides_the_hook_echo_and_redraws_the_prompt() {
        let mut p = CwdPump::new(true);
        assert_eq!(p.feed(b"Welcome\r\n").0, b"Welcome\r\n".to_vec());
        // The prompt shows at once: nothing is held while waiting.
        assert_eq!(p.feed(PROMPT).0, PROMPT.to_vec());
        assert!(p.take_snippet().is_none(), "no verdict yet");
        p.set_shell(Some(ShellKind::Bash));
        let snip = p.take_snippet().expect("idle prompt + verdict");
        assert_eq!(p.phase(), Phase::Hiding);
        // Echo (wrapped by readline, split over reads): invisible.
        assert!(p.feed(&snip[..40]).0.is_empty());
        assert!(p.feed(b" \r").0.is_empty());
        assert!(p.feed(&snip[40..]).0.is_empty());
        let mut last = b"\x1b[?2004l\r\x1b]7;file://localhost/home/a%20b\x07".to_vec();
        last.extend_from_slice(PROMPT);
        let (fwd, cwd) = p.feed(&last);
        assert_eq!(cwd.as_deref(), Some("/home/a b"));
        let mut want = b"\r\x1b[K".to_vec();
        want.extend_from_slice(PROMPT);
        assert_eq!(fwd, want);
        assert_eq!(p.phase(), Phase::Done);
        assert!(p.take_snippet().is_none(), "at most once");
        // Later cds still report, bytes pass through.
        let seq = b"\x1b]7;file://localhost/tmp\x07";
        assert_eq!(p.feed(seq), (seq.to_vec(), Some("/tmp".into())));
    }

    #[test]
    fn pump_never_types_without_a_known_shell() {
        let mut p = CwdPump::new(true);
        p.feed(b"[admin@MikroTik] > ");
        p.set_shell(None);
        assert_eq!(p.phase(), Phase::Done);
        assert!(p.take_snippet().is_none());
    }

    #[test]
    fn pump_waits_for_a_real_prompt() {
        let ready = |out: &[u8]| {
            let mut p = CwdPump::new(true);
            p.set_shell(Some(ShellKind::Bash));
            p.feed(out);
            p.take_snippet().is_some()
        };
        assert!(
            ready(b"motd\r\nroot@old:~# "),
            "old bash without bracketed paste"
        );
        assert!(ready(b"\x1b[32mhost\x1b[0m $ \x1b[0m"), "coloured prompt");
        assert!(!ready(b"Continue? [y/N] "), "a question is not a prompt");
        assert!(!ready(b"loading modules...\r\n"));
        assert!(
            !ready(b"\x1b[?2004h$ \x1b[?2004l\r\n"),
            "a command is running"
        );
        assert!(!ready(b"\x1b[?1049h\x1b[?2004h$ "), "full-screen program");
    }

    #[test]
    fn pump_skips_the_hook_once_the_user_types() {
        let mut p = CwdPump::new(true);
        p.set_shell(Some(ShellKind::Bash));
        p.feed(PROMPT);
        p.user_input(b"\x1b[?1;2c"); // automatic terminal reply
        assert_eq!(p.phase(), Phase::Waiting);
        p.user_input(b"l");
        assert!(p.take_snippet().is_none());
        assert_eq!(p.phase(), Phase::Done);
    }

    #[test]
    fn pump_give_up_returns_hidden_output() {
        let mut p = CwdPump::new(true);
        p.set_shell(Some(ShellKind::Bash));
        p.feed(PROMPT);
        p.take_snippet().unwrap();
        assert!(p.feed(b"bash: syntax error\r\n").0.is_empty());
        assert_eq!(p.give_up(), b"bash: syntax error\r\n".to_vec());
        assert_eq!(p.feed(b"rest").0, b"rest".to_vec());
    }

    #[test]
    fn pump_follow_off_passes_through_and_still_parses() {
        let mut p = CwdPump::new(false);
        p.set_shell(Some(ShellKind::Bash));
        assert_eq!(p.feed(PROMPT).0, PROMPT.to_vec());
        assert!(p.take_snippet().is_none());
        assert_eq!(
            p.feed(b"\x1b]7;file://localhost/tmp\x07").1.as_deref(),
            Some("/tmp")
        );
    }
}
