// The MCP tool table: handlers by name, and argument checks that fail with the
// same texts as serde does in the Rust runtime ("failed to deserialize
// parameters: missing field `prompt`").

import { parseMode, Mode } from './provider.js';
import { TOOL_DEFS, ToolDef } from './toolDefs.js';
import { cmpStr } from './util.js';

/** Who is calling, from the bearer key. */
export interface Caller {
  name: string;
  kind: string; // client | task
  task_id: string | null;
}

export interface ToolCtx {
  caller: Caller | null;
  /** Progress token of this call (when the client sent one). */
  progressToken?: string | number;
  /** Send a progress notification for this call. */
  progress?: (progress: number, message: string) => Promise<void>;
}

/** Ok: the text; a thrown Error: an isError result with its message. */
export type Handler = (args: any, ctx: ToolCtx) => Promise<string>;

export function parseModeOpt(m: string | null | undefined): Mode | null {
  if (m === null || m === undefined) return null;
  return parseMode(m);
}

function unexpected(v: any): string {
  if (v === null) return 'null';
  if (typeof v === 'string') return `string ${JSON.stringify(v)}`;
  if (typeof v === 'boolean') return `boolean \`${v}\``;
  if (typeof v === 'number') return Number.isInteger(v) ? `integer \`${v}\`` : `floating point \`${numText(v)}\``;
  if (Array.isArray(v)) return 'sequence';
  return 'map';
}

function numText(v: number): string {
  const s = String(v);
  return Number.isInteger(v) && !/e/.test(s) ? `${s}.0` : s;
}

class DeErr extends Error {}

type Kind = { t: 'string' | 'bool' | 'u64' | 'i64' | 'usize' | 'any' | 'attachments'; opt: boolean };

function kindOf(prop: any): Kind {
  const ty = prop?.type;
  const types: string[] = ty === undefined ? [] : Array.isArray(ty) ? ty : [ty];
  const opt = types.includes('null');
  const main = types.find((x) => x !== 'null');
  if (main === undefined) return { t: 'any', opt: true };
  if (main === 'string') return { t: 'string', opt };
  if (main === 'boolean') return { t: 'bool', opt };
  if (main === 'array') return { t: 'attachments', opt };
  if (main === 'integer') {
    const f = prop.format;
    return { t: f === 'int64' ? 'i64' : f === 'uint' ? 'usize' : 'u64', opt };
  }
  return { t: 'any', opt };
}

function checkValue(k: Kind, v: any): void {
  if (v === null && k.opt) return;
  switch (k.t) {
    case 'any':
      return;
    case 'string':
      if (typeof v !== 'string') throw new DeErr(`invalid type: ${unexpected(v)}, expected a string`);
      return;
    case 'bool':
      if (typeof v !== 'boolean') throw new DeErr(`invalid type: ${unexpected(v)}, expected a boolean`);
      return;
    case 'u64':
    case 'usize':
    case 'i64': {
      if (typeof v !== 'number' || !Number.isInteger(v)) throw new DeErr(`invalid type: ${unexpected(v)}, expected ${k.t}`);
      if (k.t !== 'i64' && v < 0) throw new DeErr(`invalid value: integer \`${v}\`, expected ${k.t}`);
      return;
    }
    case 'attachments': {
      if (!Array.isArray(v)) throw new DeErr(`invalid type: ${unexpected(v)}, expected a sequence`);
      for (const it of v) {
        if (it === null || typeof it !== 'object' || Array.isArray(it)) throw new DeErr(`invalid type: ${unexpected(it)}, expected struct Attachment`);
        if (!('path' in it)) throw new DeErr('missing field `path`');
        if (typeof it.path !== 'string') throw new DeErr(`invalid type: ${unexpected(it.path)}, expected a string`);
      }
      return;
    }
  }
}

/** serde-like check of a tool's arguments against its schema; returns the args with only known fields. */
export function checkArgs(def: ToolDef, args0: any): any {
  const args = args0 && typeof args0 === 'object' && !Array.isArray(args0) ? args0 : {};
  const props: Record<string, any> = def.inputSchema?.properties ?? {};
  const required: string[] = def.inputSchema?.required ?? [];
  const out: Record<string, any> = {};
  // serde_json::Map is sorted: fields are read in key order.
  for (const key of Object.keys(args).sort(cmpStr)) {
    if (!(key in props)) continue;
    checkValue(kindOf(props[key]), args[key]);
    out[key] = args[key];
  }
  for (const r of required) if (!(r in out)) throw new DeErr(`missing field \`${r}\``);
  return out;
}

export class Tools {
  handlers = new Map<string, Handler>();
  defs = new Map<string, ToolDef>(TOOL_DEFS.map((d) => [d.name, d]));

  add(name: string, h: Handler): void {
    if (!this.defs.has(name)) throw new Error(`no tool definition for ${name}`);
    this.handlers.set(name, h);
  }

  list(): ToolDef[] {
    return TOOL_DEFS.filter((d) => this.handlers.has(d.name));
  }

  has(name: string): boolean {
    return this.handlers.has(name);
  }

  /** Run a tool: [text, isError]. */
  async call(name: string, args: any, ctx: ToolCtx): Promise<[string, boolean]> {
    const h = this.handlers.get(name)!;
    const def = this.defs.get(name)!;
    let a: any;
    try {
      a = checkArgs(def, args);
    } catch (e: any) {
      return [`failed to deserialize parameters: ${e.message}`, true];
    }
    try {
      return [await h(a, ctx), false];
    } catch (e: any) {
      return [e?.message ?? String(e), true];
    }
  }
}
