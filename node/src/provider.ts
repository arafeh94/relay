// Provider files (`providers\*.toml`), relay.toml and routes.toml.

import fs from 'node:fs';
import path from 'node:path';
import * as TOML from 'smol-toml';
import { parseAuthOk } from './matcher.js';
import { checkParseSpec } from './models.js';
import { rustRegex } from './regex.js';
import { cmpStr } from './util.js';

export type PromptMode = 'arg' | 'stdin' | 'file' | 'stdin-jsonl';
export type Mode = 'readonly' | 'ask' | 'auto' | 'allow';
export const MODES: Mode[] = ['readonly', 'ask', 'auto', 'allow'];

export function modeRank(m: Mode): number {
  return MODES.indexOf(m);
}

export function parseMode(s: string): Mode {
  const t = s.trim().toLowerCase();
  if ((MODES as string[]).includes(t)) return t as Mode;
  throw new Error(`unknown mode '${t}' (readonly | ask | auto | allow)`);
}

export interface AgentsSec {
  args: string[];
  readonly: string[];
  env: Record<string, string>;
  off: string[];
}

export interface ArgsSec {
  args: string[];
}
export interface ModelSec {
  args: string[];
  default: string | null;
}
export interface ModelsSec {
  run: string[];
  url: string | null;
  static: string[];
  parse: string;
  where: string | null;
  exclude: string | null;
  free: string | null;
  refresh_h: number;
}
export interface OutputSec {
  format: string;
  done: string[];
  text: string[];
  stream: string[];
  session: string[];
  tokens_in: string[];
  tokens_out: string[];
  context: string[];
  error: string[];
  error_text: string[];
  tool: string[];
  model: string[];
  text_last: boolean;
  session_regex: string | null;
  session_file: string | null;
}
export interface PermSec {
  max: Mode | null;
  readonly: string[] | null;
  ask: string[] | null;
  auto: string[] | null;
  allow: string[] | null;
}
export interface ModeArgsSec {
  mode: string;
  args: string[];
}
export interface AuthSec {
  run: string[];
  ok: string | null;
  login_hint: string | null;
}
export interface LimitsSec {
  patterns: string[];
  reset: string | null;
}
export interface CheckSec {
  url: string | null;
  run: string[];
  timeout_s: number | null;
}
export interface RunSec {
  run: string[];
  parse: string | null;
}
export interface AttachSec {
  images: string | null;
  image_args: string[];
  files: string | null;
  file_args: string[];
}
export interface SchemaSec {
  args: string[];
  result: string | null;
}
export interface SessionsSec {
  source: string;
  glob: string | null;
  id: string | null;
  cwd: string | null;
  prompt: string | null;
  run: string[];
  parse: string | null;
  parser: string | null;
}
export interface TranscriptSec {
  source: string;
  parser: string | null;
  run: string[];
}
export interface ContextSec {
  window: number | null;
  compact: string | null;
  per_model: Record<string, any>;
}

export interface Provider {
  name: string;
  description: string | null;
  extends: string | null;
  run: string[];
  runner: string | null;
  prompt: PromptMode;
  cwd: string | null;
  timeout_s: number;
  concurrency: number;
  parallel: boolean;
  path_map: Record<string, string>;
  relay_url: string | null;
  endpoint: string | null;
  env: Record<string, string>;
  version: string[];
  model: ModelSec | null;
  models: ModelsSec | null;
  output: OutputSec;
  permissions: PermSec | null;
  needs_input: ModeArgsSec | null;
  resume: ArgsSec | null;
  continue: ArgsSec | null;
  btw: ArgsSec | null;
  /** How to cap the CLI's own agents. Read and checked; `ask`'s `agents` is the Rust runtime's only. */
  agents: AgentsSec | null;
  steer: ModeArgsSec | null;
  slash: ModeArgsSec | null;
  attach: AttachSec | null;
  schema: SchemaSec | null;
  usage: RunSec | null;
  auth: AuthSec | null;
  limits: LimitsSec | null;
  sessions: SessionsSec | null;
  transcript: TranscriptSec | null;
  extras: RunSec | null;
  context: ContextSec | null;
  check: CheckSec | null;
  cancel: RunSec | null;
}

export const PLACEHOLDERS = [
  'prompt', 'prompt_file', 'model', 'cwd', 'session', 'path', 'schema_file', 'relay_mcp_config',
  'task', 'endpoint', 'pid', 'args', 'command', 'schema_json', 'cwd_name', 'home', 'agents',
  // [team] (agents messaging each other) is the Rust runtime's; the files have to load here too.
  'relay_mcp_url', 'relay_key',
];

// ---------- typed reading of a TOML table (serde-like: defaults, type checks) ----------

class TypeErr extends Error {}

function kindOf(v: any): string {
  if (typeof v === 'string') return `string "${v}"`;
  if (typeof v === 'bigint') return `integer \`${v}\``;
  if (typeof v === 'number') return `floating point \`${v}\``;
  if (typeof v === 'boolean') return `boolean \`${v}\``;
  if (Array.isArray(v)) return 'sequence';
  if (v instanceof Date || (v && typeof v === 'object' && 'isDate' in v)) return 'datetime';
  return 'map';
}

function bad(key: string, v: any, expected: string): never {
  throw new TypeErr(`invalid type: ${kindOf(v)}, expected ${expected} for key \`${key}\``);
}

function isTable(v: any): v is Record<string, any> {
  return v !== null && typeof v === 'object' && !Array.isArray(v) && !(v instanceof Date) && !(v as any).isDate;
}

const R = {
  str(t: any, k: string, def: string): string {
    const v = t[k];
    if (v === undefined) return def;
    if (typeof v !== 'string') bad(k, v, 'a string');
    return v;
  },
  optStr(t: any, k: string): string | null {
    const v = t[k];
    if (v === undefined) return null;
    if (typeof v !== 'string') bad(k, v, 'a string');
    return v;
  },
  strs(t: any, k: string, def: string[] = []): string[] {
    const v = t[k];
    if (v === undefined) return def;
    if (!Array.isArray(v)) bad(k, v, 'a sequence');
    return v.map((x: any) => {
      if (typeof x !== 'string') bad(k, x, 'a string');
      return x;
    });
  },
  optStrs(t: any, k: string): string[] | null {
    return t[k] === undefined ? null : R.strs(t, k);
  },
  oneOrMany(t: any, k: string): string[] {
    const v = t[k];
    if (v === undefined) return [];
    if (typeof v === 'string') return [v];
    if (Array.isArray(v) && v.every((x) => typeof x === 'string')) return v;
    throw new TypeErr(`data did not match any variant of untagged enum V for key \`${k}\``);
  },
  bool(t: any, k: string, def: boolean): boolean {
    const v = t[k];
    if (v === undefined) return def;
    if (typeof v !== 'boolean') bad(k, v, 'a boolean');
    return v;
  },
  uint(t: any, k: string, def: number, what = 'u64'): number {
    const v = t[k];
    if (v === undefined) return def;
    if (typeof v !== 'bigint') bad(k, v, what);
    if (v < 0n) throw new TypeErr(`invalid value: integer \`${v}\`, expected ${what} for key \`${k}\``);
    return Number(v);
  },
  optUint(t: any, k: string): number | null {
    return t[k] === undefined ? null : R.uint(t, k, 0);
  },
  float(t: any, k: string, def: number): number {
    const v = t[k];
    if (v === undefined) return def;
    if (typeof v === 'bigint') return Number(v);
    if (typeof v !== 'number') bad(k, v, 'f64');
    return v;
  },
  optFloat(t: any, k: string): number | null {
    return t[k] === undefined ? null : R.float(t, k, 0);
  },
  strMap(t: any, k: string): Record<string, string> {
    const v = t[k];
    if (v === undefined) return {};
    if (!isTable(v)) bad(k, v, 'a map');
    const out: Record<string, string> = {};
    for (const key of Object.keys(v).sort(cmpStr)) {
      if (typeof v[key] !== 'string') bad(key, v[key], 'a string');
      out[key] = v[key];
    }
    return out;
  },
  sec<T>(t: any, k: string, f: (x: any) => T): T | null {
    const v = t[k];
    if (v === undefined) return null;
    if (!isTable(v)) bad(k, v, `struct ${k}`);
    return f(v);
  },
  mode(t: any, k: string): Mode | null {
    const v = t[k];
    if (v === undefined) return null;
    if (typeof v !== 'string') bad(k, v, 'enum Mode');
    if (!(MODES as string[]).includes(v)) throw new TypeErr(`unknown variant \`${v}\`, expected one of \`readonly\`, \`ask\`, \`auto\`, \`allow\` for key \`${k}\``);
    return v as Mode;
  },
};

function promptMode(t: any): PromptMode {
  const v = t.prompt;
  if (v === undefined) return 'arg';
  if (typeof v !== 'string') bad('prompt', v, 'enum PromptMode');
  if (!['arg', 'stdin', 'file', 'stdin-jsonl'].includes(v))
    throw new TypeErr(`unknown variant \`${v}\`, expected one of \`arg\`, \`stdin\`, \`file\`, \`stdin-jsonl\` for key \`prompt\``);
  return v as PromptMode;
}

function outputSec(o: any): OutputSec {
  return {
    format: R.str(o, 'format', 'text'),
    done: R.oneOrMany(o, 'done'),
    text: R.oneOrMany(o, 'text'),
    stream: R.oneOrMany(o, 'stream'),
    session: R.oneOrMany(o, 'session'),
    tokens_in: R.oneOrMany(o, 'tokens_in'),
    tokens_out: R.oneOrMany(o, 'tokens_out'),
    context: R.oneOrMany(o, 'context'),
    error: R.oneOrMany(o, 'error'),
    error_text: R.oneOrMany(o, 'error_text'),
    tool: R.oneOrMany(o, 'tool'),
    model: R.oneOrMany(o, 'model'),
    text_last: R.bool(o, 'text_last', false),
    session_regex: R.optStr(o, 'session_regex'),
    session_file: R.optStr(o, 'session_file'),
  };
}

/** A provider from a parsed TOML table (serde defaults, type checks). */
export function providerFrom(t: Record<string, any>): Provider {
  return {
    name: R.str(t, 'name', ''),
    description: R.optStr(t, 'description'),
    extends: R.optStr(t, 'extends'),
    run: R.strs(t, 'run'),
    runner: R.optStr(t, 'runner'),
    prompt: promptMode(t),
    cwd: R.optStr(t, 'cwd'),
    timeout_s: R.uint(t, 'timeout_s', 1800),
    concurrency: R.uint(t, 'concurrency', 1, 'usize'),
    parallel: R.bool(t, 'parallel', true),
    path_map: R.strMap(t, 'path_map'),
    relay_url: R.optStr(t, 'relay_url'),
    endpoint: R.optStr(t, 'endpoint'),
    env: R.strMap(t, 'env'),
    version: R.strs(t, 'version'),
    model: R.sec(t, 'model', (s) => ({ args: R.strs(s, 'args'), default: R.optStr(s, 'default') })),
    models: R.sec(t, 'models', (s) => ({
      run: R.strs(s, 'run'),
      url: R.optStr(s, 'url'),
      static: R.strs(s, 'static'),
      parse: R.str(s, 'parse', 'lines'),
      where: R.optStr(s, 'where'),
      exclude: R.optStr(s, 'exclude'),
      free: R.optStr(s, 'free'),
      refresh_h: R.float(s, 'refresh_h', 6.0),
    })),
    output: t.output === undefined ? outputSec({}) : isTable(t.output) ? outputSec(t.output) : bad('output', t.output, 'struct OutputSec'),
    permissions: R.sec(t, 'permissions', (s) => ({
      max: R.mode(s, 'max'),
      readonly: R.optStrs(s, 'readonly'),
      ask: R.optStrs(s, 'ask'),
      auto: R.optStrs(s, 'auto'),
      allow: R.optStrs(s, 'allow'),
    })),
    needs_input: R.sec(t, 'needs_input', (s) => ({ mode: R.str(s, 'mode', ''), args: R.strs(s, 'args') })),
    resume: R.sec(t, 'resume', (s) => ({ args: R.strs(s, 'args') })),
    continue: R.sec(t, 'continue', (s) => ({ args: R.strs(s, 'args') })),
    btw: R.sec(t, 'btw', (s) => ({ args: R.strs(s, 'args') })),
    agents: R.sec(t, 'agents', (s) => ({ args: R.strs(s, 'args'), readonly: R.strs(s, 'readonly'), env: R.strMap(s, 'env'), off: R.strs(s, 'off') })),
    steer: R.sec(t, 'steer', (s) => ({ mode: R.str(s, 'mode', ''), args: R.strs(s, 'args') })),
    slash: R.sec(t, 'slash', (s) => ({ mode: R.str(s, 'mode', ''), args: R.strs(s, 'args') })),
    attach: R.sec(t, 'attach', (s) => ({
      images: R.optStr(s, 'images'),
      image_args: R.strs(s, 'image_args'),
      files: R.optStr(s, 'files'),
      file_args: R.strs(s, 'file_args'),
    })),
    schema: R.sec(t, 'schema', (s) => ({ args: R.strs(s, 'args'), result: R.optStr(s, 'result') })),
    usage: R.sec(t, 'usage', (s) => ({ run: R.strs(s, 'run'), parse: R.optStr(s, 'parse') })),
    auth: R.sec(t, 'auth', (s) => ({ run: R.strs(s, 'run'), ok: R.optStr(s, 'ok'), login_hint: R.optStr(s, 'login_hint') })),
    limits: R.sec(t, 'limits', (s) => ({ patterns: R.strs(s, 'patterns'), reset: R.optStr(s, 'reset') })),
    sessions: R.sec(t, 'sessions', (s) => ({
      source: R.str(s, 'source', ''),
      glob: R.optStr(s, 'glob'),
      id: R.optStr(s, 'id'),
      cwd: R.optStr(s, 'cwd'),
      prompt: R.optStr(s, 'prompt'),
      run: R.strs(s, 'run'),
      parse: R.optStr(s, 'parse'),
      parser: R.optStr(s, 'parser'),
    })),
    transcript: R.sec(t, 'transcript', (s) => ({ source: R.str(s, 'source', ''), parser: R.optStr(s, 'parser'), run: R.strs(s, 'run') })),
    extras: R.sec(t, 'extras', (s) => ({ run: R.strs(s, 'run'), parse: R.optStr(s, 'parse') })),
    context: R.sec(t, 'context', (s) => {
      const per: Record<string, any> = {};
      for (const [k, v] of Object.entries(s)) if (k !== 'window' && k !== 'compact') per[k] = v;
      return { window: R.optUint(s, 'window'), compact: R.optStr(s, 'compact'), per_model: per };
    }),
    check: R.sec(t, 'check', (s) => ({ url: R.optStr(s, 'url'), run: R.strs(s, 'run'), timeout_s: R.optFloat(s, 'timeout_s') })),
    cancel: R.sec(t, 'cancel', (s) => ({ run: R.strs(s, 'run'), parse: R.optStr(s, 'parse') })),
  };
}

/** Provider with every default (tests build providers by hand). */
export function defaultProvider(over: Partial<Provider> = {}): Provider {
  return { ...providerFrom({}), ...over };
}

export function isBuiltinRunner(p: Provider): boolean {
  return p.runner === 'ollama-api';
}

export function defaultModel(p: Provider): string | null {
  return p.model?.default ?? null;
}

/** Feature names this provider supports (for `providers`). */
export function features(p: Provider): string[] {
  const f: string[] = [];
  const has = (b: boolean, n: string) => {
    if (b) f.push(n);
  };
  const b = isBuiltinRunner(p);
  has(p.model !== null || b, 'model');
  has(p.models !== null || b, 'models');
  has(p.permissions !== null, 'permissions');
  has(p.needs_input !== null, 'needs_input');
  has(p.resume !== null, 'resume');
  has(p.continue !== null, 'continue');
  has(p.btw !== null, 'btw');
  has(p.steer !== null, 'steer');
  has(p.slash !== null, 'slash');
  has(p.attach !== null, 'attach');
  has(p.schema !== null, 'schema');
  has(p.usage !== null, 'usage');
  has(p.auth !== null, 'auth');
  has(p.sessions !== null, 'sessions');
  has(p.transcript !== null, 'transcript');
  has(p.extras !== null, 'extras');
  has(p.cancel !== null, 'cancel');
  return f;
}

export function contextWindow(p: Provider, model: string | null | undefined): number | null {
  const c = p.context;
  if (!c) return null;
  if (model) {
    const v = c.per_model[`window_${model}`];
    if (v !== undefined) return typeof v === 'bigint' ? Number(v) : null;
  }
  return c.window;
}

/** A loaded provider file, or a template waiting for an endpoint. */
export interface Loaded {
  provider: Provider;
  template: boolean;
  /** Uses `{endpoint}` but sets none (as opposed to waiting for its CLI). */
  needs_endpoint: boolean;
  file: string;
}

function parseToml(text: string): Record<string, any> {
  return TOML.parse(text, { integersAsBigInt: true }) as Record<string, any>;
}

function tomlErr(e: any): string {
  const m = e instanceof Error ? e.message : String(e);
  return m.trim();
}

/** Parse and validate one provider file's text. Returns the provider and whether it is a template. */
export function parseProvider(text: string, fileStem: string | null): [Provider, boolean] {
  return parseProviderIn(text, fileStem, []);
}

/** Like `parseProvider`, looking for `extends` bases in `dirs` (in order). */
export function parseProviderIn(text: string, fileStem: string | null, dirs: string[]): [Provider, boolean] {
  const merged = resolveExtends(text, fileStem, dirs);
  let p: Provider;
  try {
    p = providerFrom(parseToml(merged));
  } catch (e) {
    throw new Error(`not a valid provider file: ${tomlErr(e)}`);
  }
  validate(p, merged, fileStem);
  const template = p.endpoint === null && merged.includes('{endpoint}');
  return [p, template];
}

/**
 * A provider file with its `extends` chain merged in. The base file's tables
 * are merged key by key; any other value set here replaces the base's.
 * Text without `extends` comes back unchanged.
 */
export function resolveExtends(text: string, fileStem: string | null, dirs: string[]): string {
  let table: Record<string, any>;
  try {
    table = parseToml(text);
  } catch (e) {
    throw new Error(`not a valid provider file: ${tomlErr(e)}`);
  }
  if (!('extends' in table)) return text;
  const seen: string[] = fileStem !== null ? [fileStem] : [];
  const merged = resolveTable(table, dirs, seen);
  return TOML.stringify(merged);
}

function resolveTable(table: Record<string, any>, dirs: string[], seen: string[]): Record<string, any> {
  if (!('extends' in table)) return table;
  const base0 = table.extends;
  if (typeof base0 !== 'string') throw new Error('`extends` must be a provider name');
  const base = base0;
  if (seen.includes(base) || seen.length > 8) throw new Error(`\`extends\` loops back to '${base}'`);
  seen.push(base);
  const file = dirs.map((d) => path.join(d, `${base}.toml`)).find((f) => {
    try {
      return fs.statSync(f).isFile();
    } catch {
      return false;
    }
  });
  if (!file) throw new Error(`extends = "${base}", but there is no ${base}.toml`);
  let baseText: string;
  try {
    baseText = fs.readFileSync(file, 'utf8');
  } catch (e) {
    throw new Error(`reading ${file}: ${tomlErr(e)}`);
  }
  let baseTable: Record<string, any>;
  try {
    baseTable = parseToml(baseText);
  } catch (e) {
    throw new Error(`${base}.toml is not a valid provider file: ${tomlErr(e)}`);
  }
  let merged: Record<string, any>;
  try {
    merged = resolveTable(baseTable, dirs, seen);
  } catch (e) {
    throw new Error(`in ${base}.toml: ${tomlErr(e)}`);
  }
  mergeTables(merged, table);
  return merged;
}

function mergeTables(base: Record<string, any>, over: Record<string, any>): void {
  for (const [k, v] of Object.entries(over)) {
    if (isTable(base[k]) && isTable(v)) mergeTables(base[k], v);
    else base[k] = v;
  }
}

function validate(p: Provider, text: string, fileStem: string | null): void {
  if (!p.name.trim()) throw new Error('`name` is required');
  if (!/^[A-Za-z0-9._-]+$/.test(p.name)) throw new Error("`name` may only use letters, digits, '-', '_' and '.'");
  if (fileStem !== null && fileStem !== p.name) throw new Error(`file name '${fileStem}.toml' must match name = "${p.name}"`);
  if (p.runner === null) {
    if (p.run.length === 0) throw new Error('`run` is required (or runner = "ollama-api")');
  } else if (p.runner !== 'ollama-api') {
    throw new Error(`unknown runner '${p.runner}' (built-in runners: ollama-api)`);
  }
  if (!['text', 'json', 'jsonl'].includes(p.output.format)) throw new Error('[output] format must be text, json or jsonl');
  // Every {placeholder} must be one Relay knows.
  for (const cap of text.matchAll(/\{([a-z_]+)(?::sh)?\}/g)) {
    if (!PLACEHOLDERS.includes(cap[1])) throw new Error(`unknown placeholder {${cap[1]}} (known: ${PLACEHOLDERS.join(', ')})`);
  }
  const regexes: string[] = [];
  if (p.limits) {
    regexes.push(...p.limits.patterns);
    if (p.limits.reset !== null) regexes.push(p.limits.reset);
  }
  if (p.models) {
    if (p.models.free !== null) regexes.push(p.models.free);
    if (p.models.exclude !== null) regexes.push(p.models.exclude);
  }
  if (p.output.session_regex !== null) regexes.push(p.output.session_regex);
  for (const r of regexes) {
    try {
      rustRegex(r, { ci: true });
    } catch (e) {
      throw new Error(`bad regex '${r}': ${tomlErr(e)}`);
    }
  }
  const ok = p.auth?.ok;
  if (ok !== null && ok !== undefined) {
    parseAuthOk(ok);
    if (p.auth!.run.length === 0 && !ok.startsWith('env:')) throw new Error('[auth] needs `run` unless ok = "env:NAME"');
  }
  if (p.models) checkParseSpec(p.models.parse);
  if (p.steer && p.steer.mode === 'stdin-jsonl' && p.prompt !== 'stdin-jsonl') throw new Error('[steer] mode = "stdin-jsonl" needs prompt = "stdin-jsonl"');
}

/** Load every provider file in `dir`. `extends` bases are looked up in `dir` first, then in `also`. */
export function loadDir(dir: string, also: string[]): [Loaded[], [string, string][]] {
  const search = [dir, ...also];
  const out: Loaded[] = [];
  const errors: [string, string][] = [];
  let names: string[];
  try {
    names = fs.readdirSync(dir);
  } catch {
    return [out, errors];
  }
  const files = names.map((n) => path.join(dir, n)).sort(cmpStr);
  for (const f of files) {
    if (path.extname(f) !== '.toml') continue;
    const stem = path.basename(f, '.toml');
    try {
      const st = fs.statSync(f);
      if (!st.isFile()) throw new Error('Is a directory (os error 21)');
      const t = fs.readFileSync(f, 'utf8');
      const [provider, template] = parseProviderIn(t, stem, search);
      out.push({ provider, template, needs_endpoint: template, file: f });
    } catch (e) {
      errors.push([stem, tomlErr(e)]);
    }
  }
  return [out, errors];
}

export interface RelayToml {
  port: number;
  default_route: string | null;
  needs_input_timeout_s: number;
  auto_compact_pct: number;
  notify: boolean;
  summary_route: string;
}

export function defaultRelayToml(): RelayToml {
  return { port: 4791, default_route: 'quick', needs_input_timeout_s: 600, auto_compact_pct: 80, notify: true, summary_route: 'quick' };
}

/** relay.toml; undefined when it doesn't parse (callers fall back to defaults, as Rust does). */
export function parseRelayToml(text: string): RelayToml | undefined {
  try {
    const t = parseToml(text);
    const d = defaultRelayToml();
    const port = R.uint(t, 'port', d.port, 'u16');
    if (port > 65535) return undefined;
    const pct = R.uint(t, 'auto_compact_pct', d.auto_compact_pct, 'u8');
    if (pct > 255) return undefined;
    return {
      port,
      default_route: t.default_route === undefined ? d.default_route : R.optStr(t, 'default_route'),
      needs_input_timeout_s: R.uint(t, 'needs_input_timeout_s', d.needs_input_timeout_s),
      auto_compact_pct: pct,
      notify: R.bool(t, 'notify', d.notify),
      summary_route: R.str(t, 'summary_route', d.summary_route),
    };
  } catch {
    return undefined;
  }
}

export interface RoutesToml {
  route: Record<string, { chain: string[] }>;
}

/** routes.toml; throws with the parse error text. */
export function parseRoutesToml(text: string): RoutesToml {
  let t: Record<string, any>;
  try {
    t = parseToml(text);
  } catch (e) {
    throw new Error(tomlErr(e));
  }
  const route: Record<string, { chain: string[] }> = {};
  const r = t.route;
  if (r === undefined) return { route };
  if (!isTable(r)) bad('route', r, 'a map');
  for (const k of Object.keys(r).sort(cmpStr)) {
    const def = r[k];
    if (!isTable(def)) bad(k, def, 'struct RouteDef');
    if (def.chain === undefined) throw new Error(`missing field \`chain\` in route.${k}`);
    route[k] = { chain: R.strs(def, 'chain') };
  }
  return { route };
}
