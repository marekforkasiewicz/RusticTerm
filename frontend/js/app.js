// Bootstrap: wire state, TabManager, sidebar, status bar, shortcuts, persistence.
import { invoke, listenEvent } from './ipc.js';
import { state, emit, on } from './state.js';
import { TabManager } from './tabs.js';
import { askHostKey } from './terminal.js';
import { SessionSidebar, ipcStore } from './sidebar.js';
import { openSettingsModal } from './settings.js';
import { openImportDialog } from './import.js';
import { openExportDialog, initCfgImport } from './configio.js';
import { initQuickConnect } from './quickconnect.js';
import { SftpPanel, makeDebouncer } from './sftp.js';
import { decideCwdFollow } from './cwd-follow.js';
// 0.6.2 (Marek): resizable sidebar + file panel, panel text size — pure
// clamping logic, node-tested in panel-size.test.mjs.
import {
  DEFAULTS as PANEL_DEFAULTS,
  clampSftpWidth,
  clampSidebarWidth,
  clampPanelFontSize,
  stepWidth,
  panelMetaShown,
} from './panel-size.js';
import { RetrySchedule, MAX_ATTEMPTS } from './reconnect.js';
import { t, setLanguage, resolveLanguage, applyI18n } from './i18n.js';

// T1 (0.2.0): resolve the UI language from settings, then translate static
// chrome. Re-run on every settings:changed so switching language re-renders
// immediately (Review Focus #9).
function applyLanguage(settings) {
  setLanguage(resolveLanguage(settings));
  applyI18n();
}

// F8: forward frontend JS errors into rusticterm.log. The webview console is
// invisible to headless UI gates, so every window 'error' and unhandled
// promise rejection is reported here and logged by the backend at warn
// level; the smoke test then asserts a clean log.
function reportJsError(kind, detail) {
  try {
    invoke('report_js_error', { message: `${kind}: ${detail}` }).catch(() => {});
  } catch (_) {
    /* non-Tauri context: keep the hook inert */
  }
}
window.addEventListener('error', (e) => {
  reportJsError('error', `${e.message} @ ${(e.filename || '?')}:${e.lineno}:${e.colno}`);
});
window.addEventListener('unhandledrejection', (e) => {
  const r = e.reason;
  reportJsError('unhandledrejection', r && r.stack ? r.stack : String(r));
});

// Task 1 (0.3.0): webview hardening — the SPA has no external links, so any
// navigation leaving the app origin is blocked and logged instead of
// replacing the webview contents. Same-document anchors (#…) pass through.
window.addEventListener(
  'click',
  (e) => {
    const a = e.target && e.target.closest ? e.target.closest('a') : null;
    if (!a) return;
    const href = a.getAttribute('href');
    if (!href) return;
    let u;
    try {
      u = new URL(href, window.location.href);
    } catch (_) {
      return;
    }
    if (u.origin === window.location.origin) return;
    // Blob/data anchors are same-page artifacts (download links, object
    // URLs) — they never navigate away, so let them through (T3 gate needs
    // the Blob export anchor click to reach the download dir).
    if (u.protocol === 'blob:' || u.protocol === 'data:') return;
    e.preventDefault();
    reportJsError('nav', `blocked anchor: ${href}`);
  },
  true
);
// New-window requests (window.open) have no consumer in this app; block them
// rather than letting the webview spawn one.
window.open = () => {
  reportJsError('nav', 'blocked window.open');
  return null;
};

// T3 (0.3.0) gate aid: log every click that lands on a control inside a modal
// so headless gates can prove a click reached the DOM (and on which element).
// Capture phase + "dbg:" prefix keeps it out of the js-error cleanliness gate.
window.addEventListener(
  'click',
  (e) => {
    const t = e.target;
    if (!t || !t.closest || !t.closest('.modal-overlay')) return;
    const id = t.id || t.tagName.toLowerCase();
    reportJsError('dbg', `clickhit ${id} at ${Math.round(e.clientX)},${Math.round(e.clientY)}`);
  },
  true
);

function applyTheme(settings) {
  const theme = (settings && settings.theme) || 'dark';
  document.documentElement.dataset.theme = theme;
}

function connectionLabel(spec) {
  if (!spec) return '';
  switch (spec.type) {
    case 'ssh':
      return `ssh ${spec.user}@${spec.host}:${spec.port}`;
    case 'local':
      return t('status.localShell');
    case 'telnet':
      return `telnet ${spec.host}:${spec.port}`;
    case 'serial':
      return `serial ${spec.device}@${spec.baud}`;
    case 'rdp':
      return `rdp ${spec.host}:${spec.port}`;
    default:
      return spec.type;
  }
}

// T5 (0.3.0): auto-reconnect with exponential backoff (1s..30s, MAX_ATTEMPTS).
// Replaces the old Task 11 NET_HINTS substring heuristic AND its 3-per-minute
// stamps cap (decision: deleted — simpler gate). The whole gate is now
// pane.autoReconnect + ExitReason kind 'error' + !pane.userClosed; timing and
// exhaustion live in the RetrySchedule scheduler (frontend/js/reconnect.js,
// node-tested). The manual Reconnect button always remains and resets it.

/// Gate aid: rect/state probes into rusticterm.log (filtered by js-error checks).
function _dbg(msg) {
  try {
    invoke('report_js_error', { message: `dbg: ${msg}` }).catch(() => {});
  } catch (_) {}
}

/// Move a pane through 'connected' | 'reconnecting' | 'down'. The state is
/// broadcast as 'conn-state' (the app-level handler logs it and refreshes the
/// statusbar; the sidebar follows with its dot).
function setConnState(pane, st) {
  pane.connState = st;
  const owner = state.tabs.find((t) => t.panes.includes(pane));
  emit('conn-state', {
    paneId: pane.id,
    sessionId: owner ? owner.sessionId : null,
    state: st,
  });
}

/// Start (or restart) the backoff schedule for a dead auto-reconnect pane.
/// Each attempt reopens the terminal via view.reconnect(); success ends the
/// schedule (reconnect() itself reports 'connected'), exhaustion goes 'down'.
function startAutoRetry(pane, view) {
  if (!pane.connSchedule) pane.connSchedule = new RetrySchedule();
  pane.connSchedule.reset();
  pane.connSchedule.start(async (a) => {
    if (pane.userClosed) return true; // closed mid-flight: end quietly
    const ok = !!(view && view.reconnect && (await view.reconnect()));
    // Closed while the reconnect was in flight: same quiet end — no log line
    // and no further scheduling once closeTab has run (storm-check contract).
    if (pane.userClosed) return true;
    _dbg(`retry attempt=${a} ok=${ok}`);
    if (ok) {
      pane.connSchedule.reset();
      return true;
    }
    if (pane.connSchedule.attempt >= MAX_ATTEMPTS) setConnState(pane, 'down');
    return false;
  });
}

/// Adjust the global font size and persist it (Ctrl+= / Ctrl+- / Ctrl+scroll).
/// The settings:changed broadcast applies it to every live terminal.
async function bumpFontSize(delta) {
  if (!state.settings) return;
  const next = Math.min(32, Math.max(8, (state.settings.font_size || 13) + delta));
  if (next === state.settings.font_size) return;
  state.settings.font_size = next;
  try {
    const saved = await invoke('set_settings', { settings: state.settings });
    state.settings = saved;
    emit('settings:changed', saved);
  } catch {
    emit('settings:changed', state.settings); // best effort: apply locally
  }
}

async function boot() {
  const settings = await invoke('get_settings');
  state.settings = settings;
  applyTheme(settings);
  applyLanguage(settings);

  const mainEl = document.getElementById('main');
  const tm = new TabManager(mainEl);
  window.rusticterm = { tm };

  // ---- status bar -------------------------------------------------------
  const statusEl = document.getElementById('statusbar');
  let focused = null; // { tabId, paneId }
  function updateStatus() {
    if (!statusEl) return;
    const tab = state.tabs.find((t) => t.id === (focused && focused.tabId));
    const pane = tab && tab.panes.find((p) => p.id === (focused && focused.paneId));
    const parts = [];
    // T5 (0.3.0): auto-reconnect panes lead with their connection state.
    if (pane && pane.autoReconnect) {
      parts.push(t(`status.${pane.connState || 'connected'}`));
    }
    parts.push(pane ? connectionLabel(pane.spec) : t('status.noPane'));
    const view = pane && (pane.rdp || pane.xterm);
    if (view && view.term) {
      parts.push(`${view.term.cols}x${view.term.rows}`);
    }
    const themeName = (state.settings && state.settings.color_scheme) || 'dark';
    parts.push(t('status.theme', { name: themeName }));
    // 2026-12-30 (visual system T7): the first segment (connection state /
    // pane label) is the primary read-out in --fg; separators and the rest
    // stay --fg-dim (inherited from #statusbar). Spans, not one text node.
    statusEl.textContent = '';
    parts.forEach((p, i) => {
      if (i > 0) {
        const sep = document.createElement('span');
        sep.textContent = '  |  ';
        statusEl.appendChild(sep);
      }
      const seg = document.createElement('span');
      seg.textContent = p;
      if (i === 0) seg.className = 'status-primary';
      statusEl.appendChild(seg);
    });
  }
  // ---- SFTP file panel (ssh panes only) ------------------------------------
  const sftp = new SftpPanel(document.getElementById('sftp-panel'));

  // 2026-12-30 (visual system T7): the empty-state CTA reuses the toolbar
  // new-session handler — one wiring, no duplicated session-form logic.
  // (The gate-visible rect probe lives in tabs.js render(), where the
  // element actually becomes visible.)
  const emptyCta = document.getElementById('empty-new-session');
  if (emptyCta) {
    emptyCta.addEventListener('click', () => {
      document.getElementById('btn-new-session')?.click();
    });
  }

  on('pane:selected', (payload) => {
    focused = payload;
    updateStatus();
    const tab = state.tabs.find((t) => t.id === payload.tabId);
    const pane = tab ? tab.panes.find((p) => p.id === payload.paneId) : null;
    const live = [];
    for (const t of state.tabs) {
      for (const p of t.panes) live.push(p.id);
    }
    sftp.sync(pane || null, live);
  });
  // 0.4.3: #btn-files (tabbar, emitted by tabs.js) toggles the hidden-by-
  // default file panel. SSH panes only — other types silently no-op.
  on('files:toggle', () => {
    const tab = state.tabs.find((t) => t.id === (focused && focused.tabId));
    const pane = tab ? tab.panes.find((p) => p.id === (focused && focused.paneId)) : null;
    if (!pane || !pane.spec || pane.spec.type !== 'ssh') return;
    sftp.toggle();
    // 0.6.2: the files handle shows/hides with the panel — log its fresh rect
    // so the panel-size gate can drag it (rect-probe rule: no hardcoded coords).
    probeHandles();
    const live = [];
    for (const t of state.tabs) {
      for (const p of t.panes) live.push(p.id);
    }
    sftp.sync(pane, live);
  });
  // T5 (0.3.0): any connection-state change refreshes the statusbar label
  // and is logged (synchronous probe for gates).
  on('conn-state', (p) => {
    _dbg(`connstate pane=${p.paneId} state=${p.state}`);
    updateStatus();
  });
  // T11 (0.6.0) / 0.6.2 fix (Marek bug 2027-01-01): the shell reported its
  // cwd (OSC 7 via a Cwd chunk). The OLD handler dragged the panel back on
  // EVERY report (ls/Enter prompts included) and cleared the selection. The
  // decision now lives in the pure cwd-follow.js (node-tested): identical
  // reports and already-shown dirs never move the panel; the first report
  // after connect/reconnect is a reference point; a REAL cd still wins.
  // State: refs keyed by PANE id. terminalId is only assigned once the SSH
  // connect COMPLETES (terminal.js), but the user can navigate the panel
  // before then (or the first report can race the navigation) — so the
  // userNav flag must not depend on terminalId existing. Reconnect reset:
  // terminal.js mints a NEW terminalId per connect, so a terminalId change
  // on an incoming report means "fresh reference" (lastCwd null again).
  // userNav deliberately SURVIVES a reconnect: once the user has taken
  // control of the panel, no first report may yank them back.
  const cwdRefs = new Map(); // paneId -> { terminalId, lastCwd, userNav }
  function cwdRefFor(paneId) {
    let r = cwdRefs.get(paneId);
    if (!r) {
      r = { terminalId: null, lastCwd: null, userNav: false };
      cwdRefs.set(paneId, r);
    }
    return r;
  }
  const cwdDebouncers = new Map(); // paneId -> debouncer
  // 0.6.2: the user navigated the panel (folder dblclick / breadcrumb) —
  // remember it per pane so the FIRST report stops short of yanking them
  // back (point 2); a real cd still moves them (point 5).
  sftp.onUserNav = () => {
    if (!focused) return;
    const tab = state.tabs.find((t) => t.id === focused.tabId);
    const pane = tab ? tab.panes.find((p) => p.id === focused.paneId) : null;
    if (pane) cwdRefFor(pane.id).userNav = true;
  };
  on('term:cwd', (payload) => {
    if (!payload || !payload.terminalId) return;
    let pane = null;
    for (const t of state.tabs) {
      for (const p of t.panes) {
        if (p.xterm && p.xterm.terminalId === payload.terminalId) {
          pane = p;
          break;
        }
      }
      if (pane) break;
    }
    if (!pane || !pane.spec || pane.spec.type !== 'ssh') return;
    const ref = cwdRefFor(pane.id);
    if (ref.terminalId !== payload.terminalId) {
      // Fresh connect or reconnect: new reference point (point 2).
      ref.terminalId = payload.terminalId;
      ref.lastCwd = null;
    }
    let d = cwdDebouncers.get(pane.id);
    if (!d) {
      d = makeDebouncer(250);
      cwdDebouncers.set(pane.id, d);
    }
    d(() => {
      const dec = decideCwdFollow({
        reportedPath: payload.path,
        lastCwd: ref.lastCwd,
        userNav: ref.userNav,
        displayedPath: sftp.displayedPath(pane.id),
        hasSelection: sftp.hasSelection(), // login-dir guard (point 2b)
        followEnabled: !(state.settings && state.settings.follow_cwd === false),
        focused: !!focused && focused.paneId === pane.id, // background: no drag
      });
      ref.lastCwd = dec.lastCwd; // unchanged when follow OFF / background (pt 4)
      if (dec.navigate) sftp.cd(payload.path);
    });
  });
  // 0.6.2 (review): drop the cwd-follow state of a closed pane — the maps are
  // keyed by pane id and nothing else prunes them (pane ids are never reused,
  // but entries would otherwise pile up over a long session).
  on('pane:closed', (p) => {
    cwdRefs.delete(p.paneId);
    cwdDebouncers.delete(p.paneId);
  });

  // ---- 0.6.2 (Marek): resizable sidebar + file panel, panel text size -----
  // Two role=separator handles drive settings.panel_width / sidebar_width;
  // the STORED values survive window shrinks (the applied width is clamped
  // to the live window on every apply). Drag persists ONCE on pointerup —
  // never per move. Ctrl+scroll over the file panel edits panel_font_size
  // (11..24) and leaves the terminal's font_size alone.
  const sidebarEl = document.getElementById('sidebar');
  const sftpPanelEl = document.getElementById('sftp-panel');
  const handleSidebar = document.getElementById('handle-sidebar');
  const handleSftp = document.getElementById('handle-sftp');

  /// The clamped width a pane-column currently has (stored value vs window).
  function currentWidth(kind) {
    const winW = window.innerWidth || 1280;
    if (kind === 'sidebar') {
      return clampSidebarWidth(state.settings.sidebar_width || PANEL_DEFAULTS.sidebarWidth, { winW });
    }
    return clampSftpWidth(state.settings.panel_width || PANEL_DEFAULTS.sftpWidth, {
      winW,
      sidebarW: currentWidth('sidebar'),
    });
  }

  /// Push the stored geometry into the DOM (clamped to the live window).
  /// Idempotent — safe on boot, settings:changed and window resize.
  /// 0.6.2 (Claude review): the row meta (folder date / file size) yields to
  /// the NAME — classes driven by panelMetaShown(). The dbg probe fires only
  /// when the mode changes: the gate asserts date=0 at the 300 px default and
  /// date=1 once the panel is widened past 340 px.
  let metaMode = '';
  function syncPanelMeta(w) {
    const shown = panelMetaShown(w);
    sftpPanelEl.classList.toggle('meta-narrow', !shown.date);
    sftpPanelEl.classList.toggle('meta-tiny', !shown.size);
    const mode = `${shown.date ? 1 : 0}${shown.size ? 1 : 0}`;
    if (mode !== metaMode) {
      metaMode = mode;
      _dbg(`sftpmeta date=${shown.date ? 1 : 0} size=${shown.size ? 1 : 0}`);
    }
  }

  function applyPanelGeometry() {
    if (!state.settings) return;
    const winW = window.innerWidth || 1280;
    const sidebarW = clampSidebarWidth(state.settings.sidebar_width || PANEL_DEFAULTS.sidebarWidth, { winW });
    const sftpW = clampSftpWidth(state.settings.panel_width || PANEL_DEFAULTS.sftpWidth, { winW, sidebarW });
    sidebarEl.style.width = `${sidebarW}px`;
    sftpPanelEl.style.width = `${sftpW}px`;
    syncPanelMeta(sftpW);
    document.documentElement.style.setProperty(
      '--panel-fs',
      `${clampPanelFontSize(state.settings.panel_font_size)}px`
    );
    // aria-valuenow/min/max track the LIVE clamped range (the max shrinks
    // with the window; the stored value is untouched).
    const sftpMax = clampSftpWidth(1e9, { winW, sidebarW });
    const sideMax = clampSidebarWidth(1e9, { winW });
    handleSidebar.setAttribute('aria-valuemin', String(PANEL_DEFAULTS.sidebarMin));
    handleSidebar.setAttribute('aria-valuemax', String(sideMax));
    handleSidebar.setAttribute('aria-valuenow', String(sidebarW));
    handleSftp.setAttribute('aria-valuemin', String(PANEL_DEFAULTS.sftpMin));
    handleSftp.setAttribute('aria-valuemax', String(sftpMax));
    handleSftp.setAttribute('aria-valuenow', String(sftpW));
    probeHandles();
  }

  /// Gate aid: the applied widths (boot, drag end, keyboard, double-click).
  function probeWidths() {
    if (!state.settings) return;
    _dbg(`panelw kind=sidebar w=${currentWidth('sidebar')}`);
    _dbg(`panelw kind=sftp w=${currentWidth('sftp')}`);
    // 0.6.2: the applied panel text size — the restart-persistence phase of
    // the gate asserts it survives an app restart (same probe name the wheel
    // bump logs).
    _dbg(`panelfs px=${clampPanelFontSize(state.settings.panel_font_size)}`);
  }

  /// Gate aid: handle rects (the gate drags them at THESE coordinates, never
  /// hardcoded — Marek's rect-probe rule). Called from applyPanelGeometry and
  /// after the panel toggle, so a fresh rect lands once the handle is visible.
  function probeHandles() {
    for (const h of [handleSidebar, handleSftp]) {
      if (!h) continue;
      const r = h.getBoundingClientRect();
      _dbg(
        `rect kind=separator id=${h.id} x=${Math.round(r.x)} y=${Math.round(r.y)} w=${Math.round(r.width)} h=${Math.round(r.height)}`
      );
    }
  }

  /// One persistence write for the panel sizes (drag end / keyboard / reset).
  async function persistPanelSizes() {
    if (!state.settings) return;
    try {
      const saved = await invoke('set_settings', { settings: state.settings });
      state.settings = saved;
      emit('settings:changed', saved);
    } catch {
      /* best effort: the layout stays applied locally */
    }
  }

  /// During a drag the terminal ResizeObserver fires every frame; throttle
  /// the resize_terminal sends (Marek) — the final fit lands on drag end.
  function setTermDragResize(active) {
    for (const tab of state.tabs) {
      for (const p of tab.panes) {
        if (p.xterm && p.xterm.setDragResize) p.xterm.setDragResize(active);
      }
    }
  }

  /// Live (non-persisting) width apply during a drag or key step.
  function applyWidth(kind, w) {
    const winW = window.innerWidth || 1280;
    if (kind === 'sidebar') {
      const v = clampSidebarWidth(w, { winW });
      sidebarEl.style.width = `${v}px`;
      handleSidebar.setAttribute('aria-valuenow', String(v));
    } else {
      const v = clampSftpWidth(w, { winW, sidebarW: currentWidth('sidebar') });
      sftpPanelEl.style.width = `${v}px`;
      handleSftp.setAttribute('aria-valuenow', String(v));
      syncPanelMeta(v);
    }
  }

  function bindHandle(handle, kind) {
    let drag = null;
    handle.addEventListener('pointerdown', (e) => {
      if (e.button !== 0) return;
      e.preventDefault();
      handle.setPointerCapture(e.pointerId);
      drag = { x0: e.clientX, w0: currentWidth(kind) };
      handle.classList.add('active');
      setTermDragResize(true);
    });
    handle.addEventListener('pointermove', (e) => {
      if (!drag) return;
      // The files handle sits LEFT of the panel: dragging left widens it.
      const delta = kind === 'sidebar' ? e.clientX - drag.x0 : drag.x0 - e.clientX;
      applyWidth(kind, drag.w0 + delta);
    });
    const endDrag = () => {
      if (!drag) return;
      drag = null;
      handle.classList.remove('active');
      setTermDragResize(false); // final exact fit + immediate resize
      // Persist the STORED width (clamped) — one write after the drag.
      const winW = window.innerWidth || 1280;
      if (kind === 'sidebar') {
        state.settings.sidebar_width = clampSidebarWidth(
          sidebarEl.getBoundingClientRect().width,
          { winW }
        );
      } else {
        state.settings.panel_width = clampSftpWidth(sftpPanelEl.getBoundingClientRect().width, {
          winW,
          sidebarW: currentWidth('sidebar'),
        });
      }
      persistPanelSizes();
      probeWidths();
    };
    handle.addEventListener('pointerup', endDrag);
    handle.addEventListener('pointercancel', endDrag);
    handle.addEventListener('dblclick', () => {
      // Double-click: back to the default width.
      if (kind === 'sidebar') state.settings.sidebar_width = PANEL_DEFAULTS.sidebarWidth;
      else state.settings.panel_width = PANEL_DEFAULTS.sftpWidth;
      applyPanelGeometry();
      persistPanelSizes();
      probeWidths();
    });
    handle.addEventListener('keydown', (e) => {
      // Arrows move the SEPARATOR by 16 px: sidebar handle Right widens it,
      // files handle Left widens the panel (its separator is the panel's
      // left edge).
      let dir;
      if (e.key === 'ArrowRight') dir = kind === 'sidebar' ? +1 : -1;
      else if (e.key === 'ArrowLeft') dir = kind === 'sidebar' ? -1 : +1;
      else return;
      e.preventDefault();
      const clamp = kind === 'sidebar' ? clampSidebarWidth : clampSftpWidth;
      const bounds =
        kind === 'sidebar'
          ? { winW: window.innerWidth || 1280 }
          : { winW: window.innerWidth || 1280, sidebarW: currentWidth('sidebar') };
      const cur =
        kind === 'sidebar'
          ? state.settings.sidebar_width || PANEL_DEFAULTS.sidebarWidth
          : state.settings.panel_width || PANEL_DEFAULTS.sftpWidth;
      const next = stepWidth(cur, dir, clamp, bounds);
      if (kind === 'sidebar') state.settings.sidebar_width = next;
      else state.settings.panel_width = next;
      applyPanelGeometry();
      persistPanelSizes();
      probeWidths();
    });
  }
  bindHandle(handleSidebar, 'sidebar');
  bindHandle(handleSftp, 'sftp');
  // 0.6.2: stored panel geometry + text size onto the DOM before the first
  // paint of the columns (the handles' aria values land in the same apply).
  // NOTE: must stay AFTER the const declarations above — boot() would die on
  // the temporal dead zone otherwise (gate 2027-01-01: empty log, blank UI).
  applyPanelGeometry();
  probeWidths();

  /// Ctrl+scroll over the file panel: panel text size only (11..24 px).
  /// Debounced persistence — wheel events arrive in bursts. NOTE:
  /// makeDebouncer RETURNS the schedule function itself (sftp.js T11 API),
  /// so it is called directly — there is no `.schedule` property.
  const persistPanelFont = makeDebouncer(300);
  async function bumpPanelFontSize(delta) {
    if (!state.settings) return;
    const next = clampPanelFontSize(
      (state.settings.panel_font_size || PANEL_DEFAULTS.panelFontSize) + delta
    );
    if (next === (state.settings.panel_font_size || PANEL_DEFAULTS.panelFontSize)) return;
    state.settings.panel_font_size = next;
    document.documentElement.style.setProperty('--panel-fs', `${next}px`);
    _dbg(`panelfs px=${next}`);
    persistPanelFont(async () => {
      try {
        const saved = await invoke('set_settings', { settings: state.settings });
        state.settings = saved;
        emit('settings:changed', saved);
        _dbg('panelfs-save ok');
      } catch (e) {
        _dbg(`panelfs-save fail: ${e && e.message ? e.message : String(e)}`);
      }
    });
  }

  // Window shrink/grow: re-clamp the APPLIED widths; the stored values stay.
  window.addEventListener('resize', applyPanelGeometry);

  on('settings:changed', (s) => {
    state.settings = s;
    applyTheme(s);
    applyLanguage(s);
    // 0.6.2: widths + panel text follow the settings (modal save/apply,
    // wheel bump, drag persist — all funnel through here).
    applyPanelGeometry();
    for (const t of state.tabs) {
      for (const p of t.panes) {
        const v = p.rdp || p.xterm;
        if (v) v.applySettings(s);
      }
    }
    updateStatus();
    // T1: language may have changed — re-render every label-bearing surface.
    sidebar.refresh();
    tm.render();
  });

  // ---- session sidebar ---------------------------------------------------
  const sidebar = new SessionSidebar(document.getElementById('sidebar'), ipcStore());
  sidebar.onOpen = (spec, name, sessionId, autoReconnect) => {
    // 0.4.2: one tab per connection — every session type (ssh, rdp, telnet,
    // serial, local/CLI/PowerShell/WSL) opens its OWN tab, never a split of
    // the active one. Splits remain only for restoring saved workspaces.
    tm.addTab({ name, spec, autoReconnect: !!autoReconnect, sessionId });
  };

  // ---- settings ------------------------------------------------------------
  document.getElementById('btn-settings').addEventListener('click', async () => {
    // 2026-12-30 (user request): the modal's Zastosuj button applies live via
    // this callback (settings:changed re-emitted, modal stays open); Zapisz
    // persists through set_settings and closes as before.
    const saved = await openSettingsModal(state.settings, {
      onApply: (s) => emit('settings:changed', s),
    });
    if (saved) emit('settings:changed', saved);
  });

  // ---- import preview (T5, 0.2.0) -------------------------------------------
  document.getElementById('btn-import').addEventListener('click', () => {
    openImportDialog(() => sidebar.refresh());
  });

  // ---- config export/import (T3, 0.3.0) ------------------------------------
  document.getElementById('btn-cfgexport').addEventListener('click', () => {
    openExportDialog();
  });
  const cfgFileInput = document.getElementById('cfg-import-file');
  initCfgImport(cfgFileInput, () => sidebar.refresh());
  document.getElementById('btn-cfgimport').addEventListener('click', () => {
    cfgFileInput.click();
  });

  // ---- quick connect -------------------------------------------------------
  const qc = initQuickConnect((spec, label) => {
    // 0.4.2: quick connect opens a new tab too (same rule as the sidebar).
    tm.addTab({ name: label, spec });
  });
  document.getElementById('btn-quickconnect').addEventListener('click', () => qc.open());

  // ---- terminal exit ----------------------------------------------------
  listenEvent('term-exit', (ev) => {
    const payload = ev.payload || {};
    // The pane's terminalId is assigned right after open_terminal resolves,
    // while this event can race it (a backend that fails fast exits before
    // the invoke result lands); retry briefly before giving up — mirrors the
    // host-key-request handler below.
    const tryMark = (attemptsLeft) => {
      const pane = tm.findPaneByTerminalId(payload.id);
      if (!pane) {
        if (attemptsLeft > 0) setTimeout(() => tryMark(attemptsLeft - 1), 100);
        else updateStatus();
        return;
      }
      pane.terminalId = null;
      const canReconnect = pane.autoReconnect || (pane.spec && pane.spec.type === 'ssh');
      const view = pane.rdp || pane.xterm;
      // T6 (0.3.0): persist the scrollback BEFORE the view dies — keyed by the
      // owner tab's session id; quick-connect panes (no session) skip it.
      // Fire-and-forget; the periodic timer already stopped at markDead.
      if (view && view.snapshotScrollback) {
        const owner = state.tabs.find((tb) => tb.panes.includes(pane));
        const sid = owner ? owner.sessionId : null;
        if (sid) {
          const lines = view.snapshotScrollback();
          _dbg(`sb-exit-save n=${lines.length}`);
          invoke('save_scrollback', { sessionId: sid, lines }).catch(() => {});
        }
      }
      if (view) view.markDead(canReconnect);
      // T5 (0.3.0): auto-reconnect schedule — session flag + Error exit +
      // the user did not close the pane. (The old NET_HINTS gate is gone.)
      // An Error exit while a retry attempt is in flight is the attempt's
      // verdict (delivered through the establishment gate in terminal.js),
      // NOT a new death — the scheduler owns the backoff and keeps its
      // accumulated attempt count instead of restarting from zero.
      const reason = payload.reason || {};
      const scheduleLive = !!(pane.connSchedule && pane.connSchedule.running);
      if (pane.autoReconnect && reason.kind === 'error' && !pane.userClosed && !scheduleLive) {
        setConnState(pane, 'reconnecting');
        startAutoRetry(pane, view);
        if (view && view.markRetrying) view.markRetrying();
      }
      updateStatus();
    };
    tryMark(20);
  });

  // ---- host key verification --------------------------------------------
  listenEvent('host-key-request', (ev) => {
    const payload = ev.payload || {};
    // The pane's terminalId is assigned right after open_terminal resolves,
    // while this event can race it; retry briefly before giving up.
    const tryShow = (attemptsLeft) => {
      const pane = tm.findPaneByTerminalId(payload.id);
      if (pane && pane.xterm) {
        // F5: old_fingerprint is set when the stored key changed; the modal
        // then warns with both fingerprints and defaults to Reject.
        pane.xterm.promptHostKey(
          payload.host || '',
          payload.fingerprint || '',
          payload.old_fingerprint || null,
        );
        return;
      }
      if (attemptsLeft > 0) setTimeout(() => tryShow(attemptsLeft - 1), 100);
      else {
        // F7: no pane matched — an out-of-band SSH connection (e.g. the SFTP
        // panel, whose id is not a terminal). Show the same prompt generically;
        // verify_host resolves by fingerprint regardless of the issuer, so the
        // blocked connection unblocks instead of hanging until timeout.
        askHostKey(
          payload.host || '',
          payload.fingerprint || '',
          payload.old_fingerprint || null,
        );
      }
    };
    tryShow(20);
  });

  // ---- keyboard-interactive auth prompts ----------------------------------
  listenEvent('auth-prompt-request', (ev) => {
    const payload = ev.payload || {};
    // Same race as term-exit/host-key: the pane id lands right after
    // open_terminal resolves; retry briefly before giving up. Cancelling the
    // modal submits empty answers so the backend fails instead of hanging.
    const tryShow = (attemptsLeft) => {
      const pane = tm.findPaneByTerminalId(payload.id);
      if (pane && pane.xterm) {
        pane.xterm.promptAuthPrompts(payload.id, payload.prompts || []);
        return;
      }
      if (attemptsLeft > 0) setTimeout(() => tryShow(attemptsLeft - 1), 100);
      else console.warn('auth-prompt-request for unknown terminal', payload.id);
    };
    tryShow(20);
  });

  // ---- shortcuts ---------------------------------------------------------
  // T8 (0.2.0): resolve the focused pane's TerminalPane (RDP panes have no
  // terminal surface and simply skip copy/paste/search).
  function focusedTermView() {
    const tab = state.tabs.find((t) => t.id === (focused && focused.tabId));
    const pane = tab && tab.panes.find((p) => p.id === (focused && focused.paneId));
    return pane && pane.xterm ? pane.xterm : null;
  }

  // Platform-adapted clipboard shortcuts (2026-12-30, user rule: every
  // feature on every OS, adjusted to its conventions). Windows Terminal:
  // Ctrl+C copies while a selection exists (otherwise ^C goes through);
  // macOS: Cmd+C copies; classic Ctrl+Insert / Shift+Insert everywhere.
  // Ctrl+V needs no branch: the native paste-event path covers all OSes.
  const PLAT =
    (navigator.userAgentData && navigator.userAgentData.platform) ||
    navigator.platform ||
    '';
  const IS_WIN = /Win/i.test(PLAT);
  const IS_MAC = /Mac/i.test(PLAT);

  // Capture phase so this runs before xterm's textarea handler: on Windows,
  // Ctrl+C with a selection copies (Windows Terminal convention); without a
  // selection the event falls through and xterm sends ^C as usual. macOS:
  // Cmd+C copies. Ctrl+Shift+C below keeps working everywhere.
  window.addEventListener(
    'keydown',
    (e) => {
      const view = focusedTermView();
      if (!view || !view.term) return;
      const key = e.key === 'c' || e.key === 'C' ? 'c' : null;
      if (!key) return;
      const copyKey =
        (IS_WIN && e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey) ||
        (IS_MAC && e.metaKey && !e.ctrlKey && !e.altKey);
      if (!copyKey) return;
      if (!view.term.getSelection()) return; // no selection: fall through
      e.preventDefault();
      e.stopPropagation();
      view.copySelection();
    },
    true
  );

  window.addEventListener('keydown', (e) => {
    const mod = e.ctrlKey || e.metaKey;
    if (e.key === 'Insert') {
      const view = focusedTermView();
      if (!view) return;
      if (e.ctrlKey && !e.shiftKey) {
        e.preventDefault();
        view.copySelection();
        return;
      }
      if (e.shiftKey && !e.ctrlKey) {
        e.preventDefault();
        view.pasteClipboard();
        return;
      }
    }
    if (!mod) return;
    if (e.key === 't' || e.key === 'T') {
      e.preventDefault();
      tm.addTab({});
    } else if (e.key === 'w' || e.key === 'W') {
      e.preventDefault();
      if (state.activeTabId) {
        _dbg(`ctrlw closing tab=${state.activeTabId}`);
        // 0.4.1: closing the LAST tab leaves the app tab-less on purpose —
        // the old code re-opened a local shell here, which read as "the tab
        // cannot be closed". Users open what they need (sidebar, +, Ctrl+T).
        tm.closeTab(state.activeTabId);
      }
    } else if (e.key === '=' || e.key === '+') {
      e.preventDefault();
      bumpFontSize(+1);
    } else if (e.key === '-') {
      e.preventDefault();
      bumpFontSize(-1);
    } else if (e.shiftKey && (e.key === 'C' || e.key === 'c')) {
      // T8 (0.2.0): copy the selection of the focused terminal pane.
      e.preventDefault();
      const view = focusedTermView();
      if (view) view.copySelection();
    } else if (e.shiftKey && (e.key === 'V' || e.key === 'v')) {
      // T8: paste through the confirmation path; without async clipboard
      // support the native Ctrl+V paste-event path still applies.
      e.preventDefault();
      const view = focusedTermView();
      if (view) view.pasteClipboard();
    } else if (e.key === 'f' || e.key === 'F') {
      // T8: buffer search overlay on the focused terminal pane.
      e.preventDefault();
      const view = focusedTermView();
      if (view) view.openSearch();
    }
  });

  // Ctrl+scroll over a pane adjusts the global font size. Terminal panes
  // apply it immediately; RDP panes have no text surface, so the setting
  // persists but has no visible effect there.
  // 0.6.2 (Marek): over the FILE PANEL the wheel edits the panel text size
  // only (11..24 px) — the terminal's font_size stays untouched.
  window.addEventListener(
    'wheel',
    (e) => {
      if (!(e.ctrlKey || e.metaKey)) return;
      if (e.target instanceof Element && e.target.closest('#sftp-panel')) {
        e.preventDefault();
        bumpPanelFontSize(e.deltaY < 0 ? +1 : -1).catch((err) =>
          _dbg(`panelfs-bump fail: ${err && err.message ? err.message : String(err)}`)
        );
        return;
      }
      const cell = e.target instanceof Element ? e.target.closest('.pane-cell') : null;
      if (!cell) return;
      e.preventDefault();
      bumpFontSize(e.deltaY < 0 ? +1 : -1);
    },
    { passive: false }
  );

  // ---- workspace persistence --------------------------------------------
  window.addEventListener('beforeunload', () => {
    try {
      const ws = tm.getWorkspace();
      invoke('save_workspace', { json: JSON.stringify(ws) });
    } catch {
      // best effort
    }
  });

  // ---- initial tab + restore --------------------------------------------
  const wsRaw = await invoke('load_workspace');
  if (wsRaw) {
    try {
      const ws = JSON.parse(wsRaw);
      if (state.settings.restore_tabs && Array.isArray(ws.tabs) && ws.tabs.length > 0) {
        await tm.restore(ws);
      }
    } catch (e) {
      console.warn('workspace restore failed', e);
    }
  }
  // 0.4.1: no default local shell on boot. The app is a tool for
  // developers/DevOps/admins working across several servers at once; a
  // forced "Lokalna" tab was noise (and on Windows read as unclosable).
  // With nothing to restore the main area simply starts empty; sessions
  // come from the sidebar, + or Ctrl+T.
  // 2026-12-30 (visual system T7): sync the empty state once at the end of
  // boot — after restore (awaited above), so a restored workspace never
  // flashes the empty state.
  tm._syncEmptyState();
  updateStatus();
}

boot().catch((e) => {
  console.error('boot failed', e);
  const root = document.getElementById('root') || document.body;
  root.textContent = t('boot.failed', { error: e });
});
