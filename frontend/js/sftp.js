// SFTP file panel for SSH panes: browse remote directories, multi-select,
// download/upload with per-transfer progress and cancel. One backend
// connection per SSH pane, keyed by pane id.
import { invoke, encodeB64, makeChannel } from './ipc.js';
import { t } from './i18n.js';

/// Gate aid: same dbg reporting channel every module uses (report_js_error
/// with a "dbg:" prefix keeps it out of the js-error cleanliness gates).
function _dbg(msg) {
  try {
    invoke('report_js_error', { message: `dbg: ${msg}` }).catch(() => {});
  } catch (_) {}
}

/// Transfer tokens: crypto.randomUUID when the webview exposes it, otherwise
/// a timestamp+random fallback (Tauri's Linux origin is not always secure).
function newToken() {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID();
  }
  return `t${Date.now().toString(36)}${Math.random().toString(36).slice(2, 10)}`;
}

function formatSize(bytes) {
  if (bytes === null || bytes === undefined) return '';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let v = bytes;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i += 1;
  }
  return `${i === 0 ? String(v) : v.toFixed(1)} ${units[i]}`;
}

function formatMtime(sec) {
  if (!sec) return '';
  const d = new Date(sec * 1000);
  const p = (n) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

/// Join a remote directory path and a child name (POSIX-style, relative to
/// the login directory when `cur` is null).
function joinPath(cur, name) {
  if (!cur) return name;
  return `${cur}/${name}`;
}

/// Pure percent arithmetic for a transfer progress bar (T4, 0.3.0). Unknown
/// or non-positive totals yield 0 (the UI then shows an indeterminate bar).
export function progressPercent(done, total) {
  if (!Number.isFinite(total) || total <= 0) return 0;
  const d = Number.isFinite(done) ? done : 0;
  return Math.min(100, Math.max(0, Math.round((d / total) * 100)));
}

/// Pure selection update (T4, 0.3.0): a plain click REPLACES the selection
/// with `id`; an additive (ctrl/meta) click TOGGLES it. Mutates `sel` in
/// place and returns it for chaining.
export function toggleSelect(sel, id, additive) {
  if (additive) {
    if (sel.has(id)) sel.delete(id);
    else sel.add(id);
  } else {
    sel.clear();
    sel.add(id);
  }
  return sel;
}

export class SftpPanel {
  /// asideEl: the #sftp-panel element (must contain the ids used below).
  constructor(asideEl) {
    this.el = asideEl;
    this.listEl = asideEl.querySelector('#sftp-list');
    this.crumbEl = asideEl.querySelector('#sftp-breadcrumb');
    this.statusEl = asideEl.querySelector('#sftp-status');
    this.toolbarEl = asideEl.querySelector('#sftp-toolbar');
    this.progressEl = asideEl.querySelector('#sftp-progress');
    this.uploadBtn = asideEl.querySelector('#sftp-upload');
    this.fileInput = asideEl.querySelector('#sftp-file-input');
    /// paneId -> { connId, path }. `path` null means the login directory.
    this.conns = new Map();
    this.paneId = null;
    this.seq = 0; // selection token: stale async results are dropped
    /// 0.4.3: the panel is hidden by default; #btn-files (tabbar) toggles it.
    this.visible = false;
    /// Multi-select state (T4): selected file names in the current directory,
    /// plus the directory path they belong to (selection resets on cd).
    this.sel = new Set();
    this.selDir = undefined;
    this.curEntry = null;
    /// token -> progress row element, so events and cancel buttons can find
    /// their row. Terminal states schedule removal (see _finishRow).
    this.rows = new Map();
    this.uploadBtn.addEventListener('click', () => this.fileInput.click());
    this.fileInput.addEventListener('change', () => this._onFilesPicked());
  }

  setStatus(text) {
    this.statusEl.textContent = text || '';
  }

  /// 0.4.3: flip panel visibility (wired to #btn-files in the tabbar) and
  /// log the state for headless gates.
  toggle() {
    this.setVisible(!this.visible);
  }

  setVisible(v) {
    this.visible = v;
    this.el.classList.toggle('hidden', !v);
    _dbg(`sftpvisible=${this.visible}`);
  }

  /// Show the panel for the selected pane (SSH specs only) and reconcile
  /// connections: panes in `livePaneIds` keep theirs, dead ones are closed.
  /// Called fire-and-forget from the pane:selected handler.
  async sync(pane, livePaneIds) {
    try {
      for (const [pid, entry] of [...this.conns]) {
        if (!livePaneIds.includes(pid)) {
          invoke('sftp_close', { id: entry.connId }).catch(() => {});
          this.conns.delete(pid);
        }
      }
      const seq = ++this.seq;
      if (!pane || !pane.spec || pane.spec.type !== 'ssh') {
        this.paneId = null;
        this.curEntry = null;
        this.sel.clear();
        this.selDir = undefined;
        // 0.4.3: a non-ssh selection closes the panel explicitly.
        this.setVisible(false);
        this._renderToolbar();
        return;
      }
      this.paneId = pane.id;
      // 0.4.3: ssh panes NO LONGER auto-show the panel — visibility follows
      // the user's explicit toggle (this.visible); the probe keeps gates informed.
      this.setVisible(this.visible);
      let entry = this.conns.get(pane.id);
      if (!entry) {
        this.setStatus(t('sftp.connecting', { user: pane.spec.user, host: pane.spec.host }));
        try {
          const connId = await invoke('sftp_open', { spec: pane.spec });
          if (seq !== this.seq) return; // selection changed while connecting
          entry = { connId, path: null };
          this.conns.set(pane.id, entry);
        } catch (e) {
          if (seq !== this.seq) return;
          this.setStatus(t('sftp.error', { error: e }));
          return;
        }
      }
      await this.refresh(entry, seq);
    } catch (e) {
      this.setStatus(t('sftp.error', { error: e }));
    }
  }

  async refresh(entry, seq) {
    this.setStatus(t('sftp.loading'));
    try {
      const entries = await invoke('sftp_list', { id: entry.connId, path: entry.path || null });
      if (seq !== this.seq) return;
      this.curEntry = entry;
      // Selection belongs to one directory: reset it whenever we cd elsewhere.
      if (entry.path !== this.selDir) {
        this.sel.clear();
        this.selDir = entry.path;
      }
      // Reconcile the toolbar BEFORE rendering rows: hiding/showing it shifts
      // the list vertically, so row rects (logged in renderList) must reflect
      // the settled layout.
      this._renderToolbar();
      // Gate aid: the static upload button reports its rect (the dynamic
      // toolbar buttons are logged by _renderToolbar itself).
      if (this.uploadBtn) {
        const ur = this.uploadBtn.getBoundingClientRect();
        _dbg(
          `rect kind=button id=sftp-upload x=${Math.round(ur.x)} y=${Math.round(ur.y)} w=${Math.round(ur.width)} h=${Math.round(ur.height)}`
        );
      }
      this.renderCrumb(entry);
      this.renderList(entries, entry);
      this.setStatus(t('sftp.count', { n: entries.length }));
      // Gate aid: log the directory we are in.
      _dbg(`sftpcrumb path=${entry.path || '~'}`);
    } catch (e) {
      if (seq !== this.seq) return;
      this.setStatus(t('sftp.error', { error: e }));
    }
  }

  renderCrumb(entry) {
    this.crumbEl.innerHTML = '';
    const mk = (label, path, first) => {
      if (!first) {
        const sep = document.createElement('span');
        sep.className = 'sftp-crumb-sep';
        sep.textContent = '/';
        this.crumbEl.appendChild(sep);
      }
      const s = document.createElement('span');
      s.className = 'sftp-crumb';
      s.textContent = label;
      s.addEventListener('click', () => {
        entry.path = path || null;
        this.refresh(entry, ++this.seq);
      });
      this.crumbEl.appendChild(s);
      // Gate aid: crumb rects let gates force a re-render (settles row
      // coordinates after the toolbar reveal shifts the list).
      const r = s.getBoundingClientRect();
      _dbg(
        `sftpcrect label=${label} x=${Math.round(r.x)} y=${Math.round(r.y)} w=${Math.round(r.width)} h=${Math.round(r.height)}`
      );
    };
    mk('~', null, true);
    let acc = null;
    for (const part of entry.path ? entry.path.split('/') : []) {
      acc = joinPath(acc, part);
      mk(part, acc, false);
    }
  }

  renderList(entries, entry) {
    this.listEl.innerHTML = '';
    if (entries.length === 0) {
      const empty = document.createElement('div');
      empty.className = 'sftp-empty';
      empty.textContent = t('sftp.empty');
      this.listEl.appendChild(empty);
      return;
    }
    for (const e of entries) {
      const row = document.createElement('div');
      row.className = 'sftp-entry';
      if (this.sel.has(e.name)) row.classList.add('selected');
      const icon = document.createElement('span');
      icon.className = 'sftp-icon';
      icon.textContent = e.is_dir ? '\u{1F4C1}' : '\u{1F4C4}';
      const name = document.createElement('span');
      name.className = 'sftp-name';
      name.textContent = e.name;
      name.title = `${e.name}${e.is_dir ? '' : ` (${formatSize(e.size)})`}`;
      const meta = document.createElement('span');
      meta.className = 'sftp-meta';
      meta.textContent = e.is_dir ? formatMtime(e.mtime) : formatSize(e.size);
      row.appendChild(icon);
      row.appendChild(name);
      row.appendChild(meta);
      // T4 multi-select: plain click selects only this row; ctrl/meta-click
      // toggles it within the current selection.
      row.addEventListener('click', (ev) => {
        toggleSelect(this.sel, e.name, ev.ctrlKey || ev.metaKey);
        this._syncSelection();
        // Gate aid: prove which row received the click.
        _dbg(`sftpclick name=${e.name} ctrl=${!!(ev.ctrlKey || ev.metaKey)}`);
      });
      row.addEventListener('dblclick', () => {
        if (e.is_dir) {
          entry.path = joinPath(entry.path, e.name);
          this.refresh(entry, ++this.seq);
        } else {
          this._downloadOne(entry, e.name);
        }
      });
      this.listEl.appendChild(row);
      // Gate aid: rows report their page rect so live gates can click them.
      const r = row.getBoundingClientRect();
      _dbg(
        `sftprow name=${e.name} x=${Math.round(r.x)} y=${Math.round(r.y)} w=${Math.round(r.width)} h=${Math.round(r.height)}`
      );
    }
  }

  /// Re-apply the selection classes to the visible rows and refresh the
  /// toolbar (Download (N) + Cancel-all appear whenever something is picked).
  _syncSelection() {
    for (const row of this.listEl.querySelectorAll('.sftp-entry')) {
      const name = row.querySelector('.sftp-name');
      if (name && this.sel.has(name.textContent)) row.classList.add('selected');
      else row.classList.remove('selected');
    }
    this._renderToolbar();
    // Gate aid: selection size proves multi-select reached the backend path.
    _dbg(`sftpsel n=${this.sel.size}`);
  }

  _renderToolbar() {
    this.toolbarEl.innerHTML = '';
    if (this.sel.size === 0) {
      this.toolbarEl.classList.add('hidden');
      return;
    }
    this.toolbarEl.classList.remove('hidden');
    const dl = document.createElement('button');
    dl.className = 'sftp-tool-btn';
    dl.id = 'sftp-dl';
    dl.textContent = t('sftp.downloadN', { n: this.sel.size });
    dl.addEventListener('click', () => this._downloadSelected());
    this.toolbarEl.appendChild(dl);
    const cancel = document.createElement('button');
    cancel.className = 'sftp-tool-btn';
    cancel.id = 'sftp-cancel';
    cancel.textContent = t('sftp.cancel');
    cancel.addEventListener('click', () => this._cancelAll());
    this.toolbarEl.appendChild(cancel);
    // Gate aid: toolbar buttons report their rects like every other button,
    // and the container's rect proves the layout shift selectors must account
    // for (revealing the toolbar pushes the file list down by its height).
    for (const el of [dl, cancel]) {
      const r = el.getBoundingClientRect();
      _dbg(
        `rect kind=button id=${el.id} x=${Math.round(r.x)} y=${Math.round(r.y)} w=${Math.round(r.width)} h=${Math.round(r.height)}`
      );
    }
    const tr = this.toolbarEl.getBoundingClientRect();
    _dbg(
      `rect kind=container id=sftp-toolbar x=${Math.round(tr.x)} y=${Math.round(tr.y)} w=${Math.round(tr.width)} h=${Math.round(tr.height)}`
    );
  }

  async _downloadSelected() {
    const entry = this.curEntry;
    if (!entry) return;
    const names = [...this.sel];
    this.setStatus(t('sftp.downloading', { name: names.join(', ') }));
    // Sequential queue: one transfer at a time keeps progress rows readable.
    for (const name of names) {
      await this._downloadOne(entry, name);
    }
  }

  /// One download with a frontend-generated transfer token; progress events
  /// arrive on a dedicated Channel and drive the row's bar.
  async _downloadOne(entry, name) {
    const token = newToken();
    const row = this._progressRow(token, name, 'download');
    const ch = makeChannel((p) => this._onProgress(p, row));
    try {
      await invoke('sftp_download', {
        id: entry.connId,
        remote: joinPath(entry.path, name),
        token,
        onProgress: ch,
      });
    } catch (e) {
      // Gate aid: surface invoke rejections (they never reach the status bar).
      _dbg(`sftpdl error name=${name}: ${e}`);
      this._markError(row, e);
    }
  }

  _cancelAll() {
    for (const token of [...this.rows.keys()]) {
      const entry = this.curEntry;
      if (!entry) break;
      invoke('sftp_cancel', { id: entry.connId, token }).catch(() => {});
    }
  }

  /// Apply a progress event to its row: running updates the bar, terminal
  /// states style the row and schedule its removal after 3 s.
  _onProgress(p, row) {
    if (!row.isConnected) return;
    const bar = row.querySelector('.sftp-bar-fill');
    const pct = progressPercent(p.done, p.total);
    if (bar) bar.style.width = `${pct}%`;
    if (p.state === 'running') return;
    // Gate aid: terminal states are logged so gates can wait for completion.
    _dbg(`sftpprog state=${p.state} name=${p.name}`);
    if (p.state === 'error') {
      this._markError(row, null);
      return;
    }
    row.classList.add(p.state === 'cancelled' ? 'cancelled' : 'done');
    setTimeout(() => {
      row.classList.add('fading');
      setTimeout(() => {
        row.remove();
        this.rows.delete(p.transfer);
      }, 400);
    }, 3000);
  }

  _markError(row, e) {
    if (!row || !row.isConnected) return;
    row.classList.add('errored');
    const label = row.querySelector('.sftp-prog-name');
    if (label && e) label.title = String(e);
    setTimeout(() => {
      row.classList.add('fading');
      setTimeout(() => {
        row.remove();
        this.rows.delete(row.dataset.token);
      }, 400);
    }, 3000);
  }

  /// Create and register a progress row: name, percent bar and a cancel (✕)
  /// button that trips `sftp_cancel` for its token.
  _progressRow(token, name, kind) {
    const row = document.createElement('div');
    row.className = 'sftp-prog-row';
    row.dataset.token = token;
    const label = document.createElement('span');
    label.className = 'sftp-prog-name';
    // 2026-12-30: 📤/📥 emoji prefix dropped (visual-system spec: no emoji;
    // transfer direction is already conveyed by the row context).
    label.textContent = name;
    label.title = name;
    const track = document.createElement('span');
    track.className = 'sftp-bar-track';
    const fill = document.createElement('span');
    fill.className = 'sftp-bar-fill';
    fill.style.width = '0%';
    track.appendChild(fill);
    const x = document.createElement('button');
    x.className = 'sftp-prog-x';
    // 2026-12-30: ✕ glyph → inline SVG (visual-system spec: no text glyphs).
    x.innerHTML =
      '<svg viewBox="0 0 24 24" width="10" height="10" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" aria-hidden="true"><path d="M6 6l12 12M18 6L6 18"/></svg>';
    x.title = t('sftp.cancel');
    x.addEventListener('click', () => {
      const entry = this.conns.get(this.paneId);
      if (entry) invoke('sftp_cancel', { id: entry.connId, token }).catch(() => {});
    });
    row.appendChild(label);
    row.appendChild(track);
    row.appendChild(x);
    this.progressEl.appendChild(row);
    this.rows.set(token, row);
    // Gate aid: prove a progress row exists for the transfer.
    _dbg(`sftpprog started name=${name}`);
    return row;
  }

  /// Webview file picker path (multi): read each picked file into base64 and
  /// upload it sequentially as remote_dir/name with progress + cancel.
  async _onFilesPicked() {
    const files = this.fileInput.files ? [...this.fileInput.files] : [];
    this.fileInput.value = '';
    // Gate aid: report every picked file (names can be surprising).
    _dbg(`sftppick n=${files.length}`);
    for (const f of files) {
      const codes = [...f.name].map((c) => c.charCodeAt(0)).join(",");
      _dbg(`sftppick name=${f.name} size=${f.size} codes=${codes}`);
    }
    if (files.length === 0) return;
    const entry = this.conns.get(this.paneId);
    if (!entry) return;
    this.setStatus(
      t('sftp.uploading', { name: files.map((f) => f.name).join(', ') }),
    );
    for (const file of files) {
      await this._uploadOne(entry, file);
    }
    this.setStatus(t('sftp.uploaded', { name: files.map((f) => f.name).join(', ') }));
  }

  async _uploadOne(entry, file) {
    const token = newToken();
    const row = this._progressRow(token, file.name, 'upload');
    const ch = makeChannel((p) => this._onProgress(p, row));
    try {
      const buf = new Uint8Array(await file.arrayBuffer());
      await invoke('sftp_upload_data', {
        id: entry.connId,
        remoteDir: entry.path || '.',
        name: file.name,
        dataB64: encodeB64(buf),
        token,
        onProgress: ch,
      });
    } catch (e) {
      // Gate aid: surface invoke rejections (they never reach the status bar).
      _dbg(`sftpus error name=${file.name}: ${e}`);
      this._markError(row, e);
    }
  }
}