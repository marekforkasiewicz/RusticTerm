//! Shared backend types: the uniform interface every protocol backend speaks.

pub mod local;
pub mod osc7;
pub mod rdp;
pub mod serial;
pub mod ssh;
pub mod telnet;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use uuid::Uuid;

pub type TerminalId = Uuid;

/// Terminal type advertised to spawned shells (local) and in the SSH PTY
/// request. Must be a real terminfo name: the hyphenated `xterm-256-color`
/// does not exist, and programs like neofetch/mc/vim then fall back to
/// monochrome. Single source of truth so the backends cannot drift apart.
pub const TERM_XTERM_256COLOR: &str = "xterm-256color";

/// A chunk streamed from a backend to the frontend.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TermChunk {
    /// Raw terminal bytes (SSH/local/telnet/serial output).
    Data { data: Vec<u8> },
    /// An RDP desktop frame: row-major pixels as [B, G, R, A] byte quads
    /// (converted from IronRDP's 0x00RRGGBB u32 pixels by the backend).
    RdpFrame {
        width: u16,
        height: u16,
        argb: Vec<u8>,
    },
    /// Human-readable status line for the pane. `fatal` marks terminal states.
    Status { text: String, fatal: bool },
    /// T9 (0.6.0): the shell reported its working directory via OSC 7
    /// (percent-decoded absolute path). The frontend file panel may follow
    /// it — gated by the `follow_cwd` setting, applied frontend-side so a
    /// mid-session toggle needs no reconnect. Forward-compatible: older
    /// frontends ignore unknown chunk kinds (terminal.js `_handleChunk`).
    Cwd { path: String },
}

/// Control messages from the manager to a backend.
#[derive(Debug)]
pub enum Ctrl {
    Resize { cols: u16, rows: u16 },
    Close,
}

/// The IO bundle handed to every backend's `run()`.
pub struct BackendIo {
    pub output_tx: mpsc::UnboundedSender<TermChunk>,
    pub input_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    pub ctrl_rx: mpsc::UnboundedReceiver<Ctrl>,
}

/// Why a backend task ended.
#[derive(Clone, Debug)]
pub enum ExitReason {
    Clean(i32),
    Error(String),
}

/// Sink that receives terminal chunks (frontend channel relay in production,
/// collectors in tests).
pub trait ChunkSink: Send + Sync {
    fn push(&self, chunk: TermChunk);
}
