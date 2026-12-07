// `relay stdio` keeps working when the service forgets its session (service
// restart or idle expiry): it reconnects and retries. Port of tests/stdio_shim.rs.

import assert from 'node:assert/strict';
import readline from 'node:readline';
import { test } from 'node:test';
import { H, kill, spawnRelay } from './harness.js';

test('shim_reconnects_after_service_restart', async (t) => {
  // `relay serve` writes stdio.key (the shim's key) into the data dir.
  const h = await H.start([], '');
  const shim = spawnRelay(h.home, ['stdio'], { stdio: ['pipe', 'pipe', 'pipe'] });
  t.after(async () => {
    shim.stdin.end();
    await kill(shim);
    await h.close();
  });

  const inbox = [];
  const waiters = [];
  const rl = readline.createInterface({ input: shim.stdout });
  rl.on('line', (line) => {
    let v;
    try {
      v = JSON.parse(line);
    } catch {
      return;
    }
    inbox.push(v);
    for (const w of [...waiters]) w();
  });
  const send = (v) => shim.stdin.write(`${JSON.stringify(v)}\n`);
  const recv = (id, ms = 20_000) =>
    new Promise((resolve, reject) => {
      const check = () => {
        const i = inbox.findIndex((m) => m.id === id);
        if (i >= 0) {
          cleanup();
          resolve(inbox.splice(i, 1)[0]);
        }
      };
      const timer = setTimeout(() => {
        cleanup();
        reject(new Error(`no reply ${id}: ${shim.output}`));
      }, ms);
      const cleanup = () => {
        clearTimeout(timer);
        waiters.splice(waiters.indexOf(check), 1);
      };
      waiters.push(check);
      check();
    });

  send({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 't', version: '1' } } });
  assert.equal(typeof (await recv(1)).result, 'object');
  send({ jsonrpc: '2.0', method: 'notifications/initialized' });
  send({ jsonrpc: '2.0', id: 2, method: 'tools/call', params: { name: 'whoami', arguments: {} } });
  let r = await recv(2);
  assert.ok(r.result.content[0].text.includes('stdio'), JSON.stringify(r));

  // Restart the service: every session is gone.
  await h.client.close();
  await h.stopServe();
  await h.startServe();

  send({ jsonrpc: '2.0', id: 3, method: 'tools/call', params: { name: 'whoami', arguments: {} } });
  r = await recv(3);
  assert.equal(r.error, undefined, `should reconnect, got ${JSON.stringify(r)}`);
  assert.ok(r.result.content[0].text.includes('stdio'), JSON.stringify(r));
});
