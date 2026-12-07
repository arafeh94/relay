// HTTP service: MCP (streamable HTTP) on /mcp, /health, /events,
// /admin/restart, bearer-key auth.
//
// The MCP endpoint speaks the wire format of the Rust runtime's rmcp server
// (SSE framing with `id: <n>/<request>` event ids and a priming event, the
// same status codes and error texts), so clients see no difference.

import fs from 'node:fs';
import http, { IncomingMessage, ServerResponse } from 'node:http';
import net from 'node:net';
import { randomUUID } from 'node:crypto';
import type { App } from './app.js';
import { handleEvents, handleRestart } from './events.js';
import { Caller, Tools } from './toolkit.js';
import { F64, serialize } from './util.js';

export const NAME = 'relay';
/** This package's version: package.json sits next to dist in every layout (repo, release zip, installed copy). */
export const VERSION: string = JSON.parse(fs.readFileSync(new URL('../package.json', import.meta.url), 'utf8')).version;
const INSTRUCTIONS =
  "Relay runs LLM agent CLIs on this PC (Claude Code, OpenCode, Ollama models ...) through one interface. Use `providers`/`models` to see what's available, `ask` for one-shot questions, `run_task` for agent work (then task_status / task_result / task_log), and routes for fallback chains.";
const PROTOCOLS = ['2024-11-05', '2025-03-26', '2025-06-18', '2025-11-25'];
const LATEST = '2025-11-25';
const SESSION_IDLE_MS = 24 * 3600 * 1000;
const KEEP_ALIVE_MS = 15_000;

/** A plain response; `type` null = no content-type (rmcp's transport errors send none). */
function text(res: ServerResponse, status: number, body: string, type: string | null = 'text/plain; charset=utf-8'): void {
  if (body && type === null) res.writeHead(status, { 'content-length': Buffer.byteLength(body) });
  else if (body) res.writeHead(status, { 'content-type': type!, 'content-length': Buffer.byteLength(body) });
  else res.writeHead(status, { 'content-length': 0 });
  res.end(body);
}

function bearer(req: IncomingMessage): string | undefined {
  const h = req.headers.authorization;
  if (typeof h !== 'string') return undefined;
  const k = h.startsWith('Bearer ') ? h.slice(7) : h.startsWith('bearer ') ? h.slice(7) : undefined;
  return k?.trim();
}

function hostOnly(h: string): string {
  let host = h.trim().toLowerCase();
  if (host.startsWith('[')) {
    const i = host.indexOf(']');
    return i > 0 ? host.slice(1, i) : host;
  }
  const c = host.lastIndexOf(':');
  if (c >= 0 && host.indexOf(':') === c) host = host.slice(0, c);
  return host;
}

function readBody(req: IncomingMessage): Promise<Buffer> {
  return new Promise((resolve, reject) => {
    const parts: Buffer[] = [];
    req.on('data', (b) => parts.push(b));
    req.on('end', () => resolve(Buffer.concat(parts)));
    req.on('error', reject);
  });
}

/** serde_json-like parse error text ("... at line L column C"). */
function parseErrText(s: string, e: any): string {
  const m = /position (\d+)/.exec(e?.message ?? '');
  if (!s.trim()) return 'EOF while parsing a value at line 1 column 0';
  const pos = m ? Number(m[1]) : s.length;
  const before = s.slice(0, pos + 1);
  const line = before.split('\n').length;
  const col = pos + 1 - before.lastIndexOf('\n') - 1;
  const what = m ? (/^\s*\{/.test(s) ? 'key must be a string' : 'expected value') : 'EOF while parsing a value';
  return `${what} at line ${line} column ${col}`;
}

interface Session {
  id: string;
  caller: Caller;
  seq: number;
  lastUsed: number;
  streams: Set<ServerResponse>;
}

/** An SSE response for one request: priming event, then numbered messages. */
class RequestStream {
  private k = 0;
  private keep: NodeJS.Timeout;
  closed = false;
  constructor(
    private res: ServerResponse,
    private tag: string | null,
  ) {
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
    res.write(`data: \nid: ${tag === null ? '0' : `0/${tag}`}\nretry: 3000\n\n`);
    this.keep = setInterval(() => {
      if (!this.closed) res.write(':\n\n');
    }, KEEP_ALIVE_MS);
    res.on('close', () => this.close());
  }
  send(msg: string): void {
    if (this.closed) return;
    this.k++;
    this.res.write(this.tag === null ? `data: ${msg}\n\n` : `data: ${msg}\nid: ${this.k}/${this.tag}\n\n`);
  }
  end(): void {
    if (this.closed) return;
    this.close();
    this.res.end();
  }
  close(): void {
    this.closed = true;
    clearInterval(this.keep);
  }
}

function rpcResult(id: any, result: any): string {
  return serialize({ jsonrpc: '2.0', id, result }, false, 0)!;
}

function rpcError(id: any, code: number, message: string): string {
  return serialize({ jsonrpc: '2.0', id, error: { code, message } }, false, 0)!;
}

export class McpHttp {
  sessions = new Map<string, Session>();

  constructor(
    private app: App,
    private tools: Tools,
    private allowedHosts: string[],
  ) {
    const sweep = setInterval(() => {
      const now = Date.now();
      for (const [id, s] of this.sessions) if (now - s.lastUsed > SESSION_IDLE_MS) this.drop(id);
    }, 60_000);
    sweep.unref();
    app.shutdown.onCancel(() => {
      clearInterval(sweep);
      for (const id of [...this.sessions.keys()]) this.drop(id);
    });
  }

  private drop(id: string): void {
    const s = this.sessions.get(id);
    if (!s) return;
    this.sessions.delete(id);
    for (const r of s.streams) {
      try {
        r.end();
      } catch {
        /* ignore */
      }
    }
  }

  async handle(req: IncomingMessage, res: ServerResponse, caller: Caller): Promise<void> {
    const host = req.headers.host;
    if (typeof host !== 'string' || !this.allowedHosts.includes(hostOnly(host))) {
      text(res, 403, 'Forbidden: Host header is not allowed', null);
      return;
    }
    const method = req.method ?? 'GET';
    const accept = String(req.headers.accept ?? '');
    const sid = req.headers['mcp-session-id'];
    const sidS = typeof sid === 'string' ? sid : undefined;
    if (method === 'GET') {
      if (!accept.includes('text/event-stream')) {
        text(res, 406, 'Not Acceptable: Client must accept text/event-stream', null);
        return;
      }
      if (sidS === undefined) {
        text(res, 400, 'Bad Request: Session ID is required', null);
        return;
      }
      const s = this.sessions.get(sidS);
      if (!s) {
        text(res, 404, 'Not Found: Session not found', null);
        return;
      }
      s.lastUsed = Date.now();
      res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
      res.write('data: \nid: 0\nretry: 3000\n\n');
      s.streams.add(res);
      const keep = setInterval(() => res.write(':\n\n'), KEEP_ALIVE_MS);
      res.on('close', () => {
        clearInterval(keep);
        s.streams.delete(res);
      });
      return;
    }
    if (method === 'DELETE') {
      if (sidS === undefined) {
        text(res, 400, 'Bad Request: Session ID is required', null);
        return;
      }
      if (!this.sessions.has(sidS)) {
        text(res, 404, 'Not Found: Session not found', null);
        return;
      }
      this.drop(sidS);
      text(res, 204, '');
      return;
    }
    if (method !== 'POST') {
      text(res, 405, 'Method Not Allowed', null);
      return;
    }
    if (!(accept.includes('application/json') && accept.includes('text/event-stream'))) {
      text(res, 406, 'Not Acceptable: Client must accept both application/json and text/event-stream', null);
      return;
    }
    const ctype = String(req.headers['content-type'] ?? '');
    if (!ctype.startsWith('application/json')) {
      text(res, 415, 'Unsupported Media Type: Content-Type must be application/json', null);
      return;
    }
    const body = (await readBody(req)).toString('utf8');
    let msg: any;
    try {
      msg = JSON.parse(body);
    } catch (e) {
      text(res, 400, serialize({ jsonrpc: '2.0', error: { code: -32700, message: `Parse error: ${parseErrText(body, e)}` } }, false, 0)!, 'application/json');
      return;
    }
    const isObj = msg !== null && typeof msg === 'object' && !Array.isArray(msg);
    const isRequest = isObj && msg.jsonrpc === '2.0' && typeof msg.method === 'string' && 'id' in msg && msg.id !== null;
    const isNotification = isObj && msg.jsonrpc === '2.0' && typeof msg.method === 'string' && !('id' in msg);
    const isResponse = isObj && msg.jsonrpc === '2.0' && 'id' in msg && ('result' in msg || 'error' in msg) && !('method' in msg);
    if (!isRequest && !isNotification && !isResponse) {
      text(res, 400, serialize({ jsonrpc: '2.0', error: { code: -32600, message: 'Invalid request: unrecognized JSON-RPC message' } }, false, 0)!, 'application/json');
      return;
    }
    if (sidS === undefined) {
      if (isRequest && msg.method === 'initialize') {
        const id = randomUUID();
        const s: Session = { id, caller, seq: 0, lastUsed: Date.now(), streams: new Set() };
        this.sessions.set(id, s);
        res.setHeader('mcp-session-id', id);
        const st = new RequestStream(res, null);
        st.send(rpcResult(msg.id, this.initResult(msg.params)));
        st.end();
        return;
      }
      text(res, 400, 'Bad Request: Session ID is required', null);
      return;
    }
    const s = this.sessions.get(sidS);
    if (!s) {
      text(res, 404, 'Not Found: Session not found', null);
      return;
    }
    s.lastUsed = Date.now();
    if (!isRequest) {
      text(res, 202, '');
      return;
    }
    const tag = String(s.seq++);
    const st = new RequestStream(res, tag);
    s.streams.add(res);
    res.on('close', () => s.streams.delete(res));
    try {
      st.send(await this.dispatch(msg, caller, st));
    } catch (e: any) {
      st.send(rpcError(msg.id, -32603, e?.message ?? String(e)));
    }
    st.end();
  }

  private initResult(params: any): any {
    const asked = params?.protocolVersion;
    const v = typeof asked === 'string' && PROTOCOLS.includes(asked) ? asked : LATEST;
    return { protocolVersion: v, capabilities: { tools: {} }, serverInfo: { name: NAME, version: VERSION }, instructions: INSTRUCTIONS };
  }

  private async dispatch(msg: any, caller: Caller, st: RequestStream): Promise<string> {
    const id = msg.id;
    switch (msg.method) {
      case 'initialize':
        return rpcResult(id, this.initResult(msg.params));
      case 'ping':
        return rpcResult(id, {});
      case 'tools/list':
        return rpcResult(id, { tools: this.tools.list().map((d) => ({ name: d.name, description: d.description, inputSchema: d.inputSchema })) });
      case 'tools/call': {
        const p = msg.params;
        const args = p?.arguments;
        if (!p || typeof p !== 'object' || typeof p.name !== 'string' || (args !== undefined && args !== null && (typeof args !== 'object' || Array.isArray(args))))
          return rpcError(id, -32601, 'tools/call');
        if (!this.tools.has(p.name)) return rpcError(id, -32602, 'tool not found');
        const token = p?._meta?.progressToken;
        const progress =
          token !== undefined
            ? async (progress: number, message: string) => {
                st.send(
                  serialize(
                    { jsonrpc: '2.0', method: 'notifications/progress', params: { progressToken: token, progress: new F64(progress), message } },
                    false,
                    0,
                  )!,
                );
              }
            : undefined;
        const [out, isError] = await this.tools.call(p.name, args ?? {}, { caller, progressToken: token, progress });
        return rpcResult(id, { content: [{ type: 'text', text: out }], isError });
      }
      default:
        return rpcError(id, -32601, String(msg.method));
    }
  }
}

/** Hosts from providers' `relay_url` (non-loopback) that Relay also listens on: [host, ip, port]. */
export function relayUrlAddrs(app: App, port: number): [string, string, number][] {
  const out: [string, string, number][] = [];
  for (const p of app.config().providers.values()) {
    const u = p.relay_url;
    if (u === null) continue;
    const rest = u.replace(/^http:\/\//, '').replace(/^https:\/\//, '');
    const hostport = rest.split('/')[0] ?? '';
    let host: string;
    let prt = port;
    const c = hostport.lastIndexOf(':');
    if (c >= 0) {
      host = hostport.slice(0, c).replace(/^\[+|\]+$/g, '');
      const n = Number(hostport.slice(c + 1));
      prt = Number.isInteger(n) && n >= 0 && n <= 65535 && hostport.slice(c + 1) !== '' ? n : port;
    } else host = hostport;
    if (['127.0.0.1', 'localhost', '::1', '0.0.0.0', ''].includes(host)) continue;
    if (net.isIP(host) === 0) continue;
    if (!out.some(([, ip, pp]) => ip === host && pp === prt)) out.push([host, host, prt]);
  }
  return out;
}

export interface Started {
  port: number;
  /** Resolves when the server has stopped (after app.shutdown). */
  done: Promise<void>;
}

/** Bind and serve on 127.0.0.1 (and relay_url addresses). */
export async function start(app: App, port: number, tools: Tools): Promise<Started> {
  const extrasPre = relayUrlAddrs(app, port);
  const hosts = ['localhost', '127.0.0.1', '::1', ...extrasPre.map(([h]) => h.toLowerCase())];
  const cbHosts = extrasPre.map(([h]) => h.toLowerCase());
  const mcp = new McpHttp(app, tools, hosts);

  const handler = async (req: IncomingMessage, res: ServerResponse) => {
    try {
      const url = new URL(req.url ?? '/', 'http://x');
      const pathName = url.pathname;
      if (pathName === '/health') {
        if (req.method !== 'GET' && req.method !== 'HEAD') return text(res, 405, '');
        return text(res, 200, JSON.stringify({ name: NAME, version: VERSION }), 'application/json');
      }
      const isMcp = pathName === '/mcp' || pathName.startsWith('/mcp/');
      const protectedPath = isMcp || pathName === '/events' || pathName === '/admin/restart';
      if (!protectedPath) return text(res, 404, '');
      // auth
      const key = bearer(req);
      if (key === undefined) return text(res, 401, 'missing bearer key (relay key add <name>)');
      let row;
      try {
        row = app.db.lookupKey(key);
      } catch {
        row = undefined;
      }
      if (!row) return text(res, 401, 'unknown or revoked key');
      const host = String(req.headers.host ?? '').toLowerCase();
      const ho = hostOnly(host);
      if (cbHosts.some((h) => h === ho || h === host) && row.kind !== 'task')
        return text(res, 403, 'only per-task keys are accepted on a relay_url address');
      const caller: Caller = { name: row.name, kind: row.kind, task_id: row.task_id };
      if (isMcp) {
        if (pathName !== '/mcp') return text(res, 404, '');
        await mcp.handle(req, res, caller);
        if (req.method === 'DELETE' && res.statusCode === 202) res.statusCode = 204;
        return;
      }
      if (pathName === '/events') {
        if (req.method !== 'GET' && req.method !== 'HEAD') return text(res, 405, '');
        return handleEvents(app, req, res, url.searchParams);
      }
      if (req.method !== 'POST') return text(res, 405, '');
      return handleRestart(app, caller, res, url.searchParams);
    } catch (e: any) {
      if (!res.headersSent) text(res, 500, e?.message ?? String(e));
      else res.end();
    }
  };

  const servers: http.Server[] = [];
  const listen = (srv: http.Server, h: string, p: number) =>
    new Promise<void>((resolve, reject) => {
      srv.once('error', reject);
      srv.listen(p, h, () => {
        srv.off('error', reject);
        resolve();
      });
    });
  const main = http.createServer(handler);
  main.keepAliveTimeout = 75_000;
  try {
    await listen(main, '127.0.0.1', port);
  } catch (e: any) {
    throw new Error(`can't listen on 127.0.0.1:${port} (is Relay already running?): ${e.message}`);
  }
  servers.push(main);
  const addr = main.address() as net.AddressInfo;
  app.port = addr.port;
  // The interface may not exist yet (e.g. WSL not started): keep retrying.
  for (const [h, ip, p] of relayUrlAddrs(app, addr.port)) {
    const tryBind = async () => {
      while (!app.shutdown.isCancelled) {
        const srv = http.createServer(handler);
        try {
          await listen(srv, ip, p);
          console.error(`also listening on ${ip}:${p} (relay_url ${h})`);
          servers.push(srv);
          return;
        } catch {
          await new Promise<void>((r) => {
            const t = setTimeout(r, 30_000);
            app.shutdown.onCancel(() => {
              clearTimeout(t);
              r();
            });
          });
        }
      }
    };
    void tryBind();
  }
  const done = new Promise<void>((resolve) => {
    app.shutdown.onCancel(() => {
      let left = servers.length;
      if (!left) resolve();
      for (const s of servers) {
        s.close(() => {
          if (--left === 0) resolve();
        });
        s.closeAllConnections?.();
      }
    });
  });
  return { port: addr.port, done };
}
