// CDP driver for the Messenger profile (start with bin/messenger-browser). Usage: node messenger-cdp.mjs read click:X:Y type:TEXT enter wait:MS shot:file.png esc ...
// Slow, human-paced input via Input.dispatch*; no Runtime/Page enable. See the messenger skill.
import fs from 'node:fs';
const port = 9342;
const list = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
const page = list.find(t => t.type === 'page' && t.url.startsWith('https://www.facebook.com/'));
const ws = new WebSocket(page.webSocketDebuggerUrl);
await new Promise(r => ws.addEventListener('open', r));
let id = 0; const pending = new Map();
ws.addEventListener('message', e => { const m = JSON.parse(e.data); pending.get(m.id)?.(m); });
const send = (method, params = {}) => new Promise(res => { const i = ++id; pending.set(i, res); ws.send(JSON.stringify({ id: i, method, params })); });
const sleep = ms => new Promise(r => setTimeout(r, ms));
const jitter = (a, b) => sleep(a + Math.random() * (b - a));
// On a hidden workspace a lone capture hangs until another request arrives, so send two and keep the first reply.
const shot = async f => {
  const cap = () => send('Page.captureScreenshot', { format: 'png', fromSurface: false });
  const first = cap(); await sleep(300);
  const r = await Promise.race([first, cap(), sleep(6000)]);
  if (!r?.result) { console.error('screenshot failed; use read instead'); process.exitCode = 1; return; }
  fs.writeFileSync(f, Buffer.from(r.result.data, 'base64'));
};
const click = async (x, y) => {
  x += Math.random() * 8 - 4; y += Math.random() * 4 - 2;
  await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: x - 40, y: y + 25 }); await jitter(250, 600);
  await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y }); await jitter(250, 500);
  await send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', clickCount: 1, buttons: 1 }); await jitter(60, 140);
  await send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', clickCount: 1, buttons: 0 });
};
// Keep the page behaving as focused while its workspace is hidden.
await send('Emulation.setFocusEmulationEnabled', { enabled: true });
// Print the accessibility tree: role, name and click centre of controls.
const read = async () => {
  const { nodes } = (await send('Accessibility.getFullAXTree')).result;
  const controls = ['button', 'link', 'textbox', 'searchbox', 'combobox', 'row', 'gridcell'];
  for (const n of nodes) {
    const role = n.role?.value, text = n.name?.value?.trim();
    if (n.ignored || !text || !['StaticText', 'heading', ...controls].includes(role)) continue;
    let at = '';
    if (controls.includes(role)) {
      const q = (await send('DOM.getBoxModel', { backendNodeId: n.backendDOMNodeId })).result?.model?.border;
      if (q) at = ` @${Math.round((q[0] + q[4]) / 2)}:${Math.round((q[1] + q[5]) / 2)}`;
    }
    console.log(`${role}${at} ${text}`);
  }
};
const steps = process.argv.slice(2);
for (const s of steps) {
  const [name, a, b] = s.split(':');
  if (name === 'click') await click(+a, +b);
  if (name === 'esc') { await send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 }); await send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 }); }
  if (name === 'type') for (const ch of s.slice(5)) { await send('Input.dispatchKeyEvent', { type: 'char', text: ch, key: ch }); await jitter(150, 400); }
  if (name === 'enter') { await send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, text: '\r' }); await send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 }); }
  if (name === 'read') await read();
  if (name === 'wait') await sleep(+a);
  if (name === 'shot') await shot(s.slice(5));
  await jitter(1500, 2800);
}
console.log('done'); process.exit();
