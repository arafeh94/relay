// Test harness (port of tests/common/mod.rs): a Relay service on a random
// port with a temp data dir, fake-cli providers, and an MCP client holding a key.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { randomUUID } from 'node:crypto';
import { fileURLToPath } from 'node:url';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StreamableHTTPClientTransport } from '@modelcontextprotocol/sdk/client/streamableHttp.js';

const here = path.dirname(fileURLToPath(import.meta.url));
export const RELAY_JS = path.resolve(here, '..', 'dist', 'relay.js');
export const FAKE_JS = path.resolve(here, 'fake-cli.js');

// Set once before anything reads them.
const secrets = path.join(os.tmpdir(), `relay-node-test-secrets-${process.pid}.json`);
fs.writeFileSync(secrets, '{"test/foo": "s3cret-value"}');
process.env.RELAY_SECRETS_FILE = secrets;
process.env.RELAY_NO_TOAST = '1';
process.env.RELAY_NODE_SCRIPT = RELAY_JS;

const { openApp, setInstallHint } = await import('../dist/app.js');
const { installHint } = await import('../dist/install.js');
const { setToolsInstallHint } = await import('../dist/tools.js');
const { makeTools } = await import('../dist/cli.js');
const server = await import('../dist/server.js');
const { Paths } = await import('../dist/paths.js');
const { newKey } = await import('../dist/util.js');
setInstallHint(installHint);
setToolsInstallHint(installHint);

/** The program part of a `run` array that starts fake-cli (TOML literal strings). */
export function fake(): string {
  return `'${process.execPath}', '${FAKE_JS}'`;
}

export function tmpdir(tag: string): string {
  const d = path.join(os.tmpdir(), `relay-test-${tag}-${randomUUID().replace(/-/g, '')}`);
  fs.mkdirSync(d, { recursive: true });
  return d;
}

/** Claude-like stream-json provider on fake-cli. */
export function jsonProvider(name: string, extraRun: string[], extraToml: string): string {
  const extra = extraRun.map((a) => `, "${a}"`).join('');
  return `name = "${name}"
run = [${fake()}, "--format", "jsonl", "--stdin-jsonl"${extra}, "{args}"]
prompt = "stdin-jsonl"
timeout_s = 60
concurrency = 2
[model]
args = ["--model", "{model}"]
default = "fake-default"
[models]
run = [${fake()}, "models"]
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
run = [${fake()}, "auth"]
ok = "json:loggedIn=true"
login_hint = "fake login"
[limits]
patterns = ["usage limit"]
reset = "resets? (?:at|in) ([^.\\\\n]+)"
${extraToml}
`;
}

/** Plain-text provider on fake-cli (prompt as the last argument). */
export function textProvider(name: string, extraRun: string[], extraToml: string): string {
  const extra = extraRun.map((a) => `, "${a}"`).join('');
  return `name = "${name}"
run = [${fake()}, "--format", "text"${extra}, "{args}"]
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

export type Progress = { progress: number; message?: string };

export async function connect(base: string, key: string, onProgress?: (p: Progress) => void): Promise<McpClient> {
  const t = new StreamableHTTPClientTransport(new URL(`${base}/mcp`), { requestInit: { headers: { Authorization: `Bearer ${key}` } } });
  const c = new Client({ name: 'relay-node-test', version: '0' });
  await c.connect(t);
  return new McpClient(c, onProgress);
}

export class McpClient {
  c: Client;
  onProgress?: (p: Progress) => void;
  constructor(c: Client, onProgress?: (p: Progress) => void) {
    this.c = c;
    this.onProgress = onProgress;
  }
  /** Call a tool: [ok, JSON value (or the text when it isn't JSON)]. */
  async call(tool: string, args: any = {}): Promise<[boolean, any]> {
    // Like rmcp's client, every call carries a progress token.
    const r: any = await this.c.callTool({ name: tool, arguments: args }, undefined, {
      timeout: 600_000,
      onprogress: (p: any) => this.onProgress?.(p),
    });
    const text = (r.content ?? []).filter((x: any) => x.type === 'text').map((x: any) => x.text).join('\n');
    let v: any;
    try {
      v = JSON.parse(text);
    } catch {
      v = text;
    }
    return [r.isError !== true, v];
  }
  close(): Promise<void> {
    return this.c.close();
  }
}

export class H {
  dir: string;
  app: any;
  base: string;
  key: string;
  client: McpClient;
  done: Promise<void>;
  constructor(dir: string, app: any, base: string, key: string, client: McpClient, done: Promise<void>) {
    Object.assign(this, { dir, app, base, key, client, done });
  }

  static async start(providers: [string, string][], routes: string): Promise<H> {
    const dir = tmpdir('home');
    const paths = Paths.at(dir);
    paths.ensure();
    fs.writeFileSync(paths.relayToml(), 'port = 0\ndefault_route = "main"\n');
    fs.writeFileSync(paths.routesToml(), routes);
    for (const [name, text] of providers) fs.writeFileSync(path.join(paths.providers(), `${name}.toml`), text);
    const app = await openApp(paths);
    const started = await server.start(app, 0, makeTools(app));
    const key = newKey();
    app.db.addKey('test', key, 'client', null);
    const base = `http://127.0.0.1:${started.port}`;
    const client = await connect(base, key);
    return new H(dir, app, base, key, client, started.done);
  }

  call(tool: string, args: any = {}): Promise<[boolean, any]> {
    return this.client.call(tool, args);
  }

  writeProvider(name: string, text: string): void {
    fs.writeFileSync(path.join(this.app.paths.providers(), `${name}.toml`), text);
  }

  async stop(): Promise<void> {
    await this.client.close().catch(() => {});
    this.app.shutdown.cancel();
    await this.done;
    this.app.db.close?.();
  }
}

export function sleep(ms: number): Promise<void> {
  return new Promise((r) => setTimeout(r, ms));
}

export function cwd(): string {
  return tmpdir('cwd');
}

export async function startTask(h: H, args: any): Promise<string> {
  const [ok, v] = await h.call('run_task', args);
  if (!ok) throw new Error(`run_task: ${JSON.stringify(v)}`);
  return v.task_id;
}

export async function waitState(h: H, id: string, want: string[], secs: number): Promise<any> {
  const deadline = Date.now() + secs * 1000;
  for (;;) {
    const [, v] = await h.call('task_status', { task_id: id });
    if (want.includes(v.state)) return v;
    if (Date.now() > deadline) throw new Error(`task ${id} never reached ${want}: ${JSON.stringify(v)}`);
    await sleep(100);
  }
}

/** Read an SSE response until every marker was seen (or the deadline). */
export async function readUntil(resp: Response, until: string[], secs: number): Promise<string> {
  const reader = resp.body!.getReader();
  const dec = new TextDecoder();
  let seen = '';
  const deadline = Date.now() + secs * 1000;
  while (!until.every((u) => seen.includes(u))) {
    const left = deadline - Date.now();
    if (left <= 0) break;
    const r: any = await Promise.race([reader.read(), sleep(left).then(() => ({ timeout: true }))]);
    if (r.timeout || r.done) break;
    seen += dec.decode(r.value, { stream: true });
  }
  reader.cancel().catch(() => {});
  return seen;
}
