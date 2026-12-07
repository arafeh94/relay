// relay.db: keys, bench, model cache, call log (tasks.ts and extras.ts add
// their own tables). Same schema and stored values as src/db.rs, so the Rust
// and Node runtimes open each other's database.

import { DatabaseSync } from 'node:sqlite';
import { now, sha256Hex } from './util.js';

export function hashKey(key: string): string {
  return sha256Hex(key);
}

export interface KeyRow {
  name: string;
  kind: string; // client | task
  task_id: string | null;
}

export interface BenchRow {
  provider: string;
  model: string;
  until: string;
  strikes: number;
  reason: string;
}

export interface ModelRow {
  model: string;
  free: boolean;
  source: string;
}

export interface CallRow {
  provider: string;
  model: string;
  kind: string;
  task_id?: string | null;
  duration_ms: number;
  tokens_in: number;
  tokens_out: number;
  ok: boolean;
  error?: string | null;
}

const SCHEMA = `
CREATE TABLE IF NOT EXISTS keys(
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, hash TEXT NOT NULL UNIQUE,
  kind TEXT NOT NULL DEFAULT 'client', task_id TEXT, created TEXT NOT NULL, revoked INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS bench(
  provider TEXT NOT NULL, model TEXT NOT NULL, until TEXT NOT NULL, strikes INTEGER NOT NULL,
  reason TEXT NOT NULL, PRIMARY KEY(provider, model));
CREATE TABLE IF NOT EXISTS models(
  provider TEXT NOT NULL, model TEXT NOT NULL, free INTEGER NOT NULL, source TEXT NOT NULL,
  ord INTEGER NOT NULL, PRIMARY KEY(provider, model));
CREATE TABLE IF NOT EXISTS models_meta(provider TEXT PRIMARY KEY, fetched TEXT NOT NULL, error TEXT);
CREATE TABLE IF NOT EXISTS calls(
  id INTEGER PRIMARY KEY, at TEXT NOT NULL, provider TEXT NOT NULL, model TEXT NOT NULL, kind TEXT NOT NULL,
  task_id TEXT, duration_ms INTEGER NOT NULL, tokens_in INTEGER NOT NULL, tokens_out INTEGER NOT NULL,
  ok INTEGER NOT NULL, error TEXT);
`;

type Param = string | number | bigint | null | Uint8Array;

function p(v: any): Param {
  if (v === undefined) return null;
  if (typeof v === 'boolean') return v ? 1 : 0;
  return v;
}

export class Db {
  conn: DatabaseSync;

  constructor(path: string) {
    this.conn = new DatabaseSync(path);
    this.conn.exec('PRAGMA busy_timeout = 5000');
    this.conn.exec('PRAGMA journal_mode = WAL');
    this.conn.exec(SCHEMA);
  }

  static open(path: string): Db {
    return new Db(path);
  }

  execBatch(sql: string): void {
    this.conn.exec(sql);
  }

  run(sql: string, ...params: any[]): number {
    const r = this.conn.prepare(sql).run(...params.map(p));
    return Number(r.changes);
  }

  get<T = any>(sql: string, ...params: any[]): T | undefined {
    return this.conn.prepare(sql).get(...params.map(p)) as T | undefined;
  }

  all<T = any>(sql: string, ...params: any[]): T[] {
    return this.conn.prepare(sql).all(...params.map(p)) as T[];
  }

  close(): void {
    try {
      this.conn.close();
    } catch {
      /* ignore */
    }
  }

  // ---- keys ----
  addKey(name: string, key: string, kind: string, taskId: string | null): void {
    this.run('INSERT INTO keys(name, hash, kind, task_id, created) VALUES(?1, ?2, ?3, ?4, ?5)', name, hashKey(key), kind, taskId, now());
  }
  lookupKey(key: string): KeyRow | undefined {
    return this.get<KeyRow>('SELECT name, kind, task_id FROM keys WHERE hash = ?1 AND revoked = 0', hashKey(key));
  }
  revokeTaskKeys(taskId: string): void {
    this.run('UPDATE keys SET revoked = 1 WHERE task_id = ?1', taskId);
  }
  listKeys(): [string, string, string][] {
    return this.all<any>("SELECT name, kind, created FROM keys WHERE revoked = 0 AND kind = 'client' ORDER BY id").map((r) => [r.name, r.kind, r.created]);
  }
  revokeClientKey(name: string): number {
    return this.run("UPDATE keys SET revoked = 1 WHERE name = ?1 AND kind = 'client'", name);
  }

  // ---- bench ----
  benchGet(provider: string, model: string): BenchRow | undefined {
    const r = this.get<any>('SELECT provider, model, until, strikes, reason FROM bench WHERE provider = ?1 AND model = ?2', provider, model);
    return r ? { ...r, strikes: Number(r.strikes) } : undefined;
  }
  benchSet(row: BenchRow): void {
    this.run('INSERT OR REPLACE INTO bench(provider, model, until, strikes, reason) VALUES(?1, ?2, ?3, ?4, ?5)', row.provider, row.model, row.until, row.strikes, row.reason);
  }
  benchClear(provider: string, model?: string | null): number {
    if (model !== undefined && model !== null) return this.run('DELETE FROM bench WHERE provider = ?1 AND model = ?2', provider, model);
    return this.run('DELETE FROM bench WHERE provider = ?1', provider);
  }
  benchList(provider: string): BenchRow[] {
    return this.all<any>('SELECT provider, model, until, strikes, reason FROM bench WHERE provider = ?1', provider).map((r) => ({ ...r, strikes: Number(r.strikes) }));
  }

  // ---- models ----
  modelsGet(provider: string): [ModelRow[], string | null, string | null] {
    const rows = this.all<any>('SELECT model, free, source FROM models WHERE provider = ?1 ORDER BY ord', provider).map((r) => ({
      model: r.model,
      free: Number(r.free) !== 0,
      source: r.source,
    }));
    const meta = this.get<any>('SELECT fetched, error FROM models_meta WHERE provider = ?1', provider);
    return [rows, meta ? meta.fetched : null, meta ? meta.error : null];
  }
  modelsPut(provider: string, rows: ModelRow[], error: string | null): void {
    this.conn.exec('BEGIN');
    try {
      if (error === null) {
        this.run('DELETE FROM models WHERE provider = ?1', provider);
        rows.forEach((r, i) => {
          this.run('INSERT OR REPLACE INTO models(provider, model, free, source, ord) VALUES(?1, ?2, ?3, ?4, ?5)', provider, r.model, r.free ? 1 : 0, r.source, i);
        });
      }
      this.run('INSERT OR REPLACE INTO models_meta(provider, fetched, error) VALUES(?1, ?2, ?3)', provider, now(), error);
      this.conn.exec('COMMIT');
    } catch (e) {
      try {
        this.conn.exec('ROLLBACK');
      } catch {
        /* ignore */
      }
      throw e;
    }
  }

  // ---- calls ----
  logCall(r: CallRow): void {
    this.run(
      `INSERT INTO calls(at, provider, model, kind, task_id, duration_ms, tokens_in, tokens_out, ok, error)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)`,
      now(),
      r.provider,
      r.model,
      r.kind,
      r.task_id ?? null,
      Math.trunc(r.duration_ms),
      Math.trunc(r.tokens_in),
      Math.trunc(r.tokens_out),
      r.ok ? 1 : 0,
      r.error ?? null,
    );
  }
}
