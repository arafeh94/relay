// Tasks survive a Relay restart: `relay serve` is killed and started again;
// the running task is reattached, the queued one starts, and cancel still works
// on a reattached task. Port of tests/restart.rs.

import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { test } from 'node:test';
import { H, connect, jsonProvider, pidAlive, sleep, tmpdir } from './harness.js';

const j = (v) => JSON.stringify(v);

test('tasks_survive_a_service_restart', async (t) => {
  // Only our fake provider (the starters' CLIs are kept off PATH).
  const one = jsonProvider('one').replace('concurrency = 2', 'concurrency = 1');
  const h = await H.start([['one', one]], '', { relayToml: 'notify = false\n' });
  t.after(() => h.close());
  const status = async (id) => (await h.call('task_status', { task_id: id })).value;
  /** Hard kill, like a crash or an update, then start again. */
  const crashAndStart = async () => {
    await h.client.close();
    await h.stopServe();
    await sleep(500);
    await h.startServe();
    h.client = await connect(h.base, h.key);
  };

  const cwd = tmpdir('restart-cwd');
  const a = (await h.call('run_task', { prompt: 'HOLD:6 first', cwd, provider: 'one' })).value.task_id;
  const b = (await h.call('run_task', { prompt: 'second', cwd, provider: 'one' })).value.task_id;
  for (let i = 0; i < 100; i++) {
    const s = await status(a);
    if (s.state === 'running' && typeof s.session === 'string') break;
    await sleep(100);
  }
  assert.equal((await status(b)).state, 'queued');

  await crashAndStart();
  const { value: ra } = await h.call('task_result', { task_id: a, wait_s: 40 });
  assert.equal(ra.state, 'done', `reattached task finishes: ${j(ra)}`);
  assert.equal(ra.answer, 'echo: HOLD:6 first');
  assert.ok(ra.tokens_in > 0, j(ra));
  const { value: log } = await h.call('task_log', { task_id: a });
  const text = log.text;
  assert.ok(text.includes('reattached'), text);
  assert.equal(text.split('thinking about it.').length - 1, 1, `old output isn't logged twice: ${text}`);
  const { value: rb } = await h.call('task_result', { task_id: b, wait_s: 40 });
  assert.equal(rb.state, 'done', `queued task was started again: ${j(rb)}`);
  assert.equal(rb.answer, 'echo: second');

  // Cancel works on a task picked up after a restart.
  const d = (await h.call('run_task', { prompt: 'HOLD:60 long', cwd, provider: 'one' })).value.task_id;
  for (let i = 0; i < 100; i++) {
    if ((await status(d)).state === 'running') break;
    await sleep(100);
  }
  await crashAndStart();
  for (let i = 0; i < 50; i++) {
    if ((await status(d)).state === 'running') break;
    await sleep(100);
  }
  const t0 = Date.now();
  const { ok, value: v } = await h.call('cancel', { task_id: d });
  assert.ok(ok, j(v));
  assert.equal((await status(d)).state, 'cancelled');
  assert.ok(Date.now() - t0 < 10_000);
  const pidFile = path.join(h.taskDir(d), 'turn-1', 'host', 'child.pid');
  const agentPid = Number(fs.readFileSync(pidFile, 'utf8').trim());
  await sleep(500);
  assert.ok(!pidAlive(agentPid), 'the agent was stopped');
});
