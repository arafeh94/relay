// R2: tasks, queues, needs_input, cancel, continue, changes, worktrees,
// child tasks, events, restart safety. Port of tests/r2_tasks.rs.

import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { FAKE_RUN, H, connect, git, jsonProvider, pidAlive, readSse, sleep, slash, textProvider, tmpdir, waitState } from './harness.js';

const NI = '[needs_input]\nmode = "permission-prompt-tool"\nargs = ["--mcp-config", "{relay_mcp_config}"]\n';
const j = (v) => JSON.stringify(v);

async function harness(t) {
  const cancelToml = `[cancel]\nrun = [${FAKE_RUN}, "touch", "{task}.cancelled"]\n`;
  const one = jsonProvider('one', [], `${NI}${cancelToml}`).replace('concurrency = 2', 'concurrency = 1');
  const solo = jsonProvider('solo', [], NI).replace('concurrency = 2', 'concurrency = 1\nparallel = false');
  const h = await H.start(
    [
      ['fj', jsonProvider('fj', [], NI)],
      ['one', one],
      ['solo', solo],
      ['ft', textProvider('ft')],
    ],
    '[route.main]\nchain = ["fj"]\n',
  );
  t.after(() => h.close());
  return h;
}

async function start(h, args) {
  const { ok, value: v } = await h.call('run_task', args);
  assert.ok(ok, `run_task: ${j(v)}`);
  return v.task_id;
}

const cwd = () => tmpdir('cwd');

test('run_result_log_and_list', async (t) => {
  const h = await harness(t);
  const id = await start(h, { prompt: 'do the thing', cwd: cwd(), provider: 'fj' });
  const { ok, value: v } = await h.call('task_result', { task_id: id, wait_s: 30 });
  assert.ok(ok, j(v));
  assert.equal(v.state, 'done', j(v));
  assert.equal(v.answer, 'echo: do the thing');
  assert.equal(v.tokens_out, 34);
  assert.equal(v.mode, 'auto');
  const { value: log } = await h.call('task_log', { task_id: id });
  assert.ok(log.text.includes('thinking about it.'), j(log));
  const next = log.next;
  assert.equal(typeof next, 'number');
  const { value: log2 } = await h.call('task_log', { task_id: id, since: next });
  assert.equal(log2.text, '');
  const { value: st } = await h.call('task_status', { task_id: id });
  assert.equal(st.context.used, 7 + 1000 + 10, j(st));
  assert.equal(st.context.window, null);
  assert.equal(st.caller, 'test', 'who started it: the key name');
  const { value: list } = await h.call('tasks', {});
  assert.ok(list.some((x) => x.task_id === id));
});

test('changes_in_plain_folder_and_git', async (t) => {
  const h = await harness(t);
  const plain = cwd();
  fs.writeFileSync(path.join(plain, 'old.txt'), 'x');
  let id = await start(h, { prompt: 'EDIT:new.txt', cwd: plain, provider: 'fj' });
  await h.call('task_result', { task_id: id, wait_s: 30 });
  let { ok, value: v } = await h.call('task_changes', { task_id: id });
  assert.ok(ok, j(v));
  assert.deepEqual(v.added, ['new.txt'], j(v));

  const repo = cwd();
  const g = (args) => git(repo, args);
  g(['init', '-q']);
  fs.writeFileSync(path.join(repo, 'a.txt'), 'one\n');
  fs.writeFileSync(path.join(repo, 'untracked.txt'), 'u\n');
  g(['add', 'a.txt']);
  g(['-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-qm', 'init']);
  id = await start(h, { prompt: 'EDIT:a.txt EDIT:b.txt', cwd: repo, provider: 'fj' });
  await h.call('task_result', { task_id: id, wait_s: 30 });
  ({ ok, value: v } = await h.call('task_changes', { task_id: id, diff: true }));
  assert.ok(ok, j(v));
  assert.deepEqual(v.modified, ['a.txt'], j(v));
  assert.ok(v.diff.includes('edited by fake-cli'));
  assert.ok(!v.modified.includes('untracked.txt'), 'pre-existing untracked file unchanged');
});

test('queue_cancel_and_cancel_command', async (t) => {
  const h = await harness(t);
  const dir = cwd();
  const a = await start(h, { prompt: 'SLEEP:30', cwd: dir, provider: 'one' });
  await waitState(h, a, ['running'], 15);
  const b = await start(h, { prompt: 'second', cwd: dir, provider: 'one' });
  const st = await waitState(h, b, ['queued'], 5);
  await sleep(300);
  const { value: st2 } = await h.call('task_status', { task_id: b });
  assert.equal(st2.queue_position, 1, `${j(st)} ${j(st2)}`);

  const marker = path.join(os.tmpdir(), `${a}.cancelled`);
  t.after(() => fs.rmSync(marker, { force: true }));
  const t0 = Date.now();
  const { ok, value: v } = await h.call('cancel', { task_id: a });
  assert.ok(ok, j(v));
  assert.ok(Date.now() - t0 < 10_000, 'cancel must kill, not wait for the sleep');
  const sa = await waitState(h, a, ['cancelled'], 10);
  assert.equal(sa.state, 'cancelled');
  // [cancel] command ran (writes <task>.cancelled in the temp dir it runs in)
  for (let i = 0; i < 100 && !fs.existsSync(marker); i++) await sleep(100);
  assert.ok(fs.existsSync(marker), '[cancel] command should have run');
  // b gets the slot
  const { value: rb } = await h.call('task_result', { task_id: b, wait_s: 30 });
  assert.equal(rb.state, 'done', j(rb));
});

test('continue_resumes_the_session', async (t) => {
  const h = await harness(t);
  const id = await start(h, { prompt: 'first', cwd: cwd(), provider: 'fj', model: 'm-x' });
  let { value: v } = await h.call('task_result', { task_id: id, wait_s: 30 });
  const session = v.session;
  assert.equal(typeof session, 'string', j(v));
  let ok;
  ({ ok, value: v } = await h.call('continue_task', { task_id: id, prompt: 'ARGS' }));
  assert.ok(ok, j(v));
  assert.equal(v.turn, 2);
  ({ value: v } = await h.call('task_result', { task_id: id, wait_s: 30 }));
  const ans = v.answer;
  assert.ok(ans.includes('--resume') && ans.includes(session), ans);
  assert.ok(ans.includes('m-x'), `pinned to the model that ran: ${ans}`);
  // running tasks can't be continued
  const id2 = await start(h, { prompt: 'SLEEP:5', cwd: cwd(), provider: 'fj' });
  await waitState(h, id2, ['running'], 10);
  ({ ok, value: v } = await h.call('continue_task', { task_id: id2, prompt: 'x' }));
  assert.ok(!ok, j(v));
});

test('needs_input_allow_deny_timeout', async (t) => {
  const h = await harness(t);
  let id = await start(h, { prompt: 'ASK_PERMISSION', cwd: cwd(), provider: 'fj' });
  const st = await waitState(h, id, ['needs_input'], 20);
  assert.equal(st.pending_question.tool, 'Bash', j(st));
  let { ok, value: v } = await h.call('respond', { task_id: id, answer: 'allow' });
  assert.ok(ok, j(v));
  ({ value: v } = await h.call('task_result', { task_id: id, wait_s: 30 }));
  assert.ok(String(v.answer).includes('permission: allow'), j(v));

  id = await start(h, { prompt: 'ASK_PERMISSION', cwd: cwd(), provider: 'fj' });
  await waitState(h, id, ['needs_input'], 20);
  await h.call('respond', { task_id: id, answer: 'use git status instead' });
  ({ value: v } = await h.call('task_result', { task_id: id, wait_s: 30 }));
  assert.ok(String(v.answer).includes('permission: deny'), j(v));

  // relay.toml is read live: a 1 s needs_input timeout denies on its own
  h.writeRelayToml('needs_input_timeout_s = 1\n');
  id = await start(h, { prompt: 'ASK_PERMISSION', cwd: cwd(), provider: 'fj' });
  await waitState(h, id, ['done'], 30);
  ({ value: v } = await h.call('task_result', { task_id: id }));
  assert.ok((v.answer ?? '').includes('permission: deny'), j(v));
  const { value: d } = await h.call('task_decisions', { task_id: id });
  assert.ok(d[0].answered_by.startsWith('timeout'), j(d));

  // approve is only for task keys
  ({ ok } = await h.call('approve', { tool_name: 'Bash' }));
  assert.ok(!ok);
});

// Not in the Rust suite: `respond` returns only once the task has left
// needs_input (state back to running, decision logged). Rust 0.1.0 handed the
// answer to the waiting permission hook and returned at once, so a task_result
// right after could still see needs_input with pending_question null.
test('respond_returns_after_the_task_left_needs_input', async (t) => {
  const h = await harness(t);
  for (let i = 0; i < 5; i++) {
    const id = await start(h, { prompt: 'ASK_PERMISSION', cwd: cwd(), provider: 'fj' });
    await waitState(h, id, ['needs_input'], 20);
    await h.call('respond', { task_id: id, answer: 'allow' });
    const { value: st } = await h.call('task_status', { task_id: id });
    assert.notEqual(st.state, 'needs_input', j(st));
    const { value: v } = await h.call('task_result', { task_id: id, wait_s: 30 });
    assert.equal(v.state, 'done', j(v));
  }
});

test('child_tasks_lineage_slots_and_cancel', async (t) => {
  const h = await harness(t);
  // parent on `one` (concurrency 1) starts a child on `one`: it runs in the parent's slot
  let id = await start(h, { prompt: 'CHILD:one/SLEEP:20 CHILD_WAIT', cwd: cwd(), provider: 'one' });
  let child;
  const deadline = Date.now() + 20_000;
  for (;;) {
    const { value: st } = await h.call('task_status', { task_id: id });
    const c = Array.isArray(st.children) ? st.children[0] : undefined;
    if (c) {
      child = c.task_id;
      break;
    }
    assert.ok(Date.now() < deadline, `no child: ${j(st)}`);
    await sleep(200);
  }
  const cst = await waitState(h, child, ['running'], 10);
  assert.equal(cst.parent, id);
  const { ok, value: v } = await h.call('cancel', { task_id: id });
  assert.ok(ok, j(v));
  assert.equal(v.cancelled.length, 2, j(v));
  await waitState(h, child, ['cancelled'], 10);

  // a CLI that can't run twice: the child is refused at once
  id = await start(h, { prompt: 'CHILD:solo/x', cwd: cwd(), provider: 'solo' });
  const { value: r } = await h.call('task_result', { task_id: id, wait_s: 30 });
  assert.ok(r.answer.includes('would_deadlock'), j(r));
});

test('worktree_isolation_merge_and_discard', async (t) => {
  const h = await harness(t);
  const repo = cwd();
  const g = (args) => git(repo, args);
  g(['init', '-q', '-b', 'main']);
  fs.writeFileSync(path.join(repo, 'a.txt'), 'one\n');
  g(['add', '.']);
  g(['-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-qm', 'init']);

  let { ok, value: v } = await h.call('run_task', { prompt: 'EDIT:new.txt', cwd: repo, provider: 'fj', isolate: true });
  assert.ok(ok, j(v));
  let id = v.task_id;
  assert.equal(v.branch, `relay/${id}`);
  const { value: r } = await h.call('task_result', { task_id: id, wait_s: 30 });
  assert.deepEqual(r.changes.added, ['new.txt'], j(r));
  assert.ok(!fs.existsSync(path.join(repo, 'new.txt')), 'original untouched');
  ({ ok, value: v } = await h.call('task_merge', { task_id: id }));
  assert.ok(ok, j(v));
  assert.ok(fs.existsSync(path.join(repo, 'new.txt')), `merged: ${j(v)}`);

  ({ value: v } = await h.call('run_task', { prompt: 'EDIT:other.txt', cwd: repo, provider: 'fj', isolate: true }));
  id = v.task_id;
  await h.call('task_result', { task_id: id, wait_s: 30 });
  ({ ok, value: v } = await h.call('task_discard', { task_id: id }));
  assert.ok(ok, j(v));
  assert.ok(!fs.existsSync(path.join(repo, 'other.txt')));
  assert.ok(!g(['branch']).includes(`relay/${id}`));

  const plain = cwd();
  ({ ok, value: v } = await h.call('run_task', { prompt: 'x', cwd: plain, provider: 'fj', isolate: true }));
  assert.ok(!ok && v.includes('git repo'), j(v));
});

test('events_stream_and_restart_recovery', async (t) => {
  const h = await harness(t);
  const resp = await fetch(`${h.base}/events`, { headers: { authorization: `Bearer ${h.key}` } });
  assert.ok(resp.ok);
  const id = await start(h, { prompt: 'evt', cwd: cwd(), provider: 'fj', notify: false });
  const seen = await readSse(resp, [id, '"done"'], 20_000);
  assert.ok(seen.includes(id) && seen.includes('"done"'), seen);
  const unauth = await fetch(`${h.base}/events`);
  assert.equal(unauth.status, 401);
  await unauth.body?.cancel();

  // A task left "running" by a dead service, whose agent died too, is marked
  // failed at startup. (Rust inserts the row; here the service and the agent
  // host are killed for real, through the pid files in the data dir.)
  const stale = await start(h, { prompt: 'HOLD:60 stale', cwd: cwd(), provider: 'fj', notify: false });
  const host = path.join(h.taskDir(stale), 'turn-1', 'host');
  const readPid = (f) => {
    try {
      return Number(fs.readFileSync(path.join(host, f), 'utf8').trim()) || null;
    } catch {
      return null;
    }
  };
  for (let i = 0; i < 150; i++) {
    const { value: st } = await h.call('task_status', { task_id: stale });
    if (st.state === 'running' && readPid('host.pid') && readPid('child.pid')) break;
    await sleep(100);
  }
  const hostPid = readPid('host.pid');
  const childPid = readPid('child.pid');
  assert.ok(hostPid && childPid, `agent host files in ${host}`);
  await h.client.close();
  await h.stopServe();
  for (const pid of [hostPid, childPid]) {
    try {
      process.kill(pid);
    } catch {
      /* already gone */
    }
  }
  for (let i = 0; i < 50 && (pidAlive(hostPid) || pidAlive(childPid)); i++) await sleep(100);
  assert.ok(!fs.existsSync(path.join(host, 'exit.json')), 'the host died without writing exit.json');
  await h.startServe();
  h.client = await connect(h.base, h.key);
  const { value: r } = await h.call('task_result', { task_id: stale, wait_s: 10 });
  assert.equal(r.state, 'failed', j(r));
  assert.ok(String(r.error).includes('restarted'), j(r));
});

test('session_id_from_stderr_text', async (t) => {
  const tp = textProvider(
    'tx',
    [],
    '[output]\nformat = "text"\nsession_regex = "session (sess-[0-9]+)"\n[resume]\nargs = ["--resume", "{session}"]\n',
  );
  const h = await H.start([['tx', tp]], '');
  t.after(() => h.close());
  const id = await start(h, { prompt: 'hello', cwd: cwd(), provider: 'tx' });
  let { value: v } = await h.call('task_result', { task_id: id, wait_s: 30 });
  const session = v.session;
  assert.equal(typeof session, 'string', `session parsed from stderr: ${j(v)}`);
  assert.ok(session.startsWith('sess-'), j(v));
  await h.call('continue_task', { task_id: id, prompt: 'ARGS' });
  ({ value: v } = await h.call('task_result', { task_id: id, wait_s: 30 }));
  assert.ok(v.answer.includes(session), j(v));
});

test('session_from_newest_file_and_continue_without_id', async (t) => {
  const sdir = tmpdir('sessfiles');
  const pat = `${slash(sdir)}/*.jsonl`;
  const sf = textProvider(
    'sf',
    [],
    `[env]\nFAKE_SESSION_DIR = '${sdir}'\n[output]\nformat = "text"\nsession_file = '${pat}'\n[resume]\nargs = ["--resume", "{session}"]\n`,
  );
  const cont = textProvider('cont', [], '[continue]\nargs = ["--continue-last"]\n');
  const h = await H.start(
    [
      ['sf', sf],
      ['cont', cont],
    ],
    '',
  );
  t.after(() => h.close());
  // stale file from before the run must not be picked
  const old = path.join(sdir, 'old-session.jsonl');
  fs.writeFileSync(old, '{}');
  const past = new Date(Date.now() - 3600_000);
  fs.utimesSync(old, past, past);
  let id = await start(h, { prompt: 'hi', cwd: cwd(), provider: 'sf' });
  let { value: v } = await h.call('task_result', { task_id: id, wait_s: 30 });
  const s = v.session;
  assert.equal(typeof s, 'string', `session from file: ${j(v)}`);
  assert.ok(s.startsWith('sess-'), j(v));
  await h.call('continue_task', { task_id: id, prompt: 'ARGS' });
  ({ value: v } = await h.call('task_result', { task_id: id, wait_s: 30 }));
  assert.ok(v.answer.includes(`"--resume","${s}"`), j(v));

  // no session id at all: [continue] is used
  id = await start(h, { prompt: 'hi', cwd: cwd(), provider: 'cont' });
  await h.call('task_result', { task_id: id, wait_s: 30 });
  let ok;
  ({ ok, value: v } = await h.call('continue_task', { task_id: id, prompt: 'ARGS' }));
  assert.ok(ok, j(v));
  ({ value: v } = await h.call('task_result', { task_id: id, wait_s: 30 }));
  assert.ok(v.answer.includes('--continue-last'), j(v));
  // neither: a clear error
  h.writeProvider('plainx', textProvider('plainx'));
  id = await start(h, { prompt: 'hi', cwd: cwd(), provider: 'plainx' });
  await h.call('task_result', { task_id: id, wait_s: 30 });
  ({ ok, value: v } = await h.call('continue_task', { task_id: id, prompt: 'x' }));
  assert.ok(!ok && v.includes('no session id'), j(v));
});

test('session_saved_mid_turn_and_safe_restart', async (t) => {
  const h = await harness(t);
  const id = await start(h, { prompt: 'HOLD:20', cwd: cwd(), provider: 'fj' });
  // The session id is stored while the turn is still running.
  let st = {};
  for (let i = 0; i < 100; i++) {
    ({ value: st } = await h.call('task_status', { task_id: id }));
    if (typeof st.session === 'string') break;
    await sleep(100);
  }
  assert.equal(st.state, 'running', j(st));
  assert.ok(st.session.startsWith('sess-'), j(st));

  // A restart is refused while it runs...
  let r = await fetch(`${h.base}/admin/restart`, { method: 'POST', headers: { authorization: `Bearer ${h.key}` } });
  assert.equal(r.status, 409);
  const v = await r.json();
  assert.ok(v.active_tasks[0].startsWith(id), j(v));
  await sleep(300);
  assert.equal(h.proc.exitCode, null, 'still running after a refused restart');
  r = await fetch(`${h.base}/health`);
  assert.ok(r.ok);
  await r.body?.cancel();
  // ...and goes ahead with force: the service shuts down and exits with 75
  // (the code that tells its supervisor to start it again).
  r = await fetch(`${h.base}/admin/restart?force=1`, { method: 'POST', headers: { authorization: `Bearer ${h.key}` } });
  assert.ok(r.ok, String(r.status));
  await r.body?.cancel();
  const exit = await Promise.race([h.proc.exited, sleep(15_000).then(() => 'timeout')]);
  assert.deepEqual(exit, { code: 75, signal: null });
});

test('lowered_mode_is_reported_while_running', async (t) => {
  const h = await harness(t);
  const id = await start(h, { prompt: 'HOLD:3', cwd: cwd(), provider: 'fj', mode: 'allow' });
  const st = await waitState(h, id, ['running'], 15);
  await sleep(300);
  const { value: st2 } = await h.call('task_status', { task_id: id });
  assert.equal(st2.mode, 'auto', `effective mode set at start: ${j(st)} ${j(st2)}`);
  assert.equal(st2.mode_requested, 'allow');
  assert.equal(st2.turn_state, 'running');
  await h.call('task_result', { task_id: id, wait_s: 30 });
  const { value: log } = await h.call('task_log', { task_id: id });
  assert.ok(log.text.includes('mode allow was requested; fj runs with auto (its max is auto)'), j(log));
});

test('task_delete_erases_a_task', async (t) => {
  const h = await harness(t);
  // a running task is refused
  const busy = await start(h, { prompt: 'SLEEP:30', cwd: cwd(), provider: 'fj' });
  await waitState(h, busy, ['running'], 15);
  let { ok, value: v } = await h.call('task_delete', { task_id: busy });
  assert.ok(!ok && j(v).includes('cancel it first'), j(v));
  await h.call('cancel', { task_id: busy });

  // a finished one goes, with its turns, its folder and its listing
  const id = await start(h, { prompt: 'hello', cwd: cwd(), provider: 'fj' });
  await h.call('task_result', { task_id: id, wait_s: 30 });
  const dir = path.join(h.home, 'tasks', id);
  assert.ok(fs.existsSync(dir), 'the task has a folder');
  ({ ok, value: v } = await h.call('task_delete', { task_id: id }));
  assert.ok(ok, j(v));
  assert.deepEqual(v.deleted, [id]);
  assert.ok(!fs.existsSync(dir), 'its folder is gone');
  ({ ok } = await h.call('task_status', { task_id: id }));
  assert.ok(!ok, 'unknown afterwards');
  const { value: list } = await h.call('tasks', {});
  assert.ok(!list.some((x) => x.task_id === id), j(list));
  ({ ok } = await h.call('task_delete', { task_id: id }));
  assert.ok(!ok, 'deleting twice fails');
});
