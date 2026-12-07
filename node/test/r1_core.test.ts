// R1 integration tests against fake-cli over real HTTP MCP (port of tests/r1_core.rs).
import { after, test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import * as TOML from 'smol-toml';
import { connect, fake, H, jsonProvider, textProvider } from './common.ts';
import { starters, templates, routesTomlText } from '../dist/install.js';
import { parseProvider } from '../dist/provider.js';
import { parseTime } from '../dist/util.js';

const ROUTES = `
[route.main]
chain = ["missing", "limited", "fj"]
[route.toolfail]
chain = ["toolfail", "fj"]
[route.free]
chain = ["fj:fake/*-free"]
`;

const open: H[] = [];
after(async () => {
  for (const h of open) await h.stop();
});

async function harness(): Promise<H> {
  const h = await H.start(
    [
      ['fj', jsonProvider('fj', [], '')],
      ['ft', textProvider('ft', [], '')],
      ['limited', jsonProvider('limited', ['--force-limit'], '')],
      ['toolfail', jsonProvider('toolfail', ['--force-toolfail'], '')],
      ['missing', textProvider('missing', [], '').replace(fake(), "'C:\\nope\\no-such-cli.exe'")],
    ],
    ROUTES,
  );
  open.push(h);
  return h;
}

test('ask text and stream json', async () => {
  const h = await harness();
  let [ok, v] = await h.call('ask', { prompt: 'hello there', provider: 'ft' });
  assert.ok(ok, JSON.stringify(v));
  assert.ok(v.answer.startsWith('echo: hello there'), JSON.stringify(v));
  assert.ok(v.answer.includes('mode auto'), 'default mode is auto');
  assert.equal(v.mode, 'auto');
  const t = Date.now();
  [ok, v] = await h.call('ask', { prompt: 'hi json', provider: 'fj', model: 'm1' });
  assert.ok(ok, JSON.stringify(v));
  assert.equal(v.answer, 'echo: hi json');
  assert.equal(v.model, 'm1');
  assert.equal(v.tokens_in, 12 + 2000 + 20);
  assert.equal(v.tokens_out, 34);
  assert.ok(Date.now() - t < 10_000);
});

test('route falls back and benches', async () => {
  const h = await harness();
  let [ok, v] = await h.call('ask', { prompt: 'route me' });
  assert.ok(ok, JSON.stringify(v));
  assert.equal(v.provider, 'fj');
  assert.ok(v.skipped.some((s: any) => s.target === 'missing' && s.reason.includes('unreachable')), JSON.stringify(v));
  assert.ok(v.skipped.some((s: any) => s.target === 'limited' && s.reason.startsWith('limit')), JSON.stringify(v));
  const b = h.app.benchActive('limited', 'fake-default');
  assert.ok(b, 'benched');
  const mins = Math.floor((parseTime(b.until)!.getTime() - Date.now()) / 60000);
  assert.ok(mins >= 100 && mins <= 121, `bench until reset: ${mins} min`);
  assert.equal(h.app.benchActive('missing', 'fake-default'), undefined);
  [ok, v] = await h.call('ask', { prompt: 'again' });
  assert.ok(ok);
  assert.ok(v.skipped.some((s: any) => s.reason.startsWith('benched until')), JSON.stringify(v));
  [ok, v] = await h.call('ask', { prompt: 'direct', provider: 'limited' });
  assert.ok(!ok);
  assert.ok(v.note.includes('benched'), JSON.stringify(v));
  [ok, v] = await h.call('unbench', { provider: 'limited' });
  assert.ok(ok && v.cleared === 1, JSON.stringify(v));
  assert.equal(h.app.benchActive('limited', 'fake-default'), undefined);
});

test('no fallback after a tool action', async () => {
  const h = await harness();
  const [ok, v] = await h.call('ask', { prompt: 'edit stuff', route: 'toolfail' });
  assert.ok(!ok, JSON.stringify(v));
  assert.equal(v.provider, 'toolfail');
  assert.deepEqual(v.skipped, []);
});

test('direct unreachable and modes', async () => {
  const h = await harness();
  let [ok, v] = await h.call('ask', { prompt: 'x', provider: 'missing' });
  assert.ok(!ok);
  assert.ok(v.startsWith('provider_unreachable: missing:'), v);
  [ok, v] = await h.call('ask', { prompt: 'x', provider: 'ft', mode: 'readonly' });
  assert.ok(!ok);
  assert.ok(v.startsWith('no_readonly_mode: ft'), v);
  [ok, v] = await h.call('ask', { prompt: 'ARGS', provider: 'fj', mode: 'allow' });
  assert.ok(ok, JSON.stringify(v));
  assert.equal(v.mode, 'auto');
  assert.ok(v.answer.includes('"auto"'), JSON.stringify(v));
  [ok, v] = await h.call('ask', { prompt: 'ARGS', provider: 'fj', mode: 'readonly' });
  assert.ok(ok, JSON.stringify(v));
  assert.ok(v.answer.includes('readonly'));
});

test('models and globs', async () => {
  const h = await harness();
  let [ok, v] = await h.call('models', { provider: 'fj' });
  assert.ok(ok, JSON.stringify(v));
  assert.deepEqual(
    v[0].models.map((m: any) => m.model),
    ['fake/alpha-free', 'fake/gamma-free', 'fake/beta'],
  );
  assert.equal(v[0].models[0].free, true);
  [ok, v] = await h.call('ask', { prompt: 'free please', route: 'free' });
  assert.ok(ok, JSON.stringify(v));
  assert.equal(v.model, 'fake/alpha-free');
});

test('auth, test and save', async () => {
  const h = await harness();
  let [ok, v] = await h.call('auth_status', { provider: 'fj' });
  assert.ok(ok);
  assert.equal(v[0].auth.state, 'signed_in', JSON.stringify(v));
  h.writeProvider('fj-out', jsonProvider('fj-out', [], '').replace('"auth"]', '"auth", "out"]'));
  [, v] = await h.call('auth_status', { provider: 'fj-out' });
  assert.equal(v[0].auth.state, 'signed_out', JSON.stringify(v));
  assert.equal(v[0].auth.login_hint, 'fake login');
  [ok, v] = await h.call('provider_test', { provider: 'fj' });
  assert.ok(ok, JSON.stringify(v, null, 2));
  for (const name of ['binary', 'reachable', 'auth', 'prompt', 'session', 'tokens', 'context'])
    assert.ok(v.steps.some((s: any) => s.step === name && s.status === 'ok'), `step ${name}: ${JSON.stringify(v, null, 2)}`);
  [ok, v] = await h.call('provider_save', { name: 'new1', toml: textProvider('new1', [], '') });
  assert.ok(ok, JSON.stringify(v));
  [ok] = await h.call('ask', { prompt: 'saved works', provider: 'new1' });
  assert.ok(ok);
  [ok, v] = await h.call('provider_save', { name: 'bad', toml: 'name = "bad"\nrun = ["x", "{oops}"]' });
  assert.ok(!ok);
  assert.ok(v.includes('unknown placeholder'), v);
  [ok, v] = await h.call('provider_save', { name: 'other', toml: textProvider('new2', [], '') });
  assert.ok(!ok, JSON.stringify(v));
});

test('timeout, secrets and check', async () => {
  const h = await harness();
  h.writeProvider('slow', textProvider('slow', [], '').replace('timeout_s = 60', 'timeout_s = 2'));
  const t = Date.now();
  let [ok, v] = await h.call('ask', { prompt: 'SLOW', provider: 'slow' });
  assert.ok(!ok);
  assert.equal(v.error.kind, 'timeout', JSON.stringify(v));
  assert.ok(Date.now() - t < 15_000);
  h.writeProvider('sec', textProvider('sec', [], '[env]\nMY_TOKEN = "cred:test/foo"\n'));
  [ok, v] = await h.call('ask', { prompt: 'ENV:MY_TOKEN', provider: 'sec' });
  assert.ok(ok, JSON.stringify(v));
  assert.ok(v.answer.includes('env MY_TOKEN=s3cret-value'));
  h.writeProvider('down', textProvider('down', [], `[env]\nFAKE_DOWN = "1"\n[check]\nrun = [${fake()}, "check"]\n`));
  [ok, v] = await h.call('ask', { prompt: 'x', provider: 'down' });
  assert.ok(!ok);
  assert.ok(v.includes('provider_unreachable: down: check command failed: server down'), v);
  [, v] = await h.call('providers', {});
  assert.equal(v.providers.find((p: any) => p.name === 'down').reachable, false);
});

test('keys are required', async () => {
  const h = await harness();
  await assert.rejects(connect(h.base, 'rk_wrong'));
  const r = await fetch(`${h.base}/health`);
  assert.ok(r.ok);
});

test('session delete is 204', async () => {
  const h = await harness();
  const init = { jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 't', version: '0' } } };
  const r = await fetch(`${h.base}/mcp`, {
    method: 'POST',
    headers: { authorization: `Bearer ${h.key}`, accept: 'application/json, text/event-stream', 'content-type': 'application/json' },
    body: JSON.stringify(init),
  });
  assert.ok(r.ok, String(r.status));
  const sid = r.headers.get('mcp-session-id')!;
  await r.text();
  const d = await fetch(`${h.base}/mcp`, {
    method: 'DELETE',
    headers: { authorization: `Bearer ${h.key}`, 'mcp-session-id': sid, 'mcp-protocol-version': '2025-06-18' },
  });
  assert.equal(d.status, 204);
});

test('templates need an endpoint', async () => {
  const h = await harness();
  const tmpl = 'name = "oll"\nrunner = "ollama-api"\n[models]\nurl = "{endpoint}/api/tags"\nparse = "json:models[].name"\n';
  h.writeProvider('oll', tmpl);
  let [ok, v] = await h.call('providers', {});
  assert.ok(v.templates.some((t: any) => t.name === 'oll'), JSON.stringify(v));
  [ok, v] = await h.call('ask', { prompt: 'x', provider: 'oll' });
  assert.ok(!ok);
  assert.ok(v.includes('template'), v);
  h.writeProvider('oll', tmpl.replace('runner', 'endpoint = "http://127.0.0.1:9"\nrunner'));
  const t = Date.now();
  [ok, v] = await h.call('ask', { prompt: 'x', provider: 'oll', model: 'm' });
  assert.ok(!ok);
  assert.ok(v.startsWith('provider_unreachable: oll: nothing listening on 127.0.0.1:9'), v);
  assert.ok(Date.now() - t < 10_000);
});

test('profile extends its base provider', async () => {
  const h = await harness();
  h.writeProvider('base', textProvider('base', [], '[env]\nSHARED = "yes"\n'));
  const profile = 'name = "base-work"\nextends = "base"\n[env]\nPROFILE_DIR = "{home}/.base-work"\n';
  let [ok, v] = await h.call('provider_save', { name: 'base-work', toml: profile });
  assert.ok(ok, JSON.stringify(v));
  [, v] = await h.call('providers', {});
  const feat = (n: string) => v.providers.find((p: any) => p.name === n)?.features;
  assert.ok(feat('base-work'), JSON.stringify(v));
  assert.deepEqual(feat('base-work'), feat('base'));
  const home = os.homedir();
  [ok, v] = await h.call('ask', { prompt: 'ENV:PROFILE_DIR', provider: 'base-work' });
  assert.ok(ok, JSON.stringify(v));
  assert.ok(v.answer.includes(`env PROFILE_DIR=${home}/.base-work`), JSON.stringify(v));
  [, v] = await h.call('ask', { prompt: 'ENV:SHARED', provider: 'base-work' });
  assert.ok(v.answer.includes('env SHARED=yes'), JSON.stringify(v));
  [ok, v] = await h.call('provider_save', { name: 'orphan', toml: 'name = "orphan"\nextends = "nope"\n' });
  assert.ok(!ok);
  assert.ok(v.includes('no nope.toml'), v);
});

test('a starter without its CLI waits with a hint', async () => {
  const h = await harness();
  fs.mkdirSync(h.app.paths.templates(), { recursive: true });
  fs.writeFileSync(path.join(h.app.paths.templates(), 'nocli.toml'), '# Not active\nname = "nocli"\nrun = ["relay-test-no-such-cli", "-p"]\n');
  let [ok, v] = await h.call('providers', {});
  const note = v.templates.find((t: any) => t.name === 'nocli').note;
  assert.ok(note.includes('`relay-test-no-such-cli` is not installed') && note.includes('relay install'), note);
  [ok, v] = await h.call('ask', { prompt: 'x', provider: 'nocli' });
  assert.ok(!ok);
  assert.ok(v.includes('is not installed'), v);
});

test('starter files parse', () => {
  const tnames = templates().map(([n]: [string, string]) => n);
  for (const [name, text] of [...starters(), ...templates()]) {
    const [p, template] = parseProvider(text, name.replace(/\.toml$/, ''));
    assert.equal(template, tnames.includes(name), name);
    assert.ok(p.name);
  }
  const r: any = TOML.parse(routesTomlText());
  assert.ok(r.route.quick);
});
