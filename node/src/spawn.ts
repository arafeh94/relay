// Resolving and spawning provider commands on Windows: npm `.cmd` shims are
// resolved to the real `.exe` or `node <entry.js>` (no cmd.exe quoting),
// children get no console window (windowsHide), and a cancelled or timed-out
// run has its whole process tree killed (`taskkill /T /F`; the Rust runtime
// uses a Job Object, which needs native code).

import { ChildProcess, spawn as nodeSpawn, SpawnOptions } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

export interface Resolved {
  program: string;
  prefix: string[];
}

const EXTS = ['exe', 'cmd', 'bat', 'com', 'js'];
const WIN = process.platform === 'win32';

function isFile(p: string): boolean {
  try {
    return fs.statSync(p).isFile();
  } catch {
    return false;
  }
}

function pathEnv(): string | undefined {
  // process.env is case-insensitive on Windows.
  return process.env.PATH;
}

function findOnPath(name: string): string | undefined {
  const p = pathEnv();
  if (p === undefined) return undefined;
  const hasExt = path.extname(name) !== '' && !name.endsWith('.');
  for (const dir of p.split(WIN ? ';' : ':')) {
    if (!dir) continue;
    if (hasExt) {
      const f = path.join(dir, name);
      if (isFile(f)) return f;
    }
    for (const ext of EXTS) {
      const f = path.join(dir, `${name}.${ext}`);
      if (isFile(f)) return f;
    }
    if (!WIN) {
      const f = path.join(dir, name);
      if (isFile(f)) return f;
    }
  }
  return undefined;
}

function locate(cmd: string): string | undefined {
  if (path.isAbsolute(cmd) || cmd.includes('\\') || cmd.includes('/')) {
    if (isFile(cmd)) return cmd;
    for (const ext of EXTS) {
      const q = `${cmd}.${ext}`;
      if (isFile(q)) return q;
    }
    return undefined;
  }
  return findOnPath(cmd);
}

const SHIM_TARGET = () => /"%~?dp0%?\\([^"%]+\.(exe|c?js|mjs))"/gi;

/** Resolve a command name to what we actually spawn. */
export function resolve(cmd: string): Resolved {
  const p = locate(cmd);
  if (p === undefined) throw new Error(`command not found: ${cmd}`);
  const ext = path.extname(p).slice(1).toLowerCase();
  if (ext === 'cmd' || ext === 'bat') {
    let text = '';
    try {
      text = fs.readFileSync(p, 'utf8');
    } catch {
      /* empty */
    }
    const dir = path.dirname(p);
    // First referenced .exe/.js that exists and isn't node.exe itself.
    for (const c of text.matchAll(SHIM_TARGET())) {
      const t = path.join(dir, c[1].replace(/\\/g, path.sep));
      const isNode = path.basename(t).toLowerCase() === 'node.exe';
      if (isNode || !isFile(t)) continue;
      if (c[2].toLowerCase() === 'exe') return { program: t, prefix: [] };
      const node0 = path.join(dir, 'node.exe');
      const node = isFile(node0) ? node0 : (locate('node') ?? 'node');
      return { program: node, prefix: [t] };
    }
    // Unknown batch file: last resort through cmd.exe.
    const comspec = process.env.ComSpec || 'cmd.exe';
    return { program: comspec, prefix: ['/d', '/s', '/c', p] };
  }
  if (ext === 'js' || ext === 'cjs' || ext === 'mjs') {
    return { program: locate('node') ?? 'node', prefix: [p] };
  }
  return { program: p, prefix: [] };
}

/** Env for a child: ours, the extra values, and PWD forced to cwd. */
export function childEnv(cwd: string, env: Record<string, string>): NodeJS.ProcessEnv {
  const out: NodeJS.ProcessEnv = {};
  const seen = new Map<string, string>();
  const put = (k: string, v: string) => {
    const key = WIN ? k.toUpperCase() : k;
    const prev = seen.get(key);
    if (prev !== undefined) delete out[prev];
    seen.set(key, k);
    out[k] = v;
  };
  for (const [k, v] of Object.entries(process.env)) if (v !== undefined) put(k, v);
  for (const [k, v] of Object.entries(env)) put(k, v);
  put('PWD', cwd);
  return out;
}

/** Spawn argv (resolved like `resolve`) with cwd, extra env and no window. */
export function command(argv: string[], cwd: string, env: Record<string, string>, opts: SpawnOptions = {}): ChildProcess {
  if (argv.length === 0) throw new Error('empty command');
  const r = resolve(argv[0]);
  return nodeSpawn(r.program, [...r.prefix, ...argv.slice(1)], {
    cwd,
    env: childEnv(cwd, env),
    windowsHide: true,
    ...opts,
  });
}

/** Kill a process and everything it started. */
export function killTree(pid: number | undefined): void {
  if (!pid) return;
  if (WIN) {
    try {
      const k = nodeSpawn('taskkill', ['/T', '/F', '/PID', String(pid)], { windowsHide: true, stdio: 'ignore' });
      k.on('error', () => {});
    } catch {
      /* ignore */
    }
  } else {
    try {
      process.kill(pid, 'SIGKILL');
    } catch {
      /* ignore */
    }
  }
}

/** killTree, waiting for taskkill to finish. */
export function killTreeWait(pid: number | undefined): Promise<void> {
  if (!pid) return Promise.resolve();
  if (!WIN) {
    killTree(pid);
    return Promise.resolve();
  }
  return new Promise((res) => {
    try {
      const k = nodeSpawn('taskkill', ['/T', '/F', '/PID', String(pid)], { windowsHide: true, stdio: 'ignore' });
      k.on('error', () => res());
      k.on('exit', () => res());
    } catch {
      res();
    }
  });
}

/** Is a process with this pid still running? */
export function pidAlive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e: any) {
    return e?.code === 'EPERM';
  }
}

/** Wait for a child to spawn; rejects with the spawn error. */
export function spawned(c: ChildProcess): Promise<void> {
  return new Promise((res, rej) => {
    if (c.pid !== undefined) {
      res();
      return;
    }
    c.once('spawn', () => res());
    c.once('error', (e) => rej(e));
  });
}

export function spawnErrText(e: any): string {
  if (e?.code === 'ENOENT') return 'program not found';
  return e?.message ?? String(e);
}

/** Run a short command to completion (auth checks, model lists, `[check] run`). */
export async function runCapture(argv: string[], cwd: string, env: Record<string, string>, timeoutMs: number): Promise<[boolean, string, string]> {
  const c = command(argv, cwd, env, { stdio: ['ignore', 'pipe', 'pipe'] });
  try {
    await spawned(c);
  } catch (e) {
    throw new Error(spawnErrText(e));
  }
  const out: Buffer[] = [];
  const err: Buffer[] = [];
  c.stdout!.on('data', (b) => out.push(b));
  c.stderr!.on('data', (b) => err.push(b));
  const closed = new Promise<number | null>((res) => c.on('close', (code) => res(code)));
  let timer: NodeJS.Timeout | undefined;
  const timedOut = new Promise<'timeout'>((res) => (timer = setTimeout(() => res('timeout'), timeoutMs)));
  const r = await Promise.race([closed, timedOut]);
  clearTimeout(timer);
  if (r === 'timeout') {
    killTree(c.pid);
    throw new Error(`timed out after ${Math.floor(timeoutMs / 1000)}s`);
  }
  return [r === 0, Buffer.concat(out).toString('utf8'), Buffer.concat(err).toString('utf8')];
}
