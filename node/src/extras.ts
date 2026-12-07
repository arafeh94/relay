// Scheduling and cli_extras (R4).
// A schedule is a stored run_task. One-shot (`at`) or `cron` (local time,
// 5 fields). A run missed while the PC was off runs once at startup.

import { Cron } from 'croner';
import fs from 'node:fs';
import os from 'node:os';
import type { App } from './app.js';
import { cfgProvider } from './app.js';
import { parseTimeText } from './matcher.js';
import * as run from './run.js';
import { runCapture } from './spawn.js';
import { RunTaskArgs, startTask } from './taskTools.js';
import { Caller, parseModeOpt, ToolCtx, Tools } from './toolkit.js';
import { compact, homeDir, now, parseTime, rfc3339Local, rfc3339Utc, toJson, uuidSimple } from './util.js';

const SCHEMA = `
CREATE TABLE IF NOT EXISTS schedules(
  id TEXT PRIMARY KEY, created TEXT NOT NULL, args TEXT NOT NULL, at TEXT, cron TEXT,
  next_run TEXT, last_run TEXT, last_task TEXT, last_error TEXT, enabled INTEGER NOT NULL DEFAULT 1, caller TEXT);
`;

export function migrate(app: App): void {
  try {
    app.db.execBatch(SCHEMA);
  } catch {
    /* ignore */
  }
}

/** "2026-12-01T09:00:00Z", "2026-12-01 09:00" (local), "9am", "in 2h", "45m". Throws the error text. */
export function parseAt(s: string): Date {
  let t = s.trim();
  while (t.startsWith('in ')) t = t.slice(3);
  t = t.trim();
  const m = /^(\d{4})-(\d{2})-(\d{2})[ T](\d{2}):(\d{2})(?::(\d{2}))?$/.exec(t);
  if (m) {
    const [, y, mo, d, h, mi, se] = m;
    const dt = new Date(+y, +mo - 1, +d, +h, +mi, se !== undefined ? +se : 0, 0);
    if (dt.getMonth() === +mo - 1 && dt.getDate() === +d && +h < 24 && +mi < 60 && (se === undefined || +se < 60)) return dt;
  }
  const r = parseTimeText(t, new Date());
  if (!r) throw new Error(`can't read the time '${s}' (try 2026-12-01 09:00, 9am, or in 30m)`);
  return r;
}

export function nextCron(expr: string, after: Date): Date {
  let c: Cron;
  try {
    if (expr.trim().split(/\s+/).length !== 5) throw new Error('Pattern has to consist of five parts');
    c = new Cron(expr, { paused: true });
  } catch (e: any) {
    throw new Error(`bad cron '${expr}': ${e.message}`);
  }
  const n = c.nextRun(after);
  if (!n) throw new Error(`cron '${expr}': no next occurrence`);
  return n;
}

interface Sched {
  id: string;
  args: string;
  at: string | null;
  cron: string | null;
  next_run: string | null;
  caller: string | null;
}

function due(app: App, t: Date): Sched[] {
  try {
    return app.db.all<Sched>(
      'SELECT id, args, at, cron, next_run, caller FROM schedules WHERE enabled = 1 AND next_run IS NOT NULL AND next_run <= ?1',
      rfc3339Utc(t),
    );
  } catch {
    return [];
  }
}

function runTaskArgsFrom(text: string): RunTaskArgs {
  const v = JSON.parse(text);
  if (!v || typeof v !== 'object' || Array.isArray(v)) throw new Error('invalid type: expected struct RunTaskArgs');
  for (const f of ['prompt', 'cwd']) {
    if (!(f in v)) throw new Error(`missing field \`${f}\``);
    if (typeof v[f] !== 'string') throw new Error(`invalid type: expected a string`);
  }
  return v;
}

/**
 * Run every due schedule once; cron schedules move to their next time after now
 * (so a PC that was off runs a missed schedule once, not once per missed slot).
 */
export async function tick(app: App): Promise<void> {
  for (const s of due(app, new Date())) {
    let args: RunTaskArgs;
    try {
      args = runTaskArgsFrom(s.args);
    } catch (e: any) {
      try {
        app.db.run('UPDATE schedules SET enabled = 0, last_error = ?1 WHERE id = ?2', e.message, s.id);
      } catch {
        /* ignore */
      }
      continue;
    }
    const caller: Caller | null = s.caller !== null ? { name: `schedule:${s.id} (${s.caller})`, kind: 'client', task_id: null } : null;
    let task: string | null = null;
    let err: string | null = null;
    try {
      const v = await startTask(app, { args, caller, resume_session: null, adopted: false, parent_override: null });
      task = typeof v.task_id === 'string' ? v.task_id : null;
    } catch (e: any) {
      err = e.message;
    }
    let next: string | null = null;
    if (s.cron !== null) {
      try {
        next = rfc3339Utc(nextCron(s.cron, new Date()));
      } catch {
        next = null;
      }
    }
    try {
      app.db.run(
        'UPDATE schedules SET last_run = ?1, last_task = COALESCE(?2, last_task), last_error = ?3, next_run = ?4, enabled = ?5 WHERE id = ?6',
        now(),
        task,
        err,
        next,
        next !== null ? 1 : 0,
        s.id,
      );
    } catch {
      /* ignore */
    }
    console.error(`schedule ${s.id} ran: task ${task} error ${err}`);
  }
}

export function startScheduler(app: App): void {
  migrate(app);
  let timer: NodeJS.Timeout | undefined;
  const loop = async () => {
    if (app.shutdown.isCancelled) return;
    try {
      await tick(app);
    } catch (e) {
      console.error(`scheduler: ${e}`);
    }
    if (!app.shutdown.isCancelled) timer = setTimeout(loop, 15_000);
  };
  app.shutdown.onCancel(() => clearTimeout(timer));
  void loop();
}

const TASK_FIELDS = ['prompt', 'cwd', 'provider', 'model', 'route', 'mode', 'isolate', 'attachments', 'schema', 'auto_compact', 'notify'] as const;

export function register(t: Tools, app: App): void {
  t.add('schedule', async (a: RunTaskArgs & { at?: string | null; cron?: string | null }, ctx: ToolCtx) => {
    migrate(app);
    const at = a.at ?? null;
    const cron = a.cron ?? null;
    let next: Date;
    if (at !== null && cron === null) next = parseAt(at);
    else if (at === null && cron !== null) next = nextCron(cron, new Date());
    else throw new Error('give exactly one of `at` or `cron`');
    // Validate what we can now, so a schedule doesn't fail silently later.
    let isDir = false;
    try {
      isDir = fs.statSync(a.cwd).isDirectory();
    } catch {
      isDir = false;
    }
    if (!isDir) throw new Error(`cwd does not exist: ${a.cwd}`);
    const cfg = app.config();
    if (a.provider != null) cfgProvider(cfg, a.provider);
    if (a.route != null && !(a.route in cfg.routes.route)) throw new Error(`unknown route '${a.route}'`);
    parseModeOpt(a.mode ?? null);
    const id = `s${uuidSimple().slice(0, 10)}`;
    const ser: Record<string, any> = {};
    for (const f of TASK_FIELDS) {
      const v = (a as any)[f];
      ser[f] = f === 'attachments' && Array.isArray(v) ? v.map((x: any) => ({ path: x.path })) : v === undefined ? null : v;
    }
    const args = compact(ser);
    const who = ctx.caller?.name ?? null;
    app.db.run(
      'INSERT INTO schedules(id, created, args, at, cron, next_run, caller) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)',
      id,
      now(),
      args,
      at,
      cron,
      rfc3339Utc(next),
      who,
    );
    return toJson({ schedule_id: id, next_run: rfc3339Local(next) });
  });

  t.add('schedules', async () => {
    migrate(app);
    const local = (s: string | null) => {
      const d = parseTime(s);
      return d ? rfc3339Local(d) : null;
    };
    const rows = app.db
      .all<any>('SELECT id, args, at, cron, next_run, last_run, last_task, last_error, enabled FROM schedules ORDER BY created')
      .map((r) => {
        let args: any = null;
        try {
          args = JSON.parse(r.args);
        } catch {
          args = null;
        }
        const g = (k: string) => (args && typeof args === 'object' && !Array.isArray(args) && k in args ? args[k] : null);
        return {
          schedule_id: r.id,
          prompt: g('prompt'),
          cwd: g('cwd'),
          provider: g('provider'),
          route: g('route'),
          at: r.at,
          cron: r.cron,
          next_run: local(r.next_run),
          last_run: local(r.last_run),
          last_task: r.last_task,
          last_error: r.last_error,
          enabled: Number(r.enabled) !== 0,
        };
      });
    return toJson(rows);
  });

  t.add('unschedule', async (a: { schedule_id: string }) => {
    migrate(app);
    const n = app.db.run('DELETE FROM schedules WHERE id = ?1', a.schedule_id);
    if (n === 0) throw new Error(`unknown schedule '${a.schedule_id}'`);
    return toJson({ deleted: a.schedule_id });
  });

  t.add('cli_extras', async (a: { provider: string }) => {
    const p = cfgProvider(app.config(), a.provider);
    const x = p.extras;
    if (!x) throw new Error(`not supported by ${p.name}`);
    const vars = run.baseVars(p, null, os.tmpdir());
    const argv = vars.substAll(x.run);
    const env = run.providerEnv(p, vars);
    const [ok, out, err] = await runCapture(argv, homeDir(), env, 90_000);
    const text = out.trim() ? out : err;
    let parsed: any;
    try {
      parsed = JSON.parse(text.trim());
    } catch {
      parsed = text.trim();
    }
    return toJson({ provider: p.name, ok, command: argv.join(' '), output: parsed });
  });
}
