// Black-box test harness: starts whichever Relay RELAY_CMD names as a separate
// process with a temp data dir (RELAY_HOME), fake-cli providers and a client key,
// and talks to it only through its CLI, HTTP endpoints, MCP tools and data files.

import { spawn, spawnSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StreamableHTTPClientTransport } from '@modelcontextprotocol/sdk/client/streamableHttp.js';

export const CONF_DIR = path.dirname(fileURLToPath(import.meta.url));
/** Forward slashes: safe inside TOML strings and JS alike. */
export const slash = (p) => String(p).replaceAll('\\', '/');
export const NODE = slash(process.execPath);
export const FAKE_JS = slash(path.join(CONF_DIR, 'fake-cli.js'));
export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---------- RELAY_CMD ----------

/** Split a command line into words (double or single quotes group). */
export function splitCommand(s) {
  const out = [];
  let cur = '';
  let quote = null;
  let any = false;
  for (const ch of s.trim()) {
    if (quote) {
      if (ch === quote) quote = null;
      else cur += ch;
    } else if (ch === '"' || ch === "'") {
      quote = ch;
      any = true;
    } else if (/\s/.test(ch)) {
      if (cur || any) out.push(cur);
      cur = '';
      any = false;
    } else {
      cur += ch;
    }
  }
  if (cur || any) out.push(cur);
  return out;
}

const ORIGINAL_PATH = process.env.PATH ?? '';

/** Find a program on the original PATH (with PATHEXT on Windows). */
function which(name) {
  if (path.isAbsolute(name) || name.includes('/') || name.includes('\\')) return path.resolve(CONF_DIR, name);
  const exts = process.platform === 'win32' ? (process.env.PATHEXT ?? '.EXE;.CMD;.BAT;.COM').split(';').filter(Boolean) : [''];
  for (const dir of ORIGINAL_PATH.split(path.delimiter).filter(Boolean)) {
    for (const ext of ['', ...exts]) {
      const p = path.join(dir, name + ext);
      try {
        if (fs.statSync(p).isFile()) return p;
      } catch {
        /* next */
      }
    }
  }
  return name;
}

/**
 * The Relay under test. RELAY_CMD is an exe path or a command line such as
 * `node C:\...\node\dist\relay.js`; default ../target/debug/relay.exe.
 */
export function relayCmd() {
  const raw = process.env.RELAY_CMD?.trim() || path.join(CONF_DIR, '..', 'target', 'debug', process.platform === 'win32' ? 'relay.exe' : 'relay');
  const words = splitCommand(raw);
  // A bare path with spaces and no quotes: take it whole if it exists.
  if (words.length > 1 && !process.env.RELAY_CMD?.includes('"') && fs.existsSync(raw)) return { program: raw, args: [], singleExe: true };
  const program = which(words[0]);
  const args = words.slice(1).map((a) => (/\.(c?js|mjs)$/i.test(a) && !path.isAbsolute(a) ? path.resolve(CONF_DIR, a) : a));
  const singleExe = args.length === 0 && /\.exe$/i.test(program);
  return { program, args, singleExe };
}

// ---------- environment ----------

/** Starter CLIs Relay would turn into live providers when found on PATH. */
const STARTER_CLIS = ['claude', 'opencode', 'ori', 'deepcode', 'codex', 'agy', 'qwen'];
const CLI_EXTS = ['exe', 'cmd', 'bat', 'com', 'js'];

/**
 * PATH without the folders that hold real agent CLIs: `relay serve` places a
 * starter provider (and the user's Claude profiles) live only when its CLI is
 * on PATH, and tests must never run a real agent.
 */
export const TEST_PATH = ORIGINAL_PATH.split(path.delimiter)
  .filter((d) => d && !STARTER_CLIS.some((n) => CLI_EXTS.some((e) => fs.existsSync(path.join(d, `${n}.${e}`)))))
  .join(path.delimiter);

/** The env every Relay process gets. */
export function relayEnv(home, extra = {}) {
  const env = {};
  for (const [k, v] of Object.entries(process.env)) {
    if (k.toUpperCase() === 'PATH' || k.startsWith('RELAY_') || k.startsWith('FAKE_')) continue;
    env[k] = v;
  }
  env.PATH = TEST_PATH;
  env.RELAY_HOME = home;
  env.RELAY_NO_TOAST = '1';
  env.RELAY_SECRETS_FILE = path.join(home, 'test-secrets.json');
  const cmd = relayCmd();
  // The agent host is `relay.exe agent-host <dir>`; RELAY_EXE names that exe.
  // A non-exe runtime (node relay.js) must find its own entry point instead.
  if (cmd.singleExe) env.RELAY_EXE = cmd.program;
  return { ...env, ...extra };
}

// ---------- temp dirs ----------

const allTemp = new Set();

/** A fresh folder under the OS temp dir (deleted by H.close or at exit). */
export function tmpdir(tag) {
  const d = path.join(os.tmpdir(), `relay-conf-${tag}-${crypto.randomBytes(6).toString('hex')}`);
  fs.mkdirSync(d, { recursive: true });
  allTemp.add(d);
  return d;
}

export function rmrf(d) {
  try {
    fs.rmSync(d, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  } catch {
    /* best effort */
  }
  allTemp.delete(d);
}

process.on('exit', () => {
  for (const d of allTemp) {
    try {
      fs.rmSync(d, { recursive: true, force: true });
    } catch {
      /* best effort */
    }
  }
});

// ---------- providers ----------

/** The `run` prefix that starts fake-cli: node, then the script. */
export const FAKE_RUN = `'${NODE}', '${FAKE_JS}'`;

/** Claude-like stream-json provider on fake-cli. */
export function jsonProvider(name, extraRun = [], extraToml = '') {
  const extra = extraRun.map((a) => `, "${a}"`).join('');
  return `name = "${name}"
run = [${FAKE_RUN}, "--format", "jsonl", "--stdin-jsonl"${extra}, "{args}"]
prompt = "stdin-jsonl"
timeout_s = 60
concurrency = 2
[model]
args = ["--model", "{model}"]
default = "fake-default"
[models]
run = [${FAKE_RUN}, "models"]
free = "-free$"
[output]
format = "jsonl"
done = "type=result"
text = "type=result:result"
stream = "event.delta.text"
session = "session_id"
model = "type=system:model"
tokens_in = ["type=result:usage.input_tokens", "type=result:usage.cache_read_input_tokens", "type=result:usage.cache_creation_input_tokens"]
tokens_out = "type=result:usage.output_tokens"
context = ["type=assistant:message.usage.input_tokens", "type=assistant:message.usage.cache_read_input_tokens", "type=assistant:message.usage.cache_creation_input_tokens"]
error = "is_error"
error_text = "type=result:result"
tool = "message.content[].type=tool_use"
[permissions]
max = "auto"
readonly = ["--mode", "readonly"]
ask = ["--mode", "ask"]
auto = ["--mode", "auto"]
allow = ["--mode", "allow"]
[resume]
args = ["--resume", "{session}"]
[steer]
mode = "stdin-jsonl"
[auth]
run = [${FAKE_RUN}, "auth"]
ok = "json:loggedIn=true"
login_hint = "fake login"
[limits]
patterns = ["usage limit"]
reset = "resets? (?:at|in) ([^.\\\\n]+)"
${extraToml}
`;
}

/** Plain-text provider on fake-cli (prompt as the last argument). */
export function textProvider(name, extraRun = [], extraToml = '') {
  const extra = extraRun.map((a) => `, "${a}"`).join('');
  return `name = "${name}"
run = [${FAKE_RUN}, "--format", "text"${extra}, "{args}"]
timeout_s = 60
[model]
args = ["--model", "{model}"]
default = "fake-default"
[permissions]
max = "auto"
ask = ["--mode", "ask"]
auto = ["--mode", "auto"]
allow = ["--mode", "allow"]
[limits]
patterns = ["usage limit"]
reset = "resets? (?:at|in) ([^.\\\\n]+)"
${extraToml}
`;
}

// ---------- processes ----------

export function freePort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.unref();
    s.on('error', reject);
    s.listen(0, '127.0.0.1', () => {
      const { port } = s.address();
      s.close(() => resolve(port));
    });
  });
}

/** Run a Relay CLI command to completion: {status, stdout, stderr}. */
export function runCli(home, args, { env = {}, input, timeout = 60_000 } = {}) {
  const cmd = relayCmd();
  const r = spawnSync(cmd.program, [...cmd.args, ...args], {
    env: relayEnv(home, env),
    input,
    timeout,
    encoding: 'utf8',
    windowsHide: true,
  });
  if (r.error) throw r.error;
  return { status: r.status, stdout: r.stdout ?? '', stderr: r.stderr ?? '' };
}

/** `relay key add <name>`: the key is the first line on stdout. */
export function addKey(home, name = 'test') {
  const r = runCli(home, ['key', 'add', name]);
  const key = r.stdout.split(/\r?\n/).map((l) => l.trim()).find(Boolean);
  if (r.status !== 0 || !key) throw new Error(`key add failed (${r.status}): ${r.stderr}`);
  return key;
}

/** Start `relay <args>` (default `serve`) as a child process. */
export function spawnRelay(home, args = ['serve'], { env = {}, stdio = ['ignore', 'pipe', 'pipe'] } = {}) {
  const cmd = relayCmd();
  const child = spawn(cmd.program, [...cmd.args, ...args], { env: relayEnv(home, env), stdio, windowsHide: true });
  child.output = '';
  const keep = (d) => {
    child.output = (child.output + d).slice(-20_000);
  };
  child.stdout?.setEncoding('utf8').on('data', keep);
  child.stderr?.setEncoding('utf8').on('data', keep);
  child.exited = new Promise((resolve) => child.on('exit', (code, signal) => resolve({ code, signal })));
  child.on('error', (e) => keep(`spawn error: ${e.message}\n`));
  return child;
}

export async function healthy(base) {
  try {
    const r = await fetch(`${base}/health`, { signal: AbortSignal.timeout(2000) });
    await r.text();
    return r.ok;
  } catch {
    return false;
  }
}

/** Wait until /health answers (and fail early if `proc` exits). */
export async function waitHealth(base, proc, ms = 20_000) {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    if (proc && proc.exitCode !== null) throw new Error(`relay exited with ${proc.exitCode} before answering: ${proc.output}`);
    if (await healthy(base)) return;
    await sleep(100);
  }
  throw new Error(`relay did not answer on ${base}/health: ${proc?.output ?? ''}`);
}

export async function waitDown(base, ms = 10_000) {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    if (!(await healthy(base))) return true;
    await sleep(100);
  }
  return false;
}

export async function kill(proc) {
  if (!proc || proc.exitCode !== null || proc.signalCode !== null) return;
  proc.kill();
  await Promise.race([proc.exited, sleep(10_000)]);
}

export function pidAlive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    return e.code === 'EPERM';
  }
}

/** Image name of a live pid (Windows: tasklist), or null. */
function imageName(pid) {
  if (process.platform !== 'win32') return pidAlive(pid) ? '?' : null;
  const r = spawnSync('tasklist', ['/FI', `PID eq ${pid}`, '/FO', 'CSV', '/NH'], { encoding: 'utf8', windowsHide: true });
  const m = /^"([^"]+)","(\d+)"/m.exec(r.stdout ?? '');
  return m && Number(m[2]) === pid ? m[1].toLowerCase() : null;
}

/**
 * Stop agent processes a test left behind (detached agent hosts and their CLIs),
 * found through the pid files in the data dir. Only processes that are Relay or
 * node are touched, so a reused pid never hits something else.
 */
export function killLeftovers(home) {
  const tasks = path.join(home, 'tasks');
  let ids = [];
  try {
    ids = fs.readdirSync(tasks);
  } catch {
    return;
  }
  const own = path.basename(relayCmd().program).toLowerCase();
  const allowed = new Set(['node.exe', 'relay.exe', 'fake-cli.exe', own]);
  for (const id of ids) {
    let turns = [];
    try {
      turns = fs.readdirSync(path.join(tasks, id)).filter((t) => t.startsWith('turn-'));
    } catch {
      continue;
    }
    for (const t of turns) {
      const dir = path.join(tasks, id, t, 'host');
      for (const f of ['child.pid', 'host.pid']) {
        let pid;
        try {
          pid = Number(fs.readFileSync(path.join(dir, f), 'utf8').trim());
        } catch {
          continue;
        }
        if (!pid || !pidAlive(pid)) continue;
        const img = imageName(pid);
        if (img && allowed.has(img)) {
          try {
            process.kill(pid);
          } catch {
            /* gone */
          }
        }
      }
    }
  }
}

// ---------- MCP ----------

/** An MCP client on `${base}/mcp` holding `key`. Rejects when the key is refused. */
export async function connect(base, key, name = 'relay-conformance') {
  const transport = new StreamableHTTPClientTransport(new URL(`${base}/mcp`), {
    requestInit: { headers: { Authorization: `Bearer ${key}` } },
  });
  const client = new Client({ name, version: '1.0.0' });
  await client.connect(transport);
  return client;
}

/** Call a tool: `{ok, value}` with value = the text content parsed as JSON, else the text. */
export async function callWith(client, tool, args = {}, opts = {}) {
  const r = await client.callTool({ name: tool, arguments: args }, undefined, { timeout: 180_000, ...opts });
  const text = (r.content ?? [])
    .filter((c) => c.type === 'text')
    .map((c) => c.text)
    .join('\n');
  let value;
  try {
    value = JSON.parse(text);
  } catch {
    value = text;
  }
  return { ok: r.isError !== true, value, raw: r };
}

// ---------- the harness ----------

export class H {
  /**
   * Start a Relay with these providers ([[name, toml], ...]) and routes.toml text.
   * relay.toml gets a free port and `default_route = "main"`.
   */
  static async start(providers = [], routes = '', { relayToml = '' } = {}) {
    const h = new H();
    h.home = tmpdir('home');
    fs.mkdirSync(h.providersDir, { recursive: true });
    h.port = await freePort();
    h.base = `http://127.0.0.1:${h.port}`;
    fs.writeFileSync(h.secretsFile, JSON.stringify({ 'test/foo': 's3cret-value' }));
    h.writeRelayToml(`default_route = "main"\n${relayToml}`);
    fs.writeFileSync(path.join(h.home, 'routes.toml'), routes);
    for (const [name, text] of providers) h.writeProvider(name, text);
    h.key = addKey(h.home, 'test');
    await h.startServe();
    h.client = await connect(h.base, h.key);
    return h;
  }

  get providersDir() {
    return path.join(this.home, 'providers');
  }
  get secretsFile() {
    return path.join(this.home, 'test-secrets.json');
  }
  taskDir(id) {
    return path.join(this.home, 'tasks', id);
  }

  /** relay.toml: `port = <this port>` plus `rest`. */
  writeRelayToml(rest = '') {
    fs.writeFileSync(path.join(this.home, 'relay.toml'), `port = ${this.port}\n${rest}`);
  }

  writeProvider(name, text) {
    fs.writeFileSync(path.join(this.providersDir, `${name}.toml`), text);
  }

  async call(tool, args = {}, opts) {
    return callWith(this.client, tool, args, opts);
  }

  async startServe() {
    this.proc = spawnRelay(this.home, ['serve']);
    await waitHealth(this.base, this.proc);
  }

  /** Hard-kill `relay serve` (like a crash). */
  async stopServe() {
    await kill(this.proc);
  }

  /** Kill the service and start it again on the same data dir; reconnects the client. */
  async restart() {
    try {
      await this.client?.close();
    } catch {
      /* ignore */
    }
    await this.stopServe();
    await sleep(300);
    await this.startServe();
    this.client = await connect(this.base, this.key);
  }

  async close() {
    // Cancel what still runs, so agent hosts don't outlive the test.
    try {
      if (this.proc && this.proc.exitCode === null) {
        const { value } = await this.call('tasks', {}, { timeout: 10_000 });
        for (const t of Array.isArray(value) ? value : []) {
          if (['queued', 'running', 'needs_input'].includes(t.state)) {
            await this.call('cancel', { task_id: t.task_id }, { timeout: 15_000 }).catch(() => {});
          }
        }
      }
    } catch {
      /* best effort */
    }
    try {
      await this.client?.close();
    } catch {
      /* ignore */
    }
    await kill(this.proc);
    killLeftovers(this.home);
    await sleep(200);
    // `{task}.cancelled` markers that [cancel] commands wrote into the temp dir.
    try {
      for (const id of fs.readdirSync(path.join(this.home, 'tasks'))) fs.rmSync(path.join(os.tmpdir(), `${id}.cancelled`), { force: true });
    } catch {
      /* no tasks */
    }
    for (const d of [...allTemp]) rmrf(d);
  }
}

/** Poll task_status until its state is one of `want`. */
export async function waitState(h, id, want, secs) {
  const deadline = Date.now() + secs * 1000;
  for (;;) {
    const { value } = await h.call('task_status', { task_id: id });
    if (want.includes(value?.state)) return value;
    if (Date.now() > deadline) throw new Error(`task ${id} never reached ${JSON.stringify(want)}: ${JSON.stringify(value)}`);
    await sleep(100);
  }
}

/** Read an SSE response until every string in `until` was seen (or `ms` passed). */
export async function readSse(resp, until, ms = 30_000) {
  const reader = resp.body.getReader();
  const dec = new TextDecoder();
  let seen = '';
  const deadline = Date.now() + ms;
  try {
    while (!until.every((u) => seen.includes(u))) {
      const left = deadline - Date.now();
      if (left <= 0) break;
      let timer;
      const r = await Promise.race([reader.read(), new Promise((res) => (timer = setTimeout(() => res({ timeout: true }), left)))]);
      clearTimeout(timer);
      if (r.timeout || r.done) break;
      seen += dec.decode(r.value, { stream: true });
    }
  } finally {
    reader.cancel().catch(() => {});
  }
  return seen;
}

/** SSE blocks as [event, data] (data parsed as JSON). */
export function sseEvents(raw) {
  return raw
    .replaceAll('\r\n', '\n')
    .split('\n\n')
    .map((b) => {
      const lines = b.split('\n');
      const ev = lines.find((l) => l.startsWith('event:'));
      const data = lines.find((l) => l.startsWith('data:'));
      if (!ev || !data) return null;
      try {
        return [ev.slice(6).trim(), JSON.parse(data.slice(5).trim())];
      } catch {
        return null;
      }
    })
    .filter(Boolean);
}

/** git in a folder (throws on failure); returns stdout. */
export function git(dir, args) {
  const r = spawnSync('git', args, { cwd: dir, encoding: 'utf8', windowsHide: true });
  if (r.status !== 0) throw new Error(`git ${args.join(' ')}: ${r.stderr}`);
  return r.stdout;
}
