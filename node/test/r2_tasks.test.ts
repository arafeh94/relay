// R2 integration tests: tasks, queues, needs_input, cancel, continue, changes,
// worktrees, child tasks, events (port of tests/r2_tasks.rs).
import { after, test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { cwd, fake, H, jsonProvider, readUntil, sleep, startTask as start, textProvider, tmpdir, waitState } from './common.ts';
import { git } from '../dist/changes.js';
import { emptyTask, onStart, taskGet, taskInsert } from '../dist/tasks.js';
import { now } from '../dist/util.js';

const NI = '[needs_input]\nmode = "permission-prompt-tool"\nargs = ["--mcp-config", "{relay_mcp_config}"]\n';

const open: H[] = [];
after(async () => {
  for (const h of open) await h.stop();
});

async function started(providers: [string, string][], routes: string): Promise<H> {
  const h = await H.start(providers, routes);
  open.push(h);
  return h;
}

function harness(): Promise<H> {
  const cancelToml = `[cancel]\nrun = [${fake()}, "touch", "{task}.cancelled"]\n`;
  const one = jsonProvider('one', [], `${NI}${cancelToml}`).replace('concurrency = 2', 'concurrency = 1');
  const solo = jsonProvider('solo', [], NI).replace('concurrency = 2', 'concurrency = 1\nparallel = false');
  return started(
    [
      ['fj', jsonProvider('fj', [], NI)],
      ['one', one],
      ['solo', solo],
      ['ft', textProvider('ft', [], '')],
    ],
    '[route.main]\nchain = ["fj"]\n',
  );
}

const J = (v: any) => JSON.stringify(v);

test('run, result, log and list', async () => {
  const h = await harness();
  const id = await start(h, { prompt: 'do the thing', cwd: cwd(), provider: 'fj' });
  const [ok, v] = await h.call('task_result', { task_id: id, wait_s: 30 });
  assert.ok(ok, J(v));
  assert.equal(v.state, 'done', J(v));
  assert.equal(v.answer, 'echo: do the thing');
  assert.equal(v.tokens_out, 34);
  assert.equal(v.mode, 'auto');
  const [, log] = await h.call('task_log', { task_id: id });
  assert.ok(log.text.includes('thinking about it.'), J(log));
  const [, log2] = await h.call('task_log', { task_id: id, since: log.next });
  assert.equal(log2.text, '');
  const [, st] = await h.call('task_status', { task_id: id });
  assert.equal(st.context.used, 7 + 1000 + 10, J(st));
  assert.equal(st.context.window, null);
  const [, list] = await h.call('tasks', {});
  assert.ok(list.some((t: any) => t.task_id === id));
});

test('changes in a plain folder and in git', async () => {
  const h = await harness();
  const plain = cwd();
  fs.writeFileSync(path.join(plain, 'old.txt'), 'x');
  let id = await start(h, { prompt: 'EDIT:new.txt', cwd: plain, provider: 'fj' });
  await h.call('task_result', { task_id: id, wait_s: 30 });
  let [ok, v] = await h.call('task_changes', { task_id: id });
  assert.ok(ok, J(v));
  assert.deepEqual(v.added, ['new.txt'], J(v));

  const repo = cwd();
  const g = (args: string[]) => git(repo, args);
  await g(['init', '-q']);
  fs.writeFileSync(path.join(repo, 'a.txt'), 'one\n');
  fs.writeFileSync(path.join(repo, 'untracked.txt'), 'u\n');
  await g(['add', 'a.txt']);
  await g(['-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-qm', 'init']);
  id = await start(h, { prompt: 'EDIT:a.txt EDIT:b.txt', cwd: repo, provider: 'fj' });
  await h.call('task_result', { task_id: id, wait_s: 30 });
  [ok, v] = await h.call('task_changes', { task_id: id, diff: true });
  assert.ok(ok, J(v));
  assert.deepEqual(v.modified, ['a.txt'], J(v));
  assert.ok(v.diff.includes('edited by fake-cli'));
  assert.ok(!v.modified.includes('untracked.txt'));
});

test('queue, cancel and the cancel command', async () => {
  const h = await harness();
  const dir = cwd();
  const a = await start(h, { prompt: 'SLEEP:30', cwd: dir, provider: 'one' });
  await waitState(h, a, ['running'], 15);
  const b = await start(h, { prompt: 'second', cwd: dir, provider: 'one' });
  const st = await waitState(h, b, ['queued'], 5);
  await sleep(300);
  const [, st2] = await h.call('task_status', { task_id: b });
  assert.equal(st2.queue_position, 1, `${J(st)} ${J(st2)}`);
  const t = Date.now();
  const [ok, v] = await h.call('cancel', { task_id: a });
  assert.ok(ok, J(v));
  assert.ok(Date.now() - t < 10_000, 'cancel must kill, not wait for the sleep');
  assert.equal((await waitState(h, a, ['cancelled'], 10)).state, 'cancelled');
  const marker = path.join(os.tmpdir(), `${a}.cancelled`);
  for (let i = 0; i < 50 && !fs.existsSync(marker); i++) await sleep(100);
  assert.ok(fs.existsSync(marker), '[cancel] command should have run');
  const [, r] = await h.call('task_result', { task_id: b, wait_s: 30 });
  assert.equal(r.state, 'done', J(r));
});

test('continue resumes the session', async () => {
  const h = await harness();
  const id = await start(h, { prompt: 'first', cwd: cwd(), provider: 'fj', model: 'm-x' });
  let [ok, v] = await h.call('task_result', { task_id: id, wait_s: 30 });
  const session = v.session;
  [ok, v] = await h.call('continue_task', { task_id: id, prompt: 'ARGS' });
  assert.ok(ok, J(v));
  assert.equal(v.turn, 2);
  [, v] = await h.call('task_result', { task_id: id, wait_s: 30 });
  assert.ok(v.answer.includes('--resume') && v.answer.includes(session), v.answer);
  assert.ok(v.answer.includes('m-x'), `pinned to the model that ran: ${v.answer}`);
  const id2 = await start(h, { prompt: 'SLEEP:5', cwd: cwd(), provider: 'fj' });
  await waitState(h, id2, ['running'], 10);
  [ok, v] = await h.call('continue_task', { task_id: id2, prompt: 'x' });
  assert.ok(!ok, J(v));
});

test('needs_input: allow, deny, timeout', async () => {
  const h = await harness();
  let id = await start(h, { prompt: 'ASK_PERMISSION', cwd: cwd(), provider: 'fj' });
  const st = await waitState(h, id, ['needs_input'], 20);
  assert.equal(st.pending_question.tool, 'Bash', J(st));
  let [ok, v] = await h.call('respond', { task_id: id, answer: 'allow' });
  assert.ok(ok, J(v));
  [, v] = await h.call('task_result', { task_id: id, wait_s: 30 });
  assert.ok(v.answer.includes('permission: allow'), J(v));

  id = await start(h, { prompt: 'ASK_PERMISSION', cwd: cwd(), provider: 'fj' });
  await waitState(h, id, ['needs_input'], 20);
  await h.call('respond', { task_id: id, answer: 'use git status instead' });
  [, v] = await h.call('task_result', { task_id: id, wait_s: 30 });
  assert.ok(v.answer.includes('permission: deny'), J(v));

  fs.writeFileSync(h.app.paths.relayToml(), 'port = 0\nneeds_input_timeout_s = 1\n');
  id = await start(h, { prompt: 'ASK_PERMISSION', cwd: cwd(), provider: 'fj' });
  await waitState(h, id, ['done'], 30);
  [, v] = await h.call('task_result', { task_id: id });
  assert.ok((v.answer ?? '').includes('permission: deny'), J(v));
  const [, d] = await h.call('task_decisions', { task_id: id });
  assert.ok(d[0].answered_by.startsWith('timeout'), J(d));
  [ok] = await h.call('approve', { tool_name: 'Bash' });
  assert.ok(!ok);
});

test('child tasks: lineage, slots and cancel', async () => {
  const h = await harness();
  let id = await start(h, { prompt: 'CHILD:one/SLEEP:20 CHILD_WAIT', cwd: cwd(), provider: 'one' });
  let child = '';
  const deadline = Date.now() + 20_000;
  for (;;) {
    const [, st] = await h.call('task_status', { task_id: id });
    if (Array.isArray(st.children) && st.children.length) {
      child = st.children[0].task_id;
      break;
    }
    assert.ok(Date.now() < deadline, `no child: ${J(st)}`);
    await sleep(200);
  }
  const cst = await waitState(h, child, ['running'], 10);
  assert.equal(cst.parent, id);
  const [ok, v] = await h.call('cancel', { task_id: id });
  assert.ok(ok, J(v));
  assert.equal(v.cancelled.length, 2, J(v));
  await waitState(h, child, ['cancelled'], 10);

  id = await start(h, { prompt: 'CHILD:solo/x', cwd: cwd(), provider: 'solo' });
  const [, r] = await h.call('task_result', { task_id: id, wait_s: 30 });
  assert.ok(r.answer.includes('would_deadlock'), J(r));
});

test('worktree isolation, merge and discard', async () => {
  const h = await harness();
  const repo = cwd();
  const g = (args: string[]) => git(repo, args);
  await g(['init', '-q', '-b', 'main']);
  fs.writeFileSync(path.join(repo, 'a.txt'), 'one\n');
  await g(['add', '.']);
  await g(['-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-qm', 'init']);

  let [ok, v] = await h.call('run_task', { prompt: 'EDIT:new.txt', cwd: repo, provider: 'fj', isolate: true });
  assert.ok(ok, J(v));
  let id = v.task_id;
  assert.equal(v.branch, `relay/${id}`);
  const [, r] = await h.call('task_result', { task_id: id, wait_s: 30 });
  assert.deepEqual(r.changes.added, ['new.txt'], J(r));
  assert.ok(!fs.existsSync(path.join(repo, 'new.txt')), 'original untouched');
  [ok, v] = await h.call('task_merge', { task_id: id });
  assert.ok(ok, J(v));
  assert.ok(fs.existsSync(path.join(repo, 'new.txt')), `merged: ${J(v)}`);

  [, v] = await h.call('run_task', { prompt: 'EDIT:other.txt', cwd: repo, provider: 'fj', isolate: true });
  id = v.task_id;
  await h.call('task_result', { task_id: id, wait_s: 30 });
  [ok, v] = await h.call('task_discard', { task_id: id });
  assert.ok(ok, J(v));
  assert.ok(!fs.existsSync(path.join(repo, 'other.txt')));
  assert.ok(!(await g(['branch'])).includes(`relay/${id}`));

  [ok, v] = await h.call('run_task', { prompt: 'x', cwd: cwd(), provider: 'fj', isolate: true });
  assert.ok(!ok && v.includes('git repo'), J(v));
});

test('events stream and restart recovery', async () => {
  const h = await harness();
  const resp = await fetch(`${h.base}/events`, { headers: { authorization: `Bearer ${h.key}` } });
  assert.ok(resp.ok);
  const id = await start(h, { prompt: 'evt', cwd: cwd(), provider: 'fj', notify: false });
  const seen = await readUntil(resp, ['"done"'], 20);
  assert.ok(seen.includes(id) && seen.includes('"done"'), seen);
  const unauth = await fetch(`${h.base}/events`);
  assert.equal(unauth.status, 401);
  await unauth.text();

  taskInsert(h.app.db, { ...emptyTask(), id: 'stale1', created: now(), updated: now(), state: 'running', cwd: '.', orig_cwd: '.' });
  await onStart(h.app);
  const row = taskGet(h.app.db, 'stale1');
  assert.equal(row.state, 'failed');
  assert.ok(row.error.includes('restarted'));
});

test('session id from stderr text', async () => {
  const tp = textProvider(
    'tx',
    [],
    '[output]\nformat = "text"\nsession_regex = "session (sess-[0-9]+)"\n[resume]\nargs = ["--resume", "{session}"]\n',
  );
  const h = await started([['tx', tp]], '');
  const id = await start(h, { prompt: 'hello', cwd: cwd(), provider: 'tx' });
  let [, v] = await h.call('task_result', { task_id: id, wait_s: 30 });
  const session = v.session;
  assert.ok(typeof session === 'string' && session.startsWith('sess-'), J(v));
  await h.call('continue_task', { task_id: id, prompt: 'ARGS' });
  [, v] = await h.call('task_result', { task_id: id, wait_s: 30 });
  assert.ok(v.answer.includes(session), J(v));
});

test('session from the newest file, and continue without an id', async () => {
  const sdir = tmpdir('sessfiles');
  const pat = `${sdir.replace(/\\/g, '/')}/*.jsonl`;
  const sf = textProvider(
    'sf',
    [],
    `[env]\nFAKE_SESSION_DIR = '${sdir}'\n[output]\nformat = "text"\nsession_file = '${pat}'\n[resume]\nargs = ["--resume", "{session}"]\n`,
  );
  const cont = textProvider('cont', [], '[continue]\nargs = ["--continue-last"]\n');
  const h = await started(
    [
      ['sf', sf],
      ['cont', cont],
    ],
    '',
  );
  const old = path.join(sdir, 'old-session.jsonl');
  fs.writeFileSync(old, '{}');
  const t = new Date(Date.now() - 3600_000);
  fs.utimesSync(old, t, t);
  let id = await start(h, { prompt: 'hi', cwd: cwd(), provider: 'sf' });
  let [ok, v] = await h.call('task_result', { task_id: id, wait_s: 30 });
  const s = v.session;
  assert.ok(typeof s === 'string' && s.startsWith('sess-'), J(v));
  await h.call('continue_task', { task_id: id, prompt: 'ARGS' });
  [, v] = await h.call('task_result', { task_id: id, wait_s: 30 });
  assert.ok(v.answer.includes(`"--resume","${s}"`), J(v));

  id = await start(h, { prompt: 'hi', cwd: cwd(), provider: 'cont' });
  await h.call('task_result', { task_id: id, wait_s: 30 });
  [ok, v] = await h.call('continue_task', { task_id: id, prompt: 'ARGS' });
  assert.ok(ok, J(v));
  [, v] = await h.call('task_result', { task_id: id, wait_s: 30 });
  assert.ok(v.answer.includes('--continue-last'), J(v));

  h.writeProvider('plainx', textProvider('plainx', [], ''));
  id = await start(h, { prompt: 'hi', cwd: cwd(), provider: 'plainx' });
  await h.call('task_result', { task_id: id, wait_s: 30 });
  [ok, v] = await h.call('continue_task', { task_id: id, prompt: 'x' });
  assert.ok(!ok && v.includes('no session id'), J(v));
});

test('session saved mid-turn, and a safe restart', async () => {
  const h = await harness();
  const id = await start(h, { prompt: 'HOLD:20', cwd: cwd(), provider: 'fj' });
  let st: any = {};
  for (let i = 0; i < 100; i++) {
    st = (await h.call('task_status', { task_id: id }))[1];
    if (typeof st.session === 'string') break;
    await sleep(100);
  }
  assert.equal(st.state, 'running', J(st));
  assert.ok(st.session.startsWith('sess-'), J(st));
  let r = await fetch(`${h.base}/admin/restart`, { method: 'POST', headers: { authorization: `Bearer ${h.key}` } });
  assert.equal(r.status, 409);
  const v: any = await r.json();
  assert.ok(v.active_tasks[0].startsWith(id), J(v));
  assert.ok(!h.app.shutdown.isCancelled);
  r = await fetch(`${h.base}/admin/restart?force=1`, { method: 'POST', headers: { authorization: `Bearer ${h.key}` } });
  assert.ok(r.ok);
  await r.text();
  await sleep(800);
  assert.ok(h.app.shutdown.isCancelled);
  assert.ok(h.app.restartRequested);
});

test('a lowered mode is reported while running', async () => {
  const h = await harness();
  const id = await start(h, { prompt: 'HOLD:3', cwd: cwd(), provider: 'fj', mode: 'allow' });
  const st = await waitState(h, id, ['running'], 15);
  await sleep(300);
  const [, st2] = await h.call('task_status', { task_id: id });
  assert.equal(st2.mode, 'auto', `effective mode set at start: ${J(st)} ${J(st2)}`);
  assert.equal(st2.mode_requested, 'allow');
  assert.equal(st2.turn_state, 'running');
  await h.call('task_result', { task_id: id, wait_s: 30 });
  const [, log] = await h.call('task_log', { task_id: id });
  assert.ok(log.text.includes('mode allow was requested; fj runs with auto (its max is auto)'), J(log));
});
