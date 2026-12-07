// Placeholder substitution (`{cwd}`, `{prompt:sh}` ...) and `path_map`.

import os from 'node:os';

const RE = () => /\{([a-z_]+)(:sh)?\}/g;

/** Placeholders that hold paths on this PC and go through `path_map`. */
const PATH_VARS = ['cwd', 'prompt_file', 'path', 'schema_file', 'relay_mcp_config', 'home'];

function eqIgnoreAsciiCase(a: string, b: string): boolean {
  return a.length === b.length && a.replace(/[A-Z]/g, (c) => c.toLowerCase()) === b.replace(/[A-Z]/g, (c) => c.toLowerCase());
}

export class Vars {
  map = new Map<string, string>();
  pathMap: [string, string][];

  constructor(pathMap: Record<string, string> = {}) {
    // Longest prefix first (stable for equal lengths, like Rust's sort_by_key on a BTreeMap).
    const pm = Object.entries(pathMap).sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
    this.pathMap = pm.map((x, i) => [x, i] as const).sort((a, b) => b[0][0].length - a[0][0].length || a[1] - b[1]).map((x) => x[0]);
    // The user's home folder on this PC, so provider files never hold a user name.
    const h = os.homedir();
    if (h) this.map.set('home', h);
  }
  set(k: string, v: string): this {
    this.map.set(k, v);
    return this;
  }
  setOpt(k: string, v: string | null | undefined): this {
    if (v !== undefined && v !== null) this.map.set(k, v);
    return this;
  }
  get(k: string): string | undefined {
    return this.map.get(k);
  }

  mapPath(p: string): string {
    for (const [from, to] of this.pathMap) {
      if (p.length >= from.length && eqIgnoreAsciiCase(p.slice(0, from.length), from)) {
        const rest = p.slice(from.length).replace(/\\/g, '/');
        return `${to}${rest}`;
      }
    }
    return p;
  }

  /** Substitute every placeholder in `s`. A missing value is an error. */
  subst(s: string): string {
    let out = '';
    let last = 0;
    for (const c of s.matchAll(RE())) {
      out += s.slice(last, c.index);
      const name = c[1];
      const v0 = this.map.get(name);
      if (v0 === undefined) throw new Error(`no value for {${name}}`);
      const v = PATH_VARS.includes(name) ? this.mapPath(v0) : v0;
      out += c[2] ? shQuote(v) : v;
      last = c.index! + c[0].length;
    }
    return out + s.slice(last);
  }

  substAll(items: string[]): string[] {
    return items.map((s) => this.subst(s));
  }
}

/** POSIX single-quote escaping for values placed inside a shell string. */
export function shQuote(s: string): string {
  return `'${s.replace(/'/g, "'\\''")}'`;
}

export function hasPlaceholder(s: string, name: string): boolean {
  for (const c of s.matchAll(RE())) if (c[1] === name) return true;
  return false;
}
