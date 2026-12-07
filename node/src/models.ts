// Model discovery: `[models] static`, `run` (a command), or `url` (HTTP),
// parsed with `lines`, `json:<path>` or `regex:<re>`; cached in relay.db.

import os from 'node:os';
import type { Db, ModelRow } from './db.js';
import * as fieldpath from './fieldpath.js';
import { FieldSpec } from './fieldpath.js';
import type { ModelsSec, Provider } from './provider.js';
import { rustRegex } from './regex.js';
import { netFetch, now, parseTime } from './util.js';

export function checkParseSpec(s: string): void {
  if (s === 'lines' || s.startsWith('json:')) return;
  if (s.startsWith('regex:')) {
    rustRegex(s.slice(6));
    return;
  }
  throw new Error('[models] parse must be lines, json:<path> or regex:<re>');
}

function effective(p: Provider): ModelsSec | null {
  if (p.models) return p.models;
  if (p.runner === 'ollama-api') {
    return { run: [], url: '{endpoint}/api/tags', static: [], parse: 'json:models[].name', where: null, exclude: null, free: null, refresh_h: 6.0 };
  }
  return null;
}

function renderScalar(v: any): string | undefined {
  if (typeof v === 'string') return v;
  if (typeof v === 'number') return String(v);
  return undefined;
}

export function parseOutput(text: string, parse: string, where: string | null): string[] {
  if (parse === 'lines') {
    return text
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter((l) => l !== '' && !/\s/.test(l));
  }
  if (parse.startsWith('regex:')) {
    const re = rustRegex(parse.slice(6), { multiline: true, global: true });
    const out: string[] = [];
    for (const c of text.matchAll(re)) {
      const s = (c[1] !== undefined ? c[1] : c[0]).trim();
      if (s) out.push(s);
    }
    return out;
  }
  const spec = parse.startsWith('json:') ? parse.slice(5) : parse;
  const doc = JSON.parse(text.trim());
  if (where !== null) {
    const idx = spec.lastIndexOf('[].');
    if (idx >= 0) {
      const list = spec.slice(0, idx + 2);
      const field = spec.slice(idx + 3);
      const cond = FieldSpec.parse(where);
      const fspec = FieldSpec.parse(field);
      const out: string[] = [];
      for (const it of fieldpath.jsonValues(doc, list)) {
        if (!cond.matches(it)) continue;
        for (const v of fspec.extract(it)) {
          const r = renderScalar(v);
          if (r !== undefined) out.push(r);
        }
      }
      return out;
    }
  }
  return fieldpath
    .jsonValues(doc, spec)
    .map(renderScalar)
    .filter((x): x is string => x !== undefined);
}

export function describeConnError(endpoint: string, e: any): string {
  let host = endpoint.replace(/^http:\/\//, '').replace(/^https:\/\//, '');
  host = host.split('/')[0];
  const code = e?.cause?.code ?? e?.code;
  if (['ECONNREFUSED', 'ENOTFOUND', 'EHOSTUNREACH', 'ECONNRESET', 'EAI_AGAIN', 'UND_ERR_CONNECT_TIMEOUT'].includes(code))
    return `nothing listening on ${host} - is the server running?`;
  if (e?.name === 'TimeoutError' || e?.name === 'AbortError') return `${host} did not answer in time`;
  return `${host}: ${e?.cause?.message ?? e?.message ?? String(e)}`;
}

/** reqwest's StatusCode display: "404 Not Found". */
export function httpStatus(r: Response): string {
  return r.statusText ? `${r.status} ${r.statusText}` : String(r.status);
}

/** Discover models now (no cache). */
export async function discover(p: Provider): Promise<ModelRow[]> {
  const m = effective(p);
  if (!m) {
    const d = p.model?.default ?? null;
    return d !== null ? [{ model: d, free: false, source: 'default' }] : [];
  }
  const { Vars } = await import('./template.js');
  const { providerEnv } = await import('./run.js');
  const { runCapture } = await import('./spawn.js');
  const vars = new Vars(p.path_map);
  vars.setOpt('endpoint', p.endpoint);
  const names: [string, string][] = m.static.map((s) => [s, 'static']);
  if (m.run.length) {
    const argv = vars.substAll(m.run);
    const env = providerEnv(p, vars);
    const [ok, out, err] = await runCapture(argv, os.tmpdir(), env, 60_000);
    if (!ok && !out.trim()) {
      const lines = err.split(/\r?\n/).filter((l, i, a) => i < a.length - 1 || l !== '');
      throw new Error(`model list command failed: ${(lines[lines.length - 1] ?? '').trim()}`);
    }
    for (const n of parseOutput(out, m.parse, m.where)) names.push([n, 'command']);
  }
  if (m.url !== null) {
    const url = vars.subst(m.url);
    let resp: Response;
    try {
      resp = await netFetch(url, { signal: AbortSignal.timeout(20_000) });
    } catch (e) {
      throw new Error(describeConnError(url, e));
    }
    if (!resp.ok) throw new Error(`${url}: HTTP ${httpStatus(resp)}`);
    const text = await resp.text();
    for (const n of parseOutput(text, m.parse, m.where)) names.push([n, 'url']);
  }
  const free = m.free !== null ? rustRegex(m.free, { ci: true }) : null;
  const exclude = m.exclude !== null ? rustRegex(m.exclude, { ci: true }) : null;
  const seen = new Set<string>();
  const rows: ModelRow[] = [];
  for (const [n, src] of names) {
    if ((exclude && exclude.test(n)) || seen.has(n)) continue;
    seen.add(n);
    rows.push({ model: n, free: free ? free.test(n) : false, source: src });
  }
  // Free models first, otherwise discovery order.
  return [...rows.filter((r) => r.free), ...rows.filter((r) => !r.free)];
}

export interface Listed {
  models: ModelRow[];
  fetched: string | null;
  error: string | null;
}

/** Cached list, refreshed when older than `refresh_h` or when asked. */
export async function list(db: Db, p: Provider, refresh: boolean): Promise<Listed> {
  let cached: ModelRow[] = [];
  let fetched: string | null = null;
  let cachedErr: string | null = null;
  try {
    [cached, fetched, cachedErr] = db.modelsGet(p.name);
  } catch {
    /* default */
  }
  const refreshH = effective(p)?.refresh_h ?? 6.0;
  const t = parseTime(fetched);
  const stale = t ? Math.trunc((Date.now() - t.getTime()) / 1000) > refreshH * 3600 : true;
  if (!refresh && !stale) return { models: cached, fetched, error: cachedErr };
  try {
    const rows = await discover(p);
    try {
      db.modelsPut(p.name, rows, null);
    } catch {
      /* ignore */
    }
    return { models: rows, fetched: now(), error: null };
  } catch (e: any) {
    const msg = e?.message ?? String(e);
    try {
      db.modelsPut(p.name, [], msg);
    } catch {
      /* ignore */
    }
    return { models: cached, fetched, error: msg };
  }
}
