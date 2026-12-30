// Auto-reconnect backoff scheduler (T5, 0.3.0). Pure exponential backoff with
// injectable timers so Node tests drive it without real time: the constructor
// takes { now, sleep }; tests pass fakes and assert the delay sequence,
// stop() and reset() semantics.
export function planDelayMs(attempt) {
  return Math.min(1000 * 2 ** attempt, 30000);
}

/// After MAX_ATTEMPTS consecutive failures the schedule exhausts and the pane
/// goes 'down'; the manual Reconnect button always remains and resets it.
export const MAX_ATTEMPTS = 10;

export class RetrySchedule {
  constructor({
    now = () => Date.now(),
    sleep = (ms) => new Promise((r) => setTimeout(r, ms)),
  } = {}) {
    this._now = now;
    this._sleep = sleep;
    this.attempt = 0;
    this.running = false;
    this._onAttempt = null;
    this._promise = null;
  }

  /// Begin (or restart) the schedule — attempt resets to 0. Returns the run
  /// promise so callers/tests can await completion. onAttempt(i) resolving
  /// truthy ends the schedule as a success; falsy (or a throw) schedules the
  /// next attempt after planDelayMs(i).
  start(onAttempt) {
    this._onAttempt = onAttempt;
    this.attempt = 0;
    this.running = true;
    this._promise = this._run();
    return this._promise;
  }

  async _run() {
    while (this.running && this.attempt < MAX_ATTEMPTS) {
      await this._sleep(planDelayMs(this.attempt));
      if (!this.running) break; // stop()/reset() during the wait
      const a = this.attempt++;
      const ok = await Promise.resolve(this._onAttempt(a)).catch(() => false);
      if (ok) break;
    }
    this.running = false;
  }

  stop() {
    this.running = false;
  }

  /// Restore attempt 0 (manual Reconnect restarts the backoff from 1 s).
  reset() {
    this.attempt = 0;
    this.running = false;
  }
}