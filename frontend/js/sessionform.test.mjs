// Node-runnable asserts for the SSH-extension form helpers (T7, 0.2.0).
// Run: node frontend/js/sessionform.test.mjs
import assert from 'node:assert/strict';
import {
  parseJumpInput,
  formatJumpSpec,
  forwardFromRow,
  rowFromForward,
} from './sessionform.js';

let n = 0;
const ok = (label) => {
  n += 1;
  console.log(`ok ${n} - ${label}`);
};

// ---- parseJumpInput -------------------------------------------------------
assert.equal(parseJumpInput(''), null);
assert.equal(parseJumpInput('   '), null);
assert.deepEqual(parseJumpInput('bastion'), { host: 'bastion' });
assert.deepEqual(parseJumpInput('fork@10.0.0.5'), { host: '10.0.0.5', user: 'fork' });
assert.deepEqual(parseJumpInput('fork@10.0.0.5:2222'), {
  host: '10.0.0.5',
  port: 2222,
  user: 'fork',
});
assert.deepEqual(parseJumpInput('gw.example.com:22'), { host: 'gw.example.com', port: 22 });
assert.throws(() => parseJumpInput('host:abc'), /port/);
assert.throws(() => parseJumpInput('host:99999'), /port/);
assert.throws(() => parseJumpInput('host:'), /port/);
assert.throws(() => parseJumpInput('@host'), /user/);
assert.throws(() => parseJumpInput('a@b@c'), /user/);
assert.throws(() => parseJumpInput('host with space'), /host/);
assert.throws(() => parseJumpInput(':22'), /host/);
ok('parseJumpInput accepts + rejects');

// ---- formatJumpSpec -------------------------------------------------------
assert.equal(formatJumpSpec(null), '');
assert.equal(formatJumpSpec(undefined), '');
assert.equal(formatJumpSpec({ host: 'h' }), 'h');
assert.equal(formatJumpSpec({ host: 'h', port: 22 }), 'h'); // default port omitted
assert.equal(formatJumpSpec({ host: 'h', port: 2222 }), 'h:2222');
assert.equal(formatJumpSpec({ host: 'h', port: 2222, user: 'u' }), 'u@h:2222');
assert.equal(formatJumpSpec({ host: 'h', user: 'u' }), 'u@h');
ok('formatJumpSpec round-trips');

// round-trip: parse -> format yields the canonical form. NOTE: an explicit
// ":22" normalises away (format omits the default port), so the round-trip
// list covers inputs that are already canonical.
for (const src of ['bastion', 'fork@10.0.0.5', 'fork@10.0.0.5:2222']) {
  assert.equal(formatJumpSpec(parseJumpInput(src)), src);
}
assert.equal(formatJumpSpec(parseJumpInput('gw.example.com:22')), 'gw.example.com');
ok('parse/format round-trip stable');

// ---- forwardFromRow -------------------------------------------------------
assert.deepEqual(
  forwardFromRow({ kind: 'local', bindPort: '2200', destHost: '10.0.0.9', destPort: '80' }),
  { kind: 'local', bind_port: 2200, dest_host: '10.0.0.9', dest_port: 80 }
);
assert.deepEqual(
  forwardFromRow({ kind: 'remote', bindPort: '9000', destHost: 'h', destPort: '22' }),
  { kind: 'remote', bind_port: 9000, dest_host: 'h', dest_port: 22 }
);
assert.deepEqual(forwardFromRow({ kind: 'dynamic', bindPort: '1080' }), {
  kind: 'dynamic',
  bind_port: 1080,
});
// dynamic ignores stray dest values
assert.deepEqual(forwardFromRow({ kind: 'dynamic', bindPort: '1080', destHost: 'x', destPort: '80' }), {
  kind: 'dynamic',
  bind_port: 1080,
});
assert.throws(() => forwardFromRow({ kind: 'local', bindPort: '', destHost: 'h', destPort: '80' }), /bind/);
assert.throws(() => forwardFromRow({ kind: 'local', bindPort: '0', destHost: 'h', destPort: '80' }), /bind/);
assert.throws(() => forwardFromRow({ kind: 'local', bindPort: '70000', destHost: 'h', destPort: '80' }), /bind/);
assert.throws(() => forwardFromRow({ kind: 'local', bindPort: '2200', destHost: '', destPort: '80' }), /dest/i);
assert.throws(() => forwardFromRow({ kind: 'remote', bindPort: '9000', destHost: 'h', destPort: '' }), /dest/i);
ok('forwardFromRow validates L/R/D rows');

// ---- rowFromForward -------------------------------------------------------
assert.deepEqual(rowFromForward({ kind: 'local', bind_port: 2200, dest_host: 'h', dest_port: 80 }), {
  kind: 'local',
  bindPort: '2200',
  destHost: 'h',
  destPort: '80',
});
assert.deepEqual(rowFromForward({ kind: 'dynamic', bind_port: 1080 }), {
  kind: 'dynamic',
  bindPort: '1080',
  destHost: '',
  destPort: '',
});
// round-trip forward -> row -> forward
for (const f of [
  { kind: 'local', bind_port: 2200, dest_host: 'h', dest_port: 80 },
  { kind: 'remote', bind_port: 9000, dest_host: 'x', dest_port: 22 },
  { kind: 'dynamic', bind_port: 1080 },
]) {
  assert.deepEqual(forwardFromRow(rowFromForward(f)), f);
}
ok('rowFromForward round-trips');

console.log(`PASS ${n} assertions`);