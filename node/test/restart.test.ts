// Tasks survive a Relay restart: a real `relay serve` is killed and started
// again; the running task is reattached, the queued one starts, and cancel
// still works on a reattached task. Also: `relay stdio` reconnects when the
// service forgets its session. (Ports of tests/restart.rs and tests/stdio_shim.rs.)
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { ChildProcess, spawn } from 'node:child_process';
import fs from 'node:fs';
import net from 'node:net';
import path from 'node:path';
import readline from 'node:readline';
import { connect, H, jsonProvider, McpClient, RELAY_JS, sleep, tmpdir } from './common.ts';
import { openApp } from '../dist/app.js';
import { makeTools } from '../dist/cli.js';
import { Db } from '../dist/db.js';
import { pidAlive } from '../dist/host.js';
import { initData } from '../dist/install.js';
import { Paths } from '../dist/paths.js';
import * as server from '../dist/server.js';
import { healthy } from '../dist/shim.js';
import { newKey } from '../dist/util.js';

const J = (v: any) => JSON.stringify(v);

function freePort(): Promise<number> {
  return new Promise((resolve) => {
    const s = net.createServer();
    s.listen(0, '127.0.0.1', () => {
      const p = (s.address() as net.AddressInfo).port;
      s.close(() => resolve(p));
    });
  });
}

function serve(home: string): ChildProcess {
  return spawn(process.execPath, [RELAY_JS, 'serve'], {
    env: { ...process.env, RELAY_HOME: home, RELAY_NODE_SCRIPT: RELAY_JS, RELAY_NO_TOAST: '1' },
    stdio: 'ignore',
    windowsHide: true,
  });
}

async function kill(c: ChildProcess): Promise<void> {
  if (c.exitCode !== null) return;
  const gone = new Promise((r) => c.once('exit', r));
  c.kill();
  await gone;
}

async function waitHealth(base: string): Promise<void> {
  for (let i = 0; i < 100; i++) {
    if (await healthy(base)) return;
    await sleep(100);
  }
  throw new Error('service did not come up');
}

async function status(c: McpClient, id: string): Promise<any> {
  return (await c.call('task_status', { task_id: id }))[1];
}

test('tasks survive a service restart', async () => {
  const home = tmpdir('restart-home');
  const paths = Paths.at(home);
  initData(paths);
  for (const f of fs.readdirSync(paths.providers())) if (f.endsWith('.toml')) fs.rmSync(path.join(paths.providers(), f));
  const port = await freePort();
  fs.writeFileSync(paths.relayToml(), `port = ${port}\nnotify = false\n`);
  fs.writeFileSync(paths.routesToml(), '');
  fs.writeFileSync(path.join(paths.providers(), 'one.toml'), jsonProvider('one', [], '').replace('concurrency = 2', 'concurrency = 1'));
  const key = newKey();
  const db = new Db(paths.db());
  db.addKey('test', key, 'client', null);
  db.close();
  const base = `http://127.0.0.1:${port}`;

  const first = serve(home);
  await waitHealth(base);
  let c = await connect(base, key);
  const cwd = tmpdir('restart-cwd');
  const a = (await c.call('run_task', { prompt: 'HOLD:6 first', cwd, provider: 'one' }))[1].task_id;
  const b = (await c.call('run_task', { prompt: 'second', cwd, provider: 'one' }))[1].task_id;
  for (let i = 0; i < 100; i++) {
    const s = await status(c, a);
    if (s.state === 'running' && typeof s.session === 'string') break;
    await sleep(100);
  }
  assert.equal((await status(c, b)).state, 'queued');

  // Hard kill, like a crash or an update.
  await kill(first);
  await c.close().catch(() => {});
  await sleep(500);

  const second = serve(home);
  await waitHealth(base);
  c = await connect(base, key);
  const [, ra] = await c.call('task_result', { task_id: a, wait_s: 40 });
  assert.equal(ra.state, 'done', `reattached task finishes: ${J(ra)}`);
  assert.equal(ra.answer, 'echo: HOLD:6 first');
  assert.ok(ra.tokens_in > 0, J(ra));
  const [, log] = await c.call('task_log', { task_id: a });
  assert.ok(log.text.includes('reattached'), log.text);
  assert.equal(log.text.split('thinking about it.').length - 1, 1, `old output isn't logged twice: ${log.text}`);
  const [, rb] = await c.call('task_result', { task_id: b, wait_s: 40 });
  assert.equal(rb.state, 'done', `queued task was started again: ${J(rb)}`);
  assert.equal(rb.answer, 'echo: second');

  // Cancel works on a task picked up after a restart.
  const d = (await c.call('run_task', { prompt: 'HOLD:60 long', cwd, provider: 'one' }))[1].task_id;
  for (let i = 0; i < 100; i++) {
    if ((await status(c, d)).state === 'running') break;
    await sleep(100);
  }
  await kill(second);
  await c.close().catch(() => {});
  const third = serve(home);
  try {
    await waitHealth(base);
    c = await connect(base, key);
    for (let i = 0; i < 50; i++) {
      if ((await status(c, d)).state === 'running') break;
      await sleep(100);
    }
    const t = Date.now();
    const [ok, v] = await c.call('cancel', { task_id: d });
    assert.ok(ok, J(v));
    assert.equal((await status(c, d)).state, 'cancelled');
    assert.ok(Date.now() - t < 10_000);
    const hostPid = Number(fs.readFileSync(path.join(paths.taskDir(d), 'turn-1', 'host', 'child.pid'), 'utf8').trim());
    await sleep(500);
    assert.ok(!pidAlive(hostPid), 'the agent was stopped');
    await c.close().catch(() => {});
  } finally {
    await kill(third);
  }
});

test('the stdio shim reconnects after a service restart', async () => {
  const dir = tmpdir('shim');
  const paths = Paths.at(dir);
  initData(paths);
  const port = await freePort();
  fs.writeFileSync(paths.relayToml(), `port = ${port}\n`);
  let app = await openApp(paths);
  const s1 = await server.start(app, port, makeTools(app));

  const child = spawn(process.execPath, [RELAY_JS, 'stdio'], { env: { ...process.env, RELAY_HOME: dir }, stdio: ['pipe', 'pipe', 'ignore'], windowsHide: true });
  const replies: any[] = [];
  const waiters: (() => void)[] = [];
  readline.createInterface({ input: child.stdout! }).on('line', (l) => {
    try {
      replies.push(JSON.parse(l));
    } catch {
      return;
    }
    for (const w of waiters.splice(0)) w();
  });
  const send = (v: any) => child.stdin!.write(`${JSON.stringify(v)}\n`);
  const recv = async (id: number) => {
    const deadline = Date.now() + 20_000;
    for (;;) {
      const i = replies.findIndex((r) => r.id === id);
      if (i >= 0) return replies.splice(i, 1)[0];
      if (Date.now() > deadline) throw new Error(`no reply ${id}`);
      await new Promise<void>((r) => {
        waiters.push(r);
        setTimeout(r, 200);
      });
    }
  };
  let app2: any;
  let s2: any;
  try {
    send({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 't', version: '1' } } });
    assert.equal(typeof (await recv(1)).result, 'object');
    send({ jsonrpc: '2.0', method: 'notifications/initialized' });
    send({ jsonrpc: '2.0', id: 2, method: 'tools/call', params: { name: 'whoami', arguments: {} } });
    let r = await recv(2);
    assert.ok(r.result.content[0].text.includes('stdio'), J(r));

    // Restart the service: every session is gone.
    app.shutdown.cancel();
    await s1.done;
    app.db.close();
    app2 = await openApp(paths);
    s2 = await server.start(app2, port, makeTools(app2));

    send({ jsonrpc: '2.0', id: 3, method: 'tools/call', params: { name: 'whoami', arguments: {} } });
    r = await recv(3);
    assert.equal(r.error, undefined, `should reconnect, got ${J(r)}`);
    assert.ok(r.result.content[0].text.includes('stdio'), J(r));
  } finally {
    child.kill();
    if (app2) {
      app2.shutdown.cancel();
      await s2?.done;
      app2.db.close();
    }
  }
  void H;
});
