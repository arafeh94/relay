// MCP tools: providers and models, `ask` (R1), and the one-shot runner
// shared by ask, btw, summaries and provider_test.

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type { App, ExecResult, Target } from './app.js';
import { cfgProvider, templateNote } from './app.js';
import * as features from './features.js';
import { Attachment, Prepared } from './features.js';
import * as models from './models.js';
import type { ModeChoice } from './perms.js';
import { defaultModel, features as providerFeatures, parseProviderIn, Provider } from './provider.js';
import * as run from './run.js';
import { failOutcome, LogSink, Outcome } from './run.js';
import { runCapture } from './spawn.js';
import { Batcher, Counter } from './stream.js';
import { queueInfo } from './tasks.js';
import { testProvider } from './testprov.js';
import { parseModeOpt, ToolCtx, Tools } from './toolkit.js';
import { compact, parseTime, takeChars, toJson, uuidSimple } from './util.js';

/** First line of a version command, or a `version` field when it prints JSON. */
export function versionLine(s: string): string {
  try {
    const v = JSON.parse(s.trim());
    for (const p of [['version'], ['data', 'version']]) {
      let x: any = v;
      for (const k of p) x = x && typeof x === 'object' ? x[k] : undefined;
      if (typeof x === 'string') return x;
    }
  } catch {
    /* not JSON */
  }
  return (s.split('\n')[0] ?? '').trim();
}

export interface AskArgs {
  prompt: string;
  provider?: string | null;
  model?: string | null;
  route?: string | null;
  cwd?: string | null;
  mode?: string | null;
  attachments?: Attachment[] | null;
  schema?: any;
  stream?: boolean | null;
  session?: string | null;
}

/** A session id goes into a command line: only what the CLIs' ids are made of. */
function sessionOk(s: string): boolean {
  return s.length <= 200 && /^[A-Za-z0-9_.:][A-Za-z0-9_.:-]*$/.test(s);
}

/** Two counts that may each be unknown. */
function add(a: number | null, b: number | null): number | null {
  return a === null && b === null ? null : (a ?? 0) + (b ?? 0);
}

let installHint: ((cli: string) => string) | null = null;
export function setToolsInstallHint(f: (cli: string) => string): void {
  installHint = f;
}

/** One plain provider call (used by `ask`, `btw` fallbacks, summaries, provider_test). */
export async function oneShot(
  app: App,
  t: Target,
  choice: ModeChoice,
  prompt0: string,
  cwd: string,
  timeoutMs: number | null,
  prep: Prepared,
  log: LogSink | null,
  extraVars: [string, string][] = [],
): Promise<Outcome> {
  const p = t.provider;
  const work = path.join(app.paths.tasks(), `ask-${uuidSimple()}`);
  const section = [...choice.args];
  const vars: [string, string][] = [...extraVars];
  let prompt: string;
  let blocks: any[];
  try {
    [prompt, blocks] = prep.apply(p, prompt0, work, section, vars);
  } catch (e: any) {
    return failOutcome('config', e.message);
  }
  const req: run.RunRequest = {
    provider: p,
    model: t.model,
    prompt,
    cwd,
    section_args: section,
    vars,
    extra_blocks: blocks,
    env: {},
    work_dir: work,
    timeout_ms: timeoutMs ?? p.timeout_s * 1000,
    structured_spec: prep.structuredSpec(p),
    host_dir: null,
    meta: null,
  };
  const out = await run.run(req, { cancel: app.shutdown.child(), log });
  try {
    fs.rmSync(work, { recursive: true, force: true });
  } catch {
    /* ignore */
  }
  return out;
}

/** One call; with a schema, validate and retry up to 2 times with the error. */
async function schemaLoop(app: App, t: Target, choice: ModeChoice, prompt: string, cwd: string, prep: Prepared, log: LogSink | null): Promise<Outcome> {
  let out = await oneShot(app, t, choice, prompt, cwd, null, prep, log);
  const schema = prep.schema;
  if (schema === null) return out;
  let attempt = 0;
  for (;;) {
    if (out.failure !== null) return out;
    let err: string;
    try {
      const v = features.jsonOf(out);
      features.validate(schema, v);
      out.structured = v;
      out.answer = compact(v);
      return out;
    } catch (e: any) {
      err = e.message;
    }
    if (attempt >= features.SCHEMA_RETRIES) {
      const f = failOutcome('error', `schema_invalid after ${features.SCHEMA_RETRIES} retries: ${err}`);
      f.tokens_in = out.tokens_in;
      f.tokens_out = out.tokens_out;
      f.calls = out.calls;
      f.tokens_cached = out.tokens_cached;
      f.answer = out.answer;
      f.any_output = true;
      f.tool_seen = true; // don't fall back: the provider answered, just badly
      return f;
    }
    attempt++;
    const retry = `${prompt}\n\nYour previous answer was:\n${takeChars(out.answer, 4000)}\n\nIt did not match the schema: ${err}\nReply again with only the corrected JSON.`;
    const tin = out.tokens_in;
    const tout = out.tokens_out;
    const { calls, tokens_cached: cached } = out;
    out = await oneShot(app, t, choice, retry, cwd, null, prep, log);
    out.tokens_in += tin;
    out.tokens_out += tout;
    out.calls = add(out.calls, calls);
    out.tokens_cached = add(out.tokens_cached, cached);
  }
}

/** `ask`, with the answer's live text sent to `log` as it arrives. Throws the error text. */
export async function askWith(app: App, a: AskArgs, log: LogSink | null): Promise<[ExecResult, any]> {
  const cfg = app.config();
  const mode = parseModeOpt(a.mode);
  let cwd: string;
  if (a.cwd !== null && a.cwd !== undefined) {
    let ok = false;
    try {
      ok = fs.statSync(a.cwd).isDirectory();
    } catch {
      ok = false;
    }
    if (!ok) throw new Error(`cwd does not exist: ${a.cwd}`);
    cwd = a.cwd;
  } else cwd = app.paths.scratch();
  const session = a.session ?? null;
  if (session !== null) {
    if (a.provider === null || a.provider === undefined) throw new Error('session needs `provider`: the one that session was made with');
    if (!sessionOk(session)) throw new Error('session is not a session id');
  }
  const prep = Prepared.make(a.attachments ?? [], a.schema === undefined ? null : a.schema);
  const [targets, skips, direct] = await app.targets(cfg, a.provider ?? null, a.model ?? null, a.route ?? null);
  const res = await app.execute(targets, skips, direct, mode, 'ask', null, async (t, choice) => {
    try {
      prep.supports(t.provider);
    } catch (e: any) {
      return failOutcome('config', e.message);
    }
    if (session !== null) {
      const resume = t.provider.resume;
      if (!resume) return failOutcome('config', `${t.provider.name} has no [resume] section`);
      choice = { ...choice, args: [...choice.args, ...resume.args.map((x) => x.replaceAll('{session}', session))] };
    }
    return schemaLoop(app, t, choice, a.prompt, cwd, prep, log);
  });
  let structured: any = null;
  if (prep.schema !== null && res.outcome.failure === null) {
    try {
      structured = JSON.parse(features.stripFences(res.outcome.answer));
    } catch {
      structured = null;
    }
  }
  return [res, structured];
}

export function askInner(app: App, a: AskArgs): Promise<[ExecResult, any]> {
  return askWith(app, a, null);
}

export function register(t: Tools, app: App): void {
  t.add('providers', async () => {
    const cfg = app.config();
    const list = await Promise.all(
      [...cfg.providers.values()].map(async (p) => {
        const [reach, auth] = await Promise.all([app.check(p), app.authStatus(p, false)]);
        let version: string | null = null;
        if (p.version.length) {
          const vars = run.baseVars(p, null, os.tmpdir());
          try {
            const argv = vars.substAll(p.version);
            const [, o, e] = await runCapture(argv, os.tmpdir(), {}, 15_000);
            version = versionLine(o.trim() ? o : e);
          } catch {
            version = null;
          }
        }
        let bench: any[] = [];
        try {
          bench = app.db.benchList(p.name).filter((b) => {
            const t = parseTime(b.until);
            return t !== undefined && t.getTime() > Date.now();
          });
        } catch {
          bench = [];
        }
        const last = app.lastUnreachable.get(p.name);
        return {
          name: p.name,
          description: p.description,
          reachable: reach === null,
          unreachable_reason: reach,
          last_unreachable: last ? { reason: last[0], at: last[1] } : null,
          auth,
          version,
          endpoint: p.endpoint,
          default_model: defaultModel(p),
          bench,
          queue: queueInfo(app, p.name),
          concurrency: p.concurrency,
          features: providerFeatures(p),
        };
      }),
    );
    const templates = cfg.templates.map((tm) => ({
      name: tm.provider.name,
      description: tm.provider.description,
      file: tm.file,
      note: templateNote(tm, installHint ?? ((c) => `install ${c}`)),
    }));
    const errors = cfg.errors.map(([n, e]) => ({ file: `${n}.toml`, error: e }));
    return toJson({ providers: list, templates, file_errors: errors, routes: cfg.routes.route });
  });

  t.add('models', async (a: { provider?: string | null; refresh?: boolean | null }) => {
    const cfg = app.config();
    const list: Provider[] = a.provider != null ? [cfgProvider(cfg, a.provider)] : [...cfg.providers.values()];
    const out: any[] = [];
    for (const p of list) {
      const l = await models.list(app.db, p, a.refresh ?? false);
      out.push({ provider: p.name, default: defaultModel(p), models: l.models, fetched: l.fetched, error: l.error });
    }
    return toJson(out);
  });

  t.add('auth_status', async (a: { provider?: string | null }) => {
    const cfg = app.config();
    const list: Provider[] = a.provider != null ? [cfgProvider(cfg, a.provider)] : [...cfg.providers.values()];
    return toJson(await Promise.all(list.map(async (p) => ({ provider: p.name, auth: await app.authStatus(p, true) }))));
  });

  t.add('ask', async (a: AskArgs, ctx: ToolCtx) => {
    // stream=true: the answer's text as it arrives, as progress notifications
    // (message = new text, progress = bytes so far).
    const token = a.stream === true ? ctx.progressToken : undefined;
    let res: ExecResult;
    let structured: any;
    if (token === undefined || !ctx.progress) {
      [res, structured] = await askInner(app, a);
    } else {
      const send = ctx.progress;
      const b = new Batcher(async (c) => {
        try {
          await send(c.next, c.text);
        } catch {
          /* client gone */
        }
      });
      const count = new Counter(b);
      const log: LogSink = (stream, text) => {
        if (stream === 'text') count.push(text);
      };
      try {
        [res, structured] = await askWith(app, a, log);
      } finally {
        // Send the rest before the result.
        await Promise.race([b.close(), new Promise((r) => setTimeout(r, 2000))]);
      }
    }
    const o = res.outcome;
    const body = {
      answer: structured !== null ? null : o.answer,
      json: structured,
      provider: res.provider,
      model: res.model,
      mode: res.mode,
      tokens_in: o.tokens_in,
      tokens_out: o.tokens_out,
      tokens_cached: o.tokens_cached,
      calls: o.calls,
      context: o.context,
      session: o.session,
      duration_ms: o.duration_ms,
      skipped: res.skipped,
      note: res.note ?? null,
      error: run.failureJson(o.failure),
    };
    if (o.failure === null) return toJson(body);
    throw new Error(toJson(body));
  });

  t.add('provider_test', async (a: { provider: string }) => {
    const r = await testProvider(app, a.provider);
    if (r.pass === true) return toJson(r);
    throw new Error(toJson(r));
  });

  t.add('provider_save', async (a: { name: string; toml: string }) => {
    const pdir = app.paths.providers();
    const tdir = app.paths.templates();
    const [p, template] = parseProviderIn(a.toml, a.name, [pdir, tdir]);
    const file = path.join(pdir, `${p.name}.toml`);
    const existed = fs.existsSync(file);
    fs.writeFileSync(file, a.toml);
    return toJson({
      saved: file,
      replaced: existed,
      template,
      note: template ? "saved as a template: it uses {endpoint} but sets none, so it won't load until `endpoint` is set" : 'next: provider_test',
    });
  });

  t.add('unbench', async (a: { provider: string; model?: string | null }) => {
    const n = app.db.benchClear(a.provider, a.model ?? null);
    return toJson({ cleared: n });
  });

  t.add('whoami', async (_a: any, ctx: ToolCtx) => {
    const c = ctx.caller;
    return toJson({ name: c?.name ?? null, kind: c?.kind ?? null, task_id: c?.task_id ?? null });
  });
}
