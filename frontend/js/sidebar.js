// SessionSidebar: flat saved-session list (0.4.2: no per-type groups),
// recents, CRUD dialogs.
import { invoke } from './ipc.js';
import { state, emit, on } from './state.js';
import { t } from './i18n.js';
import {
  parseJumpInput,
  formatJumpSpec,
  forwardFromRow,
  rowFromForward,
} from './sessionform.js';

const GLYPH = { ssh: '⡿', local: '▢', serial: '⚙', rdp: '⊕', telnet: '⇄' };

// T3 (0.2.0): report layout/drag diagnostics into rusticterm.log (via the
// report_js_error channel) so headless UI gates can drive exact coordinates.
function _dbg(msg) {
  try { invoke('report_js_error', { message: `dbg: ${msg}` }).catch(() => {}); } catch (_) {}
}
const TYPE_ORDER = ['ssh', 'local', 'telnet', 'serial', 'rdp'];

const BAUDS = [1200, 2400, 4800, 9600, 19200, 38400, 57600, 115200, 230400, 460800, 921600];

/// store: { listSessions, saveSession, deleteSession, touchSession, listSerialPorts }
export class SessionSidebar {
  constructor(rootEl, store) {
    this.rootEl = rootEl;
    this.store = store;
    this.onOpen = null; // set by app.js: (spec, name, sessionId, autoReconnect) => void
    this.sessionsEl = rootEl.querySelector('#sidebar-sessions');
    this.recentsEl = rootEl.querySelector('#sidebar-recents');
    this.searchEl = rootEl.querySelector('#sidebar-search');
    if (this.searchEl)
      this.searchEl.addEventListener('input', () => this.render());
    this.rootEl.querySelector('#btn-new-session')
      .addEventListener('click', () => this.openDialog(null));
    // T3 (0.2.0): pointer-driven drag reorder. Native HTML5 DnD is unreliable
    // under synthetic input (headless gates), so rows are dragged with pointer
    // events: press -> move past threshold -> hover targets -> release drops.
    this.potential = null; // { id, el, x, y } before the drag threshold
    this.dragId = null; // active drag: session id being moved
    this.dragEl = null;
    this.dropTarget = null; // session id under the pointer at release
    this.dropBefore = true;
    this.justDragged = false; // suppress the click that follows a drop
    document.addEventListener('pointermove', (e) => this.onPointerMove(e));
    document.addEventListener('pointerup', (e) => this.onPointerUp(e));
    // T5 (0.3.0): connection-state dots — targeted class update on the row
    // whose session id matches (no full rebuild; drag state stays intact).
    on('conn-state', (p) => this.setConnDot(p && p.sessionId, p && p.state));
    this.refresh();
  }

  async refresh() {
    this.sessions = await this.store.listSessions();
    this.render();
    // T3 (0.2.0): report drop-target layout rects into rusticterm.log so the
    // headless groups gate can drive precise drag coordinates. Rows carry
    // kind=row, group headers kind=header (headers are also drop targets).
    // T5 (0.2.0): the import button joins the probe (kind=button) so the
    // import gate can click it by logged coordinates. T7 (0.2.0): the new
    // session button joins too, for the SSH-extensions gate. 0.4.5: the
    // settings button joins for the scheme-picker gate.
    for (const el of this.rootEl.querySelectorAll(
      '[data-drop-id], #btn-import, #btn-new-session, #btn-cfgexport, #btn-cfgimport, #btn-settings'
    )) {
      const r = el.getBoundingClientRect();
      const dropId = el.dataset.dropId;
      const kind = !dropId
        ? 'button'
        : el.classList.contains('sidebar-group-header')
          ? 'header'
          : 'row';
      const id = dropId ? dropId.slice(0, 8) : el.id;
      _dbg(
        `rect kind=${kind} id=${id} x=${Math.round(r.x)} y=${Math.round(r.y)} w=${Math.round(r.width)} h=${Math.round(r.height)}`
      );
    }
  }

  // 0.4.2: toggleGroup() removed with the per-type group headers (flat
  // session list). collapsed_groups stays in settings.json untouched.

  /// Case-insensitive substring match over name, host and user.
  matchesQuery(s, q) {
    if (!q) return true;
    const hay = [s.name, s.host, s.user].filter(Boolean).join('\n').toLowerCase();
    return hay.includes(q);
  }

  /// Full detail string for tooltips: name plus connection info.
  rowTitle(s) {
    let detail = '';
    switch (s.type) {
      case 'ssh':
        detail = `${s.user}@${s.host}:${s.port}`;
        break;
      case 'telnet':
        detail = `${s.host}:${s.port}`;
        break;
      case 'serial':
        detail = `${s.device}@${s.baud}`;
        break;
      case 'rdp':
        detail = s.user ? `${s.user}@${s.host}` : s.host;
        break;
      case 'local':
        detail = s.shell || 'local';
        break;
    }
    return detail ? `${s.name} — ${detail}` : s.name;
  }

  render() {
    const all = this.sessions || [];
    const q = (this.searchEl && this.searchEl.value ? this.searchEl.value : '')
      .trim().toLowerCase();
    const sessions = q ? all.filter((s) => this.matchesQuery(s, q)) : all;
    // 0.4.2: flat session list — no per-type groups. All session types are
    // equal (users work across servers at once and want every connection in
    // one list); order is the saved order, drag reorder persists through
    // reorder_sessions. The old collapsible type headers and the
    // collapsed_groups setting are gone from the UI; the setting stays in
    // settings.json for backward compatibility.
    let shown = sessions.length;
    this.sessionsEl.innerHTML = '';
    for (const s of sessions) this.sessionsEl.appendChild(this.sessionRow(s));

    // Recents: last 5 by last_used desc (client-side sort), same filter.
    this.recentsEl.innerHTML = '';
    const recents = sessions
      .filter((s) => s.last_used)
      .sort((a, b) => (b.last_used || '').localeCompare(a.last_used || ''))
      .slice(0, 5);
    if (recents.length > 0) {
      shown += recents.length;
      const header = document.createElement('div');
      header.className = 'sidebar-group-header';
      header.textContent = t('sidebar.recents');
      this.recentsEl.appendChild(header);
      for (const s of recents) this.recentsEl.appendChild(this.sessionRow(s, true));
    }

    if (shown === 0 && q) {
      const empty = document.createElement('div');
      empty.className = 'sidebar-empty';
      empty.textContent = t('sidebar.noMatches');
      this.sessionsEl.appendChild(empty);
    }

    // T9 (0.2.0): permanent gate probe — row and group-header rects. The
    // sidebar carries CSS zoom, so only getBoundingClientRect matches pixels;
    // the call also forces a synchronous layout, so the values are final
    // (rAF proved unreliable in this WebKitGTK headless setup — frames never
    // tick, so probes must be synchronous like every other gate probe).
    for (const el of this.sessionsEl.querySelectorAll('.session-row')) {
      const id = el.dataset.dropId || '';
      try {
        const r = el.getBoundingClientRect();
        if (r.width <= 0 || r.height <= 0) continue; // hidden; retry on next render
        _dbg(
          `row id=${id.slice(0, 8)} x=${Math.round(r.x)} y=${Math.round(r.y)}` +
          ` w=${Math.round(r.width)} h=${Math.round(r.height)}`
        );
      } catch (_) {}
    }
  }

  sessionRow(s, compact = false) {
    const row = document.createElement('div');
    row.className = 'session-row' + (compact ? ' session-row-compact' : '');
    row.dataset.dropId = s.id;
    // T5 (0.3.0): stable hook for targeted conn-state dot updates.
    row.dataset.sessionId = s.id;
    const glyph = document.createElement('span');
    glyph.className = 'session-glyph';
    glyph.textContent = GLYPH[s.type] || '?';
    const name = document.createElement('span');
    name.className = 'session-name';
    name.textContent = s.name;
    row.title = this.rowTitle(s);
    row.appendChild(glyph);
    row.appendChild(name);
    row.addEventListener('click', (e) => {
      if (this.justDragged) {
        this.justDragged = false;
        return;
      }
      this.openSession(s);
    });
    row.addEventListener('contextmenu', (e) => {
      e.preventDefault();
      this.showMenu(e.clientX, e.clientY, s);
    });
    // T3 (0.2.0): drag reorder via pointer events (native HTML5 DnD never
    // starts under synthetic input in WebKitGTK; pointer events are reliable).
    row.addEventListener('pointerdown', (e) => {
      if (e.button !== 0) return;
      this.justDragged = false;
      this.potential = { id: s.id, el: row, x: e.clientX, y: e.clientY };
    });
    return row;
  }

  /// T5 (0.3.0): show a small state dot on the row whose session id matches a
  /// pane that is reconnecting/down; 'connected' (or null) removes it.
  setConnDot(sessionId, st) {
    if (!this.rootEl || !sessionId) return;
    const row = this.rootEl.querySelector(`[data-session-id="${sessionId}"]`);
    if (!row) return;
    let dot = row.querySelector('.conn-dot');
    if (!st || st === 'connected') {
      if (dot) dot.remove();
      return;
    }
    if (!dot) {
      dot = document.createElement('span');
      dot.className = 'conn-dot';
      row.appendChild(dot);
    }
    dot.className = 'conn-dot' + (st === 'down' ? ' down' : ' reconnecting');
  }

  /// T3 (0.2.0): global drag handlers. A press turns into a drag once the
  /// pointer moves >5px; rows carry data-drop-id and act as drop targets via
  /// elementFromPoint. Release commits the move; a plain click is untouched.
  /// (0.4.2: group headers are gone — rows are the only drop targets.)
  onPointerMove(e) {
    if (this.potential && !this.dragId) {
      const dx = e.clientX - this.potential.x;
      const dy = e.clientY - this.potential.y;
      if (dx * dx + dy * dy >= 25) {
        this.dragId = this.potential.id;
        this.dragEl = this.potential.el;
        this.potential = null;
        this.dragEl.classList.add('dragging');
        document.body.classList.add('drag-active');
        _dbg(`drag-begin ${this.dragId.slice(0, 8)}`);
      }
    }
    if (!this.dragId) return;
    e.preventDefault();
    const over = document.elementFromPoint(e.clientX, e.clientY);
    const target = over && over.closest('[data-drop-id]');
    if (!target || target.dataset.dropId === this.dragId) {
      this.clearDropIndicators();
      this.dropTarget = null;
      return;
    }
    const rect = target.getBoundingClientRect();
    const before =
      target.dataset.dropBefore === '1' || e.clientY - rect.top < rect.height / 2;
    this.setDropIndicator(target, before);
    this.dropTarget = target.dataset.dropId;
    this.dropBefore = before;
  }

  onPointerUp() {
    this.potential = null;
    if (!this.dragId) return;
    if (this.dragEl) this.dragEl.classList.remove('dragging');
    document.body.classList.remove('drag-active');
    this.justDragged = true;
    const dragId = this.dragId;
    const target = this.dropTarget;
    const before = this.dropBefore;
    this.dragId = null;
    this.dragEl = null;
    this.dropTarget = null;
    this.clearDropIndicators();
    if (target) this.moveTo(dragId, target, before);
  }

  setDropIndicator(el, before) {
    if (this.dropEl && this.dropEl !== el) this.clearDropIndicator(this.dropEl);
    el.classList.remove('drop-before', 'drop-after');
    el.classList.add(before ? 'drop-before' : 'drop-after');
    this.dropEl = el;
  }

  clearDropIndicator(el) {
    el.classList.remove('drop-before', 'drop-after');
    if (this.dropEl === el) this.dropEl = null;
  }

  clearDropIndicators() {
    if (this.dropEl) this.clearDropIndicator(this.dropEl);
  }

  /// T3 (0.2.0): move session `dragId` next to `targetId` in the session
  /// array, re-render immediately, then persist the full permutation.
  async moveTo(dragId, targetId, before) {
    _dbg(`moveTo ${dragId.slice(0, 8)} -> ${targetId.slice(0, 8)} before=${before}`);
    if (dragId === targetId) return;
    const arr = (this.sessions || []).slice();
    const from = arr.findIndex((s) => s.id === dragId);
    if (from < 0) return;
    const [moved] = arr.splice(from, 1);
    let to = arr.findIndex((s) => s.id === targetId);
    if (to < 0) return;
    if (!before) to += 1;
    arr.splice(to, 0, moved);
    this.sessions = arr;
    this.render();
    try {
      await invoke('reorder_sessions', { ids: arr.map((s) => s.id) });
    } catch (err) {
      console.error('reorder_sessions failed', err);
      await this.refresh(); // resync from disk on rejection
    }
  }

  specOf(s) {
    switch (s.type) {
      case 'ssh': {
        // T7 (0.2.0): carry the SSH extensions through to the backend; omit
        // when unset so the saved spec stays byte-identical to older files.
        const spec = { type: 'ssh', host: s.host, port: s.port, user: s.user, auth: s.auth };
        if (s.jump) spec.jump = s.jump;
        if (s.forwards && s.forwards.length) spec.forwards = s.forwards;
        if (s.agent) spec.agent = true;
        return spec;
      }
      case 'local':
        return { type: 'local', shell: s.shell || null, args: s.args || [] };
      case 'telnet':
        return { type: 'telnet', host: s.host, port: s.port };
      case 'serial':
        return {
          type: 'serial',
          device: s.device,
          baud: s.baud,
          data_bits: s.data_bits,
          parity: s.parity,
          stop_bits: s.stop_bits,
        };
      case 'rdp':
        return {
          type: 'rdp',
          host: s.host,
          port: s.port,
          user: s.user || null,
          password: s.password || null,
          domain: s.domain || null,
          width: s.width || 1280,
          height: s.height || 720,
        };
      default:
        return { type: 'local' };
    }
  }

  async openSession(s) {
    try {
      await this.store.touchSession(s.id);
    } catch {
      // non-fatal
    }
    if (this.onOpen) this.onOpen(this.specOf(s), s.name, s.id, !!s.auto_reconnect);
    this.refresh();
  }

  showMenu(x, y, s) {
    const menu = document.createElement('div');
    menu.className = 'ctx-menu';
    const item = (label, fn) => {
      const el = document.createElement('div');
      el.className = 'ctx-item';
      el.textContent = label;
      el.addEventListener('click', () => {
        menu.remove();
        fn();
      });
      return el;
    };
    menu.appendChild(item(t('common.edit'), () => this.openDialog(s)));
    menu.appendChild(item(t('common.delete'), async () => {
      await this.store.deleteSession(s.id);
      this.refresh();
    }));
    menu.appendChild(item(t('sidebar.duplicate'), async () => {
      const copy = { ...s };
      copy.id = crypto.randomUUID();
      copy.name = t('sidebar.copyName', { name: s.name });
      copy.last_used = null;
      await this.store.saveSession(copy);
      this.refresh();
    }));
    menu.style.left = `${x}px`;
    menu.style.top = `${y}px`;
    document.body.appendChild(menu);
    // T7 (0.2.0): report the first item's rect (Edit) so the headless gate
    // can click it — .ctx-menu carries zoom, so getBoundingClientRect is the
    // only coordinate source that matches the rendered pixels.
    const first = menu.firstChild;
    if (first) {
      const r = first.getBoundingClientRect();
      _dbg(
        `ctxedit x=${Math.round(r.x)} y=${Math.round(r.y)} w=${Math.round(r.width)} h=${Math.round(r.height)}`
      );
    }
    const close = () => {
      menu.remove();
    };
    window.addEventListener('click', close, { once: true });
  }

  /// Modal form for creating/editing a session. `session` null = new.
  async openDialog(session) {
    const existing = session || null;
    const type = existing ? existing.type : 'ssh';
    // T7 (0.2.0): gate-visible proof that the dialog really opened (and for
    // which session), independent of pixel checks.
    _dbg(
      `dialog opened existing=${existing ? existing.id.slice(0, 8) : 'new'}`
    );

    const overlay = document.createElement('div');
    overlay.className = 'modal-overlay';
    const modal = document.createElement('div');
    modal.className = 'modal';

    const title = document.createElement('h3');
    title.textContent = existing
      ? t('dialog.editTitle', { name: existing.name })
      : t('dialog.newTitle');
    modal.appendChild(title);

    const form = document.createElement('form');
    form.className = 'session-form';

    const field = (label, input) => {
      const wrap = document.createElement('label');
      wrap.className = 'form-field';
      const lab = document.createElement('span');
      lab.textContent = label;
      wrap.appendChild(lab);
      wrap.appendChild(input);
      return wrap;
    };
    const textInput = (value = '') => {
      const i = document.createElement('input');
      i.type = 'text';
      i.value = value;
      return i;
    };
    const numInput = (value, min, max) => {
      const i = document.createElement('input');
      i.type = 'number';
      i.value = value;
      if (min !== undefined) i.min = min;
      if (max !== undefined) i.max = max;
      return i;
    };

    const nameInput = textInput(existing ? existing.name : '');
    form.appendChild(field(t('common.name'), nameInput));

    const typeSelect = document.createElement('select');
    for (const ty of TYPE_ORDER) {
      const o = document.createElement('option');
      o.value = ty;
      o.textContent = t('type.' + ty);
      if (ty === type) o.selected = true;
      typeSelect.appendChild(o);
    }
    typeSelect.disabled = !!existing; // type fixed when editing
    form.appendChild(field(t('common.type'), typeSelect));

    const body = document.createElement('div');
    body.className = 'form-body';
    form.appendChild(body);

    function buildTypeFields(kind) {
      body.innerHTML = '';
      if (kind === 'ssh') {
        const host = textInput(existing && existing.host);
        const port = numInput(existing ? existing.port : 22, 1, 65535);
        const user = textInput(existing ? existing.user : '');
        const authMode = document.createElement('select');
        for (const [v, key] of [['password', 'auth.password'], ['key', 'auth.keyfile'], ['interactive', 'auth.interactive']]) {
          const o = document.createElement('option');
          o.value = v;
          o.textContent = t(key);
          authMode.appendChild(o);
        }
        const pw = textInput('');
        pw.type = 'password';
        const keyPath = textInput(existing && existing.auth && existing.auth.Key ? existing.auth.Key.path : '');
        const keyPw = textInput('');
        keyPw.type = 'password';
        const syncAuth = () => {
          pw.parentElement.style.display = authMode.value === 'password' ? '' : 'none';
          keyPath.parentElement.style.display = authMode.value === 'key' ? '' : 'none';
          keyPw.parentElement.style.display = authMode.value === 'key' ? '' : 'none';
        };
        authMode.addEventListener('change', syncAuth);
        if (existing) {
          if (existing.auth && existing.auth.Password !== undefined) authMode.value = 'password';
          else if (existing.auth && existing.auth.Key !== undefined) authMode.value = 'key';
          else authMode.value = 'interactive';
        }
        body.appendChild(field(t('common.host'), host));
        body.appendChild(field(t('common.port'), port));
        body.appendChild(field(t('common.user'), user));
        body.appendChild(field(t('dialog.auth'), authMode));
        body.appendChild(field(t('common.password'), pw));
        body.appendChild(field(t('dialog.keypath'), keyPath));
        body.appendChild(field(t('dialog.keypassphrase'), keyPw));
        syncAuth();

        // T7 (0.2.0): SSH extensions — jump host, port forwardings, agent.
        const jumpInput = textInput(
          existing && existing.jump ? formatJumpSpec(existing.jump) : ''
        );
        body.appendChild(field(t('dialog.jumphost'), jumpInput));

        const fwWrap = document.createElement('div');
        fwWrap.className = 'form-field';
        const fwLab = document.createElement('span');
        fwLab.textContent = t('dialog.forwards');
        fwWrap.appendChild(fwLab);
        const fwAdd = document.createElement('button');
        fwAdd.type = 'button';
        fwAdd.className = 'btn-mini';
        fwAdd.textContent = t('dialog.addForward');
        fwAdd.addEventListener('click', () =>
          addFwRow({ kind: 'local', bindPort: '', destHost: '', destPort: '' })
        );
        // NOTE: the add button comes BEFORE the rows in DOM order so that
        // keyboard tabs flow jump -> add -> row fields (the headless gate
        // drives the dialog entirely by Tab/typing).
        fwWrap.appendChild(fwAdd);
        const fwRowsEl = document.createElement('div');
        fwWrap.appendChild(fwRowsEl);
        body.appendChild(fwWrap);

        // One row per forwarding; dynamic hides the destination fields.
        const fwInputs = [];
        function addFwRow(row) {
          const r = document.createElement('div');
          r.className = 'fw-row';
          const kindSel = document.createElement('select');
          for (const k of ['local', 'remote', 'dynamic']) {
            const o = document.createElement('option');
            o.value = k;
            o.textContent = t('fw.' + k);
            kindSel.appendChild(o);
          }
          kindSel.value = row.kind;
          const bind = textInput(row.bindPort);
          bind.placeholder = t('fw.bindport');
          const dh = textInput(row.destHost);
          dh.placeholder = t('fw.desthost');
          const dp = textInput(row.destPort);
          dp.placeholder = t('fw.destport');
          const rm = document.createElement('button');
          rm.type = 'button';
          rm.className = 'btn-mini';
          // 2026-12-30: × glyph → inline SVG (visual-system spec: no text
          // glyphs; × for row close).
          rm.innerHTML =
            '<svg viewBox="0 0 24 24" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" aria-hidden="true"><path d="M6 6l12 12M18 6L6 18"/></svg>';
          rm.title = t('common.remove');
          rm.addEventListener('click', () => r.remove());
          const sync = () => {
            const dyn = kindSel.value === 'dynamic';
            dh.style.display = dyn ? 'none' : '';
            dp.style.display = dyn ? 'none' : '';
          };
          kindSel.addEventListener('change', sync);
          r.append(kindSel, bind, dh, dp, rm);
          sync();
          fwRowsEl.appendChild(r);
          fwInputs.push({ kindSel, bind, dh, dp });
        }
        for (const f of (existing && existing.forwards) || []) {
          addFwRow(rowFromForward(f));
        }

        const agentCb = document.createElement('input');
        agentCb.type = 'checkbox';
        agentCb.checked = !!(existing && existing.agent);
        const agentWrap = document.createElement('label');
        agentWrap.className = 'form-field form-field-check';
        agentWrap.appendChild(agentCb);
        const agentLab = document.createElement('span');
        agentLab.textContent = t('dialog.agent');
        agentWrap.appendChild(agentLab);
        body.appendChild(agentWrap);

        return () => {
          let auth;
          if (authMode.value === 'password') auth = { Password: pw.value };
          else if (authMode.value === 'key')
            auth = { Key: { path: keyPath.value, passphrase: keyPw.value || null } };
          else auth = 'Interactive';
          const spec = {
            type: 'ssh',
            host: host.value,
            port: parseInt(port.value, 10) || 22,
            user: user.value,
            auth,
          };
          // Throws on malformed input; the submit handler surfaces it.
          const jump = parseJumpInput(jumpInput.value);
          if (jump) spec.jump = jump;
          const forwards = [];
          for (const ref of fwInputs.filter((x) => x.kindSel.isConnected)) {
            forwards.push(
              forwardFromRow({
                kind: ref.kindSel.value,
                bindPort: ref.bind.value,
                destHost: ref.dh.value,
                destPort: ref.dp.value,
              })
            );
          }
          if (forwards.length) spec.forwards = forwards;
          if (agentCb.checked) spec.agent = true;
          return spec;
        };
      }
      if (kind === 'local') {
        const shell = textInput(existing ? existing.shell || '' : '');
        body.appendChild(field(t('dialog.shell'), shell));
        return () => ({ type: 'local', shell: shell.value || null, args: [] });
      }
      if (kind === 'telnet') {
        const host = textInput(existing ? existing.host : '');
        const port = numInput(existing ? existing.port : 23, 1, 65535);
        body.appendChild(field(t('common.host'), host));
        body.appendChild(field(t('common.port'), port));
        return () => ({ type: 'telnet', host: host.value, port: parseInt(port.value, 10) || 23 });
      }
      if (kind === 'serial') {
        const deviceSel = document.createElement('select');
        (async () => {
          const ports = await invoke('list_serial_ports');
          for (const p of ports) {
            const o = document.createElement('option');
            o.value = p.port_name;
            o.textContent = `${p.port_name} (${p.port_type})`;
            deviceSel.appendChild(o);
          }
          if (existing) deviceSel.value = existing.device;
        })();
        const baudSel = document.createElement('select');
        for (const b of BAUDS) {
          const o = document.createElement('option');
          o.value = b;
          o.textContent = String(b);
          if (existing && existing.baud === b) o.selected = true;
          baudSel.appendChild(o);
        }
        const dataBits = numInput(existing ? existing.data_bits : 8, 5, 8);
        const paritySel = document.createElement('select');
        for (const p of ['none', 'even', 'odd']) {
          const o = document.createElement('option');
          o.value = p;
          o.textContent = p;
          if (existing && existing.parity === p) o.selected = true;
          paritySel.appendChild(o);
        }
        const stopBits = numInput(existing ? existing.stop_bits : 1, 1, 2);
        body.appendChild(field(t('dialog.device'), deviceSel));
        body.appendChild(field(t('dialog.baud'), baudSel));
        body.appendChild(field(t('dialog.databits'), dataBits));
        body.appendChild(field(t('dialog.parity'), paritySel));
        body.appendChild(field(t('dialog.stopbits'), stopBits));
        return () => ({
          type: 'serial',
          device: deviceSel.value,
          baud: parseInt(baudSel.value, 10) || 9600,
          data_bits: parseInt(dataBits.value, 10) || 8,
          parity: paritySel.value,
          stop_bits: parseInt(stopBits.value, 10) || 1,
        });
      }
      // rdp
      const host = textInput(existing ? existing.host : '');
      const port = numInput(existing ? existing.port : 3389, 1, 65535);
      const user = textInput(existing ? existing.user || '' : '');
      const pw = textInput('');
      pw.type = 'password';
      const domain = textInput(existing ? existing.domain || '' : '');
      const width = numInput(existing ? existing.width : 1280, 320, 8192);
      const height = numInput(existing ? existing.height : 720, 240, 4320);
      body.appendChild(field(t('common.host'), host));
      body.appendChild(field(t('common.port'), port));
      body.appendChild(field(t('common.user'), user));
      body.appendChild(field(t('common.password'), pw));
      body.appendChild(field(t('dialog.domain'), domain));
      body.appendChild(field(t('dialog.width'), width));
      body.appendChild(field(t('dialog.height'), height));
      return () => ({
        type: 'rdp',
        host: host.value,
        port: parseInt(port.value, 10) || 3389,
        user: user.value || null,
        password: pw.value || null,
        domain: domain.value || null,
        width: parseInt(width.value, 10) || 1280,
        height: parseInt(height.value, 10) || 720,
      });
    }

    let getSpec = buildTypeFields(type);
    typeSelect.addEventListener('change', () => {
      getSpec = buildTypeFields(typeSelect.value);
    });

    const buttons = document.createElement('div');
    buttons.className = 'form-buttons';
    const cancel = document.createElement('button');
    cancel.type = 'button';
    cancel.textContent = t('common.cancel');
    cancel.addEventListener('click', () => {
      _dbg('dialog closed by cancel');
      overlay.remove();
    });
    const save = document.createElement('button');
    save.type = 'submit';
    save.textContent = existing ? t('common.save') : t('dialog.createOpen');
    buttons.appendChild(cancel);
    buttons.appendChild(save);
    form.appendChild(buttons);

    form.addEventListener('submit', async (e) => {
      e.preventDefault();
      _dbg('dialog submitted');
      let spec;
      try {
        spec = getSpec();
      } catch (err) {
        alert(String((err && err.message) || err));
        return;
      }
      const sessionObj = {
        id: existing ? existing.id : crypto.randomUUID(),
        name: nameInput.value || spec.host || t('common.session'),
        ...spec,
        appearance: existing ? existing.appearance || null : null,
        auto_reconnect: existing ? !!existing.auto_reconnect : false,
        last_used: existing ? existing.last_used || null : null,
      };
      const saved = await this.store.saveSession(sessionObj);
      overlay.remove();
      await this.refresh();
      if (this.onOpen)
        this.onOpen(this.specOf(saved), saved.name, saved.id, !!saved.auto_reconnect);
    });

    modal.appendChild(form);
    overlay.appendChild(modal);
    overlay.addEventListener('mousedown', (e) => {
      if (e.target === overlay) {
        _dbg('dialog closed by overlay mousedown');
        overlay.remove();
      }
    });
    document.body.appendChild(overlay);
    _dbg('dialog shown');
    nameInput.focus();
  }
}

/// Default IPC-backed store facade used by app.js.
export function ipcStore() {
  return {
    listSessions: () => invoke('list_sessions'),
    saveSession: (s) => invoke('save_session', { session: s }),
    deleteSession: (id) => invoke('delete_session', { id }),
    touchSession: (id) => invoke('touch_session', { id }),
    listSerialPorts: () => invoke('list_serial_ports'),
  };
}