// 0.6.2: the pure decision behind the SFTP panel's cwd-follow (Marek bug
// report 2027-01-01: EVERY term:cwd report yanked the panel back to the
// shell's cwd — `ls`/Enter prompts cleared the selection and moved the panel
// out of whatever directory the user had opened). Node-tested in
// cwd-follow.test.mjs; app.js owns the state (per-terminal reference + the
// user-nav flag) and applies the verdict. This module is pure on purpose:
// no DOM, no imports, one decision per call.
//
// Inputs (paths in panel space unless noted):
//   reportedPath  — the dir the shell just reported (OSC 7 via a Cwd chunk)
//   lastCwd       — the last report handled for THIS pane's terminal, or null
//                   when there is none yet (fresh connect or reconnect: the
//                   caller keys its reference by pane id and resets it whenever
//                   an incoming report carries a new terminalId)
//   userNav       — the user navigated the panel themselves (folder dblclick /
//                   breadcrumb click); survives reconnects on purpose
//   displayedPath — the dir the panel currently shows (null = login dir ~)
//   hasSelection — the user has a row selected in the shown dir (login-dir
//                  guard below; false/undefined when nothing is selected)
//   followEnabled — the follow_cwd setting (default ON)
//   focused       — the reporting pane is the focused one
//
// Output: { navigate, lastCwd } — lastCwd is the NEW reference to store
// (normalised); it only advances when the report was processed, never while
// follow is disabled or the pane is in the background.
export function decideCwdFollow(inp) {
  const o = inp || {};
  const rep = norm(o.reportedPath);
  const last = norm(o.lastCwd);
  const shown = norm(o.displayedPath);
  // Point 4: a disabled follow or a background pane changes NOTHING, the
  // reference included; the first real difference after re-enabling still
  // moves the panel (the reference stayed where it was).
  if (o.followEnabled === false || o.focused === false)
    return { navigate: false, lastCwd: last };
  // Point 1: an identical report (`ls`, Enter, prompt spam) never moves the
  // panel — even when the user navigated elsewhere meanwhile.
  if (last !== null && rep === last) return { navigate: false, lastCwd: last };
  // Point 3: a dir the panel ALREADY shows must not reload (a refresh would
  // clear the selection); the reference still advances to it.
  if (shown !== null && shown === rep) return { navigate: false, lastCwd: rep };
  // Point 2b (2027-01-01 in-review addition): shown === null means the panel
  // sits in the LOGIN directory, whose real path the frontend cannot know
  // (SFTP lists "."; the backend never resolves it), so a first report for a
  // different-looking path CANNOT be compared. Reloading the same content
  // would clear the user's selection — with something selected, treat the
  // report as "already shown": no navigate, reference still advances. (With
  // nothing selected the plain first-report rule below applies.)
  if (last === null && shown === null && o.hasSelection === true)
    return { navigate: false, lastCwd: rep };
  // Point 2: the FIRST report (no reference yet — connect or reconnect) is
  // the reference point: move only when the user has NOT navigated yet and
  // the dir differs from the shown one (shown null = login dir, differs).
  if (last === null) return { navigate: o.userNav !== true, lastCwd: rep };
  // Point 5: a REAL change wins over prior user navigation.
  return { navigate: true, lastCwd: rep };
}

/// Trailing-slash normalisation, same contract as sftp.js cwdToPanelPath
/// ('/x/' === '/x'; '' maps to '/'); null/undefined stay null so a missing
/// reference (lastCwd) and a login-dir panel (displayedPath) are distinct.
function norm(p) {
  if (p === null || p === undefined) return null;
  if (typeof p !== 'string') return null;
  let s = p;
  while (s.length > 1 && s.endsWith('/')) s = s.slice(0, -1);
  return s === '' ? '/' : s;
}