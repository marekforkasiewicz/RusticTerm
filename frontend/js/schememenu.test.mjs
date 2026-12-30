// Node-runnable asserts for the scheme menu row builder (0.4.5, plan
// docs/superpowers/plans/2026-12-29-scheme-picker.md, Task 1).
// Run: node frontend/js/schememenu.test.mjs
import assert from 'node:assert/strict';
import { PALETTES } from './terminal.js';
import { schemeMenuRows, normalizeSchemeName, clampMenuPlacement } from './schememenu.js';

const HEX = /^#[0-9a-f]{6}$/i;

// 1. One row per palette, in PALETTES insertion order, never fewer than 17.
const rows = schemeMenuRows();
const keys = Object.keys(PALETTES);
assert.equal(rows.length, keys.length, 'one row per PALETTES key');
assert.ok(rows.length >= 17, `expected >= 17 schemes, got ${rows.length}`);
assert.deepEqual(rows.map((r) => r.name), keys, 'row order follows PALETTES');

// 2. Every row carries bg/fg and exactly 16 valid hex chips.
for (const r of rows) {
  assert.ok(HEX.test(r.bg), `${r.name}: bg must be a hex color, got ${r.bg}`);
  assert.ok(HEX.test(r.fg), `${r.name}: fg must be a hex color, got ${r.fg}`);
  assert.equal(r.chips.length, 16, `${r.name}: expected 16 chips`);
  for (const c of r.chips) {
    assert.ok(HEX.test(c), `${r.name}: bad chip ${c}`);
  }
}

// 3. 'dark' chips are the shipped MobaXterm hexes (regression anchor).
const dark = rows.find((r) => r.name === 'dark');
assert.deepEqual(dark.chips.slice(0, 8), [
  '#6e6e6e', '#e05252', '#45d168', '#b7b744', '#8e6cd8', '#c760c7', '#3cb9cc', '#e9e9e9',
], 'dark base chips unchanged');
assert.deepEqual(
  dark.chips.slice(8),
  [
    PALETTES.dark.brightBlack, PALETTES.dark.brightRed, PALETTES.dark.brightGreen,
    PALETTES.dark.brightYellow, PALETTES.dark.brightBlue, PALETTES.dark.brightMagenta,
    PALETTES.dark.brightCyan, PALETTES.dark.brightWhite,
  ],
  'dark bright chips are the effective bright slots'
);

// 4. Effective bright slots: 3024-night has no bright16, so its chips must
// match the DERIVED brights scheme() computed — not the corrupted catalog.
const night = rows.find((r) => r.name === '3024-night');
assert.deepEqual(
  night.chips.slice(8),
  [
    PALETTES['3024-night'].brightBlack, PALETTES['3024-night'].brightRed,
    PALETTES['3024-night'].brightGreen, PALETTES['3024-night'].brightYellow,
    PALETTES['3024-night'].brightBlue, PALETTES['3024-night'].brightMagenta,
    PALETTES['3024-night'].brightCyan, PALETTES['3024-night'].brightWhite,
  ],
  '3024-night chips use derived bright slots'
);

// 5. Explicit-bright16 schemes keep catalog brights verbatim (dracula).
const dracula = rows.find((r) => r.name === 'dracula');
assert.deepEqual(
  dracula.chips.slice(8),
  [
    PALETTES.dracula.brightBlack, PALETTES.dracula.brightRed, PALETTES.dracula.brightGreen,
    PALETTES.dracula.brightYellow, PALETTES.dracula.brightBlue, PALETTES.dracula.brightMagenta,
    PALETTES.dracula.brightCyan, PALETTES.dracula.brightWhite,
  ],
  'dracula bright chips are catalog values'
);

// 6. normalizeSchemeName: known name passes through, anything else -> 'dark'.
assert.equal(normalizeSchemeName('dracula'), 'dracula');
assert.equal(normalizeSchemeName('3024-night'), '3024-night');
assert.equal(normalizeSchemeName('nope'), 'dark');
assert.equal(normalizeSchemeName(undefined), 'dark');
assert.equal(normalizeSchemeName(''), 'dark');
// Prototype-pollution style keys must not resolve to Object.prototype members.
assert.equal(normalizeSchemeName('toString'), 'dark');
assert.equal(normalizeSchemeName('constructor'), 'dark');

// 7. clampMenuPlacement (visual system T5, 2026-12-30): the fixed-position
// scheme menu must stay inside the viewport with an 8px margin. Pure math,
// consumed by openMenu() — placement only, rows/scroll/keyboard untouched.
{
  const box = { left: 100, top: 100, width: 320, height: 300 };
  // Already inside a 1280x800 viewport -> untouched.
  assert.deepEqual(clampMenuPlacement(box, 1280, 800), box);
  // Button near the right edge: panel shifted left so right edge = vw-8.
  const r = clampMenuPlacement({ left: 1000, top: 400, width: 320, height: 300 }, 1280, 800);
  assert.equal(r.left, 1280 - 8 - 320, 'right edge clamped to vw-margin');
  assert.equal(r.top, 400, 'top untouched');
  // Button near the bottom edge: panel shifted up so bottom edge = vh-8.
  const b = clampMenuPlacement({ left: 100, top: 700, width: 320, height: 300 }, 1280, 800);
  assert.equal(b.top, 800 - 8 - 300, 'bottom edge clamped to vh-margin');
  // Left/top edges never go below the margin.
  const t = clampMenuPlacement({ left: 2, top: 3, width: 320, height: 300 }, 1280, 800);
  assert.equal(t.left, 8);
  assert.equal(t.top, 8);
  // Viewport narrower than the panel: width shrinks to vw-2*margin, left=margin.
  const n = clampMenuPlacement({ left: 0, top: 0, width: 320, height: 300 }, 300, 800);
  assert.equal(n.width, 300 - 16, 'width shrunk to vw-2*margin');
  assert.equal(n.left, 8);
  // Custom margin honored (1200+100 > 1280-16 -> shifted to 1280-16-100).
  const m = clampMenuPlacement({ left: 1200, top: 0, width: 100, height: 50 }, 1280, 800, 16);
  assert.equal(m.left, 1280 - 16 - 100);
}

console.log('schememenu: all asserts passed');