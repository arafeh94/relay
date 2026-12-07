// Live streaming: `ask` progress notifications and `/events?task=` text.
// Port of tests/r5_stream.rs.

import assert from 'node:assert/strict';
import { test } from 'node:test';
import { H, jsonProvider, readSse, sleep, sseEvents, tmpdir } from './harness.js';

const j = (v) => JSON.stringify(v);
const DRIPPED = 'thinking about it. w0 w1 w2 w3 w4 w5 w6 w7 w8 w9 w10 w11 w12 w13 w14 w15 w16 w17 w18 w19 ';

async function harness(t) {
  const h = await H.start([['fj', jsonProvider('fj')]], '');
  t.after(() => h.close());
  return h;
}

test('ask_streams_progress_only_when_asked', async (t) => {
  const h = await harness(t);
  const got = [];
  // An onprogress handler makes the SDK put a progress token on the call
  // (like rmcp, which puts one on every call): `stream` is the switch.
  const onprogress = (p) => got.push([p.progress, p.message ?? '']);
  const ask = (prompt, stream) =>
    h.client.callTool({ name: 'ask', arguments: { prompt, provider: 'fj', stream } }, undefined, { onprogress, timeout: 120_000 });

  let r = await ask('DRIP:20', true);
  const v = JSON.parse(r.content[0].text);
  assert.equal(v.answer, 'echo: DRIP:20', j(v));
  await sleep(300);

  const text = got.map(([, m]) => m).join('');
  assert.equal(text, DRIPPED, `progress messages join into the streamed text: ${j(got)}`);
  assert.ok(got.length >= 2 && got.length < 21, `grouped, not one per piece: ${got.length} messages`);
  assert.ok(
    got.every((g, i) => i === 0 || got[i - 1][0] < g[0]),
    `progress only goes up: ${j(got)}`,
  );
  assert.equal(Math.trunc(got.at(-1)[0]), DRIPPED.length);

  // Without stream=true: no progress messages (though the call has a token), same answer.
  got.length = 0;
  r = await ask('DRIP:3', false);
  assert.ok(r.content[0].text.includes('echo: DRIP:3'));
  await sleep(300);
  assert.deepEqual(got, []);
});

async function open(h, p) {
  const r = await fetch(`${h.base}${p}`, { headers: { authorization: `Bearer ${h.key}` } });
  assert.ok(r.ok);
  return r;
}

test('task_text_on_events_with_task_filter_only', async (t) => {
  const h = await harness(t);
  const cwd = tmpdir('cwd');
  const other = (await h.call('run_task', { prompt: 'DRIP:5', cwd, provider: 'fj', notify: false })).value.task_id;
  const { ok, value: v } = await h.call('run_task', { prompt: 'HOLD:2 DRIP:20', cwd, provider: 'fj', notify: false });
  assert.ok(ok, j(v));
  const id = v.task_id;
  const [mineResp, plainResp] = [await open(h, `/events?task=${id}`), await open(h, '/events')];

  const done = '"state":"done","summary":"echo: HOLD:2 DRIP:20"';
  const [mine, plain] = await Promise.all([readSse(mineResp, ['w19 ', done]), readSse(plainResp, [done])]);

  const evs = sseEvents(mine);
  assert.ok(
    evs.every(([, e]) => e.task_id === id),
    `only this task: ${mine}`,
  );
  assert.ok(
    evs.some(([e, x]) => e === 'task' && x.state === 'done'),
    mine,
  );
  const text = evs.filter(([e]) => e === 'text').map(([, x]) => x);
  assert.ok(text.length >= 2 && text.length < 21, `grouped: ${text.length} text events`);
  assert.ok(
    text.every((x, i) => i === 0 || text[i - 1].next === x.offset),
    `positions follow on: ${mine}`,
  );

  // The streamed text is exactly that stretch of output.log (offsets are bytes).
  const { value: log } = await h.call('task_log', { task_id: id });
  const bytes = Buffer.from(log.text, 'utf8');
  const [from, to] = [text[0].offset, text.at(-1).next];
  const joined = text.map((x) => x.text).join('');
  assert.equal(bytes.subarray(from, to).toString('utf8'), joined);
  assert.ok(log.text.includes(DRIPPED), log.text);

  // Plain listeners: task notices as before, no text.
  const pevs = sseEvents(plain);
  assert.ok(
    pevs.every(([e]) => e === 'task'),
    plain,
  );
  assert.ok(
    pevs.some(([, x]) => x.task_id === id && x.state === 'done'),
    plain,
  );
  void other;
});
