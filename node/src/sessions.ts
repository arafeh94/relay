// Sessions, transcripts, btw, steer, slash, handoff, usage, auto-compact (R3).
// Session/transcript/usage formats come from small named parsers referenced
// in provider files (`claude-jsonl`, `opencode-cli`, `deepcode-jsonl`,
// `opencode-stats`) or the generic `files` source.

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type { App } from './app.js';
import { cfgProvider } from './app.js';
import { Prepared } from './features.js';
import { globFiles } from './glob.js';
import { resolve as resolveMode } from './perms.js';
import { contextWindow, Provider } from './provider.js';
import * as run from './run.js';
import { runCapture } from './spawn.js';
import { changesOf, getRow, startTask, startTurn } from './taskTools.js';
import * as tasks from './tasks.js';
import { ACTIVE, TaskRow } from './tasks.js';
import { Vars } from './template.js';
import { parseModeOpt, ToolCtx, Tools } from './toolkit.js';
import { askInner, oneShot } from './tools.js';
import { append, cmpStr, debugList, F64, homeDir, rfc3339Utc, takeChars, toJson, toJsonOrdered, uuidSimple } from './util.js';

export interface SessionInfo {
  id: string;
  cwd: string | null;
  first_prompt: string | null;
  last_activity: string | null;
  title?: string;
}

export interface Msg {
  role: string;
  text: string;
}

function expand(p: string): string {
  if (p.startsWith('~/') || p.startsWith('~\\')) return path.join(homeDir(), p.slice(2));
  return p;
}

/** Claude Code's config dir (CLAUDE_CONFIG_DIR or ~/.claude). */
export function claudeDir(): string {
  const v = process.env.CLAUDE_CONFIG_DIR;
  return v ? v : path.join(homeDir(), '.claude');
}

/**
 * Claude Code's config folder for this provider: its own `[env]
 * CLAUDE_CONFIG_DIR` (a profile such as claude-work), else Relay's
 * CLAUDE_CONFIG_DIR, else ~/.claude.
 */
export function claudeDirFor(p: Provider): string {
  const v = p.env.CLAUDE_CONFIG_DIR;
  if (v !== undefined) {
    try {
      // No path_map: Relay reads these files itself, on this PC.
      const s = new Vars({}).subst(v);
      if (s.trim()) return expand(s.trim());
    } catch {
      /* fall through */
    }
  }
  return claudeDir();
}

export function claudeProjects(p: Provider): string {
  return path.join(claudeDirFor(p), 'projects');
}

function mtime(p: string): Date | undefined {
  try {
    return fs.statSync(p).mtime;
  } catch {
    return undefined;
  }
}

function samePath(a: string, b: string): boolean {
  const n = (s: string) => s.replace(/\//g, '\\').replace(/\\+$/, '').toLowerCase();
  return n(a) === n(b);
}

function short(s: string, n: number): string {
  const t = s.split(/\s+/).filter((x) => x).join(' ');
  return Array.from(t).length > n ? `${takeChars(t, n)}…` : t;
}

/** Text of a Claude-style message content (string or blocks). */
function contentText(c: any, withTools: boolean): string {
  if (typeof c === 'string') return c;
  if (Array.isArray(c)) {
    const out: string[] = [];
    for (const b of c) {
      const t = b?.type;
      if (t === 'text' && typeof b.text === 'string') out.push(b.text);
      else if (t === 'tool_use' && withTools) out.push(`[tool: ${typeof b.name === 'string' ? b.name : '?'}]`);
      else if (t === 'tool_result' && withTools) out.push('[tool result]');
    }
    return out.join('\n');
  }
  return '';
}

function isRealPrompt(t0: string): boolean {
  const t = t0.trim();
  return t !== '' && !t.startsWith('<') && !t.startsWith('[tool result]') && !t.startsWith('Caveat:');
}

function stemOf(f: string): string {
  const b = path.basename(f);
  const i = b.lastIndexOf('.');
  return i > 0 ? b.slice(0, i) : b;
}

function readLines(f: string, max: number): string[] {
  let text: string;
  try {
    text = fs.readFileSync(f, 'utf8');
  } catch {
    return [];
  }
  const lines = text.split('\n').map((l) => l.replace(/\r$/, ''));
  if (lines.length && lines[lines.length - 1] === '') lines.pop();
  return lines.slice(0, max);
}

/** Scan a Claude-style session file: cwd (any early line), first real prompt. */
function scanClaudeFile(f: string, idField: string | null, cwdField: string): SessionInfo | undefined {
  if (!fs.existsSync(f)) return undefined;
  let id = stemOf(f);
  let cwd: string | null = null;
  let first: string | null = null;
  for (const line of readLines(f, 400)) {
    let v: any;
    try {
      v = JSON.parse(line);
    } catch {
      continue;
    }
    if (cwd === null && typeof v?.[cwdField] === 'string') cwd = v[cwdField];
    if (idField !== null && typeof v?.[idField] === 'string') id = v[idField];
    if (first === null && v?.type === 'user' && !(v && typeof v === 'object' && 'isMeta' in v)) {
      const t = contentText(v?.message?.content ?? null, false);
      if (isRealPrompt(t)) first = short(t, 160);
    }
    if (cwd !== null && first !== null) break;
  }
  const m = mtime(f);
  return { id, cwd, first_prompt: first, last_activity: m ? rfc3339Utc(m) : null };
}

function sortedGlob(pattern: string): string[] {
  const files = globFiles(expand(pattern).replace(/\\/g, '/'));
  return files
    .map((f) => [f, mtime(f)?.getTime() ?? -Infinity] as [string, number])
    .sort((a, b) => b[1] - a[1])
    .map(([f]) => f);
}

async function runJson(p: Provider, argv: string[], cwd: string): Promise<any> {
  const vars = run.baseVars(p, null, cwd);
  const env = run.providerEnv(p, vars);
  const [ok, out, err] = await runCapture(argv, cwd, env, 60_000);
  if (!ok && !out.trim()) {
    const lines = err.split('\n').filter((l, i, a) => !(i === a.length - 1 && l === ''));
    throw new Error(lines.length ? lines[lines.length - 1].replace(/\r$/, '') : 'command failed');
  }
  try {
    return JSON.parse(out.trim());
  } catch (e: any) {
    throw new Error(`not JSON: ${e.message}`);
  }
}

function cliName(p: Provider): string {
  return p.run[0] ?? '';
}

export async function listSessions(p: Provider, cwd: string | null, limit: number): Promise<SessionInfo[]> {
  const s = p.sessions;
  if (!s) throw new Error(`not supported by ${p.name}`);
  const keep = (x: SessionInfo) => cwd === null || (x.cwd !== null && samePath(cwd, x.cwd));
  const parser = s.parser ?? s.source;
  switch (parser) {
    case 'claude-jsonl': {
      const pat = path.join(claudeProjects(p), '*', '*.jsonl');
      const out: SessionInfo[] = [];
      for (const f of sortedGlob(pat)) {
        const i = scanClaudeFile(f, null, 'cwd');
        if (i && keep(i)) {
          out.push(i);
          if (out.length >= limit) break;
        }
      }
      return out;
    }
    case 'opencode-cli': {
      const dir = cwd ?? homeDir();
      const v = await runJson(p, [cliName(p), 'session', 'list', '--format', 'json'], dir);
      const toTime = (ms: any) => (Number.isInteger(ms) ? rfc3339Utc(new Date(ms)) : null);
      const list: SessionInfo[] = (Array.isArray(v) ? v : []).map((x: any) => {
        const i: SessionInfo = {
          id: typeof x?.id === 'string' ? x.id : '',
          cwd: typeof x?.directory === 'string' ? x.directory : null,
          first_prompt: null,
          last_activity: toTime(x?.updated),
        };
        if (typeof x?.title === 'string') i.title = x.title;
        return i;
      });
      return list.filter(keep).slice(0, limit);
    }
    case 'deepcode-jsonl': {
      const out: SessionInfo[] = [];
      for (const f of sortedGlob('~/.deepcode/projects/*/*.jsonl')) {
        let first: string | null = null;
        for (const l of readLines(f, Infinity)) {
          let v: any;
          try {
            v = JSON.parse(l);
          } catch {
            continue;
          }
          if (v?.role === 'user') {
            first = typeof v.content === 'string' ? short(v.content, 160) : null;
            break;
          }
        }
        const m = mtime(f);
        out.push({ id: stemOf(f), cwd: null, first_prompt: first, last_activity: m ? rfc3339Utc(m) : null, title: `project ${path.basename(path.dirname(f))}` });
        if (out.length >= limit) break;
      }
      return out;
    }
    case 'files': {
      if (s.glob === null) throw new Error('[sessions] source = "files" needs `glob`');
      const idField = s.id !== null && s.id !== 'filename' ? s.id : null;
      const cwdField = s.cwd ?? 'cwd';
      const out: SessionInfo[] = [];
      for (const f of sortedGlob(s.glob)) {
        const i = scanClaudeFile(f, idField, cwdField);
        if (i && keep(i)) {
          out.push(i);
          if (out.length >= limit) break;
        }
      }
      return out;
    }
    default:
      throw new Error(`unknown sessions parser '${parser}' (claude-jsonl, opencode-cli, deepcode-jsonl, files)`);
  }
}

function findFile(pattern: string, id: string): string | undefined {
  return sortedGlob(pattern).find((f) => stemOf(f) === id);
}

export async function loadTranscript(p: Provider, session: string, cwd: string | null): Promise<Msg[]> {
  const t = p.transcript;
  if (!t) throw new Error(`transcript not supported by ${p.name}`);
  const parser = t.parser ?? t.source;
  const claudeFile = (f: string): Msg[] => {
    const out: Msg[] = [];
    for (const l of readLines(f, Infinity)) {
      let v: any;
      try {
        v = JSON.parse(l);
      } catch {
        continue;
      }
      if (!(v?.type === 'user' || v?.type === 'assistant') || 'isMeta' in v) continue;
      const text = contentText(v?.message?.content ?? null, true);
      if (text.trim()) out.push({ role: v.type, text });
    }
    return out;
  };
  switch (parser) {
    case 'claude-jsonl':
    case 'files': {
      const g = p.sessions?.glob ?? null;
      const pat = parser === 'files' && g !== null ? g : path.join(claudeProjects(p), '*', '*.jsonl');
      const f = findFile(pat, session);
      if (f === undefined) throw new Error(`no session file for ${session}`);
      return claudeFile(f);
    }
    case 'opencode-cli': {
      const dir = cwd ?? homeDir();
      const v = await runJson(p, [cliName(p), 'session', 'export', session], dir);
      const out: Msg[] = [];
      for (const m of Array.isArray(v?.messages) ? v.messages : []) {
        const role = typeof m?.type === 'string' ? m.type : '';
        let text: string;
        if (role === 'user') text = typeof m?.text === 'string' ? m.text : '';
        else if (Array.isArray(m?.content)) {
          const parts: string[] = [];
          for (const b of m.content) {
            if (b?.type === 'text' && typeof b.text === 'string') parts.push(b.text);
            else if (b?.type === 'tool') parts.push(`[tool: ${typeof b.name === 'string' ? b.name : '?'}]`);
          }
          text = parts.join('\n');
        } else text = '';
        if (text.trim()) out.push({ role, text });
      }
      return out;
    }
    case 'deepcode-jsonl': {
      const f = findFile('~/.deepcode/projects/*/*.jsonl', session);
      if (f === undefined) throw new Error(`no session file for ${session}`);
      const out: Msg[] = [];
      for (const l of readLines(f, Infinity)) {
        let v: any;
        try {
          v = JSON.parse(l);
        } catch {
          continue;
        }
        if (v?.role !== 'user' && v?.role !== 'assistant') continue;
        out.push({ role: v.role, text: typeof v.content === 'string' ? v.content : JSON.stringify(v.content ?? null) });
      }
      return out;
    }
    default:
      throw new Error(`unknown transcript parser '${parser}'`);
  }
}

function render(msgs: Msg[], format: string): string | any[] {
  if (format === 'json') return msgs.map((m) => ({ role: m.role, text: m.text }));
  if (format === 'md') return msgs.map((m) => `### ${m.role}\n\n${m.text}\n`).join('\n');
  return msgs.map((m) => `[${m.role}] ${m.text}`).join('\n\n');
}

/** Transcript of a task: the provider's session if it has a parser, else Relay's turns. */
export async function taskTranscript(app: App, row: TaskRow): Promise<Msg[]> {
  if (row.provider !== null && row.session !== null) {
    const p = app.config().providers.get(row.provider);
    if (p) {
      try {
        const m = await loadTranscript(p, row.session, row.cwd);
        if (m.length) return m;
      } catch {
        /* fall back */
      }
    }
  }
  const out: Msg[] = [];
  let ts: tasks.TurnRow[] = [];
  try {
    ts = tasks.turns(app.db, row.id);
  } catch {
    ts = [];
  }
  for (const t of ts) {
    out.push({ role: 'user', text: t.prompt });
    if (t.answer !== null && t.answer !== '') out.push({ role: 'assistant', text: t.answer });
    else if (t.error !== null) out.push({ role: 'assistant', text: `[failed: ${t.error}]` });
  }
  return out;
}

function logTail(app: App, id: string, n: number): string {
  let data: Buffer;
  try {
    data = fs.readFileSync(path.join(app.paths.taskDir(id), 'output.log'));
  } catch {
    data = Buffer.alloc(0);
  }
  return data.subarray(Math.max(0, data.length - n)).toString('utf8');
}

// ---------- usage ----------

function num(v: any): number {
  return typeof v === 'number' ? v : 0;
}

function fmtN(n: number): string {
  if (n >= 1e6) return `${(n / 1e6).toFixed(1)}M`;
  if (n >= 1e3) return `${(n / 1e3).toFixed(1)}k`;
  return String(n);
}

function get(v: any, ...keys: string[]): any {
  let x = v;
  for (const k of keys) x = x && typeof x === 'object' && !Array.isArray(x) ? x[k] : undefined;
  return x === undefined ? null : x;
}

/** Normalize a provider's usage output to {plan, bars, rows, note}. */
export function normalizeUsage(parser: string, out: string): any {
  let j: any;
  let parsed = true;
  try {
    j = JSON.parse(out.trim());
  } catch {
    parsed = false;
  }
  if (parser === 'opencode-stats' && parsed) {
    const rows: any[] = [
      ['sessions', get(j, 'sessions')],
      ['prompts', get(j, 'prompts')],
      ['tokens in', fmtN(num(get(j, 'tokens', 'input')))],
      ['tokens out', fmtN(num(get(j, 'tokens', 'output')))],
      ['cache read', fmtN(num(get(j, 'tokens', 'cache', 'read')))],
      ['cost', `$${num(get(j, 'cost')).toFixed(2)}`],
    ];
    const models: any[] = Array.isArray(get(j, 'models')) ? [...j.models] : [];
    models.sort((a, b) => num(get(b, 'cost')) - num(get(a, 'cost')));
    for (const m of models.slice(0, 6)) {
      const pid = get(m, 'model', 'providerID');
      const mid = get(m, 'model', 'id');
      const name = `${typeof pid === 'string' ? pid : '?'}/${typeof mid === 'string' ? mid : '?'}`;
      rows.push([name, `${JSON.stringify(get(m, 'steps'))} steps, $${num(get(m, 'cost')).toFixed(2)}`]);
    }
    return { plan: null, bars: [], rows, note: "OpenCode's own totals (all time)" };
  }
  if (parsed) return { plan: null, bars: [], rows: [], raw: j, note: 'raw output (no named parser)' };
  return { plan: null, bars: [], rows: [], raw: takeChars(out.trim(), 4000), note: 'not JSON' };
}

function relayUsage(app: App, prov: string | null, days: number): any {
  const since = rfc3339Utc(new Date(Date.now() - days * 86_400_000));
  let rows: any[] = [];
  try {
    rows = app.db
      .all<any>(
        `SELECT provider, model, COUNT(*) AS c, SUM(ok) AS ok, SUM(duration_ms) AS d, SUM(tokens_in) AS ti, SUM(tokens_out) AS tt
                 FROM calls WHERE at >= ?1 AND (?2 IS NULL OR provider = ?2) GROUP BY provider, model ORDER BY COUNT(*) DESC`,
        since,
        prov,
      )
      .map((r) => ({
        provider: r.provider,
        model: r.model,
        calls: Number(r.c),
        ok: Number(r.ok),
        duration_s: Math.trunc(Number(r.d) / 1000),
        tokens_in: Number(r.ti),
        tokens_out: Number(r.tt),
      }));
  } catch {
    rows = [];
  }
  return { days, by_model: rows };
}

// ---------- auto-compact ----------

/**
 * After a turn: compact the session when the context is over the threshold.
 * Returns true when a compact turn was started (it finishes the task itself).
 */
export async function maybeAutoCompact(app: App, task: string): Promise<boolean> {
  let row: TaskRow | undefined;
  try {
    row = tasks.taskGet(app.db, task);
  } catch {
    return false;
  }
  if (!row || !row.auto_compact) return false;
  const cfg = app.config();
  const p = row.provider !== null ? cfg.providers.get(row.provider) : undefined;
  if (!p) return false;
  const cmd = p.context?.compact ?? null;
  if (cmd === null || p.slash === null) return false;
  let ts: tasks.TurnRow[] = [];
  try {
    ts = tasks.turns(app.db, task);
  } catch {
    ts = [];
  }
  if (ts.length && ts[ts.length - 1].kind === 'compact') return false;
  let used = 0;
  for (let i = ts.length - 1; i >= 0; i--)
    if (ts[i].context !== null) {
      used = ts[i].context!;
      break;
    }
  const window = contextWindow(p, row.model);
  if (window === null) return false;
  if (window === 0 || (used / window) * 100 < cfg.relay.auto_compact_pct) return false;
  row.state = 'done';
  try {
    startTurn(app, row, cmd, 'compact');
    return true;
  } catch {
    return false;
  }
}

// ---------- tools ----------

export function register(t: Tools, app: App): void {
  t.add('sessions', async (a: { provider: string; cwd?: string | null; limit?: number | null }) => {
    const p = cfgProvider(app.config(), a.provider);
    return toJsonOrdered(await listSessions(p, a.cwd ?? null, a.limit ?? 20));
  });

  t.add('resume_session', async (a: { provider: string; session: string; prompt: string; cwd?: string | null; mode?: string | null }, ctx: ToolCtx) => {
    const p = cfgProvider(app.config(), a.provider);
    if (p.resume === null) throw new Error(`${p.name} has no [resume] section`);
    let cwd = a.cwd ?? null;
    if (cwd === null) {
      try {
        cwd = (await listSessions(p, null, 500)).find((s) => s.id === a.session)?.cwd ?? null;
      } catch {
        cwd = null;
      }
      if (cwd === null) throw new Error("give `cwd`: the session's folder isn't known");
    }
    const args = { prompt: a.prompt, cwd, provider: a.provider, mode: a.mode ?? null };
    return toJson(await startTask(app, { args, caller: ctx.caller, resume_session: a.session, adopted: true, parent_override: null }));
  });

  t.add('transcript', async (a: { task_id?: string | null; provider?: string | null; session?: string | null; format?: string | null }) => {
    const fmt = a.format ?? 'text';
    let msgs: Msg[];
    if (a.task_id != null) msgs = await taskTranscript(app, getRow(app, a.task_id));
    else if (a.provider != null && a.session != null) msgs = await loadTranscript(cfgProvider(app.config(), a.provider), a.session, null);
    else throw new Error('give task_id, or provider and session');
    const r = render(msgs, fmt);
    return typeof r === 'string' ? r : toJson(r);
  });

  t.add('btw', async (a: { task_id: string; question: string }) => {
    const row = getRow(app, a.task_id);
    const cfg = app.config();
    const p = row.provider !== null ? cfg.providers.get(row.provider) : undefined;
    if (p && row.session !== null && p.btw) {
      let choice;
      try {
        choice = resolveMode(p, 'readonly');
      } catch {
        try {
          choice = resolveMode(p, null);
        } catch (e: any) {
          throw new Error(typeof e === 'string' ? e : e.message);
        }
      }
      choice = { mode: choice.mode, args: [...choice.args, ...p.btw.args] };
      const out = await btwShot(app, { provider: p, model: row.model }, choice, a.question, row.cwd, [['session', row.session]]);
      if (out.failure === null) return toJson({ answer: out.answer, via: 'forked session', provider: p.name });
      throw new Error(`${out.failure.kind}: ${out.failure.message}`);
    }
    let first = '';
    try {
      first = tasks.turns(app.db, row.id)[0]?.prompt ?? '';
    } catch {
      first = '';
    }
    const prompt = `Another agent is working on this task:\n${first}\n\nIts latest output:\n${logTail(app, row.id, 6000)}\n\nAnswer this side question about it briefly:\n${a.question}`;
    let r;
    try {
      [r] = await askInner(app, { prompt, provider: p ? p.name : null, model: p ? row.model : null, route: null, cwd: row.cwd, mode: 'readonly' });
    } catch {
      [r] = await askInner(app, { prompt: a.question, route: cfg.relay.summary_route });
    }
    return toJson({ answer: r.outcome.answer, via: "fresh ask with the task's output", provider: r.provider });
  });

  t.add('steer', async (a: { task_id: string; message: string }) => {
    const row = getRow(app, a.task_id);
    const live = app.ext.liveOf(row.id);
    if (row.state === 'running' && live.steer && live.steer.send(a.message)) {
      append(path.join(app.paths.taskDir(row.id), 'output.log'), `\n[steer] ${a.message}\n`);
      return toJson({ task_id: row.id, delivered: 'now' });
    }
    live.queuedSteer.push(a.message);
    return toJson({ task_id: row.id, delivered: 'queued for the next continue_task' });
  });

  t.add('slash', async (a: { task_id: string; command: string }) => {
    const row = getRow(app, a.task_id);
    if (row.provider === null) throw new Error('task never ran');
    const p = cfgProvider(app.config(), row.provider);
    if (p.slash?.mode !== 'prompt') throw new Error(`slash commands are not supported by ${p.name}`);
    if (!a.command.startsWith('/')) throw new Error('a slash command starts with /');
    const n = startTurn(app, row, a.command, 'slash');
    return toJson({ task_id: row.id, turn: n, state: 'queued', note: 'follow with task_result' });
  });

  t.add(
    'handoff',
    async (a: { task_id: string; provider?: string | null; model?: string | null; route?: string | null; prompt?: string | null; mode?: string | null }, ctx: ToolCtx) => {
      const row = getRow(app, a.task_id);
      if (ACTIVE.includes(row.state)) throw new Error(`task is ${row.state}; cancel it first`);
      const msgs = await taskTranscript(app, row);
      let text = render(msgs, 'text') as string;
      const b = Buffer.from(text, 'utf8');
      if (b.length > 40_000) {
        let i = b.length - 40_000;
        while (i < b.length && (b[i] & 0xc0) === 0x80) i++;
        text = `[...earlier part cut...]\n${b.subarray(i).toString('utf8')}`;
      }
      let files = '(unknown)';
      try {
        const c = await changesOf(row, tasks.turns(app.db, row.id), true, false);
        files = `added: ${debugList(c.added)}\nmodified: ${debugList(c.modified)}\ndeleted: ${debugList(c.deleted)}`;
      } catch {
        files = '(unknown)';
      }
      const cfg = app.config();
      let summary: string;
      let via: string;
      try {
        const [r] = await askInner(app, {
          prompt: `Summarize this agent session for another agent who will continue it: the goal, what was done, the current state, open problems and next steps. Under 300 words.\n\n${text}`,
          route: cfg.relay.summary_route,
        });
        if (r.outcome.failure !== null) throw new Error('failed');
        summary = r.outcome.answer;
        via = `${r.provider} (${r.model ?? ''})`;
      } catch {
        const chars = Array.from(text);
        summary = chars.slice(Math.max(0, chars.length - 6000)).join('');
        via = 'raw transcript tail (summary failed)';
      }
      const next = a.prompt ?? 'Continue and finish the task.';
      const prompt = `You are taking over a task another agent (${row.provider ?? ''} ${row.model ?? ''}) started in this folder.\n\nSummary of its session:\n${summary}\n\nFiles it changed so far:\n${files}\n\nNext: ${next}`;
      const args = {
        prompt,
        cwd: row.cwd,
        provider: a.provider ?? null,
        model: a.model ?? null,
        route: a.route ?? null,
        mode: a.mode ?? row.mode_req,
        notify: row.notify,
      };
      parseModeOpt(args.mode);
      const r = await startTask(app, { args, caller: ctx.caller, resume_session: null, adopted: false, parent_override: row.id });
      r.handoff_from = row.id;
      r.summary_by = via;
      if (row.worktree !== null) r.note = `runs in ${row.id}'s worktree; merge or discard with task ${row.id}`;
      return toJson(r);
    },
  );

  t.add('usage', async (a: { provider?: string | null; days?: number | null }) => {
    const cfg = app.config();
    const list: Provider[] = a.provider != null ? [cfgProvider(cfg, a.provider)] : [...cfg.providers.values()];
    const reports: any[] = [];
    for (const p of list) {
      const u = p.usage;
      if (!u) continue;
      const vars = run.baseVars(p, null, os.tmpdir());
      let report: any;
      let argv: string[] | null = null;
      try {
        argv = vars.substAll(u.run);
      } catch (e: any) {
        report = { error: e.message };
      }
      if (argv !== null) {
        let env: Record<string, string> = {};
        try {
          env = run.providerEnv(p, vars);
        } catch {
          env = {};
        }
        try {
          const [, out, err] = await runCapture(argv, os.tmpdir(), env, 60_000);
          report = normalizeUsage(u.parse ?? 'json', out.trim() ? out : err);
        } catch (e: any) {
          report = { error: e.message };
        }
      }
      reports.push({ provider: p.name, report });
    }
    return toJson({ providers: reports, relay: relayUsage(app, a.provider ?? null, a.days ?? 7) });
  });
}

/** one_shot with extra placeholder values (btw's {session}); work dir btw-<id>, timeout capped at 15 min. */
async function btwShot(app: App, t: { provider: Provider; model: string | null }, choice: { mode: any; args: string[] }, prompt: string, cwd: string, vars: [string, string][]): Promise<run.Outcome> {
  const p = t.provider;
  const work = path.join(app.paths.tasks(), `btw-${uuidSimple()}`);
  const req: run.RunRequest = {
    provider: p,
    model: t.model,
    prompt,
    cwd,
    section_args: [...choice.args],
    vars,
    extra_blocks: [],
    env: {},
    work_dir: work,
    timeout_ms: Math.min(p.timeout_s, 900) * 1000,
    structured_spec: Prepared.none().structuredSpec(p),
    host_dir: null,
    meta: null,
  };
  const out = await run.run(req, { cancel: app.shutdown.child() });
  try {
    fs.rmSync(work, { recursive: true, force: true });
  } catch {
    /* ignore */
  }
  return out;
}

void oneShot;
void cmpStr;
void F64;
