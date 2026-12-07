// Shared service state: config loading, reachability checks, auth status,
// bench, route expansion and the fallback executor.

import fs from 'node:fs';
import os from 'node:os';
import { BenchRow, Db } from './db.js';
import { patternMatches, validPattern } from './glob.js';
import { judge, parseAuthOk } from './matcher.js';
import * as models from './models.js';
import { Paths } from './paths.js';
import { ModeChoice, resolve as resolveMode } from './perms.js';
import * as provider from './provider.js';
import { defaultRelayToml, Loaded, Mode, Provider, RelayToml, RoutesToml } from './provider.js';
import { baseVars, Failure, FailKindName, Outcome, providerEnv } from './run.js';
import * as secrets from './secrets.js';
import { resolve as resolveCmd, runCapture } from './spawn.js';
import { CancelToken, cmpStr, netFetch, now, parseTime, rfc3339Utc, takeChars } from './util.js';

export interface Config {
  relay: RelayToml;
  providers: Map<string, Provider>;
  templates: Loaded[];
  errors: [string, string][];
  routes: RoutesToml;
  route_error: string | null;
}

/** What a template is waiting for: an `endpoint`, or its CLI. */
export function templateNote(t: Loaded, installHint: (cli: string) => string): string {
  if (t.needs_endpoint) return 'set `endpoint` in its file (or copy it under a new name with one) to use it';
  const cli = t.provider.run[0] ?? '';
  let found = false;
  try {
    resolveCmd(cli);
    found = true;
  } catch {
    found = false;
  }
  if (found) return `\`${cli}\` is installed now: run \`relay install\` (or restart Relay) to turn it on`;
  return `\`${cli}\` is not installed: ${installHint(cli)}`;
}

let installHintFn: (cli: string) => string = (cli) => `install ${cli}`;
export function setInstallHint(f: (cli: string) => string): void {
  installHintFn = f;
}

/** Config.provider(): the provider, or the Rust error text. */
export function cfgProvider(cfg: Config, name: string): Provider {
  const p = cfg.providers.get(name);
  if (p) return p;
  const t = cfg.templates.find((t) => t.provider.name === name);
  if (t) throw new Error(`${name} is a template: ${templateNote(t, installHintFn)}`);
  const e = cfg.errors.find(([n]) => n === name);
  if (e) throw new Error(`${name}.toml has an error: ${e[1]}`);
  throw new Error(`unknown provider '${name}'`);
}

export interface AuthStatus {
  state: string; // signed_in | signed_out | not_applicable | unknown
  detail?: string;
  login_hint?: string;
}

export interface Skip {
  target: string;
  reason: string;
}

export interface Target {
  provider: Provider;
  model: string | null;
}

export function targetLabel(t: Target): string {
  return t.model !== null ? `${t.provider.name}:${t.model}` : t.provider.name;
}

export function benchModel(t: Target): string {
  return t.model ?? t.provider.model?.default ?? '';
}

export interface ExecResult {
  outcome: Outcome;
  provider: string;
  model: string | null;
  mode: Mode | null;
  skipped: Skip[];
  note?: string;
}

export function benchDurationMin(strikes: number): number {
  const s = Math.min(Math.max(strikes, 1), 20);
  return Math.min(10 * 2 ** (s - 1), 6 * 60);
}

function lastNonEmpty(...texts: string[]): string {
  const lines = texts.flatMap((t) => t.split(/\r?\n/)).filter((l) => l.trim());
  return lines.length ? lines[lines.length - 1].trim() : '';
}

export class App {
  checkCache = new Map<string, [number, string | null]>();
  lastUnreachable = new Map<string, [string, string]>();
  authCache = new Map<string, [number, AuthStatus]>();
  shutdown = new CancelToken();
  port = 0;
  /** Task state (tasks.ts). */
  ext: any;
  /** Set by POST /admin/restart: `relay serve` exits with code 75 so relayw restarts it. */
  restartRequested = false;

  constructor(
    public paths: Paths,
    public db: Db,
  ) {}

  /** Config is read fresh on every call (files are small), so hand edits apply at once. */
  config(): Config {
    let relay = defaultRelayToml();
    try {
      relay = provider.parseRelayToml(fs.readFileSync(this.paths.relayToml(), 'utf8')) ?? relay;
    } catch {
      /* defaults */
    }
    const pdir = this.paths.providers();
    const tdir = this.paths.templates();
    const [loaded, errors] = provider.loadDir(pdir, [tdir]);
    const [tmpl, terr] = provider.loadDir(tdir, [pdir]);
    errors.push(...terr);
    const providers = new Map<string, Provider>();
    const templates: Loaded[] = [];
    for (const l of loaded) {
      if (l.template) templates.push(l);
      else providers.set(l.provider.name, l.provider);
    }
    for (const l of tmpl) templates.push({ ...l, template: true });
    const sorted = new Map([...providers.entries()].sort((a, b) => cmpStr(a[0], b[0])));
    let routes: RoutesToml = { route: {} };
    let route_error: string | null = null;
    let text: string | undefined;
    try {
      text = fs.readFileSync(this.paths.routesToml(), 'utf8');
    } catch {
      text = undefined;
    }
    if (text !== undefined) {
      try {
        routes = provider.parseRoutesToml(text);
      } catch (e: any) {
        route_error = `routes.toml: ${e.message}`;
      }
    }
    return { relay, providers: sorted, templates, errors, routes, route_error };
  }

  // ---------- reachability ----------

  /** null = reachable; else the reason. */
  async check(p: Provider): Promise<string | null> {
    const c = this.checkCache.get(p.name);
    if (c && Date.now() - c[0] < 5000) return c[1];
    const r = await this.checkFresh(p);
    this.checkCache.set(p.name, [Date.now(), r]);
    if (r !== null) this.lastUnreachable.set(p.name, [r, now()]);
    return r;
  }

  private async checkFresh(p: Provider): Promise<string | null> {
    try {
      const vars = baseVars(p, null, os.tmpdir());
      vars.set('pid', String(process.pid));
      if (!provider.isBuiltinRunner(p)) {
        const first = p.run[0];
        if (first !== undefined && !first.includes('{')) resolveCmd(first);
      }
      const timeoutMs = (p.check?.timeout_s ?? 5.0) * 1000;
      const url = p.check ? p.check.url : provider.isBuiltinRunner(p) ? '{endpoint}/api/version' : null;
      if (url !== null) {
        const u = vars.subst(url);
        try {
          const r = await netFetch(u, { signal: AbortSignal.timeout(timeoutMs) });
          void r.body?.cancel().catch(() => {});
        } catch (e) {
          return models.describeConnError(u, e);
        }
      }
      if (p.check && p.check.run.length) {
        const argv = vars.substAll(p.check.run);
        const env = providerEnv(p, vars);
        let r: [boolean, string, string];
        try {
          r = await runCapture(argv, os.tmpdir(), env, timeoutMs);
        } catch (e: any) {
          return `check command: ${e.message}`;
        }
        const [ok, out, err] = r;
        if (!ok) return `check command failed: ${lastNonEmpty(err, out)}`;
      }
      return null;
    } catch (e: any) {
      return e?.message ?? String(e);
    }
  }

  // ---------- auth ----------

  async authStatus(p: Provider, fresh: boolean): Promise<AuthStatus> {
    if (!fresh) {
      const c = this.authCache.get(p.name);
      if (c && Date.now() - c[0] < 60_000) return c[1];
    }
    const s = await this.authFresh(p);
    this.authCache.set(p.name, [Date.now(), s]);
    return s;
  }

  private async authFresh(p: Provider): Promise<AuthStatus> {
    const a = p.auth;
    if (!a) return { state: 'not_applicable' };
    const hint = a.login_hint;
    const st = (ok: boolean, detail?: string): AuthStatus => {
      const s: AuthStatus = { state: ok ? 'signed_in' : 'signed_out' };
      if (detail !== undefined) s.detail = detail;
      if (!ok && hint !== null) s.login_hint = hint;
      return s;
    };
    const unknown = (detail: string): AuthStatus => {
      const s: AuthStatus = { state: 'unknown', detail };
      if (hint !== null) s.login_hint = hint;
      return s;
    };
    let m;
    try {
      m = parseAuthOk(a.ok ?? '');
    } catch (e: any) {
      return unknown(e.message);
    }
    const vars = baseVars(p, null, os.tmpdir());
    if (m.kind === 'env') {
      const raw = p.env[m.name];
      if (raw === undefined) return st(false, `env ${m.name} is not set`);
      let v: string;
      try {
        v = secrets.resolve(vars.subst(raw));
      } catch (e: any) {
        return st(false, e.message);
      }
      return v ? st(true) : st(false, `env ${m.name} is not set`);
    }
    let argv: string[];
    try {
      argv = vars.substAll(a.run);
    } catch (e: any) {
      return unknown(e.message);
    }
    let env: Record<string, string> = {};
    try {
      env = providerEnv(p, vars);
    } catch {
      env = {};
    }
    try {
      const [ok, out, err] = await runCapture(argv, os.tmpdir(), env, 30_000);
      const good = judge(m, ok, out, err);
      if (good) return st(true);
      const last = lastNonEmpty(err, out);
      return st(false, last ? takeChars(last, 300) : undefined);
    } catch (e: any) {
      return unknown(e.message);
    }
  }

  // ---------- bench ----------

  benchActive(prov: string, model: string): BenchRow | undefined {
    let row: BenchRow | undefined;
    try {
      row = this.db.benchGet(prov, model);
    } catch {
      return undefined;
    }
    if (!row) return undefined;
    const until = parseTime(row.until);
    if (!until) return undefined;
    return until.getTime() > Date.now() ? row : undefined;
  }

  benchFail(prov: string, model: string, f: Failure, msg: string): void {
    let prev: BenchRow | undefined;
    try {
      prev = this.db.benchGet(prov, model);
    } catch {
      prev = undefined;
    }
    const strikes = (prev?.strikes ?? 0) + 1;
    const until = f.kind === 'limit' && f.reset && f.reset.getTime() > Date.now() ? f.reset : new Date(Date.now() + benchDurationMin(strikes) * 60_000);
    const reason = takeChars(`${f.kind}: ${msg}`, 300);
    try {
      this.db.benchSet({ provider: prov, model, until: rfc3339Utc(until), strikes, reason });
    } catch {
      /* ignore */
    }
  }

  benchOk(prov: string, model: string): void {
    try {
      this.db.benchClear(prov, model);
    } catch {
      /* ignore */
    }
  }

  // ---------- routes ----------

  /** Expand a chain into targets; entries that can't be used are reported. */
  async expand(cfg: Config, chain: string[]): Promise<[Target[], Skip[]]> {
    const out: Target[] = [];
    const skips: Skip[] = [];
    for (const entry of chain) {
      const i = entry.indexOf(':');
      const pname = i >= 0 ? entry.slice(0, i) : entry;
      const pat = i >= 0 ? entry.slice(i + 1) : null;
      let p: Provider;
      try {
        p = cfgProvider(cfg, pname);
      } catch (e: any) {
        skips.push({ target: entry, reason: e.message });
        continue;
      }
      if (pat === null) out.push({ provider: p, model: null });
      else if (/[*?[]/.test(pat)) {
        if (!validPattern(pat)) {
          skips.push({ target: entry, reason: `bad model glob '${pat}'` });
          continue;
        }
        const listed = await models.list(this.db, p, false);
        const matched = listed.models.filter((m) => patternMatches(pat, m.model));
        if (!matched.length) {
          const why = listed.error !== null ? ` (model list failed: ${listed.error})` : '';
          skips.push({ target: entry, reason: `no model matches '${pat}'${why}` });
        }
        for (const m of matched) out.push({ provider: p, model: m.model });
      } else out.push({ provider: p, model: pat });
    }
    return [out, skips];
  }

  /**
   * Targets for a call that names `provider`(+`model`) or a `route`
   * (or neither: relay.toml `default_route`). Throws the error text.
   */
  async targets(cfg: Config, prov: string | null, model: string | null, route: string | null): Promise<[Target[], Skip[], boolean]> {
    if (prov !== null) {
      if (route !== null) throw new Error('give either provider/model or route, not both');
      const p = cfgProvider(cfg, prov);
      return [[{ provider: p, model }], [], true];
    }
    if (model !== null) throw new Error('`model` needs `provider`');
    const rname = route ?? cfg.relay.default_route;
    if (rname === null) throw new Error('give provider or route');
    if (cfg.route_error !== null) throw new Error(cfg.route_error);
    const r = cfg.routes.route[rname];
    if (!r) throw new Error(`unknown route '${rname}' (routes: ${Object.keys(cfg.routes.route).join(', ')})`);
    const [t, s] = await this.expand(cfg, r.chain);
    return [t, s, false];
  }

  /** Run targets in order with fallback (design section 4). Throws the error text. */
  async execute(
    targets: Target[],
    skipped: Skip[],
    direct: boolean,
    mode: Mode | null,
    callKind: string,
    taskId: string | null,
    runOne: (t: Target, c: ModeChoice) => Promise<Outcome>,
  ): Promise<ExecResult> {
    let note: string | undefined;
    for (const t of targets) {
      const p = t.provider;
      const bm = benchModel(t);
      const b = this.benchActive(p.name, bm);
      if (b) {
        if (direct) note = `${targetLabel(t)} was benched until ${b.until} (${b.reason}); ran anyway because it was named`;
        else {
          skipped.push({ target: targetLabel(t), reason: `benched until ${b.until} (${b.reason})` });
          continue;
        }
      }
      const reason = await this.check(p);
      if (reason !== null) {
        if (direct) throw new Error(`provider_unreachable: ${p.name}: ${reason}`);
        skipped.push({ target: targetLabel(t), reason: `unreachable: ${reason}` });
        continue;
      }
      let choice: ModeChoice;
      try {
        choice = resolveMode(p, mode);
      } catch (e: any) {
        const msg = typeof e === 'string' ? e : e.message;
        if (direct) throw new Error(msg);
        skipped.push({ target: targetLabel(t), reason: msg });
        continue;
      }
      const out = await runOne(t, choice);
      const modelUsed = out.model ?? t.model ?? p.model?.default ?? null;
      try {
        this.db.logCall({
          provider: p.name,
          model: modelUsed ?? '',
          kind: callKind,
          task_id: taskId,
          duration_ms: out.duration_ms,
          tokens_in: out.tokens_in,
          tokens_out: out.tokens_out,
          ok: out.failure === null,
          error: out.failure ? `${out.failure.kind}: ${out.failure.message}` : null,
        });
      } catch {
        /* ignore */
      }
      const f = out.failure;
      const result = (): ExecResult => {
        const r: ExecResult = { outcome: out, provider: p.name, model: modelUsed, mode: choice.mode, skipped };
        if (note !== undefined) r.note = note;
        return r;
      };
      if (f === null) {
        this.benchOk(p.name, bm);
        return result();
      }
      let kind: FailKindName = f.kind;
      if (kind === 'error' && p.auth !== null) {
        const a = await this.authStatus(p, true);
        if (a.state === 'signed_out') {
          kind = 'auth';
          const hint = a.login_hint !== undefined ? ` (sign in with: ${a.login_hint})` : '';
          out.failure = { kind: 'auth', message: `not signed in${hint}: ${f.message}` };
        }
      }
      if (kind === 'limit' || kind === 'timeout' || kind === 'error') this.benchFail(p.name, bm, kind === f.kind ? f : { kind, message: f.message }, f.message);
      const safeKind = kind === 'unreachable' || kind === 'auth' || kind === 'limit' || kind === 'config';
      const beforeTools = !out.tool_seen && (p.output.tool.length > 0 || !out.any_output || safeKind);
      const canFallback = !direct && kind !== 'cancelled' && beforeTools;
      if (direct && kind === 'unreachable') throw new Error(`provider_unreachable: ${p.name}: ${f.message}`);
      if (canFallback) {
        skipped.push({ target: targetLabel(t), reason: `${kind}: ${out.failure?.message ?? ''}` });
        continue;
      }
      return result();
    }
    if (!skipped.length) throw new Error('no provider to run (the route is empty)');
    throw new Error(`all_failed: ${skipped.map((s) => `${s.target}: ${s.reason}`).join('; ')}`);
  }
}

/** App::open: data folder, database (with the task tables). */
export async function openApp(paths: Paths): Promise<App> {
  paths.ensure();
  const db = new Db(paths.db());
  const tasks = await import('./tasks.js');
  tasks.migrate(db);
  const app = new App(paths, db);
  app.ext = new tasks.TaskState();
  return app;
}
