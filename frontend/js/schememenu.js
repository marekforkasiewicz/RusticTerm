// Scheme picker: palette-swatch menu + live preview (0.4.5, plan
// docs/superpowers/plans/2026-12-29-scheme-picker.md). The pure row
// builder is unit-testable in node; the DOM widget (createSchemeSelect)
// replaces the bare scheme <select> in the settings modal.
import { invoke } from './ipc.js';
import { PALETTES } from './terminal.js';
import { t } from './i18n.js';

/// One menu row per palette: name plus the effective colors the widget
/// paints. `chips` = 8 base slots then the 8 bright slots, i.e. exactly
/// what xterm paints for codes 0..15 (explicit bright16 when the scheme
/// provides it, derived brights otherwise — see scheme() in terminal.js).
export function schemeMenuRows() {
  return Object.entries(PALETTES).map(([name, p]) => ({
    name,
    bg: p.background,
    fg: p.foreground,
    chips: [
      p.black, p.red, p.green, p.yellow, p.blue, p.magenta, p.cyan, p.white,
      p.brightBlack, p.brightRed, p.brightGreen, p.brightYellow,
      p.brightBlue, p.brightMagenta, p.brightCyan, p.brightWhite,
    ],
  }));
}

/// Old or unknown settings values must not break the picker: anything not
/// an own key of PALETTES falls back to 'dark'. Object.hasOwn (not `in`)
/// keeps prototype keys like 'toString' from resolving.
export function normalizeSchemeName(name) {
  return typeof name === 'string' && Object.hasOwn(PALETTES, name) ? name : 'dark';
}

/// Keep a fixed-positioned panel inside the viewport: shift left/top so the
/// box stays within [margin, viewport-margin] on both axes, and shrink the
/// width when the viewport itself is narrower than the panel. Pure math —
/// unit-tested in schememenu.test.mjs (visual system T5, 2026-12-30).
export function clampMenuPlacement(box, vw, vh, margin = 8) {
  let { left, top, width, height } = box;
  if (width > vw - 2 * margin) {
    width = Math.max(vw - 2 * margin, 0);
    left = margin;
  }
  if (left + width > vw - margin) left = vw - margin - width;
  if (left < margin) left = margin;
  if (top + height > vh - margin) top = vh - margin - height;
  if (top < margin) top = margin;
  return { left, top, width, height };
}

/// dbg channel (same pattern as import.js:13): wrapped so a plain-web
/// preview without the Tauri command stays inert.
function dbg(msg) {
  try {
    invoke('report_js_error', { message: `dbg: ${msg}` }).catch(() => {});
  } catch (_) {
    /* non-Tauri context */
  }
}

/// Log the viewport rect of el so headless gates can click/pixel it
/// (format mirrors import.js:134).
function probeRect(el, kind, id) {
  const r = el.getBoundingClientRect();
  dbg(
    `rect kind=${kind} id=${id} x=${Math.round(r.x)} y=${Math.round(r.y)} w=${Math.round(r.width)} h=${Math.round(r.height)}`
  );
}

const chipSpan = (color, cls) => {
  const c = document.createElement('span');
  c.className = cls;
  c.style.background = color;
  return c;
};

/// One menu row: name left, 16 chips right (10px squares).
function makeRow(row) {
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'scheme-row';
  btn.id = `scheme-row-${row.name}`;
  const name = document.createElement('span');
  name.className = 'scheme-row-name';
  name.textContent = row.name;
  btn.appendChild(name);
  const chips = document.createElement('span');
  chips.className = 'scheme-row-chips';
  for (const c of row.chips) chips.appendChild(chipSpan(c, 'scheme-chip scheme-row-chip'));
  btn.appendChild(chips);
  return btn;
}

/// Mini terminal preview: scheme background, fg sample text, 24 ANSI
/// squares (codes 0..23) with their code labels. Colors come from the
/// scheme itself, so light schemes stay readable on light backgrounds.
function renderPreview(root, row) {
  const p = PALETTES[row.name];
  root.style.background = row.bg;
  root.textContent = '';

  const sample = document.createElement('div');
  sample.className = 'scheme-preview-text';
  sample.style.color = row.fg;
  sample.textContent = `${row.name} — 0123456789 abcdef`;
  root.appendChild(sample);

  const grid = document.createElement('div');
  grid.className = 'scheme-preview-ansi';
  const blockColor = (n) => {
    if (n < 16) return row.chips[n];
    const ext = p && p.extendedAnsi;
    return ext && ext.length > n - 16 ? ext[n - 16] : row.chips[n - 8];
  };
  for (let n = 0; n < 24; n++) {
    const cell = document.createElement('span');
    cell.className = 'scheme-preview-cell';
    const block = document.createElement('span');
    block.className = 'scheme-preview-block';
    block.style.background = blockColor(n);
    cell.appendChild(block);
    const lab = document.createElement('span');
    lab.className = 'scheme-preview-code';
    lab.style.color = row.fg;
    lab.textContent = String(n);
    cell.appendChild(lab);
    grid.appendChild(cell);
  }
  root.appendChild(grid);
  probeRect(root, 'container', 'scheme-preview');
}

/// The scheme picker widget. `current` is the saved color_scheme name
/// (already normalized by the caller). Returns { el, value }: el is the
/// widget root (button + dropdown panel + preview), value the committed
/// scheme name. Keyboard: Up/Down move the highlight (preview follows),
/// Enter commits, Esc closes without committing; clicking a row commits.
export function createSchemeSelect(current) {
  const rows = schemeMenuRows();
  let value = normalizeSchemeName(current);
  let highlight = value;
  let open = false;

  const root = document.createElement('div');
  root.className = 'scheme-select';

  const btn = document.createElement('button');
  btn.type = 'button';
  btn.id = 'scheme-select-btn';
  btn.className = 'scheme-select-btn';
  btn.setAttribute('aria-haspopup', 'listbox');
  const btnName = document.createElement('span');
  btnName.className = 'scheme-select-btn-name';
  btn.appendChild(btnName);
  const btnChips = document.createElement('span');
  btnChips.className = 'scheme-select-btn-chips';
  btn.appendChild(btnChips);
  root.appendChild(btn);

  const panel = document.createElement('div');
  panel.className = 'scheme-select-panel';
  panel.setAttribute('role', 'listbox');
  panel.tabIndex = -1;
  const rowEls = new Map();
  for (const row of rows) {
    const el = makeRow(row);
    rowEls.set(row.name, el);
    el.addEventListener('click', () => {
      commit(row.name);
      close();
    });
    panel.appendChild(el);
  }
  root.appendChild(panel);

  const previewWrap = document.createElement('div');
  previewWrap.className = 'scheme-preview-wrap';
  const previewLabel = document.createElement('div');
  previewLabel.className = 'scheme-preview-label';
  previewLabel.textContent = t('settings.preview');
  previewWrap.appendChild(previewLabel);
  const preview = document.createElement('div');
  preview.id = 'scheme-preview';
  preview.className = 'scheme-preview';
  previewWrap.appendChild(preview);
  root.appendChild(previewWrap);

  function paintButton() {
    const row = rows.find((r) => r.name === value);
    btnName.textContent = value;
    btnChips.textContent = '';
    for (const c of row.chips) btnChips.appendChild(chipSpan(c, 'scheme-chip scheme-btn-chip'));
  }

  function markHighlight() {
    for (const [name, el] of rowEls) {
      el.classList.toggle('selected', name === highlight);
      el.setAttribute('aria-selected', name === highlight ? 'true' : 'false');
    }
  }

  function commit(name) {
    value = name;
    highlight = name;
    paintButton();
    renderPreview(preview, rows.find((r) => r.name === name));
    dbg(`scheme pick ${name}`);
  }

  // Outside click closes without committing. Scrolling closes only when
  // an ANCESTOR (the modal) scrolls: the panel is position:fixed, so its
  // own internal scrolling cannot desync it — guarding that case is what
  // keeps below-fold rows reachable (review d506c46..1de52b3, Critical #1).
  // Listeners attach only while open so repeated modal opens do not leak.
  const onDocDown = (e) => {
    if (!root.contains(e.target)) close();
  };
  const onScroll = (e) => {
    if (!panel.contains(e.target)) close();
  };

  function openMenu() {
    if (open) return;
    open = true;
    document.addEventListener('mousedown', onDocDown);
    document.addEventListener('scroll', onScroll, true);
    document.addEventListener('keydown', onKey);
    // Fixed positioning: the settings modal scrolls (overflow-y: auto)
    // and would clip an absolutely-positioned panel. Coordinates come
    // from the button's viewport rect; the gate probes them the same way.
    const br = btn.getBoundingClientRect();
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const M = 8; // viewport margin for the clamped menu (visual system T5)
    // At least 320px so the longest name + 16 chips never truncate; capped
    // to the clamped viewport width so narrow windows keep the menu inside.
    const width = Math.min(Math.max(Math.round(br.width), 320), Math.max(vw - 2 * M, 120));
    panel.style.left = `${Math.round(br.left)}px`;
    panel.style.top = `${Math.round(br.bottom + 4)}px`;
    panel.style.width = `${width}px`;
    panel.classList.add('open');
    // Clamp inside the viewport (8px margin): the modal can sit near a
    // window edge where the raw button-rect placement would overflow.
    // Position-only — rows/scroll/keyboard paths untouched (schemes gate).
    const pr = panel.getBoundingClientRect();
    const cl = clampMenuPlacement(
      {
        left: parseFloat(panel.style.left),
        top: parseFloat(panel.style.top),
        width: pr.width,
        height: pr.height,
      },
      vw,
      vh,
      M
    );
    panel.style.left = `${Math.round(cl.left)}px`;
    panel.style.top = `${Math.round(cl.top)}px`;
    markHighlight();
    // A saved below-fold scheme must open visibly; with the guarded
    // onScroll this panel-internal scroll cannot close the menu.
    rowEls.get(highlight).scrollIntoView({ block: 'nearest' });
    dbg(`scheme menu rows=${rows.length}`);
    for (const row of rows) {
      const el = rowEls.get(row.name);
      probeRect(el, 'button', el.id);
    }
    panel.focus();
  }

  function close() {
    if (!open) return;
    open = false;
    document.removeEventListener('mousedown', onDocDown);
    document.removeEventListener('scroll', onScroll, true);
    document.removeEventListener('keydown', onKey);
    panel.classList.remove('open');
    dbg('scheme menu closed');
  }

  btn.addEventListener('click', () => (open ? close() : openMenu()));

  // Keydown lives on document while the menu is open: the panel takes
  // focus on open, but a headless environment may not honor it, and the
  // menu behaves modal-like anyway (no other field is reachable).
  const onKey = (e) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      close();
      btn.focus();
    } else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      const i = rows.findIndex((r) => r.name === highlight);
      const next = e.key === 'ArrowDown' ? Math.min(rows.length - 1, i + 1) : Math.max(0, i - 1);
      highlight = rows[next].name;
      markHighlight();
      renderPreview(preview, rows[next]);
      rowEls.get(highlight).scrollIntoView({ block: 'nearest' });
    } else if (e.key === 'Enter') {
      e.preventDefault();
      commit(highlight);
      close();
      btn.focus();
    }
  };

  paintButton();
  renderPreview(preview, rows.find((r) => r.name === value));
  // The button rect lands after the modal has laid the widget out; gates
  // poll for it, so a second probe after a frame covers a pre-layout first.
  probeRect(btn, 'button', 'scheme-select-btn');
  requestAnimationFrame(() => probeRect(btn, 'button', 'scheme-select-btn'));

  return {
    el: root,
    get value() {
      return value;
    },
  };
}