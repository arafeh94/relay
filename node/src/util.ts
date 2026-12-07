// Small helpers shared by every module: JSON in the same shape the Rust code
// writes (serde_json without preserve_order sorts object keys), RFC 3339 times
// as chrono prints them, cancellation tokens and a few file helpers.

import fs from 'node:fs';
import crypto from 'node:crypto';
import os from 'node:os';
import path from 'node:path';

export type Json = null | boolean | number | string | Json[] | { [k: string]: Json };

/** A float that serde_json prints with a fraction ("50.0", not "50"). */
export class F64 {
  constructor(public v: number) {}
  toJSON(): number {
    return this.v;
  }
}

function numText(v: number, float: boolean): string {
  if (!Number.isFinite(v)) return 'null';
  const s = String(v);
  if (float && Number.isInteger(v) && !/e/.test(s)) return `${s}.0`;
  return s;
}

/** JSON text like serde_json: keys sorted when `sort`, F64 floats keep ".0", `indent` 0 = compact. */
export function serialize(v: any, sort: boolean, indent: number, depth = 0): string | undefined {
  if (v === undefined || typeof v === 'function') return undefined;
  if (v === null) return 'null';
  if (v instanceof F64) return numText(v.v, true);
  if (typeof v === 'number') return numText(v, false);
  if (typeof v === 'bigint') return v.toString();
  if (typeof v === 'boolean') return v ? 'true' : 'false';
  if (typeof v === 'string') return JSON.stringify(v);
  if (v instanceof Date) return JSON.stringify(v.toISOString());
  const nl = indent ? '\n' : '';
  const pad0 = indent ? ' '.repeat(indent * depth) : '';
  const pad1 = indent ? ' '.repeat(indent * (depth + 1)) : '';
  if (Array.isArray(v)) {
    if (!v.length) return '[]';
    const items = v.map((x) => serialize(x, sort, indent, depth + 1) ?? 'null');
    return `[${nl}${items.map((x) => pad1 + x).join(`,${nl}`)}${nl}${pad0}]`;
  }
  const keys = Object.keys(v).filter((k) => v[k] !== undefined && typeof v[k] !== 'function');
  if (sort) keys.sort(cmpStr);
  if (!keys.length) return '{}';
  const sep = indent ? ': ' : ':';
  const items = keys.map((k) => `${pad1}${JSON.stringify(k)}${sep}${serialize(v[k], sort, indent, depth + 1)}`);
  return `{${nl}${items.join(`,${nl}`)}${nl}${pad0}}`;
}

/** Deep copy with object keys sorted (what serde_json::Value does). */
export function sortKeys(v: any): any {
  if (v instanceof F64) return v;
  if (Array.isArray(v)) return v.map(sortKeys);
  if (v && typeof v === 'object') {
    const out: Record<string, any> = {};
    for (const k of Object.keys(v).sort(cmpStr)) {
      const x = v[k];
      if (x === undefined) continue;
      out[k] = sortKeys(x);
    }
    return out;
  }
  return v;
}

/** Byte-wise string order (Rust's BTreeMap<String, _>). */
export function cmpStr(a: string, b: string): number {
  const ba = Buffer.from(a, 'utf8');
  const bb = Buffer.from(b, 'utf8');
  return Buffer.compare(ba, bb);
}

/** serde_json::to_string_pretty of a json!() value. */
export function toJson(v: any): string {
  return serialize(v, true, 2) ?? 'null';
}

/** serde_json::to_string_pretty of a struct (fields in declaration order). */
export function toJsonOrdered(v: any): string {
  return serialize(v, false, 2) ?? 'null';
}

/** Value::to_string(): compact, keys sorted. */
export function compact(v: any): string {
  return serialize(v, true, 0) ?? 'null';
}

/** serde_json::to_string of a struct: compact, fields in declaration order. */
export function compactOrdered(v: any): string {
  return serialize(v, false, 0) ?? 'null';
}

function pad(n: number, w = 2): string {
  return String(n).padStart(w, '0');
}

/** chrono's to_rfc3339 (AutoSi fraction) for a UTC instant: "2026-12-01T09:00:00.123+00:00". */
export function rfc3339Utc(d: Date): string {
  const ms = d.getUTCMilliseconds();
  const frac = ms === 0 ? '' : '.' + pad(ms, 3);
  return `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())}T${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())}${frac}+00:00`;
}

/** The same instant in local time with its offset: "2026-12-01T10:00:00+01:00". */
export function rfc3339Local(d: Date): string {
  const ms = d.getMilliseconds();
  const frac = ms === 0 ? '' : '.' + pad(ms, 3);
  const off = -d.getTimezoneOffset();
  const sign = off >= 0 ? '+' : '-';
  const a = Math.abs(off);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}${frac}${sign}${pad(Math.floor(a / 60))}:${pad(a % 60)}`;
}

export function now(): string {
  return rfc3339Utc(new Date());
}

const RFC3339 = /^(\d{4})-(\d{2})-(\d{2})[Tt ](\d{2}):(\d{2}):(\d{2})(?:\.(\d+))?([Zz]|[+-]\d{2}:\d{2})$/;

/** DateTime::parse_from_rfc3339; undefined when it isn't one. */
export function parseTime(s: string | null | undefined): Date | undefined {
  if (!s) return undefined;
  const m = RFC3339.exec(s.trim());
  if (!m) return undefined;
  const [, y, mo, d, h, mi, se, frac, off] = m;
  const ms = frac ? Number((frac + '000').slice(0, 3)) : 0;
  let t = Date.UTC(+y, +mo - 1, +d, +h, +mi, +se, ms);
  if (off !== 'Z' && off !== 'z') {
    const sign = off[0] === '-' ? -1 : 1;
    const oh = Number(off.slice(1, 3));
    const om = Number(off.slice(4, 6));
    t -= sign * (oh * 60 + om) * 60_000;
  }
  if (+mo < 1 || +mo > 12 || +d < 1 || +d > 31 || +h > 23 || +mi > 59 || +se > 60) return undefined;
  return new Date(t);
}

export function uuidSimple(): string {
  return crypto.randomUUID().replace(/-/g, '');
}

export function homeDir(): string {
  return os.homedir();
}

export function sleep(ms: number): Promise<void> {
  return new Promise((r) => setTimeout(r, ms));
}

export function append(p: string, text: string | Buffer): void {
  try {
    fs.appendFileSync(p, text);
  } catch {
    /* ignore */
  }
}

export function readText(p: string): string | undefined {
  try {
    return fs.readFileSync(p, 'utf8');
  } catch {
    return undefined;
  }
}

export function isDir(p: string): boolean {
  try {
    return fs.statSync(p).isDirectory();
  } catch {
    return false;
  }
}

export function isFile(p: string): boolean {
  try {
    return fs.statSync(p).isFile();
  } catch {
    return false;
  }
}

export function exists(p: string): boolean {
  try {
    fs.statSync(p);
    return true;
  } catch {
    return false;
  }
}

export function fileLen(p: string): number {
  try {
    return fs.statSync(p).size;
  } catch {
    return 0;
  }
}

/** Last `n` bytes of a string, on a character boundary (run.rs `tail`). */
export function tailBytes(s: string, n: number): string {
  const b = Buffer.from(s, 'utf8');
  if (b.length <= n) return s;
  let i = b.length - n;
  while (i < b.length && (b[i] & 0xc0) === 0x80) i++;
  return b.subarray(i).toString('utf8');
}

export function byteLen(s: string): number {
  return Buffer.byteLength(s, 'utf8');
}

/** First `n` characters (Rust `.chars().take(n)`). */
export function takeChars(s: string, n: number): string {
  const a = Array.from(s);
  return a.length <= n ? s : a.slice(0, n).join('');
}

export function charCount(s: string): number {
  return Array.from(s).length;
}

/** File name without its last extension (Path::file_stem). */
export function fileStem(p: string): string {
  const b = path.basename(p);
  if (b.startsWith('.') && b.indexOf('.', 1) < 0) return b;
  const i = b.lastIndexOf('.');
  return i > 0 ? b.slice(0, i) : b;
}

/** Display a path the way Rust's `Path::display` does on Windows (as given). */
export function errMsg(e: any): string {
  if (e instanceof Error) return e.message;
  return String(e);
}

/** A cancellation token like tokio_util's: child tokens follow their parent. */
export class CancelToken {
  private _cancelled = false;
  private waiters: (() => void)[] = [];
  private children: CancelToken[] = [];
  readonly promise: Promise<void>;
  private resolve!: () => void;
  constructor() {
    this.promise = new Promise((r) => (this.resolve = r));
  }
  get isCancelled(): boolean {
    return this._cancelled;
  }
  cancel(): void {
    if (this._cancelled) return;
    this._cancelled = true;
    this.resolve();
    for (const w of this.waiters.splice(0)) w();
    for (const c of this.children.splice(0)) c.cancel();
  }
  child(): CancelToken {
    const c = new CancelToken();
    if (this._cancelled) c.cancel();
    else this.children.push(c);
    return c;
  }
  onCancel(f: () => void): void {
    if (this._cancelled) f();
    else this.waiters.push(f);
  }
}

/** Error with the anyhow-like chain already flattened into its message. */
export class RelayError extends Error {}

export function hexRandom(bytes: number): string {
  return crypto.randomBytes(bytes).toString('hex');
}

/** A new client/task key: "rk_" + 48 hex digits (install::new_key). */
export function newKey(): string {
  return `rk_${hexRandom(24)}`;
}

export function sha256Hex(s: string): string {
  return crypto.createHash('sha256').update(s, 'utf8').digest('hex');
}

/** std::env::temp_dir() */
export function tempDir(): string {
  return os.tmpdir();
}

/** Rust's `{e:#}` of a context chain: "outer: inner". */
export function ctx(msg: string, e: any): Error {
  return new Error(`${msg}: ${errMsg(e)}`);
}

/** Rust's `{:?}` of a string: quoted, with escapes. */
export function debugStr(s: string): string {
  let out = '"';
  for (const ch of s) {
    const c = ch.codePointAt(0)!;
    if (ch === '"') out += '\\"';
    else if (ch === '\\') out += '\\\\';
    else if (ch === '\n') out += '\\n';
    else if (ch === '\r') out += '\\r';
    else if (ch === '\t') out += '\\t';
    else if (c === 0) out += '\\0';
    else if (c < 0x20 || c === 0x7f) out += `\\u{${c.toString(16)}}`;
    else out += ch;
  }
  return `${out}"`;
}

/** Rust's `{:?}` of a Vec<String>. */
export function debugList(list: string[]): string {
  return `[${list.map(debugStr).join(', ')}]`;
}

/** An io error as Rust prints it on Windows ("... (os error 2)"). */
export function ioErr(e: any): string {
  switch (e?.code) {
    case 'ENOENT':
      return 'The system cannot find the file specified. (os error 2)';
    case 'EACCES':
    case 'EPERM':
    case 'EISDIR':
      return 'Access is denied. (os error 5)';
    case 'EEXIST':
      return 'Cannot create a file when that file already exists. (os error 183)';
    case 'ENOTDIR':
      return 'The directory name is invalid. (os error 267)';
    default:
      return e?.message ?? String(e);
  }
}

/**
 * fetch() for provider endpoints, on node:http/https. The WHATWG fetch refuses
 * a list of "bad ports" (e.g. 9, 6000, 10080) that a local model server may
 * use; reqwest (the Rust runtime) has no such list.
 */
export async function netFetch(
  url: string,
  init: { method?: string; headers?: Record<string, string>; body?: string; signal?: AbortSignal } = {},
): Promise<Response> {
  const u = new URL(url);
  const mod = u.protocol === 'https:' ? await import('node:https') : await import('node:http');
  const { Readable } = await import('node:stream');
  return new Promise<Response>((resolve, reject) => {
    const signal = init.signal;
    if (signal?.aborted) return reject(signal.reason);
    const req = mod.request(u, { method: init.method ?? 'GET', headers: init.headers }, (res) => {
      const headers = new Headers();
      for (const [k, v] of Object.entries(res.headers)) {
        if (Array.isArray(v)) for (const x of v) headers.append(k, x);
        else if (v !== undefined) headers.set(k, String(v));
      }
      const status = res.statusCode ?? 0;
      const noBody = status === 204 || status === 304 || init.method === 'HEAD';
      if (noBody) res.resume();
      const body = noBody ? null : (Readable.toWeb(res) as any);
      try {
        resolve(new Response(body, { status: status < 200 || status > 599 ? 500 : status, statusText: res.statusMessage ?? '', headers }));
      } catch (e) {
        reject(e);
      }
    });
    const onAbort = () => {
      req.destroy(signal!.reason);
      reject(signal!.reason);
    };
    signal?.addEventListener('abort', onAbort, { once: true });
    req.on('error', (e: any) => {
      signal?.removeEventListener('abort', onAbort);
      if (signal?.aborted) return reject(signal.reason);
      const err: any = new Error('fetch failed', { cause: e });
      err.code = e.code;
      reject(err);
    });
    req.on('close', () => signal?.removeEventListener('abort', onAbort));
    if (init.body !== undefined) req.write(init.body);
    req.end();
  });
}
