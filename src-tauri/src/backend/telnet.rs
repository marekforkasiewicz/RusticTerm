//! Telnet backend: RFC 854 minimal negotiation over a raw TCP stream.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::Duration;

use crate::backend::{BackendIo, ExitReason};
use crate::sessions::SessionSpec;

// RFC 854 commands.
const IAC: u8 = 255;
const DONT: u8 = 254;
const DO: u8 = 253;
const WONT: u8 = 252;
const WILL: u8 = 251;
const SB: u8 = 250;
const SE: u8 = 240;

// Option codes we are willing to negotiate (RFC 855 ECHO, RFC 858 SGA,
// RFC 1091 TTYPE, RFC 1073 NAWS/TSPEED, RFC 1372 LFLOW).
const OPT_ECHO: u8 = 1;
const OPT_SGA: u8 = 3;
const OPT_TTYPE: u8 = 24;
const OPT_NAWS: u8 = 31;
const OPT_TSPEED: u8 = 32;
const OPT_LFLOW: u8 = 33;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerMode {
    Unknown,
    Do,
    Dont,
    Will,
    Wont,
}

fn supported(opt: u8) -> bool {
    matches!(
        opt,
        OPT_ECHO | OPT_SGA | OPT_TTYPE | OPT_NAWS | OPT_TSPEED | OPT_LFLOW
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParseState {
    Normal,
    /// Saw IAC; the next byte is a command code.
    Iac,
    /// Saw IAC + a command code; the next byte is an option code.
    Opt(u8),
    /// Saw IAC SB; the next byte is an option code.
    SbOption,
    /// Inside an SB payload.
    SbData,
    /// Saw IAC inside an SB payload; the next byte decides SE vs escaped data.
    SbIac,
}

/// Per-connection telnet state: per-option peer mode tracking, the captured
/// NAWS window, and negotiation replies queued for the next socket write.
#[derive(Debug, Clone)]
pub struct TelnetState {
    /// Per-option peer modes as observed from the server.
    pub peer_modes: std::collections::HashMap<u8, PeerMode>,
    /// Window size reported via a NAWS subnegotiation (width, height, x, y).
    pub naws: Option<(u16, u16, u16, u16)>,
    /// Negotiation replies queued for the next socket write; drained by run().
    pub replies: Vec<u8>,
    parse: ParseState,
    sb_opt: u8,
    sb_buf: Vec<u8>,
}

impl TelnetState {
    pub fn new() -> Self {
        TelnetState {
            peer_modes: std::collections::HashMap::new(),
            naws: None,
            replies: Vec::new(),
            parse: ParseState::Normal,
            sb_opt: 0,
            sb_buf: Vec::new(),
        }
    }
}

impl Default for TelnetState {
    fn default() -> Self {
        Self::new()
    }
}

fn push_reply(state: &mut TelnetState, cmd: u8, opt: u8) {
    state.replies.extend_from_slice(&[IAC, cmd, opt]);
}

/// Feed one chunk of server bytes. Returns the bytes to forward to the
/// terminal; IAC sequences are handled internally and their replies land in
/// `state.replies`.
pub fn feed(state: &mut TelnetState, buf: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(buf.len());
    for &b in buf {
        match state.parse {
            ParseState::Normal => {
                if b == IAC {
                    state.parse = ParseState::Iac;
                } else {
                    out.push(b);
                }
            }
            ParseState::Iac => match b {
                DO | DONT | WONT | WILL => state.parse = ParseState::Opt(b),
                SB => state.parse = ParseState::SbOption,
                IAC => {
                    out.push(IAC); // IAC IAC -> literal 0xFF
                    state.parse = ParseState::Normal;
                }
                _ => state.parse = ParseState::Normal, // NOP and friends: ignore
            },
            ParseState::Opt(cmd) => {
                state.parse = ParseState::Normal;
                state.peer_modes.insert(
                    b,
                    match cmd {
                        DO => PeerMode::Do,
                        DONT => PeerMode::Dont,
                        WILL => PeerMode::Will,
                        _ => PeerMode::Wont,
                    },
                );
                if supported(b) {
                    match cmd {
                        DO => push_reply(state, WILL, b),
                        WILL => push_reply(state, DO, b),
                        DONT => push_reply(state, WONT, b),
                        // WONT: peer stops offering; nothing to acknowledge.
                        _ => {}
                    }
                } else {
                    match cmd {
                        DO => push_reply(state, WONT, b),
                        WILL => push_reply(state, DONT, b),
                        _ => {}
                    }
                }
            }
            ParseState::SbOption => {
                state.sb_opt = b;
                state.sb_buf.clear();
                state.parse = ParseState::SbData;
            }
            ParseState::SbData => {
                if b == IAC {
                    state.parse = ParseState::SbIac;
                } else {
                    state.sb_buf.push(b);
                }
            }
            ParseState::SbIac => match b {
                SE => {
                    if state.sb_opt == OPT_NAWS && state.sb_buf.len() >= 8 {
                        state.naws = Some((
                            u16::from_be_bytes([state.sb_buf[0], state.sb_buf[1]]),
                            u16::from_be_bytes([state.sb_buf[2], state.sb_buf[3]]),
                            u16::from_be_bytes([state.sb_buf[4], state.sb_buf[5]]),
                            u16::from_be_bytes([state.sb_buf[6], state.sb_buf[7]]),
                        ));
                    }
                    state.sb_buf.clear();
                    state.parse = ParseState::Normal;
                }
                IAC => {
                    state.sb_buf.push(IAC); // escaped IAC inside the payload
                    state.parse = ParseState::SbData;
                }
                other => {
                    state.sb_buf.push(other);
                    state.parse = ParseState::SbData;
                }
            },
        }
    }
    out
}

/// Run a telnet session: connect (10s timeout), then bridge TCP <-> BackendIo.
pub async fn run(spec: &SessionSpec, io: BackendIo) -> ExitReason {
    let (host, port) = match spec {
        SessionSpec::Telnet { host, port } => (host.clone(), *port),
        other => {
            let _ = io.output_tx.send(crate::backend::TermChunk::Status {
                text: format!("telnet backend got {:?}", std::mem::discriminant(other)),
                fatal: true,
            });
            return ExitReason::Error("telnet backend: unexpected spec".into());
        }
    };

    let addr = format!("{host}:{port}");
    let stream =
        match tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(&addr)).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return ExitReason::Error(format!("telnet connect {addr}: {e}")),
            Err(_) => return ExitReason::Error(format!("telnet connect {addr}: timed out")),
        };

    let mut state = TelnetState::new();
    let (mut reader, mut writer) = stream.into_split();
    let mut input_rx = io.input_rx;
    let mut ctrl_rx = io.ctrl_rx;
    let mut buf = [0u8; 8192];

    loop {
        tokio::select! {
            read = reader.read(&mut buf) => {
                match read {
                    Ok(0) => return ExitReason::Clean(0), // remote closed
                    Ok(n) => {
                        let term = feed(&mut state, &buf[..n]);
                        if !state.replies.is_empty() {
                            let replies = std::mem::take(&mut state.replies);
                            if writer.write_all(&replies).await.is_err() {
                                return ExitReason::Clean(0);
                            }
                        }
                        if !term.is_empty()
                            && io.output_tx.send(crate::backend::TermChunk::Data { data: term }).is_err()
                        {
                            return ExitReason::Clean(0); // sink gone
                        }
                    }
                    Err(e) => return ExitReason::Error(format!("telnet read: {e}")),
                }
            }
            data = input_rx.recv() => {
                match data {
                    Some(bytes) => {
                        if writer.write_all(&bytes).await.is_err() {
                            return ExitReason::Error("telnet write failed".into());
                        }
                    }
                    None => return ExitReason::Clean(0),
                }
            }
            ctrl = ctrl_rx.recv() => {
                match ctrl {
                    Some(crate::backend::Ctrl::Close) => return ExitReason::Clean(0),
                    // Telnet has no PTY to resize; NAWS resize hints come later.
                    Some(crate::backend::Ctrl::Resize { .. }) => {}
                    None => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiation_do_echo_replies_will() {
        let mut st = TelnetState::new();
        let out = feed(&mut st, &[IAC, DO, OPT_ECHO]);
        assert!(out.is_empty(), "control bytes must not pass through");
        assert_eq!(st.replies, vec![IAC, WILL, OPT_ECHO]);
        assert_eq!(st.peer_modes.get(&OPT_ECHO), Some(&PeerMode::Do));
    }

    #[test]
    fn negotiation_will_echo_replies_do() {
        let mut st = TelnetState::new();
        let out = feed(&mut st, &[IAC, WILL, OPT_ECHO]);
        assert!(out.is_empty(), "control bytes must not pass through");
        assert_eq!(st.replies, vec![IAC, DO, OPT_ECHO]);
        assert_eq!(st.peer_modes.get(&OPT_ECHO), Some(&PeerMode::Will));
    }

    #[test]
    fn passthrough_plain_bytes() {
        let mut st = TelnetState::new();
        let out = feed(&mut st, b"hello");
        assert_eq!(out, b"hello".to_vec());
        assert!(st.replies.is_empty());
        assert!(st.peer_modes.is_empty());
    }

    #[test]
    fn iac_iac_becomes_ff() {
        let mut st = TelnetState::new();
        let out = feed(&mut st, &[IAC, IAC, b'h']);
        assert_eq!(out, vec![IAC, b'h']); // IAC IAC -> literal 0xFF, then 'h'
        assert!(st.replies.is_empty());
    }

    #[test]
    fn unknown_option_do_replies_wont() {
        let mut st = TelnetState::new();
        let out = feed(&mut st, &[IAC, DO, 99]);
        assert!(out.is_empty());
        assert_eq!(st.replies, vec![IAC, WONT, 99]);
    }

    #[test]
    fn unknown_option_will_replies_dont() {
        let mut st = TelnetState::new();
        let out = feed(&mut st, &[IAC, WILL, 99]);
        assert!(out.is_empty());
        assert_eq!(st.replies, vec![IAC, DONT, 99]);
    }

    #[test]
    fn subnegotiation_is_swallowed() {
        let mut st = TelnetState::new();
        // IAC SB TTYPE SEND IAC SE
        let out = feed(
            &mut st,
            &[IAC, SB, OPT_TTYPE, b'S', b'E', b'N', b'D', IAC, SE],
        );
        assert!(out.is_empty());
        assert!(st.replies.is_empty());
        assert_eq!(st.naws, None);
    }

    #[test]
    fn naws_values_are_captured() {
        let mut st = TelnetState::new();
        // IAC SB NAWS <80x24><0x0> IAC SE
        let out = feed(
            &mut st,
            &[IAC, SB, OPT_NAWS, 0, 80, 0, 24, 0, 0, 0, 0, IAC, SE],
        );
        assert!(out.is_empty());
        assert_eq!(st.naws, Some((80, 24, 0, 0)));
    }

    #[test]
    fn iac_sequence_split_across_chunks() {
        let mut st = TelnetState::new();
        let out1 = feed(&mut st, &[IAC, DO]);
        assert!(out1.is_empty());
        assert!(st.replies.is_empty());
        let out2 = feed(&mut st, &[OPT_ECHO]);
        assert!(out2.is_empty());
        assert_eq!(st.replies, vec![IAC, WILL, OPT_ECHO]);
    }

    #[test]
    fn data_interleaved_with_negotiation() {
        let mut st = TelnetState::new();
        // "ab" then IAC DO ECHO then "cd"
        let out = feed(&mut st, &[b'a', b'b', IAC, DO, OPT_ECHO, b'c', b'd']);
        assert_eq!(out, vec![b'a', b'b', b'c', b'd']);
        assert_eq!(st.replies, vec![IAC, WILL, OPT_ECHO]);
    }
}
