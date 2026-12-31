// Shared context menu (T4, 0.6.0) — extracted from the sidebar.js showMenu
// pattern so the SFTP panel reuses the exact .ctx-menu/.ctx-item component
// (CSS unchanged, app.css:632). Plan-pinned interface:
//
//   showMenu({ x, y, items: [{ id, label, danger?, disabled?, onClick }] })
//
// - closes on outside-click, Escape, scroll, blur or resize
// - every item logs its rect (`ctxmenu item=<id> x=… y=… w=… h=…`) so the
//   headless gates can click menu items by coordinates (getBoundingClientRect
//   is the only source that matches rendered pixels — .ctx-menu carries zoom)
// - disabled items render with .ctx-item-disabled and never fire onClick

import { invoke } from './ipc.js';

// Same channel as sidebar.js/modals.js: rusticterm.log via report_js_error.
function _dbg(msg) {
  try {
    invoke('report_js_error', { message: `dbg: ${msg}` }).catch(() => {});
  } catch (_) {}
}

// Module-level guard: opening a second menu while one is open would stack
// them (contextmenu on another row fires before any click closes the first).
let currentClose = null;

export function showMenu({ x, y, items }) {
  if (currentClose) currentClose();
  const menu = document.createElement('div');
  menu.className = 'ctx-menu';

  let closed = false;
  const close = () => {
    if (closed) return;
    closed = true;
    if (currentClose === close) currentClose = null;
    menu.remove();
    document.removeEventListener('click', onDocClick, true);
    document.removeEventListener('keydown', onKey, true);
    window.removeEventListener('scroll', close, true);
    window.removeEventListener('blur', close);
    window.removeEventListener('resize', close);
  };
  const onDocClick = (ev) => {
    if (!menu.contains(ev.target)) close();
  };
  const onKey = (ev) => {
    if (ev.key === 'Escape') {
      ev.stopPropagation();
      close();
    }
  };

  for (const it of items || []) {
    const el = document.createElement('div');
    el.className = 'ctx-item' + (it.disabled ? ' ctx-item-disabled' : '');
    el.dataset.id = it.id;
    el.textContent = it.label;
    if (it.danger) el.classList.add('ctx-item-danger');
    if (!it.disabled) {
      el.addEventListener('click', (ev) => {
        ev.stopPropagation();
        close();
        it.onClick?.();
      });
    }
    menu.appendChild(el);
  }

  menu.style.left = `${x}px`;
  menu.style.top = `${y}px`;
  document.body.appendChild(menu);

  // Keep the menu on-screen (rows near the viewport edge would clip it).
  const r0 = menu.getBoundingClientRect();
  if (r0.right > window.innerWidth) menu.style.left = `${Math.max(0, window.innerWidth - r0.width - 4)}px`;
  if (r0.bottom > window.innerHeight) menu.style.top = `${Math.max(0, window.innerHeight - r0.height - 4)}px`;

  // Gate hook: one rect log per item, in DOM order.
  for (const el of menu.children) {
    const r = el.getBoundingClientRect();
    _dbg(
      `ctxmenu item=${el.dataset.id} x=${Math.round(r.x)} y=${Math.round(r.y)} w=${Math.round(r.width)} h=${Math.round(r.height)}`
    );
  }

  document.addEventListener('click', onDocClick, true);
  document.addEventListener('keydown', onKey, true);
  window.addEventListener('scroll', close, true);
  window.addEventListener('blur', close);
  window.addEventListener('resize', close);
  currentClose = close;
  return close;
}