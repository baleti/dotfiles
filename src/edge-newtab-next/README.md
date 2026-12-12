# edge-newtab-next

Tiny MV3 extension for Edge/Chrome: Ctrl+T (and the + button) opens the new tab
right after the current one instead of at the far end. Zero permissions.

Install (no store): `edge://extensions` -> Developer mode -> Load unpacked -> this folder.
Keep the folder in place; the browser loads it from there on every start.

Notes:
- Moving inside `onCreated` does not stick; wait ~150 ms (SETTLE_MS), then `tabs.move`.
- The previous tab is found via `lastAccessed`, so no state or `storage` permission is needed.
- Approach follows https://github.com/timbeach/tabnext (MIT).
- Deployed on Windows at `C:\Users\danielk\edge-newtab-next` (2026-12-12).
