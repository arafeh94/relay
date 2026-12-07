// Field paths used by provider files: `a.b`, `list[]`, `path=value`,
// `filter=value:path`. See the design doc, section 3.

import { sortKeys } from './util.js';

type Seg = { key: string } | { each: string };

class Path {
  constructor(public segs: Seg[]) {}

  static parse(s: string): Path {
    const segs: Seg[] = [];
    for (const part of s.trim().split('.')) {
      if (!part) continue;
      if (part.endsWith('[]')) segs.push({ each: part.slice(0, -2) });
      else segs.push({ key: part });
    }
    return new Path(segs);
  }

  values(v: any): any[] {
    let cur: any[] = [v];
    for (const seg of this.segs) {
      const next: any[] = [];
      for (const c of cur) {
        if ('key' in seg) {
          const x = getKey(c, seg.key);
          if (x !== undefined) next.push(x);
        } else {
          const arr = seg.each === '' ? c : getKey(c, seg.each);
          if (Array.isArray(arr)) next.push(...arr);
        }
      }
      cur = next;
    }
    return cur.filter((x) => x !== null && x !== undefined);
  }
}

function getKey(v: any, k: string): any {
  if (v && typeof v === 'object' && !Array.isArray(v) && Object.prototype.hasOwnProperty.call(v, k)) return v[k];
  return undefined;
}

/** Value rendered as text: strings as-is, anything else as compact JSON. */
export function render(v: any): string {
  if (typeof v === 'string') return v;
  return JSON.stringify(sortKeys(v));
}

export function truthy(v: any): boolean {
  if (v === null || v === undefined) return false;
  if (typeof v === 'boolean') return v;
  if (typeof v === 'number') return v !== 0;
  if (typeof v === 'string') return v.length > 0;
  if (Array.isArray(v)) return v.length > 0;
  if (typeof v === 'object') return Object.keys(v).length > 0;
  return true;
}

/** One field spec: an optional `path=value` filter and an optional path. */
export class FieldSpec {
  constructor(
    private filter: [Path, string] | null,
    private path: Path | null,
  ) {}

  static parse(s: string): FieldSpec {
    s = s.trim();
    const eq = s.indexOf('=');
    if (eq >= 0) {
      const rest = s.slice(eq + 1);
      const fpath = Path.parse(s.slice(0, eq));
      const c = rest.indexOf(':');
      if (c >= 0) return new FieldSpec([fpath, rest.slice(0, c)], Path.parse(rest.slice(c + 1)));
      return new FieldSpec([fpath, rest], null);
    }
    return new FieldSpec(null, Path.parse(s));
  }

  private filterOk(ev: any): boolean {
    if (!this.filter) return true;
    const [p, want] = this.filter;
    return p.values(ev).some((x) => render(x) === want);
  }

  /** Values this spec picks out of one event. */
  extract(ev: any): any[] {
    if (!this.filterOk(ev)) return [];
    return this.path ? this.path.values(ev) : [];
  }

  /** True when the event matches: the filter holds and the path (if any) is truthy. */
  matches(ev: any): boolean {
    if (!this.filterOk(ev)) return false;
    if (!this.path) return true;
    return this.path.values(ev).some(truthy);
  }
}

export function specs(list: string[]): FieldSpec[] {
  return list.map((s) => FieldSpec.parse(s));
}

export function anyMatch(sp: FieldSpec[], ev: any): boolean {
  return sp.some((s) => s.matches(ev));
}

/** Strings picked out by any spec, in order. */
export function strings(sp: FieldSpec[], ev: any): string[] {
  const out: string[] = [];
  for (const s of sp)
    for (const v of s.extract(ev)) {
      if (v && typeof v === 'object') continue;
      const r = render(v);
      if (r) out.push(r);
    }
  return out;
}

/** Sum of numbers picked out by the specs; undefined when none matched. */
export function sum(sp: FieldSpec[], ev: any): number | undefined {
  let found = false;
  let total = 0;
  for (const s of sp)
    for (const v of s.extract(ev)) {
      if (typeof v === 'number' && Number.isFinite(v)) {
        total += v < 0 ? 0 : Math.trunc(v);
        found = true;
      }
    }
  return found ? total : undefined;
}

/** Apply a `json:<spec>` path to a whole document (used by models, auth, usage). */
export function jsonValues(doc: any, spec: string): any[] {
  return FieldSpec.parse(spec).extract(doc);
}
