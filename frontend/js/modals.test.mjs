// Node-runnable asserts for the shared modal helpers' PURE parts (T3, 0.6.0).
// Run: node frontend/js/modals.test.mjs
// (The DOM focus-trap is gate-proven, not unit-tested — house pattern.)
import assert from 'node:assert/strict';
import { validateEntryName } from './sftp.js';

// Rejections: empty / whitespace-only / "." / ".." / any path separator.
const bad = ['', '   ', '.', '..', 'a/b', 'dir/', '/abs', 'x/y', 'a//b'];
for (const name of bad) {
  const r = validateEntryName(name);
  assert.strictEqual(r.ok, false, `must reject ${JSON.stringify(name)}`);
  assert.ok(
    typeof r.reason === 'string' && r.reason.length > 0,
    `rejection of ${JSON.stringify(name)} must carry a reason`
  );
}
// Non-strings behave like empty.
assert.strictEqual(validateEntryName(null).ok, false);
assert.strictEqual(validateEntryName(undefined).ok, false);

// Accepts: plain names, trimmed whitespace, POSIX-legal oddities.
assert.strictEqual(validateEntryName('ok.txt').ok, true);
assert.strictEqual(validateEntryName('  spaced  ').ok, true);
assert.strictEqual(validateEntryName('  spaced  ').name, 'spaced', 'accepted name is trimmed');
assert.strictEqual(validateEntryName('..hidden').ok, true, '".." prefix is a legal name');
assert.strictEqual(validateEntryName('a\\b').ok, true, 'backslash is legal on POSIX');
assert.strictEqual(validateEntryName('закат.txt').ok, true, 'non-ascii names are legal');

console.log('modals.test.mjs: all assertions passed');