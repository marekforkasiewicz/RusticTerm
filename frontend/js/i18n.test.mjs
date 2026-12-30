// Node-runnable asserts for the i18n dictionaries (T2, 0.3.0).
// Run: node frontend/js/i18n.test.mjs
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import { dictFor } from './i18n.js';

const en = dictFor('en');
const pl = dictFor('pl');

// 1. Identical key sets — a key added to one language only is a bug.
const enKeys = Object.keys(en).sort();
const plKeys = Object.keys(pl).sort();
assert.deepEqual(
  plKeys,
  enKeys,
  `PL/EN key sets differ — missing in PL: ${enKeys.filter((k) => !plKeys.includes(k))}, missing in EN: ${plKeys.filter((k) => !enKeys.includes(k))}`
);

// 2. No empty or whitespace-only values.
for (const [name, dict] of [
  ['en', en],
  ['pl', pl],
]) {
  for (const [k, v] of Object.entries(dict)) {
    assert.ok(
      typeof v === 'string' && v.trim().length > 0,
      `${name}.${k} is empty or not a string`
    );
  }
}

// 3. Every data-i18n / data-i18n-title / data-i18n-placeholder key used in
// index.html exists in BOTH dictionaries (regex over the file text — no DOM).
const htmlPath = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'index.html');
const html = readFileSync(htmlPath, 'utf8');
const used = new Set();
for (const m of html.matchAll(/data-i18n(?:-title|-placeholder)?="([^"]+)"/g)) {
  used.add(m[1]);
}
assert.ok(used.size > 0, 'no data-i18n keys found in index.html');
for (const k of used) {
  assert.ok(k in en, `index.html key missing in EN dict: ${k}`);
  assert.ok(k in pl, `index.html key missing in PL dict: ${k}`);
}

console.log(`ok — i18n parity: ${enKeys.length} dict keys, ${used.size} html keys verified`);