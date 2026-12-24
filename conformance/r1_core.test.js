// R1: ask, routes and fallback, bench, modes, models, auth, provider files,
// timeouts, secrets, keys, sessions, templates, profiles, starters.
// Port of tests/r1_core.rs.

import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { FAKE_RUN, H, addKey, connect, jsonProvider, textProvider, tmpdir, rmrf, freePort, runCli, spawnRelay, waitHealth, kill } from './harness.js';

const ROUTES = `
[route.main]
chain = ["missing", "limited", "fj"]
[route.toolfail]
chain = ["toolfail", "fj"]
[route.free]
chain = ["fj:fake/*-free"]
`;

async function harness(t) {
  const h = await H.start(
    [
      ['fj', jsonProvider('fj')],
      ['ft', textProvider('ft')],
      ['limited', jsonProvider('limited', ['--force-limit'])],
      ['toolfail', jsonProvider('toolfail', ['--force-toolfail'])],
      ['agylike', jsonProvider('agylike', ['--needs-event'])],
      ['missing', textProvider('missing').replace(FAKE_RUN, "'C:\\nope\\no-such-cli.exe'")],
    ],
    ROUTES,
  );
  t.after(() => h.close());
  return h;
}

const j = (v) => JSON.stringify(v);

test('ask_text_and_stream_json', async (t) => {
  const h = await harness(t);
  let { ok, value: v } = await h.call('ask', { prompt: 'hello there', provider: 'ft' });
  assert.ok(ok, j(v));
  assert.ok(v.answer.startsWith('echo: hello there'), j(v));
  assert.ok(v.answer.includes('mode auto'), `default mode is auto: ${j(v)}`);
  assert.equal(v.mode, 'auto');

  const t0 = Date.now();
  ({ ok, value: v } = await h.call('ask', { prompt: 'hi json', provider: 'fj', model: 'm1' }));
  assert.ok(ok, j(v));
  assert.equal(v.answer, 'echo: hi json');
  assert.equal(v.model, 'm1');
  assert.equal(v.tokens_in, 12 + 2000 + 20);
  assert.equal(v.tokens_out, 34);
  // stdin is closed on the `done` event, so the CLI exits right away
  assert.ok(Date.now() - t0 < 10_000);
});

test('ask_carries_on_a_session_and_counts_calls', async (t) => {
  const h = await harness(t);
  let { ok, value: v } = await h.call('ask', { prompt: 'TOOL first', provider: 'fj' });
  assert.ok(ok, j(v));
  assert.deepEqual([v.calls, v.tokens_cached, v.context], [2, 2000, 1017], j(v));
  const session = v.session;

  ({ ok, value: v } = await h.call('ask', { prompt: 'ARGS', provider: 'fj', session }));
  assert.ok(ok, j(v));
  assert.equal(v.session, session);
  assert.ok(v.answer.includes(`"--resume","${session}"`), j(v));

  // It belongs to one provider, one that can resume, and its id is an id.
  ({ ok, value: v } = await h.call('ask', { prompt: 'x', session }));
  assert.ok(!ok && j(v).includes('session needs `provider`'), j(v));
  ({ ok, value: v } = await h.call('ask', { prompt: 'x', provider: 'ft', session }));
  assert.ok(!ok && j(v).includes('no [resume] section'), j(v));
  ({ ok, value: v } = await h.call('ask', { prompt: 'x', provider: 'fj', session: '--model' }));
  assert.ok(!ok && j(v).includes('not a session id'), j(v));
});

test('stdin_jsonl_message_carries_event_for_agy', async (t) => {
  // Antigravity's agy reads a stdin message by its "event" field (Claude Code by "type"): both are sent.
  const h = await harness(t);
  const { ok, value: v } = await h.call('ask', { prompt: 'hi agy', provider: 'agylike' });
  assert.ok(ok, j(v));
  assert.equal(v.answer, 'echo: hi agy');
});

test('route_falls_back_and_benches', async (t) => {
  const h = await harness(t);
  let { ok, value: v } = await h.call('ask', { prompt: 'route me' });
  assert.ok(ok, j(v));
  assert.equal(v.provider, 'fj');
  const skipped = v.skipped;
  assert.ok(skipped.some((s) => s.target === 'missing' && s.reason.includes('unreachable')), j(v));
  assert.ok(skipped.some((s) => s.target === 'limited' && s.reason.startsWith('limit')), j(v));

  // limited is benched until the parsed reset (~2h); unreachable is not benched
  const bench = async (name) => {
    const { value } = await h.call('providers', {});
    const p = value.providers.find((p) => p.name === name);
    return p.bench.find((b) => b.model === 'fake-default');
  };
  const b = await bench('limited');
  assert.ok(b, 'benched');
  const mins = Math.floor((Date.parse(b.until) - Date.now()) / 60_000);
  assert.ok(mins >= 100 && mins <= 121, `bench until reset: ${mins} min`);
  assert.equal(await bench('missing'), undefined);

  // second call skips the benched provider without running it
  ({ ok, value: v } = await h.call('ask', { prompt: 'again' }));
  assert.ok(ok);
  assert.ok(v.skipped.some((s) => s.reason.startsWith('benched until')), j(v));

  // naming a benched provider runs it anyway, with a note
  ({ ok, value: v } = await h.call('ask', { prompt: 'direct', provider: 'limited' }));
  assert.ok(!ok);
  assert.ok(v.note.includes('benched'), j(v));

  ({ ok, value: v } = await h.call('unbench', { provider: 'limited' }));
  assert.ok(ok && v.cleared === 1, j(v));
  assert.equal(await bench('limited'), undefined);
});

test('no_fallback_after_a_tool_action', async (t) => {
  const h = await harness(t);
  const { ok, value: v } = await h.call('ask', { prompt: 'edit stuff', route: 'toolfail' });
  assert.ok(!ok, `must fail, not fall back: ${j(v)}`);
  assert.equal(v.provider, 'toolfail');
  assert.deepEqual(v.skipped, []);
});

test('direct_unreachable_and_modes', async (t) => {
  const h = await harness(t);
  let { ok, value: v } = await h.call('ask', { prompt: 'x', provider: 'missing' });
  assert.ok(!ok);
  assert.ok(v.startsWith('provider_unreachable: missing:'), j(v));

  ({ ok, value: v } = await h.call('ask', { prompt: 'x', provider: 'ft', mode: 'readonly' }));
  assert.ok(!ok);
  assert.ok(v.startsWith('no_readonly_mode: ft'), j(v));

  ({ ok, value: v } = await h.call('ask', { prompt: 'ARGS', provider: 'fj', mode: 'allow' }));
  assert.ok(ok, j(v));
  // allow is capped at max = auto
  assert.equal(v.mode, 'auto');
  assert.ok(v.answer.includes('"auto"'), j(v));

  ({ ok, value: v } = await h.call('ask', { prompt: 'ARGS', provider: 'fj', mode: 'readonly' }));
  assert.ok(ok, j(v));
  assert.ok(v.answer.includes('readonly'), j(v));
});

test('models_and_globs', async (t) => {
  const h = await harness(t);
  let { ok, value: v } = await h.call('models', { provider: 'fj' });
  assert.ok(ok, j(v));
  const names = v[0].models.map((m) => m.model);
  assert.deepEqual(names, ['fake/alpha-free', 'fake/gamma-free', 'fake/beta'], 'free first');
  assert.equal(v[0].models[0].free, true);

  ({ ok, value: v } = await h.call('ask', { prompt: 'free please', route: 'free' }));
  assert.ok(ok, j(v));
  assert.equal(v.model, 'fake/alpha-free');
});

test('auth_test_and_save', async (t) => {
  const h = await harness(t);
  let { ok, value: v } = await h.call('auth_status', { provider: 'fj' });
  assert.ok(ok);
  assert.equal(v[0].auth.state, 'signed_in', j(v));

  const outToml = jsonProvider('fj-out').replace('"auth"]', '"auth", "out"]');
  h.writeProvider('fj-out', outToml);
  ({ value: v } = await h.call('auth_status', { provider: 'fj-out' }));
  assert.equal(v[0].auth.state, 'signed_out', j(v));
  assert.equal(v[0].auth.login_hint, 'fake login');

  ({ ok, value: v } = await h.call('provider_test', { provider: 'fj' }));
  assert.ok(ok, j(v));
  for (const name of ['binary', 'reachable', 'auth', 'prompt', 'session', 'tokens', 'context']) {
    assert.ok(v.steps.some((s) => s.step === name && s.status === 'ok'), `step ${name}: ${j(v)}`);
  }

  ({ ok, value: v } = await h.call('provider_save', { name: 'new1', toml: textProvider('new1') }));
  assert.ok(ok, j(v));
  ({ ok } = await h.call('ask', { prompt: 'saved works', provider: 'new1' }));
  assert.ok(ok);
  ({ ok, value: v } = await h.call('provider_save', { name: 'bad', toml: 'name = "bad"\nrun = ["x", "{oops}"]' }));
  assert.ok(!ok);
  assert.ok(v.includes('unknown placeholder'), j(v));
  ({ ok, value: v } = await h.call('provider_save', { name: 'other', toml: textProvider('new2') }));
  assert.ok(!ok, j(v));
});

test('timeout_secrets_and_check', async (t) => {
  const h = await harness(t);
  const slow = textProvider('slow').replace('timeout_s = 60', 'timeout_s = 2');
  h.writeProvider('slow', slow);
  const t0 = Date.now();
  let { ok, value: v } = await h.call('ask', { prompt: 'SLOW', provider: 'slow' });
  assert.ok(!ok);
  assert.equal(v.error.kind, 'timeout', j(v));
  assert.ok(Date.now() - t0 < 15_000);

  const sec = textProvider('sec', [], '[env]\nMY_TOKEN = "cred:test/foo"\n');
  h.writeProvider('sec', sec);
  ({ ok, value: v } = await h.call('ask', { prompt: 'ENV:MY_TOKEN', provider: 'sec' }));
  assert.ok(ok, j(v));
  assert.ok(v.answer.includes('env MY_TOKEN=s3cret-value'));

  const down = textProvider('down', [], `[env]\nFAKE_DOWN = "1"\n[check]\nrun = [${FAKE_RUN}, "check"]\n`);
  h.writeProvider('down', down);
  ({ ok, value: v } = await h.call('ask', { prompt: 'x', provider: 'down' }));
  assert.ok(!ok);
  assert.ok(v.includes('provider_unreachable: down: check command failed: server down'), j(v));
  ({ value: v } = await h.call('providers', {}));
  const d = v.providers.find((p) => p.name === 'down');
  assert.equal(d.reachable, false);
});

test('keys_are_required', async (t) => {
  const h = await harness(t);
  await assert.rejects(connect(h.base, 'rk_wrong'));
  const r = await fetch(`${h.base}/health`);
  assert.ok(r.ok);
  const body = await r.json();
  assert.equal(body.name, 'relay', JSON.stringify(body));
});

test('session_delete_is_204', async (t) => {
  // The Python MCP SDK only accepts 200/204 when it ends a session (rmcp says 202).
  const h = await harness(t);
  const init = {
    jsonrpc: '2.0',
    id: 1,
    method: 'initialize',
    params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 't', version: '0' } },
  };
  let r = await fetch(`${h.base}/mcp`, {
    method: 'POST',
    headers: { authorization: `Bearer ${h.key}`, accept: 'application/json, text/event-stream', 'content-type': 'application/json' },
    body: JSON.stringify(init),
  });
  assert.ok(r.ok, String(r.status));
  const sid = r.headers.get('mcp-session-id');
  assert.ok(sid);
  await r.body?.cancel();
  r = await fetch(`${h.base}/mcp`, {
    method: 'DELETE',
    headers: { authorization: `Bearer ${h.key}`, 'mcp-session-id': sid, 'mcp-protocol-version': '2025-06-18' },
  });
  assert.equal(r.status, 204);
});

test('templates_need_an_endpoint', async (t) => {
  const h = await harness(t);
  const tmpl = 'name = "oll"\nrunner = "ollama-api"\n[models]\nurl = "{endpoint}/api/tags"\nparse = "json:models[].name"\n';
  h.writeProvider('oll', tmpl);
  let { ok, value: v } = await h.call('providers', {});
  assert.ok(v.templates.some((t) => t.name === 'oll'), j(v));
  ({ ok, value: v } = await h.call('ask', { prompt: 'x', provider: 'oll' }));
  assert.ok(!ok);
  assert.ok(v.includes('template'), j(v));
  // with an endpoint where nothing listens: loud, immediate failure
  h.writeProvider('oll', tmpl.replace('runner', 'endpoint = "http://127.0.0.1:9"\nrunner'));
  const t0 = Date.now();
  ({ ok, value: v } = await h.call('ask', { prompt: 'x', provider: 'oll', model: 'm' }));
  assert.ok(!ok);
  assert.ok(v.startsWith('provider_unreachable: oll: nothing listening on 127.0.0.1:9'), j(v));
  assert.ok(Date.now() - t0 < 10_000);
});

test('profile_extends_its_base_provider', async (t) => {
  const h = await harness(t);
  h.writeProvider('base', textProvider('base', [], '[env]\nSHARED = "yes"\n'));
  // A profile: three lines on top of the base, saved through the MCP tool.
  const profile = 'name = "base-work"\nextends = "base"\n[env]\nPROFILE_DIR = "{home}/.base-work"\n';
  let { ok, value: v } = await h.call('provider_save', { name: 'base-work', toml: profile });
  assert.ok(ok, j(v));
  ({ value: v } = await h.call('providers', {}));
  const feat = (n) => v.providers.find((p) => p.name === n)?.features;
  assert.ok(feat('base-work') !== undefined, j(v));
  assert.deepEqual(feat('base-work'), feat('base'));
  // The profile's env reaches the CLI, {home} filled in; the base's env too.
  ({ ok, value: v } = await h.call('ask', { prompt: 'ENV:PROFILE_DIR', provider: 'base-work' }));
  assert.ok(ok, j(v));
  const m = /env PROFILE_DIR=(.*)\/\.base-work/.exec(v.answer);
  assert.ok(m, j(v));
  // {home} is the user's home folder (compare case- and slash-insensitively).
  const norm = (p) => p.replaceAll('\\', '/').toLowerCase().replace(/\/$/, '');
  assert.equal(norm(m[1]), norm(os.homedir()), j(v));
  ({ value: v } = await h.call('ask', { prompt: 'ENV:SHARED', provider: 'base-work' }));
  assert.ok(v.answer.includes('env SHARED=yes'), j(v));
  // A missing base is reported, not saved.
  ({ ok, value: v } = await h.call('provider_save', { name: 'orphan', toml: 'name = "orphan"\nextends = "nope"\n' }));
  assert.ok(!ok);
  assert.ok(v.includes('no nope.toml'), j(v));
});

test('a_starter_without_its_cli_waits_with_a_hint', async (t) => {
  const h = await harness(t);
  const waiting = '# Not active\nname = "nocli"\nrun = ["relay-test-no-such-cli", "-p"]\n';
  fs.mkdirSync(path.join(h.providersDir, 'templates'), { recursive: true });
  fs.writeFileSync(path.join(h.providersDir, 'templates', 'nocli.toml'), waiting);
  let { ok, value: v } = await h.call('providers', {});
  const tp = v.templates.find((t) => t.name === 'nocli');
  assert.ok(tp, j(v));
  const note = tp.note;
  assert.ok(note.includes('`relay-test-no-such-cli` is not installed') && note.includes('relay install'), note);
  ({ ok, value: v } = await h.call('ask', { prompt: 'x', provider: 'nocli' }));
  assert.ok(!ok);
  assert.ok(v.includes('is not installed'), j(v));
});

// Black-box form of the Rust unit test: `relay serve` on an empty data dir writes
// the starter providers (as waiting templates here: their CLIs are kept off PATH),
// the starter routes.toml and relay.toml; every starter file parses.
test('starter_files_parse', async (t) => {
  const home = tmpdir('starters');
  const port = await freePort();
  fs.writeFileSync(path.join(home, 'relay.toml'), `port = ${port}\n`);
  const proc = spawnRelay(home, ['serve']);
  let client;
  t.after(async () => {
    await client?.close().catch(() => {});
    await kill(proc);
    rmrf(home);
  });
  const base = `http://127.0.0.1:${port}`;
  await waitHealth(base, proc);
  const key = addKey(home, 'test');
  client = await connect(base, key);
  const r = await client.callTool({ name: 'providers', arguments: {} });
  const v = JSON.parse(r.content[0].text);
  assert.deepEqual(v.file_errors, [], j(v));
  const names = [...v.providers.map((p) => p.name), ...v.templates.map((t) => t.name)];
  for (const s of ['claude', 'opencode', 'ori', 'deepcode', 'codex', 'antigravity', 'qwen', 'ollama', 'claude-ollama', 'opencode-ollama']) {
    assert.ok(names.includes(s), `starter ${s} listed: ${j(names)}`);
  }
  assert.ok(Object.hasOwn(v.routes, 'quick'), j(v.routes));
  const routes = fs.readFileSync(path.join(home, 'routes.toml'), 'utf8');
  assert.match(routes, /\[route\.quick\]/);
  assert.ok(fs.existsSync(path.join(home, 'stdio.key')), 'serve writes the stdio key');
});

// Not in the Rust suite: `relay --version` (and -V) names the runtime, so
// install.ps1 and callers can tell which one bin\relay.cmd runs.
test('version_names_the_runtime', async (t) => {
  const home = tmpdir('version');
  t.after(() => rmrf(home));
  for (const flag of ['--version', '-V']) {
    const r = runCli(home, [flag]);
    assert.equal(r.status, 0, r.stderr);
    assert.match(r.stdout.trim(), /^relay \d+\.\d+\.\d+ \((rust|node)\)$/);
  }
});
