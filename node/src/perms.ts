// Permission modes (design section 5).

import { isBuiltinRunner, Mode, MODES, modeRank, PermSec, Provider } from './provider.js';

export interface ModeChoice {
  /** The mode that will run; null = the CLI's own behaviour (no permission system). */
  mode: Mode | null;
  args: string[];
}

function flag(perm: PermSec, m: Mode): string[] | null {
  return perm[m];
}

/**
 * Pick the effective mode and its CLI args.
 * - No mode requested: the provider's `auto`, else `allow` (capped by `max`);
 *   a provider with no permission system just runs.
 * - A requested mode: min(requested, max), then the next stricter flag the
 *   provider has; never a looser one.
 * Throws the error text (a string) when the mode can't be met.
 */
export function resolve(p: Provider, requested: Mode | null): ModeChoice {
  if (isBuiltinRunner(p)) return { mode: requested, args: [] };
  const perm = p.permissions;
  if (!perm) {
    if (requested === 'readonly') throw `no_readonly_mode: ${p.name}`;
    if (requested !== null) throw `no_${requested}_mode: ${p.name} has no [permissions] section`;
    return { mode: null, args: [] };
  }
  const max = perm.max ?? 'auto';
  const min = (a: Mode, b: Mode): Mode => (modeRank(a) <= modeRank(b) ? a : b);
  const target = requested !== null ? min(requested, max) : min(perm.auto !== null ? 'auto' : 'allow', max);
  for (const m of [...MODES].reverse().filter((m) => modeRank(m) <= modeRank(target))) {
    const args = flag(perm, m);
    if (args !== null) return { mode: m, args: [...args] };
  }
  if ((requested === 'readonly' || requested === null) && target === 'readonly') throw `no_readonly_mode: ${p.name}`;
  if (requested !== null) throw `no_${requested}_mode: ${p.name} has no flag for ${requested} or anything stricter`;
  return { mode: null, args: [] };
}

/** resolve() as a result instead of a throw. */
export function tryResolve(p: Provider, requested: Mode | null): { ok: ModeChoice } | { err: string } {
  try {
    return { ok: resolve(p, requested) };
  } catch (e) {
    return { err: typeof e === 'string' ? e : String(e) };
  }
}
