// Pure resize helpers for RdpPane: payload building (integer scale from the
// device pixel ratio) and trailing-edge coalescing so split drags do not flood
// the IPC channel. No Tauri imports — unit-testable under node:test.

/// Build the resize JSON payload. Dims clamp to >= 1 integers; scale is the
/// device pixel ratio rounded to an integer, minimum 1.
export function buildResizePayload(width, height, devicePixelRatio) {
  return {
    kind: 'resize',
    width: Math.max(1, Math.trunc(width) || 1),
    height: Math.max(1, Math.trunc(height) || 1),
    scale: Math.max(1, Math.round(devicePixelRatio || 1)),
  };
}

/// Trailing-edge throttle: reset the timer on every call; invoke once with the
/// last arguments after `delayMs` of quiet. At most one call per quiet period.
export function throttleTrailing(fn, delayMs) {
  let timer = null;
  let lastArgs = null;
  return (...args) => {
    lastArgs = args;
    if (timer !== null) clearTimeout(timer);
    timer = setTimeout(() => {
      timer = null;
      fn(...lastArgs);
    }, delayMs);
  };
}