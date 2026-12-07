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

// Not in the Rust suite: when the client closes stdin, `relay stdio` exits on its
// own with code 0 and nothing on stderr (the Node runtime used to die there with
// a libuv assertion, which MCP clients log as a server crash).
test('shim_exits_cleanly_when_the_client_closes', async (t) => {
  const h = await H.start([], '');
  const shim = spawnRelay(h.home, ['stdio'], { stdio: ['pipe', 'pipe', 'pipe'] });
  t.after(async () => {
    await kill(shim);
    await h.close();
  });
  let stderr = '';
  shim.stderr.on('data', (d) => (stderr += d));
  const replies = readline.createInterface({ input: shim.stdout });
  const got = new Promise((resolve) => replies.on('line', (l) => l.includes('"id":2') && resolve(l)));
  const send = (v) => shim.stdin.write(`${JSON.stringify(v)}\n`);
  send({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 't', version: '1' } } });
  send({ jsonrpc: '2.0', method: 'notifications/initialized' });
  send({ jsonrpc: '2.0', id: 2, method: 'tools/call', params: { name: 'whoami', arguments: {} } });
  assert.ok((await got).includes('stdio'));
  shim.stdin.end();
  const done = await Promise.race([shim.exited, new Promise((r) => setTimeout(() => r(null), 10_000))]);
  assert.ok(done, 'relay stdio still running 10 s after stdin closed');
  assert.equal(done.code, 0, `exit code ${done.code}, stderr: ${stderr}`);
  assert.equal(stderr.trim(), '');
});
