// Unit tests: ports of the Rust `#[cfg(test)]` modules.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { randomUUID } from 'node:crypto';

import { benchDurationMin } from '../dist/app.js';
import { nextCron, parseAt } from '../dist/extras.js';
import { FieldSpec, jsonValues, specs, strings, sum } from '../dist/fieldpath.js';
import { claudeDir, claudeProfiles, initDataWith, starters } from '../dist/install.js';
import { judge, parseAuthOk, parseReset, parseTimeText } from '../dist/matcher.js';
import { parseOutput } from '../dist/models.js';
import { Paths } from '../dist/paths.js';
import { resolve as permResolve } from '../dist/perms.js';
import { defaultModel, defaultProvider, isBuiltinRunner, loadDir, modeRank, parseProvider, parseProviderIn } from '../dist/provider.js';
import { baseVars, buildArgv, isOk, Parser, userMessage } from '../dist/run.js';
import { claudeDirFor, claudeProjects } from '../dist/sessions.js';
import { resolve as spawnResolve } from '../dist/spawn.js';
import { BATCH, Batcher } from '../dist/stream.js';
import { Vars } from '../dist/template.js';

function tmp(tag: string): string {
  const d = path.join(os.tmpdir(), `relay-node-${tag}-${randomUUID().replace(/-/g, '')}`);
  fs.mkdirSync(d, { recursive: true });
  return d;
}

test('app: bench doubles to six hours', () => {
  assert.equal(benchDurationMin(1), 10);
  assert.equal(benchDurationMin(2), 20);
  assert.equal(benchDurationMin(10), 360);
});

test('extras: times and cron', () => {
  const now = new Date();
  const t = parseAt('in 30m');
  assert.ok((t.getTime() - now.getTime()) / 60000 >= 29);
  assert.doesNotThrow(() => parseAt('2030-01-02 09:30'));
  assert.throws(() => parseAt('whenever'));
  const n = nextCron('*/5 * * * *', now);
  assert.ok(n > now && n.getTime() - now.getTime() <= 5 * 60000);
  assert.throws(() => nextCron('not cron', now));
});

test('fieldpath: nested array match', () => {
  const ev = { type: 'assistant', message: { content: [{ type: 'text' }, { type: 'tool_use', name: 'Edit' }] } };
  assert.ok(FieldSpec.parse('message.content[].type=tool_use').matches(ev));
  assert.ok(!FieldSpec.parse('type=tool_use').matches(ev));
});

test('fieldpath: filter then path', () => {
  const s = FieldSpec.parse('type=text:part.text');
  assert.deepEqual(strings([s], { type: 'text', part: { text: 'pong' } }), ['pong']);
  assert.deepEqual(strings([s], { type: 'step', part: { text: 'no' } }), []);
});

test('fieldpath: sums lists', () => {
  const sp = specs(['usage.input_tokens', 'usage.cache_read_input_tokens', 'usage.cache_creation_input_tokens']);
  assert.equal(sum(sp, { usage: { input_tokens: 3, cache_read_input_tokens: 10 } }), 13);
  assert.equal(sum(sp, {}), undefined);
});

test('fieldpath: bool and json docs', () => {
  assert.ok(FieldSpec.parse('loggedIn=true').matches({ loggedIn: true }));
  assert.ok(!FieldSpec.parse('loggedIn=true').matches({ loggedIn: false }));
  assert.ok(FieldSpec.parse('is_error').matches({ is_error: true }));
  assert.deepEqual(jsonValues({ models: [{ name: 'a' }, { name: 'b' }] }, 'models[].name'), ['a', 'b']);
  assert.deepEqual(jsonValues(['x', 'y'], '[]'), ['x', 'y']);
});

/** A fake home: two real profiles, one folder without a Claude config, and one whose name a shipped template uses. */
function fakeHome(): string {
  const home = tmp('home');
  for (const [dir, file] of [
    ['.claude-work', '.claude.json'],
    ['.claude-ultra', '.credentials.json'],
    ['.claude-ollama', '.claude.json'],
  ]) {
    fs.mkdirSync(path.join(home, dir), { recursive: true });
    fs.writeFileSync(path.join(home, dir, file), '{}');
  }
  fs.mkdirSync(path.join(home, '.claude-empty'), { recursive: true });
  return home;
}

test('install: finds only real profiles', () => {
  const home = fakeHome();
  assert.deepEqual(claudeProfiles(home), ['claude-ultra', 'claude-work']);
  assert.deepEqual(claudeProfiles(path.join(home, 'missing')), []);
});

test('install: starters go live only when their CLI is found', () => {
  const home = fakeHome();
  const data = tmp('data');
  const paths = Paths.at(data);
  const only = (names: string[]) => (c: string) => names.includes(c);
  const report = initDataWith(paths, home, only(['claude']));
  for (const n of ['claude', 'claude-work', 'claude-ultra']) assert.ok(fs.existsSync(path.join(paths.providers(), `${n}.toml`)), `${n} live: ${report}`);
  assert.ok(!fs.existsSync(path.join(paths.providers(), 'claude-empty.toml')));
  assert.ok(!fs.existsSync(path.join(paths.providers(), 'opencode.toml')));
  const waiting = fs.readFileSync(path.join(paths.templates(), 'opencode.toml'), 'utf8');
  assert.ok(waiting.startsWith('# Not active: `opencode` was not found on PATH.'), waiting);
  assert.ok(waiting.includes('npm install -g opencode-ai'));
  assert.ok(report.some((l: string) => l.startsWith('waits  opencode')), String(report));

  const [live, errors] = loadDir(paths.providers(), [paths.templates()]);
  assert.deepEqual(errors, []);
  const work = live.find((l: any) => l.provider.name === 'claude-work');
  assert.equal(work.provider.run[0], 'claude');
  assert.equal(work.provider.env.CLAUDE_CONFIG_DIR, '{home}/.claude-work');
  const [tmpl, errors2] = loadDir(paths.templates(), [paths.providers()]);
  assert.deepEqual(errors2, []);
  assert.equal(tmpl.find((l: any) => l.provider.name === 'opencode').needs_endpoint, false);

  const edited = `${fs.readFileSync(path.join(paths.providers(), 'claude.toml'), 'utf8')}\n# my edit\n`;
  fs.writeFileSync(path.join(paths.providers(), 'claude.toml'), edited);
  initDataWith(paths, home, only(['opencode']));
  assert.ok(fs.existsSync(path.join(paths.providers(), 'opencode.toml')), 'promoted');
  assert.ok(!fs.existsSync(path.join(paths.templates(), 'opencode.toml')), 'no copy left waiting');
  assert.equal(fs.readFileSync(path.join(paths.providers(), 'claude.toml'), 'utf8'), edited, 'kept, not demoted');
  assert.ok(fs.existsSync(path.join(paths.providers(), 'claude-work.toml')));
  fs.rmSync(home, { recursive: true, force: true });
  fs.rmSync(data, { recursive: true, force: true });
});

test('install: profiles wait with claude', () => {
  const home = fakeHome();
  const data = tmp('data');
  const paths = Paths.at(data);
  initDataWith(paths, home, () => false);
  assert.ok(!fs.existsSync(path.join(paths.providers(), 'claude-work.toml')));
  assert.ok(fs.existsSync(path.join(paths.templates(), 'claude-work.toml')));
  initDataWith(paths, home, (c: string) => c === 'claude');
  assert.ok(fs.existsSync(path.join(paths.providers(), 'claude-work.toml')));
  assert.ok(!fs.existsSync(path.join(paths.templates(), 'claude-work.toml')));
  fs.rmSync(home, { recursive: true, force: true });
  fs.rmSync(data, { recursive: true, force: true });
});

test('matcher: auth matchers', () => {
  assert.ok(judge(parseAuthOk('json:loggedIn=true'), true, '{"loggedIn": true}', ''));
  assert.ok(!judge(parseAuthOk('json:loggedIn=true'), true, '{"loggedIn": false}', ''));
  assert.ok(judge(parseAuthOk('regex:logged in'), false, '', 'You are Logged In'));
  assert.ok(judge(parseAuthOk(''), true, '', ''));
  assert.throws(() => parseAuthOk('bogus'));
});

test('matcher: reset times', () => {
  const now = new Date();
  const t = parseReset('resets? (?:at|in) (.+)', 'Limit hit, resets in 2h 30m', now)!;
  assert.equal(Math.round((t.getTime() - now.getTime()) / 60000), 150);
  const t2 = parseReset('resets? (?:at|in) (.+)', 'resets at 3pm', now)!;
  assert.ok(t2 > now && t2.getTime() - now.getTime() <= 24 * 3600 * 1000);
  assert.ok(parseTimeText('2027-01-01T00:00:00Z', now));
  assert.equal(parseTimeText('soon', now), undefined);
});

function starter(name: string): string {
  return starters().find(([n]: [string, string]) => n === `${name}.toml`)[1];
}

test('models: parses sources', () => {
  assert.deepEqual(parseOutput('a/b\n\nheader line\nc/d\n', 'lines', null), ['a/b', 'c/d']);
  const doc = '{"data":[{"id":"x:free","supported_parameters":["tools"]},{"id":"y","supported_parameters":[]}]}';
  assert.deepEqual(parseOutput(doc, 'json:data[].id', 'supported_parameters[]=tools'), ['x:free']);
  assert.deepEqual(parseOutput(doc, 'json:data[].id', null), ['x:free', 'y']);
  assert.deepEqual(parseOutput('model: a\nmodel: b', 'regex:^model: (\\S+)', null), ['a', 'b']);
});

test('models: parses antigravity models', () => {
  const [p] = parseProvider(starter('antigravity'), 'antigravity');
  const out = 'gemini-4-neon-xhigh   Gemini 4 Neon (XHigh)\r\ngemini-4-neon-high    Gemini 4 Neon (High)\r\ngemini-3.1-pro-high   Gemini 3.1 Pro (High)\r\n';
  assert.deepEqual(parseOutput(out, p.models.parse, null), ['gemini-4-neon-xhigh', 'gemini-4-neon-high', 'gemini-3.1-pro-high']);
  // agy 1.5 on Windows: a line before the list, then a tab between the slug and its name.
  const tabbed = 'Fetching available models...\r\ngemini-4-hydrogen-high\tGemini 4 Hydrogen (High)\r\ngemini-4-hydrogen-low\tGemini 4 Hydrogen (Low)\r\n';
  assert.deepEqual(parseOutput(tabbed, p.models.parse, null), ['gemini-4-hydrogen-high', 'gemini-4-hydrogen-low']);
});

test('run: a stdin message is read by claude and by agy', () => {
  // Claude Code reads "type", Antigravity's agy reads "event" (checked against both CLIs).
  const line = userMessage('hi', []);
  assert.ok(line.endsWith('\n'));
  const v = JSON.parse(line);
  assert.equal(v.type, 'user');
  assert.equal(v.event, 'user');
  assert.equal(v.message.content[0].text, 'hi');
});

test('run: antigravity takes its prompt on stdin', () => {
  const [p] = parseProvider(starter('antigravity'), 'antigravity');
  assert.equal(p.prompt, 'stdin-jsonl');
  assert.ok(p.run.includes('--input-format'));
  assert.ok(!p.run.some((a: string) => a.includes('{prompt}')));
});

function prov(perm: any) {
  return defaultProvider({ name: 'p', run: ['x'], permissions: perm });
}

test('perms: default prefers auto then allow', () => {
  assert.deepEqual(permResolve(prov({ max: 'auto', readonly: ['ro'], ask: ['ask'], auto: ['auto'], allow: ['allow'] }), null).args, ['auto']);
  assert.deepEqual(permResolve(prov({ max: 'allow', readonly: ['ro'], ask: null, auto: null, allow: ['allow'] }), null).args, ['allow']);
  assert.deepEqual(permResolve(prov(null), null), { mode: null, args: [] });
});

test('perms: requested is capped and never looser', () => {
  const p = prov({ max: 'auto', readonly: null, ask: ['ask'], auto: ['auto'], allow: ['allow'] });
  assert.equal(permResolve(p, 'allow').mode, 'auto');
  assert.throws(
    () => permResolve(p, 'readonly'),
    (e: any) => typeof e === 'string' && e.startsWith('no_readonly_mode'),
  );
  const p2 = prov({ max: 'allow', readonly: ['ro'], ask: null, auto: ['auto'], allow: ['allow'] });
  assert.equal(permResolve(p2, 'ask').mode, 'readonly');
});

test('perms: builtin runner fits every mode', () => {
  const p = defaultProvider({ name: 'o', runner: 'ollama-api' });
  assert.doesNotThrow(() => permResolve(p, 'readonly'));
});

test('provider: template detection and placeholders', () => {
  const t = 'name = "ollama"\nrunner = "ollama-api"\n[models]\nurl = "{endpoint}/api/tags"\nparse = "json:models[].name"\n';
  const [p, template] = parseProvider(t, 'ollama');
  assert.ok(template);
  assert.ok(isBuiltinRunner(p));
  assert.throws(() => parseProvider('name = "x"\nrun = ["x", "{nope}"]\n', null), /unknown placeholder/);
  assert.throws(() => parseProvider('name = "x"\nrun = ["x"]\n', 'y'));
});

test('provider: extends merges the base file', () => {
  const dir = tmp('extends');
  fs.writeFileSync(
    path.join(dir, 'base.toml'),
    'name = "base"\nrun = ["cli", "-p"]\ntimeout_s = 60\n[env]\nA = "1"\n[model]\nargs = ["--model", "{model}"]\ndefault = "m1"\n',
  );
  const child = 'name = "work"\nextends = "base"\ndescription = "work account"\n[env]\nB = "{home}/.cli-work"\n[model]\ndefault = "m2"\n';
  const [p, template] = parseProviderIn(child, 'work', [dir]);
  assert.ok(!template);
  assert.equal(p.name, 'work');
  assert.equal(p.extends, 'base');
  assert.deepEqual(p.run, ['cli', '-p']);
  assert.equal(p.timeout_s, 60);
  assert.equal(p.env.A, '1');
  assert.equal(p.env.B, '{home}/.cli-work');
  assert.deepEqual(p.model.args, ['--model', '{model}']);
  assert.equal(defaultModel(p), 'm2');
  fs.writeFileSync(path.join(dir, 'work.toml'), child);
  const [p2] = parseProviderIn('name = "w2"\nextends = "work"\n', 'w2', [dir]);
  assert.deepEqual([p2.run.length, defaultModel(p2)], [2, 'm2']);
  assert.throws(() => parseProviderIn('name = "x"\nextends = "nope"\n', 'x', [dir]), /no nope\.toml/);
  fs.writeFileSync(path.join(dir, 'a.toml'), 'name = "a"\nextends = "b"\n');
  fs.writeFileSync(path.join(dir, 'b.toml'), 'name = "b"\nextends = "a"\n');
  assert.throws(() => parseProviderIn('name = "a"\nextends = "b"\n', 'a', [dir]), /loops/);
  fs.rmSync(dir, { recursive: true, force: true });
});

test('provider: mode order', () => {
  assert.ok(modeRank('readonly') < modeRank('ask') && modeRank('ask') < modeRank('auto') && modeRank('auto') < modeRank('allow'));
});

test('run: argv places section args', () => {
  const p = defaultProvider({ name: 'x', run: ['ori', 'claude', '--model', '{model}', '--', '-p', '{args}'], model: { args: [], default: 'm:free' } });
  const req = {
    provider: p,
    model: null,
    prompt: 'hi',
    cwd: 'C:\\w',
    section_args: ['--resume', '{session}'],
    vars: [],
    extra_blocks: [],
    env: {},
    work_dir: '.',
    timeout_ms: 1000,
    structured_spec: null,
    host_dir: null,
    meta: null,
  };
  const v = baseVars(p, null, req.cwd);
  v.set('session', 's1').set('prompt', 'hi');
  assert.deepEqual(buildArgv(req, v), ['ori', 'claude', '--model', 'm:free', '--', '-p', '--resume', 's1', 'hi']);
});

/** Feed a starter's output lines through the real parser. */
function parseWith(name: string, lines: string[], exitOk: boolean) {
  const [p] = parseProvider(starter(name), name);
  const parser = new Parser(p, null);
  for (const l of lines) parser.feed(l, null, null);
  return parser.finish(p, new Vars(p.path_map), 1000, null, exitOk, exitOk ? 0 : 1, '', 0, Date.now());
}

test('run: codex events parse', () => {
  let o = parseWith(
    'codex',
    [
      '{"type":"thread.started","thread_id":"01a238d6-077c"}',
      '{"type":"turn.started"}',
      '{"type":"item.started","item":{"id":"item_0","type":"command_execution","command":"echo hi","aggregated_output":"","exit_code":null,"status":"in_progress"}}',
      '{"type":"item.completed","item":{"id":"item_0","type":"command_execution","command":"echo hi","aggregated_output":"hi\\r\\n","exit_code":0,"status":"completed"}}',
      '{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"hi"}}',
      '{"type":"turn.completed","usage":{"input_tokens":33383,"cached_input_tokens":16384,"output_tokens":147}}',
    ],
    true,
  );
  assert.ok(isOk(o), JSON.stringify(o.failure));
  assert.deepEqual([o.answer, o.session], ['hi', '01a238d6-077c']);
  assert.deepEqual([o.tokens_in, o.tokens_out, o.tool_seen], [33383, 147, true]);
  o = parseWith(
    'codex',
    [
      '{"type":"thread.started","thread_id":"t"}',
      '{"type":"item.completed","item":{"id":"item_0","type":"error","message":"Model metadata for `x` not found."}}',
      '{"type":"error","message":"The \'x\' model is not supported when using Codex with a ChatGPT account."}',
      '{"type":"turn.failed","error":{"message":"The \'x\' model is not supported when using Codex with a ChatGPT account."}}',
    ],
    false,
  );
  assert.ok(o.failure.message.includes('is not supported'), o.failure.message);
});

test('run: antigravity events parse', () => {
  let o = parseWith(
    'antigravity',
    [
      '{"event":"init","conversation_id":"c3b66b04-uuid","init":{"cwd":"/p","tools":["run_command"],"permission_mode":"request-review","model":"gemini-4-neon-high"}}',
      '{"event":"step_update","step_update":{"conversation_id":"c3b66b04-uuid","step_index":0,"state":"DONE","step_type":"user_input","text_delta":"say hello"}}',
      '{"event":"step_update","step_update":{"conversation_id":"c3b66b04-uuid","step_index":1,"state":"DONE","step_type":"tool","tool_name":"run_command","duration_seconds":0.07,"tool_info":{"name":"run_command","parameters":{"CommandLine":"echo hi"},"output":"hi\\r\\n"}}}',
      '{"event":"step_update","step_update":{"conversation_id":"c3b66b04-uuid","step_index":2,"state":"ACTIVE","step_type":"agent_response","text_delta":"Hel"}}',
      '{"event":"step_update","step_update":{"conversation_id":"c3b66b04-uuid","step_index":2,"state":"DONE","step_type":"agent_response","text_delta":"lo there","usage":{"input_tokens":5,"output_tokens":5}}}',
      '{"event":"result","result":{"conversation_id":"c3b66b04-uuid","status":"SUCCESS","response":"Hello there\\n","duration_seconds":6.88,"num_turns":1,"usage":{"input_tokens":10418,"output_tokens":589,"thinking_tokens":551,"cache_read_tokens":8113,"total_tokens":11007}}}',
    ],
    true,
  );
  assert.ok(isOk(o), JSON.stringify(o.failure));
  assert.equal(o.answer, 'Hello there');
  assert.deepEqual([o.session, o.model], ['c3b66b04-uuid', 'gemini-4-neon-high']);
  assert.deepEqual([o.tokens_in, o.tokens_out, o.tool_seen], [10418, 589, true]);
  o = parseWith(
    'antigravity',
    [
      '{"event":"init","conversation_id":"c2","init":{"cwd":"/p","tools":[],"permission_mode":"request-review"}}',
      '{"event":"result","result":{"conversation_id":"c2","status":"ERROR","response":"","error":"RESOURCE_EXHAUSTED: You have exhausted your quota for this model.","duration_seconds":0,"num_turns":0,"usage":{}}}',
    ],
    false,
  );
  assert.equal(o.failure.kind, 'limit');
  assert.ok(o.failure.message.includes('exhausted your quota'));
  o = parseWith(
    'antigravity',
    [
      '{"event":"result","result":{"conversation_id":"","status":"ERROR","response":"","error":"invalid model selection \\"x\\"","duration_seconds":0,"num_turns":0,"usage":{}}}',
    ],
    false,
  );
  assert.equal(o.failure.kind, 'error');
  assert.ok(o.failure.message.includes('invalid model selection'));
});

test('run: qwen events parse', () => {
  let o = parseWith(
    'qwen',
    [
      '{"type":"system","subtype":"init","session_id":"q-1","model":"qwen3.7-max","permission_mode":"plan"}',
      '{"type":"stream_event","session_id":"q-1","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Pa"}}}',
      '{"type":"assistant","session_id":"q-1","message":{"model":"qwen3.7-max","content":[{"type":"tool_use","id":"t1","name":"read_file","input":{}}]}}',
      '{"type":"user","session_id":"q-1","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"x"}]}}',
      '{"type":"result","subtype":"success","session_id":"q-1","is_error":false,"result":"Paris.","usage":{"input_tokens":900,"output_tokens":12,"cache_read_input_tokens":800}}',
    ],
    true,
  );
  assert.ok(isOk(o), JSON.stringify(o.failure));
  assert.deepEqual([o.answer, o.session, o.model], ['Paris.', 'q-1', 'qwen3.7-max']);
  assert.deepEqual([o.tokens_in, o.tokens_out, o.tool_seen], [900, 12, true]);
  o = parseWith(
    'qwen',
    [
      '{"type":"system","subtype":"init","session_id":"q-2","model":"m"}',
      '{"type":"result","subtype":"error_during_execution","session_id":"q-2","is_error":true,"error":{"message":"You\'ve used up your weekly credits. Your credits are expected to reset in 2 days and 3 hours."}}',
    ],
    false,
  );
  assert.equal(o.failure.kind, 'limit', o.failure.message);
});

test('sessions: claude folder follows the provider profile', () => {
  const p = defaultProvider({ name: 'claude-work', env: { CLAUDE_CONFIG_DIR: '{home}/.claude-work' } });
  assert.equal(path.resolve(claudeProjects(p)), path.resolve(path.join(os.homedir(), '.claude-work', 'projects')));
  p.env.CLAUDE_CONFIG_DIR = '~/.claude-ultra';
  assert.equal(path.resolve(claudeDirFor(p)), path.resolve(path.join(os.homedir(), '.claude-ultra')));
  p.env = {};
  assert.equal(claudeDirFor(p), claudeDir());
});

test('spawn: parses npm shims', () => {
  const dir = tmp('shim');
  // The Rust test skips the exists check under cfg(test); here the targets exist.
  for (const t of ['node_modules/x/bin/x.exe', 'node_modules/y/cli.js']) {
    fs.mkdirSync(path.dirname(path.join(dir, t)), { recursive: true });
    fs.writeFileSync(path.join(dir, t), '');
  }
  const exeShim = path.join(dir, 'fakeexe.cmd');
  fs.writeFileSync(exeShim, '@ECHO off\r\n"%dp0%\\node_modules\\x\\bin\\x.exe"   %*\r\n');
  const r = spawnResolve(exeShim);
  assert.ok(r.program.endsWith('node_modules\\x\\bin\\x.exe') || r.program.endsWith('node_modules/x/bin/x.exe'), r.program);
  assert.deepEqual(r.prefix, []);
  const jsShim = path.join(dir, 'fakejs.cmd');
  fs.writeFileSync(jsShim, '"%_prog%"  "%dp0%\\node_modules\\y\\cli.js" %*\r\n');
  assert.ok(spawnResolve(jsShim).prefix[0].endsWith('cli.js'));
  assert.throws(() => spawnResolve('definitely-not-a-command-xyz'));
  fs.rmSync(dir, { recursive: true, force: true });
});

test('stream: groups contiguous text and splits gaps', async () => {
  const got: any[] = [];
  const b = new Batcher((c: any) => {
    got.push(c);
  });
  b.push(0, 'Hel');
  b.push(3, 'lo');
  b.push(10, '[gap]');
  await new Promise((r) => setTimeout(r, BATCH * 3));
  b.push(15, ' later');
  await b.close();
  assert.deepEqual(got, [
    { offset: 0, next: 5, text: 'Hello' },
    { offset: 10, next: 15, text: '[gap]' },
    { offset: 15, next: 21, text: ' later' },
  ]);
});

test('template: substitutes and maps paths', () => {
  const v = new Vars({ 'C:\\': '/mnt/c/' });
  v.set('cwd', 'c:\\Users\\me\\proj').set('prompt', "it's");
  assert.equal(v.subst('cd {cwd:sh} && x {prompt:sh}'), "cd '/mnt/c/Users/me/proj' && x 'it'\\''s'");
  assert.equal(v.subst('{prompt}'), "it's");
  assert.throws(() => v.subst('{model}'));
});

test('template: home is always set', () => {
  assert.equal(new Vars({}).subst('{home}/.x'), `${os.homedir()}/.x`);
});
