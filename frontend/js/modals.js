// Shared modal helpers (T3, 0.6.0): one focus-trapped dialog builder that
// the SFTP panel flows build on. The existing app modals (settings, configio,
// import) keep their own overlays — refactoring them is NOT part of this
// stage (plan constraint).
//
// Accessibility contract (design §2 + UI skill guidance): focus moves to the
// first focusable element on open, Tab/Shift+Tab stay trapped inside, Escape
// dismisses, and focus returns to the element that opened the modal.
import { invoke } from './ipc.js';
import { t } from './i18n.js';

/// Gate aid: same dbg reporting channel every module uses (report_js_error
/// with a "dbg:" prefix keeps it out of the js-error cleanliness gates).
function _dbg(msg) {
  try {
    invoke('report_js_error', { message: `dbg: ${msg}` }).catch(() => {});
  } catch (_) {}
}

const FOCUSABLE =
  'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

/// Build and show one modal. Resolves with the id of the clicked button, or
/// null on dismiss (Escape / overlay close). A button descriptor may carry
/// `onClick(close)`: when present the click does NOT auto-close — the handler
/// decides (async work, validation) and closes via close(result).
///
/// opts: { title, bodyEl, buttons: [{ id, label, kind, onClick }], onClose,
///         onReady } — onReady({ close }) fires once the modal is mounted,
/// for callers that need to close from outside a button click (Enter key).
export function openModal({ title, bodyEl, buttons = [], onClose, onReady }) {
  return new Promise((resolve) => {
    const opener = document.activeElement;
    let done = false;

    const overlay = document.createElement('div');
    overlay.className = 'modal-overlay';
    const modal = document.createElement('div');
    modal.className = 'modal';
    modal.setAttribute('role', 'dialog');
    modal.setAttribute('aria-modal', 'true');

    if (title) {
      const h = document.createElement('h3');
      h.textContent = title;
      modal.appendChild(h);
    }
    if (bodyEl) modal.appendChild(bodyEl);

    const row = document.createElement('div');
    row.className = 'form-buttons';
    const buttonEls = [];
    for (const b of buttons) {
      const el = document.createElement('button');
      el.type = 'button';
      if (b.id) el.id = b.id;
      el.textContent = b.label;
      if (b.kind) el.classList.add(b.kind);
      el.addEventListener('click', () => {
        if (b.onClick) b.onClick(close);
        else close(b.id ?? null);
      });
      row.appendChild(el);
      buttonEls.push(el);
    }
    modal.appendChild(row);
    overlay.appendChild(modal);
    document.body.appendChild(overlay);

    function close(result) {
      if (done) return;
      done = true;
      document.removeEventListener('keydown', onKey, true);
      overlay.remove();
      if (opener && typeof opener.focus === 'function') opener.focus();
      _dbg(`modal closed result=${result}`);
      if (onClose) onClose();
      resolve(result);
    }

    function focusables() {
      return [...modal.querySelectorAll(FOCUSABLE)];
    }

    function onKey(ev) {
      if (ev.key === 'Escape') {
        ev.preventDefault();
        ev.stopPropagation();
        close(null);
      } else if (ev.key === 'Tab') {
        const items = focusables();
        if (items.length === 0) {
          ev.preventDefault();
          return;
        }
        const first = items[0];
        const last = items[items.length - 1];
        const active = document.activeElement;
        if (ev.shiftKey) {
          if (active === first || !modal.contains(active)) {
            ev.preventDefault();
            last.focus();
          }
        } else if (active === last || !modal.contains(active)) {
          ev.preventDefault();
          first.focus();
        }
      }
    }

    document.addEventListener('keydown', onKey, true);

    // Focus the first focusable element; fall back to the dialog itself so
    // the trap always has an anchor.
    const firstFocus = focusables()[0];
    if (firstFocus) firstFocus.focus();
    else {
      modal.tabIndex = -1;
      modal.focus();
    }

    // Gate aid: the modal and every button report its rect (gates click by
    // logged coordinates, same pattern as every other control).
    const r = modal.getBoundingClientRect();
    _dbg(
      `rect kind=modal id=${modal.id || '(anon)'} x=${Math.round(r.x)} y=${Math.round(r.y)} w=${Math.round(r.width)} h=${Math.round(r.height)}`
    );
    for (const el of buttonEls) {
      const br = el.getBoundingClientRect();
      _dbg(
        `rect kind=button id=${el.id || '(anon)'} x=${Math.round(br.x)} y=${Math.round(br.y)} w=${Math.round(br.width)} h=${Math.round(br.height)}`
      );
    }
    _dbg(`modal opened title=${title || ''}`);

    if (onReady) onReady({ close, modal, buttons: buttonEls });
  });
}

/// Single-text-input prompt on top of openModal. Resolves with the trimmed
/// input value, or null on dismiss (Escape / Cancel). Enter submits.
export function promptModal({ title, label, value = '', placeholder, submitLabel }) {
  return new Promise((resolve) => {
    let settled = false;
    const settle = (v) => {
      if (!settled) {
        settled = true;
        resolve(v);
      }
    };

    const body = document.createElement('div');
    body.className = 'prompt-body';
    if (label) {
      const l = document.createElement('label');
      l.className = 'prompt-label';
      l.textContent = label;
      l.setAttribute('for', 'prompt-input');
      body.appendChild(l);
    }
    const input = document.createElement('input');
    input.type = 'text';
    input.id = 'prompt-input';
    input.className = 'prompt-input';
    input.value = value;
    if (placeholder) input.placeholder = placeholder;
    body.appendChild(input);

    // Enter submits; the document-level capture listener in openModal keeps
    // Escape working while the input has focus.
    let api = null;
    input.addEventListener('keydown', (ev) => {
      if (ev.key === 'Enter') {
        ev.preventDefault();
        ev.stopPropagation();
        settle(input.value.trim());
        if (api) api.close('prompt-ok');
      }
    });

    openModal({
      title,
      bodyEl: body,
      buttons: [
        {
          id: 'prompt-cancel',
          label: t('common.cancel'),
          kind: 'ghost',
          onClick: (close) => {
            settle(null);
            close(null);
          },
        },
        {
          id: 'prompt-ok',
          label: submitLabel || t('common.confirm'),
          kind: 'primary',
          onClick: (close) => {
            settle(input.value.trim());
            close('prompt-ok');
          },
        },
      ],
      onClose: () => settle(null),
      onReady: (a) => {
        api = a;
      },
    });
  });
}

/// Confirmation dialog with action-specific labels ("Delete"/"Keep", never
/// Yes/No — design §2). `body` is a string (rendered as a paragraph) or an
/// element. Resolves true on Confirm, false on Cancel/dismiss. The default
/// focus lands on Cancel, never on the destructive action.
export function confirmModal({
  title,
  body,
  confirmLabel,
  confirmKind = 'danger',
  cancelLabel,
}) {
  return new Promise((resolve) => {
    let settled = false;
    const settle = (v) => {
      if (!settled) {
        settled = true;
        resolve(v);
      }
    };
    let bodyEl = body;
    if (typeof body === 'string') {
      bodyEl = document.createElement('p');
      bodyEl.className = 'modal-text';
      bodyEl.textContent = body;
    }
    openModal({
      title,
      bodyEl,
      buttons: [
        {
          id: 'confirm-cancel',
          label: cancelLabel || t('common.cancel'),
          kind: 'ghost',
          onClick: (close) => {
            settle(false);
            close(null);
          },
        },
        {
          id: 'confirm-ok',
          label: confirmLabel || t('common.confirm'),
          kind: confirmKind,
          onClick: (close) => {
            settle(true);
            close('confirm-ok');
          },
        },
      ],
      onClose: () => settle(false),
    });
  });
}