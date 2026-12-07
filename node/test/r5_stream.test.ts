// Live streaming: `ask` progress notifications and `/events?task=` text (port of tests/r5_stream.rs).
import { after, test } from 'node:test';
import assert from 'node:assert/strict';
import { connect, cwd, H, jsonProvider, readUntil, sleep } from './common.ts';
import type { Progress } from './common.ts';

const DRIPPED = 'thinking about it. w0 w1 w2 w3 w4 w5 w6 w7 w8 w9 w10 w11 w12 w13 w14 w15 w16 w17 w18 w19 ';
const J = (v: any) => JSON.stringify(v);

const open: H[] = [];
after(async () => {
  for (const h of open) await h.stop();
});

async function harness(): Promise<H> {
  const h = await H.start([['fj', jsonProvider('fj', [], '')]], '');
  open.push(h);
  return h;
}

test('ask streams progress only when asked', async () => {
  const h = await harness();
  const got: Progress[] = [];
  const client = await connect(h.base, h.key, (p) => got.push(p));
  try {
    let [, v] = await client.call('ask', { prompt: 'DRIP:20', provider: 'fj', stream: true });
    assert.equal(v.answer, 'echo: DRIP:20', J(v));
    await sleep(300);
    const text = got.map((p) => p.message ?? '').join('');
    assert.equal(text, DRIPPED, `progress messages join into the streamed text: ${J(got)}`);
    assert.ok(got.length >= 2 && got.length < 21, `grouped, not one per piece: ${got.length} messages`);
    for (let i = 1; i < got.length; i++) assert.ok(got[i - 1].progress < got[i].progress, J(got));
    assert.equal(got[got.length - 1].progress, Buffer.byteLength(DRIPPED));

    got.length = 0;
    [, v] = await client.call('ask', { prompt: 'DRIP:3', provider: 'fj', stream: false });
    assert.ok(v.answer.includes('echo: DRIP:3'));
    await sleep(300);
    assert.deepEqual(got, []);
  } finally {
    await client.close();
  }
});

/** SSE blocks as [event, data]. */
function sseEvents(raw: string): [string, any][] {
  const out: [string, any][] = [];
  for (const b of raw.replace(/\r\n/g, '\n').split('\n\n')) {
    const lines = b.split('\n');
    const ev = lines.find((l) => l.startsWith('event:'))?.slice(6).trim();
    const data = lines.find((l) => l.startsWith('data:'))?.slice(5).trim();
    if (ev === undefined || data === undefined) continue;
    try {
      out.push([ev, JSON.parse(data)]);
    } catch {
      /* skip */
    }
  }
  return out;
}

async function openEvents(h: H, p: string): Promise<Response> {
  const r = await fetch(`${h.base}${p}`, { headers: { authorization: `Bearer ${h.key}` } });
  assert.ok(r.ok);
  return r;
}

test('task text on /events with the task filter only', async () => {
  const h = await harness();
  const dir = cwd();
  await h.call('run_task', { prompt: 'DRIP:5', cwd: dir, provider: 'fj', notify: false });
  const [ok, v] = await h.call('run_task', { prompt: 'HOLD:2 DRIP:20', cwd: dir, provider: 'fj', notify: false });
  assert.ok(ok, J(v));
  const id = v.task_id;
  const [mineR, plainR] = [await openEvents(h, `/events?task=${id}`), await openEvents(h, '/events')];
  const done = '"state":"done","summary":"echo: HOLD:2 DRIP:20"';
  const [mine, plain] = await Promise.all([readUntil(mineR, ['w19 ', done], 30), readUntil(plainR, [done], 30)]);

  const evs = sseEvents(mine);
  assert.ok(
    evs.every(([, x]) => x.task_id === id),
    `only this task: ${mine}`,
  );
  assert.ok(evs.some(([e, x]) => e === 'task' && x.state === 'done'), mine);
  const text = evs.filter(([e]) => e === 'text').map(([, x]) => x);
  assert.ok(text.length >= 2 && text.length < 21, `grouped: ${text.length} text events`);
  for (let i = 1; i < text.length; i++) assert.equal(text[i - 1].next, text[i].offset, mine);

  const [, log] = await h.call('task_log', { task_id: id });
  const bytes = Buffer.from(log.text, 'utf8');
  const joined = text.map((x) => x.text).join('');
  assert.equal(bytes.subarray(text[0].offset, text[text.length - 1].next).toString('utf8'), joined);
  assert.ok(log.text.includes(DRIPPED), log.text);

  const pevs = sseEvents(plain);
  assert.ok(
    pevs.every(([e]) => e === 'task'),
    plain,
  );
  assert.ok(pevs.some(([, x]) => x.task_id === id && x.state === 'done'), plain);
});
