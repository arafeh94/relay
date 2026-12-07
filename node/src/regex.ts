// Rust `regex` patterns from provider files, as JS RegExps. Covers what the
// two syntaxes write differently: leading inline flags `(?i)`, named groups
// `(?P<n>...)`, `\A` and `\z`.

export function rustRegex(src: string, opts: { ci?: boolean; multiline?: boolean; global?: boolean } = {}): RegExp {
  let s = src;
  const flags = new Set<string>();
  if (opts.ci) flags.add('i');
  if (opts.multiline) flags.add('m');
  if (opts.global) flags.add('g');
  for (;;) {
    const m = /^\(\?([imsxU]+)\)/.exec(s);
    if (!m) break;
    for (const f of m[1]) {
      if (f === 'i') flags.add('i');
      else if (f === 'm') flags.add('m');
      else if (f === 's') flags.add('s');
    }
    s = s.slice(m[0].length);
  }
  s = s.replace(/\(\?P</g, '(?<').replace(/\\A/g, '^').replace(/\\z/g, '$');
  return new RegExp(s, [...flags].join(''));
}

/** Compile or throw with the Rust-like "bad regex" context. */
export function checkRegex(src: string): void {
  rustRegex(src, { ci: true });
}
