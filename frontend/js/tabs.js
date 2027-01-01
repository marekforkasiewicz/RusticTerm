// TabManager: tab bar + recursive split-pane grid. Owns TerminalPane lifetimes.
import { state, emit } from './state.js';
import { invoke } from './ipc.js';
import { TerminalPane } from './terminal.js';
import { RdpPane } from './rdp.js';
import { t } from './i18n.js';

/// Gate aid: probes into rusticterm.log (filtered by js-error checks).
function _dbg(msg) {
  try {
    invoke('report_js_error', { message: `dbg: ${msg}` }).catch(() => {});
  } catch (_) {}
}

let seq = 0;
function uid(prefix) {
  seq += 1;
  return `${prefix}_${Date.now().toString(36)}_${seq}`;
}

/// Unified pane-implementation accessor: RDP panes keep their canvas view in
/// `pane.rdp`, every other spec keeps a TerminalPane in `pane.xterm`. Both
/// expose connect/dispose/markDead/fitAndResize/applySettings.
function paneView(pane) {
  return pane.rdp || pane.xterm;
}

function leafNode(pane) {
  return { kind: 'leaf', pane };
}

export class TabManager {
  /// rootEl: the #main element; must contain #tabbar and #panes (created if missing).
  constructor(rootEl) {
    this.rootEl = rootEl;
    this.tabbarEl = rootEl.querySelector('#tabbar');
    this.panesEl = rootEl.querySelector('#panes');
    if (!this.tabbarEl) {
      this.tabbarEl = document.createElement('div');
      this.tabbarEl.id = 'tabbar';
      rootEl.appendChild(this.tabbarEl);
    }
    if (!this.panesEl) {
      this.panesEl = document.createElement('div');
      this.panesEl.id = 'panes';
      rootEl.appendChild(this.panesEl);
    }
  }

  _activeTab() {
    return state.tabs.find((t) => t.id === state.activeTabId) || null;
  }

  _newPane(spec, tab) {
    const pane = {
      id: uid('pane'),
      terminalId: null,
      spec,
      xterm: null,
      rdp: null,
      size: null,
      autoReconnect: !!(tab && tab.autoReconnect),
      hostEl: document.createElement('div'),
      cellEl: null,
    };
    pane.hostEl.className = 'pane-host';
    const cell = document.createElement('div');
    cell.className = 'pane-cell';
    cell.dataset.paneId = pane.id;
    cell.appendChild(pane.hostEl);
    pane.cellEl = cell;
    cell.addEventListener('mousedown', () => {
      const owner = state.tabs.find((t) => t.panes.includes(pane));
      if (!owner) return;
      if (owner.activePaneId !== pane.id) {
        owner.activePaneId = pane.id;
        emit('pane:selected', { tabId: owner.id, paneId: pane.id });
        this._updateFocusClasses();
      }
    });
    if (spec && spec.type === 'rdp') {
      const rp = new RdpPane();
      rp.attach(pane.hostEl, state.settings);
      rp.ownerPane = pane; // terminalId stays synced to the owning pane (I2)
      pane.rdp = rp;
    } else {
      const tp = new TerminalPane();
      tp.attach(pane.hostEl, state.settings);
      tp.ownerPane = pane; // terminalId stays synced to the owning pane (I2)
      pane.xterm = tp;
    }
    // Broadcast fan-out (Task 11): sibling panes of this tab while the
    // broadcast toggle is on. Hub-and-spoke — the source enumerates every
    // peer, so mirrored input carries a suppress flag to prevent echo.
    pane.fanoutPeers = () => {
      const owner = state.tabs.find((t) => t.id === tab.id);
      if (!owner || !state.broadcast) return [];
      return owner.panes.filter((p) => p !== pane && (p.rdp || p.xterm));
    };
    return pane;
  }

  async _connectPane(pane) {
    const view = paneView(pane);
    const owner = state.tabs.find((t) => t.panes.includes(pane));
    try {
      await view.connect(pane.spec, state.settings, owner ? owner.sessionId : null);
      pane.terminalId = view.terminalId;
      if (view.term) {
        pane.size = { cols: view.term.cols, rows: view.term.rows };
      }
      // T5 (0.3.0): auto-reconnect panes announce their initial connected
      // state so the statusbar label and the sidebar dot have a baseline.
      if (pane.autoReconnect) {
        pane.connState = 'connected';
        emit('conn-state', {
          paneId: pane.id,
          sessionId: owner ? owner.sessionId : null,
          state: 'connected',
        });
      }
    } catch (e) {
      console.error('connect failed', e);
      view.markDead(true);
    }
  }

  /// tabDef: { name?, kind?, spec?, sessionId?, autoReconnect? }
  addTab(tabDef = {}) {
    const spec = tabDef.spec || { type: 'local' };
    const tab = {
      id: uid('tab'),
      name: tabDef.name || this._labelFor(spec),
      kind: tabDef.kind || 'terminal',
      sessionId: tabDef.sessionId || null,
      autoReconnect: !!tabDef.autoReconnect,
      layout: 'single',
      panes: [],
      root: null,
      activePaneId: null,
    };
    const pane = this._newPane(spec, tab);
    tab.root = leafNode(pane);
    tab.panes.push(pane);
    tab.activePaneId = pane.id;
    state.tabs.push(tab);
    state.activeTabId = tab.id;
    // 0.4.2 gate aid: every connection must land in its OWN tab. The old
    // sidebar path split the active tab instead (openSessionInActive), so
    // gates assert: N clicks -> N addTab probes, each with panes=1.
    _dbg(`addTab id=${tab.id} tabs=${state.tabs.length} panes=${tab.panes.length}`);
    this.render();
    this._connectPane(pane);
    emit('tab:activated', { tabId: tab.id });
    emit('pane:selected', { tabId: tab.id, paneId: pane.id });
    return tab;
  }

  activate(id) {
    const tab = state.tabs.find((t) => t.id === id);
    if (!tab) return;
    state.activeTabId = id;
    this.render();
    emit('tab:activated', { tabId: id });
    emit('pane:selected', { tabId: id, paneId: tab.activePaneId || (tab.panes[0] && tab.panes[0].id) });
  }

  closeTab(id) {
    const idx = state.tabs.findIndex((t) => t.id === id);
    if (idx < 0) return;
    _dbg(`closeTab id=${id}`);
    const tab = state.tabs[idx];
    for (const pane of tab.panes) {
      // T5 (0.3.0): user closure stops any auto-reconnect schedule and marks
      // the pane closed so a racing term-exit cannot restart it.
      pane.userClosed = true;
      if (pane.connSchedule) pane.connSchedule.stop();
      paneView(pane).dispose();
      // 0.6.2 (review): listeners (cwd-follow state) prune per closed pane.
      emit('pane:closed', { paneId: pane.id });
    }
    state.tabs.splice(idx, 1);
    if (state.activeTabId === id) {
      const next = state.tabs[idx] || state.tabs[idx - 1] || null;
      state.activeTabId = next ? next.id : null;
    }
    this.render();
    emit('tab:closed', { tabId: id });
    if (state.activeTabId) emit('pane:selected', { tabId: state.activeTabId, paneId: null });
  }

  /// Split the focused pane of the active tab. dir: 'h' (side by side) | 'v' (stacked).
  /// specOverride: optional spec for the new pane (used by workspace restore).
  splitActive(dir, specOverride) {
    const tab = this._activeTab();
    if (!tab) return;
    const targetId = tab.activePaneId || (tab.panes[0] && tab.panes[0].id);
    const path = this._findPath(tab.root, targetId);
    if (!path) return;
    // Depth limit: at most two split levels from the root.
    if (path.length >= 3) return;
    const leaf = path[path.length - 1];
    const parent = path.length === 2 ? path[0] : null;
    const newSpec = specOverride || leaf.pane.spec;
    const newPane = this._newPane(JSON.parse(JSON.stringify(newSpec)), tab);
    const splitNode = { kind: 'split', dir, children: [leaf, leafNode(newPane)] };
    if (parent) {
      parent.children[parent.children.indexOf(leaf)] = splitNode;
    } else {
      tab.root = splitNode;
    }
    tab.layout = dir === 'h' ? 'split-h' : 'split-v';
    tab.panes.push(newPane);
    tab.activePaneId = newPane.id;
    this.render();
    this._connectPane(newPane);
    emit('pane:selected', { tabId: tab.id, paneId: newPane.id });
  }

  closePane(paneId) {
    let owner = null;
    let pane = null;
    for (const t of state.tabs) {
      const p = t.panes.find((x) => x.id === paneId);
      if (p) {
        owner = t;
        pane = p;
        break;
      }
    }
    if (!owner || !pane) return;
    // T5 (0.3.0): user closure stops any auto-reconnect schedule.
    pane.userClosed = true;
    if (pane.connSchedule) pane.connSchedule.stop();
    paneView(pane).dispose();
    owner.panes = owner.panes.filter((x) => x.id !== paneId);
    // 0.6.2 (review): listeners (cwd-follow state) prune per closed pane.
    // Emitted BEFORE the closeTab branch below: an emptied tab has no panes
    // left for closeTab's loop to re-emit.
    emit('pane:closed', { paneId });
    this._removeLeaf(owner.root, paneId);
    if (owner.panes.length === 0) {
      this.closeTab(owner.id);
      return;
    }
    if (owner.activePaneId === paneId) owner.activePaneId = owner.panes[0].id;
    this._recomputeLayout(owner);
    this.render();
    emit('pane:selected', { tabId: owner.id, paneId: owner.activePaneId });
  }

  /// Find the chain of nodes from root down to the leaf owning `paneId`.
  _findPath(node, paneId, acc = []) {
    if (!node) return null;
    const chain = acc.concat(node);
    if (node.kind === 'leaf') {
      return node.pane.id === paneId ? chain : null;
    }
    for (const child of node.children) {
      const found = this._findPath(child, paneId, chain);
      if (found) return found;
    }
    return null;
  }

  /// Remove the leaf owning `paneId`; collapse splits left with one child.
  _removeLeaf(node, paneId) {
    if (node.kind === 'leaf') return node.pane.id === paneId;
    for (let i = 0; i < node.children.length; i++) {
      const removed = this._removeLeaf(node.children[i], paneId);
      if (removed) {
        node.children.splice(i, 1);
        if (node.children.length === 1) {
          // Collapse this split node into its surviving child (in place).
          const survivor = node.children[0];
          node.kind = survivor.kind;
          if (survivor.kind === 'leaf') {
            node.pane = survivor.pane;
            delete node.dir;
            delete node.children;
          } else {
            node.dir = survivor.dir;
            node.children = survivor.children;
          }
        }
        return true;
      }
    }
    return false;
  }

  _recomputeLayout(tab) {
    const root = tab.root;
    if (root.kind === 'leaf') tab.layout = 'single';
    else tab.layout = root.dir === 'h' ? 'split-h' : 'split-v';
  }

  // 0.4.2: openSessionInActive() removed. It split the ACTIVE tab whenever
  // one existed, so the second connection opened as a pane "next to" the
  // first instead of its own tab — users asked for one tab per connection,
  // every type equal (sidebar/quick-connect now call addTab directly).
  // splitActive() stays: workspace restore re-creates saved multi-pane tabs.

  findPaneByTerminalId(terminalId) {
    for (const t of state.tabs) {
      for (const p of t.panes) {
        if (p.terminalId === terminalId) return p;
      }
    }
    return null;
  }

  _updateFocusClasses() {
    const tab = this._activeTab();
    const activePaneId = tab ? tab.activePaneId : null;
    for (const cell of this.panesEl.querySelectorAll('.pane-cell')) {
      cell.classList.toggle('pane-focused', cell.dataset.paneId === activePaneId);
    }
  }

  _refitVisible(tab) {
    for (const pane of tab.panes) {
      try {
        paneView(pane).fitAndResize();
      } catch {
        // ignore
      }
    }
  }

  _labelFor(spec) {
    if (!spec) return t('label.terminal');
    switch (spec.type) {
      case 'ssh':
        return `${spec.user}@${spec.host}`;
      case 'local':
        return t('label.local');
      case 'telnet':
        return `${spec.host}`;
      case 'serial':
        return `${spec.device}`;
      case 'rdp':
        return t('label.rdp', { host: spec.host });
      default:
        return t('label.terminal');
    }
  }

  /// Full re-render: tab bar + per-tab pane grids (active tab visible).
  render() {
    this.tabbarEl.innerHTML = '';
    for (const tab of state.tabs) {
      const btn = document.createElement('button');
      btn.className = 'tab' + (tab.id === state.activeTabId ? ' tab-active' : '');
      // 0.4.3: the label lives in its own span (ellipsis + min-width:0) so a
      // long name shrinks instead of pushing the close chip out of view.
      const label = document.createElement('span');
      label.className = 'tab-label';
      label.textContent = tab.name;
      btn.appendChild(label);
      btn.title = tab.name;
      btn.addEventListener('click', () => this.activate(tab.id));
      const close = document.createElement('span');
      close.className = 'tab-close';
      // 2026-12-30: glyph × replaced with inline SVG per the visual-system
      // spec (stroke 1.5, currentColor). The span keeps min 18×18 so the
      // groups gate's filled-bg probe and the hit target are unaffected.
      close.innerHTML =
        '<svg viewBox="0 0 24 24" width="12" height="12" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" aria-hidden="true"><path d="M6 6l12 12M18 6L6 18"/></svg>';
      close.addEventListener('click', (e) => {
        e.stopPropagation();
        this.closeTab(tab.id);
      });
      btn.appendChild(close);
      this.tabbarEl.appendChild(btn);
      // T5 gate aid: the × hit-target, for headless storm checks. 0.4.3 adds
      // the computed background: the gate asserts the chip is visible.
      const cr = close.getBoundingClientRect();
      _dbg(
        `rect kind=tabclose id=${tab.id} x=${Math.round(cr.x)} y=${Math.round(cr.y)} w=${Math.round(cr.width)} h=${Math.round(cr.height)} bg=${getComputedStyle(close).backgroundColor}`
      );
    }
    const plus = document.createElement('button');
    plus.className = 'tab-add';
    // 2026-12-30: + glyph → inline SVG (visual-system spec: no text glyphs).
    plus.innerHTML =
      '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg>';
    plus.title = t('tip.newtab');
    plus.addEventListener('click', () => this.addTab({}));
    this.tabbarEl.appendChild(plus);

    // 2026-12-30: the files toggle + broadcast pair moved to the RIGHT end
    // of the tabbar (user request: Pliki in the top-right corner). Broadcast
    // carries margin-left:auto (app.css) so the pair pins right with Files
    // as the rightmost element; render order here is therefore bc BEFORE
    // files.
    const bc = document.createElement('button');
    bc.className = 'icon-btn tab-broadcast' + (state.broadcast ? ' broadcast-on' : '');
    // 2026-12-30: ⇉ glyph → inline SVG double-chevron (broadcast/send).
    bc.innerHTML =
      '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M6 6l6 6-6 6M13 6l6 6-6 6"/></svg>';
    bc.title = t('tip.broadcast');
    bc.addEventListener('click', () => {
      state.broadcast = !state.broadcast;
      this.render();
    });
    this.tabbarEl.appendChild(bc);

    // 0.4.3: file-panel toggle (hidden by default). The handler lives in
    // app.js (needs sftp + focus); this button just emits.
    const files = document.createElement('button');
    files.id = 'btn-files';
    files.className = 'tab-add tab-files';
    files.textContent = t('tip.files');
    files.title = t('tip.files');
    files.addEventListener('click', () => emit('files:toggle'));
    this.tabbarEl.appendChild(files);
    const fr = files.getBoundingClientRect();
    _dbg(
      `rect kind=button id=btn-files x=${Math.round(fr.x)} y=${Math.round(fr.y)} w=${Math.round(fr.width)} h=${Math.round(fr.height)}`
    );

    this.panesEl.innerHTML = '';
    for (const tab of state.tabs) {
      const area = document.createElement('div');
      area.className = 'tab-pane-area';
      if (tab.id !== state.activeTabId) area.classList.add('hidden');
      if (tab.root) area.appendChild(this._buildNode(tab));
      this.panesEl.appendChild(area);
    }
    this._syncEmptyState();
    this._updateFocusClasses();
    const active = this._activeTab();
    if (active) this._refitVisible(active);
  }

  /// 2026-12-30 (visual system T7): show #empty-state iff zero tabs (and
  /// thus zero panes); CSS: #panes:empty collapses, #empty-state fills
  /// #main. Called from render() AND once at the end of app.js boot() —
  /// render() only runs on tab changes, so without the boot call the empty
  /// state would never appear on a zero-tab start.
  _syncEmptyState() {
    const emptyEl = document.getElementById('empty-state');
    if (!emptyEl) return;
    emptyEl.hidden = state.tabs.length > 0;
    _dbg(`empty-state hidden=${emptyEl.hidden} tabs=${state.tabs.length}`);
    // Gate-visible rect (repo pattern), logged only while visible so the
    // probe never reads a hidden element's zero rect.
    if (!emptyEl.hidden) {
      const cta = document.getElementById('empty-new-session');
      if (cta) {
        const er = cta.getBoundingClientRect();
        _dbg(
          `rect kind=button id=empty-new-session x=${Math.round(er.x)} y=${Math.round(er.y)} w=${Math.round(er.width)} h=${Math.round(er.height)}`
        );
      }
    }
  }

  _buildNode(tab) {
    const build = (node) => {
      if (node.kind === 'leaf') {
        node.pane.cellEl.dataset.paneId = node.pane.id;
        return node.pane.cellEl;
      }
      const grid = document.createElement('div');
      grid.className = 'pane-grid ' + (node.dir === 'h' ? 'grid-h' : 'grid-v');
      for (const child of node.children) grid.appendChild(build(child));
      return grid;
    };
    return build(tab.root);
  }

  /// Serialize the workspace for persistence (shape fixed by the plan).
  /// autoReconnect is persisted per tab so a restored session retries
  /// network-ish exits exactly like before the restart (M5).
  getWorkspace() {
    return {
      tabs: state.tabs.map((t) => ({
        name: t.name,
        sessionId: t.sessionId || null,
        autoReconnect: !!(t.autoReconnect || t.panes.some((p) => p.autoReconnect)),
        spec: t.panes[0] ? t.panes[0].spec : null,
        panes: t.panes.map((p) => ({ spec: p.spec })),
      })),
      activeTab: Math.max(
        0,
        state.tabs.findIndex((t) => t.id === state.activeTabId)
      ),
    };
  }

  /// Re-open tabs from a saved workspace. Extra panes become horizontal splits.
  async restore(ws) {
    if (!ws || !Array.isArray(ws.tabs)) return;
    for (const t of ws.tabs) {
      const specs = (t.panes || []).map((p) => p.spec).filter(Boolean);
      if (specs.length === 0 && t.spec) specs.push(t.spec);
      if (specs.length === 0) continue;
      this.addTab({
        name: t.name,
        spec: specs[0],
        sessionId: t.sessionId || undefined,
        autoReconnect: !!t.autoReconnect,
      });
      for (let i = 1; i < specs.length; i++) {
        this.splitActive('h', specs[i]);
      }
    }
    const idx = typeof ws.activeTab === 'number' ? ws.activeTab : 0;
    if (state.tabs[idx]) this.activate(state.tabs[idx].id);
  }
}