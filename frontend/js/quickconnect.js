// Quick-connect overlay (Ctrl+K): type "user@host[:port]" or "host[:port]".
// Ephemeral: never saved to sessions.json; the opened tab is named from input.

import { t } from './i18n.js';

const RE_USER_HOST = /^([^@\s]+)@([^:\s]+)(?::(\d+))?$/;
const RE_HOST = /^([^:\s]+)(?::(\d+))?$/;

/// Parse quick-connect input. Returns { user, host, port } or null.
export function parseQuickConnect(text) {
  const t = (text || '').trim();
  if (!t) return null;
  let m = t.match(RE_USER_HOST);
  if (m) {
    return { user: m[1], host: m[2], port: m[3] ? parseInt(m[3], 10) : 22 };
  }
  m = t.match(RE_HOST);
  if (m) {
    return { user: null, host: m[1], port: m[2] ? parseInt(m[2], 10) : 22 };
  }
  return null;
}

/// Small modal asking for password (always) and username (when missing).
/// Resolves with an SSH spec or null on cancel.
function askCredentials(parsed) {
  return new Promise((resolve) => {
    const overlay = document.createElement('div');
    overlay.className = 'modal-overlay';
    const modal = document.createElement('div');
    modal.className = 'modal';

    const title = document.createElement('h3');
    title.textContent = t('qc.connectTo', { host: parsed.host });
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

    let userInput = null;
    if (!parsed.user) {
      userInput = document.createElement('input');
      userInput.type = 'text';
      userInput.placeholder = t('qc.username');
      form.appendChild(field(t('common.user'), userInput));
    }
    const pwInput = document.createElement('input');
    pwInput.type = 'password';
    form.appendChild(field(t('common.password'), pwInput));

    const buttons = document.createElement('div');
    buttons.className = 'form-buttons';
    const cancel = document.createElement('button');
    cancel.type = 'button';
    cancel.textContent = t('common.cancel');
    // resolve(null) on every exit path: finish() in open() awaits this
    // promise, so removing the overlay without resolving would leave it
    // pending forever (M7).
    cancel.addEventListener('click', () => {
      overlay.remove();
      resolve(null);
    });
    const ok = document.createElement('button');
    ok.type = 'submit';
    ok.textContent = t('qc.connect');
    buttons.appendChild(cancel);
    buttons.appendChild(ok);
    form.appendChild(buttons);

    form.addEventListener('submit', (e) => {
      e.preventDefault();
      const user = parsed.user || (userInput ? userInput.value.trim() : '');
      if (!user) return;
      overlay.remove();
      resolve({
        type: 'ssh',
        host: parsed.host,
        port: parsed.port,
        user,
        auth: { Password: pwInput.value },
      });
    });

    modal.appendChild(form);
    overlay.appendChild(modal);
    overlay.addEventListener('mousedown', (e) => {
      if (e.target === overlay) {
        overlay.remove();
        resolve(null);
      }
    });
    document.body.appendChild(overlay);
    (userInput || pwInput).focus();
  });
}

/// Wire Ctrl+K + expose open() for a toolbar button.
/// onConnect(spec, label) is called with the ephemeral spec to open.
export function initQuickConnect(onConnect) {
  function open() {
    const overlay = document.createElement('div');
    overlay.className = 'modal-overlay';
    const modal = document.createElement('div');
    modal.className = 'modal modal-quick';

    const title = document.createElement('h3');
    title.textContent = t('qc.title');
    modal.appendChild(title);

    const hint = document.createElement('div');
    hint.className = 'qc-hint';
    hint.textContent = t('qc.hint');
    modal.appendChild(hint);

    const input = document.createElement('input');
    input.className = 'qc-input';
    input.type = 'text';
    input.placeholder = 'user@host';
    modal.appendChild(input);

    const finish = async () => {
      const parsed = parseQuickConnect(input.value);
      overlay.remove();
      if (!parsed) return;
      const spec = await askCredentials(parsed);
      if (!spec) return;
      const label = `${spec.user}@${spec.host}`;
      onConnect(spec, label);
    };

    input.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') {
        e.preventDefault();
        finish();
      } else if (e.key === 'Escape') {
        overlay.remove();
      }
    });

    overlay.appendChild(modal);
    overlay.addEventListener('mousedown', (e) => {
      if (e.target === overlay) overlay.remove();
    });
    document.body.appendChild(overlay);
    input.focus();
  }

  window.addEventListener('keydown', (e) => {
    if ((e.ctrlKey || e.metaKey) && (e.key === 'k' || e.key === 'K')) {
      e.preventDefault();
      open();
    }
  });

  return { open };
}