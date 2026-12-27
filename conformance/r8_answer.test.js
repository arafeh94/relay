// `ask` in mode "answer", and the keys that may do nothing else. Port of the main parts of tests/r8_answer.rs.

import assert from 'node:assert/strict';
import { test } from 'node:test';
import { FAKE_RUN, H, addKey, connect, callWith, jsonProvider, runCli } from './harness.js';

const answer = (flags = '') => `[answer]\nrun = [${FAKE_RUN}, "--format", "jsonl", "--stdin-jsonl", "--mode", "answer", "--tools", ""${flags}]\n`;

async function harness(t) {
  const h = await H.start(
    [
      ['safe', jsonProvider('safe', ['--mcp-config', 'agent.json'], answer())],
      ['tooled', jsonProvider('tooled', [], answer(', "--init-tool", "Read"'))],
      ['plain', jsonProvider('plain')],
    ],
    '[route.main]\nchain = ["plain", "safe"]\n',
  );
  t.after(() => h.close());
  return h;
}

const j = (v) => JSON.stringify(v);

test('answer_runs_its_own_command_or_not_at_all', async (t) => {
  const h = await harness(t);
  let { ok, value: v } = await h.call('ask', { prompt: 'ARGS', provider: 'safe', mode: 'answer' });
  assert.ok(ok && v.mode === 'answer', j(v));
  assert.ok(v.answer.includes('"--tools",""') && !v.answer.includes('agent.json'), j(v));
  ({ ok, value: v } = await h.call('ask', { prompt: 'x', provider: 'plain', mode: 'answer' }));
  assert.ok(!ok && v.startsWith('no_answer_mode: plain'), j(v));
  ({ ok, value: v } = await h.call('ask', { prompt: 'x', route: 'main', mode: 'answer' }));
  assert.ok(ok && v.provider === 'safe' && v.mode === 'answer', j(v));
  ({ ok, value: v } = await h.call('ask', { prompt: 'x', provider: 'tooled', mode: 'answer' }));
  assert.ok(!ok && v.error.message.startsWith('not_answer_only'), j(v));
});

test('an_answer_only_key_does_nothing_else', async (t) => {
  const h = await harness(t);
  const key = addKey(h.home, 'my-apps', ['--answer-only']);
  assert.match(runCli(h.home, ['key', 'list']).stdout, /my-apps\t.*answer only/);
  const c = await connect(h.base, key);
  t.after(() => c.close());
  assert.deepEqual((await c.listTools()).tools.map((x) => x.name), ['ask']);
  await assert.rejects(c.callTool({ name: 'run_task', arguments: { prompt: 'x', cwd: h.home, provider: 'safe' } }), /not for this key/);
  let { ok, value: v } = await callWith(c, 'ask', { prompt: 'hi', provider: 'safe' });
  assert.ok(ok && v.mode === 'answer', j(v));
  ({ ok, value: v } = await callWith(c, 'ask', { prompt: 'hi', provider: 'safe', mode: 'auto' }));
  assert.ok(!ok && v.includes('may only ask'), j(v));
  for (const [method, path] of [['GET', '/events'], ['POST', '/admin/restart?force=1']]) {
    const r = await fetch(`${h.base}${path}`, { method, headers: { Authorization: `Bearer ${key}` } });
    assert.equal(r.status, 403, path);
  }
});
