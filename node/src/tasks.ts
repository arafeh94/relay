// Tasks (R2): run_task, queues, turns, needs_input (approve/respond),
// cancel, continue, worktrees, child tasks, completion notices.

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { App, cfgProvider, ExecResult, Skip, Target } from './app.js';
import * as changes from './changes.js';
import { Db } from './db.js';
import { Broadcast, Changed, toast } from './events.js';
import * as features from './features.js';
import { Prepared } from './features.js';
import * as host from './host.js';
import type { ModeChoice } from './perms.js';
import { Mode, parseMode, Provider } from './provider.js';
import * as run from './run.js';
import { failOutcome, LogSink, Outcome, RunControl, SteerChannel } from './run.js';
import * as secrets from './secrets.js';
import { runCapture } from './spawn.js';
import { Batcher } from './stream.js';
import { append, CancelToken, compact, compactOrdered, fileLen, newKey, now, takeChars, toJson } from './util.js';

export const ACTIVE = ['queued', 'running', 'needs_input'];

const SCHEMA = `
CREATE TABLE IF NOT EXISTS tasks(
  id TEXT PRIMARY KEY, parent TEXT, created TEXT NOT NULL, updated TEXT NOT NULL, state TEXT NOT NULL,
  provider TEXT, model TEXT, route TEXT, req_provider TEXT, req_model TEXT, mode_req TEXT, mode TEXT,
  cwd TEXT NOT NULL, orig_cwd TEXT NOT NULL, worktree TEXT, branch TEXT, base_branch TEXT, repo TEXT,
  session TEXT, notify INTEGER NOT NULL DEFAULT 1, auto_compact INTEGER NOT NULL DEFAULT 0,
  error TEXT, caller TEXT, attachments TEXT, schema TEXT, adopted INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS tasks_parent ON tasks(parent);
CREATE TABLE IF NOT EXISTS turns(
  task_id TEXT NOT NULL, n INTEGER NOT NULL, prompt TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'turn',
  state TEXT NOT NULL, started TEXT, ended TEXT, provider TEXT, model TEXT, answer TEXT, structured TEXT,
  tokens_in INTEGER NOT NULL DEFAULT 0, tokens_out INTEGER NOT NULL DEFAULT 0, context INTEGER,
  error TEXT, before TEXT, after TEXT, skipped TEXT, PRIMARY KEY(task_id, n));
CREATE TABLE IF NOT EXISTS decisions(
  id INTEGER PRIMARY KEY, task_id TEXT NOT NULL, at TEXT NOT NULL, tool TEXT, input TEXT,
  answer TEXT NOT NULL, answered_by TEXT NOT NULL);
`;

export function migrate(db: Db): void {
  db.execBatch(SCHEMA);
}

// ---------- rows ----------

export interface TaskRow {
  id: string;
  parent: string | null;
  created: string;
  updated: string;
  state: string;
  provider: string | null;
  model: string | null;
  route: string | null;
  req_provider: string | null;
  req_model: string | null;
  mode_req: string | null;
  mode: string | null;
  cwd: string;
  orig_cwd: string;
  worktree: string | null;
  branch: string | null;
  base_branch: string | null;
  repo: string | null;
  session: string | null;
  notify: boolean;
  auto_compact: boolean;
  error: string | null;
  caller: string | null;
  attachments: string | null;
  schema: string | null;
  adopted: boolean;
}

export function emptyTask(): TaskRow {
  return {
    id: '', parent: null, created: '', updated: '', state: '', provider: null, model: null, route: null, req_provider: null,
    req_model: null, mode_req: null, mode: null, cwd: '', orig_cwd: '', worktree: null, branch: null, base_branch: null,
    repo: null, session: null, notify: false, auto_compact: false, error: null, caller: null, attachments: null, schema: null, adopted: false,
  };
}

export interface TurnRow {
  n: number;
  prompt: string;
  kind: string;
  state: string;
  started: string | null;
  ended: string | null;
  provider: string | null;
  model: string | null;
  answer: string | null;
  structured: string | null;
  tokens_in: number;
  tokens_out: number;
  context: number | null;
  error: string | null;
  before: string | null;
  after: string | null;
  skipped: string | null;
}

const TASK_COLS =
  'id, parent, created, updated, state, provider, model, route, req_provider, req_model, mode_req, mode, cwd, orig_cwd, worktree, branch, base_branch, repo, session, notify, auto_compact, error, caller, attachments, schema, adopted';
const TURN_COLS = 'n, prompt, kind, state, started, ended, provider, model, answer, structured, tokens_in, tokens_out, context, error, before, after, skipped';

function taskFrom(r: any): TaskRow {
  return { ...r, notify: Number(r.notify) !== 0, auto_compact: Number(r.auto_compact) !== 0, adopted: Number(r.adopted) !== 0 };
}

function turnFrom(r: any): TurnRow {
  return {
    ...r,
    n: Number(r.n),
    tokens_in: Number(r.tokens_in),
    tokens_out: Number(r.tokens_out),
    context: r.context === null || r.context === undefined ? null : Number(r.context),
  };
}

export function taskInsert(db: Db, t: TaskRow): void {
  db.run(
    `INSERT INTO tasks(${TASK_COLS}) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26)`,
    t.id, t.parent, t.created, t.updated, t.state, t.provider, t.model, t.route, t.req_provider, t.req_model,
    t.mode_req, t.mode, t.cwd, t.orig_cwd, t.worktree, t.branch, t.base_branch, t.repo, t.session,
    t.notify ? 1 : 0, t.auto_compact ? 1 : 0, t.error, t.caller, t.attachments, t.schema, t.adopted ? 1 : 0,
  );
}
export function taskGet(db: Db, id: string): TaskRow | undefined {
  const r = db.get<any>(`SELECT ${TASK_COLS} FROM tasks WHERE id = ?1`, id);
  return r ? taskFrom(r) : undefined;
}
export function taskSet(db: Db, id: string, col: string, val: string | null): void {
  db.run(`UPDATE tasks SET ${col} = ?1, updated = ?2 WHERE id = ?3`, val, now(), id);
}
export function taskList(db: Db, state: string | null, limit: number): TaskRow[] {
  const sql =
    state !== null
      ? `SELECT ${TASK_COLS} FROM tasks WHERE state = ?1 ORDER BY created DESC LIMIT ?2`
      : `SELECT ${TASK_COLS} FROM tasks WHERE ?1 IS NULL ORDER BY created DESC LIMIT ?2`;
  return db.all<any>(sql, state, limit).map(taskFrom);
}
/** Erase a task's rows: the task, its turns and its permission decisions. */
export function taskDelete(db: Db, id: string): void {
  db.run('DELETE FROM decisions WHERE task_id = ?1', id);
  db.run('DELETE FROM turns WHERE task_id = ?1', id);
  db.run('DELETE FROM tasks WHERE id = ?1', id);
}
export function taskChildren(db: Db, id: string): TaskRow[] {
  return db.all<any>(`SELECT ${TASK_COLS} FROM tasks WHERE parent = ?1 ORDER BY created`, id).map(taskFrom);
}
export function turnInsert(db: Db, task: string, n: number, prompt: string, kind: string): void {
  db.run("INSERT INTO turns(task_id, n, prompt, kind, state) VALUES(?1, ?2, ?3, ?4, 'queued')", task, n, prompt, kind);
}
export function turnSet(db: Db, task: string, n: number, col: string, val: string | null): void {
  db.run(`UPDATE turns SET ${col} = ?1 WHERE task_id = ?2 AND n = ?3`, val, task, n);
}
export function turnFinish(db: Db, task: string, n: number, state: string, o: Outcome, prov: string, model: string | null, skipped: Skip[], structured: string | null): void {
  db.run(
    'UPDATE turns SET state=?1, ended=?2, provider=?3, model=?4, answer=?5, tokens_in=?6, tokens_out=?7, context=?8, error=?9, skipped=?10, structured=?11 WHERE task_id=?12 AND n=?13',
    state, now(), prov, model, o.answer, o.tokens_in, o.tokens_out, o.context,
    o.failure ? `${o.failure.kind}: ${o.failure.message}` : null,
    compactOrdered(skipped.map((s) => ({ target: s.target, reason: s.reason }))),
    structured, task, n,
  );
}
export function turns(db: Db, task: string): TurnRow[] {
  return db.all<any>(`SELECT ${TURN_COLS} FROM turns WHERE task_id = ?1 ORDER BY n`, task).map(turnFrom);
}
export function decisionLog(db: Db, task: string, tool: string | null, input: string | null, answer: string, by: string): void {
  db.run('INSERT INTO decisions(task_id, at, tool, input, answer, answered_by) VALUES(?1, ?2, ?3, ?4, ?5, ?6)', task, now(), tool, input, answer, by);
}
export function decisions(db: Db, task: string): any[] {
  return db
    .all<any>('SELECT at, tool, input, answer, answered_by FROM decisions WHERE task_id = ?1 ORDER BY id', task)
    .map((r) => ({ at: r.at, tool: r.tool, input: r.input, answer: r.answer, answered_by: r.answered_by }));
}

function safe<T>(f: () => T, def: T): T {
  try {
    return f();
  } catch {
    return def;
  }
}

// ---------- live state ----------

export class Live {
  cancel = new CancelToken();
  steer: SteerChannel | null = null;
  queuedSteer: string[] = [];
  pid: number | null = null;
  /** Time (ms) spent waiting in needs_input, added to the timeout. */
  extendMs = 0;
  /** Provider whose queue slot this task holds right now. */
  slot: string | null = null;
  allowRules = new Set<string>();
}

export interface Pending {
  question: any;
  /** Hands the answer to the waiting hook; resolves once the task has left needs_input and the decision is logged. */
  answer: (a: string, by: string) => Promise<void>;
}

interface Waiter {
  task: string;
  alive: boolean;
  wake: () => void;
}

interface Q {
  running: number;
  waiting: Waiter[];
}

export class TaskState {
  live = new Map<string, Live>();
  queues = new Map<string, Q>();
  events = new Broadcast<any>();
  /** Live task text (`/events?task=` only), apart from `events`. */
  text = new Broadcast<any>();
  pending = new Map<string, Pending>();
  changed = new Changed();

  bump(): void {
    this.changed.bump();
  }
  liveOf(id: string): Live {
    let l = this.live.get(id);
    if (!l) {
      l = new Live();
      this.live.set(id, l);
    }
    return l;
  }
  getLive(id: string): Live | undefined {
    return this.live.get(id);
  }
  /** A fresh cancel token for a new turn of a finished task. */
  resetLive(id: string): Live {
    const fresh = new Live();
    const old = this.live.get(id);
    if (old) {
      fresh.allowRules = new Set(old.allowRules);
      fresh.queuedSteer = old.queuedSteer.splice(0);
    }
    this.live.set(id, fresh);
    return fresh;
  }
  queue(p: string): Q {
    let q = this.queues.get(p);
    if (!q) {
      q = { running: 0, waiting: [] };
      this.queues.set(p, q);
    }
    return q;
  }
}

function ext(app: App): TaskState {
  return app.ext as TaskState;
}

/** A held queue slot; release() once. */
export class Slot {
  private released = false;
  constructor(
    private app: App,
    private provider: string,
    private task: string,
    private borrowed: boolean,
  ) {}
  release(): void {
    if (this.released) return;
    this.released = true;
    const l = ext(this.app).getLive(this.task);
    if (l) l.slot = null;
    if (this.borrowed) return;
    const q = ext(this.app).queue(this.provider);
    // Hand the slot to the next waiter that is still waiting.
    let w: Waiter | undefined;
    while ((w = q.waiting.shift()) !== undefined) {
      if (w.alive) {
        w.wake();
        return;
      }
    }
    q.running = Math.max(0, q.running - 1);
  }
}

export function queueInfo(app: App, prov: string): any {
  const q = ext(app).queues.get(prov);
  return q ? { running: q.running, queued: q.waiting.length } : { running: 0, queued: 0 };
}

export function queuePosition(app: App, prov: string, task: string): number | null {
  const q = ext(app).queues.get(prov);
  if (!q) return null;
  const i = q.waiting.findIndex((w) => w.task === task);
  return i >= 0 ? i + 1 : null;
}

/** Ancestors of a task (parent first). */
export function ancestors(app: App, id: string): string[] {
  const out: string[] = [];
  let cur = safe(() => taskGet(app.db, id), undefined)?.parent ?? null;
  while (cur !== null) {
    if (out.includes(cur)) break;
    out.push(cur);
    cur = safe(() => taskGet(app.db, cur!), undefined)?.parent ?? null;
  }
  return out;
}

export function ancestorHolding(app: App, id: string, prov: string): string | undefined {
  return ancestors(app, id).find((a) => ext(app).getLive(a)?.slot === prov);
}

/**
 * Wait for a slot on `p` (FIFO). A child whose ancestor holds a slot on the
 * same provider runs in it instead (no parent-waits-on-child deadlock). Throws the reason.
 */
export async function acquire(app: App, p: Provider, task: string, cancel: CancelToken): Promise<Slot> {
  const a = ancestorHolding(app, task, p.name);
  if (a !== undefined) {
    if (!p.parallel) throw new Error(`would_deadlock: ancestor task ${a} holds ${p.name}'s slot and ${p.name} can't run two processes at once`);
    const l = ext(app).getLive(task);
    if (l) l.slot = p.name;
    return new Slot(app, p.name, task, true);
  }
  const q = ext(app).queue(p.name);
  if (q.running < Math.max(p.concurrency, 1) && !q.waiting.length) {
    q.running++;
  } else {
    let wake!: () => void;
    const woke = new Promise<void>((r) => (wake = r));
    const w: Waiter = { task, alive: true, wake };
    q.waiting.push(w);
    ext(app).bump();
    const cancelled = new Promise<'cancelled'>((r) => cancel.onCancel(() => r('cancelled')));
    const r = await Promise.race([woke.then(() => 'ok' as const), cancelled]);
    if (r === 'cancelled') {
      w.alive = false;
      const i = q.waiting.indexOf(w);
      if (i >= 0) q.waiting.splice(i, 1);
      else {
        // Woken and cancelled at once: pass the slot on.
        new Slot(app, p.name, task, false).release();
      }
      throw new Error('cancelled while queued');
    }
  }
  const l = ext(app).getLive(task);
  if (l) l.slot = p.name;
  return new Slot(app, p.name, task, false);
}

/** Take a slot without waiting (a reattached task is already running). */
export function forceSlot(app: App, p: Provider, task: string): Slot {
  ext(app).queue(p.name).running++;
  const l = ext(app).getLive(task);
  if (l) l.slot = p.name;
  return new Slot(app, p.name, task, false);
}

export function setState(app: App, id: string, state: string): void {
  safe(() => taskSet(app.db, id, 'state', state), undefined);
  ext(app).bump();
}

export function emit(app: App, v: any): void {
  ext(app).events.send(v);
}

// ---------- the task runner ----------

export interface TurnPlan {
  targets: Target[];
  skips: Skip[];
  direct: boolean;
  mode: Mode | null;
  resume: string | null;
  /** No session id: use the provider's [continue] args. */
  continue_last: boolean;
  prep: Prepared;
}

/** Per-task MCP config so the task's CLI can call Relay (approve, child tasks). */
function writeMcpConfig(app: App, p: Provider, task: string, dir: string): string {
  const key = newKey();
  app.db.addKey(`task:${task}`, key, 'task', task);
  const base = p.relay_url ?? `http://127.0.0.1:${app.port}`;
  const cfg = { mcpServers: { relay: { type: 'http', url: `${base.replace(/\/+$/, '')}/mcp`, headers: { Authorization: `Bearer ${key}` } } } };
  const f = path.join(dir, 'relay-mcp.json');
  fs.writeFileSync(f, toJson(cfg));
  return f;
}

export function spawnTurn(app: App, task: string, n: number, prompt: string, plan: TurnPlan): void {
  void runTurn(app, task, n, prompt, plan).catch((e) => console.error(`task ${task} turn ${n}: ${e?.stack ?? e}`));
}

async function snapshotOf(cwd: string): Promise<changes.Snapshot | undefined> {
  try {
    return await changes.snapshot(cwd);
  } catch {
    return undefined;
  }
}

export async function runTurn(app: App, task: string, n: number, prompt: string, plan: TurnPlan): Promise<void> {
  const live = ext(app).liveOf(task);
  const dir = app.paths.taskDir(task);
  try {
    fs.mkdirSync(dir, { recursive: true });
  } catch {
    /* ignore */
  }
  const row = safe(() => taskGet(app.db, task), undefined);
  if (!row) return;
  const cwd = row.cwd;
  safe(() => turnSet(app.db, task, n, 'started', now()), undefined);
  append(path.join(dir, 'output.log'), `\n=== turn ${n} ===\n`);
  const before = await snapshotOf(cwd);
  if (before) safe(() => turnSet(app.db, task, n, 'before', changes.snapshotJson(before)), undefined);
  let res: ExecResult | string;
  try {
    res = await app.execute(plan.targets, plan.skips, plan.direct, plan.mode, 'task', task, (t, choice) =>
      runOne(app, task, n, prompt, plan.resume, plan.continue_last, cwd, dir, live, plan.prep, t, choice),
    );
  } catch (e: any) {
    res = e?.message ?? String(e);
  }
  await finishTurn(app, task, n, row, res);
}

/**
 * Everything after a turn's run: snapshot, records, schema retries,
 * auto-compact, final state and notice. Also used after reattaching.
 * `res` is the result, or the error text.
 */
export async function finishTurn(app: App, task: string, n: number, row: TaskRow, res: ExecResult | string): Promise<void> {
  const after = await snapshotOf(row.cwd);
  if (after) safe(() => turnSet(app.db, task, n, 'after', changes.snapshotJson(after)), undefined);
  safe(() => app.db.revokeTaskKeys(task), undefined);
  try {
    fs.rmSync(path.join(app.paths.taskDir(task), 'relay-mcp.json'), { force: true });
  } catch {
    /* ignore */
  }
  const l = ext(app).getLive(task);
  if (l) {
    l.steer?.close();
    l.steer = null;
    l.pid = null;
  }
  let schema: any = undefined;
  if (row.schema !== null) {
    try {
      schema = JSON.parse(row.schema);
    } catch {
      schema = undefined;
    }
  }
  let retryWith: string | null = null;
  let state: string;
  let error: string | null;
  if (typeof res !== 'string') {
    const r = res;
    const f = r.outcome.failure;
    let st = f === null ? 'done' : f.kind === 'cancelled' ? 'cancelled' : 'failed';
    let err = f ? `${f.kind}: ${f.message}` : null;
    let structured: string | null = null;
    if (schema !== undefined && st === 'done') {
      try {
        const v = features.jsonOf(r.outcome);
        features.validate(schema, v);
        structured = compact(v);
      } catch (e: any) {
        const msg = e?.message ?? String(e);
        const all = safe(() => turns(app.db, task), []);
        let retries = 0;
        for (let i = all.length - 1; i >= 0 && all[i].kind === 'schema_retry'; i--) retries++;
        if (retries < features.SCHEMA_RETRIES && r.outcome.session !== null) {
          retryWith = `Your answer did not match the required JSON Schema: ${msg}\nReply again with only the corrected JSON value.`;
        } else {
          st = 'failed';
          err = `schema_invalid after ${features.SCHEMA_RETRIES} retries: ${msg}`;
        }
      }
    }
    safe(() => turnFinish(app.db, task, n, st, r.outcome, r.provider, r.model, r.skipped, structured), undefined);
    safe(() => taskSet(app.db, task, 'provider', r.provider), undefined);
    safe(() => taskSet(app.db, task, 'model', r.model), undefined);
    safe(() => taskSet(app.db, task, 'mode', r.mode), undefined);
    if (r.outcome.session !== null) safe(() => taskSet(app.db, task, 'session', r.outcome.session), undefined);
    state = st;
    error = err;
  } else {
    const o = failOutcome('error', res);
    const cancelled = ext(app).getLive(task)?.cancel.isCancelled ?? false;
    const st = cancelled ? 'cancelled' : 'failed';
    safe(() => turnFinish(app.db, task, n, st, o, '', null, [], null), undefined);
    state = st;
    error = res;
  }
  safe(() => taskSet(app.db, task, 'error', error), undefined);
  // Follow-up turns that finish the task themselves.
  if (retryWith !== null) {
    const r = safe(() => taskGet(app.db, task), undefined);
    if (r) {
      r.state = 'done';
      const { startTurn } = await import('./taskTools.js');
      try {
        startTurn(app, r, retryWith, 'schema_retry');
        return;
      } catch {
        /* fall through */
      }
    }
  }
  if (state === 'done') {
    const { maybeAutoCompact } = await import('./sessions.js');
    if (await maybeAutoCompact(app, task)) return;
  }
  setState(app, task, state);
  const all = safe(() => turns(app.db, task), []);
  let answer: string | null = null;
  for (let i = all.length - 1; i >= 0; i--) {
    if (all[i].kind !== 'compact' && all[i].answer !== null) {
      answer = all[i].answer;
      break;
    }
  }
  notice(app, task, state, answer, error);
}

/** Logs (secrets redacted), cancel, steering, pid and session callbacks for a task run. */
function taskControl(app: App, task: string, p: Provider, live: Live, dir: string, steer: SteerChannel | null): [RunControl, Batcher] {
  const outLog = path.join(dir, 'output.log');
  const evLog = path.join(dir, 'events.jsonl');
  const secretVals: string[] = [];
  for (const v of Object.values(p.env)) {
    if (!v.startsWith('cred:')) continue;
    try {
      const s = secrets.resolve(v);
      if (Buffer.byteLength(s) >= 4) secretVals.push(s);
    } catch {
      /* skip */
    }
  }
  const redact = (s: string) => {
    for (const x of secretVals) s = s.split(x).join('[redacted]');
    return s;
  };
  // Live text for `/events?task=`: what goes into output.log, with its byte position there.
  const liveText = new Batcher((c) => {
    ext(app).text.send({ event: 'text', task_id: task, offset: c.offset, next: c.next, text: c.text });
  });
  const log: LogSink = (stream, text0) => {
    const text = redact(text0);
    let out: string;
    if (stream === 'event') {
      append(evLog, `${text}\n`);
      return;
    } else if (stream === 'stderr') {
      out = text
        .split('\n')
        .filter((l, i, a) => !(i === a.length - 1 && l === ''))
        .map((l) => `[stderr] ${l.replace(/\r$/, '')}\n`)
        .join('');
    } else out = text;
    const at = fileLen(outLog);
    append(outLog, out);
    liveText.push(at, out);
  };
  const ctl: RunControl = {
    cancel: live.cancel.child(),
    steer,
    log,
    on_pid: (pid) => {
      live.pid = pid;
    },
    extend: () => live.extendMs,
    on_session: (s) => {
      safe(() => taskSet(app.db, task, 'session', s), undefined);
    },
  };
  return [ctl, liveText];
}

function steerFor(p: Provider, live: Live): SteerChannel | null {
  if (p.steer?.mode === 'stdin-jsonl') {
    const ch = new SteerChannel();
    live.steer = ch;
    return ch;
  }
  return null;
}

/**
 * Pick a task back up after a Relay restart: its agent host kept running
 * (or finished meanwhile); follow its files to the end and finish the turn.
 */
async function reattachTurn(app: App, row: TaskRow, n: number, hostDir: string): Promise<void> {
  const task = row.id;
  const fail = (msg: string) => {
    safe(() => taskSet(app.db, task, 'error', msg), undefined);
    safe(() => turnSet(app.db, task, n, 'state', 'failed'), undefined);
    setState(app, task, 'failed');
  };
  const meta = host.loadMeta(hostDir);
  if (!meta) return fail("relay restarted and the task's run notes are missing");
  let p: Provider;
  try {
    p = cfgProvider(app.config(), meta.provider);
  } catch (e: any) {
    return fail(`relay restarted and can't reattach: ${e.message}`);
  }
  const live = ext(app).liveOf(task);
  const slot = forceSlot(app, p, task);
  setState(app, task, 'running');
  append(path.join(app.paths.taskDir(task), 'output.log'), '\n[relay restarted; reattached to the running agent]\n');
  const steer = steerFor(p, live);
  const dir = app.paths.taskDir(task);
  const [ctl, batch] = taskControl(app, task, p, live, dir, steer);
  const replay: [number, number] = [fileLen(path.join(hostDir, 'stdout.log')), fileLen(path.join(hostDir, 'stderr.log'))];
  const vars = run.baseVars(p, meta.model, meta.cwd);
  const out = await host.collect(hostDir, p, vars, meta, ctl, replay);
  await batch.close();
  slot.release();
  if (out.failure?.kind === 'cancelled') {
    const session = out.session ?? safe(() => taskGet(app.db, task), undefined)?.session ?? null;
    await runCancelCmd(p, task, session, live.pid);
  }
  const model = out.model ?? meta.model;
  safe(
    () =>
      app.db.logCall({
        provider: p.name,
        model: model ?? '',
        kind: 'task',
        task_id: task,
        duration_ms: out.duration_ms,
        tokens_in: out.tokens_in,
        tokens_out: out.tokens_out,
        ok: out.failure === null,
        error: out.failure ? `${out.failure.kind}: ${out.failure.message}` : null,
      }),
    undefined,
  );
  let mode: Mode | null = null;
  const m = meta.extra?.mode;
  if (typeof m === 'string') {
    try {
      mode = parseMode(m);
    } catch {
      mode = null;
    }
  }
  const res: ExecResult = { outcome: out, provider: p.name, model, mode, skipped: [], note: 'reattached after a Relay restart' };
  await finishTurn(app, task, n, row, res);
}

/** Start a turn again that was still waiting in a queue when Relay stopped. */
async function requeue(app: App, row: TaskRow, turn: TurnRow): Promise<void> {
  const cfg = app.config();
  let mode: Mode | null = null;
  if (row.mode_req !== null) {
    try {
      mode = parseMode(row.mode_req);
    } catch {
      mode = null;
    }
  }
  let atts: string[] = [];
  try {
    const v = row.attachments !== null ? JSON.parse(row.attachments) : [];
    if (Array.isArray(v) && v.every((x) => typeof x === 'string')) atts = v;
  } catch {
    atts = [];
  }
  let schema: any = null;
  try {
    schema = row.schema !== null ? JSON.parse(row.schema) : null;
  } catch {
    schema = null;
  }
  const failWith = (msg: string) => {
    safe(() => taskSet(app.db, row.id, 'error', msg), undefined);
    setState(app, row.id, 'failed');
  };
  let prep: Prepared;
  try {
    prep = Prepared.make(atts.map((p) => ({ path: p })), schema);
  } catch (e: any) {
    return failWith(`relay restarted and can't requeue: ${e.message}`);
  }
  let plan: TurnPlan;
  if (turn.n === 1) {
    try {
      const [targets, skips, direct] = await app.targets(cfg, row.req_provider, row.req_model, row.route);
      plan = { targets, skips, direct, mode, resume: row.adopted ? row.session : null, continue_last: false, prep };
    } catch (e: any) {
      return failWith(`relay restarted and can't requeue: ${e.message}`);
    }
  } else {
    const p = row.provider !== null ? cfg.providers.get(row.provider) : undefined;
    if (!p) return failWith("relay restarted and the task's provider is gone");
    const continue_last = row.session === null && p.continue !== null;
    plan = { targets: [{ provider: p, model: row.model }], skips: [], direct: true, mode, resume: row.session, continue_last, prep };
  }
  ext(app).liveOf(row.id);
  await runTurn(app, row.id, turn.n, turn.prompt, plan);
}

async function runOne(
  app: App,
  task: string,
  n: number,
  prompt0: string,
  resume: string | null,
  continueLast: boolean,
  cwd: string,
  dir: string,
  live: Live,
  prep: Prepared,
  t: Target,
  choice: ModeChoice,
): Promise<Outcome> {
  const p = t.provider;
  try {
    prep.supports(p);
  } catch (e: any) {
    return failOutcome('config', e.message);
  }
  safe(() => taskSet(app.db, task, 'provider', p.name), undefined);
  setState(app, task, 'queued');
  let slot: Slot;
  try {
    slot = await acquire(app, p, task, live.cancel);
  } catch (e: any) {
    const msg = e.message as string;
    return failOutcome(msg.startsWith('would_deadlock') ? 'config' : 'cancelled', msg);
  }
  safe(() => taskSet(app.db, task, 'provider', p.name), undefined);
  safe(() => taskSet(app.db, task, 'model', t.model ?? p.model?.default ?? null), undefined);
  safe(() => turnSet(app.db, task, n, 'provider', p.name), undefined);
  safe(() => turnSet(app.db, task, n, 'state', 'running'), undefined);
  safe(() => taskSet(app.db, task, 'mode', choice.mode), undefined);
  // Say so when the requested mode was lowered by the provider's `max`.
  const requested = safe(() => taskGet(app.db, task), undefined)?.mode_req ?? null;
  if (requested !== null && choice.mode !== null && requested !== choice.mode) {
    append(
      path.join(dir, 'output.log'),
      `[relay] mode ${requested} was requested; ${p.name} runs with ${choice.mode} (its max is ${p.permissions?.max ?? 'auto'})\n`,
    );
  }
  setState(app, task, 'running');
  emit(app, { event: 'task', task_id: task, state: 'running', provider: p.name, model: t.model });

  const section = [...choice.args];
  const vars: [string, string][] = [['task', task]];
  const fail = (kind: run.FailKindName, msg: string) => {
    slot.release();
    return failOutcome(kind, msg);
  };
  if (p.needs_input) {
    try {
      const f = writeMcpConfig(app, p, task, dir);
      vars.push(['relay_mcp_config', f]);
      section.push(...p.needs_input.args);
    } catch (e: any) {
      return fail('config', `can't write the task's MCP config: ${e.message}`);
    }
  }
  if (resume !== null) {
    vars.push(['session', resume]);
    if (p.resume) section.push(...p.resume.args);
    else return fail('config', `${p.name} has no [resume] section`);
  } else if (continueLast) {
    if (p.continue) section.push(...p.continue.args);
    else return fail('config', `${p.name} has no [continue] section`);
  }
  const work = path.join(dir, `turn-${n}`);
  let prompt: string;
  let blocks: any[];
  try {
    [prompt, blocks] = prep.apply(p, prompt0, work, section, vars);
  } catch (e: any) {
    return fail('config', e.message);
  }
  const steer = steerFor(p, live);
  const [ctl, batch] = taskControl(app, task, p, live, dir, steer);
  const req: run.RunRequest = {
    provider: p,
    model: t.model,
    prompt,
    cwd,
    section_args: section,
    vars,
    extra_blocks: blocks,
    env: {},
    work_dir: work,
    timeout_ms: p.timeout_s * 1000,
    structured_spec: prep.structuredSpec(p),
    host_dir: path.join(work, 'host'),
    meta: { mode: choice.mode, turn: n },
  };
  const out = await run.run(req, ctl);
  await batch.close();
  const pid = live.pid;
  slot.release();
  append(path.join(dir, 'output.log'), '\n');
  if (out.failure?.kind === 'cancelled') {
    const session = out.session ?? safe(() => taskGet(app.db, task), undefined)?.session ?? null;
    await runCancelCmd(p, task, session, pid);
  }
  return out;
}

/** The provider's `[cancel]` command, after the process-tree kill. */
async function runCancelCmd(p: Provider, task: string, session: string | null, pid: number | null): Promise<void> {
  const c = p.cancel;
  if (!c) return;
  const vars = run.baseVars(p, null, os.tmpdir());
  vars.set('task', task);
  vars.setOpt('session', session);
  vars.setOpt('pid', pid !== null ? String(pid) : null);
  let argv: string[];
  try {
    argv = vars.substAll(c.run);
  } catch {
    return;
  }
  let env: Record<string, string> = {};
  try {
    env = run.providerEnv(p, vars);
  } catch {
    env = {};
  }
  try {
    await runCapture(argv, os.tmpdir(), env, 20_000);
  } catch {
    /* ignore */
  }
}

export function notice(app: App, task: string, state: string, answer: string | null, error: string | null): void {
  const row = safe(() => taskGet(app.db, task), undefined);
  const short = takeChars(answer ?? error ?? '', 180);
  emit(app, { event: 'task', task_id: task, state, provider: row?.provider ?? null, summary: short, error });
  const want = (row?.notify ?? true) && app.config().relay.notify;
  if (want && ['done', 'failed', 'needs_input'].includes(state)) {
    const title = `Relay: task ${task.slice(0, 8)} ${state.replace(/_/g, ' ')}`;
    toast(title, short, path.join(app.paths.taskDir(task), 'output.log'));
  }
}

/** Mark tasks left active by a previous run as failed (their processes died with it). */
export async function onStart(app: App): Promise<void> {
  for (const st of ACTIVE) {
    let rows: TaskRow[];
    try {
      rows = taskList(app.db, st, 10_000);
    } catch {
      continue;
    }
    for (const r of rows) {
      const ts = safe(() => turns(app.db, r.id), []);
      let last: TurnRow | undefined;
      for (const t of ts) if (!last || t.n >= last.n) last = t;
      if (!last) {
        safe(() => taskSet(app.db, r.id, 'error', 'relay restarted before the task had a turn'), undefined);
        safe(() => taskSet(app.db, r.id, 'state', 'failed'), undefined);
        continue;
      }
      const hostDir = path.join(app.paths.taskDir(r.id), `turn-${last.n}`, 'host');
      if (host.resumable(hostDir)) {
        // The agent kept running under its host: follow it again.
        console.error(`reattaching task ${r.id} turn ${last.n}`);
        void reattachTurn(app, r, last.n, hostDir);
        continue;
      }
      if ((!fs.existsSync(path.join(hostDir, 'run.json')) && last.started === null) || (r.state === 'queued' && !fs.existsSync(hostDir))) {
        // Never launched (still in a queue): start it again.
        console.error(`requeueing task ${r.id} turn ${last.n}`);
        void requeue(app, r, last);
        continue;
      }
      safe(() => taskSet(app.db, r.id, 'error', 'relay restarted and the agent is gone; continue_task resumes it if it has a session'), undefined);
      safe(() => taskSet(app.db, r.id, 'state', 'failed'), undefined);
      for (const t of ts) if (ACTIVE.includes(t.state)) safe(() => turnSet(app.db, r.id, t.n, 'state', 'failed'), undefined);
    }
  }
  const { startScheduler } = await import('./extras.js');
  startScheduler(app);
}

// ---------- needs_input ----------

export function isInSubtree(app: App, root: string, id: string): boolean {
  return id === root || ancestors(app, id).includes(root);
}

/** The CLI's permission-prompt hook. Waits until `respond` or timeout (deny). */
export async function approve(app: App, task: string, tool: string, input: any): Promise<any> {
  const live = ext(app).liveOf(task);
  const inputS = compact(input);
  if (live.allowRules.has(tool)) {
    safe(() => decisionLog(app.db, task, tool, inputS, 'allow (allow_session rule)', 'relay'), undefined);
    return { behavior: 'allow', updatedInput: input };
  }
  let answerFn!: (a: [string, string] | null) => void;
  const answered = new Promise<[string, string] | null>((r) => (answerFn = r));
  let handledFn!: () => void;
  const handled = new Promise<void>((r) => (handledFn = r));
  const question = { tool, input, asked_at: now() };
  ext(app).pending.set(task, {
    question,
    answer: (a, by) => {
      answerFn([a, by]);
      return handled;
    },
  });
  setState(app, task, 'needs_input');
  const preview = takeChars(`${tool}: ${inputS}`, 160);
  notice(app, task, 'needs_input', `wants to use ${preview}`, null);
  const timeout = app.config().relay.needs_input_timeout_s;
  const started = Date.now();
  const cancel = live.cancel;
  let timer: NodeJS.Timeout | undefined;
  const answer = await Promise.race([
    answered,
    new Promise<null>((r) => (timer = setTimeout(() => r(null), timeout * 1000))),
    new Promise<[string, string]>((r) => cancel.onCancel(() => r(['deny', 'cancel']))),
  ]);
  clearTimeout(timer);
  ext(app).pending.delete(task);
  live.extendMs += Date.now() - started;
  const [ans, by] = answer ?? ['deny', `timeout after ${timeout}s`];
  safe(() => decisionLog(app.db, task, tool, inputS, ans, by), undefined);
  if (!live.cancel.isCancelled) setState(app, task, 'running');
  handledFn();
  switch (ans) {
    case 'allow':
      return { behavior: 'allow', updatedInput: input };
    case 'allow_session':
      live.allowRules.add(tool);
      return { behavior: 'allow', updatedInput: input };
    case 'deny':
      return { behavior: 'deny', message: `The user denied this (${by}).` };
    default:
      return { behavior: 'deny', message: `The user answered instead of allowing: ${ans}` };
  }
}
