// New tabs land right of the tab you were on. Zero permissions: never reads URLs/titles.
// Approach follows github.com/timbeach/tabnext (MIT): wait for the tab to settle, then move.
const SETTLE_MS = 150, BURST_GAP_MS = 300;
const lastCreated = new Map(); // windowId -> ms

chrome.tabs.onCreated.addListener(tab => {
  const now = Date.now();
  const burst = now - (lastCreated.get(tab.windowId) ?? 0) < BURST_GAP_MS; // session restore etc.
  lastCreated.set(tab.windowId, now);
  if (burst || (tab.groupId ?? -1) > -1) return;

  setTimeout(async () => {
    try {
      const t = await chrome.tabs.get(tab.id);
      if ((t.groupId ?? -1) > -1) return;
      const [active] = await chrome.tabs.query({ active: true, windowId: t.windowId });
      let ref = active && active.id !== t.id ? active : null;
      if (!ref) { // Ctrl+T: new tab is already active, use the previously used tab
        const others = (await chrome.tabs.query({ windowId: t.windowId })).filter(x => x.id !== t.id);
        ref = others.sort((a, b) => (b.lastAccessed ?? 0) - (a.lastAccessed ?? 0))[0];
      }
      if (ref && t.index !== ref.index + 1) await chrome.tabs.move(t.id, { index: ref.index + 1 });
    } catch {} // tab closed or being dragged
  }, SETTLE_MS);
});
