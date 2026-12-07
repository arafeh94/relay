// R4: scheduling and cli_extras (port of tests/r4_extras.rs).
import { after, test } from 'node:test';
import assert from 'node:assert/strict';
import { fake, H, jsonProvider, sleep, tmpdir } from './common.ts';
import { tick } from '../dist/extras.js';
import { skillMd } from '../dist/install.js';

const J = (v: any) => JSON.stringify(v);
let h: H | undefined;
after(async () => {
  await h?.stop();
});

test('schedules run once, and cron catches up once', async () => {
  h = await H.start([['fj', jsonProvider('fj', [], `[extras]\nrun = [${fake()}, "models"]\n`)]], '');
  const dir = tmpdir('sched');
  let [ok, v] = await h.call('schedule', { prompt: 'scheduled hello', cwd: dir, provider: 'fj', at: 'in 1s', notify: false });
  assert.ok(ok, J(v));
  const sid = v.schedule_id;
  await sleep(1500);
  await tick(h.app);
  let [, list] = await h.call('schedules', {});
  let s = list.find((x: any) => x.schedule_id === sid);
  const task = s.last_task;
  assert.equal(typeof task, 'string', 'ran');
  assert.equal(s.enabled, false, `one-shot is done: ${J(s)}`);
  const [, r] = await h.call('task_result', { task_id: task, wait_s: 30 });
  assert.equal(r.answer, 'echo: scheduled hello', J(r));

  [ok, v] = await h.call('schedule', { prompt: 'cron job', cwd: dir, provider: 'fj', cron: '0 3 * * *', notify: false });
  assert.ok(ok, J(v));
  const cid = v.schedule_id;
  h.app.db.run("UPDATE schedules SET next_run = '2020-01-01T00:00:00+00:00' WHERE id = ?", cid);
  await tick(h.app);
  await tick(h.app);
  [, list] = await h.call('schedules', {});
  s = list.find((x: any) => x.schedule_id === cid);
  assert.equal(typeof s.last_task, 'string', J(s));
  assert.ok(new Date(s.next_run).getTime() > Date.now(), `next run is in the future: ${J(s)}`);
  const [, tasks] = await h.call('tasks', {});
  assert.equal(tasks.filter((t: any) => t.prompt === 'cron job').length, 1, 'missed slots run once, not once per slot');

  [ok] = await h.call('unschedule', { schedule_id: cid });
  assert.ok(ok);
  [ok, v] = await h.call('schedule', { prompt: 'x', cwd: dir, provider: 'fj', cron: 'bogus' });
  assert.ok(!ok && v.includes('bad cron'), J(v));
  [ok, v] = await h.call('schedule', { prompt: 'x', cwd: dir, provider: 'nope', at: 'in 1m' });
  assert.ok(!ok && v.includes('unknown provider'), J(v));
  [ok, v] = await h.call('cli_extras', { provider: 'fj' });
  assert.ok(ok, J(v));
  assert.ok(v.output.includes('fake/alpha-free'));
});

test('the skill ships and documents the flow', () => {
  const s = skillMd().replace(/\r\n/g, '\n');
  assert.ok(s.startsWith('---\nname: relay-provider'));
  for (const must of ['provider_save', 'provider_test', '{relay_mcp_config}', 'path_map', 'relay_url', '[cancel]', '[check]'])
    assert.ok(s.includes(must), `skill should mention ${must}`);
});
