// Node-runnable asserts for the declarative settings section model (tabs, 2026-12-30).
// Run: node frontend/js/settingssections.test.mjs
import assert from 'node:assert/strict';
import { settingsSections } from './settingssections.js';
import { dictFor } from './i18n.js';

// 1. Shape: two sections, stable ids and order (appearance first — the
//    default tab must show the scheme picker on open).
const sections = settingsSections();
assert.equal(sections.length, 2, `expected 2 sections, got ${sections.length}`);
assert.deepEqual(
  sections.map((s) => s.id),
  ['appearance', 'general']
);
for (const sec of sections) {
  assert.ok(typeof sec.id === 'string' && sec.id.length > 0, 'section id must be a non-empty string');
  assert.ok(typeof sec.labelKey === 'string' && sec.labelKey.length > 0, `section ${sec.id}: labelKey required`);
  assert.ok(Array.isArray(sec.fields) && sec.fields.length > 0, `section ${sec.id}: fields must be a non-empty array`);
}

// 2. Field placement: appearance carries the look-and-feel fields, general
//    the behavioural ones.
assert.deepEqual(sections[0].fields, ['theme', 'color_scheme', 'font_size', 'font_family', 'panel_font_size']);
assert.deepEqual(sections[1].fields, ['scrollback', 'language', 'restore_tabs', 'follow_cwd']);

// 3. The two lists together are exactly the nine settings keys the modal
//    edits — no duplicates, no orphans (a new settings key must be placed
//    explicitly).
const all = [...sections[0].fields, ...sections[1].fields];
const expected = [
  'theme',
  'color_scheme',
  'font_size',
  'font_family',
  'panel_font_size',
  'scrollback',
  'language',
  'restore_tabs',
  'follow_cwd',
];
assert.equal(all.length, expected.length, 'field count must match the settings keys');
assert.deepEqual([...all].sort(), [...expected].sort(), 'field sets must match exactly');
assert.equal(new Set(all).size, all.length, 'duplicate field across sections');

// 4. Every labelKey exists in BOTH dictionaries (i18n parity is enforced
//    globally by i18n.test.mjs; here we pin the keys the tabs render).
for (const lang of ['pl', 'en']) {
  const dict = dictFor(lang);
  for (const sec of sections) {
    assert.ok(
      typeof dict[sec.labelKey] === 'string' && dict[sec.labelKey].trim().length > 0,
      `${lang} dictionary is missing a non-empty value for ${sec.labelKey}`
    );
  }
}

// 5. Fresh arrays per call: mutating one result must not leak into the next
//    (the modal and future callers build DOM from this).
const a = settingsSections();
a[0].fields.push('bogus');
a[0].id = 'mutated';
const b = settingsSections();
assert.deepEqual(b[0].id, 'appearance', 'mutation leaked across calls (shared array)');
assert.ok(!b[0].fields.includes('bogus'), 'mutation leaked into fields array');

console.log('settingssections.test.mjs: OK');