// Remote text editor (T7, 0.6.0): open a remote file in a modal textarea,
// edit, save back over SFTP with an overwrite prompt when the server-side
// file changed since open, and a dirty-state guard on every close attempt.
//
// Entry points (spec §2): double-click a FILE row (repurposed from download)
// and the context-menu Edit item. Directories keep cd-into; Download stays
// reachable via the context menu + toolbar (WCAG 2.5.7).
//
// Pure helpers (hasNulPrefix, needsOverwrite) are exported for the node test
// suite; the DOM flow lives in openEditor().
import { invoke, encodeB64, decodeB64, makeChannel } from './ipc.js';
import { t } from './i18n.js';
import { openModal, confirmModal } from './modals.js';

/// Server-side read cap (T2 enforces it via a stat-first check in sftp_read).
const EDIT_MAX = 2 * 1024 * 1024;

/// Gate aid: same dbg reporting channel every module uses.
function _dbg(msg) {
  try {
    invoke('report_js_error', { message: `dbg: ${msg}` }).catch(() => {});
  } catch (_) {}
}

/// Unique transfer token for sftp_upload_data / sftp_cancel (same role as
/// sftp.js's newToken; kept local so this module never imports the panel).
function newToken() {
  return `ed-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

/// Pure: does `bytes` look binary? A NUL byte anywhere in the first `n`
/// bytes (default: the first 8 KiB — enough to sniff every common container
/// while staying cheap for text files). Missing/empty input is not binary.
export function hasNulPrefix(bytes, n = 8 * 1024) {
  if (!bytes) return false;
  const len = Math.min(bytes.length, n);
  for (let i = 0; i < len; i++) {
    if (bytes[i] === 0) return true;
  }
  return false;
}

/// Pure: bytes -> { text, crlf }, or null when they are not valid UTF-8. A BOM
/// stays in the text (so it survives the save); `crlf` is true when every line
/// ending is CRLF — a textarea normalizes them to LF.
export function decodeText(bytes) {
  let text;
  try {
    text = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(bytes);
  } catch (_) {
    return null;
  }
  const lf = (text.match(/\n/g) || []).length;
  const crlf = (text.match(/\r\n/g) || []).length;
  return { text, crlf: crlf > 0 && crlf === lf };
}

/// Pure: textarea value -> bytes, restoring CRLF line endings.
export function encodeText(value, crlf) {
  return new TextEncoder().encode(crlf ? value.replace(/\r?\n/g, '\r\n') : value);
}

/// Pure: the save-time conflict decision (plan T7, N2 fallback chain).
/// `opened` = { mtime, size } snapshotted BEFORE the read; `current` = the
/// same fields re-stat'ed at save time.
/// - both stats carry neither mtime nor size -> true (always prompt);
/// - EITHER stat lacks mtime -> size-only compare (a missing size on one
///   side counts as "differs" — equality can't be proven);
/// - otherwise -> true when mtime differs OR size differs.
export function needsOverwrite(opened, current) {
  const o = opened || {};
  const c = current || {};
  const oHasM = o.mtime != null;
  const cHasM = c.mtime != null;
  const oHasS = o.size != null;
  const cHasS = c.size != null;
  if (!oHasM && !cHasM && !oHasS && !cHasS) return true;
  if (!oHasM || !cHasM) {
    if (!oHasS || !cHasS) return true; // one side can't prove its size
    return o.size !== c.size;
  }
  return o.mtime !== c.mtime || o.size !== c.size;
}

function dirname(p) {
  const i = p.lastIndexOf('/');
  if (i === -1) return '.';
  return i === 0 ? '/' : p.slice(0, i);
}

function basename(p) {
  const i = p.lastIndexOf('/');
  return i === -1 ? p : p.slice(i + 1);
}

/// Open the editor for one remote file. `onStatus(msg)` surfaces status-bar
/// text (the panel owns the status bar); `onSaved()` refreshes the listing
/// after a successful save. Resolves when the modal closes (saved or not).
export async function openEditor({ connId, path, name, onStatus, onSaved }) {
  const status = (msg) => {
    if (onStatus) onStatus(msg);
  };

  // 1. Snapshot BEFORE the read: the overwrite decision compares against
  //    this, not against the bytes we happen to have loaded.
  let st;
  try {
    st = await invoke('sftp_stat', { id: connId, path });
  } catch (e) {
    _dbg(`sftpedit stat error name=${name}: ${e}`);
    status(t('sftp.error', { error: e }));
    return;
  }
  const opened = { mtime: st.mtime ?? null, size: st.size ?? null };

  // 2. Read (cap enforced server-side; T2). "file too large: N bytes" ->
  //    status with the ACTUAL size parsed from the error string.
  let b64;
  try {
    b64 = await invoke('sftp_read', { id: connId, path, max: EDIT_MAX });
  } catch (e) {
    const m = /file too large: (\d+) bytes/.exec(String(e));
    if (m) {
      _dbg(`sftpedit toolarge name=${name} size=${m[1]}`);
      status(t('sftp.tooLarge', { size: m[1] }));
    } else {
      _dbg(`sftpedit read error name=${name}: ${e}`);
      status(t('sftp.error', { error: e }));
    }
    return;
  }

  // 3. Binary sniff: NUL in the first 8 KiB -> status only, no editor.
  const bytes = decodeB64(b64);
  if (hasNulPrefix(bytes)) {
    _dbg(`sftpedit binary name=${name}`);
    status(t('sftp.binary'));
    return;
  }

  // 4. Text. Only valid UTF-8 opens: a lossy decode would replace every
  //    ISO-8859-2/CP1250 letter for good on save. CRLF is restored on save.
  const file = decodeText(bytes);
  if (!file) {
    _dbg(`sftpedit notutf8 name=${name}`);
    status(t('sftp.notUtf8'));
    return;
  }
  const text = file.text;

  // 5. Editor modal: header = name (title) + remote path (body line);
  //    body = monospace textarea (file content is data — the visual-system
  //    mono carve-out); buttons Save (primary) / Cancel (ghost).
  const body = document.createElement('div');
  body.className = 'file-editor-body';
  const pathLine = document.createElement('div');
  pathLine.className = 'file-editor-path';
  pathLine.textContent = path;
  body.appendChild(pathLine);
  const ta = document.createElement('textarea');
  ta.id = 'file-editor-area';
  ta.className = 'file-editor-area';
  ta.value = text;
  ta.spellcheck = false;
  body.appendChild(ta);

  let dirty = false;
  let busy = false; // a save is in flight: block every close path
  let api = null; // { close, modal } from onReady

  ta.addEventListener('input', () => {
    dirty = true;
  });

  /// Dirty guard: confirm before throwing edits away. Returns true when the
  /// caller may close (never dirty, or the user confirmed the discard).
  const guardDiscard = async () => {
    if (!dirty) return true;
    _dbg(`sftpdiscard name=${name}`);
    const ok = await confirmModal({
      title: t('sftp.discard'),
      body: t('sftp.discardBody'),
      confirmLabel: t('sftp.discardBtn'),
      confirmKind: 'danger',
      cancelLabel: t('common.cancel'),
    });
    if (ok) {
      dirty = false;
      return true;
    }
    ta.focus(); // stay: focus back to the textarea
    return false;
  };

  /// Save: re-stat -> conflict decision -> (overwrite confirm) -> upload ->
  /// refresh -> close. Probe states: sftpoverwrite (prompt rendered),
  /// sftpsave state=done|error (terminal).
  const doSave = async (close) => {
    if (busy) return;
    busy = true;
    try {
      let cur;
      try {
        cur = await invoke('sftp_stat', { id: connId, path });
      } catch (e) {
        _dbg(`sftpsave name=${name} state=error: stat failed: ${e}`);
        status(t('sftp.error', { error: e }));
        return;
      }
      const current = { mtime: cur.mtime ?? null, size: cur.size ?? null };
      if (needsOverwrite(opened, current)) {
        _dbg(`sftpoverwrite name=${name}`);
        const ok = await confirmModal({
          title: t('sftp.overwrite'),
          body: t('sftp.overwriteBody'),
          confirmLabel: t('sftp.overwriteBtn'),
          confirmKind: 'danger',
          cancelLabel: t('common.cancel'),
        });
        if (!ok) {
          ta.focus();
          return;
        }
      }
      const buf = encodeText(ta.value, file.crlf);
      await invoke('sftp_upload_data', {
        id: connId,
        remoteDir: dirname(path),
        name: basename(path),
        dataB64: encodeB64(buf),
        token: newToken(),
        onProgress: makeChannel(() => {}),
      });
      _dbg(`sftpsave name=${name} state=done`);
      dirty = false;
      close('editor-save');
      if (onSaved) onSaved();
    } catch (e) {
      _dbg(`sftpsave name=${name} state=error: ${e}`);
      status(t('sftp.error', { error: e }));
    } finally {
      busy = false;
    }
  };

  // Escape closes openModal DIRECTLY (no pre-close hook), so the dirty guard
  // intercepts it in the capture phase: this listener is registered BEFORE
  // openModal mounts, hence runs first on the same node. stopImmediatePropagation
  // blocks openModal's own handler; the editor overlay must be the TOPMOST one
  // (a discard-confirm on top owns its own Escape). While a save is in
  // flight, every Escape is swallowed — closing mid-upload leaves a transfer
  // with no UI.
  const onKey = (ev) => {
    if (ev.key !== 'Escape') return;
    if (busy) {
      ev.preventDefault();
      ev.stopPropagation();
      return;
    }
    if (!api || !api.modal) return;
    const overlays = document.querySelectorAll('.modal-overlay');
    const top = overlays[overlays.length - 1];
    if (top !== api.modal.parentElement) return; // not topmost: pass through
    if (!dirty) return; // clean: let openModal close normally
    ev.preventDefault();
    ev.stopPropagation();
    guardDiscard().then((ok) => {
      if (ok && api) api.close(null);
    });
  };
  document.addEventListener('keydown', onKey, true);

  try {
    await openModal({
      title: name,
      bodyEl: body,
      buttons: [
        {
          id: 'editor-save',
          label: t('common.save'),
          kind: 'primary',
          onClick: (close) => doSave(close),
        },
        {
          id: 'editor-cancel',
          label: t('common.cancel'),
          kind: 'ghost',
          onClick: (close) => {
            if (busy) return;
            guardDiscard().then((ok) => {
              if (ok) close(null);
            });
          },
        },
      ],
      onReady: (a) => {
        api = a;
        // Caret deterministically at the end so gate-typed text appends.
        ta.setSelectionRange(text.length, text.length);
        ta.focus();
        _dbg(`sftpedit open name=${name} chars=${text.length}`);
      },
    });
  } finally {
    document.removeEventListener('keydown', onKey, true);
    // Gate aid: the editor modal's lifecycle end (saved, cancelled or
    // discarded) — lets gates tell editor closes from other modal closes.
    _dbg(`sftpedit close name=${name}`);
  }
}
