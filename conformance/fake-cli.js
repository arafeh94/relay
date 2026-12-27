#!/usr/bin/env node
// fake-cli: a scripted stand-in for an agent CLI (JavaScript port of
// src/bin/fake-cli.rs: same arguments, output, timing, exit codes and files).
// No network, no quota. Behaviour comes from flags and from keywords in the prompt:
//   --format text|jsonl     output style (jsonl = Claude-like stream-json)
//   --stdin                 read the prompt from stdin (plain text)
//   --stdin-jsonl           read stream-json user messages from stdin; exit on EOF
//   --needs-event           with --stdin-jsonl: refuse a message without "event":"user" (as Antigravity's agy does)
//   --model M, --resume S, --mode X   echoed back
//   auth [out]              print {"loggedIn": ...}
//   models                  print a model list
//   usage                   print opencode-like stats JSON
//   touch <file> [text...]  write a file
//   check                   exit 1 with "server down" when FAKE_DOWN is set
// Prompt keywords: LIMIT, FAIL, SLOW, TOOL, TOOL_THEN_FAIL, EDIT:<file>, ENV:<NAME>,
// ASK_PERMISSION, WAIT_STEER, ARGS, SCHEMA_BAD, SCHEMA_GOOD, SLEEP:<s>, HOLD:<s>,
// DRIP:<n>, CHILD:<provider>/<prompt>, CHILD_WAIT.
// Env: FAKE_LOG (append argv as JSON), FAKE_AUTH=out, FAKE_DOWN, FAKE_SESSION_DIR.

import fs from 'node:fs';
import path from 'node:path';

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function writeAll(fd, text) {
  const buf = Buffer.from(text, 'utf8');
  let off = 0;
  while (off < buf.length) {
    try {
      off += fs.writeSync(fd, buf, off, buf.length - off);
    } catch (e) {
      if (e.code === 'EAGAIN') continue;
      if (e.code === 'EPIPE') return;
      throw e;
    }
  }
}
const println = (s) => writeAll(1, `${s}\n`);
const eprintln = (s) => writeAll(2, `${s}\n`);
const out = (v) => println(JSON.stringify(v));

function textOf(msg) {
  const c = msg?.message?.content;
  if (!Array.isArray(c)) return '';
  return c.map((b) => (typeof b?.text === 'string' ? b.text : null)).filter((t) => t !== null).join('');
}

/** Line reader over stdin: next() resolves to a line, or null at EOF. */
function stdinLines() {
  let buf = '';
  let ended = false;
  const lines = [];
  const waiters = [];
  const flush = () => {
    while (waiters.length && (lines.length || ended)) {
      waiters.shift()(lines.length ? lines.shift() : null);
    }
  };
  process.stdin.setEncoding('utf8');
  process.stdin.on('data', (d) => {
    buf += d;
    let i;
    while ((i = buf.indexOf('\n')) >= 0) {
      lines.push(buf.slice(0, i).replace(/\r$/, ''));
      buf = buf.slice(i + 1);
    }
    flush();
  });
  process.stdin.on('end', () => {
    if (buf.length) lines.push(buf.replace(/\r$/, ''));
    buf = '';
    ended = true;
    flush();
  });
  process.stdin.on('error', () => {
    ended = true;
    flush();
  });
  return {
    next() {
      return new Promise((resolve) => {
        waiters.push(resolve);
        flush();
      });
    },
  };
}

function readAllStdin() {
  return new Promise((resolve) => {
    let s = '';
    process.stdin.setEncoding('utf8');
    process.stdin.on('data', (d) => (s += d));
    process.stdin.on('end', () => resolve(s));
    process.stdin.on('error', () => resolve(s));
  });
}

/** Digits right after `tag` in `s` (Rust: take_while ascii digit, parse, else 1). */
function numAfter(s, tag) {
  const i = s.indexOf(tag);
  if (i < 0) return null;
  const m = /^\d+/.exec(s.slice(i + tag.length));
  return m ? Number(m[0]) : 1;
}

function toolText(v) {
  if (v && Object.prototype.hasOwnProperty.call(v, 'error')) return `rpc error: ${JSON.stringify(v.error)}`;
  const text = typeof v?.result?.content?.[0]?.text === 'string' ? v.result.content[0].text : '';
  if (v?.result?.isError === true) return `tool error: ${text}`;
  return text;
}

/** Minimal MCP client: initialize, then call one tool (reads the per-task config). */
async function mcpCall(config, tool, args) {
  let cfg;
  try {
    cfg = JSON.parse(fs.readFileSync(config, 'utf8'));
  } catch (e) {
    throw new Error(e.message);
  }
  const srv = cfg?.mcpServers?.relay ?? {};
  const url = srv.env?.RELAY_AGENT_URL ?? srv.url;
  if (typeof url !== 'string') throw new Error('no url');
  const auth = srv.env?.RELAY_AGENT_KEY ? `Bearer ${srv.env.RELAY_AGENT_KEY}` : srv.headers?.Authorization;
  if (typeof auth !== 'string') throw new Error('no auth');
  const post = (body, session) => {
    const headers = { authorization: auth, accept: 'application/json, text/event-stream', 'content-type': 'application/json' };
    if (session) {
      headers['mcp-session-id'] = session;
      headers['mcp-protocol-version'] = '2025-06-18';
    }
    return fetch(url, { method: 'POST', headers, body: JSON.stringify(body) });
  };
  const init = await post({
    jsonrpc: '2.0',
    id: 1,
    method: 'initialize',
    params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'fake-cli', version: '1' } },
  });
  const session = init.headers.get('mcp-session-id') ?? undefined;
  await init.text();
  try {
    const r = await post({ jsonrpc: '2.0', method: 'notifications/initialized' }, session);
    await r.text();
  } catch {
    /* ignored, like the Rust original */
  }
  const r = await post({ jsonrpc: '2.0', id: 2, method: 'tools/call', params: { name: tool, arguments: args } }, session);
  const body = await r.text();
  for (const line of body.split('\n')) {
    const l = line.startsWith('data:') ? line.slice(5).trim() : line.trim();
    try {
      const v = JSON.parse(l);
      if (v && v.id === 2) return v;
    } catch {
      /* not JSON */
    }
  }
  throw new Error(`no reply in: ${body}`);
}

async function main() {
  const args = process.argv.slice(2);
  if (process.env.FAKE_LOG) {
    try {
      fs.appendFileSync(process.env.FAKE_LOG, `${JSON.stringify(args)}\n`);
    } catch {
      /* ignored */
    }
  }
  if (args[0] === 'auth') {
    const signed = args[1] !== 'out' && process.env.FAKE_AUTH !== 'out';
    out({ loggedIn: signed });
    return;
  }
  if (args[0] === 'models') {
    println('fake/alpha-free\nfake/beta\nfake/gamma-free');
    return;
  }
  if (args[0] === 'usage') {
    out({
      cost: 0.25,
      models: [{ cost: 0.2, model: { id: 'm1', providerID: 'fake' }, steps: 4 }],
      prompts: 9,
      sessions: 3,
      tokens: { cache: { read: 9000 }, input: 1500, output: 200 },
    });
    return;
  }
  if (args[0] === 'touch') {
    try {
      fs.writeFileSync(args[1] ?? '', args.slice(2).join(' '));
    } catch {
      /* ignored */
    }
    return;
  }
  if (args[0] === 'check') {
    if (process.env.FAKE_DOWN !== undefined) {
      eprintln('server down');
      process.exit(1);
    }
    return;
  }
  const flag = (f) => args.includes(f);
  const val = (f) => {
    const i = args.indexOf(f);
    return i >= 0 && i + 1 < args.length ? args[i + 1] : undefined;
  };
  const format = val('--format') ?? 'text';
  const model = val('--model') ?? 'fake-default';
  const session = val('--resume') ?? `sess-${process.pid}`;
  const mode = val('--mode') ?? 'none';

  const jsonlIn = flag('--stdin-jsonl');
  let reader = null;
  let prompt;
  if (jsonlIn) {
    reader = stdinLines();
    const first = (await reader.next()) ?? '';
    let v = null;
    try {
      v = JSON.parse(first);
    } catch {
      v = null;
    }
    if (flag('--needs-event') && v?.event !== 'user') {
      process.stderr.write('Error: stream input message is missing the "event" field\n');
      process.exit(2);
    }
    const content = v?.message?.content;
    const images = Array.isArray(content) ? content.filter((b) => b?.type === 'image').length : 0;
    prompt = images > 0 ? `${textOf(v)} images:${images}` : textOf(v);
  } else if (flag('--stdin')) {
    prompt = await readAllStdin();
  } else {
    prompt = args.length ? args[args.length - 1] : '';
  }

  // Keywords inside a CHILD:<provider>/<prompt> token belong to the child.
  const own = prompt.split(/\s+/).filter((w) => w && !w.startsWith('CHILD:')).join(' ');
  const sleepS = numAfter(own, 'SLEEP:');
  if (sleepS !== null) await sleep(sleepS * 1000);
  const mcp = val('--mcp-config');
  let mcpNote = '';
  if (prompt.includes('ASK_PERMISSION')) {
    if (mcp === undefined) {
      mcpNote = ' permission: no mcp config';
    } else {
      try {
        const v = await mcpCall(mcp, 'approve', { tool_name: 'Bash', input: { command: 'echo hi' } });
        let inner = null;
        try {
          inner = JSON.parse(toolText(v));
        } catch {
          inner = null;
        }
        mcpNote = ` permission: ${typeof inner?.behavior === 'string' ? inner.behavior : '?'}`;
      } catch (e) {
        mcpNote = ` permission error: ${e.message}`;
      }
    }
  }
  const ci = prompt.indexOf('CHILD:');
  if (ci >= 0) {
    const spec = /^\S*/.exec(prompt.slice(ci + 6))[0];
    const slash = spec.indexOf('/');
    const [prov, childPrompt] = slash >= 0 ? [spec.slice(0, slash), spec.slice(slash + 1)] : [spec, 'SLEEP:20'];
    const cwd = process.cwd();
    if (mcp === undefined) {
      mcpNote = ' child: no mcp config';
    } else {
      try {
        const v = await mcpCall(mcp, 'run_task', { prompt: childPrompt.replaceAll('_', ' '), cwd, provider: prov });
        mcpNote = ` child: ${toolText(v)}`.replaceAll('\n', ' ');
      } catch (e) {
        mcpNote = ` child error: ${e.message}`;
      }
    }
    if (prompt.includes('CHILD_WAIT')) await sleep(20_000);
  }
  if (prompt.includes('SLOW')) await sleep(30_000);
  let answer = `echo: ${prompt.trim()}${mcpNote}`;
  if (prompt.includes('ARGS')) answer = JSON.stringify(args);
  const ei = prompt.indexOf('ENV:');
  if (ei >= 0) {
    const name = /^[A-Za-z0-9_]*/.exec(prompt.slice(ei + 4))[0];
    answer = `env ${name}=${process.env[name] ?? ''}`;
  }
  if (prompt.includes('SCHEMA_GOOD')) answer = '{"name": "relay", "ok": true}';
  if (prompt.includes('SCHEMA_BAD')) answer = 'not json at all';
  const toolfail = prompt.includes('TOOL_THEN_FAIL') || flag('--force-toolfail');
  let tool = prompt.includes('TOOL') || toolfail;
  const di = prompt.indexOf('EDIT:');
  if (di >= 0) {
    const file = /^\S*/.exec(prompt.slice(di + 5))[0];
    try {
      fs.writeFileSync(file, `edited by fake-cli (${model})\n`);
    } catch {
      /* ignored */
    }
    tool = true;
  }
  const fail = prompt.includes('FAIL');
  const limit = prompt.includes('LIMIT') || flag('--force-limit');

  if (process.env.FAKE_SESSION_DIR !== undefined) {
    const d = process.env.FAKE_SESSION_DIR;
    try {
      fs.mkdirSync(d, { recursive: true });
      fs.writeFileSync(path.join(d, `${session}.jsonl`), '{}\n');
    } catch {
      /* ignored */
    }
  }
  if (format === 'text') {
    if (limit) {
      eprintln('Error: usage limit reached, resets in 2h');
      process.exit(1);
    }
    if (fail) {
      eprintln('Error: boom');
      process.exit(2);
    }
    println(answer);
    println(`(model ${model}, mode ${mode})`);
    eprintln(`session ${session} (continue it with --session ${session})`);
    return;
  }

  // jsonl: Claude-like stream-json
  const waitEof = async () => {
    if (!jsonlIn) return;
    while ((await reader.next()) !== null) {
      /* drain until stdin closes */
    }
  };
  out({ mcp_servers: [], model, session_id: session, subtype: 'init', tools: val('--init-tool') ? [val('--init-tool')] : [], type: 'system' });
  out({ event: { delta: { text: 'thinking about it. ', type: 'text_delta' }, type: 'content_block_delta' }, session_id: session, type: 'stream_event' });
  const hold = numAfter(own, 'HOLD:');
  if (hold !== null) await sleep(hold * 1000);
  // DRIP:n streams n small text pieces, 30 ms apart (live streaming tests).
  const drip = numAfter(own, 'DRIP:');
  if (drip !== null) {
    for (let k = 0; k < drip; k++) {
      out({ event: { delta: { text: `w${k} `, type: 'text_delta' }, type: 'content_block_delta' }, session_id: session, type: 'stream_event' });
      await sleep(30);
    }
  }
  if (tool) {
    out({ message: { id: 'msg-1', content: [{ input: {}, name: 'Edit', type: 'tool_use' }], usage: { cache_read_input_tokens: 100, input_tokens: 5 } }, session_id: session, type: 'assistant' });
  }
  if (toolfail) {
    out({ is_error: true, result: 'crashed after editing', session_id: session, type: 'result' });
    return waitEof();
  }
  if (prompt.includes('WAIT_STEER') && reader) {
    // Wait for one steering message and fold it into the answer.
    const l = await reader.next();
    if (l !== null) {
      let v = null;
      try {
        v = JSON.parse(l);
      } catch {
        v = null;
      }
      answer = `${answer} | steered: ${textOf(v)}`;
    }
  }
  if (limit) {
    out({ is_error: true, result: 'Claude usage limit reached. Your limit resets in 2h.', session_id: session, type: 'result' });
    return waitEof();
  }
  if (fail) {
    out({ is_error: true, result: 'boom', session_id: session, type: 'result' });
    return waitEof();
  }
  out({
    message: { id: 'msg-2', content: [{ text: answer, type: 'text' }], usage: { cache_creation_input_tokens: 10, cache_read_input_tokens: 1000, input_tokens: 7 } },
    session_id: session,
    type: 'assistant',
  });
  const result = {
    is_error: false,
    result: answer,
    session_id: session,
    type: 'result',
    usage: { cache_creation_input_tokens: 20, cache_read_input_tokens: 2000, input_tokens: 12, output_tokens: 34 },
  };
  if (prompt.includes('SCHEMA_GOOD')) result.structured_output = { name: 'relay', ok: true };
  out(result);
  return waitEof();
}

main().then(
  () => {
    // Exit as soon as main is done: like the Rust binary, don't linger on open handles.
    process.exit(process.exitCode ?? 0);
  },
  (e) => {
    eprintln(String(e?.stack ?? e));
    process.exit(101);
  },
);
