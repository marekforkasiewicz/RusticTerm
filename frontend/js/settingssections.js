// Declarative model of the settings modal sections (tabs, 2026-12-30).
// Pure data — no DOM. The modal (settings.js) renders one tab + one panel
// per entry, in order; future sections are new entries here, not modal
// rewrites (docs/superpowers/specs/2026-12-30-settings-tabs-design.md).
//
// Field order within a section is the render order. The entries are
// exactly the settings.json keys the modal edits; future sections are new
// entries here, not modal rewrites
// (docs/superpowers/specs/2026-12-30-settings-tabs-design.md).
// settingssections.test.mjs pins that contract.
export function settingsSections() {
  return [
    {
      id: 'appearance',
      labelKey: 'settings.tab.appearance',
      // 0.6.2: panel_font_size ("Panel text size") joins the look-and-feel
      // fields — Marek: file-panel/session-list text must be readable.
      fields: ['theme', 'color_scheme', 'font_size', 'font_family', 'panel_font_size'],
    },
    {
      id: 'general',
      labelKey: 'settings.tab.general',
      fields: ['scrollback', 'language', 'restore_tabs', 'follow_cwd'],
    },
  ];
}