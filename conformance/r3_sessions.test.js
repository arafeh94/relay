// R3: structured output, attachments, steer, btw, slash, handoff, transcripts,
// sessions, auto-compact, usage. Port of tests/r3_sessions.rs.

import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { test } from 'node:test';
import { FAKE_RUN, H, jsonProvider, sleep, slash, textProvider, tmpdir } from './harness.js';

const SCHEMA_NATIVE = '[schema]\nargs = ["--json-schema", "{schema_json}"]\nresult = "type=result:structured_output"\n';
const schema = () => ({ type: 'object', properties: { name: { type: 'string' }, ok: { type: 'boolean' } }, required: ['name', 'ok'] });
const j = (v) => JSON.stringify(v);

async function harness(t) {
  const extra =
    '[attach]\nimages = "stdin-jsonl"\nfiles = "inline"\n[slash]\nmode = "prompt"\n[btw]\nargs = ["--resume", "{session}", "--fork"]\n' +
    `[context]\nwindow = 1000\ncompact = "/compact"\n[usage]\nrun = [${FAKE_RUN}, "usage"]\nparse = "opencode-stats"\n`;
  const sessGlob = tmpdir('sessions');
  fs.writeFileSync(
    path.join(sessGlob, 's-111.jsonl'),
    [
      j({ type: 'mode', sessionId: 's-111' }),
      j({ type: 'user', cwd: 'C:\\work\\proj', message: { role: 'user', content: 'fix the bug please' } }),
      j({ type: 'assistant', message: { role: 'assistant', content: [{ type: 'text', text: 'fixed it' }, { type: 'tool_use', name: 'Edit' }] } }),
      '',
    ].join('\n'),
  );
  const filesSrc = `[sessions]\nsource = "files"\nglob = '${slash(sessGlob)}/*.jsonl'\n[transcript]\nsource = "files"\n`;
  const h = await H.start(
    [
      ['fj', jsonProvider('fj', [], `${extra}${SCHEMA_NATIVE}`)],
      ['plain', jsonProvider('plain')],
      ['ft', textProvider('ft')],
      ['hist', jsonProvider('hist', [], filesSrc)],
    ],
    '[route.main]\nchain = ["plain"]\n',
  );
  t.after(() => h.close());
  return h;
}

async function start(h, args) {
  const { ok, value: v } = await h.call('run_task', args);
  assert.ok(ok, `run_task: ${j(v)}`);
  return v.task_id;
}

async function result(h, id) {
  for (let i = 0; i < 100; i++) {
    const { value: v } = await h.call('task_result', { task_id: id, wait_s: 30 });
    if (!['queued', 'running'].includes(v?.state)) return v;
  }
  throw new Error(`task ${id} never finished`);
}

const cwd = () => tmpdir('cwd');

test('structured_output_native_prompted_and_retry', async (t) => {
  const h = await harness(t);
  let { ok, value: v } = await h.call('ask', { prompt: 'SCHEMA_GOOD', provider: 'fj', schema: schema() });
  assert.ok(ok, j(v));
  assert.deepEqual(v.json, { name: 'relay', ok: true });
  // Claude Code is told to answer through its tool, not to write the JSON first.
  ({ value: v } = await h.call('ask', { prompt: 'hi', provider: 'fj', schema: { type: 'string' } }));
  assert.ok(v.error.message.includes('schema_invalid'), j(v));
  assert.ok(v.answer.includes('StructuredOutput tool, once'), j(v));
  // no native flag: schema goes in the prompt, answer validated
  ({ ok, value: v } = await h.call('ask', { prompt: 'SCHEMA_GOOD', provider: 'plain', schema: schema() }));
  assert.ok(ok, j(v));
  assert.equal(v.json.name, 'relay');
  const t0 = Date.now();
  ({ ok, value: v } = await h.call('ask', { prompt: 'SCHEMA_BAD', provider: 'plain', schema: schema() }));
  assert.ok(!ok);
  assert.ok(v.error.message.startsWith('schema_invalid after 2 retries'), j(v));
  assert.ok(Date.now() - t0 < 30_000);
  ({ ok, value: v } = await h.call('ask', { prompt: 'x', provider: 'plain', schema: { type: 12 } }));
  assert.ok(!ok && v.includes('not a valid JSON Schema'), j(v));

  // tasks: invalid answers get retried in the session, then fail
  let id = await start(h, { prompt: 'SCHEMA_BAD', cwd: cwd(), provider: 'plain', schema: schema() });
  v = await result(h, id);
  assert.equal(v.state, 'failed', j(v));
  assert.ok(v.error.includes('schema_invalid'), j(v));
  const { value: st } = await h.call('task_status', { task_id: id });
  assert.equal(st.turns, 3, `1 turn + 2 retries: ${j(st)}`);
  id = await start(h, { prompt: 'SCHEMA_GOOD', cwd: cwd(), provider: 'fj', schema: schema() });
  v = await result(h, id);
  assert.equal(v.json.ok, true, j(v));
});

test('attachments_inline_and_images', async (t) => {
  const h = await harness(t);
  const dir = tmpdir('att');
  const txt = path.join(dir, 'notes.txt');
  fs.writeFileSync(txt, 'the secret word is mango');
  const png = path.join(dir, 'pic.png');
  fs.writeFileSync(png, Buffer.from([0x89, 0x50, 0x4e, 0x47, 0, 1, 2, 3]));
  let { ok, value: v } = await h.call('ask', { prompt: 'read this', provider: 'ft', attachments: [{ path: txt }] });
  assert.ok(ok, j(v));
  assert.ok(v.answer.includes('mango'), j(v));
  ({ ok, value: v } = await h.call('ask', { prompt: 'look', provider: 'fj', attachments: [{ path: png }] }));
  assert.ok(ok, j(v));
  assert.ok(v.answer.includes('images:1'), j(v));
  ({ ok, value: v } = await h.call('ask', { prompt: 'look', provider: 'ft', attachments: [{ path: png }] }));
  assert.ok(!ok);
  assert.ok(v.error.message.includes('images are not supported by ft'), j(v));
});

test('steer_btw_slash', async (t) => {
  const h = await harness(t);
  const id = await start(h, { prompt: 'WAIT_STEER', cwd: cwd(), provider: 'fj' });
  for (let i = 0; i < 100; i++) {
    const { value: st } = await h.call('task_status', { task_id: id });
    if (st.state === 'running') break;
    await sleep(50);
  }
  await sleep(300);
  let { ok, value: v } = await h.call('steer', { task_id: id, message: 'also add tests' });
  assert.ok(ok, j(v));
  assert.equal(v.delivered, 'now');
  v = await result(h, id);
  assert.ok(v.answer.includes('steered: also add tests'), j(v));

  // queued steer goes into the next turn
  ({ value: v } = await h.call('steer', { task_id: id, message: 'remember X' }));
  assert.equal(v.delivered, 'queued for the next continue_task');
  await h.call('continue_task', { task_id: id, prompt: 'next' });
  v = await result(h, id);
  assert.ok(v.answer.includes('remember X'), j(v));

  // btw with [btw]: forked session args
  ({ ok, value: v } = await h.call('btw', { task_id: id, question: 'ARGS' }));
  assert.ok(ok, j(v));
  assert.ok(v.answer.includes('--fork') && v.via === 'forked session', j(v));
  // btw without [btw]: fresh ask with the task's output
  const id2 = await start(h, { prompt: 'plain work', cwd: cwd(), provider: 'plain' });
  await result(h, id2);
  ({ ok, value: v } = await h.call('btw', { task_id: id2, question: 'what happened?' }));
  assert.ok(ok, j(v));
  assert.ok(v.answer.includes('Another agent is working on this task'), j(v));

  ({ ok, value: v } = await h.call('slash', { task_id: id, command: '/compact' }));
  assert.ok(ok, j(v));
  v = await result(h, id);
  assert.equal(v.answer, 'echo: /compact', j(v));
  ({ ok } = await h.call('slash', { task_id: id2, command: '/compact' }));
  assert.ok(!ok, 'plain has no [slash]');
});

test('handoff_transcript_sessions', async (t) => {
  const h = await harness(t);
  const dir = cwd();
  const id = await start(h, { prompt: 'EDIT:a.txt build feature', cwd: dir, provider: 'plain' });
  await result(h, id);
  let { ok, value: tr } = await h.call('transcript', { task_id: id });
  assert.ok(ok);
  assert.ok(tr.includes('[user] EDIT:a.txt build feature') && tr.includes('[assistant] echo:'), tr);

  let v;
  ({ ok, value: v } = await h.call('handoff', { task_id: id, provider: 'ft', prompt: 'write docs' }));
  assert.ok(ok, j(v));
  assert.equal(v.handoff_from, id);
  const nid = v.task_id;
  const r = await result(h, nid);
  const a = r.answer;
  assert.ok(a.includes('taking over') && a.includes('a.txt') && a.includes('write docs'), a);
  const { value: st } = await h.call('task_status', { task_id: nid });
  assert.equal(st.parent, id);

  let s;
  ({ ok, value: s } = await h.call('sessions', { provider: 'hist' }));
  assert.ok(ok, j(s));
  assert.equal(s[0].id, 's-111');
  assert.equal(s[0].cwd, 'C:\\work\\proj');
  assert.equal(s[0].first_prompt, 'fix the bug please');
  ({ value: s } = await h.call('sessions', { provider: 'hist', cwd: 'c:/work/proj/' }));
  assert.equal(s.length, 1, 'cwd filter is case/slash-insensitive');
  ({ value: s } = await h.call('sessions', { provider: 'hist', cwd: 'C:\\other' }));
  assert.deepEqual(s, []);
  ({ ok, value: tr } = await h.call('transcript', { provider: 'hist', session: 's-111', format: 'json' }));
  assert.ok(ok, j(tr));
  assert.equal(tr[1].text, 'fixed it\n[tool: Edit]');
  ({ ok } = await h.call('sessions', { provider: 'plain' }));
  assert.ok(!ok, 'not supported by plain');

  // adopt a session as a task
  ({ ok, value: v } = await h.call('resume_session', { provider: 'hist', session: 's-111', prompt: 'ARGS', cwd: dir, notify: false }));
  assert.ok(ok, j(v));
  const rr = await result(h, v.task_id);
  assert.ok(rr.answer.includes('s-111'), j(rr));
});

test('auto_compact_and_usage', async (t) => {
  const h = await harness(t);
  // fj reports 1017 context tokens against a 1000 window: compact runs after the turn
  const id = await start(h, { prompt: 'big job', cwd: cwd(), provider: 'fj', auto_compact: true });
  let st = {};
  for (let i = 0; i < 200; i++) {
    ({ value: st } = await h.call('task_status', { task_id: id }));
    if (st.state === 'done' && st.turns === 2) break;
    await sleep(100);
  }
  assert.equal(st.turns, 2, j(st));
  const r = await result(h, id);
  assert.equal(r.answer, 'echo: big job', `result is the real turn, not the compact: ${j(r)}`);
  const { value: tr } = await h.call('transcript', { task_id: id });
  assert.ok(tr.includes('/compact'));

  const { ok, value: u } = await h.call('usage', {});
  assert.ok(ok, j(u));
  const fj = u.providers.find((p) => p.provider === 'fj');
  assert.ok(fj.report.rows.some((row) => row[0] === 'cost' && row[1] === '$0.25'), j(u));
  assert.ok(u.relay.by_model.some((row) => row.provider === 'fj'), j(u));
});
