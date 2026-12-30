//! Local shell backend backed by portable-pty (ConPTY on Windows, fork/pty on Unix).

use std::sync::{Arc, Mutex};

use portable_pty::{CommandBuilder, NativePtySystem, PtySize, PtySystem};

use crate::backend::{BackendIo, Ctrl, ExitReason, TermChunk, TERM_XTERM_256COLOR};
use crate::sessions::SessionSpec;

fn default_shell() -> String {
    if cfg!(windows) {
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())
    } else {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into())
    }
}

/// Run a local shell. Returns when the child exits or Ctrl::Close kills it.
pub async fn run(spec: &SessionSpec, initial_size: (u16, u16), mut io: BackendIo) -> ExitReason {
    let (shell, args) = match spec {
        SessionSpec::Local { shell, args } => (shell.clone(), args.clone()),
        other => {
            let _ = io
                .output_tx
                .send(TermChunk::Status {
                    text: format!("local backend got {:?}", std::mem::discriminant(other)),
                    fatal: true,
                });
            return ExitReason::Error("local backend: unexpected spec".into());
        }
    };

    let pty_system = NativePtySystem::default();
    let (cols, rows) = initial_size;
    let size = PtySize {
        rows: rows.max(1),
        cols: cols.max(1),
        ..Default::default()
    };
    let pair = match pty_system.openpty(size) {
        Ok(p) => p,
        Err(e) => return ExitReason::Error(format!("openpty: {}", e)),
    };

    let mut cmd = CommandBuilder::new(shell.unwrap_or_else(default_shell));
    cmd.args(&args);
    cmd.env("TERM", TERM_XTERM_256COLOR);
    // 0.4.3: true-color advertisement so vim/neovim/ls emit 24-bit sequences.
    cmd.env("COLORTERM", "truecolor");

    let child = match pair.slave.spawn_command(cmd) {
        Ok(c) => c,
        Err(e) => return ExitReason::Error(format!("spawn: {}", e)),
    };
    // Clone the killer before the child moves into the shared slot: the ctrl
    // task signals through the clone, so Close never contends with the
    // blocking `wait()` below for the child mutex (C1 deadlock fix).
    let killer = child.clone_killer();
    let child_ref = Arc::new(Mutex::new(Some(child)));

    // Reader thread: master output -> output channel. Blocking reads live here.
    let reader = match pair.master.try_clone_reader() {
        Ok(r) => r,
        Err(e) => return ExitReason::Error(format!("reader: {}", e)),
    };
    let out_tx = io.output_tx.clone();
    std::thread::spawn(move || {
        let mut reader = reader;
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if out_tx
                        .send(TermChunk::Data {
                            data: buf[..n].to_vec(),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });

    // Input task: channel -> master writer. Writes are small and non-blocking in practice.
    let writer = match pair.master.take_writer() {
        Ok(w) => w,
        Err(e) => return ExitReason::Error(format!("writer: {}", e)),
    };
    tokio::spawn(async move {
        let mut writer = writer;
        while let Some(data) = io.input_rx.recv().await {
            if writer.write_all(&data).is_err() {
                break;
            }
            let _ = writer.flush();
        }
    });

    // Control task: resize and close. Owns the master for resizes; drops it on exit.
    // Close signals via the cloned killer (lock-free), so it cannot block on
    // the mutex held across `wait()` in the task below.
    let master = pair.master;
    let mut killer_for_ctrl = killer;
    tokio::spawn(async move {
        while let Some(ctrl) = io.ctrl_rx.recv().await {
            match ctrl {
                Ctrl::Resize { cols, rows } => {
                    let _ = master.resize(PtySize {
                        rows: rows.max(1),
                        cols: cols.max(1),
                        ..Default::default()
                    });
                }
                Ctrl::Close => {
                    let _ = killer_for_ctrl.kill();
                    break;
                }
            }
        }
        drop(master);
    });

    // Wait for the child.
    let child_wait = Arc::clone(&child_ref);
    let outcome = tokio::task::spawn_blocking(move || {
        let mut guard = child_wait.lock().unwrap();
        match guard.as_mut() {
            Some(c) => match c.wait() {
                Ok(status) => ExitReason::Clean(status.exit_code() as i32),
                Err(e) => ExitReason::Error(format!("wait: {}", e)),
            },
            None => ExitReason::Clean(0),
        }
    })
    .await;

    match outcome {
        Ok(reason) => reason,
        Err(e) => ExitReason::Error(format!("join: {}", e)),
    }
}