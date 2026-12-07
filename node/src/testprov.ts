// `provider_test` / `relay test`: step-by-step check of one provider.

import type { App } from './app.js';
import { cfgProvider } from './app.js';
import { Prepared } from './features.js';
import * as models from './models.js';
import { resolve as resolveMode } from './perms.js';
import { isBuiltinRunner, Provider } from './provider.js';
import { resolve as resolveCmd } from './spawn.js';
import { oneShot } from './tools.js';
import { debugStr, takeChars } from './util.js';

function step(name: string, status: string, detail: string): any {
  return { step: name, status, detail };
}

export async function testProvider(app: App, name: string): Promise<any> {
  const cfg = app.config();
  const steps: any[] = [];
  let p: Provider;
  try {
    p = cfgProvider(cfg, name);
  } catch (e: any) {
    steps.push(step('config', 'fail', e.message));
    return { provider: name, pass: false, steps };
  }
  steps.push(step('config', 'ok', `${p.name}.toml loaded`));
  const done = () => ({ provider: name, pass: !steps.some((s) => s.status === 'fail'), steps });

  if (isBuiltinRunner(p)) steps.push(step('binary', 'skip', 'built-in ollama-api runner (no CLI)'));
  else {
    const c = p.run[0];
    if (c === undefined) {
      steps.push(step('binary', 'fail', '`run` is empty'));
      return done();
    }
    try {
      const r = resolveCmd(c);
      steps.push(step('binary', 'ok', r.prefix.length ? `${r.program} ${r.prefix.join(' ')}` : r.program));
    } catch (e: any) {
      steps.push(step('binary', 'fail', e.message));
      return done();
    }
  }

  const reach = await app.check(p);
  if (reach === null) steps.push(step('reachable', 'ok', p.check !== null || isBuiltinRunner(p) ? '[check] passed' : 'no [check] declared; binary found'));
  else {
    steps.push(step('reachable', 'fail', `provider_unreachable: ${p.name}: ${reach}`));
    return done();
  }

  const auth = await app.authStatus(p, true);
  if (auth.state === 'signed_in') steps.push(step('auth', 'ok', 'signed in'));
  else if (auth.state === 'not_applicable') steps.push(step('auth', 'skip', 'no [auth] section'));
  else if (auth.state === 'signed_out') {
    const hint = auth.login_hint !== undefined ? `; sign in with: ${auth.login_hint}` : '';
    steps.push(step('auth', 'fail', `not signed in${hint} (${auth.detail ?? ''})`));
    return done();
  } else steps.push(step('auth', 'warn', `could not tell: ${auth.detail ?? ''}`));

  if (p.models !== null || isBuiltinRunner(p)) {
    const l = await models.list(app.db, p, true);
    if (l.error === null) steps.push(step('models', 'ok', `${l.models.length} models (${l.models.filter((m) => m.free).length} free)`));
    else steps.push(step('models', 'warn', `model list failed: ${l.error}`));
  }

  let model: string | null = null;
  if (isBuiltinRunner(p) && (p.model?.default ?? null) === null) model = (await models.list(app.db, p, false)).models[0]?.model ?? null;
  let choice;
  try {
    choice = resolveMode(p, null);
  } catch (e: any) {
    steps.push(step('prompt', 'fail', typeof e === 'string' ? e : e.message));
    return done();
  }
  const timeoutMs = Math.min(p.timeout_s, 300) * 1000;
  const out = await oneShot(app, { provider: p, model }, choice, 'Reply with exactly the word: pong', app.paths.scratch(), timeoutMs, Prepared.none(), null);
  try {
    app.db.logCall({
      provider: p.name,
      model: out.model ?? '',
      kind: 'provider_test',
      task_id: null,
      duration_ms: out.duration_ms,
      tokens_in: out.tokens_in,
      tokens_out: out.tokens_out,
      ok: out.failure === null,
      error: out.failure ? out.failure.message : null,
    });
  } catch {
    /* ignore */
  }
  if (out.failure) {
    steps.push(step('prompt', 'fail', `${out.failure.kind}: ${out.failure.message}`));
    return done();
  }
  steps.push(step('prompt', 'ok', `answered in ${out.duration_ms} ms (model ${out.model ?? 'default'})`));
  const short = takeChars(out.answer, 200);
  if (out.answer.toLowerCase().includes('pong')) steps.push(step('text', 'ok', `parsed answer: ${debugStr(short)}`));
  else if (!out.answer) steps.push(step('text', 'fail', 'no answer text parsed (check [output] text / format)'));
  else steps.push(step('text', 'warn', `answer parsed but didn't say pong: ${debugStr(short)}`));
  if (p.output.session.length || p.output.session_regex !== null) {
    if (out.session !== null) steps.push(step('session', 'ok', out.session));
    else steps.push(step('session', 'fail', 'no session id parsed (check [output] session)'));
  } else if (p.resume !== null) {
    steps.push(step('session', 'warn', "[resume] declared but [output] session is not, so tasks can't resume"));
  }
  if (p.output.tokens_in.length || p.output.tokens_out.length || isBuiltinRunner(p)) {
    if (out.tokens_in + out.tokens_out > 0) steps.push(step('tokens', 'ok', `in ${out.tokens_in} / out ${out.tokens_out}`));
    else steps.push(step('tokens', 'warn', 'no token counts parsed'));
  }
  if (p.output.context.length) {
    if (out.context !== null) steps.push(step('context', 'ok', `${out.context} tokens in context`));
    else steps.push(step('context', 'warn', 'no context size parsed'));
  }
  return done();
}
