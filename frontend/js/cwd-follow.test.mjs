// Node tests for the 0.6.2 SFTP cwd-follow decision (Marek's bug report,
// 2027-01-01: every term:cwd report yanked the panel back to the shell's
// cwd). Run: node frontend/js/cwd-follow.test.mjs
// The five numbered comments below map 1:1 to the five required behaviours.
import assert from 'node:assert';
import { decideCwdFollow } from './cwd-follow.js';

const base = { userNav: false, displayedPath: null, followEnabled: true, focused: true };

// --- Point 1: `ls`, Enter and other no-cd commands re-report the SAME dir and
// must not move the panel — even when the user navigated elsewhere meanwhile.
{
  // First report while the panel already shows it: reference set, no reload.
  let d = decideCwdFollow({ ...base, reportedPath: '/home/s', lastCwd: null, displayedPath: '/home/s' });
  assert.strictEqual(d.navigate, false, 'first report on already-shown dir must not reload');
  assert.strictEqual(d.lastCwd, '/home/s');
  // User navigated the panel to /elsewhere; shell keeps reporting /home/s.
  d = decideCwdFollow({ ...base, reportedPath: '/home/s', lastCwd: '/home/s', userNav: true, displayedPath: '/elsewhere' });
  assert.strictEqual(d.navigate, false, 'repeated identical report must not drag the panel');
  assert.strictEqual(d.lastCwd, '/home/s', 'reference unchanged on identical report');
  // Trailing slash normalizes to the same report -> still no move.
  d = decideCwdFollow({ ...base, reportedPath: '/home/s/', lastCwd: '/home/s', displayedPath: '/elsewhere' });
  assert.strictEqual(d.navigate, false, 'trailing-slash duplicate must not move the panel');
}

// --- Point 2: the FIRST report (after connect AND after every reconnect, i.e.
// whenever lastCwd is null) is the reference: navigate only when the user has
// NOT navigated yet and the dir differs from the shown one.
{
  // User idle, shown dir differs -> navigate.
  let d = decideCwdFollow({ ...base, reportedPath: '/home/s', lastCwd: null, displayedPath: '/other' });
  assert.strictEqual(d.navigate, true, 'first report must navigate when user idle and dirs differ');
  assert.strictEqual(d.lastCwd, '/home/s');
  // User navigated before the first report arrived -> stay put, reference set.
  d = decideCwdFollow({ ...base, reportedPath: '/home/s', lastCwd: null, userNav: true, displayedPath: '/elsewhere' });
  assert.strictEqual(d.navigate, false, 'first report must not yank a user who navigated already');
  assert.strictEqual(d.lastCwd, '/home/s', 'first report still becomes the reference');
  // Real change, panel already shows the new dir -> no reload (point 3).
  d = decideCwdFollow({ ...base, reportedPath: '/srv', lastCwd: '/home/s', displayedPath: '/srv' });
  assert.strictEqual(d.navigate, false);
  assert.strictEqual(d.lastCwd, '/srv');
  // Reconnect: terminal.js mints a NEW terminalId -> the reference map entry
  // is fresh (lastCwd null again): the first report navigates like a fresh
  // connect (user idle, shown dir differs).
  d = decideCwdFollow({ ...base, reportedPath: '/srv', lastCwd: null, displayedPath: '/home/s' });
  assert.strictEqual(d.navigate, true, 'post-reconnect first report navigates like a fresh connect');
}

// --- Point 3: a report for the directory that is ALREADY shown must not
// reload and must not clear the selection (also on the real-change branch).
{
  // Real change, but the panel already shows it (user opened it first).
  const d = decideCwdFollow({ ...base, reportedPath: '/x', lastCwd: '/y', displayedPath: '/x' });
  assert.strictEqual(d.navigate, false, 'already-shown dir must not reload');
  assert.strictEqual(d.lastCwd, '/x', 'reference still advances on the real change');
}

// --- Point 4: reports while follow_cwd is OFF or the pane is in the background
// change NOTHING, reference included; the first difference after re-enabling
// works again.
{
  let d = decideCwdFollow({ ...base, reportedPath: '/a', lastCwd: '/z', displayedPath: '/z', followEnabled: false });
  assert.strictEqual(d.navigate, false, 'follow OFF must not navigate');
  assert.strictEqual(d.lastCwd, '/z', 'follow OFF must not touch the reference');
  d = decideCwdFollow({ ...base, reportedPath: '/a', lastCwd: '/z', displayedPath: '/z', focused: false });
  assert.strictEqual(d.navigate, false, 'background pane must not navigate');
  assert.strictEqual(d.lastCwd, '/z', 'background pane must not touch the reference');
  // Re-enabled: stale reference, new report -> navigate (first difference).
  d = decideCwdFollow({ ...base, reportedPath: '/a', lastCwd: '/z', displayedPath: '/z' });
  assert.strictEqual(d.navigate, true, 'first difference after re-enable must navigate');
}

// --- Point 5: a REAL cd in the terminal still moves the panel even when the
// user navigated beforehand.
{
  const d = decideCwdFollow({ ...base, reportedPath: '/srv/app', lastCwd: '/home/s', userNav: true, displayedPath: '/elsewhere' });
  assert.strictEqual(d.navigate, true, 'real shell cd must win over prior user navigation');
  assert.strictEqual(d.lastCwd, '/srv/app');
}

// --- Point 2b (review 2027-01-01): the panel sits in the LOGIN directory
// (displayedPath null — the real path is unknowable without a backend
// change) and the FIRST report arrives for an absolute path. Reloading the
// same content would clear the user's selection: with a selection present the
// report must not navigate; without one the plain first-report rule applies.
{
  // User selected a file in the login dir, no navigation -> stay put, the
  // report still becomes the reference.
  let d = decideCwdFollow({ ...base, reportedPath: '/home/rtgate', lastCwd: null, displayedPath: null, hasSelection: true });
  assert.strictEqual(d.navigate, false, 'login-dir first report must not reload over a selection');
  assert.strictEqual(d.lastCwd, '/home/rtgate', 'login-dir first report still becomes the reference');
  // Nothing selected -> the plain first-report rule navigates (dirs differ).
  d = decideCwdFollow({ ...base, reportedPath: '/home/rtgate', lastCwd: null, displayedPath: null, hasSelection: false });
  assert.strictEqual(d.navigate, true, 'login-dir first report navigates when nothing is selected');
  // hasSelection absent (undefined) behaves like false.
  d = decideCwdFollow({ ...base, reportedPath: '/home/rtgate', lastCwd: null, displayedPath: null });
  assert.strictEqual(d.navigate, true, 'missing hasSelection falls back to the plain rule');
  // The guard is FIRST-REPORT only: a real change later still moves the panel
  // even with a selection (the selection belongs to the old dir anyway).
  d = decideCwdFollow({ ...base, reportedPath: '/srv', lastCwd: '/home/rtgate', displayedPath: null, hasSelection: true, userNav: true });
  assert.strictEqual(d.navigate, true, 'login-dir guard must not block a later real change');
  // Known shown dir + selection: point 3 already covers it, guard must not
  // interfere (same verdict either way).
  d = decideCwdFollow({ ...base, reportedPath: '/x', lastCwd: null, displayedPath: '/x', hasSelection: true });
  assert.strictEqual(d.navigate, false, 'already-shown dir stays a no-op with a selection');
}

console.log('cwd-follow: all assertions passed');