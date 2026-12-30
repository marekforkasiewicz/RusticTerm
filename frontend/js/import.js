// Import preview modal (T5, 0.2.0): scan the Tabby config and the OpenSSH
// client config via import_scan, render one checkbox row per candidate
// (source badge, name, user@host:port), duplicates pre-checked OFF and
// labelled. Apply sends the checked candidates to import_apply and calls the
// refresh callback so the sidebar picks up the new sessions.
import { invoke } from './ipc.js';
import { t } from './i18n.js';

// Same diagnostic channel the sidebar uses: headless UI gates read these
// lines out of rusticterm.log to assert dialog state and drive button clicks.
function _dbg(msg) {
  try {
    invoke('report_js_error', { message: `dbg: ${msg}` }).catch(() => {});
  } catch (_) {}
}

export async function openImportDialog(onImported) {
  let candidates;
  try {
    candidates = await invoke('import_scan');
  } catch (err) {
    console.error('import_scan failed', err);
    return false;
  }
  if (!Array.isArray(candidates)) candidates = [];
  const boxes = []; // { cb, candidate } for the checked set on apply
  const dups = candidates.filter((c) => c.duplicate).length;

  return new Promise((resolve) => {
    const overlay = document.createElement('div');
    overlay.className = 'modal-overlay';
    const modal = document.createElement('div');
    modal.className = 'modal modal-import';

    const title = document.createElement('h3');
    title.textContent = t('import.title');
    modal.appendChild(title);

    if (candidates.length === 0) {
      const empty = document.createElement('p');
      empty.className = 'import-empty';
      empty.textContent = t('import.empty');
      modal.appendChild(empty);
    } else {
      const list = document.createElement('div');
      list.className = 'import-list';
      for (const c of candidates) {
        const row = document.createElement('label');
        row.className = 'import-row' + (c.duplicate ? ' duplicate' : '');
        const cb = document.createElement('input');
        cb.type = 'checkbox';
        // Duplicates start OFF; everything else starts selected.
        cb.checked = !c.duplicate;
        const badge = document.createElement('span');
        badge.className = 'import-badge';
        badge.textContent = c.source;
        const name = document.createElement('span');
        name.className = 'import-name';
        name.textContent = c.name;
        const target = document.createElement('span');
        target.className = 'import-target';
        const s = c.spec || {};
        if (s.type === 'ssh') {
          target.textContent = `${s.user}@${s.host}:${s.port}`;
        }
        row.appendChild(cb);
        row.appendChild(badge);
        row.appendChild(name);
        row.appendChild(target);
        if (c.duplicate) {
          const dup = document.createElement('span');
          dup.className = 'import-dup';
          dup.textContent = t('import.duplicate');
          row.appendChild(dup);
        }
        list.appendChild(row);
        boxes.push({ cb, candidate: c });
      }
      modal.appendChild(list);
    }

    // The rendered-state line doubles as the gate assertion: counts plus how
    // many boxes start checked proves "duplicates pre-checked OFF".
    const checked = boxes.filter((b) => b.cb.checked).length;
    _dbg(
      `import dialog rendered candidates=${candidates.length} duplicates=${dups} checked=${checked}`
    );

    const buttons = document.createElement('div');
    buttons.className = 'form-buttons';
    const cancel = document.createElement('button');
    cancel.type = 'button';
    cancel.id = 'import-cancel';
    cancel.textContent = t('common.cancel');
    cancel.addEventListener('click', () => {
      overlay.remove();
      resolve(false);
    });
    const apply = document.createElement('button');
    apply.type = 'button';
    apply.id = 'import-apply';
    apply.textContent = t('import.apply');
    apply.disabled = boxes.length === 0;
    apply.addEventListener('click', async () => {
      const items = boxes.filter((b) => b.cb.checked).map((b) => b.candidate);
      try {
        await invoke('import_apply', { items });
      } catch (err) {
        console.error('import_apply failed', err);
        return;
      }
      overlay.remove();
      if (onImported) onImported();
      resolve(true);
    });
    buttons.appendChild(cancel);
    buttons.appendChild(apply);
    modal.appendChild(buttons);

    overlay.appendChild(modal);
    overlay.addEventListener('mousedown', (e) => {
      if (e.target === overlay) {
        overlay.remove();
        resolve(false);
      }
    });
    document.body.appendChild(overlay);

    // Gate coordinates for the action buttons (same rect discipline as the
    // sidebar drop targets).
    for (const el of modal.querySelectorAll('#import-apply, #import-cancel')) {
      const r = el.getBoundingClientRect();
      _dbg(
        `rect kind=button id=${el.id} x=${Math.round(r.x)} y=${Math.round(r.y)} w=${Math.round(r.width)} h=${Math.round(r.height)}`
      );
    }
  });
}