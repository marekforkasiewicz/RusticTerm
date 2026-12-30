// Node tests for the auto-reconnect scheduler (T5, 0.3.0). Run: node frontend/js/reconnect.test.mjs
import assert from 'node:assert';
import { planDelayMs, MAX_ATTEMPTS, RetrySchedule } from './reconnect.js';

// planDelayMs: exponential backoff capped at 30 s — 1s,2s,4s,8s,16s,30s,30s,…
assert.strictEqual(planDelayMs(0), 1000);
assert.strictEqual(planDelayMs(1), 2000);
assert.strictEqual(planDelayMs(2), 4000);
assert.strictEqual(planDelayMs(3), 8000);
assert.strictEqual(planDelayMs(4), 16000);
assert.strictEqual(planDelayMs(5), 30000); // cap engaged
assert.strictEqual(planDelayMs(6), 30000);
assert.strictEqual(planDelayMs(20), 30000);
assert.strictEqual(MAX_ATTEMPTS, 10);

const tick = () => new Promise((r) => setImmediate(r));

// Exhaustion: every attempt fails -> exactly MAX_ATTEMPTS attempts, delays
// follow planDelayMs, and the schedule stops on its own afterwards.
{
  const delays = [];
  const sleep = async (ms) => {
    delays.push(ms);
  };
  let calls = 0;
  const s = new RetrySchedule({ now: () => 0, sleep });
  await s.start(() => {
    calls += 1;
    return false;
  });
  assert.strictEqual(calls, MAX_ATTEMPTS);
  assert.deepStrictEqual(
    delays,
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9].map((i) => planDelayMs(i))
  );
  assert.strictEqual(s.running, false);
}

// Success stops the loop: third attempt succeeds -> only three attempts.
{
  const delays = [];
  const s = new RetrySchedule({ now: () => 0, sleep: async (ms) => delays.push(ms) });
  let calls = 0;
  await s.start(() => {
    calls += 1;
    return calls >= 3;
  });
  assert.strictEqual(calls, 3);
  assert.strictEqual(s.running, false);
  assert.deepStrictEqual(delays.slice(0, 3), [1000, 2000, 4000]);
}

// stop() prevents further attempts (even mid-sleep the loop breaks).
{
  const gates = [];
  const sleep = () => new Promise((r) => gates.push(r));
  let calls = 0;
  const s = new RetrySchedule({ now: () => 0, sleep });
  const p = s.start(() => {
    calls += 1;
    return false;
  });
  await tick();
  s.stop();
  if (gates.length) gates[0](); // release the in-flight sleep
  await p;
  await tick();
  assert.strictEqual(calls, 0, 'stop() must prevent the first attempt');
  assert.strictEqual(s.running, false);
}

// reset() restores attempt 0 (manual Reconnect restarts the backoff).
{
  const gates = [];
  const sleep = () => new Promise((r) => gates.push(r));
  let calls = 0;
  const s = new RetrySchedule({ now: () => 0, sleep });
  const p = s.start(() => {
    calls += 1;
    return false;
  });
  await tick();
  gates[0](); // attempt 0 runs and fails
  await tick();
  assert.strictEqual(s.attempt, 1);
  s.reset();
  assert.strictEqual(s.attempt, 0);
  assert.strictEqual(s.running, false);
  if (gates[1]) gates[1](); // release the queued sleep; loop must not continue
  await p;
  await tick();
  assert.strictEqual(calls, 1);
  // A fresh start after reset() begins again at 1 s.
  const delays = [];
  const s2 = new RetrySchedule({ now: () => 0, sleep: async (ms) => delays.push(ms) });
  await s2.start(() => true);
  assert.deepStrictEqual(delays, [1000]);
}

console.log('reconnect.test.mjs: all assertions passed');