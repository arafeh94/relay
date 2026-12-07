// Agent host: tasks run under a small detached `relay agent-host <dir>`
// process that owns the CLI and its pipes and talks to Relay through files,
// so a task keeps running when the Relay service restarts and Relay picks it
// up again afterwards. Same files as the Rust runtime, so either runtime can
// reattach to the other's agent hosts.
//
// Files in `<dir>`: spec.json (what to run), run.json (Relay's notes),
// host.pid, child.pid, stdout.log, stderr.log, steer.jsonl (Relay -> CLI),
// close-stdin and cancel (flags from Relay), exit.json (written last).

import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import * as fieldpath from './fieldpath.js';
import { Provider } from './provider.js';
import { FailKindName, failOutcome, Launch, LineSplitter, Outcome, Parser, RunControl, RunRequest, userMessage } from './run.js';
import { childEnv, killTree, pidAlive, resolve as resolveCmd, spawnErrText } from './spawn.js';
import { Vars } from './template.js';
import { append, compact, exists, sleep } from './util.js';

export interface HostSpec {
  program: string;
  args: string[];
  cwd: string;
  /** none | text | jsonl */
  stdin_mode: string;
  first_input: string | null;
  /** `[output] done` specs: stdin is closed when one matches. */
  done: string[];
}

/** Relay's own notes about a hosted run, enough to reattach after a restart. */
export interface RunMeta {
  provider: string;
  model: string | null;
  timeout_s: number;
  structured_spec: string | null;
  started_ms: number;
  cwd: string;
  extra: any;
}

function touch(p: string): void {
  try {
    fs.writeFileSync(p, '');
  } catch {
    /* ignore */
  }
}

function readPid(p: string): number | undefined {
  try {
    const n = Number(fs.readFileSync(p, 'utf8').trim());
    return Number.isInteger(n) && n > 0 ? n : undefined;
  } catch {
    return undefined;
  }
}

export { pidAlive };

/** What runs `agent-host`: [program, ...args before 'agent-host']. */
export function agentHostCommand(): [string, string[]] {
  const script = process.env.RELAY_NODE_SCRIPT;
  if (script) return [process.execPath, [script]];
  const exe = process.env.RELAY_EXE;
  if (exe) {
    if (/\.(c|m)?js$/i.test(exe)) return [process.execPath, [exe]];
    return [exe, []];
  }
  return [process.execPath, [ownScript()]];
}

/** dist/relay.js of this package. */
export function ownScript(): string {
  return fileURLToPath(new URL('./relay.js', import.meta.url));
}

// ---------- the host process ----------

/** `relay agent-host <dir>`: run the CLI described in spec.json to completion. */
export async function hostMain(dir: string): Promise<void> {
  const spec: HostSpec = JSON.parse(fs.readFileSync(path.join(dir, 'spec.json'), 'utf8'));
  fs.writeFileSync(path.join(dir, 'host.pid'), String(process.pid));
  const writeExit = (code: number | null, error: string | null) => {
    const v = { code, success: code === 0 && error === null, error, at_ms: Date.now() };
    const tmp = path.join(dir, 'exit.json.tmp');
    try {
      fs.writeFileSync(tmp, compact(v));
      fs.renameSync(tmp, path.join(dir, 'exit.json'));
    } catch {
      /* ignore */
    }
  };
  const child = spawn(spec.program, spec.args, {
    cwd: spec.cwd,
    stdio: [spec.first_input !== null ? 'pipe' : 'ignore', 'pipe', 'pipe'],
    windowsHide: true,
  });
  const started = await new Promise<Error | null>((res) => {
    child.once('spawn', () => res(null));
    child.once('error', (e) => res(e));
  });
  if (started) {
    writeExit(null, `can't start ${spec.program}: ${spawnErrText(started)}`);
    return;
  }
  fs.writeFileSync(path.join(dir, 'child.pid'), String(child.pid));
  let close = false;
  const outPath = path.join(dir, 'stdout.log');
  const errPath = path.join(dir, 'stderr.log');
  const doneSpecs = fieldpath.specs(spec.done);
  const split = new LineSplitter();
  const outDone = new Promise<void>((res) => {
    child.stdout!.on('data', (b: Buffer) => {
      append(outPath, b);
      if (!doneSpecs.length) return;
      for (const l of split.push(b)) {
        try {
          if (fieldpath.anyMatch(doneSpecs, JSON.parse(l.toString('utf8')))) close = true;
        } catch {
          /* not JSON */
        }
      }
    });
    child.stdout!.on('close', () => res());
    child.stdout!.on('error', () => res());
  });
  const errDone = new Promise<void>((res) => {
    child.stderr!.on('data', (b: Buffer) => append(errPath, b));
    child.stderr!.on('close', () => res());
    child.stderr!.on('error', () => res());
  });
  if (child.stdin) {
    const stdin = child.stdin;
    stdin.on('error', () => {});
    stdin.write(spec.first_input ?? '');
    if (spec.stdin_mode !== 'jsonl') stdin.end();
    else {
      (async () => {
        const steer = path.join(dir, 'steer.jsonl');
        let offset = 0;
        for (;;) {
          await sleep(100);
          const buf = readFrom(steer, offset);
          const lastNl = buf.lastIndexOf(0x0a);
          const complete = lastNl >= 0 ? lastNl + 1 : 0;
          for (const l of buf.subarray(0, complete).toString('utf8').split('\n')) {
            const t = l.replace(/\r$/, '');
            if (!t) continue;
            try {
              const text = JSON.parse(t);
              if (typeof text === 'string') stdin.write(userMessage(text, []));
            } catch {
              /* skip */
            }
          }
          offset += complete;
          if (close || exists(path.join(dir, 'close-stdin'))) {
            stdin.end();
            return;
          }
        }
      })();
    }
  }
  let exitCode: number | null | undefined;
  child.on('exit', (code) => (exitCode = code));
  let cancelled = false;
  while (exitCode === undefined) {
    if (!cancelled && exists(path.join(dir, 'cancel'))) {
      cancelled = true;
      killTree(child.pid);
    }
    await sleep(200);
  }
  // Let the readers drain; a grandchild holding the pipe must not hang us.
  await Promise.race([Promise.all([outDone, errDone]), sleep(5000)]);
  writeExit(exitCode ?? null, null);
}

// ---------- Relay's side ----------

function spawnHost(dir: string, launch: Launch, cwd: string): number {
  const [prog, pre] = agentHostCommand();
  const c = spawn(prog, [...pre, 'agent-host', dir], {
    detached: true,
    windowsHide: true,
    stdio: 'ignore',
    env: childEnv(cwd, launch.env),
  });
  c.on('error', () => {});
  c.unref();
  return c.pid ?? 0;
}

export async function runHosted(req: RunRequest, launch: Launch, ctl: RunControl, dir: string): Promise<Outcome> {
  try {
    fs.rmSync(dir, { recursive: true, force: true });
  } catch {
    /* ignore */
  }
  try {
    fs.mkdirSync(dir, { recursive: true });
  } catch (e: any) {
    return failOutcome('config', `can't create ${dir}: ${e.message}`);
  }
  let r;
  try {
    r = resolveCmd(launch.argv[0]);
  } catch (e: any) {
    return failOutcome('unreachable', e.message);
  }
  const spec: HostSpec = {
    program: r.program,
    args: [...r.prefix, ...launch.argv.slice(1)],
    cwd: req.cwd,
    stdin_mode: launch.stdin_mode === 'stdin-jsonl' ? 'jsonl' : launch.stdin_mode === 'stdin' ? 'text' : 'none',
    first_input: launch.first_input,
    done: req.provider.output.done,
  };
  const meta: RunMeta = {
    provider: req.provider.name,
    model: req.model,
    timeout_s: Math.floor(req.timeout_ms / 1000),
    structured_spec: req.structured_spec,
    started_ms: Date.now(),
    cwd: req.cwd,
    extra: req.meta ?? null,
  };
  try {
    fs.writeFileSync(path.join(dir, 'spec.json'), JSON.stringify(spec));
    fs.writeFileSync(path.join(dir, 'run.json'), JSON.stringify({ ...meta, extra: sortExtra(meta.extra) }));
  } catch (e: any) {
    return failOutcome('config', `can't write the run files: ${e.message}`);
  }
  try {
    spawnHost(dir, launch, req.cwd);
  } catch (e: any) {
    return failOutcome('config', `can't start the agent host (${agentHostCommand()[0]}): ${e.message}`);
  }
  // Report the agent's pid once the host has started it.
  for (let i = 0; i < 100; i++) {
    const pid = readPid(path.join(dir, 'child.pid'));
    if (pid !== undefined) {
      ctl.on_pid?.(pid);
      ctl.on_pid = null;
      break;
    }
    if (exists(path.join(dir, 'exit.json'))) break;
    await sleep(50);
  }
  return collect(dir, launch.p, launch.vars, meta, ctl, [0, 0]);
}

function sortExtra(v: any): any {
  return v && typeof v === 'object' ? JSON.parse(compact(v)) : v;
}

/** Rebuild what a hosted run needs from its run.json (after a Relay restart). */
export function loadMeta(dir: string): RunMeta | undefined {
  try {
    const v = JSON.parse(fs.readFileSync(path.join(dir, 'run.json'), 'utf8'));
    if (typeof v.provider !== 'string' || typeof v.cwd !== 'string' || typeof v.timeout_s !== 'number' || typeof v.started_ms !== 'number') return undefined;
    return { provider: v.provider, model: v.model ?? null, timeout_s: v.timeout_s, structured_spec: v.structured_spec ?? null, started_ms: v.started_ms, cwd: v.cwd, extra: v.extra ?? null };
  } catch {
    return undefined;
  }
}

/** Is a hosted run still going (or finished but not yet collected)? */
export function resumable(dir: string): boolean {
  if (!exists(path.join(dir, 'run.json'))) return false;
  if (exists(path.join(dir, 'exit.json'))) return true;
  const pid = readPid(path.join(dir, 'host.pid'));
  return pid !== undefined && pidAlive(pid);
}

function readFrom(p: string, offset: number): Buffer {
  let fd: number;
  try {
    fd = fs.openSync(p, 'r');
  } catch {
    return Buffer.alloc(0);
  }
  try {
    const size = fs.fstatSync(fd).size;
    if (size <= offset) return Buffer.alloc(0);
    const buf = Buffer.alloc(size - offset);
    let got = 0;
    while (got < buf.length) {
      const n = fs.readSync(fd, buf, got, buf.length - got, offset + got);
      if (n <= 0) break;
      got += n;
    }
    return buf.subarray(0, got);
  } catch {
    return Buffer.alloc(0);
  } finally {
    fs.closeSync(fd);
  }
}

/**
 * Follow a hosted run's files until it exits, then build the outcome.
 * Output before `replay` bytes ([stdout, stderr]) is parsed again but not logged again.
 */
export async function collect(dir: string, p: Provider, vars: Vars, meta: RunMeta, ctl: RunControl, replay: [number, number]): Promise<Outcome> {
  const started = meta.started_ms;
  const startedWall = meta.started_ms - 2000;
  const timeoutMs = meta.timeout_s * 1000;
  const parser = new Parser(p, meta.structured_spec);
  let outOff = 0;
  let errOff = 0;
  let pending: Buffer = Buffer.alloc(0);
  let lineEnd = 0;
  let stderrAcc = Buffer.alloc(0);
  let end: FailKindName | null = null;
  let cancelAt: number | null = null;
  let lastAliveCheck = Date.now();
  const log = ctl.log ?? null;
  const steer = ctl.steer ?? null;
  const hostPid = readPid(path.join(dir, 'host.pid'));
  let exit: any = undefined;
  for (;;) {
    const exited = exists(path.join(dir, 'exit.json'));
    // stdout
    const bytes = readFrom(path.join(dir, 'stdout.log'), outOff);
    outOff += bytes.length;
    if (bytes.length) {
      pending = pending.length ? Buffer.concat([pending, bytes]) : bytes;
      let i: number;
      while ((i = pending.indexOf(0x0a)) >= 0) {
        const line = pending.subarray(0, i + 1);
        pending = pending.subarray(i + 1);
        lineEnd += line.length;
        const replaying = lineEnd <= replay[0];
        if (parser.feed(line.toString('utf8'), replaying ? null : log, replaying ? null : ctl.on_session)) touch(path.join(dir, 'close-stdin'));
      }
    }
    // stderr
    const startErr = errOff;
    const eb = readFrom(path.join(dir, 'stderr.log'), errOff);
    errOff += eb.length;
    if (eb.length) {
      const newFrom = Math.min(Math.max(replay[1] - startErr, 0), eb.length);
      if (log && newFrom < eb.length) log('stderr', eb.subarray(newFrom).toString('utf8'));
      stderrAcc = Buffer.concat([stderrAcc, eb]);
      if (stderrAcc.length > 64 * 1024) {
        let cut = stderrAcc.length - 32 * 1024;
        while (cut < stderrAcc.length && (stderrAcc[cut] & 0xc0) === 0x80) cut++;
        stderrAcc = stderrAcc.subarray(cut);
      }
    }
    if (exited && !bytes.length && !eb.length) {
      if (pending.length) {
        const text = pending.toString('utf8');
        pending = Buffer.alloc(0);
        parser.feed(text, log, ctl.on_session);
      }
      try {
        exit = JSON.parse(fs.readFileSync(path.join(dir, 'exit.json'), 'utf8'));
      } catch {
        exit = null;
      }
      break;
    }
    // steering
    if (steer) {
      let m: string | undefined;
      while ((m = steer.tryRecv()) !== undefined) append(path.join(dir, 'steer.jsonl'), `${JSON.stringify(m)}\n`);
    }
    // cancel / timeout
    if (end === null) {
      const extra = ctl.extend?.() ?? 0;
      if (ctl.cancel.isCancelled) end = 'cancelled';
      else if (Date.now() - started > timeoutMs + extra) end = 'timeout';
      if (end !== null) {
        touch(path.join(dir, 'cancel'));
        cancelAt = Date.now();
      }
    }
    if (cancelAt !== null && Date.now() - cancelAt > 10_000) {
      const c = readPid(path.join(dir, 'child.pid'));
      if (c !== undefined) killTree(c);
      const h = readPid(path.join(dir, 'host.pid'));
      if (h !== undefined) killTree(h);
      exit = null;
      break;
    }
    if (Date.now() - lastAliveCheck > 1000) {
      lastAliveCheck = Date.now();
      if (hostPid !== undefined && !pidAlive(hostPid) && !exists(path.join(dir, 'exit.json'))) {
        // One more look: the host may have written exit.json just now.
        await sleep(200);
        if (!exists(path.join(dir, 'exit.json'))) {
          if (end === null) end = 'error';
          exit = null;
          break;
        }
      }
    }
    await sleep(100);
  }
  if (exit && typeof exit.error === 'string') return failOutcome('unreachable', exit.error);
  const code: number | null = exit && typeof exit.code === 'number' ? exit.code : null;
  return parser.finish(p, vars, timeoutMs, end, code === 0, code, stderrAcc.toString('utf8'), Date.now() - started, startedWall);
}
