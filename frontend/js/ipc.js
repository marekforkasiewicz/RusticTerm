// IPC helpers over the vendored Tauri API. No bundler: plain ESM.
import { invoke as _invoke, Channel } from '../vendor/tauri/core.js';
import { listen } from '../vendor/tauri/event.js';

export const invoke = (cmd, args) => _invoke(cmd, args);

/// Wrap vendored `listen`: returns an unlisten function.
export function listenEvent(name, cb) {
  return listen(name, cb);
}

/// Build a Tauri Channel wired to `onChunk(chunk)`.
export function makeChannel(onChunk) {
  const ch = new Channel();
  ch.onmessage = onChunk;
  return ch;
}

/// base64 -> Uint8Array (for terminal input we encode, backend decodes).
export function encodeB64(bytes) {
  let bin = '';
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    bin += String.fromCharCode.apply(null, bytes.subarray(i, i + chunk));
  }
  return btoa(bin);
}

/// base64 -> Uint8Array.
export function decodeB64(s) {
  const bin = atob(s);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}