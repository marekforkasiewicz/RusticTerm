// SFTP file panel for SSH panes: browse remote directories, multi-select,
// download/upload with per-transfer progress and cancel. One backend
// connection per SSH pane, keyed by pane id.
import { invoke, encodeB64, makeChannel } from './ipc.js';
import { t } from './i18n.js';
import { promptModal, confirmModal, openModal } from './modals.js';
import { showMenu } from './menu.js';
import { openEditor } from './fileeditor.js';

/// Gate aid: same dbg reporting channel every module uses (report_js_error
/// with a "dbg:" prefix keeps it out of the js-error cleanliness gates).
function _dbg(msg) {
  try {
    invoke('report_js_error', { message: `dbg: ${msg}` }).catch(() => {});
  } catch (_) {}
}

/// 0.6.2 (Marek 2027-01-01, "oznacz czytelnie katalogi ikona"): row markers
/// as inline SVG. The webview host has NO emoji font installed, so the old
/// 📁/📄 text glyphs rendered as empty tofu boxes — directories and files
/// were indistinguishable. currentColor + 1em keeps the icons theme-aware
/// and scales them with the panel text size (Ctrl+wheel).
const DIR_ICON_SVG =
  '<svg viewBox="0 0 16 16" width="1em" height="1em" aria-hidden="true" focusable="false">' +
  '<path fill="currentColor" d="M1.2 3.1a.8.8 0 0 1 .8-.8h4.1l1.6 1.6h6.9a.8.8 0 0 1 .8.8v8.2a.8.8 0 0 1-.8.8H2a.8.8 0 0 1-.8-.8z"/>' +
  '</svg>';
const FILE_ICON_SVG =
  '<svg viewBox="0 0 16 16" width="1em" height="1em" aria-hidden="true" focusable="false">' +
  '<path fill="currentColor" d="M3.6 1.6a.8.8 0 0 1 .8-.8h5l3.4 3.4v9.8a.8.8 0 0 1-.8.8H4.4a.8.8 0 0 1-.8-.8z" opacity=".6"/>' +
  '<path fill="currentColor" d="M9.2 1.1l3.7 3.7H9.9a.7.7 0 0 1-.7-.7z"/>' +
  '</svg>';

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

/// Pure name validation for the mkdir/rename prompts (T3, 0.6.0; Node-tested
/// in modals.test.mjs): rejects empty/whitespace-only, "."/".." and anything
/// with a path separator — the panel only ever creates/renames WITHIN the
/// current directory. Returns { ok, reason } or { ok, name } (trimmed).
export function validateEntryName(name) {
  const n = typeof name === 'string' ? name.trim() : '';
  if (!n) return { ok: false, reason: 'empty' };
  if (n === '.' || n === '..') return { ok: false, reason: 'dot' };
  if (n.includes('/')) return { ok: false, reason: 'slash' };
  return { ok: true, name: n };
}

// T4 (0.6.0): permission-mode helpers for the Properties modal. Entry.mode
// carries the RAW st_mode (file-type bits included), so the helpers mask to
// the permission space and treat setuid/setgid/sticky (0o7000) as pass-through
// supplied by a base mode — the 3x3 checkbox grid cannot express them, and
// Apply must not silently strip them from e.g. a 4755 binary. Node-tested in
// sftp.test.mjs (known vectors + round-trips).

const RWX_WHO = [
  ['owner', 6],
  ['group', 3],
  ['other', 0],
];
const RWX_BITS = [
  ['r', 2],
  ['w', 1],
  ['x', 0],
];

/// st_mode -> the 3x3 rwx grid (file-type and special bits ignored).
export function rwxFromMode(mode) {
  const m = Number.isFinite(mode) ? mode : 0;
  const out = {};
  for (const [who, shift] of RWX_WHO) {
    out[who] = {};
    for (const [p, bit] of RWX_BITS) {
      out[who][p] = Boolean(m & (1 << (shift + bit)));
    }
  }
  return out;
}

/// The 3x3 rwx grid -> st_mode. `baseMode` (optional) supplies the special
/// bits the grid cannot carry (setuid/setgid/sticky are preserved; anything
/// above 0o7777 except 0o7000 — i.e. file-type bits — is dropped, since
/// chmod must not receive them).
export function modeFromRwx(rwx, baseMode = 0) {
  let m = (Number.isFinite(baseMode) ? baseMode : 0) & 0o7000;
  for (const [who, shift] of RWX_WHO) {
    for (const [p, bit] of RWX_BITS) {
      if (rwx?.[who]?.[p]) m |= 1 << (shift + bit);
    }
  }
  return m;
}

/// Raw st_mode of a symbolic link (S_IFLNK)?
export function isSymlink(mode) {
  return Number.isFinite(mode) && (mode & 0o170000) === 0o120000;
}

/// st_mode -> display octal ("0644", "4755"); file-type bits masked off.
export function formatOctal(mode) {
  return ((Number.isFinite(mode) ? mode : 0) & 0o7777).toString(8).padStart(4, '0');
}

/// T5 (0.6.0): the webkitGetAsEntry walk yields a FLAT descriptor list
/// ({relativePath, name, isDir}; folders and files alike, folders carrying no
/// bytes). Turn it into the upload plan: one upload per file with relDir
/// preserving the subfolder structure relative to the drop root, plus the two
/// counts the folder-confirm dialog needs. folderCount counts DISTINCT
/// non-empty relDir values (folders that receive files) — grammar-safe for
/// the confirm text (the deleteMany precedent) and equal to the number of
/// top-level dropped folders in the common case. Empty folders contribute
/// nothing: no upload, no confirm, no count.
export function planFolderUpload(files) {
  const uploads = [];
  for (const f of files || []) {
    if (!f || f.isDir) continue;
    const rel = String(f.relativePath ?? '');
    const i = rel.lastIndexOf('/');
    uploads.push({
      relDir: i === -1 ? '' : rel.slice(0, i),
      name: i === -1 ? rel : rel.slice(i + 1),
    });
  }
  const dirs = new Set(uploads.map((u) => u.relDir).filter((d) => d !== ''));
  return { fileCount: uploads.length, folderCount: dirs.size, uploads };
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

/// T11 (0.6.0): trailing-edge debouncer. Each call REPLACES the pending
/// callback; it fires once, `ms` after the LAST call — a chatty OSC 7 stream
/// (or a `cd` burst) collapses to a single panel refresh with the latest
/// value. `cancel()` discards a pending call (no-op when idle).
export function makeDebouncer(ms) {
  let timer = null;
  let pending = null;
  const schedule = (fn) => {
    pending = fn;
    if (timer) clearTimeout(timer);
    timer = setTimeout(() => {
      timer = null;
      const f = pending;
      pending = null;
      if (f) f();
    }, ms);
  };
  schedule.cancel = () => {
    if (timer) clearTimeout(timer);
    timer = null;
    pending = null;
  };
  return schedule;
}

/// T11 (0.6.0): OSC 7 path -> panel path. Keep absolute paths as-is, strip
/// trailing slashes (root excepted); "" and "/" both normalize to "/".
export function cwdToPanelPath(p) {
  if (typeof p !== 'string' || p === '') return '/';
  let s = p;
  while (s.length > 1 && s.endsWith('/')) s = s.slice(0, -1);
  return s === '' ? '/' : s;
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
    // T3 (0.6.0): header ops — mkdir always available, rename needs exactly
    // one selected row (re-evaluated by _syncHeaderButtons).
    this.mkdirBtn = asideEl.querySelector('#sftp-mkdir');
    this.renameBtn = asideEl.querySelector('#sftp-rename');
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
    /// T4 (0.6.0): the entries of the currently rendered directory, so the
    /// context-menu flows (delete/properties) can look up is_dir/size/mtime/
    /// mode by name (the selection itself stores names only).
    this.entries = [];
    /// token -> progress row element, so events and cancel buttons can find
    /// their row. Terminal states schedule removal (see _finishRow).
    this.rows = new Map();
    /// 0.6.2: fired when the USER navigates (folder dblclick / breadcrumb
    /// click) — app.js records it per pane so a first cwd report stops
    /// short of yanking them back (cwd-follow point 2). Shell-driven cd()
    /// does NOT fire it.
    this.onUserNav = null;
    this.uploadBtn.addEventListener('click', () => this.fileInput.click());
    this.fileInput.addEventListener('change', () => this._onFilesPicked());
    this._bindDropZone(); // T5 (0.6.0): OS→panel drag & drop
    if (this.mkdirBtn) this.mkdirBtn.addEventListener('click', () => this._mkdirFlow());
    if (this.renameBtn) this.renameBtn.addEventListener('click', () => this._renameFlow());
  }

  /// T3 (0.6.0): rename acts on exactly one selection; mkdir is always live.
  /// Called from _renderToolbar (which _syncSelection and refresh both hit),
  /// so the disabled state tracks the selection without extra wiring.
  _syncHeaderButtons() {
    if (this.renameBtn) this.renameBtn.disabled = this.sel.size !== 1;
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
    // 0.6.2: the files-panel resize handle hides with the panel (otherwise
    // it would dangle at the window edge with nothing to resize).
    const handle = document.getElementById('handle-sftp');
    if (handle) handle.classList.toggle('hidden', !v);
    _dbg(`sftpvisible=${this.visible}`);
  }

  /// T11 (0.6.0): the terminal shell reported its cwd (OSC 7 via a Cwd
  /// chunk). Move the panel entry to that directory — ONLY while the panel
  /// is visible (the user's explicit toggle governs visibility; a hidden
  /// panel keeps its place). refresh() resets the selection on path change.
  cd(path) {
    const entry = this.conns.get(this.paneId);
    if (!entry || !this.visible) return;
    const p = cwdToPanelPath(path);
    if (entry.path === p) return; // same directory: no-op (OSC 7 spam)
    entry.path = p;
    _dbg(`sftpcd path=${p}`);
    this.refresh(entry, ++this.seq);
  }

  /// 0.6.2: the directory the panel currently shows for a pane (null = login
  /// dir, undefined = no connection yet). app.js feeds this to the
  /// cwd-follow decision so an already-shown dir never reloads (point 3).
  displayedPath(paneId) {
    const entry = this.conns.get(paneId);
    return entry ? entry.path : undefined;
  }

  /// 0.6.2: true while the user has any row selected (login-dir first-report
  /// guard, cwd-follow point 2b: a reload would clear the selection).
  hasSelection() {
    return this.sel.size > 0;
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
      // T3 gate aid: the mkdir/rename header chips report rects + disabled
      // state (gates click by coordinates and assert the rename enablement).
      for (const b of [this.mkdirBtn, this.renameBtn]) {
        if (!b) continue;
        const br = b.getBoundingClientRect();
        _dbg(
          `rect kind=button id=${b.id} x=${Math.round(br.x)} y=${Math.round(br.y)} w=${Math.round(br.width)} h=${Math.round(br.height)} disabled=${b.disabled ? 1 : 0}`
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
        if (this.onUserNav) this.onUserNav(); // 0.6.2: user navigation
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
    this.entries = entries; // T4: context-menu flows look up records by name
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
      row.className = `sftp-entry ${e.is_dir ? 'is-dir' : 'is-file'}`;
      if (this.sel.has(e.name)) row.classList.add('selected');
      const icon = document.createElement('span');
      icon.className = `sftp-icon ${e.is_dir ? 'sftp-icon-dir' : 'sftp-icon-file'}`;
      icon.innerHTML = e.is_dir ? DIR_ICON_SVG : FILE_ICON_SVG;
      const name = document.createElement('span');
      name.className = 'sftp-name';
      name.textContent = e.name;
      // 0.6.2 (Claude review): the row title carries the meta EVEN WHEN the
      // meta column is hidden at narrow panel widths — nothing is lost.
      name.title = `${e.name} (${e.is_dir ? formatMtime(e.mtime) : formatSize(e.size)})`;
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
          if (this.onUserNav) this.onUserNav(); // 0.6.2: user navigation
          this.refresh(entry, ++this.seq);
        } else {
          // T7 (0.6.0): REPURPOSED from download (spec §2) — files open in
          // the editor; Download stays reachable via context menu + toolbar.
          this._editFlow(e.name);
        }
      });
      // T4 (0.6.0): right-click opens the shared context menu. If the clicked
      // row is not part of the current selection, the action applies to just
      // this row (selection becomes {row}); a row already selected inside a
      // multi-selection keeps the whole selection (Delete/Download semantics).
      row.addEventListener('contextmenu', (ev) => {
        ev.preventDefault();
        if (!this.sel.has(e.name)) {
          toggleSelect(this.sel, e.name, false);
          this._syncSelection();
        }
        this._showRowMenu(ev.clientX, ev.clientY);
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
    // T3: the header rename button's disabled state follows the selection,
    // and every selection change funnels through here (via _syncSelection).
    this._syncHeaderButtons();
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
    const row = this._progressRow(token, name);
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

  // --- T3 (0.6.0): mkdir / rename flows (header buttons + T4 context menu) ---

  /// Create a folder in the current directory: prompt → validate → invoke →
  /// refresh. Errors land in the status bar (never a thrown dialog).
  async _mkdirFlow() {
    const entry = this.curEntry;
    if (!entry) return;
    const name = await promptModal({
      title: t('sftp.mkdir'),
      label: t('sftp.newFolderPrompt'),
      submitLabel: t('common.confirm'),
    });
    if (name === null) return; // dismissed
    const v = validateEntryName(name);
    if (!v.ok) {
      this.setStatus(t('sftp.badName', { reason: t(`sftp.badReason.${v.reason}`) }));
      return;
    }
    try {
      await invoke('sftp_mkdir', { id: entry.connId, path: joinPath(entry.path, v.name) });
      _dbg(`sftpmkdir ok name=${v.name}`);
      await this.refresh(entry, ++this.seq);
    } catch (e) {
      _dbg(`sftpmkdir error name=${v.name}: ${e}`);
      this.setStatus(t('sftp.error', { error: e }));
    }
  }

  /// Rename the single selected row: prompt (pre-filled) → validate → probe
  /// the target with stat → if it exists, a REPLACE confirm (N3: the protocol
  /// overwrites, the UI must ask first) → invoke → refresh.
  async _renameFlow() {
    const entry = this.curEntry;
    if (!entry || this.sel.size !== 1) return;
    const from = [...this.sel][0];
    const name = await promptModal({
      title: t('sftp.rename'),
      label: t('sftp.renamePrompt'),
      value: from,
      submitLabel: t('common.confirm'),
    });
    if (name === null || name === from) return; // dismissed or no-op
    const v = validateEntryName(name);
    if (!v.ok) {
      this.setStatus(t('sftp.badName', { reason: t(`sftp.badReason.${v.reason}`) }));
      return;
    }
    // validateEntryName trims: "a.txt " is still a.txt. Renaming a file onto
    // itself must never reach the replace path.
    if (v.name === from) return;
    const to = joinPath(entry.path, v.name);
    try {
      // Conflict probe: a hit needs the user's consent to replace; the server
      // refuses an existing target otherwise.
      let exists = false;
      try {
        await invoke('sftp_stat', { id: entry.connId, path: to });
        exists = true;
      } catch (_) {
        exists = false; // stat error: treat as absent (the rename will report)
      }
      if (exists) {
        const ok = await confirmModal({
          title: t('sftp.rename'),
          body: t('sftp.replaceConfirm', { name: v.name }),
          confirmLabel: t('sftp.replaceBtn'),
          confirmKind: 'danger',
          cancelLabel: t('common.cancel'),
        });
        if (!ok) return;
      }
      await invoke('sftp_rename', {
        id: entry.connId,
        from: joinPath(entry.path, from),
        to,
        overwrite: exists,
      });
      _dbg(`sftprename ok from=${from} to=${v.name}`);
      // The selection follows the renamed entry: the toolbar's Download (N)
      // stays truthful and the row re-highlights after the refresh.
      this.sel.delete(from);
      this.sel.add(v.name);
      await this.refresh(entry, ++this.seq);
    } catch (e) {
      _dbg(`sftprename error from=${from}: ${e}`);
      this.setStatus(t('sftp.error', { error: e }));
    }
  }

  // --- T4 (0.6.0): row context menu + delete + properties -------------------

  /// The shared .ctx-menu (menu.js). Rename/Properties are single-selection
  /// only (disabled otherwise — properties needs one record's mode/size);
  /// Download/Delete apply to the WHOLE selection. T7 adds an Edit item here
  /// (the items array makes that a one-entry change).
  _showRowMenu(x, y) {
    const single = this.sel.size === 1;
    const selNames = [...this.sel];
    const sole = single ? this.entries.find((x2) => x2.name === selNames[0]) : null;
    // T7: Edit applies to a single FILE only (directories keep cd-into).
    const editDisabled = !sole || sole.is_dir;
    showMenu({
      x,
      y,
      items: [
        {
          id: 'edit',
          label: t('common.edit'),
          disabled: editDisabled,
          onClick: () => this._editFlow(selNames[0]),
        },
        { id: 'rename', label: t('sftp.rename'), disabled: !single, onClick: () => this._renameFlow() },
        {
          id: 'properties',
          label: t('sftp.properties'),
          disabled: !single,
          onClick: () => this._propertiesFlow(),
        },
        { id: 'download', label: t('sftp.download'), onClick: () => this._downloadSelected() },
        { id: 'delete', label: t('common.delete'), danger: true, onClick: () => this._deleteFlow() },
      ],
    });
  }

  /// T7 (0.6.0): open the remote editor for one file row (double-click or the
  /// context-menu Edit item). The panel owns the status bar and the listing
  /// refresh, so both arrive as callbacks; fileeditor.js stays panel-free.
  async _editFlow(name) {
    const entry = this.curEntry;
    if (!entry || !name) return;
    const e = this.entries.find((x) => x.name === name);
    if (!e || e.is_dir) return;
    await openEditor({
      connId: entry.connId,
      path: joinPath(entry.path, name),
      name,
      onStatus: (msg) => this.setStatus(msg),
      onSaved: () => this.refresh(entry, ++this.seq),
    });
  }

  /// Delete with a specific confirmation (never Yes/No — skill guidance):
  /// single file names it in the title, a single directory adds "and all of
  /// its contents" (recursive remove, T2), multi shows the count + first
  /// name. On confirm: sequential sftp_remove per name with a per-item
  /// state=ok|error dbg line for gates, then refresh. A failed item stays
  /// selected (its row still exists); the last error lands in the status bar.
  async _deleteFlow() {
    const entry = this.curEntry;
    if (!entry || this.sel.size === 0) return;
    const names = [...this.sel];
    const first = this.entries.find((x) => x.name === names[0]);
    let title;
    let body = '';
    if (names.length === 1) {
      title = t('sftp.deleteConfirmTitle', { name: names[0] });
      if (first && first.is_dir) body = t('sftp.deleteDirSuffix');
    } else {
      title = t('sftp.deleteMany', { n: names.length });
      body = names[0];
    }
    const ok = await confirmModal({
      title,
      body,
      confirmLabel: t('common.delete'),
      confirmKind: 'danger',
      cancelLabel: t('sftp.keepBtn'),
    });
    if (!ok) return;
    let lastError = null;
    for (const name of names) {
      try {
        await invoke('sftp_remove', { id: entry.connId, path: joinPath(entry.path, name) });
        this.sel.delete(name);
        _dbg(`sftpdelete name=${name} state=ok`);
      } catch (e) {
        lastError = e;
        _dbg(`sftpdelete name=${name} state=error: ${e}`);
      }
    }
    await this.refresh(entry, ++this.seq);
    if (lastError) this.setStatus(t('sftp.error', { error: lastError }));
  }

  /// Properties modal: read-only header (name/size/modified) + a 3x3 rwx
  /// checkbox grid + a live octal readout. The checkboxes are the SINGLE
  /// input — octal is display-only (one fewer error path, design §2). Apply
  /// sends mode u32 via sftp_chmod; setuid/setgid/sticky pass through from
  /// the original mode (the grid cannot express them and Apply must not
  /// silently strip them — see modeFromRwx).
  async _propertiesFlow() {
    const entry = this.curEntry;
    if (!entry || this.sel.size !== 1) return;
    const name = [...this.sel][0];
    const rec = this.entries.find((x) => x.name === name);
    if (!rec) return;
    let mode = rec.mode;
    if (isSymlink(mode)) {
      // chmod follows the link, and a link's own mode is always 0777: show
      // and edit the target's mode instead.
      try {
        mode = (await invoke('sftp_stat', { id: entry.connId, path: joinPath(entry.path, name) })).mode;
      } catch (e) {
        this.setStatus(t('sftp.error', { error: e }));
        return;
      }
    }
    const baseMode = Number.isFinite(mode) ? mode : 0;

    const body = document.createElement('div');

    // Read-only header.
    const head = document.createElement('div');
    head.className = 'sftp-prop-head';
    const kv = (k, v) => {
      const row = document.createElement('div');
      row.className = 'sftp-prop-kv';
      const ks = document.createElement('span');
      ks.className = 'sftp-prop-k';
      ks.textContent = k;
      const vs = document.createElement('span');
      vs.className = 'sftp-prop-v';
      vs.textContent = v;
      row.appendChild(ks);
      row.appendChild(vs);
      return row;
    };
    head.appendChild(kv(t('common.name'), rec.name));
    head.appendChild(kv(t('sftp.size'), formatSize(rec.size)));
    head.appendChild(kv(t('sftp.modified'), formatMtime(rec.mtime)));
    body.appendChild(head);

    // Permissions section: 3 rows (owner/group/other) x 3 columns (r/w/x).
    const sec = document.createElement('div');
    const sech = document.createElement('div');
    sech.className = 'sftp-prop-sech';
    sech.textContent = t('sftp.permissions');
    sec.appendChild(sech);
    const grid = document.createElement('div');
    grid.className = 'sftp-prop-grid';
    const WHO = [
      ['owner', t('sftp.owner')],
      ['group', t('sftp.group')],
      ['other', t('sftp.other')],
    ];
    const boxes = {};
    const init = rwxFromMode(baseMode);
    for (const [who, label] of WHO) {
      const row = document.createElement('div');
      row.className = 'sftp-prop-row';
      const ls = document.createElement('span');
      ls.className = 'sftp-prop-who';
      ls.textContent = label;
      row.appendChild(ls);
      for (const p of ['r', 'w', 'x']) {
        const lab = document.createElement('label');
        lab.className = 'sftp-prop-cell';
        const cb = document.createElement('input');
        cb.type = 'checkbox';
        cb.id = `sftp-prop-${who}-${p}`;
        cb.checked = init[who][p];
        lab.appendChild(cb);
        lab.appendChild(document.createTextNode(` ${p}`));
        row.appendChild(lab);
        boxes[`${who}-${p}`] = cb;
      }
      grid.appendChild(row);
    }
    sec.appendChild(grid);

    // Live octal readout (display-only) + the current-mode computation.
    const oct = document.createElement('div');
    oct.className = 'sftp-prop-octal';
    oct.id = 'sftp-prop-octal';
    const currentMode = () => {
      const g = {};
      for (const [who] of WHO) {
        g[who] = {};
        for (const p of ['r', 'w', 'x']) g[who][p] = boxes[`${who}-${p}`].checked;
      }
      return modeFromRwx(g, baseMode);
    };
    const syncOct = () => {
      const m = currentMode();
      oct.textContent = formatOctal(m);
      return m;
    };
    for (const key of Object.keys(boxes)) {
      boxes[key].addEventListener('change', () => {
        _dbg(`sftpprop octal=${formatOctal(syncOct())}`);
      });
    }
    syncOct();
    sec.appendChild(oct);
    body.appendChild(sec);

    await openModal({
      title: t('sftp.properties'),
      bodyEl: body,
      buttons: [
        {
          id: 'prop-apply',
          label: t('settings.apply'),
          kind: 'primary',
          onClick: async (close) => {
            const m = currentMode();
            let ok = true;
            try {
              await invoke('sftp_chmod', {
                id: entry.connId,
                path: joinPath(entry.path, name),
                mode: m,
              });
              _dbg(`sftpprop chmod ok name=${name} mode=${formatOctal(m)}`);
            } catch (e) {
              ok = false;
              _dbg(`sftpprop chmod error name=${name}: ${e}`);
              this.setStatus(t('sftp.error', { error: e }));
            }
            close(ok ? 'apply' : null);
            if (ok) {
              await this.refresh(entry, ++this.seq);
              this.setStatus(t('sftp.chmodDone', { mode: formatOctal(m) }));
            }
          },
        },
        { id: 'prop-cancel', label: t('common.cancel'), kind: 'ghost' },
      ],
      onReady: () => {
        // Gate hooks: checkbox rects (click by coordinates) + the opening
        // octal, so a gate can prove server state by reopening.
        for (const key of Object.keys(boxes)) {
          const cb = boxes[key];
          const r = cb.getBoundingClientRect();
          _dbg(
            `rect kind=checkbox id=${cb.id} x=${Math.round(r.x)} y=${Math.round(r.y)} w=${Math.round(r.width)} h=${Math.round(r.height)}`
          );
        }
        _dbg(`sftpprop open name=${name} octal=${formatOctal(currentMode())}`);
      },
    });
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
  _progressRow(token, name) {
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
    let failed = null;
    for (const file of files) {
      failed = (await this._uploadOne(entry, file)) || failed;
    }
    this.setStatus(
      failed
        ? t('sftp.error', { error: failed })
        : t('sftp.uploaded', { name: files.map((f) => f.name).join(', ') }),
    );
  }

  /// Returns null on success, the error otherwise.
  async _uploadOne(entry, file, relDir = '') {
    const token = newToken();
    const row = this._progressRow(token, file.name);
    const ch = makeChannel((p) => this._onProgress(p, row));
    try {
      const buf = new Uint8Array(await file.arrayBuffer());
      await invoke('sftp_upload_data', {
        id: entry.connId,
        remoteDir: relDir ? joinPath(entry.path, relDir) : entry.path || '.',
        name: file.name,
        dataB64: encodeB64(buf),
        token,
        onProgress: ch,
      });
    } catch (e) {
      // Gate aid: surface invoke rejections (they never reach the status bar).
      _dbg(`sftpus error name=${file.name}: ${e}`);
      this._markError(row, e);
      return e;
    }
    return null;
  }

  // --- T5 (0.6.0): OS→panel drag & drop upload ---------------------------------

  /// The webview only receives HTML5 drag events because tauri.conf.json sets
  /// dragDropEnabled:false (regression-pinned by the Rust config test) — with
  /// Tauri's own drop interception on, it swallows them. The list is the drop
  /// zone: dragenter/dragover mark it, dragleave unmarks on a real exit, drop
  /// walks the entries and uploads.
  _bindDropZone() {
    const list = this.listEl;
    list.addEventListener('dragenter', (ev) => {
      ev.preventDefault();
      if (!list.classList.contains('drop-target')) {
        list.classList.add('drop-target');
        this.setStatus(t('sftp.dropHere'));
        _dbg('sftpdnd over');
      }
    });
    list.addEventListener('dragover', (ev) => {
      ev.preventDefault(); // required for the drop event to fire at all
      if (ev.dataTransfer) ev.dataTransfer.dropEffect = 'copy';
    });
    list.addEventListener('dragleave', (ev) => {
      // Moving between child rows fires dragleave with the child as
      // relatedTarget — only a real exit (or a null target) unmarks.
      if (!ev.relatedTarget || !list.contains(ev.relatedTarget)) {
        list.classList.remove('drop-target');
      }
    });
    list.addEventListener('drop', (ev) => {
      ev.preventDefault();
      list.classList.remove('drop-target');
      this._onDrop(ev).catch((e) => {
        _dbg(`sftpdnd error: ${e}`);
        this.setStatus(t('sftp.error', { error: e }));
      });
    });
  }

  /// Recursive webkitGetAsEntry walk -> flat {relativePath, name, isDir}
  /// descriptors (leaves also carry the File). readEntries returns at most
  /// ~100 entries per call, so batch until empty.
  _walkEntry(e, prefix, out) {
    return new Promise((resolve) => {
      if (e.isFile) {
        e.file(
          (file) => {
            out.push({ relativePath: prefix + e.name, name: e.name, isDir: false, file });
            resolve();
          },
          () => resolve() // read error: skip this entry
        );
      } else if (e.isDirectory) {
        out.push({ relativePath: prefix + e.name, name: e.name, isDir: true });
        const reader = e.createReader();
        const batch = () =>
          reader.readEntries(
            (entries) => {
              if (entries.length === 0) {
                resolve();
                return;
              }
              Promise.all(
                entries.map((ch) => this._walkEntry(ch, `${prefix}${e.name}/`, out))
              ).then(batch);
            },
            () => resolve()
          );
        batch();
      } else {
        resolve();
      }
    });
  }

  /// drop -> walk -> planFolderUpload -> folder confirm -> sequential uploads.
  /// Missing remote dir components are created first (per-component sftp_mkdir,
  /// "already exists" ignored); a real failure surfaces through _uploadOne's
  /// own error path. Files land relative to the CURRENT directory, subfolder
  /// structure preserved.
  async _onDrop(ev) {
    const entry = this.curEntry;
    if (!entry) return;
    const dt = ev.dataTransfer;
    if (!dt || !dt.items || dt.items.length === 0) return;
    const out = [];
    // Collect ALL entries before the first await: the browser empties
    // dt.items once the event handler yields, so only one file would survive.
    const roots = [...dt.items]
      .map((it) => (typeof it.webkitGetAsEntry === 'function' ? it.webkitGetAsEntry() : null))
      .filter(Boolean);
    for (const fe of roots) await this._walkEntry(fe, '', out);
    const plan = planFolderUpload(out);
    _dbg(`sftpdnd drop files=${plan.fileCount} folders=${plan.folderCount}`);
    if (plan.fileCount === 0) return;
    if (plan.folderCount > 0) {
      const ok = await confirmModal({
        title: t('sftp.uploadFolder', {
          files: plan.fileCount,
          folders: plan.folderCount,
        }),
        confirmLabel: t('common.confirm'),
      });
      if (!ok) return;
    }
    const byPath = new Map();
    for (const d of out) if (!d.isDir) byPath.set(d.relativePath, d.file);
    this.setStatus(
      t('sftp.uploading', { name: plan.uploads.map((u) => u.name).join(', ') })
    );
    let failed = null;
    for (const u of plan.uploads) {
      const file = byPath.get(u.relDir ? `${u.relDir}/${u.name}` : u.name);
      if (!file) continue;
      if (u.relDir) await this._ensureRemoteDirs(entry, u.relDir);
      failed = (await this._uploadOne(entry, file, u.relDir)) || failed;
    }
    await this.refresh(entry, ++this.seq);
    this.setStatus(
      failed
        ? t('sftp.error', { error: failed })
        : t('sftp.uploaded', { name: plan.uploads.map((u) => u.name).join(', ') })
    );
  }

  /// Create the missing remote dir components of relDir, one sftp_mkdir per
  /// component; "already exists" is the expected error and is ignored.
  async _ensureRemoteDirs(entry, relDir) {
    let cur = '';
    for (const part of relDir.split('/').filter(Boolean)) {
      cur = cur ? `${cur}/${part}` : part;
      try {
        await invoke('sftp_mkdir', { id: entry.connId, path: joinPath(entry.path, cur) });
      } catch (_) {
        // already exists (the common case), or a real failure the upload
        // surfaces on its own.
      }
    }
  }
}