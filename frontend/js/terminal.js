// TerminalPane: one xterm.js terminal bound to one backend terminal id.
import { invoke, makeChannel, encodeB64, listenEvent } from './ipc.js';
import { state, emit } from './state.js';
import { t } from './i18n.js';
// 0.6.2: coalesce resize_terminal sends while a panel drag is in flight.
import { throttleTrailing } from './resize.js';

/// base64 -> Uint8Array is in ipc.js; module-local report helper for the
/// permanent T8 diagnostics (gates filter `dbg:` lines from error checks).
function _report(message) {
  try {
    invoke('report_js_error', { message }).catch(() => {});
  } catch (_) {
    /* non-Tauri context: keep the hook inert */
  }
}

/// T8 (0.2.0): plan a paste. Multi-line text asks for confirmation first.
/// CRLF and lone CR each count as ONE line break; a trailing break does not
/// add a phantom line. Pure — pinned by scripts/paste-plan-check.mjs.
export function planPaste(text) {
  const s = String(text ?? '');
  const normalized = s.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  if (!normalized.includes('\n')) return { multiline: false, lines: 1 };
  const segs = normalized.split('\n');
  let lines = segs.length;
  if (segs[lines - 1] === '') lines -= 1;
  if (lines <= 1) return { multiline: false, lines: Math.max(lines, 1) };
  return { multiline: true, lines };
}

/// Color schemes. Each entry carries the xterm.js theme fields directly:
/// named ANSI keys (black..brightWhite) plus `extendedAnsi` for the
/// 256-color extensions (F2: xterm reads those keys; a flat `ansi` array
/// was silently ignored). Bright variants are derived from the 8 base
/// hues by progressive lightening toward white.
function brighten(hex, t) {
  const n = parseInt(hex.slice(1), 16);
  const r = (n >> 16) & 0xff;
  const g = (n >> 8) & 0xff;
  const b = n & 0xff;
  const mix = (c) => Math.round(c + (255 - c) * t);
  const clamp = (c) => Math.max(0, Math.min(255, c));
  return '#' + [clamp(mix(r)), clamp(mix(g)), clamp(mix(b))]
    .map((c) => c.toString(16).padStart(2, '0'))
    .join('');
}

function scheme(bg, fg, cursor, base16, bright16) {
  // Bright hues: schemes copied from Tabby's catalog (0.4.4) ship explicit
  // brights — its color schemes define all 16 ANSI slots — and use them
  // verbatim (fidelity to the source palette wins over derivation). Legacy
  // schemes derive a bright palette by progressive lightening toward white:
  // three steps per base hue, kept in hue order so the extendedAnsi
  // overrides stay grouped by hue.
  let bright;
  if (bright16) {
    bright = bright16.slice();
  } else {
    bright = [];
    for (let i = 0; i < 8; i++) {
      bright.push(brighten(base16[i], 0.3));
      bright.push(brighten(base16[i], 0.55));
      bright.push(brighten(base16[i], 0.8));
    }
  }
  return {
    background: bg,
    foreground: fg,
    cursor,
    black: base16[0],
    red: base16[1],
    green: base16[2],
    yellow: base16[3],
    blue: base16[4],
    magenta: base16[5],
    cyan: base16[6],
    white: base16[7],
    brightBlack: bright[0],
    brightRed: bright[1],
    brightGreen: bright[2],
    brightYellow: bright[3],
    brightBlue: bright[4],
    brightMagenta: bright[5],
    brightCyan: bright[6],
    brightWhite: bright[7],
    // Fills xterm's 256-color extension range (codes 16..39 here).
    extendedAnsi: bright,
  };
}

export const PALETTES = {
  // 0.4.3 "full color": MobaXterm-style palette, sampled from the user's
  // terminal-colors screenshot (mid-saturation hues: salmon red, leaf green,
  // olive yellow, violet blue, orchid magenta, teal cyan). Background stays
  // #111111: ten UI gates anchor the canvas-paint check at (17,17,17);
  // xterm.js themes carry 8 ANSI slots (no separate bright/bold hues).
  dark: scheme('#111111', '#eeeeee', '#eeeeee', [
    '#6e6e6e', '#e05252', '#45d168', '#b7b744', '#8e6cd8', '#c760c7', '#3cb9cc', '#e9e9e9',
  ]),
  light: scheme('#ffffff', '#1a1a1a', '#1a1a1a', [
    '#24292e', '#cf222e', '#22863a', '#b08800', '#0969da', '#5a32a3', '#0598bc', '#6a737d',
  ]),
  'solarized-dark': scheme('#002b36', '#839496', '#93a1a1', [
    '#073642', '#dc322f', '#859900', '#b58900', '#268bd2', '#d33682', '#2aa198', '#eee8d5',
  ]),
  'solarized-light': scheme('#fdf6e3', '#657b83', '#586e75', [
    '#eee8d5', '#dc322f', '#859900', '#b58900', '#268bd2', '#6c71c4', '#2aa198', '#073642',
  ]),
  monokai: scheme('#272822', '#f8f8f2', '#f8f8f2', [
    '#49483e', '#f92672', '#a6e22e', '#f4bf75', '#66d9ef', '#ae81ff', '#a1efe4', '#f8f8f2',
  ]),
  tango: scheme('#1e1e24', '#d3d7cf', '#d3d7cf', [
    '#000000', '#cc0000', '#4e9a06', '#c4a000', '#3465a4', '#75507b', '#06989a', '#d3d7cf',
  ]),
  // 0.4.4 "Tabby set": eleven schemes copied verbatim from Tabby's catalog
  // (tabby-community-color-schemes, MIT), Xresources color0..15 mapped to
  // the eight base + eight bright slots. Explicit bright16 keeps them
  // faithful; '3024-night' derives brights because its catalog file's
  // color9..14 slots are corrupted by the XRDB generator (grays, not hues).
  dracula: scheme('#1e1f29', '#f8f8f2', '#bbbbbb', [
    '#000000', '#ff5555', '#50fa7b', '#f1fa8c', '#bd93f9', '#ff79c6', '#8be9fd', '#bbbbbb',
  ], [
    '#555555', '#ff5555', '#50fa7b', '#f1fa8c', '#bd93f9', '#ff79c6', '#8be9fd', '#ffffff',
  ]),
  nord: scheme('#2e3440', '#d8dee9', '#d8dee9', [
    '#3b4252', '#bf616a', '#a3be8c', '#ebcb8b', '#81a1c1', '#b48ead', '#88c0d0', '#e5e9f0',
  ], [
    '#373e4d', '#94545d', '#809575', '#b29e75', '#68809a', '#8c738c', '#6d96a5', '#aeb3bb',
  ]),
  iceberg: scheme('#161821', '#c6c8d1', '#c6c8d1', [
    '#1e2132', '#e27878', '#b4be82', '#e2a478', '#84a0c6', '#a093c7', '#89b8c2', '#c6c8d1',
  ], [
    '#6b7089', '#e98989', '#c0ca8e', '#e9b189', '#91acd1', '#ada0d3', '#95c4ce', '#d2d4de',
  ]),
  'rose-pine': scheme('#191724', '#e0def4', '#555169', [
    '#26233a', '#eb6f92', '#31748f', '#f6c177', '#9ccfd8', '#c4a7e7', '#ebbcba', '#e0def4',
  ], [
    '#6e6a86', '#eb6f92', '#31748f', '#f6c177', '#9ccfd8', '#c4a7e7', '#ebbcba', '#e0def4',
  ]),
  'tokyo-night': scheme('#1a1b26', '#c0caf5', '#c0caf5', [
    '#15161e', '#f7768e', '#9ece6a', '#e0af68', '#7aa2f7', '#bb9af7', '#7dcfff', '#a9b1d6',
  ], [
    '#414868', '#f7768e', '#9ece6a', '#e0af68', '#7aa2f7', '#bb9af7', '#7dcfff', '#c0caf5',
  ]),
  'tokyo-night-day': scheme('#e1e2e7', '#3760bf', '#3760bf', [
    '#e9e9ed', '#f52a65', '#587539', '#8c6c3e', '#2e7de9', '#9854f1', '#007197', '#6172b0',
  ], [
    '#a1a6c5', '#f52a65', '#587539', '#8c6c3e', '#2e7de9', '#9854f1', '#007197', '#3760bf',
  ]),
  'gruvbox-dark': scheme('#1e1e1e', '#e6d4a3', '#bbbbbb', [
    '#161819', '#f73028', '#aab01e', '#f7b125', '#719586', '#c77089', '#7db669', '#faefbb',
  ], [
    '#7f7061', '#be0f17', '#868715', '#cc881a', '#377375', '#a04b73', '#578e57', '#e6d4a3',
  ]),
  'one-half-dark': scheme('#282c34', '#dcdfe4', '#a3b3cc', [
    '#282c34', '#e06c75', '#98c379', '#e5c07b', '#61afef', '#c678dd', '#56b6c2', '#dcdfe4',
  ], [
    '#282c34', '#e06c75', '#98c379', '#e5c07b', '#61afef', '#c678dd', '#56b6c2', '#dcdfe4',
  ]),
  argonaut: scheme('#0e1019', '#fffaf4', '#ff0018', [
    '#232323', '#ff000f', '#8ce10b', '#ffb900', '#008df8', '#6d43a6', '#00d8eb', '#ffffff',
  ], [
    '#444444', '#ff2740', '#abe15b', '#ffd242', '#0092ff', '#9a5feb', '#67fff0', '#ffffff',
  ]),
  cobalt2: scheme('#132738', '#ffffff', '#f0cc09', [
    '#000000', '#ff0000', '#38de21', '#ffe50a', '#1460d2', '#ff005d', '#00bbbb', '#bbbbbb',
  ], [
    '#555555', '#f40e17', '#3bd01d', '#edc809', '#5555ff', '#ff55ff', '#6ae3fa', '#ffffff',
  ]),
  '3024-night': scheme('#090300', '#a5a2a2', '#a5a2a2', [
    '#090300', '#db2d20', '#01a252', '#fded02', '#01a0e4', '#a16a94', '#b5e4f4', '#a5a2a2',
  ]),
};

export function paletteFor(name) {
  return PALETTES[name] || PALETTES.dark;
}

function xtermOptions(settings) {
  const pal = paletteFor(settings?.color_scheme || 'dark');
  return {
    fontFamily: settings?.font_family || "'Cascadia Mono','Consolas','DejaVu Sans Mono',monospace",
    fontSize: settings?.font_size || 13,
    scrollback: settings?.scrollback ?? 5000,
    cursorBlink: true,
    // F2: pass the whole palette object — xterm reads the named ANSI keys
    // and extendedAnsi from the theme directly.
    theme: { ...pal },
  };
}

/// Ask the user to verify a host key. Resolves with the user's decision
/// (true = accept and remember, false = reject). When `oldFingerprint` is
/// set (F5) the stored key CHANGED: warn with both fingerprints and make
/// Reject the focused default; an unknown host focuses Accept as before.
/// Module-level (F7) so connections without a terminal pane — the SFTP panel
/// opens SSH connections whose id matches no pane — can use the same prompt;
/// the backend resolves the answer by fingerprint regardless of the issuer.
export function askHostKey(host, fingerprint, oldFingerprint) {
  return new Promise((resolve) => {
    const overlay = document.createElement('div');
    overlay.className = 'modal-overlay';
    const modal = document.createElement('div');
    modal.className = 'modal';

    const changed = Boolean(oldFingerprint);
    const title = document.createElement('h3');
    title.textContent = changed ? t('term.hostkeyChanged') : t('term.hostkeyUnknown');
    modal.appendChild(title);

    const body = document.createElement('p');
    body.className = 'hostkey-text';
    body.textContent = changed
      ? t('term.hostkeyChangedBody', { host, stored: oldFingerprint, presented: fingerprint })
      : t('term.hostkeyUnknownBody', { host, fingerprint });
    modal.appendChild(body);

    const buttons = document.createElement('div');
    buttons.className = 'form-buttons';
    const reject = document.createElement('button');
    reject.type = 'button';
    reject.textContent = t('term.reject');
    const accept = document.createElement('button');
    accept.type = 'button';
    accept.textContent = t('term.accept');
    buttons.appendChild(reject);
    buttons.appendChild(accept);
    modal.appendChild(buttons);

    const finish = async (ok) => {
      overlay.remove();
      // T7 (0.2.0): gate-visible proof the modal is gone — a jump plus a
      // target can raise one modal each, so the headless gate balances
      // opened-vs-closed counts instead of guessing.
      invoke('report_js_error', { message: 'dbg: hostkey closed' }).catch(() => {});
      try {
        await invoke('verify_host', { host, fingerprint, accept: ok });
      } catch {
        // best effort
      }
      resolve(ok);
    };
    accept.addEventListener('click', () => finish(true));
    reject.addEventListener('click', () => finish(false));

    overlay.appendChild(modal);
    document.body.appendChild(overlay);
    // F5: a changed key is the risky case — Reject is the safe default.
    (changed ? reject : accept).focus();
    // T7 (0.2.0): report the Accept button rect into rusticterm.log so the
    // headless gate can click it — an unanswered host-key modal blocks the
    // connection (and with it every forwarding) indefinitely.
    try {
      const r = accept.getBoundingClientRect();
      invoke('report_js_error', {
        message:
          `dbg: hostkey accept x=${Math.round(r.x)} y=${Math.round(r.y)}` +
          ` w=${Math.round(r.width)} h=${Math.round(r.height)}`,
      }).catch(() => {});
    } catch (_) {}
  });
}

export class TerminalPane {
  constructor() {
    this.term = null;
    this.fitAddon = null;
    this.terminalId = null;
    this.disposed = false;
    this.dead = false;
    this.spec = null;
    this.hostEl = null;
    this._onResizeBound = null;
    this._onDataBound = null;
    this._selCopyTimer = 0;
    this._exitedEl = null;
    this.onExitCb = null; // set by TabManager to render dead state
    this.ownerPane = null; // set by TabManager; terminalId stays synced to it on every connect
    // 0.6.2 (Marek): while a panel resize drag is active the ResizeObserver
    // fires every frame — throttle the backend resize sends (100 ms trailing);
    // setDragResize(false) lands the final exact resize immediately.
    this._dragResizing = false;
    this._resizeThrottled = throttleTrailing(() => this._pushResize(), 100);
  }

  /// 0.6.2: drag mode on/off (app.js handle drags). Off = final fit + send.
  setDragResize(active) {
    const on = !!active;
    if (this._dragResizing === on) return;
    this._dragResizing = on;
    if (!on) this._fitAndResize();
  }

  /// Send the current cols/rows to the backend (no fit — the caller fitted).
  _pushResize() {
    if (this.terminalId && this.term) {
      invoke('resize_terminal', {
        id: this.terminalId,
        cols: this.term.cols,
        rows: this.term.rows,
      }).catch(() => {});
    }
  }

  /// Create and open the xterm instance inside `hostEl`.
  attach(hostEl, settings) {
    this.hostEl = hostEl;
    const { Terminal } = window;
    this.term = new Terminal(xtermOptions(settings));
    this.fitAddon = new window.FitAddon.FitAddon();
    this.term.loadAddon(this.fitAddon);
    this.term.open(hostEl);
    this._fitAndResize();
    this._onResizeBound = () => this._fitAndResize();
    window.addEventListener('resize', this._onResizeBound);
    // Splits and the SFTP panel change the pane width without a window resize.
    this._resizeObserver = new ResizeObserver(() => {
      cancelAnimationFrame(this._fitFrame);
      this._fitFrame = requestAnimationFrame(() => this._fitAndResize());
    });
    this._resizeObserver.observe(hostEl);
    this._onDataBound = (data) => {
      const enc = new TextEncoder();
      this.sendInput(enc.encode(data));
    };
    this.term.onData(this._onDataBound);

    // 2026-12-30 (user choice): X11-PRIMARY-style auto-copy — every
    // selection also lands in the system clipboard, so mouse copy is just
    // "select". Debounced: dragging fires the event on every mousemove.
    this._onSelChangeBound = () => {
      clearTimeout(this._selCopyTimer);
      this._selCopyTimer = setTimeout(() => {
        const sel = this.term ? this.term.getSelection() : '';
        if (sel) {
          _report(`dbg: selcopy ${sel.length} chars`);
          this._sysCopy(sel);
        }
      }, 250);
    };
    this.term.onSelectionChange(this._onSelChangeBound);

    // T8 (0.2.0): intercept native paste events before xterm's own textarea
    // handler so multi-line pastes route through the confirmation modal.
    this._onPasteBound = (e) => {
      if (!(e.target instanceof Element) || !e.target.closest('.xterm')) return;
      e.preventDefault();
      e.stopPropagation();
      const text =
        (e.clipboardData && e.clipboardData.getData('text/plain')) ||
        (e.clipboardData && e.clipboardData.getData('text')) ||
        '';
      this.handlePastedText(text);
    };
    document.addEventListener('paste', this._onPasteBound, true);

    // T8: right-click menu on the terminal surface — Copy / Paste.
    this._onCtxBound = (e) => {
      e.preventDefault();
      // 2026-12-30 (user gesture): with a selection present, right-click
      // re-inserts the selected text at the cursor straight away — faster
      // than the menu (multi-line goes through the paste warning modal).
      // Without a selection the Copy/Paste menu opens as before.
      const sel = this.term ? this.term.getSelection() : '';
      if (sel) {
        _report(`dbg: selpaste ${sel.length} chars`);
        this.handlePastedText(sel);
        return;
      }
      this._showTermMenu(e.clientX, e.clientY);
    };
    hostEl.addEventListener('contextmenu', this._onCtxBound);
  }

  /// T8 (0.2.0): gate-visible terminal geometry probe, re-reported on every
  /// fit so the headless gate always sees laid-out coordinates (the probe at
  /// attach() time fires before layout and reads zeros).
  _reportTermRect() {
    if (!this.hostEl) return;
    try {
      const r = this.hostEl.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) return;
      _report(
        `dbg: termrect x=${Math.round(r.x)} y=${Math.round(r.y)}` +
        ` w=${Math.round(r.width)} h=${Math.round(r.height)}`
      );
    } catch (_) {}
  }

  /// T8 (0.2.0): Copy / Paste context menu over a terminal pane. Rect of the
  /// Copy item is reported for the headless gate (class .ctx-menu carries CSS
  /// zoom, so only getBoundingClientRect matches pixels).
  _showTermMenu(cx, cy) {
    const menu = document.createElement('div');
    menu.className = 'ctx-menu';
    menu.style.left = `${cx}px`;
    menu.style.top = `${cy}px`;
    const hasSel = this.term ? !!this.term.getSelection() : false;
    const copy = document.createElement('div');
    copy.className = 'ctx-item';
    copy.textContent = t('term.copy');
    if (!hasSel) copy.classList.add('ctx-item-disabled');
    copy.addEventListener('click', () => {
      this.copySelection();
      menu.remove();
    });
    const paste = document.createElement('div');
    paste.className = 'ctx-item';
    paste.textContent = t('term.paste');
    paste.addEventListener('click', () => {
      this.pasteClipboard();
      menu.remove();
    });
    menu.appendChild(copy);
    menu.appendChild(paste);
    document.body.appendChild(menu);
    try {
      const r = copy.getBoundingClientRect();
      _report(
        `dbg: termctx copy x=${Math.round(r.x)} y=${Math.round(r.y)}` +
        ` w=${Math.round(r.width)} h=${Math.round(r.height)}`
      );
    } catch (_) {}
    // 2026-12-30: paste-item rect too, so gates can click the menu path
    // (right-click Copy/Paste) without guessing offsets.
    try {
      const r = paste.getBoundingClientRect();
      _report(
        `dbg: termctx paste x=${Math.round(r.x)} y=${Math.round(r.y)}` +
        ` w=${Math.round(r.width)} h=${Math.round(r.height)}`
      );
    } catch (_) {}
    const close = () => menu.remove();
    window.addEventListener('click', close, { once: true });
  }

  /// T8 (0.2.0): copy the current selection. Native bridge first (see
  /// clip_write in lib.rs): the webviews block navigator.clipboard, so the
  /// async API and the execCommand fallback stay as secondary paths.
  copySelection() {
    const sel = this.term ? this.term.getSelection() : '';
    if (!sel) return false;
    _report(`dbg: copy ${sel.length} chars`);
    return this._sysCopy(sel).then((ok) => {
      if (ok) return true;
      if (navigator.clipboard && navigator.clipboard.writeText) {
        return navigator.clipboard
          .writeText(sel)
          .then(() => true)
          .catch(() => this._legacyCopy(sel));
      }
      return this._legacyCopy(sel);
    });
  }

  /// 2026-12-30: native clipboard writes (arboard per-OS backend).
  async _sysCopy(text) {
    try {
      await invoke('clip_write', { text });
      return true;
    } catch (e) {
      _report(`dbg: clip write failed ${e}`);
      return false;
    }
  }

  /// 2026-12-30: native clipboard reads; null when unavailable.
  async _sysPaste() {
    try {
      const text = await invoke('clip_read');
      return typeof text === 'string' ? text : null;
    } catch (e) {
      _report(`dbg: clip read failed ${e}`);
      return null;
    }
  }

  _legacyCopy(text) {
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    let ok;
    try {
      ok = document.execCommand('copy');
    } catch (_) {
      ok = false;
    }
    ta.remove();
    return ok;
  }

  /// T8: paste from the clipboard through the same warning path as native
  /// paste events. Native bridge first (WebView2/WebKitGTK block the async
  /// clipboard), readText as fallback. Returns what happened for gates/tests.
  async pasteClipboard() {
    let text = await this._sysPaste();
    if (text === null) {
      try {
        text = await navigator.clipboard.readText();
      } catch (_) {
        // No clipboard here at all; Ctrl+V still works through the native
        // paste-event path installed in attach().
        _report('dbg: paste clipboard unavailable');
        return 'unavailable';
      }
    }
    return this.handlePastedText(text);
  }

  /// T8: single funnel for every paste (native event or clipboard read).
  /// Multi-line text raises the confirmation modal; single-line goes in at
  /// once. Returns 'sent' | 'cancelled' | 'empty'.
  handlePastedText(text) {
    if (!text) return 'empty';
    const plan = planPaste(text);
    if (!plan.multiline) {
      this.sendInput(new TextEncoder().encode(text));
      _report('dbg: paste sent single');
      return 'sent';
    }
    return new Promise((resolve) => {
      const overlay = document.createElement('div');
      overlay.className = 'modal-overlay';
      const modal = document.createElement('div');
      modal.className = 'modal';
      const title = document.createElement('h3');
      title.textContent = t('term.pasteWarn', { n: plan.lines });
      modal.appendChild(title);
      const preview = document.createElement('pre');
      preview.className = 'paste-preview';
      preview.textContent =
        text.length > 400 ? `${text.slice(0, 400)}\u2026` : text;
      modal.appendChild(preview);
      const buttons = document.createElement('div');
      buttons.className = 'form-buttons';
      const cancel = document.createElement('button');
      cancel.type = 'button';
      cancel.textContent = t('common.cancel');
      const ok = document.createElement('button');
      ok.type = 'button';
      ok.textContent = t('common.confirm');
      buttons.appendChild(cancel);
      buttons.appendChild(ok);
      modal.appendChild(buttons);
      const finish = (sent) => {
        overlay.remove();
        _report(
          `dbg: paste warning ${sent ? 'confirmed' : 'cancelled'} lines=${plan.lines}`
        );
        if (sent) this.sendInput(new TextEncoder().encode(text));
        resolve(sent ? 'sent' : 'cancelled');
      };
      ok.addEventListener('click', () => finish(true));
      cancel.addEventListener('click', () => finish(false));
      overlay.appendChild(modal);
      document.body.appendChild(overlay);
      ok.focus();
      _report(`dbg: paste warning shown lines=${plan.lines}`);
      // T8: gate clicks these by rect (modal carries CSS zoom, so only
      // getBoundingClientRect matches pixels).
      try {
        const rc = cancel.getBoundingClientRect();
        const ro = ok.getBoundingClientRect();
        _report(
          `dbg: paste modal cancel x=${Math.round(rc.x)} y=${Math.round(rc.y)}` +
          ` w=${Math.round(rc.width)} h=${Math.round(rc.height)}`
        );
        _report(
          `dbg: paste modal confirm x=${Math.round(ro.x)} y=${Math.round(ro.y)}` +
          ` w=${Math.round(ro.width)} h=${Math.round(ro.height)}`
        );
      } catch (_) {}
    });
  }

  /// T8 (0.2.0): Ctrl+F buffer-search overlay. Searches term.buffer.active
  /// from the cursor line downwards/upwards with wrap-around; scrolls the
  /// match into view and selects it so xterm paints the highlight (no search
  /// addon vendored). Esc or re-open closes.
  openSearch() {
    if (!this.term) return;
    if (this._searchEl) {
      this._searchClose();
      return;
    }
    const overlay = document.createElement('div');
    overlay.className = 'search-overlay';
    const input = document.createElement('input');
    input.type = 'text';
    input.placeholder = t('term.find');
    const prev = document.createElement('button');
    prev.type = 'button';
    // 2026-12-30: text glyphs → inline SVG (visual-system spec: no text
    // glyphs in chrome). Chevrons for prev/next, × for close.
    prev.innerHTML =
      '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M15 18l-6-6 6-6"/></svg>';
    prev.title = t('term.prev');
    const next = document.createElement('button');
    next.type = 'button';
    next.innerHTML =
      '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M9 18l6-6-6-6"/></svg>';
    next.title = t('term.next');
    const count = document.createElement('span');
    count.className = 'search-count';
    const closeBtn = document.createElement('button');
    closeBtn.type = 'button';
    closeBtn.innerHTML =
      '<svg viewBox="0 0 24 24" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" aria-hidden="true"><path d="M6 6l12 12M18 6L6 18"/></svg>';
    closeBtn.title = t('common.cancel');
    overlay.appendChild(input);
    overlay.appendChild(prev);
    overlay.appendChild(next);
    overlay.appendChild(count);
    overlay.appendChild(closeBtn);
    document.body.appendChild(overlay);
    this._searchEl = overlay;
    this._searchInput = input;
    this._searchCount = count;
    this._searchMatches = [];
    this._searchIdx = -1;
    const close = () => {
      overlay.remove();
      this._searchEl = null;
      this._searchClose = null;
      if (this.term) this.term.clearSelection();
      _report('dbg: search closed');
    };
    this._searchClose = close;
    input.focus();
    _report('dbg: search opened');
    input.addEventListener('input', () => this._searchRun(input.value, 1));
    next.addEventListener('click', () => this._searchStep(1));
    prev.addEventListener('click', () => this._searchStep(-1));
    closeBtn.addEventListener('click', close);
    input.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') {
        e.preventDefault();
        this._searchStep(e.shiftKey ? -1 : 1);
      } else if (e.key === 'Escape') {
        e.preventDefault();
        close();
      }
    });
  }

  _searchRun(query) {
    const buf = this.term.buffer.active;
    this._searchMatches = [];
    if (query) {
      const q = query.toLowerCase();
      for (let i = 0; i < buf.length; i += 1) {
        const line = buf.getLine(i);
        if (!line) continue;
        const text = line.translateToString(true);
        const lower = text.toLowerCase();
        let c = lower.indexOf(q);
        while (c >= 0) {
          this._searchMatches.push({ row: i, col: c });
          c = lower.indexOf(q, c + 1);
        }
      }
    }
    this._searchIdx = -1;
    this._searchCount.textContent = query
      ? this._searchMatches.length
        ? t('term.matchOf', { i: 0, n: this._searchMatches.length })
        : t('term.noMatch')
      : '';
    _report(`dbg: search query="${query}" matches=${this._searchMatches.length}`);
    if (this._searchMatches.length) this._searchStep(1);
    else this.term.clearSelection();
  }

  _searchStep(dir) {
    const m = this._searchMatches;
    if (!m || !m.length) return;
    if (this._searchIdx < 0) {
      // First step: pick the first match strictly after the cursor when
      // going down, the last one strictly before it when going up.
      const buf = this.term.buffer.active;
      const abs = buf.viewportY + buf.cursorY;
      let best = -1;
      if (dir >= 0) {
        for (let i = 0; i < m.length; i += 1) {
          if (m[i].row > abs) {
            best = i;
            break;
          }
        }
        if (best < 0) best = 0; // wrap to the top
      } else {
        for (let i = m.length - 1; i >= 0; i -= 1) {
          if (m[i].row < abs) {
            best = i;
            break;
          }
        }
        if (best < 0) best = m.length - 1; // wrap to the bottom
      }
      this._searchIdx = best;
    } else {
      this._searchIdx = (this._searchIdx + dir + m.length) % m.length;
    }
    const hit = m[this._searchIdx];
    this._revealAndSelect(hit);
    this._searchCount.textContent = t('term.matchOf', {
      i: this._searchIdx + 1,
      n: m.length,
    });
    _report(
      `dbg: search hit row=${hit.row} col=${hit.col} of=${this._searchIdx + 1}/${m.length}`
    );
  }

  _revealAndSelect(hit) {
    const term = this.term;
    const buf = term.buffer.active;
    const top = buf.viewportY; // absolute index of the viewport's top row
    const rows = term.rows;
    if (hit.row < top || hit.row >= top + rows) {
      term.scrollLines(hit.row - top);
    }
    // select(column, row, length) with a viewport-relative row; xterm then
    // renders the highlight itself.
    const rel = hit.row - term.buffer.active.viewportY;
    if (rel >= 0 && rel < rows) {
      term.select(hit.col, rel, (this._searchInput?.value || '').length);
    }
  }

  /// Apply updated settings live (theme / font). Scrollback change needs a
  /// re-open, which we skip: it only affects new sessions.
  applySettings(settings) {
    if (!this.term) return;
    const pal = paletteFor(settings?.color_scheme || 'dark');
    this.term.options.fontFamily = settings?.font_family || this.term.options.fontFamily;
    this.term.options.fontSize = settings?.font_size || this.term.options.fontSize;
    // F2: live theme update uses the same named-key palette object.
    this.term.options.theme = { ...pal };
    this._fitAndResize();
  }

  _fitAndResize() {
    if (!this.fitAddon || !this.term) return;
    try {
      this.fitAddon.fit();
    } catch {
      // container may be hidden; skip
    }
    this._reportTermRect();
    // 0.6.2: gate probe — the cols/rows the backend terminal runs with
    // (additive dbg line; the panel-size gate asserts cols shrink when the
    // file panel is widened).
    if (this.terminalId) {
      _report(`dbg: termsize cols=${this.term.cols} rows=${this.term.rows}`);
    }
    if (!this.terminalId || !this.term) return;
    // 0.6.2: during a panel drag the observer fires every frame — coalesce
    // the backend sends; the final one lands via setDragResize(false).
    if (this._dragResizing) this._resizeThrottled();
    else this._pushResize();
  }

  fitAndResize() {
    this._fitAndResize();
  }

  /// Connect to a backend terminal running `spec`. Resolves with the id.
  /// `sessionId` (optional) lets the backend recover the password from the
  /// OS keyring when the spec carries none (Task 11).
  /// T5 (0.3.0): resolves only once the connection is ESTABLISHED (first data
  /// chunk) — open_terminal returns as soon as the backend task spawns, so a
  /// dead sshd would otherwise "succeed" at invoke level and only fail via a
  /// later term-exit. The auto-reconnect scheduler depends on the real verdict.
  async connect(spec, settings, sessionId) {
    this.spec = spec;
    this.dead = false;
    this.sessionId = sessionId || null;
    this._clearExited();
    const channel = makeChannel((chunk) => this._handleChunk(chunk));
    const cols = this.term ? this.term.cols : 80;
    const rows = this.term ? this.term.rows : 24;
    // Arm the gate BEFORE open: fast-failing backends exit before the invoke
    // result lands (see the term-exit handler's retry loop in app.js).
    const established = this._awaitEstablished();
    this.terminalId = await invoke('open_terminal', {
      spec,
      size: [cols, rows],
      sessionId: sessionId || null,
      onChunk: channel,
    });
    if (this._estWaiter) this._estWaiter.matchId(this.terminalId);
    // 0.6.2: the pane may have been resized/hidden while the backend came
    // up — re-fit now so the visible grid matches the container (and the
    // gate gets its cols baseline without waiting for an incidental resize).
    this._fitAndResize();
    // Keep the owning pane's id in sync on every connect (initial AND
    // reconnect), so term-exit / host-key lookups by terminalId never miss.
    if (this.ownerPane) this.ownerPane.terminalId = this.terminalId;
    await established;
    // T6 (0.3.0): periodic scrollback persistence while the session lives.
    this._startScrollbackTimer();
  }

  /// T6 (0.3.0): the last ≤5000 buffer lines as plain strings (tail order).
  snapshotScrollback() {
    if (!this.term) return [];
    const buf = this.term.buffer.active;
    const n = Math.min(buf.length, 5000);
    const out = [];
    for (let i = buf.length - n; i < buf.length; i++) {
      const line = buf.getLine(i);
      out.push(line ? line.translateToString(true) : '');
    }
    return out;
  }

  _saveScrollback() {
    const sid = this.sessionId;
    if (!sid) return;
    const lines = this.snapshotScrollback();
    _report(`dbg: sb-save n=${lines.length}`);
    invoke('save_scrollback', { sessionId: sid, lines }).catch(() => {});
  }

  _startScrollbackTimer() {
    this._stopScrollbackTimer();
    if (!this.sessionId) return; // quick-connect panes: no session, no persistence
    this._sbTimer = setInterval(() => this._saveScrollback(), 10000);
  }

  _stopScrollbackTimer() {
    if (this._sbTimer) {
      clearInterval(this._sbTimer);
      this._sbTimer = null;
    }
  }

  /// T5 (0.3.0): establishment gate for connect(). Resolves on the first data
  /// chunk; rejects when an Error term-exit lands first (the backend failed to
  /// come up); resolves optimistically after ESTABLISH_TIMEOUT_MS when nothing
  /// happens yet (pending host-key or interactive-auth prompts keep the UI
  /// usable and the caller never hangs).
  _awaitEstablished() {
    const ESTABLISH_TIMEOUT_MS = 6000;
    // Clear the previous connect's id: exits arriving before open_terminal
    // resolves must not be filtered out by a stale match.
    this._estId = null;
    return new Promise((resolve, reject) => {
      let settled = false;
      let timer = null;
      let off = () => {};
      const finish = (ok, err) => {
        if (settled) return;
        settled = true;
        if (timer) clearTimeout(timer);
        off();
        this._estWaiter = null;
        if (ok) resolve();
        else reject(err || new Error('connection lost'));
      };
      // Attribute the exit to THIS connect: our id once known, or any exit
      // arriving while the invoke has not landed yet (fast-fail backends).
      const handler = (ev) => {
        const p = (ev && ev.payload) || {};
        if (this._estId && p.id !== this._estId) return;
        const reason = p.reason || {};
        if (reason.kind === 'error') {
          finish(false, new Error(String(reason.message || 'connection lost')));
        } else {
          finish(true); // clean exit: the connection did come up
        }
      };
      // The vendored listen() resolves to the unlisten function; unsubscribe
      // whenever it becomes available (finish may run before then).
      const offP = listenEvent('term-exit', handler);
      let unlisten = null;
      offP.then((fn) => {
        unlisten = fn;
      });
      off = () => {
        if (unlisten) unlisten();
        else offP.then((fn) => fn());
      };
      timer = setTimeout(() => finish(true), ESTABLISH_TIMEOUT_MS);
      this._estWaiter = {
        data: () => finish(true),
        matchId: (id) => {
          this._estId = id;
        },
      };
    });
  }

  _handleChunk(chunk) {
    if (!chunk || !this.term) return;
    if (chunk.kind === 'data') {
      // T5 (0.3.0): the first data chunk settles the establishment gate.
      if (this._estWaiter) this._estWaiter.data();
      this.term.write(new Uint8Array(chunk.data));
    } else if (chunk.kind === 'status') {
      // Non-fatal status lines are deliberately not rendered: transient
      // backend notices would pollute the scrollback, and fatal states
      // surface through the term-exit event regardless.
      if (chunk.fatal) console.warn('terminal status:', chunk.text);
    } else if (chunk.kind === 'cwd') {
      // T11 (0.6.0): the shell reported its cwd (OSC 7, percent-decoded by
      // the backend). Forwarded as an event; app.js decides WHETHER the file
      // panel follows (selected pane, ssh spec, follow_cwd setting).
      emit('term:cwd', { terminalId: this.terminalId, path: chunk.path });
    }
  }

  sendInput(bytes, fromBroadcast) {
    if (this.terminalId && !this.dead) {
      invoke('write_terminal', { id: this.terminalId, dataB64: encodeB64(bytes) }).catch(() => {});
    }
    // Broadcast mirror (Task 11): byte-level panes only (RDP panes mirror
    // their own structured payloads separately); the suppress flag prevents
    // echo since the source already enumerated every peer.
    if (!fromBroadcast && this.fanoutPeers) {
      for (const peer of this.fanoutPeers()) {
        const v = peer.rdp || peer.xterm;
        if (v && v !== this && !v.dead && v.sendInput) v.sendInput(bytes, true);
      }
    }
  }

  /// Pane wrapper around the shared host-key prompt (askHostKey); kept as a
  /// method so pane callers and any future tests use one entry point.
  promptHostKey(host, fingerprint, oldFingerprint) {
    return askHostKey(host, fingerprint, oldFingerprint);
  }

  /// Ask the user to answer a keyboard-interactive authentication challenge.
  /// One input per prompt (password type when echo is false); answers are
  /// sent back via resolve_auth_prompt. Cancelling submits empty answers so
  /// the backend fails cleanly instead of waiting forever.
  promptAuthPrompts(id, prompts) {
    return new Promise((resolve) => {
      const overlay = document.createElement('div');
      overlay.className = 'modal-overlay';
      const modal = document.createElement('div');
      modal.className = 'modal';

      const title = document.createElement('h3');
      title.textContent = t('term.authRequired');
      modal.appendChild(title);

      const form = document.createElement('form');
      form.className = 'session-form';
      const inputs = [];
      for (const p of prompts || []) {
        const wrap = document.createElement('label');
        wrap.className = 'form-field';
        const lab = document.createElement('span');
        lab.textContent = p.text || t('term.answer');
        const inp = document.createElement('input');
        inp.type = p.echo === false ? 'password' : 'text';
        wrap.appendChild(lab);
        wrap.appendChild(inp);
        form.appendChild(wrap);
        inputs.push(inp);
      }

      const buttons = document.createElement('div');
      buttons.className = 'form-buttons';
      const cancel = document.createElement('button');
      cancel.type = 'button';
      cancel.textContent = t('common.cancel');
      const ok = document.createElement('button');
      ok.type = 'submit';
      ok.textContent = t('term.submit');
      buttons.appendChild(cancel);
      buttons.appendChild(ok);
      form.appendChild(buttons);

      const finish = async (answers) => {
        overlay.remove();
        try {
          await invoke('resolve_auth_prompt', { id, answers });
        } catch {
          // best effort
        }
        resolve(answers);
      };
      form.addEventListener('submit', (e) => {
        e.preventDefault();
        finish(inputs.map((i) => i.value));
      });
      cancel.addEventListener('click', () => finish(inputs.map(() => '')));

      modal.appendChild(form);
      overlay.appendChild(modal);
      document.body.appendChild(overlay);
      if (inputs.length) inputs[0].focus();
    });
  }

  /// Mark the pane as exited: dim border, "exited" label, optional Reconnect.
  /// T5 (0.3.0): a pane the USER closed gets no Reconnect button, and while
  /// the auto-reconnect schedule is running app.js flips the label to
  /// "Retrying…" via markRetrying().
  markDead(canReconnect) {
    this.dead = true;
    // T6 (0.3.0): the periodic save stops with the session; app.js persists a
    // final snapshot BEFORE calling markDead.
    this._stopScrollbackTimer();
    if (!this.hostEl) return;
    this.hostEl.classList.add('pane-dead');
    if (this._exitedEl) return;
    const pane = this.ownerPane;
    const bar = document.createElement('div');
    bar.className = 'pane-exit-bar';
    const label = document.createElement('span');
    label.textContent = t('term.exited');
    bar.appendChild(label);
    if (canReconnect && !(pane && pane.userClosed)) {
      const btn = document.createElement('button');
      btn.textContent = t('term.reconnect');
      btn.addEventListener('click', () => {
        // T5 (0.3.0): manual Reconnect resets the backoff (fresh 1 s delay)
        // and retries immediately.
        if (pane && pane.connSchedule) pane.connSchedule.reset();
        this.reconnect();
      });
      bar.appendChild(btn);
    }
    this.hostEl.parentElement.insertBefore(bar, this.hostEl);
    this._exitedEl = bar;
    // T6 gate aid: the Reconnect hit-target rect (log-based gates).
    const rb = bar.querySelector('button');
    if (rb) {
      const br = rb.getBoundingClientRect();
      _report(
        `dbg: rect kind=button id=term-reconnect x=${Math.round(br.x)} y=${Math.round(br.y)} w=${Math.round(br.width)} h=${Math.round(br.height)}`
      );
    }
  }

  /// T5 (0.3.0): the exit bar now reads "Retrying…" while the auto-reconnect
  /// schedule is running (app.js calls this right after starting it).
  markRetrying() {
    if (!this._exitedEl) return;
    const span = this._exitedEl.querySelector('span');
    if (span) span.textContent = t('term.retrying');
  }

  _clearExited() {
    if (this._exitedEl) {
      this._exitedEl.remove();
      this._exitedEl = null;
    }
    if (this.hostEl) this.hostEl.classList.remove('pane-dead');
  }

  /// Re-open a terminal with the same spec (used by Reconnect button and the
  /// auto-retry path). Settings and the owning tab's session id are recovered
  /// so the reopened terminal behaves exactly like the first connection
  /// (keyring password recovery included).
  /// T5 (0.3.0): returns true on success / false on failure so the retry
  /// scheduler can branch; a successful reconnect of an auto-reconnect pane
  /// reports 'connected' into the conn-state channel.
  async reconnect() {
    if (!this.spec || this.disposed) return false;
    const owner = this.ownerPane
      ? state.tabs.find((t) => t.panes.includes(this.ownerPane))
      : null;
    try {
      await this.connect(this.spec, state.settings, owner ? owner.sessionId : null);
      // T6 (0.3.0): restore the previous session's scrollback behind a dim
      // separator. Written synchronously after connect resolves, so it lands
      // before the new shell's output can interleave meaningfully.
      const sid = owner ? owner.sessionId : null;
      if (sid) {
        try {
          const lines = await invoke('load_scrollback', { sessionId: sid });
          if (lines && lines.length) {
            this.term.write(
              `\x1b[2m─── ${t('term.previousSession')} ───\x1b[0m\r\n` +
                lines.join('\r\n') +
                '\r\n'
            );
            _report(`dbg: sb-restore n=${lines.length}`);
          } else {
            _report('dbg: sb-restore n=0');
          }
        } catch {
          /* persistence is best-effort */
        }
      }
      const pane = this.ownerPane;
      if (pane && pane.autoReconnect) {
        pane.connState = 'connected';
        emit('conn-state', {
          paneId: pane.id,
          sessionId: owner ? owner.sessionId : null,
          state: 'connected',
        });
      }
      return true;
    } catch (e) {
      console.error('reconnect failed', e);
      this.markDead(true);
      return false;
    }
  }

  dispose() {
    if (this.disposed) return;
    this.disposed = true;
    this._stopScrollbackTimer();
    if (this._onResizeBound) window.removeEventListener('resize', this._onResizeBound);
    if (this._resizeObserver) this._resizeObserver.disconnect();
    if (this._onPasteBound) document.removeEventListener('paste', this._onPasteBound, true);
    if (this._onCtxBound && this.hostEl) {
      this.hostEl.removeEventListener('contextmenu', this._onCtxBound);
    }
    clearTimeout(this._selCopyTimer);
    if (this._onSelChangeBound && this.term) {
      try {
        this.term.offSelectionChange?.(this._onSelChangeBound);
      } catch {
        // older xterm lacks offSelectionChange; dispose below covers it
      }
    }
    if (this._onCtxBound && this.hostEl) {
      this.hostEl.removeEventListener('contextmenu', this._onCtxBound);
    }
    if (this._searchClose) this._searchClose();
    if (this._onDataBound && this.term) {
      try {
        this.term.offData?.(this._onDataBound);
      } catch {
        // older xterm lacks offData; dispose below covers it
      }
    }
    if (this.terminalId) {
      invoke('close_terminal', { id: this.terminalId }).catch(() => {});
    }
    if (this.term) {
      try {
        this.term.dispose();
      } catch {
        // ignore
      }
    }
  }
}