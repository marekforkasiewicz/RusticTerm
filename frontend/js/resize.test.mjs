// Unit tests for the pure RDP resize helpers (no Tauri imports).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { buildResizePayload, throttleTrailing } from './resize.js';

test('buildResizePayload clamps dims and rounds dpr', () => {
  assert.deepEqual(buildResizePayload(800, 600, 1), {
    kind: 'resize',
    width: 800,
    height: 600,
    scale: 1,
  });
  assert.deepEqual(buildResizePayload(800, 600, 1.5), {
    kind: 'resize',
    width: 800,
    height: 600,
    scale: 2,
  });
  assert.deepEqual(buildResizePayload(800, 600, 1.25), {
    kind: 'resize',
    width: 800,
    height: 600,
    scale: 1,
  });
  assert.deepEqual(buildResizePayload(0, 0, 0), {
    kind: 'resize',
    width: 1,
    height: 1,
    scale: 1,
  });
  assert.deepEqual(buildResizePayload(800.7, 600.2, undefined), {
    kind: 'resize',
    width: 800,
    height: 600,
    scale: 1,
  });
});

test('throttleTrailing coalesces to one trailing call', () => {
  const calls = [];
  const fn = (v) => calls.push(v);
  const throttled = throttleTrailing(fn, 20);
  throttled(1);
  throttled(2);
  throttled(3);
  assert.deepEqual(calls, []); // nothing fires synchronously
  // Wait past the delay, then exactly one call with the LAST args.
  return new Promise((resolve) =>
    setTimeout(() => {
      assert.deepEqual(calls, [3]);
      resolve();
    }, 60),
  );
});