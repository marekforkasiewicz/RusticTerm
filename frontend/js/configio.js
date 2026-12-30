// Config export/import modals (T3, 0.3.0). Export: config_export returns the
// full configuration JSON; the webview saves it through a Blob anchor
// download (no tauri-plugin-dialog available offline — ruling recorded in
// the ledger). Import: a hidden file input feeds config_import_preview, the
// preview modal reuses the import.js row pattern (duplicates pre-checked
// OFF), and apply sends the checked sessions (+ settings when toggled) to
// config_import_apply, which backs sessions.json up before overwriting.
import { invoke } from './ipc.js';
import { t } from './i18n.js';

// Same diagnostic channel the sidebar uses: headless UI gates read these
// lines out of rusticterm.log to assert dialog state and drive button clicks.
function _dbg(msg) {
  try {
    invoke('report_js_error', { message: `dbg: ${msg}` }).catch(() => {});
  } catch (_) {}
}

/// Export modal: optional "include passwords" (default OFF) + Export. The
/// JSON string lands in the XDG download dir via the Blob anchor click.
export function openExportDialog() {
  return new Promise((resolve) => {
    const overlay = document.createElement('div');
    overlay.className = 'modal-overlay';
    const modal = document.createElement('div');
    modal.className = 'modal modal-import';

    const title = document.createElement('h3');
    title.textContent = t('cfg.exportTitle');
    modal.appendChild(title);

    const row = document.createElement('label');
    row.className = 'import-row';
    const cb = document.createElement('input');
    cb.type = 'checkbox';
    cb.id = 'cfg-secrets';
    cb.checked = false; // secrets travel only on explicit opt-in
    const label = document.createElement('span');
    label.className = 'import-name';
    label.textContent = t('cfg.includeSecrets');
    row.appendChild(cb);
    row.appendChild(label);
    modal.appendChild(row);

    const buttons = document.createElement('div');
    buttons.className = 'form-buttons';
    const cancel = document.createElement('button');
    cancel.type = 'button';
    cancel.id = 'cfg-export-cancel';
    cancel.textContent = t('common.cancel');
    cancel.addEventListener('click', () => {
      overlay.remove();
      resolve(false);
    });
    const exp = document.createElement('button');
    exp.type = 'button';
    exp.id = 'cfg-export';
    exp.textContent = t('cfg.export');
    exp.addEventListener('click', async () => {
      let json;
      try {
        json = await invoke('config_export', { includeSecrets: cb.checked });
      } catch (err) {
        _dbg(`cfg export failed: ${err}`);
        return;
      }
      const blob = new Blob([json], { type: 'application/json' });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = 'rusticterm-config.json';
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 4000);
      _dbg(`cfg export saved bytes=${json.length} secrets=${cb.checked}`);
      overlay.remove();
      resolve(true);
    });
    buttons.appendChild(cancel);
    buttons.appendChild(exp);
    modal.appendChild(buttons);

    overlay.appendChild(modal);
    document.body.appendChild(overlay);
    _dbg('cfg export dialog rendered');

    // Gate coordinates for the action buttons (same rect discipline as the
    // sidebar drop targets and import.js).
    for (const el of modal.querySelectorAll('#cfg-export, #cfg-export-cancel')) {
      const r = el.getBoundingClientRect();
      _dbg(
        `rect kind=button id=${el.id} x=${Math.round(r.x)} y=${Math.round(r.y)} w=${Math.round(r.width)} h=${Math.round(r.height)}`
      );
    }
  });
}

/// Wire the hidden file input (index.html #cfg-import-file) to the preview +
/// apply flow. onImported refreshes the sidebar after a successful apply.
export function initCfgImport(fileInput, onImported) {
  fileInput.addEventListener('change', async () => {
    const file = fileInput.files && fileInput.files[0];
    fileInput.value = ''; // same file can be picked twice in a row
    if (!file) return;
    let text;
    try {
      text = await file.text();
    } catch (err) {
      _dbg(`config file read failed: ${err}`);
      return;
    }
    let preview;
    try {
      preview = await invoke('config_import_preview', { text });
    } catch (err) {
      _dbg(`cfg import rejected: ${err}`);
      return;
    }
    openPreviewModal(preview || { sessions: [], settings: null }, onImported);
  });
}

/// Preview modal: one checkbox row per imported session (duplicates start
/// OFF, import.js pattern), a settings toggle, then apply.
function openPreviewModal(preview, onImported) {
  const rows = Array.isArray(preview.sessions) ? preview.sessions : [];
  const boxes = []; // { cb, session } for the checked set on apply
  const dups = rows.filter((r) => r.duplicate).length;

  return new Promise((resolve) => {
    const overlay = document.createElement('div');
    overlay.className = 'modal-overlay';
    const modal = document.createElement('div');
    modal.className = 'modal modal-import';

    const title = document.createElement('h3');
    title.textContent = t('cfg.importTitle');
    modal.appendChild(title);

    if (rows.length === 0) {
      const empty = document.createElement('p');
      empty.className = 'import-empty';
      empty.textContent = t('import.empty');
      modal.appendChild(empty);
    } else {
      const list = document.createElement('div');
      list.className = 'import-list';
      for (const r of rows) {
        const s = r.session || {};
        const row = document.createElement('label');
        row.className = 'import-row' + (r.duplicate ? ' duplicate' : '');
        const cb = document.createElement('input');
        cb.type = 'checkbox';
        cb.checked = !r.duplicate; // duplicates pre-checked OFF
        const name = document.createElement('span');
        name.className = 'import-name';
        name.textContent = s.name || '(unnamed)';
        row.appendChild(cb);
        row.appendChild(name);
        const spec = s.spec || {};
        if (spec.type === 'ssh') {
          const target = document.createElement('span');
          target.className = 'import-target';
          target.textContent = `${spec.user}@${spec.host}:${spec.port}`;
          row.appendChild(target);
        }
        if (r.duplicate) {
          const dup = document.createElement('span');
          dup.className = 'import-dup';
          dup.textContent = t('import.duplicate');
          row.appendChild(dup);
        }
        list.appendChild(row);
        boxes.push({ cb, session: s });
      }
      modal.appendChild(list);
    }

    // Settings toggle: apply the exported settings too (default OFF).
    const settingsRow = document.createElement('label');
    settingsRow.className = 'import-row';
    const settingsCb = document.createElement('input');
    settingsCb.type = 'checkbox';
    settingsCb.id = 'cfg-apply-settings';
    settingsCb.checked = false;
    const settingsLabel = document.createElement('span');
    settingsLabel.className = 'import-name';
    settingsLabel.textContent = t('cfg.applySettings');
    settingsRow.appendChild(settingsCb);
    settingsRow.appendChild(settingsLabel);
    modal.appendChild(settingsRow);

    // The rendered-state line doubles as the gate assertion: counts plus how
    // many boxes start checked proves "duplicates pre-checked OFF".
    const checked = boxes.filter((b) => b.cb.checked).length;
    _dbg(
      `cfg import dialog rendered rows=${rows.length} duplicates=${dups} checked=${checked}`
    );

    const buttons = document.createElement('div');
    buttons.className = 'form-buttons';
    const cancel = document.createElement('button');
    cancel.type = 'button';
    cancel.id = 'cfg-import-cancel';
    cancel.textContent = t('common.cancel');
    cancel.addEventListener('click', () => {
      overlay.remove();
      resolve(false);
    });
    const apply = document.createElement('button');
    apply.type = 'button';
    apply.id = 'cfg-import-apply';
    apply.textContent = t('import.apply');
    apply.disabled = boxes.length === 0;
    apply.addEventListener('click', async () => {
      const items = boxes.filter((b) => b.cb.checked).map((b) => b.session);
      _dbg(`cfg import apply clicked checked=${items.length}`);
      const settings = settingsCb.checked ? preview.settings : null;
      let summary;
      try {
        summary = await invoke('config_import_apply', { items, settings });
      } catch (err) {
        _dbg(`cfg import apply failed: ${err}`);
        return;
      }
      _dbg(
        `cfg import applied added=${summary ? summary.added : '?'} skipped=${summary ? summary.skipped : '?'}`
      );
      overlay.remove();
      if (onImported) onImported();
      resolve(true);
    });
    buttons.appendChild(cancel);
    buttons.appendChild(apply);
    modal.appendChild(buttons);

    overlay.appendChild(modal);
    document.body.appendChild(overlay);

    for (const el of modal.querySelectorAll('#cfg-import-apply, #cfg-import-cancel')) {
      const r = el.getBoundingClientRect();
      _dbg(
        `rect kind=button id=${el.id} x=${Math.round(r.x)} y=${Math.round(r.y)} w=${Math.round(r.width)} h=${Math.round(r.height)}`
      );
    }
  });
}