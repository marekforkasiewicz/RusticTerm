// Node tests for the 0.6.2 resizable-panel pure logic (Marek 2027-01-01:
// panel text too small at 2560x1440 / 125% laptop; panel not resizable).
// Run: node frontend/js/panel-size.test.mjs
import assert from 'node:assert';
import {
  DEFAULTS,
  clampSftpWidth,
  clampSidebarWidth,
  clampPanelFontSize,
  stepWidth,
  panelMetaShown,
} from './panel-size.js';

// --- Defaults: 0.6.2 — panel 300 px (Claude review 1: the name has priority
// over the row meta, the 0.6.1 240 px left no room), sidebar 220 px, 14 px --
assert.strictEqual(DEFAULTS.sftpWidth, 300);
assert.strictEqual(DEFAULTS.sidebarWidth, 220);
assert.strictEqual(DEFAULTS.panelFontSize, 14);
assert.strictEqual(DEFAULTS.sftpMin, 220);
assert.strictEqual(DEFAULTS.sidebarMin, 160);
assert.strictEqual(DEFAULTS.panelFontMin, 11);
assert.strictEqual(DEFAULTS.panelFontMax, 24);
assert.strictEqual(DEFAULTS.terminalMin, 300);

// --- SFTP panel width: floor 220, ceiling = min(60% of window, window -
// terminalMin - sidebar - handles). The terminal-min ceiling binds on small
// windows, the 60% ceiling on wide ones. -------------------------------------
// 1280 px window, 220 px sidebar, two 1 px separator lines (Marek review 2:
// the visible line is 1 px, the grab zone is an overlay): 60% = 768; terminal
// ceiling = 1280 - 300 - 220 - 2 = 758 -> the terminal rule binds.
assert.strictEqual(clampSftpWidth(900, { winW: 1280, sidebarW: 220 }), 758);
assert.strictEqual(clampSftpWidth(500, { winW: 1280, sidebarW: 220 }), 500, 'in-range value passes through');
assert.strictEqual(clampSftpWidth(100, { winW: 1280, sidebarW: 220 }), 220, 'floor clamps');
// 2560 px window: 60% = 1536; terminal ceiling = 2560 - 300 - 220 - 2 = 2038
// -> the 60% rule binds.
assert.strictEqual(clampSftpWidth(2000, { winW: 2560, sidebarW: 220 }), 1536);
// Tiny window: the floor wins even though it breaks the terminal minimum —
// the user explicitly dragged there; the layout squeezes the terminal, the
// stored value is kept (clamped display only, per the spec).
assert.strictEqual(clampSftpWidth(50, { winW: 400, sidebarW: 160 }), 220);
// Garbage input falls back to the floor, never NaN.
assert.strictEqual(clampSftpWidth(NaN, { winW: 1280, sidebarW: 220 }), 220);
assert.strictEqual(clampSftpWidth('abc', { winW: 1280, sidebarW: 220 }), 220);
// Result is always an integer (CSS px).
assert.strictEqual(Number.isInteger(clampSftpWidth(333.7, { winW: 1280, sidebarW: 220 })), true);

// --- Sidebar width: floor 160, ceiling 40% of the window. ------------------
assert.strictEqual(clampSidebarWidth(300, { winW: 1280 }), 300);
assert.strictEqual(clampSidebarWidth(900, { winW: 1280 }), 512, '40% of 1280 = 512');
assert.strictEqual(clampSidebarWidth(100, { winW: 1280 }), 160);
assert.strictEqual(clampSidebarWidth(1100, { winW: 2560 }), 1024, '40% of 2560 = 1024');
assert.strictEqual(clampSidebarWidth(NaN, { winW: 1280 }), 160);

// --- Panel font size: 11..24, integer, default 14. -------------------------
assert.strictEqual(clampPanelFontSize(14), 14);
assert.strictEqual(clampPanelFontSize(5), 11, 'floor 11');
assert.strictEqual(clampPanelFontSize(40), 24, 'ceiling 24');
assert.strictEqual(clampPanelFontSize(NaN), 14, 'garbage -> default');
assert.strictEqual(clampPanelFontSize(undefined), 14);
assert.strictEqual(clampPanelFontSize(13.6), 14, 'rounded to integer');

// --- Keyboard step: +/-16 px, clamped the same way as drags. ---------------
assert.strictEqual(stepWidth(240, +1, clampSftpWidth, { winW: 1280, sidebarW: 220 }), 256);
assert.strictEqual(stepWidth(240, -1, clampSftpWidth, { winW: 1280, sidebarW: 220 }), 224);
assert.strictEqual(stepWidth(220, -1, clampSftpWidth, { winW: 1280, sidebarW: 220 }), 220, 'floor holds');
assert.strictEqual(stepWidth(758, +1, clampSftpWidth, { winW: 1280, sidebarW: 220 }), 758, 'ceiling holds');
assert.strictEqual(stepWidth(220, +1, clampSidebarWidth, { winW: 1280 }), 236, 'sidebar step');

// --- Row meta yields to the name (Claude review 1): below 340 px the folder
// date hides, below 260 px even the file size. Hidden meta stays in the row
// title + Properties modal — nothing is lost. --------------------------------
assert.strictEqual(DEFAULTS.metaDateMin, 340);
assert.strictEqual(DEFAULTS.metaSizeMin, 260);
assert.deepStrictEqual(panelMetaShown(300), { date: false, size: true }, '300 px default: date yields, size stays');
assert.deepStrictEqual(panelMetaShown(339), { date: false, size: true });
assert.deepStrictEqual(panelMetaShown(340), { date: true, size: true }, 'date returns at the threshold');
assert.deepStrictEqual(panelMetaShown(260), { date: false, size: true }, 'size threshold');
assert.deepStrictEqual(panelMetaShown(259), { date: false, size: false }, 'tiny panel: all meta hides');
assert.deepStrictEqual(panelMetaShown(0), { date: false, size: false });
assert.deepStrictEqual(panelMetaShown(NaN), { date: false, size: false }, 'garbage hides meta, never NaN');

console.log('panel-size: all assertions passed');
