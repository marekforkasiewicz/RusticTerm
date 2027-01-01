// Settings modal: theme, color scheme, fonts, scrollback, restore-tabs, language.
// Save -> set_settings -> caller emits 'settings:changed'.
// 2026-12-30: fields are grouped into declarative tabs/sections
// (settingssections.js); one form, one save — hidden panels keep their state.
import { invoke } from './ipc.js';
import { createSchemeSelect, normalizeSchemeName } from './schememenu.js';
import { t } from './i18n.js';
import { settingsSections } from './settingssections.js';
// 0.6.2: collect() clamps the panel-font field through the same pure logic
// the wheel/drag paths use (node-tested in panel-size.test.mjs).
import { clampPanelFontSize } from './panel-size.js';

/// dbg channel for gate rect probes (same pattern as schememenu.js).
function _dbg(msg) {
  try {
    invoke('report_js_error', { message: `dbg: ${msg}` }).catch(() => {});
  } catch (_) {
    /* non-Tauri context */
  }
}

const THEMES = ['dark', 'light'];

// 2026-12-30 (visual system T6): friendly font-family labels. The saved
// value REMAINS the CSS stack string (terminal.js consumes it verbatim);
// the select only renames the stacks. `stack: ''` = follow the terminal.js
// default (system). Unknown stored stacks fall back to the old editable
// text input — nothing is silently rewritten (matchFontOption below).
export const FONT_OPTIONS = [
  { stack: '', key: 'settings.fontfamily.system' },
  { stack: 'DejaVu Sans Mono, monospace', key: 'settings.fontfamily.dejavu' },
  // Spelling matched to the terminal.js fallback default (plan: "verify
  // before writing"): 'Cascadia Mono','Consolas','DejaVu Sans Mono',monospace.
  { stack: 'Cascadia Mono, Consolas, DejaVu Sans Mono, monospace', key: 'settings.fontfamily.cascadia' },
  { stack: 'monospace', key: 'settings.fontfamily.generic' },
];

/// Compare-normalize a CSS font stack: quotes/whitespace/case are noise,
/// so `'DejaVu Sans Mono',monospace` (legacy seeds) matches the friendly
/// option `DejaVu Sans Mono, monospace`.
export function normalizeFontStack(stack) {
  return String(stack ?? '').replace(/['"\s]/g, '').toLowerCase();
}

/// Index into FONT_OPTIONS for a stored value, or -1 when unknown
/// (hand-edited settings, legacy stacks) — the caller then keeps the old
/// text input instead of a lossy select. Unit-tested in settings.test.mjs.
export function matchFontOption(stored) {
  const norm = normalizeFontStack(stored);
  return FONT_OPTIONS.findIndex((o) => normalizeFontStack(o.stack) === norm);
}

export async function openSettingsModal(current, opts = {}) {
  const s = current || {};
  // 0.4.2: the modal shows the app version (user request). Best-effort:
  // outside Tauri (plain web preview) the command is missing and the
  // footer simply does not render.
  let version = '';
  try {
    version = await invoke('app_version');
  } catch (_) {}
  return new Promise((resolve) => {
    const overlay = document.createElement('div');
    overlay.className = 'modal-overlay';
    const modal = document.createElement('div');
    modal.className = 'modal';

    const title = document.createElement('h3');
    title.textContent = t('settings.title');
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
    const selectFrom = (options, value) => {
      const sel = document.createElement('select');
      for (const o of options) {
        const opt = document.createElement('option');
        opt.value = o;
        opt.textContent = o;
        if (o === value) opt.selected = true;
        sel.appendChild(opt);
      }
      return sel;
    };
    const textInput = (value = '') => {
      const i = document.createElement('input');
      i.type = 'text';
      i.value = value;
      return i;
    };
    const numInput = (value, min, max) => {
      const i = document.createElement('input');
      i.type = 'number';
      i.value = value;
      i.min = min;
      i.max = max;
      return i;
    };

    const themeSel = selectFrom(THEMES, s.theme || 'dark');
    themeSel.id = 'settings-field-theme';
    // 0.4.5: the scheme field is a custom listbox with palette swatches +
    // live preview (schememenu.js); normalize protects against stale names.
    const schemeW = createSchemeSelect(normalizeSchemeName(s.color_scheme));
    schemeW.el.id = 'settings-field-color_scheme';
    const fontSize = numInput(s.font_size || 13, 8, 32);
    fontSize.id = 'settings-field-font_size';
    // 0.6.2 (Marek): file-panel + session-list text size, 11..24 px. Clamped
    // again on apply (panel-size.js); the terminal font stays on fontSize.
    const panelFontSize = numInput(s.panel_font_size || 14, 11, 24);
    panelFontSize.id = 'settings-field-panel_font_size';
    // 2026-12-30 (visual system T6): friendly labels via <select>; stored
    // value stays a CSS stack. Unknown stack -> old text input (editable,
    // value preserved) so legacy/hand-edited settings keep working.
    const fontFamilyStored = s.font_family || '';
    const fontMatch = matchFontOption(fontFamilyStored);
    let fontFamily;
    if (fontMatch >= 0) {
      fontFamily = document.createElement('select');
      for (const o of FONT_OPTIONS) {
        const opt = document.createElement('option');
        opt.value = o.stack;
        opt.textContent = t(o.key);
        if (o.stack === FONT_OPTIONS[fontMatch].stack) opt.selected = true;
        fontFamily.appendChild(opt);
      }
    } else {
      fontFamily = textInput(fontFamilyStored);
    }
    fontFamily.id = 'settings-field-font_family';
    const scrollback = numInput(s.scrollback ?? 5000, 100, 1000000);
    scrollback.id = 'settings-field-scrollback';
    const restoreWrap = document.createElement('label');
    restoreWrap.className = 'form-field form-field-check';
    const restoreCb = document.createElement('input');
    restoreCb.type = 'checkbox';
    restoreCb.id = 'settings-field-restore_tabs';
    restoreCb.checked = !!s.restore_tabs;
    restoreWrap.appendChild(restoreCb);
    const restoreLab = document.createElement('span');
    restoreLab.textContent = t('settings.restore');
    restoreWrap.appendChild(restoreLab);

    // T9/T10 (0.6.0): follow_cwd — default ON, so `!== false` keeps old
    // settings files (key absent) enabled; restore_tabs uses `!!` because
    // ITS default is false.
    const followWrap = document.createElement('label');
    followWrap.className = 'form-field form-field-check';
    const followCb = document.createElement('input');
    followCb.type = 'checkbox';
    followCb.id = 'settings-field-follow_cwd';
    followCb.checked = s.follow_cwd !== false;
    followWrap.appendChild(followCb);
    const followLab = document.createElement('span');
    followLab.textContent = t('settings.followCwd');
    followWrap.appendChild(followLab);
    const followHint = document.createElement('span');
    followHint.className = 'field-hint';
    followHint.textContent = t('settings.followCwdHint');
    followWrap.appendChild(followHint);

    // T1: language — '' = follow system (None), 'pl'/'en' explicit.
    const langSel = document.createElement('select');
    langSel.id = 'settings-field-language';
    for (const [v, key] of [['', 'lang.system'], ['pl', 'lang.pl'], ['en', 'lang.en']]) {
      const o = document.createElement('option');
      o.value = v;
      o.textContent = t(key);
      if ((s.language || '') === v) o.selected = true;
      langSel.appendChild(o);
    }

    // 2026-12-30: field wrappers per settings key, placed into panels below
    // in settingsSections() order. The scheme wrapper is a plain div, NOT
    // field(): a <label> would forward clicks on the preview panel to the
    // widget button and reopen the menu (0.4.5 constraint).
    const schemeWrap = document.createElement('div');
    schemeWrap.className = 'form-field';
    const schemeLab = document.createElement('span');
    schemeLab.textContent = t('settings.scheme');
    schemeWrap.appendChild(schemeLab);
    schemeWrap.appendChild(schemeW.el);

    const wraps = {
      theme: field(t('settings.theme'), themeSel),
      color_scheme: schemeWrap,
      font_size: field(t('settings.fontsize'), fontSize),
      font_family: field(t('settings.fontfamily'), fontFamily),
      panel_font_size: field(t('settings.panelFontSize'), panelFontSize),
      scrollback: field(t('settings.scrollback'), scrollback),
      language: field(t('settings.language'), langSel),
      restore_tabs: restoreWrap,
      follow_cwd: followWrap,
    };
    // Hint under the panel-font field (0.6.2): points at the wheel shortcut.
    wraps.panel_font_size.appendChild(
      Object.assign(document.createElement('span'), {
        className: 'field-hint',
        textContent: t('settings.panelFontSizeHint'),
      })
    );
    // Probe targets: the control inside each wrapper (kind = tag name).
    const probeNodes = {
      theme: themeSel,
      color_scheme: schemeW.el,
      font_size: fontSize,
      font_family: fontFamily,
      panel_font_size: panelFontSize,
      scrollback: scrollback,
      language: langSel,
      restore_tabs: restoreCb,
      follow_cwd: followCb,
    };

    // --- tabs + section panels (declarative; future sections = data only) ---
    const sections = settingsSections();
    const tabbar = document.createElement('div');
    tabbar.className = 'settings-tabs';
    tabbar.setAttribute('role', 'tablist');
    const tabBtns = new Map();
    const panels = new Map();
    for (const sec of sections) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'settings-tab';
      btn.id = `settings-tab-${sec.id}`;
      btn.textContent = t(sec.labelKey);
      btn.setAttribute('role', 'tab');
      btn.setAttribute('aria-selected', 'false');
      btn.addEventListener('click', () => showSection(sec.id));
      tabbar.appendChild(btn);
      tabBtns.set(sec.id, btn);

      const panel = document.createElement('div');
      panel.className = 'settings-section';
      panel.id = `settings-section-${sec.id}`;
      panel.setAttribute('role', 'tabpanel');
      panel.setAttribute('aria-labelledby', btn.id);
      panel.hidden = true;
      for (const slug of sec.fields) panel.appendChild(wraps[slug]);
      form.appendChild(panel);
      panels.set(sec.id, panel);
    }

    const showSection = (id) => {
      for (const sec of sections) {
        const active = sec.id === id;
        panels.get(sec.id).hidden = !active;
        const btn = tabBtns.get(sec.id);
        btn.classList.toggle('active', active);
        btn.setAttribute('aria-selected', String(active));
      }
      // Plan Task 3 step 3: focus the first focusable element of the shown
      // section on every switch (a11y). Done BEFORE the probes so logged
      // rects reflect the post-focus layout (focus can scroll the modal).
      // Hidden panels are display:none, hence out of tab order entirely.
      const first = panels
        .get(id)
        .querySelector('select, input, button, textarea, [tabindex]');
      if (first) first.focus();
      const sec = sections.find((x) => x.id === id);
      _dbg(`settings tab=${id} shown=${sec.fields.join(',')}`);
      for (const slug of sec.fields) {
        const node = probeNodes[slug];
        const r = node.getBoundingClientRect();
        _dbg(
          `rect kind=${node.tagName.toLowerCase()} id=settings-field-${slug} x=${Math.round(r.x)} y=${Math.round(r.y)} w=${Math.round(r.width)} h=${Math.round(r.height)}`
        );
      }
      // 0.4.5/2026-12-30: gate probe for the save button. Re-probed per
      // section switch: the button sits below the panels, so its y moves with
      // the active section — tail -1 must always match the visible layout.
      const srr = save.getBoundingClientRect();
      _dbg(
        `rect kind=button id=settings-save x=${Math.round(srr.x)} y=${Math.round(srr.y)} w=${Math.round(srr.width)} h=${Math.round(srr.height)}`
      );
      // 2026-12-30 (user request): the Apply button sits next to Save in
      // .form-buttons, so its rect moves with the active section too —
      // re-probe per switch, same rule as settings-save above.
      const arr = applyBtn.getBoundingClientRect();
      _dbg(
        `rect kind=button id=settings-apply x=${Math.round(arr.x)} y=${Math.round(arr.y)} w=${Math.round(arr.width)} h=${Math.round(arr.height)}`
      );
      // T11 (0.6.0): the follow gate applies live (modal stays open) and
      // then closes via Cancel — same re-probe-per-switch rule as save/apply
      // (Cancel sits in .form-buttons, so its y moves with the section).
      const cxr = cancel.getBoundingClientRect();
      _dbg(
        `rect kind=button id=settings-cancel x=${Math.round(cxr.x)} y=${Math.round(cxr.y)} w=${Math.round(cxr.width)} h=${Math.round(cxr.height)}`
      );
      // Re-probe tab rects on every switch: the modal is center-aligned and
      // its width follows the active section's content, so switching sections
      // shifts every control horizontally — a rect captured at open goes
      // stale immediately (tabs gate debugging, 2026-12-30). Also note the
      // ordering rule: these gBCR reads must happen AFTER the hidden toggles
      // above — on a freshly inserted subtree the first pre-mutation gBCR
      // reads stale flex metrics (same debugging session).
      for (const s2 of sections) {
        const br = tabBtns.get(s2.id).getBoundingClientRect();
        _dbg(
          `rect kind=button id=settings-tab-${s2.id} x=${Math.round(br.x)} y=${Math.round(br.y)} w=${Math.round(br.width)} h=${Math.round(br.height)}`
        );
      }
    };

    const buttons = document.createElement('div');
    buttons.className = 'form-buttons';
    const cancel = document.createElement('button');
    cancel.type = 'button';
    cancel.id = 'settings-cancel';
    cancel.textContent = t('common.cancel');
    cancel.addEventListener('click', () => overlay.remove());
    // 2026-12-30 (user request): Zastosuj applies the current field values
    // live (caller re-emits 'settings:changed') and KEEPS the modal open;
    // persistence stays with Zapisz (submit -> set_settings -> close).
    const applyBtn = document.createElement('button');
    applyBtn.type = 'button';
    applyBtn.id = 'settings-apply';
    applyBtn.textContent = t('settings.apply');
    applyBtn.addEventListener('click', () => {
      _dbg('settings applied');
      if (opts.onApply) opts.onApply(collect());
    });
    const save = document.createElement('button');
    save.type = 'submit';
    save.id = 'settings-save';
    save.textContent = t('common.save');
    buttons.appendChild(cancel);
    buttons.appendChild(applyBtn);
    buttons.appendChild(save);
    form.appendChild(buttons);

    // Field values as one settings object; shared by Apply (live) and Save
    // (persist + close) so both read the modal identically.
    function collect() {
      return {
        ...s,
        theme: themeSel.value,
        color_scheme: schemeW.value,
        font_size: parseInt(fontSize.value, 10) || 13,
        font_family: fontFamily.value,
        // 0.6.2: clamp again — the number input's min/max are browser hints,
        // hand-edited/programmatic values still land here.
        panel_font_size: clampPanelFontSize(parseInt(panelFontSize.value, 10)),
        scrollback: parseInt(scrollback.value, 10) || 5000,
        restore_tabs: restoreCb.checked,
        follow_cwd: followCb.checked,
        language: langSel.value || null,
      };
    }

    form.addEventListener('submit', async (e) => {
      e.preventDefault();
      // Spread first so fields the modal does not edit (T3 collapsed_groups,
      // future additions) survive the save. Hidden panels keep their values,
      // so saving from any tab persists every field.
      const settings = collect();
      try {
        const saved = await invoke('set_settings', { settings });
        overlay.remove();
        resolve(saved);
      } catch (err) {
        console.error('set_settings failed', err);
      }
    });

    modal.appendChild(tabbar);
    modal.appendChild(form);
    // 0.4.2: version footer (e.g. "Wersja: 0.4.2") under the form.
    if (version) {
      const ver = document.createElement('div');
      ver.className = 'modal-version';
      ver.textContent = `${t('settings.version')}: ${version}`;
      modal.appendChild(ver);
    }
    overlay.appendChild(modal);
    overlay.addEventListener('mousedown', (e) => {
      if (e.target === overlay) overlay.remove();
    });
    document.body.appendChild(overlay);
    _dbg('settings modal opened');
    // Default tab = first section (appearance), so the scheme picker is
    // visible on open (spec: acceptance criterion). showSection focuses the
    // theme select (first focusable element of the section) — no extra
    // themeSel.focus() here (reviewer minor #2, 2026-12-30: the open-time
    // tab-rect loop was redundant, showSection already probes them).
    showSection(sections[0].id);
  });
}