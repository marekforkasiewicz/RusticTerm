// Node tests for the pure SFTP helpers (T4, 0.3.0). Run: node frontend/js/sftp.test.mjs
import assert from 'node:assert';
import { progressPercent, toggleSelect } from './sftp.js';

// progressPercent: plain ratio, guards, clamping.
assert.strictEqual(progressPercent(0, 100), 0);
assert.strictEqual(progressPercent(50, 100), 50);
assert.strictEqual(progressPercent(100, 100), 100);
assert.strictEqual(progressPercent(33, 99), 33); // rounds
assert.strictEqual(progressPercent(5, 0), 0); // unknown total: no percent
assert.strictEqual(progressPercent(5, -3), 0); // negative total: no percent
assert.strictEqual(progressPercent(150, 100), 100); // clamp over
assert.strictEqual(progressPercent(-5, 100), 0); // clamp under
assert.strictEqual(progressPercent(undefined, 100), 0);

// toggleSelect: plain click REPLACES the selection; additive click TOGGLES.
{
  const sel = new Set();
  toggleSelect(sel, 'a', false);
  assert.deepStrictEqual([...sel], ['a']);
  toggleSelect(sel, 'b', false); // replace, not append
  assert.deepStrictEqual([...sel], ['b']);
}
{
  const sel = new Set(['a']);
  toggleSelect(sel, 'b', true); // additive: grows
  assert.deepStrictEqual([...sel].sort(), ['a', 'b']);
  toggleSelect(sel, 'a', true); // additive: shrinks
  assert.deepStrictEqual([...sel], ['b']);
  toggleSelect(sel, 'b', true); // deselect last -> empty
  assert.strictEqual(sel.size, 0);
}

console.log('sftp.test.mjs: all assertions passed');