// Pure width/font-size logic for the resizable sidebar + file panel
// (Marek 2027-01-01: panel not resizable by mouse, text too small).
// No DOM, no Tauri imports — unit-testable under node (panel-size.test.mjs).
// The drag handler (app.js) feeds live window measurements in; every result
// is a non-negative integer of CSS pixels.

export const DEFAULTS = {
  sftpWidth: 300, // 0.6.2 default: long names keep priority (Claude review 2027-01-01)
  sidebarWidth: 220, // the 0.6.1/0.6.2 CSS width of #sidebar
  panelFontSize: 14, // Marek: >= 14 px default for panel + session list
  sftpMin: 220,
  sidebarMin: 160,
  panelFontMin: 11,
  panelFontMax: 24,
  terminalMin: 300, // the terminal keeps at least this much width
  handleW: 2, // two 1 px separator lines (Marek review 2: the strip is 1 px,
  // the >= 8 px grab zone is an invisible overlay with no layout footprint)
  sftpMaxFrac: 0.6, // panel: at most 60% of the window
  sidebarMaxFrac: 0.4, // sidebar: at most 40% of the window
  keyStep: 16, // keyboard arrows move 16 px
  // 0.6.2 (Claude review): the row meta (folder date / file size) yields to
  // the NAME. Below these panel widths the meta hides (the data stays in the
  // row title and in the Properties modal). The file size is short enough to
  // survive down to the tiny threshold; the folder date needs more room.
  metaDateMin: 340, // >= this width: folder date visible
  metaSizeMin: 260, // >= this width: file size visible
};

const int = (n) => (Number.isFinite(n) ? Math.max(0, Math.trunc(n)) : 0);

/// Effective width of the file panel: floor 220, ceiling the SMALLER of
/// 60% of the window and (window - terminalMin - sidebar - one handle).
/// NaN/garbage input clamps to the floor (never leaks NaN into styles).
export function clampSftpWidth(w, { winW, sidebarW }) {
  const max = Math.min(
    Math.floor(DEFAULTS.sftpMaxFrac * int(winW)),
    int(winW) - DEFAULTS.terminalMin - int(sidebarW) - DEFAULTS.handleW
  );
  const floor = DEFAULTS.sftpMin;
  const hi = Math.max(floor, max); // tiny windows: floor wins
  return Math.min(hi, Math.max(floor, int(w)));
}

/// Effective width of the session sidebar: floor 160, ceiling 40% of the
/// window. Same NaN rule as clampSftpWidth.
export function clampSidebarWidth(w, { winW }) {
  const max = Math.floor(DEFAULTS.sidebarMaxFrac * int(winW));
  const floor = DEFAULTS.sidebarMin;
  const hi = Math.max(floor, max);
  return Math.min(hi, Math.max(floor, int(w)));
}

/// Panel/session-list text size: integer within 11..24; garbage -> default.
export function clampPanelFontSize(n) {
  if (!Number.isFinite(n)) return DEFAULTS.panelFontSize;
  const v = Math.round(n);
  return Math.min(DEFAULTS.panelFontMax, Math.max(DEFAULTS.panelFontMin, v));
}

/// Keyboard step (+/- keyStep px) with the same clamping as a drag.
/// `clamp` is clampSftpWidth or clampSidebarWidth; `bounds` its arguments.
export function stepWidth(w, dir, clamp, bounds) {
  return clamp(int(w) + dir * DEFAULTS.keyStep, bounds);
}

/// Which row meta stays visible at a given APPLIED panel width (Claude
/// review 2027-01-01): the name has priority — the folder date drops first
/// (< 340 px), the file size only below the tiny threshold (< 260 px).
/// Hidden meta is NOT lost: it stays in the row title + Properties modal.
export function panelMetaShown(width) {
  const w = int(width);
  return {
    date: w >= DEFAULTS.metaDateMin,
    size: w >= DEFAULTS.metaSizeMin,
  };
}
