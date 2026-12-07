// Glob patterns as Rust's `glob` crate reads them: `*`, `?`, `[abc]`,
// `[!abc]` and `**` (any folders). Used for session files and for model
// globs in routes.

import fs from 'node:fs';
import path from 'node:path';

function escapeRe(c: string): string {
  return /[\\^$.*+?()[\]{}|/]/.test(c) ? `\\${c}` : c;
}

/** Regex source for one glob (no anchors). `*` crosses '/' only when `sepAware` is false. */
function globSource(pat: string, sepAware: boolean): string {
  let out = '';
  for (let i = 0; i < pat.length; i++) {
    const c = pat[i];
    if (c === '*') out += sepAware ? '[^/]*' : '.*';
    else if (c === '?') out += sepAware ? '[^/]' : '.';
    else if (c === '[') {
      const close = pat.indexOf(']', i + 2);
      if (close < 0) {
        out += '\\[';
        continue;
      }
      let body = pat.slice(i + 1, close);
      let neg = false;
      if (body.startsWith('!')) {
        neg = true;
        body = body.slice(1);
      }
      out += `[${neg ? '^' : ''}${body.replace(/\\/g, '\\\\').replace(/\^/g, '\\^')}]`;
      i = close;
    } else out += escapeRe(c);
  }
  return out;
}

export function hasGlobChars(s: string): boolean {
  return /[*?[]/.test(s);
}

/** Is `pat` a valid glob::Pattern? (an unclosed `[` is not) */
export function validPattern(pat: string): boolean {
  for (let i = 0; i < pat.length; i++) {
    if (pat[i] === '[') {
      const close = pat.indexOf(']', i + 2);
      if (close < 0) return false;
      i = close;
    }
  }
  return true;
}

/** glob::Pattern::matches: whole-string match, `*` matches anything. */
export function patternMatches(pat: string, s: string): boolean {
  return new RegExp(`^${globSource(pat, false)}$`, 's').test(s);
}

/** Files and folders matching a path glob ('/' separators). */
export function globFiles(pattern: string, opts: { caseInsensitive?: boolean } = {}): string[] {
  const segs = pattern.split('/');
  let bases: string[];
  let start = 0;
  if (pattern.startsWith('/')) {
    bases = ['/'];
    start = 1;
  } else if (/^[A-Za-z]:$/.test(segs[0])) {
    bases = [segs[0] + '/'];
    start = 1;
  } else {
    bases = [''];
  }
  for (let i = start; i < segs.length; i++) {
    const seg = segs[i];
    if (seg === '') continue;
    const last = i === segs.length - 1;
    const next: string[] = [];
    if (seg === '**') {
      for (const b of bases) next.push(...walkDirs(b));
      bases = next;
      if (last) return bases.filter((x) => x !== '');
      continue;
    }
    if (!hasGlobChars(seg)) {
      for (const b of bases) {
        const p = b ? path.join(b, seg) : seg;
        if (last ? fs.existsSync(p) : isDir(p)) next.push(p);
      }
    } else {
      const re = new RegExp(`^${globSource(seg, true)}$`, opts.caseInsensitive ? 'i' : '');
      for (const b of bases) {
        let names: string[];
        try {
          names = fs.readdirSync(b || '.');
        } catch {
          continue;
        }
        for (const n of names.sort()) {
          if (!re.test(n)) continue;
          const p = b ? path.join(b, n) : n;
          if (last || isDir(p)) next.push(p);
        }
      }
    }
    bases = next;
  }
  return bases.filter((x) => x !== '');
}

function isDir(p: string): boolean {
  try {
    return fs.statSync(p).isDirectory();
  } catch {
    return false;
  }
}

function walkDirs(base: string): string[] {
  const out = [base];
  let names: string[];
  try {
    names = fs.readdirSync(base || '.');
  } catch {
    return out;
  }
  for (const n of names.sort()) {
    const p = base ? path.join(base, n) : n;
    if (isDir(p)) out.push(...walkDirs(p));
  }
  return out;
}
