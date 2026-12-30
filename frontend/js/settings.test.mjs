// Node-runnable asserts for the font-family field logic (visual system T6,
// plan docs/superpowers/plans/2026-12-30-visual-system.md).
// Run: node frontend/js/settings.test.mjs
import assert from 'node:assert/strict';
import { FONT_OPTIONS, normalizeFontStack, matchFontOption } from './settings.js';

// 1. FONT_OPTIONS: system first (empty stack), then named stacks, generic last.
assert.equal(FONT_OPTIONS.length, 4);
assert.equal(FONT_OPTIONS[0].stack, '', 'system option carries the empty stack');
assert.equal(FONT_OPTIONS.at(-1).stack, 'monospace');
for (const o of FONT_OPTIONS) {
  assert.match(o.key, /^settings\.fontfamily\./, `${o.stack || 'system'}: i18n key shape`);
}

// 2. normalizeFontStack: quotes, whitespace and case are noise for matching.
assert.equal(normalizeFontStack("'DejaVu Sans Mono',monospace"), 'dejavusansmono,monospace');
assert.equal(normalizeFontStack('DejaVu Sans Mono, monospace'), 'dejavusansmono,monospace');
assert.equal(normalizeFontStack(undefined), '');
assert.equal(normalizeFontStack(null), '');

// 3. matchFontOption: stored value maps onto the friendly option index, -1
//    when unknown (legacy/hand-edited stacks keep the editable text input).
assert.equal(matchFontOption(''), 0, 'empty/absent -> System');
assert.equal(matchFontOption(undefined), 0, 'undefined -> System');
assert.equal(matchFontOption("'DejaVu Sans Mono',monospace"), 1, 'legacy quoted DejaVu -> dejavu');
assert.equal(matchFontOption('DejaVu Sans Mono, monospace'), 1, 'exact friendly stack -> dejavu');
assert.equal(
  matchFontOption("'Cascadia Mono','Consolas','DejaVu Sans Mono',monospace"),
  2,
  'terminal.js default stack -> cascadia'
);
assert.equal(
  matchFontOption('Cascadia Mono, Consolas, DejaVu Sans Mono, monospace'),
  2,
  'friendly cascadia stack self-match'
);
assert.equal(matchFontOption('monospace'), 3, 'generic monospace');
assert.equal(matchFontOption("'Weird Font', monospace"), -1, 'unknown stack -> fallback');
assert.equal(matchFontOption("'Courier New', monospace"), -1, 'another unknown stack');

// 4. Round-trip: every option's own stack matches its own index (the select
//    must never fall back to the text input for its own values).
for (let i = 0; i < FONT_OPTIONS.length; i++) {
  assert.equal(matchFontOption(FONT_OPTIONS[i].stack), i, `option ${i} self-match`);
}

console.log('settings: all asserts passed');
