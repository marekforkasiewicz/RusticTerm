// Node tests for the pure file-editor helpers (T7, 0.6.0).
// Run: node frontend/js/fileeditor.test.mjs
import assert from 'node:assert';
import { decodeText, encodeText, hasNulPrefix, needsOverwrite } from './fileeditor.js';

// --- hasNulPrefix: binary sniff over the first n bytes (default 8 KiB) ------
{
  // Empty / missing input is not binary.
  assert.strictEqual(hasNulPrefix(new Uint8Array(0)), false);
  assert.strictEqual(hasNulPrefix(undefined), false);
  // Plain text: no NUL anywhere.
  assert.strictEqual(hasNulPrefix(new Uint8Array([0x6c, 0x69, 0x6e, 0x65])), false);
  // NUL at position 0 -> binary.
  assert.strictEqual(hasNulPrefix(new Uint8Array([0x00, 0x41])), true);
}
{
  // Boundary: the window is the FIRST n bytes. A NUL at n-1 is inside the
  // window; a NUL at n is outside and must NOT flip the verdict (the sniff
  // is a prefix test, not a whole-buffer scan).
  const n = 8 * 1024;
  const atEnd = new Uint8Array(n); // all zeros would be true everywhere; fill non-NUL
  atEnd.fill(0x41);
  atEnd[n - 1] = 0x00;
  assert.strictEqual(hasNulPrefix(atEnd), true, 'NUL at n-1 is inside the window');
  const justOutside = new Uint8Array(n + 1);
  justOutside.fill(0x41);
  justOutside[n] = 0x00;
  assert.strictEqual(hasNulPrefix(justOutside), false, 'NUL at n is outside the window');
  // Custom window size.
  assert.strictEqual(hasNulPrefix(new Uint8Array([0x41, 0x00, 0x42]), 1), false);
  assert.strictEqual(hasNulPrefix(new Uint8Array([0x41, 0x00, 0x42]), 2), true);
}

// --- needsOverwrite: the save-time conflict matrix ---------------------------
// Rules (plan T7, N2 fallback chain):
// - same snapshot -> false;
// - mtime differs OR size differs -> true;
// - if EITHER stat lacks mtime -> size-only compare;
// - if BOTH stats lack mtime AND size -> true (always prompt).
{
  const same = { mtime: 1704067200, size: 1024 };
  assert.strictEqual(needsOverwrite(same, { ...same }), false, 'identical stats');
  assert.strictEqual(
    needsOverwrite(same, { mtime: 1704067201, size: 1024 }),
    true,
    'mtime+1'
  );
  assert.strictEqual(needsOverwrite(same, { mtime: 1704067200, size: 1025 }), true, 'size+1');
}
{
  // mtime missing on BOTH sides -> size rule decides.
  const a = { mtime: null, size: 10 };
  assert.strictEqual(needsOverwrite(a, { mtime: null, size: 10 }), false, 'no mtime, same size');
  assert.strictEqual(needsOverwrite(a, { mtime: null, size: 11 }), true, 'no mtime, size differs');
}
{
  // mtime missing on ONE side only -> size rule (the present mtime is ignored).
  assert.strictEqual(
    needsOverwrite({ mtime: 5, size: 10 }, { mtime: null, size: 10 }),
    false,
    'one-side mtime, same size -> size rule says equal'
  );
  assert.strictEqual(
    needsOverwrite({ mtime: 5, size: 10 }, { mtime: 9, size: 10 }),
    true,
    'one-side mtime, size differs'
  );
}
{
  // Both stats carry NEITHER mtime NOR size -> always prompt (N2 fallback).
  assert.strictEqual(needsOverwrite({ mtime: null, size: null }, { mtime: null, size: null }), true);
  // Defensive: undefined fields behave like null; undefined input -> true.
  assert.strictEqual(needsOverwrite({}, {}), true);
  assert.strictEqual(needsOverwrite(undefined, undefined), true);
}

// --- decodeText/encodeText: saving must not change untouched bytes ----------
{
  const u8 = (s) => new TextEncoder().encode(s);
  const roundtrip = (b) => {
    const d = decodeText(b);
    // A textarea hands back LF-only text.
    return encodeText(d.text.replace(/\r\n/g, '\n'), d.crlf);
  };
  for (const s of ['za\u017c\u00f3\u0142\u0107\n', 'a\r\nb\r\n', '\ufeffbom\r\n', '', 'x']) {
    assert.deepStrictEqual(roundtrip(u8(s)), u8(s), JSON.stringify(s));
  }
  // ISO-8859-2 / CP1250 bytes: refused, never decoded lossily.
  assert.strictEqual(decodeText(new Uint8Array([0x7a, 0x61, 0xbf, 0xf3, 0xb3])), null);
}

console.log('fileeditor.test.mjs: all assertions passed');
