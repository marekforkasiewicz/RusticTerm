// Pure helpers for the SSH extensions section of the session dialog (T7,
// 0.2.0). No DOM, no imports — unit-testable under plain node via
// sessionform.test.mjs. sidebar.js wires these into the form.

/// Parse a "jump host" input: [user@]host[:port].
/// Empty/whitespace-only => null (no jump configured). Throws Error on
/// malformed input so the dialog can surface the message.
export function parseJumpInput(raw) {
  const s = String(raw ?? '').trim();
  if (s === '') return null;
  let user = null;
  let rest = s;
  const at = s.lastIndexOf('@');
  if (at >= 0) {
    user = s.slice(0, at);
    rest = s.slice(at + 1);
    if (user === '') throw new Error('jump: empty user');
    if (user.includes('@')) throw new Error('jump: invalid user');
  }
  const colon = rest.lastIndexOf(':');
  let host = rest;
  let port;
  if (colon >= 0) {
    host = rest.slice(0, colon);
    const pstr = rest.slice(colon + 1);
    if (!/^\d+$/.test(pstr)) throw new Error('jump: invalid port');
    port = parseInt(pstr, 10);
    if (port < 1 || port > 65535) throw new Error('jump: port out of range');
  }
  if (host === '') throw new Error('jump: empty host');
  if (/\s/.test(host)) throw new Error('jump: invalid host');
  const out = { host };
  if (port !== undefined) out.port = port;
  if (user !== null) out.user = user;
  return out;
}

/// Format a JumpSpec (or null/undefined) back into the input field form.
/// The default port (22) is omitted to keep the field tidy.
export function formatJumpSpec(jump) {
  if (!jump) return '';
  let s = jump.host || '';
  if (jump.user) s = `${jump.user}@${s}`;
  if (jump.port !== undefined && jump.port !== null && jump.port !== 22) s += `:${jump.port}`;
  return s;
}

/// Build a Forward object from a form row { kind, bindPort, destHost,
/// destPort } (values are strings from inputs). dynamic ignores dest fields.
export function forwardFromRow(row) {
  const kind = row.kind;
  const bstr = String(row.bindPort ?? '').trim();
  if (!/^\d+$/.test(bstr)) throw new Error('forward: invalid bind port');
  const bind_port = parseInt(bstr, 10);
  if (bind_port < 1 || bind_port > 65535) throw new Error('forward: bind port out of range');
  if (kind === 'dynamic') return { kind: 'dynamic', bind_port };
  const destHost = String(row.destHost ?? '').trim();
  const dstr = String(row.destPort ?? '').trim();
  if (destHost === '') throw new Error('forward: destination host required');
  if (!/^\d+$/.test(dstr)) throw new Error('forward: invalid destination port');
  const dest_port = parseInt(dstr, 10);
  if (dest_port < 1 || dest_port > 65535) throw new Error('forward: destination port out of range');
  return { kind, bind_port, dest_host: destHost, dest_port };
}

/// Inverse of forwardFromRow for prefilling rows when editing a session.
export function rowFromForward(f) {
  if (f.kind === 'dynamic') {
    return { kind: 'dynamic', bindPort: String(f.bind_port), destHost: '', destPort: '' };
  }
  return {
    kind: f.kind,
    bindPort: String(f.bind_port),
    destHost: f.dest_host ?? '',
    destPort: String(f.dest_port ?? ''),
  };
}