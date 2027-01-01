//! RDP backend: IronRDP client bridged to BackendIo, with a canvas-friendly
//! pixel format and JSON input mapping.
//!
//! Pixel convention: IronRDP delivers frames as `Vec<u32>` of `0x00RRGGBB`
//! pixels. [`argb_to_bgra`] converts them to explicit `[B,G,R,A]` bytes so the
//! frontend is endian-independent; the frontend swaps R/B when filling an
//! ImageData (whose byte order is R,G,B,A).
//!
//! Thread convention (local.rs): the output consumption loop is the primary
//! stream and its exit determines the outcome; the input task is detached and
//! winds down when the manager drops input_tx after run() returns.

use ironrdp_client::rdp::{DisplayResizeFallbackReason, RdpClient, RdpInputEvent, RdpOutputEvent};
use ironrdp_pdu::input::fast_path::{FastPathInputEvent, KeyboardFlags};
use ironrdp_pdu::input::mouse::{MousePdu, PointerFlags};
use ironrdp_session::GracefulDisconnectReason;
use smallvec::SmallVec;

use crate::backend::{BackendIo, Ctrl, ExitReason, TermChunk};
use crate::sessions::SessionSpec;

/// Everything needed to open one RDP session.
#[derive(Clone, Debug)]
pub struct RdpOptions {
    pub host: String,
    pub port: u16,
    pub user: Option<String>,
    pub password: Option<String>,
    pub domain: Option<String>,
    pub width: u16,
    pub height: u16,
}

/// Convert ARGB pixels (0xAARRGGBB per u32) to little-endian BGRA bytes.
/// Each pixel becomes [B, G, R, A].
pub fn argb_to_bgra(buf: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(buf.len() * 4);
    for &p in buf {
        out.push((p & 0xFF) as u8); // B
        out.push(((p >> 8) & 0xFF) as u8); // G
        out.push(((p >> 16) & 0xFF) as u8); // R
        out.push((p >> 24) as u8); // A
    }
    out
}

/// DOM `KeyboardEvent.code` -> (set-1 scan code, extended flag).
/// Covers letters, digits, punctuation, function keys, the navigation
/// cluster and modifiers (~80 keys). Numpad keys are intentionally absent:
/// unknown codes map to None and the caller reports a status note.
const KEY_CODES: &[(&str, u8, bool)] = &[
    ("KeyA", 0x1E, false),
    ("KeyB", 0x30, false),
    ("KeyC", 0x2E, false),
    ("KeyD", 0x20, false),
    ("KeyE", 0x12, false),
    ("KeyF", 0x21, false),
    ("KeyG", 0x22, false),
    ("KeyH", 0x23, false),
    ("KeyI", 0x17, false),
    ("KeyJ", 0x24, false),
    ("KeyK", 0x25, false),
    ("KeyL", 0x26, false),
    ("KeyM", 0x32, false),
    ("KeyN", 0x31, false),
    ("KeyO", 0x18, false),
    ("KeyP", 0x19, false),
    ("KeyQ", 0x10, false),
    ("KeyR", 0x13, false),
    ("KeyS", 0x1F, false),
    ("KeyT", 0x14, false),
    ("KeyU", 0x16, false),
    ("KeyV", 0x2A, false),
    ("KeyW", 0x11, false),
    ("KeyX", 0x2D, false),
    ("KeyY", 0x15, false),
    ("KeyZ", 0x2C, false),
    ("Digit0", 0x0B, false),
    ("Digit1", 0x02, false),
    ("Digit2", 0x03, false),
    ("Digit3", 0x04, false),
    ("Digit4", 0x05, false),
    ("Digit5", 0x06, false),
    ("Digit6", 0x07, false),
    ("Digit7", 0x08, false),
    ("Digit8", 0x09, false),
    ("Digit9", 0x0A, false),
    ("Escape", 0x01, false),
    ("F1", 0x3C, false),
    ("F2", 0x3D, false),
    ("F3", 0x3E, false),
    ("F4", 0x3F, false),
    ("F5", 0x40, false),
    ("F6", 0x41, false),
    ("F7", 0x42, false),
    ("F8", 0x43, false),
    ("F9", 0x44, false),
    ("F10", 0x45, false),
    ("F11", 0x57, true),
    ("F12", 0x58, true),
    ("Backspace", 0x0E, false),
    ("Tab", 0x0F, false),
    ("Enter", 0x1C, false),
    ("Space", 0x39, false),
    ("CapsLock", 0x3A, false),
    ("Minus", 0x0C, false),
    ("Equal", 0x0D, false),
    ("BracketLeft", 0x1A, false),
    ("BracketRight", 0x1B, false),
    ("Backslash", 0x2B, false),
    ("Semicolon", 0x27, false),
    ("Quote", 0x28, false),
    ("Comma", 0x33, false),
    ("Period", 0x34, false),
    ("Slash", 0x35, false),
    ("ShiftLeft", 0x2A, false),
    ("ShiftRight", 0x36, false),
    ("ControlLeft", 0x1D, false),
    ("ControlRight", 0x1D, true),
    ("AltLeft", 0x38, false),
    ("AltRight", 0x38, true),
    ("MetaLeft", 0x5B, true),
    ("MetaRight", 0x5C, true),
    ("Insert", 0x52, true),
    ("Delete", 0x53, true),
    ("Home", 0x47, true),
    ("End", 0x4F, true),
    ("PageUp", 0x49, true),
    ("PageDown", 0x51, true),
    ("ArrowUp", 0x48, true),
    ("ArrowDown", 0x50, true),
    ("ArrowLeft", 0x4B, true),
    ("ArrowRight", 0x4D, true),
];

fn scancode_for(code: &str) -> Option<(u8, bool)> {
    KEY_CODES
        .iter()
        .find(|(c, ..)| *c == code)
        .map(|&(_, sc, ext)| (sc, ext))
}

/// Map a JSON input payload from the frontend to an RDP input event.
///
/// Accepted shapes:
/// - `{"kind":"key","code":"KeyA","press":true}` — keyboard event; `code` is a
///   DOM `KeyboardEvent.code` looked up in [`KEY_CODES`], unknown codes return
///   None (the caller reports a status note).
/// - `{"kind":"mouse","buttons":[1],"x":10,"y":20}` — mouse event; button
///   indices follow the DOM bitmask (1 left, 2 right, 4 middle); an empty
///   `buttons` array without wheel is a move; `"wheel"` carries vertical wheel
///   rotation units. `buttons` may also arrive as a raw bitmask number.
/// - `{"kind":"resize","width":1024,"height":768}` — desktop resize.
pub fn map_input(json: &serde_json::Value) -> Option<RdpInputEvent> {
    let kind = json.get("kind")?.as_str()?;
    match kind {
        "key" => {
            let code = json.get("code")?.as_str()?;
            let (scancode, extended) = scancode_for(code)?;
            let press = json.get("press").and_then(|v| v.as_bool()).unwrap_or(true);
            let mut flags = KeyboardFlags::empty();
            if !press {
                flags |= KeyboardFlags::RELEASE;
            }
            if extended {
                flags |= KeyboardFlags::EXTENDED;
            }
            let event = FastPathInputEvent::KeyboardEvent(flags, scancode);
            let events: SmallVec<[FastPathInputEvent; 2]> = vec![event].into();
            Some(RdpInputEvent::FastPath(events))
        }
        "mouse" => {
            let coord = |key: &str| -> u16 {
                json.get(key)
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0)
                    .clamp(0, u16::MAX as u64) as u16
            };
            let x = coord("x");
            let y = coord("y");
            // Accept either an array of DOM button indices or a raw bitmask.
            let buttons: u32 = match json.get("buttons") {
                Some(v) if v.is_array() => v
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|b| b.as_u64())
                            .fold(0u32, |acc, b| acc | (b as u32))
                    })
                    .unwrap_or(0),
                Some(v) => v.as_u64().unwrap_or(0) as u32,
                None => 0,
            };
            let wheel = json.get("wheel").and_then(|v| v.as_i64());
            let mut flags = PointerFlags::empty();
            if buttons & 1 != 0 {
                flags |= PointerFlags::LEFT_BUTTON | PointerFlags::DOWN;
            }
            if buttons & 2 != 0 {
                flags |= PointerFlags::RIGHT_BUTTON | PointerFlags::DOWN;
            }
            if buttons & 4 != 0 {
                flags |= PointerFlags::MIDDLE_BUTTON_OR_WHEEL | PointerFlags::DOWN;
            }
            if wheel.is_some() {
                flags |= PointerFlags::VERTICAL_WHEEL;
                if wheel.unwrap_or(0) < 0 {
                    flags |= PointerFlags::WHEEL_NEGATIVE;
                }
            }
            if buttons == 0 && wheel.is_none() {
                // Plain movement (no buttons held): MOVE only.
                flags |= PointerFlags::MOVE;
            }
            let pdu = MousePdu {
                flags,
                number_of_wheel_rotation_units: wheel.unwrap_or(0) as i16,
                x_position: x,
                y_position: y,
            };
            let events: SmallVec<[FastPathInputEvent; 2]> =
                vec![FastPathInputEvent::MouseEvent(pdu)].into();
            Some(RdpInputEvent::FastPath(events))
        }
        "resize" => {
            let width = json.get("width").and_then(|v| v.as_u64())? as u16;
            let height = json.get("height").and_then(|v| v.as_u64())? as u16;
            let scale = json
                .get("scale")
                .and_then(|v| v.as_u64())
                .unwrap_or(1)
                .max(1) as u32;
            Some(RdpInputEvent::Resize {
                width,
                height,
                scale_factor: scale,
                physical_size: None,
            })
        }
        _ => None,
    }
}

/// Build RdpOptions from a persisted session spec.
pub fn options_from(spec: &SessionSpec) -> Option<RdpOptions> {
    match spec {
        SessionSpec::Rdp {
            host,
            port,
            user,
            password,
            domain,
            width,
            height,
        } => Some(RdpOptions {
            host: host.clone(),
            port: *port,
            user: user.clone(),
            password: password.clone(),
            domain: domain.clone(),
            width: *width,
            height: *height,
        }),
        _ => None,
    }
}

/// Run an RDP session. Returns when the connection fails or closes.
///
/// The output consumption loop is the primary stream: its exit determines the
/// outcome. The input and ctrl tasks are detached (local.rs convention) and
/// wind down when the manager drops the terminal's senders after run().
/// Pack the crate's semantic version ("0.4.0" -> 400) into a u32 client build
/// number. IronRDP config validation requires a client build; deriving it from
/// the package version keeps it monotonic across releases without maintenance.
fn client_build_number() -> u32 {
    env!("CARGO_PKG_VERSION")
        .split('.')
        .filter_map(|part| part.parse::<u32>().ok())
        .take(3)
        .fold(0u32, |acc, part| {
            acc.saturating_mul(100).saturating_add(part)
        })
}

/// Build the IronRDP client config for one session. Clipboard redirection is
/// enabled explicitly; ironrdp-client then selects the native backend for the
/// platform (WinClipboard on Windows, LinuxClipboard on Linux/X11 with a stub
/// fallback when no desktop clipboard exists). The client identity fields
/// (name/build/dir/platform) are required by config validation — without them
/// every build() fails, so they are set here for all sessions.
pub(crate) fn build_config(rdp: &RdpOptions) -> Result<ironrdp_client::config::Config, String> {
    let destination =
        ironrdp_client::config::Destination::new(format!("{}:{}", rdp.host, rdp.port))
            .map_err(|e| format!("destination: {e}"))?;
    let mut builder = ironrdp_client::config::ConfigBuilder::new()
        .with_destination(destination)
        .with_desktop_width(rdp.width.max(1))
        .with_desktop_height(rdp.height.max(1))
        .with_clipboard(ironrdp_client::config::ClipboardType::Enable)
        // Do not advertise bulk (MPPC) compression. Servers such as xrdp then
        // send every slow-path PDU — including the FontMap of the
        // Deactivation-Reactivation Sequence used for dynamic resize — plain.
        // IronRDP's connection finalization cannot decode compressed PDUs, so
        // advertising compression makes a resize against such a server kill the
        // session. FastPath bitmap compression is negotiated independently and
        // is unaffected. See tests::bulk_compression_is_disabled_in_built_config.
        .with_compression(false)
        .with_client_name("RusticTerm")
        .with_client_build(client_build_number())
        .with_client_dir(std::env::temp_dir().to_string_lossy())
        .with_platform(if cfg!(target_os = "windows") {
            ironrdp_pdu::rdp::capability_sets::MajorPlatformType::WINDOWS
        } else {
            ironrdp_pdu::rdp::capability_sets::MajorPlatformType::UNIX
        });
    if let Some(user) = &rdp.user {
        builder = builder.with_username(user.clone());
    }
    if let Some(domain) = &rdp.domain {
        builder = builder.with_domain(domain.clone());
    }
    if let Some(password) = &rdp.password {
        builder = builder.with_password(password.clone());
    }
    // With both a username and a non-empty password stored, request auto
    // logon (INFO_AUTOLOGON in the Client Info PDU). xrdp only skips its
    // login screen when this flag is set, even though the credentials
    // arrived in the Client Info PDU; other servers auto-log-in the same
    // way. Without stored credentials the server's login prompt is kept.
    let has_user = rdp.user.as_deref().is_some_and(|u| !u.is_empty());
    let has_password = rdp.password.as_deref().is_some_and(|p| !p.is_empty());
    if has_user && has_password {
        builder = builder.with_autologon(true);
    }
    builder.build().map_err(|e| format!("config: {e}"))
}

/// Human-readable status for engine events the user should see; None for all
/// others. Surfaces why a dynamic resize must fall back to a reconnect (servers
/// without Display Control), when the server rejects a monitor layout change,
/// and when the session terminates, so the user sees progress or the reason the
/// pane went dark instead of a silent stall.
pub fn rdp_status_text(event: &RdpOutputEvent) -> Option<String> {
    match event {
        RdpOutputEvent::DisplayResizeFallback(reason) => Some(
            match reason {
                DisplayResizeFallbackReason::DisplayControlUnavailable => {
                    "resize: server has no display control; reconnecting with the new size"
                }
                DisplayResizeFallbackReason::CapabilitiesTimedOut => {
                    "resize: display control timed out; reconnecting with the new size"
                }
                DisplayResizeFallbackReason::ReactivationTimedOut => {
                    "resize: reactivation timed out; reconnecting with the new size"
                }
            }
            .to_string(),
        ),
        RdpOutputEvent::MonitorLayoutRejected => {
            Some("monitor layout rejected by the server".into())
        }
        RdpOutputEvent::Terminated(result) => match result {
            // The user closed the pane themselves; narrating it back is noise.
            Ok(GracefulDisconnectReason::UserInitiated) => None,
            Ok(reason) => Some(format!("session ended: {reason}")),
            Err(error) => Some(format!("session error: {error}")),
        },
        _ => None,
    }
}

pub async fn run(_spec: &SessionSpec, io: BackendIo, rdp: RdpOptions) -> ExitReason {
    let config = match build_config(&rdp) {
        Ok(c) => c,
        Err(e) => return ExitReason::Error(e),
    };

    let (output_sender, mut output_receiver) = ironrdp_client::output_channel::output_channel(64);
    let client = RdpClient::new(config, output_sender);
    let input = client.input_sender();
    // client.run() borrows non-Sync state (a Cell), so its future is not
    // Send: drive it on a dedicated blocking thread with a current-thread
    // runtime instead of tokio::spawn.
    let session = tokio::task::spawn_blocking(move || {
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => return ExitReason::Error(format!("runtime: {e}")),
        };
        rt.block_on(client.run());
        ExitReason::Clean(0)
    });

    // Input task: JSON payloads from the manager -> RDP input events.
    // Unmapped payloads (e.g. unknown key codes) produce a status note.
    let input_for_task = input.clone();
    let out_tx_input = io.output_tx.clone();
    let mut input_rx = io.input_rx;
    tokio::spawn(async move {
        while let Some(bytes) = input_rx.recv().await {
            let json: serde_json::Value = match serde_json::from_slice(&bytes) {
                Ok(j) => j,
                Err(_) => continue,
            };
            match map_input(&json) {
                Some(event) => {
                    if input_for_task.try_send(event).is_err() {
                        break; // session stopped reading input
                    }
                }
                None => {
                    let note = match json.get("code").and_then(|v| v.as_str()) {
                        Some(code) => format!("unmapped key: {code}"),
                        None => "unmapped input".to_string(),
                    };
                    let _ = out_tx_input.send(TermChunk::Status {
                        text: note,
                        fatal: false,
                    });
                }
            }
        }
    });

    // Control task: Close asks the client to shut down; Resize is ignored
    // (pixel desktop, not a character grid).
    let input_for_ctrl = input.clone();
    let mut ctrl_rx = io.ctrl_rx;
    tokio::spawn(async move {
        while let Some(ctrl) = ctrl_rx.recv().await {
            match ctrl {
                Ctrl::Resize { .. } => {}
                Ctrl::Close => {
                    input_for_ctrl.request_close();
                    break;
                }
            }
        }
    });

    // Primary stream: consume output events until the channel closes.
    let out_tx = io.output_tx.clone();
    let mut connected = false;
    loop {
        let event = match output_receiver.recv().await {
            Some(e) => e,
            None => break,
        };
        if let Some(text) = rdp_status_text(&event) {
            // A hard engine failure is the user's only clue why the pane went
            // dark; surface it as a fatal status.
            let fatal = matches!(&event, RdpOutputEvent::Terminated(Err(_)));
            let _ = out_tx.send(TermChunk::Status { text, fatal });
        }
        match event {
            RdpOutputEvent::Connected => {
                connected = true;
                let _ = out_tx.send(TermChunk::Status {
                    text: "connected".into(),
                    fatal: false,
                });
            }
            RdpOutputEvent::DesktopSize(size) => {
                let _ = out_tx.send(TermChunk::Status {
                    text: format!("desktop {}x{}", size.width, size.height),
                    fatal: false,
                });
            }
            RdpOutputEvent::Image {
                buffer,
                width,
                height,
            } => {
                let _ = out_tx.send(TermChunk::RdpFrame {
                    width: width.get(),
                    height: height.get(),
                    argb: argb_to_bgra(&buffer),
                });
            }
            RdpOutputEvent::DesktopUpdate(update) => {
                // MVP: the region offset is ignored; the packed region is
                // delivered as a frame of its own extent. (Desktop updates are
                // only produced when the embedder opts in, which we do not.)
                let region = update.region();
                let w = region.right.saturating_sub(region.left) + 1;
                let h = region.bottom.saturating_sub(region.top) + 1;
                let _ = out_tx.send(TermChunk::RdpFrame {
                    width: w,
                    height: h,
                    argb: argb_to_bgra(update.buffer()),
                });
            }
            RdpOutputEvent::ConnectionFailure(err) => {
                session.abort();
                return ExitReason::Error(err.to_string());
            }
            RdpOutputEvent::Terminated(result) => {
                // The engine is done — graceful disconnect or hard error. Map
                // hard errors onto ExitReason::Error so the manager and the log
                // record why the session died, instead of a silent Clean(0)
                // that left the pane frozen on the last frame.
                session.abort();
                return match result {
                    Ok(_) => ExitReason::Clean(0),
                    Err(e) => ExitReason::Error(format!("rdp session error: {e}")),
                };
            }
            _ => {}
        }
    }

    let _ = session.await;
    if connected {
        ExitReason::Clean(0)
    } else {
        ExitReason::Error("connection closed before activation".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironrdp_client::rdp::{DisplayResizeFallbackReason, RdpInputEvent};

    #[test]
    fn argb_conversion() {
        // 0xAARRGGBB -> [BB, GG, RR, AA]
        let argb: u32 = (0xAA << 24) | (0x88 << 16) | (0x99 << 8) | 0xBB;
        let out = argb_to_bgra(&[argb]);
        assert_eq!(out, vec![0xBB, 0x99, 0x88, 0xAA]);
        // Multiple pixels stay ordered and independent.
        let out2 = argb_to_bgra(&[0x00FF0000, 0xFF0000FF]);
        assert_eq!(out2, vec![0x00, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0x00, 0xFF]);
    }

    #[test]
    fn map_input_key() {
        // KeyA pressed: fast-path keyboard event with the A scan code.
        let json: serde_json::Value =
            serde_json::from_str(r#"{"kind":"key","code":"KeyA","press":true}"#).unwrap();
        match map_input(&json) {
            Some(RdpInputEvent::FastPath(mut events)) => {
                assert_eq!(events.len(), 1);
                match events.remove(0) {
                    FastPathInputEvent::KeyboardEvent(flags, code) => {
                        assert_eq!(code, 0x1E);
                        assert!(!flags.contains(KeyboardFlags::RELEASE));
                    }
                    other => panic!("expected keyboard event, got {other:?}"),
                }
            }
            other => panic!("expected fast-path event, got {other:?}"),
        }

        // KeyA released carries the RELEASE flag.
        let json: serde_json::Value =
            serde_json::from_str(r#"{"kind":"key","code":"KeyA","press":false}"#).unwrap();
        match map_input(&json) {
            Some(RdpInputEvent::FastPath(mut events)) => match events.remove(0) {
                FastPathInputEvent::KeyboardEvent(flags, _) => {
                    assert!(flags.contains(KeyboardFlags::RELEASE));
                }
                other => panic!("expected keyboard event, got {other:?}"),
            },
            other => panic!("expected fast-path event, got {other:?}"),
        }

        // Unknown code maps to None (caller emits a status note).
        let json: serde_json::Value =
            serde_json::from_str(r#"{"kind":"key","code":"KeyNonexistent","press":true}"#).unwrap();
        assert!(map_input(&json).is_none());
    }

    #[test]
    fn map_input_mouse() {
        // Left button down at (10, 20).
        let json: serde_json::Value =
            serde_json::from_str(r#"{"kind":"mouse","buttons":[1],"x":10,"y":20}"#).unwrap();
        match map_input(&json) {
            Some(RdpInputEvent::FastPath(mut events)) => match events.remove(0) {
                FastPathInputEvent::MouseEvent(pdu) => {
                    assert_eq!(pdu.x_position, 10);
                    assert_eq!(pdu.y_position, 20);
                    assert!(pdu.flags.contains(PointerFlags::LEFT_BUTTON));
                    assert!(pdu.flags.contains(PointerFlags::DOWN));
                    assert!(!pdu.flags.contains(PointerFlags::MOVE));
                }
                other => panic!("expected mouse event, got {other:?}"),
            },
            other => panic!("expected fast-path event, got {other:?}"),
        }

        // Plain move (no buttons) carries MOVE only.
        let json: serde_json::Value =
            serde_json::from_str(r#"{"kind":"mouse","buttons":[],"x":5,"y":6}"#).unwrap();
        match map_input(&json) {
            Some(RdpInputEvent::FastPath(mut events)) => match events.remove(0) {
                FastPathInputEvent::MouseEvent(pdu) => {
                    assert!(pdu.flags.contains(PointerFlags::MOVE));
                    assert!(!pdu.flags.contains(PointerFlags::DOWN));
                    assert_eq!((pdu.x_position, pdu.y_position), (5, 6));
                }
                other => panic!("expected mouse event, got {other:?}"),
            },
            other => panic!("expected fast-path event, got {other:?}"),
        }

        // Negative wheel: VERTICAL_WHEEL + WHEEL_NEGATIVE with negative units.
        let json: serde_json::Value =
            serde_json::from_str(r#"{"kind":"mouse","buttons":[],"wheel":-3,"x":1,"y":2}"#)
                .unwrap();
        match map_input(&json) {
            Some(RdpInputEvent::FastPath(mut events)) => match events.remove(0) {
                FastPathInputEvent::MouseEvent(pdu) => {
                    assert!(pdu.flags.contains(PointerFlags::VERTICAL_WHEEL));
                    assert!(pdu.flags.contains(PointerFlags::WHEEL_NEGATIVE));
                    assert_eq!(pdu.number_of_wheel_rotation_units, -3);
                }
                other => panic!("expected mouse event, got {other:?}"),
            },
            other => panic!("expected fast-path event, got {other:?}"),
        }

        // Resize maps to the Resize variant.
        let json: serde_json::Value =
            serde_json::from_str(r#"{"kind":"resize","width":1024,"height":768}"#).unwrap();
        match map_input(&json) {
            Some(RdpInputEvent::Resize {
                width,
                height,
                scale_factor,
                ..
            }) => {
                assert_eq!((width, height, scale_factor), (1024, 768, 1));
            }
            other => panic!("expected resize event, got {other:?}"),
        }
    }

    #[test]
    fn clipboard_redirection_is_enabled_in_built_config() {
        let opts = RdpOptions {
            host: "h".into(),
            port: 3389,
            user: Some("gateuser".into()),
            password: Some("gatepass".into()),
            domain: None,
            width: 1024,
            height: 768,
        };
        let config = build_config(&opts).expect("config builds");
        let ch = config.channels();
        assert!(matches!(
            ch.clipboard,
            ironrdp_client::config::ClipboardType::Enable
        ));
        assert!(!ch.clipboard_dvc);
        assert_eq!(
            (
                config.connector().desktop_size.width,
                config.connector().desktop_size.height
            ),
            (1024, 768)
        );
    }

    #[test]
    fn bulk_compression_is_disabled_in_built_config() {
        let opts = RdpOptions {
            host: "h".into(),
            port: 3389,
            user: Some("gateuser".into()),
            password: Some("gatepass".into()),
            domain: None,
            width: 1024,
            height: 768,
        };
        let config = build_config(&opts).expect("config builds");
        // xrdp compresses slow-path PDUs (e.g. the FontMap sent during the
        // Deactivation-Reactivation Sequence) once the client advertises bulk
        // compression and the session is up and running. IronRDP's connection
        // finalization state machine has no branch for compressed PDUs, so a
        // resize against such a server terminates the session. Not advertising
        // compression keeps every slow-path PDU plain; FastPath bitmap
        // compression is negotiated separately and stays available.
        assert!(config.connector().compression_type.is_none());
    }

    #[test]
    fn autologon_is_requested_when_user_and_password_are_present() {
        let opts = RdpOptions {
            host: "h".into(),
            port: 3389,
            user: Some("gateuser".into()),
            password: Some("gatepass".into()),
            domain: None,
            width: 1024,
            height: 768,
        };
        let config = build_config(&opts).expect("config builds");
        // Servers such as xrdp only auto-log-in when the client sets the
        // INFO_AUTOLOGON flag in the Client Info PDU; without it the session
        // stalls on the server's login screen even though credentials were
        // supplied (xrdp_wm_init: "no autologin / auto run detected").
        assert!(config.connector().autologon);
    }

    #[test]
    fn autologon_is_not_requested_with_an_empty_password() {
        let opts = RdpOptions {
            host: "h".into(),
            port: 3389,
            user: Some("gateuser".into()),
            password: Some(String::new()),
            domain: None,
            width: 1024,
            height: 768,
        };
        let config = build_config(&opts).expect("config builds");
        // An empty password cannot auto-log-in; leave the server's login
        // prompt to the user instead of sending a meaningless AUTOLOGON flag.
        assert!(!config.connector().autologon);
    }

    #[test]
    fn status_text_for_resize_fallback_events() {
        let text = |e: &RdpOutputEvent| rdp_status_text(e).unwrap_or_default();
        assert_eq!(
            text(&RdpOutputEvent::DisplayResizeFallback(
                DisplayResizeFallbackReason::DisplayControlUnavailable
            )),
            "resize: server has no display control; reconnecting with the new size"
        );
        assert_eq!(
            text(&RdpOutputEvent::DisplayResizeFallback(
                DisplayResizeFallbackReason::CapabilitiesTimedOut
            )),
            "resize: display control timed out; reconnecting with the new size"
        );
        assert_eq!(
            text(&RdpOutputEvent::DisplayResizeFallback(
                DisplayResizeFallbackReason::ReactivationTimedOut
            )),
            "resize: reactivation timed out; reconnecting with the new size"
        );
        assert_eq!(
            text(&RdpOutputEvent::MonitorLayoutRejected),
            "monitor layout rejected by the server"
        );
    }

    #[test]
    fn status_text_is_none_for_non_resize_events() {
        let img = RdpOutputEvent::Image {
            buffer: vec![0x00FF0000u32],
            width: std::num::NonZeroU16::new(1).unwrap(),
            height: std::num::NonZeroU16::new(1).unwrap(),
        };
        assert!(rdp_status_text(&img).is_none());
    }

    #[test]
    fn status_text_reports_terminated_session_error() {
        use ironrdp_session::{SessionError, SessionErrorExt as _};
        // Regression guard: a session that dies on an engine error must surface
        // a status instead of vanishing silently (Clean(0) with a frozen pane).
        let err = SessionError::general("deactivation-reactivation sequence step");
        let text = rdp_status_text(&RdpOutputEvent::Terminated(Err(err)))
            .expect("a terminated session error must surface a status");
        assert!(text.contains("session error"), "got: {text}");
        assert!(
            text.contains("deactivation-reactivation"),
            "status must carry the engine's error context, got: {text}"
        );
    }

    #[test]
    fn status_text_reports_server_initiated_disconnect() {
        use ironrdp_session::GracefulDisconnectReason;
        let text = rdp_status_text(&RdpOutputEvent::Terminated(Ok(
            GracefulDisconnectReason::ServerInitiated,
        )))
        .expect("a server disconnect must surface a status");
        assert!(text.contains("server initiated disconnect"), "got: {text}");
    }

    #[test]
    fn status_text_is_none_for_user_initiated_disconnect() {
        use ironrdp_session::GracefulDisconnectReason;
        // The user closed the pane themselves; narrating it back is noise.
        assert!(rdp_status_text(&RdpOutputEvent::Terminated(Ok(
            GracefulDisconnectReason::UserInitiated
        )))
        .is_none());
    }

    #[test]
    fn map_input_resize_scale() {
        // Explicit scale passes through.
        let json: serde_json::Value =
            serde_json::from_str(r#"{"kind":"resize","width":800,"height":600,"scale":2}"#)
                .unwrap();
        match map_input(&json) {
            Some(RdpInputEvent::Resize { scale_factor, .. }) => assert_eq!(scale_factor, 2),
            other => panic!("expected resize, got {other:?}"),
        }
        // Absent scale defaults to 1.
        let json: serde_json::Value =
            serde_json::from_str(r#"{"kind":"resize","width":800,"height":600}"#).unwrap();
        match map_input(&json) {
            Some(RdpInputEvent::Resize { scale_factor, .. }) => assert_eq!(scale_factor, 1),
            other => panic!("expected resize, got {other:?}"),
        }
        // Zero clamps to 1.
        let json: serde_json::Value =
            serde_json::from_str(r#"{"kind":"resize","width":800,"height":600,"scale":0}"#)
                .unwrap();
        match map_input(&json) {
            Some(RdpInputEvent::Resize { scale_factor, .. }) => assert_eq!(scale_factor, 1),
            other => panic!("expected resize, got {other:?}"),
        }
    }
}
