// `[auth] ok` matchers (same rules for every provider) and limit detection.

import { FieldSpec } from './fieldpath.js';
import { rustRegex } from './regex.js';
import { parseTime } from './util.js';

export type AuthOk = { kind: 'exit0' } | { kind: 'regex'; re: RegExp } | { kind: 'json'; spec: string } | { kind: 'env'; name: string };

export function parseAuthOk(s0: string): AuthOk {
  const s = s0.trim();
  if (s === '' || s === 'exit0') return { kind: 'exit0' };
  if (s.startsWith('regex:')) return { kind: 'regex', re: rustRegex(s.slice(6), { ci: true }) };
  if (s.startsWith('json:')) {
    const j = s.slice(5);
    if (!j.includes('=') && j.trim() === '') throw new Error('json: matcher needs a path, e.g. json:loggedIn=true');
    return { kind: 'json', spec: j };
  }
  if (s.startsWith('env:')) return { kind: 'env', name: s.slice(4).trim() };
  throw new Error(`[auth] ok must be exit0, regex:<re>, json:<path>=<value> or env:<NAME> (got '${s}')`);
}

/** Decide from a finished auth command. */
export function judge(m: AuthOk, exitOk: boolean, stdout: string, stderr: string): boolean {
  switch (m.kind) {
    case 'exit0':
      return exitOk;
    case 'regex':
      return m.re.test(stdout) || m.re.test(stderr);
    case 'json': {
      let v: any;
      try {
        v = JSON.parse(stdout.trim());
      } catch {
        return false;
      }
      return FieldSpec.parse(m.spec).matches(v);
    }
    case 'env':
      return false;
  }
}

/** Does any limit pattern match this failure text? */
export function isLimit(patterns: string[], text: string): boolean {
  return patterns.some((p) => {
    try {
      return rustRegex(p, { ci: true }).test(text);
    } catch {
      return false;
    }
  });
}

/** Parse a reset time with the provider's `[limits] reset` regex (first group). */
export function parseReset(resetRe: string, text: string, now: Date): Date | undefined {
  let re: RegExp;
  try {
    re = rustRegex(resetRe, { ci: true });
  } catch {
    return undefined;
  }
  const caps = re.exec(text);
  if (!caps) return undefined;
  const s = caps[1] !== undefined ? caps[1] : caps[0];
  return parseTimeText(s.trim(), now);
}

/**
 * Best-effort: RFC 3339, epoch seconds, durations ("2h 5m", "45 minutes"),
 * or a clock time ("3pm", "15:00", "3:30 PM") taken as the next such local time.
 */
export function parseTimeText(s0: string, now: Date): Date | undefined {
  const s = s0.trim().replace(/[.),]+$/, '');
  const t = parseTime(s);
  if (t) return t;
  if (/^[+-]?\d+$/.test(s)) {
    const n = Number(s);
    if (n > 1_000_000_000) {
      const secs = n > 100_000_000_000 ? Math.trunc(n / 1000) : n;
      return new Date(secs * 1000);
    }
  }
  const dur = /(\d+(?:\.\d+)?)\s*(d|days?|h|hrs?|hours?|m|mins?|minutes?|s|secs?|seconds?)\b/gi;
  let total = 0;
  let any = false;
  for (const c of s.matchAll(dur)) {
    const n = Number(c[1]);
    const u = c[2].toLowerCase()[0];
    const mult = u === 'd' ? 86400 : u === 'h' ? 3600 : u === 'm' ? 60 : 1;
    total += n * mult;
    any = true;
  }
  if (any && !/\d\s*(am|pm)|\d:\d\d/i.test(s)) {
    return new Date(now.getTime() + Math.trunc(total) * 1000);
  }
  const c = /\b(\d{1,2})(?::(\d{2}))?\s*(am|pm)?\b/i.exec(s);
  if (!c) return undefined;
  let h = Number(c[1]);
  const m = c[2] !== undefined ? Number(c[2]) : 0;
  const ap = c[3]?.toLowerCase();
  if (ap === 'pm' && h < 12) h += 12;
  else if (ap === 'am' && h === 12) h = 0;
  else if (ap === undefined && c[2] === undefined) return undefined; // a bare number is not a time
  if (h > 23 || m > 59) return undefined;
  const day = new Date(now.getTime());
  for (let i = 0; i < 3; i++) {
    const cand = new Date(day.getFullYear(), day.getMonth(), day.getDate() + i, h, m, 0, 0);
    if (cand.getTime() > now.getTime()) return cand;
  }
  return undefined;
}
