// One provider call: build the argv, spawn, feed the prompt, parse output,
// and classify the result.

import fs from 'node:fs';
import path from 'node:path';
import * as fieldpath from './fieldpath.js';
import { FieldSpec } from './fieldpath.js';
import { globFiles } from './glob.js';
import * as matcher from './matcher.js';
import { defaultModel, isBuiltinRunner, Provider } from './provider.js';
import * as secrets from './secrets.js';
import { command, killTree, spawned, spawnErrText } from './spawn.js';
import { hasPlaceholder, Vars } from './template.js';
import { byteLen, CancelToken, homeDir, tailBytes } from './util.js';

/** Windows' command line limit is 32767 chars; leave room for the rest. */
export const MAX_ARG_PROMPT = 24_000;

export type FailKindName = 'unreachable' | 'auth' | 'limit' | 'timeout' | 'error' | 'cancelled' | 'config';

export interface Failure {
  kind: FailKindName;
  /** Only for `limit`: when the limit resets (if the provider said). */
  reset?: Date | null;
  message: string;
}

export interface Outcome {
  answer: string;
  session: string | null;
  model: string | null;
  tokens_in: number;
  tokens_out: number;
  context: number | null;
  /** How many times the model was called (Claude Code's assistant messages); null when the CLI doesn't tell. */
  calls: number | null;
  /** The part of `tokens_in` read from the prompt cache; null when the CLI doesn't tell. */
  tokens_cached: number | null;
  tool_seen: boolean;
  any_output: boolean;
  exit_code: number | null;
  duration_ms: number;
  failure: Failure | null;
  /** Native structured output (the provider's `[schema] result` field). */
  structured?: any;
  stderr_tail: string;
}

export function emptyOutcome(): Outcome {
  return {
    answer: '',
    session: null,
    model: null,
    tokens_in: 0,
    tokens_out: 0,
    context: null,
    calls: null,
    tokens_cached: null,
    tool_seen: false,
    any_output: false,
    exit_code: null,
    duration_ms: 0,
    failure: null,
    stderr_tail: '',
  };
}

export function failOutcome(kind: FailKindName, message: string, reset?: Date | null): Outcome {
  const f: Failure = { kind, message };
  if (kind === 'limit') f.reset = reset ?? null;
  return { ...emptyOutcome(), failure: f };
}

export function isOk(o: Outcome): boolean {
  return o.failure === null;
}

/** chrono's serde form of a UTC time: "2026-12-01T09:00:00.123Z". */
export function rfc3339Z(d: Date): string {
  const s = d.toISOString(); // always .sssZ
  return s.endsWith('.000Z') ? s.slice(0, -5) + 'Z' : s;
}

/** A Failure as serde writes it (`kind` flattened in, `reset` only for limits). */
export function failureJson(f: Failure | null): any {
  if (!f) return null;
  if (f.kind === 'limit') return { kind: 'limit', reset: f.reset ? rfc3339Z(f.reset) : null, message: f.message };
  return { kind: f.kind, message: f.message };
}

/** "kind: message" */
export function failText(f: Failure): string {
  return `${f.kind}: ${f.message}`;
}

/** Live output: (stream, text) where stream is "text", "event" (a raw JSON line), or "stderr". */
export type LogSink = (stream: string, text: string) => void;

/** Messages for a running CLI's stdin (stdin-jsonl steering). */
export class SteerChannel {
  private q: string[] = [];
  private waiter: (() => void) | null = null;
  closed = false;
  send(m: string): boolean {
    if (this.closed) return false;
    this.q.push(m);
    const w = this.waiter;
    this.waiter = null;
    w?.();
    return true;
  }
  tryRecv(): string | undefined {
    return this.q.shift();
  }
  /** Resolves when a message is queued (or the channel closes). */
  wait(): Promise<void> {
    if (this.q.length || this.closed) return Promise.resolve();
    return new Promise((r) => (this.waiter = r));
  }
  close(): void {
    this.closed = true;
    const w = this.waiter;
    this.waiter = null;
    w?.();
  }
}

export interface RunRequest {
  provider: Provider;
  model: string | null;
  prompt: string;
  cwd: string;
  /** Args inserted at `{args}` (or appended): mode, resume, needs_input ... */
  section_args: string[];
  /** Extra placeholder values (session, task, relay_mcp_config, schema_file ...). */
  vars: [string, string][];
  /** Extra content blocks for a stdin-jsonl user message (images). */
  extra_blocks: any[];
  env: Record<string, string>;
  work_dir: string;
  timeout_ms: number;
  /** Field spec for native structured output (from `[schema] result`). */
  structured_spec: string | null;
  /** Run under a detached agent host using this folder (tasks). */
  host_dir: string | null;
  /** Extra notes kept with a hosted run (mode, turn) for reattaching. */
  meta: any;
}

export interface RunControl {
  cancel: CancelToken;
  steer?: SteerChannel | null;
  log?: LogSink | null;
  /** Called with the child pid once spawned. */
  on_pid?: ((pid: number) => void) | null;
  /** Extra time (ms) added to the timeout (time spent waiting in needs_input). */
  extend?: (() => number) | null;
  /** Called as soon as the session id is first seen (and when it changes). */
  on_session?: ((s: string) => void) | null;
}

export function defaultControl(): RunControl {
  return { cancel: new CancelToken() };
}

/** Resolve the provider's env (cred: secrets) plus extra values. */
export function providerEnv(p: Provider, vars: Vars): Record<string, string> {
  const env: Record<string, string> = {};
  for (const [k, v] of Object.entries(p.env)) env[k] = secrets.resolve(vars.subst(v));
  return env;
}

export function baseVars(p: Provider, model: string | null | undefined, cwd: string): Vars {
  const v = new Vars(p.path_map);
  v.set('cwd', cwd);
  v.set('cwd_name', path.basename(cwd.replace(/[\\/]+$/, '')) || '');
  v.setOpt('endpoint', p.endpoint);
  v.setOpt('model', model ?? defaultModel(p));
  return v;
}

/** Build the argv (without resolving the program). */
export function buildArgv(req: RunRequest, vars: Vars): string[] {
  const p = req.provider;
  const section: string[] = [];
  if (p.model && vars.get('model') !== undefined && p.model.args.length) section.push(...vars.substAll(p.model.args));
  section.push(...vars.substAll(req.section_args));
  const argv: string[] = [];
  let placed = false;
  let promptPlaced = false;
  for (const item of p.run) {
    if (item === '{args}') {
      argv.push(...section);
      placed = true;
      continue;
    }
    if (hasPlaceholder(item, 'prompt')) promptPlaced = true;
    argv.push(vars.subst(item));
  }
  if (!placed) argv.push(...section);
  if (p.prompt === 'arg' && !promptPlaced) argv.push(req.prompt);
  return argv;
}

class OutState {
  text: FieldSpec[];
  stream: FieldSpec[];
  session: FieldSpec[];
  tin: FieldSpec[];
  tout: FieldSpec[];
  context: FieldSpec[];
  error: FieldSpec[];
  error_text: FieldSpec[];
  tool: FieldSpec[];
  done: FieldSpec[];
  model: FieldSpec[];
  answer: string[] = [];
  streamed = '';
  session_id: string | null = null;
  model_id: string | null = null;
  tokens_in = 0;
  tokens_out = 0;
  ctx: number | null = null;
  /** Ids of the model's messages: one a call, however many events each comes in. */
  messages = new Set<string>();
  cached: number | null = null;
  is_error = false;
  err_text: string[] = [];
  tool_seen = false;
  text_last: boolean;
  structured_spec: FieldSpec | null = null;
  structured: any = undefined;

  constructor(p: Provider) {
    const o = p.output;
    this.text = fieldpath.specs(o.text);
    this.stream = fieldpath.specs(o.stream);
    this.session = fieldpath.specs(o.session);
    this.tin = fieldpath.specs(o.tokens_in);
    this.tout = fieldpath.specs(o.tokens_out);
    this.context = fieldpath.specs(o.context);
    this.error = fieldpath.specs(o.error);
    this.error_text = fieldpath.specs(o.error_text);
    this.tool = fieldpath.specs(o.tool);
    this.done = fieldpath.specs(o.done);
    this.model = fieldpath.specs(o.model);
    this.text_last = o.text_last;
  }

  /** Process one JSON event; returns (live text pieces, done?). */
  onEvent(ev: any): [string[], boolean] {
    const pieces = fieldpath.strings(this.stream, ev);
    for (const s of pieces) this.streamed += s;
    this.answer.push(...fieldpath.strings(this.text, ev));
    const s = fieldpath.strings(this.session, ev)[0];
    if (s !== undefined) this.session_id = s;
    const m = fieldpath.strings(this.model, ev)[0];
    if (m !== undefined) this.model_id = m;
    const ti = fieldpath.sum(this.tin, ev);
    if (ti !== undefined) this.tokens_in += ti;
    const to = fieldpath.sum(this.tout, ev);
    if (to !== undefined) this.tokens_out += to;
    const c = fieldpath.sum(this.context, ev);
    if (c !== undefined) this.ctx = c;
    if (ev?.type === 'assistant' && typeof ev.message?.id === 'string') this.messages.add(ev.message.id);
    if (ev?.type === 'result' && typeof ev.usage?.cache_read_input_tokens === 'number') this.cached = (this.cached ?? 0) + ev.usage.cache_read_input_tokens;
    if (fieldpath.anyMatch(this.error, ev)) {
      this.is_error = true;
      this.err_text.push(...fieldpath.strings(this.error_text, ev));
    }
    if (fieldpath.anyMatch(this.tool, ev)) this.tool_seen = true;
    if (this.structured_spec) {
      const v = this.structured_spec.extract(ev)[0];
      if (v !== undefined) this.structured = v;
    }
    return [pieces, fieldpath.anyMatch(this.done, ev)];
  }

  finalAnswer(): string {
    if (this.text_last && this.answer.length) return this.answer[this.answer.length - 1].trim();
    if (this.answer.length) return this.answer.join('\n\n').trim();
    return this.streamed.trim();
  }
}

export function userMessage(text: string, extra: any[]): string {
  const content = [{ type: 'text', text }, ...extra];
  // serde_json without preserve_order: keys sorted.
  // "type" is what Claude Code reads, "event" what Antigravity's agy reads; each ignores the other's field.
  const msg = { event: 'user', message: { content, role: 'user' }, type: 'user' };
  return `${JSON.stringify(msg, (k, v) => (v && typeof v === 'object' && !Array.isArray(v) ? sortObj(v) : v))}\n`;
}

function sortObj(o: Record<string, any>): Record<string, any> {
  const out: Record<string, any> = {};
  for (const k of Object.keys(o).sort()) out[k] = o[k];
  return out;
}

/** A prepared command: argv, env, and what goes to stdin. */
export interface Launch {
  p: Provider;
  vars: Vars;
  argv: string[];
  env: Record<string, string>;
  /** Text written to stdin first (null = stdin is not used). */
  first_input: string | null;
  stdin_mode: string;
}

export function prepare(req: RunRequest): Launch | Outcome {
  const p = req.provider;
  const vars = baseVars(p, req.model, req.cwd);
  for (const [k, v] of req.vars) vars.set(k, v);
  vars.set('prompt', req.prompt);
  if (p.prompt === 'file' || p.run.some((a) => hasPlaceholder(a, 'prompt_file'))) {
    const f = path.join(req.work_dir, 'prompt.txt');
    try {
      fs.mkdirSync(req.work_dir, { recursive: true });
    } catch {
      /* ignore */
    }
    try {
      fs.writeFileSync(f, req.prompt);
    } catch (e: any) {
      return failOutcome('config', `can't write prompt file: ${e.message}`);
    }
    vars.set('prompt_file', f);
  }
  if (p.prompt === 'arg' && byteLen(req.prompt) > MAX_ARG_PROMPT) {
    return failOutcome(
      'config',
      `prompt is ${byteLen(req.prompt)} chars, too long for a command-line argument on Windows; set prompt = "stdin" or "file" in ${p.name}.toml`,
    );
  }
  let argv: string[];
  let env: Record<string, string>;
  try {
    argv = buildArgv(req, vars);
  } catch (e: any) {
    return failOutcome('config', e.message);
  }
  try {
    env = providerEnv(p, vars);
  } catch (e: any) {
    return failOutcome('config', e.message);
  }
  Object.assign(env, req.env);
  const first_input = p.prompt === 'stdin-jsonl' ? userMessage(req.prompt, req.extra_blocks) : p.prompt === 'stdin' ? req.prompt : null;
  return { p, vars, argv, env, first_input, stdin_mode: p.prompt };
}

export function isLaunch(x: Launch | Outcome): x is Launch {
  return (x as Launch).argv !== undefined;
}

/**
 * Parses a CLI's stdout (line by line) into an Outcome. Shared by the direct
 * runner, the agent host and reattaching after a Relay restart.
 */
export class Parser {
  st: OutState;
  format: string;
  raw_all = '';
  raw_tail = '';
  any_output = false;

  constructor(p: Provider, structuredSpec: string | null) {
    this.st = new OutState(p);
    this.st.structured_spec = structuredSpec !== null ? FieldSpec.parse(structuredSpec) : null;
    this.format = p.output.format;
  }

  session(): string | null {
    return this.st.session_id;
  }

  /** Feed one stdout line (with or without its newline). Returns true on the `done` event. */
  feed(text: string, log?: LogSink | null, onSession?: ((s: string) => void) | null): boolean {
    const emit = (stream: string, t: string) => log?.(stream, t);
    if (text.trim()) this.any_output = true;
    this.raw_tail = tailBytes(this.raw_tail + text + (text.endsWith('\n') ? '' : '\n'), 8192);
    if (this.format === 'jsonl') {
      const t = text.trim();
      let ev: any;
      let ok = false;
      try {
        ev = JSON.parse(t);
        ok = true;
      } catch {
        ok = false;
      }
      if (ok) {
        emit('event', t);
        const before = this.st.session_id;
        const [pieces, done] = this.st.onEvent(ev);
        if (this.st.session_id !== before && this.st.session_id !== null) onSession?.(this.st.session_id);
        for (const piece of pieces) emit('text', piece);
        return done;
      }
      if (t) emit('text', `${t}\n`);
    } else if (this.format === 'json') {
      this.raw_all += `${text.replace(/[\r\n]+$/, '')}\n`;
    } else {
      const line = `${text.replace(/[\r\n]+$/, '')}\n`;
      this.raw_all += line;
      emit('text', line);
    }
    return false;
  }

  /** Build the outcome once the process is gone. */
  finish(
    p: Provider,
    vars: Vars,
    timeoutMs: number,
    end: FailKindName | null,
    exitOk: boolean,
    exitCode: number | null,
    stderrText: string,
    durationMs: number,
    startedWallMs: number,
  ): Outcome {
    const st = this.st;
    if (this.format === 'json') {
      try {
        st.onEvent(JSON.parse(this.raw_all.trim()));
      } catch {
        st.answer.push(this.raw_all.trim());
      }
    } else if (this.format === 'text') {
      st.answer.push(this.raw_all.trim());
    }
    const out: Outcome = {
      answer: st.finalAnswer(),
      session: st.session_id,
      model: st.model_id ?? vars.get('model') ?? null,
      tokens_in: st.tokens_in,
      tokens_out: st.tokens_out,
      context: st.ctx !== null && st.ctx > 0 ? st.ctx : null,
      calls: st.messages.size > 0 ? st.messages.size : null,
      tokens_cached: st.cached,
      tool_seen: st.tool_seen,
      any_output: this.any_output,
      exit_code: exitCode,
      duration_ms: durationMs,
      failure: null,
      stderr_tail: tailBytes(stderrText, 4000),
    };
    if (st.structured !== undefined) out.structured = st.structured;
    if (out.session === null && p.output.session_regex !== null) {
      try {
        const re = new RegExp(p.output.session_regex.replace(/\(\?P</g, '(?<'));
        const c = re.exec(`${this.raw_tail}\n${stderrText}`);
        if (c) out.session = c[1] !== undefined ? c[1] : c[0];
      } catch {
        /* ignore */
      }
    }
    if (out.session === null && p.output.session_file !== null) {
      let pat: string | null = null;
      try {
        pat = vars.subst(p.output.session_file);
      } catch {
        pat = null;
      }
      if (pat !== null) out.session = newestSessionFile(pat, startedWallMs);
    }
    if (end !== null) {
      const msg = end === 'timeout' ? `timed out after ${Math.floor(timeoutMs / 1000)}s` : end === 'error' ? 'the agent host stopped unexpectedly' : 'cancelled';
      out.failure = { kind: end, message: msg };
      return out;
    }
    if (st.is_error || !exitOk || (!this.any_output && !out.answer)) {
      let msg: string;
      if (st.err_text.length) msg = st.err_text.join(' ');
      else if (st.is_error && out.answer) msg = out.answer;
      else {
        const lines = stderrText.split(/\r?\n/).filter((l) => l.trim());
        const last = lines.slice(Math.max(0, lines.length - 3)).join(' ');
        if (last) msg = last;
        else if (out.answer) msg = tailBytes(out.answer, 500);
        else msg = exitCode !== null ? `exited with code ${exitCode} and no output` : 'exited with no output';
      }
      msg = tailBytes(msg.trim(), 1500);
      const haystack = `${msg}\n${out.answer}\n${stderrText}\n${this.raw_tail}`;
      const l = p.limits;
      if (l && matcher.isLimit(l.patterns, haystack)) {
        const reset = l.reset !== null ? (matcher.parseReset(l.reset, haystack, new Date()) ?? null) : null;
        out.failure = { kind: 'limit', reset, message: msg };
      } else {
        out.failure = { kind: 'error', message: msg };
      }
    }
    return out;
  }
}

/** Run one provider call to completion. Tasks (with `host_dir`) run under a detached agent host. */
export async function run(req: RunRequest, ctl: RunControl): Promise<Outcome> {
  if (isBuiltinRunner(req.provider)) {
    const { runOllama } = await import('./ollama.js');
    return runOllama(req, ctl);
  }
  const launch = prepare(req);
  if (!isLaunch(launch)) return launch;
  if (req.host_dir !== null) {
    const { runHosted } = await import('./host.js');
    return runHosted(req, launch, ctl, req.host_dir);
  }
  return runDirect(req, launch, ctl);
}

/** Split a byte stream into lines (each with its '\n'); the rest at the end. */
export class LineSplitter {
  private buf: Buffer = Buffer.alloc(0);
  push(chunk: Buffer): Buffer[] {
    this.buf = this.buf.length ? Buffer.concat([this.buf, chunk]) : chunk;
    const out: Buffer[] = [];
    let i: number;
    while ((i = this.buf.indexOf(0x0a)) >= 0) {
      out.push(this.buf.subarray(0, i + 1));
      this.buf = this.buf.subarray(i + 1);
    }
    return out;
  }
  rest(): Buffer | null {
    if (!this.buf.length) return null;
    const b = this.buf;
    this.buf = Buffer.alloc(0);
    return b;
  }
}

async function runDirect(req: RunRequest, launch: Launch, ctl: RunControl): Promise<Outcome> {
  const started = Date.now();
  const startedWall = Date.now() - 2000;
  const p = launch.p;
  let child;
  try {
    child = command(launch.argv, req.cwd, launch.env, { stdio: [launch.first_input !== null ? 'pipe' : 'ignore', 'pipe', 'pipe'] });
  } catch (e: any) {
    return failOutcome('unreachable', e.message);
  }
  try {
    await spawned(child);
  } catch (e) {
    return failOutcome('unreachable', `can't start ${launch.argv[0]}: ${spawnErrText(e)}`);
  }
  const pid = child.pid!;
  ctl.on_pid?.(pid);

  // stdin: prompt, then steering messages until the done event (stdin-jsonl).
  let stdinClosed = false;
  const closeStdin = () => {
    if (stdinClosed || !child.stdin) return;
    stdinClosed = true;
    try {
      child.stdin.end();
    } catch {
      /* ignore */
    }
  };
  if (child.stdin) {
    child.stdin.on('error', () => {});
    child.stdin.write(launch.first_input ?? '');
    if (launch.stdin_mode !== 'stdin-jsonl') closeStdin();
    else if (ctl.steer) {
      const steer = ctl.steer;
      (async () => {
        while (!stdinClosed) {
          await steer.wait();
          if (stdinClosed) break;
          let m: string | undefined;
          while ((m = steer.tryRecv()) !== undefined) {
            if (stdinClosed) return;
            child.stdin!.write(userMessage(m, []));
          }
          if (steer.closed) break;
        }
      })();
    }
  }

  let stderrBuf = Buffer.alloc(0);
  const errDone = new Promise<void>((res) => {
    child.stderr!.on('data', (b: Buffer) => {
      ctl.log?.('stderr', b.toString('utf8'));
      stderrBuf = Buffer.concat([stderrBuf, b]);
      if (stderrBuf.length > 64 * 1024) stderrBuf = stderrBuf.subarray(stderrBuf.length - 32 * 1024);
    });
    child.stderr!.on('end', () => res());
    child.stderr!.on('error', () => res());
    child.stderr!.on('close', () => res());
  });

  const parser = new Parser(p, req.structured_spec);
  const split = new LineSplitter();
  const exited = new Promise<[number | null, string | null]>((res) => child.on('exit', (c, s) => res([c, s])));
  let end: FailKindName | null = null;
  await new Promise<void>((resolve) => {
    let finished = false;
    const finish = () => {
      if (finished) return;
      finished = true;
      clearTimeout(timer);
      resolve();
    };
    const feed = (line: Buffer) => {
      if (parser.feed(line.toString('utf8'), ctl.log, ctl.on_session)) closeStdin();
    };
    child.stdout!.on('data', (b: Buffer) => {
      if (finished) return;
      for (const l of split.push(b)) feed(l);
    });
    const eof = () => {
      if (finished) return;
      const r = split.rest();
      if (r) feed(r);
      finish();
    };
    child.stdout!.on('end', eof);
    child.stdout!.on('close', eof);
    child.stdout!.on('error', eof);
    const check = () => {
      const extra = ctl.extend?.() ?? 0;
      const until = started + req.timeout_ms + extra;
      const left = until - Date.now();
      if (left > 0) {
        timer = setTimeout(check, Math.min(left, 2 ** 31 - 1));
        return;
      }
      end = 'timeout';
      finish();
    };
    let timer = setTimeout(check, Math.min(req.timeout_ms, 2 ** 31 - 1));
    ctl.cancel.onCancel(() => {
      if (finished) return;
      end = 'cancelled';
      finish();
    });
  });
  if (end !== null) killTree(pid);
  closeStdin();
  let status: [number | null, string | null] | undefined = await Promise.race([exited, new Promise<undefined>((r) => setTimeout(() => r(undefined), 10_000))]);
  if (status === undefined) {
    killTree(pid);
    status = await exited;
  }
  await Promise.race([errDone, new Promise((r) => setTimeout(r, 5000))]);
  const [code] = status;
  return parser.finish(p, launch.vars, req.timeout_ms, end, code === 0, code, stderrBuf.toString('utf8'), Date.now() - started, startedWall);
}

/**
 * Stem of the newest file matching `pattern` (case-insensitive, `~` = home)
 * that was modified since `sinceMs`.
 */
export function newestSessionFile(pattern: string, sinceMs: number): string | null {
  let pat = pattern;
  if (pat.startsWith('~/') || pat.startsWith('~\\')) pat = path.join(homeDir(), pat.slice(2));
  let best: [number, string] | null = null;
  for (const f of globFiles(pat.replace(/\\/g, '/'), { caseInsensitive: true })) {
    let m: number;
    try {
      m = fs.statSync(f).mtimeMs;
    } catch {
      continue;
    }
    if (m < sinceMs) continue;
    if (!best || m > best[0]) best = [m, f];
  }
  if (!best) return null;
  const b = path.basename(best[1]);
  const i = b.lastIndexOf('.');
  return i > 0 ? b.slice(0, i) : b;
}
