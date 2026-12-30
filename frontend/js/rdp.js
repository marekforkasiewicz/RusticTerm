// RdpPane: canvas-based RDP rendering bound to one backend terminal id.
// Mirrors TerminalPane's public surface so TabManager treats both alike.
import { invoke, makeChannel, encodeB64 } from './ipc.js';
import { state } from './state.js';
import { t } from './i18n.js';
import { buildResizePayload, throttleTrailing } from './resize.js';

export class RdpPane {
  constructor() {
    this.canvas = null;
    this.ctx = null;
    this.hostEl = null;
    this.statusEl = null;
    this.terminalId = null;
    this.disposed = false;
    this.dead = false;
    this.spec = null;
    this.onExitCb = null; // set by TabManager; unused beyond parity
    this.ownerPane = null; // set by TabManager; terminalId stays synced to it on every connect
    this._imgData = null;
    this._dst32 = null;
    this._observer = null;
    this._pendingMove = null;
    this._moveQueued = false;
    this._exitedEl = null;
    this._boundKey = null;
    this._boundKeyUp = null;
    this._boundMouse = null;
    this._boundWheel = null;
    this._boundCtxMenu = null;
  }

  /// Create the canvas inside `hostEl` and wire input forwarding.
  attach(hostEl, _settings) {
    this.hostEl = hostEl;
    hostEl.classList.add('rdp-host');
    this.canvas = document.createElement('canvas');
    this.canvas.className = 'rdp-canvas';
    this.canvas.tabIndex = 0;
    this.ctx = this.canvas.getContext('2d');
    hostEl.appendChild(this.canvas);

    this.statusEl = document.createElement('div');
    this.statusEl.className = 'rdp-status';
    hostEl.appendChild(this.statusEl);

    this._boundKey = (e) => this._onKey(e);
    this._boundKeyUp = (e) => this._onKey(e);
    this._boundMouse = (e) => this._onMouse(e, e.type);
    this._boundWheel = (e) => this._onWheel(e);
    this._boundCtxMenu = (e) => e.preventDefault();
    this.canvas.addEventListener('keydown', this._boundKey);
    this.canvas.addEventListener('keyup', this._boundKeyUp);
    this.canvas.addEventListener('mousedown', this._boundMouse);
    this.canvas.addEventListener('mouseup', this._boundMouse);
    this.canvas.addEventListener('mousemove', this._boundMouse);
    this.canvas.addEventListener('wheel', this._boundWheel, { passive: false });
    this.canvas.addEventListener('contextmenu', this._boundCtxMenu);

    // Keep the remote desktop sized to the visible pane. Resize bursts (split
    // drags) are coalesced to at most one IPC per 100 ms quiet period; the
    // initial fitAndResize() bypasses the throttle.
    this._pushResizeThrottled = throttleTrailing(() => this._pushResize(), 100);
    this._observer = new ResizeObserver(() => this._pushResizeThrottled());
    this._observer.observe(hostEl);
  }

  applySettings(_settings) {
    // No themeable surface; parity with TerminalPane.
  }

  /// Connect to a backend terminal running an RDP spec. Resolves with the id.
  /// `sessionId` (optional) lets the backend recover the password from the
  /// OS keyring when the spec carries none (Task 11).
  async connect(spec, _settings, sessionId) {
    this.spec = spec;
    this.dead = false;
    this._clearExited();
    const channel = makeChannel((chunk) => this._handleChunk(chunk));
    this.terminalId = await invoke('open_terminal', {
      spec,
      size: [80, 24], // ignored by the RDP backend (pixel desktop)
      sessionId: sessionId || null,
      onChunk: channel,
    });
    // Keep the owning pane's id in sync on every connect (initial AND
    // reconnect), so term-exit lookups by terminalId never miss (I2).
    if (this.ownerPane) this.ownerPane.terminalId = this.terminalId;
    this.canvas.focus();
  }

  _handleChunk(chunk) {
    if (!chunk) return;
    if (chunk.kind === 'rdp_frame') {
      this._drawFrame(chunk);
    } else if (chunk.kind === 'status') {
      this._showStatus(chunk.text, chunk.fatal);
    }
    // 'data' chunks do not occur for RDP sessions.
  }

  _showStatus(text, fatal) {
    if (!this.statusEl) return;
    this.statusEl.textContent = text || '';
    this.statusEl.classList.toggle('rdp-status-fatal', !!fatal);
    // Gate aid: mirror status transitions into the app log (same dbg channel
    // every module uses) so live gates can prove connect/resize events.
    invoke('report_js_error', { message: `dbg: rdp status: ${text}` }).catch(() => {});
  }

  /// Draw one frame. Payload bytes are [B,G,R,A] per pixel (endian-safe:
  /// copy into a fresh buffer, read as native u32, then rearrange so the
  /// ImageData receives R,G,B,A byte order). IronRDP pixels carry a zero
  /// alpha byte, so the destination alpha is forced opaque.
  _drawFrame(chunk) {
    const w = chunk.width;
    const h = chunk.height;
    if (!w || !h || !this.ctx) return;
    if (this.canvas.width !== w || this.canvas.height !== h) {
      this.canvas.width = w;
      this.canvas.height = h;
      this._imgData = this.ctx.createImageData(w, h);
      this._dst32 = new Uint32Array(this._imgData.data.buffer);
    }
    const received = chunk.argb;
    const bytes = received instanceof Uint8Array ? received : new Uint8Array(received);
    if (bytes.length < w * h * 4) return; // partial frame: skip
    const src = new Uint32Array(bytes.buffer, bytes.byteOffset, w * h);
    const dst = this._dst32;
    for (let i = 0; i < src.length; i++) {
      const p = src[i]; // 0xAARRGGBB
      // Store 0xFFBBGGRR so the LE byte layout is R,G,B,A with A=255.
      dst[i] =
        0xff000000 | ((p & 0xff) << 16) | (p & 0xff00) | ((p >> 16) & 0xff);
    }
    this.ctx.putImageData(this._imgData, 0, 0);
  }

  _send(payload, fromBroadcast) {
    if (!this.terminalId || this.dead) return;
    const bytes = new TextEncoder().encode(JSON.stringify(payload));
    invoke('write_terminal', { id: this.terminalId, dataB64: encodeB64(bytes) }).catch(() => {});
    // Broadcast mirror (Task 11): RDP-to-RDP only — the structured payload
    // shape is not portable to byte-oriented terminal panes.
    if (!fromBroadcast && this.fanoutPeers) {
      for (const peer of this.fanoutPeers()) {
        const rp = peer.rdp;
        if (rp && rp !== this && !rp.dead) rp._send(payload, true);
      }
    }
  }

  _mapCoords(e) {
    const rect = this.canvas.getBoundingClientRect();
    const sx = rect.width ? this.canvas.width / rect.width : 1;
    const sy = rect.height ? this.canvas.height / rect.height : 1;
    return {
      x: Math.max(0, Math.min(65535, Math.round((e.clientX - rect.left) * sx))),
      y: Math.max(0, Math.min(65535, Math.round((e.clientY - rect.top) * sy))),
    };
  }

  _onKey(e) {
    e.preventDefault();
    this._send({ kind: 'key', code: e.code, press: e.type === 'keydown' });
  }

  _onMouse(e, type) {
    if (type === 'mousedown') this.canvas.focus();
    const { x, y } = this._mapCoords(e);
    if (type === 'mousemove') {
      // Coalesce moves to one per animation frame.
      this._pendingMove = { kind: 'mouse', buttons: e.buttons, x, y };
      if (this._moveQueued) return;
      this._moveQueued = true;
      requestAnimationFrame(() => {
        this._moveQueued = false;
        if (this._pendingMove) {
          this._send(this._pendingMove);
          this._pendingMove = null;
        }
      });
      return;
    }
    e.preventDefault();
    this._send({ kind: 'mouse', buttons: e.buttons, x, y });
  }

  _onWheel(e) {
    e.preventDefault();
    const { x, y } = this._mapCoords(e);
    const wheel = e.deltaY < 0 ? 1 : -1;
    this._send({ kind: 'mouse', buttons: [], wheel, x, y });
  }

  _pushResize() {
    if (!this.terminalId || this.dead || !this.hostEl) return;
    const payload = buildResizePayload(
      this.hostEl.clientWidth,
      this.hostEl.clientHeight,
      window.devicePixelRatio,
    );
    invoke('rdp_resize', {
      id: this.terminalId,
      width: payload.width,
      height: payload.height,
      scale: payload.scale,
    }).catch(() => {});
  }

  fitAndResize() {
    // Immediate: initial sizing must not wait for the throttle window.
    this._pushResize();
  }

  /// Mark the pane as exited: dim border, "exited" label, optional Reconnect.
  markDead(canReconnect) {
    this.dead = true;
    if (!this.hostEl) return;
    this.hostEl.classList.add('pane-dead');
    if (this._exitedEl) return;
    const bar = document.createElement('div');
    bar.className = 'pane-exit-bar';
    const label = document.createElement('span');
    label.textContent = t('term.exited');
    bar.appendChild(label);
    if (canReconnect) {
      const btn = document.createElement('button');
      btn.textContent = t('term.reconnect');
      btn.addEventListener('click', () => this.reconnect());
      bar.appendChild(btn);
    }
    this.hostEl.parentElement.insertBefore(bar, this.hostEl);
    this._exitedEl = bar;
  }

  _clearExited() {
    if (this._exitedEl) {
      this._exitedEl.remove();
      this._exitedEl = null;
    }
    if (this.hostEl) this.hostEl.classList.remove('pane-dead');
    if (this.statusEl) this.statusEl.textContent = '';
  }

  /// Re-open a terminal with the same spec (used by Reconnect button and the
  /// auto-retry path). Settings and the owning tab's session id are recovered
  /// so the reopened terminal behaves exactly like the first connection
  /// (keyring password recovery included).
  async reconnect() {
    if (!this.spec || this.disposed) return;
    const owner = this.ownerPane
      ? state.tabs.find((t) => t.panes.includes(this.ownerPane))
      : null;
    try {
      await this.connect(this.spec, state.settings, owner ? owner.sessionId : null);
    } catch (e) {
      console.error('rdp reconnect failed', e);
      this.markDead(true);
    }
  }

  dispose() {
    if (this.disposed) return;
    this.disposed = true;
    if (this._observer) {
      try {
        this._observer.disconnect();
      } catch {
        // ignore
      }
    }
    if (this.canvas) {
      if (this._boundKey) this.canvas.removeEventListener('keydown', this._boundKey);
      if (this._boundKeyUp) this.canvas.removeEventListener('keyup', this._boundKeyUp);
      if (this._boundMouse) {
        this.canvas.removeEventListener('mousedown', this._boundMouse);
        this.canvas.removeEventListener('mouseup', this._boundMouse);
        this.canvas.removeEventListener('mousemove', this._boundMouse);
      }
      if (this._boundWheel) this.canvas.removeEventListener('wheel', this._boundWheel);
      if (this._boundCtxMenu) this.canvas.removeEventListener('contextmenu', this._boundCtxMenu);
    }
    if (this.terminalId) {
      invoke('close_terminal', { id: this.terminalId }).catch(() => {});
    }
  }
}