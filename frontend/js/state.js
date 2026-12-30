// Single source of UI truth + tiny event bus.
export const state = {
  tabs: [],          // Tab[]
  activeTabId: null, // string | null
  settings: null,    // Settings | null
  broadcast: false,  // mirror keystrokes to sibling panes of the same tab
};

const listeners = new Map(); // evt -> fn[]

export function on(evt, fn) {
  if (!listeners.has(evt)) listeners.set(evt, []);
  listeners.get(evt).push(fn);
  return () => {
    const arr = listeners.get(evt) || [];
    const i = arr.indexOf(fn);
    if (i >= 0) arr.splice(i, 1);
  };
}

export function emit(evt, payload) {
  const arr = listeners.get(evt);
  if (!arr) return;
  for (const fn of arr.slice()) {
    try {
      fn(payload);
    } catch (e) {
      console.error(`listener for ${evt} threw`, e);
    }
  }
}

// Event names (fixed contract):
//   tab:activated  { tabId }
//   tab:closed     { tabId }
//   pane:selected  { tabId, paneId }
//   settings:changed { settings }