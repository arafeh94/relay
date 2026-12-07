// `relay stdio`: a thin stdio MCP shim that forwards every JSON-RPC message
// to the service over HTTP (and starts the service if it isn't running).

import { spawn } from 'node:child_process';
import fs from 'node:fs';
import readline from 'node:readline';
import { ownScript } from './host.js';
import { Paths } from './paths.js';
import { defaultRelayToml, parseRelayToml } from './provider.js';
import { compact, sleep } from './util.js';

export function port(paths: Paths): number {
  try {
    return (parseRelayToml(fs.readFileSync(paths.relayToml(), 'utf8')) ?? defaultRelayToml()).port;
  } catch {
    return 4791;
  }
}

export async function healthy(base: string): Promise<boolean> {
  try {
    const r = await fetch(`${base}/health`, { signal: AbortSignal.timeout(2000) });
    await r.arrayBuffer().catch(() => undefined);
    return r.ok;
  } catch {
    return false;
  }
}

/** The command that runs this runtime: [program, args before the subcommand]. */
export function selfCommand(): [string, string[]] {
  return [process.execPath, [ownScript()]];
}

/**
 * Start `relay serve` in the background (no window). On Windows it goes
 * through PowerShell's Start-Process (ShellExecute), so the service does not
 * inherit our stdio pipes: the client that spawned us must see them close
 * when we exit. (The Rust runtime clears the inherit flag with
 * SetHandleInformation, which needs native code.)
 */
export function startDetached(program: string, args: string[]): void {
  if (process.platform === 'win32') {
    const q = (s: string) => `'${s.replace(/'/g, "''")}'`;
    // Start-Process joins -ArgumentList with spaces: quote each argument for the command line.
    const argList = args.map((a) => q(/[\s"]/.test(a) ? `"${a.replace(/"/g, '\\"')}"` : a)).join(',');
    const script = `Start-Process -FilePath ${q(program)} -ArgumentList ${argList} -WindowStyle Hidden`;
    // Not `detached`: a PowerShell without a console (DETACHED_PROCESS) starts
    // node.exe in a way that dies at once. PowerShell exits right after the start.
    const c = spawn('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], { stdio: 'ignore', windowsHide: true });
    c.on('error', () => {});
    c.unref();
    return;
  }
  const c = spawn(program, args, { stdio: 'ignore', detached: true });
  c.on('error', () => {});
  c.unref();
}

export async function ensureServiceWith(base: string, program: string, pre: string[]): Promise<void> {
  if (await healthy(base)) return;
  try {
    startDetached(program, [...pre, 'serve']);
  } catch (e: any) {
    throw new Error(`can't start \`relay serve\`: ${e.message}`);
  }
  for (let i = 0; i < 75; i++) {
    await sleep(200);
    if (await healthy(base)) return;
  }
  throw new Error(`started \`relay serve\` but it did not answer on ${base}`);
}

export function ensureService(base: string): Promise<void> {
  const [p, pre] = selfCommand();
  return ensureServiceWith(base, p, pre);
}

function rpcError(id: any, msg: string): string {
  return compact({ jsonrpc: '2.0', id, error: { code: -32000, message: msg } });
}

interface Conn {
  url: string;
  key: string;
  session: string | null;
  proto: string | null;
  /** The client's initialize request, replayed when the service forgot the session. */
  init: any;
  out: (line: string) => void;
}

export async function runShim(paths: Paths): Promise<void> {
  const base = `http://127.0.0.1:${port(paths)}`;
  let key: string;
  try {
    key = fs.readFileSync(paths.stdioKey(), 'utf8').trim();
  } catch (e: any) {
    throw new Error(`no stdio key at ${paths.stdioKey()} (run: relay install): ${e.message}`);
  }
  await ensureService(base);
  const conn: Conn = {
    url: `${base}/mcp`,
    key,
    session: null,
    proto: null,
    init: null,
    out: (line) => {
      process.stdout.write(`${line}\n`);
    },
  };
  const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  const inflight = new Set<Promise<void>>();
  for await (const line of rl) {
    if (!line.trim()) continue;
    let msg: any;
    try {
      msg = JSON.parse(line);
    } catch (e: any) {
      conn.out(compact({ jsonrpc: '2.0', id: null, error: { code: -32700, message: `parse error: ${e.message}` } }));
      continue;
    }
    if (msg?.method === 'initialize') {
      conn.init = msg;
      // Wait for initialize so later requests carry its session/version.
      await forward(conn, msg);
    } else {
      const p = forward(conn, msg).catch(() => {});
      inflight.add(p);
      void p.then(() => inflight.delete(p));
    }
  }
  // stdin closed: let in-flight replies drain briefly.
  await Promise.race([Promise.all(inflight), sleep(300)]);
}

async function post(conn: Conn, msg: any): Promise<Response> {
  const headers: Record<string, string> = {
    authorization: `Bearer ${conn.key}`,
    accept: 'application/json, text/event-stream',
    'content-type': 'application/json',
  };
  if (msg?.method !== 'initialize') {
    if (conn.session !== null) headers['mcp-session-id'] = conn.session;
    if (conn.proto !== null) headers['mcp-protocol-version'] = conn.proto;
  }
  const resp = await fetch(conn.url, { method: 'POST', headers, body: compact(msg) });
  const s = resp.headers.get('mcp-session-id');
  if (s) conn.session = s;
  return resp;
}

/** The service forgot our session (it restarted, or the session expired): replay initialize. */
async function reconnect(conn: Conn): Promise<boolean> {
  if (!conn.init) return false;
  const init = { ...conn.init, id: 'relay-shim-reconnect' };
  conn.session = null;
  let r: Response;
  try {
    r = await post(conn, init);
  } catch {
    return false;
  }
  if (!r.ok) return false;
  const body = await r.text().catch(() => '');
  for (const l of body.split('\n')) {
    const t = (l.startsWith('data:') ? l.slice(5) : l).trim();
    try {
      const v = JSON.parse(t);
      if (v && 'result' in v) {
        if (typeof v.result?.protocolVersion === 'string') conn.proto = v.result.protocolVersion;
        break;
      }
    } catch {
      /* skip */
    }
  }
  try {
    await (await post(conn, { jsonrpc: '2.0', method: 'notifications/initialized' })).arrayBuffer();
  } catch {
    /* ignore */
  }
  return true;
}

function errText(e: any): string {
  const c = e?.cause;
  return c?.message ? `error sending request for url (${''}${c.message})` : (e?.message ?? String(e));
}

async function forward(conn: Conn, msg: any): Promise<void> {
  const id = msg && typeof msg === 'object' && 'id' in msg ? msg.id : undefined;
  const isInit = msg?.method === 'initialize';
  let resp: Response;
  try {
    resp = await post(conn, msg);
  } catch (e) {
    if (id !== undefined) conn.out(rpcError(id, `relay service unreachable: ${errText(e)}`));
    return;
  }
  if (resp.status === 404 && !isInit && (await reconnect(conn))) {
    await resp.arrayBuffer().catch(() => undefined);
    try {
      resp = await post(conn, msg);
    } catch (e) {
      if (id !== undefined) conn.out(rpcError(id, `relay service unreachable: ${errText(e)}`));
      return;
    }
  }
  const ctype = resp.headers.get('content-type') ?? '';
  if (resp.status === 202) {
    await resp.arrayBuffer().catch(() => undefined);
    return;
  }
  if (!resp.ok) {
    const body = await resp.text().catch(() => '');
    if (id !== undefined) conn.out(rpcError(id, `relay: HTTP ${resp.status}${resp.statusText ? ` ${resp.statusText}` : ''}: ${body.trim()}`));
    return;
  }
  const noteVersion = (v: any) => {
    const pv = v?.result?.protocolVersion;
    if (typeof pv === 'string') conn.proto = pv;
  };
  if (ctype.startsWith('text/event-stream')) {
    // Split on bytes, decode whole lines: a character split across two
    // network chunks (streamed non-ASCII text) stays intact.
    let buf = Buffer.alloc(0);
    let data = '';
    let any = false;
    const reader = resp.body!.getReader();
    for (;;) {
      let r;
      try {
        r = await reader.read();
      } catch {
        break;
      }
      if (r.done) break;
      buf = Buffer.concat([buf, Buffer.from(r.value)]);
      let pos: number;
      while ((pos = buf.indexOf(0x0a)) >= 0) {
        const line = buf.subarray(0, pos).toString('utf8').replace(/\r$/, '');
        buf = buf.subarray(pos + 1);
        if (line === '') {
          if (data) {
            try {
              noteVersion(JSON.parse(data));
            } catch {
              /* not JSON */
            }
            conn.out(data);
            any = true;
            data = '';
          }
        } else if (line.startsWith('data:')) {
          if (data) data += '\n';
          data += line.slice(5).trimStart();
        }
      }
    }
    if (data) conn.out(data);
    void any;
  } else {
    const body = await resp.text().catch(() => '');
    if (!body.trim()) return;
    try {
      const v = JSON.parse(body);
      noteVersion(v);
      conn.out(compact(v));
    } catch {
      /* drop */
    }
  }
}
