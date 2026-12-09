// R3 integration tests: structured output, attachments, steer, btw, slash,
// handoff, transcripts, sessions, auto-compact, usage (port of tests/r3_sessions.rs).
import { after, test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { cwd, fake, H, jsonProvider, sleep, startTask as start, textProvider, tmpdir } from './common.ts';

const SCHEMA_NATIVE = '[schema]\nargs = ["--json-schema", "{schema_json}"]\nresult = "type=result:structured_output"\n';
const schema = () => ({ type: 'object', properties: { name: { type: 'string' }, ok: { type: 'boolean' } }, required: ['name', 'ok'] });
const J = (v: any) => JSON.stringify(v);

const open: H[] = [];
after(async () => {
  for (const h of open) await h.stop();
});

async function harness(): Promise<H> {
  const extra = `[attach]\nimages = "stdin-jsonl"\nfiles = "inline"\n[slash]\nmode = "prompt"\n[btw]\nargs = ["--resume", "{session}", "--fork"]\n[context]\nwindow = 1000\ncompact = "/compact"\n[usage]\nrun = [${fake()}, "usage"]\nparse = "opencode-stats"\n`;
  const sessGlob = tmpdir('sessions');
  fs.writeFileSync(
    path.join(sessGlob, 's-111.jsonl'),
    `${J({ type: 'mode', sessionId: 's-111' })}\n${J({ type: 'user', cwd: 'C:\\work\\proj', message: { role: 'user', content: 'fix the bug please' } })}\n${J({
      type: 'assistant',
      message: { role: 'assistant', content: [{ type: 'text', text: 'fixed it' }, { type: 'tool_use', name: 'Edit' }] },
    })}\n`,
  );
  const filesSrc = `[sessions]\nsource = "files"\nglob = '${sessGlob.replace(/\\/g, '/')}/*.jsonl'\n[transcript]\nsource = "files"\n`;
  const h = await H.start(
    [
      ['fj', jsonProvider('fj', [], `${extra}${SCHEMA_NATIVE}`)],
      ['plain', jsonProvider('plain', [], '')],
      ['ft', textProvider('ft', [], '')],
      ['hist', jsonProvider('hist', [], filesSrc)],
    ],
    '[route.main]\nchain = ["plain"]\n',
  );
  open.push(h);
  return h;
}

async function result(h: H, id: string): Promise<any> {
  for (let i = 0; i < 100; i++) {
    const [, v] = await h.call('task_result', { task_id: id, wait_s: 30 });
    if (v.state !== 'queued' && v.state !== 'running') return v;
  }
  throw new Error(`task ${id} never finished`);
}

test('structured output: native, prompted and retry', async () => {
  const h = await harness();
  let [ok, v] = await h.call('ask', { prompt: 'SCHEMA_GOOD', provider: 'fj', schema: schema() });
  assert.ok(ok, J(v));
  assert.deepEqual(v.json, { name: 'relay', ok: true });
  [ok, v] = await h.call('ask', { prompt: 'SCHEMA_GOOD', provider: 'plain', schema: schema() });
  assert.ok(ok, J(v));
  assert.equal(v.json.name, 'relay');
  const t = Date.now();
  [ok, v] = await h.call('ask', { prompt: 'SCHEMA_BAD', provider: 'plain', schema: schema() });
  assert.ok(!ok);
  assert.ok(v.error.message.startsWith('schema_invalid after 2 retries'), J(v));
  assert.ok(Date.now() - t < 30_000);
  [ok, v] = await h.call('ask', { prompt: 'x', provider: 'plain', schema: { type: 12 } });
  assert.ok(!ok && v.includes('not a valid JSON Schema'), J(v));

  let id = await start(h, { prompt: 'SCHEMA_BAD', cwd: cwd(), provider: 'plain', schema: schema() });
  v = await result(h, id);
  assert.equal(v.state, 'failed', J(v));
  assert.ok(v.error.includes('schema_invalid'), J(v));
  const [, st] = await h.call('task_status', { task_id: id });
  assert.equal(st.turns, 3, `1 turn + 2 retries: ${J(st)}`);
  id = await start(h, { prompt: 'SCHEMA_GOOD', cwd: cwd(), provider: 'fj', schema: schema() });
  v = await result(h, id);
  assert.equal(v.json.ok, true, J(v));
});

test('attachments: inline and images', async () => {
  const h = await harness();
  const dir = tmpdir('att');
  const txt = path.join(dir, 'notes.txt');
  fs.writeFileSync(txt, 'the secret word is mango');
  const png = path.join(dir, 'pic.png');
  fs.writeFileSync(png, Buffer.from([0x89, 0x50, 0x4e, 0x47, 0, 1, 2, 3]));
  let [ok, v] = await h.call('ask', { prompt: 'read this', provider: 'ft', attachments: [{ path: txt }] });
  assert.ok(ok, J(v));
  assert.ok(v.answer.includes('mango'), J(v));
  [ok, v] = await h.call('ask', { prompt: 'look', provider: 'fj', attachments: [{ path: png }] });
  assert.ok(ok, J(v));
  assert.ok(v.answer.includes('images:1'), J(v));
  [ok, v] = await h.call('ask', { prompt: 'look', provider: 'ft', attachments: [{ path: png }] });
  assert.ok(!ok);
  assert.ok(v.error.message.includes('images are not supported by ft'), J(v));
});

test('steer, btw, slash', async () => {
  const h = await harness();
  const id = await start(h, { prompt: 'WAIT_STEER', cwd: cwd(), provider: 'fj' });
  for (let i = 0; i < 100; i++) {
    const [, st] = await h.call('task_status', { task_id: id });
    if (st.state === 'running') break;
    await sleep(50);
  }
  await sleep(300);
  let [ok, v] = await h.call('steer', { task_id: id, message: 'also add tests' });
  assert.ok(ok, J(v));
  assert.equal(v.delivered, 'now');
  v = await result(h, id);
  assert.ok(v.answer.includes('steered: also add tests'), J(v));

  [, v] = await h.call('steer', { task_id: id, message: 'remember X' });
  assert.equal(v.delivered, 'queued for the next continue_task');
  await h.call('continue_task', { task_id: id, prompt: 'next' });
  v = await result(h, id);
  assert.ok(v.answer.includes('remember X'), J(v));

  [ok, v] = await h.call('btw', { task_id: id, question: 'ARGS' });
  assert.ok(ok, J(v));
  assert.ok(v.answer.includes('--fork') && v.via === 'forked session', J(v));
  const id2 = await start(h, { prompt: 'plain work', cwd: cwd(), provider: 'plain' });
  await result(h, id2);
  [ok, v] = await h.call('btw', { task_id: id2, question: 'what happened?' });
  assert.ok(ok, J(v));
  assert.ok(v.answer.includes('Another agent is working on this task'), J(v));

  [ok, v] = await h.call('slash', { task_id: id, command: '/compact' });
  assert.ok(ok, J(v));
  v = await result(h, id);
  assert.equal(v.answer, 'echo: /compact', J(v));
  [ok] = await h.call('slash', { task_id: id2, command: '/compact' });
  assert.ok(!ok, 'plain has no [slash]');
});

test('handoff, transcript, sessions', async () => {
  const h = await harness();
  const dir = cwd();
  const id = await start(h, { prompt: 'EDIT:a.txt build feature', cwd: dir, provider: 'plain' });
  await result(h, id);
  let [ok, t] = await h.call('transcript', { task_id: id });
  assert.ok(ok);
  assert.ok(t.includes('[user] EDIT:a.txt build feature') && t.includes('[assistant] echo:'), t);

  let v: any;
  [ok, v] = await h.call('handoff', { task_id: id, provider: 'ft', prompt: 'write docs' });
  assert.ok(ok, J(v));
  assert.equal(v.handoff_from, id);
  const nid = v.task_id;
  const r = await result(h, nid);
  assert.ok(r.answer.includes('taking over') && r.answer.includes('a.txt') && r.answer.includes('write docs'), r.answer);
  const [, st] = await h.call('task_status', { task_id: nid });
  assert.equal(st.parent, id);

  let s: any;
  [ok, s] = await h.call('sessions', { provider: 'hist' });
  assert.ok(ok, J(s));
  assert.equal(s[0].id, 's-111');
  assert.equal(s[0].cwd, 'C:\\work\\proj');
  assert.equal(s[0].first_prompt, 'fix the bug please');
  [, s] = await h.call('sessions', { provider: 'hist', cwd: 'c:/work/proj/' });
  assert.equal(s.length, 1, 'cwd filter is case/slash-insensitive');
  [, s] = await h.call('sessions', { provider: 'hist', cwd: 'C:\\other' });
  assert.deepEqual(s, []);
  [ok, t] = await h.call('transcript', { provider: 'hist', session: 's-111', format: 'json' });
  assert.ok(ok, J(t));
  assert.equal(t[1].text, 'fixed it\n[tool: Edit]');
  [ok] = await h.call('sessions', { provider: 'plain' });
  assert.ok(!ok, 'not supported by plain');

  [ok, v] = await h.call('resume_session', { provider: 'hist', session: 's-111', prompt: 'ARGS', cwd: dir, notify: false });
  assert.ok(ok, J(v));
  const rr = await result(h, v.task_id);
  assert.ok(rr.answer.includes('s-111'), J(rr));
});

test('auto-compact and usage', async () => {
  const h = await harness();
  const id = await start(h, { prompt: 'big job', cwd: cwd(), provider: 'fj', auto_compact: true });
  let st: any = {};
  for (let i = 0; i < 200; i++) {
    st = (await h.call('task_status', { task_id: id }))[1];
    if (st.state === 'done' && st.turns === 2) break;
    await sleep(100);
  }
  assert.equal(st.turns, 2, J(st));
  const r = await result(h, id);
  assert.equal(r.answer, 'echo: big job', `result is the real turn, not the compact: ${J(r)}`);
  const [, tr] = await h.call('transcript', { task_id: id });
  assert.ok(tr.includes('/compact'));
  const [ok, u] = await h.call('usage', {});
  assert.ok(ok, J(u));
  const fj = u.providers.find((p: any) => p.provider === 'fj');
  assert.ok(fj.report.rows.some((row: any) => row[0] === 'cost' && row[1] === '$0.25'), J(u));
  assert.ok(u.relay.by_model.some((row: any) => row.provider === 'fj'), J(u));
});
