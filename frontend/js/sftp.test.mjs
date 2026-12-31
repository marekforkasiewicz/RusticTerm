// Node tests for the pure SFTP helpers (T4, 0.3.0). Run: node frontend/js/sftp.test.mjs
import assert from 'node:assert';
import { progressPercent, toggleSelect, modeFromRwx, rwxFromMode, formatOctal, planFolderUpload, makeDebouncer, cwdToPanelPath } from './sftp.js';

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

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

// T4 (sftp-fileops): mode <-> rwx grid <-> octal helpers.
// Entry.mode carries the RAW st_mode (file-type bits included), so the
// helpers must mask to the permission bits and preserve setuid/setgid/sticky
// through a base mode (the 3x3 grid cannot express them; Apply must not
// silently strip them from e.g. 4755).
{
  // rwxFromMode: known vectors.
  assert.deepStrictEqual(rwxFromMode(0o644), {
    owner: { r: true, w: true, x: false },
    group: { r: true, w: false, x: false },
    other: { r: true, w: false, x: false },
  });
  assert.deepStrictEqual(rwxFromMode(0o755), {
    owner: { r: true, w: true, x: true },
    group: { r: true, w: false, x: true },
    other: { r: true, w: false, x: true },
  });
  assert.deepStrictEqual(rwxFromMode(0o400), {
    owner: { r: true, w: false, x: false },
    group: { r: false, w: false, x: false },
    other: { r: false, w: false, x: false },
  });
  // Raw st_mode of a regular file (0o100644) must not leak into the grid.
  assert.deepStrictEqual(rwxFromMode(0o100644), rwxFromMode(0o644));
  // Special bits do not touch the 9 grid bits.
  assert.deepStrictEqual(rwxFromMode(0o4755), rwxFromMode(0o755));

  // formatOctal: display-only, 4 digits, masked.
  assert.strictEqual(formatOctal(0o644), '0644');
  assert.strictEqual(formatOctal(0o755), '0755');
  assert.strictEqual(formatOctal(0o400), '0400');
  assert.strictEqual(formatOctal(0o777), '0777');
  assert.strictEqual(formatOctal(0o7777), '7777'); // setuid+setgid+sticky
  assert.strictEqual(formatOctal(0o100644), '0644'); // file-type bits masked
  assert.strictEqual(formatOctal(0o104755), '4755');

  // modeFromRwx: grid -> u32.
  const allTrue = { owner: { r: true, w: true, x: true }, group: { r: true, w: true, x: true }, other: { r: true, w: true, x: true } };
  const noneAll = { owner: { r: false, w: false, x: false }, group: { r: false, w: false, x: false }, other: { r: false, w: false, x: false } };
  assert.strictEqual(modeFromRwx(allTrue), 0o777);
  assert.strictEqual(modeFromRwx(noneAll), 0);
  assert.strictEqual(
    modeFromRwx({
      owner: { r: true, w: true, x: false },
      group: { r: true, w: false, x: false },
      other: { r: true, w: false, x: false },
    }),
    0o644
  );
  // Setuid/setgid/sticky passthrough: base mode supplies what the grid cannot.
  assert.strictEqual(modeFromRwx(allTrue, 0o7777), 0o7777);
  assert.strictEqual(modeFromRwx(rwxFromMode(0o4755), 0o4755), 0o4755);
  assert.strictEqual(modeFromRwx(allTrue, 0o100644), 0o777); // file-type bits dropped
  // Editing rwx on a setuid file keeps setuid (grid change only).
  assert.strictEqual(
    modeFromRwx({ owner: { r: true, w: false, x: true }, group: noneAll.group, other: noneAll.other }, 0o4755),
    0o4500
  );

  // Round-trip: mode -> grid -> mode preserves permission + special bits
  // (with base). File-type bits are intentionally DROPPED — chmod must not
  // receive them — so they are asserted separately, not in the round-trip.
  for (const m of [0o644, 0o755, 0o400, 0o777, 0o600, 0o7777, 0o4755]) {
    assert.strictEqual(modeFromRwx(rwxFromMode(m), m), m, `round-trip failed for 0o${m.toString(8)}`);
  }
  assert.strictEqual(modeFromRwx(rwxFromMode(0o100644), 0o100644), 0o644);
  // setuid regular file: st_mode 0o104755 -> grid 0o755 + setuid preserved.
  assert.strictEqual(modeFromRwx(rwxFromMode(0o104755), 0o104755), 0o4755);
}

// T5 (0.6.0): planFolderUpload — the flat descriptor list the webkitGetAsEntry
// walk produces -> the upload plan. Semantics pinned here:
// - one upload per FILE descriptor; relDir = dirname(relativePath) relative to
//   the drop root ('' for root files), name = basename;
// - folderCount = distinct NON-EMPTY relDir values (folders that receive files;
//   grammar-safe for the confirm dialog, mirrors the deleteMany precedent);
// - empty folders (no file anywhere beneath) contribute nothing at all.
{
  // Root-level files only.
  const p = planFolderUpload([
    { relativePath: 'note.txt', name: 'note.txt', isDir: false },
    { relativePath: 'data.bin', name: 'data.bin', isDir: false },
  ]);
  assert.strictEqual(p.fileCount, 2);
  assert.strictEqual(p.folderCount, 0);
  assert.deepStrictEqual(p.uploads, [
    { relDir: '', name: 'note.txt' },
    { relDir: '', name: 'data.bin' },
  ]);
}
{
  // Nested file: walker yields the folder chain AND the file.
  const p = planFolderUpload([
    { relativePath: 'a', name: 'a', isDir: true },
    { relativePath: 'a/b', name: 'b', isDir: true },
    { relativePath: 'a/b/c.txt', name: 'c.txt', isDir: false },
  ]);
  assert.strictEqual(p.fileCount, 1);
  assert.strictEqual(p.folderCount, 1); // distinct non-empty relDir: {a/b}
  assert.deepStrictEqual(p.uploads, [{ relDir: 'a/b', name: 'c.txt' }]);
}
{
  // Empty folder: ignored entirely (no confirm, no upload, no folder count).
  const p = planFolderUpload([{ relativePath: 'e', name: 'e', isDir: true }]);
  assert.strictEqual(p.fileCount, 0);
  assert.strictEqual(p.folderCount, 0);
  assert.deepStrictEqual(p.uploads, []);
}
{
  // Folder-with-only-empty-subfolder: also ignored (nothing beneath it).
  const p = planFolderUpload([
    { relativePath: 'x', name: 'x', isDir: true },
    { relativePath: 'x/e', name: 'e', isDir: true },
  ]);
  assert.strictEqual(p.fileCount, 0);
  assert.strictEqual(p.folderCount, 0);
  assert.deepStrictEqual(p.uploads, []);
}
{
  // Mixed drop: root file + nested tree + empty folder.
  const p = planFolderUpload([
    { relativePath: 'note.txt', name: 'note.txt', isDir: false },
    { relativePath: 'photos', name: 'photos', isDir: true },
    { relativePath: 'photos/2024', name: '2024', isDir: true },
    { relativePath: 'photos/2024/a.jpg', name: 'a.jpg', isDir: false },
    { relativePath: 'photos/2024/b.jpg', name: 'b.jpg', isDir: false },
    { relativePath: 'empty', name: 'empty', isDir: true },
  ]);
  assert.strictEqual(p.fileCount, 3);
  assert.strictEqual(p.folderCount, 1); // {photos/2024}
  assert.deepStrictEqual(p.uploads, [
    { relDir: '', name: 'note.txt' },
    { relDir: 'photos/2024', name: 'a.jpg' },
    { relDir: 'photos/2024', name: 'b.jpg' },
  ]);
}
{
  // Two top-level folders with one file each -> folderCount 2.
  const p = planFolderUpload([
    { relativePath: 'f1', name: 'f1', isDir: true },
    { relativePath: 'f1/1.txt', name: '1.txt', isDir: false },
    { relativePath: 'f2', name: 'f2', isDir: true },
    { relativePath: 'f2/2.txt', name: '2.txt', isDir: false },
  ]);
  assert.strictEqual(p.fileCount, 2);
  assert.strictEqual(p.folderCount, 2);
  assert.deepStrictEqual(p.uploads, [
    { relDir: 'f1', name: '1.txt' },
    { relDir: 'f2', name: '2.txt' },
  ]);
}
{
  // Defensive: undefined/empty input yields the empty plan.
  const p = planFolderUpload(undefined);
  assert.deepStrictEqual(p, { fileCount: 0, folderCount: 0, uploads: [] });
}

// T11 (0.6.0): makeDebouncer — trailing edge only. A burst inside the window
// collapses to ONE call carrying the LAST scheduled callback; a later burst
// fires again; cancel() discards a pending call (and is a no-op when idle).
{
  const calls = [];
  const d = makeDebouncer(20);
  d(() => calls.push('a'));
  d(() => calls.push('b'));
  d(() => calls.push('c'));
  await sleep(80);
  assert.deepStrictEqual(calls, ['c'], 'burst must collapse to the trailing value');
  d(() => calls.push('d'));
  await sleep(80);
  assert.deepStrictEqual(calls, ['c', 'd'], 'a later burst fires again');
  d(() => calls.push('e'));
  d.cancel();
  await sleep(80);
  assert.deepStrictEqual(calls, ['c', 'd'], 'cancel must discard the pending call');
  d.cancel(); // idle: no-op, must not throw
  assert.deepStrictEqual(calls, ['c', 'd']);
}

// T11 (0.6.0): cwdToPanelPath — OSC 7 path to panel path. Absolute kept,
// trailing slashes stripped except root, "" and "/" normalize to "/".
{
  assert.strictEqual(cwdToPanelPath('/home/fork/proj'), '/home/fork/proj');
  assert.strictEqual(cwdToPanelPath('/home/fork/proj/'), '/home/fork/proj');
  assert.strictEqual(cwdToPanelPath('/tmp//'), '/tmp');
  assert.strictEqual(cwdToPanelPath('/'), '/');
  assert.strictEqual(cwdToPanelPath(''), '/');
  assert.strictEqual(cwdToPanelPath('/a/'), '/a');
}

console.log('sftp.test.mjs: all assertions passed');