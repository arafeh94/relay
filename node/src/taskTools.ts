// MCP tools for tasks (R2).

import fs from 'node:fs';
import path from 'node:path';
import type { App } from './app.js';
import { cfgProvider } from './app.js';
import * as changes from './changes.js';
import { Attachment, Prepared } from './features.js';
import { contextWindow, parseMode } from './provider.js';
import * as tasks from './tasks.js';
import { ACTIVE, TaskRow, TurnRow } from './tasks.js';
import { Caller, ToolCtx, Tools, parseModeOpt } from './toolkit.js';
import { compact as toJsonCompact, F64, now, parseTime, takeChars, toJson, toJsonOrdered, uuidSimple } from './util.js';

export interface RunTaskArgs {
  prompt: string;
  cwd: string;
  provider?: string | null;
  model?: string | null;
  route?: string | null;
  mode?: string | null;
  isolate?: boolean | null;
  attachments?: Attachment[] | null;
  schema?: any;
  auto_compact?: boolean | null;
  notify?: boolean | null;
}

export interface NewTask {
  args: RunTaskArgs;
  caller: Caller | null;
  /** Adopt an existing session (resume_session). */
  resume_session: string | null;
  adopted: boolean;
  /** For handoff: the task this one continues from. */
  parent_override: string | null;
}

function shortId(): string {
  return uuidSimple().slice(0, 12);
}

function isDir(p: string): boolean {
  try {
    return fs.statSync(p).isDirectory();
  } catch {
    return false;
  }
}

/**
 * Create a task and start its first turn. Errors that can be known up front
 * (bad cwd, unknown provider, would_deadlock, worktree) are thrown at once.
 */
export async function startTask(app: App, nt: NewTask): Promise<any> {
  const a = nt.args;
  if (!isDir(a.cwd)) throw new Error(`cwd does not exist or is not a folder: ${a.cwd}`);
  const mode = parseModeOpt(a.mode ?? null);
  const cfg = app.config();
  const [targets, skips, direct] = await app.targets(cfg, a.provider ?? null, a.model ?? null, a.route ?? null);
  if (!targets.length && skips.length) throw new Error(`no usable provider: ${skips.map((s) => `${s.target}: ${s.reason}`).join('; ')}`);
  const parent = nt.parent_override ?? nt.caller?.task_id ?? null;
  const id = shortId();
  // A child on a provider that can't run twice, whose ancestor holds it: refuse now.
  if (parent !== null && direct) {
    const p = targets[0].provider;
    if (!p.parallel) {
      const chain = [parent, ...tasks.ancestors(app, parent)];
      const a2 = chain.find((x) => app.ext.getLive(x)?.slot === p.name);
      if (a2 !== undefined) throw new Error(`would_deadlock: ancestor task ${a2} holds ${p.name}'s slot and ${p.name} can't run two processes at once`);
    }
  }
  const schema = a.schema === undefined ? null : a.schema;
  const prep = Prepared.make(a.attachments ?? [], schema);
  const row: TaskRow = {
    ...tasks.emptyTask(),
    id,
    parent,
    created: now(),
    updated: now(),
    state: 'queued',
    route: a.route ?? null,
    req_provider: a.provider ?? null,
    req_model: a.model ?? null,
    mode_req: mode,
    cwd: a.cwd,
    orig_cwd: a.cwd,
    notify: a.notify ?? true,
    auto_compact: a.auto_compact ?? false,
    caller: nt.caller?.name ?? null,
    attachments: a.attachments ? JSON.stringify(a.attachments.map((x) => x.path)) : null,
    schema: schema !== null ? compactValue(schema) : null,
    session: nt.resume_session,
    adopted: nt.adopted,
  };
  if (a.isolate ?? false) {
    const dest = path.join(app.paths.worktrees(), id);
    const [wt, runDir] = await changes.worktreeAdd(a.cwd, dest, id);
    row.cwd = runDir;
    row.worktree = wt.path;
    row.branch = wt.branch;
    row.base_branch = wt.base_branch;
    row.repo = wt.repo;
  }
  tasks.taskInsert(app.db, row);
  tasks.turnInsert(app.db, id, 1, a.prompt, 'turn');
  try {
    fs.mkdirSync(app.paths.taskDir(id), { recursive: true });
  } catch {
    /* ignore */
  }
  app.ext.liveOf(id);
  app.ext.bump();
  tasks.spawnTurn(app, id, 1, a.prompt, { targets, skips, direct, mode, resume: nt.resume_session, continue_last: false, prep });
  return { task_id: id, state: 'queued', cwd: row.cwd, branch: row.branch, parent: row.parent };
}

function compactValue(v: any): string {
  // Value::to_string(): keys sorted, compact.
  return toJsonCompact(v);
}


/** Start another turn of an existing task in its session (pinned provider/model). Throws the reason. */
export function startTurn(app: App, row: TaskRow, prompt0: string, kind: string): number {
  if (ACTIVE.includes(row.state)) throw new Error(`task ${row.id} is ${row.state}; wait for it, steer it, or cancel it first`);
  const cfg = app.config();
  const pname = row.provider;
  if (pname === null) throw new Error('task never ran on a provider');
  const p = cfgProvider(cfg, pname);
  // A known session id resumes exactly that session; without one, a provider's
  // [continue] (e.g. "the last session in this folder") is used instead.
  const session = p.resume !== null ? row.session : null;
  const continueLast = session === null && p.continue !== null;
  if (session === null && !continueLast) {
    if (row.session !== null && p.resume === null) throw new Error(`${pname} has no [resume] or [continue] section`);
    throw new Error(`task ${row.id} has no session id and ${pname} has no [continue], so it can't continue (try handoff)`);
  }
  const ts = tasks.turns(app.db, row.id);
  const n = ts.reduce((m, t) => Math.max(m, t.n), 0) + 1;
  const live = app.ext.resetLive(row.id);
  const queued: string[] = live.queuedSteer.splice(0);
  const prompt = queued.length ? `${queued.map((m) => `(message sent while you were working: ${m})`).join('\n')}\n\n${prompt0}` : prompt0;
  tasks.turnInsert(app.db, row.id, n, prompt, kind);
  try {
    tasks.taskSet(app.db, row.id, 'error', null);
  } catch {
    /* ignore */
  }
  tasks.setState(app, row.id, 'queued');
  const mode = row.mode_req !== null ? parseMode(row.mode_req) : null;
  tasks.spawnTurn(app, row.id, n, prompt, {
    targets: [{ provider: p, model: row.model }],
    skips: [],
    direct: true,
    mode,
    resume: session,
    continue_last: continueLast,
    prep: Prepared.none(),
  });
  return n;
}

export function getRow(app: App, id: string): TaskRow {
  const r = tasks.taskGet(app.db, id);
  if (!r) throw new Error(`unknown task '${id}'`);
  return r;
}

function contextMeter(app: App, row: TaskRow, ts: TurnRow[]): any {
  let used: number | null = null;
  for (let i = ts.length - 1; i >= 0; i--)
    if (ts[i].context !== null) {
      used = ts[i].context;
      break;
    }
  if (used === null)
    for (let i = ts.length - 1; i >= 0; i--)
      if (ts[i].tokens_in > 0) {
        used = ts[i].tokens_in;
        break;
      }
  const p = row.provider !== null ? app.config().providers.get(row.provider) : undefined;
  const window = p ? contextWindow(p, row.model) : null;
  if (used !== null && window !== null && window > 0) return { used, window, pct: new F64(Math.round((used / window) * 1000) / 10) };
  if (used !== null) return { used, window: null, pct: null };
  return null;
}

export async function changesOf(row: TaskRow, ts: TurnRow[], all: boolean, diff: boolean): Promise<changes.Changes> {
  const pick = ts.filter((t) => t.before !== null);
  if (!pick.length) throw new Error("no snapshot yet (the task hasn't started)");
  const last = pick[pick.length - 1];
  const first = all ? pick[0] : last;
  const parse = (s: string) => {
    const v = changes.parseSnapshot(s);
    if (!v) throw new Error('invalid snapshot');
    return v;
  };
  const before = parse(first.before!);
  const after = last.after !== null ? parse(last.after) : await changes.snapshot(row.cwd);
  return changes.compare(before, after, diff);
}

function cap(list: string[]): any {
  return list.length > 50 ? { count: list.length, first: list.slice(0, 50) } : list;
}

function changesJson(c: changes.Changes): string {
  return toJsonOrdered({ added: c.added, modified: c.modified, deleted: c.deleted, diff: c.diff, note: c.note });
}

export function register(t: Tools, app: App): void {
  t.add('run_task', async (a: RunTaskArgs, ctx: ToolCtx) =>
    toJson(await startTask(app, { args: a, caller: ctx.caller, resume_session: null, adopted: false, parent_override: null })),
  );

  t.add('task_status', async (a: { task_id: string }) => {
    const row = getRow(app, a.task_id);
    const ts = safeTurns(app, row.id);
    const pending = app.ext.pending.get(row.id)?.question ?? null;
    const position = row.provider !== null ? tasks.queuePosition(app, row.provider, row.id) : null;
    const created = parseTime(row.created);
    const elapsed = created ? Math.trunc((Date.now() - created.getTime()) / 1000) : null;
    const children = safe(() => tasks.taskChildren(app.db, row.id), []).map((c) => ({ task_id: c.id, state: c.state }));
    const last = ts[ts.length - 1];
    return toJson({
      task_id: row.id, state: row.state, provider: row.provider, model: row.model, mode: row.mode, mode_requested: row.mode_req,
      cwd: row.cwd, branch: row.branch, session: row.session, parent: row.parent, children, caller: row.caller,
      elapsed_s: elapsed, turns: ts.length, turn_state: last ? last.state : null,
      queue_position: position, context: contextMeter(app, row, ts),
      pending_question: pending, error: row.error,
    });
  });

  t.add('task_result', async (a: { task_id: string; wait_s?: number | null; all?: boolean | null }) => {
    const deadline = Date.now() + Math.min(a.wait_s ?? 0, 3600) * 1000;
    let row: TaskRow;
    for (;;) {
      row = getRow(app, a.task_id);
      if (!['queued', 'running'].includes(row.state) || Date.now() >= deadline) break;
      await app.ext.changed.wait(deadline);
    }
    const ts = safeTurns(app, row.id);
    const all = a.all ?? false;
    let last: TurnRow | undefined;
    for (let i = ts.length - 1; i >= 0; i--)
      if (ts[i].kind !== 'compact') {
        last = ts[i];
        break;
      }
    const tin = all ? ts.reduce((s, x) => s + x.tokens_in, 0) : (last?.tokens_in ?? 0);
    const tout = all ? ts.reduce((s, x) => s + x.tokens_out, 0) : (last?.tokens_out ?? 0);
    let ch: changes.Changes | null = null;
    if (!ACTIVE.includes(row.state)) {
      try {
        ch = await changesOf(row, ts, all, false);
      } catch {
        ch = null;
      }
    }
    const pending = app.ext.pending.get(row.id)?.question ?? null;
    const parse = (s: string | null | undefined) => {
      if (s === null || s === undefined) return null;
      try {
        return JSON.parse(s);
      } catch {
        return null;
      }
    };
    return toJson({
      task_id: row.id, state: row.state,
      answer: last?.answer ?? null,
      json: parse(last?.structured),
      provider: row.provider, model: row.model, mode: row.mode,
      tokens_in: tin, tokens_out: tout,
      changes: ch ? { added: cap(ch.added), modified: cap(ch.modified), deleted: cap(ch.deleted), note: ch.note ?? null } : null,
      branch: row.branch, session: row.session,
      skipped: parse(last?.skipped),
      pending_question: pending,
      error: row.error,
      hint: row.state === 'failed' ? 'continue_task to retry in the same session, or handoff to another provider' : null,
    });
  });

  t.add('task_log', async (a: { task_id: string; since?: number | null; stream?: string | null }) => {
    const row = getRow(app, a.task_id);
    const file = a.stream === 'events' ? 'events.jsonl' : 'output.log';
    let data: Buffer;
    try {
      data = fs.readFileSync(path.join(app.paths.taskDir(row.id), file));
    } catch {
      data = Buffer.alloc(0);
    }
    const since = Math.min(a.since ?? 0, data.length);
    let end = Math.min(since + 64 * 1024, data.length);
    while (end < data.length && end > since && (data[end] & 0xc0) === 0x80) end--;
    const text = data.subarray(since, end).toString('utf8');
    return toJson({ task_id: row.id, state: row.state, text, next: end, more: end < data.length });
  });

  t.add('task_changes', async (a: { task_id: string; diff?: boolean | null; all?: boolean | null }) => {
    const row = getRow(app, a.task_id);
    const ts = safeTurns(app, row.id);
    return changesJson(await changesOf(row, ts, a.all ?? false, a.diff ?? false));
  });

  t.add('tasks', async (a: { state?: string | null; limit?: number | null }) => {
    const rows = tasks.taskList(app.db, a.state ?? null, a.limit ?? 30);
    return toJson(
      rows.map((r) => {
        const ts = safeTurns(app, r.id);
        const prompt = ts.length ? takeChars(ts[0].prompt, 120) : '';
        return { task_id: r.id, state: r.state, provider: r.provider, model: r.model, created: r.created, parent: r.parent, turns: ts.length, prompt, branch: r.branch };
      }),
    );
  });

  t.add('cancel', async (a: { task_id: string }, ctx: ToolCtx) => {
    const row = getRow(app, a.task_id);
    const c = ctx.caller;
    if (c && c.task_id !== null && !tasks.isInSubtree(app, c.task_id, row.id)) throw new Error('a task may only cancel itself or its own children');
    const todo = [row.id];
    const done: string[] = [];
    let id: string | undefined;
    while ((id = todo.pop()) !== undefined) {
      for (const ch of safe(() => tasks.taskChildren(app.db, id!), [])) todo.push(ch.id);
      const r = safe(() => tasks.taskGet(app.db, id!), undefined);
      if (!r || !ACTIVE.includes(r.state)) continue;
      app.ext.getLive(id)?.cancel.cancel();
      const p = app.ext.pending.get(id);
      if (p) {
        app.ext.pending.delete(id);
        void p.answer('deny', 'cancel');
      }
      done.push(id);
    }
    // Wait briefly so the state reflects the kill.
    const deadline = Date.now() + 15_000;
    while (done.some((x) => ACTIVE.includes(safe(() => tasks.taskGet(app.db, x), undefined)?.state ?? ''))) {
      if (!(await app.ext.changed.wait(deadline))) break;
    }
    return toJson({ cancelled: done });
  });

  t.add('continue_task', async (a: { task_id: string; prompt: string }) => {
    const row = getRow(app, a.task_id);
    const n = startTurn(app, row, a.prompt, 'turn');
    return toJson({ task_id: row.id, turn: n, state: 'queued' });
  });

  t.add('respond', async (a: { task_id: string; answer: string }, ctx: ToolCtx) => {
    let by: string;
    const c = ctx.caller;
    if (c) {
      if (c.task_id !== null) {
        if (!tasks.isInSubtree(app, c.task_id, a.task_id)) throw new Error('a task may only answer for itself or its own children');
        by = `task:${c.task_id}`;
      } else by = c.name;
    } else by = 'unknown';
    const p = app.ext.pending.get(a.task_id);
    if (!p) throw new Error(`task ${a.task_id} has no pending question`);
    app.ext.pending.delete(a.task_id);
    // Return only once the task has left needs_input (state back to running,
    // decision logged), so a task_result/task_status right after sees it.
    let timer: NodeJS.Timeout | undefined;
    await Promise.race([p.answer(a.answer.trim(), by), new Promise<void>((r) => (timer = setTimeout(r, 10_000)))]);
    clearTimeout(timer);
    return toJson({ task_id: a.task_id, answered: a.answer });
  });

  t.add('approve', async (a: { tool_name: string; input?: any; tool_use_id?: string | null }, ctx: ToolCtx) => {
    const task = ctx.caller?.task_id ?? null;
    if (task === null) throw new Error('approve is only for a task\'s own CLI (per-task key)');
    const r = await tasks.approve(app, task, a.tool_name, a.input === undefined || a.input === null ? {} : a.input);
    return toJsonCompact(r);
  });

  t.add('task_merge', async (a: { task_id: string }) => {
    const row = getRow(app, a.task_id);
    if (ACTIVE.includes(row.state)) throw new Error(`task is ${row.state}; wait for it first`);
    if (row.worktree === null || row.branch === null || row.base_branch === null || row.repo === null)
      throw new Error('not an isolated task (or already merged/discarded)');
    const msg = await changes.worktreeMerge(row.repo, row.worktree, row.branch, row.base_branch, row.id);
    await changes.worktreeDiscard(row.repo, row.worktree, row.branch);
    safe(() => tasks.taskSet(app.db, row.id, 'worktree', null), undefined);
    safe(() => tasks.taskSet(app.db, row.id, 'cwd', row.orig_cwd), undefined);
    return toJson({ task_id: row.id, result: msg, worktree_removed: true });
  });

  t.add('task_discard', async (a: { task_id: string }) => {
    const row = getRow(app, a.task_id);
    if (ACTIVE.includes(row.state)) throw new Error(`task is ${row.state}; cancel it first`);
    if (row.worktree === null || row.branch === null || row.repo === null) throw new Error('not an isolated task (or already merged/discarded)');
    await changes.worktreeDiscard(row.repo, row.worktree, row.branch);
    safe(() => tasks.taskSet(app.db, row.id, 'worktree', null), undefined);
    safe(() => tasks.taskSet(app.db, row.id, 'cwd', row.orig_cwd), undefined);
    return toJson({ task_id: row.id, discarded: true });
  });

  t.add('task_delete', async (a: { task_id: string }) => {
    const row = getRow(app, a.task_id);
    // the task and every continuation below it
    const all = [row];
    for (let i = 0; i < all.length; i++) all.push(...safe(() => tasks.taskChildren(app.db, all[i].id), []));
    const busy = all.find((r) => ACTIVE.includes(r.state));
    if (busy) throw new Error(`task ${busy.id} is ${busy.state}; cancel it first`);
    const deleted: string[] = [];
    for (const r of [...all].reverse()) {
      if (r.worktree !== null && r.branch !== null && r.repo !== null) {
        try {
          await changes.worktreeDiscard(r.repo, r.worktree, r.branch);
        } catch {
          // the worktree may be gone already
        }
      }
      tasks.taskDelete(app.db, r.id);
      fs.rmSync(app.paths.taskDir(r.id), { recursive: true, force: true });
      deleted.push(r.id);
    }
    return toJson({ deleted: deleted.reverse() });
  });

  t.add('task_decisions', async (a: { task_id: string }) => toJson(tasks.decisions(app.db, a.task_id)));
}

function safe<T>(f: () => T, def: T): T {
  try {
    return f();
  } catch {
    return def;
  }
}

function safeTurns(app: App, id: string): TurnRow[] {
  return safe(() => tasks.turns(app.db, id), []);
}
