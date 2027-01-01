//! Serial backend: raw serial port bridged to BackendIo.
//!
//! The device is opened once and `try_clone`d, so the reader and writer each
//! own a distinct descriptor — no shared lock, no contention. Reader and
//! writer/ctrl tasks follow the local.rs convention: the reader is awaited
//! (its exit determines the outcome); writer and ctrl are detached and wind
//! down when the manager drops the terminal's input/ctrl senders after run()
//! returns. A short read timeout lets the reader poll the closed flag.

use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::backend::{BackendIo, Ctrl, ExitReason, TermChunk};
use crate::sessions::{Parity, SerialPortInfo, SessionSpec};

/// Map our session parity enum to the serialport crate's. Our enum is
/// exhaustive (none/even/odd), so this is infallible.
pub fn parity_of(p: &Parity) -> serialport::Parity {
    match p {
        Parity::None => serialport::Parity::None,
        Parity::Even => serialport::Parity::Even,
        Parity::Odd => serialport::Parity::Odd,
    }
}

/// Map a data-bit count to the serialport crate's enum; anything else errs.
pub fn data_bits_of(bits: u8) -> Result<serialport::DataBits, String> {
    match bits {
        5 => Ok(serialport::DataBits::Five),
        6 => Ok(serialport::DataBits::Six),
        7 => Ok(serialport::DataBits::Seven),
        8 => Ok(serialport::DataBits::Eight),
        other => Err(format!("invalid data bits: {other}")),
    }
}

fn stop_bits_of(bits: u8) -> Result<serialport::StopBits, String> {
    match bits {
        1 => Ok(serialport::StopBits::One),
        2 => Ok(serialport::StopBits::Two),
        other => Err(format!("invalid stop bits: {other}")),
    }
}

fn port_type_name(t: &serialport::SerialPortType) -> String {
    match t {
        serialport::SerialPortType::UsbPort(_) => "usb",
        serialport::SerialPortType::PciPort => "pci",
        serialport::SerialPortType::BluetoothPort => "bluetooth",
        serialport::SerialPortType::Unknown => "unknown",
    }
    .to_string()
}

/// Enumerate serial ports for the UI. Errors degrade to an empty list.
pub fn list_ports() -> Vec<SerialPortInfo> {
    serialport::available_ports()
        .map(|ports| {
            ports
                .into_iter()
                .map(|p| SerialPortInfo {
                    port_name: p.port_name,
                    port_type: port_type_name(&p.port_type),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Read errors that mean "no data right now"; everything else is fatal.
fn is_retryable(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
    )
}

/// Run a serial session: open the device raw, bridge reads/writes with
/// BackendIo. Ctrl::Close drops the port; read errors surface as Error.
pub async fn run(spec: &SessionSpec, io: BackendIo) -> ExitReason {
    let (device, baud, data_bits, parity, stop_bits) = match spec {
        SessionSpec::Serial {
            device,
            baud,
            data_bits,
            parity,
            stop_bits,
        } => (device.clone(), *baud, *data_bits, parity, *stop_bits),
        other => {
            let _ = io.output_tx.send(TermChunk::Status {
                text: format!("serial backend got {:?}", std::mem::discriminant(other)),
                fatal: true,
            });
            return ExitReason::Error("serial backend: unexpected spec".into());
        }
    };

    let db = match data_bits_of(data_bits) {
        Ok(d) => d,
        Err(e) => return ExitReason::Error(e),
    };
    let sb = match stop_bits_of(stop_bits) {
        Ok(s) => s,
        Err(e) => return ExitReason::Error(e),
    };

    // Raw mode is the serialport default; a short read timeout lets the
    // reader task poll the closed flag.
    let port = match serialport::new(device.clone(), baud)
        .data_bits(db)
        .parity(parity_of(&parity))
        .stop_bits(sb)
        .flow_control(serialport::FlowControl::None)
        .timeout(Duration::from_millis(200))
        .open()
    {
        Ok(p) => p,
        Err(e) => {
            return ExitReason::Error(format!("device not found: {device}: {e}"));
        }
    };
    let _ = io.output_tx.send(TermChunk::Status {
        text: format!("connected to {device} @ {baud} baud"),
        fatal: false,
    });

    // Clone the fd so reader and writer each own a distinct handle — no
    // shared lock, no contention (try_clone dups the underlying descriptor).
    let write_port = match port.try_clone() {
        Ok(p) => p,
        Err(e) => return ExitReason::Error(format!("clone: {e}")),
    };
    let closed = Arc::new(AtomicBool::new(false));

    // Reader: device -> terminal. Owns the original handle; the bounded read
    // timeout lets it poll the closed flag between reads.
    let closed_r = Arc::clone(&closed);
    let out_tx = io.output_tx.clone();
    let reader = tokio::task::spawn_blocking(move || {
        let mut p = port;
        let mut buf = [0u8; 4096];
        loop {
            if closed_r.load(Ordering::Relaxed) {
                return Ok(());
            }
            match p.read(&mut buf) {
                Ok(0) => return Err("device disconnected".into()),
                Ok(n) => {
                    if out_tx
                        .send(TermChunk::Data {
                            data: buf[..n].to_vec(),
                        })
                        .is_err()
                    {
                        return Ok(()); // sink gone
                    }
                }
                Err(e) => {
                    if is_retryable(&e) {
                        continue; // timeout: re-check the closed flag
                    }
                    return Err(format!("read: {e}"));
                }
            }
        }
    });

    // Writer: terminal -> device. Owns the cloned handle; detached per the
    // local.rs convention — it winds down when the manager drops input_tx
    // after run() returns.
    let closed_w = Arc::clone(&closed);
    let mut input_rx = io.input_rx;
    tokio::spawn(async move {
        let mut p = write_port;
        while let Some(bytes) = input_rx.recv().await {
            if closed_w.load(Ordering::Relaxed) {
                break;
            }
            if p.write_all(&bytes).is_err() {
                break;
            }
        }
    });

    // Control: Close raises the flag; the reader winds down within one
    // timeout cycle. Detached: winds down when the manager drops ctrl_tx.
    let closed_c = Arc::clone(&closed);
    let mut ctrl_rx = io.ctrl_rx;
    tokio::spawn(async move {
        while let Some(ctrl) = ctrl_rx.recv().await {
            match ctrl {
                Ctrl::Resize { .. } => {} // no PTY on a serial line
                Ctrl::Close => {
                    closed_c.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }
    });

    // The reader is the primary stream: its exit determines the outcome.
    // Writer and ctrl tasks are detached (local.rs convention) and wind down
    // when the manager drops the terminal's input/ctrl senders after run().
    let read_result = reader.await;

    match read_result {
        Ok(Ok(())) => ExitReason::Clean(0), // closed via Ctrl::Close
        Ok(Err(msg)) => ExitReason::Error(msg),
        Err(e) => ExitReason::Error(format!("join: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_mapping() {
        assert_eq!(parity_of(&Parity::None), serialport::Parity::None);
        assert_eq!(parity_of(&Parity::Even), serialport::Parity::Even);
        assert_eq!(parity_of(&Parity::Odd), serialport::Parity::Odd);
    }

    #[test]
    fn data_bits_mapping() {
        assert_eq!(data_bits_of(5).unwrap(), serialport::DataBits::Five);
        assert_eq!(data_bits_of(6).unwrap(), serialport::DataBits::Six);
        assert_eq!(data_bits_of(7).unwrap(), serialport::DataBits::Seven);
        assert_eq!(data_bits_of(8).unwrap(), serialport::DataBits::Eight);
        assert!(data_bits_of(4).is_err());
        assert!(data_bits_of(9).is_err());
        assert!(data_bits_of(0).is_err());
    }

    #[test]
    fn stop_bits_mapping() {
        assert_eq!(stop_bits_of(1).unwrap(), serialport::StopBits::One);
        assert_eq!(stop_bits_of(2).unwrap(), serialport::StopBits::Two);
        assert!(stop_bits_of(3).is_err());
    }

    #[test]
    fn list_ports_returns_typed_entries() {
        // Real enumeration; may legitimately be empty on a bare CI machine.
        let ports = list_ports();
        for p in &ports {
            assert!(!p.port_name.is_empty(), "port_name must be set");
            assert!(
                p.port_type == "usb"
                    || p.port_type == "pci"
                    || p.port_type == "bluetooth"
                    || p.port_type == "unknown",
                "unexpected port_type {}",
                p.port_type
            );
        }
    }

    /// A missing device must surface as an Error exit, not a panic or hang.
    #[cfg(unix)]
    #[tokio::test]
    async fn missing_device_is_error() {
        let (output_tx, mut _output_rx) = tokio::sync::mpsc::unbounded_channel();
        let (input_tx, input_rx) = tokio::sync::mpsc::unbounded_channel();
        let (ctrl_tx, ctrl_rx) = tokio::sync::mpsc::unbounded_channel();
        let io = BackendIo {
            output_tx,
            input_rx,
            ctrl_rx,
        };
        let spec = SessionSpec::Serial {
            device: "/dev/definitely-not-a-real-port".into(),
            baud: 9600,
            data_bits: 8,
            parity: Parity::None,
            stop_bits: 1,
        };
        match run(&spec, io).await {
            ExitReason::Error(msg) => assert!(msg.contains("device not found"), "{msg}"),
            other => panic!("expected Error, got {other:?}"),
        }
        drop(input_tx);
        drop(ctrl_tx);
    }
}
