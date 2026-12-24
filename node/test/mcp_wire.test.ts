import { readFileSync } from 'node:fs';
// The HTTP/MCP surface matches the Rust runtime's (texts and codes captured
// from a running relay.exe): auth, routes, sessions, errors, tool list.
import { after, before, test } from 'node:test';
import assert from 'node:assert/strict';
import { H, jsonProvider } from './common.ts';
import { TOOL_DEFS } from '../dist/toolDefs.js';

const VERSION = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8')).version;

let h: H;
before(async () => {
  h = await H.start([['fj', jsonProvider('fj', [], '')]], '');
});
after(async () => {
  await h.stop();
});

const INIT = (v = '2025-06-18') => ({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: v, capabilities: {}, clientInfo: { name: 'w', version: '1' } } });

async function post(body: any, sid?: string | null, extra: Record<string, string> = {}) {
  const headers: Record<string, string> = {
    authorization: `Bearer ${h.key}`,
    accept: 'application/json, text/event-stream',
    'content-type': 'application/json',
    ...extra,
  };
  if (sid) {
    headers['mcp-session-id'] = sid;
    headers['mcp-protocol-version'] = '2025-06-18';
  }
  const r = await fetch(`${h.base}/mcp`, { method: 'POST', headers, body: typeof body === 'string' ? body : JSON.stringify(body) });
  return { status: r.status, sid: r.headers.get('mcp-session-id'), ctype: r.headers.get('content-type'), text: await r.text() };
}

/** The JSON-RPC message in an SSE body. */
function msg(text: string): any {
  for (const l of text.split('\n')) if (l.startsWith('data: {')) return JSON.parse(l.slice(6));
  return undefined;
}

async function session(): Promise<string> {
  const r = await post(INIT());
  await post({ jsonrpc: '2.0', method: 'notifications/initialized' }, r.sid);
  return r.sid!;
}

test('health, auth and unknown routes', async () => {
  let r = await fetch(`${h.base}/health`);
  assert.equal(r.status, 200);
  assert.equal(await r.text(), JSON.stringify({ name: 'relay', version: VERSION }));
  r = await fetch(`${h.base}/health`, { method: 'POST' });
  assert.equal(r.status, 405);
  assert.equal(await r.text(), '');
  r = await fetch(`${h.base}/mcp`, { method: 'POST', body: '{}' });
  assert.equal(r.status, 401);
  assert.equal(await r.text(), 'missing bearer key (relay key add <name>)');
  r = await fetch(`${h.base}/events`, { headers: { authorization: 'Bearer rk_nope' } });
  assert.equal(r.status, 401);
  assert.equal(await r.text(), 'unknown or revoked key');
  r = await fetch(`${h.base}/nope`);
  assert.equal(r.status, 404);
  assert.equal(await r.text(), '');
});

test('initialize, versions and sessions', async () => {
  let r = await post(INIT());
  assert.equal(r.status, 200);
  assert.equal(r.ctype, 'text/event-stream');
  assert.match(r.text, /^data: \nid: 0\nretry: 3000\n\n/);
  const res = msg(r.text).result;
  assert.deepEqual(res.serverInfo, { name: 'relay', version: VERSION });
  assert.deepEqual(res.capabilities, { tools: {} });
  assert.equal(res.protocolVersion, '2025-06-18');
  assert.ok(res.instructions.startsWith('Relay runs LLM agent CLIs on this PC'));
  assert.equal(msg((await post(INIT('2024-11-05'))).text).result.protocolVersion, '2024-11-05');
  assert.equal(msg((await post(INIT('1999-01-01'))).text).result.protocolVersion, '2025-11-25');

  const sid = r.sid!;
  r = await post({ jsonrpc: '2.0', method: 'notifications/initialized' }, sid);
  assert.deepEqual([r.status, r.text], [202, '']);
  r = await post({ jsonrpc: '2.0', id: 2, method: 'ping' }, sid);
  assert.deepEqual(msg(r.text), { jsonrpc: '2.0', id: 2, result: {} });
  assert.match(r.text, /id: 1\/\d+\n\n$/);
  r = await post({ jsonrpc: '2.0', id: 3, method: 'ping' }, 'nope');
  assert.deepEqual([r.status, r.text, r.ctype], [404, 'Not Found: Session not found', null]);
  r = await post({ jsonrpc: '2.0', id: 3, method: 'ping' });
  assert.deepEqual([r.status, r.text], [400, 'Bad Request: Session ID is required']);
  r = await post({ jsonrpc: '2.0', id: 4, method: 'ping' }, sid, { accept: 'application/json' });
  assert.deepEqual([r.status, r.text], [406, 'Not Acceptable: Client must accept both application/json and text/event-stream']);
  r = await post('{not json', sid);
  assert.equal(r.status, 400);
  assert.deepEqual(JSON.parse(r.text), { jsonrpc: '2.0', error: { code: -32700, message: 'Parse error: key must be a string at line 1 column 2' } });
  r = await post([{ jsonrpc: '2.0', id: 5, method: 'ping' }], sid);
  assert.deepEqual(JSON.parse(r.text).error, { code: -32600, message: 'Invalid request: unrecognized JSON-RPC message' });
  const del = await fetch(`${h.base}/mcp`, { method: 'DELETE', headers: { authorization: `Bearer ${h.key}`, 'mcp-session-id': sid } });
  assert.equal(del.status, 204);
  r = await post({ jsonrpc: '2.0', id: 6, method: 'ping' }, sid);
  assert.equal(r.status, 404);
});

test('tools/list is the Rust tool list', async () => {
  const sid = await session();
  const r = msg((await post({ jsonrpc: '2.0', id: 2, method: 'tools/list' }, sid)).text);
  const names = r.result.tools.map((t: any) => t.name);
  assert.equal(names.length, 34);
  assert.deepEqual(
    names,
    TOOL_DEFS.map((t: any) => t.name),
  );
  for (const t of r.result.tools) assert.equal(t.inputSchema.type, 'object', t.name);
});

test('tool errors as rmcp writes them', async () => {
  const sid = await session();
  const call = async (name: string, args: any) => msg((await post({ jsonrpc: '2.0', id: 9, method: 'tools/call', params: { name, arguments: args } }, sid)).text);
  assert.deepEqual((await call('no_such_tool', {})).error, { code: -32602, message: 'tool not found' });
  const text = async (name: string, args: any) => {
    const m = await call(name, args);
    assert.equal(m.result.isError, true, JSON.stringify(m));
    return m.result.content[0].text;
  };
  assert.equal(await text('ask', {}), 'failed to deserialize parameters: missing field `prompt`');
  assert.equal(await text('task_log', { task_id: 'x', since: 'abc' }), 'failed to deserialize parameters: invalid type: string "abc", expected u64');
  assert.equal(await text('task_log', { task_id: 'x', since: -1 }), 'failed to deserialize parameters: invalid value: integer `-1`, expected u64');
  assert.equal(await text('task_log', { task_id: 'x', since: 1.5 }), 'failed to deserialize parameters: invalid type: floating point `1.5`, expected u64');
  assert.equal(await text('task_status', { task_id: null }), 'failed to deserialize parameters: invalid type: null, expected a string');
  assert.equal(await text('ask', { prompt: 'x', attachments: [{}] }), 'failed to deserialize parameters: missing field `path`');
  const m = msg((await post({ jsonrpc: '2.0', id: 10, method: 'resources/list' }, sid)).text);
  assert.deepEqual(m.error, { code: -32601, message: 'resources/list' });
});
