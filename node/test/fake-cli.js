// fake-cli: a scripted stand-in for an agent CLI, used by the tests (no
// network, no quota). Port of src/bin/fake-cli.rs. Behaviour comes from flags
// and from keywords in the prompt:
//   --format text|jsonl     output style (jsonl = Claude-like stream-json)
//   --stdin                 read the prompt from stdin (plain text)
//   --stdin-jsonl           read stream-json user messages from stdin; exit on EOF
//   --model M, --resume S, --mode X   echoed back
//   auth [out]              print {"loggedIn": ...}
//   models                  print a model list
// Prompt keywords: LIMIT, FAIL, SLOW, TOOL, TOOL_THEN_FAIL, EDIT:<file>,
// ENV:<NAME>, ASK_PERMISSION, WAIT_STEER, ARGS, SCHEMA_BAD, SCHEMA_GOOD,
// SLEEP:n, HOLD:n, DRIP:n, CHILD:<provider>/<prompt>, CHILD_WAIT.
import fs from 'node:fs';
import path from 'node:path';

const args = process.argv.slice(2);

function out(v) {
  fs.writeSync(1, `${JSON.stringify(v)}\n`);
}
function println(s) {
  fs.writeSync(1, `${s}\n`);
}
function eprintln(s) {
  fs.writeSync(2, `${s}\n`);
}
function sleepMs(ms) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
}

// Synchronous stdin line reader.
let inBuf = Buffer.alloc(0);
let inEof = false;
function readChunk() {
  const b = Buffer.alloc(65536);
  let n;
  try {
    n = fs.readSync(0, b, 0, b.length, null);
  } catch (e) {
    if (e.code === 'EAGAIN') {
      sleepMs(10);
      return;
    }
    n = 0;
  }
  if (n === 0) inEof = true;
  else inBuf = Buffer.concat([inBuf, b.subarray(0, n)]);
}
function readLine() {
  for (;;) {
    const i = inBuf.indexOf(0x0a);
    if (i >= 0) {
      const l = inBuf.subarray(0, i).toString('utf8').replace(/\r$/, '');
      inBuf = inBuf.subarray(i + 1);
      return l;
    }
    if (inEof) {
      if (inBuf.length) {
        const l = inBuf.toString('utf8');
        inBuf = Buffer.alloc(0);
        return l;
      }
      return null;
    }
    readChunk();
  }
}
function readAll() {
  while (!inEof) readChunk();
  const s = inBuf.toString('utf8');
  inBuf = Buffer.alloc(0);
  return s;
}

function textOf(msg) {
  const c = msg?.message?.content;
  return Array.isArray(c) ? c.map((b) => (typeof b?.text === 'string' ? b.text : '')).join('') : '';
}

function digitsAfter(s, key) {
  const i = s.indexOf(key);
  if (i < 0) return null;
  const m = /^\d+/.exec(s.slice(i + key.length));
  return m ? Number(m[0]) : 1;
}

function toolText(v) {
  if (v.error !== undefined) return `rpc error: ${JSON.stringify(v.error)}`;
  const text = v?.result?.content?.[0]?.text ?? '';
  if (v?.result?.isError === true) return `tool error: ${text}`;
  return text;
}

/** Minimal MCP client: initialize, then call one tool (reads the per-task config). */
async function mcpCall(config, tool, a) {
  const cfg = JSON.parse(fs.readFileSync(config, 'utf8'));
  const srv = cfg?.mcpServers?.relay ?? {};
  const url = srv.url;
  const auth = srv.headers?.Authorization;
  if (!url) throw new Error('no url');
  if (!auth) throw new Error('no auth');
  const post = (body, session) => {
    const h = { authorization: auth, accept: 'application/json, text/event-stream', 'content-type': 'application/json' };
    if (session) {
      h['mcp-session-id'] = session;
      h['mcp-protocol-version'] = '2025-06-18';
    }
    return fetch(url, { method: 'POST', headers: h, body: JSON.stringify(body) });
  };
  const init = await post({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'fake-cli', version: '1' } } });
  const session = init.headers.get('mcp-session-id');
  await init.text();
  await (await post({ jsonrpc: '2.0', method: 'notifications/initialized' }, session)).text();
  const r = await post({ jsonrpc: '2.0', id: 2, method: 'tools/call', params: { name: tool, arguments: a } }, session);
  const body = await r.text();
  for (const line of body.split('\n')) {
    const l = line.startsWith('data:') ? line.slice(5).trim() : line.trim();
    try {
      const v = JSON.parse(l);
      if (v && v.id === 2) return v;
    } catch {
      /* skip */
    }
  }
  throw new Error(`no reply in: ${body}`);
}

/** Like Claude with --input-format stream-json: stay alive until stdin closes. */
function waitEof(jsonlIn) {
  if (!jsonlIn) return;
  while (readLine() !== null) {
    /* drain */
  }
}

async function main() {
  if (process.env.FAKE_LOG) {
    try {
      fs.appendFileSync(process.env.FAKE_LOG, `${JSON.stringify(args)}\n`);
    } catch {
      /* ignore */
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
    out({ sessions: 3, prompts: 9, tokens: { input: 1500, output: 200, cache: { read: 9000 } }, cost: 0.25, models: [{ model: { id: 'm1', providerID: 'fake' }, steps: 4, cost: 0.2 }] });
    return;
  }
  if (args[0] === 'touch') {
    try {
      fs.writeFileSync(args[1] ?? '', args.slice(2).join(' '));
    } catch {
      /* ignore */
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
  let prompt;
  if (jsonlIn) {
    const first = readLine() ?? '';
    let v = null;
    try {
      v = JSON.parse(first);
    } catch {
      v = null;
    }
    const c = v?.message?.content;
    const images = Array.isArray(c) ? c.filter((b) => b?.type === 'image').length : 0;
    prompt = images > 0 ? `${textOf(v)} images:${images}` : textOf(v);
  } else if (flag('--stdin')) prompt = readAll();
  else prompt = args.length ? args[args.length - 1] : '';

  // Keywords inside a CHILD:<provider>/<prompt> token belong to the child.
  const own = prompt
    .split(/\s+/)
    .filter((w) => w && !w.startsWith('CHILD:'))
    .join(' ');
  const sl = digitsAfter(own, 'SLEEP:');
  if (sl !== null) sleepMs(sl * 1000);
  const mcp = val('--mcp-config');
  let mcpNote = '';
  if (prompt.includes('ASK_PERMISSION')) {
    if (mcp === undefined) mcpNote = ' permission: no mcp config';
    else {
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
    if (mcp === undefined) mcpNote = ' child: no mcp config';
    else {
      try {
        const v = await mcpCall(mcp, 'run_task', { prompt: childPrompt.replaceAll('_', ' '), cwd, provider: prov });
        mcpNote = ` child: ${toolText(v)}`.replaceAll('\n', ' ');
      } catch (e) {
        mcpNote = ` child error: ${e.message}`;
      }
    }
    if (prompt.includes('CHILD_WAIT')) sleepMs(20_000);
  }
  if (prompt.includes('SLOW')) sleepMs(30_000);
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
      /* ignore */
    }
    tool = true;
  }
  const fail = prompt.includes('FAIL');
  const limit = prompt.includes('LIMIT') || flag('--force-limit');

  if (process.env.FAKE_SESSION_DIR) {
    const d = process.env.FAKE_SESSION_DIR;
    try {
      fs.mkdirSync(d, { recursive: true });
      fs.writeFileSync(path.join(d, `${session}.jsonl`), '{}\n');
    } catch {
      /* ignore */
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
  out({ type: 'system', subtype: 'init', session_id: session, model });
  out({ type: 'stream_event', session_id: session, event: { type: 'content_block_delta', delta: { type: 'text_delta', text: 'thinking about it. ' } } });
  const hold = digitsAfter(own, 'HOLD:');
  if (hold !== null) sleepMs(hold * 1000);
  // DRIP:n streams n small text pieces, 30 ms apart (live streaming tests).
  const drip = digitsAfter(own, 'DRIP:');
  if (drip !== null) {
    for (let k = 0; k < drip; k++) {
      out({ type: 'stream_event', session_id: session, event: { type: 'content_block_delta', delta: { type: 'text_delta', text: `w${k} ` } } });
      sleepMs(30);
    }
  }
  if (tool)
    out({ type: 'assistant', session_id: session, message: { content: [{ type: 'tool_use', name: 'Edit', input: {} }], usage: { input_tokens: 5, cache_read_input_tokens: 100 } } });
  if (toolfail) {
    out({ type: 'result', is_error: true, result: 'crashed after editing', session_id: session });
    return waitEof(jsonlIn);
  }
  if (prompt.includes('WAIT_STEER') && jsonlIn) {
    // Wait for one steering message and fold it into the answer.
    const l = readLine();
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
    out({ type: 'result', is_error: true, result: 'Claude usage limit reached. Your limit resets in 2h.', session_id: session });
    return waitEof(jsonlIn);
  }
  if (fail) {
    out({ type: 'result', is_error: true, result: 'boom', session_id: session });
    return waitEof(jsonlIn);
  }
  out({
    type: 'assistant',
    session_id: session,
    message: { content: [{ type: 'text', text: answer }], usage: { input_tokens: 7, cache_read_input_tokens: 1000, cache_creation_input_tokens: 10 } },
  });
  const result = {
    type: 'result',
    is_error: false,
    result: answer,
    session_id: session,
    usage: { input_tokens: 12, cache_read_input_tokens: 2000, cache_creation_input_tokens: 20, output_tokens: 34 },
  };
  if (prompt.includes('SCHEMA_GOOD')) result.structured_output = { name: 'relay', ok: true };
  out(result);
  waitEof(jsonlIn);
}

await main();
process.exit(0);
