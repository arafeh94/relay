// R4: scheduling and cli_extras. Port of tests/r4_extras.rs.

import assert from 'node:assert/strict';
import path from 'node:path';
import { test } from 'node:test';
import { FAKE_RUN, H, jsonProvider, sleep, tmpdir } from './harness.js';

const j = (v) => JSON.stringify(v);

/**
 * Move a schedule's next run into the past, as if its slot passed while Relay
 * was off. There is no tool for that, so this edits relay.db (table `schedules`,
 * column `next_run`, RFC 3339 text) with node:sqlite while the service is stopped.
 * It is the one place the suite depends on the database layout.
 */
async function backdate(dbFile, id) {
  const { DatabaseSync } = await import('node:sqlite');
  const db = new DatabaseSync(dbFile);
  try {
    const r = db.prepare("UPDATE schedules SET next_run = '2020-01-01T00:00:00+00:00' WHERE id = ?").run(id);
    assert.equal(Number(r.changes), 1, `schedule ${id} in relay.db`);
  } finally {
    db.close();
  }
}

test('schedules_run_once_and_cron_catches_up_once', async (t) => {
  const extras = `[extras]\nrun = [${FAKE_RUN}, "models"]\n`;
  const h = await H.start([['fj', jsonProvider('fj', [], extras)]], '');
  t.after(() => h.close());
  const dir = tmpdir('sched');

  let { ok, value: v } = await h.call('schedule', { prompt: 'scheduled hello', cwd: dir, provider: 'fj', at: 'in 1s', notify: false });
  assert.ok(ok, j(v));
  const sid = v.schedule_id;
  // The running service's scheduler picks it up (it looks every 15 s).
  let s;
  for (let i = 0; i < 250; i++) {
    const { value: list } = await h.call('schedules', {});
    s = list.find((x) => x.schedule_id === sid);
    if (typeof s?.last_task === 'string') break;
    await sleep(100);
  }
  const task = s.last_task;
  assert.equal(typeof task, 'string', `ran: ${j(s)}`);
  assert.equal(s.enabled, false, `one-shot is done: ${j(s)}`);
  const { value: r } = await h.call('task_result', { task_id: task, wait_s: 30 });
  assert.equal(r.answer, 'echo: scheduled hello', j(r));

  // cron that "was missed" while off: runs once at startup, then moves to the next slot
  ({ ok, value: v } = await h.call('schedule', { prompt: 'cron job', cwd: dir, provider: 'fj', cron: '0 3 * * *', notify: false }));
  assert.ok(ok, j(v));
  const cid = v.schedule_id;
  await h.client.close();
  await h.stopServe();
  await backdate(path.join(h.home, 'relay.db'), cid);
  await h.restart();
  for (let i = 0; i < 100; i++) {
    const { value: list } = await h.call('schedules', {});
    s = list.find((x) => x.schedule_id === cid);
    if (typeof s?.last_task === 'string') break;
    await sleep(100);
  }
  assert.equal(typeof s.last_task, 'string', j(s));
  assert.ok(Date.parse(s.next_run) > Date.now(), `next run is in the future: ${j(s)}`);
  await sleep(1000);
  const { value: tasks } = await h.call('tasks', {});
  const n = tasks.filter((x) => x.prompt === 'cron job').length;
  assert.equal(n, 1, 'missed slots run once, not once per slot');

  ({ ok } = await h.call('unschedule', { schedule_id: cid }));
  assert.ok(ok);
  ({ ok, value: v } = await h.call('schedule', { prompt: 'x', cwd: dir, provider: 'fj', cron: 'bogus' }));
  assert.ok(!ok && v.includes('bad cron'), j(v));
  ({ ok, value: v } = await h.call('schedule', { prompt: 'x', cwd: dir, provider: 'nope', at: 'in 1m' }));
  assert.ok(!ok && v.includes('unknown provider'), j(v));

  ({ ok, value: v } = await h.call('cli_extras', { provider: 'fj' }));
  assert.ok(ok, j(v));
  assert.ok(v.output.includes('fake/alpha-free'));
});

test.skip('skill_ships_and_documents_the_flow', () => {
  // Skipped: the relay-provider skill text is only reachable through `relay install`
  // (it writes it into the user's Claude config), which this suite must never run.
});
